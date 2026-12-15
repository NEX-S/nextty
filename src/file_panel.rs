use crate::config::Config;
use crate::files::FileNav;
use crate::panel::{ACCENT, DANGER, Grid, MIX_MUTED, MIX_POPUP, MIX_SOFT, mix_color, rect};
use crate::workspace::Rect;

/// The list rows below the search row, if any, and the first entry they show.
pub(crate) struct Layout {
    pub body: Rect,
    pub first: usize,
}

impl Layout {
    pub fn new(area: Rect, files: &mut FileNav) -> Self {
        let top = u16::from(files.is_search());
        let body = rect(
            area.x,
            area.y + top,
            area.cols.saturating_sub(1),
            area.rows.saturating_sub(top),
        );
        let first = files.follow_selection(usize::from(body.rows));
        Self { body, first }
    }

    pub fn entry_at(&self, files: &FileNav, column: u16, row: u16) -> Option<usize> {
        if !self.body.contains(column, row) {
            return None;
        }
        let index = self.first + usize::from(row - self.body.y);
        (index < files.scan.entries.len()).then_some(index)
    }
}

pub(crate) fn sidebar_width(columns: u16) -> u16 {
    (columns / 3).clamp(12, 32).min(columns.saturating_sub(12))
}

pub(crate) fn document_rows(body: u16, open: bool) -> u16 {
    if open {
        (body - body / 3).min(body.saturating_sub(2))
    } else {
        0
    }
}

pub(crate) fn preview_rect(canvas: Rect) -> Rect {
    let cols = (canvas.cols.saturating_mul(7) / 10)
        .max(12)
        .min(canvas.cols);
    let rows = (canvas.rows.saturating_mul(7) / 10).max(6).min(canvas.rows);
    rect(
        canvas.x + (canvas.cols - cols) / 2,
        canvas.y + (canvas.rows - rows) / 2,
        cols,
        rows,
    )
}

pub(crate) fn list(
    files: &mut FileNav,
    rect: Rect,
    preedit: &str,
    focused: bool,
    config: &Config,
) -> Grid {
    let layout = Layout::new(rect, files);
    let (foreground, background) = (config.foreground, config.background);
    let muted = mix_color(foreground, background, MIX_MUTED);
    let mut grid = Grid::new(rect, muted, background);
    if rect.cols == 0 {
        return grid;
    }
    let divider = crate::panel::rgb(mix_color(foreground, background, MIX_SOFT));
    for row in &mut grid.rows {
        let cell = row.cells.last_mut().unwrap();
        cell.c = '│';
        cell.fg = divider;
        row.used = row.cells.len();
    }
    let (x, width) = (rect.x + 1, rect.cols.saturating_sub(2));
    if let Some(query) = &files.query {
        if focused {
            let (text, _) = query.label(preedit, usize::from(width));
            grid.text(x, rect.y, width, &text, ACCENT, background);
        } else {
            grid.text(
                x,
                rect.y,
                width,
                &format!("⌕ {}", query.text),
                muted,
                background,
            );
        }
    }
    let rows = usize::from(layout.body.rows);
    let entries = files.scan.entries.iter().skip(layout.first).take(rows);
    for (index, entry) in (layout.first..).zip(entries) {
        let y = layout.body.y + (index - layout.first) as u16;
        let label = files.entry_label(entry, width);
        let selected = index == files.selection();
        let (color, paper) = match (selected, focused) {
            (true, true) => (foreground, mix_color(foreground, background, MIX_SOFT)),
            (true, false) => (muted, mix_color(foreground, background, 12)),
            _ => (muted, background),
        };
        grid.text(x, y, width, &label, color, paper);
        if selected && rect.cols > 1 {
            let marker = if focused { ACCENT } else { muted };
            grid.text(rect.x, y, 1, "▎", marker, paper);
        }
    }
    let message = match &files.scan.error {
        Some(error) => Some((error.to_string(), DANGER)),
        None if !files.scan.entries.is_empty() => None,
        None if files.searching() => Some(("Loading…".into(), muted)),
        None if files.is_search() => Some(("No matches".into(), muted)),
        None => Some(("Empty directory".into(), muted)),
    };
    if let Some((text, color)) = message {
        let y = if files.scan.entries.is_empty() {
            layout.body.y
        } else {
            rect.y + rect.rows.saturating_sub(1)
        };
        grid.text(x, y, width, &text, color, background);
    }
    grid
}

