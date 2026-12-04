pub(crate) mod context;
pub(crate) mod harness;

pub(crate) mod markdown;
pub mod owner;
pub(crate) mod panel;

use crate::agent::harness::{Event, Harness, MAX_READ_WAIT, TOOL_OUTPUT_LIMIT, Tool, ToolRequest};
use crate::config::Config;
use crate::context::ContextItem;
use crate::workspace::{
    Action, AgentChange, AgentMessage, AgentModelPatch, AgentRecovery, AgentRequest, AgentSend,
    Client, FileOperation, FileResult, PaneView, Response, ToolStatus,
};
use nextty_agent_core::{EFFORTS, ModelSettings};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

const TRANSCRIPT_LIMIT: usize = 256 * 1024;
const INPUT_OBSERVE: Duration = Duration::from_millis(100);

fn settings_command(input: &str) -> Option<(&str, &str)> {
    let input = input.trim();
    if input.contains(['\n', '\r']) {
        return None;
    }
    let (command, arg) = input.split_once(char::is_whitespace).unwrap_or((input, ""));
    matches!(command, "/model" | "/effort").then_some((command, arg.trim()))
}

/// One conversation in the owner: its transcript, model worker and tool in progress,
/// and what the daemon has been told of it.
#[derive(Default)]
pub(crate) struct Agent {
    id: u64,
    busy: bool,
    messages: Vec<AgentMessage>,
    changes: Arc<Vec<AgentChange>>,
    changes_omitted: u32,
    revision: u64,
    turn: u64,
    rewind: Option<String>,
    runtime: Option<Harness>,
    settings: Option<ModelSettings>,

    operation: Option<Operation>,
    running_shells: BTreeMap<(u64, u64), (u64, String)>,
    observed_input: BTreeMap<u64, u64>,
    observed_activity: BTreeMap<u64, u64>,
    // A send waits for a fresh screen before it is submitted.
    pending_send: Option<AgentSend>,
    sent_context: BTreeMap<u64, Vec<ContextItem>>,
    dirty: bool,
    published: Vec<usize>,
    published_revision: Option<u64>,
    published_changes: Arc<Vec<AgentChange>>,
}

impl Agent {
    fn settings(&self, config: &Config) -> ModelSettings {
        self.settings
            .clone()
            .unwrap_or_else(|| ModelSettings::configured(&config.agent_model))
    }

    fn configured(&mut self, settings: ModelSettings) {
        let effort = settings.effort.as_deref().unwrap_or("upstream default");
        self.message(
            "Context",
            format!("Model: {} · Effort: {effort}", settings.model),
        );
        self.settings = Some(settings);
    }

    fn configure(&mut self, command: &str, arg: &str, config: &Config) -> io::Result<()> {
        if self.busy || self.pending_send.is_some() {
            return Err(io::Error::other(
                "Wait for the current turn to finish or stop it first",
            ));
        }
        let current = self.settings(config);
        let mut next = current.clone();
        match (command, arg) {
            ("/model", "") => (),
            ("/model", name) if !name.contains(|c: char| c.is_whitespace() || c.is_control()) => {
                next.model = name.into();
            }
            ("/model", _) => return Err(io::Error::other("Usage: /model MODEL_ID")),
            ("/effort", "") => {
                let index = EFFORTS
                    .iter()
                    .position(|s| Some(*s) == current.effort.as_deref());
                next.effort = Some(EFFORTS[index.map_or(0, |i| (i + 1) % EFFORTS.len())].into());
            }
            ("/effort", level) if EFFORTS.contains(&level) => {
                next.effort = Some(level.into());
            }
            _ => {
                return Err(io::Error::other(format!(
                    "Usage: /effort [{}]",
                    EFFORTS.join("|")
                )));
            }
        }
        if next != current
            && let Some(runtime) = &self.runtime
        {
            runtime.configure(next)?;
            self.busy = true;
        } else {
            self.configured(next);
        }
        Ok(())
    }

    pub fn fd(&self) -> i32 {
        self.runtime.as_ref().map_or(-1, Harness::fd)
    }

    /// Hands text the frontends no longer show back to them: a rewound turn or an unsent message.
    fn recover(
        &self,
        client: &mut Client,
        rewind: Option<u64>,
        input: String,
        basket: Vec<ContextItem>,
    ) -> io::Result<()> {
        client.send(Action::AgentRecover(AgentRecovery {
            session: self.id,
            rewind,
            input,
            basket,
        }))
    }

