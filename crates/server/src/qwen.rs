//! The Qwen4 model on the LAN as a stand-in brain, for when Claude can't be reached
//! (a revoked API key, an outage). OpenAI-style chat, streamed: this server answers
//! streamed requests promptly but can hang on unstreamed ones. It has no tool calling
//! (asked to set a timer, it claims it did), so it only talks, and is told so.

use std::time::Duration;

use anyhow::{Context, Result, bail};
use futures_util::StreamExt;
use serde_json::{Value, json};
use tokio::sync::mpsc;

/// Appended to the system prompt and to the request itself: what it can't do. In the
/// system prompt alone it still claimed "已为您设置…提醒" for a timer it couldn't set.
const WITHOUT_TOOLS: &str = "\n\n重要：你现在没有任何工具，不能定时、提醒、闹钟、调音量、记东西、查日历或上网。\
如果被要求做这些，只说“现在做不到”，绝对不要说已经做好了。\n\
(You have no tools right now: never claim you set a timer, changed anything or looked something up.)";
const REMINDER: &str = "\n（如果这需要定时、提醒、调音量、记东西或查资料，就直说现在做不到；否则照常简短回答，不提这件事。）";

pub struct Qwen {
    base: String,
    key: String,
    model: String,
    http: reqwest::Client,
}

impl Qwen {
    /// From QWEN4_BASE_URL / QWEN4_API_KEY (QWEN4_CHAT_MODEL, default qwen4-35b-a3b: with
    /// thinking off it answered in 0.6 s where qwen4-instant took 4).
    pub fn from_env() -> Option<Self> {
        let base = std::env::var("QWEN4_BASE_URL").ok().filter(|s| !s.is_empty())?;
        let key = std::env::var("QWEN4_API_KEY").ok().filter(|s| !s.is_empty())?;
        let model = std::env::var("QWEN4_CHAT_MODEL").unwrap_or_else(|_| "qwen4-35b-a3b".into());
        let http = reqwest::Client::builder().timeout(Duration::from_secs(60)).build().ok()?;
        Some(Qwen { base: base.trim_end_matches('/').to_string(), key, model, http })
    }

    /// Answers the conversation (Claude-format `messages`), streaming text to `text`;
    /// returns the whole reply.
    pub async fn chat(&self, system: &str, messages: &[Value], text: &mpsc::UnboundedSender<String>) -> Result<String> {
        let mut chat = vec![json!({"role": "system", "content": format!("{system}{WITHOUT_TOOLS}")})];
        let turns = plain(messages);
        let last = turns.len().saturating_sub(1);
        for (i, (role, content)) in turns.into_iter().enumerate() {
            let content = if i == last && role == "user" { format!("{content}{REMINDER}") } else { content };
            chat.push(json!({"role": role, "content": content}));
        }
        let body = json!({
            "model": self.model, "messages": chat, "max_tokens": 400, "stream": true,
            "chat_template_kwargs": {"enable_thinking": false},
        });
        let resp = self
            .http
            .post(format!("{}/v1/chat/completions", self.base))
            .bearer_auth(&self.key)
            .json(&body)
            .send()
            .await
            .context("Qwen4")?;
        if !resp.status().is_success() {
            bail!("Qwen4 {}: {}", resp.status(), resp.text().await.unwrap_or_default());
        }
        let mut stream = resp.bytes_stream();
        let (mut buf, mut reply) = (String::new(), String::new());
        while let Some(chunk) = stream.next().await {
            buf.push_str(&String::from_utf8_lossy(&chunk.context("Qwen4 stream")?));
            while let Some(i) = buf.find('\n') {
                let line = buf[..i].trim().to_string();
                buf.drain(..=i);
                let Some(data) = line.strip_prefix("data:").map(str::trim) else { continue };
                if data == "[DONE]" {
                    return Ok(reply);
                }
                let v: Value = serde_json::from_str(data).unwrap_or_default();
                // It writes markdown even when told not to; the voice would read the symbols.
                if let Some(t) =
                    v["choices"][0]["delta"]["content"].as_str().map(|t| t.replace(['*', '#', '`'], "")).filter(|t| !t.is_empty())
                {
                    reply.push_str(&t);
                    let _ = text.send(t);
                }
            }
        }
        Ok(reply)
    }
}

/// The conversation as plain user/assistant text: tool calls and results dropped,
/// consecutive turns of the same role joined.
fn plain(messages: &[Value]) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for m in messages {
        let role = m["role"].as_str().unwrap_or("user").to_string();
        let text = match &m["content"] {
            Value::String(s) => s.clone(),
            Value::Array(blocks) => {
                blocks.iter().filter(|b| b["type"] == "text").filter_map(|b| b["text"].as_str()).collect::<Vec<_>>().join("")
            }
            _ => String::new(),
        };
        if text.trim().is_empty() {
            continue;
        }
        match out.last_mut() {
            Some((r, t)) if *r == role => {
                t.push('\n');
                t.push_str(&text);
            }
            _ => out.push((role, text)),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_only_the_words() {
        let messages = vec![
            json!({"role": "user", "content": "[10:00] 十分钟后提醒我"}),
            json!({"role": "assistant", "content": [{"type": "text", "text": "好的。"}, {"type": "tool_use", "id": "t", "name": "set_timer", "input": {}}]}),
            json!({"role": "user", "content": [{"type": "tool_result", "tool_use_id": "t", "content": "ok"}]}),
            json!({"role": "assistant", "content": [{"type": "text", "text": "定好了。"}]}),
            json!({"role": "user", "content": "[10:01] 谢谢"}),
        ];
        assert_eq!(
            plain(&messages),
            vec![
                ("user".into(), "[10:00] 十分钟后提醒我".into()),
                ("assistant".into(), "好的。\n定好了。".into()),
                ("user".into(), "[10:01] 谢谢".into())
            ]
        );
    }
}

#[cfg(test)]
mod live {
    use super::*;

    /// One real answer from the LAN model (needs QWEN4_BASE_URL and QWEN4_API_KEY).
    #[tokio::test]
    #[ignore]
    async fn answers_for_real() {
        let Some(q) = Qwen::from_env() else { return eprintln!("QWEN4_* not set: skipped") };
        let (tx, mut rx) = mpsc::unbounded_channel();
        let reply = q
            .chat(
                "你是家里的语音助手，回答要很短。",
                &[json!({"role": "user", "content": std::env::var("QUESTION").unwrap_or_else(|_| "十分钟后提醒我关火".into())})],
                &tx,
            )
            .await
            .unwrap();
        drop(tx);
        let mut pieces = 0;
        while rx.recv().await.is_some() {
            pieces += 1;
        }
        println!("{pieces} pieces: {reply}");
        assert!(!reply.is_empty() && pieces > 1);
    }
}
