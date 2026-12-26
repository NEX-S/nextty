use crate::agent::panel::AgentPanel;
use crate::config::{Config, TabStyle};
use crate::core::{Flags, Mode, Point, Scroll, SelectionType, Side};
use crate::files::{FileFocus, FileNav};
use crate::input::{
    ALT, InputTarget, Key, KeyResult, LEFT, MIDDLE, PointerKind, RIGHT, keysym, mouse_bytes,
    symbol_char,
};
use crate::monitor::{Monitor, View};
use crate::panel::{
    ACCENT, DANGER, FAILED, Grid, INK, MIX_MUTED, MIX_POPUP, MIX_SOFT, MUTED, WARNING, diff_colors,
    mix_color, rect,
};
use crate::width::{fit_label, fit_middle, scalar_width, text_width};
use crate::workspace::{
    Action, Axis, Client, Direction, PaneId, Rect, Response, Snapshot, SplitDrag, TabActivity,
    TabId, TabView,
};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Lines one wheel notch scrolls.
pub(crate) const WHEEL_LINES: i32 = 3;
/// Repeat interval while a selection drag scrolls past a viewport edge.
pub(crate) const SELECT_SCROLL_INTERVAL: Duration = Duration::from_millis(30);
const DOUBLE_CLICK: Duration = Duration::from_millis(400);

pub(crate) const READ_ONLY: &str = "Attach again to take control · Alt+q detach";

/// A single cell in an existing split gutter, pointing into the input pane.
pub(crate) fn focus_mark(snapshot: &Snapshot) -> Option<(u16, u16, &'static str)> {
    if !snapshot.controller || snapshot.panes.len() < 2 {
        return None;
    }
    let r = snapshot.focused_pane()?.rect;
    let (x, y) = (r.x + r.cols / 2, r.y + r.rows / 2);
    Some(if r.x > 0 {
        (r.x - 1, y, "▸")
    } else if r.y > 1 {
        (x, r.y - 1, "▾")
    } else if snapshot.panes.iter().any(|p| p.rect.x > r.cols) {
        (r.cols, y, "◂")
    } else {
        (x, r.y + r.rows, "▴")
    })
}

/// The tab row's background, a little darker than the terminal's.
pub(crate) fn tab_row_color(config: &Config) -> u32 {
    mix_color(config.background, 0, 230)
}

/// One part of the tab bar for a frontend to draw on its first row.
pub(crate) enum TabPart<'a> {
    /// A tab's background, `width` cells from `x`.
    Tab {
        x: u16,
        width: u16,
        color: u32,
    },
    Text {
        x: u16,
        width: u16,
        text: &'a str,
        color: u32,
        background: u32,
    },
    Underline {
        x: u16,
        width: u16,
        color: u32,
    },
}

/// A part of the window. A pointer's cell is in its area's grid: the workspace view's for the
/// terminal, the monitor body's or the footer row's from their top left, else the window's.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Area {
    Tabs,
    Terminal,
    Files,
    Agent,
    /// The monitor's top edge, which resizes it.
    Divider,
    Monitor,
    Footer,
    /// Anywhere while a dialog or popup takes the pointer.
    Overlay,
}

#[derive(Clone, Copy)]
pub(crate) struct Pointer {
    pub kind: PointerKind,
    pub modifiers: u32,
    pub area: Area,
    pub column: u16,
    pub row: u16,
    /// The half of the cell under the pointer; without it, frontends press left and drag right.
    pub side: Side,
}

/// What a pointer event leaves to the frontend.
// Only the desktop frontend reads the selections and paste targets.
#[cfg_attr(not(feature = "gui"), expect(dead_code))]
pub(crate) enum Effect {
    None,
    Input(PaneId, Vec<u8>),
    Copy(String),
    /// Text for the primary selection, which only the desktop frontend keeps.
    Primary(String),
    /// A finished selection in this pane, likewise for the primary selection.
    Selected(PaneId),
    Paste(InputTarget, bool),
}

/// What a press on the panes keeps doing until its release.
enum Drag {
    Select(SelectionDrag),
    /// A split divider, with the column or row last sent.
    Split(SplitDrag, u16),
    /// The buttons, as bits by number, reported to the application in `pane`.
    Report {
        pane: PaneId,
        buttons: u8,
    },
}

#[derive(Clone, Copy)]
struct SelectionDrag {
    pane: PaneId,
    point: Point,
    side: Side,
    kind: SelectionType,
    /// Latest pointer cell in the workspace grid; rows outside the pane scroll.
    cell: (u16, u16),
    cell_side: Side,
    sent: (Point, Side),
    next_scroll: Option<Instant>,
}

/// Maps a workspace cell in `rect` to a content point at `offset`, clamped into the pane.
fn clamped_point(
    rect: Rect,
    columns: usize,
    (column, row): (u16, u16),
    side: Side,
    row_override: Option<u16>,
    offset: usize,
) -> (Point, Side) {
    let last = columns.saturating_sub(1);
    let (column, side) = match column.checked_sub(rect.x).map(usize::from) {
        None => (0, Side::Left),
        Some(column) if column > last => (last, Side::Right),
        Some(column) => (column, side),
    };
    let row = row_override
        .unwrap_or_else(|| row.clamp(rect.y, rect.y + rect.rows.saturating_sub(1)) - rect.y);
    let line = i32::from(row) - offset as i32;
    (Point { line, column }, side)
}

/// The pane and point at a workspace view cell, or in `captured`, clamped into it.
pub(crate) fn pane_point(
    client: &Client,
    column: u16,
    row: u16,
    side: Side,
    captured: Option<PaneId>,
) -> Option<(PaneId, Point, Side)> {
    let snapshot = client.snapshot()?;
    let pane = match captured {
        Some(id) => snapshot.pane(id)?,
        None => snapshot.pane_at(column, row)?,
    };
    let screen = client.screens().get(&pane.id)?;
    let (point, side) = clamped_point(
        pane.rect,
        screen.columns(),
        (column, row),
        side,
        None,
        screen.display_offset(),
    );
    Some((pane.id, point, side))
}

fn open_object(client: &Client, pane: PaneId, text: &str) -> io::Result<()> {
    let mut command = std::process::Command::new("xdg-open");
    command.arg(text);
    if !client.is_remote()
        && let Some(cwd) = client
            .snapshot()
            .and_then(|snapshot| snapshot.pane(pane))
            .and_then(|pane| pane.cwd.as_ref())
    {
        command.current_dir(cwd);
    }
    let mut child = command.spawn()?;
    crate::sys::task(move || {
        let _ = child.wait();
    })?;
    Ok(())
}

/// What Alt+c copies: the selection, else the latest command output.
fn copy_action(client: &Client, pane: PaneId) -> Option<Action> {
    let screen = client.screens().get(&pane)?;
    if screen.selection_range().is_some() {
        return Some(Action::CopySelection {
            pane,
            primary: false,
        });
    }
    screen
        .shell
        .blocks
        .iter()
        .rfind(|block| block.output.is_some())
        .map(|block| Action::CopyBlock {
            pane,
            block: block.id,
        })
}

