use crate::core::{Cell, Flags, Row};
use crate::vt::{Color, Rgb};
use crate::width::{fit_label, scalar_width};
use crate::workspace::Rect;
use std::io::{self, Write};

pub(crate) const BACKGROUND: u32 = 0x202020;
pub(crate) const CHROME: u32 = 0x191919;
pub(crate) const BORDER: u32 = 0x303030;
pub(crate) const INK: u32 = 0xcccccc;
pub(crate) const MUTED: u32 = 0x969696;
pub(crate) const SELECTED: u32 = 0x303830;
pub(crate) const HOVER: u32 = 0x343434;
pub(crate) const ACCENT: u32 = 0xb5d2a2;
pub(crate) const WARNING: u32 = 0xfe9b30;
pub(crate) const DANGER: u32 = 0xe87575;
pub(crate) const FAILED: u32 = 0xef5350;
/// The hover highlight of a command's output.
pub(crate) const BLOCK_HOVER: u32 = 0x262626;

/// Weights of the foreground mixed into the background for receding text, gentle fills and
/// popup backgrounds.
pub(crate) const MIX_MUTED: u32 = 176;
pub(crate) const MIX_SOFT: u32 = 24;
pub(crate) const MIX_POPUP: u32 = 9;

pub(crate) fn mix_color(foreground: u32, background: u32, weight: u32) -> u32 {
    [0, 8, 16].into_iter().fold(0, |rgb, shift| {
        rgb | ((((foreground >> shift & 255) * weight
            + (background >> shift & 255) * (255 - weight))
            / 255)
            << shift)
    })
}

pub(crate) fn expand_icon(expanded: bool) -> &'static str {
    if expanded { "" } else { "" }
}

/// Whether the theme's text is dark, which flips its accent colors.
pub(crate) fn dark_text(foreground: u32) -> bool {
    (foreground >> 16 & 255) + (foreground >> 8 & 255) + (foreground & 255) < 384
}

pub(crate) fn diff_colors(foreground: u32) -> (u32, u32) {
    if dark_text(foreground) {
        (0x35552a, 0xa32e36)
    } else {
        (ACCENT, DANGER)
    }
}

pub(crate) fn rect(x: u16, y: u16, cols: u16, rows: u16) -> Rect {
    Rect { x, y, cols, rows }
}

pub(crate) fn popup_close(area: Rect) -> Rect {
    rect(area.x + area.cols.saturating_sub(5), area.y + 1, 3, 1)
}

pub(crate) fn popup_body(area: Rect) -> Rect {
    rect(
        area.x + 2,
        area.y + 3,
        area.cols.saturating_sub(4),
        area.rows.saturating_sub(5),
    )
}

pub(crate) struct Grid {
    pub rect: Rect,
    pub rows: Vec<Row>,
    pub flags: Flags,
    /// Empty on full redraws.
    pub damage: Vec<bool>,
}

pub(crate) struct TextRun<'a> {
    pub x: u16,
    pub y: u16,
    pub columns: u16,
    pub text: &'a str,
    pub foreground: u32,
    pub background: u32,
    pub flags: Flags,
    pub underline_color: Option<u32>,
}

pub(crate) fn rgb(color: u32) -> Color {
    Color::Spec(Rgb::from_packed(color))
}

fn packed(color: Color) -> u32 {
    let Color::Spec(color) = color else {
        unreachable!()
    };
    color.packed()
}

/// Colors and attributes in one SGR; at most 15 parameters, within what every host accepts.
fn sgr(output: &mut Vec<u8>, foreground: u32, background: u32, flags: Flags) -> io::Result<()> {
    output.extend_from_slice(b"\x1b[0");
    for (flag, code) in [
        (Flags::BOLD, ";1"),
        (Flags::DIM, ";2"),
        (Flags::ITALIC, ";3"),
        (Flags::STRIKEOUT, ";9"),
    ] {
        if flags.contains(flag) {
            output.extend_from_slice(code.as_bytes());
        }
    }
    let (f, b) = (Rgb::from_packed(foreground), Rgb::from_packed(background));
    write!(
        output,
        ";38;2;{};{};{};48;2;{};{};{}m",
        f.r, f.g, f.b, b.r, b.g, b.b
    )
}

impl Grid {
    pub fn new(rect: Rect, foreground: u32, background: u32) -> Self {
        let blank = Cell {
            fg: rgb(foreground),
            bg: rgb(background),
            ..Cell::default()
        };
        Self {
            rect,
            rows: (0..rect.rows)
                .map(|_| Row::new(usize::from(rect.cols), blank))
                .collect(),
            flags: Flags::default(),
            damage: Vec::new(),
        }
    }

