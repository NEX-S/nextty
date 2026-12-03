use crate::store::{Event, Store};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::HashSet, env, time::Duration};
use tokio::sync::Mutex;

const BUDGET: u64 = 262144;
const OUTPUT: u64 = 4096;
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
}

impl Reply {
    pub fn items(&self) -> Vec<Value> {
        let mut items = Vec::new();
        if !self.text.is_empty() {
            items.push(json!({"role":"assistant","content":self.text}));
        }
        items.extend(self.calls.iter().map(|c| json!({"type":"function_call","name":c.name,"call_id":c.id,"arguments":c.args.to_string()})));
        items
    }
    fn parse(v: &Value) -> Result<Self> {
        ensure!(
            v["status"] == "completed",
            "model response not completed: {} ({})",
            v["status"],
            v["incomplete_details"]
        );
        let mut reply = Self {
            calls: vec![],
            text: String::new(),
        };
        let mut ids = HashSet::new();
        for item in v["output"].as_array().context("missing response.output")? {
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

pub struct Model {
    pub name: String,
    client: reqwest::Client,
    url: reqwest::Url,
    key: String,
    store: Store,
    used: Mutex<u64>,
}
impl Model {
    pub fn new(
        name: String,
        base: Option<String>,
        store: Store,
        history: &[Event],
    ) -> Result<Self> {
        let base = env::var("LLMUX_BASE_URL")
            .ok()
            .or(base)
            .context("请设置 LLMUX_BASE_URL（Responses base URL）")?;
        let url = reqwest::Url::parse(&format!("{}/responses", base.trim_end_matches('/')))
            .context("invalid LLMUX_BASE_URL")?;
        ensure!(
            matches!(url.scheme(), "http" | "https")
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none(),
            "invalid LLMUX_BASE_URL"
        );
        let key = env::var("LLMUX_API_KEY").context("请设置 LLMUX_API_KEY")?;
        ensure!(!key.is_empty(), "LLMUX_API_KEY is empty");
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(180))
            .build()?;
        let mut used = 0;
        for e in history {
            if e.kind == "Reserve" {
                used += e.body.as_u64().context("invalid reservation")?
            }
            if e.kind == "Usage"
                && let Some(total) = e.body["usage"]["total_tokens"].as_u64()
            {
                used = used - e.body["reserved"].as_u64().context("invalid usage")? + total;
            }
        }
        Ok(Self {
            name,
            client,
            url,
            key,
            store,
            used: Mutex::new(used),
        })
    }
    pub async fn request(
        &self,
        task: &str,
        instructions: &str,
        input: &[Value],
        tools: &[Value],
    ) -> Result<Reply> {
        let body = json!({"model":self.name,"instructions":instructions,"input":input,"tools":tools,"max_output_tokens":OUTPUT,"store":false});
        // Input bytes are a conservative allowance, not a tokenizer or billed usage.
        let reserved = body.to_string().len() as u64 + OUTPUT;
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
        let response = self
            .client
            .post(self.url.clone())
            .bearer_auth(&self.key)
            .json(&body)
            .send()
            .await
            .map_err(reqwest::Error::without_url)?;
        let status = response.status();
        let data: Value = response
            .json()
            .await
            .map_err(reqwest::Error::without_url)
            .with_context(|| format!("invalid Responses JSON (HTTP {status})"))?;
        let usage = &data["usage"];
        self.store.record(task,"Usage",Some(&seq.to_string()),json!({"reserved":reserved,"requested_model":self.name,"model":data["model"],"usage":usage,"status":data["status"],"http":status.as_u16()})).await?;
        if let Some(total) = usage["total_tokens"].as_u64() {
            let mut used = self.used.lock().await;
            *used = *used - reserved + total;
        }
        if !status.is_success() {
            let msg = data["error"]["message"]
                .as_str()
                .unwrap_or("model request failed")
                .replace(&self.key, "[redacted]");
            bail!("Responses HTTP {status}: {msg}");
        }
        Reply::parse(&data)
    }
}
