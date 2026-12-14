//! Shared asynchronous file navigation for terminal front ends.

use crate::ui::TextField;
use crate::width::{fit_middle, text_width};
use crate::worker::Worker;
use std::borrow::Cow;
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::{self, Read};
use std::os::fd::RawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

const SEARCH_LIMIT: usize = 200;
const PREVIEW_BYTE_LIMIT: usize = 256 * 1024;
const PREVIEW_LINE_LIMIT: usize = 4096;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FileFocus {
    List,
    Preview,
}

pub struct FileEntry {
    pub path: PathBuf,
    pub is_dir: bool,
    shared_tail: usize,
}

impl FileEntry {
    pub fn display_name(&self) -> Cow<'_, str> {
        self.path
            .file_name()
            .unwrap_or(self.path.as_os_str())
            .to_string_lossy()
    }

    fn short_name(&self, width: u16) -> String {
        let name = self.display_name();
        if !self.is_dir
            && let Some((stem, ext)) = name.rsplit_once('.')
            && !stem.is_empty()
            && text_width(ext) + 1 < usize::from(width)
        {
            let stem = fit_middle(stem, width - text_width(ext) as u16 - 1);
            return format!("{stem}.{ext}");
        }
        fit_middle(&name, width).into_owned()
    }
}

pub struct FileNav {
    directory: PathBuf,
    expanded: HashSet<PathBuf>,
    pub(crate) query: Option<TextField>,
    pub(crate) scan: Scan,
    selection: usize,
    scroll: usize,
    /// The id of the newest scan; older ones stop and their results are dropped.
    scan_generation: Arc<AtomicU64>,
    scans: Worker<(u64, ScanRequest), (u64, Scan, bool)>,
    scan_pending: bool,
    restore_selection: Option<PathBuf>,
    directory_selection: HashMap<PathBuf, PathBuf>,
    focus: FileFocus,
    pub(crate) preview_path: Option<PathBuf>,
    pub(crate) preview: Preview,
    pub(crate) preview_scroll: usize,
    pub(crate) preview_left: usize,
    drafts: HashMap<PathBuf, crate::editor::Document>,
    previews: Option<Worker<(u64, PathBuf), (u64, Preview)>>,
    pub(crate) preview_generation: u64,
    pub(crate) preview_pending: bool,
}

#[derive(Default)]
pub(crate) struct Preview {
    pub lines: Vec<String>,
    pub doc: Option<crate::editor::Document>,
    pub error: Option<io::Error>,
    pub truncated: bool,
}

impl Preview {
    pub fn rows(&self) -> &[String] {
        self.doc.as_ref().map_or(&self.lines, |doc| doc.lines())
    }

    fn message(text: &str) -> Self {
        Self {
            lines: vec![text.into()],
            ..Self::default()
        }
    }
}

enum ScanRequest {
    Browse(PathBuf, HashSet<PathBuf>),
    Search(PathBuf, String),
}

#[derive(Default)]
pub(crate) struct Scan {
    pub entries: Vec<FileEntry>,
    pub error: Option<io::Error>,
}

impl FileNav {
    pub fn new(directory: PathBuf) -> io::Result<Self> {
        let wakeup = Arc::new(crate::sys::new()?);
        let scan_generation = Arc::new(AtomicU64::new(0));
        let current = Arc::clone(&scan_generation);
        let scans = Worker::new("nextty-files", wakeup, move |(id, request), publish| {
            let cancelled = || current.load(Ordering::Relaxed) != id;
            let scan = match request {
                ScanRequest::Browse(directory, expanded) => {
                    let mut scan = Scan::default();
                    browse(&directory, &expanded, &cancelled, &mut scan);
                    scan
                }
                ScanRequest::Search(directory, query) => {
                    search(&directory, &query, &cancelled, &|partial| {
                        publish((id, partial, false))
                    })
                }
            };
            publish((id, scan, true));
        })?;
        let mut nav = Self {
            directory: PathBuf::new(),
            expanded: HashSet::new(),
            query: None,
            scan: Scan::default(),
            selection: 0,
            scroll: 0,
            scan_generation,
            scans,
            scan_pending: false,
            restore_selection: None,
            directory_selection: HashMap::new(),
            focus: FileFocus::List,
            preview_path: None,
            preview: Preview::default(),
            preview_scroll: 0,
            preview_left: 0,
            drafts: HashMap::new(),
            previews: None,
            preview_generation: 0,
            preview_pending: false,
        };
        nav.set_directory(directory)?;
        Ok(nav)
    }

