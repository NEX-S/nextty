//! Route a request once, checking controller and owner rights at dispatch.
use super::*;

/// Actions fail with a message for the requesting frontend; nothing matches on the cause.
type Failure = Box<dyn std::error::Error>;

const NOT_ATTACHED: &str = "attach to a workspace first";
const NO_WORKSPACE: &str = "workspace does not exist";

/// Bounds the grids and retained rows a client can make the daemon allocate.
fn validate_size(size: WindowSize) -> Result<(), &'static str> {
    let (columns, lines) = (usize::from(size.num_cols), usize::from(size.num_lines));
    if !(2..=4096).contains(&columns)
        || !(2..=2048).contains(&lines)
        || columns * lines > 1 << 20
        || size.num_cols.checked_mul(size.cell_width).is_none()
        || size.num_lines.checked_mul(size.cell_height).is_none()
    {
        return Err("workspace size must be 2..4096 columns, 2..2048 rows, at most 1048576 cells");
    }
    Ok(())
}

impl Server {
    pub(super) fn apply_action(&mut self, index: usize, action: Action) -> Result<(), Failure> {
        let Self {
            clients,
            workspaces,
            closing,
            history_root,
            ..
        } = self;
        let client_id = clients[index].id;
        match action {
            Action::ScreenRequest { request, wait } => {
                clients[index].screen_request = Some((request, wait));
            }
            Action::Cancel { request } => {
                let client = &mut clients[index];
                client.reads.retain(|read| read.source.request != request);
                client.cancel_sources(|source| source.request == request);
            }
            Action::AgentAttach { .. } if clients[index].workspace.is_some() => {
                return Err("an Agent owner requires a dedicated connection".into());
            }
            Action::Attach { .. } | Action::Create { .. } if clients[index].agent => {
                return Err("the Agent owner connection is bound to its workspace".into());
            }
            Action::AgentAttach { name } => {
                let workspace = workspaces.get_mut(&name).ok_or(NO_WORKSPACE)?;
                if clients
                    .iter()
                    .any(|client| client.agent && client.viewing(&name))
                {
                    return Err("the workspace already has an Agent owner".into());
                }
                workspace.agent.starting = None;
                let client = &mut clients[index];
                client.agent = true;
                client.snapshot = None;
                client.workspace = Some(name);
                if let Some(payload) = &workspace.agent.view {
                    client.respond(Response::Agent(AgentEvent::Draft(payload.clone())));
                }
                for request in workspace.agent.pending.drain(..) {
                    client.respond(Response::Agent(AgentEvent::Request(request)));
                }
            }
            Action::List => {
                let mut list: Vec<_> = workspaces
                    .values()
                    .map(|workspace| WorkspaceInfo {
                        name: workspace.name.clone(),
                        tabs: workspace.tabs.len(),
                        panes: workspace.panes.len(),
                        attached: clients
                            .iter()
                            .filter(|client| !client.agent && client.viewing(&workspace.name))
                            .count(),
                    })
                    .collect();
                list.sort_unstable_by(|a, b| a.name.cmp(&b.name));
                clients[index].respond(Response::List(list));
            }
            Action::Create { mut name, options } => {
                if name.is_empty() {
                    name = (0..)
                        .map(|number: usize| number.to_string())
                        .find(|number| !workspaces.contains_key(number))
                        .unwrap();
                }
                validate_size(options.size)?;
                if workspaces.contains_key(&name) {
                    return Err("workspace already exists".into());
                }
                // Relative directories, and none, start from the server's HOME: the remote one over SSH.
                let directory = match options.directory {
                    Some(path) if path.is_absolute() => path,
                    relative => {
                        let home =
                            PathBuf::from(std::env::var_os("HOME").ok_or("HOME is not set")?);
                        home.join(relative.unwrap_or_default())
                    }
                };
                let timestamp = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)?
                    .as_nanos();
                let budget = HistoryBudget::new(
                    history_root.join(format!("workspace-{}-{timestamp}", std::process::id())),
                    options.history_capacity,
                )?;
                let mut workspace = Workspace {
                    agent: AgentState::default(),
                    name: name.clone(),
                    size: options.size,
                    foreground: options.foreground,
                    background: options.background,
                    tabs: Vec::new(),
                    active: 0,
                    panes: HashMap::new(),
                    controller: Some(client_id),
                    budget,
                    reported_focus: 0,
                    layout_dirty: true,
                };
                workspace.new_tab(Some(directory), options.program)?;
                workspaces.insert(name.clone(), workspace);
                let client = &mut clients[index];
                client.leave(workspaces);
                client.workspace = Some(name);
                client.size = options.size;
            }
            Action::Attach { name } => {
                if !workspaces.contains_key(&name) {
                    return Err(NO_WORKSPACE.into());
                }
                clients[index].leave(workspaces);
                let workspace = workspaces.get_mut(&name).unwrap();
                // Searches by the previous controller moved its view; it returns to the view first.
                if let Some(previous) = clients
                    .iter_mut()
                    .find(|c| Some(c.id) == workspace.controller)
                {
                    previous.close_search(workspace);
                }
                workspace.controller = Some(client_id);
                workspace.layout_dirty = true;
                clients[index].workspace = Some(name);
            }
            action @ (Action::Terminate | Action::TerminateName(_)) => {
                let notify_requester = clients[index].workspace.is_none();
                let name = match action {
                    Action::TerminateName(name) => name,
                    _ => clients[index].workspace.clone().ok_or(NOT_ATTACHED)?,
                };
                let workspace = workspaces.remove(&name).ok_or(NO_WORKSPACE)?;
                terminate_workspace(workspace, clients, closing);
                if notify_requester {
                    clients[index].respond(Response::Detached);
                }
            }
            action => {
                // A workspace that lost its last tab earlier in this round is removed at the end of it.
                let workspace = (clients[index].workspace_of(workspaces))
                    .filter(|workspace| !workspace.tabs.is_empty())
                    .ok_or(NOT_ATTACHED)?;
                workspace_action(index, action, workspace, clients, closing)?;
            }
        }
        Ok(())
    }
}

