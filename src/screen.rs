//! Visible grid snapshots shared by desktop and workspace frontends.

use crate::core::{BlockMarker, CommandBlock, Core, Flags, Mode, Point, Row, SelectionRange};
use crate::vt::{Color, CursorShape, PALETTE_SIZE, Rgb};
use serde::{Deserialize, Serialize};

/// Input and command facts advance with the screen, not with the workspace layout.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ShellState {
    pub input_generation: u64,
    pub prompt: Option<u64>,
    pub commands: Vec<CommandBlock>,
    pub blocks: Vec<BlockMarker>,
}

#[derive(Clone, Debug, Default)]
pub struct Screen {
    pub(crate) columns: usize,
    pub(crate) rows: Vec<Row>,
    pub(crate) dirty: Vec<bool>,
    pub(crate) cursor: (Point, CursorShape),
    pub(crate) mode: Mode,
    pub(crate) palette: Vec<Rgb>,
    pub(crate) selection: Option<SelectionRange>,
    pub(crate) offset: usize,
    pub(crate) history: usize,
    pub shell: ShellState,
    /// Rows that moved up since the last draw. Dirty indices refer to the shifted grid.
    pub(crate) scrolled: usize,

    pub(crate) activity: u64,
    pub(crate) output_activity: u64,
}

#[derive(Clone, Debug)]
pub struct Update<R = Row> {
    pub columns: usize,
    pub lines: usize,
    /// Lines that moved up through the live view since the previous frame; `rows` is in the
    /// new coordinates.
    pub scroll: u16,
    pub rows: Vec<(usize, R)>,
    pub cursor: (Point, CursorShape),
    pub mode: Mode,
    pub palette: Option<Box<[Rgb; PALETTE_SIZE]>>,
    pub selection: Option<SelectionRange>,
    pub offset: usize,
    pub history: usize,
    pub shell: ShellState,
}

/// What one connection last received of a pane. Row revisions only grow, and the reactor calls
/// `Core::reset_damage` after each frame, so the rows damaged since `revision` are exactly
/// those the connection lacks. A full redraw, which carries the palette again, bumps `full`.
pub(crate) struct FrameState {
    pub dirty: bool,
    full: u64,
    revision: u64,
    scrolls: u64,
}

impl FrameState {
    pub fn new(core: &Core) -> Self {
        Self {
            dirty: false,
            full: core.full_revision(),
            revision: core.revision(),
            scrolls: core.scrolls(),
        }
    }
}

impl<'a, R: From<&'a Row>> Update<R> {
    /// Everything after a resize or full redraw; else the rows damaged since `previous` and
    /// the lines that scrolled through.
    pub(crate) fn capture_since(core: &'a Core, previous: Option<&FrameState>) -> Self {
        let scrolled = previous.map_or(0, |known| core.scrolls().saturating_sub(known.scrolls));
        let full = scrolled >= core.screen_lines() as u64
            || previous.is_none_or(|known| known.full != core.full_revision());
        let rows = if !full && previous.is_some_and(|known| known.revision == core.revision()) {
            Vec::new()
        } else {
            (0..core.screen_lines())
                .map(|index| (index, core.row(index)))
                .filter(|(_, row)| full || row.revision > previous.unwrap().revision)
                .map(|(index, row)| (index, row.into()))
                .collect()
        };
        let mut update = Self::from_rows(core, rows, core.display_offset(), full);
        update.scroll = if full { 0 } else { scrolled as u16 };
        update
    }

    pub fn capture_live(core: &'a Core) -> Self {
        let rows = (0..core.screen_lines())
            .map(|index| (index, core.screen_row(index).into()))
            .collect();
        Self::from_rows(core, rows, 0, true)
    }
    fn from_rows(core: &Core, rows: Vec<(usize, R)>, offset: usize, palette: bool) -> Self {
        let palette =
            palette.then(|| Box::new(std::array::from_fn(|index| core.palette_color(index))));
        Self {
            columns: core.columns(),
            lines: core.screen_lines(),
            scroll: 0,
            rows,
            cursor: core.cursor(),
            mode: core.mode(),
            palette,
            selection: core.selection_range(),
            offset,
            history: core.history_size(),
            shell: ShellState {
                input_generation: core.input_generation(),
                prompt: core.shell_prompt(),
                commands: core.recent_command_blocks(),
                blocks: core.blocks_at_offset(offset),
            },
        }
    }
}

