//! ANSI frontend for an existing workspace; the daemon owns PTYs and VT state.

mod input;
#[cfg(feature = "ui-preview")]
pub mod preview;

use crate::config::{Config, TabStyle};
use crate::core::{Cell, Flags, Mode, Point, SelectionRange, Side, WindowSize};
use crate::input::{KeyResult, PasteTarget, PointerKind};
use crate::panel::{Grid, MUTED, rect, rgb};
use crate::screen::Screen;
use crate::ui::{Area, Effect, Focus, Pointer, READ_ONLY, TabPart, Ui, cursor_bytes, pane_point};
use crate::vt::{Color, CursorShape, NamedColor};
use crate::workspace::{Action, Client, PaneId, PaneView, Rect, Response, Snapshot};
use input::{Decoder, Input, PointerEvent};
use std::collections::VecDeque;
use std::fs::File;
use std::io::{self, Read, Write};
use std::mem::ManuallyDrop;
use std::os::fd::{AsRawFd, FromRawFd, RawFd};
use std::time::{Duration, Instant};

const ENTER: &[u8] =
    b"\x1b[?1049h\x1b[?25l\x1b[?7l\x1b[?2004h\x1b[?1004h\x1b[?1000h\x1b[?1003h\x1b[?1006h\x1b[2J";
const LEAVE: &[u8] = b"\x1b[?2026l\x18\x1b\\\x1b[0m\x1b[?1006l\x1b[?1003l\x1b[?1000l\x1b[?1004l\x1b[?2004l\x1b>\x1b[?7h\x1b[?25h\x1b[?1049l";
const PASTE_HINT: &str = "Paste with your host terminal's shortcut";

struct TerminalGuard {
    input: RawFd,
    output: RawFd,
    termios: libc::termios,
    output_flags: i32,
    signals: File,
}

impl TerminalGuard {
    fn enter(input: RawFd, output: RawFd) -> io::Result<Self> {
        let mut termios = unsafe { std::mem::zeroed() };
        crate::sys::check(unsafe { libc::tcgetattr(input, &mut termios) })?;
        let output_flags = crate::sys::check(unsafe { libc::fcntl(output, libc::F_GETFL) })?;
        let mut signals = unsafe { std::mem::zeroed() };
        unsafe { libc::sigemptyset(&mut signals) };
        for signal in [
            libc::SIGHUP,
            libc::SIGTERM,
            libc::SIGINT,
            libc::SIGQUIT,
            libc::SIGPIPE,
            libc::SIGTSTP,
            libc::SIGWINCH,
        ] {
            unsafe { libc::sigaddset(&mut signals, signal) };
        }
        unsafe { libc::pthread_sigmask(libc::SIG_BLOCK, &signals, std::ptr::null_mut()) };
        let signalfd = libc::SFD_CLOEXEC | libc::SFD_NONBLOCK;
        let signals = crate::sys::check(unsafe { libc::signalfd(-1, &signals, signalfd) })?;
        let guard = Self {
            input,
            output,
            termios,
            output_flags,
            signals: unsafe { File::from_raw_fd(signals) },
        };
        let mut raw = termios;
        unsafe { libc::cfmakeraw(&mut raw) };
        crate::sys::check(unsafe { libc::tcsetattr(input, libc::TCSANOW, &raw) })?;
        crate::sys::check(unsafe {
            libc::fcntl(output, libc::F_SETFL, output_flags | libc::O_NONBLOCK)
        })?;
        Ok(guard)
    }

    fn next_signal(&self) -> io::Result<Option<u32>> {
        let mut info = [0; size_of::<libc::signalfd_siginfo>()];
        match (&self.signals).read_exact(&mut info) {
            Ok(()) => Ok(Some(u32::from_ne_bytes(info[..4].try_into().unwrap()))),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => Ok(None),
            Err(error) => Err(error),
        }
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        unsafe {
            libc::tcsetattr(self.input, libc::TCSANOW, &self.termios);
            // Abandon queued frame bytes when detaching, including a partial OSC.
            libc::tcflush(self.output, libc::TCOFLUSH);
            libc::write(self.output, LEAVE.as_ptr().cast(), LEAVE.len());
            libc::fcntl(self.output, libc::F_SETFL, self.output_flags);
        }
    }
}

