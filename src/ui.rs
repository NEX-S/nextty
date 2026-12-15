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
use std::borrow::Cow;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Lines one wheel notch scrolls.
pub(crate) const WHEEL_LINES: i32 = 3;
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
    Quit,
}

/// What a press on the panes keeps doing until its release.
enum Drag {
    Select {
        pane: PaneId,
        point: Point,
        side: Side,
        kind: SelectionType,
    },
    /// A split divider, with the column or row last sent.
    Split(SplitDrag, u16),
    /// The buttons, as bits by number, reported to the application in `pane`.
    Report { pane: PaneId, buttons: u8 },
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
    let rect = pane.rect;
    let last = screen.columns().saturating_sub(1);
    let (column, side) = match column.checked_sub(rect.x).map(usize::from) {
        None => (0, Side::Left),
        Some(column) if column > last => (last, Side::Right),
        Some(column) => (column, side),
    };
    let row = row.clamp(rect.y, rect.y + rect.rows.saturating_sub(1)) - rect.y;
    let line = i32::from(row) - screen.display_offset() as i32;
    Some((pane.id, Point { line, column }, side))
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
    label: String,
    label_x: u16,
    /// Click boxes (first column, width) of the hidden-tabs counts before and after.
    overflow: [Option<(u16, u16)>; 2],
}

type TabLayout = Vec<(usize, u16, u16)>;

