//! The daemon owns the PTYs, their event loop and each connection's pending work.
use super::*;
use crate::core::{Core, Event};
use crate::history::{HistoryBudget, HistoryCopy};
use crate::screen::{FrameState, Update};
use crate::search::SearchResult;
use crate::terminal::Terminal;
use crate::worker;
use std::io::{Seek, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::os::unix::net::UnixListener;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;

mod actions;
mod layout;
use layout::Node;

// Requests can outlive their workspace, so a new pane must not reuse its identity.
static NEXT_PANE: AtomicU64 = AtomicU64::new(1);

struct Tab {
    id: TabId,
    root: Node,
    focused: PaneId,
}
struct Pane {
    terminal: Terminal,
    activity: TabActivity,
    dirty: bool,
    size: WindowSize,
}
#[derive(Default)]
struct AgentState {
    /// When a frontend was asked to start an owner.
    starting: Option<Instant>,
    pending: Vec<AgentRequest>,
    view: Option<AgentDrafts>,
    models: HashMap<u64, AgentModelPatch>,
}
struct Workspace {
    agent: AgentState,
    name: String,
    foreground: u32,
    background: u32,
    size: WindowSize,
    tabs: Vec<Tab>,
    active: usize,
    panes: HashMap<PaneId, Pane>,
    controller: Option<u64>,
    budget: Arc<HistoryBudget>,
    /// The pane last told it has focus (mode 1004).
    reported_focus: PaneId,
    layout_dirty: bool,
}
impl Workspace {
    fn focused(&self) -> PaneId {
        self.tabs[self.active].focused
    }
    fn new_pane(
        &mut self,
        directory: Option<PathBuf>,
        program: Option<Shell>,
    ) -> io::Result<PaneId> {
        let id = NEXT_PANE.fetch_add(1, Ordering::Relaxed);
        let size = WindowSize {
            num_cols: self.size.num_cols,
            num_lines: self.size.num_lines - 1,
            ..self.size
        };
        let terminal = Terminal::new(
            program,
            directory,
            size,
            self.foreground,
            self.background,
            self.budget.clone(),
        )?;
        self.panes.insert(
            id,
            Pane {
                terminal,
                activity: TabActivity::Unknown,
                dirty: true,
                size,
            },
        );
        Ok(id)
    }
    fn new_tab(
        &mut self,
        directory: Option<PathBuf>,
        program: Option<Shell>,
    ) -> io::Result<PaneId> {
        let id = self.new_pane(directory, program)?;
        self.tabs.push(Tab {
            id,
            root: Node::Pane(id),
            focused: id,
        });
        self.layout_dirty = true;
        Ok(id)
    }
    /// Ends the panes' terminals and removes them, and their tabs when they were the tabs' last
    /// panes; the survivors are laid out again.
    fn close_panes(
        &mut self,
        ids: &[PaneId],
        clients: &mut [Connection],
        closing: &mut Vec<Terminal>,
    ) -> io::Result<()> {
        for &id in ids {
            for client in clients.iter_mut() {
                client.cancel_sources(|source| source.pane == id);
                client.search.take_if(|search| search.pane == id);
            }
            let active_tab = self.tabs[self.active].id;
            closing.extend(
                self.panes
                    .remove(&id)
                    .and_then(|pane| pane.terminal.shutdown()),
            );
            self.tabs.retain_mut(|tab| {
                if matches!(tab.root, Node::Pane(pane) if pane == id) {
                    return false;
                }
                if tab.root.remove_child(id) && tab.focused == id {
                    tab.focused = tab.root.first();
                }
                true
            });
            self.active = self
                .tabs
                .iter()
                .position(|tab| tab.id == active_tab)
                .unwrap_or(self.active)
                .min(self.tabs.len().saturating_sub(1));
        }
        if self.tabs.is_empty() {
            Ok(())
        } else {
            self.resize(self.size)
        }
    }
    /// Tells applications that track focus which pane lost it and which gained it.
    fn report_focus(&mut self) -> io::Result<()> {
        if self.reported_focus == self.focused() {
            return Ok(());
        }
        self.layout_dirty = true;
        let focused = self.focused();
        let previous = std::mem::replace(&mut self.reported_focus, focused);
        for (id, bytes) in [(previous, b"\x1b[O"), (focused, b"\x1b[I")] {
            if let Some(pane) = self.panes.get_mut(&id)
                && pane.terminal.core.mode().contains(Mode::FOCUS_IN_OUT)
            {
                pane.terminal.write(bytes)?;
            }
        }
        Ok(())
    }
}
/// Tells a worker thread to stop once the request that owns it is gone.
#[derive(Default)]
struct Cancel(Arc<AtomicBool>);
impl Drop for Cancel {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}
struct PaneSearch {
    pane: PaneId,
    request: u64,
    origin: Option<crate::core::SearchAnchor>,
    state: SearchState,
}
enum SearchState {
    Pending {
        receiver: mpsc::Receiver<io::Result<SearchResult>>,
        _cancel: Cancel,
    },
    Ready(SearchResult),
}
struct Pending<T> {
    source: RequestSource,
    receiver: mpsc::Receiver<io::Result<T>>,
}

struct RequestSource {
    request: u64,
    pane: PaneId,
    cancelled: Cancel,
}
struct FileJob {
    source: RequestSource,
    path: PathBuf,
    operation: FileOperation,
}

struct Connection {
    id: u64,
    peer: Peer,
    workspace: Option<String>,
    /// Request id and whether to wait for damage. A forced read samples every pane.
    screen_request: Option<(u64, bool)>,
    screen_dirty: bool,
    /// The Agent owner process.
    agent: bool,
    /// A frontend showing the Agent panel.
    agent_open: bool,
    size: WindowSize,
    frames: HashMap<PaneId, FrameState>,
    snapshot: Option<Snapshot>,
    send_layout: bool,
    failed: bool,
    copies: Vec<(bool, mpsc::Receiver<io::Result<HistoryCopy>>)>,
    /// One deferred action applies socket backpressure without blocking other peers.
    deferred: Option<Action>,
    /// Told `Detached`; waiting for the peer to close.
    ending: bool,
    reads: Vec<Pending<HistoryPage>>,
    search: Option<PaneSearch>,
    // Jobs run one at a time per connection, in request order.
    files: VecDeque<FileJob>,
    file: Option<Pending<FileResult>>,
}

impl Connection {
    fn new(id: u64, stream: UnixStream) -> io::Result<Self> {
        Ok(Self {
            id,
            peer: Peer::new(stream)?,
            workspace: None,
            screen_request: None,
            screen_dirty: true,
            agent: false,
            agent_open: false,
            size: CreateOptions::default().size,
            frames: HashMap::new(),
            snapshot: None,
            send_layout: false,
            failed: false,
            copies: Vec::new(),
            deferred: None,
            ending: false,
            reads: Vec::new(),
            search: None,
            files: VecDeque::new(),
            file: None,
        })
    }

    fn viewing(&self, workspace: &str) -> bool {
        self.workspace.as_deref() == Some(workspace)
    }

    fn workspace_of<'a>(
        &self,
        workspaces: &'a mut HashMap<String, Workspace>,
    ) -> Option<&'a mut Workspace> {
        workspaces.get_mut(self.workspace.as_ref()?)
    }

    fn leave(&mut self, workspaces: &mut HashMap<String, Workspace>) {
        if let Some(workspace) = self.workspace_of(workspaces) {
            self.close_search(workspace);
            if workspace.controller == Some(self.id) {
                workspace.controller = None;
                workspace.layout_dirty = true;
            }
        }
        self.workspace = None;
        self.agent_open = false;
    }

    fn close_search(&mut self, workspace: &mut Workspace) {
        if let Some(search) = self.search.take()
            && let Some(origin) = search.origin
            && let Some(pane) = workspace.panes.get_mut(&search.pane)
        {
            pane.terminal.core.restore_search(origin);
            pane.dirty = true;
        }
    }

    fn action_blocked(&self, action: &Action, workspaces: &HashMap<String, Workspace>) -> bool {
        let workspace = || {
            self.workspace
                .as_ref()
                .and_then(|name| workspaces.get(name))
        };
        match action {
            Action::Input { pane, data } if data.len() <= INPUT_CAPACITY => workspace()
                .filter(|workspace| workspace.controller == Some(self.id))
                .and_then(|workspace| workspace.panes.get(pane))
                .is_some_and(|pane| {
                    pane.terminal.input_pending_bytes() + data.len() > INPUT_CAPACITY
                }),
            Action::ReadHistory { .. }
            | Action::CopySelection { .. }
            | Action::CopyBlock { .. }
            | Action::Search { .. } => workspace().is_some_and(|w| w.budget.snapshots_full()),
            _ => false,
        }
    }

    fn finish(&mut self) {
        self.workspace = None;
        self.ending = true;
        self.deferred = None;
        self.reads.clear();
        self.copies.clear();
        self.search = None;
        self.file = None;
        self.files.clear();
        self.respond(Response::Detached);
    }

    fn fail(&mut self, error: io::Error) {
        eprintln!("workspace client {}: {error}", self.id);
        self.failed = true;
    }

    fn respond(&mut self, response: Response) {
        if let Err(error) = self.peer.send_response(response) {
            self.fail(error);
        }
    }

    fn cancel_sources(&self, matches: impl Fn(&RequestSource) -> bool) {
        for source in self
            .file
            .iter()
            .map(|job| &job.source)
            .chain(self.files.iter().map(|job| &job.source))
            .chain(self.reads.iter().map(|read| &read.source))
            .filter(|source| matches(source))
        {
            source.cancelled.0.store(true, Ordering::Relaxed);
        }
    }
}