/// Attach the terminal frontend to a client already sent Create or Attach.
pub fn run(client: Client, config: Config) -> io::Result<()> {
    let size = terminal_size(libc::STDOUT_FILENO)?;
    let terminal = TerminalGuard::enter(libc::STDIN_FILENO, libc::STDOUT_FILENO)?;
    let mut frontend = Frontend::new(client, size, config)?;
    // One frame or one clipboard chunk at a time; a slow SSH link never queues more frames.
    let mut output = ENTER.to_vec();
    let mut written = 0;
    frontend
        .client
        .send(Action::Resize(frontend.layout().view))?;
    let mut stdin = ManuallyDrop::new(unsafe { File::from_raw_fd(libc::STDIN_FILENO) });
    let mut stdout = ManuallyDrop::new(unsafe { File::from_raw_fd(libc::STDOUT_FILENO) });
    let mut decoder = Decoder::default();
    let mut fds: Vec<libc::pollfd> = Vec::new();
    let result = (|| {
        frontend.poll()?;
        while frontend.running {
            let ui = &mut frontend.ui;
            frontend.dirty |= ui.service(&mut frontend.client, &frontend.config, &fds)?;
            if output.is_empty() {
                if let Some(transfer) = frontend.copies.front_mut() {
                    if let Some(message) = transfer.step(&mut output)? {
                        frontend.copies.pop_front();
                        frontend.message(message);
                    }
                } else if frontend.dirty || frontend.screen_dirty {
                    frontend.draw(&mut output)?;
                    frontend.dirty = false;
                    frontend.screen_dirty = false;
                    frontend.client.request_screen()?;
                }
            }
            if !output.is_empty() {
                match stdout.write(&output[written..]) {
                    Ok(count) => {
                        written += count;
                        if written == output.len() {
                            output.clear();
                            written = 0;
                        }
                    }
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => (),
                    // The host terminal went away.
                    Err(error) if error.raw_os_error() == Some(libc::EIO) => break,
                    Err(error) => return Err(error),
                }
            }
            let now = Instant::now();
            let mut timeout = [
                decoder.timeout(now),
                frontend
                    .ui
                    .deadline()
                    .map(|until| until.saturating_duration_since(now)),
            ]
            .into_iter()
            .flatten()
            .min();
            if frontend.client.needs_poll()
                || output.is_empty()
                    && (!frontend.copies.is_empty() || frontend.dirty || frontend.screen_dirty)
            {
                timeout = Some(Duration::ZERO);
            }
            frontend.client.flush()?;
            let watch = |fd, events| libc::pollfd {
                fd,
                events,
                revents: 0,
            };
            fds.clear();
            fds.extend([
                watch(libc::STDIN_FILENO, libc::POLLIN),
                frontend.client.pollfd(),
                watch(terminal.signals.as_raw_fd(), libc::POLLIN),
                watch(
                    libc::STDOUT_FILENO,
                    if output.is_empty() { 0 } else { libc::POLLOUT },
                ),
            ]);
            fds.extend(frontend.ui.fds());
            crate::sys::poll(&mut fds, timeout.map_or(-1, crate::sys::timeout_millis))?;
            while fds[2].revents != 0
                && let Some(signal) = terminal.next_signal()?
            {
                if signal == libc::SIGWINCH as u32 {
                    frontend.size = terminal_size(libc::STDOUT_FILENO)?;
                    frontend.frame = None;
                    frontend.resize()?;
                } else {
                    frontend.running = false;
                }
            }
            if fds[0].revents & libc::POLLIN != 0 {
                let mut bytes = [0; 8192];
                match stdin.read(&mut bytes) {
                    Ok(0) => frontend.running = false,
                    Ok(count) => {
                        for event in decoder.feed(&bytes[..count], Instant::now()) {
                            frontend.input(event)?;
                        }
                    }
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => (),
                    Err(error) => return Err(error),
                }
            }
            if (fds[0].revents | fds[3].revents) & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL)
                != 0
            {
                frontend.running = false;
            }
            if let Some(event) = decoder.expire(Instant::now()) {
                frontend.input(event)?;
            }
            frontend.client.flush()?;
            if frontend.running
                && (fds[1].revents
                    & (libc::POLLIN | libc::POLLHUP | libc::POLLERR | libc::POLLNVAL)
                    != 0
                    || frontend.client.needs_poll())
            {
                frontend.poll()?;
            }
        }
        Ok(())
    })();

    if frontend.client.snapshot().is_some() {
        frontend
            .ui
            .poll_agent(&mut frontend.client, &frontend.config)?;
    }
    // Closing the connection detaches; first send what the last iteration queued, if it can.
    let _ = frontend.client.flush();
    result
}

fn braille_trend(
    points: &[(f32, Option<f32>)],
    columns: usize,
    rows: usize,
    seconds: f32,
    maximum: f32,
) -> Vec<u8> {
    if columns == 0 || rows == 0 {
        return Vec::new();
    }
    let mut cells = vec![0u8; columns * rows];
    let bits = [[1, 8], [2, 16], [4, 32], [64, 128]];
    let mut previous = None;
    for &(age, value) in points {
        let Some(value) = value else {
            previous = None;
            continue;
        };
        let x = ((1. - age / seconds).clamp(0., 1.) * (columns * 2 - 1) as f32).round() as usize;
        let y = ((1. - value / maximum).clamp(0., 1.) * (rows * 4 - 1) as f32).round() as usize;
        let (from_x, from_y) = previous.unwrap_or((x, y));
        let count = from_x.abs_diff(x).max(from_y.abs_diff(y)).max(1);
        for step in 1..=count {
            let fraction = step as f32 / count as f32;
            let px = (from_x as f32 + (x as f32 - from_x as f32) * fraction).round() as usize;
            let py = (from_y as f32 + (y as f32 - from_y as f32) * fraction).round() as usize;
            cells[py / 4 * columns + px / 2] |= bits[py % 4][px % 2];
        }
        previous = Some((x, y));
    }
    cells
}

fn terminal_size(fd: RawFd) -> io::Result<WindowSize> {
    let mut size: libc::winsize = unsafe { std::mem::zeroed() };
    crate::sys::check(unsafe { libc::ioctl(fd, libc::TIOCGWINSZ, &mut size) })?;
    if size.ws_col < 2 || size.ws_row < 2 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "TUI needs at least 2 columns and 2 rows",
        ));
    }
    Ok(WindowSize {
        num_cols: size.ws_col,
        num_lines: size.ws_row,
        cell_width: 0,
        cell_height: 0,
    })
}