    pub fn directory(&self) -> &Path {
        &self.directory
    }

    pub fn fd(&self) -> RawFd {
        self.scans.fd()
    }

    pub fn is_search(&self) -> bool {
        self.query.is_some()
    }

    pub fn selection(&self) -> usize {
        self.selection
    }

    pub fn follow_selection(&mut self, rows: usize) -> usize {
        let rows = rows.max(1);
        let margin = ((rows - 1) / 2).min(2);
        let lowest = (self.selection + margin + 1).saturating_sub(rows);
        let highest = self.selection.saturating_sub(margin);
        let last = self.scan.entries.len().saturating_sub(rows);
        self.scroll = self.scroll.clamp(lowest, highest).min(last);
        self.scroll
    }

    pub fn selected(&self) -> Option<&FileEntry> {
        self.scan.entries.get(self.selection)
    }

    /// Whether a directory load, recursive search or preview is still running.
    pub fn searching(&self) -> bool {
        self.scan_pending || self.preview_pending
    }

    pub fn focus(&self) -> FileFocus {
        self.focus
    }

    pub fn focus_preview(&mut self) -> io::Result<()> {
        if self.selected().is_some_and(|entry| !entry.is_dir) {
            if self.previews.is_none() {
                let wake = self.scans.notification.clone();
                self.previews = Some(Worker::new(
                    "nextty-preview",
                    wake,
                    |(id, path): (u64, PathBuf), publish| {
                        let preview = read_preview(&path).unwrap_or_else(|error| Preview {
                            error: Some(error),
                            ..Preview::default()
                        });
                        publish((id, preview));
                    },
                )?);
            }
            let path = self.selected().unwrap().path.clone();
            if self.preview_path.as_ref() == Some(&path)
                && self.preview.doc.as_ref().is_some_and(|d| d.dirty())
            {
                self.focus_document();
                return Ok(());
            }
            self.close_preview();
            self.focus_document();
            self.preview_scroll = 0;
            self.preview_left = 0;
            if let Some(doc) = self.drafts.remove(&path) {
                self.preview.doc = Some(doc);
            } else {
                self.preview_pending = true;
                self.previews
                    .as_ref()
                    .unwrap()
                    .submit((self.preview_generation, path.clone()));
            }
            self.preview_path = Some(path);
        }
        Ok(())
    }

    pub fn focus_list(&mut self) {
        self.focus = FileFocus::List;
    }

    pub fn focus_document(&mut self) {
        self.focus = FileFocus::Preview;
    }

    pub fn has_unsaved(&self) -> bool {
        !self.drafts.is_empty() || self.preview.doc.as_ref().is_some_and(|doc| doc.dirty())
    }

    pub fn unsaved_paths(&self) -> Vec<PathBuf> {
        let mut paths: Vec<_> = self.drafts.keys().cloned().collect();
        paths.sort();
        if self.preview.doc.as_ref().is_some_and(|d| d.dirty()) {
            paths.insert(0, self.preview_path.clone().unwrap());
        }
        paths
    }

    pub fn show_draft(&mut self, path: PathBuf) {
        if self.preview_path.as_ref() != Some(&path) {
            self.close_preview();
            self.preview.doc = self.drafts.remove(&path);
            self.preview_path = Some(path);
            self.preview_scroll = 0;
            self.preview_left = 0;
        }
        self.focus_document();
    }

    pub fn save_drafts(&mut self) -> io::Result<()> {
        for path in self.unsaved_paths() {
            self.show_draft(path.clone());
            self.preview.doc.as_mut().unwrap().save(&path)?;
        }
        Ok(())
    }

    pub fn close_preview(&mut self) {
        self.preview_generation += 1;
        self.focus_list();
        if let (Some(path), Some(doc)) = (self.preview_path.take(), self.preview.doc.take())
            && doc.dirty()
        {
            self.drafts.insert(path, doc);
        }
        self.preview = Preview::default();
        self.preview_pending = false;
    }

