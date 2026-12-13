//! One connected speaker: wake word → listen → reply → follow-up, with barge-in.
//!
//! Idle: only the wake word runs. On "小土豆": chime, open a listener, wait for speech.
//! A finished utterance starts a reply (Claude → speech → speaker). After the reply has
//! played, listen a few more seconds for a follow-up without the wake word, then go idle.
//! Speaking over a reply (or saying the wake word) stops it at once.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::ws::{Message, WebSocket};
use futures_util::StreamExt;
use serde_json::{Value, json};
use tokio::sync::{broadcast, mpsc};

use crate::audio::{self, Frontend, PLAY_RATE};
use crate::brain::Brain;
use crate::home::{Announce, Home};
use crate::store::Store;
use crate::voice::{self, Heard, Listener};
use crate::wake::Wake;

const LISTEN_FOR: Duration = Duration::from_secs(8); // after the wake word, for speech to start
const FOLLOW_UP_FOR: Duration = Duration::from_secs(8); // after a reply, for another question
const SPEECH_HOLD: Duration = Duration::from_millis(1500); // partials this recent mean someone is talking
// The wake word fires a moment after "小土豆" ends, so a request said in the same breath
// has already started: the listener gets this much audio from before the wake.
const PREROLL: usize = audio::MIC_RATE * 3 / 2;
// Our own wake model's trigger while it runs in shadow.
const SHADOW_THRESHOLD: f32 = 0.5;
// Talking over Potato: the time before an utterance the beamformer learns Potato's
// voice from.
const BEAM_LEAD: Duration = Duration::from_millis(2500);
// A wake found in a transcript only counts if the sentence ended this recently.
const HEARD_WAKE_WITHIN: Duration = Duration::from_secs(15);
// The speaker answers pings; silence this long means the connection is dead (a speaker
// that lost power leaves no close behind, and its session would keep answering wakes).
const PING_EVERY: Duration = Duration::from_secs(10);
const DEAD_AFTER: Duration = Duration::from_secs(30);
// What Potato said keeps counting as possible echo this long after it stops playing.
const ECHO_TAIL: Duration = Duration::from_secs(2);

pub struct Ctx {
    pub data: PathBuf,
    pub voice_url: String,
    pub spotter: crate::wake::Spotter,
    pub brain: Arc<Brain>,
    pub home: Arc<Home>,
    pub store: Arc<Store>,
    pub archive: Arc<crate::archive::Archive>,
    pub tests: Arc<crate::voicetest::VoiceTests>,
    pub wake_model: Option<crate::wake_model::WakeModel>,
    pub models: PathBuf,
}

enum Phase {
    Idle,
    Listening { until: Instant },
    Replying,
}

enum Event {
    Audio(Vec<u8>),
    Text(String),
    Done { end: bool },
    Failed(String),
}

struct Reply {
    id: u64,
    task: tokio::task::JoinHandle<()>,
    said: Option<String>, // None for an announcement
    spoken: String,
    audio_started: bool,
    done: Option<bool>,   // Some(end) once all audio was sent
    plays_until: Instant, // when the audio sent so far will have finished on the speaker
    started: Instant,
}

pub async fn run(socket: WebSocket, ctx: Arc<Ctx>) {
    let mut s = match Session::new(socket, ctx) {
        Ok(s) => s,
        Err(e) => return tracing::error!("session setup: {e:#}"),
    };
    if let Err(e) = s.run().await {
        tracing::info!("speaker gone: {e:#}");
    }
    if s.registered {
        s.ctx.home.speaker_gone(&s.name);
    }
}

struct Session {
    ws: WebSocket,
    ctx: Arc<Ctx>,
    name: String,
    front: Frontend,
    wake: Wake,
    /// The same model on the mics before echo cancellation, used only while nothing plays:
    /// noise suppression costs a far-off "小土豆" some of its score.
    wake_raw: Wake,
    preroll: std::collections::VecDeque<i16>,
    /// The last reply's text and when it stopped playing, to tell its echo from people.
    last_said: Option<(String, Instant)>,
    last_wake: Option<Instant>, // both detectors hear the same phrase: one wake per 2 s
    last_wake_ms: i64,
    segmenter: crate::archive::Segmenter,
    heard_since_wake: bool,
    phase: Phase,
    listener: Option<Listener>,
    heard_tx: mpsc::UnboundedSender<Heard>,
    heard: mpsc::UnboundedReceiver<Heard>,
    events_tx: mpsc::UnboundedSender<(u64, Event)>,
    events: mpsc::UnboundedReceiver<(u64, Event)>,
    announce: broadcast::Receiver<Announce>,
    reply: Option<Reply>,
    next_id: u64,
    last_speech: Option<Instant>,
    recent: Recent,
    registered: bool,
    /// The speaker's microphones are off: nothing is heard, nothing is kept.
    muted: bool,
    /// Channels per audio frame: the mics, then the loopback (PROTOCOL.md).
    channels: usize,
    /// Which channels really are the mics and the loopback.
    layout: audio::LayoutFinder,
    /// When the last sound sent to the speaker finishes playing.
    sound_until: Instant,
    /// Our own wake-word model, logging what it would do (wake_model.rs).
    shadow: Option<crate::wake_model::Shadow>,
}