    /// Handles a frontend request; a failure is reported in the transcript.
    fn request(&mut self, request: AgentRequest, config: &Config, client: &mut Client) {
        self.dirty = true;
        let result = (|| {
            if let AgentRequest::Send(send) = &request
                && send.rewind.is_none()
                && let Some((command, arg)) = settings_command(&send.input)
            {
                return self.configure(command, arg, config);
            }
            if let Some(pending) = self.pending_send.take() {
                self.recover(client, pending.rewind, pending.input, pending.basket)?;
            }
            match request {
                AgentRequest::Send(AgentSend {
                    pane,
                    mut input,
                    mut basket,
                    rewind,
                    ..
                }) => {
                    if let Some(turn) = rewind {
                        basket = self.sent_context.get(&turn).cloned().unwrap_or_default();
                    }
                    let sent = self.send(&mut input, &basket, pane, config, client, rewind);
                    if sent.is_err() {
                        self.recover(client, rewind, input, basket)?;
                    }
                    sent
                }
                AgentRequest::Abort { .. } => self.close(client),
            }
        })();
        if let Err(error) = result {
            self.message("Error", error.to_string());
        }
        self.trim();
    }

    fn send(
        &mut self,
        input: &mut String,
        basket: &[ContextItem],
        pane: u64,
        config: &Config,
        client: &Client,
        rewind: Option<u64>,
    ) -> io::Result<()> {
        let mut target = terminal_context(client, pane)?;
        if !basket.is_empty() {
            target["attached_historical_snapshots"] = serde_json::to_value(basket)?;
        }
        let activity = client.terminal_revision(pane)?;
        let view = pane_view(client, pane)?;
        let root = view
            .cwd
            .as_deref()
            .filter(|cwd| cwd.is_absolute())
            .ok_or_else(|| io::Error::other("The selected pane has no known working directory"))?;
        if self.busy {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "Agent is still responding",
            ));
        }
        if let Some(turn) = rewind
            && (self.runtime.is_none()
                || !self
                    .messages
                    .iter()
                    .any(|m| m.turn == turn && m.role == "You"))
        {
            return Err(io::Error::other(
                "This turn is no longer available in model context",
            ));
        }
        if self.runtime.is_none() {
            self.runtime = Some(Harness::start(
                config,
                root,
                client.remote_target(),
                self.settings(config),
            )?);
        }
        let generation = view.input_generation;
        self.runtime
            .as_ref()
            .unwrap()
            .send(self.turn + 1, input, pane, target, root, rewind)?;
        self.observed_input.insert(pane, generation);
        self.observed_activity.insert(pane, activity);
        if !basket.is_empty() {
            self.sent_context.insert(self.turn + 1, basket.to_vec());
        }
        if rewind.is_some() {
            self.rewind = Some(std::mem::take(input));
        } else {
            self.turn += 1;
            self.message("You", std::mem::take(input));
        }

        self.busy = true;
        Ok(())
    }

    pub fn close(&mut self, client: &mut Client) -> io::Result<()> {
        let cancel = self.operation.take().and_then(|operation| {
            // Queue known execution facts before abort publishes cancellation and wakes the worker.
            let action = cancel_action(&operation.stage);
            let result = failed(&operation, io::ErrorKind::Interrupted.into());
            operation.request.respond(result);
            action
        });
        if let Some(runtime) = &self.runtime {
            runtime.abort();
        }
        if let Some(action) = cancel {
            client.send(action)?;
        }
        Ok(())
    }

    fn poll(&mut self, client: &mut Client) -> io::Result<()> {
        let events = self.runtime.as_ref().map(Harness::poll).unwrap_or_default();
        for event in events {
            self.dirty |= !matches!(event, Event::Request(_));
            match event {
                Event::Tool { id, tool } => {
                    self.messages.push(AgentMessage {
                        turn: self.turn,
                        role: "Tool".into(),
                        id: Some(id),
                        text: String::new(),
                        tool: Some(tool),
                    });
                }
                Event::ToolDetail { id, text } => {
                    if let Some(message) = self
                        .messages
                        .iter_mut()
                        .rev()
                        .find(|m| m.turn == self.turn && m.id.as_ref() == Some(&id))
                    {
                        message.text = text;
                        self.revision += 1;
                    }
                }
                Event::Receipt {
                    id,
                    text,
                    elapsed_ms,
                    exit_code,
                    status,
                    shell,
                } => {
                    if let Some(message) = self
                        .messages
                        .iter_mut()
                        .rev()
                        .find(|m| m.turn == self.turn && m.id.as_ref() == Some(&id))
                        && let Some(tool) = &mut message.tool
                    {
                        tool.status = status;
                        tool.elapsed_ms = elapsed_ms;
                        tool.exit_code = exit_code;
                        if tool.name != "delegate" || message.text.is_empty() {
                            message.text = text;
                        }
                        self.revision += 1;
                        if status == ToolStatus::Running
                            && let Some(key) = shell
                        {
                            self.running_shells.insert(key, (self.turn, id));
                        }
                    } else {
                        self.message("Context", text);
                    }
                }
                Event::Request(request) => self.begin(request, client),
                Event::Configured(settings) => self.configured(settings),
                Event::ReplyText(piece) => {
                    if let Some(message) = self
                        .messages
                        .last_mut()
                        .filter(|m| m.role == "Agent" && m.turn == self.turn)
                    {
                        message.text.push_str(&piece);
                    } else {
                        self.message("Agent", piece);
                    }
                }
                Event::Message(role, text) => {
                    if role == "Agent"
                        && let Some(message) = self
                            .messages
                            .last_mut()
                            .filter(|m| m.role == "Agent" && m.turn == self.turn)
                    {
                        if message.text != text {
                            message.text = text;
                            self.revision += 1;
                        }
                    } else {
                        self.message(role, text);
                    }
                }
                Event::Rewound { turn, error } => {
                    let text = self.rewind.take().unwrap();
                    if let Some(error) = error {
                        self.busy = false;
                        self.sent_context.remove(&(self.turn + 1));
                        self.recover(client, Some(turn), text, Vec::new())?;
                        self.message("Error", error);
                    } else {
                        self.messages.retain(|message| message.turn < turn);
                        self.revision += 1;
                        self.turn += 1;
                        self.message("You", text);
                    }
                }
                Event::Aborted | Event::Stopped => {
                    for message in &mut self.messages {
                        if let Some(tool) = &mut message.tool
                            && tool.status == ToolStatus::Running
                        {
                            tool.status = ToolStatus::Interrupted;
                            self.revision += 1;
                        }
                    }
                    self.running_shells.clear();
                    if matches!(event, Event::Aborted) {
                        self.message(
                            "Context",
                            "Stopped; actions already taken were not undone.".into(),
                        );
                    } else {
                        self.runtime = None;
                    }
                    self.rewind = None;
                    self.busy = false;
                }
                Event::Settled => {
                    self.busy = self.rewind.is_some();
                }
            }
            self.trim();
        }
        self.advance(client);
        if let Some(snapshot) = client.snapshot() {
            self.running_shells.retain(|&(pane, cmd), (turn, id)| {
                let Some(message) = self
                    .messages
                    .iter_mut()
                    .rev()
                    .find(|m| m.turn == *turn && m.id.as_ref() == Some(id))
                else {
                    return false;
                };
                let tool = message.tool.as_mut().unwrap();
                let block = snapshot
                    .pane(pane)
                    .and_then(|p| p.command_blocks.iter().find(|b| b.id == cmd));
                let status = match block {
                    Some(b) if b.status.is_none() => ToolStatus::Running,
                    Some(b) if b.status == Some(0) => ToolStatus::Success,
                    Some(_) => ToolStatus::Failed,
                    None => ToolStatus::Interrupted,
                };
                let elapsed_ms = block.and_then(|b| b.elapsed_ms).or(tool.elapsed_ms);
                let exit_code = block.and_then(|b| b.status);
                if status != tool.status
                    || elapsed_ms != tool.elapsed_ms
                    || exit_code != tool.exit_code
                {
                    tool.status = status;
                    tool.elapsed_ms = elapsed_ms;
                    tool.exit_code = exit_code;
                    self.dirty = true;
                    self.revision += 1;
                }
                status == ToolStatus::Running
            });
        }
        Ok(())
    }

    /// The transcript changes since the last patch; after a revision change, all of it.
    fn patch(&mut self) -> AgentModelPatch {
        let reset = self.published_revision != Some(self.revision);
        let (start, prefix_bytes) = if !reset {
            let start = self
                .published
                .iter()
                .zip(&self.messages)
                .position(|(length, message)| *length != message.text.len())
                .unwrap_or(self.published.len().min(self.messages.len()));
            (start, self.published.get(start).copied().unwrap_or(0))
        } else {
            let messages = &self.messages;
            self.sent_context
                .retain(|turn, _| messages.iter().any(|message| message.turn == *turn));
            (0, 0)
        };
        let patch = AgentModelPatch {
            session: self.id,
            busy: self.busy,
            start: start as u32,
            prefix_bytes: prefix_bytes as u32,
            messages: self.messages[start..]
                .iter()
                .enumerate()
                .map(|(index, message)| AgentMessage {
                    turn: message.turn,
                    role: message.role.clone(),
                    id: message.id.clone(),
                    tool: message.tool.clone(),
                    text: message.text[if index == 0 { prefix_bytes } else { 0 }..].to_owned(),
                })
                .collect(),
            changes: (!Arc::ptr_eq(&self.published_changes, &self.changes))
                .then(|| self.changes.clone()),
            changes_omitted: self.changes_omitted,
        };
        self.published = self.messages.iter().map(|m| m.text.len()).collect();
        self.published_revision = Some(self.revision);
        self.published_changes.clone_from(&self.changes);
        self.dirty = false;
        patch
    }

    fn message(&mut self, role: &str, text: String) {
        self.messages.push(AgentMessage {
            turn: self.turn,
            role: role.into(),
            text,
            id: None,
            tool: None,
        });
    }

    fn trim(&mut self) {
        let mut bytes = self.messages.iter().map(|m| m.text.len()).sum::<usize>();
        while self.messages.len() > 1 && (bytes > TRANSCRIPT_LIMIT || self.messages.len() > 128) {
            let Some(index) = self.messages[..self.messages.len() - 1]
                .iter()
                .position(|m| m.turn != self.turn || m.role != "You")
            else {
                break;
            };
            bytes -= self.messages.remove(index).text.len();
            self.revision += 1;
        }
        if bytes > TRANSCRIPT_LIMIT {
            let index = self
                .messages
                .iter()
                .position(|m| m.role != "You")
                .unwrap_or(0);
            let message = &mut self.messages[index];
            let start = message.text.ceil_char_boundary(bytes - TRANSCRIPT_LIMIT);
            message.text.drain(..start);
            self.revision += 1;
        }
    }
}