/// Where the TUI places each region on the host terminal.
struct Layout {
    /// The panes' size; they start below the tab row, right of the file panel.
    view: WindowSize,
    /// The window without its tab row and footer; previews float over it.
    canvas: Rect,
    panels: crate::ui::PanelLayout,
    files: Rect,
    preview: Rect,
    agent: Rect,
}

struct Frontend {
    client: Client,
    size: WindowSize,
    running: bool,
    /// The chrome or layout changed, so the next draw repaints everything.
    dirty: bool,
    screen_dirty: bool,
    /// The last drawn frame; `None` repaints everything.
    frame: Option<Grid>,
    /// The frame before `frame`, kept to reuse its allocation and to diff against.
    spare: Option<Grid>,
    /// The previous frame had no transient overlay to erase.
    unobstructed: bool,
    panel_cursor: Option<(u16, u16)>,
    ui: Ui,
    config: Config,
    paste: Option<PasteTarget>,
    /// Copies queue behind a running transfer so a cut never loses its text.
    copies: VecDeque<ClipboardTransfer>,
    pointer: Option<(u16, u16)>,
}

impl Frontend {
    fn new(client: Client, size: WindowSize, config: Config) -> io::Result<Self> {
        Ok(Self {
            client,
            size,
            running: true,
            dirty: true,
            screen_dirty: false,
            frame: None,
            spare: None,
            unobstructed: false,
            panel_cursor: None,
            ui: Ui::new()?,
            config,
            paste: None,
            copies: VecDeque::new(),
            pointer: None,
        })
    }

    fn layout(&self) -> Layout {
        let (columns, rows) = (self.size.num_cols, self.size.num_lines);
        let panels = self.ui.panels(columns, None);
        let agent = panels.agent_width;
        let monitor = &self.ui.resources;
        let chrome = monitor.rows(rows.saturating_sub(2)) + if monitor.open { 2 } else { 1 };
        let body = rows.saturating_sub(chrome + 1);
        let document = crate::file_panel::document_rows(body, panels.document);
        let view = WindowSize {
            num_cols: panels.terminal_columns,
            num_lines: (body + 1 - document).max(2),
            ..self.size
        };
        let canvas = rect(0, 1, columns, rows.saturating_sub(2));
        Layout {
            view,
            panels,
            canvas,
            files: rect(0, 1, panels.file_width, body),
            preview: rect(panels.file_width, 1, panels.terminal_columns, document),
            agent: rect(columns - agent, 1, agent, body),
        }
    }

    fn resize(&mut self) -> io::Result<()> {
        self.ui.search.close(&mut self.client)?;
        self.uncover_focus();
        let layout = self.layout();
        if layout.files.rows != 0 {
            self.client.send(Action::Resize(layout.view))?;
        }
        self.dirty = true;
        Ok(())
    }

    fn uncover_focus(&mut self) {
        let layout = self.layout();
        self.ui.uncover_focus(
            layout.files.rows == 0,
            self.ui.agent.open && layout.agent.cols == 0,
        );
    }

    fn copy_text(&mut self, text: String) {
        self.queue_copy(Box::new(io::Cursor::new(text.into_bytes())), b'c', false);
    }

    fn queue_copy(&mut self, reader: Box<dyn Read>, target: u8, incomplete: bool) {
        self.copies.push_back(ClipboardTransfer {
            reader,
            target,
            incomplete,
            bytes: 0,
        });
    }

    fn panel_key(&mut self, symbol: u32, modifiers: u32, text: &str) -> io::Result<()> {
        let key = crate::input::Key {
            symbol,
            modifiers,
            text,
        };
        match self.ui.key(&mut self.client, key)? {
            KeyResult::Unhandled => return Ok(()),
            KeyResult::Copy(text) => self.copy_text(text),
            KeyResult::Paste => self.message(PASTE_HINT),
            KeyResult::Quit => self.running = false,
            KeyResult::Handled => (),
        }
        self.dirty = true;
        Ok(())
    }

    fn panel_paste(&mut self, bytes: &[u8], target: PasteTarget) -> io::Result<()> {
        let text = String::from_utf8_lossy(bytes);
        self.ui.paste(&mut self.client, target, &text)?;
        self.dirty = true;
        Ok(())
    }

    fn panel_bytes(&mut self, bytes: &[u8]) -> io::Result<()> {
        if let Some((symbol, modifiers)) = crate::input::sequence_key(bytes) {
            return self.panel_key(symbol, modifiers, "");
        }
        if matches!(bytes, [0x1b, b'[' | b'O', ..]) {
            return Ok(());
        }
        // Alt plus a non-ASCII character arrives as ESC and the character.
        let bytes = bytes.strip_prefix(b"\x1b").unwrap_or(bytes);
        let text = String::from_utf8_lossy(bytes);
        let mut remaining = text.as_ref();
        while let Some(ch) = remaining.chars().next() {
            if self.ui.text_target().is_some() {
                let end = remaining.find(char::is_control).unwrap_or(remaining.len());
                if end != 0 {
                    self.panel_key(0, 0, &remaining[..end])?;
                    remaining = &remaining[end..];
                    continue;
                }
            }
            let (symbol, modifiers) = crate::input::character_key(ch);
            let (typed, rest) = remaining.split_at(ch.len_utf8());
            self.panel_key(symbol, modifiers, if ch.is_control() { "" } else { typed })?;
            remaining = rest;
        }
        Ok(())
    }