impl Session {
    fn new(ws: WebSocket, ctx: Arc<Ctx>) -> anyhow::Result<Self> {
        let (heard_tx, heard) = mpsc::unbounded_channel();
        let (events_tx, events) = mpsc::unbounded_channel();
        let shadow = ctx.wake_model.clone().map(crate::wake_model::Shadow::new);
        Ok(Session {
            ws,
            front: Frontend::new(),
            wake: Wake::new(&ctx.spotter, ctx.store.wake_threshold(), "clean"),
            wake_raw: Wake::new(&ctx.spotter, ctx.store.wake_threshold(), "raw"),
            preroll: std::collections::VecDeque::with_capacity(PREROLL),
            last_said: None,
            last_wake: None,
            heard_since_wake: true,
            last_wake_ms: 0,
            segmenter: crate::archive::Segmenter::new(&ctx.models)?,
            announce: ctx.home.subscribe(),
            ctx,
            name: "speaker".into(),
            phase: Phase::Idle,
            listener: None,
            heard_tx,
            heard,
            events_tx,
            events,
            reply: None,
            next_id: 0,
            last_speech: None,
            recent: Recent::default(),
            registered: false,
            muted: false,
            channels: 2,
            layout: audio::LayoutFinder::new(2),
            sound_until: Instant::now(),
            shadow,
        })
    }

    async fn run(&mut self) -> anyhow::Result<()> {
        let mut tick = tokio::time::interval(Duration::from_millis(250));
        let mut ping = tokio::time::interval(PING_EVERY);
        let mut heard_from = Instant::now();
        loop {
            tokio::select! {
                msg = self.ws.next() => {
                    heard_from = Instant::now();
                    match msg {
                        Some(Ok(Message::Binary(b))) => self.on_audio(&b).await?,
                        Some(Ok(Message::Text(t))) => self.on_message(&t).await?,
                        Some(Ok(Message::Close(_))) | None => anyhow::bail!("closed"),
                        Some(Ok(_)) => {}
                        Some(Err(e)) => return Err(e.into()),
                    }
                }
                Some(h) = self.heard.recv() => self.on_heard(h).await?,
                Some((id, ev)) = self.events.recv() => self.on_event(id, ev).await?,
                a = self.announce.recv() => match a {
                    Ok(a) if !a.is_for(&self.name) => {}
                    Ok(Announce::Alarm(text)) => self.announce(text, Some(audio::chime_alarm())).await?,
                    Ok(Announce::Say { text, .. }) => self.announce(text, None).await?,
                    Ok(Announce::Mute { muted, .. }) => self.send_json(json!({"type": "mute", "muted": muted})).await?,
                    Ok(Announce::Volume { value, .. }) => self.send_json(json!({"type": "volume", "value": value})).await?,
                    Ok(Announce::Hush { .. }) => self.stop_reply().await?,
                    Ok(Announce::Dump) => self.recent.dump(&self.ctx.data, &self.name, usize::MAX),
                    Ok(Announce::HeardWake { text, start_ms, end_ms, .. }) => self.heard_wake(text, start_ms, end_ms).await?,
                    Err(_) => {}
                },
                _ = tick.tick() => self.on_tick().await?,
                _ = ping.tick() => {
                    if heard_from.elapsed() > DEAD_AFTER {
                        anyhow::bail!("nothing from the speaker for {}s", heard_from.elapsed().as_secs());
                    }
                    self.ws.send(Message::Ping(Vec::new().into())).await?;
                }
            }
        }
    }