fn terminal_context(client: &Client, pane: u64) -> io::Result<Value> {
    let mut context = terminal_observation(client, pane, None)?;
    let process = &pane_view(client, pane)?.process;
    context["launch_argv"] = json!(process.launch_argv);
    context["child_pid"] = json!(process.child_pid);
    context["workspace"] = workspace_context(client)?;
    Ok(context)
}

fn pane_view(client: &Client, pane: u64) -> io::Result<&PaneView> {
    client
        .snapshot()
        .and_then(|snapshot| snapshot.pane(pane))
        .ok_or_else(|| io::Error::other("Target terminal no longer exists"))
}

fn terminal_observation(client: &Client, pane: u64, query: Option<&str>) -> io::Result<Value> {
    let snapshot = client
        .snapshot()
        .ok_or_else(|| io::Error::other("No workspace"))?;
    let view = snapshot
        .pane(pane)
        .ok_or_else(|| io::Error::other("Pane no longer exists in this tab"))?;
    let screen = client
        .screens()
        .get(&pane)
        .ok_or_else(|| io::Error::other("No screen for pane"))?;
    let mut observation = pane_context(view);
    observation["history_rows"] = json!(screen.history);
    observation["screen"] = crate::agent::context::shape(screen, query);
    Ok(observation)
}