    pub fn border(&mut self, color: u32) {
        let Some(first) = self.rows.first().and_then(|row| row.cells.first()) else {
            return;
        };
        let edge = Cell {
            c: '─',
            fg: rgb(color),
            ..*first
        };
        let bottom = self.rows.len() - 1;
        for (index, row) in self.rows.iter_mut().enumerate() {
            if index == 0 || index == bottom {
                row.cells.fill(edge);
            }
            let (left, right) = if index == bottom {
                ('╰', '╯')
            } else if index == 0 {
                ('╭', '╮')
            } else {
                ('│', '│')
            };
            let (first, rest) = row.cells.split_first_mut().unwrap();
            *first = Cell { c: left, ..edge };
            if let Some(last) = rest.last_mut() {
                *last = Cell { c: right, ..edge };
            }
            row.used = row.cells.len();
        }
    }

    pub fn popup(rect: Rect, foreground: u32, background: u32, title: &str) -> Self {
        let background = mix_color(foreground, background, MIX_POPUP);
        let muted = mix_color(foreground, background, MIX_MUTED);
        let mut grid = Self::new(rect, foreground, background);
        grid.border(mix_color(foreground, background, 64));
        let close = popup_close(rect);
        let columns = close.x.saturating_sub(rect.x + 3);
        grid.text(
            rect.x + 2,
            rect.y + 1,
            columns,
            &crate::width::fit_middle(title, columns),
            foreground,
            background,
        );
        grid.text(close.x, close.y, close.cols, " × ", muted, background);
        grid
    }

    /// Clears a recycled grid in place, reallocating only when its size changed.
    pub fn reset(&mut self, rect: Rect, foreground: u32, background: u32) {
        if (self.rect.cols, self.rect.rows) != (rect.cols, rect.rows) {
            *self = Self::new(rect, foreground, background);
            return;
        }
        let blank = Cell {
            fg: rgb(foreground),
            bg: rgb(background),
            ..Cell::default()
        };
        self.rect = rect;
        self.damage.clear();
        self.flags = Flags::default();
        for row in &mut self.rows {
            row.cells.fill(blank);
            row.wrapped = false;
            row.used = 0;
            row.extras.clear();
        }
    }

    pub fn put_row(&mut self, x: u16, y: u16, source: &Row, columns: usize) {
        if !self.rect.contains(x, y) {
            return;
        }
        let row = &mut self.rows[usize::from(y - self.rect.y)];
        let start = usize::from(x - self.rect.x);
        let end = (start + columns.min(source.cells.len())).min(row.cells.len());
        if start >= end {
            return;
        }
        // An overlay can cut a wide glyph at either edge.
        let left = row.leading_column(start);
        if left < start {
            row.cells[left].c = ' ';
            row.cells[left].flags.remove(Flags::WIDE_CHAR);
        }
        if let Some(cell) = row.cells.get_mut(end) {
            cell.flags.remove(Flags::WIDE_CHAR_SPACER);
        }
        row.cells[start..end].copy_from_slice(&source.cells[..end - start]);
        // Both sets of combining marks and underline colors are already in column order.
        let first = row.extras.partition_point(|(column, _)| *column < left);
        let last = row.extras.partition_point(|(column, _)| *column < end);
        let count = source
            .extras()
            .partition_point(|(column, _)| *column < end - start);
        row.extras.splice(
            first..last,
            source.extras()[..count]
                .iter()
                .map(|(column, extra)| (start + column, extra.clone())),
        );
        row.wrapped = false;
        row.used = row.used.max(end);
    }

    pub fn blit(&mut self, source: &Self) {
        for (index, row) in source.rows.iter().enumerate() {
            self.put_row(
                source.rect.x,
                source.rect.y + index as u16,
                row,
                row.cells.len(),
            );
        }
    }