    pub fn move_selection(&mut self, delta: isize) {
        self.selection = self
            .selection
            .saturating_add_signed(delta)
            .min(self.scan.entries.len().saturating_sub(1));
        self.restore_selection = None;
    }

    pub(crate) fn scroll(&mut self, delta: isize, visible_rows: usize) {
        match self.focus {
            FileFocus::List => self.move_selection(delta),
            FileFocus::Preview => self.scroll_preview(delta, visible_rows),
        }
    }

    pub(crate) fn scroll_preview(&mut self, delta: isize, visible_rows: usize) {
        self.preview_scroll = self.preview_scroll.saturating_add_signed(delta).min(
            self.preview
                .rows()
                .len()
                .saturating_sub(visible_rows.max(1)),
        );
    }

    pub fn follow_cursor(&mut self, rows: usize, cols: usize) {
        if let Some(doc) = &self.preview.doc {
            let (row, col) = doc.cursor();
            self.preview_scroll = self
                .preview_scroll
                .clamp(row.saturating_sub(rows.saturating_sub(1)), row);
            self.preview_left = self
                .preview_left
                .clamp(col.saturating_sub(cols.saturating_sub(1)), col);
        }
    }

    /// Applies `edit` to the query, starting a search if there is none, and rescans on change.
    fn edit_query(&mut self, edit: impl FnOnce(&mut TextField) -> bool) {
        let starting = self.query.is_none();
        if starting {
            self.remember_selection();
        }
        if edit(self.query.get_or_insert_default()) || starting {
            self.restore_selection = None;
            self.request_scan();
        }
    }

    pub fn start_search(&mut self) {
        self.edit_query(|query| !std::mem::take(query).text.is_empty());
    }

    pub(crate) fn insert_query(&mut self, text: &str) {
        self.focus_list();
        self.edit_query(|query| query.insert(text));
    }

    pub(crate) fn key_query(&mut self, symbol: u32, control: bool) {
        self.edit_query(|query| query.key(symbol, control));
    }

    pub fn stop_search(&mut self) {
        self.query = None;
        self.restore_selection = self.directory_selection.get(&self.directory).cloned();
        self.request_scan();
    }

    pub fn set_directory(&mut self, directory: PathBuf) -> io::Result<()> {
        self.remember_selection();
        self.close_preview();
        self.directory = std::path::absolute(directory)?;
        self.query = None;
        self.expanded.clear();
        self.restore_selection = self.directory_selection.get(&self.directory).cloned();
        self.request_scan();
        Ok(())
    }

    /// Collapses the selected directory, else selects its parent entry, else lists the parent directory.
    pub fn parent(&mut self) {
        if let Some(path) = self.selected().map(|entry| entry.path.clone()) {
            if self.expanded.remove(&path) {
                self.restore_selection = Some(path);
                self.request_scan();
                return;
            }
            let parent = path.parent();
            if let Some(index) = self
                .scan
                .entries
                .iter()
                .position(|entry| Some(entry.path.as_path()) == parent)
            {
                self.selection = index;
                return;
            }
        }
        let Some(parent) = self.directory.parent().map(Path::to_path_buf) else {
            return;
        };
        self.restore_selection = Some(std::mem::replace(&mut self.directory, parent));
        self.expanded.clear();
        self.request_scan();
    }

    /// Expands the selected directory or, when it is expanded, moves into it.
    pub fn enter_selected(&mut self) -> bool {
        let Some(path) = self
            .selected()
            .filter(|entry| entry.is_dir)
            .map(|entry| entry.path.clone())
        else {
            return false;
        };
        if self.expanded.contains(&path) {
            if self
                .scan
                .entries
                .get(self.selection + 1)
                .is_some_and(|entry| entry.path.parent() == Some(path.as_path()))
            {
                self.move_selection(1);
            }
        } else {
            // Every visible directory has its ancestors expanded already.
            self.expanded.insert(path.clone());
            self.restore_selection = Some(path);
            self.request_scan();
        }
        true
    }

