pub(crate) mod context;
pub(crate) mod harness;

pub(crate) mod markdown;
pub mod owner;
pub(crate) mod panel;

use crate::agent::harness::{Event, Harness, MAX_READ_WAIT, Tool, ToolRequest};
use crate::config::AgentConfig;
use crate::context::ContextItem;
use crate::workspace::{
    Action, AgentChange, AgentMessage, AgentModelPatch, AgentRecovery, AgentRequest, AgentSend,
    Client, FileOperation, FileResult, PaneView, Response, ToolStatus,
};
use nextty_agent_core::{EFFORTS, ModelSettings};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io;
use std::path::Path;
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
    turn: u64,
    submitting: Option<AgentSend>,
    configuring: bool,
    stopping: bool,
    retiring: bool,
    runtime: Option<Harness>,
    settings: ModelSettings,

    operation: Option<Operation>,
    running_shells: BTreeMap<(u64, u64), (u64, String)>,
    observed_input: BTreeMap<u64, u64>,
    observed_activity: BTreeMap<u64, u64>,
    // A send waits for a fresh screen before it is submitted.
    pending_send: Option<AgentSend>,
    sent_context: BTreeMap<u64, Vec<ContextItem>>,
    dirty: bool,
    // Only the last published message can grow. Any other edit publishes from the first
    // changed message through the end instead of resending the whole transcript.
    published: Option<(usize, usize)>,
    dirty_from: Option<usize>,
    published_changes: Arc<Vec<AgentChange>>,
}