    async fn on_audio(&mut self, chunk: &[u8]) -> anyhow::Result<()> {
        if self.muted {
            return Ok(()); // the speaker sends nothing while muted; a stray chunk is dropped too
        }
        if self.reply.is_none() && Instant::now() > self.sound_until + Duration::from_secs(1) {
            if let Some(l) = self.layout.feed(chunk) {
                tracing::warn!(speaker = %self.name, mics = ?l.mics, loopback = ?l.loopback, "channel layout changed");
            }
        } else {
            self.layout.interrupt();
        }
        let ch = audio::Channels::split(chunk, self.channels, &self.layout.layout);
        let raw = ch.mix();
        let clean = self.front.process(&raw, &ch.loopback);
        self.recent.push(chunk, self.channels, &clean);
        if self.ctx.tests.feed(&self.name, chunk, self.channels, &self.layout.layout) {
            return Ok(()); // someone reading the voice test's script: not for Potato, not for the transcript
        }
        if let Some(p) = self.shadow.as_mut().and_then(|s| s.feed(&clean, SHADOW_THRESHOLD)) {
            tracing::info!(speaker = %self.name, p, "own wake model would wake");
        }
        let threshold = self.ctx.store.wake_threshold();
        self.wake.set_threshold(threshold);
        self.wake_raw.set_threshold(threshold);
        let mut woke = self.wake.feed(&clean)?;
        if self.reply.is_none() {
            woke |= self.wake_raw.feed(&raw)?;
        }
        if let Some(l) = &self.listener {
            l.push(clean.clone());
        }
        self.preroll.extend(&clean);
        let extra = self.preroll.len().saturating_sub(PREROLL);
        self.preroll.drain(..extra);
        if self.ctx.store.settings().archive {
            for (start_ms, pcm) in self.segmenter.feed(&clean) {
                let echo_ref = self.echo_text();
                let raw = self.raw_if_talking_over(start_ms);
                self.ctx.archive.add(crate::archive::Clip { speaker: self.name.clone(), start_ms, pcm, echo_ref, raw });
            }
        }
        if woke && self.last_wake.is_none_or(|t| t.elapsed() > Duration::from_secs(2)) {
            self.last_wake = Some(Instant::now());
            self.last_wake_ms = crate::archive::now_ms();
            tracing::info!(speaker = %self.name, "wake word");
            self.wake_up().await?;
        }
        Ok(())
    }

    /// A transcript contained 小土豆 but the keyword spotter didn't fire around then:
    /// answer the rest of the sentence (or just start listening).
    async fn heard_wake(&mut self, text: String, start_ms: i64, end_ms: i64) -> anyhow::Result<()> {
        let woke_then = self.last_wake_ms >= start_ms - 1000 && self.last_wake_ms <= end_ms + 1000;
        // Transcribed late (the recognizer was catching up): too old to answer now.
        let stale = crate::archive::now_ms() - end_ms > HEARD_WAKE_WITHIN.as_millis() as i64;
        if self.muted || stale || woke_then || matches!(self.phase, Phase::Listening { .. }) {
            return Ok(());
        }
        if self.reply.is_some() {
            // "小土豆，先别说了" over a reply: the transcript (beamformed away from the
            // speaker, its echo already filtered out) is how that gets through.
            tracing::info!(speaker = %self.name, "barge-in from the transcript");
            self.interrupt().await?;
        }
        tracing::info!(speaker = %self.name, %text, "wake word from the transcript");
        self.last_wake_ms = crate::archive::now_ms();
        match after_wake_phrase(&text) {
            Some(request) => {
                self.play(audio::chime_wake()).await?;
                if self.listener.is_none() {
                    self.listener = Some(Listener::open(&self.ctx.voice_url, self.heard_tx.clone()));
                }
                self.ctx.store.log(&self.name, "heard", &text);
                self.start_reply(request);
                Ok(())
            }
            None => self.wake_up().await,
        }
    }

    /// All channels from `BEAM_LEAD` before `start_ms` until now, if Potato was playing in
    /// that time and the speaker sends its mics separately.
    fn raw_if_talking_over(&self, start_ms: i64) -> Option<crate::archive::Raw> {
        let back_ms = (crate::archive::now_ms() - start_ms).max(0) as u64 + BEAM_LEAD.as_millis() as u64;
        let window_start = Instant::now().checked_sub(Duration::from_millis(back_ms))?;
        if self.channels < 3 || self.sound_until < window_start {
            return None;
        }
        let frames = back_ms as usize * audio::MIC_RATE / 1000;
        let pcm = self.recent.tail(frames, self.channels)?;
        Some(crate::archive::Raw {
            pcm,
            channels: self.channels,
            layout: self.layout.layout.clone(),
            lead: BEAM_LEAD.as_millis() as usize * audio::MIC_RATE / 1000,
        })
    }

    /// What Potato is saying now, or said in the last moments: the echo reference.
    fn echo_text(&self) -> Option<String> {
        let now = Instant::now();
        let playing = self.reply.as_ref().filter(|r| r.audio_started).map(|r| r.spoken.clone());
        let recent = self.last_said.as_ref().filter(|(_, at)| now - *at < ECHO_TAIL).map(|(t, _)| t.clone());
        match (playing, recent) {
            (Some(a), Some(b)) => Some(format!("{a} {b}")),
            (a, b) => a.or(b),
        }
    }

    /// The wake word or the talk button: stop whatever is playing and listen.
    async fn wake_up(&mut self) -> anyhow::Result<()> {
        self.stop_reply().await?;
        self.play(audio::chime_wake()).await?;
        if self.listener.is_none() {
            let l = Listener::open(&self.ctx.voice_url, self.heard_tx.clone());
            l.push(self.preroll.iter().copied().collect());
            self.listener = Some(l);
        }
        self.last_speech = None;
        self.heard_since_wake = false;
        self.set_phase(Phase::Listening { until: Instant::now() + LISTEN_FOR });
        Ok(())
    }

