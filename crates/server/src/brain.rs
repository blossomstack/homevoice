//! Jarvis: the conversation with Claude, its tools, and what it remembers about the family.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Result;
use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::claude::Claude;
use crate::home::Home;

/// A conversation idle this long starts fresh next time.
const FORGET_AFTER: Duration = Duration::from_secs(30 * 60);
const MAX_MESSAGES: usize = 80;

const PROMPT: &str = "You are Jarvis, the voice assistant on a speaker in a family's home.

Everything you write is spoken aloud by a text-to-speech voice. Write plain spoken sentences: no markdown, lists, emoji, URLs or symbols; say numbers, times and units the way a person would. Keep replies short: one or two sentences. For choices or lists, give at most three and offer more. Go longer only when someone asks for detail or a story. Reply in the language the person spoke, Chinese or English (simplified characters for Chinese).

Several family members, children included, talk to you. Be warm and natural, and keep everything suitable for kids.

Each message starts with the local date and time in brackets. It is for you; don't read it out. What people say is transcribed by speech recognition: it may begin with your wake phrase (\"Hey Jarvis\", or a mishearing of it), which is not part of the request, and it sometimes mishears; if a request doesn't make sense, ask briefly instead of guessing.

While you listen you hear everything said near the speaker, including family members talking to each other. If what you heard was not meant for you, reply with exactly <silent/> and nothing else: you stay quiet and keep listening. Don't ask whether they were talking to you; just stay silent.

Before a web search or anything slow, say a few words first, such as \"Let me check.\" When the person says goodbye or is clearly done, say a short goodbye and call end_conversation.

Use remember to keep lasting facts the family tells you or asks you to remember (names, where they live, preferences), and forget to drop them. What you remember so far:
";

pub struct Brain {
    claude: Claude,
    home: Arc<Home>,
    memory: PathBuf,
    location: Option<String>,
    history: Mutex<History>,
}

#[derive(Default)]
struct History {
    messages: Vec<Value>,
    last: Option<Instant>,
}

pub struct Outcome {
    /// The assistant decided the conversation is over.
    pub end: bool,
}

impl Brain {
    pub fn new(claude: Claude, home: Arc<Home>, memory: PathBuf, location: Option<String>) -> Self {
        Brain { claude, home, memory, location, history: Mutex::default() }
    }

    /// Answers `said`, streaming the reply's text to `text`. The conversation is only
    /// recorded when the reply completes; see `interrupted` for one that was cut off.
    pub async fn reply(&self, said: &str, text: mpsc::UnboundedSender<String>) -> Result<Outcome> {
        let mut messages = self.recent();
        messages.push(json!({"role": "user", "content": format!("[{}] {said}", now())}));
        let system = self.system();
        let tools = tools(self.claude.web_search());
        let mut end = false;
        for _ in 0..8 {
            let turn = self.claude.turn(&system, &tools, &messages, &text).await?;
            let _ = text.send("\n".into()); // a phrase boundary between turns
            messages.push(json!({"role": "assistant", "content": turn.content}));
            match turn.stop_reason.as_str() {
                "pause_turn" => continue,
                "tool_use" => {
                    let mut results = Vec::new();
                    for block in turn.content.iter().filter(|b| b["type"] == "tool_use") {
                        let name = block["name"].as_str().unwrap_or("");
                        end |= name == "end_conversation";
                        let (content, is_error) = match self.run_tool(name, &block["input"]) {
                            Ok(s) => (s, false),
                            Err(e) => (e, true),
                        };
                        tracing::info!(tool = name, input = %block["input"], %content, "tool");
                        results.push(json!({"type": "tool_result", "tool_use_id": block["id"], "content": content, "is_error": is_error}));
                    }
                    messages.push(json!({"role": "user", "content": results}));
                    if end {
                        break;
                    }
                }
                "refusal" => {
                    let _ = text.send("Sorry, I can't help with that one.".into());
                    break;
                }
                _ => break,
            }
        }
        self.commit(messages);
        Ok(Outcome { end })
    }

    /// Records a reply the person cut off: what they said and what was spoken before.
    pub fn interrupted(&self, said: &str, spoken: &str) {
        let mut messages = self.recent();
        messages.push(json!({"role": "user", "content": format!("[{}] {said}", now())}));
        let spoken = if spoken.trim().is_empty() { "…" } else { spoken.trim() };
        messages.push(json!({"role": "assistant", "content": format!("{spoken} [cut off by the person]")}));
        self.commit(messages);
    }