fn pane_context(view: &PaneView) -> Value {
    json!({
        "pane":view.id,"tab":view.tab,"title":view.title,"cwd":view.cwd,
        "input_generation":view.input_generation,"shell_prompt":view.shell_prompt,
        "process":{
            "foreground_pgid":view.process.foreground_pgid,
            "foreground_scope":"pty_process_group_leader",
            "foreground_executable":view.process.foreground_executable,
            "foreground_argv":view.process.foreground_argv,
            "foreground_cwd":view.process.foreground_cwd,
            "sampled_at_ms":view.process.sampled_at_ms,
            "unavailable":view.process.unavailable,
        },
        "command_blocks":view.command_blocks.iter().rev().map(|b| json!({
            "id":b.id,"has_output":b.has_output,"exit_code":b.status,"output_incomplete":!b.complete,
        })).collect::<Vec<_>>(),
    })
}

fn workspace_context(client: &Client) -> io::Result<Value> {
    let snapshot = client
        .snapshot()
        .ok_or_else(|| io::Error::other("No workspace"))?;
    Ok(json!({
        "workspace":snapshot.name,"active_tab":snapshot.active_tab,
        "connection":if client.is_remote() {"ssh"} else {"local"},
        "ssh_target":client.remote_target(),
        "panes":snapshot.panes.iter().map(pane_context).collect::<Vec<_>>(),
    }))
}

static NEXT_REQUEST: AtomicU64 = AtomicU64::new(1);

struct Operation {
    request: ToolRequest,
    stage: Stage,
}

enum Stage {
    Refresh,
    File {
        id: u64,
    },
    NewTerminal {
        id: u64,
    },
    NewTerminalOutput {
        until: Instant,
    },
    Input {
        id: u64,
        generation: u64,
        before: u64,
    },
    InputOutput {
        before: u64,
        until: Instant,
    },
    Command {
        command: u64,
        until: Instant,
    },
    Read {
        id: u64,
        command: Option<u64>,
        before: u64,
        outcome: &'static str,
    },
    Change {
        until: Instant,
    },
}

impl Agent {
    pub fn needs_screen(&self) -> bool {
        !self.running_shells.is_empty()
            || self.operation.as_ref().is_some_and(|operation| {
                !matches!(
                    operation.stage,
                    Stage::File { .. } | Stage::NewTerminal { .. }
                )
            })
    }

