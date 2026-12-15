use crate::model::{Call, Reply};
use anyhow::{Context, Result, bail, ensure};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::HashSet;

#[derive(Serialize)]
struct Messages<'a> {
    max_tokens: u64,
    messages: Vec<Message<'a>>,
    model: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    output_config: Option<Value>,
    stream: bool,
    system: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    thinking: Option<Value>,
    tools: Vec<Tool<'a>>,
}

#[derive(Serialize)]
struct Tool<'a> {
    description: &'a Value,
    input_schema: &'a Value,
    name: &'a Value,
}

#[derive(Serialize)]
struct Message<'a> {
    content: Vec<Block<'a>>,
    role: &'static str,
}

#[derive(Serialize)]
#[serde(untagged)]
enum Block<'a> {
    Native(&'a Value),
    Text {
        text: &'a str,
        r#type: &'static str,
    },
    ToolResult {
        content: &'a Value,
        tool_use_id: &'a Value,
        r#type: &'static str,
    },
    Other(Value),
}

impl<'a> Messages<'a> {
    fn content(&mut self, role: &'static str) -> &mut Vec<Block<'a>> {
        if self.messages.last().is_none_or(|m| m.role != role) {
            self.messages.push(Message {
                role,
                content: vec![],
            });
        }
        &mut self.messages.last_mut().unwrap().content
    }
}

pub(super) fn body(
    model: &str,
    effort: Option<&str>,
    instructions: &str,
    input: &[Value],
    tools: &[Value],
    max: u64,
) -> Result<Vec<u8>> {
    let (thinking, output_config) = match effort {
        Some("auto") => (Some(json!({"type":"adaptive"})), None),
        Some(level @ ("low" | "medium" | "high" | "xhigh" | "max")) => {
            (None, Some(json!({"effort": level})))
        }
        None => (None, None),
        Some(other) => bail!("unsupported Messages effort: {other}"),
    };
    let mut body = Messages {
        max_tokens: max,
        messages: vec![],
        model,
        output_config,
        stream: true,
        system: instructions,
        thinking,
        tools: tools
            .iter()
            .map(|t| Tool {
                description: &t["description"],
                input_schema: &t["parameters"],
                name: &t["name"],
            })
            .collect(),
    };
    for item in input {
        match item["type"].as_str() {
            Some("anthropic_assistant") => {
                let blocks = item["content"]
                    .as_array()
                    .context("invalid assistant blocks")?;
                body.content("assistant")
                    .extend(blocks.iter().map(Block::Native));
            }
            Some("function_call") => {
                let args = item["arguments"].as_str().context("missing arguments")?;
                body.content("assistant").push(Block::Other(json!({
                    "type":"tool_use", "id": item["call_id"], "name": item["name"],
                    "input": serde_json::from_str::<Value>(args)?
                })));
            }
            Some("function_call_output") => body.content("user").push(Block::ToolResult {
                content: &item["output"],
                tool_use_id: &item["call_id"],
                r#type: "tool_result",
            }),
            None => {
                let role = match item["role"].as_str() {
                    Some("user" | "developer") => "user",
                    Some("assistant") => "assistant",
                    _ => bail!("unsupported message role: {}", item["role"]),
                };
                let text = item["content"].as_str().context("expected text message")?;
                body.content(role).push(Block::Text {
                    text,
                    r#type: "text",
                });
            }
            other => bail!("unsupported Messages input: {other:?}"),
        }
    }
    Ok(serde_json::to_vec(&body)?)
}

pub(super) fn reply(mut data: Value) -> Result<Reply> {
    ensure!(
        data["type"] == "message" && data["role"] == "assistant",
        "expected an assistant message"
    );
    ensure!(
        matches!(
            data["stop_reason"].as_str(),
            Some("end_turn" | "tool_use" | "stop_sequence" | "refusal")
        ),
        "Messages response not completed: {}",
        data["stop_reason"]
    );
    let content = data["content"]
        .as_array()
        .context("missing message content")?;
    let mut ids = HashSet::new();
    let mut calls = vec![];
    let mut text = String::new();
    for b in content {
        match b["type"].as_str() {
            Some("thinking" | "redacted_thinking") => (),
            Some("text") => text.push_str(b["text"].as_str().context("missing text")?),
            Some("tool_use") => {
                let id = b["id"].as_str().context("missing tool use id")?;
                ensure!(
                    !id.is_empty() && ids.insert(id),
                    "empty or duplicate tool use id"
                );
                ensure!(b["input"].is_object(), "tool input must be an object");
                calls.push(Call {
                    id: id.into(),
                    name: b["name"].as_str().context("missing tool name")?.into(),
                    args: b["input"].clone(),
                });
            }
            other => bail!("unsupported Messages block: {other:?}"),
        }
    }
    ensure!(
        (data["stop_reason"] == "tool_use") != calls.is_empty(),
        "tool calls disagree with Messages stop reason"
    );
    ensure!(
        !calls.is_empty() || !text.trim().is_empty(),
        "empty Messages response ({})",
        data["stop_reason"]
    );
    Ok(Reply {
        prompt: None,
        calls,
        text,
        output: vec![],
        native: Some(data["content"].take()),
    })
}

#[derive(Default)]
pub(super) struct Stream {
    message: Value,
    block: Option<Value>,
    arguments: String,
}

impl Stream {
    pub(super) async fn event(
        &mut self,
        mut event: Value,
        publish: &mut impl AsyncFnMut(&str),
    ) -> Result<Option<Value>> {
        match event["type"].as_str() {
            Some("message_start") => {
                ensure!(self.message.is_null(), "duplicate message_start");
                self.message = event["message"].take();
                ensure!(
                    self.message["content"]
                        .as_array()
                        .is_some_and(Vec::is_empty),
                    "expected empty initial message content"
                );
            }
            Some("content_block_start" | "content_block_delta" | "content_block_stop") => {
                let blocks = self.message["content"]
                    .as_array_mut()
                    .context("block before message_start")?;
                ensure!(
                    event["index"].as_u64() == Some(blocks.len() as u64),
                    "unexpected content block index"
                );
                match event["type"].as_str().unwrap() {
                    "content_block_start" => {
                        ensure!(self.block.is_none(), "previous content block not finished");
                        self.block = Some(event["content_block"].take());
                    }
                    "content_block_delta" => {
                        let block = self.block.as_mut().context("delta before block start")?;
                        let d = &event["delta"];
                        let field = match (block["type"].as_str(), d["type"].as_str()) {
                            (Some("text"), Some("text_delta")) => "text",
                            (Some("thinking"), Some("thinking_delta")) => "thinking",
                            (Some("thinking"), Some("signature_delta")) => "signature",
                            (Some("tool_use"), Some("input_json_delta")) => {
                                self.arguments.push_str(
                                    d["partial_json"].as_str().context("missing partial_json")?,
                                );
                                return Ok(None);
                            }
                            _ => bail!("unsupported delta {} for {}", d["type"], block["type"]),
                        };
                        let part = d[field].as_str().context("missing delta value")?;
                        let value = block
                            .as_object_mut()
                            .unwrap()
                            .entry(field)
                            .or_insert_with(|| Value::String(String::new()));
                        let Value::String(full) = value else {
                            bail!("expected string for {field}")
                        };
                        full.push_str(part);
                        if field == "text" {
                            publish(part).await;
                        }
                    }
                    _ => {
                        let mut block = self.block.take().context("stop before block start")?;
                        if !self.arguments.is_empty() {
                            block["input"] = serde_json::from_str(&self.arguments)
                                .context("invalid streamed tool input")?;
                            self.arguments.clear();
                        }
                        blocks.push(block);
                    }
                }
            }
            Some("message_delta") => {
                ensure!(
                    self.message.is_object() && self.block.is_none(),
                    "unexpected message_delta"
                );
                for (k, v) in event["delta"]
                    .as_object()
                    .context("missing message delta")?
                {
                    self.message[k] = v.clone();
                }
                if let Some(usage) = event["usage"].as_object() {
                    for (k, v) in usage {
                        self.message["usage"][k] = v.clone();
                    }
                }
            }
            Some("message_stop") => {
                ensure!(
                    self.block.is_none() && self.message["stop_reason"].is_string(),
                    "incomplete Messages stream"
                );
                return Ok(Some(self.message.take()));
            }
            _ => (),
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn next_prompt_matches_replay_with_fractional_tool_arguments() -> Result<()> {
        let mut live = reply(serde_json::from_str(
            r#"{
            "type":"message","role":"assistant","stop_reason":"tool_use",
            "content":[{"type":"tool_use","id":"a","name":"read","input":{"x":1.0000000000000014}}]
        }"#,
        )?)?;
        let mut saved: Reply = serde_json::from_slice(&serde_json::to_vec(&live)?)?;
        let prompt = |reply: &mut Reply| {
            let mut input = reply.take_items();
            input.push(json!({"type":"function_call_output","call_id":"a","output":"ok"}));
            body("model", None, "", &input, &[], 4096)
        };
        assert_eq!(
            String::from_utf8(prompt(&mut live)?)?,
            String::from_utf8(prompt(&mut saved)?)?
        );
        Ok(())
    }

    #[tokio::test]
    async fn signed_thinking_and_parallel_tool_results_survive_the_next_request() -> Result<()> {
        let content = json!([
            {"type":"thinking","thinking":"","signature":"signed"},
            {"type":"tool_use","id":"a","name":"read","input":{"path":"a"}},
            {"type":"tool_use","id":"b","name":"read","input":{"path":"b"}}
        ]);
        let mut message = Stream::default();
        let mut events = vec![
            json!({"type":"message_start","message":{"type":"message","role":"assistant","content":[],"usage":{"input_tokens":37,"output_tokens":1}}}),
            json!({"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"signed"}}),
            json!({"type":"content_block_stop","index":0}),
        ];
        for (index, id) in [(1, "a"), (2, "b")] {
            events.extend([
                json!({"type":"content_block_start","index":index,"content_block":{"type":"tool_use","id":id,"name":"read","input":{}}}),
                json!({"type":"content_block_delta","index":index,"delta":{"type":"input_json_delta","partial_json":"{\"path\":"}}),
                json!({"type":"content_block_delta","index":index,"delta":{"type":"input_json_delta","partial_json":format!("\"{id}\"}}")}}),
                json!({"type":"content_block_stop","index":index}),
            ]);
        }
        events.push(json!({"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":19}}));
        let mut publish = async |_: &str| panic!("private thinking or tool input leaked as text");
        for event in events {
            assert!(message.event(event, &mut publish).await?.is_none());
        }
        let complete = message
            .event(json!({"type":"message_stop"}), &mut publish)
            .await?
            .unwrap();
        assert_eq!(
            complete["usage"],
            json!({"input_tokens":37,"output_tokens":19})
        );
        let mut input = reply(complete)?.take_items();
        input.extend([
            json!({"type":"function_call_output","call_id":"a","output":"first"}),
            json!({"type":"function_call_output","call_id":"b","output":"second"}),
            json!({"role":"user","content":"Continue."}),
        ]);
        let next: Value =
            serde_json::from_slice(&body("model", Some("auto"), "test", &input, &[], 4096)?)?;
        assert_eq!(next["messages"][0]["content"], content);
        assert_eq!(
            next["messages"][1]["content"],
            json!([
                {"type":"tool_result","tool_use_id":"a","content":"first"},
                {"type":"tool_result","tool_use_id":"b","content":"second"},
                {"type":"text","text":"Continue."}
            ])
        );
        Ok(())
    }
}