/// The tabs that fit beside the overflow counts, always including the active tab.
fn tab_layout(snapshot: &Snapshot, columns: u16, counts: u16) -> TabLayout {
    let tab_width = |tab: &TabView| {
        let number = if snapshot.tabs.len() > 1 {
            tab.id.ilog10() as u16 + 2
        } else {
            0
        };
        (text_width(&tab.title).min(22) as u16 + number).min(22) + 8
    };
    let active = snapshot
        .tabs
        .iter()
        .position(|tab| tab.id == snapshot.active_tab)
        .unwrap_or(0);
    let active_width = snapshot.tabs.get(active).map_or(9, tab_width);
    let reserve = (counts + 3).min(columns.saturating_sub(5 + active_width));
    let available = columns.saturating_sub(5 + reserve);
    let mut start = active;
    let mut used = active_width.min(available);
    while start > 0 {
        let width = tab_width(&snapshot.tabs[start - 1]).min(available) + 1;
        if used + width > available {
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
    // How many tabs the layout leaves off before and after the shown ones.
    let hidden = |tabs: &TabLayout| {
        let (first, last) = (tabs.first(), tabs.last());
        let after = last.map_or(0, |tab| snapshot.tabs.len() - tab.0 - 1);
        (first.map_or(0, |tab| tab.0), after)
    };
    let label = |(before, after): (usize, usize)| {
        let before = (before > 0).then(|| format!("‹{before}"));
        let after = (after > 0).then(|| format!("{after}›"));
        let parts: Vec<_> = [before, after].into_iter().flatten().collect();
        parts.join(" ")
    };
    let mut tabs = tab_layout(snapshot, columns, 0);
    let mut counts = hidden(&tabs);
    // The counts take columns from the tabs, which can change what is hidden.
    if counts != (0, 0) {
        tabs = tab_layout(snapshot, columns, text_width(&label(counts)) as u16);
        counts = hidden(&tabs);
    }
    let end = tabs.last().map_or(3, |&(_, x, width)| x + width + 1);
    let label = fit_label(&label(counts), columns.saturating_sub(end + 4)).into_owned();
    let label_width = text_width(&label) as u16;
    let label_x = columns.saturating_sub(label_width + 2);
    let mut column = label_x;
    let overflow = [counts.0, counts.1].map(|count| {
        let width = count.checked_ilog10()? as u16 + 2;
        let hit = (column + width <= label_x + label_width).then_some((column, width));
        column += width + 1;
        hit
    });
    TabBar {
        plus: (end.saturating_add(1) < columns).then(|| end.saturating_sub(1)),
        tabs,
        label,
        label_x,
        overflow,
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
            if hit.is_some_and(|(x, width)| (x..x + width).contains(&column)) {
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

#[derive(Clone, Copy)]
pub(crate) struct PanelLayout {
    pub terminal_columns: u16,
    pub file_width: u16,
    pub agent_width: u16,
    pub document: bool,
}

#[derive(Clone, Copy)]
pub(crate) struct ClosePrompt {
    kind: CloseKind,
    selected: usize,
}

#[derive(Clone, Copy)]
enum CloseKind {
    Drafts,
    Tab(TabId),
}

impl ClosePrompt {
    fn labels(self) -> &'static [&'static str] {
        match self.kind {
            CloseKind::Drafts => &["Keep editing", "Save and close", "Discard and close"],
            CloseKind::Tab(_) => &["Cancel", "Close tab"],
        }
    }

    fn buttons(self, area: Rect) -> impl Iterator<Item = (Rect, &'static str)> {
        let labels = self.labels();
        let count = labels.len() as u16;
        labels.iter().enumerate().map(move |(i, &label)| {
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

pub(crate) struct Ui {
    pub status: Option<(String, Instant)>,
    pub focus: Focus,
    pub close_prompt: Option<ClosePrompt>,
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
        if let Some(prompt) = self.close_prompt {
            let hit = prompt
                .buttons(self.close_buttons)
                .position(|(button, _)| button.contains(column, row));
            if kind == PointerKind::Press(LEFT)
                && let Some(index) = hit
                && let KeyResult::Quit = self.choose_close(client, index)?
            {
                return Ok(Effect::Quit);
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
        let captured = match self.drag {
            Some(Drag::Select { pane, .. } | Drag::Report { pane, .. }) => Some(pane),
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
                    LEFT => self.select(client, pane, point, side)?,
                    MIDDLE => return Ok(Effect::Paste(paste, true)),
                    _ => return Ok(Effect::Paste(paste, false)),
                }
            }
            PointerKind::Motion => match self.drag {
                Some(Drag::Select { .. }) => {
                    client.send(Action::SelectionUpdate { pane, point, side })?;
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
                Some(Drag::Select {
                    point: start,
                    side: start_side,
                    kind,
                    ..
                }) if button == LEFT => {
                    // The release comes where the last motion already moved the selection.
                    self.drag = None;
                    if kind != SelectionType::Simple || (point, side) != (start, start_side) {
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
                let scroll = Scroll::Delta(lines * WHEEL_LINES);
                client.send(Action::Scroll { pane, scroll })?;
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
        self.drag = Some(Drag::Select {
            pane,
            point,
            side,
            kind,
        });
        client.send(Action::SelectionStart {
            pane,
            point,
            side,
            kind,
        })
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
            InputTarget::Diff => None,
            InputTarget::Files(FileFocus::Preview, _)
                if self.files.as_ref()?.preview.doc.is_none() =>
            {
                None
            }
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
            let count = prompt.labels().len();
            let (previous, next) = if self.close_buttons.rows > 1 {
                (keysym::UP, keysym::DOWN)
            } else {
                (keysym::LEFT, keysym::RIGHT)
            };
            match key.symbol {
                keysym::ESCAPE if matches!(prompt.kind, CloseKind::Drafts) => {
                    return self.choose_close(client, 0);
                }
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
                    return self.choose_close(client, index);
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
            let page = usize::from(self.file_rects.1.rows.saturating_sub(2));
            match key.symbol {
                keysym::ESCAPE => self.close_agent_diff(),
                keysym::UP => diff.top = diff.top.saturating_sub(1),
                keysym::DOWN => diff.top = diff.top.saturating_add(1),
                keysym::PAGE_UP => diff.top = diff.top.saturating_sub(page),
                keysym::PAGE_DOWN => diff.top = diff.top.saturating_add(page),
                keysym::LEFT => diff.left = diff.left.saturating_sub(4),
                keysym::RIGHT => diff.left = diff.left.saturating_add(4),
                keysym::HOME => diff.top = 0,
                keysym::END => diff.top = usize::MAX,
                _ => (),
            }
            return Ok(KeyResult::Handled);
        }
        if self.browsing_files() {
            return self.file_key(client, &key);
        }
        Ok(KeyResult::Unhandled)
    }

    fn file_key(&mut self, client: &mut Client, key: &Key<'_>) -> io::Result<KeyResult> {
        if key.paste() {
            return Ok(if self.paste_target().is_none() {
                KeyResult::Handled
            } else {
                KeyResult::Paste
            });
        }
        // Only the preview scrolls by its height.
        let rows = usize::from(self.file_rects.1.rows.saturating_sub(2));
        let files = self.files.as_mut().unwrap();
        let preview = files.focus() == FileFocus::Preview;
        if preview
            && key.symbol != keysym::ESCAPE
            && let Some(doc) = &mut files.preview.doc
        {
            if key.control() && key.letter() == Some('s') {
                if !client.controller() {
                    self.message(READ_ONLY);
                } else if let Err(error) = doc.save(files.preview_path.as_ref().unwrap()) {
                    self.message(format!("Save failed: {error}"));
                } else {
                    self.message("Saved");
                }
            } else if !key.control() {
                let insert = !key.text.is_empty() && !key.text.chars().any(char::is_control);
                if !client.controller()
                    && (insert
                        || matches!(
                            key.symbol,
                            keysym::BACKSPACE
                                | keysym::DELETE
                                | keysym::RETURN
                                | keysym::KP_ENTER
                                | keysym::TAB
                        ))
                {
                    self.message(READ_ONLY);
                    return Ok(KeyResult::Handled);
                }
                if insert {
                    doc.insert(key.text);
                } else {
                    doc.key(key.symbol, rows);
                }
                files.follow_cursor(rows, usize::from(self.file_rects.1.cols.saturating_sub(1)));
            }
            return Ok(KeyResult::Handled);
        }
        let search = files.is_search();
        let typing = search && !preview;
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
        match symbol {
            keysym::TAB | keysym::LEFT_TAB if preview => files.focus_list(),
            keysym::TAB | keysym::LEFT_TAB => {
                files.focus_preview()?;
                self.diff = None;
            }
            keysym::ESCAPE if preview => files.close_preview(),
            keysym::BACKSPACE | keysym::LEFT if preview => files.focus_list(),
            keysym::ESCAPE if search => files.stop_search(),
            keysym::ESCAPE => {
                self.files_open = false;
                self.focus = Focus::Terminal;
            }
            keysym::BACKSPACE | keysym::LEFT | keysym::HOME | keysym::END | keysym::DELETE
                if search =>
            {
                files.key_query(symbol, key.control())
            }
            keysym::BACKSPACE | keysym::LEFT => files.parent(),
            keysym::UP => files.scroll(-1, rows),
            keysym::DOWN => files.scroll(1, rows),
            keysym::RETURN | keysym::KP_ENTER if key.shift() && !preview => {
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
            keysym::RIGHT | keysym::RETURN | keysym::KP_ENTER if !preview => {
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

    fn choose_close(&mut self, client: &mut Client, index: usize) -> io::Result<KeyResult> {
        let prompt = self.close_prompt.take().unwrap();
        match (prompt.kind, index) {
            (CloseKind::Drafts, 2) => return Ok(KeyResult::Quit),
            (CloseKind::Drafts, _) => {
                let files = self.files.as_mut().unwrap();
                let mut notice = None;
                if index == 1 && client.controller() {
                    match files.save_drafts() {
                        Ok(()) => return Ok(KeyResult::Quit),
                        Err(error) => notice = Some(format!("Save failed: {error}")),
                    }
                } else if let Some(path) = files.unsaved_paths().into_iter().next() {
                    files.show_draft(path);
                    if index == 1 {
                        notice = Some(READ_ONLY.to_owned());
                    }
                }
                self.search.close(client)?;
                self.agent.active_mut().context.preview = None;
                self.files_open = true;
                self.diff = None;
                self.focus = Focus::Files;
                if self.resources.open {
                    self.resources.toggle();
                }
                if let Some(text) = notice {
                    self.message(text);
                }
            }
            (CloseKind::Tab(tab), 1) => self.act(client, Action::CloseTab(tab))?,
            _ => (),
        }
        Ok(KeyResult::Handled)
    }

    pub fn request_detach(&mut self) -> bool {
        if !self.files.as_ref().is_some_and(FileNav::has_unsaved) {
            return true;
        }
        self.close_prompt = Some(ClosePrompt {
            kind: CloseKind::Drafts,
            selected: 0,
        });
        false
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
    ) -> (Option<Grid>, Option<Grid>) {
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
        (tree, document)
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
                    if row > preview.y
                        && row + 1 < preview.y + preview.rows
                        && let Some(doc) = &mut files.preview.doc
                    {
                        doc.place(
                            files.preview_scroll + usize::from(row - preview.y - 1),
                            files.preview_left + usize::from(column.saturating_sub(preview.x + 1)),
                        );
                    }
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
                    files.scroll_preview(delta, usize::from(preview.rows.saturating_sub(2)));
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
                if !self.request_close_tab(tab, snapshot.tabs.len() == 1) {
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
            InputTarget::Files(focus, _) => {
                if self.modal() || self.paste_target() != Some(target) {
                    self.message("File view changed; paste canceled");
                    return Ok(());
                }
                let files = self.files.as_mut().unwrap();
                if focus == FileFocus::Preview {
                    if !client.controller() {
                        self.message(READ_ONLY);
                        return Ok(());
                    }
                    if let Some(doc) = &mut files.preview.doc {
                        doc.insert(text);
                        files.follow_cursor(
                            usize::from(self.file_rects.1.rows.saturating_sub(2)),
                            usize::from(self.file_rects.1.cols.saturating_sub(1)),
                        );
                    }
                } else {
                    files.insert_query(text);
                }
            }
            InputTarget::Agent(id, turn) => {
                if let Err(error) = self.agent.insert(id, turn, text) {
                    self.message(error);
                }
            }
            InputTarget::Diff => (),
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
        let tick = self
            .agent
            .clock_tick
            .take_if(|at| Instant::now() >= *at)
            .is_some();
        let mut changed = ((agent || tick) && self.agent.open) | layout | expired;
        if let Some(snapshot) = client.snapshot() {
            let directory = if client.is_remote() {
                Some(Path::new("/"))
            } else if self.browsing_files() {
                self.files.as_ref().map(FileNav::directory)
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
    pub fn request_close_tab(&mut self, tab: &TabView, last: bool) -> bool {
        if last && !self.request_detach() {
            return false;
        }
        let confirm = matches!(tab.activity, TabActivity::Running | TabActivity::Unknown);
        if confirm {
            self.close_prompt = Some(ClosePrompt {
                kind: CloseKind::Tab(tab.id),
                selected: 0,
            });
        }
        !confirm
    }

    pub fn message(&mut self, message: impl Into<String>) {
        self.status = Some((message.into(), Instant::now() + Duration::from_secs(4)));
    }

    fn footer_context(&self, client: &Client) -> (String, String, &'static str) {
        let mut detail = String::new();
        let mut hint = "";
        let target = match self.input_target() {
            _ if self.close_prompt.is_some() => "Confirm",
            Some(InputTarget::Search) => {
                hint = "Esc Back";
                "Search"
            }
            Some(InputTarget::Monitor) if self.resources.searching => "Process filter",
            Some(InputTarget::Agent(..)) if self.agent.active().context.preview.is_some() => {
                hint = "Esc Back";
                "Snapshot"
            }
            Some(InputTarget::Agent(_, turn)) => {
                if client.can_agent_input() || self.focus != Focus::Editor {
                    hint = self.agent_hint();
                }
                match self.focus {
                    Focus::Output => "Agent output",
                    Focus::Controls => "Agent action",
                    _ if turn.is_some() => "Agent rewind",
                    _ => "Agent draft",
                }
            }
            Some(InputTarget::Diff) => {
                if let Some(diff) = &self.diff {
                    detail = diff.path.display().to_string();
                }
                hint = "Esc Back";
                "Diff"
            }
            Some(InputTarget::Files(focus, _)) => {
                let files = self.files.as_ref().unwrap();
                let preview = focus == FileFocus::Preview;
                let path = if preview {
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
                if preview && let Some(doc) = &files.preview.doc {
                    let (line, column) = doc.cursor();
                    detail.push_str(&format!("  {}:{}", line + 1, column + 1));
                    if client.controller() {
                        hint = "Ctrl+S Save";
                    }
                    if doc.dirty() { "Edit *" } else { "Edit" }
                } else if preview {
                    "Preview"
                } else if files.is_search() {
                    "File search"
                } else {
                    "Files"
                }
            }
            Some(InputTarget::Monitor | InputTarget::Pane { .. }) | None => {
                let snapshot = client.snapshot();
                if let Some(directory) = snapshot
                    .and_then(Snapshot::focused_pane)
                    .and_then(|p| p.cwd.as_deref())
                {
                    detail = if !client.is_remote()
                        && let Some(relative) = std::env::var_os("HOME")
                            .as_deref()
                            .and_then(|home| directory.strip_prefix(home).ok())
                    {
                        Path::new("~").join(relative).display().to_string()
                    } else {
                        directory.display().to_string()
                    };
                    if let Some(branch) = self
                        .resources
                        .stats
                        .branch()
                        .filter(|_| !client.is_remote())
                    {
                        detail.push_str(" 󱐋 ");
                        detail.push_str(branch);
                    }
                }
                if let Some(s) = snapshot.filter(|s| s.panes.len() > 1 && self.terminal_input()) {
                    return (format!("Terminal {}", s.focused), detail, hint);
                }
                ""
            }
        };
        (target.to_owned(), detail, hint)
    }

    /// Identity and access survive transient notices and take priority over controls.
    pub fn footer(&mut self, client: &Client, columns: u16, pointer: Option<u16>) -> View {
        let (target, detail, hint) = self.footer_context(client);
        let width = columns.saturating_sub(2);
        // SSH names must leave room for the monitor's local-source label and toggle.
        let width = if client.is_remote() && self.resources.open {
            width.saturating_sub(11).max(width.min(10))
        } else {
            width
        };
        let mut identity = String::new();
        let read_only = !client.controller();
        if let Some(host) = client.remote_target() {
            let reserve = if read_only { 10 } else { 6 };
            let room = width.saturating_sub(reserve);
            let budget = room
                .saturating_sub(text_width(&target) as u16)
                .max(room.min(8));
            if budget > 0 {
                identity = format!("SSH {}  ", crate::width::fit_middle(host, budget));
            }
        }
        if read_only {
            identity.push_str("RO  ");
        }
        identity.push_str(&target);
        let identity = fit_label(identity.trim_end(), width);
        let used = text_width(&identity) as u16;
        let x = if used == 0 { 1 } else { used.saturating_add(3) };
        let notice = self.status.as_ref().map(|(msg, _)| msg.as_str());
        let detail = notice.unwrap_or(&detail);
        let room = columns.saturating_sub(x);
        let available = if self.resources.open {
            room
        } else if notice.is_some() {
            room.min(4)
        } else {
            let reserve = text_width(detail).min(16) + text_width(hint) + 2;
            room.saturating_sub(reserve as u16).max(room.min(4))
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
        let budget = end
            .saturating_sub(x)
            .saturating_sub(2 + text_width(detail).min(16) as u16);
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
        let remaining = end.saturating_sub(x).saturating_sub(1);
        if remaining > 0 && !detail.is_empty() {
            let color = if notice.is_some() { INK } else { MUTED };
            view.text(
                x,
                0,
                remaining,
                crate::width::fit_middle(detail, remaining),
                color,
            );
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
        let (title, detail) = match prompt.kind {
            CloseKind::Drafts => {
                let files = self.files.as_ref().unwrap();
                let paths = files.unsaved_paths();
                let which = match paths.as_slice() {
                    [one] => one
                        .strip_prefix(files.directory())
                        .unwrap_or(one)
                        .display()
                        .to_string(),
                    many => format!("{} files", many.len()),
                };
                ("Unsaved changes", which)
            }
            CloseKind::Tab(_) => ("Close tab?", "Processes will stop.".into()),
        };

        let labels = prompt.labels();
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
            grid.text(x, area.y + 1, width, title, foreground, background);
            grid.flags = Flags::default();
        }
        if area.y + 2 < y {
            grid.text(
                x,
                area.y + 2,
                width,
                &fit_middle(&detail, width),
                muted,
                background,
            );
        }
        for (index, (button, label)) in prompt.buttons(self.close_buttons).enumerate() {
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
            let label = if snapshot.tabs.len() > 1 {
                Cow::Owned(format!("{} {}", tab.id, tab.title))
            } else {
                Cow::Borrowed(tab.title.as_str())
            };
            draw(TabPart::Text {
                x: x + 4,
                width: width - 8,
                text: &label,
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
        if let Some(TabHit::Scroll(direction)) = hit
            && let Some((x, width)) = bar.overflow[usize::from(direction > 0)]
        {
            draw(underline(x, width, INK));
        }
        let width = text_width(&bar.label) as u16;
        draw(text(bar.label_x, width, &bar.label, MUTED, row));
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

    #[test]
    fn delayed_file_paste_does_not_write_into_another_draft() {
        use crate::files::tests::{Fixture, finish};
        let fixture = Fixture::new();
        fixture.file("a");
        fixture.file("b");
        let (mut client, _peer) = pair(&[(1, "shell", TabActivity::Idle)], Some(fixture.0.clone()));
        let mut ui = Ui::new().unwrap();
        ui.toggle_files(&client).unwrap();
        let files = ui.files.as_mut().unwrap();
        finish(files);
        files.move_selection(1);
        files.focus_preview().unwrap();
        finish(files);
        files.preview.doc.as_mut().unwrap().insert("B draft");
        files.move_selection(-1);
        files.focus_preview().unwrap();
        finish(files);
        files.preview.doc.as_mut().unwrap().insert("A draft");
        let pending = ui.paste_target().unwrap();
        let files = ui.files.as_mut().unwrap();
        files.move_selection(1);
        files.focus_preview().unwrap();
        ui.paste(&mut client, pending, " from A").unwrap();
        assert_eq!(ui.files.as_ref().unwrap().preview.rows(), ["B draft"]);

        let pending = ui.paste_target().unwrap();
        ui.paste(&mut client, pending, " for B").unwrap();
        assert_eq!(ui.files.as_ref().unwrap().preview.rows(), ["B draft for B"]);
    }

    #[test]
    fn returning_to_an_unsaved_file_from_search_routes_typing_back_to_the_draft() {
        use crate::files::tests::{Fixture, finish};
        let fixture = Fixture::new();
        fixture.file("note.txt");
        let (mut client, _peer) = pair(&[(1, "shell", TabActivity::Idle)], Some(fixture.0.clone()));
        let mut ui = Ui::new().unwrap();
        ui.toggle_files(&client).unwrap();
        let files = ui.files.as_mut().unwrap();
        finish(files);
        files.focus_preview().unwrap();
        finish(files);
        files.preview.doc.as_mut().unwrap().insert("draft");
        ui.search.begin(&mut client, 1).unwrap();
        assert!(!ui.request_detach());
        ui.choose_close(&mut client, 0).unwrap();
        ui.key(
            &mut client,
            Key {
                symbol: 0,
                modifiers: 0,
                text: " resumed",
            },
        )
        .unwrap();
        assert_eq!(ui.files.as_ref().unwrap().preview.rows(), ["draft resumed"]);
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
        assert!(!ui.request_close_tab(&tab, false));
        press(&mut ui, u32::from('x'), "x");
        press(&mut ui, keysym::RETURN, "");
        assert!(ui.close_prompt.is_none());
        assert!(!ui.request_close_tab(&tab, false));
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
                if let Some((column, _)) = hit {
                    assert_eq!(bar.at(&snapshot, column), Some(TabHit::Scroll(direction)));
                }
            }
            assert!(bar.plus.unwrap() + 3 <= bar.label_x);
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
