use super::*;
use crate::core::Core;
use crate::screen::Update;
use crate::ui::tests::{actions, pair, pane, size};
use crate::vt::Parser;
use crate::workspace::TabActivity;
use std::os::fd::OwnedFd;

fn pty() -> (OwnedFd, OwnedFd) {
    let mut master = -1;
    let mut slave = -1;
    let size = libc::winsize {
        ws_row: 24,
        ws_col: 80,
        ws_xpixel: 640,
        ws_ypixel: 480,
    };
    assert_eq!(
        unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null(),
                &size,
            )
        },
        0
    );
    unsafe { (OwnedFd::from_raw_fd(master), OwnedFd::from_raw_fd(slave)) }
}

fn draw(frontend: &mut Frontend) -> Vec<u8> {
    let mut bytes = Vec::new();
    frontend.draw(&mut bytes).unwrap();
    bytes
}

fn mouse(frontend: &mut Frontend, kind: PointerKind, column: u16, row: u16) {
    frontend
        .input(Input::Mouse(PointerEvent {
            kind,
            column,
            row,
            modifiers: 0,
        }))
        .unwrap();
}

#[test]
fn layout_partitions_every_row_without_gaps_or_overlap() {
    for rows in 2..=80 {
        for requested_monitor_rows in [0, 1, 4, u16::MAX] {
            for document in [false, true] {
                let size = size(100, rows);
                let panels = crate::ui::PanelLayout {
                    terminal_columns: size.num_cols - 36,
                    file_width: 12,
                    agent_width: 24,
                    document,
                };
                let layout = Layout::new(size, panels, requested_monitor_rows);
                let body_bottom = layout.canvas.y + layout.canvas.rows;

                assert_eq!(layout.footer, rect(0, rows - 1, size.num_cols, 1));
                assert_eq!(
                    layout.monitor.rows,
                    requested_monitor_rows.min(Layout::monitor_capacity(rows))
                );
                assert_eq!(
                    layout.files,
                    rect(0, 1, panels.file_width, layout.canvas.rows)
                );
                assert_eq!(layout.terminal.x, panels.file_width);
                assert_eq!(layout.terminal.cols, panels.terminal_columns);
                assert_eq!(layout.terminal.y, layout.canvas.y + layout.preview.rows);
                assert_eq!(
                    layout.terminal.rows + layout.preview.rows,
                    layout.canvas.rows
                );
                assert_eq!(layout.view.num_cols, layout.terminal.cols);
                assert_eq!(layout.view.num_lines, (layout.terminal.rows + 1).max(2));
                assert_eq!(
                    layout.agent,
                    rect(
                        size.num_cols - panels.agent_width,
                        1,
                        panels.agent_width,
                        layout.canvas.rows
                    )
                );
                assert!(layout.preview.y >= layout.canvas.y);
                assert!(layout.preview.y + layout.preview.rows <= body_bottom);
                assert_eq!(
                    layout.view.num_lines,
                    (layout.canvas.rows + 1 - layout.preview.rows).max(2)
                );

                if layout.monitor.rows == 0 {
                    assert!(layout.divider.is_none());
                    assert_eq!(body_bottom, layout.footer.y);
                    assert_eq!(layout.monitor.y, layout.footer.y);
                } else {
                    let divider = layout.divider.unwrap();
                    assert_eq!(body_bottom, divider.y);
                    assert_eq!(divider.rows, 1);
                    assert_eq!(layout.monitor.y, divider.y + 1);
                    assert_eq!(layout.monitor.y + layout.monitor.rows, layout.footer.y);
                }
            }
        }
    }
}

#[test]
fn layout_cell_mapping_round_trips_and_clips_stale_panes() {
    for rows in [2, 3, 4, 8, 24, 80] {
        for requested_monitor_rows in [0, 1, 7, u16::MAX] {
            for document in [false, true] {
                let size = size(100, rows);
                let panels = crate::ui::PanelLayout {
                    terminal_columns: 64,
                    file_width: 12,
                    agent_width: 24,
                    document,
                };
                let layout = Layout::new(size, panels, requested_monitor_rows);
                for row in 0..layout.terminal.rows {
                    for column in 0..layout.terminal.cols {
                        let workspace = (column, row + 1);
                        let host = layout.workspace_cell(workspace.0, workspace.1).unwrap();
                        assert!(layout.terminal.contains(host.0, host.1));
                        let mapped = layout.terminal_cell(host.0, host.1).unwrap();
                        assert_eq!(mapped, workspace);
                        assert_eq!(layout.workspace_cell(mapped.0, mapped.1), Some(host));
                    }
                }

                let stale_pane = rect(
                    0,
                    1,
                    panels.terminal_columns.saturating_add(10),
                    layout.terminal.rows.saturating_add(10),
                );
                assert_eq!(
                    layout.pane_rect(stale_pane),
                    (layout.terminal.rows != 0).then_some(layout.terminal)
                );
                assert_eq!(
                    layout.project(rect(0, layout.canvas.y + layout.canvas.rows + 1, 1, 1)),
                    None
                );
                assert_eq!(
                    layout.project(rect(layout.terminal.cols + 1, 1, 1, 1)),
                    None
                );
                // Row zero belongs to the host tab bar, never to a workspace
                // pane.  Reject it instead of saturating into the terminal's
                // first row.
                assert_eq!(layout.project(rect(0, 0, 1, 1)), None);
                assert_eq!(layout.pane_rect(rect(0, 0, 1, 1)), None);
                assert_eq!(layout.workspace_cell(0, 0), None);
                assert_eq!(
                    layout.terminal_cell(layout.terminal.x, layout.terminal.y),
                    (layout.terminal.rows != 0 && layout.terminal.cols != 0).then_some((0, 1))
                );
                assert_eq!(
                    layout.terminal_cell(layout.terminal.x.saturating_sub(1), layout.terminal.y),
                    None
                );
            }
        }
    }
}