    fn draw_resources(&mut self, grid: &mut Grid) {
        use crate::panel::BACKGROUND;
        let (columns, rows) = (self.size.num_cols, self.size.num_lines);
        let top = self.layout().files.rows + 1;
        let last = rows - 1;
        let focused = self.ui.focus == Focus::Monitor;
        let hover = self.pointer.map(|(column, row)| self.locate(column, row));
        for row in top..rows {
            grid.text(0, row, columns, "", MUTED, BACKGROUND);
        }
        if self.ui.resources.open {
            draw_border(grid, 0, top, columns, false);
            let body = i32::from(top) + 1..i32::from(last);
            let seconds = self.ui.resources.range as f32;
            let pointer = match hover {
                Some((Area::Monitor, column, row)) => Some((column, row)),
                _ => None,
            };
            let height = last.saturating_sub(top + 1);
            let view = self.ui.resources.view(columns, height, pointer);
            for plot in view.plots {
                let visible = body.start + i32::from(plot.clip_top)..body.end;
                let (width, height) = (usize::from(plot.width), usize::from(plot.height));
                for series in &plot.series {
                    let color = crate::monitor::series_color(series.name);
                    let graph = braille_trend(&series.points, width, height, seconds, plot.maximum);
                    for (index, &bits) in graph.iter().enumerate().filter(|(_, bits)| **bits != 0) {
                        let y = body.start + plot.y + (index / width) as i32;
                        if !visible.contains(&y) {
                            continue;
                        }
                        let (x, y) = (plot.x + (index % width) as u16, y as u16);
                        // Series overlap in one braille cell: merge dots, the last series colors it.
                        let old = grid.rows[usize::from(y)]
                            .cells
                            .get(usize::from(x))
                            .map_or(0, |cell| u32::from(cell.c).wrapping_sub(0x2800));
                        let bits = u32::from(bits) | if old < 0x100 { old } else { 0 };
                        let braille = char::from_u32(0x2800 + bits).unwrap();
                        grid.text(x, y, 1, &braille.to_string(), color, BACKGROUND);
                    }
                }
            }
            for text in view.texts {
                let y = (body.start + text.y) as u16;
                let background = text.background(focused).unwrap_or(BACKGROUND);
                grid.text(text.x, y, text.width, &text.text, text.color, background);
            }
        }
        let pointer = match hover {
            Some((Area::Footer, column, _)) => Some(column),
            _ => None,
        };
        let footer = self.ui.footer(&self.client, columns, pointer);
        for text in &footer.texts {
            let background = text.background(focused).unwrap_or(BACKGROUND);
            grid.text(text.x, last, text.width, &text.text, text.color, background);
        }
    }

    /// The area under the host cell `column`, `row` or holding the pointer, and the pointer's
    /// cell in that area's grid.
    fn locate(&self, column: u16, row: u16) -> (Area, u16, u16) {
        let layout = self.layout();
        let (top, last) = (layout.files.rows + 1, self.size.num_lines - 1);
        let area = self.ui.capture().unwrap_or(if row == 0 {
            Area::Tabs
        } else if row == last {
            Area::Footer
        } else if row == top {
            Area::Divider
        } else if row > top {
            Area::Monitor
        } else if layout.agent.contains(column, row) {
            Area::Agent
        } else if column < layout.files.cols || layout.preview.contains(column, row) {
            Area::Files
        } else {
            Area::Terminal
        });
        match area {
            Area::Terminal => (
                area,
                column.saturating_sub(layout.files.cols),
                row.saturating_sub(layout.preview.rows),
            ),
            Area::Monitor => (area, column, row - top - 1),
            Area::Footer => (area, column, 0),
            _ => (area, column, row),
        }
    }

    fn mouse(&mut self, event: PointerEvent) -> io::Result<()> {
        let PointerEvent {
            column,
            row,
            kind,
            modifiers,
        } = event;
        let previous = self.pointer.replace((column, row));
        let moved = previous != self.pointer;
        if self.ui.resources.dragging && kind == PointerKind::Motion {
            let rows = self.size.num_lines.saturating_sub(row + 2);
            self.dirty |= moved;
            self.dirty |= self.ui.resources.resize(rows, self.size.num_lines - 2);
            return Ok(());
        }
        let (area, column, row) = self.locate(column, row);
        // Motion within the terminal only affects hover. Drawing already checks both
        // the previous and current highlights before allowing an incremental update.
        if kind == PointerKind::Motion
            && area == Area::Terminal
            && self.ui.capture().is_none()
            && previous.is_none_or(|(x, y)| self.locate(x, y).0 == Area::Terminal)
        {
            self.screen_dirty |= moved;
        } else {
            self.dirty |= moved || kind != PointerKind::Motion;
        }
        // The host reports no position within a cell.
        let side = match kind {
            PointerKind::Press(_) => Side::Left,
            _ => Side::Right,
        };
        let pointer = Pointer {
            kind,
            modifiers,
            area,
            column,
            row,
            side,
        };
        match self.ui.pointer(&mut self.client, pointer)? {
            Effect::Input(pane, data) => self.send_input(pane, &data)?,
            Effect::Copy(text) => self.copy_text(text),
            Effect::Paste(..) => self.message(PASTE_HINT),
            Effect::Quit => self.running = false,
            // The host terminal keeps the primary selection.
            Effect::None | Effect::Primary(_) | Effect::Selected(_) => (),
        }
        Ok(())
    }

