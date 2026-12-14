use crate::store::Store;
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::HashSet, env, fs::File, io::Read, os::unix::fs::PermissionsExt, path::PathBuf,
    time::Duration,
};
use tokio::sync::Mutex;

const BUDGET: u64 = 262144;
const OUTPUT: u64 = 4096;
const MODEL_IDLE: Duration = Duration::from_secs(180);
#[derive(Serialize, Deserialize, Clone)]
pub struct Call {
    pub id: String,
    pub name: String,
    pub args: Value,
}
#[derive(Serialize, Deserialize)]
pub struct Reply {
    pub calls: Vec<Call>,
    pub text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub output: Vec<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native: Option<Value>,
}

impl Reply {
    pub fn take_items(&mut self) -> Vec<Value> {
        if let Some(content) = self.native.take() {
            let mut item = json!({"type":"anthropic_assistant"});
            item["content"] = content;
            return vec![item];
        }
        if !self.output.is_empty() {
            return std::mem::take(&mut self.output);
        }
        // Older Responses journals recorded only the visible text and tool calls.
        let mut items = Vec::new();
        if !self.text.is_empty() {
            items.push(json!({"role":"assistant","content":self.text}));
        }
        items.extend(self.calls.iter().map(|c| json!({"type":"function_call","name":c.name,"call_id":c.id,"arguments":c.args.to_string()})));
        items
    }
    fn parse(mut v: Value) -> Result<Self> {
        ensure!(
            v["status"] == "completed",
            "model response not completed: {} ({})",
            v["status"],
            v["incomplete_details"]
        );
        let output = v["output"]
            .as_array_mut()
            .context("missing response.output")?;
        let mut reply = Self {
            calls: vec![],
            text: String::new(),
            output: std::mem::take(output),
            native: None,
        };
        let mut ids = HashSet::new();
        for item in &reply.output {
            match item["type"].as_str() {
                Some("reasoning") => {}
                Some("message") => {
                    ensure!(
                        item["status"].is_null() || item["status"] == "completed",
                        "partial message"
                    );
                    for part in item["content"]
                        .as_array()
                        .context("missing message content")?
                    {
                        match part["type"].as_str() {
                            Some("output_text") => reply
                                .text
                                .push_str(part["text"].as_str().context("missing output text")?),
                            Some("refusal") => reply
                                .text
                                .push_str(part["refusal"].as_str().context("missing refusal")?),
                            _ => bail!("unrecognized message content: {}", part["type"]),
                        }
                    }
                }
                Some("function_call") => {
                    ensure!(
                        item["status"].is_null() || item["status"] == "completed",
                        "partial tool call"
                    );
                    let id = item["call_id"].as_str().context("missing tool call ID")?;
                    ensure!(
                        !id.is_empty() && ids.insert(id),
                        "empty or duplicate tool call ID"
                    );
                    let args: Value = serde_json::from_str(
                        item["arguments"]
                            .as_str()
                            .context("missing tool arguments")?,
                    )?;
                    ensure!(args.is_object(), "tool arguments must be an object");
                    reply.calls.push(Call {
                        id: id.into(),
                        name: item["name"].as_str().context("missing tool name")?.into(),
                        args,
                    });
                }
                _ => bail!("unsupported output item: {}", item["type"]),
            }
        }
        ensure!(
            !reply.calls.is_empty() || !reply.text.trim().is_empty(),
            "empty model response"
        );
        Ok(reply)
    }
}