#[test]
fn monitor_total_keeps_four_terminal_rows_when_the_window_allows_them() {
    let (client, _) = pair(&[(1, "shell", TabActivity::Idle)], None);
    let mut frontend = Frontend::new(client, size(80, 13), Config::default()).unwrap();
    frontend.ui.resources.open = true;
    let layout = frontend.layout();
    assert_eq!(layout.monitor.rows, 6);
    assert_eq!(layout.canvas.rows, 4);
    assert_eq!(layout.monitor.y, layout.canvas.y + layout.canvas.rows + 1);

    frontend.size = size(80, 12);
    let layout = frontend.layout();
    assert_eq!(layout.monitor.rows, 9);
    assert_eq!(layout.canvas.rows, 0);
}

#[test]
fn hit_testing_uses_the_same_monitor_and_footer_rows_as_rendering() {
    let (client, _) = pair(&[(1, "shell", TabActivity::Idle)], None);
    let mut frontend = Frontend::new(client, size(80, 24), Config::default()).unwrap();
    let closed = frontend.layout();
    assert!(frontend.locate(0, closed.footer.y).0 == Area::Footer);
    assert!(frontend.locate(0, closed.footer.y - 1).0 == Area::Terminal);

    frontend.ui.resources.open = true;
    let open = frontend.layout();
    let divider = open.divider.unwrap();
    assert!(frontend.locate(0, divider.y).0 == Area::Divider);
    assert!(frontend.locate(0, open.monitor.y).0 == Area::Monitor);
    assert!(frontend.locate(0, open.monitor.y + open.monitor.rows - 1).0 == Area::Monitor);
    assert!(frontend.locate(0, open.footer.y).0 == Area::Footer);

    frontend.size = size(80, 3);
    let tiny = frontend.layout();
    assert_eq!(tiny.monitor.rows, 0);
    assert!(tiny.divider.is_none());
    assert!(frontend.locate(0, tiny.footer.y - 1).0 == Area::Terminal);
    assert!(frontend.locate(0, tiny.footer.y).0 == Area::Footer);
}

#[test]
fn captured_terminal_drags_keep_rows_past_the_terminal_grid() {
    let (mut frontend, mut peer, _) = frontend_with_text(size(80, 24), 22);
    let layout = frontend.layout();
    let column = layout.terminal.x + 4;
    let row = layout.terminal.y + 2;
    mouse(&mut frontend, PointerKind::Press(0), column, row);
    assert!(matches!(frontend.ui.capture(), Some(Area::Terminal)));

    assert!(matches!(
        frontend.locate(0, layout.footer.y),
        (Area::Terminal, 0, row) if row > layout.terminal.y + layout.terminal.rows - 1
    ));
    mouse(&mut frontend, PointerKind::Motion, 0, layout.footer.y);
    assert!(matches!(
        actions(&mut frontend.client, &mut peer).last(),
        Some(Action::SelectionUpdate {
            pane: 1,
            point: crate::core::Point {
                line: 21,
                column: 0
            },
            ..
        })
    ));
    mouse(&mut frontend, PointerKind::Release(0), 0, layout.footer.y);
    assert!(frontend.ui.capture().is_none());
}

#[test]
fn terminal_capture_release_without_motion_survives_a_hidden_terminal() {
    let (mut frontend, mut peer, _) = frontend_with_text(size(80, 24), 22);
    let layout = frontend.layout();
    mouse(
        &mut frontend,
        PointerKind::Press(0),
        layout.terminal.x + 4,
        layout.terminal.y + 2,
    );
    assert!(matches!(frontend.ui.capture(), Some(Area::Terminal)));
    assert!(frontend.terminal_capture_point.is_some());

    // At two host rows the tab and footer consume the whole screen. A captured
    // release can no longer map a host cell into a visible terminal grid.
    frontend.size = size(80, 2);
    assert_eq!(frontend.layout().terminal.rows, 0);
    mouse(&mut frontend, PointerKind::Release(0), 4, 1);

    assert!(frontend.ui.capture().is_none());
    assert!(frontend.terminal_capture_point.is_none());
    assert!(matches!(
        actions(&mut frontend.client, &mut peer).as_slice(),
        [Action::SelectionStart { pane: 1, .. }]
    ));
}