/// Run in the hidden server process. No GUI or font libraries are needed here.
pub fn run_server(socket: &Path) -> io::Result<()> {
    let history_directory = crate::config::cache_directory()
        .ok_or_else(|| io::Error::other("HOME or XDG_CACHE_HOME is required for history"))?
        .join("history");
    let lock = private_file(socket.with_extension("lock"))?;
    lock.try_lock()?;
    // The lock shows that no server uses a socket left behind.
    if fs::symlink_metadata(socket).is_ok_and(|metadata| metadata.file_type().is_socket()) {
        fs::remove_file(socket)?;
    }
    fs::create_dir_all(&history_directory)?;
    fs::set_permissions(&history_directory, fs::Permissions::from_mode(0o700))?;
    let listener = UnixListener::bind(socket)?;
    fs::set_permissions(socket, fs::Permissions::from_mode(0o600))?;
    listener.set_nonblocking(true)?;
    let server = Server {
        history_root: history_directory,
        workspaces: HashMap::new(),
        clients: Vec::new(),
        closing: Vec::new(),
        served: false,
    };
    let result = server.run(listener);
    // Terminated panes drop their archives on the writer thread; let that finish before exit.
    crate::history::flush();
    result.and(fs::remove_file(socket))
}

fn terminate_workspace(
    workspace: Workspace,
    clients: &mut [Connection],
    closing: &mut Vec<Terminal>,
) {
    for client in clients {
        if client.viewing(&workspace.name) {
            client.finish();
        } else {
            client.cancel_sources(|source| workspace.panes.contains_key(&source.pane));
        }
    }
    closing.extend(
        workspace
            .panes
            .into_values()
            .filter_map(|pane| pane.terminal.shutdown()),
    );
}

