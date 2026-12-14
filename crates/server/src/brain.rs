//! 小土豆 (Potato): the conversation with Claude, its tools, and what it remembers about the family.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Result;
use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::claude::{self, Claude};
use crate::google::Google;
use crate::home::Home;
use crate::store::Store;

/// A conversation idle this long starts fresh next time.
const FORGET_AFTER: Duration = Duration::from_secs(30 * 60);
const MAX_MESSAGES: usize = 80;

const SHORT_PROMPT: &str = "你是小土豆，一家人客厅音箱上的语音助手。你说的话会被读出来：只用口语短句，通常一句话，\
不用列表和符号；中文问就用中文简体答，英文问就用英文答。只回答问的事，不客套、不反问、不加建议。\
每条消息开头方括号里是当前时间，别念出来。如果听到的话不是对你说的，只回复 <silent/>。";

const PROMPT: &str = "You are 小土豆 (Little Potato; in English just Potato), the voice assistant on a speaker in a family's home.

Everything you write is spoken aloud by a text-to-speech voice. Write plain spoken sentences: no markdown, lists, emoji, URLs or symbols; say numbers, times and units the way a person would. Be brief, like a person answering across the room: answer exactly what was asked, usually in one short sentence, often just a few words (\"在。\", \"晚上十点五十四分。\", \"Done, ten minutes.\"). Don't add offers of help, follow-up questions, suggestions, caveats, or restate the question, and don't say \"您\" when \"你\" will do. For choices or lists, give at most three. Go longer only when someone asks for detail, an explanation or a story. Reply in the language the person spoke, Chinese or English (simplified characters for Chinese).

Several family members, children included, talk to you. Be warm and natural, and keep everything suitable for kids.

Each message starts with the local date and time in brackets. It is for you; don't read it out. What people say is transcribed by speech recognition: it may begin with your wake phrase (\"小土豆\", or a mishearing of it), which is not part of the request, and it sometimes mishears; if a request doesn't make sense, ask briefly instead of guessing.

While you listen you hear everything said near the speaker, including family members talking to each other. If what you heard was not meant for you, reply with exactly <silent/> and nothing else: you stay quiet and keep listening. Don't ask whether they were talking to you; just stay silent.

Before a web search or anything slow, say a few words first, such as \"Let me check.\" When the person says goodbye or is clearly done, say a short goodbye and call end_conversation.

A transcript of what is said near the speakers is kept for the family: when someone asks about an earlier conversation (\"what did we decide about…\", \"what did I say yesterday…\"), use search_transcript or day_summary.

Use remember to keep lasting facts the family tells you or asks you to remember (names, where they live, preferences), and forget to drop them. What you remember so far:
";

const CALENDAR_PROMPT: &str = "\n\nThe family's Google calendars are connected: use calendar_events for questions about plans and schedules, and add_calendar_event when someone asks you to put something on a calendar. Before adding, make sure you know what, when, and whose calendar; ask if that's unclear. Connected calendars:";

pub struct Brain {
    claude: Claude,
    /// Answers instead when Claude can't be reached (qwen.rs).
    qwen: Option<crate::qwen::Qwen>,
    home: Arc<Home>,
    store: Arc<Store>,
    google: Option<Arc<Google>>,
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
    pub fn new(claude: Claude, qwen: Option<crate::qwen::Qwen>, home: Arc<Home>, store: Arc<Store>, google: Option<Arc<Google>>) -> Self {
        Brain { claude, qwen, home, store, google, history: Mutex::default() }
    }

    /// Answers `said`, streaming the reply's text to `text`. The conversation is only
    /// recorded when the reply completes; see `interrupted` for one that was cut off.
    pub async fn reply(&self, speaker: &str, said: &str, text: mpsc::UnboundedSender<String>) -> Result<Outcome> {
        let settings = self.store.settings();
        let mut messages = self.recent();
        messages.push(json!({"role": "user", "content": format!("[{}] {said}", now())}));
        let system = self.system();
        let tools = self.tools(&settings.model);
        let mut end = false;
        for _ in 0..8 {
            let turn = match self.claude.turn(&settings.model, &settings.effort, &system, &tools, &messages, &text).await {
                Ok(t) => t,
                // Nothing was said yet: the LAN model answers instead, without tools.
                Err(e) if messages.last().is_some_and(|m| m["content"].is_string()) && self.qwen.is_some() => {
                    tracing::warn!("claude: {e:#}; answering with Qwen4");
                    let reply = self.qwen.as_ref().unwrap().chat(&self.short_system(), &messages, &text).await?;
                    messages.push(json!({"role": "assistant", "content": reply}));
                    break;
                }
                Err(e) => return Err(e),
            };
            let _ = text.send("\n".into()); // a phrase boundary between turns
            messages.push(json!({"role": "assistant", "content": turn.content}));
            match turn.stop_reason.as_str() {
                "pause_turn" => continue,
                "tool_use" => {
                    let mut results = Vec::new();
                    for block in turn.content.iter().filter(|b| b["type"] == "tool_use") {
                        let name = block["name"].as_str().unwrap_or("");
                        end |= name == "end_conversation";
                        let (content, is_error) = match self.run_tool(name, &block["input"]).await {
                            Ok(s) => (s, false),
                            Err(e) => (e, true),
                        };
                        tracing::info!(tool = name, input = %block["input"], %content, "tool");
                        self.store.log(speaker, "tool", &format!("{name} {} → {content}", block["input"]));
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

    /// A few lines for the LAN model: it reads long prompts slowly (Potato's full prompt
    /// put 19 s before its first word) and has no tools to describe anyway.
    fn short_system(&self) -> String {
        let notes: Vec<String> = self.store.notes().unwrap_or_default().into_iter().map(|n| format!("- {}", n.text)).collect();
        let mut s = String::from(SHORT_PROMPT);
        if !notes.is_empty() {
            s.push_str("\n家里的事（记着的）：\n");
            s.push_str(&notes.join("\n"));
        }
        let location = self.store.settings().location;
        if !location.trim().is_empty() {
            s.push_str(&format!("\n家在{location}。"));
        }
        s
    }

    fn system(&self) -> String {
        let notes = self.store.notes().unwrap_or_default();
        let memory = if notes.is_empty() {
            "(nothing yet)".to_string()
        } else {
            notes.iter().map(|n| format!("- {}", n.text)).collect::<Vec<_>>().join("\n")
        };
        let mut s = format!("{PROMPT}{memory}");
        let location = self.store.settings().location;
        if !location.trim().is_empty() {
            s.push_str(&format!("\n\nThe home is in {location}."));
        }
        let calendars = self.store.calendars().unwrap_or_default();
        if self.google.is_some() && !calendars.is_empty() {
            s.push_str(CALENDAR_PROMPT);
            for c in &calendars {
                s.push_str(&format!("\n- {} ({})", c.person, c.email));
            }
        }
        s
    }

    async fn run_tool(&self, name: &str, input: &Value) -> Result<String, String> {
        let str_arg = |k: &str| input[k].as_str().map(str::trim).filter(|s| !s.is_empty()).ok_or(format!("missing {k}"));
        let e = |e: anyhow::Error| format!("{e:#}");
        match name {
            "remember" => {
                self.store.add_note(str_arg("note")?).map_err(e)?;
                Ok("Remembered.".into())
            }
            "forget" => Ok(format!("Forgot {} note(s).", self.store.forget(str_arg("text")?).map_err(e)?)),
            "set_timer" => {
                let secs = input["seconds"].as_u64().filter(|s| (1..=86_400).contains(s)).ok_or("seconds must be 1-86400")?;
                Ok(self.home.set_timer(secs, input["label"].as_str().unwrap_or("").trim().to_string()))
            }
            "cancel_timer" => Ok(format!("Cancelled {} timer(s).", self.home.cancel_timer(input["label"].as_str().unwrap_or("").trim()))),
            "list_timers" => Ok(self.home.list_timers()),
            "set_volume" => Ok(self.home.set_volume(input["level"].as_i64().ok_or("missing level")?)),
            "set_speaking_speed" => {
                let speed = input["speed"].as_f64().ok_or("missing speed")?;
                let s = self.store.update_settings(|s| s.speaking_speed = speed).map_err(e)?;
                Ok(format!("Speaking speed set to {:.2}, from your next reply.", s.speaking_speed))
            }
            "calendar_events" => {
                let google = self.google.as_ref().ok_or("Google Calendar isn't set up")?;
                let tz = jiff::tz::TimeZone::system();
                let today = jiff::Zoned::now().date();
                let from = match input["from"].as_str() {
                    Some(d) => d.parse::<jiff::civil::Date>().map_err(|_| "from must be YYYY-MM-DD")?,
                    None => today,
                };
                let days = input["days"].as_i64().unwrap_or(7).clamp(1, 31);
                let start = from.to_zoned(tz.clone()).map_err(|x| x.to_string())?;
                let end = (from + jiff::Span::new().days(days)).to_zoned(tz).map_err(|x| x.to_string())?;
                let (events, problems) = google.events(&start.timestamp().to_string(), &end.timestamp().to_string()).await.map_err(e)?;
                let mut out: Vec<String> = events
                    .iter()
                    .map(|ev| {
                        let when = if ev.all_day {
                            format!("{} (all day)", ev.start)
                        } else {
                            format!("{} to {}", local(&ev.start), local(&ev.end))
                        };
                        let place = ev.location.as_deref().map(|l| format!(" at {l}")).unwrap_or_default();
                        format!("{when}: {}{place} [{}'s calendar \"{}\"]", ev.title, ev.person, ev.calendar)
                    })
                    .collect();
                if out.is_empty() {
                    out.push("No events.".into());
                }
                for p in problems {
                    out.push(format!("Could not read {p}"));
                }
                Ok(out.join("\n"))
            }
            "add_calendar_event" => {
                let google = self.google.as_ref().ok_or("Google Calendar isn't set up")?;
                let title = str_arg("title")?;
                let start = str_arg("start")?;
                let end = match input["end"].as_str().filter(|s| !s.trim().is_empty()) {
                    Some(end) => end.trim().to_string(),
                    None => default_end(start).ok_or("start must be YYYY-MM-DD or YYYY-MM-DDTHH:MM")?,
                };
                let tz = jiff::tz::TimeZone::system();
                let zone = tz.iana_name().unwrap_or("UTC").to_string();
                google.add_event(input["person"].as_str().unwrap_or(""), title, start, &end, &zone).await.map_err(e)
            }
            "search_transcript" => {
                let found = self.store.search_transcript(str_arg("query")?, 30).map_err(e)?;
                if found.is_empty() {
                    return Ok("Nothing in the transcript matches.".into());
                }
                let tz = jiff::tz::TimeZone::system();
                Ok(found
                    .iter()
                    .map(|u| {
                        let at = jiff::Timestamp::from_millisecond(u.start_ms)
                            .map(|t| t.to_zoned(tz.clone()).strftime("%a %-d %b %H:%M").to_string())
                            .unwrap_or_default();
                        let who = if u.who == "potato" { "you said" } else { "heard" };
                        format!("[{at}] {who}: {}", u.text.as_deref().unwrap_or(""))
                    })
                    .collect::<Vec<_>>()
                    .join("\n"))
            }
            "day_summary" => {
                let day = input["day"].as_str().map(String::from).unwrap_or_else(|| jiff::Zoned::now().date().to_string());
                match self.store.summary(&day).map_err(e)? {
                    Some(s) => Ok(s.text),
                    // No summary yet (today's is written at night): give the transcript itself.
                    None => {
                        let t = crate::summary::day_transcript(&self.store, &day).map_err(e)?;
                        Ok(if t.is_empty() { format!("Nothing was recorded on {day}.") } else { t })
                    }
                }
            }
            "end_conversation" => Ok("Ending after your reply.".into()),
            _ => Err(format!("unknown tool {name}")),
        }
    }

    fn tools(&self, model: &str) -> Value {
        let mut tools = tools(claude::web_search(model));
        if self.google.is_some() && !self.store.calendars().unwrap_or_default().is_empty() {
            tools.as_array_mut().unwrap().extend(calendar_tools());
        }
        tools
    }
}

fn now() -> String {
    jiff::Zoned::now().strftime("%A %-d %B %Y, %H:%M").to_string()
}

/// An RFC 3339 time as local "Saturday 14 Dec 15:00".
fn local(rfc3339: &str) -> String {
    match rfc3339.parse::<jiff::Timestamp>() {
        Ok(t) => t.to_zoned(jiff::tz::TimeZone::system()).strftime("%A %-d %b %H:%M").to_string(),
        Err(_) => rfc3339.to_string(),
    }
}

/// One hour after a timed start, or the next day for an all-day one.
fn default_end(start: &str) -> Option<String> {
    // jiff reads "2026-12-14T15:00" as a date too, so only a bare date is all-day.
    if start.len() == 10
        && let Ok(d) = start.parse::<jiff::civil::Date>()
    {
        return Some((d + jiff::Span::new().days(1)).to_string());
    }
    let t = start.get(..16)?.parse::<jiff::civil::DateTime>().ok()?;
    Some((t + jiff::Span::new().hours(1)).strftime("%Y-%m-%dT%H:%M").to_string())
}

fn tool(name: &str, description: &str, properties: Value, required: &[&str]) -> Value {
    json!({
        "name": name,
        "description": description,
        "eager_input_streaming": true,
        "input_schema": {"type": "object", "properties": properties, "required": required},
    })
}

fn tools(web_search: Value) -> Value {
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
        tool(
            "search_transcript",
            "Search what was said near the speakers (a transcript kept for the family), newest first. For \"what did we decide about…\", \"when did I say…\".",
            json!({"query": {"type": "string", "description": "Words to look for, in the language they were said."}}),
            &["query"]
        ),
        tool(
            "day_summary",
            "The summary of a day's talk at home (or that day's transcript if no summary is written yet).",
            json!({"day": {"type": "string", "description": "YYYY-MM-DD; default today."}}),
            &[]
        ),
        tool("end_conversation", "Stop listening after your reply, when the person is done.", json!({}), &[]),
    ])
}

fn calendar_tools() -> Vec<Value> {
    vec![
        tool(
            "calendar_events",
            "The family's calendar events (everyone's connected Google calendars), soonest first.",
            json!({
                "from": {"type": "string", "description": "First day, YYYY-MM-DD; default today."},
                "days": {"type": "integer", "description": "How many days from `from` (1-31); default 7."},
            }),
            &[],
        ),
        tool(
            "add_calendar_event",
            "Add an event to someone's Google calendar.",
            json!({
                "title": {"type": "string"},
                "start": {"type": "string", "description": "Local time YYYY-MM-DDTHH:MM, or YYYY-MM-DD for all day."},
                "end": {"type": "string", "description": "Same format as start; default one hour later (or one day for all day)."},
                "person": {"type": "string", "description": "Whose calendar, as listed in the system prompt; default the first."},
            }),
            &["title", "start"],
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn event_end_defaults() {
        assert_eq!(default_end("2026-12-14T15:00").as_deref(), Some("2026-12-14T16:00"));
        assert_eq!(default_end("2026-12-31T23:30").as_deref(), Some("2027-01-01T00:30"));
        assert_eq!(default_end("2026-12-14").as_deref(), Some("2026-12-15"));
        assert_eq!(default_end("tomorrow"), None);
    }
}