#[test]
fn terminal_cursor_maps_workspace_cells_to_one_based_host_coordinates() {
    let (mut frontend, mut peer, mut terminal) = frontend_with_text(size(120, 24), 22);
    Parser::new().advance(&mut terminal, b"\x1b[?25h\x1b[3;5H");
    peer.send_response(Response::State(
        None,
        vec![(1, Update::capture(&terminal, true))],
        0,
    ))
    .unwrap();
    peer.flush().unwrap();
    frontend.poll().unwrap();
    frontend.ui.files_open = true;

    let layout = frontend.layout();
    assert!(layout.terminal.x > 0);
    let mut output = Vec::new();
    frontend.draw_cursor(&mut output, layout).unwrap();
    let expected = format!("\x1b[4;{}H\x1b[?25h", layout.terminal.x + 5);
    assert!(
        output
            .windows(expected.len())
            .any(|window| window == expected.as_bytes()),
        "cursor output {:?} did not contain {:?}",
        String::from_utf8_lossy(&output),
        expected
    );
}

#[test]
fn rendered_terminal_ends_at_the_layout_boundary_before_divider_and_footer() {
    for monitor_open in [false, true] {
        let (mut frontend, _, _) = frontend_with_text(size(80, 24), 22);
        frontend.ui.resources.open = monitor_open;
        draw(&mut frontend);

        let layout = frontend.layout();
        let frame = frontend.frame.as_ref().unwrap();
        let terminal_bottom = layout.canvas.y + layout.canvas.rows - 1;
        assert_eq!(frame.rows[usize::from(terminal_bottom)].cells[0].c, 'r');
        assert!(frame.rows[usize::from(layout.footer.y)].used > 0);

        if let Some(divider) = layout.divider {
            assert!(layout.monitor.contains(0, divider.y + 1));
            assert_eq!(frame.rows[usize::from(divider.y)].cells[0].c, '─');
            assert_eq!(layout.monitor.y, terminal_bottom + 2);
            assert_eq!(layout.monitor.y + layout.monitor.rows, layout.footer.y);
        } else {
            assert_eq!(terminal_bottom + 1, layout.footer.y);
        }
    }
}

#[test]
fn resources_restore_the_panel_background_before_drawing_content() {
    let (mut frontend, _, _) = frontend_with_text(size(80, 24), 22);
    frontend.ui.resources.open = true;
    frontend.config.background = 0xabcdef;
    draw(&mut frontend);

    let layout = frontend.layout();
    let divider = layout.divider.unwrap();
    let frame = frontend.frame.as_ref().unwrap();
    let background = crate::panel::rgb(crate::panel::BACKGROUND);
    assert!(
        frame.rows[usize::from(divider.y)]
            .cells
            .iter()
            .all(|cell| cell.bg == background),
        "divider must use the panel background rather than the terminal theme"
    );
}

#[test]
fn tiny_windows_draw_without_crossing_their_layout_bounds() {
    for columns in 2..=24 {
        for rows in 2..=8 {
            let (client, _) = pair(&[(1, "shell", TabActivity::Idle)], None);
            let mut frontend =
                Frontend::new(client, size(columns, rows), Config::default()).unwrap();
            frontend.ui.resources.open = true;
            draw(&mut frontend);
            frontend.ui.resources.open = false;
            draw(&mut frontend);
        }
    }
}

#[test]
fn stale_pane_separators_never_paint_the_monitor_or_footer() {
    let (mut frontend, _, _) = frontend_with_text(size(80, 24), 22);
    frontend.ui.resources.open = true;
    let layout = frontend.layout();
    let mut snapshot = frontend.client.snapshot().unwrap().clone();
    snapshot.panes[0].rect = rect(1, layout.canvas.rows + 1, layout.terminal.cols, u16::MAX);

    let mut frame = Grid::new(
        rect(0, 0, frontend.size.num_cols, frontend.size.num_lines),
        Config::default().foreground,
        crate::panel::BACKGROUND,
    );
    for row in &mut frame.rows {
        for cell in &mut row.cells {
            cell.c = 'X';
        }
    }
    draw_separators(&mut frame, &snapshot, layout);

    let divider = layout.divider.unwrap();
    assert!(
        frame.rows[usize::from(divider.y)]
            .cells
            .iter()
            .all(|cell| cell.c == 'X')
    );
    assert!(
        frame.rows[usize::from(layout.footer.y)]
            .cells
            .iter()
            .all(|cell| cell.c == 'X')
    );
}