    pub fn text(
        &mut self,
        x: u16,
        y: u16,
        columns: u16,
        text: &str,
        foreground: u32,
        background: u32,
    ) {
        if y < self.rect.y || y >= self.rect.y + self.rect.rows || x >= self.rect.x + self.rect.cols
        {
            return;
        }
        let row = &mut self.rows[usize::from(y - self.rect.y)];
        let start = usize::from(x.saturating_sub(self.rect.x));
        let end = (start + usize::from(columns)).min(row.cells.len());
        if start == end {
            return;
        }
        let blank = Cell {
            c: ' ',
            fg: rgb(foreground),
            bg: rgb(background),
            flags: self.flags,
        };
        let left = row.leading_column(start);
        if left < start {
            row.cells[left] = blank;
        }
        if end < row.cells.len() && row.cells[end - 1].flags.contains(Flags::WIDE_CHAR) {
            row.cells[end] = blank;
        }
        row.clear_extras(left, end);
        let text = fit_label(text, (end - start) as u16);
        let mut column = start;
        for c in text.chars() {
            let width = usize::from(scalar_width(c));
            if width == 0 {
                if column > start {
                    let previous = row.leading_column(column - 1);
                    row.extra_mut(previous).zerowidth.push(c);
                }
                continue;
            }
            row.cells[column] = Cell { c, ..blank };
            if width == 2 {
                row.cells[column].flags.insert(Flags::WIDE_CHAR);
                row.cells[column + 1] = blank.wide_spacer();
            }
            column += width;
        }
        row.cells[column..end].fill(blank);
        row.used = row.used.max(end);
    }

    pub fn recolor(&mut self, rect: Rect, background: u32) {
        let background = rgb(background);
        let start = usize::from(rect.x.saturating_sub(self.rect.x).min(self.rect.cols));
        let end = usize::from(
            (rect.x + rect.cols)
                .saturating_sub(self.rect.x)
                .min(self.rect.cols),
        );
        for y in rect.y.max(self.rect.y)..(rect.y + rect.rows).min(self.rect.y + self.rect.rows) {
            let row = &mut self.rows[usize::from(y - self.rect.y)];
            for cell in &mut row.cells[start..end] {
                cell.bg = background;
            }
        }
    }