pub(crate) fn preview(files: &mut FileNav, rect: Rect, focused: bool, config: &Config) -> Grid {
    let (fg, bg) = (config.foreground, config.background);
    let muted = mix_color(fg, bg, MIX_MUTED);
    let path = files.preview_path.as_deref().unwrap();
    let title = path
        .strip_prefix(files.directory())
        .unwrap_or(path)
        .to_string_lossy();
    let bar = mix_color(fg, bg, MIX_POPUP);
    let mut grid = Grid::new(rect, fg, bg);
    let width = rect.cols.saturating_sub(1);
    grid.text(
        rect.x,
        rect.y,
        rect.cols,
        if focused { "▎" } else { "" },
        ACCENT,
        bar,
    );
    let note = if rect.cols >= 24 { "Read-only" } else { "" };
    let title_width = width.saturating_sub(2 + note.len() as u16 + u16::from(!note.is_empty()));
    grid.text(
        rect.x + 1,
        rect.y,
        title_width,
        &crate::width::fit_middle(&title, title_width),
        fg,
        bar,
    );
    if !note.is_empty() {
        let cols = note.len() as u16;
        grid.text(rect.x + width - cols - 1, rect.y, cols, note, muted, bar);
    }
    grid.text(rect.x + width, rect.y, 1, "×", muted, bar);
    let body = crate::panel::rect(rect.x + 1, rect.y + 1, width, rect.rows.saturating_sub(2));
    let preview = &mut files.preview;
    let rows = usize::from(body.rows);
    let cols = usize::from(body.cols);
    preview.top = preview.top.min(preview.lines.len().saturating_sub(rows));
    preview.left = preview.left.min(preview.longest.saturating_sub(cols));
    if files.preview_pending {
        grid.text(body.x, body.y, body.cols, "Loading…", muted, bg);
    } else if let Some(error) = &preview.error {
        grid.text(
            body.x,
            body.y,
            body.cols,
            &error.to_string(),
            crate::panel::diff_colors(fg).1,
            bg,
        );
    } else if preview.lines.is_empty() {
        grid.text(body.x, body.y, body.cols, "Empty file", muted, bg);
    }
    let lines = preview.lines.iter().skip(preview.top).take(rows);
    for (y, line) in (body.y..).zip(lines) {
        let line = crate::width::line_view(line, preview.left, cols);
        grid.text(body.x, y, body.cols, &line, fg, bg);
    }
    let y = rect.y + rect.rows.saturating_sub(1);
    grid.text(
        rect.x,
        y,
        rect.cols,
        &"─".repeat(usize::from(rect.cols)),
        muted,
        bg,
    );
    if preview.truncated {
        grid.text(body.x, y, body.cols.min(15), "View truncated", muted, bg);
    }
    grid
}

pub(crate) struct RecordedDiff {
    session: u64,
    pub path: std::path::PathBuf,
    edit: Option<(u64, String)>,
    rows: Vec<DiffLine>,
    digits: usize,
    longest: usize,
    pub top: usize,
    pub left: usize,
}

struct DiffLine {
    number: Option<usize>,
    mark: u8,
    text: String,
    changed: std::ops::Range<usize>,
}

// A receipt lists removals, then additions. Pair lines in order within each run,
// ignoring the metadata that can follow a line without a final newline.
fn mark_changes(rows: &mut [DiffLine]) {
    fn common(a: impl Iterator<Item = char>, b: impl Iterator<Item = char>) -> usize {
        a.zip(b)
            .take_while(|(x, y)| x == y)
            .map(|(c, _)| c.len_utf8())
            .sum()
    }
    for run in rows.split_mut(|r| r.mark == b' ' || r.mark == 0 && !r.text.starts_with("\\ ")) {
        let Some(at) = run.iter().position(|r| r.mark == b'+') else {
            continue;
        };
        let (old, new) = run.split_at_mut(at);
        let removed = old.iter_mut().filter(|r| r.mark == b'-');
        let added = new.iter_mut().filter(|r| r.mark == b'+');
        for (a, b) in removed.zip(added) {
            let prefix = common(a.text.chars(), b.text.chars());
            let suffix = common(
                a.text[prefix..].chars().rev(),
                b.text[prefix..].chars().rev(),
            );
            if 2 * (prefix + suffix) < a.text.len().min(b.text.len())
                || a.text[..prefix].trim().is_empty()
                    && a.text[a.text.len() - suffix..].trim().is_empty()
            {
                continue;
            }
            let start = crate::width::line_width(&a.text[..prefix]);
            for line in [a, b] {
                let middle = &line.text[prefix..line.text.len() - suffix];
                line.changed = start..start + crate::width::line_width(middle);
            }
        }
    }
}