    pub fn deadline(&self) -> Option<Instant> {
        self.operation
            .as_ref()
            .and_then(|operation| match operation.stage {
                Stage::Command { until, .. }
                | Stage::Change { until, .. }
                | Stage::InputOutput { until, .. }
                | Stage::NewTerminalOutput { until } => Some(until),
                _ => None,
            })
    }

    fn start(&mut self, request: ToolRequest, stage: io::Result<Stage>) {
        match stage {
            Ok(stage) => self.operation = Some(Operation { request, stage }),
            Err(error) => request.respond(Err(error)),
        }
    }

    fn begin(&mut self, mut request: ToolRequest, client: &mut Client) {
        let stage = request.check().and_then(|()| {
            let (pane, id) = (request.pane, NEXT_REQUEST.fetch_add(1, Ordering::Relaxed));
            let input = &mut request.input;
            let operation = match request.tool {
                Tool::OpenTerminal => {
                    client.send(Action::AgentNewTab { pane, request: id })?;
                    return Ok(Stage::NewTerminal { id });
                }
                Tool::ReadFile => FileOperation::Read {
                    offset: serde_json::from_value::<Option<u64>>(input["offset"].take())?
                        .unwrap_or(0),
                },
                Tool::SearchFiles => FileOperation::Search {
                    query: serde_json::from_value(input["query"].take())?,
                },
                Tool::EditFile => FileOperation::Edit {
                    old_text: serde_json::from_value(input["old_text"].take())?,
                    new_text: serde_json::from_value(input["new_text"].take())?,
                },
                _ => return client.refresh_screen().map(|()| Stage::Refresh),
            };
            client.send(Action::AgentFile {
                pane,
                request: id,
                path: serde_json::from_value(input["path"].take())?,
                operation,
            })?;
            Ok(Stage::File { id })
        });
        self.start(request, stage)
    }

    fn begin_ready(&mut self, request: ToolRequest, client: &mut Client) {
        if request.tool == Tool::Read && request.input["source"] == "workspace" {
            request.respond(workspace_context(client).map(|context| context.to_string()));
            return;
        }
        let stage = (|| {
            let pane = request.pane;
            match request.tool {
                Tool::Shell | Tool::Input => {
                    let shell = request.tool == Tool::Shell;
                    let view = pane_view(client, pane)?;
                    let field = if shell { "command" } else { "text" };
                    let text = request.input[field]
                        .as_str()
                        .ok_or_else(|| io::Error::other(format!("Missing string {field}")))?;
                    let prompt = if shell {
                        Some(view.shell_prompt.ok_or_else(|| io::Error::other("This pane has no untouched integrated shell prompt. Use input only to interact with its current foreground program. For independent shell commands, use open_terminal and the returned new pane ID."))?)
                    } else {
                        None
                    };
                    let bracketed = client.screens().get(&pane).is_some_and(|screen| {
                        screen.mode.contains(crate::core::Mode::BRACKETED_PASTE)
                    });
                    let data = if !shell {
                        text.to_owned()
                    } else if bracketed {
                        format!("\x1b[200~{text}\x1b[201~\r")
                    } else if text.chars().any(char::is_control) {
                        return Err(io::Error::other(
                            "Shell editing controls require bracketed paste; use a single printable command",
                        ));
                    } else {
                        format!("{text}\r")
                    };
                    let id = NEXT_REQUEST.fetch_add(1, Ordering::Relaxed);
                    let generation = self.observed_input.get(&pane).copied().ok_or_else(|| {
                        io::Error::other("Read the current terminal state before sending input")
                    })?;
                    let before = client.screen_revision(pane)?;
                    client.send(Action::AgentInput {
                        pane,
                        request: id,
                        generation,
                        prompt,
                        data: data.into_bytes(),
                    })?;
                    Ok(Stage::Input {
                        id,
                        generation,
                        before,
                    })
                }
                Tool::Read => {
                    let source = request.input["source"]
                        .as_str()
                        .ok_or_else(|| io::Error::other("Missing read source"))?;
                    let command = match source {
                        "command" => Some(
                            request.input["command"]
                                .as_u64()
                                .ok_or_else(|| io::Error::other("Missing command ID"))?,
                        ),
                        "screen" | "history" => None,
                        _ => return Err(io::Error::other("Unknown terminal read source")),
                    };
                    let seconds =
                        serde_json::from_value::<Option<u64>>(request.input["wait"].clone())?
                            .unwrap_or(0);
                    if seconds > MAX_READ_WAIT {
                        return Err(io::Error::other(format!(
                            "read wait exceeds {MAX_READ_WAIT} seconds"
                        )));
                    }
                    let wait = Duration::from_secs(seconds);
                    if !wait.is_zero()
                        && let Some(command) = command
                    {
                        Ok(Stage::Command {
                            command,
                            until: Instant::now() + wait,
                        })
                    } else if !wait.is_zero() || source == "screen" {
                        let activity = client.terminal_revision(pane)?;
                        self.observed_activity.entry(pane).or_insert(activity);
                        Ok(Stage::Change {
                            until: Instant::now() + wait,
                        })
                    } else {
                        read_output(client, &request, command, "current")
                    }
                }
                _ => unreachable!(),
            }
        })();
        self.start(request, stage)
    }

