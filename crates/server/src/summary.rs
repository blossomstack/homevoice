//! A day's summary of the transcript, written by the LAN Qwen4 model when it is
//! configured (household talk then never leaves the house), else by Claude.
//! Made every night at 23:50 and whenever the app asks.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Result, anyhow, bail};
use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::claude::Claude;
use crate::store::Store;

/// The instructions, in the day's language: Qwen and Claude both follow a Chinese prompt
/// better for a Chinese day. Tested 2026-12-13 (docs/listening.md).
const PROMPT_ZH: &str = "你在为一个家庭整理一天的家中谈话记录。记录来自客厅音箱的语音识别，标注“Potato:”的是家里的语音助手。\
语音识别常有同音错字（例如“定位”其实是“订位”，“列志文”是“列治文”，人名拼写可能不对），请按最可能的意思理解，不要说记录混乱。\n\
只用中文写，只输出纯文本：不要标题、不要加粗、不要 markdown。写 3 到 8 行，每行以“• ”开头。\n\
一定要写进去：所有安排和决定，比如去哪里吃饭、出门、买东西、上课、约人，带上地点、日期和时间；要做的事（谁要做什么）；家人请语音助手做的事。\
然后用一两行概括聊了什么。只有寒暄和完全听不懂的片段才可以略过。不要猜测人物的性格或关系。";

const PROMPT_EN: &str = "You summarize a day of talk at a family's home, transcribed by the living-room speaker. Lines marked \"Potato:\" are the family's voice assistant. \
Speech recognition makes sound-alike mistakes and misspells names: read them as what was most likely meant, and don't call the talk garbled.\n\
Write in English, plain text only (no headings, bold or markdown), 3 to 8 short lines each starting with \"• \".\n\
Always include every plan and decision (where to eat, outings, shopping, lessons, meeting people) with place, day and time; things to do and who does them; what the family asked the assistant to do. \
Then one or two lines on what was talked about. Only skip greetings and fragments that make no sense. Don't speculate about people.";

/// Characters of transcript sent at most (the end of the day is kept if it's longer).
const MAX_CHARS: usize = 60_000;

pub struct Summarizer {
    store: Arc<Store>,
    claude: Claude,
    qwen: Option<(String, String)>,
    http: reqwest::Client,
    busy: Mutex<std::collections::HashSet<String>>,
}

impl Summarizer {
    pub fn start(store: Arc<Store>, claude: Claude) -> Arc<Self> {
        let qwen = match (std::env::var("QWEN4_BASE_URL"), std::env::var("QWEN4_API_KEY")) {
            (Ok(u), Ok(k)) if !u.is_empty() && !k.is_empty() => Some((u, k)),
            _ => None,
        };
        tracing::info!(qwen4 = qwen.is_some(), "summaries");
        let s = Arc::new(Summarizer {
            store,
            claude,
            qwen,
            http: reqwest::Client::builder().timeout(Duration::from_secs(600)).build().expect("http client"),
            busy: Mutex::default(),
        });
        let nightly = s.clone();
        tokio::spawn(async move { nightly.nightly().await });
        s
    }

    /// Summarizes `day` (YYYY-MM-DD) in the background; false if one is already running.
    pub fn request(self: &Arc<Self>, day: String) -> bool {
        if !self.busy.lock().unwrap().insert(day.clone()) {
            return false;
        }
        let s = self.clone();
        tokio::spawn(async move {
            match s.summarize(&day).await {
                Ok(true) => tracing::info!(%day, "summary written"),
                Ok(false) => {}
                Err(e) => tracing::warn!(%day, "summary: {e:#}"),
            }
            s.busy.lock().unwrap().remove(&day);
        });
        true
    }

    pub fn running(&self, day: &str) -> bool {
        self.busy.lock().unwrap().contains(day)
    }

    async fn nightly(self: Arc<Self>) {
        loop {
            let now = jiff::Zoned::now();
            let mut at = now.date().at(23, 50, 0, 0).to_zoned(now.time_zone().clone()).unwrap_or(now.clone());
            if at <= now {
                at = at.tomorrow().unwrap_or(at);
            }
            let wait = (at.timestamp() - now.timestamp()).get_seconds().max(1) as u64;
            tokio::time::sleep(Duration::from_secs(wait)).await;
            self.request(jiff::Zoned::now().date().to_string());
        }
    }