impl Agent {
    fn configure(&mut self, command: &str, arg: &str) -> io::Result<()> {
        if self.busy || self.pending_send.is_some() {
            return Err(io::Error::other(
                "Wait for the current turn to finish or stop it first",
            ));
        }
        let current = &self.settings;
        let mut next = current.clone();
        match (command, arg) {
            ("/model", "") => {
                let effort = current.effort.as_deref().unwrap_or("upstream default");
                self.message(
                    "Context",
                    format!("Model: {} · Effort: {effort}", current.model),
                );
                return Ok(());
            }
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
        if &next != current
            && let Some(runtime) = &self.runtime
        {
            runtime.configure(next)?;
            self.configuring = true;
            self.busy = true;
        } else {
            self.settings = next;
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
    fn request(&mut self, request: AgentRequest, config: &AgentConfig, client: &mut Client) {
        self.dirty = true;
        let result = (|| {
            if let AgentRequest::Send(send) = &request
                && send.rewind.is_none()
                && let Some((command, arg)) = settings_command(&send.input)
            {
                return self.configure(command, arg);
            }
            if let Some(pending) = self.pending_send.take() {
                self.recover(client, pending.rewind, pending.input, pending.basket)?;
            }
            match request {
                AgentRequest::Send(mut send) => {
                    if let Some(turn) = send.rewind {
                        send.basket = self.sent_context.get(&turn).cloned().unwrap_or_default();
                    }
                    if let Err(error) = self.send(&send, config, client) {
                        self.recover(client, send.rewind, send.input, send.basket)?;
                        return Err(error);
                    }
                    self.submitting = Some(send);
                    Ok(())
                }
                AgentRequest::Abort { .. } => self.close(client),
            }
        })();
        if let Err(error) = result {
            self.message("Error", error.to_string());
        }
        self.trim();
    }

    fn send(&mut self, send: &AgentSend, config: &AgentConfig, client: &Client) -> io::Result<()> {
        if self.submitting.is_some()
            || self.configuring
            || self.stopping
            || (self.busy && send.rewind.is_some())
        {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "Agent input already pending; draft not sent",
            ));
        }
        let pane = send.pane;
        let mut target = terminal_context(client, pane)?;
        if !send.basket.is_empty() {
            target["attached_historical_snapshots"] = serde_json::to_value(&send.basket)?;
        }
        let screen = client.pane_screen(pane)?;
        let view = pane_view(client, pane)?;
        let root = view
            .cwd
            .as_deref()
            .filter(|cwd| cwd.is_absolute())
            .ok_or_else(|| io::Error::other("The selected pane has no known working directory"))?;
        if let Some(turn) = send.rewind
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
                self.settings.clone(),
            )?);
        }
        self.runtime
            .as_mut()
            .unwrap()
            .send(self.turn + 1, send, target, root)?;
        self.observed_input
            .insert(pane, screen.shell.input_generation);
        self.observed_activity.insert(pane, screen.activity);
        self.busy = true;
        Ok(())
    }

    pub fn close(&mut self, client: &mut Client) -> io::Result<()> {
        if self.stopping {
            return Ok(());
        }
        if let Some(runtime) = &self.runtime
            && self.busy
        {
            self.stopping = true;
            runtime.abort();
        }
        if let Some(operation) = self.operation.take() {
            if let Some(action) = cancel_action(&operation.stage) {
                client.send(action)?;
            }
            if operation.awaiting_ack() {
                self.operation = Some(operation);
            } else {
                operation.respond(Err(io::ErrorKind::Interrupted.into()));
            }
        }
        Ok(())
    }

    fn message_changed(&mut self, index: usize) {
        self.dirty_from = Some(self.dirty_from.map_or(index, |from| from.min(index)));
    }

    fn reset_published(&mut self) {
        self.published = None;
        self.dirty_from = None;
    }

    fn interrupt_tools(&mut self) {
        let mut changed = None;
        for (index, message) in self.messages.iter_mut().enumerate() {
            if let Some(tool) = &mut message.tool
                && tool.status == ToolStatus::Running
                && !self
                    .running_shells
                    .values()
                    .any(|(turn, id)| *turn == message.turn && Some(id) == message.id.as_ref())
            {
                tool.elapsed_ms = tool.elapsed();
                tool.status = ToolStatus::Interrupted;
                changed = Some(changed.map_or(index, |from: usize| from.min(index)));
            }
        }
        if let Some(index) = changed {
            self.message_changed(index);
        }
    }

    fn poll(&mut self, client: &mut Client) -> io::Result<()> {
        let events = self.runtime.as_ref().map(Harness::poll).unwrap_or_default();
        for event in events {
            self.dirty |= !matches!(event, Event::Request(_));
            // A failed stream is provisional. Replace its text with one temporary retry row.
            if self.messages.last().is_some_and(|m| {
                m.turn == self.turn
                    && (m.role == "Retry"
                        || (m.role == "Agent" && matches!(event, Event::Message("Retry", _))))
            }) {
                self.messages.pop();
                self.reset_published();
            }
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
                    if let Some(index) = self
                        .messages
                        .iter()
                        .rposition(|m| m.turn == self.turn && m.id.as_ref() == Some(&id))
                    {
                        self.messages[index].text = text;
                        self.message_changed(index);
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
                    let index = self
                        .messages
                        .iter()
                        .rposition(|m| m.turn == self.turn && m.id.as_ref() == Some(&id));
                    if let Some(index) = index
                        && let Some(tool) = &mut self.messages[index].tool
                    {
                        tool.status = status;
                        tool.elapsed_ms = elapsed_ms;
                        tool.sampled_at = Instant::now();
                        tool.exit_code = exit_code;
                        if tool.name != "delegate" || self.messages[index].text.is_empty() {
                            self.messages[index].text = text;
                        }
                        self.message_changed(index);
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
                Event::Configured(settings) => self.settings = settings,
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
                    if role == "Agent" {
                        self.set_agent_message(text);
                    } else {
                        self.message(role, text);
                    }
                }
                Event::Accepted => {
                    // Previous dispatches have their receipts. Only now switch the
                    // turn used to attribute messages, file diffs and command IDs.
                    let send = self.submitting.take().unwrap();
                    self.interrupt_tools();
                    if let Some(turn) = send.rewind {
                        self.messages.retain(|message| message.turn < turn);
                        self.sent_context.retain(|key, _| *key < turn);
                        self.reset_published();
                    }
                    self.turn += 1;
                    if !send.basket.is_empty() {
                        self.sent_context.insert(self.turn, send.basket);
                    }
                    self.message("You", send.input);
                    self.busy = true;
                }
                Event::Rejected(error) => {
                    let send = self.submitting.take().unwrap();
                    self.recover(client, send.rewind, send.input, send.basket)?;
                    self.message("Error", error);
                    self.busy = self.stopping;
                }
                Event::Aborted | Event::Stopped => {
                    self.running_shells.clear();
                    self.interrupt_tools();
                    if matches!(event, Event::Aborted) {
                        self.message(
                            "Context",
                            "Stopped; actions already taken were not undone.".into(),
                        );
                    } else {
                        self.runtime = None;
                    }
                    if let Some(send) = self.submitting.take() {
                        self.recover(client, send.rewind, send.input, send.basket)?;
                    }
                    self.stopping = false;
                    self.configuring = false;
                    self.busy = false;
                }
                Event::Settled => {
                    self.configuring = false;
                    self.busy = self.submitting.is_some() || self.stopping;
                }
            }
            self.trim();
        }
        self.advance(client);
        if client.snapshot().is_some() {
            let mut changed = None;
            self.running_shells.retain(|&(pane, cmd), (turn, id)| {
                let Some(index) = self
                    .messages
                    .iter()
                    .rposition(|m| m.turn == *turn && m.id.as_ref() == Some(id))
                else {
                    return false;
                };
                let message = &mut self.messages[index];
                let tool = message.tool.as_mut().unwrap();
                let block = client
                    .screens()
                    .get(&pane)
                    .and_then(|screen| screen.shell.commands.iter().find(|b| b.id == cmd));
                let status = match block {
                    Some(b) if b.status.is_none() => ToolStatus::Running,
                    Some(b) if b.status == Some(0) => ToolStatus::Success,
                    Some(_) => ToolStatus::Failed,
                    None => ToolStatus::Interrupted,
                };
                let exit_code = block.and_then(|b| b.status);
                if status != tool.status
                    || (tool.elapsed_ms.is_none() && block.is_some_and(|b| b.elapsed_ms.is_some()))
                {
                    tool.elapsed_ms = block.and_then(|b| b.elapsed_ms).or_else(|| tool.elapsed());
                    tool.sampled_at = Instant::now();
                    tool.status = status;
                    tool.exit_code = exit_code;
                    self.dirty = true;
                    changed = Some(changed.map_or(index, |from: usize| from.min(index)));
                }
                status == ToolStatus::Running
            });
            if let Some(index) = changed {
                self.message_changed(index);
            }
        }
        Ok(())
    }

    fn patch(&mut self) -> AgentModelPatch {
        let changed = self.dirty_from.take();
        let (start, prefix_bytes) = match self.published {
            Some((count, bytes)) => {
                let (cursor_start, cursor_prefix) =
                    if count > 0 && self.messages[count - 1].text.len() != bytes {
                        (count - 1, bytes)
                    } else {
                        (count, 0)
                    };
                match changed {
                    Some(index) if index <= cursor_start => (index, 0),
                    _ => (cursor_start, cursor_prefix),
                }
            }
            None => {
                self.sent_context
                    .retain(|turn, _| self.messages.iter().any(|m| m.turn == *turn));
                (0, 0)
            }
        };
        let mut patch = AgentModelPatch {
            session: self.id,
            busy: self.busy,
            settings: self.settings.clone(),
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
        for tool in patch.messages.iter_mut().filter_map(|m| m.tool.as_mut()) {
            tool.sample();
        }
        self.published = Some((
            self.messages.len(),
            self.messages.last().map_or(0, |m| m.text.len()),
        ));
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

    /// Replaces the trailing streamed reply; a completed answer after tool rows starts a new one.
    fn set_agent_message(&mut self, text: String) {
        let trailing = self
            .messages
            .last()
            .is_some_and(|m| m.role == "Agent" && m.turn == self.turn);
        if trailing {
            let index = self.messages.len() - 1;
            if self.messages[index].text != text {
                self.messages[index].text = text;
                self.message_changed(index);
            }
        } else {
            self.message("Agent", text);
        }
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
            self.reset_published();
        }
        if bytes > TRANSCRIPT_LIMIT {
            let index = self
                .messages
                .iter()
                .position(|m| m.role != "You")
                .unwrap_or(0);
            let message = &mut self.messages[index];
            // Leave room for streaming deltas before the next full transcript patch.
            let start = message
                .text
                .ceil_char_boundary((bytes - TRANSCRIPT_LIMIT).max(16 * 1024));
            message.text.drain(..start);
            self.reset_published();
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
    let view = pane_view(client, pane)?;
    let screen = client.pane_screen(pane)?;
    let mut observation = pane_context(view, &screen.shell);
    observation["history_rows"] = json!(screen.history);
    observation["screen"] = crate::agent::context::shape(screen, query);
    Ok(observation)
}

fn pane_context(view: &PaneView, shell: &crate::screen::ShellState) -> Value {
    json!({
        "pane":view.id,"tab":view.tab,"title":view.title,"cwd":view.cwd.as_deref().and_then(Path::to_str),
        "input_generation":shell.input_generation,"shell_prompt":shell.prompt,
        "process":{
            "foreground_pgid":view.process.foreground_pgid,
            "foreground_scope":"pty_process_group_leader",
            "foreground_executable":view.process.foreground_executable.as_deref().and_then(Path::to_str),
            "foreground_argv":view.process.foreground_argv,
            "foreground_cwd":view.process.foreground_cwd.as_deref().and_then(Path::to_str),
            "sampled_at_ms":view.process.sampled_at_ms,
            "unavailable":view.process.unavailable,
        },
        "command_blocks":shell.commands.iter().rev().map(|b| json!({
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
        "panes":snapshot.panes.iter().map(|view| {
            Ok(pane_context(view, &client.pane_screen(view.id)?.shell))
        }).collect::<io::Result<Vec<_>>>()?,
    }))
}

static NEXT_REQUEST: AtomicU64 = AtomicU64::new(1);

struct Operation {
    request: ToolRequest,
    stage: Stage,
}

impl Operation {
    fn awaiting_ack(&self) -> bool {
        matches!(self.stage, Stage::Input { .. } | Stage::NewTerminal { .. })
            || (self.request.tool == Tool::EditFile && matches!(self.stage, Stage::File { .. }))
    }

    // Acknowledgements survive cancellation, missing frames and oversized observations.
    fn respond(self, observation: io::Result<Value>) {
        let facts = match self.stage {
            Stage::NewTerminalOutput { .. } => {
                Some(json!({"created":true,"pane":self.request.pane}))
            }
            Stage::InputOutput { .. } => Some(json!({"input_queued":true})),
            Stage::Command { command, .. }
            | Stage::Read {
                command: Some(command),
                ..
            } if self.request.tool == Tool::Shell => {
                Some(json!({"input_queued":true,"command":command}))
            }
            _ => None,
        };
        self.request.respond(observation, facts);
    }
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
            Err(error) => request.respond(Err(error), None),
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
                Tool::FileVersion => FileOperation::Version,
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
            request.respond(workspace_context(client), None);
            return;
        }
        let stage = (|| {
            let pane = request.pane;
            match request.tool {
                Tool::Shell | Tool::Input => {
                    let shell = request.tool == Tool::Shell;
                    let screen = client.pane_screen(pane)?;
                    let field = if shell { "command" } else { "text" };
                    let text = request.input[field]
                        .as_str()
                        .ok_or_else(|| io::Error::other(format!("Missing string {field}")))?;
                    let prompt = if shell {
                        Some(screen.shell.prompt.ok_or_else(|| io::Error::other("This pane has no untouched integrated shell prompt. Use input only to interact with its current foreground program. For independent shell commands, use open_terminal and the returned new pane ID."))?)
                    } else {
                        None
                    };
                    let data = if !shell {
                        text.to_owned()
                    } else if screen.mode.contains(crate::core::Mode::BRACKETED_PASTE) {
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
                    let before = screen.output_activity;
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
                        let activity = client.pane_screen(pane)?.activity;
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
                    } => json!({"path":path.to_str(),"offset":offset,"next_offset":next_offset,"has_more":has_more,"text":text}),
                    FileResult::Search {
                        path,
                        matches,
                        truncated,
                    } => json!({
                        "path":path.to_str(),"truncated":truncated,
                        "matches":matches.into_iter().map(|found| json!({"path":found.path.to_str(),"line":found.line,"text":found.text})).collect::<Vec<_>>(),
                    }),
                    FileResult::Version { base } => json!({"base":base}),
                    FileResult::Edited { mut change, base } => {
                        let result = json!({"path":change.path.to_str(),"written":true,"base":base});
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
                            self.dirty = true;
                        }
                        result
                    }
                });
                operation.respond(result);
            }
            Response::AgentNewTab { result, .. } => match result {
                Ok(pane) => {
                    operation.request.pane = pane;
                    operation.stage = Stage::NewTerminalOutput {
                        until: Instant::now() + Duration::from_secs(1),
                    };
                    self.watch(operation, client);
                }
                Err(error) => operation.respond(Err(io::Error::other(error))),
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
                    Ok(Some(command)) => {
                        operation.stage = Stage::Command {
                            command,
                            until: Instant::now() + Duration::from_secs(1),
                        };
                        let result = operation.request.check().map(|()| None);
                        self.settle(operation, result);
                    }
                    Err(error) => operation.respond(Err(io::Error::other(error))),
                }
            }
            Response::History { result, .. } => {
                let Stage::Read {
                    before, outcome, ..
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
                operation.respond(result);
            }
            _ => unreachable!(),
        }
    }

    /// Keeps an operation that still waits; a finished or failed one answers its tool.
    fn settle(&mut self, operation: Operation, result: io::Result<Option<Value>>) {
        match result {
            Ok(None) => self.operation = Some(operation),
            Ok(Some(value)) => operation.respond(Ok(value)),
            Err(error) => operation.respond(Err(error)),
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
        let screen = client.pane_screen(pane)?;
        self.observed_input
            .insert(pane, screen.shell.input_generation);
        self.observed_activity.insert(pane, screen.activity);
        Ok(context)
    }

    fn advance(&mut self, client: &mut Client) {
        let deadline = self.deadline();
        let Some(mut operation) = self.operation.take() else {
            return;
        };
        if operation.awaiting_ack() {
            self.operation = Some(operation);
            return;
        }
        if matches!(operation.stage, Stage::Refresh)
            && operation.request.check().is_ok()
            && !client.screen_stale()
        {
            self.begin_ready(operation.request, client);
            return;
        }
        let result = (|| -> io::Result<Option<Value>> {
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
                    let ready = client.pane_screen(pane)?.shell.prompt.is_some();
                    if ready || Instant::now() >= *until {
                        let mut context = self.observe(client, pane, None)?;
                        context["outcome"] = json!(if ready { "current" } else { "timeout" });
                        return Ok(Some(context));
                    }
                }
                Stage::InputOutput { before, until } => {
                    let changed = client.pane_screen(pane)?.output_activity != *before;
                    if changed || Instant::now() >= *until {
                        let mut context = self.observe(client, pane, None)?;
                        context["outcome"] = json!(if changed { "changed" } else { "timeout" });
                        return Ok(Some(context));
                    }
                }
                Stage::Command { command, until } => {
                    let marker = client
                        .pane_screen(pane)?
                        .shell
                        .commands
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
                    let activity = client.pane_screen(pane)?.activity;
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
                            return Ok(Some(context));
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

fn read_output(
    client: &mut Client,
    request: &ToolRequest,
    command: Option<u64>,
    outcome: &'static str,
) -> io::Result<Stage> {
    let cursor = serde_json::from_value(request.input["cursor"].clone())?;
    let id = NEXT_REQUEST.fetch_add(1, Ordering::Relaxed);
    let pane = request.pane;
    let before = client.pane_screen(pane)?.activity;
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
    fn only_explicit_settings_commands_configure_the_conversation() {
        let mut agent = Agent::default();
        for input in ["/model deepseek-pro", "/effort high"] {
            let (command, arg) = settings_command(input).unwrap();
            agent.configure(command, arg).unwrap();
        }
        assert_eq!(agent.settings.model, "deepseek-pro");
        assert_eq!(agent.settings.effort.as_deref(), Some("high"));
        assert!(agent.messages.is_empty());
        assert_eq!(settings_command("/model"), Some(("/model", "")));
        assert_eq!(
            settings_command("/model local/id"),
            Some(("/model", "local/id"))
        );
        for prompt in [
            "/deepseek-flash",
            "/gpt-5.4",
            "/",
            "/tmp",
            "/tmp/data",
            "/deepseek-pro explain",
            "/model local/id\ncode",
            "use /fast",
        ] {
            assert_eq!(settings_command(prompt), None, "{prompt}");
        }
    }

    #[test]
    fn final_answer_after_tools_keeps_earlier_progress() {
        let mut agent = Agent {
            turn: 1,
            ..Agent::default()
        };
        agent.message("You", "goal".into());
        agent.message("Agent", "checking".into());
        agent.message("Tool", "result".into());
        agent.set_agent_message("done".into());
        assert_eq!(
            agent
                .messages
                .iter()
                .map(|m| (m.role.as_str(), m.text.as_str()))
                .collect::<Vec<_>>(),
            [
                ("You", "goal"),
                ("Agent", "checking"),
                ("Tool", "result"),
                ("Agent", "done"),
            ]
        );
        agent.set_agent_message("done!".into());
        assert_eq!(agent.messages.len(), 4);
        assert_eq!(agent.messages[3].text, "done!");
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
        agent.patch();
        agent.messages.last_mut().unwrap().text.push_str(" OK");
        agent.trim();
        assert_eq!(agent.patch().messages[0].text, " OK");
    }
}
