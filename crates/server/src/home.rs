//! The household: connected speakers, timers, and announcements to the speakers (a timer
//! going off, a volume change, something to say, like a pairing code).

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::Duration;

use serde::Serialize;
use tokio::sync::broadcast;

#[derive(Clone, Debug)]
pub enum Announce {
    Alarm(String),
    /// Line-out volume 0-31; `None` = every speaker.
    Volume {
        speaker: Option<String>,
        value: i32,
    },
    /// Say this aloud; `None` = every speaker.
    Say {
        speaker: Option<String>,
        text: String,
    },
    /// Turn a speaker's microphones off or on; `None` = every speaker.
    Mute {
        speaker: Option<String>,
        muted: bool,
    },
    /// The transcript of an utterance contains 小土豆: a second chance at a wake the
    /// keyword spotter missed (the session decides whether it already woke).
    HeardWake {
        speaker: String,
        text: String,
        start_ms: i64,
        end_ms: i64,
    },
    /// Stop talking (the voice test's "while Potato talks" line is over).
    Hush {
        speaker: String,
    },
    /// Write each speaker's recent audio to the data dir, for tuning.
    Dump,
}

impl Announce {
    pub fn is_for(&self, name: &str) -> bool {
        match self {
            Announce::Volume { speaker, .. } | Announce::Say { speaker, .. } | Announce::Mute { speaker, .. } => {
                speaker.as_deref().is_none_or(|s| s == name)
            }
            Announce::HeardWake { speaker, .. } | Announce::Hush { speaker } => speaker == name,
            _ => true,
        }
    }
}

struct Timer {
    label: String,
    ends: jiff::Timestamp,
    task: tokio::task::AbortHandle,
}

#[derive(Clone, Debug, Serialize)]
pub struct Speaker {
    pub name: String,
    pub connected_at: i64,
    /// idle | listening | replying
    pub state: String,
    /// The line-out volume the server last set (0-31).
    pub volume: i32,
    /// Microphones off, as the speaker reports it.
    pub muted: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct TimerInfo {
    pub label: String,
    pub seconds_left: i64,
}

pub struct Home {
    tx: broadcast::Sender<Announce>,
    timers: Mutex<Vec<Timer>>,
    speakers: Mutex<BTreeMap<String, Speaker>>,
}

impl Home {
    pub fn new() -> Self {
        Home { tx: broadcast::channel(16).0, timers: Mutex::default(), speakers: Mutex::default() }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Announce> {
        self.tx.subscribe()
    }

    pub fn announce(&self, a: Announce) {
        if let Announce::Volume { speaker, value } = &a {
            for s in self.speakers.lock().unwrap().values_mut() {
                if speaker.as_deref().is_none_or(|n| n == s.name) {
                    s.volume = *value;
                }
            }
        }
        let _ = self.tx.send(a);
    }

    pub fn dump(&self) {
        let _ = self.tx.send(Announce::Dump);
    }

    // Speakers report themselves here so the app can list them.

    pub fn speaker_connected(&self, name: &str, volume: i32, muted: bool) {
        let s = Speaker { name: name.into(), connected_at: jiff::Timestamp::now().as_second(), state: "idle".into(), volume, muted };
        self.speakers.lock().unwrap().insert(name.into(), s);
    }

    pub fn speaker_state(&self, name: &str, state: &str) {
        if let Some(s) = self.speakers.lock().unwrap().get_mut(name) {
            s.state = state.into();
        }
    }

    pub fn speaker_muted(&self, name: &str, muted: bool) {
        if let Some(s) = self.speakers.lock().unwrap().get_mut(name) {
            s.muted = muted;
        }
    }

    pub fn speaker_gone(&self, name: &str) {
        self.speakers.lock().unwrap().remove(name);
    }

    pub fn speakers(&self) -> Vec<Speaker> {
        self.speakers.lock().unwrap().values().cloned().collect()
    }

    // Timers.

    pub fn set_timer(self: &std::sync::Arc<Self>, seconds: u64, label: String) -> String {
        let home = self.clone();
        let l = label.clone();
        let task = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(seconds)).await;
            home.timers.lock().unwrap().retain(|t| t.label != l);
            let text = if l.is_empty() { "Your timer is done.".to_string() } else { format!("The {l} timer is done.") };
            let _ = home.tx.send(Announce::Alarm(text));
        });
        let ends = jiff::Timestamp::now() + jiff::SignedDuration::from_secs(seconds as i64);
        self.timers.lock().unwrap().push(Timer { label: label.clone(), ends, task: task.abort_handle() });
        format!("Timer '{label}' set for {seconds} seconds.")
    }

    /// Cancels the timers with this label (all when empty); how many.
    pub fn cancel_timer(&self, label: &str) -> usize {
        let mut timers = self.timers.lock().unwrap();
        let before = timers.len();
        timers.retain(|t| {
            let hit = label.is_empty() || t.label.eq_ignore_ascii_case(label);
            if hit {
                t.task.abort();
            }
            !hit
        });
        before - timers.len()
    }

    pub fn timers(&self) -> Vec<TimerInfo> {
        let now = jiff::Timestamp::now();
        self.timers
            .lock()
            .unwrap()
            .iter()
            .map(|t| TimerInfo { label: t.label.clone(), seconds_left: (t.ends - now).get_seconds().max(0) })
            .collect()
    }

    pub fn list_timers(&self) -> String {
        let timers = self.timers();
        if timers.is_empty() {
            return "No timers running.".into();
        }
        timers.iter().map(|t| format!("'{}': {} seconds left", t.label, t.seconds_left)).collect::<Vec<_>>().join("; ")
    }

    /// 0-10 on every speaker, mapped onto the LX01's line-out range (0-31).
    pub fn set_volume(&self, level: i64) -> String {
        let level = level.clamp(0, 10);
        self.announce(Announce::Volume { speaker: None, value: (level * 31 / 10) as i32 });
        format!("Volume set to {level}.")
    }
}
