//! The voice test: someone reads sentences from the app at a few spots in the room (one
//! with the TV on, one while Potato talks) while the speaker records every mic. Each way
//! of processing the audio is then scored by how well the recognizer and the wake word
//! do on it, against the sentence that was read.
//!
//! Tests live as files under `<data>/voicetests/<id>/`: `test.json` and one 16 kHz WAV
//! per take with all the speaker's channels.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};

use crate::audio::{Channels, Frontend, Layout, MIC_RATE, wav};
use crate::home::{Announce, Home};
use crate::store::Store;
use crate::wake::{Spotter, Wake};

/// The longest take: a forgotten "stop" doesn't keep the wake word off for long.
const MAX_TAKE: Duration = Duration::from_secs(30);

/// What Potato says over the "while Potato talks" lines.
const ECHO: &str = "今天的天气预报：白天多云转晴，最高气温八度，最低气温两度。晚上有小雨，出门记得带伞。\
明天开始降温，风比较大，注意保暖。周末天气不错，适合出去走走。";

struct Station {
    name: &'static str,
    hint: &'static str,
    /// Potato talks during these lines (for echo cancellation).
    echo: bool,
    lines: &'static [&'static str],
}

/// Everyday requests and talk, without numbers or names the recognizer may write
/// differently from the script. Each station has one line with the wake word.
const SCRIPT: &[Station] = &[
    Station {
        name: "Close by",
        hint: "Stand about a metre from the speaker and read in your normal voice.",
        echo: false,
        lines: &["小土豆，今天外面冷不冷？", "Can you remind me to call grandma tonight?"],
    },
    Station {
        name: "Across the room",
        hint: "Go to where you usually sit or stand, as far from the speaker as the room allows.",
        echo: false,
        lines: &["小土豆，帮我记住钥匙放在抽屉里。", "明天下午要去超市买牛奶和鸡蛋。", "What time does the library close on Saturday?"],
    },
    Station {
        name: "With the TV on",
        hint: "Turn on the TV or music at your usual volume, then read from where you usually sit.",
        echo: false,
        lines: &["小土豆，明天会下雨吗？", "晚饭我们吃饺子还是面条？", "Let's take the kids to the park this weekend."],
    },
    Station {
        name: "While Potato talks",
        hint: "Turn the TV off. Potato will talk while you read: keep reading over it.",
        echo: true,
        lines: &["小土豆，先别说了。", "我觉得这个周末应该早点睡觉。"],
    },
];