#[test]
fn stdout_hangup_child() {
    let Some(socket) = std::env::var_os("NEXTTY_TEST_OUTPUT_HANGUP_SOCKET") else {
        return;
    };
    run(
        Client::connect(std::path::Path::new(&socket)).unwrap(),
        Config::default(),
    )
    .unwrap();
    std::process::exit(0);
}

#[test]
fn stdout_hangup_detaches_even_while_stdin_remains_open() {
    use crate::wire::Peer;
    use std::os::unix::net::UnixListener;
    use std::process::{Command, Stdio};

    let socket = std::env::current_dir().unwrap().join(format!(
        "target/tui-output-hangup-{}.sock",
        std::process::id()
    ));
    let listener = UnixListener::bind(&socket).unwrap();
    let (input_master, input_slave) = pty();
    let (output_master, output_slave) = pty();
    for fd in [&input_master, &input_slave, &output_master, &output_slave] {
        assert_eq!(
            unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) },
            0
        );
    }
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "tui::tests::stdout_hangup_child", "--nocapture"])
        .env("NEXTTY_TEST_OUTPUT_HANGUP_SOCKET", &socket)
        .stdin(input_slave)
        .stdout(output_slave)
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut server = Peer::new(listener.accept().unwrap().0).unwrap();
    // Hang up once the TUI entered its screen; the test harness writes its banner first.
    let mut output = File::from(output_master);
    let mut bytes = Vec::new();
    while !bytes.windows(ENTER.len()).any(|part| part == ENTER) {
        let mut ready = crate::sys::watch(output.as_raw_fd(), libc::POLLIN);
        crate::sys::poll(std::slice::from_mut(&mut ready), 5000).unwrap();
        assert!(
            ready.revents & libc::POLLIN != 0,
            "TUI never entered its screen"
        );
        let mut buffer = [0; 4096];
        let count = output.read(&mut buffer).unwrap();
        bytes.extend_from_slice(&buffer[..count]);
    }
    drop(output);
    let exited = (0..500).any(|_| {
        std::thread::sleep(Duration::from_millis(1));
        child.try_wait().unwrap().is_some()
    });
    if !exited {
        child.kill().unwrap();
    }
    let result = child.wait_with_output().unwrap();
    std::fs::remove_file(socket).unwrap();
    assert!(exited, "TUI kept running after stdout hung up");
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(result.status.success(), "{stderr}");
    let actions: Vec<_> = std::iter::from_fn(|| server.next_action().ok().flatten())
        .filter(|action| !matches!(action, Action::ScreenRequest { .. }))
        .collect();
    assert!(matches!(actions[..], [Action::Resize(_)]));
    drop(input_master);
}

#[test]
fn raw_guard_restores_termios_and_receives_resize_notifications() {
    let (_master, slave) = pty();
    let termios = || {
        let mut termios: libc::termios = unsafe { std::mem::zeroed() };
        assert_eq!(
            unsafe { libc::tcgetattr(slave.as_raw_fd(), &mut termios) },
            0
        );
        termios
    };
    let original = termios();
    {
        let guard = TerminalGuard::enter(slave.as_raw_fd(), slave.as_raw_fd()).unwrap();
        assert_eq!(
            termios().c_lflag & (libc::ICANON | libc::ECHO | libc::ISIG),
            0
        );
        assert_eq!(
            unsafe { libc::pthread_kill(libc::pthread_self(), libc::SIGWINCH) },
            0
        );
        assert_eq!(guard.next_signal().unwrap(), Some(libc::SIGWINCH as u32));
        assert_eq!(guard.next_signal().unwrap(), None);
    }
    let restored = termios();
    assert_eq!(restored.c_iflag, original.c_iflag);
    assert_eq!(restored.c_oflag, original.c_oflag);
    assert_eq!(restored.c_lflag, original.c_lflag);
    assert_eq!(restored.c_cc, original.c_cc);
}

#[test]
fn clipboard_stream_crosses_chunk_boundaries_without_truncation() {
    let plain = vec![b'x'; OSC52_CHUNK_SIZE * 3 + 2];
    let mut transfer = ClipboardTransfer {
        reader: Box::new(io::Cursor::new(plain.clone())),
        target: b'c',
        incomplete: true,
        bytes: 0,
    };
    let mut output = Vec::new();
    assert!(transfer.step(&mut output).unwrap().is_none());
    let message = loop {
        if let Some(message) = transfer.step(&mut output).unwrap() {
            break message;
        }
    };
    assert!(message.contains(&format!("{} bytes", plain.len())));
    assert!(message.contains("incomplete"));
    assert!(output.starts_with(b"\x1b]52;c;"));
    assert!(output.ends_with(b"\x1b\\"));
    assert_eq!(
        crate::base64::decode_utf8(&output[7..output.len() - 2])
            .unwrap()
            .as_bytes(),
        plain
    );
}