    async fn on_message(&mut self, text: &str) -> anyhow::Result<()> {
        let v: Value = serde_json::from_str(text).unwrap_or_default();
        match v["type"].as_str() {
            Some("hello") => {
                self.name = v["name"].as_str().unwrap_or("speaker").to_string();
                self.muted = v["muted"].as_bool().unwrap_or(false);
                self.channels = v["channels"].as_u64().map_or(2, |c| c.clamp(2, 8) as usize);
                self.layout = audio::LayoutFinder::new(self.channels);
                let volume = self.ctx.store.settings().default_volume;
                self.ctx.home.speaker_connected(&self.name, volume, self.muted);
                self.registered = true;
                self.send_json(json!({"type": "volume", "value": volume})).await?;
                tracing::info!(speaker = %self.name, muted = self.muted, channels = self.channels, "connected");
            }
            Some("muted") => {
                let muted = v["muted"].as_bool().unwrap_or(false);
                if muted != self.muted {
                    self.muted = muted;
                    self.ctx.home.speaker_muted(&self.name, muted);
                    tracing::info!(speaker = %self.name, muted, "microphones");
                    if muted {
                        self.listener = None;
                        self.set_phase(Phase::Idle);
                    }
                    self.announce(if muted { "麦克风已关闭。" } else { "麦克风已打开。" }.into(), None).await?;
                }
            }
            Some("playback") => {}
            Some("button") if v["name"] == "talk" => {
                tracing::info!(speaker = %self.name, "talk button");
                if self.muted {
                    self.announce("麦克风关着呢。长按这个按钮可以打开。".into(), None).await?;
                } else {
                    self.wake_up().await?;
                }
            }
            _ => tracing::warn!("unknown message: {text}"),
        }
        Ok(())
    }

    async fn on_heard(&mut self, heard: Heard) -> anyhow::Result<()> {
        if self.listener.is_none() {
            return Ok(()); // from a listener we already closed
        }
        match heard {
            Heard::Partial(text) => {
                if self.is_echo(&text) {
                    return Ok(());
                }
                self.last_speech = Some(Instant::now());
                // Barge-in: real words over the reply stop it. One word may be echo or noise.
                if self.reply.as_ref().is_some_and(|r| r.audio_started && r.said.is_some()) && substantial(&text) {
                    tracing::info!(%text, "barge-in");
                    self.interrupt().await?;
                    self.set_phase(Phase::Listening { until: Instant::now() + LISTEN_FOR });
                }
            }
            Heard::Final(text) => {
                self.last_speech = None;
                if text.is_empty() {
                    return Ok(());
                }
                if self.is_echo(&text) {
                    tracing::info!(speaker = %self.name, %text, "ignored own echo");
                    return Ok(());
                }
                let Some(request) = without_wake_phrase(&text) else {
                    // Only "小土豆" (the pre-roll, or a pause after the name): keep listening.
                    tracing::info!(speaker = %self.name, %text, "only the wake phrase");
                    if let Phase::Listening { .. } = self.phase {
                        self.set_phase(Phase::Listening { until: Instant::now() + LISTEN_FOR });
                    }
                    return Ok(());
                };
                tracing::info!(speaker = %self.name, %text, "heard");
                self.ctx.store.log(&self.name, "heard", &text);
                self.heard_since_wake = true;
                let mut said = request;
                if let Some(r) = &self.reply
                    && !r.audio_started
                    && let Some(prev) = &r.said
                {
                    // They kept talking before the answer started: answer it all at once.
                    said = format!("{prev} {said}");
                    self.stop_reply().await?;
                } else {
                    self.interrupt().await?;
                }
                self.start_reply(said);
            }
        }
        Ok(())
    }

    fn start_reply(&mut self, said: String) {
        let id = self.next_reply_id();
        let (text_tx, mut text_rx) = mpsc::unbounded_channel::<String>();
        let (phrase_tx, phrase_rx) = mpsc::channel::<String>(32);
        let (audio_tx, mut audio_rx) = mpsc::channel::<Vec<u8>>(64);
        let events = self.events_tx.clone();
        let brain = self.ctx.brain.clone();
        let voice_url = self.ctx.voice_url.clone();
        let speed = self.ctx.store.settings().speaking_speed as f32;
        let question = said.clone();
        let speaker = self.name.clone();
        let task = tokio::spawn(async move {
            let think = async {
                let outcome = brain.reply(&speaker, &question, text_tx).await;
                outcome.map(|o| o.end)
            };
            let split = async {
                let mut phrases = Phrases::default();
                while let Some(t) = text_rx.recv().await {
                    let _ = events.send((id, Event::Text(t.clone())));
                    for p in phrases.push(&t) {
                        let _ = phrase_tx.send(p).await;
                    }
                }
                if let Some(p) = phrases.finish() {
                    let _ = phrase_tx.send(p).await;
                }
                drop(phrase_tx);
            };
            let speak = voice::speak(&voice_url, phrase_rx, audio_tx);
            let forward = async {
                let mut stretch = audio::Stretch::new(speed);
                while let Some(a) = audio_rx.recv().await {
                    let out = stretch.push(&a);
                    if !out.is_empty() {
                        let _ = events.send((id, Event::Audio(out)));
                    }
                }
                let _ = events.send((id, Event::Audio(stretch.finish())));
            };
            let (end, _, spoken, _) = tokio::join!(think, split, speak, forward);
            let ev = match (end, spoken) {
                (Ok(end), Ok(())) => Event::Done { end },
                (Err(e), _) | (_, Err(e)) => Event::Failed(format!("{e:#}")),
            };
            let _ = events.send((id, ev));
        });
        self.reply = Some(Reply {
            id,
            task,
            said: Some(said),
            spoken: String::new(),
            audio_started: false,
            done: None,
            plays_until: Instant::now(),
            started: Instant::now(),
        });
        self.set_phase(Phase::Replying);
    }