/// An action on the workspace that `clients[index]` views. The latest frontend controls the
/// workspace; earlier ones only view it and copy from it. The Agent owner may only use the Agent
/// actions. Whatever a guard rejects reaches the last arm.
fn workspace_action(
    index: usize,
    action: Action,
    workspace: &mut Workspace,
    clients: &mut [Connection],
    closing: &mut Vec<Terminal>,
) -> Result<(), Failure> {
    let client = &mut clients[index];
    let controller = workspace.controller == Some(client.id);
    let agent = controller || client.agent;
    match action {
        Action::Resize(size) => {
            validate_size(size)?;
            client.size = size;
            if controller && size != workspace.size {
                workspace.resize(size)?;
            }
        }
        Action::Input { pane, data } if controller => {
            let pane = workspace.pane_mut(pane)?;
            let terminal = &mut pane.terminal;
            let focus_report = matches!(&data[..], b"\x1b[I" | b"\x1b[O");
            terminal.try_write(data)?;
            if !focus_report {
                let core = &mut terminal.core;
                core.note_input();
                pane.dirty |= core.clear_selection() | core.scroll_display(Scroll::Bottom);
            }
        }
        Action::AgentInput {
            pane,
            request,
            generation,
            prompt,
            data,
        } if agent => {
            let result = agent_input(workspace, pane, generation, prompt, data)
                .map_err(|error| error.to_string());
            client.respond(Response::AgentInput { request, result });
        }
        Action::AgentFile {
            pane,
            request,
            path,
            operation,
        } => {
            let path = if !client.agent {
                Err("File access requires the workspace Agent owner")
            } else if client.files.len() >= MAX_PENDING_FILES {
                Err("too many pending file requests")
            } else {
                workspace.pane_mut(pane).and_then(|pane| {
                    if path.is_absolute() {
                        return Ok(path);
                    }
                    let directory = pane.terminal.current_directory();
                    Ok(directory.ok_or("pane directory is unknown")?.join(path))
                })
            };
            match path {
                Ok(path) => client.files.push_back(FileJob {
                    source: RequestSource {
                        request,
                        pane,
                        cancelled: Cancel::default(),
                    },
                    path,
                    operation,
                }),
                Err(error) => client.respond(Response::AgentFile {
                    request,
                    result: Err(error.into()),
                }),
            }
        }
        Action::AgentNewTab { pane, request } if agent => {
            let result = workspace
                .new_tab_from(pane)
                .map_err(|error| error.to_string());
            client.respond(Response::AgentNewTab { request, result });
        }
        Action::ResizeSplit {
            first,
            second,
            position,
        } if controller => {
            let rect = workspace.area();
            let root = &mut workspace.tabs[workspace.active].root;
            if root.resize_split(rect, first, second, position) {
                workspace.resize(workspace.size)?;
            }
        }
        Action::Split { axis } if controller => {
            let previous = workspace.focused();
            let layout = workspace.layout();
            let rect = layout.iter().find(|(id, _)| *id == previous).unwrap().1;
            if match axis {
                Axis::LeftRight => rect.cols < 5,
                Axis::TopBottom => rect.rows < 3,
            } {
                return Err("pane is too small to split".into());
            }
            let directory = workspace.panes[&previous]
                .terminal
                .current_directory()
                .map(Path::to_owned);
            let new = workspace.new_pane(directory, None)?;
            let tab = &mut workspace.tabs[workspace.active];
            tab.root.split(previous, new, axis);
            tab.focused = new;
            workspace.resize(workspace.size)?;
        }
        Action::NewTab { pane } if controller => {
            workspace.new_tab_from(pane)?;
            workspace.active = workspace.tabs.len() - 1;
        }
        Action::Focus(pane) if controller => {
            let tab = &mut workspace.tabs[workspace.active];
            if !tab.root.contains(pane) {
                return Err("pane is not visible".into());
            }
            tab.focused = pane;
        }
        Action::Navigate(direction) if controller => workspace.navigate(direction),
        Action::Tab(delta) if controller => {
            workspace.active = (workspace.active as i64 + i64::from(delta))
                .rem_euclid(workspace.tabs.len() as i64) as usize;
        }
        Action::ClosePane(pane) if controller => {
            workspace.pane_mut(pane)?;
            workspace.close_panes(&[pane], clients, closing)?;
        }
        Action::CloseTab(id) if controller => {
            let tab = workspace.tabs.iter().find(|tab| tab.id == id);
            let mut layout = Vec::new();
            tab.ok_or("tab no longer exists")?
                .root
                .layout(workspace.area(), &mut layout);
            let panes: Vec<_> = layout.into_iter().map(|(pane, _)| pane).collect();
            workspace.close_panes(&panes, clients, closing)?;
        }
        Action::Scroll { pane, scroll } if controller => {
            let pane = workspace.pane_mut(pane)?;
            pane.dirty |= pane.terminal.core.scroll_display(scroll);
        }
        Action::SelectionStart {
            pane,
            point,
            side,
            kind,
        } if controller => {
            validate_point(&workspace.pane_mut(pane)?.terminal.core, point)?;
            for (id, other) in &mut workspace.panes {
                let core = &mut other.terminal.core;
                if *id == pane {
                    core.selection_start(point, side, kind);
                    other.dirty = true;
                } else {
                    other.dirty |= core.clear_selection();
                }
            }
        }
        Action::SelectionUpdate { pane, point, side } if controller => {
            let pane = workspace.pane_mut(pane)?;
            validate_point(&pane.terminal.core, point)?;
            pane.dirty |= pane.terminal.core.selection_update(point, side);
        }
        Action::PromptJump { pane, previous } if controller => {
            let pane = workspace.pane_mut(pane)?;
            pane.dirty |= pane.terminal.core.prompt_jump(previous);
        }
        Action::CopySelection { pane, primary } => {
            let receiver = workspace.pane_mut(pane)?.terminal.core.copy_selection();
            client.copies.push((primary, receiver));
        }
        Action::CopyBlock { pane, block } => {
            let receiver = workspace.pane_mut(pane)?.terminal.core.copy_block(block);
            client.copies.push((false, receiver));
        }
        Action::ReadHistory {
            pane,
            request,
            block,
            cursor,
            query,
        } => match workspace.pane_mut(pane) {
            Ok(source) => {
                let core = &mut source.terminal.core;
                let (receiver, cancelled) = core.read_history(block, cursor, query.as_deref());
                client.reads.push(Pending {
                    source: RequestSource {
                        request,
                        pane,
                        cancelled: Cancel(cancelled),
                    },
                    receiver,
                });
            }
            Err(error) => client.respond(Response::History {
                request,
                result: Err(error.into()),
            }),
        },
        Action::Search {
            pane,
            request,
            query,
        } => {
            if client
                .search
                .as_ref()
                .is_some_and(|search| search.pane != pane)
            {
                client.close_search(workspace);
            }
            let target = workspace.pane_mut(pane)?;
            let core = &mut target.terminal.core;
            let search = client.search.get_or_insert_with(|| PaneSearch {
                pane,
                request,
                origin: controller.then(|| core.search_anchor()),
                state: SearchState::Ready(SearchResult::default()),
            });
            search.request = request;
            if query.is_empty() {
                if let Some(origin) = search.origin {
                    core.restore_search(origin);
                }
                search.state = SearchState::Ready(SearchResult::default());
                client.respond(Response::Search {
                    pane,
                    request,
                    count: 0,
                    truncated: false,
                });
            } else {
                // Replacing a pending search cancels it.
                let cancel = Cancel::default();
                let receiver = core.search(&query, &cancel.0);
                search.state = SearchState::Pending {
                    receiver,
                    _cancel: cancel,
                };
            }
            target.dirty = true;
        }
        Action::SearchSelect {
            pane,
            request,
            index: found,
        } if controller => {
            if let Some(search) = &client.search
                && (search.pane, search.request) == (pane, request)
                && let SearchState::Ready(result) = &search.state
            {
                let pane = workspace.pane_mut(pane)?;
                pane.terminal.core.search_select(result, found as usize)?;
                pane.dirty = true;
            }
        }
        Action::SearchCancel { pane, request } => {
            if client
                .search
                .as_ref()
                .is_some_and(|search| (search.pane, search.request) == (pane, request))
            {
                client.close_search(workspace);
            }
        }
        Action::AgentOpen => {
            client.agent_open = true;
            if let Some(payload) = &workspace.agent.view {
                client.respond(Response::Agent(AgentEvent::Draft(payload.clone())));
            }
            for model in workspace.agent.models.values() {
                let mut model = model.clone();
                for tool in model.messages.iter_mut().filter_map(|m| m.tool.as_mut()) {
                    tool.sample();
                }
                client.respond(Response::Agent(AgentEvent::Model(model)));
            }
            client.respond(Response::Agent(AgentEvent::Ready));
        }
        Action::AgentView(payload) if agent => {
            let view = workspace.agent.view.get_or_insert_default();
            if payload.complete {
                view.clone_from(&payload);
            } else {
                view.complete = true;
                view.next_id = view.next_id.max(payload.next_id);
                for draft in &payload.sessions {
                    match view
                        .sessions
                        .iter_mut()
                        .find(|session| session.id == draft.id)
                    {
                        Some(existing) => existing.clone_from(draft),
                        None => view.sessions.push(draft.clone()),
                    }
                }
            }
            // The owner only tracks the session list, which complete snapshots carry.
            let id = client.id;
            for client in clients.iter_mut().filter(|client| {
                client.id != id
                    && client.viewing(&workspace.name)
                    && (client.agent_open || client.agent && payload.complete)
            }) {
                client.respond(Response::Agent(AgentEvent::Draft(payload.clone())));
            }
        }
        Action::AgentRequest(payload) if agent => {
            let owner = clients
                .iter_mut()
                .find(|client| client.agent && !client.failed && client.viewing(&workspace.name));
            if let Some(owner) = owner {
                owner.respond(Response::Agent(AgentEvent::Request(payload)));
            } else {
                workspace.agent.pending.push(payload);
                if workspace.agent.starting.is_none() {
                    workspace.agent.starting = Some(Instant::now());
                    clients[index].respond(Response::Agent(AgentEvent::Start));
                }
            }
        }
        Action::AgentUpdate(patch) if agent => {
            let model = workspace.agent.models.entry(patch.session).or_default();
            patch.apply_messages(&mut model.messages)?;
            if patch.changes.is_some() {
                model.changes.clone_from(&patch.changes);
            }
            model.session = patch.session;
            model.busy = patch.busy;
            model.settings.clone_from(&patch.settings);
            model.changes_omitted = patch.changes_omitted;
            for client in agent_subscribers(clients, &workspace.name) {
                client.respond(Response::Agent(AgentEvent::Model(patch.clone())));
            }
        }
        Action::AgentRecover(recovery) if agent => {
            for client in agent_subscribers(clients, &workspace.name) {
                client.respond(Response::Agent(AgentEvent::Recovery(recovery.clone())));
            }
        }
        Action::AgentRemove(session) if agent => {
            workspace.agent.models.remove(&session);
        }
        _ => return Err("this frontend is read-only; attach again to take control".into()),
    }
    Ok(())
}

