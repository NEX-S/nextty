use crate::agent::markdown::{self, Markdown};
use crate::config::Config;
use crate::context::{self, ContextItem};
use crate::core::{Flags, Mode, Side};
use crate::input::{InputTarget, LEFT, MIDDLE, PointerKind, RIGHT, SHIFT, keysym};
use crate::panel::{
    ACCENT, DANGER, FAILED, Grid, MIX_MUTED, MIX_POPUP, MIX_SOFT, WARNING, mix_color, rect, rgb,
};
use crate::ui::{Effect, Focus, Pointer, SELECT_SCROLL_INTERVAL, Ui, WHEEL_LINES};
use crate::width::{scalar_width, text_width};
use crate::worker::Worker;
use crate::workspace::{
    Action, AgentChange, AgentDraft, AgentDrafts, AgentEvent, AgentMessage, AgentModelPatch,
    AgentRecovery, AgentRequest, AgentSend, Client, PaneId, Rect,
};
use crate::workspace::{AgentTool, ToolStatus};
use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io;
use std::ops::Range;
use std::os::fd::RawFd;
use std::sync::Arc;
use std::time::{Duration, Instant};

const INPUT_LIMIT: usize = 64 * 1024;
const SESSION_ROWS: usize = 10;
const INPUT_PROMPT: &str = " > ";
const REWIND_LABEL: &str = " ← ";
const MARKED_INDENT: u16 = 3;

#[derive(Default)]
pub(crate) struct AgentView {
    pub busy: bool,
    confirming_settings: bool,
    awaiting_input: bool,
    pub messages: Vec<AgentMessage>,
    pub changes: Arc<Vec<AgentChange>>,
    // First record index and total line counts for each path, in first-seen order.
    changed_files: Vec<(usize, u32, u32)>,
    pub changes_omitted: u32,
    pub scroll: usize,
    pub pending: Vec<AgentRequest>,
}

impl AgentView {
    fn update_changes(&mut self, changes: &Arc<Vec<AgentChange>>) {
        self.changes.clone_from(changes);
        self.changed_files.clear();
        let mut positions = HashMap::new();
        for (index, change) in changes.iter().enumerate() {
            let position = *positions.entry(&change.path).or_insert_with(|| {
                self.changed_files.push((index, 0, 0));
                self.changed_files.len() - 1
            });
            self.changed_files[position].1 += change.added;
            self.changed_files[position].2 += change.removed;
        }
    }

    fn edits(&self, message: &AgentMessage) -> impl Iterator<Item = usize> {
        self.changes
            .iter()
            .enumerate()
            .filter_map(move |(index, edit)| {
                (edit.turn == message.turn && Some(&edit.tool_id) == message.id.as_ref())
                    .then_some(index)
            })
    }

    /// Applies an owner patch; returns false when it only extends the streamed reply, which
    /// is redrawn once its Markdown is ready.
    pub fn restore_patch(&mut self, patch: &AgentModelPatch) -> io::Result<ModelChange> {
        let reply = |message: &AgentMessage| message.role == "Agent" && message.id.is_none();
        let appended = match (
            self.messages.get(patch.start as usize..),
            &patch.messages[..],
        ) {
            (Some([old]), [new]) => {
                reply(old)
                    && reply(new)
                    && old.turn == new.turn
                    && old.text.len() == patch.prefix_bytes as usize
            }
            _ => false,
        };
        let sending = self
            .pending
            .iter()
            .any(|request| matches!(request, AgentRequest::Send(_)));
        let busy = patch.busy || sending;
        let redraw = !appended
            || busy != self.busy
            || patch.changes.is_some()
            || patch.changes_omitted != self.changes_omitted;
        let full = patch.changes.is_some()
            || patch.changes_omitted != self.changes_omitted
            || (!appended && patch.start == 0 && !patch.messages.is_empty());
        let from = (!full && redraw && !patch.messages.is_empty()).then_some(patch.start as usize);
        if self.awaiting_input
            && patch.messages.iter().any(|message| {
                message.role == "You"
                    && self
                        .messages
                        .last()
                        .is_none_or(|last| message.turn > last.turn)
            })
        {
            self.awaiting_input = false;
        }
        patch.apply_messages(&mut self.messages)?;
        if let Some(changes) = &patch.changes {
            self.update_changes(changes);
        }
        self.changes_omitted = patch.changes_omitted;
        self.confirming_settings &= busy;
        self.awaiting_input &= busy;
        self.busy = busy;
        Ok(ModelChange { redraw, full, from })
    }
}

pub(crate) struct ModelChange {
    pub(crate) redraw: bool,
    full: bool,
    from: Option<usize>,
}

#[derive(Default)]
pub(crate) struct Prompt {
    pub input: String,
    pub cursor: usize,
    pub anchor: Option<usize>,
    columns: usize,
    dirty_from: Option<usize>,
    lines: Vec<Range<usize>>,
}

impl Prompt {
    fn new(input: String) -> Self {
        Self {
            cursor: input.len(),
            input,
            ..Self::default()
        }
    }

    fn composed(&self, preedit: &str) -> Self {
        let (before, after) = self.input.split_at(self.cursor);
        Self {
            input: [before, preedit, after].concat(),
            cursor: self.cursor + preedit.len(),
            ..Self::default()
        }
    }

    pub fn selection(&self) -> Option<Range<usize>> {
        let anchor = self.anchor?;
        (anchor != self.cursor).then(|| anchor.min(self.cursor)..anchor.max(self.cursor))
    }

    fn select_all(&mut self) {
        self.anchor = Some(0);
        self.cursor = self.input.len();
    }

    pub fn clear_input(&mut self) {
        *self = Self::default();
    }

    fn set_cursor(&mut self, offset: usize, extend: bool) {
        if extend {
            self.anchor.get_or_insert(self.cursor);
        } else {
            self.anchor = None;
        }
        self.cursor = offset;
    }

    pub fn insert(&mut self, text: &str) -> Result<(), String> {
        let range = self.selection().unwrap_or(self.cursor..self.cursor);
        if self.input.len() - range.len() + text.len() > INPUT_LIMIT {
            return Err("Agent input exceeds 64 KiB".into());
        }
        self.replace(range, text);
        Ok(())
    }

    fn replace(&mut self, range: Range<usize>, text: &str) {
        self.dirty_from = Some(
            self.dirty_from
                .map_or(range.start, |old| old.min(range.start)),
        );
        self.set_cursor(range.start + text.len(), false);
        self.input.replace_range(range, text);
    }

    pub fn key(&mut self, symbol: u32, shift: bool) {
        let before = self
            .input
            .floor_char_boundary(self.cursor.saturating_sub(1));
        let after = self.input.ceil_char_boundary(self.cursor + 1);
        let selection = self.selection();
        let collapse = selection.clone().filter(|_| !shift);
        let offset = match symbol {
            keysym::LEFT => collapse.map_or(before, |range| range.start),
            keysym::RIGHT => collapse.map_or(after, |range| range.end),
            keysym::HOME => self.input[..self.cursor].rfind('\n').map_or(0, |at| at + 1),
            keysym::END => self.input[self.cursor..]
                .find('\n')
                .map_or(self.input.len(), |at| self.cursor + at),
            keysym::BACKSPACE | keysym::DELETE => {
                let range = selection.unwrap_or(if symbol == keysym::BACKSPACE {
                    before..self.cursor
                } else {
                    self.cursor..after
                });
                self.replace(range, "");
                return;
            }
            _ => return,
        };
        self.set_cursor(offset, shift);
    }
}

/// A drawn panel; where its controls are stays in `AgentPanel` for the pointer.
pub(crate) struct Panel {
    pub grid: Grid,
    pub backdrop: Option<Grid>,
    pub preview: Option<Rect>,
    pub cursor: Option<(u16, u16)>,
    /// The editor's lines and first visible row.
    #[cfg_attr(not(feature = "gui"), expect(dead_code))]
    pub editor: (usize, usize),
    hits: Vec<(Rect, AgentAction)>,
    chat: Rect,
    bg: u32,
}

fn hit_at(hits: &[(Rect, AgentAction)], column: u16, row: u16) -> Option<AgentAction> {
    hits.iter()
        .rfind(|(rect, _)| rect.contains(column, row))
        .map(|(_, action)| *action)
}

impl Panel {
    fn text(&mut self, x: u16, y: u16, columns: u16, text: &str, foreground: u32) {
        self.grid.text(x, y, columns, text, foreground, self.bg);
    }

    fn hit(&mut self, x: u16, y: u16, cols: u16, action: AgentAction) {
        self.hits.push((rect(x, y, cols, 1), action));
    }
}

fn editor(ui: &mut Ui, side: Rect) -> (Rect, EditorLayout) {
    let session = ui.agent.active_mut();
    let max_rows = (side.rows / 3).clamp(1, 8);
    let mut area = rect(side.x + 1, side.y, side.cols.saturating_sub(2), max_rows);
    let layout = session.editor_layout(area);
    area.rows = session
        .composer
        .lines
        .len()
        .max(2)
        .min(usize::from(max_rows)) as u16;
    area.y = (side.y + side.rows).saturating_sub(area.rows);
    (area, layout)
}

pub(crate) fn draw(
    ui: &mut Ui,
    config: &Config,
    side: Rect,
    // The window without its tab row and footer; a preview floats over it.
    canvas: Rect,
    pointer: Option<(u16, u16)>,
    preedit: &str,
) -> io::Result<Panel> {
    // A preview floats over the panel as it was drawn without it.
    let backdrop = match ui.agent.active_mut().context.preview.take() {
        Some(preview) => {
            let base = draw(ui, config, side, canvas, None, "");
            ui.agent.active_mut().context.preview = Some(preview);
            Some(base?.grid)
        }
        None => None,
    };
    let (editor, editor_layout) = editor(ui, side);
    let editor_rows = ui.agent.active().composer.lines.len();
    let area = backdrop
        .as_ref()
        .map_or(side, |_| crate::file_panel::preview_rect(canvas));
    let (foreground, bg) = (config.foreground, config.background);
    let mut grid = ui
        .agent
        .spare_grid
        .take()
        .unwrap_or_else(|| Grid::new(area, foreground, bg));
    grid.reset(area, foreground, bg);
    let mut hits = std::mem::take(&mut ui.agent.hits);
    hits.clear();
    let mut painter = AgentPainter {
        ui,
        side,
        pointer,
        preedit,
        frame: Panel {
            grid,
            backdrop,
            hits,
            chat: Rect::default(),
            preview: None,
            cursor: None,
            editor: (editor_rows, editor_layout.first),
            bg,
        },
        palette: Palette {
            bg,
            foreground,
            muted: mix_color(foreground, bg, MIX_MUTED),
            user_bg: mix_color(foreground, bg, MIX_SOFT),
            selection_bg: mix_color(foreground, bg, 70),
            error: mix_color(DANGER, foreground, 128),
        },
    };
    // Compose on a temporary prompt so the wrapped transcript and IME caret agree.
    let session = painter.ui.agent.active_mut();
    let composing = if !preedit.is_empty() && painter.ui.focus == Focus::Editor {
        session.rewind.as_mut().map(|(_, edit)| {
            let preview = edit.composed(preedit);
            std::mem::replace(edit, preview)
        })
    } else {
        None
    };
    if composing.is_some() {
        session.columns = 0;
    }
    painter.ui.agent.clock_tick = None;
    let result = painter.draw_agent(editor, editor_layout);
    if let Some(original) = composing {
        let session = painter.ui.agent.active_mut();
        *session.prompt_mut() = original;
        session.columns = 0;
    }
    result?;
    let AgentPainter { ui, mut frame, .. } = painter;
    ui.agent.hits = std::mem::take(&mut frame.hits);
    ui.agent.chat = frame.chat;
    ui.agent.editor = editor;
    Ok(frame)
}

struct AgentPainter<'a> {
    ui: &'a mut Ui,
    side: Rect,
    pointer: Option<(u16, u16)>,
    preedit: &'a str,
    frame: Panel,
    palette: Palette,
}

#[derive(Clone, Copy)]
struct Palette {
    bg: u32,
    foreground: u32,
    muted: u32,
    user_bg: u32,
    selection_bg: u32,
    error: u32,
}

fn draw_edit_row(
    grid: &mut Grid,
    (x, y, cols): (u16, u16, u16),
    path: &str,
    (added, removed): (u32, u32),
    p: Palette,
) {
    let (added_color, removed_color) = crate::panel::diff_colors(p.foreground);
    let (plus, minus) = (format!(" +{added}"), format!(" -{removed}"));
    let counts = (plus.len() + minus.len()).min(usize::from(cols)) as u16;
    let plus_width = (plus.len() as u16).min(counts);
    let path_width = cols - counts;
    let path = crate::width::fit_middle(path, path_width);
    grid.text(x, y, path_width, &path, p.foreground, p.bg);
    grid.text(x + path_width, y, plus_width, &plus, added_color, p.bg);
    let x = x + path_width + plus_width;
    grid.text(x, y, counts - plus_width, &minus, removed_color, p.bg);
}

fn recolor_text(grid: &mut Grid, rect: Rect, color: u32) {
    let row = &mut grid.rows[usize::from(rect.y - grid.rect.y)];
    let start = usize::from(rect.x.saturating_sub(grid.rect.x));
    let end = (start + usize::from(rect.cols)).min(row.cells.len());
    for cell in &mut row.cells[start..end] {
        cell.fg = rgb(color);
    }
}