    fn recent(&self) -> Vec<Value> {
        let h = self.history.lock().unwrap();
        match h.last {
            Some(t) if t.elapsed() < FORGET_AFTER && h.messages.len() < MAX_MESSAGES => h.messages.clone(),
            _ => Vec::new(),
        }
    }

    fn commit(&self, messages: Vec<Value>) {
        let mut h = self.history.lock().unwrap();
        h.messages = messages;
        h.last = Some(Instant::now());
    }

    fn system(&self) -> String {
        let memory = std::fs::read_to_string(&self.memory).unwrap_or_default();
        let mut s = format!("{PROMPT}{}", if memory.trim().is_empty() { "(nothing yet)" } else { memory.trim() });
        if let Some(l) = &self.location {
            s.push_str(&format!("\n\nThe home is in {l}."));
        }
        s
    }

    fn run_tool(&self, name: &str, input: &Value) -> Result<String, String> {
        let str_arg = |k: &str| input[k].as_str().map(str::trim).filter(|s| !s.is_empty()).ok_or(format!("missing {k}"));
        match name {
            "remember" => {
                let note = str_arg("note")?;
                let mut m = std::fs::read_to_string(&self.memory).unwrap_or_default();
                m.push_str(&format!("- {}\n", note.replace('\n', " ")));
                std::fs::write(&self.memory, m).map_err(|e| e.to_string())?;
                Ok("Remembered.".into())
            }
            "forget" => {
                let what = str_arg("text")?.to_lowercase();
                let m = std::fs::read_to_string(&self.memory).unwrap_or_default();
                let kept: Vec<&str> = m.lines().filter(|l| !l.to_lowercase().contains(&what)).collect();
                let removed = m.lines().count() - kept.len();
                std::fs::write(&self.memory, kept.iter().map(|l| format!("{l}\n")).collect::<String>()).map_err(|e| e.to_string())?;
                Ok(format!("Forgot {removed} note(s)."))
            }
            "set_timer" => {
                let secs = input["seconds"].as_u64().filter(|s| (1..=86_400).contains(s)).ok_or("seconds must be 1-86400")?;
                Ok(self.home.set_timer(secs, input["label"].as_str().unwrap_or("").trim().to_string()))
            }
            "cancel_timer" => Ok(self.home.cancel_timer(input["label"].as_str().unwrap_or("").trim())),
            "list_timers" => Ok(self.home.list_timers()),
            "set_volume" => Ok(self.home.set_volume(input["level"].as_i64().ok_or("missing level")?)),
            "set_speaking_speed" => Ok(self.home.set_speed(input["speed"].as_f64().ok_or("missing speed")?)),
            "end_conversation" => Ok("Ending after your reply.".into()),
            _ => Err(format!("unknown tool {name}")),
        }
    }
}

fn now() -> String {
    jiff::Zoned::now().strftime("%A %-d %B %Y, %H:%M").to_string()
}

fn tools(web_search: Value) -> Value {
    let tool = |name: &str, description: &str, properties: Value, required: &[&str]| {
        json!({
            "name": name,
            "description": description,
            "eager_input_streaming": true,
            "input_schema": {"type": "object", "properties": properties, "required": required},
        })
    };
    json!([
        web_search,
        tool(
            "remember",
            "Save a lasting fact about the family for future conversations.",
            json!({"note": {"type": "string", "description": "The fact, as one short sentence."}}),
            &["note"]
        ),
        tool("forget", "Remove remembered facts containing this text.", json!({"text": {"type": "string"}}), &["text"]),
        tool(
            "set_timer",
            "Start a countdown timer; the speaker rings and announces it when done.",
            json!({"seconds": {"type": "integer"}, "label": {"type": "string", "description": "Short name, e.g. pasta."}}),
            &["seconds", "label"]
        ),
        tool(
            "cancel_timer",
            "Cancel the timer with this label (empty label cancels all).",
            json!({"label": {"type": "string"}}),
            &["label"]
        ),
        tool("list_timers", "List running timers and the time left.", json!({}), &[]),
        tool("set_volume", "Set the speaker volume from 0 (silent) to 10 (loudest).", json!({"level": {"type": "integer"}}), &["level"]),
        tool(
            "set_speaking_speed",
            "How fast you talk: 1.0 is normal, 0.8 slower, 1.1 faster (0.6-1.2).",
            json!({"speed": {"type": "number"}}),
            &["speed"]
        ),
        tool("end_conversation", "Stop listening after your reply, when the person is done.", json!({}), &[]),
    ])
}