async fn response_json(
    mut response: reqwest::Response,
    messages: bool,
    delta: &mut impl FnMut(&str),
) -> Result<Value> {
    let event_stream = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|s| s.split(';').next() == Some("text/event-stream"));
    if !event_stream {
        return response
            .json()
            .await
            .map_err(reqwest::Error::without_url)
            .context("invalid model response JSON");
    }
    let mut message = crate::messages::Stream::default();
    let mut pending = Vec::new();
    let mut data = String::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(reqwest::Error::without_url)?
    {
        pending.extend_from_slice(&chunk);
        let mut used = 0;
        while let Some(end) = pending[used..].iter().position(|&b| b == b'\n') {
            let line = std::str::from_utf8(&pending[used..used + end])?.trim_end_matches('\r');
            used += end + 1;
            if let Some(value) = line.strip_prefix("data:") {
                data.push_str(value.trim_start_matches(' '));
                data.push('\n');
            } else if line.is_empty() && !data.is_empty() {
                ensure!(
                    data.trim() != "[DONE]",
                    "Model stream ended without a final response"
                );
                let mut event: Value = serde_json::from_str(&data)?;
                data.clear();
                if messages {
                    if let Some(completed) = message.event(event, delta)? {
                        return Ok(completed);
                    }
                    continue;
                }
                match event["type"].as_str() {
                    Some("response.output_text.delta" | "response.refusal.delta") => {
                        delta(event["delta"].as_str().context("missing text delta")?)
                    }
                    Some("response.completed" | "response.failed" | "response.incomplete") => {
                        return Ok(event["response"].take());
                    }
                    Some("error") => bail!(
                        "Responses stream failed: {}: {}",
                        event["code"],
                        event["message"]
                    ),
                    _ => (),
                }
            }
        }
        pending.drain(..used);
    }
    if messages {
        bail!("Messages stream disconnected before message_stop");
    }
    bail!("Responses stream disconnected before completion")
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelSettings {
    pub model: String,
    pub effort: Option<String>,
}

pub const EFFORTS: [&str; 7] = ["auto", "swarm", "low", "medium", "high", "xhigh", "max"];

impl ModelSettings {
    pub fn configured(model: &str) -> Self {
        Self {
            model: env::var("LLMUX_MODEL").unwrap_or_else(|_| {
                if model.is_empty() {
                    "deepseek-flash"
                } else {
                    model
                }
                .to_owned()
            }),
            effort: Some("auto".into()),
        }
    }
}

impl Default for ModelSettings {
    fn default() -> Self {
        Self::configured("")
    }
}

pub struct Model {
    pub settings: ModelSettings,
    client: reqwest::Client,
    url: reqwest::Url,
    key: String,
    store: Store,
    used: Mutex<u64>,
}

#[derive(Serialize)]
struct Responses<'a> {
    include: [&'static str; 1],
    input: &'a [Value],
    instructions: &'a str,
    max_output_tokens: u64,
    model: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    reasoning: Option<Value>,
    store: bool,
    stream: bool,
    tools: &'a [Value],
}

