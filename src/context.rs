use crate::core::{Flags, Point, SelectionRange};
use crate::screen::Screen;
use serde::{Deserialize, Serialize};

const SNAPSHOT_LIMIT: usize = 64 * 1024;

#[derive(Debug, PartialEq)]
pub(crate) struct Object {
    pub range: SelectionRange,
    pub text: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextSnapshot {
    pub text: String,
    pub incomplete: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextItem {
    pub label: String,
    pub source: String,
    pub kind: String,
    pub snapshot: ContextSnapshot,
}

/// The link, file path or IP address under `point`, if there is one.
pub(crate) fn object_at(screen: &Screen, point: Point) -> Option<Object> {
    let offset = screen.display_offset() as i32;
    let row = |line: i32| screen.rows.get(usize::try_from(line + offset).ok()?);
    let current = row(point.line)?;
    if point.column >= current.used() {
        return None;
    }
    let point = Point {
        column: current.leading_column(point.column),
        ..point
    };
    if current.cells[point.column].flags.contains(Flags::HIDDEN) {
        return None;
    }
    // An OSC 8 label can be arbitrary text, including spaces or part of a long URL.
    if let Some(target) = current.hyperlink(point.column) {
        let linked = |column| current.hyperlink(column) == Some(target);
        let mut start = point;
        let mut end = point;
        while start.column > 0 && linked(start.column - 1) {
            start.column -= 1;
        }
        while end.column + 1 < current.used() && linked(end.column + 1) {
            end.column += 1;
        }
        return Some(Object {
            range: SelectionRange { start, end },
            text: target.to_string(),
        });
    }
    // The characters of the soft-wrapped line around the point.
    let mut line = point.line;
    while row(line - 1).is_some_and(|row| row.wrapped) {
        line -= 1;
    }
    let mut cells = Vec::new();
    while let Some(current) = row(line) {
        for (column, cell) in current.cells[..current.used()].iter().enumerate() {
            if !cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
                cells.push((cell.c, Point { line, column }));
            }
        }
        if !current.wrapped {
            break;
        }
        line += 1;
    }
    let anchor = cells.iter().position(|&(_, at)| at == point)?;
    let (start, end) = object_span(&cells, anchor)?;
    let end = cells[end - 1].1;
    let wide_end = row(end.line)?.cells[end.column]
        .flags
        .contains(Flags::WIDE_CHAR);
    let range = SelectionRange {
        start: cells[start].1,
        end: Point {
            column: end.column + usize::from(wide_end),
            ..end
        },
    };
    let ContextSnapshot { text, incomplete } = snapshot(screen, Some(range));
    (!incomplete && is_object(&text)).then_some(Object { range, text })
}

/// The cells `start..end` of the quoted string or word around `anchor`, without surrounding
/// punctuation.
fn object_span(cells: &[(char, Point)], anchor: usize) -> Option<(usize, usize)> {
    let mut quote = None;
    let mut escaped = false;
    for (index, &(ch, _)) in cells.iter().enumerate() {
        if escaped {
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else if let Some((delimiter, start)) = quote {
            if ch == delimiter {
                if (start..=index).contains(&anchor) {
                    return (start + 1 < index).then_some((start + 1, index));
                }
                quote = None;
            }
        } else if matches!(ch, '\'' | '"' | '`')
            && (index == 0
                || cells[index - 1].0.is_whitespace()
                || matches!(cells[index - 1].0, '=' | '(' | '[' | '{' | ',' | ':'))
        {
            quote = Some((ch, index));
        }
    }
    let boundary = |ch: char| {
        ch.is_whitespace()
            || matches!(ch, ',' | '|' | '"' | '\'' | '`' | '<' | '>')
            || matches!(ch, '，' | '。' | '；' | '！' | '？' | '、' | '：')
            || matches!(ch, '（' | '）' | '【' | '】' | '《' | '》')
            || matches!(ch, '\u{2500}'..='\u{257f}')
    };
    if boundary(cells[anchor].0) {
        return None;
    }
    let mut start = anchor;
    let mut end = anchor + 1;
    while start > 0 && !boundary(cells[start - 1].0) {
        start -= 1;
    }
    while end < cells.len() && !boundary(cells[end].0) {
        end += 1;
    }
    // A register such as %rsp is not a path.
    if !cells[start..end].iter().any(|&(ch, _)| ch == '/')
        && let Some(register) = (start..=anchor).rfind(|&index| cells[index].0 == '%')
        && cells[register + 1..=anchor]
            .iter()
            .all(|(ch, _)| ch.is_ascii_alphanumeric())
    {
        return None;
    }
    while start < end && matches!(cells[start].0, '(' | '[' | '{' | '=') {
        start += 1;
    }
    if let Some(equal) = (start..end).find(|&index| cells[index].0 == '=')
        && equal > start
        && cells[start..equal]
            .iter()
            .all(|&(ch, _)| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-'))
    {
        if anchor > equal {
            start = equal + 1;
        } else {
            end = equal;
        }
    }
    while end > start && matches!(cells[end - 1].0, '.' | ';') {
        end -= 1;
    }
    for (open, close) in [('(', ')'), ('[', ']'), ('{', '}')] {
        let mut balance = cells[start..end].iter().fold(0i32, |balance, &(ch, _)| {
            balance + i32::from(ch == open) - i32::from(ch == close)
        });
        while end > start && balance < 0 && cells[end - 1].0 == close {
            end -= 1;
            balance += 1;
        }
    }
    (start..end).contains(&anchor).then_some((start, end))
}

fn is_object(text: &str) -> bool {
    ["https://", "http://", "ssh://", "file://"]
        .iter()
        .any(|prefix| text.starts_with(prefix))
        || text.parse::<std::net::Ipv4Addr>().is_ok()
        || text.parse::<std::net::SocketAddrV4>().is_ok()
        || is_path(text)
}

fn is_path(text: &str) -> bool {
    text.len() > 1 && text.contains('/') && !matches!(text, "/*" | "*/")
        || text.rsplit_once(':').is_some_and(|(path, line)| {
            path.contains('.') && !line.is_empty() && line.bytes().all(|c| c.is_ascii_digit())
        })
}

pub(crate) fn snapshot(screen: &Screen, range: Option<SelectionRange>) -> ContextSnapshot {
    let mut result = ContextSnapshot::default();
    if screen.rows.is_empty() {
        return result;
    }
    let first = -(screen.display_offset() as i32);
    let last = first + screen.screen_lines() as i32 - 1;
    let range = range.unwrap_or(SelectionRange {
        start: Point {
            line: first,
            column: 0,
        },
        end: Point {
            line: last,
            column: screen.columns().saturating_sub(1),
        },
    });
    result.incomplete = range.start.line < first || range.end.line > last;
    let last_line = range.end.line.min(last);
    for line in range.start.line.max(first)..=last_line {
        let row = &screen.rows[(line - first) as usize];
        let from = if line == range.start.line {
            range.start.column
        } else {
            0
        };
        let to = if line == range.end.line {
            range.end.column + 1
        } else {
            row.used()
        };
        for ch in row
            .text(from, to, false)
            .chain((line < last_line && !row.wrapped).then_some('\n'))
        {
            if result.text.len() + ch.len_utf8() > SNAPSHOT_LIMIT {
                result.incomplete = true;
                return result;
            }
            result.text.push(ch);
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{Core, WindowSize};
    use crate::screen::Update;

    fn screen(columns: u16, lines: u16, text: &str) -> (Core, Screen) {
        let mut core = Core::new(
            WindowSize {
                num_cols: columns,
                num_lines: lines,
                cell_width: 0,
                cell_height: 0,
            },
            0xffffff,
            0,
        );
        crate::vt::Parser::new().advance(&mut core, text.as_bytes());
        let mut screen = Screen::default();
        screen.apply(Update::capture(&core, true));
        (core, screen)
    }

    fn assert_hover_range(screen: &Screen, text: &str, expected: &str) -> std::ops::Range<usize> {
        let start = text[..text.find(expected).unwrap()].chars().count();
        let end = start + expected.chars().count();
        for column in start..end {
            let object = object_at(screen, Point { line: 0, column })
                .unwrap_or_else(|| panic!("{text}, column {column}"));
            assert_eq!(object.text, expected);
            assert_eq!((object.range.start.line, object.range.end.line), (0, 0));
            assert_eq!(
                (object.range.start.column, object.range.end.column),
                (start, end - 1)
            );
        }
        start..end
    }

    #[test]
    fn explicit_links_take_precedence_over_labels_and_hard_line_breaks() {
        let url = "https://host/a;b?x=1&y=2";
        let text = format!(
            "\x1b[?1049h\x1b]8;id=a;{url}\x07https://host\x1b]8;;\x07\r\n\
             \x1b]8;id=b;{url}\x07/a;b?x=1&y=2\x1b]8;;\x07\r\n\
             \x1b]8;;{url}\x1b\\点\x1b[m here\x1b]8;;\x1b\\ done"
        );
        let (_, screen) = screen(12, 4, &text);
        for (line, column) in [(0, 7), (1, 8), (2, 1), (2, 2), (2, 6)] {
            let link = object_at(&screen, Point { line, column }).unwrap();
            assert_eq!(link.text, url);
        }
        assert!(object_at(&screen, Point { line: 2, column: 9 }).is_none());
        assert_eq!(
            snapshot(&screen, None).text,
            "https://host\n/a;b?x=1&y=2\n点 here done\n"
        );
    }

    #[test]
    fn hyperlink_overwrites_do_not_leave_an_old_target() {
        let (_, screen) = screen(
            40,
            2,
            concat!(
                "\x1b]8;;file:///tmp/a%20b.rs\x07main.rs\x1b]8;;\x07",
                "\x1b[3G!\x1b[6G\x1b[K",
                "\r\n\x1b]8;;javascript:invalid\x07plain\x1b]8;;\x07"
            ),
        );
        let link = object_at(&screen, Point::default()).unwrap();
        assert_eq!(link.text, "file:///tmp/a%20b.rs");
        assert_eq!(link.range.end.column, 1);
        for (line, column) in [(0, 2), (0, 5), (1, 1)] {
            assert!(object_at(&screen, Point { line, column }).is_none());
        }
    }

    #[test]
    fn hover_highlights_only_links_paths_and_ip() {
        for text in [
            "https://example.test/a_(b)",
            "http://host/path",
            "ssh://user@host",
            "file:///tmp/x",
            "src/main.rs",
            "/home/nex/vuln.c:18:7",
            "192.168.1.1",
            "10.0.0.1:8080",
            "255.255.255.255",
        ] {
            let (_, screen) = screen(120, 3, text);
            assert_hover_range(&screen, text, text);
        }
        for text in [
            "RAX",
            "0x7fffffffdc40",
            "%rsp",
            "$0x20",
            "main+42",
            "puts@plt",
            "movq",
            "call",
            "这是一段中文",
            "256.1.1.1",
            "1.2.3",
            "hello",
            "'这是一段中文'",
            "\"中文 payload\"",
            "'中文.rs'",
        ] {
            let (_, screen) = screen(120, 3, text);
            for column in 0..screen.rows[0].used() {
                assert!(
                    object_at(&screen, Point { line: 0, column }).is_none(),
                    "{text}, column {column}"
                );
            }
        }
    }

    #[test]
    fn hover_excludes_assignments_and_surrounding_punctuation() {
        for (text, expected) in [
            ("file=src/main.rs", "src/main.rs"),
            ("../xxx/references/*.md", "../xxx/references/*.md"),
            ("at (main.rs:12:3).", "main.rs:12:3"),
            (
                "url=https://host/a_(b)?x=1&y=2;",
                "https://host/a_(b)?x=1&y=2",
            ),
            ("see https://host/path。", "https://host/path"),
            ("┌─/tmp/hover.c────────┐", "/tmp/hover.c"),
            ("docs/tutorial.md（现在只写了", "docs/tutorial.md"),
            (
                "docs/captcha-training-survey.md。它说明字符数字验证码",
                "docs/captcha-training-survey.md",
            ),
        ] {
            let (_, screen) = screen(80, 3, text);
            let range = assert_hover_range(&screen, text, expected);
            for column in (0..screen.rows[0].used()).filter(|column| !range.contains(column)) {
                let object = object_at(&screen, Point { line: 0, column });
                assert!(object.is_none(), "{text}, column {column}: {object:?}");
            }
        }
        let (_, screen) = screen(80, 3, "21K / 256K");
        assert!(object_at(&screen, Point { line: 0, column: 4 }).is_none());
    }

    #[test]
    fn quoted_objects_unwrap_to_their_inner_value() {
        for (text, expected) in [
            ("'src/中文/main.rs'", "src/中文/main.rs"),
            ("\"192.168.1.1\"", "192.168.1.1"),
            ("\"https://host/path\"", "https://host/path"),
        ] {
            let (_, s) = screen(80, 3, text);
            let object = object_at(&s, Point { line: 0, column: 1 }).unwrap();
            assert_eq!(object.text, expected);
            assert_eq!(object.range.start.column, 1);
        }
    }

    #[test]
    fn quoted_wrapped_path_uses_the_inner_cells_even_at_both_margins() {
        let (_, screen) = screen(4, 3, "   'a/中'");
        let object = object_at(&screen, Point { line: 1, column: 3 }).unwrap();
        assert_eq!(object.text, "a/中");
        assert_eq!(object.range.start, Point { line: 1, column: 0 });
        assert_eq!(object.range.end, Point { line: 1, column: 3 });
    }

    #[test]
    fn wrapped_object_and_clipped_selection_keep_display_offset_and_unicode() {
        let (_, mut screen) = screen(10, 3, "'中\u{301}文/payload'\r\nlast");
        screen.offset = 1;
        let object = object_at(
            &screen,
            Point {
                line: -1,
                column: 3,
            },
        )
        .unwrap();
        assert_eq!(object.text, "中\u{301}文/payload");
        assert_eq!(object.range.start.line, -1);
        let selected = snapshot(
            &screen,
            Some(SelectionRange {
                start: Point {
                    line: -8,
                    column: 0,
                },
                end: Point { line: 1, column: 9 },
            }),
        );
        assert!(selected.incomplete);
        assert!(selected.text.starts_with("'中\u{301}文/payload'"));
    }

    #[test]
    fn wide_object_spacer_and_hidden_cells_preserve_visible_text() {
        let (_, screen) = screen(20, 3, "'中/a' \x1b[8m中a\x1b[0m end");
        let object = object_at(&screen, Point { line: 0, column: 2 }).unwrap();
        assert_eq!(object.text, "中/a");
        assert_eq!(snapshot(&screen, None).text, "'中/a'     end\n\n");
        assert!(object_at(&screen, Point { line: 0, column: 8 }).is_none());
    }

    #[test]
    fn snapshot_limit_includes_empty_line_separators() {
        let text = format!("{}\r\n", "a".repeat(1023)).repeat(64);
        let (_, screen) = screen(1024, 66, &text);
        let snapshot = snapshot(&screen, None);
        assert_eq!(snapshot.text.len(), SNAPSHOT_LIMIT);
        assert!(snapshot.incomplete);
    }
}
