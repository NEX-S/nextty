//! Offline replay through the native frontend. Only the example links this module.
use super::*;
use crate::core::Core;
use crate::editor::Document;
use crate::files::FileNav;
use crate::wire::Peer;
use crate::workspace::{
    AgentChange, AgentEvent, AgentMessage, AgentModelPatch, AgentRequest, AgentTool, TabActivity,
    TabView, ToolStatus,
};
use std::fs;
use std::path::Path;
use std::sync::Arc;

const SRC: &str = "src/limits.rs";
const TEST: &str = "tests/retry.rs";
const CHECK: &str = "cargo test --test retry";
const CASE: &str = "use workspace::Retry;\n\n#[test]\nfn stops_at_limit() {\n    assert!(!Retry::default().allows(3));\n}\n";
const HUNK: &str = " #[derive(Clone, Copy)]
 pub struct Retry {
-    pub limit: usize,
-    pub step: u64,
+    max_attempts: usize,
+    delay_ms: u64,
 }

 impl Retry {
-    pub fn allows(self, n: usize) -> bool {
-        n <= self.limit
+    pub fn allows(self, attempt: usize) -> bool {
+        attempt < self.max_attempts
     }

-    pub fn delay(self, n: usize) -> u64 {
-        if n == 0 {
-            return 0;
-        }
-        self.step * n as u64
+    pub fn delay(self, attempt: usize) -> u64 {
+        self.delay_ms.saturating_mul(attempt as u64)
     }
-}

-impl Default for Retry {
-    fn default() -> Self {
-        Retry {
-            limit: 3,
-            step: 100,
-        }
-    }
+    pub const fn new(max_attempts: usize) -> Self {
+        Self {
+            max_attempts,
+            delay_ms: 100,
+        }
+    }
+}
+
+impl Default for Retry {
+    fn default() -> Self {
+        Self::new(3)
+    }
 }";

fn source(after: bool) -> String {
    let mut code = String::new();
    for line in HUNK
        .lines()
        .filter(|line| !line.starts_with(if after { '-' } else { '+' }))
    {
        code.push_str(line.get(1..).unwrap_or_default());
        code.push('\n');
    }
    code
}

fn change() -> AgentChange {
    let count = |prefix| HUNK.lines().filter(|line| line.starts_with(prefix)).count() as u32;
    let (added, removed) = (count('+'), count('-'));
    let context = HUNK.lines().count() as u32 - added - removed;
    let hunk = HUNK
        .lines()
        .map(|line| if line.is_empty() { " " } else { line })
        .collect::<Vec<_>>()
        .join("\n");
    AgentChange {
        turn: 1,
        tool_id: "write".into(),
        path: SRC.into(),
        added,
        removed,
        diff: format!(
            "@@ -1,{} +1,{} @@\n{hunk}",
            removed + context,
            added + context
        ),
        truncated: false,
    }
}

fn message(role: &str, text: &str, id: Option<&str>) -> AgentMessage {
    AgentMessage {
        turn: 1,
        role: role.into(),
        text: text.into(),
        id: id.map(str::to_owned),
        tool: None,
    }
}

// The preview peer only sends model updates. It never starts an owner or runs a command.
fn replay(f: &mut Frontend, peer: &mut Peer, stage: usize) -> io::Result<()> {
    let tool = |name: &str, label: &str, status, text: &str, id: &str, elapsed_ms| AgentMessage {
        tool: Some(AgentTool {
            name: name.to_owned(),
            label: label.into(),
            status,
            elapsed_ms,
            exit_code: match (name, status) {
                ("shell", ToolStatus::Failed) => Some(101),
                ("shell" | "terminal_read", ToolStatus::Success) => Some(0),
                _ => None,
            },
        }),
        ..message("Tool", text, Some(id))
    };
    let say = |text| message("Agent", text, None);
    let delegate = |status, text| {
        tool(
            "delegate",
            "agent bounds, tests",
            status,
            text,
            "children",
            None,
        )
    };
    let watch = |status, text| {
        tool(
            "terminal_read",
            &format!("monitor {CHECK}"),
            status,
            text,
            "watch",
            None,
        )
    };
    let mut patch = AgentModelPatch {
        busy: stage < 4,
        ..Default::default()
    };
    match stage {
        0 => {
            patch.changes = Some(Arc::new(vec![]));
            patch.messages = vec![
                message(
                    "You",
                    "Fix the retry limit and run the boundary test.",
                    None,
                ),
                say("I'll check how the limit is enforced and what the test expects."),
                delegate(
                    ToolStatus::Running,
                    "● bounds: Is attempt 3 allowed?\nYes. The condition uses <=.\nSources: src/limits.rs\n\n○ tests: Which attempts are valid?",
                ),
            ];
        }
        1 => {
            patch.start = 2;
            patch.messages = vec![
                delegate(
                    ToolStatus::Success,
                    "● bounds: Is attempt 3 allowed?\nYes. The condition uses <=.\nSources: src/limits.rs\n\n● tests: Which attempts are valid?\nOnly 0, 1 and 2.\nSources: tests/retry.rs",
                ),
                tool(
                    "shell",
                    CHECK,
                    ToolStatus::Failed,
                    "stops_at_limit ... FAILED\nexit 101",
                    "first-test",
                    Some(800),
                ),
                say("The fourth attempt is getting through. I'll change the boundary."),
                tool(
                    "edit_file",
                    "write",
                    ToolStatus::Running,
                    SRC,
                    "write",
                    None,
                ),
            ];
        }
        2 => {
            patch.start = 5;
            patch.changes = Some(Arc::new(vec![change()]));
            patch.messages = vec![
                tool(
                    "edit_file",
                    "write",
                    ToolStatus::Success,
                    SRC,
                    "write",
                    None,
                ),
                tool("shell", CHECK, ToolStatus::Running, CHECK, "retest", None),
                watch(
                    ToolStatus::Running,
                    "Pane 1 / command #18 · waiting up to 30s",
                ),
            ];
        }
        3 => {
            patch.start = 6;
            patch.messages = vec![
                tool(
                    "shell",
                    CHECK,
                    ToolStatus::Success,
                    "stops_at_limit ... ok\nexit 0",
                    "retest",
                    Some(3100),
                ),
                watch(
                    ToolStatus::Success,
                    "Pane 1 / command #18 · exit 0\nrunning 1 test\ntest stops_at_limit ... ok",
                ),
                say("The limit now allows exactly three attempts."),
            ];
        }
        4 => {
            patch.start = 8;
            patch.prefix_bytes = f.ui.agent.active().model.messages[8].text.len() as u32;
            patch.messages = vec![say(" The boundary test passed.")];
        }
        _ => unreachable!(),
    }
    peer.send_response(crate::wire::Response::Agent(AgentEvent::Model(patch)))?;
    peer.flush()?;
    f.client.poll()?;
    f.ui.poll_agent(&mut f.client, &f.config)?;
    if stage == 0 || stage == 2 {
        let code = source(stage == 2);
        let nav = f.ui.files.as_mut().unwrap();
        fs::write(nav.directory().join(SRC), &code)?;
        nav.preview.doc = Some(Document::new(&code));
    }
    Ok(())
}

fn fixture(
    parent: &Path,
    size: WindowSize,
) -> io::Result<(Frontend, std::os::unix::net::UnixStream)> {
    let root = parent.join("workspace");
    fs::create_dir(&root)?;
    for directory in ["src", "tests"] {
        fs::create_dir(root.join(directory))?;
    }
    for (name, body) in [
        (SRC, source(false).as_str()),
        (TEST, CASE),
        ("src/lib.rs", "mod limits;\npub use limits::Retry;\n"),
        (
            "Cargo.toml",
            "[package]\nname = \"workspace\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
        ),
    ] {
        fs::write(root.join(name), body)?;
    }
    let snapshot = Snapshot {
        name: "workspace".into(),
        controller: true,
        focused: 1,
        active_tab: 1,
        tabs: vec![TabView {
            id: 1,
            title: "workspace".into(),
            activity: TabActivity::Idle,
        }],
        panes: vec![PaneView {
            id: 1,
            title: "bash".into(),
            tab: 1,
            rect: rect(0, 1, u16::MAX, u16::MAX),
            cwd: Some("workspace".into()),
            process: Default::default(),
            blocks: vec![],
            command_blocks: vec![],
            input_generation: 0,
            shell_prompt: None,
        }],
    };
    let (client, socket) = Client::preview(snapshot)?;
    let mut f = Frontend::new(client, size, Config::load(None)?)?;
    let mut nav = FileNav::new(root)?;
    let finish = |nav: &mut FileNav| -> io::Result<()> {
        while nav.searching() {
            crate::sys::poll(&mut [crate::sys::watch(nav.fd(), libc::POLLIN)], -1)?;
            nav.poll()?;
        }
        Ok(())
    };
    finish(&mut nav)?;
    for name in ["src", "tests"] {
        let index = nav
            .scan
            .entries
            .iter()
            .position(|e| e.path.ends_with(name))
            .unwrap();
        nav.move_selection(index as isize - nav.selection() as isize);
        nav.enter_selected();
        finish(&mut nav)?;
    }
    let path = nav.directory().join(SRC);
    let index = nav
        .scan
        .entries
        .iter()
        .position(|e| e.path == path)
        .unwrap();
    nav.move_selection(index as isize - nav.selection() as isize);
    nav.preview_path = Some(path);
    f.ui.files = Some(nav);
    f.ui.files_open = true;
    f.ui.agent.open = true;
    f.ui.focus = Focus::Editor;
    Ok((f, socket))
}

fn screen(f: &mut Frontend, stage: usize) {
    let mut core = Core::new(f.layout().view, f.config.foreground, f.config.background);
    let output = if stage < 2 {
        "$ cargo test --test retry\r\ntest stops_at_limit ... \x1b[31mFAILED\x1b[0m\r\n\r\nworkspace $ "
    } else if stage == 2 {
        "$ cargo test --test retry\r\nrunning 1 test\r\n"
    } else {
        "$ cargo test --test retry\r\ntest stops_at_limit ... \x1b[32mok\x1b[0m\r\n\r\nworkspace $ "
    };
    crate::vt::Parser::new().advance(&mut core, output.as_bytes());
    f.client
        .snapshot_and_screens_mut()
        .unwrap()
        .1
        .entry(1)
        .or_default()
        .apply(crate::screen::Update::capture_live(&core));
}

pub fn run(root: &Path) -> io::Result<()> {
    let guard = TerminalGuard::enter(0, 1)?;
    let (mut f, socket) = fixture(root, terminal_size(1)?)?;
    let mut peer = Peer::new(socket)?;
    let mut stage = 0;
    replay(&mut f, &mut peer, 0)?;
    crate::sys::check(unsafe {
        libc::fcntl(1, libc::F_SETFL, guard.output_flags & !libc::O_NONBLOCK)
    })?;
    let mut out = io::stdout().lock();
    out.write_all(ENTER)?;
    let mut decoder = Decoder::default();
    let mut redraw = true;
    let mut started = Instant::now();
    let moments = [3200, 4700, 7800, 8250].map(Duration::from_millis);
    while f.running {
        if redraw {
            screen(&mut f, stage);
            f.dirty = true;
            let mut bytes = Vec::new();
            f.draw(&mut bytes)?;
            out.write_all(&bytes)?;
            out.flush()?;
        }
        let now = Instant::now();
        let stats = &mut f.ui.resources.stats;
        let timeout = [
            decoder.timeout(now),
            stats.deadline().map(|t| t.saturating_duration_since(now)),
            moments
                .get(stage)
                .map(|&t| (started + t).saturating_duration_since(now)),
        ]
        .into_iter()
        .flatten()
        .min()
        .unwrap_or(Duration::ZERO);
        let mut fds = [
            crate::sys::watch(0, libc::POLLIN),
            crate::sys::watch(guard.signals.as_raw_fd(), libc::POLLIN),
            crate::sys::watch(stats.fd(), libc::POLLIN),
            crate::sys::watch(f.ui.agent.layout_fd(), libc::POLLIN),
        ];
        crate::sys::poll(&mut fds, timeout.as_millis().max(1) as i32)?;
        if fds[0].revents & (libc::POLLHUP | libc::POLLERR) != 0 {
            return Ok(());
        }
        redraw = stats.refresh(Some(root), true, fds[2].revents != 0)?;
        if fds[3].revents != 0 {
            redraw |= f.ui.agent.poll_layout()?;
        }
        while let Some(signal) = guard.next_signal()? {
            if signal != libc::SIGWINCH as u32 {
                return Ok(());
            }
            f.size = terminal_size(1)?;
            f.frame = None;
            redraw = true;
        }
        if moments.get(stage).is_some_and(|&t| started.elapsed() >= t) {
            stage += 1;
            replay(&mut f, &mut peer, stage)?;
            redraw = true;
        }
        let mut events = Vec::new();
        if fds[0].revents & libc::POLLIN != 0 {
            let mut buf = [0u8; 4096];
            let n = io::stdin().read(&mut buf)?;
            if n == 0 {
                return Ok(());
            }
            events = decoder.feed(&buf[..n], Instant::now());
        }
        events.extend(decoder.expire(Instant::now()));
        for event in events {
            redraw = true;
            match event {
                Input::Alt(b'r') => {
                    stage = 0;
                    started = Instant::now();
                    f.ui.diff = None;
                    if f.ui.focus == Focus::Diff {
                        f.ui.focus = Focus::Editor;
                    }
                    f.ui.agent.active_mut().model.scroll = 0;
                    replay(&mut f, &mut peer, stage)?;
                }
                Input::Bytes(ref bytes) if bytes.contains(&3) => return Ok(()),
                Input::Alt(b'm' | b'a') => f.input(event)?,
                Input::Mouse(e)
                    if {
                        let (area, _, _) = f.locate(e.column, e.row);
                        matches!(
                            area,
                            Area::Agent
                                | Area::Overlay
                                | Area::Monitor
                                | Area::Divider
                                | Area::Footer
                        ) || f.ui.diff.is_some() && f.layout().preview.contains(e.column, e.row)
                    } =>
                {
                    f.input(event)?
                }
                Input::Bytes(_) | Input::PasteStart | Input::PasteData(_) | Input::PasteEnd
                    if f.ui.input_target().is_some() =>
                {
                    f.input(event)?
                }
                _ => (),
            }
            // A send uses the real editor and only changes the offline transcript.
            let session = f.ui.agent.active_mut();
            if let Some(AgentRequest::Send(send)) = session.model.pending.pop() {
                let messages = &session.model.messages;
                let start = send
                    .rewind
                    .and_then(|turn| messages.iter().position(|m| m.turn == turn))
                    .unwrap_or(messages.len());
                let turn = messages.last().map_or(1, |m| m.turn + 1);
                let patch = AgentModelPatch {
                    session: send.session,
                    start: start as u32,
                    messages: vec![
                        AgentMessage {
                            turn,
                            ..message("You", &send.input, None)
                        },
                        AgentMessage {
                            turn,
                            ..message("Context", "Offline preview: no model request sent.", None)
                        },
                    ],
                    ..Default::default()
                };
                peer.send_response(crate::wire::Response::Agent(AgentEvent::Model(patch)))?;
                peer.flush()?;
                f.client.poll()?;
                f.ui.poll_agent(&mut f.client, &f.config)?;
            }
        }
    }
    Ok(())
}
