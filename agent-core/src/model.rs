use crate::store::Store;
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    env,
    fs::File,
    io::Read,
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    sync::OnceLock,
    time::{Duration, SystemTime},
};

pub const OUTPUT: u64 = 4096;
const MAX_OUTPUT: u64 = 16_384;
const MODEL_IDLE: Duration = Duration::from_secs(180);

pub enum Progress<'a> {
    Text(&'a str),
    Retry(String),
}

#[derive(Debug)]
pub struct ContextFull(String);

impl std::fmt::Display for ContextFull {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Debug)]
struct OutputLimit(u64);

impl std::fmt::Display for OutputLimit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Model response truncated at {} output tokens; no tools dispatched",
            self.0
        )
    }
}

fn context_full(status: reqwest::StatusCode, data: &Value) -> bool {
    if !status.is_success() && !matches!(status.as_u16(), 400 | 413 | 422) {
        return false;
    }
    let error = &data["error"];
    data["stop_reason"] == "model_context_window_exceeded"
        || data["incomplete_details"]["reason"] == "context_length_exceeded"
        || error["code"] == "context_length_exceeded"
        || error["type"] == "context_length_exceeded"
        || (error["type"] == "invalid_request_error"
            && error["message"].as_str().is_some_and(|message| {
                let message = message.to_ascii_lowercase();
                message.contains("prompt is too long") || message.contains("maximum context length")
            }))
}

#[derive(Debug)]
struct Transient {
    message: String,
    after: Option<Duration>,
}

impl std::fmt::Display for Transient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

fn failure(message: String, retry: bool, after: Option<Duration>) -> anyhow::Error {
    if retry {
        anyhow::Error::msg(Transient { message, after })
    } else {
        anyhow::Error::msg(message)
    }
}

fn retry_after(headers: &reqwest::header::HeaderMap) -> Option<Duration> {
    let value = headers
        .get(reqwest::header::RETRY_AFTER)?
        .to_str()
        .ok()?
        .trim();
    if let Ok(seconds) = value.parse() {
        return Some(Duration::from_secs(seconds));
    }
    Some(
        httpdate::parse_http_date(value)
            .ok()?
            .duration_since(SystemTime::now())
            .unwrap_or_default(),
    )
}

fn transient_gateway_error(status: reqwest::StatusCode, error: &Value) -> bool {
    let code = error["code"].as_str().or(error["type"].as_str());
    match status.as_u16() {
        408 | 500 | 502 | 503 | 504 | 529 => true,
        429 => !matches!(
            code,
            Some("insufficient_quota" | "billing_hard_limit_reached")
        ),
        _ => {
            status.is_success()
                && matches!(
                    code,
                    Some(
                        "server_error"
                            | "api_error"
                            | "overloaded_error"
                            | "rate_limit_error"
                            | "rate_limit_exceeded"
                    )
                )
        }
    }
}

#[test]
fn rate_limits_are_not_billing_failures() {
    let status = reqwest::StatusCode::TOO_MANY_REQUESTS;
    assert!(transient_gateway_error(
        status,
        &json!({"type":"rate_limit_error"})
    ));
    assert!(!transient_gateway_error(
        status,
        &json!({"code":"insufficient_quota"})
    ));
    assert!(!transient_gateway_error(
        reqwest::StatusCode::UNAUTHORIZED,
        &Value::Null
    ));
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert("retry-after", "13".parse().unwrap());
    assert_eq!(retry_after(&headers), Some(Duration::from_secs(13)));
    headers.insert(
        "retry-after",
        "Sun, 06 Nov 1994 08:49:37 GMT".parse().unwrap(),
    );
    assert_eq!(retry_after(&headers), Some(Duration::ZERO));
}

#[derive(Serialize, Deserialize, Clone)]
pub struct Call {
    pub id: String,
    pub name: String,
    pub args: Value,
}

#[derive(Clone, Copy, Default, Serialize, Deserialize)]
pub struct PromptSize {
    bytes: u64,
    tokens: u64,
}

impl PromptSize {
    pub fn estimate(self, bytes: usize) -> u64 {
        // Only the appended portion is unknown. After a window change estimate afresh.
        let added = (bytes as u64).saturating_sub(self.bytes);
        self.tokens.saturating_add(added.div_ceil(3))
    }
}

