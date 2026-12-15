use crate::config::Config;
use crate::workspace::{AgentTool, ToolStatus};
use nextty_agent_core::{ModelSettings, Options, Session, ToolCall, Update, WorkspaceTools};
use serde_json::{Value, json};
use std::{
    io,
    os::fd::{AsRawFd, OwnedFd, RawFd},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
};
use tokio::sync::{Notify, mpsc, oneshot};

pub(crate) const TOOL_OUTPUT_LIMIT: usize = 64 * 1024;
pub(crate) const MAX_READ_WAIT: u64 = 30 * 60;

pub(crate) enum Event {
    ReplyText(String),
    ToolDetail {
        id: String,
        text: String,
    },
    Tool {
        id: String,
        tool: AgentTool,
    },
    Receipt {
        id: String,
        text: String,
        status: ToolStatus,
        exit_code: Option<i32>,
        elapsed_ms: Option<u64>,
        shell: Option<(u64, u64)>,
    },
    Request(ToolRequest),
    Message(&'static str, String),
    Configured(ModelSettings),
    Aborted,
    Settled,
    Stopped,
    Accepted,
    Rejected(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Tool {
    Shell,
    Input,
    Read,
    OpenTerminal,
    ReadFile,
    SearchFiles,
    EditFile,
    FileVersion,
}

pub(crate) struct ToolRequest {
    pub id: String,
    pub tool: Tool,
    pub input: Value,
    pub pane: u64,
    pub canceled: Arc<AtomicBool>,
    reply: oneshot::Sender<anyhow::Result<Value>>,
}

impl ToolRequest {
    pub fn check(&self) -> io::Result<()> {
        if self.canceled.load(Ordering::Acquire) || self.reply.is_closed() {
            Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "Stopped by user",
            ))
        } else {
            Ok(())
        }
    }
    pub fn respond(self, observation: io::Result<Value>, facts: Option<Value>) {
        let result = (|| {
            let mut value = match observation {
                Ok(value) => value,
                Err(error) if facts.is_some() => json!({"observation_error":error.to_string()}),
                Err(error) => return Err(error),
            };
            if let Some(facts) = &facts {
                for (key, fact) in facts.as_object().unwrap() {
                    value[key] = fact.clone();
                }
            }
            if value.to_string().len() <= TOOL_OUTPUT_LIMIT {
                return Ok(value);
            }
            let mut facts =
                facts.ok_or_else(|| io::Error::other("Terminal result exceeds 64 KiB"))?;
            facts["observation_error"] =
                json!("Terminal observation exceeds 64 KiB; use read with a focused query");
            Ok(facts)
        })();
        let _ = self.reply.send(result.map_err(Into::into));
    }
}

#[derive(Default)]
struct Pending {
    events: Vec<Event>,
    bytes: usize,
}

impl Pending {
    fn full(&self) -> bool {
        self.events.len() >= 64 || self.bytes >= 64 * 1024
    }
}

struct Events {
    fd: OwnedFd,
    queue: Mutex<Pending>,
    drained: Notify,
}
impl Events {
    fn push(&self, event: Event) {
        let mut queue = self.queue.lock().unwrap();
        queue.bytes += match &event {
            Event::ReplyText(text) | Event::Message(_, text) | Event::Rejected(text) => text.len(),
            Event::Tool { id, tool } => id.len() + tool.name.len() + tool.label.len(),
            Event::Receipt { id, text, .. } | Event::ToolDetail { id, text } => {
                id.len() + text.len()
            }
            _ => 0,
        };
        if let (Event::ReplyText(piece), Some(Event::ReplyText(text))) =
            (&event, queue.events.last_mut())
        {
            text.push_str(piece);
            return;
        }
        let wake = queue.events.is_empty();
        queue.events.push(event);
        drop(queue);
        if wake {
            crate::sys::notify(self.fd.as_raw_fd());
        }
    }

