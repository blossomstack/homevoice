//! Household services the assistant can use: timers and the speakers' volume.
//! Speakers subscribe to announcements (a timer going off, a volume change).

use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use tokio::sync::broadcast;

#[derive(Clone, Debug)]
pub enum Announce {
    Alarm(String),
    Volume(i32),
    /// Write each speaker's recent audio to the data dir, for tuning.
    Dump,
}

struct Timer {
    label: String,
    ends: jiff::Timestamp,
    task: tokio::task::AbortHandle,
}

pub struct Home {
    tx: broadcast::Sender<Announce>,
    timers: Mutex<Vec<Timer>>,
    speed: AtomicU32, // f32 bits: how fast Jarvis talks, 1.0 = the voice's own pace
}

impl Home {
    pub fn new(speed: f32) -> Self {
        Home { tx: broadcast::channel(16).0, timers: Mutex::new(Vec::new()), speed: AtomicU32::new(speed.to_bits()) }
    }

    pub fn speed(&self) -> f32 {
        f32::from_bits(self.speed.load(Ordering::Relaxed))
    }

    /// 0.6-1.2; applies from the next thing said.
    pub fn set_speed(&self, speed: f64) -> String {
        let speed = speed.clamp(0.6, 1.2) as f32;
        self.speed.store(speed.to_bits(), Ordering::Relaxed);
        format!("Speaking speed set to {speed:.2}, from your next reply.")
    }

    pub fn dump(&self) {
        let _ = self.tx.send(Announce::Dump);
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Announce> {
        self.tx.subscribe()
    }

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

    pub fn cancel_timer(&self, label: &str) -> String {
        let mut timers = self.timers.lock().unwrap();
        let before = timers.len();
        timers.retain(|t| {
            let hit = label.is_empty() || t.label.eq_ignore_ascii_case(label);
            if hit {
                t.task.abort();
            }
            !hit
        });
        format!("Cancelled {} timer(s).", before - timers.len())
    }

    pub fn list_timers(&self) -> String {
        let now = jiff::Timestamp::now();
        let timers = self.timers.lock().unwrap();
        if timers.is_empty() {
            return "No timers running.".into();
        }
        timers.iter().map(|t| format!("'{}': {} seconds left", t.label, (t.ends - now).get_seconds().max(0))).collect::<Vec<_>>().join("; ")
    }

    /// 0-10, mapped onto the LX01's line-out range (0-31).
    pub fn set_volume(&self, level: i64) -> String {
        let level = level.clamp(0, 10);
        let _ = self.tx.send(Announce::Volume((level * 31 / 10) as i32));
        format!("Volume set to {level}.")
    }
}
