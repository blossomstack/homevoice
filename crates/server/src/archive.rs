//! The day's transcript: every utterance the speakers hear is kept as Opus audio and
//! transcribed by the speech recognizer on the homelab GPU (Qwen3-ASR in llama-server,
//! OpenAI-style chat with an audio part), a second or two after it ends.
//!
//! Audio lives under `<data>/audio/<day>/` and expires after the retention setting;
//! the text stays until someone deletes it.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::audio::{MIC_RATE, wav};
use crate::home::{Announce, Home};
use crate::store::Store;

/// What the second recognition pass is told to expect.
const WAKE_WORDS: &str = "小土豆";

/// One utterance cut out by voice detection.
pub struct Clip {
    pub speaker: String,
    pub start_ms: i64,
    pub pcm: Vec<i16>,
    /// What Potato said around then: a transcript that is mostly this is its own echo.
    pub echo_ref: Option<String>,
    /// Every channel, from `lead` samples before the utterance, when Potato was talking
    /// then: the utterance is beamformed away from the speaker's own cone before it's
    /// transcribed (talking over Potato only gets through that way, docs/listening.md).
    pub raw: Option<Raw>,
}

pub struct Raw {
    pub pcm: Vec<u8>,
    pub channels: usize,
    pub layout: crate::audio::Layout,
    pub lead: usize,
}

impl Raw {
    /// The utterance (`len` samples after the lead): beamformed with the lead as the
    /// noise (mostly Potato's voice), then echo-cancelled and cleaned.
    fn beamformed(&self, len: usize) -> Vec<i16> {
        let ch = crate::audio::Channels::split(&self.pcm, self.channels, &self.layout);
        let edge = MIC_RATE / 10;
        let beam = crate::beam::mvdr(&ch.mics, edge..self.lead.saturating_sub(edge));
        let out = crate::audio::Frontend::new().process(&beam, &ch.loopback);
        out.get(self.lead..(self.lead + len).min(out.len())).map(<[i16]>::to_vec).unwrap_or_default()
    }
}

pub struct Archive {
    tx: mpsc::UnboundedSender<Clip>,
    store: Arc<Store>,
}

struct Worker {
    store: Arc<Store>,
    home: Arc<Home>,
    data: PathBuf,
    asr: Option<String>,
    http: reqwest::Client,
}

impl Archive {
    /// `asr` is the recognizer's base URL; without one, audio is kept and transcribed later.
    pub fn start(store: Arc<Store>, home: Arc<Home>, data: PathBuf, asr: Option<String>) -> Arc<Self> {
        let (tx, mut rx) = mpsc::unbounded_channel::<Clip>();
        let w = Arc::new(Worker {
            store: store.clone(),
            home,
            data,
            asr,
            http: reqwest::Client::builder().timeout(Duration::from_secs(90)).build().expect("http client"),
        });
        let worker = w.clone();
        tokio::spawn(async move {
            while let Some(clip) = rx.recv().await {
                if let Err(e) = worker.keep(clip).await {
                    tracing::warn!("archive: {e:#}");
                }
            }
        });
        tokio::spawn(async move { w.maintain().await });
        Arc::new(Archive { tx, store })
    }

    pub fn add(&self, clip: Clip) {
        let _ = self.tx.send(clip);
    }

    /// What Potato said, so the transcript reads as a conversation.
    pub fn potato_said(&self, speaker: &str, start_ms: i64, text: &str) {
        if let Err(e) = self.store.add_utterance(speaker, "potato", start_ms, now_ms(), Some(text), None) {
            tracing::warn!("archive: {e:#}");
        }
    }
}

pub fn now_ms() -> i64 {
    jiff::Timestamp::now().as_millisecond()
}