impl RecordedDiff {
    pub fn new(
        session: u64,
        changes: &[crate::workspace::AgentChange],
        index: usize,
        all: bool,
    ) -> Option<Self> {
        let change = changes.get(index)?;
        let mut rows = Vec::new();
        let mut push = |number, mark, text: &str| {
            rows.push(DiffLine {
                number,
                mark,
                text: text.to_owned(),
                changed: 0..0,
            })
        };
        for (_, entry) in changes.iter().enumerate().filter(|(at, e)| {
            if all {
                e.path == change.path
            } else {
                *at == index
            }
        }) {
            if all {
                push(
                    None,
                    0,
                    &format!("Turn {} · +{} -{}", entry.turn, entry.added, entry.removed),
                );
            }
            let mut numbers = None;
            for line in entry.diff.lines() {
                if let Some(range) = line.strip_prefix("@@ -") {
                    numbers = range.split_once(" +").and_then(|(old, new)| {
                        let start = |s: &str| s.split([',', ' ']).next()?.parse::<usize>().ok();
                        Some((start(old)?, start(new)?))
                    });
                    push(None, 0, line);
                } else if let Some((old, new)) = &mut numbers
                    && let Some(text) = line.strip_prefix([' ', '+', '-'])
                {
                    let mark = line.as_bytes()[0];
                    push(Some(if mark == b'-' { *old } else { *new }), mark, text);
                    *old += usize::from(mark != b'+');
                    *new += usize::from(mark != b'-');
                } else if numbers.is_some()
                    || !(line.starts_with("--- ") || line.starts_with("+++ "))
                {
                    push(None, 0, line);
                }
            }
            if entry.truncated {
                push(None, 0, "[Diff truncated]");
            }
            if entry.diff.is_empty() && !entry.truncated {
                push(None, 0, "No line changes");
            }
        }
        mark_changes(&mut rows);
        let digits = rows
            .iter()
            .filter_map(|row| row.number)
            .max()
            .unwrap_or(1)
            .to_string()
            .len()
            .max(2);
        let longest = rows
            .iter()
            .map(|row| crate::width::line_width(&row.text))
            .max()
            .unwrap_or(0);
        Some(Self {
            session,
            path: change.path.clone(),
            edit: (!all).then(|| (change.turn, change.tool_id.clone())),
            rows,
            digits,
            longest,
            top: 0,
            left: 0,
        })
    }

    pub fn source(
        &self,
        session: u64,
        changes: &[crate::workspace::AgentChange],
    ) -> Option<crate::agent::panel::AgentAction> {
        use crate::agent::panel::AgentAction;
        if self.session != session {
            return None;
        }
        match &self.edit {
            Some((turn, tool)) => changes
                .iter()
                .position(|c| c.path == self.path && c.turn == *turn && c.tool_id == *tool)
                .map(AgentAction::EditDiff),
            None => changes
                .iter()
                .position(|c| c.path == self.path)
                .map(AgentAction::ChangedFile),
        }
    }

    pub fn is_edit(&self, session: u64, turn: u64, tool: &str, path: &std::path::Path) -> bool {
        self.session == session
            && self.path == path
            && self
                .edit
                .as_ref()
                .is_some_and(|(t, id)| *t == turn && id == tool)
    }

    pub fn text_columns(&self, columns: u16) -> u16 {
        columns.saturating_sub(self.digits as u16 + 4)
    }

