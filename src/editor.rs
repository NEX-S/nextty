use crate::{input::keysym, width::scalar_width};
use nextty_agent_core::files::{replace, version};
use std::{io, path::Path};

pub(crate) struct Document {
    lines: Vec<String>,
    newline: &'static str,
    base: String,
    dirty: bool,
    pub disk_changed: bool,
    row: usize,
    byte: usize,
    preferred_column: Option<usize>,
}

fn width(c: char) -> usize {
    match c {
        '\t' => 4,
        c if c.is_control() => 1,
        c => usize::from(scalar_width(c)),
    }
}

pub(crate) fn line_width(line: &str) -> usize {
    line.chars().map(width).sum()
}

pub(crate) fn line_view(line: &str, left: usize, columns: usize) -> String {
    let mut out = String::new();
    let mut start = 0;
    for c in line.chars() {
        let end = start + width(c);
        if start >= left + columns {
            break;
        }
        if end > left || (start >= left && start == end) {
            if c == '\t' || start < left || end > left + columns {
                out.extend(std::iter::repeat_n(
                    ' ',
                    end.min(left + columns) - start.max(left),
                ));
            } else {
                out.push(if c.is_control() { '�' } else { c });
            }
        }
        start = end;
    }
    out
}

impl Document {
    pub fn new(text: &str) -> Self {
        // Normalize a uniformly CRLF file in memory. For a mixed file leave every original
        // carriage return in place, so editing one line never rewrites its neighbours.
        let crlf =
            text.contains("\r\n") && text.matches("\r\n").count() == text.matches('\n').count();
        Self {
            lines: text
                .split(if crlf { "\r\n" } else { "\n" })
                .map(str::to_owned)
                .collect(),
            newline: if crlf { "\r\n" } else { "\n" },
            base: version(text.as_bytes()),
            dirty: false,
            disk_changed: false,
            row: 0,
            byte: 0,
            preferred_column: None,
        }
    }

    pub fn lines(&self) -> &[String] {
        &self.lines
    }

    pub fn dirty(&self) -> bool {
        self.dirty
    }

    pub fn cursor(&self) -> (usize, usize) {
        (self.row, line_width(&self.lines[self.row][..self.byte]))
    }

    pub fn place(&mut self, row: usize, column: usize) {
        self.preferred_column = None;
        self.row = row.min(self.lines.len() - 1);
        let line = &self.lines[self.row];
        let mut end = 0;
        self.byte = line
            .char_indices()
            .find(|&(_, c)| {
                end += width(c);
                end > column
            })
            .map_or(line.len(), |(i, _)| i);
    }

    pub fn insert(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        self.dirty = true;
        self.preferred_column = None;
        if !text.contains(['\r', '\n']) {
            self.lines[self.row].insert_str(self.byte, text);
            self.byte += text.len();
            return;
        }
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        let mut lines = text.split('\n');
        let tail = self.lines[self.row].split_off(self.byte);
        self.lines[self.row].push_str(lines.next().unwrap());
        let count = lines.clone().count();
        self.lines
            .splice(self.row + 1..self.row + 1, lines.map(str::to_owned));
        self.row += count;
        self.byte = self.lines[self.row].len();
        self.lines[self.row].push_str(&tail);
    }

    pub fn key(&mut self, symbol: u32, page_rows: usize) {
        use keysym::*;
        let row = self.row;
        let end = self.lines[row].len();
        if matches!(symbol, UP | DOWN | PAGE_UP | PAGE_DOWN) {
            let step = if matches!(symbol, PAGE_UP | PAGE_DOWN) {
                page_rows.max(1)
            } else {
                1
            };
            let target = if matches!(symbol, UP | PAGE_UP) {
                row.saturating_sub(step)
            } else {
                row + step
            };
            let column = self.preferred_column.unwrap_or_else(|| self.cursor().1);
            self.place(target, column);
            self.preferred_column = Some(column);
            return;
        }
        self.preferred_column = None;
        match symbol {
            HOME => self.byte = 0,
            END => self.byte = end,
            LEFT if self.byte > 0 => self.byte = self.lines[row].floor_char_boundary(self.byte - 1),
            LEFT if row > 0 => {
                self.row -= 1;
                self.byte = self.lines[self.row].len();
            }
            RIGHT if self.byte < end => {
                self.byte = self.lines[row].ceil_char_boundary(self.byte + 1)
            }
            RIGHT if row + 1 < self.lines.len() => {
                self.row += 1;
                self.byte = 0;
            }
            BACKSPACE if self.byte > 0 => {
                let prev = self.lines[row].floor_char_boundary(self.byte - 1);
                self.lines[row].replace_range(prev..self.byte, "");
                self.byte = prev;
                self.dirty = true;
            }
            BACKSPACE if row > 0 => {
                self.row -= 1;
                self.byte = self.lines[self.row].len();
                let tail = self.lines.remove(row);
                self.lines[self.row].push_str(&tail);
                self.dirty = true;
            }
            DELETE if self.byte < end => {
                self.lines[row].remove(self.byte);
                self.dirty = true;
            }
            DELETE if row + 1 < self.lines.len() => {
                let tail = self.lines.remove(row + 1);
                self.lines[row].push_str(&tail);
                self.dirty = true;
            }
            RETURN | KP_ENTER => self.insert("\n"),
            TAB => self.insert("\t"),
            _ => (),
        }
    }

    pub fn save(&mut self, path: &Path) -> io::Result<()> {
        if self.dirty {
            self.base =
                replace(path, &self.base, &self.lines.join(self.newline)).map_err(|error| {
                    if error
                        .downcast_ref::<io::Error>()
                        .is_some_and(|e| e.kind() == io::ErrorKind::AlreadyExists)
                    {
                        self.disk_changed = true;
                    }
                    io::Error::other(error)
                })?;
            self.dirty = false;
            self.disk_changed = false;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::tests::Fixture;
    use std::fs;

    #[test]
    fn multiline_edit_keeps_crlf_and_refuses_a_concurrent_agent_write() {
        let fixture = Fixture::new();
        let path = fixture.file("file.txt");
        let initial = "中\tab\r\nend\r\n";
        fs::write(&path, initial).unwrap();
        let mut doc = Document::new(initial);
        doc.place(0, 6);
        doc.insert("文\nx");
        doc.key(keysym::DELETE, 10);
        doc.save(&path).unwrap();
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "中\t文\r\nxb\r\nend\r\n"
        );
        doc.insert("!");
        fs::write(&path, "external edit").unwrap();
        assert!(doc.save(&path).is_err());
        assert!(doc.dirty());
        assert_eq!(fs::read_to_string(path).unwrap(), "external edit");
        assert_eq!(line_view("中\t文", 1, 7), "     文");
    }
}
