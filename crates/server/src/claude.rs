//! The Claude Messages API over raw HTTP with streaming (there is no official Rust SDK).
//!
//! Content blocks are kept as raw JSON so they echo back exactly as received: thinking
//! blocks with their signatures, server tool blocks, and `fallback` boundaries.

use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use futures_util::StreamExt;
use serde_json::{Value, json};
use tokio::sync::mpsc;

const URL: &str = "https://api.anthropic.com/v1/messages";
// Refusals retry on the model Anthropic recommends for their category.
const BETAS: &str = "server-side-fallback-2026-07-01";

pub struct Claude {
    http: reqwest::Client,
    key: String,
}

pub struct Turn {
    pub content: Vec<Value>,
    pub stop_reason: String,
}

/// Haiku takes only the basic web search and no server-side refusal fallbacks.
fn is_haiku(model: &str) -> bool {
    model.starts_with("claude-haiku")
}

/// The web search tool `model` takes.
pub fn web_search(model: &str) -> Value {
    let kind = if is_haiku(model) { "web_search_20250305" } else { "web_search_20260209" };
    json!({"type": kind, "name": "web_search", "max_uses": 3})
}

impl Claude {
    pub fn new(key: String) -> Self {
        let http = reqwest::Client::builder().connect_timeout(Duration::from_secs(10)).build().expect("http client");
        Claude { http, key }
    }

    /// One request. Text deltas go to `text` as they stream; returns the whole turn.
    pub async fn turn(
        &self,
        model: &str,
        effort: &str,
        system: &str,
        tools: &Value,
        messages: &[Value],
        text: &mpsc::UnboundedSender<String>,
    ) -> Result<Turn> {
        let mut body = json!({
            "model": model,
            "max_tokens": 8000,
            "stream": true,
            "system": [{"type": "text", "text": system, "cache_control": {"type": "ephemeral"}}],
            "tools": tools,
            "messages": messages,
            "output_config": {"effort": effort},
        });
        if !is_haiku(model) {
            body["fallbacks"] = json!("default"); // Haiku rejects server-side fallbacks
        }
        let mut attempt = 0;
        let resp = loop {
            attempt += 1;
            let mut req = self.http.post(URL).header("x-api-key", &self.key).header("anthropic-version", "2023-06-01");
            if !is_haiku(model) {
                req = req.header("anthropic-beta", BETAS);
            }
            let r = req.json(&body).send().await;
            match r {
                Ok(r) if r.status().is_success() => break r,
                Ok(r) if attempt < 3 && (r.status().as_u16() == 429 || r.status().as_u16() == 529 || r.status().is_server_error()) => {
                    tracing::warn!(status = %r.status(), "claude busy, retrying");
                }
                Ok(r) => {
                    let status = r.status();
                    bail!("claude {status}: {}", r.text().await.unwrap_or_default());
                }
                Err(e) if attempt < 3 => tracing::warn!("claude: {e}, retrying"),
                Err(e) => return Err(e.into()),
            }
            tokio::time::sleep(Duration::from_millis(800 * attempt)).await;
        };

        let mut content: Vec<Value> = Vec::new();
        let mut partial_json: Vec<String> = Vec::new();
        let mut stop_reason = String::new();
        let mut buf = String::new();
        let mut stream = resp.bytes_stream();
        while let Some(bytes) = stream.next().await {
            buf.push_str(&String::from_utf8_lossy(&bytes.context("reading claude stream")?));
            while let Some(end) = buf.find("\n\n") {
                let event: String = buf.drain(..end + 2).collect();
                let Some(data) = event.lines().find_map(|l| l.strip_prefix("data: ")) else { continue };
                let v: Value = serde_json::from_str(data)?;
                match v["type"].as_str().unwrap_or("") {
                    "content_block_start" => {
                        content.push(v["content_block"].clone());
                        partial_json.push(String::new());
                    }
                    "content_block_delta" => {
                        let i = v["index"].as_u64().unwrap_or(0) as usize;
                        let (Some(block), Some(pj)) = (content.get_mut(i), partial_json.get_mut(i)) else { continue };
                        let d = &v["delta"];
                        match d["type"].as_str().unwrap_or("") {
                            "text_delta" => {
                                let t = d["text"].as_str().unwrap_or("");
                                append(block, "text", t);
                                let _ = text.send(t.to_string());
                            }
                            "input_json_delta" => pj.push_str(d["partial_json"].as_str().unwrap_or("")),
                            "thinking_delta" => append(block, "thinking", d["thinking"].as_str().unwrap_or("")),
                            "signature_delta" => block["signature"] = d["signature"].clone(),
                            "citations_delta" => {
                                if !block["citations"].is_array() {
                                    block["citations"] = json!([]);
                                }
                                block["citations"].as_array_mut().unwrap().push(d["citation"].clone());
                            }
                            _ => {}
                        }
                    }
                    "content_block_stop" => {
                        let i = v["index"].as_u64().unwrap_or(0) as usize;
                        if let (Some(block), Some(pj)) = (content.get_mut(i), partial_json.get(i))
                            && !pj.is_empty()
                        {
                            // Eager input streaming means the server didn't validate this.
                            block["input"] = serde_json::from_str(pj).unwrap_or_else(|_| json!({"INVALID_JSON": pj}));
                        }
                    }
                    "message_delta" => {
                        if let Some(r) = v["delta"]["stop_reason"].as_str() {
                            stop_reason = r.to_string();
                        }
                    }
                    "error" => return Err(anyhow!("claude stream error: {}", v["error"])),
                    _ => {}
                }
            }
        }
        if stop_reason.is_empty() {
            bail!("claude stream ended early");
        }
        Ok(Turn { content: echoable(content), stop_reason })
    }
}

fn append(block: &mut Value, key: &str, s: &str) {
    let cur = block[key].as_str().unwrap_or("").to_string();
    block[key] = Value::String(cur + s);
}

/// After a mid-output fallback, blocks before the last `fallback` boundary that only the
/// declined model could use (thinking, client tool calls, unpaired server tool calls)
/// must not be echoed back. The boundary block itself stays where it is.
fn echoable(content: Vec<Value>) -> Vec<Value> {
    let Some(last) = content.iter().rposition(|b| b["type"] == "fallback") else { return content };
    let results: Vec<String> = content.iter().filter_map(|b| b["tool_use_id"].as_str().map(String::from)).collect();
    content
        .into_iter()
        .enumerate()
        .filter(|(i, b)| {
            if *i >= last {
                return true;
            }
            match b["type"].as_str().unwrap_or("") {
                "thinking" | "redacted_thinking" | "tool_use" => false,
                "server_tool_use" => results.iter().any(|r| Some(r.as_str()) == b["id"].as_str()),
                _ => true,
            }
        })
        .map(|(_, b)| b)
        .collect()
}