    pub fn for_each_run<E>(
        &self,
        previous: Option<&Self>,
        trim: bool,
        mut emit: impl FnMut(TextRun<'_>) -> Result<(), E>,
    ) -> Result<(), E> {
        let mut text = String::new();
        let previous = previous.filter(|grid| grid.rect == self.rect);
        for (index, row) in self.rows.iter().enumerate() {
            if !self.damage.is_empty() && !self.damage[index] {
                continue;
            }
            let mut columns = if trim { row.used } else { row.cells.len() };
            let mut first = 0;
            if let Some(old) = previous.map(|grid| &grid.rows[index])
                && row.extras() == old.extras()
            {
                let cells = &row.cells[..columns];
                let Some(last) = cells.iter().zip(&old.cells).rposition(|(a, b)| a != b) else {
                    continue;
                };
                columns = (last + row.cells[last].width()).min(columns);
                // Keep short runs intact, but skip long prefixes such as a sidebar.
                let prefix = cells[..last]
                    .iter()
                    .zip(&old.cells)
                    .take_while(|(a, b)| a == b)
                    .count();
                if prefix >= 16 {
                    first = row.leading_column(prefix);
                }
            }
            text.reserve((columns - first).saturating_sub(text.len()));
            let mut cells = row.cells_with_extras(first..columns).peekable();
            while let Some(&(start, cell, extra)) = cells.peek() {
                let style = cell.flags - (Flags::WIDE_CHAR | Flags::WIDE_CHAR_SPACER);
                let underline_color = if style.contains(Flags::UNDERLINE) {
                    extra.and_then(|extra| extra.underline_color)
                } else {
                    None
                };
                text.clear();
                while let Some((_, next, extra)) = cells.next_if(|(_, next, extra)| {
                    next.fg == cell.fg
                        && next.bg == cell.bg
                        && next.flags - (Flags::WIDE_CHAR | Flags::WIDE_CHAR_SPACER) == style
                        && (!style.contains(Flags::UNDERLINE)
                            || extra.and_then(|extra| extra.underline_color) == underline_color)
                }) {
                    if !next.flags.contains(Flags::WIDE_CHAR_SPACER) {
                        text.push(next.c);
                        if let Some(extra) = extra {
                            text.extend(extra.zerowidth.iter());
                        }
                    }
                }
                let end = cells.peek().map_or(columns, |(column, _, _)| *column);
                emit(TextRun {
                    x: self.rect.x + start as u16,
                    y: self.rect.y + index as u16,
                    columns: (end - start) as u16,
                    text: &text,
                    foreground: packed(cell.fg),
                    background: packed(cell.bg),
                    flags: style,
                    underline_color: underline_color.map(packed),
                })?;
            }
        }
        Ok(())
    }

    /// Writes the rows that differ from `previous`, ending each at its last used cell.
    pub fn ansi(&self, output: &mut Vec<u8>, previous: Option<&Self>) -> io::Result<()> {
        let mut cursor = None;
        let mut style = None;
        self.for_each_run::<io::Error>(previous, true, |run| {
            if cursor != Some((run.x, run.y)) {
                write!(output, "\x1b[{};{}H", run.y + 1, run.x + 1)?;
            }
            cursor = Some((run.x + run.columns, run.y));
            let next_style = (
                run.foreground,
                run.background,
                run.flags,
                run.underline_color,
            );
            if style != Some(next_style) {
                style = Some(next_style);
                sgr(output, run.foreground, run.background, run.flags)?;
                if run.flags.contains(Flags::UNDERLINE) {
                    let color = Rgb::from_packed(run.underline_color.unwrap_or(run.foreground));
                    write!(output, "\x1b[4;58;2;{};{};{}m", color.r, color.g, color.b)?;
                }
            }
            output.extend_from_slice(run.text.as_bytes());
            Ok(())
        })?;
        for (index, row) in self.rows.iter().enumerate() {
            if !self.damage.is_empty() && !self.damage[index] {
                continue;
            }
            if row.used < row.cells.len()
                && previous.is_none_or(|old| {
                    old.rect != self.rect
                        || old.rows[index].used > row.used
                        || old.rows[index].cells[row.used].bg != row.cells[row.used].bg
                })
            {
                let blank = row.cells[row.used];
                write!(
                    output,
                    "\x1b[{};{}H",
                    self.rect.y + index as u16 + 1,
                    self.rect.x + row.used as u16 + 1
                )?;
                sgr(output, packed(blank.fg), packed(blank.bg), Flags::default())?;
                output.extend_from_slice(b"\x1b[K");
            }
        }
        output.extend_from_slice(b"\x1b[0m");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{Core, WindowSize};

    #[test]
    fn overlay_keeps_both_borders_aligned_over_wide_text() {
        let base = "a\u{301}中\u{301}文测z\u{300}";
        let label = "│o\u{302}k│";
        let expected = "a\u{301} │o\u{302}k│ z\u{300}";
        let mut frame = Grid::new(rect(0, 0, 8, 1), INK, BACKGROUND);
        frame.text(0, 0, 8, base, INK, BACKGROUND);
        let mut overlay = Grid::new(rect(2, 0, 4, 1), INK, CHROME);
        overlay.text(2, 0, 4, label, INK, CHROME);
        frame.blit(&overlay);
        let rendered = |grid: &Grid| {
            grid.rows[0]
                .characters(0..8)
                .map(|(_, c)| c)
                .collect::<String>()
        };
        assert_eq!(rendered(&frame), expected);
        frame.text(0, 0, 8, base, INK, BACKGROUND);
        frame.text(2, 0, 4, label, INK, CHROME);
        assert_eq!(rendered(&frame), expected);
    }

    #[test]
    fn ansi_preserves_styles_and_wide_cells_across_the_right_margin() {
        let mut grid = Grid::new(rect(0, 0, 8, 3), 0xcccccc, 0x202020);
        grid.text(0, 0, 8, "ab中cdef", 0xcccccc, 0x202020);
        grid.text(0, 1, 8, "12345678", 0xcccccc, 0x202020);
        grid.flags = Flags::BOLD;
        grid.text(0, 2, 2, "xy", 0xb5d2a2, 0x303030);
        grid.flags = Flags::UNDERLINE | Flags::ITALIC;
        grid.text(2, 2, 2, "中", 0xb5d2a2, 0x303030);
        grid.text(4, 2, 2, "uv", 0xb5d2a2, 0x303030);
        for column in 2..6 {
            grid.rows[2].extra_mut(column).underline_color =
                Some(rgb(if column < 4 { 0x123456 } else { 0x654321 }));
        }
        let mut bytes = Vec::new();
        grid.ansi(&mut bytes, None).unwrap();
        let mut core = Core::new(
            WindowSize {
                num_cols: 8,
                num_lines: 3,
                cell_width: 0,
                cell_height: 0,
            },
            0xcccccc,
            0x202020,
        );
        crate::vt::Parser::new().advance(&mut core, &bytes);
        for (y, row) in grid.rows.iter().enumerate() {
            for (x, cell) in row.cells.iter().enumerate().take(row.used) {
                if !cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
                    assert_eq!(core.row(y).cells[x], *cell, "cell ({x}, {y})");
                    if let Some(color) = row.extra(x).and_then(|extra| extra.underline_color) {
                        assert_eq!(core.row(y).extra(x).unwrap().underline_color, Some(color));
                    }
                }
            }
        }
    }
}