    pub fn entry_label(&self, entry: &FileEntry, width: u16) -> String {
        let relative = entry.path.strip_prefix(&self.directory).unwrap();
        if self.is_search() {
            let path = relative.to_string_lossy();
            if text_width(&path) <= usize::from(width) {
                return path.into_owned();
            }
            if let Some(dir) = relative.iter().rev().nth(entry.shared_tail) {
                let separator = if entry.shared_tail > 1 { "/…/" } else { "/" };
                let budget = width.saturating_sub(text_width(separator) as u16);
                let folder = dir.to_string_lossy();
                let folder = fit_middle(&folder, budget / 2);
                let name = entry.short_name(budget - text_width(&folder) as u16);
                return format!("{folder}{separator}{name}");
            }
            return entry.short_name(width);
        }
        let marker = if !entry.is_dir {
            ""
        } else if self.expanded.contains(&entry.path) {
            "\u{f078} "
        } else {
            "\u{f054} "
        };
        let available = width.saturating_sub(text_width(marker) as u16);
        let name = entry.short_name(available);
        let depth = relative.components().count() - usize::from(entry.is_dir);
        let indent = (2 * depth).min(usize::from(available).saturating_sub(text_width(&name)));
        format!("{:indent$}{marker}{name}", "")
    }

    /// Takes finished scans and previews; whether anything changed.
    pub fn poll(&mut self) -> io::Result<bool> {
        // Drained before taking results, so a result published meanwhile wakes again.
        crate::sys::consume_notification(self.fd())?;
        let mut changed = false;
        if let Some((id, scan, complete)) = self.scans.take()
            && id == self.scan_generation.load(Ordering::Relaxed)
        {
            let selected = self
                .restore_selection
                .as_deref()
                .or_else(|| self.selected().map(|entry| entry.path.as_path()));
            self.selection = selected
                .and_then(|path| scan.entries.iter().position(|entry| entry.path == path))
                .unwrap_or_else(|| self.selection.min(scan.entries.len().saturating_sub(1)));
            self.scan = scan;
            if complete {
                self.restore_selection = None;
                self.scan_pending = false;
            }
            changed = true;
        }
        if let Some((id, preview)) = self.previews.as_mut().and_then(Worker::take)
            && id == self.preview_generation
            && self.preview_pending
        {
            self.preview = preview;
            self.preview_pending = false;
            changed = true;
        }
        Ok(changed)
    }

    fn remember_selection(&mut self) {
        if !self.is_search()
            && let Some(entry) = self.scan.entries.get(self.selection)
        {
            let path = entry.path.clone();
            self.directory_selection
                .insert(self.directory.clone(), path);
        }
    }

    fn request_scan(&mut self) {
        self.scan = Scan::default();
        self.selection = 0;
        self.focus = FileFocus::List;
        self.scan_pending = true;
        let request = match &self.query {
            Some(query) => ScanRequest::Search(self.directory.clone(), query.text.clone()),
            None => ScanRequest::Browse(self.directory.clone(), self.expanded.clone()),
        };
        let id = self.scan_generation.fetch_add(1, Ordering::Relaxed) + 1;
        self.scans.submit((id, request));
    }
}

impl Drop for FileNav {
    fn drop(&mut self) {
        self.scan_generation.fetch_add(1, Ordering::Relaxed);
    }
}

fn read_preview(path: &Path) -> io::Result<Preview> {
    // NONBLOCK keeps a FIFO from blocking the open.
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Ok(Preview::message("Special file; preview unavailable"));
    }
    let mut bytes = Vec::new();
    file.by_ref()
        .take(PREVIEW_BYTE_LIMIT as u64 + 1)
        .read_to_end(&mut bytes)?;
    let truncated = bytes.len() > PREVIEW_BYTE_LIMIT;
    bytes.truncate(PREVIEW_BYTE_LIMIT);
    let text = match std::str::from_utf8(&bytes) {
        Ok(text) => Some(text),
        // The byte limit may cut a character in half.
        Err(error) if truncated && error.error_len().is_none() => {
            std::str::from_utf8(&bytes[..error.valid_up_to()]).ok()
        }
        _ => None,
    };
    let Some(text) = text.filter(|text| !text.contains('\0')) else {
        return Ok(Preview::message(
            "Binary or non-UTF-8 file; preview unavailable",
        ));
    };
    if !truncated && text.split('\n').nth(PREVIEW_LINE_LIMIT).is_none() {
        return Ok(Preview {
            doc: Some(crate::editor::Document::new(text)),
            ..Preview::default()
        });
    }
    let lines = text
        .split_terminator('\n')
        .take(PREVIEW_LINE_LIMIT)
        .map(|line| escape_controls(line.strip_suffix('\r').unwrap_or(line)))
        .collect();
    Ok(Preview {
        lines,
        truncated: true,
        error: None,
        doc: None,
    })
}

