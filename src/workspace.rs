//! A workspace owns its PTYs independently of any particular frontend.
pub use crate::agent_files::{AgentChange, FileOperation, FileResult};
use crate::context::ContextItem;
use crate::core::{Mode, Point, Scroll, SelectionType, Side, WindowSize};
pub use crate::history::{HistoryCursor, HistoryPage};
use crate::screen::Screen;
use crate::terminal::{INPUT_CAPACITY, Shell};
use crate::wire::Peer;
pub use crate::wire::Response;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::fd::{OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

mod server;
pub use server::run_server;

pub type PaneId = u64;
pub type TabId = u64;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Axis {
    LeftRight,
    TopBottom,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Direction {
    Left,
    Down,
    Up,
    Right,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rect {
    pub x: u16,
    pub y: u16,
    pub cols: u16,
    pub rows: u16,
}
impl Rect {
    pub fn contains(&self, x: u16, y: u16) -> bool {
        x >= self.x
            && y >= self.y
            && x < self.x.saturating_add(self.cols)
            && y < self.y.saturating_add(self.rows)
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CreateOptions {
    pub size: WindowSize,
    pub foreground: u32,
    pub background: u32,
    #[serde(with = "crate::wire::path::option")]
    pub directory: Option<PathBuf>,
    pub program: Option<Shell>,
    pub history_capacity: u64,
}
impl Default for CreateOptions {
    fn default() -> Self {
        let config = crate::config::Config::default();
        Self {
            size: WindowSize {
                num_cols: 80,
                num_lines: 24,
                cell_width: 0,
                cell_height: 0,
            },
            foreground: config.foreground,
            background: config.background,
            directory: None,
            program: None,
            history_capacity: config.history_limit_bytes,
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentMessage {
    pub turn: u64,
    pub role: String,
    pub text: String,
    pub id: Option<String>,
    pub tool: Option<AgentTool>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentTool {
    pub name: String,
    pub label: String,
    pub status: ToolStatus,
    pub elapsed_ms: Option<u64>,
    pub exit_code: Option<i32>,
    #[serde(skip, default = "Instant::now")]
    pub(crate) sampled_at: Instant,
}

impl AgentTool {
    pub(crate) fn elapsed(&self) -> Option<u64> {
        self.elapsed_ms.map(|ms| match self.status {
            ToolStatus::Running => ms + self.sampled_at.elapsed().as_millis() as u64,
            _ => ms,
        })
    }

    // Only durations cross the wire: the owner, daemon and frontend can have different clocks.
    pub(crate) fn sample(&mut self) {
        self.elapsed_ms = self.elapsed();
        self.sampled_at = Instant::now();
    }
}

pub use nextty_agent_core::ToolStatus;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentDraft {
    pub id: u64,
    pub input: String,
    pub basket: Vec<ContextItem>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentDrafts {
    pub next_id: u64,
    pub sessions: Vec<AgentDraft>,
    pub complete: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentSend {
    pub session: u64,
    pub rewind: Option<u64>,
    pub pane: PaneId,
    pub input: String,
    pub basket: Vec<ContextItem>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum AgentRequest {
    Send(AgentSend),
    Abort { session: u64 },
}

/// Sent once when a rewind or a send did not happen: by the owner, or by the daemon when the
/// owner never started. The turn distinguishes an inline edit from a composer draft.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentRecovery {
    pub session: u64,
    pub rewind: Option<u64>,
    pub input: String,
    pub basket: Vec<ContextItem>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentModelPatch {
    pub session: u64,
    pub busy: bool,
    pub settings: nextty_agent_core::ModelSettings,
    pub start: u32,
    pub prefix_bytes: u32,
    pub messages: Vec<AgentMessage>,
    pub changes: Option<Arc<Vec<AgentChange>>>,
    pub changes_omitted: u32,
}
impl AgentModelPatch {
    pub(crate) fn apply_messages(&self, messages: &mut Vec<AgentMessage>) -> io::Result<()> {
        let start = self.start as usize;
        let prefix = self.prefix_bytes as usize;
        if start > messages.len()
            || (prefix != 0
                && (self.messages.is_empty()
                    || messages
                        .get(start)
                        .is_none_or(|message| !message.text.is_char_boundary(prefix))))
        {
            return Err(io::Error::other("invalid Agent message patch"));
        }
        if prefix != 0 {
            let update = &self.messages[0];
            let message = &mut messages[start];
            message.text.truncate(prefix);
            message.text.push_str(&update.text);
            message.role.clone_from(&update.role);
            message.id.clone_from(&update.id);
            message.tool.clone_from(&update.tool);
            message.turn = update.turn;
        }
        let skip = usize::from(prefix != 0);
        messages.truncate(start + skip);
        messages.extend_from_slice(&self.messages[skip..]);
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum AgentEvent {
    Draft(AgentDrafts),
    Model(AgentModelPatch),
    Recovery(AgentRecovery),
    Request(AgentRequest),
    Start,
    Ready,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Action {
    ScreenRequest {
        request: u64,
        wait: bool,
    },
    AgentOpen,
    AgentView(AgentDrafts),
    AgentRequest(AgentRequest),
    AgentAttach {
        name: String,
    },
    AgentUpdate(AgentModelPatch),
    AgentRecover(AgentRecovery),
    AgentRemove(u64),
    Create {
        /// An empty name requests the lowest available nonnegative integer.
        name: String,
        options: CreateOptions,
    },
    Attach {
        name: String,
    },
    List,
    Input {
        pane: PaneId,
        #[serde(with = "crate::wire::bytes")]
        data: smallvec::SmallVec<[u8; 16]>,
    },
    AgentInput {
        pane: PaneId,
        request: u64,
        generation: u64,
        prompt: Option<u64>,
        #[serde(with = "crate::wire::bytes")]
        data: Vec<u8>,
    },
    AgentFile {
        pane: PaneId,
        request: u64,
        #[serde(with = "crate::wire::path")]
        path: PathBuf,
        operation: FileOperation,
    },
    AgentNewTab {
        pane: PaneId,
        request: u64,
    },
    Resize(WindowSize),
    Split {
        axis: Axis,
    },
    ResizeSplit {
        first: PaneId,
        second: PaneId,
        position: u16,
    },
    NewTab {
        pane: PaneId,
    },
    Focus(PaneId),
    Navigate(Direction),
    Tab(i32),
    ClosePane(PaneId),
    CloseTab(TabId),
    Scroll {
        pane: PaneId,
        scroll: Scroll,
    },
    SelectionStart {
        pane: PaneId,
        point: Point,
        side: Side,
        kind: SelectionType,
    },
    SelectionUpdate {
        pane: PaneId,
        point: Point,
        side: Side,
    },
    CopySelection {
        pane: PaneId,
        primary: bool,
    },
    PromptJump {
        pane: PaneId,
        previous: bool,
    },
    CopyBlock {
        pane: PaneId,
        block: u64,
    },
    ReadHistory {
        pane: PaneId,
        request: u64,
        block: Option<u64>,
        cursor: Option<HistoryCursor>,
        query: Option<String>,
    },
    Cancel {
        request: u64,
    },
    Search {
        pane: PaneId,
        request: u64,
        query: String,
    },
    SearchSelect {
        pane: PaneId,
        request: u64,
        index: u32,
    },
    SearchCancel {
        pane: PaneId,
        request: u64,
    },
    Terminate,
    TerminateName(String),
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WorkspaceInfo {
    pub name: String,
    pub tabs: usize,
    pub panes: usize,
    pub attached: usize,
}
/// Ordered by what a tab shows when its panes disagree.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum TabActivity {
    #[default]
    Idle,
    Finished,
    Failed,
    Unknown,
    Running,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TabView {
    pub id: TabId,
    pub title: String,
    pub activity: TabActivity,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaneView {
    pub id: PaneId,
    pub tab: TabId,
    pub rect: Rect,
    pub title: String,
    #[serde(with = "crate::wire::path::option")]
    pub cwd: Option<PathBuf>,
    pub process: Arc<crate::terminal::ProcessMetadata>,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub name: String,
    pub controller: bool,
    pub focused: PaneId,
    pub active_tab: TabId,
    pub tabs: Vec<TabView>,
    pub panes: Vec<PaneView>,
}

#[derive(Clone, Copy, Debug)]
pub struct SplitDrag {
    pub first: PaneId,
    pub second: PaneId,
    pub axis: Axis,
}
impl SplitDrag {
    pub fn action(self, column: u16, row: u16) -> Action {
        Action::ResizeSplit {
            first: self.first,
            second: self.second,
            position: match self.axis {
                Axis::LeftRight => column,
                Axis::TopBottom => row,
            },
        }
    }
}
impl Snapshot {
    pub(crate) fn pane(&self, id: PaneId) -> Option<&PaneView> {
        self.panes.iter().find(|pane| pane.id == id)
    }

    pub(crate) fn pane_at(&self, column: u16, row: u16) -> Option<&PaneView> {
        self.panes
            .iter()
            .find(|pane| pane.rect.contains(column, row))
    }

    pub(crate) fn focused_pane(&self) -> Option<&PaneView> {
        self.pane(self.focused)
    }

    pub fn divider_at(&self, column: u16, row: u16) -> Option<SplitDrag> {
        for first in &self.panes {
            for second in &self.panes {
                let a = first.rect;
                let b = second.rect;
                let axis = if column == a.x + a.cols
                    && b.x == column + 1
                    && row >= a.y.max(b.y)
                    && row < (a.y + a.rows).min(b.y + b.rows)
                {
                    Axis::LeftRight
                } else if row == a.y + a.rows
                    && b.y == row + 1
                    && column >= a.x.max(b.x)
                    && column < (a.x + a.cols).min(b.x + b.cols)
                {
                    Axis::TopBottom
                } else {
                    continue;
                };
                return Some(SplitDrag {
                    first: first.id,
                    second: second.id,
                    axis,
                });
            }
        }
        None
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum ClientEndpoint {
    Local(#[serde(with = "crate::wire::path")] PathBuf),
    Remote {
        #[serde(with = "crate::wire::bytes")]
        program: Vec<u8>,
        args: Vec<Vec<u8>>,
        target: String,
    },
}
pub struct Client {
    screen_pending: bool,
    screen_request: u64,
    screen_dirty: bool,
    endpoint: ClientEndpoint,
    agent_events: VecDeque<AgentEvent>,
    agent_delegate: bool,
    peer: Peer,
    snapshot: Option<Snapshot>,
    screens: HashMap<PaneId, Screen>,
    ssh: Option<Child>,
}
impl Client {
    #[cfg(feature = "ui-preview")]
    pub(crate) fn preview(snapshot: Snapshot) -> io::Result<(Self, UnixStream)> {
        let (socket, keepalive) = UnixStream::pair()?;
        let mut client = Self::new(
            Peer::new(socket)?,
            None,
            ClientEndpoint::Local(PathBuf::new()),
        );
        client.snapshot = Some(snapshot);
        Ok((client, keepalive))
    }

    fn new(peer: Peer, ssh: Option<Child>, endpoint: ClientEndpoint) -> Self {
        Self {
            peer,
            ssh,
            endpoint,
            screen_pending: false,
            screen_request: 0,
            screen_dirty: true,
            agent_events: VecDeque::new(),
            agent_delegate: false,
            snapshot: None,
            screens: HashMap::new(),
        }
    }

    pub fn connect(path: &Path) -> io::Result<Self> {
        Self::local(path, UnixStream::connect(path)?)
    }
    pub fn open_local(create: bool) -> io::Result<Self> {
        let path = socket_path()?;
        Self::local(&path, connect_local(&path, create)?)
    }
    fn local(path: &Path, stream: UnixStream) -> io::Result<Self> {
        Ok(Self::new(
            Peer::new(stream)?,
            None,
            ClientEndpoint::Local(path.to_path_buf()),
        ))
    }
    pub fn connect_remote(mut command: Command, target: String) -> io::Result<Self> {
        let endpoint = ClientEndpoint::Remote {
            program: command.get_program().as_bytes().to_vec(),
            args: command
                .get_args()
                .map(|arg| arg.as_bytes().to_vec())
                .collect(),
            target,
        };
        let (local, ssh) = UnixStream::pair()?;
        let peer = Peer::new(local)?;
        command.stdin(OwnedFd::from(ssh.try_clone()?));
        command.stdout(OwnedFd::from(ssh));
        let child = command.spawn()?;
        // Closes this process's copies of the child's ends, so the child's exit ends the stream.
        drop(command);
        let mut client = Self::new(peer, Some(child), endpoint);
        loop {
            match client.peer.hello() {
                Ok(Some(crate::wire::BRIDGE_VERSION)) => return Ok(client),
                Ok(Some(version)) => {
                    return Err(io::Error::other(format!(
                        "remote SSH bridge version {version} differs from {}; install matching nextty builds on both hosts",
                        crate::wire::BRIDGE_VERSION
                    )));
                }
                Ok(None) => (),
                Err(error) => return Err(client.ssh_error(error)),
            }
            crate::sys::poll(&mut [crate::sys::watch(client.fd(), libc::POLLIN)], -1)?;
        }
    }
    /// Names SSH's exit status when the transport died, which is the useful part of a read error.
    fn ssh_error(&mut self, error: io::Error) -> io::Error {
        if let Some(child) = &mut self.ssh
            && let Ok(Some(status)) = child.try_wait()
            && !status.success()
        {
            return io::Error::new(error.kind(), format!("SSH exited with {status}: {error}"));
        }
        error
    }
    pub fn is_remote(&self) -> bool {
        matches!(self.endpoint, ClientEndpoint::Remote { .. })
    }
    pub fn remote_target(&self) -> Option<&str> {
        match &self.endpoint {
            ClientEndpoint::Local(_) => None,
            ClientEndpoint::Remote { target, .. } => Some(target),
        }
    }
    pub(crate) fn fd(&self) -> RawFd {
        self.peer.fd()
    }
    pub fn send(&mut self, action: Action) -> io::Result<()> {
        let screen = !matches!(
            action,
            Action::ScreenRequest { .. }
                | Action::AgentOpen
                | Action::AgentView(_)
                | Action::AgentRequest(_)
                | Action::AgentUpdate(_)
                | Action::AgentRecover(_)
                | Action::AgentRemove(_)
                | Action::ReadHistory { .. }
                | Action::Cancel { .. }
                | Action::AgentFile { .. }
                | Action::AgentNewTab { .. }
                | Action::List
                | Action::CopyBlock { .. }
                | Action::CopySelection { .. }
        );
        match action {
            Action::Input { pane, data } => return self.send_input(pane, &data),
            // A rejected owner gets an error and exits, so it can count itself attached now.
            Action::AgentAttach { .. } => {
                self.agent_delegate = true;
                self.peer.send_action(&action)?;
            }
            action => self.peer.send_action(&action)?,
        }
        if screen {
            self.request_screen()?;
        }
        Ok(())
    }
    pub(crate) fn send_input(&mut self, pane: PaneId, data: &[u8]) -> io::Result<()> {
        // An older response may already be in flight; keep a fresh request
        // ahead of input, including chunks that PTY backpressure may block.
        self.send_screen_request(true)?;
        // Each chunk fits the pane's PTY input queue, which takes it whole or later.
        for chunk in data.chunks(INPUT_CAPACITY / 4) {
            let data = chunk.into();
            self.peer.send_action(&Action::Input { pane, data })?;
        }
        Ok(())
    }
    fn send_screen_request(&mut self, wait: bool) -> io::Result<()> {
        self.screen_pending = true;
        self.screen_request += 1;
        self.peer.send_action(&Action::ScreenRequest {
            request: self.screen_request,
            wait,
        })
    }
    pub fn request_screen(&mut self) -> io::Result<()> {
        if !self.screen_pending {
            self.send_screen_request(true)?;
        }
        Ok(())
    }
    pub fn refresh_screen(&mut self) -> io::Result<()> {
        self.screen_dirty = true;
        self.send_screen_request(false)
    }

    pub fn scroll_to(&mut self, pane: PaneId, offset: usize) -> io::Result<()> {
        // Live output must not skew the delta between these actions.
        self.peer.send_action(&Action::Scroll {
            pane,
            scroll: Scroll::Bottom,
        })?;
        if offset > 0 {
            self.peer.send_action(&Action::Scroll {
                pane,
                scroll: Scroll::Delta(offset as i32),
            })?;
        }
        Ok(())
    }
    pub fn flush(&mut self) -> io::Result<()> {
        self.peer.flush()
    }
    pub fn pollfd(&self) -> libc::pollfd {
        let writing = self.peer.pending();
        let events = libc::POLLIN | if writing { libc::POLLOUT } else { 0 };
        crate::sys::watch(self.fd(), events)
    }
    pub fn needs_poll(&self) -> bool {
        self.peer.buffered_action()
    }
    pub fn snapshot(&self) -> Option<&Snapshot> {
        self.snapshot.as_ref()
    }
    pub(crate) fn focused(&self) -> Option<PaneId> {
        self.snapshot.as_ref().map(|snapshot| snapshot.focused)
    }
    pub(crate) fn controller(&self) -> bool {
        self.snapshot
            .as_ref()
            .is_some_and(|snapshot| snapshot.controller)
    }
    pub(crate) fn mode(&self, pane: PaneId) -> Mode {
        self.screens
            .get(&pane)
            .map_or(Mode::default(), Screen::mode)
    }
    pub fn screens(&self) -> &HashMap<PaneId, Screen> {
        &self.screens
    }
    pub fn snapshot_and_screens_mut(
        &mut self,
    ) -> Option<(&Snapshot, &mut HashMap<PaneId, Screen>)> {
        Some((self.snapshot.as_ref()?, &mut self.screens))
    }

    pub fn poll(&mut self) -> io::Result<Vec<Response>> {
        let sent = self.peer.flush();
        // The peer may already have acknowledged an action before closing its socket.
        let responses = match self.peer.responses() {
            Ok(responses) if !responses.is_empty() => responses,
            result => sent.and(result).map_err(|error| self.ssh_error(error))?,
        };
        let mut events = Vec::new();
        for response in responses {
            let event = match response {
                Response::State(snapshot, updates, request) => {
                    for (id, update) in updates {
                        let screen = self.screens.entry(id).or_default();
                        if self.agent_delegate {
                            screen.observe(&update);
                        }
                        screen.apply(update);
                    }
                    if request == self.screen_request {
                        self.screen_pending = false;
                        self.screen_dirty = false;
                    }
                    if let Some(snapshot) = snapshot {
                        self.screens.retain(|id, _| snapshot.pane(*id).is_some());
                        self.snapshot = Some(snapshot);
                        Response::Layout
                    } else if matches!(events.last(), Some(Response::ScreenDirty)) {
                        continue;
                    } else {
                        Response::ScreenDirty
                    }
                }
                Response::ScreenDirty => {
                    self.screen_dirty = true;
                    continue;
                }
                Response::Agent(event) => {
                    self.agent_events.push_back(event);
                    continue;
                }
                Response::Detached => {
                    self.peer.cancel_output();
                    self.snapshot = None;
                    self.agent_delegate = false;
                    self.screens.clear();
                    Response::Detached
                }
                response => response,
            };
            events.push(event);
        }
        Ok(events)
    }

    pub(crate) fn screen_stale(&self) -> bool {
        self.screen_dirty
    }

    pub(crate) fn endpoint(&self) -> &ClientEndpoint {
        &self.endpoint
    }

    pub(crate) fn next_agent_event(&mut self) -> Option<AgentEvent> {
        self.agent_events.pop_front()
    }

    pub(crate) fn can_agent_input(&self) -> bool {
        self.agent_delegate || self.controller()
    }

    pub(crate) fn pane_screen(&self, pane: PaneId) -> io::Result<&Screen> {
        (self.screens.get(&pane))
            .ok_or_else(|| io::Error::other("Target terminal no longer exists"))
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        if let Some(child) = &mut self.ssh {
            // Dropping a frontend ends its SSH bridge, never the detached workspace server.
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

pub fn socket_path() -> io::Result<PathBuf> {
    let root = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(format!("/run/user/{}", unsafe { libc::geteuid() })));
    private_directory(&root)?;
    let directory = root.join("nextty");
    private_directory(&directory)?;
    Ok(directory.join(format!("server-v{}.sock", crate::wire::SERVER_VERSION)))
}
fn private_directory(path: &Path) -> io::Result<()> {
    let context =
        |error: io::Error| io::Error::new(error.kind(), format!("{}: {error}", path.display()));
    match fs::DirBuilder::new().mode(0o700).create(path) {
        Err(error) if error.kind() != io::ErrorKind::AlreadyExists => return Err(context(error)),
        _ => (),
    }
    let metadata = fs::symlink_metadata(path).map_err(context)?;
    if !metadata.is_dir()
        || metadata.uid() != unsafe { libc::geteuid() }
        || metadata.mode() & 0o077 != 0
    {
        return Err(io::Error::other(format!(
            "{} must be an owned private directory",
            path.display()
        )));
    }
    Ok(())
}
/// Opens a private file for appending.
fn private_file(path: PathBuf) -> io::Result<File> {
    OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
}
/// Starts a process that outlives the frontend: in its own session, logging to `log`, and from
/// `/` so it does not pin the directory the frontend started in.
pub(crate) fn spawn_detached(command: &mut Command, log: PathBuf) -> io::Result<Child> {
    command.current_dir("/").stderr(private_file(log)?);
    unsafe { command.pre_exec(|| crate::sys::check(libc::setsid()).map(drop)) };
    command.spawn()
}
pub(crate) fn connect_local(socket: &Path, create: bool) -> io::Result<UnixStream> {
    use std::io::Read;
    if !create {
        return UnixStream::connect(socket);
    }
    // Concurrent starts wait here, so only the first one starts a server.
    let lock = private_file(socket.with_extension("start.lock"))?;
    lock.lock()?;
    match UnixStream::connect(socket) {
        Ok(stream) => return Ok(stream),
        Err(e) => match e.kind() {
            io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused => (),
            _ => return Err(e),
        },
    }
    let log_path = socket.with_extension("log");
    let mut command = Command::new("/proc/self/exe");
    command
        .arg("--server")
        .arg(socket)
        .stdin(Stdio::null())
        .stdout(Stdio::piped());
    let mut child = spawn_detached(&mut command, log_path.clone())?;
    // The server writes one byte after binding. EOF before then means startup failed.
    if let Err(error) = child.stdout.take().unwrap().read_exact(&mut [0]) {
        if error.kind() != io::ErrorKind::UnexpectedEof {
            return Err(error);
        }
        return Err(io::Error::other(format!(
            "workspace server exited with {}; see {}",
            child.wait()?,
            log_path.display()
        )));
    }
    UnixStream::connect(socket)
}

#[cfg(test)]
mod tests;