impl Screen {
    fn changes_activity(&self, update: &Update) -> bool {
        self.columns != update.columns
            || self.rows.len() != update.lines
            || update.scroll != 0
            || self.cursor.0 != update.cursor.0
            || (self.cursor.1 == CursorShape::Hidden) != (update.cursor.1 == CursorShape::Hidden)
            || self.mode.contains(Mode::ALT_SCREEN) != update.mode.contains(Mode::ALT_SCREEN)
            || self.offset != update.offset
            || self.history != update.history
            || update.rows.iter().any(|(index, row)| {
                let previous = &self.rows[*index];
                previous.wrapped != row.wrapped
                    || !previous
                        .characters(0..previous.used())
                        .eq(row.characters(0..row.used()))
            })
    }

    pub(crate) fn observe(&mut self, update: &Update) {
        let output = self.changes_activity(update);
        self.output_activity += u64::from(output);
        // Sampling a running command's clock isn't terminal activity.
        let state = |cmd: &CommandBlock| (cmd.id, cmd.complete, cmd.status, cmd.has_output);
        if output
            || self.shell.input_generation != update.shell.input_generation
            || self.shell.prompt != update.shell.prompt
            || self
                .shell
                .commands
                .iter()
                .map(state)
                .ne(update.shell.commands.iter().map(state))
        {
            self.activity += 1;
        }
    }

    pub(crate) fn apply(&mut self, update: Update) {
        let scroll = usize::from(update.scroll);
        if self.columns != update.columns || self.rows.len() != update.lines {
            self.rows = update.rows.into_iter().map(|(_, row)| row).collect();
            self.dirty.clear();
            self.dirty.resize(update.lines, true);
            self.columns = update.columns;
        } else {
            self.rows.rotate_left(scroll);
            self.dirty.rotate_left(scroll);
            self.scrolled += scroll;
            for (index, row) in update.rows {
                self.rows[index] = row;
                self.dirty[index] = true;
            }
        }
        if update
            .palette
            .as_deref()
            .is_some_and(|palette| self.palette != palette[..])
            || self.mode.contains(Mode::ALT_SCREEN) != update.mode.contains(Mode::ALT_SCREEN)
        {
            self.dirty.fill(true);
        } else {
            // Cached highlights moved with the rows; each frame uses its own live origin.
            let old_top = scroll as i32 - self.offset as i32;
            let new_top = -(update.offset as i32);
            let selection = self.selection != update.selection
                || old_top != new_top && self.selection.is_some();
            let blocks = self.shell.blocks != update.shell.blocks
                || old_top != new_top && !self.shell.blocks.is_empty();
            if selection || blocks {
                for (i, dirty) in self.dirty.iter_mut().enumerate().filter(|(_, d)| !**d) {
                    let old = i as i32 + old_top;
                    let new = i as i32 + new_top;
                    let selected = |range: Option<SelectionRange>, line| {
                        let range = range?;
                        let start = range.start.max(Point { line, column: 0 });
                        let end = range.end.min(Point {
                            line,
                            column: self.columns - 1,
                        });
                        (start <= end).then_some((start.column, end.column))
                    };
                    let output = |blocks: &[BlockMarker], line| {
                        output_block(blocks, line, &self.rows[i]).map(|b| (b.id, b.status))
                    };
                    *dirty = selection
                        && selected(self.selection, old) != selected(update.selection, new)
                        || blocks
                            && output(&self.shell.blocks, old) != output(&update.shell.blocks, new);
                }
            }
        }
        self.cursor = update.cursor;
        self.mode = update.mode;
        if let Some(palette) = update.palette {
            self.palette = Vec::from(palette as Box<[_]>);
        }
        self.selection = update.selection;
        self.offset = update.offset;
        self.history = update.history;
        self.shell = update.shell;
    }