    /// Writes the summary; false when the day has nothing to summarize.
    async fn summarize(&self, day: &str) -> Result<bool> {
        let transcript = day_transcript(&self.store, day)?;
        if transcript.trim().is_empty() {
            return Ok(false);
        }
        let cjk = transcript.chars().filter(|c| ('\u{3400}'..='\u{9fff}').contains(c)).count();
        let latin = transcript.chars().filter(|c| c.is_ascii_alphabetic()).count();
        let system = if cjk * 3 >= latin { PROMPT_ZH } else { PROMPT_EN };
        let text = format!("{day}\n{transcript}");
        // Claude is the default: on the same transcript it kept every plan where Qwen4
        // dropped the main one and ignored the format. Qwen4 keeps everything at home.
        let (summary, model) = match (&self.qwen, self.store.settings().summaries_at_home) {
            (Some((base, key)), true) => (self.qwen(base, key, system, &text).await?, "qwen4-35b-a3b".to_string()),
            _ => (self.claude(system, &text).await?, "claude-haiku-5-5".to_string()),
        };
        self.store.set_summary(day, &plain(&summary), &model)?;
        Ok(true)
    }

    async fn qwen(&self, base: &str, key: &str, system: &str, text: &str) -> Result<String> {
        let messages = [json!({"role": "system", "content": system}), json!({"role": "user", "content": text})];
        // Reasoning counts against max_tokens: too small a budget leaves the answer empty.
        let body = json!({"model": "qwen4-35b-a3b", "messages": messages, "max_tokens": 6000});
        let resp =
            self.http.post(format!("{}/v1/chat/completions", base.trim_end_matches('/'))).bearer_auth(key).json(&body).send().await?;
        if !resp.status().is_success() {
            bail!("Qwen4 {}: {}", resp.status(), resp.text().await.unwrap_or_default());
        }
        let v: Value = resp.json().await?;
        v["choices"][0]["message"]["content"].as_str().map(String::from).ok_or_else(|| anyhow!("Qwen4 sent no text"))
    }

    async fn claude(&self, system: &str, text: &str) -> Result<String> {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let messages = [json!({"role": "user", "content": text})];
        let turn = self.claude.turn("claude-haiku-5-5", "low", system, &json!([]), &messages, &tx).await?;
        drop(tx);
        while rx.recv().await.is_some() {}
        Ok(turn.content.iter().filter_map(|b| b["text"].as_str()).collect::<Vec<_>>().join(""))
    }
}

/// Models add markdown even when asked not to; the app shows plain text.
fn plain(text: &str) -> String {
    text.lines()
        .map(|l| l.replace("**", "").replace("__", ""))
        .map(|l| l.trim_start_matches('#').trim().to_string())
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

/// The day's transcript as "[HH:MM] text" lines, local time.
pub fn day_transcript(store: &Store, day: &str) -> Result<String> {
    let (from, to) = day_bounds(day)?;
    let tz = jiff::tz::TimeZone::system();
    let mut lines: Vec<String> = store
        .transcript(from, to)?
        .into_iter()
        .map(|u| {
            let t = jiff::Timestamp::from_millisecond(u.start_ms)
                .map(|t| t.to_zoned(tz.clone()).strftime("%H:%M").to_string())
                .unwrap_or_default();
            let who = if u.who == "potato" { "Potato: " } else { "" };
            format!("[{t}] {who}{}", u.text.unwrap_or_default())
        })
        .collect();
    let mut total: usize = lines.iter().map(|l| l.len() + 1).sum();
    while total > MAX_CHARS && !lines.is_empty() {
        total -= lines.remove(0).len() + 1;
    }
    Ok(lines.join("\n"))
}

/// A local day as Unix milliseconds [start, end).
pub fn day_bounds(day: &str) -> Result<(i64, i64)> {
    let date: jiff::civil::Date = day.parse().map_err(|_| anyhow!("day must be YYYY-MM-DD"))?;
    let tz = jiff::tz::TimeZone::system();
    let start = date.to_zoned(tz.clone())?.timestamp().as_millisecond();
    let end = date.tomorrow()?.to_zoned(tz)?.timestamp().as_millisecond();
    Ok((start, end))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markdown_is_stripped() {
        assert_eq!(plain("**当日摘要**\n\n## 待办\n- 明天**订位**"), "当日摘要\n待办\n- 明天订位");
    }
}