    pub fn handle_event(&mut self, event: &mut Response, client: &mut Client) {
        let id = match event {
            Response::AgentInput { request, .. }
            | Response::History { request, .. }
            | Response::AgentFile { request, .. }
            | Response::AgentNewTab { request, .. } => *request,
            _ => return,
        };
        if !self.operation.as_ref().is_some_and(|operation| matches!(operation.stage, Stage::Input {id:pending,..} | Stage::Read {id:pending,..} | Stage::File {id:pending} | Stage::NewTerminal {id:pending} if pending == id)) {
            return;
        }
        let mut operation = self.operation.take().unwrap();
        // Later sessions and the owner's own dispatch skip the consumed response.
        let event = std::mem::replace(event, Response::ScreenDirty);
        let pane = operation.request.pane;
        match event {
            Response::AgentFile { result, .. } => {
                let result = result.map_err(io::Error::other).map(|result| match result {
                    FileResult::Read {
                        path,
                        offset,
                        text,
                        next_offset,
                        has_more,
                    } => json!({"path":path,"offset":offset,"next_offset":next_offset,"has_more":has_more,"text":text}),
                    FileResult::Search {
                        path,
                        matches,
                        truncated,
                    } => json!({
                        "path":path,"truncated":truncated,
                        "matches":matches.into_iter().map(|found| json!({"path":found.path,"line":found.line,"text":found.text})).collect::<Vec<_>>(),
                    }),
                    FileResult::Edited { mut change } => {
                        let result = json!({"path":change.path,"written":true});
                        if change.added != 0 || change.removed != 0 {
                            change.turn = self.turn;
                            change.tool_id = std::mem::take(&mut operation.request.id);
                            let changes = Arc::make_mut(&mut self.changes);
                            if changes.len() == 1024 {
                                changes.remove(0);
                                self.changes_omitted += 1;
                            }
                            let used: usize = changes.iter().map(|change| change.diff.len()).sum();
                            let end = change.diff.floor_char_boundary(
                                change.diff.len().min(TRANSCRIPT_LIMIT.saturating_sub(used)),
                            );
                            change.truncated |= end != change.diff.len();
                            change.diff.truncate(end);
                            changes.push(change);
                            self.revision += 1;
                        }
                        result
                    }
                });
                operation
                    .request
                    .respond(result.map(|result| result.to_string()));
            }
            Response::AgentNewTab { result, .. } => match result {
                Ok(pane) => {
                    operation.request.pane = pane;
                    operation.stage = Stage::NewTerminalOutput {
                        until: Instant::now() + Duration::from_secs(1),
                    };
                    self.watch(operation, client);
                }
                Err(error) => operation.request.respond(Err(io::Error::other(error))),
            },
            Response::AgentInput { result, .. } => {
                let Stage::Input {
                    generation, before, ..
                } = operation.stage
                else {
                    unreachable!()
                };
                if result.is_ok() {
                    self.observed_input.insert(pane, generation + 1);
                }
                match result {
                    Ok(None) => {
                        operation.stage = Stage::InputOutput {
                            before,
                            until: Instant::now() + INPUT_OBSERVE,
                        };
                        self.watch(operation, client);
                    }
                    Ok(Some(command)) if operation.request.check().is_ok() => {
                        operation.stage = Stage::Command {
                            command,
                            until: Instant::now() + Duration::from_secs(1),
                        };
                        self.operation = Some(operation);
                    }
                    Ok(Some(command)) => {
                        let observation = self.observe(client, pane, None);
                        operation
                            .request
                            .respond(Ok(queued_input(observation, Some(command))));
                    }
                    Err(error) => operation.request.respond(Err(io::Error::other(error))),
                }
            }
            Response::History { result, .. } => {
                let Stage::Read {
                    command,
                    before,
                    outcome,
                    ..
                } = operation.stage
                else {
                    unreachable!()
                };
                if result.is_ok() {
                    self.observed_activity.insert(pane, before);
                }
                let result = result.map_err(io::Error::other).and_then(|page| {
                    let marker = page.command.as_ref();
                    let outcome = if outcome == "timeout"
                        && marker.is_some_and(|marker| marker.status.is_some())
                    {
                        "completed"
                    } else {
                        outcome
                    };
                    let mut result = json!({
                        "outcome": outcome,
                        "incomplete": page.incomplete,
                        "cursor": page.cursor,
                        "has_more": page.has_more,
                        "text": page.text,
                    });
                    if let Some(matched) = page.matched {
                        result["matched"] = json!(matched);
                    }
                    if let Some(marker) = marker {
                        result["command"] = json!(marker.id);
                        result["exit_code"] = json!(marker.status);
                        result["running"] = json!(marker.status.is_none());
                        result["elapsed_ms"] = json!(marker.elapsed_ms);
                    }
                    if outcome == "timeout" && marker.is_some() {
                        let mut context = self.observe(client, pane, None)?;
                        for field in ["screen", "shell_prompt", "input_generation", "process"] {
                            result[field] = context[field].take();
                        }
                    }
                    Ok(result)
                });
                let result = if operation.request.tool == Tool::Shell {
                    Ok(queued_input(result, command))
                } else {
                    result.map(|result| result.to_string())
                };
                operation.request.respond(result);
            }
            _ => unreachable!(),
        }
    }

