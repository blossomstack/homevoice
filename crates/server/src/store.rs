//! What the server keeps between restarts, in one SQLite file on the data volume:
//! settings, what Potato remembers, the conversation log, paired phones and the
//! family's Google Calendar accounts.

use std::path::Path;
use std::sync::{Mutex, RwLock};

use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

/// Everything the app can change. Missing fields (an older saved copy) take defaults.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Settings {
    /// 0.6-1.2, 1.0 = the voice's own pace.
    pub speaking_speed: f64,
    /// The keyword spotter's trigger threshold (0-1): lower wakes more easily, and falsely more often.
    pub wake_threshold: f64,
    pub model: String,
    pub effort: String,
    /// Where the home is, for weather and "near me".
    pub location: String,
    /// Line-out volume (0-31) a speaker gets when it connects.
    pub default_volume: i32,
    /// Keep a transcript of everything said near the speakers.
    pub archive: bool,
    /// Days to keep the recorded audio; transcripts are kept until deleted.
    pub audio_retention_days: u32,
    /// Write the daily summary with the LAN Qwen4 model instead of Claude: the transcript
    /// never leaves the house, but the summaries are worse (docs/listening.md).
    pub summaries_at_home: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            speaking_speed: 0.9,
            wake_threshold: 0.25,
            model: "claude-opus-5-5".into(),
            effort: "low".into(),
            location: String::new(),
            default_volume: 20,
            archive: true,
            audio_retention_days: 90,
            summaries_at_home: false,
        }
    }
}