    /// Shows the focused pane's cursor, else `panel_cursor`, the caret of the focused panel.
    fn draw_cursor(
        &self,
        output: &mut Vec<u8>,
        panel_cursor: Option<(u16, u16)>,
    ) -> io::Result<()> {
        let pane = (self.client.snapshot())
            .filter(|snapshot| snapshot.controller && self.ui.terminal_input())
            .and_then(Snapshot::focused_pane);
        let screen = pane.and_then(|pane| self.client.screens().get(&pane.id));
        // Keypad keys pass through raw; cursor keys are rewritten by `cursor_bytes` instead.
        let keypad = screen.is_some_and(|screen| screen.mode().contains(Mode::APP_KEYPAD));
        output.extend_from_slice(if keypad { b"\x1b=" } else { b"\x1b>" });
        if let (Some(pane), Some(screen)) = (pane, screen) {
            let (point, shape) = screen.cursor();
            let layout = self.layout();
            let row = point.line + screen.display_offset() as i32;
            let x = u32::from(pane.rect.x) + point.column as u32;
            let y = i32::from(pane.rect.y) + row;
            if layout.files.rows != 0
                && shape != CursorShape::Hidden
                && (0..i32::from(pane.rect.rows)).contains(&row)
                && x < u32::from(layout.view.num_cols)
                && y < i32::from(layout.view.num_lines)
            {
                let shape = match shape {
                    CursorShape::Underline => 4,
                    CursorShape::Beam => 6,
                    _ => 2,
                };
                let column = x + u32::from(layout.files.cols) + 1;
                return write!(
                    output,
                    "\x1b[0m\x1b[{shape} q\x1b[{};{column}H\x1b[?25h",
                    y + i32::from(layout.preview.rows) + 1
                );
            }
        }
        if let Some((column, row)) = panel_cursor {
            write!(output, "\x1b[{};{}H\x1b[?25h", row + 1, column + 1)
        } else {
            output.write_all(b"\x1b[?25l")
        }
    }

    fn message(&mut self, message: impl Into<String>) {
        self.ui.message(message);
        self.dirty = true;
    }

    fn send_input(&mut self, pane: PaneId, data: &[u8]) -> io::Result<()> {
        if self.client.controller() {
            self.client.send_input(pane, data)
        } else {
            self.message(READ_ONLY);
            Ok(())
        }
    }

    fn poll(&mut self) -> io::Result<()> {
        for response in self.client.poll()? {
            match self.ui.respond(&mut self.client, response)? {
                None => self.dirty = true,
                Some(Response::ScreenDirty) => self.screen_dirty = true,
                Some(Response::Detached) => self.running = false,
                Some(Response::Clipboard {
                    primary,
                    file,
                    incomplete,
                }) => {
                    if std::env::var("TERM").is_ok_and(|term| term == "dumb" || term == "linux") {
                        self.message(
                            "This host terminal does not support OSC 52 clipboard transfer",
                        );
                    } else {
                        let target = if primary { b'p' } else { b'c' };
                        self.queue_copy(Box::new(file), target, incomplete);
                    }
                }
                Some(_) => (),
            }
        }
        Ok(())
    }

    fn input(&mut self, event: Input) -> io::Result<()> {
        let view = self.layout().view;
        match event {
            Input::Mouse(pointer) => self.mouse(pointer)?,
            event => self.dispatch(event)?,
        }
        self.uncover_focus();
        if view != self.layout().view {
            self.resize()?;
        }
        Ok(())
    }

    fn dispatch(&mut self, event: Input) -> io::Result<()> {
        let modal = self.ui.modal();
        if !modal && let Input::Alt(key) = event {
            if key == b'q' {
                self.running = !self.ui.request_detach();
                self.dirty = true;
                return Ok(());
            }
            let panels = self.layout().panels;
            if self.ui.alt(&mut self.client, char::from(key), panels)? {
                self.dirty = true;
                return Ok(());
            }
        }
        if modal || self.ui.input_target().is_some() {
            match event {
                Input::Bytes(bytes) => return self.panel_bytes(&bytes),
                Input::Alt(key) if !modal => {
                    return self.panel_key(u32::from(key), crate::input::ALT, "");
                }
                Input::PasteStart if !modal => {
                    self.paste = self.ui.paste_target();
                    return Ok(());
                }
                _ if modal => return Ok(()),
                _ => (),
            }
        }
        let Some(pane) = self.client.focused() else {
            return Ok(());
        };
        let mode = self.client.mode(pane);
        match event {
            Input::Alt(key) => self.send_input(pane, &[0x1b, key])?,
            Input::Bytes(bytes) => self.send_input(pane, &cursor_bytes(bytes, mode))?,
            Input::Focus(focused) if mode.contains(Mode::FOCUS_IN_OUT) => {
                self.send_input(pane, if focused { b"\x1b[I" } else { b"\x1b[O" })?;
            }
            Input::Focus(_) | Input::Mouse(_) => (),
            Input::PasteStart => {
                let bracketed = mode.contains(Mode::BRACKETED_PASTE);
                self.paste = Some(PasteTarget::Pane { pane, bracketed });
                if bracketed {
                    self.send_input(pane, b"\x1b[200~")?;
                }
            }
            Input::PasteData(bytes) => match self.paste {
                Some(PasteTarget::Pane { pane, .. }) => self.send_input(pane, &bytes)?,
                Some(target) => self.panel_paste(&bytes, target)?,
                None => (),
            },
            Input::PasteEnd => {
                if let Some(PasteTarget::Pane {
                    pane,
                    bracketed: true,
                }) = self.paste.take()
                {
                    self.send_input(pane, b"\x1b[201~")?;
                }
            }
        }
        Ok(())
    }