    fn update(&self, update: Update) {
        self.push(match update {
            Update::ReplyText(piece) => Event::ReplyText(piece),
            Update::Retry(text) => Event::Message("Retry", text),
            Update::ToolDetail { id, text } => Event::ToolDetail { id, text },
            Update::Session { .. } => return,
            Update::Working {
                id,
                name,
                label,
                timed,
            } => Event::Tool {
                id,
                tool: AgentTool {
                    elapsed_ms: timed.then_some(0),
                    sampled_at: std::time::Instant::now(),
                    name,
                    label,
                    status: ToolStatus::Running,
                    exit_code: None,
                },
            },
            Update::Receipt {
                id,
                text,
                status,
                exit_code,
                elapsed_ms,
                shell,
            } => Event::Receipt {
                id,
                text,
                elapsed_ms,
                exit_code,
                shell,
                status,
            },
        })
    }
}

enum Command {
    Send {
        turn: u64,
        text: String,
        observation: String,
        pane: u64,
        rewind: Option<u64>,
        steering: bool,
        canceled: Arc<AtomicBool>,
    },
    Configure(ModelSettings),
    Abort,
}

pub(crate) struct Harness {
    root: PathBuf,
    commands: Option<mpsc::Sender<Command>>,
    canceled: Arc<AtomicBool>,
    events: Arc<Events>,
    worker: Option<thread::JoinHandle<()>>,
}
impl Harness {
    pub fn start(
        config: &Config,
        root: &Path,
        remote: Option<&str>,
        settings: ModelSettings,
    ) -> io::Result<Self> {
        let root = root.to_path_buf();
        let configured = |s: &String| (!s.is_empty()).then(|| s.clone());
        // One outstanding submission plus its stop signal.
        let (submit, commands) = mpsc::channel(2);
        let (calls, incoming) = mpsc::unbounded_channel();
        let options = Options {
            root: root.clone(),
            remote: remote.map(str::to_owned),
            profile: configured(&config.agent_profile).filter(|_| remote.is_none()),
            base_url: configured(&config.agent_base_url),
            key_file: config.agent_key_file.clone(),
            max_retries: config.agent_max_retries,
            auto_compact_tokens: Some(config.agent_auto_compact_tokens),
            settings,
            workspace: Some(WorkspaceTools {
                schemas: serde_json::from_str(TOOLS)?,
                calls,
            }),
            ..Options::default()
        };
        let events = Arc::new(Events {
            fd: crate::sys::new()?,
            queue: Mutex::default(),
            drained: Notify::new(),
        });
        let canceled = Arc::new(AtomicBool::new(false));
        let out = events.clone();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let worker = thread::Builder::new()
            .name("nextty-agent".into())
            .spawn(move || {
                if let Err(e) = runtime.block_on(work(options, commands, incoming, &out)) {
                    out.push(Event::Message("Error", format!("{e:#}")));
                    out.push(Event::Stopped);
                }
            })?;
        Ok(Self {
            root,
            commands: Some(submit),
            events,
            canceled,
            worker: Some(worker),
        })
    }
    pub fn fd(&self) -> RawFd {
        self.events.fd.as_raw_fd()
    }
    pub fn poll(&self) -> Vec<Event> {
        let pending = std::mem::take(&mut *self.events.queue.lock().unwrap());
        if pending.full() {
            self.events.drained.notify_one();
        }
        pending.events
    }
    fn command(&self, command: Command) -> io::Result<()> {
        self.commands
            .as_ref()
            .unwrap()
            .try_send(command)
            .map_err(|e| match e {
                mpsc::error::TrySendError::Full(_) => {
                    io::Error::other("Agent input already queued")
                }
                mpsc::error::TrySendError::Closed(_) => io::Error::other("Agent worker stopped"),
            })
    }
    pub fn send(
        &mut self,
        turn: u64,
        send: &crate::workspace::AgentSend,
        target: Value,
        root: &Path,
        steering: bool,
    ) -> io::Result<()> {
        if self.root != root {
            return Err(io::Error::other(format!(
                "Conversation belongs to {}. Open a new Agent conversation for {}.",
                self.root.display(),
                root.display()
            )));
        }
        let observation = target.to_string();
        if send.input.len() + observation.len() > 256 * 1024 {
            return Err(io::Error::other("Agent prompt exceeds 256 KiB"));
        }
        let canceled = Arc::new(AtomicBool::new(false));
        self.command(Command::Send {
            turn,
            text: send.input.clone(),
            observation,
            pane: send.pane,
            rewind: send.rewind,
            steering,
            canceled: canceled.clone(),
        })?;
        self.canceled.store(true, Ordering::Release);
        self.canceled = canceled;
        Ok(())
    }
    pub fn abort(&self) {
        self.canceled.store(true, Ordering::Release);
        let _ = self.command(Command::Abort);
    }
    pub fn configure(&self, settings: ModelSettings) -> io::Result<()> {
        self.command(Command::Configure(settings))
    }
}
impl Drop for Harness {
    fn drop(&mut self) {
        self.canceled.store(true, Ordering::Release);
        self.commands.take();
        if self.worker.take().unwrap().join().is_err() {
            eprintln!("Agent worker panicked during shutdown");
        }
    }
}

async fn work(
    options: Options,
    mut commands: mpsc::Receiver<Command>,
    mut calls: mpsc::UnboundedReceiver<ToolCall>,
    events: &Events,
) -> anyhow::Result<()> {
    let (tx, mut updates) = mpsc::channel(1);
    let mut command = commands.recv().await;
    if command.is_none() {
        return Ok(());
    }
    let mut session = tokio::select! {
        result = Session::open(options,tx) => result?,
        _ = commands.recv() => { events.push(Event::Message("Context","Stopped before opening session".into())); events.push(Event::Stopped); return Ok(()); }
    };
    'commands: while let Some(action) = command {
        match action {
            Command::Send {
                turn,
                text,
                observation,
                pane,
                rewind,
                steering,
                canceled,
            } => {
                if canceled.load(Ordering::Acquire) {
                    events.push(Event::Rejected("Stopped before submission".into()));
                    command = commands.recv().await;
                    continue;
                }
                if let Err(e) = session
                    .input_turn(turn, &text, observation, rewind, steering)
                    .await
                {
                    events.push(Event::Rejected(format!("{e:#}")));
                    command = commands.recv().await;
                    continue;
                }
                events.push(Event::Accepted);
                let stop = session.stop();
                let drive = session.drive();
                tokio::pin!(drive, stop);
                let mut waiting_for_receipt = false;
                let mut deferred = None;
                loop {
                    if !waiting_for_receipt && let Some(next) = deferred.take() {
                        if matches!(next, Command::Abort) {
                            events.push(Event::Aborted);
                            break;
                        }
                        command = Some(next);
                        continue 'commands;
                    }
                    // Pause only the producer. A pending action must reach its durable receipt
                    // even when the owner stopped polling, and commands must stay runnable.
                    let paused = !waiting_for_receipt && events.queue.lock().unwrap().full();
                    tokio::select! {biased;
                        Some(update) = updates.recv() => {
                            match &update {
                                // A local edit runs on the blocking pool. Dropping its
                                // future cannot stop a rename already in progress.
                                Update::Working {name,..} if name=="edit" => waiting_for_receipt = true,
                                Update::Receipt { .. } => waiting_for_receipt = false,
                                _ => {}
                            }
                            events.update(update);
                        }
                        // The owner can already have accepted input or committed an edit. Keep its
                        // reply through the SQLite receipt before dropping the active drive.
                        next = commands.recv() => {
                            let Some(next) = next else { return Ok(()); };
                            if !waiting_for_receipt {
                                command = Some(next);
                                continue 'commands;
                            }
                            if matches!(next, Command::Abort) {
                                stop.as_mut().await?;
                                events.push(Event::Message("Context","Stopping; waiting for the pending action.".into()));
                            }
                            // Keep listening for shutdown while a receipt is outstanding.
                            // Only Abort can follow a submission before its acknowledgement.
                            if let Some(Command::Send {..}) = deferred.replace(next) {
                                events.push(Event::Rejected("Stopped before submission".into()));
                            }
                        }
                        Some(call) = calls.recv() => {
                            if call.reply.is_closed() { continue; }
                            // Internal version reads have no model call or display receipt.
                            waiting_for_receipt = call.name != "file_version";
                            dispatch(call,pane,events,&canceled);
                        }
                        _ = events.drained.notified(), if paused => {}
                        result = &mut drive, if !paused => {
                            while let Ok(update) = updates.try_recv() {events.update(update);}
                            if waiting_for_receipt {
                                // A journal failure before Receipt must also return any queued draft.
                                result?;
                                anyhow::bail!("Agent ended with a missing receipt");
                            }
                            match result {
                                Ok(answer) => events.push(Event::Message("Agent",answer)),
                                Err(e) => events.push(Event::Message("Error",format!("{e:#}"))),
                            }
                            events.push(Event::Settled);
                            break;
                        }
                    }
                }
            }
            Command::Configure(settings) => {
                match session.set_model_settings(settings.clone()).await {
                    Ok(()) => events.push(Event::Configured(settings)),
                    Err(e) => events.push(Event::Message("Error", format!("{e:#}"))),
                }
                events.push(Event::Settled);
            }
            Command::Abort => {
                session.stop().await?;
                events.push(Event::Aborted);
            }
        }
        command = commands.recv().await;
    }
    Ok(())
}