impl Worker {
    async fn keep(&self, clip: Clip) -> Result<()> {
        let end_ms = clip.start_ms + (clip.pcm.len() * 1000 / MIC_RATE) as i64;
        let clip = match clip.raw.as_ref().map(|r| r.beamformed(clip.pcm.len())) {
            Some(pcm) if pcm.len() > MIC_RATE / 4 => Clip { pcm, raw: None, ..clip },
            _ => clip,
        };
        let day = jiff::Timestamp::from_millisecond(clip.start_ms)?.to_zoned(jiff::tz::TimeZone::system()).date().to_string();
        let rel = format!("audio/{day}/{}-{}.opus", sanitize(&clip.speaker), clip.start_ms);
        let path = self.data.join(&rel);
        std::fs::create_dir_all(path.parent().unwrap())?;
        std::fs::write(&path, encode_ogg_opus(&clip.pcm)?)?;
        let id = self.store.add_utterance(&clip.speaker, "room", clip.start_ms, end_ms, None, Some(&rel))?;
        let Some(asr) = &self.asr else { return Ok(()) };
        // Two passes at once (the recognizer has two slots): plain, and told to expect the
        // wake phrase, which it otherwise often hears as 小朋友 or 小度.
        let (plain, expecting) =
            tokio::join!(transcribe(&self.http, asr, &clip.pcm), transcribe_expecting(&self.http, asr, &clip.pcm, Some(WAKE_WORDS)));
        let plain = match plain {
            Ok(t) => t,
            Err(e) => {
                tracing::warn!("transcribe: {e:#}; kept for later");
                return Ok(());
            }
        };
        let expecting = expecting.unwrap_or_default();
        // Its own voice leaking past the echo canceller isn't something anyone said.
        if let Some(said) = &clip.echo_ref
            && !plain.is_empty()
            && crate::session::echo_of(&plain, said)
        {
            self.store.set_utterance_text(id, "")?;
            return Ok(());
        }
        let woke = crate::session::two_pass_wake(&plain, &expecting);
        // When only the second pass heard the name, it read the sentence right.
        let text = if woke && !crate::session::has_wake_phrase(&plain) { expecting } else { plain };
        self.store.set_utterance_text(id, &text)?;
        if !text.is_empty() {
            tracing::debug!(%text, "transcribed");
        }
        self.keep_for_training(&clip, &day, woke, &text);
        if woke {
            self.home.announce(Announce::HeardWake { speaker: clip.speaker, text, start_ms: clip.start_ms, end_ms });
        }
        Ok(())
    }

    /// Lossless copies for training our own wake-word model on the speaker's real audio:
    /// every utterance that woke Potato, and one in ten of the rest (what must not wake
    /// it). `<data>/wakeclips/<day>/<start_ms>-{wake,other}.wav`, with the text beside it.
    fn keep_for_training(&self, clip: &Clip, day: &str, woke: bool, text: &str) {
        if !woke && !rand::random::<u32>().is_multiple_of(10) {
            return;
        }
        let dir = self.data.join("wakeclips").join(day);
        let stem = dir.join(format!("{}-{}", clip.start_ms, if woke { "wake" } else { "other" }));
        let bytes: Vec<u8> = clip.pcm.iter().flat_map(|s| s.to_le_bytes()).collect();
        let saved = std::fs::create_dir_all(&dir)
            .and_then(|_| std::fs::write(stem.with_extension("wav"), wav(&bytes, MIC_RATE as u32, 1)))
            .and_then(|_| std::fs::write(stem.with_extension("txt"), text));
        if let Err(e) = saved {
            tracing::warn!("wake clip {}: {e}", stem.display());
        }
    }

    /// Retries transcription the recognizer missed and expires old audio.
    async fn maintain(&self) {
        let mut tick = tokio::time::interval(Duration::from_secs(60));
        let mut since_expiry = u32::MAX;
        loop {
            tick.tick().await;
            if let Some(asr) = &self.asr {
                for u in self.store.untranscribed(20).unwrap_or_default() {
                    let Some(rel) = &u.audio else { continue };
                    let pcm = match std::fs::read(self.data.join(rel)).map_err(anyhow::Error::from).and_then(|b| decode_ogg_opus(&b)) {
                        Ok(p) => p,
                        Err(e) => {
                            tracing::warn!("archive {rel}: {e:#}");
                            let _ = self.store.set_utterance_text(u.id, "");
                            continue;
                        }
                    };
                    match transcribe(&self.http, asr, &pcm).await {
                        Ok(t) => {
                            let _ = self.store.set_utterance_text(u.id, &t);
                        }
                        Err(_) => break, // still down: try again next minute
                    }
                }
            }
            since_expiry = since_expiry.saturating_add(1);
            if since_expiry >= 60 {
                since_expiry = 0;
                let days = self.store.settings().audio_retention_days as i64;
                match self.store.expire_audio(now_ms() - days * 86_400_000) {
                    Ok(files) => {
                        for f in &files {
                            let _ = std::fs::remove_file(self.data.join(f));
                        }
                        if !files.is_empty() {
                            tracing::info!(files = files.len(), "expired old audio");
                        }
                    }
                    Err(e) => tracing::warn!("expiring audio: {e:#}"),
                }
            }
        }
    }
}

fn sanitize(s: &str) -> String {
    s.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' }).collect()
}