    /// The pane cell under the pointer, which hover highlights.
    fn hovered(&self) -> Option<(PaneId, Point)> {
        let (column, row) = self.pointer?;
        let (area, column, row) = self.locate(column, row);
        if area != Area::Terminal {
            return None;
        }
        let (pane, point, _) = pane_point(&self.client, column, row, Side::Left, None)?;
        Some((pane, point))
    }

    fn draw(&mut self, output: &mut Vec<u8>) -> io::Result<()> {
        let Some(snapshot) = self.client.snapshot() else {
            self.frame = None;
            write!(output, "\x1b[H\x1b[0mWaiting for workspace — Alt+q detach")?;
            return Ok(());
        };
        output.write_all(b"\x1b[?2026h")?;
        let Layout {
            view: size,
            preview,
            files,
            agent,
            ..
        } = self.layout();
        let left = files.cols;
        let host_columns = size.num_cols + left;
        let screen = rect(0, 0, self.size.num_cols, self.size.num_lines);
        let (foreground, background) = (self.config.foreground, self.config.background);
        let pointer = self.hovered();
        let hovered =
            pointer.and_then(|(pane, point)| crate::ui::block_at(&self.client, pane, point));
        let object = pointer.and_then(|(pane, point)| {
            crate::context::object_at(self.client.screens().get(&pane)?, point)
                .map(|object| (pane, object.range))
        });
        let unobstructed = hovered.is_none()
            && object.is_none()
            && self.ui.agent.active().context.preview.is_none()
            && !self.ui.search.open
            && !self.ui.modal();
        // Terminal output alone repaints only the rows the screens report as damaged.
        let incremental = self.unobstructed
            && unobstructed
            && !self.dirty
            && self.frame.is_some()
            && self.spare.is_some();
        self.unobstructed = unobstructed;
        let (mut frame, mut previous) = if incremental {
            (self.frame.take().unwrap(), self.spare.take())
        } else {
            let mut frame = self
                .spare
                .take()
                .unwrap_or_else(|| Grid::new(screen, foreground, background));
            frame.reset(screen, foreground, background);
            let pointer = self.pointer.filter(|&(_, row)| row == 0);
            let pointer = pointer.map(|(column, _)| column);
            let config = &self.config;
            draw_tabs(
                &mut frame,
                &mut self.ui,
                snapshot,
                self.size.num_cols,
                pointer,
                config,
            );
            (frame, self.frame.take())
        };
        if incremental {
            frame.damage.resize(frame.rows.len(), false);
            frame.damage.fill(false);
        }
        for pane in &snapshot.panes {
            if files.rows == 0 || agent.x == 0 {
                break;
            }
            let Some(screen) = self.client.screens().get(&pane.id) else {
                continue;
            };
            let rows = screen
                .screen_lines()
                .min(usize::from(pane.rect.rows))
                .min(usize::from(size.num_lines.saturating_sub(pane.rect.y)));
            let top = usize::from(preview.rows + pane.rect.y);
            let scroll = screen.scrolled;
            // ANSI scroll margins span the entire host width, including any sidebars.
            let full_width = size.num_cols == self.size.num_cols
                && pane.rect.x == 0
                && pane.rect.cols == self.size.num_cols
                && screen.columns() == usize::from(self.size.num_cols);
            let shift = incremental
                && full_width
                && scroll != 0
                && scroll < rows
                && rows == screen.screen_lines();
            if shift {
                let bottom = top + rows;
                write!(output, "\x1b[{};{bottom}r\x1b[{scroll}S\x1b[r", top + 1)?;
                frame.rows[top..bottom].rotate_left(scroll);
                // The host filled these rows with its own default colors.
                for row in &mut frame.rows[bottom - scroll..bottom] {
                    row.cells.fill(Cell::default());
                }
            }
            let object = object
                .filter(|(id, _)| *id == pane.id)
                .map(|(_, range)| range);
            for row in 0..rows {
                if incremental {
                    if !screen.dirty[row] && (scroll == 0 || shift) {
                        continue;
                    }
                    // Panes side by side share a host row; keep its old cells once.
                    let y = top + row;
                    if !frame.damage[y] {
                        let old = &mut previous.as_mut().unwrap().rows[y];
                        if full_width {
                            std::mem::swap(old, &mut frame.rows[y]);
                            frame.rows[y].used = 0;
                        } else {
                            old.clone_from(&frame.rows[y]);
                        }
                        frame.damage[y] = true;
                    }
                }
                let highlight = hovered.is_some_and(|(id, block)| {
                    id == pane.id
                        && screen
                            .row_output(row)
                            .is_some_and(|current| current.id == block)
                });
                let painted = (highlight, object);
                paint_row(
                    &mut frame,
                    screen,
                    pane,
                    row,
                    host_columns,
                    painted,
                    (left, preview.rows),
                );
            }
        }
        if !incremental {
            self.panel_cursor = None;
            draw_separators(&mut frame, snapshot, size, left, preview.rows);
            if self.ui.terminal_input()
                && let Some((x, y, mark)) = crate::ui::focus_mark(snapshot)
                && x < size.num_cols
                && y < size.num_lines
            {
                frame.text(
                    x + left,
                    y + preview.rows,
                    1,
                    mark,
                    crate::panel::ACCENT,
                    background,
                );
            }
            self.draw_resources(&mut frame);
            if files.rows != 0 && (files.cols != 0 || preview.rows != 0) {
                self.draw_files(&mut frame);
            }
            if agent.cols != 0 && agent.rows != 0 {
                self.panel_cursor = self.draw_agent(&mut frame)?;
            }
            if self.ui.search.open {
                let columns = self.size.num_cols;
                let (label, caret) = self
                    .ui
                    .search
                    .display("", usize::from(columns.saturating_sub(2)));
                let label = [" ", &label].concat();
                frame.text(0, 0, columns, &label, foreground, crate::panel::CHROME);
                self.panel_cursor = Some((caret as u16 + 1, 0));
            }
            let (columns, rows) = (self.size.num_cols, self.size.num_lines);
            let pointer = self.pointer;
            if let Some(mut grid) = self.ui.close_dialog(columns, rows, pointer, &self.config) {
                if grid.rect.rows >= 5 {
                    grid.border(crate::panel::mix_color(foreground, background, 64));
                }
                frame.blit(&grid);
                self.panel_cursor = None;
            }
        }
        frame.ansi(output, previous.as_ref())?;
        let (_, screens) = self.client.snapshot_and_screens_mut().unwrap();
        for screen in screens.values_mut() {
            screen.reset_damage();
        }
        self.draw_cursor(output, self.panel_cursor)?;
        self.spare = previous;
        self.frame = Some(frame);
        output.write_all(b"\x1b[?2026l")
    }