impl Workspace {
    fn pane_mut(&mut self, id: PaneId) -> Result<&mut Pane, &'static str> {
        self.panes.get_mut(&id).ok_or("pane does not exist")
    }

    fn new_tab_from(&mut self, pane: PaneId) -> Result<PaneId, Failure> {
        let directory = self
            .pane_mut(pane)?
            .terminal
            .current_directory()
            .map(Path::to_owned);
        Ok(self.new_tab(directory, None)?)
    }
}

/// Writes Agent input only while the terminal is still in the state the Agent observed.
fn agent_input(
    workspace: &mut Workspace,
    pane: PaneId,
    generation: u64,
    prompt: Option<u64>,
    data: Vec<u8>,
) -> Result<Option<u64>, Failure> {
    let pane = workspace.pane_mut(pane)?;
    let terminal = &mut pane.terminal;
    let core = &mut terminal.core;
    if core.input_generation() != generation {
        return Err("Terminal input changed; observe it again before sending input".into());
    }
    if core.shell_editing() {
        return Err("The shell already has pending input".into());
    }
    if prompt.is_some_and(|prompt| core.shell_prompt() != Some(prompt)) {
        return Err("The shell is not at an untouched prompt".into());
    }
    terminal.try_write(data)?;
    terminal.core.note_input();
    pane.dirty = true;
    Ok(prompt)
}

fn validate_point(core: &Core, point: Point) -> Result<(), &'static str> {
    if point.column >= core.columns()
        || i64::from(point.line) < -(core.history_size() as i64)
        || point.line >= core.screen_lines() as i32
    {
        Err("selection point is outside the pane")
    } else {
        Ok(())
    }
}