fn escape_controls(line: &str) -> String {
    let mut result = String::with_capacity(line.len());
    for ch in line.chars() {
        match ch {
            '\t' => result.push_str("    "),
            ch if ch.is_control() => result.extend(ch.escape_unicode()),
            ch => result.push(ch),
        }
    }
    result
}

/// The value of `result`, or None after keeping its error unless an earlier one was kept.
fn keep_error<T>(result: io::Result<T>, error: &mut Option<io::Error>) -> Option<T> {
    result.map_err(|e| error.get_or_insert(e)).ok()
}

/// An entry's path, whether it is a directory (following symlinks) and whether it is a symlink.
/// Unreadable entries are skipped or, for a dangling symlink, listed as files.
fn entry_info(
    entry: io::Result<fs::DirEntry>,
    error: &mut Option<io::Error>,
) -> Option<(PathBuf, bool, bool)> {
    let entry = entry.and_then(|entry| Ok((entry.path(), entry.file_type()?)));
    let (path, kind) = keep_error(entry, error)?;
    let is_dir = if kind.is_symlink() {
        keep_error(fs::metadata(&path), error).is_some_and(|metadata| metadata.is_dir())
    } else {
        kind.is_dir()
    };
    Some((path, is_dir, kind.is_symlink()))
}

/// Lists `directory` with the subdirectories in `expanded` listed in place below their parent.
fn browse(
    directory: &Path,
    expanded: &HashSet<PathBuf>,
    cancelled: &dyn Fn() -> bool,
    scan: &mut Scan,
) {
    let Some(listing) = keep_error(fs::read_dir(directory), &mut scan.error) else {
        return;
    };
    let mut entries = Vec::new();
    for entry in listing {
        if cancelled() {
            return;
        }
        if let Some((path, is_dir, _)) = entry_info(entry, &mut scan.error) {
            entries.push(FileEntry {
                path,
                is_dir,
                shared_tail: 0,
            });
        }
    }
    entries.sort_unstable_by(|a, b| {
        (!a.is_dir, a.path.as_os_str()).cmp(&(!b.is_dir, b.path.as_os_str()))
    });
    for entry in entries {
        let children = (entry.is_dir && expanded.contains(&entry.path)).then(|| entry.path.clone());
        scan.entries.push(entry);
        if let Some(children) = children {
            browse(&children, expanded, cancelled, scan);
        }
    }
}

fn search_results(matches: Vec<(Reverse<i64>, PathBuf)>, error: Option<io::Error>) -> Scan {
    let mut entries: Vec<_> = matches
        .into_iter()
        .map(|(_, path)| FileEntry {
            path,
            is_dir: false,
            shared_tail: 1,
        })
        .collect();
    // In reverse-component order a path shares its longest suffix with a neighbour.
    // Find the distinguishing folder once per batch without disturbing match order.
    let mut order: Vec<_> = (0..entries.len()).collect();
    order.sort_unstable_by(|&a, &b| {
        entries[a]
            .path
            .iter()
            .rev()
            .cmp(entries[b].path.iter().rev())
    });
    for &[a, b] in order.array_windows() {
        let shared = entries[a]
            .path
            .iter()
            .rev()
            .zip(entries[b].path.iter().rev())
            .take_while(|(x, y)| x == y)
            .count();
        entries[a].shared_tail = entries[a].shared_tail.max(shared);
        entries[b].shared_tail = entries[b].shared_tail.max(shared);
    }
    Scan { entries, error }
}