/// Sends one utterance to the recognizer; returns its text ("" for no speech).
pub async fn transcribe(http: &reqwest::Client, base: &str, pcm: &[i16]) -> Result<String> {
    transcribe_expecting(http, base, pcm, None).await
}

/// The same, told to expect `words` (Qwen3-ASR takes them as a system message). It then
/// hears them even where they weren't said: see `session::two_pass_wake`.
pub async fn transcribe_expecting(http: &reqwest::Client, base: &str, pcm: &[i16], words: Option<&str>) -> Result<String> {
    let bytes: Vec<u8> = pcm.iter().flat_map(|s| s.to_le_bytes()).collect();
    let audio = B64.encode(wav(&bytes, MIC_RATE as u32, 1));
    let mut messages = Vec::new();
    if let Some(w) = words {
        messages.push(json!({"role": "system", "content": w}));
    }
    messages.push(json!({"role": "user", "content": [{"type": "input_audio", "input_audio": {"data": audio, "format": "wav"}}]}));
    // Speech models sometimes fall into repeating themselves; without a cap one clip once
    // generated for over an hour. About 12 tokens per second of audio is plenty.
    let max_tokens = 32 + pcm.len() * 12 / MIC_RATE;
    let body = json!({"messages": messages, "temperature": 0, "max_tokens": max_tokens});
    let resp = http.post(format!("{}/v1/chat/completions", base.trim_end_matches('/'))).json(&body).send().await.context("recognizer")?;
    if !resp.status().is_success() {
        bail!("recognizer {}: {}", resp.status(), resp.text().await.unwrap_or_default());
    }
    let v: Value = resp.json().await?;
    let raw = v["choices"][0]["message"]["content"].as_str().ok_or_else(|| anyhow!("no text in the reply"))?;
    Ok(clean_asr(raw))
}

/// Qwen3-ASR prefixes "language Chinese<asr_text>"; "language None" means no speech.
fn clean_asr(raw: &str) -> String {
    match raw.split_once("<asr_text>") {
        Some((head, _)) if head.trim().eq_ignore_ascii_case("language none") => String::new(),
        Some((_, text)) => text.trim().to_string(),
        None => raw.trim().to_string(),
    }
}

// Ogg Opus (RFC 7845), mono 16 kHz, 20 ms frames at ~16 kbit/s.

const FRAME: usize = MIC_RATE / 50;
const SERIAL: u32 = 0x686f6d65;

pub fn encode_ogg_opus(pcm: &[i16]) -> Result<Vec<u8>> {
    let mut enc = opus::Encoder::new(MIC_RATE as u32, opus::Channels::Mono, opus::Application::Voip)?;
    enc.set_bitrate(opus::Bitrate::Bits(16_000))?;
    let pre_skip = (enc.get_lookahead()? as u64 * 3) as u16; // in 48 kHz samples
    let mut out = Vec::new();
    let mut w = ogg::PacketWriter::new(&mut out);
    let mut head = b"OpusHead".to_vec();
    head.push(1); // version
    head.push(1); // channels
    head.extend(pre_skip.to_le_bytes());
    head.extend((MIC_RATE as u32).to_le_bytes());
    head.extend(0i16.to_le_bytes()); // output gain
    head.push(0); // mapping family
    w.write_packet(head, SERIAL, ogg::PacketWriteEndInfo::EndPage, 0)?;
    let mut tags = b"OpusTags".to_vec();
    tags.extend(9u32.to_le_bytes());
    tags.extend(b"homevoice");
    tags.extend(0u32.to_le_bytes());
    w.write_packet(tags, SERIAL, ogg::PacketWriteEndInfo::EndPage, 0)?;
    let frames = pcm.len().div_ceil(FRAME).max(1);
    let mut buf = [0u8; 1500];
    for i in 0..frames {
        let mut frame = [0i16; FRAME];
        let chunk = &pcm[(i * FRAME).min(pcm.len())..((i + 1) * FRAME).min(pcm.len())];
        frame[..chunk.len()].copy_from_slice(chunk);
        let n = enc.encode(&frame, &mut buf)?;
        let granule = pre_skip as u64 + ((i + 1) * FRAME * 3) as u64;
        let end = if i + 1 == frames { ogg::PacketWriteEndInfo::EndStream } else { ogg::PacketWriteEndInfo::NormalPacket };
        w.write_packet(buf[..n].to_vec(), SERIAL, end, granule)?;
    }
    drop(w);
    Ok(out)
}