#[test]
fn file_paste_edits_only_the_query_and_only_shift_enter_inserts_the_path() {
    let directory = std::env::current_dir()
        .unwrap()
        .join(format!("target/tui-file-input-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    let file = directory.join("quoted 'name 中文");
    std::fs::write(&file, b"preview").unwrap();
    let (client, mut peer) = pair(&[(1, "shell", TabActivity::Idle)], Some(directory.clone()));
    let mut frontend = Frontend::new(client, size(80, 24), Config::default()).unwrap();
    frontend.ui.files = Some(crate::files::FileNav::new(directory.clone()).unwrap());
    frontend.ui.files_open = true;
    frontend.ui.focus = Focus::Files;
    let pasted = "/hjkl\x1bq\n中文".repeat(1024);
    let target = frontend.ui.paste_target().unwrap();
    frontend.panel_paste(pasted.as_bytes(), target).unwrap();
    let files = frontend.ui.files.as_mut().unwrap();
    assert_eq!(
        files.query.as_ref().unwrap().text,
        "/hjklq中文".repeat(1024)
    );
    assert!(frontend.ui.files_open);
    assert!(actions(&mut frontend.client, &mut peer).is_empty());

    files.stop_search();
    let deadline = Instant::now() + Duration::from_secs(5);
    while files.searching() {
        files.poll().unwrap();
        assert!(Instant::now() < deadline, "file navigation did not finish");
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(files.selected().unwrap().path, file);
    frontend.panel_bytes(b"\r").unwrap();
    assert!(frontend.ui.file_preview_open());
    frontend.input(Input::Bytes(b"\x1b"[..].into())).unwrap();
    assert!(!frontend.ui.file_preview_open());
    assert!(matches!(
        actions(&mut frontend.client, &mut peer)[..],
        [Action::Resize(_)]
    ));
    frontend.panel_bytes(b"\x1b[13;2u").unwrap();
    assert!(frontend.ui.files_open);
    let [Action::Input { data, .. }] = &actions(&mut frontend.client, &mut peer)[..] else {
        panic!("Shift+Enter should insert the selected path once");
    };
    assert_eq!(
        data.as_slice(),
        format!("'{}'", file.display().to_string().replace('\'', "'\\''")).as_bytes()
    );
    drop(frontend);
    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn file_click_resizes_the_existing_pane_and_drag_only_edits_the_agent_draft() {
    use crate::files::tests::{Fixture, finish};
    let fixture = Fixture::new();
    let doc = fixture.file("a.rs");
    let reference = fixture.file("b file 中文.rs");
    std::fs::write(&doc, "first document").unwrap();
    std::fs::write(&reference, "second document").unwrap();
    let (client, mut peer) = pair(&[(1, "shell", TabActivity::Idle)], Some(fixture.0.clone()));
    let mut frontend = Frontend::new(client, size(120, 30), Config::default()).unwrap();
    frontend.ui.toggle_files(&frontend.client).unwrap();
    frontend.ui.toggle_agent();
    finish(frontend.ui.files.as_mut().unwrap());
    draw(&mut frontend);
    let full = frontend.layout().view.num_lines;
    mouse(&mut frontend, PointerKind::Press(0), 2, 1);
    mouse(&mut frontend, PointerKind::Release(0), 2, 1);
    finish(frontend.ui.files.as_mut().unwrap());
    draw(&mut frontend);
    let layout = frontend.layout();
    assert_eq!(layout.preview.rows + layout.view.num_lines, full);
    assert!(layout.preview.rows > 0);
    assert!(
        matches!(actions(&mut frontend.client, &mut peer)[..], [Action::Resize(s)] if s == layout.view)
    );
    let (area, _, row) = frontend.locate(layout.files.cols + 1, layout.preview.rows + 1);
    assert!(area == Area::Terminal && row == 1);
    frontend.panel_bytes("中\r\u{7f}".as_bytes()).unwrap();
    frontend.input(Input::PasteStart).unwrap();
    frontend
        .input(Input::PasteData(b"not a command\n".to_vec()))
        .unwrap();
    frontend.input(Input::PasteEnd).unwrap();
    frontend.panel_bytes(b"\x13").unwrap();
    assert_eq!(std::fs::read_to_string(&doc).unwrap(), "first document");
    assert_eq!(
        frontend.ui.files.as_ref().unwrap().preview.lines,
        ["first document"]
    );
    assert!(frontend.ui.file_preview_open());
    let session = frontend.ui.agent.active_mut();
    session.composer.insert("before after").unwrap();
    session.composer.cursor = 7;
    mouse(&mut frontend, PointerKind::Press(0), 2, 2);
    mouse(
        &mut frontend,
        PointerKind::Motion,
        layout.files.cols + 1,
        full - 1,
    );
    mouse(&mut frontend, PointerKind::Motion, layout.agent.x + 2, 2);
    assert!(frontend.ui.file_over_agent);
    assert!(frontend.ui.focus == Focus::Files);
    mouse(
        &mut frontend,
        PointerKind::Release(0),
        layout.agent.x + 2,
        2,
    );
    assert!(!frontend.ui.file_over_agent);
    assert!(frontend.ui.focus == Focus::Editor);
    assert_eq!(
        frontend.ui.agent.active().composer.input,
        format!(
            "before @{} after",
            serde_json::to_string(&reference).unwrap()
        )
    );
    assert_eq!(
        frontend.ui.files.as_ref().unwrap().preview_path.as_ref(),
        Some(&doc)
    );
    assert!(actions(&mut frontend.client, &mut peer).is_empty());
    frontend.input(Input::Alt(b'q')).unwrap();
    assert!(!frontend.running && !frontend.ui.modal());
}

#[test]
fn agent_editor_takes_whole_characters_and_replaces_invalid_bytes() {
    let (client, _server) = pair(&[(1, "shell", TabActivity::Idle)], None);
    let mut frontend = Frontend::new(client, size(80, 24), Config::default()).unwrap();
    frontend.ui.focus = Focus::Editor;
    frontend.ui.agent.open = true;
    let mut decoder = Decoder::default();
    for bytes in [&b"a\xff\xe4"[..], b"\xb8\xadb", "\x1béx".as_bytes()] {
        for event in decoder.feed(bytes, Instant::now()) {
            frontend.input(event).unwrap();
        }
    }
    assert_eq!(frontend.ui.agent.active().composer.input, "a\u{fffd}中béx");
    assert!(frontend.running);
}

#[test]
fn sparse_redraw_erases_old_text_and_keeps_styled_trailing_spaces() {
    use crate::core::{Cell, Row};
    let layout = Layout::new(
        size(40, 3),
        crate::ui::PanelLayout {
            terminal_columns: 40,
            file_width: 0,
            agent_width: 0,
            document: false,
        },
        0,
    );
    let pane = pane(1, 1, rect(0, 1, 40, 2));
    // The bytes that repaint pane row 0 over a host row holding stale text.
    let draw_row = |screen: &Screen| {
        let area = rect(0, 0, 40, 3);
        let mut previous = Grid::new(area, 0xcccccc, 0x202020);
        previous.text(0, 1, 1, "?", 0xcccccc, 0x202020);
        let mut grid = Grid::new(area, 0xcccccc, 0x202020);
        paint_row(
            &mut grid,
            screen,
            layout.pane_rect(pane.rect).unwrap(),
            0,
            (false, None),
        );
        let mut output = Vec::new();
        grid.ansi(&mut output, Some(&previous)).unwrap();
        output
    };
    let core = Core::new(size(40, 2), 0xeeeeee, 0x111111);
    let mut update = Update::capture(&core, true);
    let mut cells = vec![Cell::default(); 40];
    cells[0].c = 'x';
    cells[39].bg = Color::Indexed(1);
    update.rows[0].1 = Row::from_parts(cells, false, 1, Vec::new());
    let mut screen = Screen::default();
    screen.apply(update);
    let mut host = Core::new(size(40, 3), 0xcccccc, 0x202020);
    let mut parser = Parser::new();
    parser.advance(&mut host, b"\x1b[2;1Hold contents must disappear");
    parser.advance(&mut host, &draw_row(&screen));
    assert_eq!(host.row(1).cells[0].c, 'x');
    assert!(host.row(1).cells[1..].iter().all(|cell| cell.c == ' '));
    assert_eq!(
        host.row(1).cells[39].bg,
        Color::Spec(screen.color(Color::Indexed(1)))
    );

    screen.apply(Update::capture(&core, true));
    let output = draw_row(&screen);
    assert!(
        output.len() < 80,
        "empty rows should not emit a screenful of spaces"
    );
    parser.advance(&mut host, &output);
    let background = Color::Spec(screen.color(Color::Named(NamedColor::Background)));
    assert!(
        host.row(1)
            .cells
            .iter()
            .all(|cell| cell.c == ' ' && cell.bg == background)
    );
}

/// A frontend over one pane whose screen shows `rows` lines of text.
fn frontend_with_text(host: WindowSize, rows: u16) -> (Frontend, crate::wire::Peer, Core) {
    let (client, mut server) = pair(&[(1, "shell", TabActivity::Running)], None);
    let mut terminal = Core::new(size(80, rows), 0xcccccc, 0x202020);
    for row in 0..rows {
        let text = format!("\x1b[{};1Hrow {row:02} unchanged text", row + 1);
        Parser::new().advance(&mut terminal, text.as_bytes());
    }
    let state = Response::State(None, vec![(1, Update::capture(&terminal, true))], 0);
    server.send_response(state).unwrap();
    server.flush().unwrap();
    let mut frontend = Frontend::new(client, host, Config::default()).unwrap();
    frontend.poll().unwrap();
    (frontend, server, terminal)
}

#[test]
fn busy_send_accepts_one_followup_and_reports_a_full_slot_in_a_narrow_footer() {
    let (client, _peer) = pair(&[(1, "shell", TabActivity::Idle)], None);
    let mut frontend = Frontend::new(client, size(40, 18), Config::default()).unwrap();
    frontend.input(Input::Alt(b'a')).unwrap();
    frontend.ui.agent.active_mut().model.busy = true;
    frontend.panel_bytes("保留制表符\r".as_bytes()).unwrap();
    assert!(
        matches!(frontend.ui.agent.active().model.pending.as_slice(),
        [crate::workspace::AgentRequest::Send(send)] if send.input == "保留制表符")
    );
    frontend.panel_bytes("中文草稿\r".as_bytes()).unwrap();
    assert_eq!(frontend.ui.agent.active().model.pending.len(), 1);
    assert_eq!(frontend.ui.agent.active().composer.input, "中文草稿");
    let bar = frontend.ui.footer(&frontend.client, 40, None);
    assert!(bar.texts.iter().any(|t| t.text.contains("draft not sent")));
}

#[test]
fn search_reveals_terminal_under_compact_agent_without_losing_the_draft() {
    let host = size(60, 18);
    let (mut frontend, mut server, _) = frontend_with_text(host, 16);
    let mut screen = Core::new(host, 0xcccccc, 0x202020);
    let mut parser = Parser::new();
    frontend.input(Input::Alt(b'a')).unwrap();
    frontend.panel_bytes("保留草稿".as_bytes()).unwrap();
    parser.advance(&mut screen, &draw(&mut frontend));
    assert_ne!(screen.row(1).cells[0].c, 'r');
    frontend.input(Input::Alt(b'/')).unwrap();
    parser.advance(&mut screen, &draw(&mut frontend));
    assert_eq!(screen.row(1).cells[0].c, 'r');
    frontend.input(Input::Bytes(b"\x03"[..].into())).unwrap();
    frontend.input(Input::Bytes(b"\x1b"[..].into())).unwrap();
    parser.advance(&mut screen, &draw(&mut frontend));
    assert_ne!(screen.row(1).cells[0].c, 'r');
    assert!(frontend.ui.focus == Focus::Editor);
    assert_eq!(frontend.ui.agent.active().composer.input, "保留草稿");
    assert!(
        actions(&mut frontend.client, &mut server)
            .iter()
            .all(|a| !matches!(a, Action::Resize(_)))
    );
}

#[test]
fn terminal_motion_restores_link_and_tab_hover() {
    let host = size(80, 24);
    let (mut frontend, mut server, mut terminal) = frontend_with_text(host, 22);
    Parser::new().advance(&mut terminal, b"\x1b[Hhttps://example.com\x1b[K");
    let state = Response::State(None, vec![(1, Update::capture(&terminal, true))], 0);
    server.send_response(state).unwrap();
    server.flush().unwrap();
    frontend.poll().unwrap();
    let mut screen = Core::new(host, 0xcccccc, 0x202020);
    let mut parser = Parser::new();
    for _ in 0..2 {
        parser.advance(&mut screen, &draw(&mut frontend));
    }
    let mut motion = |column, row| {
        frontend.dirty = false;
        frontend.screen_dirty = false;
        mouse(&mut frontend, PointerKind::Motion, column, row);
        assert!(frontend.dirty || frontend.screen_dirty);
        parser.advance(&mut screen, &draw(&mut frontend));
        (screen.row(0).cells.clone(), screen.row(1).cells.clone())
    };
    let baseline = motion(40, 1);
    let link = motion(4, 1);
    assert_ne!(link.1[4].bg, baseline.1[4].bg);
    assert_eq!(motion(41, 1), baseline);
    let plus = baseline.0.iter().position(|cell| cell.c == '+').unwrap();
    assert_ne!(motion(plus as u16, 0).0, baseline.0);
    assert_eq!(motion(41, 1), baseline);
}

#[test]
fn nested_focus_changes_in_the_gutter_without_erasing_the_divider() {
    let (client, mut server) = pair(&[(1, "shell", TabActivity::Idle)], None);
    let host = size(80, 24);
    let mut snapshot = client.snapshot().unwrap().clone();
    snapshot.panes = vec![
        pane(1, 1, rect(0, 1, 39, 10)),
        pane(2, 1, rect(40, 1, 40, 10)),
        pane(3, 1, rect(0, 12, 80, 11)),
    ];
    let mut frontend = Frontend::new(client, host, Config::default()).unwrap();
    let mut screen = Core::new(host, 0xcccccc, 0x202020);
    let mut parser = Parser::new();
    for (id, mark, x, y) in [(1, '◂', 39, 6), (2, '▸', 39, 6), (3, '▾', 40, 11)] {
        snapshot.focused = id;
        server
            .send_response(Response::State(Some(snapshot.clone()), Vec::new(), 0))
            .unwrap();
        server.flush().unwrap();
        frontend.poll().unwrap();
        parser.advance(&mut screen, &draw(&mut frontend));
        assert_eq!(screen.row(y).cells[x].c, mark);
        assert_eq!(screen.row(11).cells[79].c, '─');
    }
}

#[test]
fn modal_overlays_restore_terminal_and_agent_rows_without_clearing_the_screen() {
    let host = size(100, 40);
    let (mut frontend, _server, _) = frontend_with_text(host, 22);
    frontend.ui.agent.open = true;
    frontend
        .ui
        .agent
        .active_mut()
        .composer
        .insert("keep this Agent draft")
        .unwrap();
    let mut screen = Core::new(host, 0xcccccc, 0x202020);
    let mut parser = Parser::new();
    let mut paint = |frontend: &mut Frontend| {
        let bytes = draw(frontend);
        assert!(!bytes.windows(4).any(|part| part == b"\x1b[2J"));
        assert!(bytes.starts_with(b"\x1b[?2026h") && bytes.ends_with(b"\x1b[?2026l"));
        parser.advance(&mut screen, &bytes);
        (0..host.num_lines)
            .map(|row| screen.row(usize::from(row)).cells.clone())
            .collect::<Vec<_>>()
    };
    let escape = || Input::Bytes(b"\x1b"[..].into());
    let baseline = paint(&mut frontend);
    frontend.input(Input::Alt(b'/')).unwrap();
    paint(&mut frontend);
    frontend.input(escape()).unwrap();
    assert_eq!(paint(&mut frontend), baseline);
    let tab = frontend.client.snapshot().unwrap().tabs[0].clone();
    assert!(!frontend.ui.request_close_tab(&tab));
    paint(&mut frontend);
    frontend.input(Input::Bytes(b"\t"[..].into())).unwrap();
    paint(&mut frontend);
    frontend.input(escape()).unwrap();
    assert_eq!(paint(&mut frontend), baseline);
}

#[test]
fn scrolling_matches_a_full_draw_with_and_without_the_agent_sidebar() {
    for agent in [false, true] {
        let host = size(if agent { 160 } else { 80 }, 24);
        let (mut frontend, mut server, mut terminal) = frontend_with_text(host, 22);
        if agent {
            frontend.ui.toggle_agent();
        }
        let mut screen = Core::new(host, 0xcccccc, 0x202020);
        let mut parser = Parser::new();
        for _ in 0..2 {
            parser.advance(&mut screen, &draw(&mut frontend));
        }
        frontend.dirty = false;
        for text in ["\r\n中e\u{301}\r\n", "\x1b[21;1H文\x1b[22;1Hnew", "\r\n"] {
            let previous = crate::screen::FrameState::new(&terminal);
            terminal.reset_damage();
            Parser::new().advance(&mut terminal, text.as_bytes());
            let update = Update::capture_since(&terminal, Some(&previous));
            server
                .send_response(Response::State(None, vec![(1, update)], 0))
                .unwrap();
            server.flush().unwrap();
            frontend.poll().unwrap();
            let bytes = draw(&mut frontend);
            assert!(!bytes.windows(9).any(|part| part == b"unchanged"));
            parser.advance(&mut screen, &bytes);
        }
        frontend.frame = None;
        let mut fresh = Core::new(host, 0xcccccc, 0x202020);
        Parser::new().advance(&mut fresh, &draw(&mut frontend));
        assert_eq!(screen.cursor(), fresh.cursor());
        for y in 0..screen.screen_lines() {
            assert_eq!(
                screen.row(y).cells,
                fresh.row(y).cells,
                "row {y}, agent {agent}"
            );
            assert_eq!(screen.row(y).extras(), fresh.row(y).extras());
        }
    }
}

#[test]
fn output_only_draw_repaints_damaged_rows_and_matches_a_full_draw() {
    let host = size(80, 24);
    let (mut frontend, mut server, mut terminal) = frontend_with_text(host, 22);
    let mut screen = Core::new(host, 0xcccccc, 0x202020);
    let mut parser = Parser::new();
    // The second full draw leaves the previous frame for incremental draws to diff against.
    for _ in 0..2 {
        parser.advance(&mut screen, &draw(&mut frontend));
    }

    terminal.reset_damage();
    Parser::new().advance(&mut terminal, b"\x1b[4;1Hhello\x1b[2;1H\x1b[K");
    let state = Response::State(None, vec![(1, Update::capture(&terminal, false))], 0);
    server.send_response(state).unwrap();
    server.flush().unwrap();
    frontend.poll().unwrap();
    frontend.dirty = false;
    let bytes = draw(&mut frontend);
    assert!(!bytes.windows(3).any(|part| part == b"row"), "{bytes:?}");
    parser.advance(&mut screen, &bytes);

    frontend.frame = None;
    let mut fresh = Core::new(host, 0xcccccc, 0x202020);
    Parser::new().advance(&mut fresh, &draw(&mut frontend));
    for row in 0..usize::from(host.num_lines) {
        let shown = |core: &Core| -> Vec<_> {
            core.row(row)
                .cells
                .iter()
                .map(|cell| (cell.c, cell.bg))
                .collect()
        };
        assert_eq!(shown(&screen), shown(&fresh), "row {row}");
    }
}