    /// Says `text` (after `chime`, if any), stopping whatever was playing.
    async fn announce(&mut self, text: String, chime: Option<Vec<u8>>) -> anyhow::Result<()> {
        tracing::info!(chars = text.chars().count(), "announcement"); // not the text: pairing codes go this way
        self.interrupt().await?;
        if let Some(c) = chime {
            self.play(c).await?;
        }
        let id = self.next_reply_id();
        let (phrase_tx, phrase_rx) = mpsc::channel(1);
        let (audio_tx, mut audio_rx) = mpsc::channel::<Vec<u8>>(64);
        let events = self.events_tx.clone();
        let voice_url = self.ctx.voice_url.clone();
        let speed = self.ctx.store.settings().speaking_speed as f32;
        let task = tokio::spawn(async move {
            let _ = phrase_tx.send(text).await;
            drop(phrase_tx);
            let forward = async {
                let mut stretch = audio::Stretch::new(speed);
                while let Some(a) = audio_rx.recv().await {
                    let out = stretch.push(&a);
                    if !out.is_empty() {
                        let _ = events.send((id, Event::Audio(out)));
                    }
                }
                let _ = events.send((id, Event::Audio(stretch.finish())));
            };
            let (spoken, _) = tokio::join!(voice::speak(&voice_url, phrase_rx, audio_tx), forward);
            let _ = events.send((id, if let Err(e) = spoken { Event::Failed(format!("{e:#}")) } else { Event::Done { end: false } }));
        });
        self.reply = Some(Reply {
            id,
            task,
            said: None,
            spoken: String::new(),
            audio_started: false,
            done: None,
            plays_until: Instant::now(),
            started: Instant::now(),
        });
        self.set_phase(Phase::Replying);
        Ok(())
    }

    async fn on_event(&mut self, id: u64, ev: Event) -> anyhow::Result<()> {
        let Some(r) = self.reply.as_mut().filter(|r| r.id == id) else { return Ok(()) };
        match ev {
            Event::Text(t) => r.spoken.push_str(&t),
            Event::Audio(pcm) if pcm.is_empty() => {}
            Event::Audio(pcm) => {
                if !r.audio_started && r.said.is_some() {
                    tracing::info!(ms = r.started.elapsed().as_millis() as u64, "first audio");
                }
                r.audio_started = true;
                let now = Instant::now();
                r.plays_until = r.plays_until.max(now) + Duration::from_secs_f64(pcm.len() as f64 / 2.0 / PLAY_RATE as f64);
                self.sound_until = self.sound_until.max(r.plays_until);
                self.ws.send(Message::Binary(pcm.into())).await?;
            }
            Event::Done { end } => {
                if r.spoken.trim() == SILENT {
                    tracing::info!("not meant for Potato, stayed quiet");
                    self.ctx.store.log(&self.name, "quiet", "");
                } else {
                    tracing::info!(reply = %r.spoken.trim(), "replied");
                    // Announcements (timers, pairing codes, "say") aren't conversation.
                    if r.said.is_some() && !r.spoken.trim().is_empty() {
                        self.ctx.store.log(&self.name, "said", r.spoken.trim());
                        let started = crate::archive::now_ms() - r.started.elapsed().as_millis() as i64;
                        self.ctx.archive.potato_said(&self.name, started, r.spoken.trim());
                    }
                }
                r.done = Some(end);
            }
            Event::Failed(e) => {
                tracing::warn!("reply failed: {e}");
                r.done = Some(false);
                if !r.audio_started {
                    self.play(audio::chime_done()).await?;
                }
            }
        }
        Ok(())
    }