impl Model {
    pub fn new(
        settings: ModelSettings,
        base: Option<String>,
        key_file: Option<PathBuf>,
        store: Store,
        used: u64,
    ) -> Result<Self> {
        let env_base = env::var("LLMUX_BASE_URL").ok();
        let selected = env_base
            .as_ref()
            .or(base.as_ref())
            .context("Set LLMUX_BASE_URL to the model API base or Messages endpoint")?;
        let mut url = reqwest::Url::parse(selected).context("invalid LLMUX_BASE_URL")?;
        ensure!(
            matches!(url.scheme(), "http" | "https")
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none(),
            "invalid LLMUX_BASE_URL"
        );
        let path = url.path().trim_end_matches('/');
        let path = if path.ends_with("/anthropic") {
            format!("{path}/v1/messages")
        } else if path.ends_with("/messages") || path.ends_with("/responses") {
            path.to_owned()
        } else {
            format!("{path}/responses")
        };
        url.set_path(&path);
        let key = match env::var("LLMUX_API_KEY") {
            Ok(key) => key,
            Err(env::VarError::NotPresent) => {
                let path = key_file.context("Set LLMUX_API_KEY or configure agent_key_file")?;
                ensure!(
                    Some(selected) == base.as_ref(),
                    "agent_key_file is only used with its configured agent_base_url; set LLMUX_API_KEY for a different route"
                );
                let mut file = File::open(&path)
                    .with_context(|| format!("open agent_key_file {}", path.display()))?;
                let metadata = file.metadata()?;
                ensure!(
                    metadata.is_file() && metadata.permissions().mode() & 0o077 == 0,
                    "agent_key_file must be a private regular file (chmod 600)"
                );
                let mut key = String::new();
                file.read_to_string(&mut key)?;
                key.trim().to_owned()
            }
            Err(e) => return Err(e).context("LLMUX_API_KEY is not valid text"),
        };
        ensure!(!key.is_empty(), "llmux API key is empty");
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(30))
            .tcp_user_timeout(MODEL_IDLE)
            .read_timeout(MODEL_IDLE)
            .build()?;
        Ok(Self {
            settings,
            client,
            url,
            key,
            store,
            used: Mutex::new(used),
        })
    }
    pub fn messages(&self) -> bool {
        self.url.path().ends_with("/messages")
    }
    pub async fn request(
        &self,
        task: &str,
        instructions: &str,
        input: &[Value],
        tools: &[Value],
        mut publish: impl FnMut(&str) + Send,
    ) -> Result<Reply> {
        let effort = self.settings.effort.as_deref().filter(|s| *s != "swarm");
        let messages = self.messages();
        let (bytes, request) = if messages {
            (
                crate::messages::body(
                    &self.settings.model,
                    effort,
                    instructions,
                    input,
                    tools,
                    OUTPUT,
                )?,
                self.client
                    .post(self.url.clone())
                    .header("x-api-key", &self.key)
                    .header("anthropic-version", "2023-06-01"),
            )
        } else {
            (
                serde_json::to_vec(&Responses {
                    include: ["reasoning.encrypted_content"],
                    input,
                    instructions,
                    max_output_tokens: OUTPUT,
                    model: &self.settings.model,
                    reasoning: effort
                        .filter(|level| *level != "auto")
                        .map(|level| json!({"effort":level})),
                    store: false,
                    stream: true,
                    tools,
                })?,
                self.client.post(self.url.clone()).bearer_auth(&self.key),
            )
        };
        // Input bytes are a conservative allowance, not a tokenizer or billed usage.
        let reserved = bytes.len() as u64 + OUTPUT;
        let request = request
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(bytes);
        let seq = {
            let mut used = self.used.lock().await;
            ensure!(
                *used + reserved <= BUDGET,
                "session budget exhausted (used/reserved {used}, next reservation {reserved})"
            );
            *used += reserved;
            self.store
                .record(task, "Reserve", None, json!(reserved))
                .await?
        };
        let response = request.send().await.map_err(|e| {
            let phase = if e.is_connect() {
                "could not connect to the model gateway"
            } else {
                "did not receive model response headers"
            };
            anyhow::Error::new(e.without_url())
                .context(format!("Model {}: {phase}. Continue in the same session; no tools dispatched from this response", self.settings.model))
        })?;
        let status = response.status();
        let data = if !status.is_success() {
            response
                .text()
                .await
                .map_err(|e| anyhow::Error::new(e.without_url()))
                .map(|text| serde_json::from_str(&text).unwrap_or_else(|_| json!({"message":text})))
        } else {
            response_json(response, messages, &mut publish).await
        }
        .map_err(|e| {
            let detail = if e
                .downcast_ref::<reqwest::Error>()
                .is_some_and(|e| e.is_timeout())
            {
                format!("timed out reading model data: {e:#}")
            } else {
                format!("{e:#}")
            };
            anyhow::anyhow!(
                "Model {}, HTTP {status}: {}. No tools dispatched from this response.",
                self.settings.model,
                detail.replace(&self.key, "[redacted]")
            )
        })?;
        let mut usage = data["usage"].clone();
        if messages
            && let (Some(input), Some(output)) = (
                usage["input_tokens"].as_u64(),
                usage["output_tokens"].as_u64(),
            )
        {
            usage["total_tokens"] = json!(
                input
                    + output
                    + usage["cache_read_input_tokens"].as_u64().unwrap_or(0)
                    + usage["cache_creation_input_tokens"].as_u64().unwrap_or(0)
            );
        }
        self.store.record(task,"Usage",Some(&seq.to_string()),json!({"reserved":reserved,"requested_model":self.settings.model,"model":data["model"],"usage":usage,"status":if messages{&data["stop_reason"]}else{&data["status"]},"http":status.as_u16()})).await?;
        if let Some(total) = usage["total_tokens"].as_u64() {
            let mut used = self.used.lock().await;
            *used = *used - reserved + total;
        }
        if !status.is_success() || !data["error"].is_null() {
            let message = data["error"]["message"]
                .as_str()
                .or(data["error"].as_str())
                .or(data["message"].as_str())
                .map(str::to_owned)
                .unwrap_or_else(|| data.to_string());
            bail!(
                "Model {} (effort {}), HTTP {status}: {}",
                self.settings.model,
                effort.unwrap_or("upstream default"),
                message.replace(&self.key, "[redacted]")
            );
        }
        if messages {
            crate::messages::reply(data)
        } else {
            Reply::parse(data)
        }
    }
}