/// Fuzzy-matches the paths of all files below `directory`, best first. Directory links are not followed.
fn search(
    directory: &Path,
    query: &str,
    cancelled: &dyn Fn() -> bool,
    publish: &dyn Fn(Scan),
) -> Scan {
    let pattern: Vec<char> = query.to_lowercase().chars().collect();
    let mut error = None;
    let mut matches: Vec<(Reverse<i64>, PathBuf)> = Vec::new();
    let mut directories = vec![directory.to_path_buf()];
    let mut last_update = Instant::now();
    let mut dirty = false;
    while let Some(current) = directories.pop() {
        let Some(listing) = keep_error(fs::read_dir(current), &mut error) else {
            continue;
        };
        for entry in listing {
            if cancelled() {
                return Scan::default();
            }
            let Some((path, is_dir, symlink)) = entry_info(entry, &mut error) else {
                continue;
            };
            if is_dir {
                if !symlink {
                    directories.push(path);
                }
                continue;
            }
            let relative = path.strip_prefix(directory).unwrap().to_string_lossy();
            if let Some(score) = fuzzy_score(&pattern, &relative) {
                let candidate = (Reverse(score), path);
                if matches.len() < SEARCH_LIMIT || candidate < matches[SEARCH_LIMIT - 1] {
                    let position = matches.partition_point(|current| *current < candidate);
                    matches.insert(position, candidate);
                    matches.truncate(SEARCH_LIMIT);
                    dirty = true;
                }
            }
            if dirty && last_update.elapsed() >= Duration::from_millis(40) {
                publish(search_results(matches.clone(), None));
                dirty = false;
                last_update = Instant::now();
            }
        }
    }
    search_results(matches, error)
}