    async fn on_tick(&mut self) -> anyhow::Result<()> {
        let now = Instant::now();
        let talking = self.last_speech.is_some_and(|t| now - t < SPEECH_HOLD);
        if let Some(r) = &self.reply
            && let Some(end) = r.done
            && now > r.plays_until + Duration::from_millis(300)
        {
            let announcement = r.said.is_none();
            self.last_said = Some((r.spoken.clone(), now));
            self.reply = None;
            if end || (announcement && self.listener.is_none()) {
                self.end_conversation(false).await?;
            } else {
                if self.listener.is_none() {
                    self.listener = Some(Listener::open(&self.ctx.voice_url, self.heard_tx.clone()));
                }
                self.set_phase(Phase::Listening { until: now + FOLLOW_UP_FOR });
            }
        }
        if let Phase::Listening { until } = self.phase
            && now > until
            && !talking
        {
            self.end_conversation(true).await?;
        }
        Ok(())
    }

    async fn end_conversation(&mut self, chime: bool) -> anyhow::Result<()> {
        if !self.heard_since_wake {
            // Woke, then heard nothing: a false wake, or speech the recognizer missed.
            // Keep the audio to tell which (see MISSED_KEEP).
            self.recent.dump(&self.ctx.data.join("missed"), &self.name, MISSED_KEEP);
            self.heard_since_wake = true;
        }
        self.listener = None;
        self.set_phase(Phase::Idle);
        if chime {
            self.play(audio::chime_done()).await?;
        }
        tracing::info!(speaker = %self.name, "idle");
        Ok(())
    }

    /// Stops the reply, recording what was said and spoken so the conversation stays true.
    async fn interrupt(&mut self) -> anyhow::Result<()> {
        if let Some(r) = &self.reply
            && let Some(said) = &r.said
            && r.done.is_none()
        {
            self.ctx.brain.interrupted(said, &r.spoken);
            if r.audio_started && !r.spoken.trim().is_empty() {
                let started = crate::archive::now_ms() - r.started.elapsed().as_millis() as i64;
                self.ctx.archive.potato_said(&self.name, started, &format!("{} …", r.spoken.trim()));
            }
        }
        self.stop_reply().await
    }

    async fn stop_reply(&mut self) -> anyhow::Result<()> {
        if let Some(r) = self.reply.take() {
            r.task.abort();
            self.last_said = Some((r.spoken.clone(), Instant::now()));
            if r.audio_started {
                self.send_json(json!({"type": "stop"})).await?;
            }
        }
        Ok(())
    }

    async fn play(&mut self, pcm: Vec<u8>) -> anyhow::Result<()> {
        let now = Instant::now();
        self.sound_until = self.sound_until.max(now) + Duration::from_secs_f64(pcm.len() as f64 / 2.0 / PLAY_RATE as f64);
        self.ws.send(Message::Binary(pcm.into())).await?;
        Ok(())
    }

    async fn send_json(&mut self, v: Value) -> anyhow::Result<()> {
        self.ws.send(Message::Text(v.to_string().into())).await?;
        Ok(())
    }

    /// Heard text that is mostly what Potato is saying, or just said, is its own voice
    /// leaking past the echo canceller (it once interrupted its own story).
    fn is_echo(&self, heard: &str) -> bool {
        let now = Instant::now();
        let playing = self.reply.as_ref().filter(|r| r.audio_started).map(|r| r.spoken.as_str());
        let recent = self.last_said.as_ref().filter(|(_, at)| now - *at < ECHO_TAIL).map(|(t, _)| t.as_str());
        [playing, recent].into_iter().flatten().any(|said| echo_of(heard, said))
    }

    fn set_phase(&mut self, phase: Phase) {
        let state = match phase {
            Phase::Idle => "idle",
            Phase::Listening { .. } => "listening",
            Phase::Replying => "replying",
        };
        self.phase = phase;
        self.ctx.home.speaker_state(&self.name, state);
    }

    fn next_reply_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }
}

/// Whether `heard` is mostly made of `said`'s words (or, for Chinese, its characters).
pub fn echo_of(heard: &str, said: &str) -> bool {
    let is_cjk = |c: &char| ('\u{3400}'..='\u{9fff}').contains(c);
    let heard_cjk: Vec<char> = heard.chars().filter(is_cjk).collect();
    if heard_cjk.len() >= 2 {
        let in_said = heard_cjk.iter().filter(|c| said.contains(**c)).count();
        return in_said * 10 >= heard_cjk.len() * 7;
    }
    let words =
        |t: &str| -> Vec<String> { t.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(str::to_lowercase).collect() };
    let (heard_words, said_words) = (words(heard), words(said));
    if heard_words.len() < 2 {
        return false; // "yes", "stop": too short to call echo
    }
    let in_said = heard_words.iter().filter(|w| said_words.contains(w)).count();
    in_said * 10 >= heard_words.len() * 7
}

/// Three or more words, or four or more Chinese characters: enough to be someone talking.
fn substantial(text: &str) -> bool {
    let cjk = text.chars().filter(|c| ('\u{3400}'..='\u{9fff}').contains(c)).count();
    cjk >= 4 || text.split_whitespace().count() >= 3
}