    /// Keeps an operation that still waits; a finished or failed one answers its tool.
    fn settle(&mut self, operation: Operation, result: io::Result<Option<String>>) {
        match result {
            Ok(None) => self.operation = Some(operation),
            Ok(Some(text)) => operation.request.respond(Ok(text)),
            Err(error) => {
                let result = failed(&operation, error);
                operation.request.respond(result);
            }
        }
    }

    // Waits for a fresh frame; a failure still reports the facts the stage already confirmed.
    fn watch(&mut self, operation: Operation, client: &mut Client) {
        let result = operation
            .request
            .check()
            .and_then(|()| client.refresh_screen())
            .map(|()| None);
        self.settle(operation, result);
    }

    fn observe(&mut self, client: &Client, pane: u64, query: Option<&str>) -> io::Result<Value> {
        let context = terminal_observation(client, pane, query)?;
        self.observed_input
            .insert(pane, pane_view(client, pane)?.input_generation);
        self.observed_activity
            .insert(pane, client.terminal_revision(pane)?);
        Ok(context)
    }

    fn advance(&mut self, client: &mut Client) {
        let deadline = self.deadline();
        let Some(mut operation) = self.operation.take() else {
            return;
        };
        if matches!(operation.stage, Stage::Refresh)
            && operation.request.check().is_ok()
            && !client.screen_stale()
        {
            self.begin_ready(operation.request, client);
            return;
        }
        let result = (|| -> io::Result<Option<String>> {
            let pane = operation.request.pane;
            if let Err(error) = operation.request.check() {
                if let Some(action) = cancel_action(&operation.stage) {
                    client.send(action)?;
                }
                return Err(error);
            }
            if let Some(deadline) = deadline
                && client.screen_stale()
            {
                if Instant::now() >= deadline {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "Terminal observation timed out waiting for a fresh screen",
                    ));
                }
                client.request_screen()?;
                return Ok(None);
            }
            match &operation.stage {
                Stage::NewTerminalOutput { until } => {
                    let view = pane_view(client, pane)?;
                    if view.shell_prompt.is_some() || Instant::now() >= *until {
                        let mut context = self.observe(client, pane, None)?;
                        context["outcome"] = json!(if view.shell_prompt.is_some() {
                            "current"
                        } else {
                            "timeout"
                        });
                        return Ok(Some(created_terminal(pane, Ok(context))));
                    }
                }
                Stage::InputOutput { before, until } => {
                    let changed = client.screen_revision(pane)? != *before;
                    if changed || Instant::now() >= *until {
                        let mut context = self.observe(client, pane, None)?;
                        context["outcome"] = json!(if changed { "changed" } else { "timeout" });
                        return Ok(Some(queued_input(Ok(context), None)));
                    }
                }
                Stage::Command { command, until } => {
                    let view = pane_view(client, pane)?;
                    let marker = view
                        .command_blocks
                        .iter()
                        .find(|block| block.id == *command);
                    // Older completed commands fall outside the recent-status window.
                    let completed = marker.is_none_or(|marker| marker.status.is_some());
                    if completed || Instant::now() >= *until {
                        operation.stage = read_output(
                            client,
                            &operation.request,
                            Some(*command),
                            if completed { "completed" } else { "timeout" },
                        )?;
                    }
                }
                Stage::Change { until } => {
                    let activity = client.terminal_revision(pane)?;
                    let changed = self
                        .observed_activity
                        .get(&pane)
                        .is_some_and(|before| *before != activity);
                    if changed || Instant::now() >= *until {
                        let outcome = if operation.request.input["wait"].as_u64().unwrap_or(0) == 0
                        {
                            "current"
                        } else if changed {
                            "changed"
                        } else {
                            "timeout"
                        };
                        if operation.request.input["source"] == "screen" {
                            let query = operation.request.input["query"].as_str();
                            let mut context = self.observe(client, pane, query)?;
                            context["outcome"] = json!(outcome);
                            return Ok(Some(context.to_string()));
                        }
                        self.observed_activity.insert(pane, activity);
                        operation.stage = read_output(client, &operation.request, None, outcome)?;
                    }
                }
                _ => (),
            }
            Ok(None)
        })();
        self.settle(operation, result);
    }
}