    pub fn grid(&mut self, area: Rect, config: &Config) -> Grid {
        let (fg, bg) = (config.foreground, config.background);
        let (green, red) = crate::panel::diff_colors(fg);
        let muted = mix_color(fg, bg, MIX_MUTED);
        let bar = mix_color(fg, bg, MIX_POPUP);
        let mut g = Grid::new(area, fg, bg);
        if area.rows == 0 || area.cols == 0 {
            return g;
        }
        let width = area.cols.saturating_sub(1);
        g.text(area.x, area.y, area.cols, "▎", green, bar);
        let kind = if self.edit.is_some() {
            "Single write"
        } else {
            "Edit history"
        };
        let title = format!("{}  ·  {kind}", self.path.display());
        g.text(
            area.x + 1,
            area.y,
            width.saturating_sub(1),
            &crate::width::fit_middle(&title, width.saturating_sub(1)),
            fg,
            bar,
        );
        g.text(area.x + width, area.y, 1, "×", muted, bar);
        let rows = area.rows.saturating_sub(2) as usize;
        let cols = self.text_columns(area.cols);
        let gutter = area.cols - cols;
        let cols = usize::from(cols);
        self.top = self.top.min(self.rows.len().saturating_sub(rows));
        self.left = self.left.min(self.longest.saturating_sub(cols));
        for (i, row) in self.rows.iter().skip(self.top).take(rows).enumerate() {
            let y = area.y + 1 + i as u16;
            let color = match row.mark {
                b'+' => green,
                b'-' => red,
                _ => fg,
            };
            let paper = if matches!(row.mark, b'+' | b'-') {
                mix_color(color, bg, 20)
            } else {
                bg
            };
            g.text(area.x, y, area.cols, "", fg, paper);
            if let Some(number) = row.number {
                g.text(
                    area.x + 1,
                    y,
                    self.digits as u16,
                    &format!("{number:>width$}", width = self.digits),
                    muted,
                    paper,
                );
                g.text(
                    area.x + gutter.saturating_sub(2),
                    y,
                    1,
                    &char::from(row.mark).to_string(),
                    color,
                    paper,
                );
                g.text(
                    area.x + gutter,
                    y,
                    cols as u16,
                    &crate::width::line_view(&row.text, self.left, cols),
                    fg,
                    paper,
                );
                let start = row.changed.start.saturating_sub(self.left);
                let end = row.changed.end.saturating_sub(self.left).min(cols);
                if start < end {
                    g.recolor(
                        rect(area.x + gutter + start as u16, y, (end - start) as u16, 1),
                        mix_color(color, bg, 68),
                    );
                }
            } else {
                g.text(area.x + 1, y, width, &row.text, muted, bg);
            }
        }
        g.text(
            area.x,
            area.y + area.rows - 1,
            area.cols,
            &"─".repeat(area.cols.into()),
            muted,
            bg,
        );
        g
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diff_marks_changed_cells_after_a_tab_and_horizontal_scroll() {
        let change = crate::workspace::AgentChange {
            diff: "@@ -1 +1 @@\n-\t中:红;\n+\t中:绿;\n".into(),
            ..Default::default()
        };
        let mut diff = RecordedDiff::new(1, &[change], 0, false).unwrap();
        diff.left = 6;
        let grid = diff.grid(rect(3, 1, 10, 5), &Config::default());
        for row in &grid.rows[2..4] {
            let text = &row.cells[6..];
            assert_eq!((text[0].c, text[3].c), (':', ';'));
            assert_eq!(text[0].bg, text[3].bg);
            assert_ne!(text[0].bg, text[1].bg);
            assert_eq!(text[1].bg, text[2].bg);
        }
    }

    #[test]
    fn loaded_files_render_the_search_row_and_preview_text() {
        use crate::files::tests::{Fixture, finish};
        let fixture = Fixture::new();
        std::fs::write(fixture.file("中.txt"), "hello 中文\n").unwrap();
        let mut files = FileNav::new(fixture.0.clone()).unwrap();
        finish(&mut files);
        files.insert_query("中");
        finish(&mut files);
        let area = rect(0, 1, 24, 15);
        let layout = Layout::new(area, &mut files);
        assert_eq!(layout.entry_at(&files, 1, layout.body.y), Some(0));
        let config = Config::default();
        let list = list(&mut files, area, "文", true, &config);
        assert!(list.rows[0].cells.iter().any(|cell| cell.c == '文'));
        files.focus_preview().unwrap();
        finish(&mut files);
        let preview = preview(&mut files, rect(24, 1, 32, 14), false, &config);
        let title: String = preview.rows[0].cells.iter().map(|cell| cell.c).collect();
        assert!(title.contains("Read-only"));
        let first = &preview.rows[1];
        let text: String = first.cells.iter().map(|cell| cell.c).collect();
        assert!(text.contains("hello"));
    }
}