/// What Claude answers when the speech wasn't meant for it.
const SILENT: &str = "<silent/>";
/// How many missed-wake recordings to keep.
const MISSED_KEEP: usize = 40;

/// The request without a leading "小土豆" (or a mishearing of it); None when the
/// wake phrase is all there is.
// 小土豆 and how speech recognition mishears it. Never a bare 土豆: "土豆丝好吃" is
// a sentence about food.
const NAMES: [&str; 7] = ["小土豆", "晓土豆", "消土豆", "笑土豆", "肖土豆", "小兔豆", "小土斗"];

/// Whether a transcript calls Potato anywhere in it.
pub fn has_wake_phrase(text: &str) -> bool {
    NAMES.iter().any(|n| text.contains(n))
}

/// The two-pass rule: plain recognition has the wake phrase, or recognition told to expect
/// "小土豆" reads "小土豆, <request>" where the plain one read "<a short mishearing><request>".
/// Context alone invents the name on short or unclear audio ("嗯。" → "小土豆。"); requiring
/// the request to match keeps only the real ones.
pub fn two_pass_wake(plain: &str, biased: &str) -> bool {
    if has_wake_phrase(plain) {
        return true;
    }
    let keep = |s: &str| s.chars().filter(|c| c.is_alphanumeric()).collect::<String>();
    let (p, b) = (keep(plain), keep(biased));
    let Some(rest) = b.strip_prefix("小土豆") else { return false };
    // A real request after the name; two characters ("你看") came out of thin air once.
    if rest.chars().count() < 3 {
        return false;
    }
    match p.strip_suffix(rest) {
        Some(mangled) => mangled.chars().count() <= 3,
        None => false,
    }
}

/// What follows the wake phrase in a transcript; None when nothing does.
fn after_wake_phrase(text: &str) -> Option<String> {
    let (i, n) = NAMES.iter().filter_map(|n| text.find(n).map(|i| (i, n))).min_by_key(|(i, _)| *i)?;
    let rest = text[i + n.len()..].trim_start_matches(|c: char| !c.is_alphanumeric()).trim();
    (!rest.trim_matches(|c: char| !c.is_alphanumeric()).is_empty()).then(|| rest.to_string())
}

fn without_wake_phrase(text: &str) -> Option<String> {
    const GREETINGS: [&str; 7] = ["hey", "hi", "hello", "hay", "嘿", "嗨", "黑"];
    let skip = |t: &str| t.trim_start_matches(|c: char| !c.is_alphanumeric()).to_string();
    let lower = text.to_lowercase();
    let mut rest = skip(&lower);
    if let Some(g) = GREETINGS.iter().find(|g| rest.starts_with(*g)) {
        rest = skip(&rest[g.len()..]);
    }
    let Some(n) = NAMES.iter().find(|n| rest.starts_with(*n)) else { return Some(text.to_string()) };
    let rest = skip(&rest[n.len()..]);
    // Cut the original (not the lowercased copy) at the same distance from the end,
    // unless lowercasing changed the length (a few non-English letters do).
    let cut = text.len().wrapping_sub(rest.len());
    let tail =
        if lower.len() == text.len() && text.is_char_boundary(cut) { text[cut..].trim().to_string() } else { rest.trim().to_string() };
    (!tail.trim_matches(|c: char| !c.is_alphanumeric()).is_empty()).then_some(tail)
}

/// Splits streamed text into speakable phrases at sentence ends.
#[derive(Default)]
struct Phrases {
    buf: String,
}

impl Phrases {
    fn push(&mut self, t: &str) -> Vec<String> {
        self.buf.push_str(t);
        let mut out = Vec::new();
        loop {
            let cut = self.buf.char_indices().find_map(|(i, c)| {
                let end = i + c.len_utf8();
                let next = self.buf[end..].chars().next();
                let boundary = match c {
                    '\n' | '。' | '！' | '？' | '；' => true,
                    '.' | '!' | '?' | ';' => next.is_some_and(char::is_whitespace),
                    '，' | ',' => end > 80, // break up long run-on sentences
                    _ => false,
                };
                boundary.then_some(end)
            });
            let Some(end) = cut else { break };
            let phrase: String = self.buf.drain(..end).collect();
            if let Some(p) = clean(&phrase) {
                out.push(p);
            }
        }
        out
    }

    fn finish(&mut self) -> Option<String> {
        clean(&std::mem::take(&mut self.buf))
    }
}