    pub fn row_output(&self, row: usize) -> Option<&BlockMarker> {
        output_block(
            &self.shell.blocks,
            row as i32 - self.offset as i32,
            self.rows.get(row)?,
        )
    }
    pub fn columns(&self) -> usize {
        self.columns
    }
    pub fn screen_lines(&self) -> usize {
        self.rows.len()
    }
    pub fn row(&self, index: usize) -> &Row {
        &self.rows[index]
    }
    pub fn cursor(&self) -> (Point, CursorShape) {
        self.cursor
    }
    pub fn mode(&self) -> Mode {
        self.mode
    }
    pub fn display_offset(&self) -> usize {
        self.offset
    }
    pub fn history_size(&self) -> usize {
        self.history
    }
    pub fn selection_range(&self) -> Option<SelectionRange> {
        self.selection
    }
    pub fn dirty_rows(&self) -> impl Iterator<Item = usize> + '_ {
        self.dirty
            .iter()
            .enumerate()
            .filter_map(|(i, dirty)| dirty.then_some(i))
    }
    pub fn reset_damage(&mut self) {
        self.dirty.fill(false);
        self.scrolled = 0;
    }
    pub fn color(&self, color: Color) -> Rgb {
        match color {
            Color::Spec(rgb) => rgb,
            Color::Indexed(index) => self.palette[index as usize],
            Color::Named(name) => self.palette[name as usize],
        }
    }
}

