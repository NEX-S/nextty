use crate::input::keysym;
use crate::panel::{ACCENT as GREEN, BORDER, INK, MUTED};
use crate::system_stats::{MIB, Process, ResourceTrend, SystemStats, Usage, dash, gib, percent};
use crate::ui::TextField;
use crate::width::{fit_label, scalar_width, text_width};
use std::{cmp::Ordering, io};

const RANGES: [(u32, &str); 4] = [(60, "60s"), (300, "5m"), (900, "15m"), (3600, "1h")];

pub(crate) fn series_color(name: &str) -> u32 {
    match name {
        "MEMORY" => 0x8fb5c7,
        "SWAP" | "WRITE" | "TX" | "OUT" => 0xb3a2ca,
        _ => GREEN,
    }
}

fn trend_value(value: Option<f32>, unit: &str) -> String {
    dash(value, |v| match unit {
        "MiB/s" if v < 1. => format!("{:.0} KiB/s", v * 1024.),
        "MiB/s" => format!("{v:.1} MiB/s"),
        _ => format!("{v:.1}{unit}"),
    })
}

fn capacity_readings(usage: Option<Usage>, available: &'static str) -> [(&'static str, String); 3] {
    [
        ("Used", dash(usage, |u| gib(u.used))),
        (available, dash(usage, |u| gib(u.available))),
        ("Total", dash(usage, |u| gib(u.total))),
    ]
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Page {
    Cpu,
    Memory,
    Swap,
    Disk,
    Network,
    Processes,
}

const PAGES: [(Page, &str, &str); 6] = [
    (Page::Cpu, "CPU", "CPU"),
    (Page::Memory, "MEM", "MEM"),
    (Page::Swap, "SWAP", "SWAP"),
    (Page::Disk, "DISK", "DISK"),
    (Page::Network, "NETWORK", "NET"),
    (Page::Processes, "PROCESS", "PROC"),
];
const MIN_ROWS: u16 = PAGES.len() as u16;
const PROCESS_HEADER: i32 = 1;
pub(crate) const MIN_FILTER_WIDTH: u16 = 10;

impl Page {
    fn index(self) -> usize {
        PAGES.iter().position(|&(page, ..)| page == self).unwrap()
    }

    fn step(self, forward: bool) -> Self {
        let delta = if forward { 1 } else { PAGES.len() - 1 };
        PAGES[(self.index() + delta) % PAGES.len()].0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Action {
    Close,
    Tab(Page),
    Range(u32),
    Sort(ProcessField),
    Search,
    ClearSearch,
    Process(u32),
}

/// Declaration order is the left-to-right order of the table.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum ProcessField {
    Pid,
    Command,
    Parent,
    State,
    Cpu,
    Rss,
    Io,
    Read,
    Write,
    Threads,
    Uid,
}

impl ProcessField {
    fn descending(self) -> bool {
        matches!(
            self,
            Self::Cpu | Self::Rss | Self::Io | Self::Read | Self::Write | Self::Threads
        )
    }

    fn measurement(self, p: &Process) -> Option<f64> {
        match self {
            Self::Cpu => p.cpu.map(f64::from),
            Self::Rss => Some(p.rss as f64 / MIB),
            Self::Io => Some((p.read? + p.write?) / MIB),
            Self::Read => Some(p.read? / MIB),
            Self::Write => Some(p.write? / MIB),
            _ => None,
        }
    }

    fn compare(self, a: &Process, b: &Process, descending: bool) -> Ordering {
        let order = match self {
            Self::Pid => a.pid.cmp(&b.pid),
            Self::Command => a.name.cmp(&b.name),
            Self::Parent => a.parent.cmp(&b.parent),
            Self::State => a.state.cmp(&b.state),
            Self::Threads => a.threads.cmp(&b.threads),
            Self::Uid => a.uid.cmp(&b.uid),
            _ => match (self.measurement(a), self.measurement(b)) {
                (Some(a), Some(b)) => a.total_cmp(&b),
                // A missing sample is not zero, and comes last in either direction.
                (a, b) => return a.is_none().cmp(&b.is_none()),
            },
        };
        if descending { order.reverse() } else { order }
    }

    fn value(self, p: &Process) -> String {
        match self {
            Self::Pid => p.pid.to_string(),
            Self::Command => p.name.clone(),
            Self::Parent => p.parent.to_string(),
            Self::State => p.state.to_string(),
            Self::Threads => p.threads.to_string(),
            Self::Uid => p.uid.to_string(),
            _ => dash(self.measurement(p), |v| format!("{v:.1}")),
        }
    }
}

pub(crate) struct Text {
    pub x: u16,
    pub y: i32,
    pub width: u16,
    pub text: String,
    pub color: u32,
    emphasis: Emphasis,
    focused: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Emphasis {
    None,
    Selected,
    Highlighted,
}

impl Text {
    fn emphasis(&self, monitor_focused: bool) -> Emphasis {
        match self.emphasis {
            Emphasis::None if self.focused && monitor_focused => Emphasis::Highlighted,
            emphasis => emphasis,
        }
    }

    /// The background that marks this text, if any.
    pub fn background(&self, monitor_focused: bool) -> Option<u32> {
        match self.emphasis(monitor_focused) {
            Emphasis::Selected => Some(crate::panel::SELECTED),
            Emphasis::Highlighted => Some(crate::panel::HOVER),
            Emphasis::None => None,
        }
    }
}
pub(crate) struct Plot {
    pub x: u16,
    pub y: i32,
    pub width: u16,
    pub height: u16,
    /// First body row this plot may paint; scrolled detail plots stay below the summary.
    pub clip_top: u16,
    pub maximum: f32,
    pub series: Vec<ResourceTrend>,
}
struct Hit {
    x: u16,
    y: i32,
    width: u16,
    action: Action,
}
#[derive(Default)]
pub(crate) struct View {
    pub texts: Vec<Text>,
    pub plots: Vec<Plot>,
    hits: Vec<Hit>,
    pub body_x: u16,
    focus: Option<Action>,
}
fn hit_at(hits: &[Hit], x: u16, y: u16) -> Option<&Hit> {
    let y = i32::from(y);
    hits.iter()
        .rfind(|hit| hit.y == y && (hit.x..hit.x + hit.width).contains(&x))
}

impl View {
    /// Lights the control under `pointer`.
    fn hover(&mut self, pointer: Option<(u16, u16)>) {
        let Some(hit) = pointer.and_then(|(x, y)| hit_at(&self.hits, x, y)) else {
            return;
        };
        let (x, y, width) = (hit.x, hit.y, hit.width);
        for text in self
            .texts
            .iter_mut()
            .filter(|t| t.y == y && t.x >= x && t.x + t.width <= x + width)
        {
            if text.emphasis == Emphasis::Selected {
                continue;
            }
            if !matches!(hit.action, Action::Sort(_)) || text.color != GREEN {
                text.color = INK;
            }
            text.emphasis = Emphasis::Highlighted;
        }
    }

    pub fn text(&mut self, x: u16, y: i32, width: u16, text: impl Into<String>, color: u32) {
        self.texts.push(Text {
            x,
            y,
            width,
            text: text.into(),
            color,
            emphasis: Emphasis::None,
            focused: false,
        });
    }
    fn button(&mut self, x: u16, y: i32, width: u16, text: &str, action: Action, selected: bool) {
        let label = format!(" {}", fit_label(text, width.saturating_sub(1)));
        self.texts.push(Text {
            x,
            y,
            width,
            text: label,
            color: if selected { GREEN } else { MUTED },
            emphasis: if selected {
                Emphasis::Highlighted
            } else {
                Emphasis::None
            },
            focused: self.focus == Some(action),
        });
        self.hits.push(Hit {
            x,
            y,
            width,
            action,
        });
    }
    /// Character-wraps `text` into `width` columns and returns the next free row.
    fn lines(&mut self, x: u16, mut y: i32, width: u16, text: &str, color: u32) -> i32 {
        let mut line = String::new();
        let mut columns = 0;
        for ch in text.chars().filter(|ch| !ch.is_control()) {
            let advance = u16::from(scalar_width(ch));
            if columns + advance > width && !line.is_empty() {
                self.text(x, y, width, std::mem::take(&mut line), color);
                y += 1;
                columns = 0;
            }
            line.push(ch);
            columns += advance;
        }
        if !line.is_empty() {
            self.text(x, y, width, line, color);
            y += 1;
        }
        y
    }
    fn reading(&mut self, x: u16, y: i32, width: u16, key: &str, value: &str, color: u32) {
        let digits = (text_width(value) as u16).min(width);
        let label = width.saturating_sub(digits + 1);
        if label > 0 {
            self.text(x, y, label, key, MUTED);
        }
        self.text(x + width - digits, y, digits, value, color);
    }

    fn core_bars(&mut self, x: u16, y: i32, width: u16, cores: &[(String, Option<f32>)]) -> i32 {
        if cores.is_empty() {
            return self.lines(x, y, width, "Waiting for core sample", MUTED);
        }
        let names = cores
            .iter()
            .map(|(name, _)| name.len() as u16)
            .max()
            .unwrap();
        // A full core label, a space, and at least eight meter cells per column.
        let gutter = 2;
        let columns = ((width + gutter) / (names + 1 + 8 + gutter)).clamp(1, 4);
        let cell = (width - gutter * (columns - 1)) / columns;
        let label = names.min(cell.saturating_sub(2));
        let bar = (cell - label - 1).min(20);
        for (i, (name, value)) in cores.iter().enumerate() {
            let col = x + (i % usize::from(columns)) as u16 * (cell + gutter);
            let row = y + (i / usize::from(columns)) as i32;
            self.text(col, row, label, name, MUTED);
            let start = col + label + 1;
            let Some(value) = value else {
                self.text(start, row, bar, "—", MUTED);
                continue;
            };
            let fill = (value.clamp(0., 100.) * f32::from(bar) / 100.).round() as u16;
            if fill > 0 {
                self.text(start, row, fill, "━".repeat(usize::from(fill)), GREEN);
            }
            if fill < bar {
                self.text(
                    start + fill,
                    row,
                    bar - fill,
                    "─".repeat(usize::from(bar - fill)),
                    0x46524a,
                );
            }
        }
        y + cores.len().div_ceil(usize::from(columns)) as i32
    }
    fn table<const N: usize>(
        &mut self,
        x: u16,
        mut y: i32,
        width: u16,
        headings: [&str; N],
        rows: &[[String; N]],
    ) -> i32 {
        let cells = || {
            std::iter::once(headings)
                .chain(rows.iter().map(|row| row.each_ref().map(String::as_str)))
        };
        let mut widths = [0; N];
        for row in cells() {
            for (w, value) in widths.iter_mut().zip(row) {
                *w = (*w).max(text_width(value) as u16);
            }
        }
        let needed = widths.iter().sum::<u16>() + 2 * (N as u16 - 1);
        if needed > width {
            for row in rows {
                y = self.lines(x, y, width, &row[0], INK);
                for i in 1..N {
                    y = self.lines(
                        x + 1,
                        y,
                        width - 1,
                        &format!("{}  {}", headings[i], row[i]),
                        MUTED,
                    );
                }
            }
            return y;
        }
        widths[0] += width - needed;
        for (i, row) in cells().enumerate() {
            let mut col = x;
            for (j, value) in row.into_iter().enumerate() {
                let len = text_width(value) as u16;
                let inset = if j == 0 { 0 } else { widths[j] - len };
                self.text(col + inset, y, len, value, if i == 0 { MUTED } else { INK });
                col += widths[j] + 2;
            }
            y += 1;
        }
        y
    }
    fn details(&mut self, x: u16, mut y: i32, width: u16, rows: &[(&str, String)]) -> i32 {
        let key_width = (width / 2).min(24);
        let value_width = width.saturating_sub(key_width);
        for (key, value) in rows {
            if text_width(value) > usize::from(value_width)
                || text_width(key) >= usize::from(key_width)
            {
                y = self.lines(x, y, width, key, MUTED);
                y = self.lines(x, y, width, value, INK);
            } else {
                self.text(x, y, key_width - 1, *key, MUTED);
                self.text(x + key_width, y, value_width, value, INK);
                y += 1;
            }
        }
        y
    }
}

pub(crate) struct Monitor {
    pub stats: SystemStats,
    pub open: bool,
    height: u16,
    focus: Action,
    pub searching: bool,
    selecting_control: bool,
    pub dragging: bool,
    tab: Page,
    pub scroll: usize,
    pub range: u32,
    sort: ProcessField,
    descending: bool,
    query: TextField,
    selected: Option<(u32, u64)>,
    process_order: Vec<usize>,
    process_revision: Option<u64>,
    /// The focused or selected process and its row, which re-sorting keeps in place.
    anchor: Option<(u32, i32)>,
    reveal: bool,
    width: u16,
    /// The controls of the last drawn body and footer.
    hits: [Vec<Hit>; 2],
}
impl Monitor {
    pub fn new() -> io::Result<Self> {
        Ok(Self {
            stats: SystemStats::new()?,
            open: false,
            height: MIN_ROWS,
            focus: Action::Tab(Page::Cpu),
            searching: false,
            selecting_control: true,
            dragging: false,
            tab: Page::Cpu,
            scroll: 0,
            range: 60,
            sort: ProcessField::Cpu,
            descending: true,
            query: TextField::default(),
            selected: None,
            process_order: Vec::new(),
            process_revision: None,
            anchor: None,
            reveal: false,
            width: 80,
            hits: Default::default(),
        })
    }

    /// The control at `x`, `y` of the last drawn body, or of the footer.
    pub fn hit(&self, footer: bool, x: u16, y: u16) -> Option<Action> {
        hit_at(&self.hits[usize::from(footer)], x, y).map(|hit| hit.action)
    }
    pub fn footer(
        &mut self,
        width: u16,
        available: u16,
        remote: bool,
        pointer: Option<u16>,
    ) -> View {
        let mut view = View {
            focus: self.open.then_some(self.focus),
            ..View::default()
        };
        if available >= 4 {
            let toggle = if self.open {
                Action::Close
            } else {
                Action::Tab(self.tab)
            };
            let arrow = width - 4;
            view.button(
                arrow,
                0,
                3,
                crate::panel::expand_icon(self.open),
                toggle,
                false,
            );
            let local = if remote { 6 } else { 0 };
            let room = (available - 4).saturating_sub(local);
            let mut x = arrow;
            if !self.open {
                const METRIC_WIDTH: u16 = 7; // One leading space, an icon and " 100%".
                let pages = [Page::Cpu, Page::Memory, Page::Disk, Page::Swap];
                let count = (room / METRIC_WIDTH).min(pages.len() as u16);
                x -= count * METRIC_WIDTH;
                for (i, (label, page)) in self
                    .stats
                    .summary
                    .iter()
                    .zip(pages)
                    .take(usize::from(count))
                    .enumerate()
                {
                    view.button(
                        x + i as u16 * METRIC_WIDTH,
                        0,
                        METRIC_WIDTH,
                        label,
                        Action::Tab(page),
                        false,
                    );
                }
            } else if self.tab == Page::Processes {
                x = self.process_footer(&mut view, arrow, room);
            } else if available >= 25 + local {
                x = width - 25;
                let mut column = x;
                for (seconds, label) in RANGES {
                    let cells = label.len() as u16 + 2;
                    view.button(
                        column,
                        0,
                        cells,
                        label,
                        Action::Range(seconds),
                        self.range == seconds,
                    );
                    column += cells + 1;
                }
            }
            if remote && available >= 4 + local && (self.open || x < arrow) {
                view.text(x - local, 0, local, "Local", MUTED);
            }
        }
        view.hover(pointer.map(|x| (x, 0)));
        self.hits[1] = std::mem::take(&mut view.hits);
        view
    }
    pub fn insert_query(&mut self, text: &str) {
        if self.query.insert(text) {
            self.query_changed();
        }
    }
    fn query_changed(&mut self) {
        self.process_revision = None;
        self.scroll = 0;
        self.anchor = None;
        if self.selected.take().is_some() {
            self.stats.set_sampling(self.showing_processes(), None);
        }
    }
    pub fn toggle(&mut self) {
        self.open = !self.open;
        self.searching = false;
        self.selecting_control = true;
        if self.open && self.focus == Action::Close {
            self.focus = Action::Tab(self.tab);
        }
        self.sync_stats();
    }
    /// Resizes to `rows` of `total` and returns whether the height changed.
    pub fn resize(&mut self, rows: u16, total: u16) -> bool {
        let old = self.rows(total);
        let was_expanded = self.height > MIN_ROWS;
        self.height = rows.min(total).max(MIN_ROWS);
        if was_expanded != (self.height > MIN_ROWS) {
            self.scroll = 0;
            if self.tab == Page::Processes {
                self.sync_stats();
            }
        }
        self.rows(total) != old
    }
    pub fn rows(&self, total: u16) -> u16 {
        if !self.open {
            return 0;
        }
        // Keep a divider and at least four terminal rows, or temporarily cover the workspace.
        if total.saturating_sub(self.height) < 5 {
            total
        } else {
            self.height
        }
    }
    pub fn action(&mut self, action: Action) {
        self.searching = false;
        self.focus = action;
        self.selecting_control = false;
        self.reveal = true;
        match action {
            Action::Close => self.open = false,
            Action::Tab(tab) => {
                self.open = true;
                self.tab = tab;
                self.scroll = 0;
                self.anchor = None;
            }
            Action::Range(range) => self.range = range,
            Action::Sort(sort) => {
                self.descending = if self.sort == sort {
                    !self.descending
                } else {
                    sort.descending()
                };
                self.sort = sort;
                self.process_revision = None;
                self.scroll = 0;
                self.anchor = None;
            }
            Action::Search => self.searching = true,
            Action::ClearSearch => {
                self.query = TextField::default();
                self.query_changed();
                self.focus = Action::Search;
                self.searching = true;
            }
            Action::Process(pid) => {
                self.selected = if self.selected.is_some_and(|selected| selected.0 == pid) {
                    None
                } else {
                    let processes = &self.stats.sample.processes;
                    processes
                        .binary_search_by_key(&pid, |p| p.pid)
                        .ok()
                        .map(|index| (pid, processes[index].start))
                };
            }
        }
        self.sync_stats();
    }
    pub fn showing_processes(&self) -> bool {
        self.open && self.tab == Page::Processes
    }
    /// Scans processes and reads the selected one's details only while the process page is visible.
    fn sync_stats(&mut self) {
        let visible = self.showing_processes();
        if visible {
            self.rebuild_processes();
        }
        let identity = self.selected.filter(|&id| {
            visible && self.height > MIN_ROWS && self.processes().any(|p| (p.pid, p.start) == id)
        });
        self.stats.set_sampling(visible, identity);
    }
    /// Filters and sorts the processes of a new sample, query or order.
    fn rebuild_processes(&mut self) {
        let revision = self.stats.process_revision;
        if self.process_revision == Some(revision) {
            return;
        }
        let processes = &self.stats.sample.processes;
        self.selected = self
            .selected
            .filter(|identity| processes.iter().any(|p| (p.pid, p.start) == *identity));
        let query = self.query.text.trim().to_lowercase();
        let numeric = query.bytes().all(|byte| byte.is_ascii_digit());
        let id_matches = |id: u32| numeric && id.to_string().contains(&query);
        self.process_order = (0..processes.len())
            .filter(|&i| {
                let p = &processes[i];
                query.is_empty()
                    || p.name.to_lowercase().contains(&query)
                    || id_matches(p.pid)
                    || id_matches(p.uid)
            })
            .collect();
        self.process_order.sort_unstable_by(|&a, &b| {
            let (a, b) = (&processes[a], &processes[b]);
            self.sort
                .compare(a, b, self.descending)
                .then_with(|| a.pid.cmp(&b.pid))
        });
        self.process_revision = Some(revision);
    }
    fn processes(&self) -> impl Clone + ExactSizeIterator<Item = &Process> {
        self.process_order
            .iter()
            .map(|&index| &self.stats.sample.processes[index])
    }
    /// The controls Tab and j/k cycle through; a list is one stop, at its focused row.
    fn controls(&mut self) -> Vec<Action> {
        let mut controls: Vec<_> = PAGES.iter().map(|&(page, ..)| Action::Tab(page)).collect();
        if self.tab != Page::Processes
            && self.hits[1]
                .iter()
                .any(|hit| matches!(hit.action, Action::Range(_)))
        {
            controls.extend(RANGES.map(|(seconds, _)| Action::Range(seconds)));
        }
        if self.tab == Page::Processes {
            controls.push(Action::Search);
            let (_, columns) = process_layout(body_span(self.width).1, self.sort);
            if columns.is_empty() {
                return controls;
            }
            controls.extend(columns.iter().map(|column| Action::Sort(column.field)));
            self.rebuild_processes();
            let rows = self.processes();
            let listed = |pid: &u32| rows.clone().any(|p| p.pid == *pid);
            let focused = match self.focus {
                Action::Process(pid) => Some(pid),
                _ => None,
            };
            let pid = focused
                .filter(listed)
                .or(self.selected.map(|selected| selected.0).filter(listed))
                .or_else(|| rows.clone().next().map(|p| p.pid));
            controls.extend(pid.map(Action::Process));
        }
        controls
    }
    fn cycle(&mut self, backwards: bool) {
        self.searching = false;
        self.selecting_control = true;
        let controls = self.controls();
        let current = controls
            .iter()
            .position(|&action| action == self.focus)
            .unwrap_or(0);
        let step = if backwards { controls.len() - 1 } else { 1 };
        self.focus = controls[(current + step) % controls.len()];
        self.reveal = true;
    }
    fn move_process(&mut self, delta: isize) {
        self.rebuild_processes();
        let (order, processes) = (&self.process_order, &self.stats.sample.processes);
        let current = order
            .iter()
            .position(|&i| Action::Process(processes[i].pid) == self.focus)
            .unwrap_or(0);
        let index = current
            .saturating_add_signed(delta)
            .min(order.len().saturating_sub(1));
        let Some((pid, start)) = order
            .get(index)
            .map(|&i| (processes[i].pid, processes[i].start))
        else {
            return;
        };
        self.focus = Action::Process(pid);
        if self.selected.is_some() {
            self.selected = Some((pid, start));
        }
        self.searching = false;
        self.reveal = true;
        self.sync_stats();
    }
    pub fn key(&mut self, symbol: u32, text: &str, control: bool) {
        let delta: isize = match symbol {
            keysym::UP | 0x6b => -1,
            keysym::DOWN | 0x6a => 1,
            keysym::PAGE_UP => -6,
            keysym::PAGE_DOWN => 6,
            _ => 0,
        };
        match symbol {
            keysym::ESCAPE if self.searching => self.searching = false,
            keysym::ESCAPE => self.action(Action::Close),
            keysym::TAB | keysym::LEFT_TAB => self.cycle(symbol == keysym::LEFT_TAB),
            keysym::RETURN if self.searching => {
                self.searching = false;
                self.rebuild_processes();
                let first = self.processes().next().map(|p| p.pid);
                if let Some(pid) = first {
                    self.focus = Action::Process(pid);
                    self.reveal = true;
                }
            }
            _ if self.searching => {
                if self.query.key(symbol, control) {
                    self.query_changed();
                } else {
                    self.insert_query(text);
                }
            }
            0x68 => self.selecting_control = true,
            0x6a | 0x6b if self.selecting_control => self.cycle(symbol == 0x6b),
            0x6c | keysym::RETURN | 0x20 => self.action(self.focus),
            _ if delta != 0 => match self.focus {
                Action::Tab(tab) if delta.abs() == 1 => {
                    self.action(Action::Tab(tab.step(delta > 0)));
                }
                Action::Process(_) => self.move_process(delta),
                _ => self.scroll = self.scroll.saturating_add_signed(delta),
            },
            keysym::LEFT | keysym::RIGHT => match self.focus {
                Action::Tab(tab) => self.action(Action::Tab(tab.step(symbol == keysym::RIGHT))),
                _ if symbol == keysym::LEFT => self.focus = Action::Tab(self.tab),
                _ => self.cycle(false),
            },
            0x2f if self.tab == Page::Processes => self.action(Action::Search),
            _ => (),
        }
    }
    fn graph(
        &self,
        view: &mut View,
        y: i32,
        title: &str,
        series: Vec<ResourceTrend>,
        facts: &[(&str, String)],
    ) -> i32 {
        let (x, width) = body_span(self.width);
        let split = width >= 20;
        let reading_width = if split { (width / 2).min(20) } else { width };
        let first = &series[0];
        let mut bottom = y;
        if series.len() == 1 {
            view.reading(
                x,
                bottom,
                reading_width,
                title,
                &trend_value(first.value, first.unit),
                series_color(first.name),
            );
            bottom += 1;
        } else {
            view.text(x, bottom, reading_width, title, INK);
            bottom += 1;
            for trend in &series {
                view.reading(
                    x,
                    bottom,
                    reading_width,
                    trend.name,
                    &trend_value(trend.value, trend.unit),
                    series_color(trend.name),
                );
                bottom += 1;
            }
        }
        for (key, value) in facts {
            view.reading(x, bottom, reading_width, key, value, INK);
            bottom += 1;
        }
        if !split {
            return bottom;
        }
        let (x, width) = (x + reading_width + 3, width - reading_width - 3);
        let height = 4;
        let percent_unit = first.unit == "%";
        let maximum = if percent_unit {
            100.
        } else {
            let peak = series
                .iter()
                .flat_map(|trend| &trend.points)
                .filter_map(|(_, value)| *value)
                .fold(0.125, f32::max);
            peak.log2().ceil().exp2()
        };
        let scale = if percent_unit {
            "100%".into()
        } else if maximum < 1. {
            format!("{:.0}K", maximum * 1024.)
        } else {
            format!("{maximum:.0}M")
        };
        let scale_width = text_width(&scale) as u16;
        let axis = if width >= scale_width + 1 + 8 {
            scale_width + 1
        } else {
            0
        };
        let (plot_x, plot_width, axis_y) = (x + axis, width - axis, y + i32::from(height));
        if axis > 0 {
            view.text(x, y, scale_width, scale, MUTED);
            view.text(plot_x - 2, axis_y - 1, 1, "0", MUTED);
        }
        // Choose tick spacing from the actual plot width so labels never collide.
        let target = self
            .range
            .div_ceil(u32::from((plot_width / 10).clamp(1, 4)));
        let step = [1, 2, 5, 10, 15, 30, 60, 120, 180, 300, 600, 900]
            .into_iter()
            .find(|&n| n >= target)
            .unwrap_or(self.range);
        let ages = std::iter::once(self.range).chain((0..self.range).step_by(step as usize).rev());
        let mut end = 0;
        for age in ages.filter(|&age| age == 0 || plot_width >= 8) {
            let label = match age {
                0 => "now".into(),
                60.. => format!("−{}m", age / 60),
                _ => format!("−{age}s"),
            };
            let cells = (text_width(&label) as u16).min(plot_width);
            let column = (1. - age as f32 / self.range as f32) * f32::from(plot_width - 1);
            let column = (column as u16).min(plot_width - cells);
            if age == 0 || column >= end && column + cells + 4 < plot_width {
                view.text(plot_x + column, axis_y, cells, label, MUTED);
                end = column + cells + 2;
            }
        }
        if series
            .iter()
            .all(|trend| trend.points.iter().all(|(_, value)| value.is_none()))
        {
            let middle = y + i32::from(height / 2);
            let waiting = if plot_width >= 19 {
                "Waiting for samples"
            } else {
                "Waiting"
            };
            view.text(plot_x, middle, plot_width, waiting, MUTED);
        }
        view.plots.push(Plot {
            x: plot_x,
            y,
            width: plot_width,
            height,
            clip_top: 0,
            maximum,
            series,
        });
        bottom.max(axis_y + 1)
    }
    fn follow_process(&mut self, hits: &[Hit]) {
        let pid = match self.focus {
            Action::Process(pid) => Some(pid),
            _ => self.selected.map(|selected| selected.0),
        };
        let anchor = pid.and_then(|pid| {
            let hit = hits.iter().find(|hit| hit.action == Action::Process(pid))?;
            Some((pid, hit.y))
        });
        if let (Some((pid, y)), Some((old_pid, old_y))) = (anchor, self.anchor)
            && pid == old_pid
        {
            self.scroll = self.scroll.saturating_add_signed((y - old_y) as isize);
        }
        self.anchor = anchor;
    }
    pub fn view(&mut self, width: u16, height: u16, pointer: Option<(u16, u16)>) -> View {
        let mut view = View {
            focus: Some(self.focus),
            ..View::default()
        };
        if width < 12 || height < 3 {
            self.hits[0].clear();
            return view;
        }
        self.width = width;
        let (x, w) = body_span(width);
        view.body_x = x;
        let (brief, columns) = if self.tab == Page::Processes {
            self.rebuild_processes();
            process_layout(w, self.sort)
        } else {
            (0, Vec::new())
        };
        if let Action::Sort(field) = self.focus
            && !columns.iter().any(|c| c.field == field)
        {
            self.focus = if columns.is_empty() {
                Action::Search
            } else {
                Action::Sort(self.sort)
            };
        }
        let sample = &self.stats.sample;
        let visible = usize::from(height);
        let active = match self.focus {
            Action::Tab(page) => page,
            _ => self.tab,
        };
        let first = (active.index() + 1).saturating_sub(visible);
        for (i, &(page, name, short)) in PAGES.iter().skip(first).take(visible).enumerate() {
            let y = i as i32;
            let room = usize::from(x - 4);
            let label = if name.len() <= room {
                name
            } else if short.len() <= room {
                short
            } else {
                &short[..1]
            };
            let selected = self.tab == page;
            let marker = if selected { "▎" } else { " " };
            let action = Action::Tab(page);
            view.texts.push(Text {
                x: 0,
                y,
                width: x - 2,
                text: format!("{marker} {label}"),
                color: if selected { GREEN } else { MUTED },
                emphasis: Emphasis::None,
                focused: self.focus == action,
            });
            view.hits.push(Hit {
                x: 0,
                y,
                width: x - 2,
                action,
            });
        }
        let mut body = View {
            focus: view.focus,
            ..View::default()
        };
        let trends = |indices| self.stats.system_trends(self.range, indices);
        let expanded = self.height > MIN_ROWS && height > MIN_ROWS;
        let details_y = i32::from(MIN_ROWS);
        match self.tab {
            Page::Cpu => {
                let cores = &sample.cpu_cores;
                let load = sample.load.as_ref();
                let facts = [
                    (
                        "Cores",
                        dash((!cores.is_empty()).then_some(cores.len()), |n| {
                            n.to_string()
                        }),
                    ),
                    ("Load 1m", dash(load, |l| l.averages[0].clone())),
                    ("I/O wait", percent(sample.io_wait)),
                ];
                self.graph(&mut body, 0, "CPU usage", trends(0..1), &facts);
                if expanded {
                    let y = body.core_bars(x, details_y, w, cores);
                    body.details(
                        x,
                        y + 1,
                        w,
                        &[
                            ("Load 1/5/15m", dash(load, |l| l.averages.join(" / "))),
                            ("Pressure 10s", percent(sample.cpu_pressure)),
                            ("Threads run/total", dash(load, |l| l.threads.clone())),
                        ],
                    );
                }
            }
            Page::Memory => {
                let reading = capacity_readings(sample.memory, "Available");
                self.graph(&mut body, 0, "Memory", trends(1..2), &reading);
                if expanded {
                    let [free, cached, buffers] = sample.memory_counters;
                    body.details(
                        x,
                        details_y,
                        w,
                        &[
                            ("Free", dash(free, gib)),
                            ("Cached", dash(cached, gib)),
                            ("Buffers", dash(buffers, gib)),
                            ("Pressure 10s", trend_value(sample.memory_pressure, "%")),
                        ],
                    );
                }
            }
            Page::Swap if sample.swap.is_some_and(|u| u.total == 0) => {
                body.lines(x, 0, w, "Swap is disabled", MUTED);
            }
            Page::Swap => {
                let reading = capacity_readings(sample.swap, "Free");
                self.graph(&mut body, 0, "Swap", trends(4..5), &reading);
                if expanded {
                    self.graph(&mut body, details_y, "Paging traffic", trends(5..7), &[]);
                }
            }
            Page::Disk => {
                self.graph(&mut body, 0, "Disk throughput", trends(2..4), &[]);
                if expanded {
                    let y = if sample.disks.is_empty() {
                        body.lines(x, details_y, w, "No physical disks", MUTED)
                    } else {
                        let rows: Vec<_> = sample
                            .disks
                            .iter()
                            .map(|d| {
                                let [read, write] = d.rates.map(|rate| trend_value(rate, "MiB/s"));
                                [d.name.clone(), read, write, percent(d.utilization)]
                            })
                            .collect();
                        body.table(x, details_y, w, ["Device", "Read", "Write", "Busy"], &rows)
                    };
                    body.details(x, y + 1, w, &self.stats.disk_details());
                }
            }
            Page::Network => {
                if sample.networks.is_empty() {
                    body.lines(x, 0, w, "No physical network interfaces", MUTED);
                } else {
                    let all = self.stats.network_trends(self.range, None);
                    self.graph(&mut body, 0, "Network", all, &[]);
                    if expanded {
                        let mut y = details_y;
                        for network in &sample.networks {
                            if sample.networks.len() > 1 {
                                let series = self.stats.network_trends(self.range, Some(network));
                                y = self.graph(&mut body, y, &network.name, series, &[]);
                            } else {
                                y = body.lines(x, y, w, &network.name, INK);
                            }
                            y = body.table(x, y, w, ["Counter", "RX", "TX"], &network.counters())
                                + 1;
                        }
                    }
                }
            }
            Page::Processes => {
                self.process_brief(&mut view, x, brief, height);
                if !columns.is_empty() {
                    for y in 0..height {
                        view.text(x + brief + 1, i32::from(y), 1, "│", BORDER);
                    }
                    let inset = brief + 3;
                    self.process_view(&mut body, x + inset, w - inset, &columns, expanded);
                }
            }
        }
        let content_height = body
            .texts
            .iter()
            .map(|t| t.y + 1)
            .chain(body.hits.iter().map(|hit| hit.y + 1))
            .fold(0, i32::max);
        // A focused process that exited or no longer matches gives the focus to the filter.
        if let Action::Process(pid) = self.focus
            && !columns.is_empty()
            && !body.hits.iter().any(|hit| hit.action == self.focus)
        {
            self.focus = Action::Search;
            if self.selected.is_some_and(|selected| selected.0 == pid) {
                self.selected = None;
                self.sync_stats();
            }
            self.reveal = true;
        }
        self.follow_process(&body.hits);
        // Rows above `pinned` stay put; the rest scroll and are clipped below the pinned rows.
        let pinned = if self.tab == Page::Processes {
            PROCESS_HEADER
        } else if expanded {
            details_y
        } else {
            0
        };
        if std::mem::take(&mut self.reveal)
            && let Some(hit) = body.hits.iter().find(|hit| hit.action == self.focus)
        {
            let show_details = expanded
                && self
                    .selected
                    .is_some_and(|selected| hit.action == Action::Process(selected.0));
            let reveal_rows = if show_details { 4 } else { 1 };
            let bottom = hit.y + reveal_rows.min(i32::from(height) - pinned);
            if hit.y >= pinned && hit.y < self.scroll as i32 + pinned {
                self.scroll = (hit.y - pinned).max(0) as usize;
            }
            if bottom > self.scroll as i32 + i32::from(height) {
                self.scroll = (bottom - i32::from(height)).max(0) as usize;
            }
        }
        self.scroll = self
            .scroll
            .min((content_height - i32::from(height)).max(0) as usize);
        let offset = -(self.scroll as i32);
        let place = |y: i32| {
            let fixed = y < pinned;
            let y = if fixed { y } else { y + offset };
            (y >= if fixed { 0 } else { pinned } && y < i32::from(height)).then_some(y)
        };
        view.texts.extend(body.texts.into_iter().filter_map(|text| {
            Some(Text {
                y: place(text.y)?,
                ..text
            })
        }));
        for mut plot in body.plots {
            if plot.y >= pinned {
                plot.y += offset;
                plot.clip_top = pinned as u16;
            }
            if plot.y < i32::from(height)
                && plot.y + i32::from(plot.height) > i32::from(plot.clip_top)
            {
                view.plots.push(plot);
            }
        }
        view.hits.extend(body.hits.into_iter().filter_map(|hit| {
            Some(Hit {
                y: place(hit.y)?,
                ..hit
            })
        }));
        if self.scroll > 0 {
            view.text(width - 1, pinned, 1, "↑", MUTED);
        }
        if content_height > self.scroll as i32 + i32::from(height) {
            view.text(width - 1, i32::from(height - 1), 1, "↓", MUTED);
        }
        // Every process hit is kept for focus anchoring; text is built only for visible rows.
        if self.tab == Page::Processes {
            let processes = &self.stats.sample.processes;
            for hit in &view.hits {
                if let Action::Process(pid) = hit.action {
                    let process =
                        &processes[processes.binary_search_by_key(&pid, |p| p.pid).unwrap()];
                    let selected = self.selected.is_some_and(|selected| selected.0 == pid);
                    let mut x = hit.x;
                    for column in &columns {
                        use ProcessField::*;
                        let color = match column.field {
                            Command if selected => GREEN,
                            Pid | Uid | Parent | State => MUTED,
                            _ => INK,
                        };
                        view.texts.push(Text {
                            x,
                            y: hit.y,
                            width: column.width,
                            text: column.align(column.field.value(process)),
                            color,
                            emphasis: if selected {
                                Emphasis::Selected
                            } else {
                                Emphasis::None
                            },
                            focused: self.focus == hit.action,
                        });
                        x += column.width;
                    }
                }
            }
        }
        view.hover(pointer);
        self.hits[0] = std::mem::take(&mut view.hits);
        view
    }
    fn process_footer(&self, view: &mut View, right: u16, room: u16) -> u16 {
        if room < 4 {
            return right;
        }
        let width = room.min(21);
        let x = right - width;
        let clear = !self.query.text.is_empty() && width >= MIN_FILTER_WIDTH;
        let field = if clear { width - 3 } else { width };
        let filter = if self.searching {
            self.query.label("", usize::from(field - 1)).0
        } else if !self.query.text.is_empty() {
            format!("⌕ {}", self.query.text)
        } else if field >= 9 {
            "⌕ Filter".into()
        } else {
            "⌕".into()
        };
        view.button(x, 0, field, &filter, Action::Search, self.searching);
        if clear {
            view.button(x + field, 0, 3, "×", Action::ClearSearch, false);
        }
        x
    }
    fn process_brief(&self, view: &mut View, x: u16, width: u16, height: u16) {
        let all = &self.stats.sample.processes;
        let (mut running, mut sleeping, mut blocked, mut threads) = (0, 0, 0, 0);
        for p in all {
            running += u32::from(p.state == 'R');
            sleeping += u32::from(p.state == 'S');
            blocked += u32::from(p.state == 'D');
            threads += p.threads;
        }
        let total = if self.query.text.trim().is_empty() {
            ("Processes", "Proc", all.len().to_string())
        } else {
            let matches = self.process_order.len();
            let ratio = format!("{matches}/{}", all.len());
            let short = "Hits";
            let count = if short.len() + ratio.len() < usize::from(width) {
                ratio
            } else {
                matches.to_string()
            };
            ("Matches", short, count)
        };
        let readings = [
            total,
            ("Running", "Run", running.to_string()),
            ("Sleeping", "Slp", sleeping.to_string()),
            ("Threads", "Thr", threads.to_string()),
            ("Blocked", "Blk", blocked.to_string()),
        ];
        for (y, (label, short, value)) in readings.into_iter().take(usize::from(height)).enumerate()
        {
            let key = if label.len() + value.len() < usize::from(width) {
                label
            } else {
                short
            };
            view.reading(
                x,
                y as i32,
                width,
                key,
                &value,
                if y == 0 { GREEN } else { INK },
            );
        }
    }
    fn process_view(
        &self,
        body: &mut View,
        x: u16,
        width: u16,
        columns: &[ProcessColumn],
        expanded: bool,
    ) {
        let mut left = x;
        for column in columns {
            let action = Action::Sort(column.field);
            let sorted = self.sort == column.field;
            let label = if sorted {
                let arrow = if self.descending { '↓' } else { '↑' };
                format!("{arrow} {}", column.label)
            } else {
                column.label.to_owned()
            };
            body.texts.push(Text {
                x: left,
                y: 0,
                width: column.width,
                text: column.align(label),
                color: if sorted { GREEN } else { MUTED },
                emphasis: Emphasis::None,
                focused: self.selecting_control && self.focus == action,
            });
            body.hits.push(Hit {
                x: left,
                y: 0,
                width: column.width,
                action,
            });
            left += column.width;
        }
        let processes = self.processes();
        if processes.len() == 0 {
            let empty = if self.stats.sample.processes.is_empty() {
                "Waiting for process sample"
            } else {
                "No matching processes"
            };
            body.text(x, PROCESS_HEADER, width, empty, MUTED);
            return;
        }
        let mut y = PROCESS_HEADER;
        for p in processes {
            body.hits.push(Hit {
                x,
                y,
                width,
                action: Action::Process(p.pid),
            });
            y += 1;
            if !expanded || self.selected != Some((p.pid, p.start)) {
                continue;
            }
            let (x, inner) = (x + 1, width - 2);
            let title = format!("Selected process · {}", p.name);
            y = body.lines(x, y, inner, &title, GREEN);
            let cpu = dash(p.cpu, |cpu| format!("{cpu:.1}%"));
            let directory = p.directory.as_deref().map_or_else(
                || "unavailable".into(),
                |directory| directory.to_string_lossy().into_owned(),
            );
            let rows = [
                (
                    "CPU / RSS",
                    format!("{cpu} / {:.1} MiB", p.rss as f64 / MIB),
                ),
                (
                    "PID / parent / user",
                    format!("{} / {} / {}", p.pid, p.parent, p.uid),
                ),
                ("State / threads", format!("{} / {}", p.state, p.threads)),
                ("Directory", directory),
                ("Command", p.command.clone()),
            ];
            y = body.details(x, y, inner, &rows);
            let io = |rate: Option<f64>| dash(rate, |rate| format!("{:.2}", rate / MIB));
            let text = format!("I/O read/write: {} / {} MiB/s", io(p.read), io(p.write));
            y = body.lines(x, y, inner, &text, MUTED);
            y += 1;
        }
    }
}

fn body_span(width: u16) -> (u16, u16) {
    let x = match width {
        ..32 => 6,
        32..64 => 8,
        _ => 12,
    };
    (x, width - x - 2)
}

struct ProcessColumn {
    field: ProcessField,
    label: &'static str,
    /// Includes the trailing gutter, so adjoining fields share a continuous row background.
    width: u16,
}

impl ProcessColumn {
    fn align(&self, value: String) -> String {
        let cells = self.width - 1;
        if text_width(&value) > usize::from(cells) {
            return format!("{}…", fit_label(&value, cells - 1));
        }
        if matches!(self.field, ProcessField::Pid | ProcessField::Command) {
            value
        } else {
            format!("{value:>width$}", width = usize::from(cells))
        }
    }
}

fn process_layout(width: u16, sort: ProcessField) -> (u16, Vec<ProcessColumn>) {
    use ProcessField::*;
    if width < 26 {
        return (width, Vec::new());
    }
    // Share the narrowest layouts between an eight-cell brief and a shorter CMD.
    let brief = (width / 4).clamp(12, 18).min((width - 21).max(8));
    let mut room = width - brief - 3;
    const PRIMARY: u16 = 77; // The eight primary columns with full headings.
    let compact = room < PRIMARY;
    // Give a 15-character process name room before adding PPID, then both I/O rates.
    let parent = room >= PRIMARY + 4 + 8;
    let split_io = room >= PRIMARY + 4 + 8 + 14 + 15;
    let mut columns: Vec<ProcessColumn> = Vec::new();
    // Reserve the command and current sort key before adding columns by priority.
    for field in [
        Command, sort, Cpu, Rss, Io, Pid, Threads, State, Uid, Parent, Read, Write,
    ] {
        if columns.iter().any(|c| c.field == field) {
            continue;
        }
        let (label, width) = match field {
            Pid => ("PID", 8),
            Command if compact => ("CMD", (room - 9).min(9)),
            Command => ("COMMAND", 12),
            Parent if !parent && sort != Parent => continue,
            Parent => ("PPID", 8),
            State if compact => ("ST", 6),
            State => ("STATE", 9),
            Cpu if compact => ("CPU%", 8),
            Cpu => ("CPU %", 9),
            Rss if compact => ("RSS", 8),
            Rss => ("RSS MiB", 11),
            Io if compact => ("I/O", 7),
            Io => ("I/O MiB/s", 13),
            Read | Write if !split_io && field != sort => continue,
            Read if compact => ("READ", 8),
            Read => ("READ MiB/s", 14),
            Write if compact => ("WRITE", 9),
            Write => ("WRITE MiB/s", 15),
            Threads => ("THR", 7),
            Uid => ("UID", 8),
        };
        if width <= room {
            columns.push(ProcessColumn {
                field,
                label,
                width,
            });
            room -= width;
        }
    }
    columns[0].width += room;
    columns.sort_unstable_by_key(|column| column.field);
    (brief, columns)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keyboard_control_cycle_activates_tabs_ranges_and_filter() {
        let mut monitor = Monitor::new().unwrap();
        monitor.key(u32::from('/'), "/", false);
        monitor.toggle();
        monitor.view(80, 18, None);
        monitor.key(u32::from('j'), "j", false);
        assert_eq!(
            (monitor.focus, monitor.tab),
            (Action::Tab(Page::Memory), Page::Cpu)
        );
        let view = monitor.view(80, 18, None);
        let hit = monitor.hits[0]
            .iter()
            .find(|hit| hit.action == Action::Tab(Page::Memory))
            .unwrap();
        let text = view
            .texts
            .iter()
            .find(|text| text.x == hit.x && text.y == hit.y)
            .unwrap();
        assert!(text.emphasis(true) == Emphasis::Highlighted);
        assert!(text.emphasis(false) == Emphasis::None);
        monitor.key(u32::from('l'), "l", false);
        assert_eq!(monitor.tab, Page::Memory);
        monitor.key(u32::from('h'), "h", false);
        monitor.key(u32::from('k'), "k", false);
        assert_eq!(
            (monitor.focus, monitor.tab),
            (Action::Tab(Page::Cpu), Page::Memory)
        );
        monitor.key(keysym::TAB, "", false);
        monitor.key(keysym::RETURN, "", false);
        assert_eq!(monitor.tab, Page::Memory);
        for page in [
            Page::Swap,
            Page::Disk,
            Page::Network,
            Page::Processes,
            Page::Cpu,
        ] {
            monitor.key(keysym::RIGHT, "", false);
            assert_eq!(monitor.tab, page);
        }
        monitor.footer(80, 80, false, None);
        assert!(
            monitor.hits[1]
                .iter()
                .any(|hit| hit.action == Action::Range(300))
        );
        monitor.key(keysym::LEFT, "", false);
        assert_eq!(monitor.tab, Page::Processes);
        monitor.key(u32::from('/'), "", false);
        monitor.key(0, "中rustc", false);
        monitor.key(keysym::BACKSPACE, "", false);
        assert_eq!(monitor.query.text, "中rust");
        monitor.key(keysym::TAB, "", false);
        assert!(!monitor.searching);
        assert_eq!(monitor.focus, Action::Sort(ProcessField::Pid));
        monitor.key(keysym::RETURN, "", false);
        assert!(!monitor.descending);
        monitor.view(60, 12, None);
        assert!(
            !monitor.hits[0]
                .iter()
                .any(|hit| hit.action == Action::Sort(ProcessField::Io))
        );
        monitor.footer(80, 80, false, None);
        assert!(monitor.hits[1].iter().all(|hit| matches!(
            hit.action,
            Action::Close | Action::Search | Action::ClearSearch
        )));
        monitor.action(Action::Search);
        monitor.key(keysym::ESCAPE, "", false);
        assert!(!monitor.searching && monitor.open);
        monitor.key(keysym::ESCAPE, "", false);
        monitor.key(u32::from('/'), "/", false);
        assert!(!monitor.open && monitor.query.text == "中rust");
    }

    #[test]
    fn compact_footer_keeps_full_percentages_and_matching_click_targets() {
        let mut monitor = Monitor::new().unwrap();
        monitor.stats.summary[3] = "\u{f0ec} 100%".into();
        let view = monitor.footer(46, 32, false, None);
        assert!(view.texts.iter().any(|t| t.text == " \u{f0ec} 100%"));
        assert_eq!(monitor.hit(true, 35, 0), Some(Action::Tab(Page::Swap)));
        assert_eq!(monitor.hit(true, 41, 0), Some(Action::Tab(Page::Swap)));
        assert_eq!(monitor.hit(true, 42, 0), Some(Action::Tab(Page::Cpu)));
        monitor.footer(39, 25, false, None);
        assert_eq!(monitor.hit(true, 34, 0), Some(Action::Tab(Page::Disk)));
    }

    #[test]
    fn left_rail_keeps_local_identity_and_page_targets_while_scrolling() {
        let mut monitor = Monitor::new().unwrap();
        monitor.toggle();
        let footer = monitor.footer(80, 36, true, None);
        assert!(footer.texts.iter().any(|t| t.text == "Local"));
        monitor.stats.sample.cpu_cores = (0..32).map(|n| (format!("cpu{n}"), Some(10.))).collect();
        for width in [12, 40, 80] {
            monitor.scroll = 6;
            let view = monitor.view(width, 6, None);
            for (i, (page, name, short)) in PAGES.into_iter().enumerate() {
                let y = i as u16;
                let label = match width {
                    12 => &short[..1],
                    40 => short,
                    _ => name,
                };
                assert!(
                    view.texts
                        .iter()
                        .any(|t| t.y == i32::from(y) && t.text.ends_with(label))
                );
                assert_eq!(monitor.hit(false, 1, y), Some(Action::Tab(page)));
                assert_eq!(monitor.hit(false, view.body_x, y), None);
            }
        }
    }

    #[test]
    fn summary_keeps_readings_left_and_core_bars_behind_the_resize() {
        let mut monitor = Monitor::new().unwrap();
        monitor.toggle();
        monitor.stats.sample.values[0] = Some(12.5);
        monitor.stats.sample.cpu_cores = (0..256).map(|n| (format!("cpu{n}"), Some(75.))).collect();
        monitor.stats.sample.cpu_cores[0].1 = Some(0.);
        monitor.stats.sample.cpu_cores[1].1 = Some(100.);
        monitor.stats.sample.cpu_cores[2].1 = None;
        for width in [40, 50, 80, 120] {
            monitor.scroll = 100;
            let view = monitor.view(width, 6, None);
            assert_eq!(monitor.scroll, 0);
            let plot = &view.plots[0];
            let reading = view.texts.iter().find(|t| t.text == "12.5%").unwrap();
            assert!(reading.y == 0 && reading.x + reading.width < plot.x);
            assert!(view.texts.iter().all(|t| !t.text.starts_with("cpu")));
            assert!(view.texts.iter().any(|t| t.text == "▎ CPU"));
        }
        // Even an automatic full-height cover on a short terminal is not an explicit expansion.
        assert!(
            monitor
                .view(80, 8, None)
                .texts
                .iter()
                .all(|t| t.text != "cpu0")
        );
        monitor.resize(18, 36);
        let view = monitor.view(80, 18, None);
        let core_bar = |name: &str| {
            let core = view.texts.iter().find(|t| t.text == name).unwrap();
            assert!(core.y >= i32::from(MIN_ROWS));
            view.texts
                .iter()
                .find(|t| t.y == core.y && t.x == core.x + core.width + 1)
                .unwrap()
        };
        assert!(core_bar("cpu0").text.chars().all(|c| c == '─'));
        assert!(core_bar("cpu1").text.chars().all(|c| c == '━'));
        assert_eq!(core_bar("cpu2").text, "—");
        let partial = core_bar("cpu3");
        assert!(partial.text.chars().all(|c| c == '━'));
        assert!(view.texts.iter().any(|t| t.y == partial.y
            && t.x == partial.x + partial.width
            && t.text.starts_with('─')));
        monitor.scroll = 256;
        let last = monitor.view(80, 18, None);
        assert!(last.texts.iter().any(|t| t.text == "cpu255"));
        assert!(last.texts.iter().any(|t| t.y == 0 && t.text == "12.5%"));
        assert_eq!(last.plots[0].y, 0);
        monitor.resize(6, 36);
        assert_eq!(monitor.scroll, 0);
        assert!(
            monitor
                .view(80, 6, None)
                .texts
                .iter()
                .all(|t| t.text != "cpu0")
        );
    }

    #[test]
    fn sixteen_cores_fit_in_eight_narrow_rows_or_four_wide_rows() {
        let mut monitor = Monitor::new().unwrap();
        monitor.toggle();
        monitor.stats.sample.cpu_cores = (0..16).map(|n| (format!("cpu{n}"), Some(50.))).collect();
        for (width, rows) in [(50, 8), (80, 4)] {
            let height = MIN_ROWS + rows;
            monitor.resize(height, 36);
            let view = monitor.view(width, height, None);
            let cores: Vec<_> = view
                .texts
                .iter()
                .filter(|t| t.text.starts_with("cpu"))
                .collect();
            assert_eq!(cores.len(), 16);
            assert_eq!(cores.last().unwrap().y, i32::from(height - 1));
            assert_eq!(
                cores.iter().filter(|t| t.y == i32::from(MIN_ROWS)).count(),
                usize::from(16 / rows)
            );
        }
    }

    #[test]
    fn monitor_opens_swap_capacity_and_paging_separately_from_ram() {
        let mut monitor = Monitor::new().unwrap();
        monitor.stats.sample.swap = Some(Default::default());
        let usage = monitor.stats.sample.swap.as_mut().unwrap();
        (usage.total, usage.used, usage.available) = (4 << 30, 1 << 30, 3 << 30);
        monitor.stats.sample.values[4] = Some(25.);
        monitor.stats.summary[3] = "Swap".into();
        let footer = monitor.footer(80, 80, false, None);
        let swap = footer
            .texts
            .iter()
            .find(|t| t.text.contains("Swap"))
            .unwrap();
        monitor.action(monitor.hit(true, swap.x, 0).unwrap());
        assert_eq!(monitor.tab, Page::Swap);
        let series = |view: &View| {
            view.plots
                .iter()
                .flat_map(|p| &p.series)
                .map(|s| s.name)
                .collect::<Vec<_>>()
        };
        assert_eq!(series(&monitor.view(80, 6, None)), ["SWAP"]);
        monitor.resize(18, 36);
        let swap = monitor.view(80, 18, None);
        assert_eq!(series(&swap), ["SWAP", "IN", "OUT"]);
        assert!(swap.texts.iter().any(|t| t.text.contains("1.00 GiB")));
        monitor.resize(8, 36);
        monitor.scroll = 2;
        let scrolled = monitor.view(80, 8, None);
        assert_eq!((scrolled.plots[0].y, scrolled.plots[0].clip_top), (0, 0));
        assert_eq!(
            (scrolled.plots[1].y, scrolled.plots[1].clip_top),
            (4, MIN_ROWS)
        );
        monitor.key(keysym::LEFT, "", false);
        assert_eq!(series(&monitor.view(80, 18, None)), ["MEMORY"]);

        monitor.key(keysym::RIGHT, "", false);
        monitor.stats.sample.swap = Some(Default::default());
        let disabled = monitor.view(80, 18, None);
        assert!(disabled.plots.is_empty());
        assert!(disabled.texts.iter().any(|t| t.text == "Swap is disabled"));
        monitor.stats.sample.swap = None;
        let unknown = monitor.view(80, 18, None);
        assert!(
            unknown
                .texts
                .iter()
                .any(|t| t.text == "Waiting for samples")
        );
    }

    #[test]
    fn monitor_covers_an_unusable_remainder_and_can_be_dragged_back() {
        let mut monitor = Monitor::new().unwrap();
        monitor.toggle();
        for lines in [16, 22, 38] {
            assert_eq!(monitor.rows(lines), 6);
        }
        for lines in [8, 12, 30] {
            monitor.resize(100, lines);
            assert_eq!(monitor.rows(lines), lines);
        }
        monitor.resize(10, 30);
        assert_eq!(monitor.rows(30), 10);
        monitor.resize(2, 30);
        assert_eq!(monitor.rows(30), 6);
        for (tab, ..) in PAGES {
            monitor.action(Action::Tab(tab));
            for width in (12..130).step_by(3) {
                let view = monitor.view(width, 10, None);
                assert!(
                    view.texts
                        .iter()
                        .all(|text| text.x + text.width <= width && (0..10).contains(&text.y))
                );
                assert!(
                    monitor.hits[0]
                        .iter()
                        .all(|hit| hit.x + hit.width <= width && (0..10).contains(&hit.y))
                );
            }
        }
    }

    fn process(pid: u32, name: &str) -> Process {
        Process {
            pid,
            name: name.into(),
            uid: 1000,
            rss: u64::from(pid),
            ..Process::default()
        }
    }

    #[test]
    fn process_footer_replaces_ranges_and_keeps_filter_out_of_the_list() {
        let mut monitor = Monitor::new().unwrap();
        monitor.stats.sample.processes = (1..=8).map(|n| process(n, "worker")).collect();
        for (p, state) in monitor
            .stats
            .sample
            .processes
            .iter_mut()
            .zip("RSSDDDDD".chars())
        {
            p.state = state;
            p.threads = 2;
        }
        monitor.action(Action::Tab(Page::Processes));
        let body = monitor.view(120, 6, None);
        let pid = body
            .texts
            .iter()
            .find(|t| t.text == "PID" && t.y == 0)
            .unwrap();
        assert_eq!(monitor.hit(false, pid.x, 5), Some(Action::Process(5)));
        for (y, (label, count)) in [
            ("Processes", "8"),
            ("Running", "1"),
            ("Sleeping", "2"),
            ("Threads", "16"),
            ("Blocked", "5"),
        ]
        .into_iter()
        .enumerate()
        {
            let mut row = body
                .texts
                .iter()
                .filter(|t| t.y == y as i32 && t.x >= body.body_x && t.x < pid.x);
            assert_eq!(row.next().unwrap().text, label);
            assert_eq!(row.next().unwrap().text, count);
        }
        let footer = monitor.footer(120, 119, false, None);
        assert_eq!(footer.texts.len(), 2);
        let filter = footer
            .texts
            .iter()
            .find(|t| t.text.contains("Filter"))
            .unwrap();
        assert_eq!(monitor.hit(true, filter.x, 0), Some(Action::Search));
        monitor.action(Action::Search);
        monitor.insert_query(" 8 ");
        let filtered = monitor.view(120, 6, None);
        assert!(filtered.texts.iter().any(|t| t.text == "Matches"));
        assert!(filtered.texts.iter().any(|t| t.text == "1/8"));
        assert_eq!(monitor.hit(false, pid.x, 1), Some(Action::Process(8)));
        monitor.insert_query("中文长文件名 worker");
        let narrow = monitor.footer(40, 25, true, None);
        assert!(narrow.texts.iter().any(|t| t.text.contains('▏')));
        assert!(narrow.texts.iter().any(|t| t.text == "Local"));
        assert!(
            narrow
                .texts
                .iter()
                .all(|t| t.x >= 15 && t.x + t.width <= 40)
        );
        let clear = narrow.texts.iter().find(|t| t.text.contains('×')).unwrap();
        monitor.action(monitor.hit(true, clear.x, 0).unwrap());
        assert!(monitor.searching && monitor.query.text.is_empty());
        assert_eq!(pids(&mut monitor).len(), 8);
    }

    #[test]
    fn narrow_filter_count_never_splits_the_hits_label() {
        let mut monitor = Monitor::new().unwrap();
        monitor.stats.sample.processes = (1..=100).map(|n| process(n, "worker")).collect();
        monitor.action(Action::Tab(Page::Processes));
        monitor.insert_query("99");
        let view = monitor.view(36, 6, None);
        let hits = view.texts.iter().find(|t| t.text == "Hits").unwrap();
        assert!(hits.width >= 4);
        assert!(view.texts.iter().any(|t| t.y == 0 && t.text == "1"));
    }

    #[test]
    fn process_headings_sort_both_ways_and_keep_unknown_samples_last() {
        let mut monitor = Monitor::new().unwrap();
        let mut a = process(1, "zed");
        let mut b = process(2, "alpha");
        (a.uid, b.uid) = (1000, 9);
        (a.parent, b.parent) = (10, 20);
        (a.state, b.state) = ('R', 'D');
        (a.threads, b.threads) = (11, 8);
        (a.cpu, b.cpu) = (None, Some(0.));
        (a.read, b.read) = (Some(MIB), Some(2. * MIB));
        (a.write, b.write) = (Some(3. * MIB), Some(0.));
        monitor.stats.sample.processes = vec![a, b];
        monitor.action(Action::Tab(Page::Processes));
        for (label, first, arrow) in [
            ("CPU %", 2, '↑'),
            ("COMMAND", 2, '↑'),
            ("PID", 1, '↑'),
            ("STATE", 2, '↑'),
            ("RSS MiB", 2, '↓'),
            ("I/O MiB/s", 1, '↓'),
            ("THR", 1, '↓'),
            ("UID", 2, '↑'),
            ("PPID", 1, '↑'),
            ("READ MiB/s", 2, '↓'),
            ("WRITE MiB/s", 1, '↓'),
        ] {
            let view = monitor.view(160, 6, None);
            let heading = view
                .texts
                .iter()
                .find(|t| t.y == 0 && t.text.ends_with(label))
                .unwrap();
            let x = heading.x;
            let action = monitor.hit(false, x, 0).unwrap();
            assert_eq!(monitor.hit(false, x + heading.width - 1, 0), Some(action));
            monitor.action(action);
            let sorted = monitor.view(160, 6, None);
            let marker = sorted.texts.iter().find(|t| t.y == 0 && t.x == x).unwrap();
            assert_eq!(marker.text.trim(), format!("{arrow} {label}"));
            assert_eq!(marker.color, GREEN);
            assert_eq!(marker.background(true), None);
            assert_eq!(
                monitor.hit(false, x, 1),
                Some(Action::Process(first)),
                "{label}"
            );
            monitor.key(keysym::RETURN, "", false);
            monitor.view(160, 6, None);
            let reversed = if label == "CPU %" { 2 } else { 3 - first };
            assert_eq!(
                monitor.hit(false, x, 1),
                Some(Action::Process(reversed)),
                "{label}"
            );
        }
    }

    #[test]
    fn process_brief_and_active_column_stay_pinned_on_scroll_and_resize() {
        let mut monitor = Monitor::new().unwrap();
        monitor.stats.sample.processes = (1..=10).map(|n| process(n, "很长的进程名称")).collect();
        monitor.action(Action::Tab(Page::Processes));
        monitor.action(Action::Sort(ProcessField::Uid));
        monitor.scroll = 3;
        let view = monitor.view(40, 6, None);
        let key = view
            .texts
            .iter()
            .find(|t| t.text.trim() == "↑ UID")
            .unwrap();
        assert_eq!(
            monitor.hit(false, key.x, 0),
            Some(Action::Sort(ProcessField::Uid))
        );
        assert_eq!(monitor.hit(false, key.x, 1), Some(Action::Process(4)));
        assert!(view.texts.iter().any(|t| t.y == 1 && t.text == "Running"));
        assert!(view.texts.iter().any(|t| t.y == 1 && t.text.ends_with('…')));
        let hovered = monitor.view(40, 6, Some((key.x, 1)));
        let row = |view: &View| {
            view.texts
                .iter()
                .filter(|t| t.y == 1 && t.background(false).is_some())
                .map(|t| (t.color, t.background(false)))
                .collect::<Vec<_>>()
        };
        assert_eq!(row(&hovered), [(INK, Some(crate::panel::HOVER)); 2]);
        monitor.action(Action::Process(4));
        let selected = monitor.view(40, 6, None);
        assert_eq!(
            row(&selected),
            [
                (GREEN, Some(crate::panel::SELECTED)),
                (MUTED, Some(crate::panel::SELECTED))
            ]
        );
    }

    fn pids(monitor: &mut Monitor) -> Vec<u32> {
        monitor.view(80, 20, None);
        monitor.hits[0]
            .iter()
            .filter_map(|hit| match hit.action {
                Action::Process(pid) => Some(pid),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn process_view_filters_and_drops_the_selection_of_a_reused_pid() {
        let mut monitor = Monitor::new().unwrap();
        monitor.stats.sample.processes =
            vec![process(1, "init"), process(2, "ΟΣ"), process(3, "K-worker")];
        monitor.toggle();
        monitor.action(Action::Tab(Page::Processes));
        monitor.action(Action::Search);
        for (query, pid) in [("1000", 1), ("ος", 2), ("k", 3)] {
            monitor.key(u32::from('u'), "", true);
            monitor.insert_query(query);
            assert!(pids(&mut monitor).contains(&pid), "{query}");
        }
        monitor.key(u32::from('u'), "", true);
        monitor.action(Action::Sort(ProcessField::Rss));
        assert_eq!(pids(&mut monitor), [3, 2, 1]);
        monitor.action(Action::Process(2));
        // A new sample reorders the rows and replaces process 2 by a new process with the same pid.
        let processes = &mut monitor.stats.sample.processes;
        processes[0].rss = 40;
        processes[1].start = 1;
        monitor.stats.process_revision += 1;
        assert_eq!(pids(&mut monitor), [1, 3, 2]);
        assert!(monitor.selected.is_none());
        // Samples taken while the page is hidden carry no processes.
        monitor.action(Action::Process(1));
        monitor.view(80, 20, None);
        monitor.action(Action::Tab(Page::Cpu));
        monitor.stats.sample.processes = Vec::new();
        monitor.stats.process_revision += 1;
        monitor.action(Action::Tab(Page::Processes));
        monitor.view(80, 20, None);
    }
}