pub fn decode_ogg_opus(bytes: &[u8]) -> Result<Vec<i16>> {
    let mut r = ogg::PacketReader::new(std::io::Cursor::new(bytes));
    let head = r.read_packet()?.ok_or_else(|| anyhow!("empty file"))?;
    if !head.data.starts_with(b"OpusHead") || head.data.len() < 19 {
        bail!("not Ogg Opus");
    }
    let pre_skip = u16::from_le_bytes([head.data[10], head.data[11]]) as usize / 3;
    r.read_packet()?; // tags
    let mut dec = opus::Decoder::new(MIC_RATE as u32, opus::Channels::Mono)?;
    let mut out = Vec::new();
    let mut frame = vec![0i16; MIC_RATE / 10];
    while let Some(p) = r.read_packet()? {
        let n = dec.decode(&p.data, &mut frame, false)?;
        out.extend_from_slice(&frame[..n]);
    }
    Ok(out.split_off(pre_skip.min(out.len())))
}

/// Cuts one speaker's audio into utterances with Silero VAD v5 (threshold 0.3: the best
/// trade in docs/listening.md, 90% of speech caught, 3.9% of non-speech flagged).
pub struct Segmenter {
    vad: sherpa_onnx::VoiceActivityDetector,
    /// Samples fed so far. Times come from the wall clock at the latest sample, not from
    /// counting samples since the start: audio the speaker never sent (muted, dropped on
    /// Wi-Fi) would make every time fall behind, and a "小土豆" said just now look old.
    fed: i64,
}

impl Segmenter {
    pub fn new(models: &std::path::Path) -> Result<Self> {
        let mut c = sherpa_onnx::VadModelConfig::default();
        c.silero_vad.model = Some(models.join("silero_vad_v5.onnx").to_string_lossy().into_owned());
        c.silero_vad.threshold = 0.3;
        c.silero_vad.min_silence_duration = 0.5;
        c.silero_vad.min_speech_duration = 0.25;
        // Speech that never pauses (a video playing) is cut here: a 小土豆 in it must not
        // wait for the end of 25 s before the transcript wake can hear it.
        c.silero_vad.max_speech_duration = 8.0;
        c.sample_rate = MIC_RATE as i32;
        c.num_threads = 1;
        let vad = sherpa_onnx::VoiceActivityDetector::create(&c, 60.0).ok_or_else(|| anyhow!("loading the VAD model"))?;
        Ok(Segmenter { vad, fed: 0 })
    }

    /// Feeds cleaned 16 kHz audio; returns finished utterances as (start time ms, samples).
    pub fn feed(&mut self, pcm: &[i16]) -> Vec<(i64, Vec<i16>)> {
        let samples: Vec<f32> = pcm.iter().map(|&s| s as f32 / 32768.0).collect();
        self.vad.accept_waveform(&samples);
        self.fed += pcm.len() as i64;
        let now = now_ms();
        let mut out = Vec::new();
        while let Some(seg) = self.vad.front() {
            let start_ms = now - (self.fed - seg.start()) * 1000 / MIC_RATE as i64;
            out.push((start_ms, seg.samples().iter().map(|&s| (s * 32767.0) as i16).collect()));
            self.vad.pop();
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opus_round_trip_keeps_length_and_sound() {
        let pcm: Vec<i16> =
            (0..MIC_RATE * 2).map(|i| ((i as f32 * 2.0 * std::f32::consts::PI * 440.0 / MIC_RATE as f32).sin() * 8000.0) as i16).collect();
        let bytes = encode_ogg_opus(&pcm).unwrap();
        assert!(bytes.len() < 2 * 16_000 / 8 + 2_000, "{} bytes for 2 s: about 16 kbit/s", bytes.len());
        let back = decode_ogg_opus(&bytes).unwrap();
        assert!((back.len() as i64 - pcm.len() as i64).abs() <= FRAME as i64, "{} vs {}", back.len(), pcm.len());
        let energy = |x: &[i16]| x.iter().map(|&s| (s as f64).powi(2)).sum::<f64>() / x.len() as f64;
        let ratio = energy(&back[1600..30000]) / energy(&pcm[1600..30000]);
        assert!((0.5..2.0).contains(&ratio), "level changed: {ratio}");
    }

    #[test]
    fn recognizer_prefix_is_removed() {
        assert_eq!(clean_asr("language Chinese<asr_text>小土豆，明天天气怎么样？"), "小土豆，明天天气怎么样？");
        assert_eq!(clean_asr("language None<asr_text>"), "");
        assert_eq!(clean_asr("plain text"), "plain text");
    }
}