impl AgentPainter<'_> {
    fn draw_agent(&mut self, editor: Rect, editor_layout: EditorLayout) -> io::Result<()> {
        let (side, p) = (self.side, self.palette);
        if side.cols < 12 || side.rows < 6 {
            if self.ui.agent_picker_open() {
                self.ui.dismiss_picker();
            }
            self.frame
                .text(side.x, side.y, side.cols, "Alt+a: close", p.foreground);
            return Ok(());
        }
        if self.ui.agent.active().context.preview.is_some() {
            self.draw_preview();
        } else {
            if side.x > 0 {
                for row in &mut self.frame.grid.rows[1..] {
                    row.cells[0].c = '│';
                    row.cells[0].fg = rgb(p.user_bg);
                    row.used = 1;
                }
            }
            self.frame.hits.push((side, AgentAction::Output));
            let session = self.ui.agent.active();
            let attachments = (session.context.basket.len() as u16)
                .min(3)
                .min(editor.y.saturating_sub(side.y + 6));
            let files = session.model.changed_files.len();
            let listed = if session.changes_expanded {
                let space = editor.y.saturating_sub(side.y + 9 + attachments);
                (files as u16).min(4).min(space)
            } else {
                0
            };
            let summary = listed + u16::from(files != 0);
            let chat_end = editor.y.saturating_sub(1 + attachments + summary);
            self.draw_transcript(editor, side.y + 1, chat_end)?;
            self.draw_attachments(editor, chat_end, attachments);
            if files != 0 {
                self.draw_changes(editor, chat_end + attachments, listed);
            }
            let border = if self.ui.file_over_agent {
                ACCENT
            } else {
                p.user_bg
            };
            let row = &mut self.frame.grid.rows[usize::from(editor.y - side.y - 1)];
            let end = 1 + usize::from(editor.cols);
            row.cells[1..end].fill(crate::core::Cell {
                c: '─',
                fg: rgb(border),
                bg: rgb(p.bg),
                flags: Flags::default(),
            });
            row.used = end;
            self.draw_editor(editor, editor_layout);
            self.draw_session_picker();
        }
        let hovered = self
            .pointer
            .and_then(|(x, y)| hit_at(&self.frame.hits, x, y));
        let focused = (self.ui.focus == Focus::Controls).then_some(self.ui.agent.keyboard);
        for &(rect, action) in &self.frame.hits {
            if hovered != Some(action) && focused != Some(action) {
                continue;
            }
            let grid = &mut self.frame.grid;
            match action {
                AgentAction::Editor | AgentAction::Output | AgentAction::Copy(_) => (),
                AgentAction::Session(index) if index == self.ui.agent.current => (),
                AgentAction::Session(_) | AgentAction::SessionPicker if focused == Some(action) => {
                    grid.recolor(rect, p.selection_bg)
                }
                AgentAction::NewSession | AgentAction::Rewind(_) => {
                    recolor_text(grid, rect, p.foreground)
                }
                AgentAction::CloseSession(_) => recolor_text(grid, rect, FAILED),
                _ => grid.recolor(rect, p.user_bg),
            }
            if focused == Some(action)
                && matches!(
                    action,
                    AgentAction::Tool(_) | AgentAction::ToolGroup(_) | AgentAction::EditDiff(_)
                )
            {
                grid.text(rect.x, rect.y, 1, "▎", ACCENT, p.user_bg);
            }
        }
        Ok(())
    }

    fn draw_changes(&mut self, editor: Rect, top: u16, rows: u16) {
        let p = self.palette;
        let session = self.ui.agent.active();
        let files = &session.model.changed_files;
        let omitted = match session.model.changes_omitted {
            0 => String::new(),
            count => format!(" · {count} earlier edits omitted"),
        };
        let writes = session.model.changes.len();
        let summary = format!(
            "{} file{} · {writes} write{}{omitted}",
            files.len(),
            if files.len() == 1 { "" } else { "s" },
            if writes == 1 { "" } else { "s" }
        );
        let place = (editor.x + 3, top, editor.cols - 3);
        if session.changes_expanded {
            let (added, removed) = files
                .iter()
                .fold((0, 0), |(a, r), file| (a + file.1, r + file.2));
            draw_edit_row(
                &mut self.frame.grid,
                place,
                &format!("{summary} · total"),
                (added, removed),
                p,
            );
        } else {
            self.frame
                .text(place.0, top, place.2, &summary, p.foreground);
        }
        let marker = crate::panel::expand_icon(session.changes_expanded);
        self.frame
            .text(editor.x, top, 3, &format!(" {marker} "), p.muted);
        self.frame
            .hit(editor.x, top, editor.cols, AgentAction::ToggleChanges);
        let first = match self.ui.agent.keyboard {
            AgentAction::ChangedFile(index) => files
                .iter()
                .position(|file| file.0 == index)
                .unwrap_or(0)
                .saturating_sub(usize::from(rows.saturating_sub(1))),
            _ => files.len().saturating_sub(usize::from(rows)),
        };
        for (y, &(index, added, removed)) in
            (top + 1..).zip(files.iter().skip(first).take(usize::from(rows)))
        {
            let path = session.model.changes[index].path.to_string_lossy();
            let place = (editor.x, y, editor.cols);
            draw_edit_row(&mut self.frame.grid, place, &path, (added, removed), p);
            self.frame
                .hit(editor.x, y, editor.cols, AgentAction::ChangedFile(index));
        }
    }

    fn draw_transcript(&mut self, editor: Rect, top: u16, bottom: u16) -> io::Result<()> {
        let p = self.palette;
        let rows = usize::from(bottom.saturating_sub(top));
        self.ui.agent.prepare_layout(usize::from(editor.cols))?;
        let focused = self.ui.focus == Focus::Editor;
        let session = self.ui.agent.active_mut();
        let total = session.lines.len();
        session.model.scroll = session.model.scroll.min(total.saturating_sub(rows));
        let caret = session.rewind_index().and_then(|message| {
            let layout = session.edit_layout();
            Some((
                session.line_of(message)? + layout.caret_row,
                layout.caret_column,
            ))
        });
        if let Some((line, _)) = caret
            && rows > 0
        {
            let first = total.saturating_sub(rows + session.model.scroll);
            if line < first {
                session.model.scroll = total.saturating_sub(line + rows);
            } else if line >= first + rows {
                session.reveal(line);
            }
        }
        let first = total.saturating_sub(rows + session.model.scroll);
        let session = self.ui.agent.active();
        self.frame.chat = rect(editor.x, top, editor.cols, rows as u16);
        let mut ticking = false;
        let gap = u16::from(total < rows);
        for (index, line) in session.lines.iter().enumerate().skip(first).take(rows) {
            let y = top + gap + (index - first) as u16;
            let indent = line.indent(&session.model.messages);
            match *line {
                AgentLine::Blank => (),
                AgentLine::ToolGroup(ref group) => {
                    let latest = &session.model.messages[group.end - 1];
                    let expanded = session.group_expanded(group);
                    let (green, red) = crate::panel::diff_colors(p.foreground);
                    let status = latest.tool.as_ref().map(|t| t.status);
                    let (color, ink) = match status {
                        Some(ToolStatus::Success) => (green, p.muted),
                        Some(ToolStatus::Failed) => (red, red),
                        Some(ToolStatus::Running) => (WARNING, WARNING),
                        _ => (p.muted, p.muted),
                    };
                    self.frame
                        .text(editor.x + 1, y, 1, if expanded { "▾" } else { "▸" }, color);
                    let x = editor.x + 3;
                    let width = editor.cols.saturating_sub(3);
                    let name = tool_label(latest);
                    let available = usize::from(width).saturating_sub(text_width(name).min(8) + 2);
                    let suffix =
                        group_suffix(latest.tool.as_ref(), group.len(), available, expanded);
                    let cols = width - suffix.len() as u16 - 2 * u16::from(!suffix.is_empty());
                    let label_color = if status == Some(ToolStatus::Success) && !expanded {
                        p.muted
                    } else {
                        p.foreground
                    };
                    self.frame.text(
                        x,
                        y,
                        cols,
                        &crate::width::fit_middle(name, cols),
                        label_color,
                    );
                    if !suffix.is_empty() {
                        self.frame
                            .text(x + cols + 2, y, suffix.len() as u16, &suffix, ink);
                    }
                    if latest
                        .tool
                        .as_ref()
                        .is_some_and(|t| t.status == ToolStatus::Running && !suffix.is_empty())
                    {
                        ticking = true;
                    }
                    self.frame.hit(
                        editor.x,
                        y,
                        editor.cols,
                        AgentAction::ToolGroup(group.start),
                    );
                }
                AgentLine::Edit(change) => {
                    let record = &session.model.changes[change];
                    let width = editor.cols.saturating_sub(3);
                    self.frame.text(
                        editor.x + 3,
                        y,
                        width,
                        &crate::width::fit_middle(&record.path.to_string_lossy(), width),
                        p.muted,
                    );
                    self.frame
                        .hit(editor.x, y, editor.cols, AgentAction::EditDiff(change));
                }
                AgentLine::Role(message) => {
                    let record = &session.model.messages[message];
                    let (green, red) = crate::panel::diff_colors(p.foreground);
                    let (dot, color) = match record.tool.as_ref().map(|t| t.status) {
                        Some(ToolStatus::Success) => ("●", green),
                        Some(ToolStatus::Failed) => ("●", red),
                        Some(ToolStatus::Running) => ("○", WARNING),
                        Some(ToolStatus::Interrupted | ToolStatus::TimedOut) | None => {
                            ("●", p.muted)
                        }
                    };
                    let expanded = record
                        .id
                        .as_ref()
                        .is_some_and(|id| session.expanded_tools.contains(id));
                    self.frame
                        .text(editor.x + 1, y, 1, if expanded { "▾" } else { dot }, color);
                    let x = editor.x + 3;
                    let width = editor.cols.saturating_sub(3);
                    let name = tool_label(record);
                    if let Some(i) = session.model.edits(record).next() {
                        let edit = &session.model.changes[i];
                        self.frame.text(x, y, width, name, p.foreground);
                        let mut at = text_width(name) as u16;
                        for (s, ink) in [
                            (format!(" +{}", edit.added), green),
                            (format!(" -{}", edit.removed), red),
                        ] {
                            if at < width {
                                self.frame.text(x + at, y, width - at, &s, ink);
                            }
                            at += s.len() as u16;
                        }
                        self.frame
                            .hit(editor.x, y, editor.cols, AgentAction::EditDiff(i));
                        if self.ui.diff.as_ref().is_some_and(|d| {
                            d.is_edit(session.id, edit.turn, &edit.tool_id, &edit.path)
                        }) {
                            self.frame
                                .grid
                                .recolor(rect(editor.x, y, editor.cols, 1), p.user_bg);
                            self.frame.grid.text(editor.x, y, 1, "▎", green, p.user_bg);
                        }
                    } else {
                        let mut suffix = String::new();
                        let mut ink = p.muted;
                        let mut label_color = p.foreground;
                        if let Some(tool) = &record.tool {
                            let available =
                                usize::from(width).saturating_sub(text_width(name).min(8) + 2);
                            suffix = tool_suffix(tool, available, expanded);
                            match tool.status {
                                ToolStatus::Running => {
                                    ink = WARNING;
                                    ticking |= !suffix.is_empty();
                                }
                                ToolStatus::Failed => ink = red,
                                ToolStatus::Success if !expanded => label_color = p.muted,
                                _ => (),
                            }
                        }
                        let cols = width - suffix.len() as u16 - 2 * u16::from(!suffix.is_empty());
                        self.frame.text(
                            x,
                            y,
                            cols,
                            &crate::width::fit_middle(name, cols),
                            label_color,
                        );
                        if !suffix.is_empty() {
                            self.frame
                                .text(x + cols + 2, y, suffix.len() as u16, &suffix, ink);
                        }
                        self.frame
                            .hit(editor.x, y, editor.cols, AgentAction::Tool(message));
                    }
                }
                AgentLine::Text { message, ref range } => {
                    let record = &session.model.messages[message];
                    let user = record.role == "You";
                    let rewinding = user && session.rewind_turn() == Some(record.turn);
                    let background = match (rewinding, user) {
                        (true, _) => p.selection_bg,
                        (_, true) => p.user_bg,
                        _ => p.bg,
                    };
                    let color = if rewinding {
                        crate::panel::ACCENT
                    } else if record.role == "Error" {
                        p.error
                    } else if record.role == "Retry" {
                        WARNING
                    } else if record.id.is_some() {
                        p.muted
                    } else {
                        p.foreground
                    };
                    let text = session.message_text(message);
                    let mut x = editor.x + message_indent(record);
                    let grid = &mut self.frame.grid;
                    grid.text(
                        editor.x + 1,
                        y,
                        editor.cols - 1,
                        "",
                        p.foreground,
                        background,
                    );
                    if user {
                        let (green, _) = crate::panel::diff_colors(p.foreground);
                        grid.text(editor.x + 1, y, 1, "▎", green, background);
                    }
                    if let Some(document) = session.markdown(message) {
                        for (span, style) in document.spans(range.clone()) {
                            let columns = text_width(&text[span.clone()]) as u16;
                            let bg = if style & markdown::CODE != 0 {
                                p.user_bg
                            } else {
                                background
                            };
                            grid.flags.set(Flags::BOLD, style & markdown::BOLD != 0);
                            grid.flags.set(Flags::ITALIC, style & markdown::ITALIC != 0);
                            grid.text(
                                x,
                                y,
                                columns,
                                &text[span],
                                markdown::color(style, color),
                                bg,
                            );
                            x += columns;
                        }
                        grid.flags.remove(Flags::BOLD | Flags::ITALIC);
                    } else {
                        let columns = editor.x + editor.cols - x;
                        grid.text(x, y, columns, &text[range.clone()], color, background);
                    }
                    self.frame
                        .hit(editor.x, y, editor.cols, AgentAction::Copy(message));
                    if rewinding {
                        if let Some((line, column)) = caret
                            && line == index
                            && focused
                        {
                            self.frame.cursor = Some((x + column as u16, y));
                        }
                        if let Some(selected) = session.prompt().selection() {
                            let from = selected.start.clamp(range.start, range.end);
                            let to = selected.end.clamp(range.start, range.end);
                            self.frame.grid.recolor(
                                rect(
                                    x + text_width(&text[range.start..from]) as u16,
                                    y,
                                    text_width(&text[from..to]) as u16,
                                    1,
                                ),
                                p.user_bg,
                            );
                        }
                        continue;
                    }
                    // A user message's last row ends with its rewind button.
                    let width = text_width(REWIND_LABEL) as u16;
                    let last = index + 1 == first + rows
                        || !matches!(session.lines.get(index + 1),
                            Some(AgentLine::Text { message: next, .. }) if *next == message);
                    if user && !session.model.busy && editor.cols >= width + 5 && last {
                        let x = editor.x + editor.cols - width;
                        let grid = &mut self.frame.grid;
                        grid.text(x, y, width, REWIND_LABEL, p.muted, background);
                        self.frame.hit(x, y, width, AgentAction::Rewind(message));
                    }
                }
            }
            if let Some(indent) = indent
                && let Some((column, selected)) = session.selection_span(index)
            {
                let x = editor.x + indent + column as u16;
                let width = text_width(selected) as u16;
                let grid = &mut self.frame.grid;
                grid.text(x, y, width, selected, p.foreground, p.selection_bg);
            }
        }
        if ticking {
            self.ui.agent.clock_tick = Some(Instant::now() + Duration::from_secs(1));
        }
        Ok(())
    }

    fn draw_attachments(&mut self, editor: Rect, top: u16, rows: u16) {
        let p = self.palette;
        let basket = &self.ui.agent.active().context.basket;
        let first = match self.ui.agent.keyboard {
            AgentAction::Inspect(index) | AgentAction::Remove(index) => {
                index.saturating_sub(usize::from(rows.saturating_sub(1)))
            }
            _ => basket.len().saturating_sub(usize::from(rows)),
        };
        let remove = editor.x + editor.cols - 3;
        for (y, (index, item)) in (top..)
            .zip(basket.iter().enumerate().skip(first))
            .take(usize::from(rows))
        {
            let label = format!(" +{} ", item.label);
            self.frame
                .text(editor.x, y, editor.cols - 3, &label, p.foreground);
            self.frame.text(remove, y, 3, " × ", p.muted);
            let width = (editor.cols - 3).min(text_width(&item.label) as u16 + 3);
            self.frame
                .hit(editor.x, y, width, AgentAction::Inspect(index));
            self.frame.hit(remove, y, 3, AgentAction::Remove(index));
        }
    }

    fn draw_editor(&mut self, editor: Rect, layout: EditorLayout) {
        let p = self.palette;
        let session = self.ui.agent.active();
        let model = &session.composer;
        let focused = self.ui.focus == Focus::Editor && session.rewind.is_none();
        let mut composed;
        let (model, layout) = if focused && !self.preedit.is_empty() {
            composed = model.composed(self.preedit);
            let columns = session.editor_columns(usize::from(editor.cols));
            let layout = composed.layout(columns, usize::from(editor.rows), None);
            (&composed, layout)
        } else {
            (model, layout)
        };
        let EditorLayout {
            first,
            caret_row,
            caret_column,
        } = layout;
        let (input, lines) = (&model.input, &model.lines);
        let rows = usize::from(editor.rows);
        let prompt_cols = INPUT_PROMPT.len() as u16;
        let start = editor.x + prompt_cols;
        let ink = if focused || self.ui.file_over_agent {
            crate::panel::diff_colors(p.foreground).0
        } else {
            p.muted
        };
        self.frame
            .text(editor.x, editor.y, prompt_cols, INPUT_PROMPT, ink);
        if focused && (first..first + rows).contains(&caret_row) {
            self.frame.cursor = Some((
                start + caret_column as u16,
                editor.y + (caret_row - first) as u16,
            ));
        }
        let selection = model.selection().filter(|_| self.preedit.is_empty());
        for (y, row) in (editor.y..).zip(first..first + rows) {
            let range = lines.get(row);
            let text = range.map_or("", |range| &input[range.clone()]);
            self.frame
                .text(start, y, editor.cols - prompt_cols, text, p.foreground);
            if let (Some(range), Some(selected)) = (range, &selection) {
                let from = selected.start.clamp(range.start, range.end);
                let to = selected.end.clamp(range.start, range.end);
                // A selected line break shows as one more selected cell.
                let newline = selected.start <= range.end && selected.end > range.end;
                if from < to || newline {
                    let x = start + text_width(&input[range.start..from]) as u16;
                    let cols = text_width(&input[from..to]) + usize::from(newline);
                    let highlight = rect(x, y, cols as u16, 1);
                    self.frame.grid.recolor(highlight, p.selection_bg);
                }
            }
        }
        self.frame.hits.push((editor, AgentAction::Editor));
        let stop = editor.x + editor.cols - 3;
        if session.model.busy {
            self.frame.text(stop, editor.y, 3, " ■ ", p.error);
            self.frame.hit(stop, editor.y, 3, AgentAction::Stop);
        }
        if session.context.menu {
            let items = [
                ("Selection", AgentAction::Selection),
                ("Visible screen", AgentAction::Screen),
            ];
            for (y, (label, action)) in (editor.y.saturating_sub(3)..).zip(items) {
                let width = editor.cols.min(text_width(label) as u16 + 2);
                self.frame.text(
                    editor.x,
                    y,
                    editor.cols,
                    &format!(" {label} "),
                    p.foreground,
                );
                self.frame.hit(editor.x, y, width, action);
            }
        }
    }

    fn draw_preview(&mut self) {
        let p = self.palette;
        let area = self.frame.grid.rect;
        let body = crate::panel::popup_body(area);
        let preview = self.ui.agent.active_mut().context.preview.as_mut().unwrap();
        preview.prepare(usize::from(body.cols.max(1)));
        let rows = usize::from(body.rows);
        preview.scroll = preview.scroll.min(preview.lines.len().saturating_sub(rows));
        let ContextPreview {
            item,
            scroll,
            lines,
            ..
        } = preview;
        self.frame.grid = Grid::popup(area, p.foreground, p.bg, &item.label);
        let bg = mix_color(p.foreground, p.bg, MIX_POPUP);
        let (added, removed) = crate::panel::diff_colors(p.foreground);
        let text = &item.snapshot.text;
        for (y, range) in (body.y..).zip(lines.iter().skip(*scroll).take(rows)) {
            // Wrapped rows keep the color of the diff line they continue.
            let line = text[..range.start].rfind('\n').map_or(0, |at| at + 1);
            let color = match text.as_bytes()[line..].first() {
                _ if item.kind != "diff" => p.foreground,
                Some(b'+') => added,
                Some(b'-') => removed,
                Some(b'@') => mix_color(0x83b9d6, p.foreground, 128),
                _ => p.foreground,
            };
            self.frame
                .grid
                .text(body.x, y, body.cols, &text[range.clone()], color, bg);
        }
        let footer = area.y + area.rows.saturating_sub(2);
        let muted = mix_color(p.foreground, bg, MIX_MUTED);
        self.frame
            .grid
            .text(body.x, footer, body.cols, " ⧉   Esc close", muted, bg);
        let close = crate::panel::popup_close(area);
        self.frame
            .hit(close.x, close.y, close.cols, AgentAction::ClosePreview);
        self.frame.hit(body.x, footer, 3, AgentAction::CopyPreview);
        self.frame.preview = Some(body);
    }

    fn draw_session_picker(&mut self) {
        let (side, p) = (self.side, self.palette);
        let (x, y) = (side.x + 1, side.y);
        let width = side.cols - 4;
        let open = self.ui.agent_picker_open();
        let agent = &self.ui.agent;
        let popup = mix_color(p.foreground, p.bg, MIX_POPUP);
        let grid = &mut self.frame.grid;
        if open {
            // The list floats above the transcript and composer, including their controls.
            self.frame.hits.clear();
        }
        grid.text(side.x, y, 1, "│", p.user_bg, p.bg);
        let gap = u16::from(width >= 9);
        let arrow = x + width - 1 - gap;
        let bg = if open { p.user_bg } else { popup };
        let (accent, _) = crate::panel::diff_colors(p.foreground);
        let (_, _, active_color) = agent.active().picker_status(accent);
        grid.text(x, y, width, "", p.foreground, bg);
        grid.text(x + gap, y, 1, "•", active_color, bg);
        grid.text(
            x + gap + 2,
            y,
            width - 3 - 2 * gap,
            agent.active().title(),
            p.foreground,
            bg,
        );
        grid.text(arrow, y, 1, if open { "▴" } else { "▾" }, p.muted, bg);
        grid.text(x + width, y, 3, " + ", p.muted, popup);
        self.frame.hit(x, y, width, AgentAction::SessionPicker);
        self.frame.hit(x + width, y, 3, AgentAction::NewSession);

        if open && let AgentAction::Session(selected) = agent.keyboard {
            let count = agent.sessions.len();
            let rows = usize::from(side.rows - 1).min(SESSION_ROWS).min(count);
            let first = selected.saturating_sub(rows / 2).min(count - rows);
            let close = side.x + side.cols - 4;
            let title = x + 3;
            // Leave eight title columns before reserving a gap and the longest status.
            let show_status = close - title >= 16;
            let title_cols = close - title - if show_status { 8 } else { 0 };
            for (row, index) in (y + 1..).zip(first..first + rows) {
                let session = &agent.sessions[index];
                let grid = &mut self.frame.grid;
                let (marker, status, color) = session.picker_status(p.muted);
                let (marker, dot, ink, bg) = if index == agent.current {
                    let bg = mix_color(accent, popup, MIX_SOFT);
                    grid.text(side.x, row, 1, "▎", accent, bg);
                    ("●", active_color, accent, bg)
                } else {
                    (marker, color, p.foreground, popup)
                };
                grid.text(x, row, side.cols - 1, "", p.foreground, bg);
                grid.text(x + 1, row, 1, marker, dot, bg);
                grid.text(title, row, title_cols, session.title(), ink, bg);
                if show_status {
                    let cols = status.len() as u16;
                    grid.text(close - cols, row, cols, status, color, bg);
                }
                grid.text(close, row, 3, " × ", p.muted, bg);
                if index == first && first > 0 {
                    grid.text(close + 3, row, 1, "↑", p.muted, bg);
                } else if index + 1 == first + rows && index + 1 < count {
                    grid.text(close + 3, row, 1, "↓", p.muted, bg);
                }
                self.frame
                    .hit(x, row, side.cols - 1, AgentAction::Session(index));
                self.frame
                    .hit(close, row, 3, AgentAction::CloseSession(index));
            }
        }
    }
}

pub(crate) struct ContextPreview {
    pub item: ContextItem,
    pub scroll: usize,
    columns: usize,
    pub lines: Vec<Range<usize>>,
}

impl ContextPreview {
    fn prepare(&mut self, columns: usize) {
        if self.columns != columns {
            self.lines.clear();
            wrap(&self.item.snapshot.text, columns, |line| {
                self.lines.push(line)
            });
            self.columns = columns;
        }
    }
}