fn agent_subscribers<'a>(
    clients: &'a mut [Connection],
    workspace: &'a str,
) -> impl Iterator<Item = &'a mut Connection> {
    clients
        .iter_mut()
        .filter(move |client| client.agent_open && client.viewing(workspace))
}

/// The Agent owner never attached: hand the queued requests back to the frontends.
fn expire_agent(workspace: &mut Workspace, clients: &mut [Connection]) {
    workspace.agent.starting = None;
    for request in std::mem::take(&mut workspace.agent.pending) {
        let (session, rewind, input, basket) = match request {
            AgentRequest::Send(send) => (send.session, send.rewind, send.input, send.basket),
            AgentRequest::Abort { session } => (session, None, String::new(), Vec::new()),
        };
        let recovery = AgentRecovery {
            session,
            rewind,
            input,
            basket,
        };
        for client in agent_subscribers(clients, &workspace.name) {
            client.respond(Response::Agent(AgentEvent::Recovery(recovery.clone())));
        }
    }
    for client in agent_subscribers(clients, &workspace.name) {
        client.respond(Response::Error(
            "Agent owner did not start; queued requests were returned".into(),
        ));
    }
}

const AGENT_START_TIMEOUT: Duration = Duration::from_secs(10);
pub(super) const MAX_PENDING_FILES: usize = 16;

