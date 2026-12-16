use super::*;
use std::time::{Duration, Instant};

fn terminal_client() -> (crate::workspace::Client, crate::wire::Peer) {
    let path = std::env::temp_dir().join(format!(
        "nextty-open-test-{}-{}.sock",
        std::process::id(),
        crate::agent::NEXT_REQUEST.fetch_add(1, Ordering::Relaxed),
    ));
    let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
    let client = crate::workspace::Client::connect(&path).unwrap();
    let (stream, _) = listener.accept().unwrap();
    std::fs::remove_file(path).unwrap();
    (client, crate::wire::Peer::new(stream).unwrap())
}

fn tool_request(
    tool: Tool,
    pane: u64,
    input: Value,
) -> (ToolRequest, oneshot::Receiver<anyhow::Result<Value>>) {
    let (reply, receiver) = oneshot::channel();
    let request = ToolRequest {
        id: "test-edit".into(),
        tool,
        pane,
        input,
        canceled: Arc::new(AtomicBool::new(false)),
        reply,
    };
    (request, receiver)
}

fn result(receiver: oneshot::Receiver<anyhow::Result<Value>>) -> Value {
    receiver.blocking_recv().unwrap().unwrap()
}

#[test]
fn slow_owner_can_resume_a_burst_or_abort_with_a_receipt_outstanding() {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;

    // Keep the HTTP route, dummy key and session journal private to this test.
    if std::env::var_os("NEXTTY_BURST_TEST").is_none() {
        let dir = std::env::temp_dir().join(format!("nextty-burst-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let result = std::process::Command::new("/proc/self/exe")
            .args(["--exact", thread::current().name().unwrap()])
            .env_clear()
            .env("NEXTTY_BURST_TEST", "1")
            .env("LLMUX_API_KEY", "fixture")
            .env("XDG_STATE_HOME", &dir)
            .current_dir(&dir)
            .output()
            .unwrap();
        std::fs::remove_dir_all(dir).unwrap();
        assert!(result.status.success(), "{result:?}");
        return;
    }

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let config = AgentConfig {
        base_url: Some(format!("http://{}", listener.local_addr().unwrap())),
        max_retries: 0,
        ..AgentConfig::default()
    };
    let root = std::env::current_dir().unwrap();
    let send = crate::workspace::AgentSend {
        session: 1,
        pane: 7,
        input: "test".into(),
        rewind: None,
        basket: vec![],
    };
    let text = "界".repeat(40_000);
    let delta = json!({"type":"response.output_text.delta","delta":text});
    let calls = ["first", "second"].map(|id| {
        json!({
            "type":"function_call","call_id":id,"name":"shell",
            "arguments":json!({"pane":7,"command":"x".repeat(64 * 1024)}).to_string()
        })
    });
    let complete =
        json!({"type":"response.completed","response":{"status":"completed","output":calls}});
    for stop_during_stream in [true, false] {
        let mut harness =
            Harness::start(&config, &root, Some("fixture"), ModelSettings::default()).unwrap();
        harness.send(1, &send, json!({}), &root, false).unwrap();
        let mut fd = [crate::sys::watch(listener.as_raw_fd(), libc::POLLIN)];
        crate::sys::poll(&mut fd, 5000).unwrap();
        assert_ne!(fd[0].revents, 0);
        let (mut stream, _) = listener.accept().unwrap();
        let mut request = BufReader::new(&stream);
        let mut len = 0;
        for line in request.by_ref().lines() {
            let line = line.unwrap();
            if line.is_empty() {
                break;
            }
            if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length: ") {
                len = value.parse().unwrap();
            }
        }
        request.read_exact(&mut vec![0; len]).unwrap();
        write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\ndata: {delta}\n\n").unwrap();
        let wait = |ready: fn(&Pending) -> bool| {
            let start = Instant::now();
            while !ready(&harness.events.queue.lock().unwrap()) {
                assert!(start.elapsed() < Duration::from_secs(5));
                thread::sleep(Duration::from_millis(1));
            }
        };
        wait(Pending::full);
        if stop_during_stream {
            harness.abort();
            wait(|q| matches!(q.events.last(), Some(Event::Aborted)));
            assert!(matches!(harness.poll().as_slice(),
                [Event::Accepted, Event::ReplyText(prefix), Event::Aborted] if prefix.len() < text.len()));
            continue;
        }
        let first = harness.poll();
        let [Event::Accepted, Event::ReplyText(prefix)] = first.as_slice() else {
            panic!()
        };
        writeln!(stream, "data: {complete}\n").unwrap();
        wait(|q| matches!(q.events.last(), Some(Event::Request(_))));
        // Take only the request. Leave the large tool label queued until after the receipt.
        let Some(Event::Request(request)) = harness.events.queue.lock().unwrap().events.pop()
        else {
            panic!()
        };
        request.check().unwrap();
        assert!(harness.events.queue.lock().unwrap().full());
        harness.abort();
        assert!(request.check().is_err());
        wait(|q| matches!(q.events.last(), Some(Event::Message("Context", _))));
        request.respond(Ok(json!({"command":37})), None);
        wait(|q| matches!(q.events.last(), Some(Event::Aborted)));
        let rest = harness.poll();
        let [
            Event::ReplyText(tail),
            Event::Tool { id, .. },
            Event::Message("Context", _),
            Event::Receipt {
                id: receipt,
                shell: Some((7, 37)),
                ..
            },
            Event::Aborted,
        ] = rest.as_slice()
        else {
            panic!()
        };
        assert_eq!(prefix.clone() + tail, text);
        assert_eq!(id, "first");
        assert_eq!(receipt, id);
    }
}

/// Answers the client's frame request with pane 7, optionally at an idle shell prompt.
fn terminal_frame(
    client: &mut crate::workspace::Client,
    peer: &mut crate::wire::Peer,
    prompt: Option<u64>,
) {
    use crate::workspace::{Action, PaneView, Snapshot};
    client.request_screen().unwrap();
    client.flush().unwrap();
    let mut request = None;
    while let Some(action) = peer.next_action().unwrap() {
        if let Action::ScreenRequest { request: id, .. } = action {
            request = Some(id);
        }
    }
    let size = crate::core::WindowSize {
        num_cols: 20,
        num_lines: 4,
        cell_width: 0,
        cell_height: 0,
    };
    let core = crate::core::Core::new(size, 0, 0);
    let pane = PaneView {
        id: 7,
        tab: 7,
        rect: crate::panel::rect(0, 0, 20, 4),
        title: "shell".into(),
        cwd: None,
        process: Arc::default(),
    };
    let snapshot = Snapshot {
        name: "test".into(),
        controller: true,
        focused: 1,
        active_tab: 1,
        tabs: Vec::new(),
        panes: vec![pane],
    };
    let mut update = crate::screen::Update::capture_live(&core);
    update.shell.input_generation = 4;
    update.shell.prompt = prompt;
    let screens = vec![(7, update)];
    let state = crate::wire::Response::State(Some(snapshot), screens, request.unwrap());
    peer.send_response(state).unwrap();
    peer.flush().unwrap();
    client.poll().unwrap();
    assert!(!client.screen_stale());
}

// Starts open_terminal from pane 1, acknowledges new pane 7 and delivers its first frame.
fn open_terminal(
    client: &mut crate::workspace::Client,
    peer: &mut crate::wire::Peer,
) -> (
    crate::agent::Agent,
    oneshot::Receiver<anyhow::Result<Value>>,
) {
    use crate::agent::{Agent, Stage};
    let mut agent = Agent::default();
    let (request, result) = tool_request(Tool::OpenTerminal, 1, json!({"pane":1}));
    agent.begin(request, client);
    let Stage::NewTerminal { id } = agent.operation.as_ref().unwrap().stage else {
        panic!()
    };
    let ack = &mut crate::workspace::Response::AgentNewTab {
        request: id,
        result: Ok(7),
    };
    agent.handle_event(ack, client);
    terminal_frame(client, peer, None);
    (agent, result)
}

#[test]
fn new_terminal_waits_for_prompt_then_authorizes_shell_without_another_read() {
    use crate::workspace::Action;
    let (mut client, mut peer) = terminal_client();
    let (mut agent, mut receiver) = open_terminal(&mut client, &mut peer);
    agent.advance(&mut client);
    assert!(matches!(
        receiver.try_recv(),
        Err(oneshot::error::TryRecvError::Empty)
    ));
    assert!(agent.deadline().is_some());
    terminal_frame(&mut client, &mut peer, Some(9));
    agent.advance(&mut client);
    let value = result(receiver);
    assert_eq!(
        (&value["created"], &value["pane"]),
        (&json!(true), &json!(7))
    );
    assert_eq!(value["shell_prompt"], 9);
    assert!(value["screen"].is_object());
    assert_eq!(agent.observed_input.get(&7), Some(&4));
    assert!(!agent.observed_input.contains_key(&1));

    let (request, _result) = tool_request(Tool::Shell, 7, json!({"command":"printf verified"}));
    agent.begin_ready(request, &mut client);
    client.flush().unwrap();
    let Some(Action::AgentInput {
        pane,
        generation,
        prompt,
        ..
    }) = peer.next_action().unwrap()
    else {
        panic!()
    };
    assert_eq!((pane, generation, prompt), (7, 4, Some(9)));
}

#[test]
fn new_terminal_timeout_does_not_invent_prompt_and_cancel_keeps_creation() {
    use crate::agent::Stage;
    for finish in ["timeout", "cancel", "close"] {
        let (mut client, mut peer) = terminal_client();
        let (mut agent, receiver) = open_terminal(&mut client, &mut peer);
        let operation = agent.operation.as_mut().unwrap();
        match finish {
            "timeout" => {
                operation.stage = Stage::NewTerminalOutput {
                    until: Instant::now(),
                }
            }
            "cancel" => operation.request.canceled.store(true, Ordering::Release),
            _ => agent.close(&mut client).unwrap(),
        }
        agent.advance(&mut client);
        assert!(agent.operation.is_none());
        let value = result(receiver);
        assert_eq!(
            (&value["created"], &value["pane"]),
            (&json!(true), &json!(7))
        );
        if finish == "timeout" {
            assert_eq!(value["shell_prompt"], Value::Null);
            assert_eq!(value["outcome"], "timeout");
            let shell = json!({"command":"printf too-early"});
            let (request, receiver) = tool_request(Tool::Shell, 7, shell);
            agent.begin_ready(request, &mut client);
            assert!(receiver.blocking_recv().unwrap().is_err());
        } else {
            assert!(value["observation_error"].is_string());
        }
    }
}

#[test]
fn accepted_input_observation_ends_without_a_fresh_frame() {
    use crate::agent::{Agent, Operation, Stage};
    use crate::workspace::Response;
    for cancel in [false, true] {
        let (mut client, _peer) = terminal_client();
        let mut agent = Agent::default();
        let (request, receiver) = tool_request(Tool::Input, 7, json!({"text":"x"}));
        let stage = Stage::Input {
            id: 42,
            generation: 4,
            before: 0,
        };
        agent.operation = Some(Operation { request, stage });
        let accepted = &mut Response::AgentInput {
            request: 42,
            result: Ok(None),
        };
        agent.handle_event(accepted, &mut client);
        assert!(client.screen_stale());
        let operation = agent.operation.as_mut().unwrap();
        if cancel {
            operation.request.canceled.store(true, Ordering::Release);
        } else if let Stage::InputOutput { until, .. } = &mut operation.stage {
            *until = Instant::now();
        }
        agent.advance(&mut client);
        let value = result(receiver);
        assert_eq!(value["input_queued"], true);
        assert!(value["observation_error"].is_string());
        assert!(value.get("screen").is_none());
        assert!(agent.operation.is_none());
    }
}

#[test]
fn terminal_wait_deadlines_do_not_depend_on_pending_frames() {
    use crate::agent::{Agent, Operation, Stage};
    for (tool, source, command) in [
        (Tool::Read, "screen", None),
        (Tool::Read, "history", None),
        (Tool::Read, "command", Some(37)),
        (Tool::Shell, "command", Some(37)),
    ] {
        let (mut client, mut peer) = terminal_client();
        terminal_frame(&mut client, &mut peer, Some(9));
        let mut agent = Agent::default();
        agent.observed_input.insert(7, 1);
        agent.observed_activity.insert(7, 2);
        let (request, mut receiver) = tool_request(tool, 7, json!({"source":source,"wait":1}));
        let until = Instant::now() + Duration::from_secs(1);
        let stage = match command {
            Some(command) => Stage::Command { command, until },
            None => Stage::Change { until },
        };
        agent.operation = Some(Operation { request, stage });
        client.refresh_screen().unwrap();
        assert_eq!(agent.deadline(), Some(until));
        agent.advance(&mut client);
        assert!(matches!(
            receiver.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ));
        let (Stage::Command { until, .. } | Stage::Change { until }) =
            &mut agent.operation.as_mut().unwrap().stage
        else {
            panic!()
        };
        *until = Instant::now();
        agent.advance(&mut client);
        if tool == Tool::Shell {
            let value = result(receiver);
            assert_eq!(
                (&value["input_queued"], &value["command"]),
                (&json!(true), &json!(37))
            );
            assert!(value["observation_error"].is_string());
        } else {
            let error = receiver
                .blocking_recv()
                .unwrap()
                .unwrap_err()
                .downcast::<io::Error>()
                .unwrap();
            assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        }
        assert_eq!(agent.observed_input.get(&7), Some(&1));
        assert_eq!(agent.observed_activity.get(&7), Some(&2));
        assert!(agent.operation.is_none());
    }
}

#[test]
fn stopping_a_shell_observation_keeps_the_accepted_command() {
    use crate::agent::{Agent, Operation, Stage};
    let (mut client, _peer) = terminal_client();
    let mut agent = Agent::default();
    let (request, receiver) = tool_request(Tool::Shell, 7, json!({"command":"make"}));
    let until = Instant::now() + Duration::from_secs(60);
    let stage = Stage::Command { command: 37, until };
    agent.operation = Some(Operation { request, stage });
    agent.close(&mut client).unwrap();
    let value = result(receiver);
    assert_eq!(
        (&value["input_queued"], &value["command"]),
        (&json!(true), &json!(37))
    );
    assert!(value["observation_error"].is_string());
}

#[test]
fn canceled_shell_acknowledgement_does_not_return_a_stale_screen() {
    use crate::agent::{Agent, Operation, Stage};
    use crate::workspace::Response;
    let (mut client, mut peer) = terminal_client();
    terminal_frame(&mut client, &mut peer, Some(9));
    let mut agent = Agent::default();
    let (request, receiver) = tool_request(Tool::Shell, 7, json!({"command":"make"}));
    request.canceled.store(true, Ordering::Release);
    agent.operation = Some(Operation {
        request,
        stage: Stage::Input {
            id: 42,
            generation: 4,
            before: 0,
        },
    });
    agent.handle_event(
        &mut Response::AgentInput {
            request: 42,
            result: Ok(Some(37)),
        },
        &mut client,
    );
    let value = result(receiver);
    assert_eq!(
        value,
        json!({"input_queued":true,"command":37,"observation_error":"Stopped by user"})
    );
}

#[test]
fn oversized_observations_keep_only_acknowledged_actions() {
    use crate::agent::{Operation, Stage};
    let until = Instant::now();
    for (tool, stage, facts) in [
        (
            Tool::OpenTerminal,
            Stage::NewTerminalOutput { until },
            Some(json!({"created":true,"pane":7})),
        ),
        (
            Tool::Input,
            Stage::InputOutput { before: 0, until },
            Some(json!({"input_queued":true})),
        ),
        (
            Tool::Shell,
            Stage::Read {
                id: 1,
                command: Some(37),
                before: 0,
                outcome: "timeout",
            },
            Some(json!({"input_queued":true,"command":37})),
        ),
        (Tool::Read, Stage::Command { command: 37, until }, None),
    ] {
        let (request, receiver) = tool_request(tool, 7, json!({}));
        let observation = json!({"screen":{"rows":[[0, "终".repeat(TOOL_OUTPUT_LIMIT / 3)]]}});
        Operation { request, stage }.respond(Ok(observation));
        let result = receiver.blocking_recv().unwrap();
        if let Some(facts) = facts {
            let mut value = result.unwrap();
            let error = value
                .as_object_mut()
                .unwrap()
                .remove("observation_error")
                .unwrap();
            assert!(error.as_str().unwrap().contains("64 KiB"));
            assert_eq!(value, facts);
        } else {
            assert_eq!(
                result.unwrap_err().to_string(),
                "Terminal result exceeds 64 KiB"
            );
        }
    }
}

#[test]
fn waiting_without_an_activity_baseline_does_not_report_a_change() {
    let (mut client, mut peer) = terminal_client();
    terminal_frame(&mut client, &mut peer, Some(9));
    let mut agent = crate::agent::Agent::default();
    let wait = json!({"source":"screen","wait":30});
    let (request, mut receiver) = tool_request(Tool::Read, 7, wait);
    agent.begin_ready(request, &mut client);
    agent.advance(&mut client);
    assert!(matches!(
        receiver.try_recv(),
        Err(oneshot::error::TryRecvError::Empty)
    ));
}

#[test]
fn non_utf8_search_paths_do_not_alias_printable_names_or_drop_matches() {
    use crate::agent::{Agent, Operation, Stage};
    use crate::agent_files::{FileMatch, FileResult};
    use crate::workspace::Response;
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let (mut client, _peer) = terminal_client();
    let (request, receiver) = tool_request(Tool::SearchFiles, 7, json!({}));
    let mut agent = Agent {
        operation: Some(Operation {
            request,
            stage: Stage::File { id: 42 },
        }),
        ..Agent::default()
    };
    let matches = [OsStr::from_bytes(b"a\xff"), OsStr::new("a�")].map(|path| FileMatch {
        path: path.into(),
        line: 1,
        text: "needle".into(),
    });
    let mut event = Response::AgentFile {
        request: 42,
        result: Ok(FileResult::Search {
            path: ".".into(),
            matches: matches.into(),
            truncated: false,
        }),
    };
    agent.handle_event(&mut event, &mut client);
    assert_eq!(
        result(receiver)["matches"],
        json!([
            {"path":null,"line":1,"text":"needle"}, {"path":"a�","line":1,"text":"needle"}
        ])
    );
}

#[test]
fn committed_file_diff_keeps_its_tool_identity_without_expanding_model_result() {
    use crate::agent::{Agent, Operation, Stage};
    use crate::workspace::{AgentChange, FileResult, Response};
    let (mut client, _peer) = terminal_client();
    let mut agent = Agent {
        turn: 5,
        ..Agent::default()
    };
    agent.message("You", "edit the file".into());
    agent.patch();
    let edit = json!({"pane":7,"path":"a.rs","old_text":"old","new_text":"new"});
    let (request, receiver) = tool_request(Tool::EditFile, 7, edit);
    let stage = Stage::File { id: 42 };
    agent.operation = Some(Operation { request, stage });
    agent.close(&mut client).unwrap();
    agent.advance(&mut client);
    let change = AgentChange {
        path: "a.rs".into(),
        added: 1,
        removed: 1,
        diff: "@@ -1 +1 @@\n-old\n+new\n".into(),
        ..AgentChange::default()
    };
    let base = nextty_agent_core::files::version(b"new\n");
    let edited = &mut Response::AgentFile {
        request: 42,
        result: Ok(FileResult::Edited {
            change,
            base: base.clone(),
        }),
    };
    agent.handle_event(edited, &mut client);
    assert!(agent.dirty);
    let patch = agent.patch();
    assert!(patch.messages.is_empty());
    assert!(patch.changes.is_some());
    assert_eq!(
        (agent.changes[0].tool_id.as_str(), agent.changes[0].turn),
        ("test-edit", 5)
    );
    assert_eq!(
        result(receiver),
        json!({"path":"a.rs","written":true,"base":base})
    );
}