/// Seconds to stay quiet after "record" before reading: the noise alone, which the
/// beamformer learns from (and, on echo lines, Potato getting started).
const WAIT: f64 = 1.5;
const WAIT_ECHO: f64 = 3.0;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Line {
    pub n: usize,
    pub station: String,
    pub hint: String,
    pub text: String,
    pub echo: bool,
    /// Seconds to wait after starting a take before reading.
    pub wait: f64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Take {
    pub seconds: f64,
    pub channels: usize,
    /// Which channels were the mics and the loopback while it recorded.
    pub layout: Layout,
    /// The room before reading, the reading's loud parts, and the loudest sample (dBFS).
    pub noise_db: f64,
    pub speech_db: f64,
    pub peak_db: f64,
    pub clipped: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Heard {
    pub variant: String,
    pub text: String,
    /// Word errors (each Chinese character counts as a word) against the line.
    pub errors: usize,
    pub words: usize,
    pub woke: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TakeScore {
    pub n: usize,
    pub heard: Vec<Heard>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StationScore {
    pub station: String,
    pub error_rate: f64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct VariantScore {
    pub name: String,
    pub label: String,
    /// What Potato listens through today.
    pub live: bool,
    pub error_rate: f64,
    pub stations: Vec<StationScore>,
    /// Lines with the wake word that woke it, of how many.
    pub woke: usize,
    pub wake_lines: usize,
    /// Lines without the wake word that woke it anyway.
    pub false_wakes: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Score {
    pub created_ms: i64,
    /// Best first.
    pub variants: Vec<VariantScore>,
    pub takes: Vec<TakeScore>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Test {
    pub id: String,
    pub speaker: String,
    pub created_ms: i64,
    pub lines: Vec<Line>,
    pub takes: BTreeMap<usize, Take>,
    pub score: Option<Score>,
    pub error: Option<String>,
    #[serde(default)]
    pub scoring: bool,
}

/// The ways of processing a take that are compared.
const VARIANTS: &[(&str, &str)] = &[
    ("live", "What Potato hears now: echo cancellation, noise suppression, gain"),
    ("mix", "The four mics mixed, nothing else"),
    ("echo", "Echo cancellation only"),
    ("beam", "Beamforming: turns down sound from the noise's direction"),
    ("beam_live", "Beamforming, then echo cancellation, noise suppression and gain"),
];

struct Recording {
    test: String,
    n: usize,
    channels: usize,
    layout: Layout,
    pcm: Vec<u8>,
}

pub struct VoiceTests {
    dir: PathBuf,
    asr: Option<String>,
    http: reqwest::Client,
    spotter: Spotter,
    store: Arc<Store>,
    home: Arc<Home>,
    recording: Mutex<HashMap<String, Recording>>,
    scoring: Mutex<HashSet<String>>,
    files: Mutex<()>,
}

impl VoiceTests {
    pub fn new(data: &std::path::Path, asr: Option<String>, spotter: Spotter, store: Arc<Store>, home: Arc<Home>) -> Arc<Self> {
        Arc::new(VoiceTests {
            dir: data.join("voicetests"),
            asr,
            http: reqwest::Client::builder().timeout(Duration::from_secs(90)).build().expect("http client"),
            spotter,
            store,
            home,
            recording: Mutex::default(),
            scoring: Mutex::default(),
            files: Mutex::default(),
        })
    }

    /// Called with every chunk a speaker sends; true while a take is recording it (the
    /// session then neither wakes nor keeps a transcript: it's someone reading a script).
    pub fn feed(&self, speaker: &str, chunk: &[u8], channels: usize, layout: &Layout) -> bool {
        let mut recording = self.recording.lock().unwrap();
        let Some(r) = recording.get_mut(speaker) else { return false };
        if r.channels != channels || r.layout != *layout {
            r.channels = channels;
            r.layout = layout.clone();
            r.pcm.clear();
        }
        if r.pcm.len() >= MAX_TAKE.as_secs() as usize * MIC_RATE * 2 * channels {
            return false;
        }
        r.pcm.extend_from_slice(chunk);
        true
    }

    pub fn create(&self, speaker: String) -> Result<Test> {
        let mut lines = Vec::new();
        for s in SCRIPT {
            for text in s.lines {
                lines.push(Line {
                    n: lines.len(),
                    station: s.name.into(),
                    hint: s.hint.into(),
                    text: (*text).into(),
                    echo: s.echo,
                    wait: if s.echo { WAIT_ECHO } else { WAIT },
                });
            }
        }
        let test = Test {
            id: format!("{}-{:06x}", jiff::Zoned::now().strftime("%Y%m%d-%H%M"), rand::random::<u32>() & 0xffffff),
            speaker,
            created_ms: crate::archive::now_ms(),
            lines,
            takes: BTreeMap::new(),
            score: None,
            error: None,
            scoring: false,
        };
        self.save(&test)?;
        Ok(test)
    }

    pub fn list(&self) -> Result<Vec<Test>> {
        let mut tests = Vec::new();
        if let Ok(dir) = std::fs::read_dir(&self.dir) {
            for e in dir.flatten() {
                if let Ok(t) = self.get(&e.file_name().to_string_lossy()) {
                    tests.push(t);
                }
            }
        }
        tests.sort_by_key(|t| std::cmp::Reverse(t.created_ms));
        Ok(tests)
    }

    pub fn get(&self, id: &str) -> Result<Test> {
        let path = self.path(id)?.join("test.json");
        let mut t: Test = serde_json::from_slice(&std::fs::read(&path).with_context(|| format!("no test {id}"))?)?;
        t.scoring = self.scoring.lock().unwrap().contains(id);
        Ok(t)
    }

    pub fn delete(&self, id: &str) -> Result<()> {
        let _guard = self.files.lock().unwrap();
        std::fs::remove_dir_all(self.path(id)?).context("deleting the test")
    }

    /// Starts recording line `n`; Potato starts talking for echo lines.
    pub fn start(&self, id: &str, n: usize) -> Result<()> {
        let test = self.get(id)?;
        let line = test.lines.get(n).ok_or_else(|| anyhow!("no line {n}"))?;
        self.recording
            .lock()
            .unwrap()
            .insert(test.speaker.clone(), Recording { test: id.into(), n, channels: 0, layout: Layout::assumed(2), pcm: Vec::new() });
        if line.echo {
            self.home.announce(Announce::Say { speaker: Some(test.speaker.clone()), text: ECHO.into() });
        }
        Ok(())
    }

    /// Stops the take, keeps it, and says how loud the room and the reading were.
    pub fn stop(&self, id: &str, n: usize) -> Result<Take> {
        let test = self.get(id)?;
        let line = test.lines.get(n).ok_or_else(|| anyhow!("no line {n}"))?.clone();
        let r = {
            let mut recording = self.recording.lock().unwrap();
            match recording.get(&test.speaker) {
                Some(r) if r.test == id && r.n == n => recording.remove(&test.speaker).unwrap(),
                _ => bail!("that line isn't recording"),
            }
        };
        if line.echo {
            self.home.announce(Announce::Hush { speaker: test.speaker.clone() });
        }
        if r.pcm.is_empty() {
            bail!("nothing was recorded: is the speaker's microphone on?");
        }
        let take = measure(&Channels::split(&r.pcm, r.channels, &r.layout), r.channels, r.layout, line.wait);
        std::fs::write(self.path(id)?.join(format!("take-{n}.wav")), wav(&r.pcm, MIC_RATE as u32, r.channels as u16))?;
        self.update(id, |t| {
            t.takes.insert(n, take.clone());
            t.score = None;
        })?;
        Ok(take)
    }

    /// Scores every recorded take in the background; false if already scoring.
    pub fn score(self: &Arc<Self>, id: &str) -> Result<bool> {
        let test = self.get(id)?;
        if test.takes.is_empty() {
            bail!("record a few lines first");
        }
        if self.asr.is_none() {
            bail!("the server has no speech recognizer (ASR_URL)");
        }
        if !self.scoring.lock().unwrap().insert(id.to_string()) {
            return Ok(false);
        }
        let me = self.clone();
        let id = id.to_string();
        tokio::spawn(async move {
            let result = me.run_score(&test).await;
            let _ = me.update(&id, |t| match result {
                Ok(s) => {
                    t.score = Some(s);
                    t.error = None;
                }
                Err(e) => t.error = Some(format!("{e:#}")),
            });
            me.scoring.lock().unwrap().remove(&id);
            tracing::info!(test = %id, "voice test scored");
        });
        Ok(true)
    }

    /// One take processed by `variant`, as a mono WAV ("raw" = every channel).
    pub fn audio(&self, id: &str, n: usize, variant: &str) -> Result<Vec<u8>> {
        let test = self.get(id)?;
        let line = test.lines.get(n).ok_or_else(|| anyhow!("no line {n}"))?;
        let take = test.takes.get(&n).ok_or_else(|| anyhow!("that line wasn't recorded"))?;
        let (pcm, channels) = read_wav(&std::fs::read(self.path(id)?.join(format!("take-{n}.wav"))).context("that line wasn't recorded")?)?;
        if variant == "raw" {
            return Ok(wav(&pcm, MIC_RATE as u32, channels as u16));
        }
        if !VARIANTS.iter().any(|(v, _)| *v == variant) {
            bail!("no variant {variant}");
        }
        let out = process(variant, &Channels::split(&pcm, channels, &take.layout), line.wait);
        Ok(wav(&out.iter().flat_map(|s| s.to_le_bytes()).collect::<Vec<_>>(), MIC_RATE as u32, 1))
    }

    async fn run_score(&self, test: &Test) -> Result<Score> {
        let asr = self.asr.as_deref().ok_or_else(|| anyhow!("no recognizer"))?;
        let threshold = self.store.wake_threshold();
        let mut takes = Vec::new();
        for (&n, take) in &test.takes {
            let line = &test.lines[n];
            let (pcm, channels) = read_wav(&std::fs::read(self.path(&test.id)?.join(format!("take-{n}.wav")))?)?;
            let ch = Channels::split(&pcm, channels, &take.layout);
            let mut heard = Vec::new();
            for (variant, _) in VARIANTS {
                let out = process(variant, &ch, line.wait);
                let mut wake = Wake::new(&self.spotter, threshold, "test");
                let mut woke = false;
                for c in out.chunks(MIC_RATE / 10) {
                    woke |= wake.feed(c)?;
                }
                let text = crate::archive::transcribe(&self.http, asr, &out).await?;
                let (errors, words) = word_errors(&line.text, &text);
                heard.push(Heard { variant: variant.to_string(), text, errors, words, woke });
            }
            takes.push(TakeScore { n, heard });
        }
        let mut variants: Vec<VariantScore> = VARIANTS
            .iter()
            .map(|(name, label)| {
                let pick =
                    |n: usize| -> &Heard { takes.iter().find(|t| t.n == n).unwrap().heard.iter().find(|h| h.variant == *name).unwrap() };
                let rate = |ns: &[usize]| {
                    let (e, w) = ns.iter().map(|&n| pick(n)).fold((0, 0), |(e, w), h| (e + h.errors, w + h.words));
                    e as f64 / w.max(1) as f64
                };
                let all: Vec<usize> = takes.iter().map(|t| t.n).collect();
                let mut stations: Vec<StationScore> = Vec::new();
                for s in SCRIPT {
                    let ns: Vec<usize> = all.iter().copied().filter(|&n| test.lines[n].station == s.name).collect();
                    if !ns.is_empty() {
                        stations.push(StationScore { station: s.name.into(), error_rate: rate(&ns) });
                    }
                }
                let wake_lines: Vec<usize> = all.iter().copied().filter(|&n| has_wake(&test.lines[n].text)).collect();
                VariantScore {
                    name: name.to_string(),
                    label: label.to_string(),
                    live: *name == "live",
                    error_rate: rate(&all),
                    stations,
                    woke: wake_lines.iter().filter(|&&n| pick(n).woke).count(),
                    wake_lines: wake_lines.len(),
                    false_wakes: all.iter().filter(|&&n| !has_wake(&test.lines[n].text) && pick(n).woke).count(),
                }
            })
            .collect();
        // Fewest errors first; the wake word breaks ties.
        variants.sort_by(|a, b| a.error_rate.total_cmp(&b.error_rate).then(b.woke.cmp(&a.woke)));
        Ok(Score { created_ms: crate::archive::now_ms(), variants, takes })
    }

    fn path(&self, id: &str) -> Result<PathBuf> {
        if id.is_empty() || !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
            bail!("bad test id");
        }
        Ok(self.dir.join(id))
    }

    fn save(&self, t: &Test) -> Result<()> {
        let _guard = self.files.lock().unwrap();
        let dir = self.path(&t.id)?;
        std::fs::create_dir_all(&dir)?;
        std::fs::write(dir.join("test.json"), serde_json::to_vec_pretty(t)?)?;
        Ok(())
    }

    fn update(&self, id: &str, f: impl FnOnce(&mut Test)) -> Result<()> {
        let _guard = self.files.lock().unwrap();
        let path = self.path(id)?.join("test.json");
        let mut t: Test = serde_json::from_slice(&std::fs::read(&path)?)?;
        f(&mut t);
        std::fs::write(path, serde_json::to_vec_pretty(&t)?)?;
        Ok(())
    }
}

fn has_wake(text: &str) -> bool {
    text.starts_with("小土豆")
}

/// One take through one way of processing. `wait` is the quiet start (noise only).
fn process(variant: &str, ch: &Channels, wait: f64) -> Vec<i16> {
    let noise = (MIC_RATE / 10)..((wait - 0.2) * MIC_RATE as f64) as usize;
    let mix = ch.mix();
    match variant {
        "mix" => mix,
        "live" => Frontend::new().process(&mix, &ch.loopback),
        "echo" => Frontend::echo_only().process(&mix, &ch.loopback),
        "beam" => crate::beam::mvdr(&ch.mics, noise),
        "beam_live" => Frontend::new().process(&crate::beam::mvdr(&ch.mics, noise), &ch.loopback),
        _ => mix,
    }
}

fn measure(ch: &Channels, channels: usize, layout: Layout, wait: f64) -> Take {
    let mix = ch.mix();
    let db = |x: &[i16]| {
        let p = x.iter().map(|&v| (v as f64).powi(2)).sum::<f64>() / x.len().max(1) as f64;
        10.0 * (p.max(1e-3) / (32768.0f64 * 32768.0)).log10()
    };
    let quiet_end = ((wait - 0.2) * MIC_RATE as f64) as usize;
    let noise_db = db(&mix[(MIC_RATE / 10).min(mix.len())..quiet_end.min(mix.len())]);
    // The loud parts of the reading: the 90th percentile of 50 ms levels after the wait.
    let mut levels: Vec<f64> = mix[quiet_end.min(mix.len())..].chunks(MIC_RATE / 20).map(db).collect();
    levels.sort_by(f64::total_cmp);
    let speech_db = levels.get(levels.len() * 9 / 10).copied().unwrap_or(noise_db);
    let peak = ch.mics.iter().flatten().map(|v| v.unsigned_abs()).max().unwrap_or(0);
    Take {
        seconds: mix.len() as f64 / MIC_RATE as f64,
        channels,
        layout,
        noise_db,
        speech_db,
        peak_db: 20.0 * (peak.max(1) as f64 / 32768.0).log10(),
        clipped: peak >= 32_000,
    }
}

/// Words for scoring: each CJK character, each run of Latin letters or digits (lowercase).
fn words(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut word = String::new();
    for c in text.chars().map(|c| if c == '’' { '\'' } else { c }) {
        if c.is_ascii_alphanumeric() || c == '\'' {
            word.push(c.to_ascii_lowercase());
            continue;
        }
        if !word.is_empty() {
            out.push(std::mem::take(&mut word));
        }
        if ('\u{3400}'..='\u{9fff}').contains(&c) {
            out.push(c.to_string());
        }
    }
    if !word.is_empty() {
        out.push(word);
    }
    out.retain(|w| w != "'");
    out
}

/// Edit distance in words between what was read and what was heard, and the words read.
fn word_errors(reference: &str, heard: &str) -> (usize, usize) {
    let (r, h) = (words(reference), words(heard));
    let mut prev: Vec<usize> = (0..=h.len()).collect();
    for (i, rw) in r.iter().enumerate() {
        let mut cur = vec![i + 1; h.len() + 1];
        for (j, hw) in h.iter().enumerate() {
            cur[j + 1] = (prev[j] + (rw != hw) as usize).min(prev[j + 1] + 1).min(cur[j] + 1);
        }
        prev = cur;
    }
    (prev[h.len()], r.len())
}

/// A PCM16 WAV as written by `audio::wav`: samples and channel count.
fn read_wav(bytes: &[u8]) -> Result<(Vec<u8>, usize)> {
    if bytes.len() < 44 || &bytes[..4] != b"RIFF" {
        bail!("not a WAV file");
    }
    let channels = u16::from_le_bytes([bytes[22], bytes[23]]) as usize;
    let data = bytes.windows(4).position(|w| w == b"data").ok_or_else(|| anyhow!("no data in the WAV"))? + 8;
    Ok((bytes[data..].to_vec(), channels))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_word_errors_in_both_languages() {
        assert_eq!(word_errors("小土豆，今天外面冷不冷？", "小土豆今天外面冷不冷"), (0, 10));
        assert_eq!(word_errors("小土豆，今天外面冷不冷？", "晓土豆，今天外面冷吗"), (3, 10));
        assert_eq!(word_errors("Let's go", "Let’s go"), (0, 2));
        assert_eq!(word_errors("Can you remind me to call grandma tonight?", "can you remind me to call grandma tonight"), (0, 8));
        assert_eq!(word_errors("Let's take the kids to the park.", "Let's take kids to a park"), (2, 7));
        assert_eq!(word_errors("明天", ""), (2, 2));
    }

    #[test]
    fn the_script_has_a_wake_line_per_station() {
        for s in SCRIPT {
            assert!(s.lines.iter().any(|l| has_wake(l)), "{}", s.name);
        }
    }

    #[test]
    fn measures_a_take() {
        let channels = 5;
        // 1.5 s of faint noise, then a loud tone on the mics, silence on the loopback.
        let mut pcm = Vec::new();
        for j in 0..MIC_RATE * 3 {
            let v: i16 = if j < MIC_RATE * 3 / 2 { if j % 2 == 0 { 30 } else { -30 } } else { ((j as f64 * 0.2).sin() * 8000.0) as i16 };
            for c in 0..channels {
                pcm.extend_from_slice(&(if c < 4 { v } else { 0 }).to_le_bytes());
            }
        }
        let t = measure(&Channels::split(&pcm, channels, &Layout::assumed(channels)), channels, Layout::assumed(channels), WAIT);
        assert!((t.seconds - 3.0).abs() < 1e-9);
        assert!(t.noise_db < -55.0 && t.speech_db > -16.0, "{t:?}");
        assert!(!t.clipped);
    }
}