fn output_block<'a>(blocks: &'a [BlockMarker], line: i32, row: &Row) -> Option<&'a BlockMarker> {
    blocks
        .iter()
        .find(|block| {
            let Some((start, end)) = block.output else {
                return false;
            };
            start < end
                && line >= start.line
                && (line > start.line || start.column == 0)
                && (line < end.line
                    || (line == end.line && end.column > 0 && row.used() <= end.column))
        })
        .filter(|_| {
            !row.cells
                .iter()
                .any(|cell| cell.flags.contains(Flags::PROMPT))
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::Scroll;
    use crate::core::WindowSize;
    use crate::core::tests::terminal;

    type Update = super::Update<Row>;

    impl Update {
        pub fn capture(core: &Core, full: bool) -> Self {
            let rows = (0..core.screen_lines())
                .filter(|index| full || core.dirty_rows().any(|dirty| dirty == *index))
                .map(|index| (index, core.row(index).clone()))
                .collect();
            Self::from_rows(core, rows, core.display_offset(), full)
        }
    }

    #[test]
    fn activity_compares_text_independently_of_render_damage_and_colors() {
        let (mut core, mut parser) = terminal(20, 4);
        parser.advance(&mut core, "中e\u{301}".as_bytes());
        let mut screen = Screen::default();
        let update = Update::capture_live(&core);
        assert!(screen.changes_activity(&update));
        screen.apply(update);
        assert!(screen.dirty.iter().all(|dirty| *dirty));
        let mut update = Update::capture_live(&core);
        assert!(!screen.changes_activity(&update));
        update.rows[0].1.cells[0].fg = Color::Indexed(1);
        assert!(!screen.changes_activity(&update));
        update.rows[0].1.cells[0].c = '文';
        assert!(screen.changes_activity(&update));
        screen.apply(update);
        let mut update = Update::capture_live(&core);
        update.rows[0].1.cells[0].c = '文';
        assert!(!screen.changes_activity(&update));
        update.cursor.1 = CursorShape::Hidden;
        assert!(screen.changes_activity(&update));
        let mut update = Update::capture_live(&core);
        screen.apply(update.clone());
        update.rows[0].1.extra_mut(2).underline_color = Some(Color::Indexed(1));
        assert!(!screen.changes_activity(&update));
        update.rows[0].1.extra_mut(2).zerowidth.clear();
        assert!(screen.changes_activity(&update));
        screen.rows[0].cells[2].flags.insert(Flags::HIDDEN);
        update.rows[0].1.cells[2].flags.insert(Flags::HIDDEN);
        assert!(!screen.changes_activity(&update));
    }

    #[test]
    fn observation_distinguishes_clock_input_and_output() {
        let (mut core, mut parser) = terminal(12, 2);
        parser.advance(&mut core, b"\x1b]133;A\x07\x1b]133;B\x07\x1b]133;C\x07");
        let mut screen = Screen::default();
        let mut update = Update::capture_live(&core);
        screen.apply(update.clone());
        update.shell.commands[0].elapsed_ms = Some(1000);
        screen.observe(&update);
        assert_eq!(screen.activity, 0);
        update.shell.input_generation += 1;
        screen.observe(&update);
        assert_eq!((screen.activity, screen.output_activity), (1, 0));
        update.scroll = 1;
        screen.observe(&update);
        assert_eq!(screen.output_activity, 1);
    }

    #[test]
    fn selection_damage_matches_visible_highlight_changes() {
        for columns in [1, 8] {
            let (mut core, _) = terminal(columns, 4);
            let mut initial = Screen::default();
            initial.apply(Update::capture(&core, true));
            core.reset_damage();
            let last = usize::from(columns - 1);
            let range = |(line, column), (end_line, end_column)| {
                Some(SelectionRange {
                    start: Point { line, column },
                    end: Point {
                        line: end_line,
                        column: end_column,
                    },
                })
            };
            let selections = [
                None,
                range((0, 0), (0, last)),
                range((0, last), (2, 0)),
                range((1, 0), (3, last)),
                range((-4, 0), (-2, last)),
                range((-2, last), (2, 0)),
                range((8, 0), (9, last)),
            ];
            for offset in [0, 2, 8] {
                for old in selections {
                    for new in selections {
                        let mut screen = initial.clone();
                        screen.selection = old;
                        screen.offset = offset;
                        screen.reset_damage();
                        screen.dirty[3] = true;
                        let mut update = Update::capture(&core, false);
                        update.selection = new;
                        update.offset = offset;
                        screen.apply(update);
                        for row in 0..4 {
                            let changed = (0..usize::from(columns)).any(|column| {
                                let point = Point {
                                    line: row as i32 - offset as i32,
                                    column,
                                };
                                old.is_some_and(|range| range.contains(point))
                                    != new.is_some_and(|range| range.contains(point))
                            });
                            assert_eq!(
                                screen.dirty[row],
                                changed || row == 3,
                                "{columns} columns, offset {offset}, {old:?} -> {new:?}, row {row}"
                            );
                        }
                    }
                }
            }
        }
    }

    fn state(source: &[u8]) -> Screen {
        let (mut core, mut parser) = terminal(21, 6);
        parser.advance(&mut core, source);
        let mut screen = Screen::default();
        screen.apply(Update::capture(&core, true));
        screen
    }
    #[test]
    fn capture_since_uses_only_rows_changed_for_that_client() {
        let (mut core, mut parser) = terminal(8, 3);
        let initial = FrameState::new(&core);
        core.reset_damage();
        parser.advance(&mut core, b"a");
        let update = Update::capture_since(&core, Some(&initial));
        assert_eq!(update.rows.len(), 1);
        assert_eq!(update.rows[0].0, 0);
        let current = FrameState::new(&core);
        core.reset_damage();
        assert!(Update::capture_since(&core, Some(&current)).rows.is_empty());
        parser.advance(&mut core, b"\x1b[2;1Hb");
        let update = Update::capture_since(&core, Some(&current));
        assert_eq!(update.rows.len(), 1);
        assert_eq!(update.rows[0].0, 1);
        core.resize(WindowSize {
            num_cols: 10,
            ..core.window_size()
        });
        let update = Update::capture_since(&core, Some(&current));
        assert_eq!(update.rows.len(), 3);
        assert!(update.palette.is_some());
    }

    fn lines(screen: &Screen) -> Vec<String> {
        (0..screen.screen_lines())
            .map(|row| {
                screen
                    .row(row)
                    .cells
                    .iter()
                    .map(|cell| cell.c)
                    .collect::<String>()
                    .trim_end()
                    .to_owned()
            })
            .collect()
    }

    #[test]
    fn frames_shift_the_live_view_by_the_scrolled_lines_and_keep_a_scrolled_back_view() {
        let mut core = crate::core::tests::disk_core(8, 5, 1 << 20);
        let mut parser = crate::vt::Parser::new();
        let mut screen = Screen::default();
        screen.apply(Update::capture_since(&core, None));
        let known = FrameState::new(&core);
        parser.advance(&mut core, b"one\r\ntwo\r\nthree\r\nfour\r\nfive");
        screen.apply(Update::capture_since(&core, Some(&known)));
        screen.reset_damage();
        let known = FrameState::new(&core);
        core.reset_damage();
        parser.advance(&mut core, b"\r\nsix");
        let update = Update::capture_since(&core, Some(&known));
        assert_eq!(update.scroll, 1);
        assert_eq!(
            update
                .rows
                .iter()
                .map(|(index, _)| *index)
                .collect::<Vec<_>>(),
            [4]
        );
        screen.apply(update);
        assert_eq!(lines(&screen), ["two", "three", "four", "five", "six"]);
        assert_eq!(screen.scrolled, 1);
        assert_eq!(screen.dirty, [false, false, false, false, true]);

        // Scrolled back one line, output under the view moves nothing that is shown.
        core.scroll_display(Scroll::Delta(1));
        crate::core::tests::settle(&mut core);
        screen.apply(Update::capture_since(&core, Some(&known)));
        screen.reset_damage();
        let known = FrameState::new(&core);
        core.reset_damage();
        parser.advance(&mut core, b"\r\nseven");
        let update = Update::capture_since(&core, Some(&known));
        assert_eq!((update.scroll, update.offset), (0, 2));
        assert!(update.rows.is_empty());
        screen.apply(update);
        assert_eq!(lines(&screen), ["one", "two", "three", "four", "five"]);
        assert_eq!(screen.dirty, [false; 5]);

        // Back at the live view the next line shifts again.
        core.scroll_display(Scroll::Bottom);
        screen.apply(Update::capture_since(&core, Some(&known)));
        screen.reset_damage();
        let known = FrameState::new(&core);
        core.reset_damage();
        parser.advance(&mut core, b"\r\nnine");
        let update = Update::capture_since(&core, Some(&known));
        assert_eq!(update.scroll, 1);
        screen.apply(update);
        assert_eq!(lines(&screen), ["four", "five", "six", "seven", "nine"]);
        assert_eq!(screen.scrolled, 1);
        assert_eq!(screen.dirty, [false, false, false, false, true]);
    }

    #[test]
    fn live_capture_uses_blocks_for_the_live_rows_while_the_user_reads_history() {
        let mut core = crate::core::tests::disk_core(12, 3, 1 << 20);
        let mut parser = crate::vt::Parser::new();
        for _ in 0..5 {
            parser.advance(
                &mut core,
                b"\x1b]133;A\x07p\x1b]133;B\x07cmd\r\n\x1b]133;C\x07out\x1b]133;D;0\x07\r\n",
            );
        }
        let live = Update::capture_live(&core).shell.blocks;
        core.scroll_display(Scroll::Top);
        assert_ne!(Update::capture_since(&core, None).shell.blocks, live);
        assert_eq!(Update::capture_live(&core).shell.blocks, live);
    }

    #[test]
    fn scrolling_compares_output_markers_to_the_row_that_moved() {
        let (mut core, mut parser) = terminal(8, 4);
        parser.advance(
            &mut core,
            b"\x1b]133;A\x07p\x1b]133;B\x07cmd\r\n\x1b]133;C\x07one\r\ntwo\r\nthree",
        );
        let mut screen = Screen::default();
        screen.apply(Update::capture_since(&core, None));
        assert!(screen.row_output(0).is_none());
        assert!(screen.row_output(1).is_some());
        screen.reset_damage();
        let known = FrameState::new(&core);
        core.reset_damage();
        parser.advance(&mut core, b"\r\n\x1b[H");
        screen.apply(Update::capture_since(&core, Some(&known)));
        assert_eq!(screen.scrolled, 1);
        assert!(screen.row_output(0).is_none());
        assert!(
            screen.dirty[0],
            "the old output highlight moved from row 1 to row 0"
        );
    }

    #[test]
    fn hover_covers_only_pure_output_and_half_open_rows() {
        let screen = state(b"\x1b]133;A\x07 > \x1b]133;B\x07echo\r\n\x1b]133;C\x07output\r\n\x1b]133;D;0\x07\x1b]133;A\x07 > \x1b]133;B\x07");
        assert_eq!(
            screen.shell.blocks[0].output,
            Some((Point { line: 1, column: 0 }, Point { line: 2, column: 0 }))
        );
        assert!(screen.row_output(0).is_none());
        assert!(screen.row_output(1).is_some());
        assert!(screen.row_output(2).is_none());
        let screen = state(b"\x1b]133;A\x07 > \x1b]133;B\x07echo\r\n\x1b]133;C\x07output\x1b]133;D;0\x07\x1b]133;A\x07 > \x1b]133;B\x07");
        assert!(
            screen.row_output(1).is_none(),
            "same-line prompt must stay attached to output"
        );
        let screen =
            state(b"\x1b]133;A\x07 > \x1b]133;B\x07cmd\x1b]133;C\x07output\x1b]133;D;0\x07");
        assert!(
            screen.row_output(0).is_none(),
            "output starting after command is mixed"
        );
    }
    #[test]
    fn output_damage_ignores_prompt_padding_and_unrelated_metadata() {
        let source =
            b"\x1b]133;A\x07 > \x1b]133;B\x07cmd\r\n\x1b]133;C\x07output\r\n\x1b]133;D;0\x07";
        let (mut core, mut parser) = terminal(21, 6);
        parser.advance(&mut core, source);
        let known = FrameState::new(&core);
        for prompt_column in [None, Some(0), Some(core.columns() - 1)] {
            let mut screen = state(source);
            if let Some(column) = prompt_column {
                screen.rows[1].cells[column].flags.insert(Flags::PROMPT);
            }
            screen.reset_damage();
            let mut update = Update::capture_since(&core, Some(&known));
            update.shell.commands[0].elapsed_ms = Some(1000);
            screen.apply(update.clone());
            assert_eq!(screen.dirty_rows().count(), 0);
            update.shell.blocks[0].status = Some(1);
            screen.apply(update);
            assert_eq!(screen.dirty[1], prompt_column.is_none());
        }
    }
    #[test]
    fn running_output_is_hoverable_and_alternate_screen_is_not() {
        let screen = state(b"\x1b]133;A\x07 > \x1b]133;B\x07echo\r\n\x1b]133;C\x07running");
        assert!(screen.row_output(1).is_some());
        let screen =
            state(b"\x1b]133;A\x07 > \x1b]133;B\x07echo\r\n\x1b]133;C\x07out\x1b[?1049hALT");
        assert!(screen.mode().contains(Mode::ALT_SCREEN));
        assert!(screen.row_output(0).is_none());
    }
    #[test]
    fn every_palette_change_reaches_the_screen() {
        let (mut core, mut parser) = terminal(8, 3);
        let mut screen = Screen::default();
        screen.apply(Update::capture(&core, true));
        for sequence in [
            "\x1b]4;1;#112233;17;#445566;255;#778899\x07",
            "\x1b]10;#102030;#405060;#708090\x07",
            "\x1b]104;1\x07",
            "\x1b]110\x07",
            "\x1b]4;1;#abcdef\x07\x1b]10;#123456\x07\x1bc",
        ] {
            let known = FrameState::new(&core);
            parser.advance(&mut core, sequence.as_bytes());
            let update = Update::capture_since(&core, Some(&known));
            assert!(
                update.palette.is_some(),
                "missing palette after {sequence:?}"
            );
            screen.apply(update);
            core.reset_damage();
            for index in 0..PALETTE_SIZE {
                let color = if index < 256 {
                    Color::Indexed(index as u8)
                } else {
                    Color::Named(crate::vt::NamedColor::from_index(index as u16).unwrap())
                };
                assert_eq!(screen.color(color), core.color(color), "slot {index}");
            }
        }
        let known = FrameState::new(&core);
        parser.advance(&mut core, b"\x1b]4;1;?\x07xy");
        assert!(Update::capture_since(&core, Some(&known)).palette.is_none());
    }
}