    fn draw_files(&mut self, grid: &mut Grid) {
        let layout = self.layout();
        let config = &self.config;
        let (list, preview) = self.ui.file_grids(layout.files, layout.preview, "", config);
        if let Some(list) = list {
            grid.blit(&list);
        }
        if let Some(preview) = preview {
            grid.blit(&preview);
        }
    }

    fn draw_agent(&mut self, frame: &mut Grid) -> io::Result<Option<(u16, u16)>> {
        let layout = self.layout();
        let (config, pointer) = (&self.config, self.pointer);
        let panel = crate::agent::panel::draw(
            &mut self.ui,
            config,
            layout.agent,
            layout.canvas,
            pointer,
            "",
        )?;
        if let Some(backdrop) = &panel.backdrop {
            frame.blit(backdrop);
        }
        frame.blit(&panel.grid);
        self.ui.agent.spare_grid = Some(panel.grid);
        Ok(panel.cursor)
    }
}

/// Draws the tab row, lit at the hovered `pointer` column.
fn draw_tabs(
    frame: &mut Grid,
    ui: &mut Ui,
    snapshot: &Snapshot,
    columns: u16,
    pointer: Option<u16>,
    config: &Config,
) {
    let row = crate::ui::tab_row_color(config);
    frame.text(0, 0, columns, "", MUTED, row);
    ui.paint_tabs(snapshot, columns, pointer, config, |part| match part {
        TabPart::Tab { x, width, color } => match config.tab_style {
            TabStyle::Angled => {
                frame.text(x, 0, 1, "◢", color, row);
                frame.text(x + 1, 0, width - 2, "", color, color);
                frame.text(x + width - 1, 0, 1, "◣", color, row);
            }
            TabStyle::Flat => frame.text(x, 0, width, "", color, color),
        },
        TabPart::Text {
            x,
            width,
            text,
            color,
            background,
        } => frame.text(x, 0, width, text, color, background),
        TabPart::Underline { x, width, color } => {
            for column in usize::from(x)..usize::from(x + width) {
                frame.rows[0].cells[column].flags.insert(Flags::UNDERLINE);
                frame.rows[0].extra_mut(column).underline_color = Some(rgb(color));
            }
        }
    });
}