#[derive(Serialize, Deserialize)]
pub struct Reply {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<PromptSize>,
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
            prompt: None,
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
    delta: &mut impl AsyncFnMut(&str),
) -> Result<Value> {
    let event_stream = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|s| s.split(';').next() == Some("text/event-stream"));
    if !event_stream {
        let bytes = response
            .bytes()
            .await
            .map_err(reqwest::Error::without_url)?;
        return serde_json::from_slice(&bytes).context("invalid model response JSON");
    }
    let mut message = crate::messages::Stream::default();
    let mut pending = Vec::new();
    let mut data = String::new();
    'stream: while let Some(chunk) = response
        .chunk()
        .await
        .map_err(reqwest::Error::without_url)?
    {
        // The buffered tail was already scanned. Large final events can span
        // many chunks, including chunks split in the middle of a UTF-8 scalar.
        let offset = pending.len();
        pending.extend_from_slice(&chunk);
        let mut used = 0;
        for i in memchr::memchr_iter(b'\n', &chunk) {
            let line = std::str::from_utf8(&pending[used..offset + i])?.trim_end_matches('\r');
            used = offset + i + 1;
            if let Some(value) = line.strip_prefix("data:") {
                data.push_str(value.trim_start_matches(' '));
                data.push('\n');
            } else if line.is_empty() && !data.is_empty() {
                if data.trim() == "[DONE]" {
                    break 'stream;
                }
                let mut event: Value = serde_json::from_str(&data)?;
                data.clear();
                if event["type"] == "error" {
                    return Ok(if messages {
                        event
                    } else {
                        json!({"error": event})
                    });
                }
                if messages {
                    if let Some(completed) = message.event(event, delta).await? {
                        return Ok(completed);
                    }
                    continue;
                }
                match event["type"].as_str() {
                    Some("response.output_text.delta" | "response.refusal.delta") => {
                        delta(event["delta"].as_str().context("missing text delta")?).await
                    }
                    Some("response.completed" | "response.failed" | "response.incomplete") => {
                        return Ok(event["response"].take());
                    }
                    _ => (),
                }
            }
        }
        pending.drain(..used);
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::UnexpectedEof,
        if messages {
            "Messages stream disconnected before message_stop"
        } else {
            "Responses stream disconnected before completion"
        },
    )
    .into())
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
    key_file: Option<PathBuf>,
    selected_base: String,
    configured_base: Option<String>,
    key: OnceLock<Result<String>>,
    store: Store,
    max_retries: u8,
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
        max_retries: u8,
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
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .connect_timeout(Duration::from_secs(30))
            .tcp_user_timeout(MODEL_IDLE)
            .read_timeout(MODEL_IDLE)
            .build()?;
        Ok(Self {
            settings,
            client,
            url,
            key_file,
            selected_base: selected.clone(),
            configured_base: base,
            key: OnceLock::new(),
            store,
            max_retries,
        })
    }
    fn load_key(&self) -> Result<String> {
        let key = match env::var("LLMUX_API_KEY") {
            Ok(key) => key,
            Err(env::VarError::NotPresent) => {
                let path = self
                    .key_file
                    .as_ref()
                    .context("Set LLMUX_API_KEY or configure agent_key_file")?;
                ensure!(
                    Some(&self.selected_base) == self.configured_base.as_ref(),
                    "agent_key_file is only used with its configured agent_base_url; set LLMUX_API_KEY for a different route"
                );
                let mut file = File::open(path)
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
        Ok(key)
    }
    fn key(&self) -> Result<&str> {
        match self.key.get_or_init(|| self.load_key()) {
            Ok(key) => Ok(key),
            Err(error) => Err(anyhow::anyhow!("{error:#}")),
        }
    }
    pub fn validate_key(&self) -> Result<()> {
        self.key().map(|_| ())
    }
    pub fn messages(&self) -> bool {
        self.url.path().ends_with("/messages")
    }
    pub fn endpoint_id(&self) -> String {
        crate::files::version(self.url.as_str().as_bytes())
    }
    pub fn body(
        &self,
        instructions: &str,
        input: &[Value],
        tools: &[Value],
        output: u64,
    ) -> Result<Vec<u8>> {
        let effort = self.settings.effort.as_deref().filter(|s| *s != "swarm");
        if self.messages() {
            return crate::messages::body(
                &self.settings.model,
                effort,
                instructions,
                input,
                tools,
                output,
            );
        }
        Ok(serde_json::to_vec(&Responses {
            include: ["reasoning.encrypted_content"],
            input,
            instructions,
            max_output_tokens: output,
            model: &self.settings.model,
            reasoning: effort
                .filter(|level| *level != "auto")
                .map(|level| json!({"effort":level})),
            store: false,
            stream: true,
            tools,
        })?)
    }

    fn post(&self, bytes: Vec<u8>) -> Result<reqwest::Request> {
        let key = self.key()?;
        let request = self.client.post(self.url.clone());
        let request = if self.messages() {
            request
                .header("x-api-key", key)
                .header("anthropic-version", "2023-06-01")
        } else {
            request.bearer_auth(key)
        };
        Ok(request
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(bytes)
            .build()
            .map_err(reqwest::Error::without_url)?)
    }

    pub async fn request(
        &self,
        task: &str,
        initial: Vec<u8>,
        build: impl Fn(u64) -> Result<Vec<u8>>,
        mut publish: impl AsyncFnMut(Progress<'_>),
    ) -> Result<Reply> {
        let mut output = OUTPUT;
        let mut request = self.post(initial)?;
        let mut retries = 0;
        loop {
            let attempt = request.try_clone().expect("in-memory request body");
            let result = self
                .attempt(task, attempt, output, async |text| {
                    publish(Progress::Text(text)).await
                })
                .await;
            let Err(error) = result else { return result };
            if retries >= self.max_retries {
                return Err(error);
            }
            if error.is::<OutputLimit>() && output < MAX_OUTPUT {
                output *= 2;
                retries += 1;
                publish(Progress::Retry(format!(
                    "Response truncated; retry {retries}/{} with {output} output tokens",
                    self.max_retries
                )))
                .await;
                request = self.post(build(output)?)?;
                continue;
            }
            let Some(transient) = error.downcast_ref::<Transient>() else {
                return Err(error);
            };
            let delay = transient
                .after
                .unwrap_or_else(|| Duration::from_secs((1 << retries.min(5)).min(30)));
            if delay > Duration::from_secs(300) {
                return Err(error.context(format!(
                    "Retry-After {}s exceeds the 5 minute automatic wait limit",
                    delay.as_secs()
                )));
            }
            retries += 1;
            publish(Progress::Retry(format!(
                "Model retry {retries}/{} in {}s",
                self.max_retries,
                delay.as_secs()
            )))
            .await;
            tokio::time::sleep(delay).await;
        }
    }

    async fn attempt(
        &self,
        task: &str,
        request: reqwest::Request,
        output: u64,
        mut publish: impl AsyncFnMut(&str),
    ) -> Result<Reply> {
        let bytes = request
            .body()
            .and_then(reqwest::Body::as_bytes)
            .expect("in-memory request body")
            .len() as u64;
        let reserved = bytes + output;
        let seq = self.store.reserve(task, reserved).await?;
        let key = self.key()?;
        let response = self.client.execute(request).await.map_err(|e| {
            let phase = if e.is_connect() {
                "could not connect to the model gateway"
            } else {
                "did not receive model response headers"
            };
            let retry = e.is_timeout() || e.is_connect() || e.is_request();
            let detail = format!("{:#}", anyhow::Error::new(e.without_url()));
            failure(
                format!(
                    "Model {}: {phase}: {}. No tools dispatched from this response.",
                    self.settings.model,
                    detail.replace(key, "[redacted]")
                ),
                retry,
                None,
            )
        })?;
        let status = response.status();
        let after = retry_after(response.headers());
        let messages = self.messages();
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
            let network = e.downcast_ref::<reqwest::Error>();
            let retry = if status.is_success() {
                network.is_some()
                    || e.downcast_ref::<std::io::Error>()
                        .is_some_and(|e| e.kind() == std::io::ErrorKind::UnexpectedEof)
            } else {
                transient_gateway_error(status, &Value::Null)
            };
            let detail = if network.is_some_and(|e| e.is_timeout()) {
                format!("timed out reading model data: {e:#}")
            } else {
                format!("{e:#}")
            };
            failure(
                format!(
                    "Model {}, HTTP {status}: {}. No tools dispatched from this response.",
                    self.settings.model,
                    detail.replace(key, "[redacted]")
                ),
                retry,
                after,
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
                    .saturating_add(output)
                    .saturating_add(usage["cache_read_input_tokens"].as_u64().unwrap_or(0))
                    .saturating_add(usage["cache_creation_input_tokens"].as_u64().unwrap_or(0))
            );
        }
        let prompt = usage["total_tokens"]
            .as_u64()
            .map(|n| n.saturating_sub(usage["output_tokens"].as_u64().unwrap_or(0)))
            .or_else(|| usage["input_tokens"].as_u64())
            .filter(|&tokens| tokens > 0)
            .map(|tokens| PromptSize { bytes, tokens });
        self.store
            .settle(
                task,
                seq,
                json!({
                    "reserved": reserved, "requested_model": self.settings.model,
                    "model": data["model"], "usage": usage, "http": status.as_u16(),
                    "status": if messages { &data["stop_reason"] } else { &data["status"] }
                }),
            )
            .await?;
        let full = context_full(status, &data);
        if full || !status.is_success() || !data["error"].is_null() {
            let message = data["error"]["message"]
                .as_str()
                .or(data["error"].as_str())
                .or(data["message"].as_str())
                .map(str::to_owned)
                .unwrap_or_else(|| {
                    if full {
                        "model context window exceeded".into()
                    } else {
                        data.to_string()
                    }
                });
            let detail = format!(
                "Model {} (effort {}), HTTP {status}: {}",
                self.settings.model,
                self.settings
                    .effort
                    .as_deref()
                    .unwrap_or("upstream default"),
                message.replace(key, "[redacted]")
            );
            if full {
                return Err(anyhow::Error::msg(ContextFull(detail)));
            }
            return Err(failure(
                detail,
                transient_gateway_error(status, &data["error"]),
                after,
            ));
        }
        if data["stop_reason"] == "max_tokens"
            || (data["status"] == "incomplete"
                && data["incomplete_details"]["reason"] == "max_output_tokens")
        {
            return Err(anyhow::Error::msg(OutputLimit(output)));
        }
        let mut reply = if messages {
            crate::messages::reply(data)?
        } else {
            Reply::parse(data)?
        };
        reply.prompt = prompt;
        Ok(reply)
    }
}
