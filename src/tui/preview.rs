//! Native UI comparisons. Only the example links this module.
use super::*;
use crate::agent::panel::{AgentAction, AgentLine};
use crate::core::Core;
use crate::editor::{Document, line_view};
use crate::files::FileNav;
use crate::input::keysym;
use crate::monitor::Action as MonitorAction;
use crate::panel::{ACCENT, BACKGROUND, BORDER, HOVER, INK, diff_colors, mix_color};
use crate::system_stats::ResourceTrend;
use crate::wire::Peer;
use crate::workspace::{
    AgentChange, AgentEvent, AgentMessage, AgentModelPatch, TabActivity, TabView,
};
use std::fs;
use std::path::Path;
use std::sync::Arc;

const SRC: &str = "src/limits.rs";
const TEST: &str = "tests/retry.rs";
const CHECK: &str = "cargo test --test retry";
const CASE: &str = "use workspace::Retry;\n\n#[test]\nfn stops_at_limit() {\n    assert!(!Retry::default().allows(3));\n}\n";
const YELLOW: u32 = 0xe8c66c;
const HUNK: &str = " #[derive(Clone, Copy)]
 pub struct Retry {
-    pub limit: usize,
-    pub step: u64,
+    max_attempts: usize,
+    delay_ms: u64,
 }

 impl Retry {
-    pub fn allows(self, n: usize) -> bool {
-        n <= self.limit
+    pub fn allows(self, attempt: usize) -> bool {
+        attempt < self.max_attempts
     }

-    pub fn delay(self, n: usize) -> u64 {
-        if n == 0 {
-            return 0;
-        }
-        self.step * n as u64
+    pub fn delay(self, attempt: usize) -> u64 {
+        self.delay_ms.saturating_mul(attempt as u64)
     }
-}

-impl Default for Retry {
-    fn default() -> Self {
-        Retry {
-            limit: 3,
-            step: 100,
-        }
-    }
+    pub const fn new(max_attempts: usize) -> Self {
+        Self {
+            max_attempts,
+            delay_ms: 100,
+        }
+    }
+}
+
+impl Default for Retry {
+    fn default() -> Self {
+        Self::new(3)
+    }
 }";

fn source(after: bool) -> String {
    let mut code = String::new();
    for line in HUNK
        .lines()
        .filter(|line| !line.starts_with(if after { '-' } else { '+' }))
    {
        code.push_str(line.get(1..).unwrap_or_default());
        code.push('\n');
    }
    code
}

fn change() -> AgentChange {
    let count = |prefix| HUNK.lines().filter(|line| line.starts_with(prefix)).count() as u32;
    let (added, removed) = (count('+'), count('-'));
    let context = HUNK.lines().count() as u32 - added - removed;
    let hunk = HUNK
        .lines()
        .map(|line| if line.is_empty() { " " } else { line })
        .collect::<Vec<_>>()
        .join("\n");
    AgentChange {
        turn: 1,
        tool_id: "write".into(),
        path: SRC.into(),
        added,
        removed,
        diff: format!(
            "@@ -1,{} +1,{} @@\n{hunk}",
            removed + context,
            added + context
        ),
        truncated: false,
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Edition {
    Native,
    Previous,
    #[default]
    Refined,
}

#[derive(Default)]
struct Preview {
    edition: Edition,
    metric: usize,
    diff: Option<(usize, usize)>,
    write_hit: Option<Rect>,
    stage: usize,
}

fn message(role: &str, text: &str, id: Option<&str>) -> AgentMessage {
    AgentMessage {
        turn: 1,
        role: role.into(),
        text: text.into(),
        id: id.map(str::to_owned),
    }
}

// The preview peer only sends model updates. It never starts an owner or runs a command.
fn replay(f: &mut Frontend, peer: &mut Peer, stage: usize) -> io::Result<()> {
    let tool = |role, text, id| message(role, text, Some(id));
    let say = |text| message("Agent", text, None);
    let mut patch = AgentModelPatch {
        busy: stage < 4,
        ..Default::default()
    };
    match stage {
        0 => {
            patch.changes = Some(Arc::new(vec![]));
            patch.messages = vec![
                message("You", "修复重试次数的边界，跑一下测试。", None),
                say("我先看重试策略，再用边界测试复现。"),
                tool("Tool · done", SRC, "read"),
                tool(
                    "Tool · error",
                    "stops_at_limit ... FAILED\nexit 101",
                    "first-test",
                ),
                say("上限是 3，第 4 次尝试却被放行了。我会收紧判断。"),
                tool("write · running", SRC, "write"),
            ];
        }
        1 => {
            patch.start = 5;
            patch.changes = Some(Arc::new(vec![change()]));
            patch.messages = vec![
                tool("Tool · done", SRC, "write"),
                tool("bash · running", CHECK, "retest"),
            ];
        }
        2 => {
            patch.start = 6;
            patch.messages = vec![
                tool("Tool · done", "stops_at_limit ... ok\nexit 0", "retest"),
                say("已修复重试边界。"),
            ];
        }
        3 | 4 => {
            patch.start = 7;
            patch.prefix_bytes = f.ui.agent.active().model.messages[7].text.len() as u32;
            patch.messages = vec![say(if stage == 3 {
                "上限为 3 时只允许 3 次尝试，"
            } else {
                "边界测试已通过。"
            })];
        }
        _ => unreachable!(),
    }
    peer.send_response(crate::wire::Response::Agent(AgentEvent::Model(patch)))?;
    peer.flush()?;
    f.client.poll()?;
    f.ui.poll_agent(&mut f.client, &f.config)?;
    if stage <= 1 {
        let code = source(stage == 1);
        let nav = f.ui.files.as_mut().unwrap();
        fs::write(nav.directory().join(SRC), &code)?;
        nav.preview.doc = Some(Document::new(&code));
    }
    Ok(())
}

fn fixture(
    parent: &Path,
    size: WindowSize,
) -> io::Result<(Frontend, std::os::unix::net::UnixStream)> {
    let root = parent.join("workspace");
    fs::create_dir(&root)?;
    for directory in ["src", "tests"] {
        fs::create_dir(root.join(directory))?;
    }
    for (name, body) in [
        (SRC, source(false).as_str()),
        (TEST, CASE),
        ("src/lib.rs", "mod limits;\npub use limits::Retry;\n"),
        (
            "Cargo.toml",
            "[package]\nname = \"workspace\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
        ),
    ] {
        fs::write(root.join(name), body)?;
    }
    let snapshot = Snapshot {
        name: "workspace".into(),
        controller: true,
        focused: 1,
        active_tab: 1,
        tabs: vec![TabView {
            id: 1,
            title: "workspace".into(),
            activity: TabActivity::Idle,
        }],
        panes: vec![PaneView {
            id: 1,
            title: "bash".into(),
            tab: 1,
            rect: rect(0, 1, u16::MAX, u16::MAX),
            cwd: Some("workspace".into()),
            process: Default::default(),
            blocks: vec![],
            command_blocks: vec![],
            input_generation: 0,
            shell_prompt: None,
        }],
    };
    let (client, socket) = Client::preview(snapshot)?;
    let mut f = Frontend::new(client, size, Config::load(None)?)?;
    f.ui.resources.set_workspace(f.client.snapshot().unwrap());
    let mut nav = FileNav::new(root)?;
    let finish = |nav: &mut FileNav| -> io::Result<()> {
        while nav.searching() {
            crate::sys::poll(&mut [crate::sys::watch(nav.fd(), libc::POLLIN)], -1)?;
            nav.poll()?;
        }
        Ok(())
    };
    finish(&mut nav)?;
    for name in ["src", "tests"] {
        let index = nav
            .scan
            .entries
            .iter()
            .position(|e| e.path.ends_with(name))
            .unwrap();
        nav.move_selection(index as isize - nav.selection() as isize);
        nav.enter_selected();
        finish(&mut nav)?;
    }
    let path = nav.directory().join(SRC);
    let index = nav
        .scan
        .entries
        .iter()
        .position(|e| e.path == path)
        .unwrap();
    nav.move_selection(index as isize - nav.selection() as isize);
    nav.preview_path = Some(path);
    f.ui.files = Some(nav);
    f.ui.files_open = true;
    f.ui.agent.open = true;
    f.ui.focus = Focus::Editor;
    Ok((f, socket))
}

fn screen(f: &mut Frontend, stage: usize) {
    let mut core = Core::new(f.layout().view, f.config.foreground, f.config.background);
    let output = if stage < 2 {
        "$ cargo test --test retry\r\ntest stops_at_limit ... \x1b[31mFAILED\x1b[0m\r\n\r\nworkspace $ "
    } else {
        "$ cargo test --test retry\r\ntest stops_at_limit ... \x1b[32mok\x1b[0m\r\n\r\nworkspace $ "
    };
    crate::vt::Parser::new().advance(&mut core, output.as_bytes());
    f.client
        .snapshot_and_screens_mut()
        .unwrap()
        .1
        .entry(1)
        .or_default()
        .apply(crate::screen::Update::capture_live(&core));
}

fn tool_rows(f: &Frontend, g: &mut Grid, p: &mut Preview, elapsed: Duration) {
    let running_time = format!(
        "{:.1}s",
        elapsed
            .saturating_sub(Duration::from_millis(1600))
            .as_secs_f32()
    );
    let chat = f.ui.agent.chat;
    let session = f.ui.agent.active();
    let (fg, bg) = (f.config.foreground, f.config.background);
    let (green, red) = diff_colors(fg);
    let edit = session.model.changes.first();
    let first = session
        .lines
        .len()
        .saturating_sub(usize::from(chat.rows) + session.model.scroll);
    for (y, line) in (chat.y..chat.y + chat.rows).zip(&session.lines[first..]) {
        let id = match line {
            AgentLine::Role(i) => session.model.messages[*i].id.as_deref(),
            AgentLine::Edit(_) => Some("path"),
            _ => continue,
        };
        let row = rect(chat.x, y, chat.cols, 1);
        let openable = matches!(id, Some("write" | "path")) && edit.is_some();
        let selected = p.edition == Edition::Refined && openable && p.diff.is_some();
        let bg = if selected {
            mix_color(fg, bg, 16)
        } else if openable && f.pointer.is_some_and(|(x, y)| row.contains(x, y)) {
            mix_color(fg, bg, 22)
        } else {
            bg
        };
        let (x, end) = (row.x + 1, row.x + row.cols);
        g.text(row.x, y, row.cols, "", fg, bg);
        if selected {
            g.text(row.x, y, 1, "▎", green, bg);
        }
        let (color, name, detail) = match id {
            Some("read") => (green, "read", SRC),
            Some("write") => (if edit.is_some() { green } else { YELLOW }, "write", ""),
            Some("first-test") => (red, CHECK, "0.8s"),
            Some("retest") if p.stage == 1 => (YELLOW, CHECK, running_time.as_str()),
            Some("retest") => (green, CHECK, "3.1s"),
            Some("path") => {
                g.text(x + 2, y, end - x - 2, SRC, MUTED, bg);
                continue;
            }
            _ => continue,
        };
        g.text(x, y, 1, "●", color, bg);
        let x = x + 2;
        if p.edition == Edition::Refined && matches!(id, Some("first-test" | "retest")) {
            let time = end - 1 - detail.len() as u16;
            let available = time.saturating_sub(x + 1);
            g.text(
                x,
                y,
                available,
                &crate::width::fit_middle(name, available),
                fg,
                bg,
            );
            g.text(time, y, detail.len() as u16, detail, MUTED, bg);
            continue;
        }
        let name_width = (name.len() as u16).min(end - x);
        g.text(x, y, name_width, name, fg, bg);
        let x = x + name_width;
        if let Some(edit) = edit.filter(|_| id == Some("write")) {
            let added = format!(" +{}", edit.added);
            g.text(x, y, end - x, &added, green, bg);
            let x = (x + added.len() as u16).min(end);
            g.text(x, y, end - x, &format!(" -{}", edit.removed), red, bg);
            p.write_hit = Some(row);
        } else {
            let x = (x + 2).min(end);
            g.text(x, y, end - x, detail, MUTED, bg);
        }
    }
}

fn composer(f: &Frontend, g: &mut Grid, proposal: bool) -> Option<(u16, u16)> {
    let r = f.ui.agent.editor;
    let session = f.ui.agent.active();
    let prefix = if proposal { 3 } else { 0 };
    let cols = session.editor_columns(usize::from(r.cols - prefix));
    let layout = session.editor_layout(cols, usize::from(r.rows));
    if proposal {
        for i in 0..r.rows {
            let range = layout.lines.get(layout.first + usize::from(i));
            let line = range.map_or("", |range| &session.model.input[range.clone()]);
            let width = if i == 0 && session.model.busy {
                r.cols - 3
            } else {
                r.cols
            };
            g.text(
                r.x,
                r.y + i,
                width,
                "",
                f.config.foreground,
                f.config.background,
            );
            g.text(
                r.x + prefix,
                r.y + i,
                width - prefix,
                line,
                f.config.foreground,
                f.config.background,
            );
        }
        g.text(r.x, r.y, prefix, " > ", ACCENT, f.config.background);
    }
    (f.ui.focus == Focus::Editor).then(|| {
        (
            r.x + prefix + layout.caret_column as u16,
            r.y + (layout.caret_row - layout.first) as u16,
        )
    })
}

fn center_diff(f: &Frontend, g: &mut Grid, (top, left): &mut (usize, usize), refined: bool) {
    let r = f.layout().preview;
    let edit = &f.ui.agent.active().model.changes[0];
    let (fg, bg) = (f.config.foreground, f.config.background);
    let (green, red) = diff_colors(fg);
    let rows = usize::from(r.rows.saturating_sub(2));
    *top = (*top).min(edit.diff.lines().count().saturating_sub(rows));
    let gutter = if refined { 6 } else { 1 };
    let width = usize::from(r.cols.saturating_sub(gutter));
    let longest = edit
        .diff
        .lines()
        .map(|line| {
            crate::width::text_width(if refined {
                line.strip_prefix([' ', '+', '-']).unwrap_or(line)
            } else {
                line
            })
        })
        .max()
        .unwrap_or(0);
    *left = (*left).min(longest.saturating_sub(width));
    let bar = mix_color(fg, bg, crate::panel::MIX_POPUP);
    g.text(
        r.x + 1,
        r.y,
        r.cols.saturating_sub(3),
        &format!("{}  ·  diff", edit.path.display()),
        fg,
        bar,
    );
    if refined {
        g.text(r.x, r.y, 1, "▎", green, bar);
    }
    // This fixture is a full-file hunk: removals take their old line number, all other records their new one.
    let (mut old, mut new) = (0, 0);
    for (i, (line, number)) in edit
        .diff
        .lines()
        .map(|line| {
            let first = line.as_bytes().first();
            old += usize::from(matches!(first, Some(b' ' | b'-')));
            new += usize::from(matches!(first, Some(b' ' | b'+')));
            (line, if first == Some(&b'-') { old } else { new })
        })
        .skip(*top)
        .chain(std::iter::repeat(("", 0)))
        .take(rows)
        .enumerate()
    {
        let ink = match line.as_bytes().first() {
            Some(b'+') => green,
            Some(b'-') => red,
            Some(b'@') => MUTED,
            _ => fg,
        };
        let paper = if line.starts_with(['+', '-']) {
            mix_color(ink, bg, 20)
        } else {
            bg
        };
        let y = r.y + 1 + i as u16;
        g.text(r.x, y, r.cols, "", ink, paper);
        if refined && let Some(body) = line.strip_prefix([' ', '+', '-']) {
            g.text(r.x + 1, y, 2, &format!("{number:>2}"), MUTED, paper);
            g.text(r.x + 4, y, 1, &line[..1], ink, paper);
            g.text(
                r.x + gutter,
                y,
                width as u16,
                &line_view(body, *left, width),
                fg,
                paper,
            );
        } else {
            let width = r.cols.saturating_sub(1);
            g.text(
                r.x + 1,
                y,
                width,
                &line_view(line, if refined { 0 } else { *left }, usize::from(width)),
                ink,
                paper,
            );
        }
    }
}

const TABS: [&str; 4] = ["CPU", "内存", "磁盘", "网络"];

fn monitor_area(f: &Frontend) -> Rect {
    let y = f.layout().files.rows + 2;
    rect(
        0,
        y,
        f.size.num_cols,
        f.size.num_lines.saturating_sub(y + 1),
    )
}

fn tab_rect(area: Rect, i: usize, refined: bool) -> Rect {
    let left = 1 + u32::from(area.cols - 2) * i as u32 / 4;
    let right = 1 + u32::from(area.cols - 2) * (i as u32 + 1) / 4;
    rect(
        left as u16,
        area.y,
        (right - left) as u16,
        if refined { 2 } else { 3 },
    )
}

fn value(t: &ResourceTrend) -> String {
    crate::system_stats::dash(t.value, |v| match t.unit {
        "%" => format!("{v:.0}%"),
        _ if v < 1. => format!("{:.0} KiB/s", v * 1024.),
        _ => format!("{v:.1} MiB/s"),
    })
}

fn monitor(f: &Frontend, g: &mut Grid, selected: usize, refined: bool) {
    let area = monitor_area(f);
    let end = area.y + area.rows;
    for y in area.y..end {
        g.text(0, y, area.cols, "", INK, BACKGROUND);
    }
    let stats = &f.ui.resources.stats;
    let network = stats.sample.networks.first();
    let range = f.ui.resources.range;
    let groups = [
        stats.system_trends(range, 0..1),
        stats.system_trends(range, 1..2),
        stats.system_trends(range, 2..4),
        network
            .map(|n| stats.network_trends(range, n))
            .unwrap_or_default(),
    ];
    for (i, (name, series)) in TABS.iter().zip(&groups).enumerate() {
        let tab = tab_rect(area, i, refined);
        let color = if i == selected { ACCENT } else { MUTED };
        let bg = if f.pointer.is_some_and(|(x, y)| tab.contains(x, y)) {
            HOVER
        } else {
            BACKGROUND
        };
        let reading = series.first().map(value).unwrap_or_else(|| "—".into());
        g.text(tab.x, tab.y, tab.cols, &format!("  {name}"), color, bg);
        let rule_y = tab.y + tab.rows - 1;
        if refined {
            let offset = 4 + crate::width::text_width(name) as u16;
            g.text(
                tab.x + offset,
                tab.y,
                tab.cols - offset,
                &reading,
                if i == selected { INK } else { MUTED },
                bg,
            );
            if i == selected {
                let n = (offset + crate::width::text_width(&reading) as u16).min(tab.cols - 1);
                g.text(
                    tab.x + 1,
                    rule_y,
                    n,
                    &"─".repeat(n.into()),
                    ACCENT,
                    BACKGROUND,
                );
            }
        } else {
            g.text(tab.x, tab.y + 1, tab.cols, &format!("  {reading}"), INK, bg);
            g.text(
                tab.x,
                rule_y,
                tab.cols,
                &"─".repeat(tab.cols.into()),
                if i == selected { ACCENT } else { BORDER },
                BACKGROUND,
            );
        }
    }
    let legend_y = area.y + if refined { 2 } else { 4 };
    let series = &groups[selected];
    let mut x = 2;
    for t in series.iter().filter(|_| !refined || series.len() > 1) {
        let legend = format!("{}  {}", t.name, value(t));
        let width = crate::width::text_width(&legend) as u16;
        g.text(
            x,
            legend_y,
            width,
            &legend,
            crate::monitor::series_color(t.name),
            BACKGROUND,
        );
        x += width + 3;
    }
    if let Some(t) = series.first().filter(|t| !t.summary.is_empty()) {
        g.text(
            x,
            legend_y,
            area.cols.saturating_sub(x + 1),
            &t.summary,
            MUTED,
            BACKGROUND,
        );
    }
    let details = match selected {
        0 => stats.sample.cpu_details.to_vec(),
        1 => stats.sample.memory_details.to_vec(),
        2 => stats.disk_details().to_vec(),
        _ => network.map(|n| n.details().to_vec()).unwrap_or_default(),
    };
    if series.is_empty() {
        g.text(
            2,
            legend_y,
            area.cols - 4,
            "RX  —    TX  —    无物理网卡",
            MUTED,
            BACKGROUND,
        );
        if refined {
            return;
        }
    }
    let height = area.rows.saturating_sub(11).clamp(1, 6) + if refined { 2 } else { 0 };
    let y = legend_y + 1;
    let x = 9;
    let width = area.cols - x - 2;
    let max = if selected < 2 {
        100.
    } else {
        series
            .iter()
            .flat_map(|t| t.points.iter().filter_map(|(_, v)| *v))
            .fold(0.001, f32::max)
    };
    if !series.is_empty() && height > 1 {
        let scale = if selected < 2 {
            "100%".into()
        } else {
            format!("{max:.2}")
        };
        g.text(2, y, x - 3, &scale, MUTED, BACKGROUND);
        g.text(2, y + height - 1, x - 3, "0", MUTED, BACKGROUND);
    }
    for row in [0, height.saturating_sub(1)] {
        let rule = "┄".repeat(width.into());
        g.text(x, y + row, width, &rule, BORDER, BACKGROUND);
    }
    for t in series {
        let graph = braille_trend(&t.points, width.into(), height.into(), range as f32, max);
        for (i, &bits) in graph.iter().enumerate().filter(|(_, b)| **b != 0) {
            let (col, row) = (
                x + (i % usize::from(width)) as u16,
                y + (i / usize::from(width)) as u16,
            );
            let old = u32::from(g.rows[usize::from(row)].cells[usize::from(col)].c);
            let bits = u32::from(bits)
                | if (0x2800..0x2900).contains(&old) {
                    old - 0x2800
                } else {
                    0
                };
            let dot = char::from_u32(0x2800 + bits).unwrap();
            g.text(
                col,
                row,
                1,
                &dot.to_string(),
                crate::monitor::series_color(t.name),
                BACKGROUND,
            );
        }
    }
    let axis = y + height;
    let period = match range {
        60 => "−60s",
        300 => "−5m",
        900 => "−15m",
        _ => "−1h",
    };
    g.text(x, axis, 5, period, MUTED, BACKGROUND);
    g.text(x + width - 4, axis, 4, "现在", MUTED, BACKGROUND);
    // Use the space below the plot for facts, not a second navigation column.
    let columns = if area.cols >= 92 { 3 } else { 2 };
    let cell = (area.cols - 4) / columns;
    for (i, (label, v)) in details.iter().enumerate() {
        let col = 2 + i as u16 % columns * cell;
        let row = axis + 2 + i as u16 / columns * 2;
        if row + 1 >= end {
            break;
        }
        g.text(col, row, cell - 1, label, MUTED, BACKGROUND);
        g.text(col, row + 1, cell - 1, v, INK, BACKGROUND);
    }
}

fn render(
    f: &mut Frontend,
    p: &mut Preview,
    elapsed: Duration,
) -> io::Result<(Grid, Option<(u16, u16)>)> {
    let (w, h) = (f.size.num_cols, f.size.num_lines);
    p.write_hit = None;
    if w < 64 || h < 20 {
        let mut g = Grid::new(rect(0, 0, w, h), f.config.foreground, f.config.background);
        g.text(
            1,
            h / 2,
            w.saturating_sub(2),
            "64 × 20 minimum",
            MUTED,
            f.config.background,
        );
        return Ok((g, None));
    }
    f.ui.resources.height = (h / 2).min(18);
    screen(f, p.stage);
    f.dirty = true;
    f.draw(&mut Vec::new())?;
    let mut g = f.frame.take().unwrap();
    let mut caret = None;
    if f.ui.agent.active().context.preview.is_none() {
        if p.edition != Edition::Native {
            tool_rows(f, &mut g, p, elapsed);
            if let Some(offset) = &mut p.diff {
                center_diff(f, &mut g, offset, p.edition == Edition::Refined);
            }
        }
        caret = composer(f, &mut g, p.edition != Edition::Native);
    }
    if f.ui.resources.open && p.edition != Edition::Native {
        monitor(f, &mut g, p.metric, p.edition == Edition::Refined);
    }
    let tag = match p.edition {
        Edition::Native => " A · 现版 ",
        Edition::Previous => " B · 上一版 ",
        Edition::Refined => " C · 细修 ",
    };
    let width = crate::width::text_width(tag) as u16;
    g.text(
        w - width,
        0,
        width,
        tag,
        MUTED,
        crate::ui::tab_row_color(&f.config),
    );
    Ok((g, caret))
}

fn metric(f: &mut Frontend, p: &mut Preview, index: usize) {
    p.metric = index;
    f.ui.resources.action(MonitorAction::Tab(index as u8 + 1));
    f.ui.focus = Focus::Monitor;
}

fn toggle_monitor(f: &mut Frontend, p: &mut Preview) {
    if f.ui.resources.open {
        f.ui.resources.action(MonitorAction::Close);
        f.ui.focus = Focus::Editor;
    } else {
        metric(f, p, p.metric);
    }
}

fn scroll_diff(p: &mut Preview, lines: isize) {
    if let Some((top, _)) = &mut p.diff {
        *top = top.saturating_add_signed(lines);
    }
}

fn mouse(f: &mut Frontend, p: &mut Preview, e: PointerEvent) {
    let (x, y) = (e.column, e.row);
    f.pointer = Some((x, y));
    let left = e.kind == PointerKind::Press(crate::input::LEFT);
    if f.size.num_cols < 64 || f.size.num_lines < 20 {
        return;
    }
    if f.ui.resources.open {
        let area = monitor_area(f);
        if area.contains(x, y) {
            if left {
                if p.edition == Edition::Native {
                    if let Some(MonitorAction::Tab(t @ 1..=4)) =
                        f.ui.resources.hit(false, x, y - area.y)
                    {
                        metric(f, p, usize::from(t - 1));
                    }
                } else if let Some(index) = (0..4)
                    .find(|&i| tab_rect(area, i, p.edition == Edition::Refined).contains(x, y))
                {
                    metric(f, p, index);
                }
            }
            return;
        }
    }
    if left && y == f.size.num_lines - 1 {
        match f.ui.resources.hit(true, x, 0) {
            Some(MonitorAction::Tab(t @ 1..=4)) => metric(f, p, usize::from(t - 1)),
            Some(MonitorAction::Tab(_) | MonitorAction::Close) => toggle_monitor(f, p),
            Some(action @ MonitorAction::Range(_)) => f.ui.resources.action(action),
            _ => (),
        }
        return;
    }
    let pane = f.layout().preview;
    if p.edition != Edition::Native && p.diff.is_some() && pane.contains(x, y) {
        match e.kind {
            PointerKind::Wheel(n) => scroll_diff(p, -3 * n as isize),
            _ if left && x == pane.x + pane.cols - 1 && y == pane.y => {
                p.diff = None;
                f.ui.focus = Focus::Editor;
            }
            _ if left && p.edition == Edition::Refined => f.ui.focus = Focus::Output,
            _ => (),
        }
        return;
    }
    if let PointerKind::Wheel(n) = e.kind {
        if f.ui.agent.chat.contains(x, y) {
            let model = &mut f.ui.agent.active_mut().model;
            model.scroll = model.scroll.saturating_add_signed(3 * n as isize);
        }
        return;
    }
    if !left {
        return;
    }
    if p.edition != Edition::Native && p.write_hit.is_some_and(|row| row.contains(x, y)) {
        p.diff = Some((0, 0));
        f.ui.focus = Focus::Output;
        return;
    }
    match f.ui.agent.hit(x, y) {
        Some(AgentAction::EditDiff(i) | AgentAction::ChangedFile(i))
            if p.edition != Edition::Native =>
        {
            if f.ui.agent.active().model.changes.get(i).is_some() {
                p.diff = Some((0, 0));
                f.ui.focus = Focus::Output;
            }
        }
        Some(
            action @ (AgentAction::Tool(_)
            | AgentAction::ToggleChanges
            | AgentAction::EditDiff(_)
            | AgentAction::ChangedFile(_)
            | AgentAction::ClosePreview),
        ) => {
            f.ui.activate_agent(action, &f.client);
        }
        Some(AgentAction::Editor) => f.ui.focus = Focus::Editor,
        _ => (),
    }
}

fn key(f: &mut Frontend, p: &mut Preview, bytes: &[u8]) {
    if bytes == b"\x1b" {
        if f.ui.agent.active().context.preview.is_some() {
            f.ui.activate_agent(AgentAction::ClosePreview, &f.client);
        } else if f.ui.resources.open {
            toggle_monitor(f, p);
        } else {
            p.diff = None;
        }
        f.ui.focus = Focus::Editor;
        return;
    }
    if let Some((symbol, _)) = crate::input::sequence_key(bytes) {
        if f.ui.focus == Focus::Monitor && matches!(symbol, keysym::LEFT | keysym::RIGHT) {
            metric(
                f,
                p,
                (p.metric + if symbol == keysym::RIGHT { 1 } else { 3 }) % 4,
            );
        } else if p.edition != Edition::Native
            && f.ui.focus == Focus::Output
            && let Some((_, left)) = &mut p.diff
        {
            match symbol {
                keysym::LEFT => *left = left.saturating_sub(4),
                keysym::RIGHT => *left += 4,
                _ => (),
            }
            scroll_diff(
                p,
                match symbol {
                    keysym::UP => -1,
                    keysym::DOWN => 1,
                    keysym::PAGE_UP => -(f.layout().preview.rows.saturating_sub(2) as isize),
                    keysym::PAGE_DOWN => f.layout().preview.rows.saturating_sub(2) as isize,
                    _ => 0,
                },
            );
        } else if f.ui.focus == Focus::Editor {
            f.ui.agent.active_mut().model.key(symbol, false);
        }
        return;
    }
    if bytes.starts_with(b"\x1b") {
        return;
    }
    for ch in String::from_utf8_lossy(bytes).chars() {
        match ch {
            '\x03' => f.running = false,
            '\t' => {
                if f.ui.agent.active().context.preview.is_some() {
                    f.ui.activate_agent(AgentAction::ClosePreview, &f.client);
                }
                p.edition = match p.edition {
                    Edition::Refined => Edition::Previous,
                    Edition::Previous => Edition::Native,
                    Edition::Native => Edition::Refined,
                };
            }
            '\x7f' | '\x08' if f.ui.focus == Focus::Editor => {
                f.ui.agent.active_mut().model.key(keysym::BACKSPACE, false)
            }
            ch if !ch.is_control() && f.ui.focus == Focus::Editor => {
                if let Err(error) =
                    f.ui.agent
                        .active_mut()
                        .model
                        .insert(ch.encode_utf8(&mut [0; 4]))
                {
                    f.ui.message(error);
                    break;
                }
            }
            _ => (),
        }
    }
}

pub fn run(root: &Path) -> io::Result<()> {
    let guard = TerminalGuard::enter(0, 1)?;
    let (mut f, socket) = fixture(root, terminal_size(1)?)?;
    let mut peer = Peer::new(socket)?;
    let mut p = Preview::default();
    replay(&mut f, &mut peer, 0)?;
    crate::sys::check(unsafe {
        libc::fcntl(1, libc::F_SETFL, guard.output_flags & !libc::O_NONBLOCK)
    })?;
    let mut out = io::stdout().lock();
    out.write_all(ENTER)?;
    let mut decoder = Decoder::default();
    let mut previous = None;
    let mut redraw = true;
    let mut started = Instant::now();
    let moments = [1600, 4700, 5150, 5700].map(Duration::from_millis);
    while f.running {
        if redraw {
            let (frame, caret) = render(&mut f, &mut p, started.elapsed())?;
            let mut bytes = b"\x1b[?2026h".to_vec();
            frame.ansi(&mut bytes, previous.as_ref())?;
            f.draw_cursor(&mut bytes, caret)?;
            bytes.extend_from_slice(b"\x1b[?2026l");
            out.write_all(&bytes)?;
            out.flush()?;
            previous = Some(frame);
        }
        let now = Instant::now();
        let stats = &mut f.ui.resources.stats;
        let timeout = [
            decoder.timeout(now),
            stats.deadline().map(|t| t.saturating_duration_since(now)),
            moments
                .get(p.stage)
                .map(|&t| (started + t).saturating_duration_since(now)),
        ]
        .into_iter()
        .flatten()
        .min()
        .unwrap_or(Duration::ZERO);
        let mut fds = [
            crate::sys::watch(0, libc::POLLIN),
            crate::sys::watch(guard.signals.as_raw_fd(), libc::POLLIN),
            crate::sys::watch(stats.fd(), libc::POLLIN),
            crate::sys::watch(f.ui.agent.layout_fd(), libc::POLLIN),
        ];
        crate::sys::poll(&mut fds, timeout.as_millis().max(1) as i32)?;
        if fds[0].revents & (libc::POLLHUP | libc::POLLERR) != 0 {
            return Ok(());
        }
        redraw = stats.refresh(Some(root), true, fds[2].revents != 0)?;
        if fds[3].revents != 0 {
            redraw |= f.ui.agent.poll_layout()?;
        }
        while let Some(signal) = guard.next_signal()? {
            if signal != libc::SIGWINCH as u32 {
                return Ok(());
            }
            f.size = terminal_size(1)?;
            previous = None;
            redraw = true;
        }
        if moments
            .get(p.stage)
            .is_some_and(|&t| started.elapsed() >= t)
        {
            p.stage += 1;
            replay(&mut f, &mut peer, p.stage)?;
            redraw = true;
        }
        let mut events = Vec::new();
        if fds[0].revents & libc::POLLIN != 0 {
            let mut buf = [0u8; 4096];
            let n = io::stdin().read(&mut buf)?;
            if n == 0 {
                return Ok(());
            }
            events = decoder.feed(&buf[..n], Instant::now());
        }
        events.extend(decoder.expire(Instant::now()));
        for event in events {
            redraw = true;
            match event {
                Input::Alt(b'm') => toggle_monitor(&mut f, &mut p),
                Input::Alt(b'r') => {
                    p.stage = 0;
                    p.diff = None;
                    f.ui.agent.active_mut().model.scroll = 0;
                    if f.ui.agent.active().context.preview.is_some() {
                        f.ui.activate_agent(AgentAction::ClosePreview, &f.client);
                    }
                    started = Instant::now();
                    replay(&mut f, &mut peer, p.stage)?;
                }
                Input::Bytes(bytes) => key(&mut f, &mut p, &bytes),
                Input::Mouse(e) => mouse(&mut f, &mut p, e),
                Input::PasteData(bytes) if f.ui.focus == Focus::Editor => {
                    if let Err(error) =
                        f.ui.agent
                            .active_mut()
                            .model
                            .insert(&String::from_utf8_lossy(&bytes))
                    {
                        f.ui.message(error);
                    }
                }
                _ => (),
            }
        }
    }
    Ok(())
}