fn paint_row(
    frame: &mut Grid,
    screen: &Screen,
    pane: &PaneView,
    row: usize,
    host_columns: u16,
    (highlight, object): (bool, Option<SelectionRange>),
    (left, top): (u16, u16),
) {
    let x = pane.rect.x + left;
    if x >= host_columns {
        return;
    }
    let y = top + pane.rect.y + row as u16;
    let physical_columns = usize::from(pane.rect.cols.min(host_columns - x));
    let columns = screen.columns().min(physical_columns);
    let data = screen.row(row);
    let previous_used = frame.rows[usize::from(y)].used;
    frame.put_row(x, y, data, physical_columns);
    let line = row as i32 - screen.display_offset() as i32;
    let selection = screen
        .selection_range()
        .filter(|selection| (selection.start.line..=selection.end.line).contains(&line));
    let target = &mut frame.rows[usize::from(y)];
    let start = usize::from(x);
    let used = if highlight || selection.is_some_and(|selection| line < selection.end.line) {
        columns
    } else {
        let text_end = data.cells[..columns]
            .iter()
            .rposition(|cell| *cell != Cell::default())
            .map_or(0, |column| column + 1);
        data.extras()
            .last()
            .map_or(0, |(column, _)| column + 1)
            .max(text_end)
            .max(selection.map_or(0, |selection| selection.end.column + 1))
            .min(columns)
    };
    target.used = previous_used.max(start + used);
    // Beyond the last styled or selected cell, resolve the default colors just once.
    let painted = if used < columns && columns == physical_columns && object.is_none() {
        let blank = Cell::default();
        target.cells[start + used..start + columns].fill(Cell {
            fg: Color::Spec(screen.color(blank.fg)),
            bg: Color::Spec(screen.color(blank.bg)),
            ..blank
        });
        used
    } else {
        physical_columns
    };
    for column in 0..painted {
        let index = start + column;
        let hide = {
            let cell = &mut target.cells[index];
            let selected = object.is_some_and(|range| range.contains(Point { line, column }))
                || !cell.flags.contains(Flags::PROMPT)
                    && selection
                        .is_some_and(|selection| selection.contains(Point { line, column }));
            let default_background = cell.bg == Color::Named(NamedColor::Background);
            let inverse = cell.flags.contains(Flags::INVERSE);
            let mut fg = screen.color(cell.fg);
            let mut bg = screen.color(cell.bg);
            if inverse {
                std::mem::swap(&mut fg, &mut bg);
            }
            cell.fg = Color::Spec(fg);
            cell.bg = Color::Spec(bg);
            cell.flags.remove(Flags::INVERSE);
            if selected {
                cell.bg = rgb(0x373737);
            } else if highlight && default_background && !inverse {
                cell.bg = rgb(crate::panel::BLOCK_HOVER);
            }
            let hide = column >= columns
                || cell.flags.contains(Flags::HIDDEN)
                || cell.c.is_control()
                || cell.flags.contains(Flags::WIDE_CHAR) && column + 1 >= columns;
            if hide {
                cell.c = ' ';
                cell.flags.remove(Flags::HIDDEN);
            }
            hide
        };
        if target.extra(index).is_some() {
            let extra = target.extra_mut(index);
            if hide {
                extra.zerowidth.clear();
            }
            if let Some(color) = &mut extra.underline_color {
                *color = Color::Spec(screen.color(*color));
            }
        }
    }
}

fn draw_border(frame: &mut Grid, x: u16, y: u16, count: u16, vertical: bool) {
    for step in 0..count {
        let (x, y) = if vertical {
            (x, y + step)
        } else {
            (x + step, y)
        };
        if let Some(row) = frame.rows.get_mut(usize::from(y))
            && let Some(cell) = row.cells.get_mut(usize::from(x))
        {
            cell.c = if vertical { '│' } else { '─' };
            cell.fg = crate::panel::rgb(crate::panel::BORDER);
            row.used = row.used.max(usize::from(x) + 1);
        }
    }
}

fn draw_separators(frame: &mut Grid, snapshot: &Snapshot, size: WindowSize, left: u16, top: u16) {
    for PaneView { rect, .. } in &snapshot.panes {
        if rect.x > 0 && rect.x <= size.num_cols {
            let rows = rect.rows.min(size.num_lines.saturating_sub(rect.y));
            draw_border(frame, rect.x + left - 1, top + rect.y, rows, true);
        }
        if rect.y > 1 && rect.y <= size.num_lines {
            let columns = rect.cols.min(size.num_cols.saturating_sub(rect.x));
            draw_border(frame, rect.x + left, top + rect.y - 1, columns, false);
        }
    }
}

// A multiple of three keeps intermediate base64 chunks unpadded.
const OSC52_CHUNK_SIZE: usize = 48 * 1024;

struct ClipboardTransfer {
    reader: Box<dyn Read>,
    target: u8,
    incomplete: bool,
    bytes: u64,
}

impl ClipboardTransfer {
    fn step(&mut self, output: &mut Vec<u8>) -> io::Result<Option<String>> {
        if self.bytes == 0 {
            output.extend_from_slice(b"\x1b]52;");
            output.extend_from_slice(&[self.target, b';']);
        }
        let mut chunk = Vec::new();
        let read = self
            .reader
            .by_ref()
            .take(OSC52_CHUNK_SIZE as u64)
            .read_to_end(&mut chunk);
        if read.is_err() || chunk.is_empty() {
            output.extend_from_slice(b"\x1b\\");
        }
        read?;
        if chunk.is_empty() {
            return Ok(Some(format!(
                "Sent {} bytes via OSC 52{}; host may reject clipboard limits",
                self.bytes,
                if self.incomplete {
                    " (incomplete output)"
                } else {
                    ""
                }
            )));
        }
        self.bytes += chunk.len() as u64;
        crate::base64::encode(&chunk, output);
        Ok(None)
    }
}

#[cfg(test)]
mod tests;