/// Drops markdown the model shouldn't have written anyway.
fn clean(s: &str) -> Option<String> {
    let s = s.replace(SILENT, "");
    let s: String = s.chars().filter(|c| !matches!(c, '*' | '#' | '`' | '_')).collect();
    let s = s.trim();
    (!s.is_empty()).then(|| s.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phrases_split_at_sentence_ends() {
        let mut p = Phrases::default();
        assert!(p.push("Hello there").is_empty());
        assert_eq!(p.push(". How are"), vec!["Hello there."]);
        assert_eq!(p.push(" you? 今天天气很好。明天"), vec!["How are you?", "今天天气很好。"]);
        assert_eq!(p.push(" it's 3.5 degrees"), Vec::<String>::new());
        assert_eq!(p.finish(), Some("明天 it's 3.5 degrees".into()));
    }

    #[test]
    fn own_voice_is_echo() {
        let story = "从前，在一片大森林里，住着一只小红帽。Once upon a time, a girl lived in the forest.";
        assert!(echo_of("从前，在一片大森林里，周丁。", story)); // a mishearing of the story itself
        assert!(echo_of("a girl lived in the forest", story));
        assert!(!echo_of("不好意思，停一下", story));
        assert!(!echo_of("what time is it", story));
        assert!(!echo_of("stop", story));
    }

    #[test]
    fn substantial_speech() {
        assert!(!substantial("Okay"));
        assert!(!substantial("wait stop"));
        assert!(substantial("wait stop please"));
        assert!(!substantial("等一下"));
        assert!(substantial("等一下啊你"));
    }

    #[test]
    fn wake_phrase_is_not_the_request() {
        assert_eq!(without_wake_phrase("小土豆。"), None);
        assert_eq!(without_wake_phrase("嘿，小土豆！"), None);
        assert_eq!(without_wake_phrase("消土豆，明天天气怎么样？").as_deref(), Some("明天天气怎么样？"));
        assert_eq!(without_wake_phrase("小土豆 what time is it?").as_deref(), Some("what time is it?"));
        assert_eq!(without_wake_phrase("土豆丝好吃吗？").as_deref(), Some("土豆丝好吃吗？"));
        assert_eq!(without_wake_phrase("Hey, what's up?").as_deref(), Some("Hey, what's up?"));
    }

    #[test]
    fn wake_phrase_inside_a_transcript() {
        assert!(has_wake_phrase("嗯，小土豆，关灯。"));
        assert!(!has_wake_phrase("我想吃土豆丝。"));
        assert_eq!(after_wake_phrase("嗯，小土豆，明天几点上学？").as_deref(), Some("明天几点上学？"));
        assert_eq!(after_wake_phrase("消土豆！"), None);
    }

    #[test]
    fn silent_reply_is_never_spoken() {
        let mut p = Phrases::default();
        assert!(p.push("<silent/>\n").is_empty());
        assert_eq!(p.finish(), None);
    }
}

/// The last 20 s of a speaker's audio, raw (mics, loopback) and cleaned, for tuning.
#[derive(Default)]
struct Recent {
    raw: std::collections::VecDeque<u8>,
    channels: usize,
    clean: std::collections::VecDeque<i16>,
}

impl Recent {
    const SECS: usize = 20;

    fn push(&mut self, raw: &[u8], channels: usize, clean: &[i16]) {
        if channels != self.channels {
            self.raw.clear();
            self.channels = channels;
        }
        self.raw.extend(raw);
        self.clean.extend(clean);
        let (r, c) = (audio::MIC_RATE * 2 * channels * Self::SECS, audio::MIC_RATE * Self::SECS);
        while self.raw.len() > r {
            self.raw.drain(..self.raw.len() - r);
        }
        while self.clean.len() > c {
            self.clean.drain(..self.clean.len() - c);
        }
    }

    /// The last `frames` frames of every channel, or None if fewer are kept.
    fn tail(&self, frames: usize, channels: usize) -> Option<Vec<u8>> {
        let bytes = frames * channels * 2;
        (channels == self.channels && self.raw.len() >= bytes).then(|| self.raw.iter().skip(self.raw.len() - bytes).copied().collect())
    }

    /// Writes the recent audio into `dir`, unless `dir` already holds `keep` recordings.
    fn dump(&self, dir: &std::path::Path, name: &str, keep: usize) {
        let _ = std::fs::create_dir_all(dir);
        let existing = std::fs::read_dir(dir).map(|d| d.count()).unwrap_or(0);
        if existing / 2 >= keep {
            return;
        }
        let stamp = jiff::Timestamp::now().as_second();
        let raw: Vec<u8> = self.raw.iter().copied().collect();
        let clean: Vec<u8> = self.clean.iter().flat_map(|s| s.to_le_bytes()).collect();
        for (suffix, channels, pcm) in [("raw", self.channels as u16, raw), ("clean", 1, clean)] {
            let path = dir.join(format!("{name}-{stamp}-{suffix}.wav"));
            if let Err(e) = std::fs::write(&path, audio::wav(&pcm, audio::MIC_RATE as u32, channels)) {
                tracing::warn!("dump {}: {e}", path.display());
            } else {
                tracing::info!("dumped {}", path.display());
            }
        }
    }
}