#[derive(Default)]
pub(crate) struct ChatContext {
    pub basket: Vec<ContextItem>,
    pub menu: bool,
    pub preview: Option<ContextPreview>,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum AgentAction {
    #[default]
    Editor,
    Output,
    Stop,
    Tool(usize),
    ToolGroup(usize),
    Copy(usize),
    ContextMenu,
    Selection,
    Screen,
    Inspect(usize),
    Remove(usize),
    ClosePreview,
    CopyPreview,
    NewSession,
    SessionPicker,
    Session(usize),
    CloseSession(usize),
    Rewind(usize),
    ChangedFile(usize),
    EditDiff(usize),
    ToggleChanges,
}

pub(crate) enum AgentLine {
    Role(usize),
    ToolGroup(Range<usize>),
    Edit(usize),
    Text { message: usize, range: Range<usize> },
    Blank,
}

// Both keyboard navigation and line wrapping follow this same visible transcript.
enum TranscriptItem {
    Group(Range<usize>),
    Message(usize),
}

// Never truncate a status or an exit code to fit a narrow panel.
fn tool_suffix(tool: &AgentTool, available: usize, expanded: bool) -> String {
    let mut label = match (tool.status, tool.exit_code) {
        (ToolStatus::Success, Some(0)) if !expanded => String::new(),
        (ToolStatus::Failed, None | Some(0)) => "failed".into(),
        (ToolStatus::Success | ToolStatus::Failed, Some(code)) => format!("exit {code}"),
        (ToolStatus::Interrupted, _) => "stopped tracking".into(),
        (ToolStatus::TimedOut, _) => "wait timed out".into(),
        _ => String::new(),
    };
    if label.len() > available {
        return String::new();
    }
    if let Some(ms) = tool.elapsed()
        && (expanded || tool.status == ToolStatus::Running || ms >= 1000)
    {
        let seconds = ms / 1000;
        let duration = if tool.status == ToolStatus::Running {
            format!("{:02}:{:02}", seconds / 60, seconds % 60)
        } else if seconds >= 60 {
            format!("{}m{:02}s", seconds / 60, seconds % 60)
        } else {
            format!("{:.1}s", ms as f64 / 1000.)
        };
        let wait = if tool.name == "terminal_read" && tool.status != ToolStatus::TimedOut {
            "wait "
        } else {
            ""
        };
        let gap = if label.is_empty() { "" } else { " " };
        if label.len() + gap.len() + wait.len() + duration.len() <= available {
            label.push_str(gap);
            label.push_str(wait);
            label.push_str(&duration);
        }
    }
    label
}

fn group_suffix(
    tool: Option<&AgentTool>,
    count: usize,
    available: usize,
    expanded: bool,
) -> String {
    let mut suffix = format!("{count} actions");
    if let Some(tool) = tool {
        let detail = tool_suffix(tool, available.saturating_sub(suffix.len() + 1), expanded);
        if !detail.is_empty() && suffix.len() + 1 + detail.len() <= available {
            suffix.push(' ');
            suffix.push_str(&detail);
        }
    }
    if suffix.len() <= available {
        suffix
    } else {
        String::new()
    }
}

fn foldable_action(message: &AgentMessage) -> bool {
    message.id.is_some()
        && message.tool.as_ref().is_some_and(|tool| {
            matches!(tool.status, ToolStatus::Success | ToolStatus::Running)
                && matches!(
                    tool.name.as_str(),
                    "shell"
                        | "run"
                        | "read"
                        | "read_file"
                        | "search_files"
                        | "terminal_read"
                        | "inspect"
                )
        })
}

fn tool_label(message: &AgentMessage) -> &str {
    let Some(tool) = &message.tool else {
        return &message.role;
    };
    &tool.label
}

fn message_indent(message: &AgentMessage) -> u16 {
    if message.role == "You" || message.id.is_some() {
        MARKED_INDENT
    } else {
        1
    }
}

impl AgentLine {
    pub(crate) fn indent(&self, messages: &[AgentMessage]) -> Option<u16> {
        match self {
            Self::Role(_) => Some(MARKED_INDENT),
            Self::Text { message, .. } => Some(message_indent(&messages[*message])),
            Self::Blank | Self::Edit(_) | Self::ToolGroup(_) => None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct TranscriptPoint {
    message: usize,
    part: u8,
    offset: usize,
}

struct ChatSelection {
    anchor: TranscriptPoint,
    head: TranscriptPoint,
    dragging: bool,
    /// Latest drag cell in the Agent panel grid, for extending while scrolling.
    pointer: Option<(f32, u16)>,
    next_scroll: Option<Instant>,
}

struct RenderedMarkdown {
    turn: u64,
    source: String,
    document: Markdown,
}

impl RenderedMarkdown {
    fn matches(&self, message: &AgentMessage) -> bool {
        message.role == "Agent"
            && message.id.is_none()
            && message.turn == self.turn
            && message.text.starts_with(&self.source)
    }
}

/// Replies of one conversation sent to the Markdown worker and back.
struct Render {
    session: u64,
    request: u64,
    replies: Vec<(usize, RenderedMarkdown)>,
}

fn markdown_worker() -> io::Result<Worker<Render, Render>> {
    let notification = Arc::new(crate::sys::new()?);
    Worker::new(
        "nextty-markdown",
        notification,
        |mut render: Render, publish| {
            for (_, reply) in &mut render.replies {
                reply.document = Markdown::render(&reply.source);
            }
            publish(render);
        },
    )
}

#[derive(PartialEq, Eq)]
enum RemoteState {
    Unopened,
    Loading,
    Ready,
}

pub(crate) struct AgentPanel {
    pub open: bool,
    #[cfg(feature = "ui-preview")]
    pub offline_preview: bool,
    pub clock_tick: Option<Instant>,
    #[cfg(feature = "gui")]
    pub width: Option<f32>,
    pub sessions: Vec<AgentSession>,
    pub current: usize,
    pub keyboard: AgentAction,
    // Where the last frame drew the controls, transcript rows and editor.
    hits: Vec<(Rect, AgentAction)>,
    pub chat: Rect,
    pub editor: Rect,
    /// A press in the editor drags its selection until released.
    pub selecting_editor: bool,
    /// A tool header pressed without dragging toggles on release.
    tool_click: Option<usize>,
    next_id: u64,
    remote: RemoteState,
    view_dirty: bool,
    markdown_worker: Option<Worker<Render, Render>>,
    next_render: u64,
    // The conversation and request id of the Markdown job in flight.
    rendering: Option<(u64, u64)>,
    // The previous frame's grid, handed back by the frontend for reuse.
    pub spare_grid: Option<Grid>,
}

impl Default for AgentPanel {
    fn default() -> Self {
        Self {
            open: false,
            #[cfg(feature = "ui-preview")]
            offline_preview: false,
            clock_tick: None,
            #[cfg(feature = "gui")]
            width: None,
            sessions: vec![AgentSession::default()],
            current: 0,
            keyboard: AgentAction::Editor,
            hits: Vec::new(),
            chat: Rect::default(),
            editor: Rect::default(),
            selecting_editor: false,
            tool_click: None,
            next_id: 1,
            remote: RemoteState::Unopened,
            view_dirty: true,
            markdown_worker: None,
            next_render: 0,
            rendering: None,
            spare_grid: None,
        }
    }
}

impl AgentPanel {
    fn apply_model(&mut self, patch: AgentModelPatch) -> io::Result<bool> {
        let Some(session) = self.sessions.iter_mut().find(|s| s.id == patch.session) else {
            return Ok(false);
        };
        let stamp = session.selection_stamp();
        let patch_from = patch.start as usize;
        let old_run = session.foldable_run_start(patch_from);
        let change = session.model.restore_patch(&patch)?;
        session.send_blocked &= session.model.busy;
        if session.rewind.is_some() && session.rewind_index().is_none() {
            session.finish_rewind();
        }
        session.sync_rendered();
        if change.full || session.columns == 0 {
            session.columns = 0;
            session.layout_from = None;
        } else if let Some(from) = change.from {
            let new_run = session.foldable_run_start(patch_from);
            let from = old_run.into_iter().chain(new_run).fold(from, usize::min);
            session.invalidate_from(from);
        }
        Ok(change.redraw | session.keep_selection(stamp))
    }

    fn restore_view_state(&mut self, drafts: AgentDrafts) {
        let current = self.active().id;
        let loading = self.remote == RemoteState::Loading;
        let order: Vec<u64> = drafts.sessions.iter().map(|draft| draft.id).collect();
        if drafts.complete && self.sessions.iter().map(|s| s.id).ne(order.iter().copied()) {
            // A reordered list invalidates the menu's row indices before the next draw.
            self.hits.clear();
            if matches!(self.keyboard, AgentAction::Session(_)) {
                self.keyboard = AgentAction::SessionPicker;
            }
        }
        for draft in drafts.sessions {
            let index = self
                .sessions
                .iter()
                .position(|session| session.id == draft.id)
                .unwrap_or_else(|| {
                    self.sessions.push(AgentSession {
                        id: draft.id,
                        ..AgentSession::default()
                    });
                    self.sessions.len() - 1
                });
            self.view_dirty |= self.sessions[index].restore_snapshot(draft, loading);
        }
        if drafts.complete {
            // Sessions used before the first snapshot arrived are kept and published.
            let mut dirty = false;
            self.sessions.retain(|session| {
                let listed = order.contains(&session.id);
                let keep = listed
                    || loading
                        && (!session.composer.input.is_empty()
                            || !session.context.basket.is_empty()
                            || !session.model.pending.is_empty());
                dirty |= keep && !listed;
                keep
            });
            self.view_dirty |= dirty;
            self.sessions.sort_by_key(|session| {
                order
                    .iter()
                    .position(|id| *id == session.id)
                    .unwrap_or(usize::MAX)
            });
        }
        self.current = self
            .sessions
            .iter()
            .position(|session| session.id == current)
            .unwrap_or(0);
        self.next_id = self.next_id.max(drafts.next_id);
    }

    pub fn active(&self) -> &AgentSession {
        &self.sessions[self.current]
    }
    pub fn active_mut(&mut self) -> &mut AgentSession {
        &mut self.sessions[self.current]
    }

    pub fn hit(&self, column: u16, row: u16) -> Option<AgentAction> {
        hit_at(&self.hits, column, row)
    }

    /// The transcript text nearest to column `x` of `row`.
    fn transcript_point(&self, x: f32, row: u16) -> Option<TranscriptPoint> {
        let session = self.active();
        let chat = self.chat;
        let rows = usize::from(chat.rows);
        let total = session.lines.len();
        if rows == 0 || total == 0 {
            return None;
        }
        let scroll = session.model.scroll.min(total.saturating_sub(rows));
        let first = total.saturating_sub(rows + scroll);
        let gap = u16::from(total < rows);
        let top = chat.y + gap;
        let target = row.clamp(top, chat.y + chat.rows - 1);
        let slot = usize::from(target - top).min(rows - 1);
        let visible = (first + slot).min(total - 1);
        let messages = &session.model.messages;
        let selectable = |line: usize| session.lines[line].indent(messages).is_some();
        let end = (first + rows).min(total);
        let line = (first..=visible)
            .rev()
            .find(|&line| selectable(line))
            .or_else(|| (visible + 1..end).find(|&line| selectable(line)))?;
        let indent = session.lines[line].indent(messages)?;
        let column =
            (x - f32::from(chat.x + indent)).clamp(0., f32::from(chat.cols.saturating_sub(indent)));
        session.point(line, column)
    }

    pub fn selection_scroll_deadline(&self) -> Option<Instant> {
        if !self.open {
            return None;
        }
        let selection = self.active().selection.as_ref()?;
        selection
            .dragging
            .then_some(selection.next_scroll)
            .flatten()
    }

    /// Advances a transcript selection whose drag pointer is above or below the chat.
    pub fn scroll_selection(&mut self, now: Instant) -> bool {
        if !self.open || self.chat.rows == 0 {
            return false;
        }
        let chat = self.chat;
        let session = self.active_mut();
        let Some(selection) = session.selection.as_mut() else {
            return false;
        };
        if !selection.dragging {
            selection.next_scroll = None;
            return false;
        }
        let Some((x, row)) = selection.pointer else {
            return false;
        };
        let rows = usize::from(chat.rows);
        let total = session.lines.len();
        let max_scroll = total.saturating_sub(rows);
        let (delta, edge) = if row < chat.y {
            (1, chat.y)
        } else if row >= chat.y + chat.rows {
            (-1, chat.y + chat.rows - 1)
        } else {
            selection.next_scroll = None;
            return false;
        };
        let current = session.model.scroll.min(max_scroll);
        let next = if delta > 0 {
            (current + 1).min(max_scroll)
        } else {
            current.saturating_sub(1)
        };
        if next == current {
            selection.next_scroll = None;
            return false;
        }
        if let Some(due) = selection.next_scroll
            && now < due
        {
            return false;
        }
        session.model.scroll = next;
        let point = self.transcript_point(x, edge);
        let session = self.active_mut();
        if let Some(point) = point {
            session.extend_selection(point);
        }
        if let Some(selection) = &mut session.selection {
            selection.next_scroll = Some(now + SELECT_SCROLL_INTERVAL);
        }
        true
    }

    fn drag_transcript(&mut self, x: f32, row: u16) {
        self.active_mut().drag_selection(x, row);
        if let Some(point) = self.transcript_point(x, row) {
            self.active_mut().extend_selection(point);
        }
    }

    fn prepare_layout(&mut self, columns: usize) -> io::Result<()> {
        // Commit with wrapping during draw so input keeps the displayed frame's geometry.
        self.apply_markdown();
        self.request_markdown()?;
        self.active_mut().layout(columns);
        Ok(())
    }

    fn request_markdown(&mut self) -> io::Result<()> {
        if !self.open || self.rendering_active() {
            return Ok(());
        }
        let session = self.active();
        let replies: Vec<_> = session
            .model
            .messages
            .iter()
            .zip(&session.rendered)
            .enumerate()
            .filter(|(_, (message, rendered))| {
                message.role == "Agent"
                    && message.id.is_none()
                    && rendered
                        .as_ref()
                        .is_none_or(|rendered| rendered.source.len() != message.text.len())
            })
            .map(|(index, (message, _))| {
                let reply = RenderedMarkdown {
                    turn: message.turn,
                    source: message.text.clone(),
                    document: Markdown::default(),
                };
                (index, reply)
            })
            .collect();
        if replies.is_empty() {
            return Ok(());
        }
        if self.markdown_worker.is_none() {
            self.markdown_worker = Some(markdown_worker()?);
        }
        self.next_render += 1;
        let (session, request) = (self.active().id, self.next_render);
        self.rendering = Some((session, request));
        let render = Render {
            session,
            request,
            replies,
        };
        self.markdown_worker.as_ref().unwrap().submit(render);
        Ok(())
    }

    fn rendering_active(&self) -> bool {
        self.rendering
            .is_some_and(|(session, _)| session == self.active().id)
    }

    pub fn layout_fd(&self) -> RawFd {
        self.markdown_worker.as_ref().map_or(-1, Worker::fd)
    }

    pub fn poll_layout(&mut self) -> io::Result<bool> {
        let Some(worker) = &self.markdown_worker else {
            return Ok(false);
        };
        Ok(crate::sys::consume_notification(worker.fd())? && self.open && worker.ready())
    }

    fn apply_markdown(&mut self) {
        let Some(render) = self.markdown_worker.as_mut().and_then(Worker::take) else {
            return;
        };
        if self.rendering != Some((render.session, render.request)) {
            return;
        }
        self.rendering = None;
        let Some(session) = self.sessions.iter_mut().find(|s| s.id == render.session) else {
            return;
        };
        // New deltas can arrive between parsing and drawing the next frame.
        let messages = &session.model.messages;
        if !render
            .replies
            .iter()
            .all(|(index, reply)| messages.get(*index).is_some_and(|m| reply.matches(m)))
        {
            return;
        }
        let stamp = session.selection_stamp();
        // A last reply whose text only grew needs just its last line wrapped again.
        session.append_from = None;
        if let [(index, reply)] = render.replies.as_slice()
            && *index + 1 == messages.len()
            && session.columns != 0
            && session.rendered[*index]
                .as_ref()
                .is_some_and(|old| reply.document.text.starts_with(&old.document.text))
        {
            session.append_from = session
                .lines
                .iter()
                .enumerate()
                .rev()
                .find_map(|(at, line)| match line {
                    AgentLine::Text { message, range } if message == index => {
                        Some((at, range.start))
                    }
                    _ => None,
                });
        }
        for (index, reply) in render.replies {
            session.rendered[index] = Some(reply);
        }
        session.keep_selection(stamp);
        if session.append_from.is_none() {
            session.columns = 0;
        }
    }

    fn leave(&mut self) {
        let session = self.active_mut();
        session.end_selection();
        session.finish_rewind();
        self.keyboard = AgentAction::Editor;
    }

    fn push_session(&mut self) {
        self.sessions.push(AgentSession {
            id: self.next_id,
            ..AgentSession::default()
        });
        self.next_id += 1;
    }

    fn new_session(&mut self) {
        self.leave();
        self.push_session();
        self.view_dirty = true;
        self.current = self.sessions.len() - 1;
    }

    fn switch(&mut self, index: usize) {
        if index < self.sessions.len() {
            self.leave();
            self.current = index;
        }
    }

    pub fn close(&mut self, index: usize) {
        if index >= self.sessions.len() {
            return;
        }
        self.leave();
        self.sessions.remove(index);
        self.view_dirty = true;
        if self.sessions.is_empty() {
            self.push_session();
        }
        self.current = if index < self.current {
            self.current - 1
        } else {
            self.current.min(self.sessions.len() - 1)
        };
    }

    pub fn insert(&mut self, id: u64, rewind: Option<u64>, text: &str) -> Result<(), String> {
        let session = self
            .sessions
            .iter_mut()
            .find(|session| session.id == id)
            .ok_or("Conversation was closed; paste discarded")?;
        if let Some(turn) = rewind {
            let (_, edit) = session
                .rewind
                .as_mut()
                .filter(|(at, _)| *at == turn)
                .ok_or("History edit was closed; paste discarded")?;
            edit.insert(text)?;
            session.columns = 0;
            return Ok(());
        }
        let model = &mut session.composer;
        let replaced = model.selection().unwrap_or(model.cursor..model.cursor);
        session.edited |= model.input[replaced] != *text;
        model.insert(text)?;
        session.editor_scroll = None;
        Ok(())
    }

    pub fn clear_input(&mut self) {
        let session = self.active_mut();
        if let Some((_, edit)) = &mut session.rewind {
            edit.clear_input();
            session.columns = 0;
            return;
        }
        session.edited |= !session.composer.input.is_empty();
        session.composer.clear_input();
        session.prompt_index = None;
    }

    pub fn reveal_diff_source(&mut self, action: AgentAction) {
        let AgentAction::EditDiff(index) = action else {
            return;
        };
        let rows = usize::from(self.chat.rows);
        let session = self.active_mut();
        let Some(line) = session
            .lines
            .iter()
            .position(|line| matches!(line, AgentLine::Edit(i) if *i == index))
        else {
            return;
        };
        let from_bottom = session.lines.len() - 1 - line;
        session.model.scroll = session.model.scroll.clamp(
            from_bottom.saturating_sub(rows.saturating_sub(1)),
            from_bottom,
        );
    }

    pub fn controls(&self) -> Vec<AgentAction> {
        let session = self.active();
        if session.context.preview.is_some() {
            return vec![AgentAction::CopyPreview, AgentAction::ClosePreview];
        }
        if session.context.menu {
            return vec![
                AgentAction::Selection,
                AgentAction::Screen,
                AgentAction::ContextMenu,
            ];
        }
        let mut actions = vec![AgentAction::Editor, AgentAction::Output];
        if session.model.busy {
            actions.push(AgentAction::Stop);
        }
        actions.push(AgentAction::ContextMenu);
        let files = &session.model.changed_files;
        if !files.is_empty() {
            actions.push(AgentAction::ToggleChanges);
            if session.changes_expanded {
                actions.extend(files.iter().map(|file| AgentAction::ChangedFile(file.0)));
            }
        }
        for index in 0..session.context.basket.len() {
            actions.extend([AgentAction::Inspect(index), AgentAction::Remove(index)]);
        }
        let items = session.transcript(0).collect::<Vec<_>>();
        for item in items.into_iter().rev() {
            let index = match item {
                TranscriptItem::Group(group) => {
                    actions.push(AgentAction::ToolGroup(group.start));
                    continue;
                }
                TranscriptItem::Message(index) => index,
            };
            let message = &session.model.messages[index];
            if message.role == "You" && !session.model.busy {
                actions.push(AgentAction::Rewind(index));
            }
            if message.id.is_none() {
                actions.push(AgentAction::Copy(index));
            } else {
                let mut edits = session.model.edits(message).peekable();
                if edits.peek().is_some() {
                    actions.extend(edits.map(AgentAction::EditDiff));
                } else {
                    actions.push(AgentAction::Tool(index));
                }
            }
        }
        actions.extend([AgentAction::NewSession, AgentAction::SessionPicker]);
        actions
    }
}

// Control characters display as one blank cell.
fn cell_width(c: char) -> usize {
    usize::from(scalar_width(if c.is_control() { ' ' } else { c }))
}

/// Byte ranges of `text` wrapped to `columns`; hard line breaks are not part of any range.
fn wrap(text: &str, columns: usize, mut emit: impl FnMut(Range<usize>)) {
    let columns = columns.max(1);
    let mut offset = 0;
    for part in text.split_inclusive('\n') {
        let line = part
            .strip_suffix('\n')
            .map_or(part, |line| line.strip_suffix('\r').unwrap_or(line));
        let end = offset + line.len();
        let mut start = offset;
        if line.is_ascii() {
            while end - start > columns {
                emit(start..start + columns);
                start += columns;
            }
        } else {
            let mut width = 0;
            for (index, c) in line.char_indices() {
                let index = offset + index;
                let next = cell_width(c);
                if width + next > columns && index > start {
                    emit(start..index);
                    start = index;
                    width = 0;
                }
                width += next;
            }
        }
        emit(start..end);
        offset += part.len();
    }
    if text.ends_with('\n') {
        emit(text.len()..text.len());
    }
}

fn column_offset(text: &str, range: Range<usize>, column: f32) -> usize {
    let line = &text[range.clone()];
    let end = column.round().min(line.len() as f32) as usize;
    // A zero-width scalar at the boundary still belongs to this column.
    if line.as_bytes().get(end).is_none_or(u8::is_ascii) && line.as_bytes()[..end].is_ascii() {
        return range.start + end;
    }
    let mut used = 0.;
    for (index, c) in line.char_indices() {
        let width = cell_width(c) as f32;
        if column < used + width * 0.5 {
            return range.start + index;
        }
        used += width;
    }
    range.end
}

struct EditorLayout {
    first: usize,
    caret_row: usize,
    caret_column: usize,
}

impl Prompt {
    fn layout(&mut self, columns: usize, rows: usize, scroll: Option<usize>) -> EditorLayout {
        let columns = columns.max(1);
        let input = &self.input;
        let lines = &mut self.lines;
        let dirty = self.dirty_from.take();
        if self.columns != columns {
            self.columns = columns;
            lines.clear();
            wrap(input, columns, |line| lines.push(line));
        } else if let Some(from) = dirty {
            // A narrow replacement can pull the first character back to the previous row.
            let row = lines
                .partition_point(|line| line.end < from)
                .saturating_sub(1);
            let start = lines[row].start;
            lines.truncate(row);
            wrap(&input[start..], columns, |line| {
                lines.push(start + line.start..start + line.end);
            });
        } else if let [.., previous, _] = lines.as_slice()
            && previous.end == input.len()
        {
            // Drop the extra row for a caret that used to sit just after a full line.
            lines.pop();
        }
        let cursor = self.cursor;
        let mut row = lines.partition_point(|line| line.end < cursor);
        let mut start = lines.get(row).map_or(0, |line| line.start);
        // A caret between CR and LF includes the CR as a blank cell.
        if start > cursor {
            row -= 1;
            start = lines[row].start;
        }
        let mut width = input[start..cursor].chars().map(cell_width).sum::<usize>();
        if width > columns && cursor > lines[row].end {
            row += 1;
            width = 1;
        }
        let caret_row = row + usize::from(width >= columns);
        if caret_row >= lines.len() {
            lines.push(input.len()..input.len());
        }
        let rows = rows.max(1);
        let first = scroll.unwrap_or_else(|| caret_row.saturating_sub(rows - 1));
        EditorLayout {
            first: first.min(lines.len().saturating_sub(rows)),
            caret_row,
            caret_column: width % columns,
        }
    }
}

#[derive(Default)]
pub(crate) struct AgentSession {
    pub id: u64,
    pub model: AgentView,
    pub composer: Prompt,
    pub context: ChatContext,
    expanded_tools: HashSet<String>,
    expanded_groups: HashSet<String>,
    changes_expanded: bool,
    pub lines: Vec<AgentLine>,
    pub columns: usize,
    append_from: Option<(usize, usize)>,
    layout_from: Option<usize>,
    rendered: Vec<Option<RenderedMarkdown>>,
    pub editor_scroll: Option<usize>,
    rewind: Option<(u64, Prompt)>,
    edited: bool,
    send_blocked: bool,
    escape_pending: bool,
    prompt_index: Option<usize>,
    prompt_draft: String,
    selection: Option<ChatSelection>,
}

impl AgentSession {
    pub fn rewind_turn(&self) -> Option<u64> {
        self.rewind.as_ref().map(|(turn, _)| *turn)
    }

    pub fn prompt(&self) -> &Prompt {
        self.rewind
            .as_ref()
            .map_or(&self.composer, |(_, edit)| edit)
    }

    fn prompt_mut(&mut self) -> &mut Prompt {
        self.rewind
            .as_mut()
            .map_or(&mut self.composer, |(_, edit)| edit)
    }

    fn finish_rewind(&mut self) {
        if self.rewind.take().is_some() {
            self.columns = 0;
        }
    }

    fn draft(&self) -> AgentDraft {
        AgentDraft {
            id: self.id,
            input: self.composer.input.clone(),
            basket: self.context.basket.clone(),
        }
    }

    // Restores the daemon's draft; `merge` keeps what was typed before it arrived.
    fn restore_snapshot(&mut self, draft: AgentDraft, merge: bool) -> bool {
        let merge = merge && (!self.composer.input.is_empty() || !self.context.basket.is_empty());
        if merge {
            self.restore_draft(draft.input, draft.basket);
        } else {
            if self.composer.input != draft.input {
                self.composer = Prompt::new(draft.input);
                self.editor_scroll = None;
            }
            self.context.basket = draft.basket;
        }
        merge
    }

    fn recover(&mut self, recovery: AgentRecovery) -> bool {
        let busy = std::mem::take(&mut self.model.busy);
        self.model.confirming_settings = false;
        self.model.awaiting_input = false;
        if let Some(turn) = recovery.rewind {
            self.rewind = Some((turn, Prompt::new(recovery.input)));
            self.columns = 0;
            return true;
        } else if recovery.input.is_empty() && recovery.basket.is_empty() {
            return busy;
        } else {
            self.restore_draft(recovery.input, recovery.basket);
        }
        self.editor_scroll = None;
        self.edited = true;
        true
    }

    fn picker_status(&self, neutral: u32) -> (&'static str, &'static str, u32) {
        if self.model.busy {
            return ("○", "Running", WARNING);
        }
        let messages = &self.model.messages;
        if let Some(last) = messages.last() {
            for message in messages
                .iter()
                .rev()
                .take_while(|message| message.turn == last.turn)
            {
                match message.role.as_str() {
                    "Error" => return ("!", "Failed", FAILED),
                    "Blocked" => return ("!", "Blocked", FAILED),
                    _ => (),
                }
            }
        }
        let label = if !self.composer.input.is_empty() || !self.context.basket.is_empty() {
            "Draft"
        } else if messages.last().is_some_and(|last| last.role == "Agent") {
            "Done"
        } else {
            "Idle"
        };
        ("·", label, neutral)
    }

    fn restore_draft(&mut self, mut input: String, mut items: Vec<ContextItem>) {
        if self.composer.input.is_empty() {
            self.composer = Prompt {
                anchor: self.composer.anchor,
                ..Prompt::new(input)
            };
        } else if !input.is_empty() {
            input.push('\n');
            let offset = input.len();
            input.push_str(&self.composer.input);
            self.composer = Prompt {
                input,
                cursor: self.composer.cursor + offset,
                anchor: self.composer.anchor.map(|anchor| anchor + offset),
                ..Prompt::default()
            };
        }
        items.append(&mut self.context.basket);
        self.context.basket = items;
    }

    fn rewind_index(&self) -> Option<usize> {
        let turn = self.rewind_turn()?;
        self.model
            .messages
            .iter()
            .position(|message| message.turn == turn && message.role == "You")
    }

    fn edit_layout(&mut self) -> EditorLayout {
        let columns = self.columns.saturating_sub(usize::from(MARKED_INDENT));
        self.prompt_mut().layout(columns, 1, None)
    }

    fn prompt_layout(&mut self, editor: Rect) -> EditorLayout {
        if self.rewind.is_some() {
            self.edit_layout()
        } else {
            self.editor_layout(editor)
        }
    }

    fn line_of(&self, message: usize) -> Option<usize> {
        self.lines
            .iter()
            .position(|line| matches!(line, AgentLine::Text { message: at, .. } if *at == message))
    }

    // Scrolls so `line` is the newest visible row.
    fn reveal(&mut self, line: usize) {
        self.model.scroll = self.lines.len().saturating_sub(line + 1);
    }

    fn title(&self) -> &str {
        self.model
            .messages
            .iter()
            .find(|message| message.role == "You")
            .map_or(self.composer.input.as_str(), |message| {
                message.text.as_str()
            })
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .unwrap_or("New chat")
    }

    fn message_text(&self, index: usize) -> &str {
        let message = &self.model.messages[index];
        if let Some((turn, edit)) = &self.rewind
            && *turn == message.turn
            && message.role == "You"
        {
            &edit.input
        } else if message.role == "Agent" && message.id.is_none() {
            self.markdown(index).map_or("", |document| &document.text)
        } else {
            &message.text
        }
    }

    fn markdown(&self, index: usize) -> Option<&Markdown> {
        let rendered = self.rendered.get(index)?.as_ref()?;
        Some(&rendered.document)
    }

    // Drops rendered replies whose text was replaced rather than extended.
    fn sync_rendered(&mut self) {
        self.rendered
            .resize_with(self.model.messages.len(), || None);
        for (message, rendered) in self.model.messages.iter().zip(&mut self.rendered) {
            rendered.take_if(|old| !old.matches(message));
        }
    }

    fn line_text(&self, index: usize) -> Option<(TranscriptPoint, Range<usize>, &str)> {
        let (message, part, text, range) = match self.lines.get(index)? {
            AgentLine::Role(message) => {
                let role = tool_label(self.model.messages.get(*message)?);
                (*message, 0, role, 0..role.len())
            }
            AgentLine::Text { message, range } => {
                self.model.messages.get(*message)?;
                (*message, 1, self.message_text(*message), range.clone())
            }
            AgentLine::Blank | AgentLine::Edit(_) | AgentLine::ToolGroup(_) => return None,
        };
        text.get(range.clone())?;
        let offset = range.start;
        let point = TranscriptPoint {
            message,
            part,
            offset,
        };
        Some((point, range, text))
    }

    fn point(&self, line: usize, column: f32) -> Option<TranscriptPoint> {
        let (mut point, range, text) = self.line_text(line)?;
        point.offset = column_offset(text, range, column);
        Some(point)
    }

    pub fn begin_selection(&mut self, point: TranscriptPoint, extend: bool) {
        self.finish_rewind();
        let anchor = match &self.selection {
            Some(selection) if extend => selection.anchor,
            _ => point,
        };
        self.selection = Some(ChatSelection {
            anchor,
            head: point,
            dragging: true,
            pointer: None,
            next_scroll: None,
        });
    }

    pub fn extend_selection(&mut self, point: TranscriptPoint) {
        if let Some(selection) = &mut self.selection {
            selection.head = point;
        }
    }

    pub fn drag_selection(&mut self, x: f32, row: u16) {
        if let Some(selection) = &mut self.selection {
            selection.pointer = Some((x, row));
            selection.next_scroll = None;
        }
    }

    pub fn end_selection(&mut self) {
        if let Some(selection) = &mut self.selection {
            selection.dragging = false;
            selection.pointer = None;
            selection.next_scroll = None;
        }
    }

    pub fn selecting(&self) -> bool {
        self.selection
            .as_ref()
            .is_some_and(|selection| selection.dragging)
    }

    pub fn clear_selection(&mut self) {
        self.selection = None;
    }

    // Identifies the text before both selection endpoints, so a stream update that
    // rewrites it can drop the selection.
    fn selection_stamp(&self) -> Option<u64> {
        let selection = self.selection.as_ref()?;
        let mut hasher = DefaultHasher::new();
        for point in [selection.anchor, selection.head] {
            let message = self.model.messages.get(point.message)?;
            let text = if point.part == 0 {
                tool_label(message)
            } else {
                self.message_text(point.message)
            };
            (message.turn, &message.id, text.get(..point.offset)?).hash(&mut hasher);
        }
        Some(hasher.finish())
    }

    fn keep_selection(&mut self, before: Option<u64>) -> bool {
        let stale = before.is_some() && self.selection_stamp() != before;
        if stale {
            self.selection = None;
        }
        stale
    }

    /// The selected part of the line that starts at `first` and spans `range`.
    fn selected_range(&self, first: TranscriptPoint, range: Range<usize>) -> Option<Range<usize>> {
        let selection = self.selection.as_ref()?;
        let start = selection.anchor.min(selection.head);
        let end = selection.anchor.max(selection.head);
        let last = TranscriptPoint {
            offset: range.end,
            ..first
        };
        if start >= last || end <= first {
            return None;
        }
        let line = (first.message, first.part);
        let from = if (start.message, start.part) == line {
            start.offset.max(range.start)
        } else {
            range.start
        };
        let to = if (end.message, end.part) == line {
            end.offset.min(range.end)
        } else {
            range.end
        };
        (from < to).then_some(from..to)
    }

    fn selection_span(&self, line: usize) -> Option<(usize, &str)> {
        let (point, range, text) = self.line_text(line)?;
        let selected = self.selected_range(point, range.clone())?;
        let column = text_width(&text[range.start..selected.start]);
        Some((column, &text[selected]))
    }

    pub fn selected_text(&self) -> Option<String> {
        let mut output = String::new();
        let mut previous: Option<TranscriptPoint> = None;
        for index in 0..self.lines.len() {
            let Some((mut point, range, text)) = self.line_text(index) else {
                continue;
            };
            let Some(range) = self.selected_range(point, range) else {
                continue;
            };
            // Rejoin wrapped text and keep stacked tool headers on consecutive lines.
            match previous {
                Some(last) if (last.message, last.part) == (point.message, point.part) => {
                    output.push_str(&text[last.offset..range.start]);
                }
                Some(_) if matches!(self.lines[index - 1], AgentLine::Blank) => {
                    output.push_str("\n\n")
                }
                Some(_) => output.push('\n'),
                None => (),
            }
            output.push_str(&text[range.clone()]);
            point.offset = range.end;
            previous = Some(point);
        }
        (!output.is_empty()).then_some(output)
    }

    pub fn editor_columns(&self, width: usize) -> usize {
        width
            .saturating_sub(INPUT_PROMPT.len() + 3 * usize::from(self.model.busy))
            .max(1)
    }

    fn editor_layout(&mut self, editor: Rect) -> EditorLayout {
        let columns = self.editor_columns(usize::from(editor.cols));
        self.composer
            .layout(columns, usize::from(editor.rows), self.editor_scroll)
    }

    fn move_vertical(&mut self, layout: EditorLayout, up: bool, extend: bool) {
        let edit = self.prompt_mut();
        let row = if up {
            layout.caret_row.saturating_sub(1)
        } else {
            (layout.caret_row + 1).min(edit.lines.len() - 1)
        };
        let range = edit.lines[row].clone();
        let cursor = column_offset(&edit.input, range, layout.caret_column as f32);
        edit.set_cursor(cursor, extend);
    }

    fn select_editor(
        &mut self,
        mut layout: EditorLayout,
        rows: usize,
        (column, row): (f32, f32),
        extend: bool,
    ) {
        if extend {
            if row < 0. {
                layout.first = layout.first.saturating_sub(1);
            } else if row >= rows as f32 {
                layout.first =
                    (layout.first + 1).min(self.composer.lines.len().saturating_sub(rows));
            }
        }
        let row = (row as usize).min(rows.saturating_sub(1));
        let end = self.composer.input.len();
        let range = self.composer.lines.get(layout.first + row).cloned();
        let cursor = column_offset(&self.composer.input, range.unwrap_or(end..end), column);
        self.editor_scroll = Some(layout.first);
        self.composer.set_cursor(cursor, extend);
    }

    fn transcript(&self, mut start: usize) -> impl Iterator<Item = TranscriptItem> + '_ {
        self.model.messages[start..]
            .chunk_by(|a, b| a.turn == b.turn && foldable_action(a) && foldable_action(b))
            .flat_map(move |run| {
                let first = start;
                start += run.len();
                let (group, messages) = if run.len() >= 2 {
                    let group = first..start;
                    let messages = if self.group_expanded(&group) {
                        first
                    } else {
                        start
                    };
                    (Some(group), messages)
                } else {
                    (None, first)
                };
                group
                    .into_iter()
                    .map(TranscriptItem::Group)
                    .chain((messages..start).map(TranscriptItem::Message))
            })
    }

    fn group_expanded(&self, group: &Range<usize>) -> bool {
        let messages = &self.model.messages[group.clone()];
        self.expanded_groups
            .contains(messages[0].id.as_ref().unwrap())
            || messages
                .iter()
                .any(|m| self.expanded_tools.contains(m.id.as_ref().unwrap()))
    }

    fn toggle_group(&mut self, index: usize, rows: usize) {
        if self.columns == 0 {
            return;
        }
        let Some((line, group)) =
            self.lines
                .iter()
                .enumerate()
                .find_map(|(line, item)| match item {
                    AgentLine::ToolGroup(group) if group.start == index => {
                        Some((line, group.clone()))
                    }
                    _ => None,
                })
        else {
            return;
        };
        self.clear_selection();
        let mut end = self.lines.len().saturating_sub(self.model.scroll);
        let id = self.model.messages[index].id.as_ref().unwrap();
        if self.group_expanded(&group) {
            self.expanded_groups.remove(id);
            for message in &self.model.messages[group] {
                self.expanded_tools.remove(message.id.as_ref().unwrap());
            }
        } else {
            self.expanded_groups.insert(id.clone());
            // Tab can put the header on the last row. Reveal the actions as well.
            end = end.max(line + rows.min(1 + group.len()));
        }
        let columns = std::mem::take(&mut self.columns);
        self.layout(columns);
        self.model.scroll = self.lines.len().saturating_sub(end);
    }

    fn toggle_tool(&mut self, index: usize) {
        self.clear_selection();
        let Some(id) = self.model.messages.get(index).and_then(|m| m.id.as_ref()) else {
            return;
        };
        if !self.expanded_tools.remove(id) {
            self.expanded_tools.insert(id.clone());
        }
        self.columns = 0;
    }

    fn send(&mut self, client: &Client) -> io::Result<()> {
        if self.prompt().input.trim().is_empty() {
            return Ok(());
        }
        let rewind = self.rewind_turn();
        let setting = rewind.is_none() && super::settings_command(&self.composer.input).is_some();
        if self.model.busy && (setting || rewind.is_some()) {
            return Err(io::Error::other(
                "Wait for the current turn to finish or stop it first",
            ));
        }
        if self.model.awaiting_input
            || self.model.confirming_settings
            || !self.model.pending.is_empty()
        {
            self.send_blocked = true;
            return Ok(());
        }
        let pane = client
            .focused()
            .ok_or_else(|| io::Error::other("No workspace"))?;
        if !client.can_agent_input() {
            return Err(io::Error::other("Workspace is read-only"));
        }
        let (input, basket) = if let Some((_, edit)) = self.rewind.take() {
            self.columns = 0;
            (edit.input, Vec::new())
        } else {
            self.edited = true;
            let input = std::mem::take(&mut self.composer).input;
            let basket = if setting {
                Vec::new()
            } else {
                std::mem::take(&mut self.context.basket)
            };
            (input, basket)
        };
        self.model.pending.push(AgentRequest::Send(AgentSend {
            session: self.id,
            pane,
            rewind,
            input,
            basket,
        }));
        self.model.busy = true;
        self.model.confirming_settings = setting;
        self.model.awaiting_input = !setting;
        if setting {
            return Ok(());
        }
        self.model.scroll = 0;
        self.clear_selection();
        self.editor_scroll = None;
        Ok(())
    }

    fn recall_prompt(&mut self, up: bool) {
        let prompts: Vec<_> = self
            .model
            .messages
            .iter()
            .filter(|message| message.role == "You")
            .collect();
        let current = self.prompt_index.unwrap_or(prompts.len());
        if self.prompt_index.is_none() {
            self.prompt_draft = self.composer.input.clone();
        }
        let index = if up {
            current.saturating_sub(1)
        } else {
            (current + 1).min(prompts.len())
        };
        let recalled = prompts.get(index).map(|message| message.text.clone());
        self.composer = Prompt::new(recalled.unwrap_or_else(|| self.prompt_draft.clone()));
        self.prompt_index = (index < prompts.len()).then_some(index);
        let cursor = if up { 0 } else { self.composer.input.len() };
        self.composer.set_cursor(cursor, false);
        self.edited = true;
    }

    fn attach_screen(&mut self, client: &Client, pane: PaneId, selection: bool) -> io::Result<()> {
        let screen = client
            .screens()
            .get(&pane)
            .ok_or_else(|| io::Error::other("No active pane"))?;
        let (label, kind, range) = if selection {
            let range = screen
                .selection_range()
                .ok_or_else(|| io::Error::other("Select text in the terminal first"))?;
            ("Visible selection", "Selection", Some(range))
        } else {
            ("Visible screen", "Screen", None)
        };
        let item = ContextItem {
            label: label.into(),
            kind: kind.into(),
            source: context_source(client, pane),
            snapshot: context::snapshot(screen, range),
        };
        let basket = &mut self.context.basket;
        if basket.contains(&item) {
            return Err(io::Error::other("Already attached"));
        }
        let bytes: usize = basket.iter().map(|old| old.snapshot.text.len()).sum();
        if basket.len() >= 3 || bytes + item.snapshot.text.len() > 160 * 1024 {
            return Err(io::Error::other(
                "Context is full; remove an attachment first",
            ));
        }
        basket.push(item);
        self.edited = true;
        Ok(())
    }

    fn foldable_run_start(&self, index: usize) -> Option<usize> {
        let messages = &self.model.messages;
        if !messages.get(index).is_some_and(foldable_action) {
            return None;
        }
        let mut start = index;
        while start > 0
            && messages[start - 1].turn == messages[start].turn
            && foldable_action(&messages[start - 1])
        {
            start -= 1;
        }
        Some(start)
    }

    fn invalidate_from(&mut self, index: usize) {
        if self.columns == 0 || index >= self.model.messages.len() {
            return;
        }
        let messages = &self.model.messages;
        let mut from = index;
        while from > 0
            && messages[from - 1].turn == messages[from].turn
            && foldable_action(&messages[from - 1])
            && foldable_action(&messages[from])
        {
            from -= 1;
        }
        self.layout_from = Some(self.layout_from.map_or(from, |old| old.min(from)));
    }

    pub fn layout(&mut self, columns: usize) {
        let resized = self.columns != columns;
        let append = if resized {
            self.append_from = None;
            None
        } else {
            self.append_from.take()
        };
        let invalidate = if resized {
            self.layout_from = None;
            None
        } else {
            self.layout_from.take()
        };
        let append = append.filter(|_| invalidate.is_none());
        if !resized && append.is_none() && invalidate.is_none() {
            return;
        }
        let previous_lines = self.lines.len();
        // The newest visible row's text position keeps the view in place across reflow.
        let anchor = (self.model.scroll > 0)
            .then(|| {
                let last = self.lines.len().saturating_sub(self.model.scroll + 1);
                (0..=last).rev().find_map(|index| {
                    let (point, _, _) = self.line_text(index)?;
                    Some((point, last - index))
                })
            })
            .flatten();
        let mut lines = std::mem::take(&mut self.lines);
        let messages = &self.model.messages;
        let present = |id: &String| {
            messages
                .iter()
                .any(|message| message.id.as_ref() == Some(id))
        };
        self.expanded_tools.retain(present);
        self.expanded_groups.retain(present);
        let (first, offset) = if let Some((line, offset)) = append {
            lines.truncate(line);
            (messages.len() - 1, offset)
        } else if let Some(from) = invalidate {
            let cut = lines.iter().position(|line| match line {
                AgentLine::Role(message) | AgentLine::Text { message, .. } => *message >= from,
                AgentLine::ToolGroup(range) => range.end > from,
                AgentLine::Edit(_) | AgentLine::Blank => false,
            });
            let aligned = cut.is_some_and(|cut| {
                (from == 0 || cut > 0)
                    && match &lines[cut] {
                        AgentLine::Role(message) | AgentLine::Text { message, .. } => {
                            *message == from
                        }
                        AgentLine::ToolGroup(range) => range.start == from,
                        AgentLine::Edit(_) | AgentLine::Blank => false,
                    }
            });
            if aligned {
                lines.truncate(cut.unwrap());
                (from, 0)
            } else if cut.is_none() && !lines.is_empty() {
                // The changed suffix starts after every existing line.
                (from, 0)
            } else {
                lines.clear();
                (0, 0)
            }
        } else {
            lines.clear();
            (0, 0)
        };
        if let Some((_, edit)) = &mut self.rewind {
            edit.layout(columns.saturating_sub(usize::from(MARKED_INDENT)), 1, None);
        }
        let label = text_width(REWIND_LABEL);
        for item in self.transcript(first) {
            let index = match item {
                TranscriptItem::Group(group) => {
                    lines.push(AgentLine::ToolGroup(group));
                    continue;
                }
                TranscriptItem::Message(index) => index,
            };
            let message = &self.model.messages[index];
            let tool = message.id.as_ref();
            if let Some(id) = tool {
                lines.push(AgentLine::Role(index));
                let mut edits = self.model.edits(message).peekable();
                if edits.peek().is_some() || !self.expanded_tools.contains(id) {
                    lines.extend(edits.map(AgentLine::Edit));
                    if self
                        .model
                        .messages
                        .get(index + 1)
                        .is_none_or(|next| next.id.is_none())
                    {
                        lines.push(AgentLine::Blank);
                    }
                    continue;
                }
            }
            let mut reserved = usize::from(message_indent(message));
            if message.role == "You" && columns >= label + 5 {
                reserved += label;
            }
            let text = &self.message_text(index)[offset..];
            let push = |range: Range<usize>| {
                lines.push(AgentLine::Text {
                    message: index,
                    range: offset + range.start..offset + range.end,
                });
            };
            if message.role == "You" && self.rewind_turn() == Some(message.turn) {
                self.prompt().lines.iter().cloned().for_each(push);
            } else {
                wrap(text, columns.saturating_sub(reserved), push);
            }
            lines.push(AgentLine::Blank);
        }
        self.lines = lines;
        if let Some((anchor, gap)) = anchor {
            let found = self.lines.iter().position(|line| match line {
                AgentLine::Role(message) => *message == anchor.message && anchor.part == 0,
                AgentLine::ToolGroup(group) => {
                    group.contains(&anchor.message) && !self.group_expanded(group)
                }
                AgentLine::Text { message, range } => {
                    *message == anchor.message
                        && anchor.part == 1
                        && (range.contains(&anchor.offset)
                            || range.is_empty() && range.start == anchor.offset)
                }
                AgentLine::Blank | AgentLine::Edit(_) => false,
            });
            if let Some(index) = found {
                self.model.scroll = self.lines.len().saturating_sub(index + gap + 1);
            }
        } else if self.model.scroll > 0 {
            let added = self.lines.len().saturating_sub(previous_lines);
            self.model.scroll = self.model.scroll.saturating_add(added);
        }
        self.columns = columns;
    }
}

fn context_source(client: &Client, pane: PaneId) -> String {
    let name = client.snapshot().map_or("", |s| s.name.as_str());
    let alternate = client
        .screens()
        .get(&pane)
        .is_some_and(|screen| screen.mode().contains(Mode::ALT_SCREEN));
    let host = if client.is_remote() { "SSH" } else { "local" };
    let kind = if alternate { "TUI" } else { "visible" };
    format!("{name} · pane {pane} · {host} · {kind} snapshot")
}

impl Ui {
    pub(crate) fn agent_picker_open(&self) -> bool {
        self.agent.open
            && self.focus == Focus::Controls
            && matches!(self.agent.keyboard, AgentAction::Session(_))
    }

    fn move_picker_cursor(&mut self, by: isize) {
        if let AgentAction::Session(index) = &mut self.agent.keyboard {
            *index = index
                .saturating_add_signed(by)
                .min(self.agent.sessions.len() - 1);
        }
    }

    fn dismiss_picker(&mut self) {
        self.agent.keyboard = AgentAction::Editor;
        self.agent.hits.clear();
        self.focus = Focus::Editor;
    }

    fn agent_focus(&self) -> AgentAction {
        match self.focus {
            Focus::Editor => AgentAction::Editor,
            Focus::Output => AgentAction::Output,
            _ => self.agent.keyboard,
        }
    }

    fn agent_tab(&mut self, reverse: bool) {
        let actions = self.agent.controls();
        let current = self.agent_focus();
        let index = actions.iter().position(|action| *action == current);
        let step = if reverse { actions.len() - 1 } else { 1 };
        let next = actions[(index.unwrap_or(0) + step) % actions.len()];
        self.agent.keyboard = next;
        self.focus = match next {
            AgentAction::Editor => Focus::Editor,
            AgentAction::Output => Focus::Output,
            _ => Focus::Controls,
        };
        let session = self.agent.active_mut();
        let line = match next {
            AgentAction::ToolGroup(index) => session.lines.iter().position(
                |line| matches!(line, AgentLine::ToolGroup(group) if group.start == index),
            ),
            AgentAction::Tool(index) => session
                .lines
                .iter()
                .position(|line| matches!(line, AgentLine::Role(at) if *at == index)),
            AgentAction::Copy(index) | AgentAction::Rewind(index) => {
                session.lines.iter().rposition(
                    |line| matches!(line, AgentLine::Text { message, .. } if *message == index),
                )
            }
            AgentAction::EditDiff(index) => session
                .lines
                .iter()
                .position(|line| matches!(line, AgentLine::Edit(at) if *at == index)),
            _ => None,
        };
        if let Some(line) = line {
            session.reveal(line);
        }
    }

    pub(crate) fn agent_hint(&self) -> &'static str {
        if self.agent.active().send_blocked {
            "Running · draft not sent"
        } else {
            ""
        }
    }

    /// The action a key in the Agent controls triggers; Tab and arrows move between them.
    fn agent_key(&mut self, symbol: u32, shift: bool, control: bool) -> Option<AgentAction> {
        if matches!(symbol, keysym::TAB | keysym::LEFT_TAB) {
            self.agent_tab(shift || symbol == keysym::LEFT_TAB);
            return None;
        }
        if control && symbol == 32 {
            return Some(AgentAction::ContextMenu);
        }
        if self.focus != Focus::Controls {
            return None;
        }
        match (symbol, self.agent.keyboard) {
            // Without the menu, Escape reaches the history rewind first.
            (keysym::ESCAPE, _) => {
                self.agent.active_mut().context.menu = false;
                self.agent.keyboard = AgentAction::ContextMenu;
                None
            }
            (keysym::UP | keysym::DOWN, _) => {
                self.agent_tab(symbol == keysym::UP);
                None
            }
            (keysym::RETURN | keysym::KP_ENTER | 32, action) => Some(action),
            (keysym::DELETE, AgentAction::Inspect(index) | AgentAction::Remove(index)) => {
                Some(AgentAction::Remove(index))
            }
            _ => None,
        }
    }

    /// Runs `action`, reporting failures in the status line; returns text it copies.
    pub fn activate_agent(&mut self, action: AgentAction, client: &Client) -> Option<String> {
        if self.agent_picker_open() {
            self.dismiss_picker();
            if action == AgentAction::SessionPicker {
                return None;
            }
        }
        if !matches!(action, AgentAction::Rewind(_)) {
            self.cancel_rewind();
        }
        if action != AgentAction::ContextMenu {
            self.agent.active_mut().context.menu = false;
        }
        if self.agent.remote != RemoteState::Ready
            && matches!(
                action,
                AgentAction::NewSession | AgentAction::CloseSession(_)
            )
        {
            self.message("Loading conversations; try again");
            return None;
        }
        match action {
            AgentAction::NewSession => {
                self.agent.new_session();
                self.focus = Focus::Editor;
            }
            AgentAction::SessionPicker => {
                self.agent.hits.clear();
                self.agent.keyboard = AgentAction::Session(self.agent.current);
                self.focus = Focus::Controls;
            }
            AgentAction::Session(index) => {
                self.agent.switch(index);
                self.focus = Focus::Editor;
            }
            AgentAction::CloseSession(index) => {
                self.agent.close(index);
                self.focus = Focus::Editor;
            }
            AgentAction::Rewind(index) if client.can_agent_input() => {
                self.select_agent_rewind(index)
            }
            AgentAction::Rewind(_) => self.message("Workspace is read-only"),
            AgentAction::Editor => self.focus = Focus::Editor,
            AgentAction::Output => {
                self.agent.active_mut().clear_selection();
                self.focus = Focus::Output;
            }
            AgentAction::Stop => {
                let session = self.agent.active_mut();
                let id = session.id;
                session
                    .model
                    .pending
                    .push(AgentRequest::Abort { session: id });
            }
            AgentAction::ContextMenu => {
                let menu = !self.agent.active().context.menu;
                self.agent.active_mut().context.menu = menu;
                self.focus = Focus::Controls;
                self.agent.keyboard = if menu {
                    AgentAction::Selection
                } else {
                    AgentAction::ContextMenu
                };
            }
            AgentAction::Selection | AgentAction::Screen => {
                let selection = action == AgentAction::Selection;
                if let Some(pane) = client.focused()
                    && let Err(error) = self
                        .agent
                        .active_mut()
                        .attach_screen(client, pane, selection)
                {
                    self.message(error.to_string());
                    return None;
                }
                if !self.agent.open {
                    self.toggle_agent();
                }
                self.focus = Focus::Editor;
            }
            AgentAction::ToggleChanges => {
                let session = self.agent.active_mut();
                session.changes_expanded = !session.changes_expanded;
                self.agent.keyboard = AgentAction::ToggleChanges;
                self.focus = Focus::Controls;
            }
            AgentAction::EditDiff(index) | AgentAction::ChangedFile(index) => {
                self.show_agent_diff(index, matches!(action, AgentAction::ChangedFile(_)));
            }
            AgentAction::Inspect(index) => {
                if let Some(item) = self.agent.active().context.basket.get(index).cloned() {
                    self.open_preview(item);
                }
            }
            AgentAction::Remove(index) => {
                let session = self.agent.active_mut();
                if index < session.context.basket.len() {
                    session.context.basket.remove(index);
                    session.edited = true;
                }
                self.agent.keyboard = AgentAction::ContextMenu;
            }
            AgentAction::ToolGroup(index) => {
                let rows = usize::from(self.agent.chat.rows);
                self.agent.active_mut().toggle_group(index, rows);
            }
            AgentAction::Tool(index) => {
                self.focus = Focus::Output;
                self.agent.active_mut().toggle_tool(index);
            }
            AgentAction::Copy(index) => {
                self.focus = Focus::Output;
                let messages = &self.agent.active().model.messages;
                return messages.get(index).map(|message| message.text.clone());
            }
            AgentAction::CopyPreview => {
                let preview = self.agent.active().context.preview.as_ref();
                return preview.map(|preview| preview.item.snapshot.text.clone());
            }
            AgentAction::ClosePreview => {
                self.agent.active_mut().context.preview = None;
                self.focus = Focus::Editor;
            }
        }
        None
    }

    /// A pointer event on the Agent panel, or any while the panel holds the pointer.
    pub(crate) fn agent_pointer(&mut self, client: &Client, pointer: Pointer) -> Effect {
        let Pointer {
            kind,
            modifiers,
            column,
            row,
            side,
            ..
        } = pointer;
        if self.agent_picker_open() {
            match kind {
                PointerKind::Wheel(lines) => {
                    self.move_picker_cursor(-(lines * WHEEL_LINES) as isize)
                }
                PointerKind::Press(button) => {
                    if let (LEFT, Some(action)) = (button, self.agent.hit(column, row)) {
                        self.activate_agent(action, client);
                    } else {
                        self.dismiss_picker();
                    }
                }
                _ => (),
            }
            return Effect::None;
        }
        // The right half of a cell places the caret after its character.
        let x = f32::from(column) + if side == Side::Right { 0.5 } else { 0. };
        let shift = modifiers & SHIFT != 0;
        let agent = &mut self.agent;
        if agent.active().selecting() {
            if kind != PointerKind::Release(LEFT) {
                if let PointerKind::Wheel(lines) = kind {
                    let rows = usize::from(agent.chat.rows);
                    let session = agent.active_mut();
                    let scroll = session
                        .model
                        .scroll
                        .saturating_add_signed((lines * WHEEL_LINES) as isize);
                    let max = session.lines.len().saturating_sub(rows);
                    session.model.scroll = scroll.min(max);
                }
                agent.drag_transcript(x, row);
                return Effect::None;
            }
            let session = agent.active_mut();
            session.end_selection();
            let text = session.selected_text();
            let tool = agent.tool_click.take();
            return match (text, tool) {
                (Some(text), _) => Effect::Primary(text),
                (None, Some(index)) => {
                    self.activate_agent(AgentAction::Tool(index), client);
                    Effect::None
                }
                (None, None) => Effect::None,
            };
        }
        if agent.selecting_editor {
            if kind == PointerKind::Release(LEFT) {
                agent.selecting_editor = false;
                let model = agent.active().prompt();
                let selected = model.selection().map(|range| model.input[range].to_owned());
                return selected.map_or(Effect::None, Effect::Primary);
            }
            self.editor_pointer(x, row, true);
            return Effect::None;
        }
        let hit = agent.hit(column, row);
        let button = match kind {
            PointerKind::Press(button) => button,
            PointerKind::Wheel(lines) => {
                let down = -(lines * WHEEL_LINES) as isize;
                let editor = agent.editor;
                let session = agent.active_mut();
                if let Some(preview) = &mut session.context.preview {
                    preview.scroll = preview.scroll.saturating_add_signed(down);
                } else if hit == Some(AgentAction::Editor) {
                    let layout = session.editor_layout(editor);
                    let last = session
                        .composer
                        .lines
                        .len()
                        .saturating_sub(usize::from(editor.rows).max(1));
                    session.editor_scroll =
                        Some(layout.first.saturating_add_signed(down).min(last));
                } else {
                    session.model.scroll = session.model.scroll.saturating_add_signed(-down);
                }
                return Effect::None;
            }
            PointerKind::Motion | PointerKind::Release(_) => return Effect::None,
        };
        if button == RIGHT
            && agent.chat.contains(column, row)
            && let Some(text) = agent.active().selected_text()
        {
            return Effect::Copy(text);
        }
        let action = match (button, hit) {
            (RIGHT, Some(AgentAction::Copy(index) | AgentAction::Tool(index))) => {
                AgentAction::Copy(index)
            }
            (RIGHT, Some(AgentAction::Editor)) => AgentAction::ContextMenu,
            (LEFT, Some(action @ (AgentAction::Copy(_) | AgentAction::Tool(_)))) => {
                if let Some(point) = self.agent.transcript_point(x, row)
                    && self.agent.active().rewind_index() == Some(point.message)
                {
                    self.agent
                        .active_mut()
                        .prompt_mut()
                        .set_cursor(point.offset, shift);
                    self.focus = Focus::Editor;
                    return Effect::None;
                }
                self.cancel_rewind();
                self.focus = Focus::Output;
                if let Some(point) = self.agent.transcript_point(x, row) {
                    self.agent.active_mut().begin_selection(point, shift);
                    self.agent.active_mut().drag_selection(x, row);
                    self.agent.tool_click = match action {
                        AgentAction::Tool(index) => Some(index),
                        _ => None,
                    };
                }
                return Effect::None;
            }
            (LEFT | MIDDLE, Some(AgentAction::Editor)) => {
                self.activate_agent(AgentAction::Editor, client);
                self.editor_pointer(x, row, shift);
                self.agent.selecting_editor = button == LEFT;
                return match button {
                    MIDDLE => Effect::Paste(InputTarget::Agent(self.agent.active().id, None), true),
                    _ => Effect::None,
                };
            }
            (LEFT, Some(action)) => action,
            _ => return Effect::None,
        };
        self.activate_agent(action, client)
            .map_or(Effect::None, Effect::Copy)
    }

    /// Moves the editor's caret to column `x` of `row`, extending its selection when `extend`.
    fn editor_pointer(&mut self, x: f32, row: u16, extend: bool) {
        let editor = self.agent.editor;
        let session = self.agent.active_mut();
        let layout = session.editor_layout(editor);
        let rows = usize::from(editor.rows).max(1);
        let columns = session.editor_columns(usize::from(editor.cols));
        let column =
            (x - f32::from(editor.x + INPUT_PROMPT.len() as u16)).clamp(0., columns as f32);
        let row = f32::from(row) - f32::from(editor.y);
        session.select_editor(layout, rows, (column, row), extend);
    }

    fn open_preview(&mut self, item: ContextItem) {
        self.agent.active_mut().context.preview = Some(ContextPreview {
            item,
            scroll: 0,
            columns: 0,
            lines: Vec::new(),
        });
        self.agent.keyboard = AgentAction::CopyPreview;
        self.focus = Focus::Controls;
    }

    fn select_agent_rewind(&mut self, index: usize) {
        let session = self.agent.active_mut();
        let Some(message) = session
            .model
            .messages
            .get(index)
            .filter(|m| m.role == "You")
        else {
            return;
        };
        if session.model.busy {
            return;
        }
        session.rewind = Some((message.turn, Prompt::new(message.text.clone())));
        session.columns = 0;
        session.clear_selection();
        self.agent.keyboard = AgentAction::Rewind(index);
        self.focus = Focus::Editor;
    }

    /// Exchanges drafts, requests and conversation updates with the workspace daemon;
    /// returns whether to redraw.
    pub fn poll_agent(&mut self, client: &mut Client, config: &Config) -> io::Result<bool> {
        if client.snapshot().is_none() {
            return Ok(false);
        }
        let agent = &mut self.agent;
        if agent.remote == RemoteState::Unopened {
            if !agent.open && agent.sessions.iter().all(|s| s.model.pending.is_empty()) {
                return Ok(false);
            }
            client.send(Action::AgentOpen)?;
            agent.remote = RemoteState::Loading;
        }
        let (mut changed, mut messages, mut models) = (false, false, false);
        let mut settings_notice = None;
        while let Some(event) = client.next_agent_event() {
            match event {
                AgentEvent::Draft(drafts) => {
                    agent.view_dirty = false;
                    agent.restore_view_state(drafts);
                    changed = true;
                }
                AgentEvent::Model(patch) => {
                    let active = agent.active();
                    if agent.open
                        && patch.session == active.id
                        && active.model.confirming_settings
                        && active.model.pending.is_empty()
                        && !patch.busy
                        && patch.messages.is_empty()
                    {
                        let settings = &patch.settings;
                        let effort = settings.effort.as_deref().unwrap_or("auto");
                        settings_notice = Some(format!("{} · {effort}", settings.model));
                    }
                    let redraw = agent.apply_model(patch)?;
                    changed |= redraw;
                    messages |= redraw;
                    models = true;
                }
                AgentEvent::Recovery(recovery) => {
                    let id = recovery.session;
                    if let Some(session) = agent.sessions.iter_mut().find(|s| s.id == id) {
                        changed |= session.recover(recovery);
                    }
                }
                AgentEvent::Start => crate::agent::owner::spawn(client, &config.agent)?,
                AgentEvent::Ready => agent.remote = RemoteState::Ready,
                AgentEvent::Request(_) => unreachable!("owner event"),
            }
        }
        if models {
            agent.request_markdown()?;
        }
        // The transcript's places on screen are unknown until it is drawn again.
        if messages {
            let session = &agent.sessions[agent.current];
            if let AgentAction::Tool(index) = agent.keyboard
                && let Some(record) = session.model.messages.get(index)
                && let Some(edit) = session.model.edits(record).next()
            {
                agent.keyboard = AgentAction::EditDiff(edit);
            }
            let transcript = |action: &AgentAction| {
                matches!(
                    action,
                    AgentAction::Copy(_)
                        | AgentAction::Tool(_)
                        | AgentAction::ToolGroup(_)
                        | AgentAction::Rewind(_)
                        | AgentAction::EditDiff(_)
                )
            };
            agent.hits.retain(|(_, action)| !transcript(action));
            agent.tool_click = None;
        }
        if agent.remote != RemoteState::Ready {
            return Ok(changed);
        }
        let writable = client.can_agent_input();
        if writable {
            let complete = std::mem::take(&mut agent.view_dirty);
            let sessions: Vec<_> = agent
                .sessions
                .iter_mut()
                .filter(|session| complete || session.edited)
                .map(|session| {
                    session.edited = false;
                    session.draft()
                })
                .collect();
            if complete || !sessions.is_empty() {
                let next_id = agent.next_id;
                client.send(Action::AgentView(AgentDrafts {
                    next_id,
                    complete,
                    sessions,
                }))?;
            }
        }
        let mut rejected = false;
        for session in &mut agent.sessions {
            for request in std::mem::take(&mut session.model.pending) {
                if writable {
                    client.send(Action::AgentRequest(request))?;
                } else {
                    rejected = true;
                    if let AgentRequest::Send(send) = request {
                        session.recover(AgentRecovery {
                            session: send.session,
                            rewind: send.rewind,
                            input: send.input,
                            basket: send.basket,
                        });
                    }
                }
            }
        }
        if rejected {
            self.message("Workspace is read-only");
        } else if let Some(notice) = settings_notice {
            self.message(notice);
        }
        Ok(changed || rejected)
    }

    pub fn cancel_rewind(&mut self) {
        let session = self.agent.active_mut();
        session.escape_pending = false;
        if session.rewind.is_some() {
            session.finish_rewind();
            self.agent.keyboard = AgentAction::Editor;
            if self.focus.is_agent() {
                self.focus = Focus::Editor;
            }
        }
    }

    fn agent_rewind_key(&mut self, symbol: u32, writable: bool) -> bool {
        let session = self.agent.active();
        if session.context.menu {
            return false;
        }
        if session.rewind.is_some() {
            if symbol != keysym::ESCAPE {
                return false;
            }
            self.cancel_rewind();
            return true;
        }
        let double = symbol == keysym::ESCAPE && session.escape_pending;
        self.agent.active_mut().escape_pending = symbol == keysym::ESCAPE && !double;
        if double
            && writable
            && let Some(index) = self
                .agent
                .active()
                .model
                .messages
                .iter()
                .rposition(|m| m.role == "You")
        {
            self.select_agent_rewind(index);
        }
        symbol == keysym::ESCAPE
    }

    pub(crate) fn agent_key_input(
        &mut self,
        client: &Client,
        key: &crate::input::Key<'_>,
    ) -> crate::input::KeyResult {
        use crate::input::KeyResult;
        let (control, shift, letter) = (key.control(), key.shift(), key.letter());
        if self.agent_picker_open() {
            match key.symbol {
                keysym::ESCAPE => self.dismiss_picker(),
                keysym::TAB if shift => self.move_picker_cursor(-1),
                keysym::LEFT_TAB | keysym::UP => self.move_picker_cursor(-1),
                keysym::TAB | keysym::DOWN => self.move_picker_cursor(1),
                keysym::PAGE_UP => self.move_picker_cursor(-(SESSION_ROWS as isize)),
                keysym::PAGE_DOWN => self.move_picker_cursor(SESSION_ROWS as isize),
                keysym::HOME => self.move_picker_cursor(isize::MIN),
                keysym::END => self.move_picker_cursor(isize::MAX),
                keysym::RETURN | keysym::KP_ENTER | 32 => {
                    self.activate_agent(self.agent.keyboard, client);
                }
                keysym::DELETE => {
                    if let AgentAction::Session(index) = self.agent.keyboard {
                        self.activate_agent(AgentAction::CloseSession(index), client);
                    }
                }
                _ => (),
            }
            return KeyResult::Handled;
        }
        if self.focus == Focus::Editor {
            self.agent.active_mut().send_blocked = false;
        }
        let step = match key.symbol {
            keysym::PAGE_UP | keysym::PAGE_DOWN => 10,
            _ => 1,
        };
        let up = matches!(key.symbol, keysym::UP | keysym::PAGE_UP);
        let down = matches!(key.symbol, keysym::DOWN | keysym::PAGE_DOWN);
        if control && letter == Some('c') && self.agent.open && self.focus.is_agent() {
            let session = self.agent.active_mut();
            session.escape_pending = false;
            if !session.prompt().input.is_empty() {
                self.agent.clear_input();
            } else if session.model.busy {
                self.activate_agent(AgentAction::Stop, client);
            }
            return KeyResult::Handled;
        }
        let activate = |ui: &mut Self| {
            ui.agent_key(key.symbol, shift, control)
                .and_then(|action| ui.activate_agent(action, client))
                .map_or(KeyResult::Handled, KeyResult::Copy)
        };
        let tab = matches!(key.symbol, keysym::TAB | keysym::LEFT_TAB);
        if let Some(preview) = &mut self.agent.active_mut().context.preview {
            let enter = matches!(key.symbol, keysym::RETURN | keysym::KP_ENTER | 32);
            if tab || self.focus == Focus::Controls && enter {
                return activate(self);
            }
            if key.symbol == keysym::ESCAPE {
                self.agent.active_mut().context.preview = None;
            } else if up {
                preview.scroll = preview.scroll.saturating_sub(step);
            } else if down {
                preview.scroll = preview.scroll.saturating_add(step);
            }
            return KeyResult::Handled;
        }
        if self.agent_rewind_key(key.symbol, client.can_agent_input()) {
            return KeyResult::Handled;
        }
        if tab || control && key.symbol == 32 || self.focus == Focus::Controls {
            self.cancel_rewind();
            return activate(self);
        }
        let editor = self.agent.editor;
        let session = self.agent.active_mut();
        if self.focus == Focus::Output {
            if key.symbol == keysym::END {
                session.model.scroll = 0;
            } else if up {
                session.model.scroll = session.model.scroll.saturating_add(step);
            } else if down {
                session.model.scroll = session.model.scroll.saturating_sub(step);
            }
            return KeyResult::Handled;
        }
        if !(control && matches!(letter, Some('h' | 'j' | 'k' | 'l'))) {
            session.prompt_index = None;
        }
        if key.paste() {
            return KeyResult::Paste;
        }
        match (control, letter, key.symbol) {
            (true, Some('a'), _) => session.prompt_mut().select_all(),
            (true, Some('x'), _) => {
                if let Some(range) = session.prompt().selection() {
                    let text = session.prompt().input[range].to_owned();
                    self.insert_active("");
                    return KeyResult::Copy(text);
                }
            }
            (true, Some('u'), _) => self.agent.clear_input(),
            (true, Some('h'), _) => session.prompt_mut().key(keysym::LEFT, false),
            (true, Some('l'), _) => session.prompt_mut().key(keysym::RIGHT, false),
            (true, Some(letter @ ('j' | 'k')), _) => {
                let up = letter == 'k';
                let layout = session.prompt_layout(editor);
                let edge = if up {
                    0
                } else {
                    session.prompt().lines.len() - 1
                };
                if layout.caret_row == edge && session.rewind.is_none() {
                    session.recall_prompt(up);
                } else {
                    session.move_vertical(layout, up, false);
                }
            }
            (true, _, _) => (),
            // Without the menu, Escape reaches the history rewind first.
            (_, _, keysym::ESCAPE) => session.context.menu = false,
            (_, _, keysym::RETURN | keysym::KP_ENTER) if shift => self.insert_active("\n"),
            (_, _, keysym::RETURN | keysym::KP_ENTER) => {
                if let Err(error) = session.send(client) {
                    self.message(format!("Agent: {error}"));
                }
            }
            (_, _, keysym::UP | keysym::DOWN) => {
                let layout = session.prompt_layout(editor);
                session.move_vertical(layout, key.symbol == keysym::UP, shift);
            }
            _ => {
                let length = session.composer.input.len();
                session.prompt_mut().key(key.symbol, shift);
                if session.rewind.is_some() {
                    session.columns = 0;
                }
                session.edited |= session.composer.input.len() != length;
                if !key.text.is_empty() {
                    self.insert_active(key.text);
                }
            }
        }
        self.agent.active_mut().editor_scroll = None;
        KeyResult::Handled
    }

    fn insert_active(&mut self, text: &str) {
        let session = self.agent.active();
        if let Err(error) = self.agent.insert(session.id, session.rewind_turn(), text) {
            self.message(error);
        }
    }

    pub fn toggle_agent(&mut self) {
        if self.agent_picker_open() {
            self.dismiss_picker();
        }
        self.cancel_rewind();
        self.agent.open = !self.agent.open;
        let context = &mut self.agent.active_mut().context;
        context.menu = false;
        context.preview = None;
        self.focus = if self.agent.open {
            Focus::Editor
        } else if self.files_open {
            Focus::Files
        } else {
            Focus::Terminal
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    impl AgentPanel {
        // Tests edit messages in place instead of applying owner patches.
        fn wait_layout(&mut self, columns: usize) {
            self.active_mut().sync_rendered();
            self.prepare_layout(columns).unwrap();
            while self.rendering_active() {
                let mut fd = libc::pollfd {
                    fd: self.layout_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                };
                assert_eq!(unsafe { libc::poll(&mut fd, 1, 5000) }, 1);
                self.poll_layout().unwrap();
                self.prepare_layout(columns).unwrap();
            }
        }

        fn model_snapshot(&self) -> Vec<AgentModelPatch> {
            self.sessions
                .iter()
                .map(|session| AgentModelPatch {
                    session: session.id,
                    busy: session.model.busy,
                    messages: session.model.messages.clone(),
                    ..AgentModelPatch::default()
                })
                .collect()
        }

        fn restore_models(&mut self, patches: Vec<AgentModelPatch>) -> io::Result<bool> {
            let mut redraw = false;
            for patch in patches {
                redraw |= self.apply_model(patch)?;
            }
            self.request_markdown()?;
            Ok(redraw)
        }
    }

    #[test]
    fn selection_replacement_and_deletion_preserve_unicode_boundaries() {
        let mut agent = Prompt::default();
        agent.insert("a中文z").unwrap();
        agent.set_cursor(1, false);
        agent.set_cursor(7, true);
        assert_eq!(&agent.input[agent.selection().unwrap()], "中文");
        agent.insert("新").unwrap();
        assert_eq!(agent.input, "a新z");
        assert_eq!(agent.cursor, 4);
        assert_eq!(agent.selection(), None);
        agent.key(keysym::BACKSPACE, false);
        assert_eq!(agent.input, "az");
        agent.select_all();
        agent.key(keysym::DELETE, false);
        assert!(agent.input.is_empty());
        assert_eq!(agent.cursor, 0);
        assert_eq!(agent.anchor, None);
    }

    #[test]
    fn session_picker_keeps_drafts_and_only_switches_on_confirmation() {
        let (mut client, _peer) =
            crate::ui::tests::pair(&[(1, "test", crate::workspace::TabActivity::Idle)], None);
        let mut ui = Ui::new().unwrap();
        ui.toggle_agent();
        ui.agent.remote = RemoteState::Ready;
        ui.insert_active("first draft");
        assert_eq!(ui.agent.active().title(), "first draft");
        ui.agent.active_mut().model.busy = true;
        for _ in 0..15 {
            ui.agent.new_session();
        }
        assert_eq!(ui.agent.active().title(), "New chat");
        ui.insert_active("last draft");
        assert_eq!(ui.agent.active().title(), "last draft");
        ui.agent.view_dirty = false;
        let mut key = |ui: &mut Ui, symbol, modifiers| {
            ui.key(
                &mut client,
                crate::input::Key {
                    symbol,
                    modifiers,
                    text: "",
                },
            )
            .unwrap();
        };
        key(&mut ui, keysym::LEFT_TAB, SHIFT);
        key(&mut ui, keysym::RETURN, 0);
        assert!(ui.agent_picker_open());
        key(&mut ui, keysym::HOME, 0);
        key(&mut ui, 'c' as u32, crate::input::CONTROL);
        key(&mut ui, keysym::ESCAPE, 0);
        assert!(!ui.agent_picker_open());
        assert_eq!(ui.agent.active().composer.input, "last draft");
        assert!(ui.agent.active().model.pending.is_empty());

        key(&mut ui, keysym::LEFT_TAB, SHIFT);
        key(&mut ui, 32, 0);
        key(&mut ui, keysym::HOME, 0);
        key(&mut ui, keysym::DOWN, 0);
        key(&mut ui, keysym::UP, 0);
        key(&mut ui, keysym::RETURN, 0);
        assert!(ui.focus == Focus::Editor);
        assert_eq!(ui.agent.active().composer.input, "first draft");
        assert!(ui.agent.active().model.busy);
        assert!(!ui.agent.view_dirty);
        key(&mut ui, keysym::LEFT_TAB, SHIFT);
        key(&mut ui, keysym::RETURN, 0);
        key(&mut ui, keysym::END, 0);
        key(&mut ui, keysym::DELETE, 0);
        assert_eq!(ui.agent.sessions.len(), 15);
        assert!(ui.agent.view_dirty);
        assert_eq!(ui.agent.active().composer.input, "first draft");

        key(&mut ui, keysym::LEFT_TAB, SHIFT);
        key(&mut ui, keysym::RETURN, 0);
        key(&mut ui, keysym::END, 0);
        let sessions = ui
            .agent
            .sessions
            .iter()
            .rev()
            .map(AgentSession::draft)
            .collect();
        ui.agent.restore_view_state(AgentDrafts {
            next_id: ui.agent.next_id,
            complete: true,
            sessions,
        });
        key(&mut ui, keysym::DELETE, 0);
        assert_eq!(ui.agent.sessions.len(), 15);
        assert_eq!(ui.agent.active().composer.input, "first draft");
    }

    #[test]
    fn composer_prompt_and_caret_use_the_same_plain_text_inset() {
        let mut ui = Ui::new().unwrap();
        ui.toggle_agent();
        let side = rect(40, 1, 16, 14);
        let config = Config::default();
        let paint = |ui: &mut Ui, ime| draw(ui, &config, side, side, None, ime).unwrap();
        let panel = paint(&mut ui, "");
        let editor = ui.agent.editor;
        assert_eq!(editor.y + editor.rows, side.y + side.rows);
        assert_eq!(panel.cursor, Some((44, editor.y)));
        let rows = &panel.grid.rows[usize::from(editor.y - side.y)..];
        assert_eq!(rows[0].cells[2].c, '>');
        assert!(rows.iter().all(|row| {
            row.cells[1..]
                .iter()
                .all(|cell| cell.bg == rgb(config.background))
        }));
        assert!(
            rows.last().unwrap().cells[1..]
                .iter()
                .all(|cell| cell.c == ' ')
        );
        ui.insert_active("中文 abc");
        assert_eq!(paint(&mut ui, "字").cursor, Some((54, editor.y)));
        ui.editor_pointer(46., editor.y, false);
        assert_eq!(ui.agent.active().composer.cursor, "中".len());
        ui.insert_active("123456789");
        let wrapped = paint(&mut ui, "");
        assert_eq!(wrapped.cursor, Some((44, editor.y + 1)));
    }

    #[test]
    fn settling_a_trimmed_turn_releases_the_submission_slot() {
        let mut view = AgentView {
            busy: true,
            awaiting_input: true,
            ..AgentView::default()
        };
        view.restore_patch(&AgentModelPatch {
            messages: vec![message(1, "Agent", "end of a long reply", None)],
            ..AgentModelPatch::default()
        })
        .unwrap();
        assert!(!view.awaiting_input);
    }

    #[test]
    fn settings_commands_keep_attachments_for_the_next_prompt() {
        let (client, _peer) =
            crate::ui::tests::pair(&[(1, "test", crate::workspace::TabActivity::Idle)], None);
        let mut session = AgentSession::default();
        session.context.basket.push(ContextItem {
            label: "screen".into(),
            kind: "screen".into(),
            source: "pane 1".into(),
            snapshot: Default::default(),
        });
        for command in ["/model deepseek-pro", "/effort high"] {
            session.composer.insert(command).unwrap();
            session.send(&client).unwrap();
            assert!(matches!(session.model.pending.pop(),
                Some(AgentRequest::Send(send)) if send.input == command && send.basket.is_empty()));
            assert_eq!(session.context.basket.len(), 1);
            session
                .model
                .restore_patch(&AgentModelPatch::default())
                .unwrap();
        }
        session.composer.insert("/deepseek-flash").unwrap();
        session.send(&client).unwrap();
        assert!(matches!(session.model.pending.pop(),
            Some(AgentRequest::Send(send)) if send.basket.len() == 1));
    }

    fn command(name: &str, code: Option<i32>) -> AgentMessage {
        AgentMessage {
            tool: Some(AgentTool {
                name: "run".into(),
                label: name.into(),
                status: if code.is_some_and(|n| n != 0) {
                    ToolStatus::Failed
                } else {
                    ToolStatus::Success
                },
                elapsed_ms: code.map(|_| 700),
                exit_code: code,
                sampled_at: Instant::now(),
            }),
            ..message(1, "Tool", "details", Some(name))
        }
    }

    #[test]
    fn tool_rows_stay_together_and_leave_room_for_command_names() {
        let mut ui = Ui::new().unwrap();
        ui.toggle_agent();
        ui.agent.active_mut().model.messages = vec![
            message(1, "You", "check", None),
            command("inspect", None),
            command("missing", Some(127)),
            command("cargo test", Some(0)),
            message(1, "Agent", "done", None),
        ];
        let paint = |ui: &mut Ui, width| {
            let side = rect(0, 0, width, 16);
            ui.agent.wait_layout(usize::from(width - 2));
            draw(ui, &Config::default(), side, side, None, "")
                .unwrap()
                .grid
                .rows
                .iter()
                .map(|row| {
                    row.cells
                        .iter()
                        .map(|c| c.c)
                        .collect::<String>()
                        .trim()
                        .to_owned()
                })
                .collect::<Vec<_>>()
        };
        let rows = paint(&mut ui, 38);
        assert!(rows[1].is_empty());
        assert!(rows[2].starts_with("▎ check"));
        assert_eq!(rows[4], "● inspect");
        assert!(rows[5].starts_with("● missing") && rows[5].ends_with("exit 127"));
        assert_eq!(rows[6], "● cargo test");
        assert!(rows[7].is_empty());
        assert_eq!(rows[8], "done");
        let session = ui.agent.active_mut();
        session.begin_selection(session.point(2, 0.).unwrap(), false);
        session.extend_selection(session.point(4, 99.).unwrap());
        assert_eq!(
            session.selected_text().as_deref(),
            Some("inspect\nmissing\ncargo test")
        );
        session.toggle_tool(3);
        let expanded = paint(&mut ui, 38);
        assert!(expanded[6].starts_with("▾ cargo test"));
        assert!(expanded[6].ends_with("exit 0 0.7s"));
        assert_eq!(expanded[7], "details");
        ui.agent.active_mut().toggle_tool(3);
        let narrow = paint(&mut ui, 17);
        assert_eq!(narrow[5], "● missing");
        assert!(narrow[6].starts_with("● cargo"));
    }

    #[test]
    fn grouped_tools_reveal_details_and_keep_navigation_on_visible_rows() {
        let mut panel = AgentPanel::default();
        let session = panel.active_mut();
        session.model.messages = (0..8)
            .map(|i| command(&format!("cmd {i}"), Some(0)))
            .collect();
        session.layout(32);
        assert!(
            matches!(session.lines.as_slice(), [AgentLine::ToolGroup(group)] if *group == (0..8))
        );
        let controls = panel.controls();
        assert!(controls.contains(&AgentAction::ToolGroup(0)));
        assert!(!controls.contains(&AgentAction::Tool(5)));
        assert!(!controls.contains(&AgentAction::Tool(6)));

        let session = panel.active_mut();
        session.reveal(0);
        session.toggle_group(0, 4);
        assert_eq!(session.lines.len() - session.model.scroll, 4);
        assert!(panel.controls().contains(&AgentAction::Tool(5)));
        let session = panel.active_mut();
        session.toggle_tool(5);
        session.layout(32);
        assert!(session.line_of(5).is_some());
        session.toggle_group(0, 4);
        assert!(session.line_of(5).is_none());

        // An expanded command moves into the earlier group as more results arrive.
        session.toggle_tool(6);
        session.model.messages.push(command("cmd 8", Some(0)));
        session.layout(32);
        assert!(session.line_of(6).is_some());
        assert_eq!(session.model.messages.len(), 9);
    }

    #[test]
    fn incremental_tool_update_matches_full_layout() {
        let mut panel = AgentPanel {
            open: true,
            ..AgentPanel::default()
        };
        let mut messages = vec![message(1, "You", "goal", None)];
        messages.extend((0..6).map(|i| command(&format!("cmd {i}"), Some(0))));
        let mut running = command("building", None);
        running.tool.as_mut().unwrap().status = ToolStatus::Running;
        running.tool.as_mut().unwrap().exit_code = None;
        messages.push(running);
        let session = panel.active_mut();
        session.model.messages = messages;
        session.model.scroll = 3;
        session.layout(28);
        let updated = command("building", Some(0));
        let patch = AgentModelPatch {
            session: session.id,
            busy: true,
            start: 7,
            prefix_bytes: 0,
            messages: vec![updated],
            ..AgentModelPatch::default()
        };
        panel.apply_model(patch).unwrap();
        let session = panel.active_mut();
        assert_eq!(session.layout_from, Some(1));
        session.layout(28);
        let keys = |session: &AgentSession| {
            session
                .lines
                .iter()
                .map(|line| match line {
                    AgentLine::Role(message) => ('r', *message, 0..0),
                    AgentLine::ToolGroup(group) => ('g', group.start, group.clone()),
                    AgentLine::Text { message, range } => ('t', *message, range.clone()),
                    AgentLine::Blank => ('b', 0, 0..0),
                    AgentLine::Edit(index) => ('e', *index, 0..0),
                })
                .collect::<Vec<_>>()
        };
        let incremental = keys(session);
        let scroll = session.model.scroll;
        session.columns = 0;
        session.layout(28);
        assert_eq!(keys(session), incremental);
        assert_eq!(session.model.scroll, scroll);

        let next = message(1, "You", "follow-up", None);
        let patch = AgentModelPatch {
            session: session.id,
            busy: true,
            start: session.model.messages.len() as u32,
            messages: vec![next],
            ..AgentModelPatch::default()
        };
        panel.apply_model(patch).unwrap();
        let session = panel.active_mut();
        assert_eq!(session.layout_from, Some(8));
        session.layout(28);
        let incremental = keys(session);
        let scroll = session.model.scroll;
        session.columns = 0;
        session.layout(28);
        assert_eq!(keys(session), incremental);
        assert_eq!(session.model.scroll, scroll);
    }

    #[test]
    fn batches_fold_to_the_latest_call_and_stay_expandable() {
        let mut ui = Ui::new().unwrap();
        ui.toggle_agent();
        let mut running = command("building", None);
        running.tool.as_mut().unwrap().status = ToolStatus::Running;
        running.tool.as_mut().unwrap().exit_code = None;
        running.tool.as_mut().unwrap().elapsed_ms = Some(1500);
        ui.agent.active_mut().model.messages = vec![
            message(1, "You", "task", None),
            command("first", Some(0)),
            command("second", Some(0)),
            running,
        ];
        let paint = |ui: &mut Ui| {
            let side = rect(0, 0, 38, 16);
            ui.agent.wait_layout(usize::from(side.cols - 2));
            draw(ui, &Config::default(), side, side, None, "")
                .unwrap()
                .grid
                .rows
                .iter()
                .map(|row| {
                    row.cells
                        .iter()
                        .map(|c| c.c)
                        .collect::<String>()
                        .trim()
                        .to_owned()
                })
                .collect::<Vec<_>>()
        };
        let rows = paint(&mut ui);
        assert!(rows[4].starts_with("▸ building"), "{:?}", rows[4]);
        assert!(rows[4].ends_with("3 actions 00:01"), "{:?}", rows[4]);
        assert!(
            !rows
                .iter()
                .any(|row| row.contains("first") || row.contains("second"))
        );
        let session = ui.agent.active();
        assert!(matches!(session.lines.as_slice(), [
            AgentLine::Text { .. },
            AgentLine::Blank,
            AgentLine::ToolGroup(group),
        ] if *group == (1..4)));
        let controls = ui.agent.controls();
        assert!(controls.contains(&AgentAction::ToolGroup(1)));
        assert!(!controls.contains(&AgentAction::Tool(1)));

        let patch = AgentModelPatch {
            session: session.id,
            busy: false,
            start: 3,
            messages: vec![command("building", Some(0))],
            ..AgentModelPatch::default()
        };
        ui.agent.apply_model(patch).unwrap();
        assert_eq!(ui.agent.active().layout_from, Some(1));
        let rows = paint(&mut ui);
        assert_eq!(rows[4], "▸ building                3 actions");
        let session = ui.agent.active_mut();
        session.toggle_group(1, 8);
        let rows = paint(&mut ui);
        assert!(rows[4].starts_with("▾ building"), "{:?}", rows[4]);
        assert!(rows[5].contains("first"));
        assert!(rows[6].contains("second"));
        assert!(rows[7].contains("building"));
        let controls = ui.agent.controls();
        assert!(controls.contains(&AgentAction::Tool(1)));
        ui.agent.active_mut().toggle_group(1, 8);
        assert!(matches!(ui.agent.active().lines.as_slice(), [
            AgentLine::Text { .. },
            AgentLine::Blank,
            AgentLine::ToolGroup(group),
        ] if *group == (1..4)));
    }

    #[test]
    fn failing_latest_action_splits_the_batch_without_stale_layout() {
        let mut panel = AgentPanel::default();
        let mut running = command("building", None);
        running.tool.as_mut().unwrap().status = ToolStatus::Running;
        running.tool.as_mut().unwrap().exit_code = None;
        panel.active_mut().model.messages = vec![
            command("step 0", Some(0)),
            command("step 1", Some(0)),
            running,
        ];
        panel.active_mut().layout(32);
        assert!(matches!(panel.active().lines.as_slice(), [
            AgentLine::ToolGroup(group)
        ] if *group == (0..3)));
        let session = panel.active();
        let patch = AgentModelPatch {
            session: session.id,
            busy: true,
            start: 2,
            messages: vec![command("building", Some(1))],
            ..AgentModelPatch::default()
        };
        panel.apply_model(patch).unwrap();
        let session = panel.active_mut();
        assert_eq!(session.layout_from, Some(0));
        session.layout(32);
        assert!(matches!(session.lines.as_slice(), [
            AgentLine::ToolGroup(group),
            AgentLine::Role(2),
            AgentLine::Blank,
        ] if *group == (0..2)));
        let keys = |session: &AgentSession| {
            session
                .lines
                .iter()
                .map(|line| match line {
                    AgentLine::Role(message) => ('r', *message, 0..0),
                    AgentLine::ToolGroup(group) => ('g', group.start, group.clone()),
                    AgentLine::Text { message, range } => ('t', *message, range.clone()),
                    AgentLine::Blank => ('b', 0, 0..0),
                    AgentLine::Edit(index) => ('e', *index, 0..0),
                })
                .collect::<Vec<_>>()
        };
        let incremental = keys(session);
        session.columns = 0;
        session.layout(32);
        assert_eq!(keys(session), incremental);
    }

    #[test]
    fn dragging_transcript_selection_scrolls_beyond_the_chat() {
        let (client, _peer) =
            crate::ui::tests::pair(&[(1, "test", crate::workspace::TabActivity::Idle)], None);
        let mut ui = Ui::new().unwrap();
        ui.toggle_agent();
        ui.agent.active_mut().model.messages = (0..20)
            .map(|i| message(1, "Agent", format!("row {i}"), None))
            .collect();
        let side = rect(0, 0, 38, 16);
        ui.agent.wait_layout(usize::from(side.cols - 2));
        let paint = |ui: &mut Ui| {
            draw(ui, &Config::default(), side, side, None, "").unwrap();
        };
        paint(&mut ui);
        let chat = ui.agent.chat;
        let (hit, _) = ui
            .agent
            .hits
            .iter()
            .find(|(rect, action)| {
                matches!(action, AgentAction::Copy(_))
                    && rect.y >= chat.y
                    && rect.y < chat.y + chat.rows
            })
            .cloned()
            .unwrap();
        let column = hit.x + 1;
        let row = hit.y;
        let pointer = |kind, row| Pointer {
            kind,
            modifiers: 0,
            area: crate::ui::Area::Agent,
            column,
            row,
            side: Side::Left,
        };
        ui.agent_pointer(&client, pointer(PointerKind::Press(LEFT), row));
        assert!(ui.agent.active().selecting());
        ui.agent_pointer(
            &client,
            pointer(PointerKind::Motion, chat.y.saturating_sub(1)),
        );
        let now = Instant::now();
        assert!(ui.agent.scroll_selection(now));
        assert!(ui.agent.active().model.scroll > 0);
        for step in 1..=4 {
            assert!(
                ui.agent
                    .scroll_selection(now + SELECT_SCROLL_INTERVAL * step)
            );
        }
        paint(&mut ui);
        let selected = ui.agent.active().selected_text().unwrap();
        assert!(selected.contains("row "), "{selected}");
        assert!(ui.agent.selection_scroll_deadline().is_some());
        let scroll = ui.agent.active().model.scroll;
        let inside = chat.y + 1;
        ui.agent_pointer(&client, pointer(PointerKind::Wheel(1), inside));
        assert_eq!(
            ui.agent.active().model.scroll,
            scroll.saturating_add(WHEEL_LINES as usize)
        );
        assert!(ui.agent.active().selecting());
        assert!(ui.agent.selection_scroll_deadline().is_none());
        let pointer = Pointer {
            kind: PointerKind::Release(LEFT),
            modifiers: 0,
            area: crate::ui::Area::Agent,
            column,
            row: inside,
            side: Side::Left,
        };
        ui.agent_pointer(&client, pointer);
        assert!(!ui.agent.active().selecting());
        assert!(ui.agent.selection_scroll_deadline().is_none());
    }

    #[test]
    fn tool_groups_do_not_cross_progress_failures_writes_or_turns() {
        let mut session = AgentSession::default();
        let mut write = command("write", None);
        write.tool.as_mut().unwrap().name = "edit_file".into();
        let mut messages = Vec::new();
        for boundary in [
            message(1, "Agent", "Checking the export", None),
            command("diff", Some(1)),
            write,
        ] {
            for _ in 0..4 {
                messages.push(command(&format!("step {}", messages.len()), Some(0)));
            }
            messages.push(boundary);
        }
        for turn in [1, 2] {
            for _ in 0..4 {
                let mut action = command(&format!("step {}", messages.len()), Some(0));
                action.turn = turn;
                messages.push(action);
            }
        }
        session.model.messages = messages;
        session.layout(32);
        let groups = session
            .lines
            .iter()
            .filter_map(|line| match line {
                AgentLine::ToolGroup(group) => Some(group.clone()),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(groups.len(), 5);
        for group in &groups {
            assert!(
                session.model.messages[group.clone()]
                    .iter()
                    .all(foldable_action)
            );
        }
    }

    #[test]
    fn session_picker_keeps_current_and_focus_distinct_and_aligns_statuses() {
        let (client, _peer) =
            crate::ui::tests::pair(&[(1, "test", crate::workspace::TabActivity::Idle)], None);
        let mut ui = Ui::new().unwrap();
        ui.toggle_agent();
        ui.agent.active_mut().model.messages = vec![
            message(1, "You", "修复长文件名缩进", None),
            message(1, "Error", "failed", None),
            message(2, "You", "retry", None),
            message(2, "Agent", "ok", None),
        ];
        ui.agent.new_session();
        ui.insert_active("运行工作区测试并检查长标题不遮挡状态和关闭按钮");
        ui.agent.active_mut().model.busy = true;
        ui.agent.new_session();
        ui.insert_active("draft");
        ui.agent.new_session();
        ui.agent.active_mut().model.messages = vec![
            message(1, "You", "build", None),
            message(1, "Error", "failed", None),
        ];
        ui.agent.switch(0);
        ui.activate_agent(AgentAction::SessionPicker, &client);

        let side = rect(40, 1, 33, 12);
        let paint = |ui: &mut Ui| {
            draw(ui, &Config::default(), side, side, None, "")
                .unwrap()
                .grid
        };
        let opened = paint(&mut ui);
        ui.move_picker_cursor(1);
        let grid = paint(&mut ui);
        let rows = &grid.rows[1..5];
        for (row, (marker, label)) in rows.iter().zip([
            ('●', "Done"),
            ('○', "Running"),
            ('·', "Draft"),
            ('!', "Failed"),
        ]) {
            let text: String = row.cells.iter().map(|cell| cell.c).collect();
            assert!(text.ends_with(&format!(" {label} ×  ")), "{text:?}");
            assert_eq!(row.cells[2].c, marker);
        }
        assert_eq!(rows[1].cells[4].c, '运');
        assert!(rows[1].cells[2].fg == rgb(WARNING));
        assert!(rows[3].cells[2].fg == rgb(FAILED));
        assert!(rows[0].cells[4].fg == rgb(ACCENT));
        assert!(rows[0].cells[4].bg == opened.rows[1].cells[4].bg);
        assert!(rows[0].cells[4].bg != rows[1].cells[4].bg);
        assert!(rows[0].cells[4].bg != rows[2].cells[4].bg);
        assert!(rows[1].cells[4].bg != rows[2].cells[4].bg);
    }

    #[test]
    fn session_picker_clips_and_captures_pointer_over_the_composer() {
        use crate::ui::Area;
        let (mut client, _peer) =
            crate::ui::tests::pair(&[(1, "test", crate::workspace::TabActivity::Idle)], None);
        let mut ui = Ui::new().unwrap();
        ui.toggle_agent();
        ui.agent.remote = RemoteState::Ready;
        for _ in 0..12 {
            ui.agent.new_session();
        }
        let side = rect(40, 1, 12, 6);
        let paint = |ui: &mut Ui| {
            draw(ui, &Config::default(), side, side, None, "")
                .unwrap()
                .grid
        };
        let mut pointer = |ui: &mut Ui, kind, column, row| {
            let area = ui.capture().unwrap_or(if column < side.x {
                Area::Terminal
            } else {
                Area::Agent
            });
            let pointer = Pointer {
                kind,
                modifiers: 0,
                area,
                column,
                row,
                side: Side::Left,
            };
            assert!(matches!(
                ui.pointer(&mut client, pointer).unwrap(),
                Effect::None
            ));
        };
        let click = PointerKind::Press(LEFT);
        ui.agent
            .active_mut()
            .model
            .messages
            .push(message(1, "You", "中文标题", None));
        ui.agent.active_mut().model.busy = true;
        let header = paint(&mut ui);
        assert_eq!(header.rows[0].cells[3].c, '中');
        assert!(header.rows[0].cells[1].fg == rgb(WARNING));
        assert_eq!(header.rows[0].cells[8].c, '▾');
        pointer(&mut ui, click, 45, 1);
        let list = paint(&mut ui);
        assert!(ui.capture() == Some(Area::Overlay));
        assert_eq!(list.rows[5].cells[2].c, '●');
        assert!(list.rows[5].cells[2].fg == rgb(WARNING));
        assert_eq!(list.rows[5].cells[4].c, '中');
        assert_eq!(list.rows[5].cells[6].c, '文');
        assert_eq!(list.rows[5].cells[9].c, '×');
        pointer(&mut ui, PointerKind::Wheel(2), 45, 6);
        assert_eq!(ui.agent.active().model.scroll, 0);
        paint(&mut ui);
        pointer(&mut ui, click, 45, 6);
        assert_eq!(ui.agent.current, 8);
        assert!(!ui.agent.selecting_editor);
        assert!(ui.agent.sessions[12].model.busy);

        paint(&mut ui);
        pointer(&mut ui, click, 43, 1);
        paint(&mut ui);
        pointer(&mut ui, click, 1, 3);
        assert!(!ui.agent_picker_open());
        assert!(ui.focus == Focus::Editor);
        paint(&mut ui);
        pointer(&mut ui, click, 43, 1);
        paint(&mut ui);
        pointer(&mut ui, click, 49, 4);
        assert_eq!(ui.agent.sessions.len(), 12);
        assert_eq!(ui.agent.active().id, 9);
        paint(&mut ui);
        pointer(&mut ui, click, 50, 1);
        assert_eq!(ui.agent.sessions.len(), 13);
        assert_eq!(ui.agent.active().id, 13);
        paint(&mut ui);
        pointer(&mut ui, click, 43, 1);
        let small = rect(40, 1, 12, 5);
        draw(&mut ui, &Config::default(), small, small, None, "").unwrap();
        assert!(!ui.agent_picker_open());
    }

    #[test]
    fn editor_control_navigation_recalls_prompts_and_clear_precedes_stop() {
        let path = std::env::temp_dir().join(format!("nextty-editor-{}.sock", std::process::id()));
        let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        let mut client = Client::connect(&path).unwrap();
        let (_stream, _) = listener.accept().unwrap();
        std::fs::remove_file(path).unwrap();
        let mut ui = Ui::new().unwrap();
        ui.agent.open = true;
        ui.focus = Focus::Editor;
        ui.agent
            .active_mut()
            .model
            .messages
            .push(message(1, "You", "previous", None));
        ui.agent.active_mut().composer.insert("draft").unwrap();
        ui.agent.editor = rect(0, 0, 40, 8);
        let mut press = |ui: &mut Ui, symbol, modifiers| {
            let key = crate::input::Key {
                symbol,
                modifiers,
                text: "",
            };
            ui.key(&mut client, key).unwrap();
        };
        press(&mut ui, 'h' as u32, crate::input::CONTROL);
        assert_eq!(ui.agent.active().composer.cursor, 4);
        press(&mut ui, 'l' as u32, crate::input::CONTROL);
        assert_eq!(ui.agent.active().composer.cursor, 5);
        press(&mut ui, 'k' as u32, crate::input::CONTROL);
        assert_eq!(ui.agent.active().composer.input, "previous");
        press(&mut ui, 'j' as u32, crate::input::CONTROL);
        assert_eq!(ui.agent.active().composer.input, "draft");
        press(&mut ui, keysym::RETURN, crate::input::SHIFT);
        assert_eq!(ui.agent.active().composer.input, "draft\n");
        ui.agent.active_mut().model.busy = true;
        ui.agent.active_mut().model.awaiting_input = true;
        press(&mut ui, keysym::RETURN, 0);
        assert!(ui.agent_hint().contains("draft not sent"));
        assert_eq!(ui.agent.active().composer.input, "draft\n");
        assert!(ui.agent.active().model.pending.is_empty());
        press(&mut ui, keysym::LEFT, 0);
        assert_eq!(ui.agent_hint(), "");
        press(&mut ui, 'c' as u32, crate::input::CONTROL);
        assert!(ui.agent.active().composer.input.is_empty());
        assert_eq!(ui.agent_hint(), "");
        assert!(ui.agent.active().model.busy);
        assert!(ui.agent.active().model.pending.is_empty());
        press(&mut ui, 'c' as u32, crate::input::CONTROL);
        assert!(matches!(
            ui.agent.active().model.pending.last().unwrap(),
            AgentRequest::Abort { .. }
        ));
    }

    #[test]
    fn inline_rewind_cancels_without_changing_history_or_draft() {
        let mut ui = Ui::new().unwrap();
        ui.agent.open = true;
        ui.focus = Focus::Editor;
        ui.agent.active_mut().composer = Prompt::new("untouched draft".into());
        for turn in 1..=3 {
            ui.agent
                .active_mut()
                .model
                .messages
                .push(crate::workspace::AgentMessage {
                    turn,
                    role: "You".into(),
                    text: format!("message {turn}"),
                    id: None,
                    tool: None,
                });
        }
        assert!(ui.agent_rewind_key(keysym::ESCAPE, true));
        assert!(ui.agent_rewind_key(keysym::ESCAPE, true));
        assert_eq!(ui.agent.active().rewind_turn(), Some(3));
        ui.insert_active("\njk");
        ui.agent.active_mut().layout(10);
        assert_eq!(ui.agent.active().message_text(2), "message 3\njk");
        assert_eq!(ui.agent.active().model.messages[2].text, "message 3");
        assert_eq!(ui.agent.active().composer.input, "untouched draft");
        assert_eq!(ui.agent.active().model.messages.len(), 3);
        assert!(!ui.agent.active().model.busy);
        assert!(ui.agent_rewind_key(keysym::ESCAPE, true));
        assert_eq!(ui.agent.active().rewind_turn(), None);
        assert_eq!(ui.agent.active().message_text(2), "message 3");
        assert!(ui.focus == Focus::Editor);
    }

    #[test]
    fn streamed_unicode_geometry_matches_full_layout() {
        let mut panel = AgentPanel {
            open: true,
            ..AgentPanel::default()
        };
        for text in [
            "Earlier reply\n\nkept for selection",
            "中文🙂 e\u{301} ".repeat(8).as_str(),
        ] {
            panel
                .active_mut()
                .model
                .messages
                .push(message(1, "Agent", text, None));
        }
        panel.wait_layout(12);
        let session = panel.active_mut();
        session.begin_selection(session.point(0, 0.).unwrap(), false);
        session.extend_selection(session.point(0, 7.).unwrap());
        session.end_selection();
        session.model.scroll = 3;
        let rows = |session: &AgentSession| {
            session
                .lines
                .iter()
                .map(|line| match line {
                    AgentLine::Role(message) => ('r', *message, 0..0),
                    AgentLine::ToolGroup(group) => ('g', group.start, group.clone()),
                    AgentLine::Text { message, range } => ('t', *message, range.clone()),
                    AgentLine::Blank => ('b', 0, 0..0),
                    AgentLine::Edit(index) => ('e', *index, 0..0),
                })
                .collect::<Vec<_>>()
        };
        for delta in [
            "追加",
            "e\u{301}🙂",
            "\n\n**bold",
            "**\n\nlast",
            "\r\r*",
            "*",
            "\n\n- a\n*",
            "*",
            "\n\n`a\n****",
            "`",
        ] {
            panel.active_mut().model.messages[1].text.push_str(delta);
            panel.wait_layout(12);
            let session = panel.active_mut();
            let full = crate::agent::markdown::Markdown::render(&session.model.messages[1].text);
            assert_eq!(session.message_text(1), full.text);
            let streamed = rows(session);
            let scroll = session.model.scroll;
            session.columns = 0;
            session.layout(12);
            assert_eq!(streamed, rows(session));
            assert_eq!(scroll, session.model.scroll);
            assert_eq!(session.selected_text().as_deref(), Some("Earlier"));
        }
    }

    #[test]
    fn transcript_copy_preserves_unselected_hard_line_gaps() {
        let mut session = AgentSession::default();
        session
            .model
            .messages
            .push(message(1, "You", "ab\r\ncd\n\nef", None));
        session.layout(80);
        for (from, to, expected) in [
            ((0, 0), (0, 0), None),
            ((0, 2), (1, 0), None),
            ((0, 2), (1, 1), Some("c")),
            ((0, 0), (1, 0), Some("ab")),
            ((0, 1), (1, 1), Some("b\r\nc")),
            ((1, 2), (3, 0), None),
            ((1, 1), (3, 1), Some("d\n\ne")),
        ] {
            let from = session.point(from.0, from.1 as f32).unwrap();
            let to = session.point(to.0, to.1 as f32).unwrap();
            for (anchor, head) in [(from, to), (to, from)] {
                session.begin_selection(anchor, false);
                session.extend_selection(head);
                assert_eq!(session.selected_text().as_deref(), expected);
            }
        }
    }

    #[test]
    fn transcript_selection_preserves_unicode_wraps_and_visible_tool_headers() {
        let mut panel = AgentPanel {
            open: true,
            ..AgentPanel::default()
        };
        panel.active_mut().model.messages = vec![
            message(1, "You", "a中🙂e\u{301}\nnext", None),
            message(1, "run · done", "hidden tool output", Some("tool")),
            message(1, "Agent", "answer", None),
        ];
        panel.wait_layout(6);
        let session = panel.active_mut();
        let start = session.point(0, 1.).unwrap();
        let last = session
            .lines
            .iter()
            .rposition(|line| matches!(line, AgentLine::Text { message: 2, .. }))
            .unwrap();
        let end = session.point(last, 99.).unwrap();
        session.begin_selection(start, false);
        session.extend_selection(end);
        assert_eq!(session.selection_span(0), Some((1, "中")));
        let expected = "中🙂e\u{301}\nnext\n\nrun · done\n\nanswer";
        assert_eq!(session.selected_text().as_deref(), Some(expected));
        session.end_selection();
        session.layout(12);
        assert_eq!(session.selected_text().as_deref(), Some(expected));
        session.begin_selection(end, false);
        session.extend_selection(start);
        assert_eq!(session.selected_text().as_deref(), Some(expected));
    }

    #[test]
    fn streamed_models_keep_selection_when_selected_text_is_unchanged() {
        let mut owner = AgentPanel::default();
        owner.active_mut().model.messages = vec![
            message(1, "Agent", "keep this\n\n**draft", None),
            message(1, "run · running", "running", Some("cmd")),
        ];
        let mut mirror = AgentPanel {
            open: true,
            ..AgentPanel::default()
        };
        mirror.restore_models(owner.model_snapshot()).unwrap();
        mirror.wait_layout(30);
        let session = mirror.active_mut();
        session.begin_selection(session.point(0, 0.).unwrap(), false);
        session.extend_selection(session.point(0, 4.).unwrap());
        assert_eq!(session.selected_text().as_deref(), Some("keep"));

        owner.active_mut().model.messages[0].text.push_str("**");
        owner.active_mut().model.messages[1].text = "done".into();
        mirror.restore_models(owner.model_snapshot()).unwrap();
        mirror.wait_layout(30);
        let session = mirror.active_mut();
        assert!(session.selecting());
        assert_eq!(session.selected_text().as_deref(), Some("keep"));
        session.end_selection();

        owner.active_mut().model.messages[0]
            .text
            .push_str(" and more");
        mirror.restore_models(owner.model_snapshot()).unwrap();
        mirror.wait_layout(30);
        assert_eq!(mirror.active().selected_text().as_deref(), Some("keep"));

        owner.active_mut().model.messages[0].text = "replaced".into();
        mirror.restore_models(owner.model_snapshot()).unwrap();
        assert!(mirror.active().selected_text().is_none());
        mirror.wait_layout(30);
        assert!(mirror.active().selected_text().is_none());
    }

    #[test]
    fn streaming_markdown_reformatting_clears_stale_selection_offsets() {
        let mut panel = AgentPanel {
            open: true,
            ..AgentPanel::default()
        };
        panel
            .active_mut()
            .model
            .messages
            .push(message(1, "Agent", "**中文", None));
        panel.wait_layout(20);
        let session = panel.active_mut();
        session.begin_selection(session.point(0, 2.).unwrap(), false);
        session.extend_selection(session.point(0, 4.).unwrap());
        panel.active_mut().model.messages[0].text.push_str("**");
        panel.wait_layout(20);
        assert_eq!(panel.active().message_text(0), "中文");
        assert_eq!(panel.active().selected_text(), None);
    }

    fn message(turn: u64, role: &str, text: impl Into<String>, id: Option<&str>) -> AgentMessage {
        AgentMessage {
            turn,
            role: role.into(),
            text: text.into(),
            id: id.map(Into::into),
            tool: None,
        }
    }

    fn change(
        turn: u64,
        tool_id: &str,
        added: u32,
        removed: u32,
        diff: &str,
    ) -> crate::workspace::AgentChange {
        crate::workspace::AgentChange {
            turn,
            tool_id: tool_id.into(),
            path: "/project/a.rs".into(),
            added,
            removed,
            diff: diff.into(),
            truncated: false,
        }
    }

    #[test]
    fn recorded_edits_group_by_file_and_open_single_or_grouped_diffs() {
        let path = std::env::temp_dir().join(format!("nextty-diff-{}.sock", std::process::id()));
        let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        let client = Client::connect(&path).unwrap();
        let (_stream, _) = listener.accept().unwrap();
        std::fs::remove_file(path).unwrap();
        let mut ui = Ui::new().unwrap();
        let model = &mut ui.agent.active_mut().model;
        model
            .restore_patch(&AgentModelPatch {
                changes: Some(Arc::new(vec![
                    change(1, "one", 1, 1, "-old\n+new\n"),
                    change(2, "two", 2, 0, "+second\n"),
                ])),
                ..Default::default()
            })
            .unwrap();
        model
            .restore_patch(&AgentModelPatch {
                messages: vec![
                    message(1, "edit_file · done", "text", Some("one")),
                    message(2, "edit_file · done", "text", Some("two")),
                ],
                ..Default::default()
            })
            .unwrap();
        assert_eq!(model.changed_files, vec![(0, 3, 1)]);
        let controls = ui.agent.controls();
        assert!(controls.contains(&AgentAction::ToggleChanges));
        assert!(!controls.contains(&AgentAction::ChangedFile(0)));
        assert!(controls.contains(&AgentAction::EditDiff(0)));
        assert!(controls.contains(&AgentAction::EditDiff(1)));
        assert!(!controls.contains(&AgentAction::Tool(0)));
        ui.agent.active_mut().toggle_tool(0);
        let area = rect(0, 1, 48, 20);
        draw(&mut ui, &Config::default(), area, area, None, "").unwrap();
        assert!(ui.agent.active().line_of(0).is_none());
        ui.focus = Focus::Controls;
        ui.agent.keyboard = AgentAction::EditDiff(1);
        ui.agent_tab(false);
        let action = ui.agent_key(keysym::RETURN, false, false).unwrap();
        assert!(action == AgentAction::EditDiff(0));
        assert!(ui.agent.hits.iter().any(|(_, hit)| *hit == action));
        assert!(ui.status.is_none());
        ui.activate_agent(action, &client);
        let diff = |ui: &mut Ui| {
            let grid = ui
                .diff
                .as_mut()
                .unwrap()
                .grid(rect(0, 0, 50, 15), &Config::default());
            grid.rows
                .iter()
                .map(|r| r.cells.iter().map(|c| c.c).collect::<String>())
                .collect::<Vec<_>>()
                .join("\n")
        };
        let first = diff(&mut ui);
        assert!(first.contains("-old") && !first.contains("+second"));
        ui.activate_agent(AgentAction::ChangedFile(0), &client);
        let all = diff(&mut ui);
        assert!(all.contains("-old") && all.contains("+second"));

        ui.agent
            .apply_model(AgentModelPatch {
                changes: Some(Arc::default()),
                ..Default::default()
            })
            .unwrap();
        assert!(!ui.agent.controls().contains(&AgentAction::ToggleChanges));
    }

    #[test]
    fn restoring_a_draft_keeps_text_typed_while_loading_and_recovery_prepends_failed_sends() {
        let mut panel = AgentPanel {
            remote: RemoteState::Loading,
            ..AgentPanel::default()
        };
        panel.active_mut().composer.insert("typed").unwrap();
        panel.restore_view_state(AgentDrafts {
            next_id: 1,
            complete: true,
            sessions: vec![AgentDraft {
                id: 0,
                input: "saved".into(),
                basket: Vec::new(),
            }],
        });
        assert_eq!(panel.active().composer.input, "saved\ntyped");
        assert_eq!(panel.active().composer.cursor, "saved\ntyped".len());
        assert!(panel.view_dirty);
        panel.active_mut().model.busy = true;
        assert!(panel.active_mut().recover(AgentRecovery {
            input: "failed".into(),
            ..AgentRecovery::default()
        }));
        assert_eq!(panel.active().composer.input, "failed\nsaved\ntyped");
        assert!(!panel.active().model.busy && panel.active().edited);
    }

    #[test]
    fn delayed_paste_keeps_its_conversation_and_never_targets_a_replacement_tab() {
        let mut panel = AgentPanel::default();
        let target = panel.active().id;
        panel.new_session();
        panel.insert(target, None, "captured paste").unwrap();
        assert_eq!(panel.sessions[0].composer.input, "captured paste");
        assert!(panel.active().composer.input.is_empty());
        panel.close(0);
        panel.new_session();
        assert!(panel.insert(target, None, "late paste").is_err());
        assert!(
            panel
                .sessions
                .iter()
                .all(|session| session.id != target && session.composer.input.is_empty())
        );
    }

    #[test]
    fn draft_reflows_from_the_first_edit_and_tracks_the_caret_row() {
        let mut draft = Prompt::new("ab中cd\n1234".into());
        let layout = draft.layout(3, 2, None);
        assert_eq!(layout.first, 3);
        draft.set_cursor(2, false);
        draft.key(keysym::DELETE, false);
        draft.set_cursor(draft.input.len(), false);
        draft.key(keysym::BACKSPACE, false);
        let layout = draft.layout(3, 2, None);
        assert_eq!(draft.lines, [0..3, 3..4, 5..8, 8..8]);
        assert_eq!(
            (layout.first, layout.caret_row, layout.caret_column),
            (2, 3, 0)
        );

        draft.key(keysym::LEFT, false);
        let layout = draft.layout(3, 2, Some(8));
        assert_eq!(draft.lines, [0..3, 3..4, 5..8]);
        assert_eq!(
            (layout.first, layout.caret_row, layout.caret_column),
            (1, 2, 2)
        );
        draft.layout(4, 2, None);
        assert_eq!(draft.lines, [0..4, 5..8]);
    }

    #[test]
    fn caret_inside_crlf_does_not_leave_an_extra_row() {
        let mut draft = Prompt::new("a\r\n".into());
        draft.set_cursor(2, false);
        assert_eq!(draft.layout(1, 2, None).caret_row, 2);
        draft.key(keysym::RIGHT, false);
        assert_eq!(draft.layout(1, 2, None).caret_row, 1);
        assert_eq!(draft.lines, [0..1, 3..3]);
    }

    #[test]
    fn wrapped_ranges_preserve_controls_blank_lines_and_unicode_columns() {
        for (text, expected) in [
            ("ab\tcd\r\n\nx\u{7f}y\n", vec!["ab ", "cd", "", "x y", ""]),
            ("a中b\nc\u{301}🙂d", vec!["a中", "b", "c\u{301}🙂", "d"]),
            ("\r", vec![" "]),
        ] {
            let mut lines: Vec<String> = Vec::new();
            wrap(text, 3, |range| {
                lines.push(
                    text[range]
                        .chars()
                        .map(|c| if c.is_control() { ' ' } else { c })
                        .collect(),
                );
            });
            assert_eq!(lines, expected);
        }
        wrap("", 3, |_| panic!("empty text has no rows"));
    }

    #[test]
    fn history_anchor_survives_reflow_and_collapsed_tool_append() {
        let mut session = AgentSession::default();
        session
            .model
            .messages
            .push(message(1, "You", "0123456789".repeat(50), None));
        session.layout(20);
        session.model.scroll = 10;
        let last = session.lines.len() - session.model.scroll - 1;
        let anchor = (0..=last)
            .rev()
            .find_map(|index| session.line_text(index).map(|(_, range, _)| range.start))
            .unwrap();
        session.layout(40);
        let last = session.lines.len() - session.model.scroll - 1;
        let range = session.line_text(last).unwrap().1;
        assert!(range.contains(&anchor));
        session.model.messages.push(message(
            2,
            "shell · done",
            "hidden output".repeat(500),
            Some("tool"),
        ));
        session.columns = 0;
        session.layout(40);
        let last = session.lines.len() - session.model.scroll - 1;
        assert!(session.line_text(last).unwrap().1.contains(&anchor));
    }
}