impl Settings {
    /// Clamps everything into range, so a bad value from the app can't break a reply.
    pub fn sane(mut self) -> Self {
        self.speaking_speed = self.speaking_speed.clamp(0.6, 1.2);
        self.wake_threshold = self.wake_threshold.clamp(0.05, 0.6);
        self.default_volume = self.default_volume.clamp(0, 31);
        self.audio_retention_days = self.audio_retention_days.clamp(1, 3650);
        if !["low", "medium", "high"].contains(&self.effort.as_str()) {
            self.effort = "low".into();
        }
        if self.model.trim().is_empty() {
            self.model = Settings::default().model;
        }
        self
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct Note {
    pub id: i64,
    pub text: String,
    pub created_at: i64,
}

#[derive(Clone, Debug, Serialize)]
pub struct LogEntry {
    pub id: i64,
    pub at: i64,
    pub speaker: String,
    /// heard | said | quiet | tool
    pub kind: String,
    pub text: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct Utterance {
    pub id: i64,
    pub speaker: String,
    /// "room" (someone near the speaker) or "potato" (what Potato said).
    pub who: String,
    pub start_ms: i64,
    pub end_ms: i64,
    pub text: Option<String>,
    /// Path under the data dir; None once expired (or for Potato's own lines).
    #[serde(skip)]
    pub audio: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Summary {
    pub day: String,
    pub text: String,
    pub model: String,
    pub created_at: i64,
}

#[derive(Clone, Debug, Serialize)]
pub struct Device {
    pub id: i64,
    pub name: String,
    pub created_at: i64,
    pub last_seen: i64,
}

#[derive(Clone, Debug, Serialize)]
pub struct CalendarAccount {
    pub id: i64,
    /// Who it belongs to, as the family calls them ("Mom", "Shawn").
    pub person: String,
    pub email: String,
    pub created_at: i64,
    #[serde(skip)]
    pub refresh_token: String,
}

/// Conversation log entries older than this are dropped.
const LOG_KEEP_SECS: i64 = 30 * 24 * 3600;

pub struct Store {
    db: Mutex<Connection>,
    settings: RwLock<Settings>,
}

fn now() -> i64 {
    jiff::Timestamp::now().as_second()
}

impl Store {
    /// Opens (or creates) the store. `defaults` seeds the settings the first time, and
    /// `legacy_memory` (the old memory.md) is imported once.
    pub fn open(path: &Path, defaults: Settings, legacy_memory: &Path) -> Result<Self> {
        let db = Connection::open(path).with_context(|| format!("opening {}", path.display()))?;
        db.execute_batch(
            "PRAGMA journal_mode = WAL;
             CREATE TABLE IF NOT EXISTS kv (key TEXT PRIMARY KEY, value TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS notes (id INTEGER PRIMARY KEY, text TEXT NOT NULL, created_at INTEGER NOT NULL);
             CREATE TABLE IF NOT EXISTS log (id INTEGER PRIMARY KEY, at INTEGER NOT NULL, speaker TEXT NOT NULL, kind TEXT NOT NULL, text TEXT NOT NULL);
             CREATE INDEX IF NOT EXISTS log_at ON log (at);
             CREATE TABLE IF NOT EXISTS devices (id INTEGER PRIMARY KEY, name TEXT NOT NULL, token_hash TEXT NOT NULL UNIQUE,
                 created_at INTEGER NOT NULL, last_seen INTEGER NOT NULL);
             CREATE TABLE IF NOT EXISTS calendar_accounts (id INTEGER PRIMARY KEY, person TEXT NOT NULL, email TEXT NOT NULL UNIQUE,
                 refresh_token TEXT NOT NULL, created_at INTEGER NOT NULL);
             CREATE TABLE IF NOT EXISTS utterances (id INTEGER PRIMARY KEY, speaker TEXT NOT NULL, start_ms INTEGER NOT NULL,
                 end_ms INTEGER NOT NULL, text TEXT, audio TEXT, who TEXT NOT NULL DEFAULT 'room');
             CREATE INDEX IF NOT EXISTS utterances_start ON utterances (start_ms);
             CREATE TABLE IF NOT EXISTS summaries (day TEXT PRIMARY KEY, text TEXT NOT NULL, model TEXT NOT NULL, created_at INTEGER NOT NULL);",
        )?;
        let saved: Option<String> = db.query_row("SELECT value FROM kv WHERE key = 'settings'", [], |r| r.get(0)).optional()?;
        let settings = match saved {
            Some(json) => serde_json::from_str::<Settings>(&json).unwrap_or(defaults).sane(),
            None => {
                let s = defaults.sane();
                db.execute("INSERT INTO kv (key, value) VALUES ('settings', ?1)", [serde_json::to_string(&s)?])?;
                s
            }
        };
        let imported: Option<String> = db.query_row("SELECT value FROM kv WHERE key = 'memory_imported'", [], |r| r.get(0)).optional()?;
        if imported.is_none() {
            for line in std::fs::read_to_string(legacy_memory).unwrap_or_default().lines() {
                let text = line.trim().trim_start_matches("- ").trim();
                if !text.is_empty() {
                    db.execute("INSERT INTO notes (text, created_at) VALUES (?1, ?2)", params![text, now()])?;
                }
            }
            db.execute("INSERT INTO kv (key, value) VALUES ('memory_imported', '1')", [])?;
        }
        Ok(Store { db: Mutex::new(db), settings: RwLock::new(settings) })
    }

    pub fn settings(&self) -> Settings {
        self.settings.read().unwrap().clone()
    }

    pub fn wake_threshold(&self) -> f32 {
        self.settings.read().unwrap().wake_threshold as f32
    }

    pub fn update_settings(&self, f: impl FnOnce(&mut Settings)) -> Result<Settings> {
        let mut s = self.settings.write().unwrap();
        let mut next = s.clone();
        f(&mut next);
        let next = next.sane();
        self.db.lock().unwrap().execute("UPDATE kv SET value = ?1 WHERE key = 'settings'", [serde_json::to_string(&next)?])?;
        *s = next.clone();
        Ok(next)
    }

    // What Potato remembers.

    pub fn notes(&self) -> Result<Vec<Note>> {
        let db = self.db.lock().unwrap();
        let mut q = db.prepare("SELECT id, text, created_at FROM notes ORDER BY id")?;
        let rows = q.query_map([], |r| Ok(Note { id: r.get(0)?, text: r.get(1)?, created_at: r.get(2)? }))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn add_note(&self, text: &str) -> Result<Note> {
        let text = text.trim().replace('\n', " ");
        let db = self.db.lock().unwrap();
        let at = now();
        db.execute("INSERT INTO notes (text, created_at) VALUES (?1, ?2)", params![text, at])?;
        Ok(Note { id: db.last_insert_rowid(), text, created_at: at })
    }

    pub fn edit_note(&self, id: i64, text: &str) -> Result<bool> {
        let n = self.db.lock().unwrap().execute("UPDATE notes SET text = ?1 WHERE id = ?2", params![text.trim().replace('\n', " "), id])?;
        Ok(n > 0)
    }

    pub fn delete_note(&self, id: i64) -> Result<bool> {
        Ok(self.db.lock().unwrap().execute("DELETE FROM notes WHERE id = ?1", [id])? > 0)
    }

    /// Deletes notes containing `text` (case-insensitive); how many went.
    pub fn forget(&self, text: &str) -> Result<usize> {
        let pattern = format!("%{}%", text.trim().to_lowercase());
        Ok(self.db.lock().unwrap().execute("DELETE FROM notes WHERE lower(text) LIKE ?1", [pattern])?)
    }

    // The conversation log.

    pub fn log(&self, speaker: &str, kind: &str, text: &str) {
        let db = self.db.lock().unwrap();
        let at = now();
        if let Err(e) = db
            .execute("INSERT INTO log (at, speaker, kind, text) VALUES (?1, ?2, ?3, ?4)", params![at, speaker, kind, text])
            .and_then(|_| db.execute("DELETE FROM log WHERE at < ?1", [at - LOG_KEEP_SECS]))
        {
            tracing::warn!("conversation log: {e}");
        }
    }

    /// Newest first, `limit` entries older than `before` (an entry id).
    pub fn log_page(&self, before: Option<i64>, limit: i64) -> Result<Vec<LogEntry>> {
        let db = self.db.lock().unwrap();
        let mut q = db.prepare("SELECT id, at, speaker, kind, text FROM log WHERE id < ?1 ORDER BY id DESC LIMIT ?2")?;
        let rows = q.query_map(params![before.unwrap_or(i64::MAX), limit.clamp(1, 500)], |r| {
            Ok(LogEntry { id: r.get(0)?, at: r.get(1)?, speaker: r.get(2)?, kind: r.get(3)?, text: r.get(4)? })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn clear_log(&self) -> Result<usize> {
        Ok(self.db.lock().unwrap().execute("DELETE FROM log", [])?)
    }

    // Paired phones. Only a hash of each token is kept.

    pub fn add_device(&self, name: &str, token_hash: &str) -> Result<Device> {
        let db = self.db.lock().unwrap();
        let at = now();
        db.execute("INSERT INTO devices (name, token_hash, created_at, last_seen) VALUES (?1, ?2, ?3, ?3)", params![name, token_hash, at])?;
        Ok(Device { id: db.last_insert_rowid(), name: name.into(), created_at: at, last_seen: at })
    }

    /// The device holding this token, marked as seen now.
    pub fn device_by_token(&self, token_hash: &str) -> Result<Option<Device>> {
        let db = self.db.lock().unwrap();
        db.execute("UPDATE devices SET last_seen = ?1 WHERE token_hash = ?2", params![now(), token_hash])?;
        Ok(db
            .query_row("SELECT id, name, created_at, last_seen FROM devices WHERE token_hash = ?1", [token_hash], |r| {
                Ok(Device { id: r.get(0)?, name: r.get(1)?, created_at: r.get(2)?, last_seen: r.get(3)? })
            })
            .optional()?)
    }

    pub fn devices(&self) -> Result<Vec<Device>> {
        let db = self.db.lock().unwrap();
        let mut q = db.prepare("SELECT id, name, created_at, last_seen FROM devices ORDER BY id")?;
        let rows = q.query_map([], |r| Ok(Device { id: r.get(0)?, name: r.get(1)?, created_at: r.get(2)?, last_seen: r.get(3)? }))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn delete_device(&self, id: i64) -> Result<bool> {
        Ok(self.db.lock().unwrap().execute("DELETE FROM devices WHERE id = ?1", [id])? > 0)
    }

    // The transcript: everything said near the speakers ("room") and what Potato said ("potato").

    pub fn add_utterance(
        &self,
        speaker: &str,
        who: &str,
        start_ms: i64,
        end_ms: i64,
        text: Option<&str>,
        audio: Option<&str>,
    ) -> Result<i64> {
        let db = self.db.lock().unwrap();
        db.execute(
            "INSERT INTO utterances (speaker, who, start_ms, end_ms, text, audio) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![speaker, who, start_ms, end_ms, text, audio],
        )?;
        Ok(db.last_insert_rowid())
    }

    pub fn set_utterance_text(&self, id: i64, text: &str) -> Result<()> {
        self.db.lock().unwrap().execute("UPDATE utterances SET text = ?1 WHERE id = ?2", params![text, id])?;
        Ok(())
    }

    /// Utterances whose audio was kept but not transcribed yet (the recognizer was down).
    pub fn untranscribed(&self, limit: i64) -> Result<Vec<Utterance>> {
        self.utterances_where("text IS NULL AND audio IS NOT NULL ORDER BY id LIMIT ?1", params![limit])
    }

    /// Between two times (Unix ms), oldest first.
    pub fn transcript(&self, from_ms: i64, to_ms: i64) -> Result<Vec<Utterance>> {
        self.utterances_where(
            "start_ms >= ?1 AND start_ms < ?2 AND text IS NOT NULL AND text != '' ORDER BY start_ms",
            params![from_ms, to_ms],
        )
    }

    /// Newest first, utterances whose text contains `q` (case-insensitive).
    pub fn search_transcript(&self, q: &str, limit: i64) -> Result<Vec<Utterance>> {
        let pattern = format!("%{}%", q.trim().to_lowercase());
        self.utterances_where("lower(text) LIKE ?1 ORDER BY start_ms DESC LIMIT ?2", params![pattern, limit])
    }

    pub fn utterance(&self, id: i64) -> Result<Option<Utterance>> {
        Ok(self.utterances_where("id = ?1", params![id])?.pop())
    }

    fn utterances_where(&self, clause: &str, args: impl rusqlite::Params) -> Result<Vec<Utterance>> {
        let db = self.db.lock().unwrap();
        let mut q = db.prepare(&format!("SELECT id, speaker, who, start_ms, end_ms, text, audio FROM utterances WHERE {clause}"))?;
        let rows = q.query_map(args, |r| {
            Ok(Utterance {
                id: r.get(0)?,
                speaker: r.get(1)?,
                who: r.get(2)?,
                start_ms: r.get(3)?,
                end_ms: r.get(4)?,
                text: r.get(5)?,
                audio: r.get(6)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Deletes a time range's utterances; returns their audio files for the caller to remove.
    pub fn delete_transcript(&self, from_ms: i64, to_ms: i64) -> Result<Vec<String>> {
        let db = self.db.lock().unwrap();
        let mut q = db.prepare("SELECT audio FROM utterances WHERE start_ms >= ?1 AND start_ms < ?2 AND audio IS NOT NULL")?;
        let files = q.query_map(params![from_ms, to_ms], |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
        db.execute("DELETE FROM utterances WHERE start_ms >= ?1 AND start_ms < ?2", params![from_ms, to_ms])?;
        Ok(files)
    }

    /// Forgets audio older than `before_ms` (the transcript stays); returns the files to remove.
    pub fn expire_audio(&self, before_ms: i64) -> Result<Vec<String>> {
        let db = self.db.lock().unwrap();
        let mut q = db.prepare("SELECT audio FROM utterances WHERE start_ms < ?1 AND audio IS NOT NULL AND text IS NOT NULL")?;
        let files = q.query_map([before_ms], |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
        db.execute("UPDATE utterances SET audio = NULL WHERE start_ms < ?1 AND text IS NOT NULL", [before_ms])?;
        Ok(files)
    }

    pub fn summary(&self, day: &str) -> Result<Option<Summary>> {
        Ok(self
            .db
            .lock()
            .unwrap()
            .query_row("SELECT day, text, model, created_at FROM summaries WHERE day = ?1", [day], |r| {
                Ok(Summary { day: r.get(0)?, text: r.get(1)?, model: r.get(2)?, created_at: r.get(3)? })
            })
            .optional()?)
    }

    pub fn set_summary(&self, day: &str, text: &str, model: &str) -> Result<()> {
        self.db.lock().unwrap().execute(
            "INSERT INTO summaries (day, text, model, created_at) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (day) DO UPDATE SET text = excluded.text, model = excluded.model, created_at = excluded.created_at",
            params![day, text, model, now()],
        )?;
        Ok(())
    }

    // Google Calendar accounts.

    /// Adds the account, or replaces the token and owner of one already connected.
    pub fn upsert_calendar(&self, person: &str, email: &str, refresh_token: &str) -> Result<()> {
        self.db.lock().unwrap().execute(
            "INSERT INTO calendar_accounts (person, email, refresh_token, created_at) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (email) DO UPDATE SET person = excluded.person, refresh_token = excluded.refresh_token",
            params![person, email, refresh_token, now()],
        )?;
        Ok(())
    }

    pub fn calendars(&self) -> Result<Vec<CalendarAccount>> {
        let db = self.db.lock().unwrap();
        let mut q = db.prepare("SELECT id, person, email, created_at, refresh_token FROM calendar_accounts ORDER BY id")?;
        let rows = q.query_map([], |r| {
            Ok(CalendarAccount { id: r.get(0)?, person: r.get(1)?, email: r.get(2)?, created_at: r.get(3)?, refresh_token: r.get(4)? })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn delete_calendar(&self, id: i64) -> Result<bool> {
        Ok(self.db.lock().unwrap().execute("DELETE FROM calendar_accounts WHERE id = ?1", [id])? > 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> (Store, tempdir::Dir) {
        let dir = tempdir::Dir::new();
        std::fs::write(dir.0.join("memory.md"), "- Mia is allergic to peanuts\n\n- We live in Richmond\n").unwrap();
        let s = Store::open(&dir.0.join("h.db"), Settings::default(), &dir.0.join("memory.md")).unwrap();
        (s, dir)
    }

    mod tempdir {
        pub struct Dir(pub std::path::PathBuf);
        impl Dir {
            pub fn new() -> Self {
                let p = std::env::temp_dir().join(format!("homevoice-test-{}", rand::random::<u64>()));
                std::fs::create_dir_all(&p).unwrap();
                Dir(p)
            }
        }
        impl Drop for Dir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
    }

    #[test]
    fn imports_memory_once_and_keeps_settings() {
        let (s, dir) = store();
        assert_eq!(
            s.notes().unwrap().iter().map(|n| n.text.as_str()).collect::<Vec<_>>(),
            ["Mia is allergic to peanuts", "We live in Richmond"]
        );
        s.update_settings(|x| {
            x.speaking_speed = 5.0;
            x.location = "Richmond, BC".into();
        })
        .unwrap();
        drop(s);
        let again = Store::open(&dir.0.join("h.db"), Settings::default(), &dir.0.join("memory.md")).unwrap();
        assert_eq!(again.notes().unwrap().len(), 2, "imported once, not twice");
        assert_eq!(again.settings().speaking_speed, 1.2, "clamped and kept");
        assert_eq!(again.settings().location, "Richmond, BC");
    }

    #[test]
    fn transcript_range_search_expiry() {
        let (s, _dir) = store();
        let a = s.add_utterance("lx01", "room", 1_000, 2_000, None, Some("audio/a.opus")).unwrap();
        s.add_utterance("lx01", "potato", 2_500, 3_000, Some("周六中午去幸运酒楼。"), None).unwrap();
        s.add_utterance("lx01", "room", 90_000, 91_000, Some("Remember the dentist"), Some("audio/c.opus")).unwrap();
        assert_eq!(s.untranscribed(10).unwrap().len(), 1);
        s.set_utterance_text(a, "要不去列治文吃点心吧").unwrap();
        assert_eq!(s.transcript(0, 10_000).unwrap().len(), 2, "range is by start time");
        assert_eq!(s.search_transcript("DENTIST", 10).unwrap()[0].start_ms, 90_000);
        assert_eq!(s.expire_audio(50_000).unwrap(), vec!["audio/a.opus"], "old audio goes, text stays");
        assert!(s.utterance(a).unwrap().unwrap().audio.is_none());
        assert_eq!(s.transcript(0, 10_000).unwrap().len(), 2);
        assert_eq!(s.delete_transcript(0, 100_000).unwrap(), vec!["audio/c.opus"]);
        assert!(s.transcript(0, 100_000).unwrap().is_empty());
        s.set_summary("2026-12-13", "- 周六去饮茶", "qwen4").unwrap();
        assert_eq!(s.summary("2026-12-13").unwrap().unwrap().model, "qwen4");
    }

    #[test]
    fn notes_log_devices() {
        let (s, _dir) = store();
        let n = s.add_note("Dad's birthday is May 3").unwrap();
        assert!(s.edit_note(n.id, "Dad's birthday is May 4").unwrap());
        assert_eq!(s.forget("PEANUTS").unwrap(), 1);
        assert!(s.delete_note(n.id).unwrap());
        assert_eq!(s.notes().unwrap().len(), 1);

        for i in 0..5 {
            s.log("lx01", "heard", &format!("q{i}"));
        }
        let page = s.log_page(None, 2).unwrap();
        assert_eq!(page.iter().map(|e| e.text.as_str()).collect::<Vec<_>>(), ["q4", "q3"]);
        assert_eq!(s.log_page(Some(page[1].id), 10).unwrap().len(), 3);
        assert_eq!(s.clear_log().unwrap(), 5);

        let d = s.add_device("iPhone", "abc").unwrap();
        assert_eq!(s.device_by_token("abc").unwrap().unwrap().id, d.id);
        assert!(s.device_by_token("nope").unwrap().is_none());
        assert!(s.delete_device(d.id).unwrap());
        assert!(s.device_by_token("abc").unwrap().is_none());

        s.upsert_calendar("Mom", "mom@example.com", "r1").unwrap();
        s.upsert_calendar("Mum", "mom@example.com", "r2").unwrap();
        let cals = s.calendars().unwrap();
        assert_eq!((cals.len(), cals[0].person.as_str(), cals[0].refresh_token.as_str()), (1, "Mum", "r2"));
    }
}