/// Matches the lowercase `pattern` characters in order, scoring early, word-start and
/// consecutive matches higher and longer candidates lower.
fn fuzzy_score(pattern: &[char], candidate: &str) -> Option<i64> {
    let candidate = candidate.to_lowercase();
    let mut needle = pattern;
    let mut score = 0;
    let mut previous_match = None;
    let mut previous = '/';
    for (index, ch) in candidate.chars().enumerate() {
        let Some((&wanted, rest)) = needle.split_first() else {
            break;
        };
        if wanted == ch {
            needle = rest;
            score += 32 - index as i64;
            if matches!(previous, '/' | '_' | '-' | '.' | ' ') {
                score += 24;
            }
            if previous_match.is_some_and(|previous| previous + 1 == index) {
                score += 16;
            }
            previous_match = Some(index);
        }
        previous = ch;
    }
    needle
        .is_empty()
        .then(|| score - candidate.chars().count() as i64)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::ffi::OsString;
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    use std::os::unix::fs::symlink;
    use std::sync::atomic::AtomicUsize;

    /// A directory that tests fill with empty files and that is removed when dropped.
    pub(crate) struct Fixture(pub PathBuf);

    impl Fixture {
        pub fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let name = format!("target/runtime-files/test-{}-{id}", std::process::id());
            let path = std::env::current_dir().unwrap().join(name);
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        pub fn file(&self, name: impl AsRef<Path>) -> PathBuf {
            let path = self.0.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, []).unwrap();
            path
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    fn set_query(nav: &mut FileNav, query: &str) {
        nav.edit_query(|field| {
            *field = TextField::default();
            field.insert(query);
            true
        });
    }

    /// Waits for the running scan and preview.
    pub(crate) fn finish(nav: &mut FileNav) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while nav.searching() {
            assert!(Instant::now() < deadline, "file scan did not finish");
            crate::sys::poll(&mut [crate::sys::watch(nav.fd(), libc::POLLIN)], 5000).unwrap();
            nav.poll().unwrap();
        }
    }

    #[test]
    fn tree_lists_directories_first_and_expands_and_collapses_in_place() {
        let fixture = Fixture::new();
        let first = fixture.file("z-dir/a-child");
        let child = fixture.file("z-dir/z-child");
        fixture.file("a-file");
        let raw = OsString::from_vec(b"z-\xff-file".to_vec());
        let raw_path = fixture.file(Path::new(&raw));
        symlink(fixture.0.join("z-dir"), fixture.0.join("a-link")).unwrap();
        let mut nav = FileNav::new(fixture.0.clone()).unwrap();
        finish(&mut nav);
        assert!(nav.scan.error.is_none());
        let names: Vec<_> = nav.scan.entries.iter().map(|e| e.display_name()).collect();
        assert_eq!(names[..3], ["a-link", "z-dir", "a-file"]);
        assert_eq!(nav.scan.entries[3].path, raw_path);
        nav.move_selection(1);
        assert!(nav.enter_selected());
        finish(&mut nav);
        assert_eq!(nav.scan.entries.len(), 6);
        assert!(
            nav.entry_label(&nav.scan.entries[3], 20)
                .starts_with("    ")
        );
        assert_eq!(nav.entry_label(&nav.scan.entries[3], 7), "z-child");
        assert!(nav.enter_selected());
        assert_eq!(nav.selected().unwrap().path, first);
        nav.move_selection(1);
        assert_eq!(nav.selected().unwrap().path, child);
        nav.parent();
        assert_eq!(nav.selected().unwrap().path, fixture.0.join("z-dir"));
        nav.parent();
        finish(&mut nav);
        assert_eq!(nav.scan.entries.len(), 4);
        assert_eq!(nav.selected().unwrap().path, fixture.0.join("z-dir"));
    }

    #[test]
    fn narrow_search_keeps_the_differing_directory_and_extension() {
        let fixture = Fixture::new();
        for directory in ["client", "服务", "worker"] {
            fixture.file(format!("src/api/{directory}/shared/connection_manager.rs"));
        }
        let mut nav = FileNav::new(fixture.0.clone()).unwrap();
        set_query(&mut nav, "connection");
        finish(&mut nav);
        let labels: Vec<_> = nav
            .scan
            .entries
            .iter()
            .map(|entry| nav.entry_label(entry, 24))
            .collect();
        for directory in ["client", "服务", "worker"] {
            assert!(labels.iter().any(|label| label.starts_with(directory)
                && label.ends_with(".rs")
                && text_width(label) <= 24));
        }
    }

    #[test]
    fn recursive_fuzzy_search_skips_directory_links_and_stopping_restores_the_selection() {
        let fixture = Fixture::new();
        let match_path = fixture.file("src/中文_file.rs");
        let other = fixture.file("other.txt");
        symlink(&fixture.0, fixture.0.join("src/loop")).unwrap();
        let mut nav = FileNav::new(fixture.0.clone()).unwrap();
        finish(&mut nav);
        nav.move_selection(1);
        set_query(&mut nav, "S中F.R");
        finish(&mut nav);
        assert!(nav.scan.error.is_none());
        assert_eq!(nav.scan.entries.len(), 1);
        assert_eq!(nav.scan.entries[0].path, match_path);
        nav.stop_search();
        finish(&mut nav);
        assert_eq!(nav.selected().unwrap().path, other);
    }

    #[test]
    fn rapid_query_changes_only_publish_the_latest_search() {
        let fixture = Fixture::new();
        for index in 0..250 {
            fixture.file(format!("nested/{index:03}-old.rs"));
        }
        let wanted = fixture.file("last-needle");
        let mut nav = FileNav::new(fixture.0.clone()).unwrap();
        for index in 0..100 {
            set_query(&mut nav, &format!("old-{index}"));
        }
        set_query(&mut nav, "lastneedle");
        finish(&mut nav);
        assert!(nav.scan.error.is_none());
        assert_eq!(nav.scan.entries.len(), 1);
        assert_eq!(nav.scan.entries[0].path, wanted);
    }

    #[test]
    fn recursive_results_are_bounded_and_sorted_by_fuzzy_quality() {
        let fixture = Fixture::new();
        for index in 0..(SEARCH_LIMIT + 20) {
            fixture.file(format!("long/path/{index:03}-needle-suffix.txt"));
        }
        let best = fixture.file("needle");
        let mut nav = FileNav::new(fixture.0.clone()).unwrap();
        set_query(&mut nav, "needle");
        finish(&mut nav);
        assert!(nav.scan.error.is_none());
        assert_eq!(nav.scan.entries.len(), SEARCH_LIMIT);
        assert_eq!(nav.scan.entries[0].path, best);
        for (i, entry) in nav.scan.entries[1..].iter().enumerate() {
            assert_eq!(entry.display_name(), format!("{i:03}-needle-suffix.txt"));
        }
    }

    #[test]
    fn preview_is_bounded_by_bytes_and_lines_and_escapes_terminal_controls() {
        let fixture = Fixture::new();
        let path = fixture.file("preview");
        fs::write(&path, "\t你好\u{85}\x1b[31m\r\nline\n").unwrap();
        let preview = read_preview(&path).unwrap();
        assert_eq!(preview.rows(), ["\t你好\u{85}\x1b[31m\r", "line", ""]);
        assert!(!preview.truncated);
        let many_lines = "line\n".repeat(PREVIEW_LINE_LIMIT + 1);
        fs::write(&path, many_lines).unwrap();
        let preview = read_preview(&path).unwrap();
        assert_eq!(preview.lines.len(), PREVIEW_LINE_LIMIT);
        assert!(preview.truncated);
        let bytes = format!("{}你好", "a".repeat(PREVIEW_BYTE_LIMIT - 1));
        fs::write(&path, bytes).unwrap();
        let preview = read_preview(&path).unwrap();
        assert_eq!(preview.lines[0].len(), PREVIEW_BYTE_LIMIT - 1);
        assert!(preview.truncated);
    }

    #[test]
    fn fifo_and_binary_previews_are_explicit_and_do_not_block() {
        let fixture = Fixture::new();
        let fifo = fixture.0.join("a-fifo");
        let c_path = std::ffi::CString::new(fifo.as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) }, 0);
        let binary = fixture.file("b-binary");
        fs::write(&binary, b"ELF\0\xff").unwrap();
        let mut nav = FileNav::new(fixture.0.clone()).unwrap();
        finish(&mut nav);
        assert_eq!(nav.selected().unwrap().path, fifo);
        nav.focus_preview().unwrap();
        finish(&mut nav);
        assert_eq!(nav.preview.lines, ["Special file; preview unavailable"]);
        nav.move_selection(1);
        nav.focus_preview().unwrap();
        finish(&mut nav);
        assert_eq!(
            nav.preview.lines,
            ["Binary or non-UTF-8 file; preview unavailable"]
        );
    }

    #[test]
    fn reopening_a_file_waits_for_the_new_read_even_if_the_old_result_is_ready() {
        let fixture = Fixture::new();
        let path = fixture.file("note.txt");
        fs::write(&path, "before").unwrap();
        let mut nav = FileNav::new(fixture.0.clone()).unwrap();
        finish(&mut nav);
        let (next_read, gate) = std::sync::mpsc::sync_channel(0);
        nav.previews = Some(
            Worker::new(
                "test-preview",
                nav.scans.notification.clone(),
                move |(id, path): (u64, PathBuf), publish| {
                    if gate.recv().is_ok() {
                        let preview = read_preview(&path).unwrap();
                        publish((id, preview));
                    }
                },
            )
            .unwrap(),
        );
        nav.focus_preview().unwrap();
        next_read.send(()).unwrap();
        let mut ready = crate::sys::watch(nav.fd(), libc::POLLIN);
        crate::sys::poll(std::slice::from_mut(&mut ready), 5000).unwrap();
        assert_ne!(ready.revents, 0);

        nav.close_preview();
        fs::write(&path, "after").unwrap();
        nav.focus_preview().unwrap();
        nav.poll().unwrap();
        assert!(nav.preview_pending);
        next_read.send(()).unwrap();
        finish(&mut nav);
        assert_eq!(nav.preview.rows(), ["after"]);
    }

    #[test]
    fn searching_keeps_the_open_file_until_another_is_opened() {
        let fixture = Fixture::new();
        let old = fixture.file("a-old");
        fs::write(&old, "old\n".repeat(PREVIEW_LINE_LIMIT)).unwrap();
        let wanted = fixture.file("z-dir/中文'needle");
        fs::write(&wanted, "new contents\n").unwrap();
        let mut nav = FileNav::new(fixture.0.clone()).unwrap();
        finish(&mut nav);
        nav.move_selection(1);
        nav.focus_preview().unwrap();
        set_query(&mut nav, "old");
        set_query(&mut nav, "中needle");
        finish(&mut nav);
        assert_eq!(nav.selected().unwrap().path, wanted);
        assert_eq!(nav.focus(), FileFocus::List);
        assert_eq!(nav.preview_path.as_ref(), Some(&old));
        assert_eq!(nav.preview.lines.len(), PREVIEW_LINE_LIMIT);
        nav.focus_preview().unwrap();
        finish(&mut nav);
        assert_eq!(nav.preview.rows(), ["new contents", ""]);
    }
}
