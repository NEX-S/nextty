use crate::core::Row;
use std::collections::VecDeque;

const MATCH_LIMIT: usize = 10_000;

// Separate row IDs and columns avoid padding each coordinate pair.
#[derive(Debug, PartialEq)]
pub(crate) struct SearchMatch {
    pub start_row: u64,
    pub end_row: u64,
    pub start_column: u16,
    pub end_column: u16,
}

#[derive(Default)]
pub(crate) struct SearchResult {
    pub matches: Box<[SearchMatch]>,
    pub truncated: bool,
    pub layout: SearchLayout,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct SearchLayout {
    pub epoch: u64,
    pub alternate: bool,
}

pub(crate) struct Matcher<'a> {
    finder: memchr::memmem::Finder<'a>,
    pattern: Vec<char>,
    // KMP prefix lengths let a mismatch or an overlapping match reuse its suffix.
    prefix: Vec<usize>,
    // Physical coordinates of the prefix matched so far, across soft wraps.
    starts: VecDeque<(u64, u16)>,
    matches: VecDeque<SearchMatch>,
    truncated: bool,
}
impl<'a> Matcher<'a> {
    pub fn new(query: &'a str) -> Self {
        let pattern: Vec<_> = query.chars().collect();
        let mut prefix = vec![0; pattern.len()];
        for i in 1..pattern.len() {
            let mut n = prefix[i - 1];
            while n > 0 && pattern[n] != pattern[i] {
                n = prefix[n - 1];
            }
            prefix[i] = n + usize::from(pattern[n] == pattern[i]);
        }
        Self {
            finder: memchr::memmem::Finder::new(query.as_bytes()),
            pattern,
            prefix,
            starts: VecDeque::new(),
            matches: VecDeque::new(),
            truncated: false,
        }
    }
    fn fallback(&mut self) {
        let n = self.starts.len();
        self.starts.drain(..n - self.prefix[n - 1]);
    }
    fn character(&mut self, character: char, start: (u64, u16), end: (u64, u16)) {
        while self.pattern[self.starts.len()] != character {
            if self.starts.is_empty() {
                return;
            }
            self.fallback();
        }
        self.starts.push_back(start);
        if self.starts.len() == self.pattern.len() {
            self.matches.push_back(SearchMatch {
                start_row: self.starts[0].0,
                end_row: end.0,
                start_column: self.starts[0].1,
                end_column: end.1,
            });
            self.fallback();
            if self.matches.len() > MATCH_LIMIT {
                self.matches.pop_front();
                self.truncated = true;
            }
        }
    }
    pub fn gap(&mut self) {
        self.starts.clear();
        self.truncated = true;
    }
    pub fn row(&mut self, id: u64, row: &Row) {
        if self.pattern.is_empty() {
            return;
        }
        for (column, character) in row.characters(0..row.used()) {
            let start = (id, column as u16);
            let end = (id, (column + row.cells[column].width()) as u16);
            self.character(character, start, end);
        }
        if !row.wrapped {
            self.starts.clear();
        }
    }
    /// A row of text with one character per column.
    pub fn plain(&mut self, id: u64, text: &str, wrapped: bool) {
        if self.pattern.is_empty()
            || (!wrapped && self.starts.is_empty() && self.finder.find(text.as_bytes()).is_none())
        {
            return;
        }
        for (column, character) in text.chars().enumerate() {
            let column = column as u16;
            self.character(character, (id, column), (id, column + 1));
        }
        if !wrapped {
            self.starts.clear();
        }
    }
    pub fn finish(self, layout: SearchLayout) -> SearchResult {
        SearchResult {
            matches: Vec::from(self.matches).into_boxed_slice(),
            truncated: self.truncated,
            layout,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{Core, WindowSize};

    fn core(columns: u16, text: &[u8]) -> Core {
        let size = WindowSize {
            num_cols: columns,
            num_lines: 3,
            cell_width: 0,
            cell_height: 0,
        };
        let mut core = Core::new(size, 0xffffff, 0);
        crate::vt::Parser::new().advance(&mut core, text);
        core
    }
    /// Start and end (row, column) of every match of `query` over the first rows, numbered from 10.
    fn found(core: &Core, query: &str, rows: usize) -> Vec<((u64, u16), (u64, u16))> {
        let mut matcher = Matcher::new(query);
        for row in 0..rows {
            matcher.row(10 + row as u64, core.row(row));
        }
        let matches = matcher.finish(SearchLayout::default()).matches;
        let ends = |m: &SearchMatch| ((m.start_row, m.start_column), (m.end_row, m.end_column));
        matches.iter().map(ends).collect()
    }

    #[test]
    fn literal_matches_preserve_wide_combining_and_soft_wrapped_cell_ranges() {
        let wrapped = core(4, "中a\u{301}bc".as_bytes());
        assert_eq!(found(&wrapped, "a\u{301}bc", 2), [((10, 2), (11, 1))]);
        assert_eq!(found(&wrapped, "中", 1), [((10, 0), (10, 2))]);
        assert_eq!(found(&wrapped, "\u{301}", 1), [((10, 2), (10, 3))]);
        let overlapping = core(4, b"ababacaba");
        assert_eq!(
            found(&overlapping, "aba", 3),
            [((10, 0), (10, 3)), ((10, 2), (11, 1)), ((11, 2), (12, 1))]
        );
    }

    #[test]
    fn repeated_prefixes_reuse_the_correct_start_across_wraps_and_gaps() {
        let mut matcher = Matcher::new("ababac");
        matcher.plain(0, "abab", true);
        matcher.gap();
        matcher.plain(2, "acabab", true);
        matcher.plain(3, "ababac", false);
        let result = matcher.finish(SearchLayout::default());
        assert!(result.truncated);
        assert_eq!(result.matches.len(), 1);
        let found = &result.matches[0];
        assert_eq!((found.start_row, found.start_column), (3, 0));
        assert_eq!((found.end_row, found.end_column), (3, 6));
    }

    #[test]
    fn results_are_bounded_and_do_not_join_hard_lines_or_reveal_hidden_text() {
        let core = core(20, b"ab\r\ncd\x1b[8msecret");
        assert!(found(&core, "bc", 2).is_empty());
        assert!(found(&core, "secret", 2).is_empty());
        let mut matcher = Matcher::new("a");
        for row in 0..MATCH_LIMIT as u64 + 2 {
            matcher.row(row, core.row(0));
        }
        let result = matcher.finish(SearchLayout::default());
        assert_eq!(result.matches.len(), MATCH_LIMIT);
        assert!(result.truncated);
        assert_eq!(result.matches[0].start_row, 2);
    }
}