pub(crate) fn cursor_bytes<T: AsMut<[u8]>>(mut bytes: T, mode: crate::core::Mode) -> T {
    if let [
        0x1b,
        prefix @ (b'[' | b'O'),
        b'A' | b'B' | b'C' | b'D' | b'H' | b'F',
    ] = bytes.as_mut()
    {
        *prefix = if mode.contains(crate::core::Mode::APP_CURSOR) {
            b'O'
        } else {
            b'['
        };
    }
    bytes
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TabHit {
    Select(usize),
    Close(TabId),
    New,
    Scroll(i32),
}

pub(crate) struct TabBar {
    tabs: TabLayout,
    /// First of the three cells around the new-tab button.
    plus: Option<u16>,
    /// First cell of each three-cell overflow arrow.
    overflow: [Option<u16>; 2],
}

type TabLayout = Vec<(usize, u16, u16)>;

/// Fit the active tab first, then include its neighbors.
fn tab_layout(snapshot: &Snapshot, available: u16) -> TabLayout {
    let tab_width = |tab: &TabView| text_width(&tab.title).clamp(1, 22) as u16 + 8;
    let active = snapshot
        .tabs
        .iter()
        .position(|tab| tab.id == snapshot.active_tab)
        .unwrap_or(0);
    let active_width = snapshot.tabs.get(active).map_or(9, tab_width);
    let mut start = active;
    let mut used = active_width.min(available);
    while start > 0 {
        let width = tab_width(&snapshot.tabs[start - 1]).min(available) + 1;
        if width > available - used {
            break;
        }
        used += width;
        start -= 1;
    }
    let mut x = 3;
    let mut layout = Vec::new();
    for (index, tab) in snapshot.tabs.iter().enumerate().skip(start) {
        let width = tab_width(tab).min((3 + available).saturating_sub(x));
        if width < 9 {
            break;
        }
        layout.push((index, x, width));
        x += width + 1;
    }
    layout
}

fn tab_bar(snapshot: &Snapshot, columns: u16) -> TabBar {
    // Leave three cells at each end for the prompt and the new-tab button.
    let available = columns
        .saturating_sub(6)
        .max(columns.saturating_sub(3).min(9));
    let mut tabs = tab_layout(snapshot, available);
    if tabs.len() < snapshot.tabs.len() {
        let arrows = available.saturating_sub(9).min(6);
        tabs = tab_layout(snapshot, available - arrows);
    }
    let end = tabs.last().map_or(3, |&(_, x, width)| x + width);
    let mut next = columns;
    let mut arrow = |hidden: bool| {
        if hidden && next.saturating_sub(end) >= 6 {
            next -= 3;
            Some(next)
        } else {
            None
        }
    };
    let right = arrow(
        tabs.last()
            .is_some_and(|tab| tab.0 + 1 < snapshot.tabs.len()),
    );
    let left = arrow(tabs.first().is_some_and(|tab| tab.0 > 0));
    TabBar {
        plus: (columns.saturating_sub(end) >= 3).then_some(end),
        tabs,
        overflow: [left, right],
    }
}

impl TabBar {
    fn at(&self, snapshot: &Snapshot, column: u16) -> Option<TabHit> {
        if let Some(&(index, x, width)) = self
            .tabs
            .iter()
            .find(|&&(_, x, width)| (x..x + width).contains(&column))
        {
            return Some(if column >= x + width - 4 && column < x + width - 1 {
                TabHit::Close(snapshot.tabs[index].id)
            } else {
                TabHit::Select(index)
            });
        }
        for (hit, direction) in self.overflow.iter().zip([-1, 1]) {
            if hit.is_some_and(|x| (x..x + 3).contains(&column)) {
                return Some(TabHit::Scroll(direction));
            }
        }
        self.plus
            .is_some_and(|plus| (plus..plus + 3).contains(&column))
            .then_some(TabHit::New)
    }
}

/// The output block shown on the screen row of `point`.
pub(crate) fn block_at(client: &Client, pane: PaneId, point: Point) -> Option<(PaneId, u64)> {
    let screen = client.screens().get(&pane)?;
    let row = (point.line + screen.display_offset() as i32) as usize;
    screen.row_output(row).map(|block| (pane, block.id))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PanelLayout {
    pub terminal_columns: u16,
    pub file_width: u16,
    pub agent_width: u16,
    pub document: bool,
}

/// Cell-grid workspace geometry shared by both frontends.
///
/// Workspace coordinates start at row one and columns relative to the terminal
/// grid. Methods map them to host-terminal cells and clip against the visible grid.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct WorkspaceLayout {
    pub canvas: Rect,
    pub panels: PanelLayout,
    pub files: Rect,
    pub preview: Rect,
    pub terminal: Rect,
    pub agent: Rect,
}

impl WorkspaceLayout {
    pub fn new(columns: u16, body_rows: u16, panels: PanelLayout) -> Self {
        let document_rows = crate::file_panel::document_rows(body_rows, panels.document);
        let terminal = rect(
            panels.file_width,
            1 + document_rows,
            panels.terminal_columns,
            body_rows - document_rows,
        );
        Self {
            canvas: rect(0, 1, columns, body_rows),
            panels,
            files: rect(0, 1, panels.file_width, body_rows),
            preview: rect(panels.file_width, 1, panels.terminal_columns, document_rows),
            terminal,
            agent: rect(
                columns.saturating_sub(panels.agent_width),
                1,
                panels.agent_width,
                body_rows,
            ),
        }
    }

    /// Maps a workspace cell to host-terminal coordinates.
    pub fn workspace_cell(self, column: u16, row: u16) -> Option<(u16, u16)> {
        let row = row.checked_sub(1)?;
        Some((
            self.terminal.x.checked_add(column)?,
            self.terminal.y.checked_add(row)?,
        ))
    }

    /// Maps a host cell in the terminal grid to workspace coordinates.
    pub fn terminal_cell(self, column: u16, row: u16) -> Option<(u16, u16)> {
        if !self.terminal.contains(column, row) {
            return None;
        }
        Some((
            column - self.terminal.x,
            (row - self.terminal.y).checked_add(1)?,
        ))
    }

    /// Maps a captured drag cell, leaving rows outside the terminal to scroll past its edge.
    pub fn terminal_cell_captured(self, column: u16, row: u16) -> Option<(u16, u16)> {
        if self.terminal.cols == 0 || self.terminal.rows == 0 {
            return None;
        }
        Some((
            column.saturating_sub(self.terminal.x),
            row.saturating_add(1).saturating_sub(self.terminal.y),
        ))
    }

    /// Clips a workspace rectangle to the visible terminal grid.
    pub fn project(self, area: Rect) -> Option<Rect> {
        let (x, y) = self.workspace_cell(area.x, area.y)?;
        let (x, y) = (u32::from(x), u32::from(y));
        let right = (x + u32::from(area.cols)).min(u32::from(self.terminal.x + self.terminal.cols));
        let bottom =
            (y + u32::from(area.rows)).min(u32::from(self.terminal.y + self.terminal.rows));
        let x = x.max(u32::from(self.terminal.x));
        let y = y.max(u32::from(self.terminal.y));
        if x >= right || y >= bottom {
            return None;
        }
        Some(rect(
            u16::try_from(x).ok()?,
            u16::try_from(y).ok()?,
            u16::try_from(right - x).ok()?,
            u16::try_from(bottom - y).ok()?,
        ))
    }

    pub fn pane_rect(self, pane: Rect) -> Option<Rect> {
        if pane.y == 0 {
            return None;
        }
        self.project(pane)
    }

    /// Whether the Agent panel occupies the whole workspace.
    pub fn agent_covers(self) -> bool {
        self.agent.cols != 0 && self.agent.cols >= self.canvas.cols
    }
}

#[derive(Clone, Copy)]
struct ClosePrompt {
    tab: TabId,
    selected: usize,
}

impl ClosePrompt {
    const LABELS: [&'static str; 2] = ["Cancel", "Close tab"];

    fn buttons(area: Rect) -> impl Iterator<Item = (Rect, &'static str)> {
        let count = Self::LABELS.len() as u16;
        Self::LABELS.into_iter().enumerate().map(move |(i, label)| {
            let i = i as u16;
            let button = if area.rows > 1 {
                let step = area.rows.div_ceil(count);
                rect(area.x, area.y + i * step, area.cols, 1)
            } else {
                let x = (area.cols + 2) * i / count;
                let end = (area.cols + 2) * (i + 1) / count;
                rect(area.x + x, area.y, (end - x).saturating_sub(2), 1)
            };
            (button, label)
        })
    }
}

fn scroll_document(symbol: u32, area: Rect, top: &mut usize, left: &mut usize) {
    let page = usize::from(area.rows.saturating_sub(2));
    match symbol {
        keysym::UP => *top = top.saturating_sub(1),
        keysym::DOWN => *top = top.saturating_add(1),
        keysym::PAGE_UP => *top = top.saturating_sub(page),
        keysym::PAGE_DOWN => *top = top.saturating_add(page),
        keysym::LEFT => *left = left.saturating_sub(4),
        keysym::RIGHT => *left = left.saturating_add(4),
        keysym::HOME => *top = 0,
        keysym::END => *top = usize::MAX,
        _ => (),
    }
}

pub(crate) struct Ui {
    pub status: Option<(String, Instant)>,
    pub focus: Focus,
    close_prompt: Option<ClosePrompt>,
    pub search: Search,
    pub agent: AgentPanel,
    pub resources: Monitor,
    monitor_return: Focus,
    pub files: Option<FileNav>,
    pub files_open: bool,
    pub diff: Option<crate::file_panel::RecordedDiff>,
    drag: Option<Drag>,
    /// The last press on the panes and how many quick presses there it ends.
    click: Option<(Instant, PaneId, Point, u8)>,
    // Where the last frame drew what the pointer can hit.
    tabs: Option<TabBar>,
    file_rects: (Rect, Rect),
    file_press: Option<(PathBuf, u16, u16)>,
    pub(crate) file_over_agent: bool,
    close_buttons: Rect,
}

impl Ui {
    /// Collapse views, not sessions. A full-width Agent overlays the existing terminal.
    pub fn panels(&self, columns: u16, preferred: Option<u16>) -> PanelLayout {
        const CENTER: u16 = 40;
        const MIN_AGENT: u16 = 32;
        let focus = if self.focus == Focus::Monitor {
            self.monitor_return
        } else {
            self.focus
        };
        let list = focus == Focus::Files
            && self
                .files
                .as_ref()
                .is_some_and(|f| f.focus() == FileFocus::List);
        if self.agent.open
            && columns < CENTER + MIN_AGENT
            && focus.is_agent()
            && self.diff.is_none()
        {
            return PanelLayout {
                terminal_columns: columns,
                file_width: 0,
                agent_width: if self.search.open { 0 } else { columns },
                document: false,
            };
        }
        let mut agent = if self.agent.open && columns >= CENTER + MIN_AGENT {
            preferred
                .unwrap_or_else(|| columns.saturating_sub(CENTER + MIN_AGENT).clamp(36, 80))
                .min(columns - CENTER)
        } else {
            0
        };
        let mut files = 0;
        if self.files_open {
            let width =
                crate::file_panel::sidebar_width(if agent == 0 { columns } else { columns / 2 });
            if columns - agent >= CENTER + width {
                files = width;
            } else if list {
                agent = 0;
                files = crate::file_panel::sidebar_width(columns)
                    .max(columns.saturating_sub(2).min(12));
            }
        }
        let mut terminal = columns - agent - files;
        if self
            .diff
            .as_ref()
            .is_some_and(|diff| diff.text_columns(terminal) < CENTER)
        {
            files = 0;
            agent = 0;
            terminal = columns;
        }
        PanelLayout {
            terminal_columns: terminal.max(2),
            file_width: files,
            agent_width: agent,
            document: self.file_preview_open(),
        }
    }

    pub fn uncover_focus(&mut self, monitor_covers: bool, diff_covers: bool) {
        if monitor_covers && self.resources.open && self.focus != Focus::Monitor {
            self.resources.toggle();
        }
        if diff_covers && (self.focus == Focus::Files || self.focus.is_agent()) {
            self.diff = None;
        }
    }

    pub fn new() -> io::Result<Self> {
        Ok(Self {
            status: None,
            focus: Focus::Terminal,
            close_prompt: None,
            search: Search::default(),
            agent: AgentPanel::default(),
            resources: Monitor::new()?,
            monitor_return: Focus::Terminal,
            files: None,
            files_open: false,
            diff: None,
            drag: None,
            click: None,
            tabs: None,
            file_rects: Default::default(),
            file_press: None,
            file_over_agent: false,
            close_buttons: Rect::default(),
        })
    }

    /// The area whose grid keeps the pointer whatever is under it.
    pub fn capture(&self) -> Option<Area> {
        let session = self.agent.active();
        if self.modal() || session.context.preview.is_some() {
            Some(Area::Overlay)
        } else if session.selecting() || self.agent.selecting_editor {
            Some(Area::Agent)
        } else {
            self.drag.as_ref().map(|_| Area::Terminal)
        }
    }

    /// Applies the pointer rules both frontends share.
    pub fn pointer(&mut self, client: &mut Client, pointer: Pointer) -> io::Result<Effect> {
        let Pointer {
            kind,
            area,
            column,
            row,
            ..
        } = pointer;
        if self.close_prompt.is_some() {
            if kind == PointerKind::Press(LEFT)
                && let Some(index) = ClosePrompt::buttons(self.close_buttons)
                    .position(|(button, _)| button.contains(column, row))
            {
                self.choose_close(client, index)?;
            }
            return Ok(Effect::None);
        }
        if self.file_press.is_some()
            && matches!(kind, PointerKind::Motion | PointerKind::Release(LEFT))
        {
            self.file_over_agent = kind == PointerKind::Motion
                && area == Area::Agent
                && self.agent.open
                && client.controller()
                && self
                    .file_press
                    .as_ref()
                    .is_some_and(|(path, _, _)| path.to_str().is_some());
            if kind == PointerKind::Release(LEFT) {
                let (path, x, y) = self.file_press.take().unwrap();
                if area == Area::Agent && self.agent.open && client.controller() {
                    if let Some(path) = path.to_str() {
                        let session = self.agent.active();
                        let model = session.prompt();
                        let at = model.selection().map_or(model.cursor, |range| range.start);
                        let space = if model.input[..at].ends_with(|c: char| !c.is_whitespace()) {
                            " "
                        } else {
                            ""
                        };
                        let path = if path.contains(|c: char| {
                            c.is_whitespace() || c.is_control() || matches!(c, '"' | '\\' | '\'')
                        }) {
                            serde_json::to_string(path)?
                        } else {
                            path.into()
                        };
                        if let Err(error) = self.agent.insert(
                            session.id,
                            session.rewind_turn(),
                            &format!("{space}@{path} "),
                        ) {
                            self.message(error);
                        }
                        self.focus = Focus::Editor;
                    } else {
                        self.message("Agent references require a UTF-8 path");
                    }
                } else if area == Area::Files && (x, y) == (column, row) && self.files_open {
                    let files = self.files.as_mut().unwrap();
                    if files.selected().is_some_and(|entry| entry.path == path) {
                        files.focus_preview()?;
                        self.diff = None;
                    }
                }
            }
            return Ok(Effect::None);
        }
        if matches!(kind, PointerKind::Press(_)) {
            self.file_press = None;
            self.file_over_agent = false;
        }
        match self.capture() {
            Some(Area::Terminal) => return self.pane_pointer(client, pointer),
            Some(_) => return Ok(self.agent_pointer(client, pointer)),
            None => (),
        }
        match (kind, area) {
            (PointerKind::Press(button), _) => return self.press(client, button, pointer),
            (PointerKind::Release(LEFT), _) => self.resources.dragging = false,
            (_, Area::Terminal) => return self.pane_pointer(client, pointer),
            (PointerKind::Wheel(_), Area::Agent) => return Ok(self.agent_pointer(client, pointer)),
            (PointerKind::Wheel(_), Area::Files) => self.file_pointer(kind, column, row)?,
            (PointerKind::Wheel(lines), Area::Divider | Area::Monitor | Area::Footer)
                if self.resources.open =>
            {
                let scroll = &mut self.resources.scroll;
                *scroll = scroll.saturating_add_signed(-(lines * WHEEL_LINES) as isize);
            }
            _ => (),
        }
        Ok(Effect::None)
    }

    /// A press focuses the region under it; the monitor's controls keep its focus.
    fn press(&mut self, client: &mut Client, button: u8, pointer: Pointer) -> io::Result<Effect> {
        let Pointer {
            area, column, row, ..
        } = pointer;
        if area != Area::Agent || self.agent.hit(column, row).is_none() {
            self.agent.active_mut().context.menu = false;
        }
        if button == LEFT && !matches!(area, Area::Divider | Area::Monitor | Area::Footer) {
            self.focus = Focus::Terminal;
            self.resources.searching = false;
            if area != Area::Agent {
                self.cancel_rewind();
            }
        }
        match area {
            Area::Terminal => return self.pane_pointer(client, pointer),
            Area::Agent => return Ok(self.agent_pointer(client, pointer)),
            Area::Tabs if button == LEFT && client.controller() => {
                let snapshot = client.snapshot().unwrap();
                if let Some(hit) = self.tabs.as_ref().and_then(|bar| bar.at(snapshot, column)) {
                    self.tab_click(client, hit)?;
                }
            }
            Area::Files => {
                self.focus = Focus::Files;
                self.file_pointer(pointer.kind, column, row)?;
            }
            Area::Divider if button == LEFT => self.monitor_drag(),
            Area::Monitor | Area::Footer => {
                if area == Area::Monitor && button == LEFT {
                    self.focus_monitor();
                }
                let action = self.resources.hit(area == Area::Footer, column, row);
                match (button, action) {
                    (LEFT, Some(action)) => self.monitor_action(action),
                    (MIDDLE, Some(action @ crate::monitor::Action::Search)) => {
                        self.monitor_action(action);
                        return Ok(Effect::Paste(InputTarget::Monitor, true));
                    }
                    _ => (),
                }
            }
            _ => (),
        }
        Ok(Effect::None)
    }

    /// Splits, selections, clicks, copies, pastes, mouse reports and the wheel on the panes.
    fn pane_pointer(&mut self, client: &mut Client, pointer: Pointer) -> io::Result<Effect> {
        let Pointer {
            kind,
            modifiers,
            column,
            row,
            side,
            ..
        } = pointer;
        let along = |split: SplitDrag| match split.axis {
            Axis::LeftRight => column,
            Axis::TopBottom => row,
        };
        let controller = client.controller();
        if let Some(Drag::Split(split, position)) = &mut self.drag
            && controller
        {
            match kind {
                PointerKind::Release(LEFT) => self.drag = None,
                PointerKind::Motion if along(*split) != *position => {
                    *position = along(*split);
                    client.send(split.action(column, row))?;
                }
                _ => (),
            }
            return Ok(Effect::None);
        }
        if kind == PointerKind::Press(LEFT)
            && controller
            && let Some(split) = client.snapshot().unwrap().divider_at(column, row)
        {
            self.drag = Some(Drag::Split(split, along(split)));
            return Ok(Effect::None);
        }
        let captured = match &self.drag {
            Some(Drag::Select(select)) => Some(select.pane),
            Some(Drag::Report { pane, .. }) => Some(*pane),
            _ => None,
        };
        let Some((pane, point, side)) = pane_point(client, column, row, side, captured) else {
            return Ok(Effect::None);
        };
        let screen = &client.screens()[&pane];
        let (mode, offset) = (screen.mode(), screen.display_offset());
        if kind == PointerKind::Press(RIGHT) {
            if screen.selection_range().is_some() {
                client.send(Action::CopySelection {
                    pane,
                    primary: false,
                })?;
                return Ok(Effect::None);
            }
            if let Some(object) = crate::context::object_at(screen, point) {
                return Ok(Effect::Copy(object.text));
            }
            if let Some((pane, block)) = block_at(client, pane, point) {
                client.send(Action::CopyBlock { pane, block })?;
                return Ok(Effect::None);
            }
        }
        if !controller {
            // A drag that lost control of the workspace ends.
            self.drag = None;
            return Ok(Effect::None);
        }
        // Alt keeps the pointer local while the application captures it.
        let reporting = mode.intersects(Mode::MOUSE_MODE) && modifiers & ALT == 0;
        let cell = (point.column, (point.line + offset as i32) as usize);
        let report = |button, release, count| {
            mouse_bytes(button, modifiers, cell, release, mode)
                .map_or(Effect::None, |data| Effect::Input(pane, data.repeat(count)))
        };
        let paste = InputTarget::Pane {
            pane,
            bracketed: mode.contains(Mode::BRACKETED_PASTE),
        };
        match kind {
            PointerKind::Press(button) => {
                if client.focused() != Some(pane) {
                    self.act(client, Action::Focus(pane))?;
                }
                if reporting && button != RIGHT {
                    let held = match self.drag {
                        Some(Drag::Report { buttons, .. }) => buttons,
                        _ => 0,
                    };
                    let buttons = held | 1 << button;
                    self.drag = Some(Drag::Report { pane, buttons });
                    return Ok(report(button, false, 1));
                }
                match button {
                    LEFT => self.select(client, pane, point, side, (column, row))?,
                    MIDDLE => return Ok(Effect::Paste(paste, true)),
                    _ => return Ok(Effect::Paste(paste, false)),
                }
            }
            PointerKind::Motion => match self.drag {
                Some(Drag::Select(mut select)) => {
                    select.cell = (column, row);
                    select.cell_side = side;
                    select.next_scroll = None;
                    self.drag = Some(Drag::Select(select));
                    self.sync_selection(client)?;
                }
                Some(Drag::Report { buttons, .. })
                    if reporting && mode.intersects(Mode::MOUSE_DRAG | Mode::MOUSE_MOTION) =>
                {
                    return Ok(report(32 + buttons.trailing_zeros() as u8, false, 1));
                }
                None if reporting && mode.contains(Mode::MOUSE_MOTION) => {
                    return Ok(report(32 + 3, false, 1));
                }
                _ => (),
            },
            PointerKind::Release(button) => match self.drag {
                Some(Drag::Select(select)) if button == LEFT => {
                    // The release comes where the last motion already moved the selection.
                    self.drag = None;
                    if select.kind != SelectionType::Simple
                        || (point, side) != (select.point, select.side)
                    {
                        return Ok(Effect::Selected(pane));
                    }
                }
                Some(Drag::Report { buttons, .. }) if buttons & 1 << button != 0 => {
                    let buttons = buttons & !(1 << button);
                    self.drag = (buttons != 0).then_some(Drag::Report { pane, buttons });
                    return Ok(report(button, true, 1));
                }
                _ => (),
            },
            PointerKind::Wheel(lines) => {
                let count = lines.unsigned_abs() as usize;
                if reporting {
                    return Ok(report(if lines > 0 { 64 } else { 65 }, false, count));
                }
                if mode.contains(Mode::ALT_SCREEN | Mode::ALTERNATE_SCROLL) && modifiers & ALT == 0
                {
                    let arrow = cursor_bytes(if lines > 0 { *b"\x1b[A" } else { *b"\x1b[B" }, mode);
                    let arrows = arrow.repeat(count * WHEEL_LINES as usize);
                    return Ok(Effect::Input(pane, arrows));
                }
                if let Some(Drag::Select(mut select)) = self.drag {
                    select.cell = (column, row);
                    select.cell_side = side;
                    self.drag = Some(Drag::Select(select));
                }
                let scroll = Scroll::Delta(lines * WHEEL_LINES);
                client.send(Action::Scroll { pane, scroll })?;
                self.scroll_selection(client, lines * WHEEL_LINES)?;
            }
        }
        Ok(Effect::None)
    }

    /// A left press on a pane: one starts a selection, two open the object under it or
    /// select a word, three select lines.
    fn select(
        &mut self,
        client: &mut Client,
        pane: PaneId,
        point: Point,
        side: Side,
        cell: (u16, u16),
    ) -> io::Result<()> {
        let now = Instant::now();
        let count = match self.click {
            Some((at, clicked, place, count))
                if (clicked, place) == (pane, point) && now.duration_since(at) < DOUBLE_CLICK =>
            {
                count % 3 + 1
            }
            _ => 1,
        };
        self.click = Some((now, pane, point, count));
        if count == 2
            && let Some(object) = crate::context::object_at(&client.screens()[&pane], point)
        {
            return open_object(client, pane, &object.text);
        }
        let kind = [
            SelectionType::Simple,
            SelectionType::Semantic,
            SelectionType::Lines,
        ][usize::from(count - 1)];
        self.drag = Some(Drag::Select(SelectionDrag {
            pane,
            point,
            side,
            kind,
            cell,
            cell_side: side,
            sent: (point, side),
            next_scroll: None,
        }));
        client.send(Action::SelectionStart {
            pane,
            point,
            side,
            kind,
        })
    }

    fn selection_target(
        &self,
        client: &Client,
        select: &SelectionDrag,
        row: Option<u16>,
        offset: usize,
    ) -> Option<(Point, Side)> {
        let rect = client.snapshot()?.pane(select.pane)?.rect;
        let columns = client.screens().get(&select.pane)?.columns();
        Some(clamped_point(
            rect,
            columns,
            select.cell,
            select.cell_side,
            row,
            offset,
        ))
    }

    /// Keeps a drag selection endpoint on its pointer cell after the view scrolls.
    fn sync_selection(&mut self, client: &mut Client) -> io::Result<bool> {
        let mut select = match &self.drag {
            Some(Drag::Select(select)) => *select,
            _ => return Ok(false),
        };
        let Some(offset) = client
            .screens()
            .get(&select.pane)
            .map(|s| s.display_offset())
        else {
            return Ok(false);
        };
        let Some((point, side)) = self.selection_target(client, &select, None, offset) else {
            return Ok(false);
        };
        if select.sent == (point, side) {
            return Ok(false);
        }
        client.send(Action::SelectionUpdate {
            pane: select.pane,
            point,
            side,
        })?;
        select.sent = (point, side);
        self.drag = Some(Drag::Select(select));
        Ok(true)
    }

    /// Keeps a selection endpoint at the dragged edge after a wheel scroll.
    fn scroll_selection(&mut self, client: &mut Client, delta: i32) -> io::Result<bool> {
        let mut select = match &self.drag {
            Some(Drag::Select(select)) => *select,
            _ => return Ok(false),
        };
        let Some(screen) = client.screens().get(&select.pane) else {
            return Ok(false);
        };
        let offset = screen
            .display_offset()
            .saturating_add_signed(delta as isize)
            .min(screen.history_size());
        let Some((point, side)) = self.selection_target(client, &select, None, offset) else {
            return Ok(false);
        };
        if select.sent == (point, side) {
            return Ok(false);
        }
        client.send(Action::SelectionUpdate {
            pane: select.pane,
            point,
            side,
        })?;
        select.sent = (point, side);
        select.next_scroll = None;
        self.drag = Some(Drag::Select(select));
        Ok(true)
    }

    /// Scrolls and extends a terminal selection dragged beyond the pane's rows.
    fn selection_tick(&mut self, client: &mut Client, now: Instant) -> io::Result<bool> {
        let mut select = match &self.drag {
            Some(Drag::Select(select)) => *select,
            _ => return Ok(false),
        };
        let Some(screen) = client.screens().get(&select.pane) else {
            return Ok(false);
        };
        let Some(rect) = client
            .snapshot()
            .and_then(|s| s.pane(select.pane))
            .map(|p| p.rect)
        else {
            return Ok(false);
        };
        let (offset, history, columns) = (
            screen.display_offset(),
            screen.history_size(),
            screen.columns(),
        );
        let edge = if select.cell.1 < rect.y {
            Some((1, 0))
        } else if select.cell.1 >= rect.y.saturating_add(rect.rows) {
            Some((-1, rect.rows.saturating_sub(1)))
        } else {
            None
        };
        let Some((delta, edge_row)) = edge else {
            if select.next_scroll.take().is_some() {
                self.drag = Some(Drag::Select(select));
            }
            return self.sync_selection(client);
        };
        let next_offset = if delta > 0 {
            (offset + 1).min(history)
        } else {
            offset.saturating_sub(1)
        };
        if next_offset == offset {
            if select.next_scroll.take().is_some() {
                self.drag = Some(Drag::Select(select));
            }
            return self.sync_selection(client);
        }
        if let Some(due) = select.next_scroll
            && now < due
        {
            return Ok(false);
        }
        let (point, side) = clamped_point(
            rect,
            columns,
            select.cell,
            select.cell_side,
            Some(edge_row),
            next_offset,
        );
        client.send(Action::Scroll {
            pane: select.pane,
            scroll: Scroll::Delta(delta),
        })?;
        client.send(Action::SelectionUpdate {
            pane: select.pane,
            point,
            side,
        })?;
        select.sent = (point, side);
        select.next_scroll = Some(now + SELECT_SCROLL_INTERVAL);
        self.drag = Some(Drag::Select(select));
        Ok(true)
    }

    /// Whether typed keys go to the file browser instead of the terminal.
    pub(crate) fn browsing_files(&self) -> bool {
        self.files_open && self.focus == Focus::Files
    }

    /// Whether typed keys go to the terminal rather than a dialog, panel or search.
    pub fn terminal_input(&self) -> bool {
        self.close_prompt.is_none() && self.input_target().is_none()
    }

    pub fn file_preview_open(&self) -> bool {
        self.diff.is_some()
            || self.files_open
                && self
                    .files
                    .as_ref()
                    .is_some_and(|files| files.preview_path.is_some())
    }

    /// A popup that takes every key and click until dismissed.
    pub fn modal(&self) -> bool {
        self.close_prompt.is_some() || self.agent_picker_open()
    }

    /// The panel that receives typed input, in order of precedence; `None` is the terminal.
    pub fn input_target(&self) -> Option<InputTarget> {
        let session = self.agent.active();
        let agent = InputTarget::Agent(session.id, session.rewind_turn());
        if session.context.preview.is_some() || self.agent_picker_open() {
            Some(agent)
        } else if self.search.open {
            Some(InputTarget::Search)
        } else if self.resources.open && self.focus == Focus::Monitor {
            Some(InputTarget::Monitor)
        } else if self.agent.open && self.focus.is_agent() {
            Some(agent)
        } else if self.focus == Focus::Diff {
            Some(InputTarget::Diff)
        } else if self.browsing_files() {
            let files = self.files.as_ref()?;
            Some(InputTarget::Files(files.focus(), files.preview_generation))
        } else {
            None
        }
    }

    pub fn paste_target(&self) -> Option<InputTarget> {
        match self.input_target()? {
            InputTarget::Diff | InputTarget::Files(FileFocus::Preview, _) => None,
            InputTarget::Monitor if !self.resources.searching => None,
            InputTarget::Agent(..) if self.focus != Focus::Editor => None,
            target => Some(target),
        }
    }

    pub fn text_target(&self) -> Option<InputTarget> {
        self.paste_target().filter(|target| {
            !matches!(target, InputTarget::Files(FileFocus::List, _))
                || self.files.as_ref().is_some_and(FileNav::is_search)
        })
    }

    pub fn key(&mut self, client: &mut Client, key: Key<'_>) -> io::Result<KeyResult> {
        if key.modifiers & crate::input::SUPER != 0 {
            return Ok(KeyResult::Handled);
        }
        let (control, shift, paste) = (key.control(), key.shift(), key.paste());

        if let Some(prompt) = &mut self.close_prompt {
            let count = ClosePrompt::LABELS.len();
            let (previous, next) = if self.close_buttons.rows > 1 {
                (keysym::UP, keysym::DOWN)
            } else {
                (keysym::LEFT, keysym::RIGHT)
            };
            match key.symbol {
                keysym::ESCAPE => self.close_prompt = None,
                key if key == previous
                    || key == keysym::LEFT_TAB
                    || key == keysym::TAB && shift =>
                {
                    prompt.selected = (prompt.selected + count - 1) % count
                }
                key if key == next || key == keysym::TAB => {
                    prompt.selected = (prompt.selected + 1) % count
                }
                keysym::RETURN | keysym::KP_ENTER => {
                    let index = prompt.selected;
                    self.choose_close(client, index)?;
                }
                _ => (),
            }
            return Ok(KeyResult::Handled);
        }
        match self.input_target() {
            Some(InputTarget::Agent(..)) => return Ok(self.agent_key_input(client, &key)),
            Some(InputTarget::Search) => {
                if paste {
                    return Ok(KeyResult::Paste);
                }
                self.search.key(client, key.symbol, shift, control)?;
                if !control && !key.text.is_empty() {
                    self.search.edit(client, key.text)?;
                }
                return Ok(KeyResult::Handled);
            }
            Some(InputTarget::Monitor) => {
                if paste && self.resources.searching {
                    return Ok(KeyResult::Paste);
                }
                let symbol = if key.symbol == keysym::TAB && shift {
                    keysym::LEFT_TAB
                } else {
                    key.symbol
                };
                self.resources.key(symbol, key.text, control);
                if !self.resources.open {
                    self.focus_monitor();
                }
                return Ok(KeyResult::Handled);
            }
            _ => self.cancel_rewind(),
        }
        if self.focus == Focus::Diff
            && let Some(diff) = &mut self.diff
        {
            if key.symbol == keysym::ESCAPE {
                self.close_agent_diff();
            } else {
                scroll_document(key.symbol, self.file_rects.1, &mut diff.top, &mut diff.left);
            }
            return Ok(KeyResult::Handled);
        }
        if self.browsing_files() {
            return self.file_key(client, &key);
        }
        Ok(KeyResult::Unhandled)
    }

    fn file_key(&mut self, client: &mut Client, key: &Key<'_>) -> io::Result<KeyResult> {
        let files = self.files.as_mut().unwrap();
        let preview = files.focus() == FileFocus::Preview;
        let typing = files.is_search() && !preview;
        // Unless a query is being typed, h/j/k/l move like the arrow keys and / starts a query.
        let symbol = match symbol_char(key.symbol).filter(|_| !typing) {
            Some('h') => keysym::LEFT,
            Some('j') => keysym::DOWN,
            Some('k') => keysym::UP,
            Some('l') => keysym::RIGHT,
            Some('/') if !preview => {
                files.start_search();
                return Ok(KeyResult::Handled);
            }
            _ => key.symbol,
        };
        if preview {
            match symbol {
                keysym::ESCAPE => files.close_preview(),
                keysym::TAB | keysym::LEFT_TAB => files.focus_list(),
                _ => scroll_document(
                    symbol,
                    self.file_rects.1,
                    &mut files.preview.top,
                    &mut files.preview.left,
                ),
            }
            return Ok(KeyResult::Handled);
        }
        if key.paste() {
            return Ok(KeyResult::Paste);
        }
        match symbol {
            keysym::TAB | keysym::LEFT_TAB => {
                if files.preview_path.is_some() {
                    files.focus_document();
                } else {
                    files.focus_preview()?;
                }
                self.diff = None;
            }
            keysym::ESCAPE if typing => files.stop_search(),
            keysym::ESCAPE => {
                self.files_open = false;
                self.focus = Focus::Terminal;
            }
            keysym::BACKSPACE | keysym::LEFT | keysym::HOME | keysym::END | keysym::DELETE
                if typing =>
            {
                files.key_query(symbol, key.control())
            }
            keysym::BACKSPACE | keysym::LEFT => files.parent(),
            keysym::UP => files.move_selection(-1),
            keysym::DOWN => files.move_selection(1),
            keysym::RETURN | keysym::KP_ENTER if key.shift() => {
                if !client.controller() {
                    self.message(READ_ONLY);
                } else if let Some(entry) = files.selected()
                    && let Some(pane) = client.focused()
                {
                    if let Some(path) = entry
                        .path
                        .to_str()
                        .filter(|s| !s.chars().any(char::is_control))
                    {
                        let data = format!("'{}'", path.replace('\'', "'\\''")).into_bytes();
                        client.send_input(pane, &data)?;
                        self.focus = Focus::Terminal;
                    } else {
                        self.message("Cannot insert this path into the terminal");
                    }
                }
            }
            keysym::RIGHT | keysym::RETURN | keysym::KP_ENTER => {
                if !files.enter_selected() {
                    files.focus_preview()?;
                    self.diff = None;
                }
            }
            _ if typing && key.control() => files.key_query(symbol, true),
            _ if typing && !key.text.is_empty() => files.insert_query(key.text),
            _ => (),
        }
        Ok(KeyResult::Handled)
    }

    fn choose_close(&mut self, client: &mut Client, index: usize) -> io::Result<()> {
        let prompt = self.close_prompt.take().unwrap();
        if index == 1 {
            self.act(client, Action::CloseTab(prompt.tab))?;
        }
        Ok(())
    }

    /// Sends a navigation action after dismissing what it would leave stale.
    pub fn act(&mut self, client: &mut Client, action: Action) -> io::Result<()> {
        if matches!(
            action,
            Action::Split { .. }
                | Action::NewTab { .. }
                | Action::Focus(_)
                | Action::Navigate(_)
                | Action::Tab(_)
                | Action::ClosePane(_)
                | Action::CloseTab(_)
        ) {
            self.search.close(client)?;
            self.focus = Focus::Terminal;
            self.cancel_rewind();
            if !matches!(action, Action::Focus(_)) {
                self.files_open = false;
            }
        }
        client.send(action)
    }

    /// Runs an Alt shortcut shared by both frontends; false when `key` is not one.
    pub fn alt(&mut self, client: &mut Client, key: char, panels: PanelLayout) -> io::Result<bool> {
        let Some(snapshot) = client.snapshot() else {
            return Ok(false);
        };
        let (pane, controller) = (snapshot.focused, snapshot.controller);
        let split = |axis| Some(Action::Split { axis });
        let navigate = |direction| Some(Action::Navigate(direction));
        let action = match key {
            '/' if self.search.open => return self.search.close(client).map(|()| true),
            '/' => return self.search.begin(client, pane).map(|()| true),
            'a' | 'f' | 'm' => None,
            'c' => copy_action(client, pane),
            's' => split(Axis::TopBottom),
            'v' => split(Axis::LeftRight),
            'h' => navigate(Direction::Left),
            'j' => navigate(Direction::Down),
            'k' => navigate(Direction::Up),
            'l' => navigate(Direction::Right),
            ',' => Some(Action::Tab(-1)),
            '.' => Some(Action::Tab(1)),
            '\r' | '\n' => Some(Action::NewTab { pane }),
            'p' | 'n' => Some(Action::PromptJump {
                pane,
                previous: key == 'p',
            }),
            _ => return Ok(false),
        };
        self.search.close(client)?;
        if matches!(key, 'a' | 'f') {
            let diff = self.diff.take().is_some();
            if key == 'a' && self.agent.open && (diff || panels.agent_width == 0) {
                self.focus = Focus::Editor;
                return Ok(true);
            }
            if key == 'f' && self.files_open && (diff || panels.file_width == 0) {
                self.files.as_mut().unwrap().focus_list();
                self.focus = Focus::Files;
                return Ok(true);
            }
        }
        match (key, action) {
            ('a', _) => self.toggle_agent(),
            ('f', _) => self.toggle_files(client)?,
            ('m', _) => {
                self.agent.active_mut().context.menu = false;
                self.resources.toggle();
                self.focus_monitor();
            }
            (_, None) => self.message("No command output to copy"),
            (key, Some(action)) => {
                self.focus = Focus::Terminal;
                if controller || key == 'c' {
                    self.act(client, action)?;
                } else {
                    self.message(READ_ONLY);
                }
            }
        }
        Ok(true)
    }

    pub(crate) fn show_agent_diff(&mut self, index: usize, all: bool) {
        let session = self.agent.active();
        if let Some(diff) =
            crate::file_panel::RecordedDiff::new(session.id, &session.model.changes, index, all)
        {
            self.diff = Some(diff);
            self.focus = Focus::Diff;
        }
    }

    fn close_agent_diff(&mut self) {
        let source = self.diff.take().and_then(|diff| {
            let session = self.agent.active();
            diff.source(session.id, &session.model.changes)
        });
        self.focus = if self.agent.open {
            if let Some(action) = source {
                self.agent.keyboard = action;
                self.agent.reveal_diff_source(action);
                Focus::Controls
            } else {
                Focus::Editor
            }
        } else if self.files_open {
            Focus::Files
        } else {
            Focus::Terminal
        };
    }

    pub fn file_grids(
        &mut self,
        list: Rect,
        preview: Rect,
        preedit: &str,
        config: &Config,
    ) -> impl Iterator<Item = Grid> + use<> {
        self.file_rects = (list, preview);
        let focused = self.browsing_files() && !self.modal() && !self.search.open;
        let mut tree = None;
        let mut document = self.diff.as_mut().map(|diff| diff.grid(preview, config));
        if self.files_open
            && let Some(files) = &mut self.files
        {
            if document.is_none() && files.preview_path.is_some() && preview.rows > 0 {
                document = Some(crate::file_panel::preview(
                    files,
                    preview,
                    focused && files.focus() == FileFocus::Preview,
                    config,
                ));
            }
            if list.cols > 0 {
                tree = Some(crate::file_panel::list(
                    files,
                    list,
                    preedit,
                    focused && files.focus() == FileFocus::List,
                    config,
                ));
            }
        }
        [tree, document].into_iter().flatten()
    }

    fn file_pointer(&mut self, kind: PointerKind, column: u16, row: u16) -> io::Result<()> {
        let (list, preview) = self.file_rects;
        if let Some(diff) = &mut self.diff
            && preview.contains(column, row)
        {
            match kind {
                PointerKind::Press(LEFT)
                    if row == preview.y && column + 1 == preview.x + preview.cols =>
                {
                    self.close_agent_diff()
                }
                PointerKind::Press(_) => self.focus = Focus::Diff,
                PointerKind::Wheel(lines) => {
                    diff.top = diff
                        .top
                        .saturating_add_signed(-(lines * WHEEL_LINES) as isize)
                }
                _ => (),
            }
            return Ok(());
        }
        let Some(files) = &mut self.files else {
            return Ok(());
        };
        let document = preview.contains(column, row) && files.preview_path.is_some();
        match kind {
            PointerKind::Press(LEFT) if document => {
                if row == preview.y && column + 1 == preview.x + preview.cols {
                    files.close_preview();
                } else {
                    files.focus_document();
                }
            }
            PointerKind::Press(LEFT) => {
                files.focus_list();
                let layout = crate::file_panel::Layout::new(list, files);
                if let Some(index) = layout.entry_at(files, column, row) {
                    files.move_selection(index as isize - files.selection() as isize);
                    if !files.enter_selected() {
                        self.file_press =
                            Some((files.selected().unwrap().path.clone(), column, row));
                    }
                }
            }
            PointerKind::Wheel(lines) => {
                let delta = -(lines * WHEEL_LINES) as isize;
                if document {
                    files.preview.top = files.preview.top.saturating_add_signed(delta);
                } else {
                    files.move_selection(delta);
                }
            }
            _ => (),
        }
        Ok(())
    }

    pub fn toggle_files(&mut self, client: &Client) -> io::Result<()> {
        if client.is_remote() {
            self.message("Files are unavailable in remote sessions");
        } else if self.files_open {
            self.files_open = false;
            self.focus = Focus::Terminal;
        } else if let Some(directory) = client
            .snapshot()
            .and_then(Snapshot::focused_pane)
            .and_then(|pane| pane.cwd.clone())
        {
            match &mut self.files {
                Some(files) => files.set_directory(directory)?,
                None => self.files = Some(FileNav::new(directory)?),
            }
            self.files_open = true;
            self.focus = Focus::Files;
        } else {
            self.message("Active pane working directory is unavailable");
        }
        Ok(())
    }

    pub fn tab_click(&mut self, client: &mut Client, hit: TabHit) -> io::Result<()> {
        let snapshot = client.snapshot().unwrap();
        let action = match hit {
            TabHit::Close(id) => {
                let tab = snapshot.tabs.iter().find(|tab| tab.id == id).unwrap();
                if !self.request_close_tab(tab) {
                    return Ok(());
                }
                Action::CloseTab(id)
            }
            TabHit::Select(index) => {
                let active = snapshot
                    .tabs
                    .iter()
                    .position(|tab| tab.id == snapshot.active_tab)
                    .unwrap();
                Action::Tab(index as i32 - active as i32)
            }
            TabHit::New => Action::NewTab {
                pane: snapshot.focused,
            },
            TabHit::Scroll(direction) => Action::Tab(direction),
        };
        self.act(client, action)
    }

    fn monitor_drag(&mut self) {
        self.resources.dragging = true;
        self.focus_monitor();
    }

    fn monitor_action(&mut self, action: crate::monitor::Action) {
        self.resources.action(action);
        self.focus_monitor();
    }

    fn focus_monitor(&mut self) {
        if self.resources.open {
            if self.focus != Focus::Monitor {
                self.monitor_return = self.focus;
                self.focus = Focus::Monitor;
            }
        } else if self.focus == Focus::Monitor {
            self.focus = match self.monitor_return {
                Focus::Files if !self.files_open => Focus::Terminal,
                Focus::Diff if self.diff.is_none() => Focus::Terminal,
                f if f.is_agent() && !self.agent.open => Focus::Terminal,
                f => f,
            };
        }
    }

    pub fn paste(
        &mut self,
        client: &mut Client,
        target: InputTarget,
        text: &str,
    ) -> io::Result<()> {
        match target {
            InputTarget::Search => self.search.edit(client, text)?,
            InputTarget::Monitor => self.resources.insert_query(text),
            InputTarget::Files(FileFocus::List, _) => {
                if self.modal() || self.paste_target() != Some(target) {
                    self.message("File view changed; paste canceled");
                } else {
                    self.files.as_mut().unwrap().insert_query(text);
                }
            }
            InputTarget::Agent(id, turn) => {
                if let Err(error) = self.agent.insert(id, turn, text) {
                    self.message(error);
                }
            }
            InputTarget::Files(FileFocus::Preview, _) | InputTarget::Diff => (),
            InputTarget::Pane { .. } => unreachable!("terminal paste remains raw frontend input"),
        }
        Ok(())
    }

    pub fn fds(&self) -> impl Iterator<Item = libc::pollfd> {
        [
            self.resources.stats.fd(),
            self.files
                .as_ref()
                .filter(|_| self.files_open)
                .map_or(-1, FileNav::fd),
            self.agent.layout_fd(),
        ]
        .map(|fd| crate::sys::watch(fd, libc::POLLIN))
        .into_iter()
    }

    pub fn deadline(&self) -> Option<Instant> {
        [
            self.status.as_ref().map(|(_, until)| *until),
            self.resources.stats.deadline(),
            self.agent.clock_tick.filter(|_| self.agent.open),
            self.agent.selection_scroll_deadline(),
            match &self.drag {
                Some(Drag::Select(select)) => select.next_scroll,
                _ => None,
            },
        ]
        .into_iter()
        .flatten()
        .min()
    }

    /// Polls everything the frontend's event loop waits on besides the workspace; returns
    /// whether to redraw.
    pub fn service(
        &mut self,
        client: &mut Client,
        config: &Config,
        fds: &[libc::pollfd],
    ) -> io::Result<bool> {
        let agent = self.poll_agent(client, config)?;
        let ready = |fd| {
            fds.iter()
                .any(|source| source.fd == fd && source.revents != 0)
        };
        let layout = ready(self.agent.layout_fd()) && self.agent.poll_layout()?;
        let expired = self
            .status
            .take_if(|(_, until)| Instant::now() >= *until)
            .is_some();
        let now = Instant::now();
        let tick = self.agent.clock_tick.take_if(|at| now >= *at).is_some();
        let scrolled = self.agent.scroll_selection(now);
        let dragged = self.selection_tick(client, now)?;
        let mut changed =
            ((agent || tick) && self.agent.open) | layout | expired | scrolled | dragged;
        if let Some(snapshot) = client.snapshot() {
            let directory = if client.is_remote() {
                Some(Path::new("/"))
            } else {
                snapshot.focused_pane().and_then(|pane| pane.cwd.as_deref())
            };
            changed |= self.resources.stats.refresh(
                directory,
                self.resources.open,
                ready(self.resources.stats.fd()),
            )?;
        }
        if self.files_open
            && let Some(files) = &mut self.files
            && ready(files.fd())
        {
            changed |= files.poll()?;
        }
        Ok(changed)
    }

    /// Whether `tab` may close at once; otherwise this asks for confirmation first.
    pub fn request_close_tab(&mut self, tab: &TabView) -> bool {
        let confirm = matches!(tab.activity, TabActivity::Running | TabActivity::Unknown);
        if confirm {
            self.close_prompt = Some(ClosePrompt {
                tab: tab.id,
                selected: 0,
            });
        }
        !confirm
    }

    pub fn message(&mut self, message: impl Into<String>) {
        self.status = Some((message.into(), Instant::now() + Duration::from_secs(4)));
    }

    fn footer_location(&self, client: &Client) -> (String, Option<String>) {
        let Some(directory) = client
            .snapshot()
            .and_then(Snapshot::focused_pane)
            .and_then(|pane| pane.cwd.as_deref())
        else {
            return (String::new(), None);
        };
        if client.is_remote() {
            return (directory.display().to_string(), None);
        }
        let directory = if let Some(relative) = std::env::var_os("HOME")
            .as_deref()
            .and_then(|home| directory.strip_prefix(home).ok())
        {
            Path::new("~").join(relative).display().to_string()
        } else {
            directory.display().to_string()
        };
        (directory, self.resources.stats.branch().map(str::to_owned))
    }

    fn footer_context(&self, client: &Client) -> (String, &'static str) {
        let mut detail = String::new();
        let mut hint = "";
        match self.input_target() {
            _ if self.close_prompt.is_some() => (),
            Some(InputTarget::Search) => hint = "Esc Back",
            Some(InputTarget::Agent(..)) if self.agent.active().context.preview.is_some() => {
                hint = "Esc Back";
            }
            Some(InputTarget::Agent(..)) => {
                if client.can_agent_input() || self.focus != Focus::Editor {
                    hint = self.agent_hint();
                }
            }
            Some(InputTarget::Diff) => {
                if let Some(diff) = &self.diff {
                    detail = diff.path.display().to_string();
                }
                hint = "Esc Back";
            }
            Some(InputTarget::Files(focus, _)) => {
                let files = self.files.as_ref().unwrap();
                let path = if focus == FileFocus::Preview {
                    hint = "Esc Back";
                    files.preview_path.as_deref()
                } else {
                    files.selected().map(|e| e.path.as_path())
                };
                if let Some(path) = path {
                    detail = path
                        .strip_prefix(files.directory())
                        .unwrap_or(path)
                        .display()
                        .to_string();
                }
            }
            _ => (),
        }
        (detail, hint)
    }

    /// Identity and access survive transient notices and take priority over controls.
    pub fn footer(&mut self, client: &Client, columns: u16, pointer: Option<u16>) -> View {
        let (directory, branch) = self.footer_location(client);
        let dir_width = text_width(&directory);
        let branch_width = branch.as_deref().map_or(0, |name| 3 + text_width(name));
        let location_width = (dir_width + branch_width).min(24) as u16;
        let min_location = location_width.min(16);
        let (detail, hint) = self.footer_context(client);
        let width = columns.saturating_sub(2);
        let processes = self.resources.showing_processes();
        let local = client.is_remote() && self.resources.open;
        // Keep the toggle, process filter and local-source label reachable even with a long SSH host.
        let controls =
            4 + u16::from(local) * 6 + u16::from(processes) * crate::monitor::MIN_FILTER_WIDTH;
        let width = if local {
            width.saturating_sub(controls + 1).max(width.min(10))
        } else {
            width
        };
        let mut identity = String::new();
        let read_only = !client.controller();
        if let Some(host) = client.remote_target() {
            let reserve = if read_only { 10 } else { 6 };
            let room = width.saturating_sub(reserve);
            let budget = room.saturating_sub(min_location).max(room.min(8));
            if budget > 0 {
                identity = format!("SSH {}  ", fit_middle(host, budget));
            }
        }
        if read_only {
            identity.push_str("RO  ");
        }
        let identity = fit_label(identity.trim_end(), width);
        let used = text_width(&identity) as u16;
        let x = if used == 0 { 1 } else { used.saturating_add(3) };
        let notice = self.status.as_ref().map(|(msg, _)| msg.as_str());
        let detail = notice.unwrap_or(&detail);
        let room = columns.saturating_sub(x);
        let available = if notice.is_some() {
            room.min(controls)
        } else if self.resources.open && !processes {
            room
        } else {
            let reserve =
                location_width + text_width(detail).min(16) as u16 + text_width(hint) as u16 + 2;
            room.saturating_sub(reserve).max(room.min(controls))
        };
        let mut view = self
            .resources
            .footer(columns, available, client.is_remote(), pointer);
        let mut end = view.texts.iter().map(|t| t.x).min().unwrap_or(columns);
        view.text(
            1,
            0,
            used,
            identity,
            if read_only { WARNING } else { ACCENT },
        );
        let reserved = min_location.min(end.saturating_sub(x) / 2);
        let detail_start = x.saturating_add(reserved + 2);
        let budget = end.saturating_sub(detail_start);
        let hint = if text_width(hint) > usize::from(budget) {
            hint.rsplit_once(" · ").map_or(hint, |(_, short)| short)
        } else {
            hint
        };
        let hint_len = text_width(hint) as u16;
        if hint_len > 0 && hint_len <= budget && notice.is_none() {
            end -= hint_len + 1;
            view.text(end, 0, hint_len, hint, MUTED);
        }
        if !detail.is_empty() && end > detail_start {
            let label = fit_middle(detail, end - detail_start);
            let width = text_width(&label) as u16;
            let color = if notice.is_some() { INK } else { MUTED };
            end -= width + 1;
            view.text(end, 0, width, label, color);
        }
        let remaining = end.saturating_sub(x).saturating_sub(1);
        if let Some(branch) = branch
            && remaining >= 5
        {
            // Clip the two names separately so a long path never hides the branch marker.
            let room = usize::from(remaining);
            let left = room
                .saturating_sub(branch_width)
                .max(dir_width.min((room - 3) / 2)) as u16;
            let path = fit_middle(&directory, left);
            let name = fit_middle(&branch, remaining - left - 3);
            view.text(x, 0, remaining, format!("{path} 󱐋 {name}"), MUTED);
        } else if remaining > 0 && !directory.is_empty() {
            view.text(x, 0, remaining, fit_middle(&directory, remaining), MUTED);
        }
        view
    }

    /// Applies a daemon response both frontends handle alike; the others come back.
    pub fn respond(
        &mut self,
        client: &mut Client,
        response: Response,
    ) -> io::Result<Option<Response>> {
        match response {
            Response::Layout => self.search.observe(client)?,
            Response::Error(error) => self.message(error),
            Response::Search {
                pane,
                request,
                count,
                truncated,
            } => {
                let count = count as usize;
                self.search
                    .result(client, pane, request, count, truncated)?;
            }
            response => return Ok(Some(response)),
        }
        Ok(None)
    }

    /// The close dialog, if open, centered in a window of `columns` by `rows` cells.
    pub fn close_dialog(
        &mut self,
        columns: u16,
        rows: u16,
        pointer: Option<(u16, u16)>,
        config: &Config,
    ) -> Option<Grid> {
        let prompt = self.close_prompt?;
        let labels = ClosePrompt::LABELS;
        let count = labels.len() as u16;
        let longest = labels.iter().map(|label| text_width(label)).max().unwrap() as u16;
        // A space on each side of a label and two columns between buttons.
        let row_width = (longest + 4) * count - 2;
        let available = columns.saturating_sub(4);
        let (width, lines) = if available >= row_width + 6 || rows < count {
            (available.min(row_width.max(40)), 1)
        } else {
            let spaced = 2 * count - 1;
            let lines = if rows >= spaced + 5 { spaced } else { count };
            (available.min(32), lines)
        };
        let cols = (width + 6).min(columns);
        let height = rows.min(lines + 5);
        let area = rect((columns - cols) / 2, (rows - height) / 2, cols, height);
        let x = area.x + (cols - width) / 2;
        let y = area.y + height.saturating_sub(lines + 1);
        self.close_buttons = rect(x, y, width, lines);

        let foreground = config.foreground;
        let background = mix_color(foreground, config.background, MIX_POPUP);
        let muted = mix_color(foreground, background, MIX_MUTED);
        let (accent, danger) = diff_colors(foreground);
        let mut grid = Grid::new(area, foreground, background);
        if area.y + 1 < y {
            grid.flags = Flags::BOLD;
            grid.text(x, area.y + 1, width, "Close tab?", foreground, background);
            grid.flags = Flags::default();
        }
        if area.y + 2 < y {
            grid.text(
                x,
                area.y + 2,
                width,
                &fit_middle("Processes will stop.", width),
                muted,
                background,
            );
        }
        for (index, (button, label)) in ClosePrompt::buttons(self.close_buttons).enumerate() {
            let destructive = index + 1 == labels.len();
            let hover = pointer.is_some_and(|(x, y)| button.contains(x, y));
            let (color, fill) = if prompt.selected == index {
                (config.background, if destructive { danger } else { accent })
            } else {
                let weight = if hover { 52 } else { MIX_SOFT };
                let color = if destructive { danger } else { foreground };
                (color, mix_color(foreground, background, weight))
            };
            let label = if button.cols < longest {
                label.split(' ').next().unwrap()
            } else {
                label
            };
            let label = format!("{label:^width$}", width = button.cols as usize);
            grid.text(button.x, button.y, button.cols, &label, color, fill);
        }
        Some(grid)
    }

    /// Lays out the tab bar for clicks and has `draw` draw its parts, lit under `pointer`.
    pub fn paint_tabs(
        &mut self,
        snapshot: &Snapshot,
        columns: u16,
        pointer: Option<u16>,
        config: &Config,
        mut draw: impl FnMut(TabPart<'_>),
    ) {
        let bar = tab_bar(snapshot, columns);
        let hit = pointer.and_then(|column| bar.at(snapshot, column));
        let row = tab_row_color(config);
        let text = |x, width, text, color, background| TabPart::Text {
            x,
            width,
            text,
            color,
            background,
        };
        let underline = |x, width, color| TabPart::Underline { x, width, color };
        draw(text(1, 1, "›", MUTED, row));
        for &(index, x, width) in &bar.tabs {
            let tab = &snapshot.tabs[index];
            let active = tab.id == snapshot.active_tab;
            let close = hit == Some(TabHit::Close(tab.id));
            let color = if active {
                config.background
            } else {
                mix_color(config.background, 0, 204)
            };
            let title = if active || close || hit == Some(TabHit::Select(index)) {
                config.foreground
            } else {
                MUTED
            };
            draw(TabPart::Tab { x, width, color });
            let ink = match tab.activity {
                TabActivity::Running => WARNING,
                TabActivity::Failed => FAILED,
                TabActivity::Finished | TabActivity::Idle | TabActivity::Unknown => ACCENT,
            };
            draw(text(x + 2, 1, "•", ink, color));
            draw(TabPart::Text {
                x: x + 4,
                width: width - 8,
                text: &tab.title,
                color: title,
                background: color,
            });
            let close_color = if close { DANGER } else { MUTED };
            draw(text(x + width - 3, 1, "×", close_color, color));
            if close {
                draw(underline(x + width - 3, 1, DANGER));
            }
            if active && config.tab_style == TabStyle::Flat {
                draw(underline(x, width, ACCENT));
            }
        }
        if let Some(plus) = bar.plus {
            let hovered = hit == Some(TabHit::New);
            let color = if hovered { ACCENT } else { MUTED };
            draw(text(plus + 1, 1, "+", color, row));
            if hovered {
                draw(underline(plus + 1, 1, color));
            }
        }
        for (arrow, (direction, label)) in bar.overflow.into_iter().zip([(-1, "‹"), (1, "›")]) {
            if let Some(x) = arrow {
                let hovered = hit == Some(TabHit::Scroll(direction));
                draw(text(
                    x + 1,
                    1,
                    label,
                    if hovered { INK } else { MUTED },
                    row,
                ));
                if hovered {
                    draw(underline(x + 1, 1, INK));
                }
            }
        }
        self.tabs = Some(bar);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Focus {
    Terminal,
    Editor,
    Output,
    Controls,
    Monitor,
    Files,
    Diff,
}

impl Focus {
    pub fn is_agent(self) -> bool {
        matches!(self, Self::Editor | Self::Output | Self::Controls)
    }
}

#[derive(Default)]
pub(crate) struct TextField {
    pub text: String,
    pub cursor: usize,
}

impl TextField {
    /// A search glyph and the text with a caret at the cursor, after `preedit`, scrolled to keep
    /// the caret within `columns`; returns it and the caret's column.
    pub fn label(&self, preedit: &str, columns: usize) -> (String, usize) {
        let before = [&self.text[..self.cursor], preedit].concat();
        let budget = columns.saturating_sub(3);
        let mut width = 0;
        let kept: usize = before
            .chars()
            .rev()
            .take_while(|&ch| {
                let next = width + usize::from(scalar_width(ch));
                let fits = next <= budget;
                if fits {
                    width = next;
                }
                fits
            })
            .map(char::len_utf8)
            .sum();
        let after = fit_label(&self.text[self.cursor..], (budget - width) as u16);
        let label = format!("⌕ {}▏{after}", &before[before.len() - kept..]);
        (label, 2 + width)
    }

    pub fn insert(&mut self, text: &str) -> bool {
        let text: String = text.chars().filter(|ch| !ch.is_control()).collect();
        if text.is_empty() {
            return false;
        }
        self.text.insert_str(self.cursor, &text);
        self.cursor += text.len();
        true
    }

    pub fn key(&mut self, symbol: u32, control: bool) -> bool {
        let before = self.text.floor_char_boundary(self.cursor.saturating_sub(1));
        let after = self.text.ceil_char_boundary(self.cursor + 1);
        let letter = symbol_char(symbol).filter(|_| control);
        let range = match (symbol, letter.map(|ch| ch.to_ascii_lowercase())) {
            (keysym::LEFT, _) => {
                self.cursor = before;
                return false;
            }
            (keysym::RIGHT, _) => {
                self.cursor = after;
                return false;
            }
            (keysym::HOME, _) | (_, Some('a')) => {
                self.cursor = 0;
                return false;
            }
            (keysym::END, _) | (_, Some('e')) => {
                self.cursor = self.text.len();
                return false;
            }
            (keysym::BACKSPACE, _) => before..self.cursor,
            (keysym::DELETE, _) => self.cursor..after,
            (_, Some('u')) => 0..self.text.len(),
            _ => return false,
        };
        if range.is_empty() {
            return false;
        }
        self.cursor = range.start;
        self.text.replace_range(range, "");
        true
    }
}

#[derive(Default)]
pub(crate) struct Search {
    pub open: bool,
    pub pane: PaneId,
    pub field: TextField,
    pub index: usize,
    pub pending: bool,
    pub count: usize,
    pub truncated: bool,
    controller: bool,
    request: u64,
}
impl Search {
    pub fn begin(&mut self, client: &mut Client, pane: PaneId) -> io::Result<()> {
        self.close(client)?;
        *self = Self {
            open: true,
            pane,
            controller: client.controller(),
            request: self.request,
            ..Self::default()
        };
        self.submit(client)
    }
    pub fn observe(&mut self, client: &mut Client) -> io::Result<()> {
        if self.open
            && !client.snapshot().is_some_and(|snapshot| {
                snapshot.controller == self.controller && snapshot.pane(self.pane).is_some()
            })
        {
            self.close(client)?;
        }
        Ok(())
    }
    fn submit(&mut self, client: &mut Client) -> io::Result<()> {
        if !self.open {
            return Ok(());
        }
        self.request += 1;
        self.index = 0;
        self.count = 0;
        self.truncated = false;
        self.pending = !self.field.text.is_empty();
        client.send(Action::Search {
            pane: self.pane,
            request: self.request,
            query: self.field.text.clone(),
        })
    }
    pub fn edit(&mut self, client: &mut Client, text: &str) -> io::Result<()> {
        if self.field.insert(text) {
            self.submit(client)?;
        }
        Ok(())
    }
    pub fn close(&mut self, client: &mut Client) -> io::Result<()> {
        if !std::mem::take(&mut self.open) {
            return Ok(());
        }
        client.send(Action::SearchCancel {
            pane: self.pane,
            request: self.request,
        })
    }
    pub fn next(&mut self, client: &mut Client, previous: bool) -> io::Result<()> {
        self.observe(client)?;
        if !self.open || !self.controller || self.pending || self.count == 0 {
            return Ok(());
        }
        self.index = if previous {
            (self.index + self.count - 1) % self.count
        } else {
            (self.index + 1) % self.count
        };
        self.select(client)
    }
    fn select(&self, client: &mut Client) -> io::Result<()> {
        client.send(Action::SearchSelect {
            pane: self.pane,
            request: self.request,
            index: self.index as u32,
        })
    }
    pub fn result(
        &mut self,
        client: &mut Client,
        pane: PaneId,
        request: u64,
        count: usize,
        truncated: bool,
    ) -> io::Result<()> {
        self.observe(client)?;
        if !self.open || pane != self.pane || request != self.request {
            return Ok(());
        }
        self.pending = false;
        self.index = count.saturating_sub(1);
        self.count = count;
        self.truncated = truncated;
        if self.controller && self.count != 0 {
            self.select(client)?;
        }
        Ok(())
    }
    fn key(
        &mut self,
        client: &mut Client,
        symbol: u32,
        shift: bool,
        control: bool,
    ) -> io::Result<()> {
        match symbol {
            keysym::ESCAPE => self.close(client)?,
            keysym::RETURN | keysym::KP_ENTER => self.next(client, shift)?,
            keysym::UP => self.next(client, true)?,
            keysym::DOWN => self.next(client, false)?,
            _ if self.field.key(symbol, control) => self.submit(client)?,
            _ => (),
        }
        Ok(())
    }
    pub fn display(&self, preedit: &str, columns: usize) -> (String, usize) {
        let mut status = if self.pending {
            "searching".into()
        } else {
            format!("{}/{}", (self.index + 1).min(self.count), self.count)
        };
        if self.truncated {
            status.push('+');
        }
        let status = fit_label(&status, (columns.saturating_sub(5).min(columns / 2)) as u16);
        let status_width = text_width(&status);
        let (field, caret) = self
            .field
            .label(preedit, columns.saturating_sub(status_width + 2));
        let padding = columns.saturating_sub(text_width(&field) + status_width);
        let label =
            fit_label(&format!("{field}{:padding$}{status}", ""), columns as u16).into_owned();
        (label, caret.min(columns.saturating_sub(1)))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::workspace::{PaneView, TabActivity, TabView};

    pub(crate) fn size(num_cols: u16, num_lines: u16) -> crate::core::WindowSize {
        crate::core::WindowSize {
            num_cols,
            num_lines,
            cell_width: 0,
            cell_height: 0,
        }
    }

    pub(crate) fn pane(id: PaneId, tab: TabId, rect: Rect) -> PaneView {
        PaneView {
            id,
            tab,
            rect,
            title: String::new(),
            cwd: None,
            process: Default::default(),
        }
    }

    /// A client attached to a fake daemon that already announced `tabs` and one pane each.
    pub(crate) fn pair(
        tabs: &[(TabId, &str, TabActivity)],
        cwd: Option<std::path::PathBuf>,
    ) -> (Client, crate::wire::Peer) {
        let path = std::env::temp_dir().join(format!(
            "nextty-ui-{}-{:?}.sock",
            std::process::id(),
            std::thread::current().id()
        ));
        let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        let mut client = Client::connect(&path).unwrap();
        let mut peer = crate::wire::Peer::new(listener.accept().unwrap().0).unwrap();
        std::fs::remove_file(path).unwrap();
        let snapshot = Snapshot {
            name: "test".into(),
            controller: true,
            focused: 1,
            active_tab: tabs[0].0,
            tabs: tabs
                .iter()
                .map(|&(id, title, activity)| TabView {
                    id,
                    title: title.into(),
                    activity,
                })
                .collect(),
            panes: tabs
                .iter()
                .zip(1..)
                .map(|(&(tab, title, _), id)| PaneView {
                    title: title.into(),
                    cwd: cwd.clone(),
                    ..pane(id, tab, rect(0, 1, 80, 22))
                })
                .collect(),
        };
        peer.send_response(crate::wire::Response::State(Some(snapshot), Vec::new(), 0))
            .unwrap();
        peer.flush().unwrap();
        client.poll().unwrap();
        (client, peer)
    }

    pub(crate) fn actions(client: &mut Client, peer: &mut crate::wire::Peer) -> Vec<Action> {
        client.flush().unwrap();
        let mut actions = Vec::new();
        while let Some(action) = peer.next_action().unwrap() {
            if !matches!(action, Action::ScreenRequest { .. }) {
                actions.push(action);
            }
        }
        actions
    }

    #[test]
    fn right_click_prefers_selection_then_highlight_then_paste() {
        let (mut client, mut peer) = pair(&[(1, "shell", TabActivity::Idle)], None);
        let mut core = crate::core::Core::new(size(80, 22), 0xffffff, 0);
        crate::vt::Parser::new().advance(&mut core, b"\x1b[?1000h\x1b[?2004hselected /xxxx");
        let mut ui = Ui::new().unwrap();
        let mut click = |client: &mut Client, core: &crate::core::Core, column| {
            client
                .snapshot_and_screens_mut()
                .unwrap()
                .1
                .entry(1)
                .or_default()
                .apply(crate::screen::Update::capture_live(core));
            ui.pointer(
                client,
                Pointer {
                    kind: PointerKind::Press(RIGHT),
                    modifiers: 0,
                    area: Area::Terminal,
                    column,
                    row: 1,
                    side: Side::Left,
                },
            )
            .unwrap()
        };
        core.selection_start(Point::default(), Side::Left, SelectionType::Semantic);
        assert!(matches!(click(&mut client, &core, 10), Effect::None));
        assert!(matches!(
            actions(&mut client, &mut peer)[..],
            [Action::CopySelection {
                pane: 1,
                primary: false
            }]
        ));

        core.clear_selection();
        assert!(matches!(click(&mut client, &core, 10), Effect::Copy(text) if text == "/xxxx"));
        assert!(matches!(
            click(&mut client, &core, 0),
            Effect::Paste(
                InputTarget::Pane {
                    pane: 1,
                    bracketed: true
                },
                false
            )
        ));
    }

    fn show_terminal(core: &crate::core::Core, client: &mut Client) {
        let update = crate::screen::Update {
            columns: core.columns(),
            lines: core.screen_lines(),
            scroll: 0,
            rows: (0..core.screen_lines())
                .map(|index| (index, core.row(index).clone()))
                .collect(),
            cursor: core.cursor(),
            mode: core.mode(),
            palette: Some(Box::new(std::array::from_fn(|index| {
                core.palette_color(index)
            }))),
            selection: core.selection_range(),
            offset: core.display_offset(),
            history: core.history_size(),
            shell: Default::default(),
        };
        client
            .snapshot_and_screens_mut()
            .unwrap()
            .1
            .entry(1)
            .or_default()
            .apply(update);
    }

    fn terminal_with_scrollback() -> (crate::core::Core, crate::vt::Parser) {
        let mut core = crate::core::tests::disk_core(80, 22, 1 << 20);
        let mut parser = crate::vt::Parser::new();
        let text = (0..40)
            .map(|line| format!("line {line}\r\n"))
            .collect::<String>();
        crate::core::tests::parse_all(&mut core, &mut parser, text.as_bytes());
        assert!(core.history_size() >= 4);
        (core, parser)
    }

    #[test]
    fn dragging_selection_past_pane_edges_scrolls_and_extends_the_endpoint() {
        let (mut client, mut peer) = pair(&[(1, "shell", TabActivity::Idle)], None);
        let (mut core, _parser) = terminal_with_scrollback();
        show_terminal(&core, &mut client);
        let mut ui = Ui::new().unwrap();
        let pointer = |kind, row, side| Pointer {
            kind,
            modifiers: 0,
            area: Area::Terminal,
            column: 0,
            row,
            side,
        };
        ui.pointer(
            &mut client,
            pointer(PointerKind::Press(LEFT), 1, Side::Left),
        )
        .unwrap();
        actions(&mut client, &mut peer);
        ui.pointer(&mut client, pointer(PointerKind::Motion, 0, Side::Left))
            .unwrap();
        assert!(ui.service(&mut client, &Config::default(), &[]).unwrap());
        assert!(matches!(
            actions(&mut client, &mut peer).as_slice(),
            [
                Action::Scroll {
                    pane: 1,
                    scroll: Scroll::Delta(1)
                },
                Action::SelectionUpdate {
                    pane: 1,
                    point: Point {
                        line: -1,
                        column: 0
                    },
                    side: Side::Left
                },
            ]
        ));
        let due = ui.deadline().unwrap();
        core.scroll_display(Scroll::Delta(1));
        show_terminal(&core, &mut client);
        assert!(
            !ui.selection_tick(&mut client, due - Duration::from_millis(1))
                .unwrap()
        );
        assert!(actions(&mut client, &mut peer).is_empty());
        assert!(ui.selection_tick(&mut client, due).unwrap());
        assert!(matches!(
            actions(&mut client, &mut peer).as_slice(),
            [
                Action::Scroll {
                    pane: 1,
                    scroll: Scroll::Delta(1)
                },
                Action::SelectionUpdate {
                    pane: 1,
                    point: Point {
                        line: -2,
                        column: 0
                    },
                    side: Side::Left
                },
            ]
        ));

        core.scroll_display(Scroll::Delta(1));
        show_terminal(&core, &mut client);
        ui.pointer(&mut client, pointer(PointerKind::Motion, 23, Side::Right))
            .unwrap();
        actions(&mut client, &mut peer);
        let now = Instant::now() + SELECT_SCROLL_INTERVAL;
        assert!(ui.selection_tick(&mut client, now).unwrap());
        assert!(matches!(
            actions(&mut client, &mut peer).as_slice(),
            [
                Action::Scroll {
                    pane: 1,
                    scroll: Scroll::Delta(-1)
                },
                Action::SelectionUpdate {
                    pane: 1,
                    point: Point {
                        line: 20,
                        column: 0
                    },
                    side: Side::Right
                },
            ]
        ));
        ui.pointer(
            &mut client,
            pointer(PointerKind::Release(LEFT), 23, Side::Right),
        )
        .unwrap();
        assert!(ui.capture().is_none());
        assert!(
            !ui.selection_tick(&mut client, now + SELECT_SCROLL_INTERVAL)
                .unwrap()
        );
        assert!(ui.drag.is_none());
    }

    #[test]
    fn wheel_while_selecting_scrolls_and_moves_the_endpoint() {
        let (mut client, mut peer) = pair(&[(1, "shell", TabActivity::Idle)], None);
        let (mut core, _parser) = terminal_with_scrollback();
        show_terminal(&core, &mut client);
        let mut ui = Ui::new().unwrap();
        let pointer = |kind, row| Pointer {
            kind,
            modifiers: 0,
            area: Area::Terminal,
            column: 0,
            row,
            side: Side::Left,
        };
        ui.pointer(&mut client, pointer(PointerKind::Press(LEFT), 5))
            .unwrap();
        actions(&mut client, &mut peer);
        ui.pointer(&mut client, pointer(PointerKind::Wheel(1), 5))
            .unwrap();
        assert!(matches!(
            actions(&mut client, &mut peer).as_slice(),
            [
                Action::Scroll {
                    pane: 1,
                    scroll: Scroll::Delta(WHEEL_LINES)
                },
                Action::SelectionUpdate {
                    pane: 1,
                    point: Point { line: 1, column: 0 },
                    side: Side::Left
                },
            ]
        ));
        core.scroll_display(Scroll::Delta(WHEEL_LINES));
        show_terminal(&core, &mut client);
        assert!(!ui.selection_tick(&mut client, Instant::now()).unwrap());
        assert!(actions(&mut client, &mut peer).is_empty());
        ui.pointer(&mut client, pointer(PointerKind::Release(LEFT), 5))
            .unwrap();
    }

    #[test]
    fn preview_from_search_is_not_an_input_or_paste_target() {
        use crate::files::tests::{Fixture, finish};
        let fixture = Fixture::new();
        let path = fixture.file("note.txt");
        std::fs::write(&path, "unchanged").unwrap();
        let (mut client, mut peer) =
            pair(&[(1, "shell", TabActivity::Idle)], Some(fixture.0.clone()));
        let mut ui = Ui::new().unwrap();
        ui.toggle_files(&client).unwrap();
        let files = ui.files.as_mut().unwrap();
        files.insert_query("note");
        finish(files);
        let pending = ui.paste_target().unwrap();
        ui.files.as_mut().unwrap().focus_preview().unwrap();
        finish(ui.files.as_mut().unwrap());
        assert!(ui.text_target().is_none() && ui.paste_target().is_none());
        ui.paste(&mut client, pending, "late").unwrap();
        for (symbol, text) in [(0, "文"), (keysym::DELETE, ""), (keysym::RETURN, "")] {
            assert!(matches!(
                ui.key(
                    &mut client,
                    Key {
                        symbol,
                        modifiers: 0,
                        text
                    }
                )
                .unwrap(),
                KeyResult::Handled
            ));
        }
        let files = ui.files.as_ref().unwrap();
        assert_eq!(files.query.as_ref().unwrap().text, "note");
        assert_eq!(files.preview.lines, ["unchanged"]);
        assert!(actions(&mut client, &mut peer).is_empty());
    }

    #[test]
    fn running_tab_close_defaults_to_cancel_and_keeps_keys_from_the_pty() {
        let (mut client, mut peer) = pair(&[(7, "busy", TabActivity::Running)], None);
        let mut ui = Ui::new().unwrap();
        let tab = client.snapshot().unwrap().tabs[0].clone();
        let mut press = |ui: &mut Ui, symbol, text| {
            let key = Key {
                symbol,
                modifiers: 0,
                text,
            };
            assert!(matches!(
                ui.key(&mut client, key).unwrap(),
                KeyResult::Handled
            ));
        };
        assert!(!ui.request_close_tab(&tab));
        press(&mut ui, u32::from('x'), "x");
        press(&mut ui, keysym::RETURN, "");
        assert!(ui.close_prompt.is_none());
        assert!(!ui.request_close_tab(&tab));
        press(&mut ui, keysym::TAB, "");
        press(&mut ui, keysym::RETURN, "");
        assert!(matches!(
            actions(&mut client, &mut peer)[..],
            [Action::CloseTab(7)]
        ));
    }

    #[test]
    fn monitor_close_returns_to_the_input_that_opened_it() {
        let (mut client, _peer) = pair(&[(1, "shell", TabActivity::Idle)], None);
        let mut ui = Ui::new().unwrap();
        ui.agent.open = true;
        for origin in [
            Focus::Terminal,
            Focus::Editor,
            Focus::Output,
            Focus::Controls,
        ] {
            ui.focus = origin;
            ui.alt(&mut client, 'm', ui.panels(120, None)).unwrap();
            ui.monitor_action(crate::monitor::Action::Tab(crate::monitor::Page::Memory));
            ui.key(
                &mut client,
                Key {
                    symbol: keysym::ESCAPE,
                    modifiers: 0,
                    text: "",
                },
            )
            .unwrap();
            assert!(!ui.resources.open && ui.focus == origin);
            ui.monitor_action(crate::monitor::Action::Tab(crate::monitor::Page::Cpu));
            ui.monitor_action(crate::monitor::Action::Close);
            assert!(ui.focus == origin);
        }
    }

    #[test]
    fn alt_shortcuts_keep_panels_and_drafts_and_close_the_other_panels() {
        let directory = std::env::current_dir().unwrap();
        let (mut client, mut peer) = pair(&[(1, "test", TabActivity::Idle)], Some(directory));
        let mut ui = Ui::new().unwrap();
        assert!(ui.alt(&mut client, 'f', ui.panels(120, None)).unwrap());
        assert!(ui.alt(&mut client, 'a', ui.panels(120, None)).unwrap());
        assert!(ui.files_open && ui.agent.open && ui.focus == Focus::Editor);
        ui.paste(
            &mut client,
            InputTarget::Agent(ui.agent.active().id, None),
            "keep draft",
        )
        .unwrap();
        assert!(ui.alt(&mut client, 'a', ui.panels(120, None)).unwrap());
        assert!(ui.files_open && !ui.agent.open && ui.focus == Focus::Files);
        assert!(ui.alt(&mut client, 'a', ui.panels(120, None)).unwrap());
        assert!(ui.alt(&mut client, 'v', ui.panels(120, None)).unwrap());
        assert!(!ui.files_open && ui.focus == Focus::Terminal);
        assert_eq!(ui.agent.active().composer.input, "keep draft");
        assert!(matches!(
            actions(&mut client, &mut peer)[..],
            [Action::Split {
                axis: Axis::LeftRight
            }]
        ));
        assert!(ui.alt(&mut client, 'm', ui.panels(120, None)).unwrap());
        assert!(ui.resources.open && !ui.files_open);
        assert!(!ui.alt(&mut client, 'z', ui.panels(120, None)).unwrap());
    }

    #[test]
    fn process_controls_leave_room_for_the_current_directory() {
        let (client, _peer) = pair(
            &[(1, "shell", TabActivity::Idle)],
            Some("/tmp/project".into()),
        );
        let mut ui = Ui::new().unwrap();
        ui.resources.stats.sample.processes.push(Default::default());
        ui.monitor_action(crate::monitor::Action::Tab(crate::monitor::Page::Processes));
        for columns in [40, 60, 80] {
            let bar = ui.footer(&client, columns, None);
            assert!(
                bar.texts.iter().any(|t| t.text == "/tmp/project"),
                "{columns}"
            );
            assert!(bar.texts.iter().any(|t| t.text.contains("Filter")));
        }
    }

    #[test]
    fn tab_titles_and_footer_keep_the_focused_project_across_agent_focus() {
        let fixture = crate::files::tests::Fixture::new();
        let directory = fixture.0.join("project");
        std::fs::write(fixture.file("project/.git/HEAD"), "ref: refs/heads/main\n").unwrap();
        let (client, _peer) = pair(
            &[
                (42, "build", TabActivity::Running),
                (57, "logs", TabActivity::Idle),
            ],
            Some(directory.clone()),
        );
        let mut ui = Ui::new().unwrap();
        let mut labels = Vec::new();
        ui.paint_tabs(
            client.snapshot().unwrap(),
            80,
            None,
            &Config::default(),
            |part| {
                if let TabPart::Text { text, .. } = part {
                    labels.push(text.to_owned());
                }
            },
        );
        assert!(labels.iter().any(|text| text == "build"));
        assert!(labels.iter().any(|text| text == "logs"));
        let stats = &mut ui.resources.stats;
        stats.refresh(Some(&directory), false, false).unwrap();
        crate::sys::poll(&mut [crate::sys::watch(stats.fd(), libc::POLLIN)], 5000).unwrap();
        stats.refresh(Some(&directory), false, true).unwrap();
        ui.agent.open = true;
        for focus in [
            Focus::Terminal,
            Focus::Editor,
            Focus::Controls,
            Focus::Output,
        ] {
            ui.focus = focus;
            let bar = ui.footer(&client, 40, None);
            assert!(
                bar.texts
                    .iter()
                    .any(|t| t.x == 1 && t.text.ends_with("project 󱐋 main"))
            );
        }
    }

    #[test]
    fn tab_bar_keeps_the_active_tab_visible_and_hits_its_geometry() {
        let mut snapshot = Snapshot {
            name: "tabs".into(),
            controller: true,
            focused: 1,
            active_tab: 1,
            tabs: (1..=12)
                .map(|id| TabView {
                    id,
                    title: format!("long terminal title {id}"),
                    activity: TabActivity::Idle,
                })
                .collect(),
            panes: Vec::new(),
        };
        for active in [1, 6, 12] {
            snapshot.active_tab = active;
            let bar = tab_bar(&snapshot, 80);
            let &(index, x, width) = (bar.tabs.iter())
                .find(|tab| snapshot.tabs[tab.0].id == active)
                .unwrap();
            assert_eq!(bar.at(&snapshot, x + 5), Some(TabHit::Select(index)));
            assert_eq!(
                bar.at(&snapshot, x + width - 3),
                Some(TabHit::Close(active))
            );
            assert_eq!(bar.at(&snapshot, bar.plus.unwrap() + 1), Some(TabHit::New));
            let after = snapshot.tabs.len() - 1 - bar.tabs.last().unwrap().0;
            for ((hidden, direction), hit) in [(bar.tabs[0].0, -1), (after, 1)]
                .into_iter()
                .zip(bar.overflow)
            {
                assert_eq!(hit.is_some(), hidden > 0);
                if let Some(column) = hit {
                    assert!(bar.plus.unwrap() + 3 <= column);
                    for x in column..column + 3 {
                        assert_eq!(bar.at(&snapshot, x), Some(TabHit::Scroll(direction)));
                    }
                }
            }
        }
    }

    #[test]
    fn label_inserts_preedit_at_the_cursor_after_a_literal_caret_marker() {
        let search = Search {
            field: TextField {
                text: "A▏中B".into(),
                cursor: "A▏中".len(),
            },
            controller: true,
            ..Search::default()
        };
        let (label, caret) = search.display("预", 40);
        assert!(label.starts_with("⌕ A▏中预▏B"));
        assert!(label.ends_with("0/0"));
        assert_eq!(caret, 8);
    }
}