fn dispatch(call: ToolCall, default_pane: u64, events: &Events, canceled: &Arc<AtomicBool>) {
    let tool = match call.name.as_str() {
        "shell" => Tool::Shell,
        "input" => Tool::Input,
        "terminal_read" => Tool::Read,
        "open_terminal" => Tool::OpenTerminal,
        "read_file" => Tool::ReadFile,
        "search_files" => Tool::SearchFiles,
        "edit_file" => Tool::EditFile,
        "file_version" => Tool::FileVersion,
        _ => {
            let _ = call.reply.send(Err(anyhow::anyhow!(
                "Unknown workspace tool: {}",
                call.name
            )));
            return;
        }
    };
    let pane = if tool == Tool::Read && call.args["source"] == "workspace" {
        default_pane
    } else if let Some(pane) = call.args["pane"].as_u64() {
        pane
    } else {
        let _ = call.reply.send(Err(anyhow::anyhow!("Missing pane ID")));
        return;
    };
    events.push(Event::Request(ToolRequest {
        id: call.id,
        tool,
        input: call.args,
        pane,
        canceled: canceled.clone(),
        reply: call.reply,
    }));
}

const TOOLS: &str = concat!(
    r#"[{"type":"function","name":"shell","#,
    r#""description":"Submit one command only when the selected pane's latest shell_prompt is non-null, with no conflicting user input. Use a terminal for its shell state, live output, interaction or user handoff. For independent local work prefer run when available. If another terminal is needed, reuse a suitable pane or use open_terminal. Preserves the existing shell's cwd, environment, functions and jobs. Observes up to one second and returns command ID, bounded output and exit state; if running, also its live screen. Continue using terminal_read or input. input_queued and command ID survive observation errors; never repeat an uncertain submission without inspecting state.","#,
    r#""parameters":{"type":"object","properties":{"pane":{"type":"integer","description":"Pane ID from workspace context or terminal_read source workspace."},"command":{"type":"string"},"check":{"type":"boolean","description":"True only for a required passing check. Use terminal_read with the same pane and command ID to await its exit."}},"required":["pane","command"],"additionalProperties":false}},"#,
    r#"{"type":"function","name":"input","#,
    r#""description":"Send literal text or control characters only to the selected pane's current foreground program. Never type an independent command into an occupied pane. Use local run when suitable, or another terminal. Include Enter when submitting. Requires a previous screen observation of that pane and preserves user drafts. Observes screen activity up to 100 milliseconds, returning a fresh screen and outcome changed or timeout. Use this evidence before another read. input_queued confirms acceptance; activity does not prove readiness or completion. observation_error preserves acceptance when observation fails.","#,
    r#""parameters":{"type":"object","properties":{"pane":{"type":"integer","description":"Pane ID from workspace context or read source workspace."},"text":{"type":"string"}},"required":["pane","text"],"additionalProperties":false}},"#,
    r#"{"type":"function","name":"terminal_read","#,
    r#""description":"Read without moving the user's viewport or selection. workspace lists panes across all tabs with directories, process and command state. screen returns live rows with original coordinates, wrapping and cursor; query retains matching context and visible input row. command reads one command ID's output and exit state; history reads retained main-screen text. Text returns a continuation cursor even at EOF; has_more means unread text in this snapshot, incomplete means missing evidence. Literal queries search forward from cursor (or retained start), selecting one bounded excerpt; cursor is its continuation position, not match coordinates. Queries are not streaming conditions. wait is seconds, 0 or omitted for immediate, up to 1800: command waits for completion, screen/history for activity. outcome is current/completed/changed/timeout. Command timeout includes a live screen for interactive prompts. Timeouts leave programs running. Express monitoring conditions in a command that exits when met, then wait on that command. History cannot recover evicted text or overwritten frames; stale cursors require fresh reads.","#,
    r#""parameters":{"type":"object","anyOf":["#,
    r#"{"properties":{"source":{"const":"workspace"}},"required":["source"],"additionalProperties":false},"#,
    r#"{"properties":{"pane":{"type":"integer","description":"Pane ID from workspace context or read source workspace."},"source":{"const":"screen"},"query":{"type":"string"},"wait":{"type":"integer","minimum":0,"maximum":1800}},"required":["pane","source"],"additionalProperties":false},"#,
    r#"{"properties":{"pane":{"type":"integer","description":"Pane ID from workspace context or read source workspace."},"source":{"const":"history"},"cursor":{"type":"object","properties":{"epoch":{"type":"integer"},"row":{"type":"integer"},"offset":{"type":"integer"}},"required":["epoch","row","offset"],"additionalProperties":false},"query":{"type":"string"},"wait":{"type":"integer","minimum":0,"maximum":1800}},"required":["pane","source"],"additionalProperties":false},"#,
    r#"{"properties":{"pane":{"type":"integer","description":"Pane ID from workspace context or read source workspace."},"source":{"const":"command"},"command":{"type":"integer","description":"Command ID from this pane's command_blocks or a shell result."},"cursor":{"type":"object","properties":{"epoch":{"type":"integer"},"row":{"type":"integer"},"offset":{"type":"integer"}},"required":["epoch","row","offset"],"additionalProperties":false},"query":{"type":"string"},"wait":{"type":"integer","minimum":0,"maximum":1800}},"required":["pane","source","command"],"additionalProperties":false}"#,
    r#"]}},"#,
    r#"{"type":"function","name":"open_terminal","#,
    r#""description":"Create a visible terminal tab in the selected source pane's directory without changing the user's focus. Returns the exact new pane ID and a fresh screen observation, waiting up to one second for an integrated shell prompt. Starts the default shell, without copying another shell's runtime environment, functions or jobs. The returned observation authorizes input; use shell only when shell_prompt is non-null. If startup is unfinished, continue with terminal_read. created and pane survive observation errors; never repeat confirmed creation. A failed/interrupted request without confirmation may have created the terminal; inspect workspace before repeating.","#,
    r#""parameters":{"type":"object","properties":{"pane":{"type":"integer","description":"Source pane whose directory is used for the new terminal tab. Use the returned new pane ID for subsequent commands."}},"required":["pane"],"additionalProperties":false}},"#,
    r#"{"type":"function","name":"read_file","#,
    r#""description":"Read exact text from one regular UTF-8 file on the workspace daemon host. For directory listings use a command on the correct host. Returns at most 16 KiB, resolved path, byte offset, next_offset and has_more. Continue using next_offset; offsets belong to the current file contents. Native file access does not follow an ssh process running inside a local pane.","#,
    r#""parameters":{"type":"object","properties":{"pane":{"type":"integer","description":"Filesystem context and base directory on the workspace daemon host; works while this pane is occupied, without PTY input."},"path":{"type":"string","description":"Regular UTF-8 file path, absolute or relative to the selected pane directory; not a directory."},"offset":{"type":"integer","minimum":0}},"required":["pane","path"],"additionalProperties":false}},"#,
    r#"{"type":"function","name":"search_files","#,
    r#""description":"Search literal file contents in a file or recursively in a directory on the workspace daemon host. Returns matching paths, 1-based lines and excerpts, bounded to 100 matches and 16 KiB. Searches UTF-8 regular files up to 8 MiB, skips binary files and symlink directories. truncated reports capped or clipped evidence; narrow path/query or use shell for a broader search. Does not build an index or modify files.","#,
    r#""parameters":{"type":"object","properties":{"pane":{"type":"integer","description":"Filesystem context and base directory on the workspace daemon host; works while this pane is occupied, without PTY input."},"path":{"type":"string","description":"Path on the workspace daemon host, absolute or relative to the selected pane directory."},"query":{"type":"string"}},"required":["pane","path","query"],"additionalProperties":false}},"#,
    r#"{"type":"function","name":"edit_file","#,
    r#""description":"Edit a UTF-8 file up to 8 MiB on the workspace daemon host. old_text must match exactly once in the current file; replaces only that occurrence, preserving unrelated content. old_text null creates a new file without overwriting an existing one; parent directory must exist. Stages writes and checks for intervening changes before commit. Returns written true only after committing. Do not retry an uncertain edit without reading current contents. Verify resulting files and run relevant checks.","#,
    r#""parameters":{"type":"object","properties":{"pane":{"type":"integer","description":"Filesystem context and base directory on the workspace daemon host; works while this pane is occupied, without PTY input."},"path":{"type":"string","description":"Path on the workspace daemon host, absolute or relative to the selected pane directory."},"old_text":{"type":["string","null"]},"new_text":{"type":"string"}},"required":["pane","path","old_text","new_text"],"additionalProperties":false}}]"#,
);

#[cfg(test)]
mod tests;
