use crate::input::keysym;
use crate::panel::{ACCENT as GREEN, INK, MUTED};
use crate::system_stats::{MIB, Process, ResourceTrend, SystemStats, dash, gib, percent};
use crate::ui::TextField;
use crate::width::{fit_label, scalar_width, text_width};
use std::io;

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
    (Page::Cpu, "CPU", "C"),
    (Page::Memory, "MEM", "M"),
    (Page::Swap, "SWAP", "S"),
    (Page::Disk, "DISK", "D"),
    (Page::Network, "NETWORK", "N"),
    (Page::Processes, "PROCESS", "P"),
];

impl Page {
    fn step(self, forward: bool) -> Self {
        let i = PAGES.iter().position(|&(page, ..)| page == self).unwrap();
        let delta = if forward { 1 } else { PAGES.len() - 1 };
        PAGES[(i + delta) % PAGES.len()].0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Action {
    Close,
    Tab(Page),
    Range(u32),
    Sort(u8),
    Search,
    Process(u32),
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
        let process = matches!(hit.action, Action::Process(_));
        if let Some(text) = self
            .texts
            .iter_mut()
            .find(|text| text.x == x && text.y == y && text.width == width)
        {
            if text.emphasis != Emphasis::Selected {
                text.color = INK;
            }
            text.emphasis = if process {
                Emphasis::Selected
            } else {
                Emphasis::Highlighted
            };
        }
    }

    fn text(&mut self, x: u16, y: i32, width: u16, text: impl Into<String>, color: u32) {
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
        let label = [" ", fit_label(text, width.saturating_sub(2)).as_ref(), " "].concat();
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
    fn facts(&mut self, x: u16, mut y: i32, width: u16, facts: &[(&str, String)]) -> i32 {
        let mut offset = 0;
        for (key, value) in facts.iter().filter(|(key, _)| !key.is_empty()) {
            let label = text_width(key) as u16;
            let cells = label + 1 + text_width(value) as u16;
            if offset != 0 && offset + cells > width {
                offset = 0;
                y += 1;
            }
            if cells > width {
                y = self.lines(x, y, width, key, MUTED);
                y = self.lines(x, y, width, value, INK);
            } else {
                self.text(x + offset, y, label, *key, MUTED);
                self.text(x + offset + label + 1, y, cells - label - 1, value, INK);
                offset += cells + 3;
            }
        }
        y + i32::from(offset != 0)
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
    pub height: u16,
    focus: Action,
    pub searching: bool,
    selecting_control: bool,
    pub dragging: bool,
    tab: Page,
    pub scroll: usize,
    pub range: u32,
    sort: u8,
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
            height: 18,
            focus: Action::Tab(Page::Cpu),
            searching: false,
            selecting_control: true,
            dragging: false,
            tab: Page::Cpu,
            scroll: 0,
            range: 60,
            sort: 0,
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
    fn show_ranges(&self, width: u16) -> bool {
        self.tab != Page::Processes && width >= 25
    }

    pub fn footer(
        &mut self,
        width: u16,
        controller: bool,
        remote: bool,
        pointer: Option<u16>,
    ) -> View {
        let mut view = View {
            focus: self.open.then_some(self.focus),
            ..View::default()
        };
        let arrow = width.saturating_sub(4);
        let toggle = if self.open {
            Action::Close
        } else {
            Action::Tab(self.tab)
        };
        let icon = crate::panel::expand_icon(self.open);
        view.button(arrow, 0, 3, icon, toggle, false);
        if self.open {
            if self.show_ranges(width) {
                let mut x = width - 25;
                for (seconds, label) in RANGES {
                    let cells = label.len() as u16 + 2;
                    let selected = self.range == seconds;
                    view.button(x, 0, cells, label, Action::Range(seconds), selected);
                    x += cells + 1;
                }
            }
        } else {
            let prefix = match (controller, remote) {
                (true, false) => "",
                (true, true) => "Local",
                (false, false) => "Read-only",
                (false, true) => "Read-only · Local",
            };
            let prefix_cells = (text_width(prefix) as u16) + u16::from(!prefix.is_empty());
            let mut x = arrow;
            for (label, tab) in self
                .stats
                .summary
                .iter()
                .zip([Page::Cpu, Page::Memory, Page::Disk, Page::Swap])
                .rev()
            {
                let cells = text_width(label) as u16 + 2;
                if cells + prefix_cells > x {
                    break;
                }
                x -= cells;
                view.button(x, 0, cells, label, Action::Tab(tab), false);
            }
            if prefix_cells != 0 && prefix_cells <= x {
                view.text(x - prefix_cells, 0, prefix_cells, prefix, MUTED);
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
        let height = self.height;
        self.height = rows.max(8).min(total.saturating_sub(6).max(1));
        self.height != height
    }
    pub fn rows(&self, total: u16) -> u16 {
        if self.open {
            let rows = self.height.min(total.saturating_sub(6));
            if total.saturating_sub(rows) < 10 {
                total
            } else {
                rows
            }
        } else {
            0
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
                self.descending = self.sort != sort || !self.descending;
                self.sort = sort;
                self.process_revision = None;
                self.anchor = None;
            }
            Action::Search => self.searching = true,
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
    /// Scans processes and reads the selected one's details only while the process page is visible.
    fn sync_stats(&mut self) {
        let visible = self.open && self.tab == Page::Processes;
        if visible {
            self.rebuild_processes();
        }
        let identity = self
            .selected
            .filter(|&id| visible && self.processes().any(|p| (p.pid, p.start) == id));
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
        let query = self.query.text.to_lowercase();
        let numeric = query.bytes().all(|byte| byte.is_ascii_digit());
        let id_matches = |id: u32| numeric && id.to_string().contains(&query);
        self.process_order = (0..processes.len())
            .filter(|&i| {
                let p = &processes[i];
                p.name.to_lowercase().contains(&query) || id_matches(p.pid) || id_matches(p.uid)
            })
            .collect();
        let value = |p: &Process| match self.sort {
            1 => p.rss as f64,
            2 => p.read.unwrap_or(0.) + p.write.unwrap_or(0.),
            _ => f64::from(p.cpu.unwrap_or(0.)),
        };
        self.process_order.sort_unstable_by(|&a, &b| {
            let (a, b) = (&processes[a], &processes[b]);
            let (low, high) = if self.descending { (b, a) } else { (a, b) };
            let order = value(low).total_cmp(&value(high));
            order.then_with(|| a.pid.cmp(&b.pid))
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
        if self.show_ranges(self.width) {
            controls.extend(RANGES.map(|(seconds, _)| Action::Range(seconds)));
        }
        if self.tab == Page::Processes {
            controls.push(Action::Search);
            let (_, body_width) = body_span(self.width);
            if body_width >= 26 {
                let sorts = process_columns(body_width, self.sort).len() as u8 - 2;
                controls.extend((0..sorts).map(Action::Sort));
            }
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
        primary: Option<String>,
    ) -> i32 {
        let (x, width) = body_span(self.width);
        let split = width >= 52;
        let reading_width = if split {
            (width / 4).clamp(16, 28)
        } else {
            width
        };
        let first = &series[0];
        let mut bottom = view.lines(x, y, reading_width, title, MUTED);
        if series.len() == 1 {
            let value = primary.unwrap_or_else(|| trend_value(first.value, first.unit));
            bottom = view.lines(x, bottom, reading_width, &value, series_color(first.name));
        } else {
            for trend in &series {
                let value = format!("{}  {}", trend.name, trend_value(trend.value, trend.unit));
                bottom = view.lines(x, bottom, reading_width, &value, series_color(trend.name));
            }
        }
        let (x, y, width) = if split {
            (x + reading_width + 2, y, width - reading_width - 2)
        } else {
            (x, bottom, width)
        };
        let height = 3;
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
        let axis = (text_width(&scale) as u16 + 1).min(width - 2);
        let (plot_x, plot_width, axis_y) = (x + axis, width - axis, y + i32::from(height));
        view.text(x, y, axis - 1, scale, MUTED);
        view.text(x, axis_y - 1, axis - 1, "0", MUTED);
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
            view.text(plot_x, middle, plot_width, "Waiting for samples", MUTED);
        }
        view.plots.push(Plot {
            x: plot_x,
            y,
            width: plot_width,
            height,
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
    pub fn view(
        &mut self,
        width: u16,
        height: u16,
        remote: bool,
        pointer: Option<(u16, u16)>,
    ) -> View {
        let mut view = View {
            focus: Some(self.focus),
            ..View::default()
        };
        if width < 12 || height < 3 {
            self.hits[0].clear();
            return view;
        }
        self.width = width;
        if self.tab == Page::Processes {
            self.rebuild_processes();
        }
        let (x, w) = body_span(width);
        view.body_x = x;
        let sample = &self.stats.sample;
        let left = if remote {
            view.text(0, 0, 6, " Local", MUTED);
            6
        } else {
            1
        };
        let available = usize::from(width - left);
        let names: usize = PAGES.iter().map(|(_, name, _)| name.len()).sum();
        let compact = available < names + PAGES.len();
        let extra = available - if compact { PAGES.len() } else { names };
        let mut start = left;
        for (i, (tab, name, short)) in PAGES.into_iter().enumerate() {
            let label = if compact { short } else { name };
            let len = label.len() as u16;
            let pad = ((i + 1) * extra / PAGES.len() - i * extra / PAGES.len()) as u16;
            let cells = len + pad;
            let inset = pad / 2;
            let color = if self.tab == tab { GREEN } else { MUTED };
            let text = format!("{}{label}", " ".repeat(usize::from(inset)));
            view.text(start, 0, cells, text, color);
            view.texts.last_mut().unwrap().focused = self.focus == Action::Tab(tab);
            if self.tab == tab {
                view.text(start + inset, 1, len, "─".repeat(usize::from(len)), GREEN);
            }
            for y in [0, 1] {
                view.hits.push(Hit {
                    x: start,
                    y,
                    width: cells,
                    action: Action::Tab(tab),
                });
            }
            start += cells;
        }
        let height = height - 2;
        let mut body = View {
            focus: view.focus,
            ..View::default()
        };
        let trends = |indices| self.stats.system_trends(self.range, indices);
        match self.tab {
            Page::Cpu => {
                let y = self.graph(&mut body, 0, "CPU utilization", trends(0..1), None);
                let y = body.facts(x, y, w, &sample.cpu_details) + 1;
                let cores = &sample.cpu_cores;
                let title = if cores.is_empty() {
                    "Logical cores".into()
                } else {
                    format!("Logical cores · {}", cores.len())
                };
                let y = body.lines(x, y, w, &title, INK);
                if cores.is_empty() {
                    body.text(x, y, w, "Waiting for core sample", MUTED);
                }
                let columns = (w / 15).clamp(1, 4);
                let cell = (w - 3 * (columns - 1)) / columns;
                let stacked = cell < 12;
                for (i, (name, value)) in cores.iter().enumerate() {
                    let col = x + i as u16 % columns * (cell + 3);
                    let row = y + i as i32 / i32::from(columns) * (1 + i32::from(stacked));
                    let value = percent(*value);
                    let digits = text_width(&value) as u16;
                    body.text(col, row, if stacked { cell } else { cell - 5 }, name, MUTED);
                    body.text(
                        col + cell - digits,
                        row + i32::from(stacked),
                        digits,
                        value,
                        INK,
                    );
                }
            }
            Page::Memory => {
                let used = dash(sample.memory, |u| gib(u.used));
                let y = self.graph(&mut body, 0, "Physical memory", trends(1..2), Some(used));
                let facts = [
                    ("Total", dash(sample.memory, |u| gib(u.total))),
                    ("Used", trend_value(sample.values[1], "%")),
                    ("Pressure · 10s", trend_value(sample.memory_pressure, "%")),
                ];
                let y = body.facts(x, y, w, &facts) + 1;
                let [free, cached, buffers] = sample.memory_counters;
                let counters = [
                    ("Available", sample.memory.map(|u| u.available)),
                    ("Free", free),
                    ("Cached", cached),
                    ("Buffers", buffers),
                ]
                .map(|(name, value)| [name.to_owned(), dash(value, gib)]);
                body.table(x, y, w, ["Counter", "Amount"], &counters);
            }
            Page::Swap => {
                if self.stats.swap_disabled() {
                    body.lines(x, 0, w, "Swap is disabled", MUTED);
                } else {
                    let used = dash(sample.swap, |u| gib(u.used));
                    let y = self.graph(&mut body, 0, "Swap in use", trends(4..5), Some(used));
                    let facts = [
                        ("Total", dash(sample.swap, |u| gib(u.total))),
                        ("Free", dash(sample.swap, |u| gib(u.available))),
                        ("Used", trend_value(sample.values[4], "%")),
                    ];
                    let y = body.facts(x, y, w, &facts) + 1;
                    self.graph(&mut body, y, "Paging traffic", trends(5..7), None);
                }
            }
            Page::Disk => {
                let y = self.graph(&mut body, 0, "Disk throughput", trends(2..4), None);
                let [path, capacity, pressure, available] = self.stats.disk_details();
                let mut y = body.facts(x, y, w, &[capacity, pressure]) + 1;
                if sample.disks.is_empty() {
                    y = body.lines(x, y, w, "No physical disks", MUTED);
                } else {
                    let rows: Vec<_> = sample
                        .disks
                        .iter()
                        .map(|d| {
                            let [read, write] = d.rates.map(|rate| trend_value(rate, "MiB/s"));
                            [d.name.clone(), read, write, percent(d.utilization)]
                        })
                        .collect();
                    y = body.table(x, y, w, ["Device", "Read", "Write", "Busy"], &rows);
                }
                body.details(x, y + 1, w, &[path, available]);
            }
            Page::Network => {
                if sample.networks.is_empty() {
                    body.lines(x, 0, w, "No physical network interfaces", MUTED);
                }
                let mut y = 0;
                for network in &sample.networks {
                    let trends = self.stats.network_trends(self.range, network);
                    y = self.graph(&mut body, y, &network.name, trends, None);
                    y = body.table(x, y + 1, w, ["Counter", "RX", "TX"], &network.counters()) + 1;
                }
            }
            Page::Processes => self.process_view(&mut body, x, w),
        }
        let content_height = body
            .texts
            .iter()
            .map(|t| t.y + 1)
            .chain(body.hits.iter().map(|hit| hit.y + 1))
            .fold(0, i32::max);
        // A focused process that exited or no longer matches gives the focus to the filter.
        if let Action::Process(pid) = self.focus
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
        let pinned = if self.tab == Page::Processes && height > 5 {
            4
        } else {
            0
        };
        if std::mem::take(&mut self.reveal)
            && let Some(hit) = body.hits.iter().find(|hit| hit.action == self.focus)
        {
            let expanded = self
                .selected
                .is_some_and(|selected| hit.action == Action::Process(selected.0));
            let bottom = hit.y + if expanded { 4 } else { 1 };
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
            (y >= if fixed { 0 } else { pinned } && y < i32::from(height)).then_some(y + 2)
        };
        view.texts.extend(body.texts.into_iter().filter_map(|text| {
            Some(Text {
                y: place(text.y)?,
                ..text
            })
        }));
        for mut plot in body.plots {
            plot.y += offset + 2;
            if plot.y < i32::from(height) + 2 && plot.y + i32::from(plot.height) > 2 {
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
            view.text(width - 1, pinned + 2, 1, "↑", MUTED);
        }
        if content_height > self.scroll as i32 + i32::from(height) {
            view.text(width - 1, i32::from(height + 1), 1, "↓", MUTED);
        }
        // Every process hit is kept for focus anchoring; text is built only for visible rows.
        if self.tab == Page::Processes {
            let columns = process_columns(w, self.sort);
            let processes = &self.stats.sample.processes;
            for hit in &view.hits {
                if let Action::Process(pid) = hit.action {
                    let process =
                        &processes[processes.binary_search_by_key(&pid, |p| p.pid).unwrap()];
                    let selected = self.selected.is_some_and(|selected| selected.0 == pid);
                    view.texts.push(Text {
                        x: hit.x,
                        y: hit.y,
                        width: hit.width,
                        text: process_row(process, &columns),
                        color: if selected { GREEN } else { INK },
                        emphasis: if selected {
                            Emphasis::Selected
                        } else {
                            Emphasis::None
                        },
                        focused: self.focus == hit.action,
                    });
                }
            }
        }
        view.hover(pointer);
        self.hits[0] = std::mem::take(&mut view.hits);
        view
    }
    fn process_view(&self, body: &mut View, x: u16, width: u16) {
        let all = &self.stats.sample.processes;
        let mut summary = "Processes".to_owned();
        if !all.is_empty() {
            summary.push_str(&format!("  {}", all.len()));
            if width >= 60 {
                let running = all.iter().filter(|p| p.state == 'R').count();
                let sleeping = all.iter().filter(|p| matches!(p.state, 'S' | 'D')).count();
                let threads: u32 = all.iter().map(|p| p.threads).sum();
                summary.push_str(&format!(
                    "   Running {running}   Sleeping {sleeping}   Threads {threads}"
                ));
            }
        }
        body.text(x, 0, width, summary, INK);
        let filter = if self.searching {
            self.query.label("", usize::from(width.saturating_sub(2))).0
        } else if self.query.text.is_empty() {
            "⌕ Filter processes".into()
        } else {
            format!("⌕ {}", self.query.text)
        };
        body.button(x, 1, width, &filter, Action::Search, self.searching);
        let legend = "CPU: 1 core = 100% · RSS MiB · I/O MiB/s";
        body.text(x, 2, width, legend, MUTED);
        if width < 26 {
            body.text(x, 3, width, "Widen for process list", MUTED);
            return;
        }
        let columns = process_columns(width, self.sort);
        let mut column = x + 1;
        for (id, &(label, cells)) in columns.iter().enumerate() {
            if id < 2 {
                let label = if id == 1 && cells < 7 { "NAME" } else { label };
                body.text(column, 3, cells, label, MUTED);
            } else {
                let sort = id as u8 - 2;
                let label = match (self.sort == sort, self.descending) {
                    (false, _) => label.to_owned(),
                    (true, true) => format!("{label}▾"),
                    (true, false) => format!("{label}▴"),
                };
                let len = (text_width(&label) as u16).min(cells);
                let selected = self.sort == sort;
                body.button(
                    column + cells - len - 1,
                    3,
                    len + 2,
                    &label,
                    Action::Sort(sort),
                    selected,
                );
            }
            column += cells + 1;
        }
        let processes = self.processes();
        if processes.len() == 0 {
            let empty = if all.is_empty() {
                "Waiting for process sample"
            } else {
                "No matching processes"
            };
            body.text(x, 4, width, empty, MUTED);
            return;
        }
        let mut y = 4;
        for p in processes {
            body.hits.push(Hit {
                x,
                y,
                width,
                action: Action::Process(p.pid),
            });
            y += 1;
            if self.selected != Some((p.pid, p.start)) {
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
            if columns.len() < 5 {
                let io = |rate: Option<f64>| dash(rate, |rate| format!("{:.2}", rate / MIB));
                let text = format!("I/O read/write: {} / {} MiB/s", io(p.read), io(p.write));
                y = body.lines(x, y, inner, &text, MUTED);
            }
            y += 1;
        }
    }
}

fn body_span(width: u16) -> (u16, u16) {
    (2, width.saturating_sub(4))
}

/// Visible columns as (label, cells) in the order PID, COMMAND, CPU%, RSS, I/O; the last two are optional.
fn process_columns(width: u16, sort: u8) -> Vec<(&'static str, u16)> {
    let inner = width.saturating_sub(2);
    let show_rss = inner >= 32;
    let show_io = inner >= 46 && (width >= 70 || sort == 2);
    let name_width = inner
        .saturating_sub(7 + 6 + 2 + if show_rss { 9 } else { 0 } + if show_io { 11 } else { 0 });
    let mut columns = vec![("PID", 7), ("COMMAND", name_width), ("CPU%", 6)];
    if show_rss {
        columns.push(("RSS MiB", 8));
    }
    if show_io {
        columns.push(("I/O MiB/s", 10));
    }
    columns
}

/// A process list row, each field padded to its column.
fn process_row(p: &Process, columns: &[(&str, u16)]) -> String {
    let mut row = String::new();
    for (index, &(_, cells)) in columns.iter().enumerate() {
        let field = match index {
            0 => p.pid.to_string(),
            1 => p.name.clone(),
            2 => dash(p.cpu, |cpu| format!("{cpu:.1}")),
            3 => format!("{:.1}", p.rss as f64 / MIB),
            _ => dash(p.read.zip(p.write), |(read, write)| {
                format!("{:.2}", (read + write) / MIB)
            }),
        };
        let value = fit_label(&field, cells);
        row.push(' ');
        let padding = usize::from(cells).saturating_sub(text_width(&value));
        if index >= 2 {
            row.extend(std::iter::repeat_n(' ', padding));
        }
        row.push_str(&value);
        if index < 2 {
            row.extend(std::iter::repeat_n(' ', padding));
        }
    }
    row
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keyboard_control_cycle_activates_tabs_ranges_and_filter() {
        let mut monitor = Monitor::new().unwrap();
        monitor.key(u32::from('/'), "/", false);
        monitor.toggle();
        monitor.view(80, 18, false, None);
        monitor.key(u32::from('j'), "j", false);
        assert_eq!(
            (monitor.focus, monitor.tab),
            (Action::Tab(Page::Memory), Page::Cpu)
        );
        let view = monitor.view(80, 18, false, None);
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
        monitor.footer(80, true, false, None);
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
        assert_eq!(monitor.focus, Action::Sort(0));
        monitor.key(keysym::RETURN, "", false);
        assert!(!monitor.descending);
        monitor.view(60, 12, false, None);
        assert!(
            !monitor.hits[0]
                .iter()
                .any(|hit| hit.action == Action::Sort(2))
        );
        monitor.footer(80, true, false, None);
        assert!(
            monitor.hits[1]
                .iter()
                .all(|hit| hit.action == Action::Close)
        );
        monitor.action(Action::Search);
        monitor.key(keysym::ESCAPE, "", false);
        assert!(!monitor.searching && monitor.open);
        monitor.key(keysym::ESCAPE, "", false);
        monitor.key(u32::from('/'), "/", false);
        assert!(!monitor.open && monitor.query.text == "中rust");
    }

    #[test]
    fn remote_header_keeps_the_machine_and_all_six_tab_targets() {
        let mut monitor = Monitor::new().unwrap();
        let header = |view: View| {
            view.texts
                .into_iter()
                .filter(|t| t.y == 0)
                .map(|t| t.text)
                .collect::<String>()
        };
        let wide = header(monitor.view(40, 18, true, None));
        assert!(wide.contains("Local"));
        for (_, name, _) in PAGES {
            assert!(wide.contains(name));
        }
        let small = header(monitor.view(12, 12, true, None));
        assert!(small.ends_with("CMSDNP"));
        for (i, (tab, ..)) in PAGES.into_iter().enumerate() {
            for row in [0, 1] {
                assert_eq!(
                    monitor.hit(false, 6 + i as u16, row),
                    Some(Action::Tab(tab))
                );
            }
        }
    }

    #[test]
    fn cpu_grid_starts_below_the_plot_and_scrolls_to_the_last_core() {
        let mut monitor = Monitor::new().unwrap();
        monitor.stats.sample.cpu_cores = (0..256).map(|n| (format!("cpu{n}"), Some(75.))).collect();
        monitor.stats.sample.cpu_cores[4].1 = Some(100.);
        let first = monitor.view(80, 18, false, None);
        let plot = &first.plots[0];
        let core = first.texts.iter().find(|t| t.text == "cpu0").unwrap();
        assert!(core.y > plot.y + i32::from(plot.height));
        let right = |row, value| {
            let t = first
                .texts
                .iter()
                .find(|t| t.y == row && t.text == value)
                .unwrap();
            t.x + t.width
        };
        assert_eq!(right(core.y, "75%"), right(core.y + 1, "100%"));
        let title = first
            .texts
            .iter()
            .find(|t| t.text == "CPU utilization")
            .unwrap();
        assert_eq!(plot.y, title.y);
        let narrow = monitor.view(42, 18, false, None);
        let title = narrow
            .texts
            .iter()
            .find(|t| t.text == "CPU utilization")
            .unwrap();
        assert!(narrow.plots[0].y > title.y);
        for _ in 0..16 {
            monitor.key(keysym::PAGE_DOWN, "", false);
        }
        let last = monitor.view(80, 18, false, None);
        assert!(last.texts.iter().any(|t| t.text == "cpu255"));
    }

    #[test]
    fn footer_opens_swap_capacity_and_paging_separately_from_ram() {
        let mut monitor = Monitor::new().unwrap();
        monitor.stats.sample.swap = Some(Default::default());
        let usage = monitor.stats.sample.swap.as_mut().unwrap();
        (usage.total, usage.used, usage.available) = (4 << 30, 1 << 30, 3 << 30);
        monitor.stats.sample.values[4] = Some(25.);
        monitor.stats.summary[3] = "Swap 21%".into();
        let footer = monitor.footer(80, true, false, None);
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
        let swap = monitor.view(80, 18, false, None);
        assert_eq!(series(&swap), ["SWAP", "IN", "OUT"]);
        assert!(swap.texts.iter().any(|t| t.text == "1.00 GiB"));
        monitor.key(keysym::LEFT, "", false);
        assert_eq!(series(&monitor.view(80, 18, false, None)), ["MEMORY"]);

        monitor.key(keysym::RIGHT, "", false);
        monitor.stats.sample.swap = Some(Default::default());
        let disabled = monitor.view(80, 18, false, None);
        assert!(disabled.plots.is_empty());
        assert!(disabled.texts.iter().any(|t| t.text == "Swap is disabled"));
        monitor.stats.sample.swap = None;
        let unknown = monitor.view(80, 18, false, None);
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
        for lines in [8, 12, 30] {
            monitor.resize(100, lines);
            assert_eq!(monitor.rows(lines), lines);
        }
        monitor.resize(10, 30);
        assert_eq!(monitor.rows(30), 10);
        for (tab, ..) in PAGES {
            monitor.action(Action::Tab(tab));
            for width in (12..130).step_by(3) {
                let view = monitor.view(width, 10, false, None);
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

    fn pids(monitor: &mut Monitor) -> Vec<u32> {
        monitor.view(80, 20, false, None);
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
        monitor.action(Action::Sort(1));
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
        monitor.view(80, 20, false, None);
        monitor.action(Action::Tab(Page::Cpu));
        monitor.stats.sample.processes = Vec::new();
        monitor.stats.process_revision += 1;
        monitor.action(Action::Tab(Page::Processes));
        monitor.view(80, 20, false, None);
    }
}