fn cancel_action(stage: &Stage) -> Option<Action> {
    match *stage {
        Stage::Read { id, .. } | Stage::File { id } => Some(Action::Cancel { request: id }),
        _ => None,
    }
}

// Accepted input, shell commands and created terminals survive a failed or interrupted observation.
fn failed(operation: &Operation, error: io::Error) -> io::Result<String> {
    let command = match operation.stage {
        Stage::Command { command, .. }
        | Stage::Read {
            command: Some(command),
            ..
        } if operation.request.tool == Tool::Shell => Some(command),
        _ => None,
    };
    if matches!(operation.stage, Stage::NewTerminalOutput { .. }) {
        Ok(created_terminal(operation.request.pane, Err(error)))
    } else if command.is_some() || matches!(operation.stage, Stage::InputOutput { .. }) {
        Ok(queued_input(Err(error), command))
    } else {
        Err(error)
    }
}

// Accepted input and created terminals survive a failed or oversized observation.
fn with_facts(observation: io::Result<Value>, facts: Value) -> String {
    let mut result =
        observation.unwrap_or_else(|error| json!({"observation_error":error.to_string()}));
    for (name, fact) in facts.as_object().unwrap() {
        result[name] = fact.clone();
    }
    let text = result.to_string();
    if text.len() <= TOOL_OUTPUT_LIMIT {
        return text;
    }
    let mut facts = facts;
    facts["observation_error"] =
        json!("Terminal observation exceeds 64 KiB; use read with a focused query");
    facts.to_string()
}

fn created_terminal(pane: u64, observation: io::Result<Value>) -> String {
    with_facts(observation, json!({"created":true,"pane":pane}))
}

fn queued_input(observation: io::Result<Value>, command: Option<u64>) -> String {
    let mut facts = json!({"input_queued":true});
    if let Some(command) = command {
        facts["command"] = json!(command);
    }
    with_facts(observation, facts)
}

fn read_output(
    client: &mut Client,
    request: &ToolRequest,
    command: Option<u64>,
    outcome: &'static str,
) -> io::Result<Stage> {
    let cursor = serde_json::from_value(request.input["cursor"].clone())?;
    let id = NEXT_REQUEST.fetch_add(1, Ordering::Relaxed);
    let pane = request.pane;
    let before = client.terminal_revision(pane)?;
    client.send(Action::ReadHistory {
        pane,
        request: id,
        block: command,
        cursor,
        query: request.input["query"].as_str().map(str::to_owned),
    })?;
    Ok(Stage::Read {
        id,
        command,
        before,
        outcome,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_or_oversized_observations_keep_only_the_acceptance_facts() {
        let oversized = || Ok(json!({"screen":{"rows":[[0, "终".repeat(TOOL_OUTPUT_LIMIT / 3)]]}}));
        let created = json!({"created":true,"pane":37});
        for (text, facts) in [
            (
                created_terminal(37, Err(io::ErrorKind::Interrupted.into())),
                created.clone(),
            ),
            (created_terminal(37, oversized()), created),
            (
                queued_input(oversized(), None),
                json!({"input_queued":true}),
            ),
            (
                queued_input(oversized(), Some(37)),
                json!({"input_queued":true,"command":37}),
            ),
        ] {
            assert!(text.len() <= TOOL_OUTPUT_LIMIT);
            let mut result: Value = serde_json::from_str(&text).unwrap();
            let error = result.as_object_mut().unwrap().remove("observation_error");
            assert!(error.unwrap().is_string());
            assert_eq!(result, facts);
        }
    }

    #[test]
    fn long_tool_loops_keep_the_current_user_message() {
        let mut agent = Agent {
            turn: 2,
            ..Agent::default()
        };
        agent.message("You", "inspect the debugger".into());
        for _ in 0..160 {
            agent.message("Tool · done", "x".repeat(4096));
            agent.trim();
        }
        agent.message(
            "Agent",
            format!("{}verified", "界".repeat(TRANSCRIPT_LIMIT / 3)),
        );
        agent.trim();
        assert_eq!(agent.messages[0].text, "inspect the debugger");
        assert!(agent.messages.last().unwrap().text.ends_with("verified"));
        assert!(agent.messages.iter().map(|m| m.text.len()).sum::<usize>() <= TRANSCRIPT_LIMIT);
        assert!(agent.messages.len() <= 128);
    }
}