struct Server {
    history_root: PathBuf,
    workspaces: HashMap<String, Workspace>,
    clients: Vec<Connection>,
    closing: Vec<Terminal>,
    // A socket probe can disconnect before the first real client arrives.
    served: bool,
}

impl Server {
    fn run(mut self, listener: UnixListener) -> io::Result<()> {
        let files = Arc::new(crate::sys::new()?);
        // The parent waits for this byte before using the listener.
        io::stdout().write_all(b"\n")?;
        let mut next_client = 1;
        let mut retry_accept = false;
        let mut fds = Vec::new();
        while !self.served
            || !self.workspaces.is_empty()
            || !self.clients.is_empty()
            || !self.closing.is_empty()
        {
            fds.clear();
            fds.push(crate::sys::watch(
                listener.as_raw_fd(),
                if retry_accept { 0 } else { libc::POLLIN },
            ));
            fds.push(crate::sys::watch(files.as_raw_fd(), libc::POLLIN));
            self.poll(&mut fds, if retry_accept { 100 } else { -1 })?;

            if fds[1].revents != 0 {
                crate::sys::consume_notification(files.as_raw_fd())?;
            }
            let (clients, terminals) = fds[2..].split_at(self.clients.len());
            // Keep batches short when multiple sources are ready. A focused pane
            // in another workspace can be just as busy as a background tab.
            let full_batch = terminals
                .iter()
                .filter(|fd| fd.revents & libc::POLLIN != 0)
                .nth(1)
                .is_none();
            let mut events = terminals.iter();
            // All closing panes get their grace period concurrently.
            self.closing.retain_mut(|terminal| {
                match terminal.step(0, events.next().unwrap().revents, false) {
                    Ok(step) => !step.done,
                    Err(error) => {
                        eprintln!("terminal close: {error}");
                        false
                    }
                }
            });
            for workspace in self.workspaces.values_mut() {
                workspace.advance(
                    &mut events,
                    &mut self.clients,
                    &mut self.closing,
                    full_batch,
                );
            }
            for (index, fd) in clients.iter().enumerate() {
                self.read_client(index, fd.revents);
            }
            // A pane exit and an explicit close both remove the last tab here.
            for (_, workspace) in self.workspaces.extract_if(|_, w| w.tabs.is_empty()) {
                terminate_workspace(workspace, &mut self.clients, &mut self.closing);
            }
            complete_requests(&mut self.clients, &files);
            self.present();
            retry_accept = false;
            if fds[0].revents & libc::POLLIN != 0 {
                loop {
                    match listener.accept() {
                        Ok((stream, _)) => match Connection::new(next_client, stream) {
                            Ok(client) => {
                                self.clients.push(client);
                                next_client += 1;
                            }
                            Err(error) => eprintln!("workspace client setup failed: {error}"),
                        },
                        Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                        Err(error) => {
                            eprintln!("workspace accept failed: {error}");
                            retry_accept = true;
                            break;
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// Append descriptors in consumption order. No collection changes during the wait.
    fn poll(&self, fds: &mut Vec<libc::pollfd>, mut timeout: i32) -> io::Result<()> {
        for client in &self.clients {
            if client.failed
                || !client.ending
                    && match &client.deferred {
                        Some(action) => !client.action_blocked(action, &self.workspaces),
                        None => client.peer.buffered_action(),
                    }
            {
                timeout = 0;
            }
            // Keep the fd even when only a hangup can unblock the connection.
            let mut events = 0;
            if client.deferred.is_none() && !client.ending {
                events |= libc::POLLIN;
            }
            if client.peer.pending() {
                events |= libc::POLLOUT;
            }
            fds.push(libc::pollfd {
                fd: client.peer.fd(),
                events,
                revents: 0,
            });
        }
        let mut deadline = None;
        let mut wake_at =
            |at: Instant| deadline = Some(deadline.map_or(at, |d: Instant| d.min(at)));
        for terminal in &self.closing {
            fds.push(terminal.pollfds()[1]);
            if let Some(at) = terminal.deadline() {
                wake_at(at);
            }
        }
        for workspace in self.workspaces.values() {
            fds.push(crate::sys::watch(workspace.budget.fd(), libc::POLLIN));
            if let Some(started) = workspace.agent.starting {
                wake_at(started + AGENT_START_TIMEOUT);
            }
            for pane in workspace.panes.values() {
                fds.extend(pane.terminal.pollfds());
                if let Some(at) = pane.terminal.deadline() {
                    wake_at(at);
                }
            }
        }
        if let Some(at) = deadline {
            timeout = crate::sys::timeout_until(timeout, at);
        }
        crate::sys::poll(fds, timeout)
    }

    fn read_client(&mut self, index: usize, revents: i16) {
        let client = &mut self.clients[index];
        if client.failed {
            return;
        }
        if revents & (libc::POLLERR | libc::POLLNVAL) != 0
            || revents & libc::POLLHUP != 0 && (client.deferred.is_some() || client.ending)
        {
            client.failed = true;
            return;
        }
        if client.ending
            || revents & (libc::POLLIN | libc::POLLHUP) == 0
                && client.deferred.is_none()
                && !client.peer.buffered_action()
        {
            return;
        }
        for _ in 0..256 {
            let client = &mut self.clients[index];
            let was_deferred = client.deferred.is_some();
            let action = match client.deferred.take() {
                Some(action) => action,
                None => match client.peer.next_action() {
                    Ok(Some(action)) => action,
                    Ok(None) => break,
                    Err(error) => {
                        client.fail(error);
                        break;
                    }
                },
            };
            self.served = true;
            if client.action_blocked(&action, &self.workspaces) {
                // Applied input changes the input generation, which viewers must see even
                // while the rest waits for the PTY.
                if !was_deferred
                    && let Action::Input { pane, .. } = &action
                    && let Some(workspace) = client.workspace_of(&mut self.workspaces)
                {
                    workspace.panes.get_mut(pane).unwrap().dirty = true;
                }
                client.deferred = Some(action);
                break;
            }
            if let Err(error) = self.apply_action(index, action) {
                self.clients[index].respond(Response::Error(error.to_string()));
            }
            let client = &self.clients[index];
            if client.failed || client.ending || !client.peer.buffered_action() {
                break;
            }
        }
    }

    fn present(&mut self) {
        let Self {
            clients,
            workspaces,
            ..
        } = self;
        clients.retain_mut(|client| {
            if client.failed {
                client.leave(workspaces);
            }
            !client.failed
        });
        for (name, workspace) in workspaces.iter_mut() {
            if (workspace.agent.starting)
                .is_some_and(|started| started.elapsed() >= AGENT_START_TIMEOUT)
            {
                expire_agent(workspace, clients);
            }
            if workspace.controller.is_none()
                && workspace.layout_dirty
                && let Some(controller) = clients
                    .iter()
                    .rev()
                    .find(|client| !client.agent && client.viewing(name))
            {
                workspace.controller = Some(controller.id);
                if let Err(error) = workspace.resize(controller.size) {
                    eprintln!("workspace {name}: resize failed: {error}");
                }
            }
            if let Err(error) = workspace.report_focus() {
                eprintln!("workspace {name}: focus report failed: {error}");
            }
            workspace.update_activity();
        }
        for client in clients.iter_mut().filter(|client| !client.failed) {
            if let Err(error) = client.flush(workspaces) {
                client.fail(error);
            }
        }
        for workspace in workspaces.values_mut() {
            workspace.layout_dirty = false;
            for pane in workspace.panes.values_mut() {
                pane.dirty = false;
                // A forced read can have sampled the pane mid synchronized update.
                pane.terminal.core.reset_damage();
            }
        }
    }
}

impl Workspace {
    fn advance(
        &mut self,
        events: &mut std::slice::Iter<'_, libc::pollfd>,
        clients: &mut [Connection],
        closing: &mut Vec<Terminal>,
        full_batch: bool,
    ) {
        let name = &self.name;
        let history = events.next().unwrap();
        // Drained before any pane looks for replies, so a later reply raises it again.
        if history.revents != 0
            && let Err(error) = crate::sys::consume_notification(history.fd)
        {
            eprintln!("workspace {name}: history notification: {error}");
        }
        let mut exited = Vec::new();
        for (id, pane) in &mut self.panes {
            let pty = events.next().unwrap().revents;
            let pidfd = events.next().unwrap().revents;
            if pty == 0
                && pidfd == 0
                && history.revents == 0
                && pane
                    .terminal
                    .deadline()
                    .is_none_or(|deadline| deadline > Instant::now())
            {
                continue;
            }
            let mut exit = match pane.terminal.step(pty, pidfd, full_batch) {
                Ok(step) => {
                    pane.dirty |= step.changed || step.process_changed;
                    self.layout_dirty |= step.process_changed;
                    step.done
                }
                Err(error) => {
                    eprintln!("workspace {name}: terminal step failed: {error}");
                    true
                }
            };
            for event in pane.terminal.core.take_events() {
                match event {
                    // Replies were written back while parsing.
                    Event::Write(_) => unreachable!(),
                    Event::Title(_) | Event::Directory => self.layout_dirty = true,
                    Event::Exit(_) => exit = true,
                    Event::Error(error) => {
                        eprintln!("workspace {name}: {error}");
                        exit = true;
                    }
                    Event::HistoryError(error) => {
                        eprintln!("workspace {name}: {error}");
                        for client in clients
                            .iter_mut()
                            .filter(|client| !client.agent && client.viewing(name))
                        {
                            client.respond(Response::Error(error.to_string()));
                        }
                        pane.dirty = true;
                    }
                    Event::ClipboardStore { primary, text } => {
                        let Some(controller) = clients
                            .iter_mut()
                            .find(|client| Some(client.id) == self.controller)
                        else {
                            continue;
                        };
                        // Streamed like a copy, so it may exceed a frame.
                        let file = crate::sys::memfd(c"nextty-osc52").and_then(|mut file| {
                            file.write_all(text.as_bytes())?;
                            file.rewind().map(|()| file)
                        });
                        match file {
                            Ok(file) => controller.respond(Response::Clipboard {
                                primary,
                                file,
                                incomplete: false,
                            }),
                            Err(error) => eprintln!("workspace {name}: OSC 52: {error}"),
                        }
                    }
                }
            }
            if exit {
                exited.push(*id);
            }
        }
        if !exited.is_empty()
            && let Err(error) = self.close_panes(&exited, clients, closing)
        {
            eprintln!("workspace {}: resize failed: {error}", self.name);
        }
    }
}

/// Answers the requests whose background work has finished and starts each connection's next
/// file job.
fn complete_requests(clients: &mut [Connection], files: &Arc<OwnedFd>) {
    let mut responses = Vec::new();
    for client in clients.iter_mut().filter(|client| !client.failed) {
        if let Some(job) = &client.file
            && let Some(result) = worker::result(&job.receiver)
        {
            let request = job.source.request;
            client.file = None;
            client.respond(Response::AgentFile {
                request,
                result: result.map_err(|error| error.to_string()),
            });
        }
        if client.file.is_none()
            && let Some(FileJob {
                source,
                path,
                operation,
            }) = client.files.pop_front()
        {
            let cancelled = source.cancelled.0.clone();
            let (sender, receiver) = mpsc::channel();
            worker::background(files.clone(), sender, move || {
                crate::agent_files::execute(path, operation, &cancelled)
            });
            client.file = Some(Pending { source, receiver });
        }
        client.copies.retain(|(primary, receiver)| {
            let Some(result) = worker::result(receiver) else {
                return true;
            };
            responses.push(match result {
                Ok(copy) => Response::Clipboard {
                    primary: *primary,
                    file: copy.file,
                    incomplete: copy.incomplete,
                },
                Err(error) => Response::Error(error.to_string()),
            });
            false
        });
        client.reads.retain(|read| {
            let result = if read.source.cancelled.0.load(Ordering::Relaxed) {
                Err("history source pane no longer exists".into())
            } else if let Some(result) = worker::result(&read.receiver) {
                result.map_err(|error| error.to_string())
            } else {
                return true;
            };
            responses.push(Response::History {
                request: read.source.request,
                result,
            });
            false
        });
        for response in responses.drain(..) {
            client.respond(response);
        }
        if let Some(search) = &mut client.search
            && let SearchState::Pending { receiver, .. } = &search.state
            && let Some(result) = worker::result(receiver)
        {
            let (pane, request) = (search.pane, search.request);
            let response = |count, truncated| Response::Search {
                pane,
                request,
                count,
                truncated,
            };
            match result {
                Ok(result) => {
                    let response = response(result.matches.len() as u32, result.truncated);
                    search.state = SearchState::Ready(result);
                    client.respond(response);
                }
                Err(error) => {
                    client.search = None;
                    client.respond(response(0, true));
                    client.respond(Response::Error(error.to_string()));
                }
            }
        }
    }
}

impl Connection {
    /// Keep damage per viewer until its next pull. The owner sees hidden panes, too.
    fn flush(&mut self, workspaces: &HashMap<String, Workspace>) -> io::Result<()> {
        // Clear earlier replies first. A pending copy can be overtaken between chunks.
        if self.peer.pending() {
            self.peer.flush()?;
        }
        let Some(workspace) = self
            .workspace
            .as_ref()
            .and_then(|name| workspaces.get(name))
        else {
            return Ok(());
        };
        let request = self.screen_request.filter(|_| self.peer.frame_ready());
        let forced = matches!(request, Some((_, false)));
        if workspace.layout_dirty || self.snapshot.is_none() {
            let snapshot = workspace.snapshot(self);
            if self.snapshot.as_ref() != Some(&snapshot) {
                self.frames.retain(|id, _| snapshot.pane(*id).is_some());
                self.snapshot = Some(snapshot);
                self.send_layout = true;
            }
        }
        let snapshot = self.snapshot.as_mut().unwrap();
        let mut changed = self.send_layout;
        for view in &mut snapshot.panes {
            let pane = &workspace.panes[&view.id];
            // An unchanged process can have a newer sample timestamp without layout damage.
            if forced && !Arc::ptr_eq(&view.process, pane.terminal.process_metadata()) {
                view.process = pane.terminal.process_metadata().clone();
                self.send_layout = true;
            }
            if pane.dirty {
                changed = true;
                if let Some(frame) = self.frames.get_mut(&view.id) {
                    frame.dirty = true;
                }
            }
        }
        if changed && !self.screen_dirty {
            self.screen_dirty = true;
            if self.agent && self.screen_request.is_none() {
                self.peer.send_response(Response::ScreenDirty)?;
                return self.peer.flush();
            }
        }
        let Some((request, _)) = request.filter(|_| forced || self.screen_dirty) else {
            return Ok(());
        };
        let mut updates = Vec::new();
        for pane in &snapshot.panes {
            let core = &workspace.panes[&pane.id].terminal.core;
            let previous = self.frames.get(&pane.id);
            if !self.agent && core.mode().contains(Mode::SYNC_UPDATE)
                || !forced && previous.is_some_and(|frame| !frame.dirty)
            {
                continue;
            }
            let update = if self.agent && core.display_offset() != 0 {
                Update::capture_live(core)
            } else {
                Update::capture_since(core, previous)
            };
            updates.push((pane.id, update));
            self.frames.insert(pane.id, FrameState::new(core));
        }
        self.peer
            .send_state(self.send_layout.then_some(snapshot), &updates, request)?;
        self.screen_request = None;
        self.screen_dirty = false;
        self.send_layout = false;
        self.peer.flush()
    }
}
