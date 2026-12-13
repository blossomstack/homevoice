//! Offline evaluation of wake-word setups on real and generated recordings.
//!
//!   POTATO_DATA=~/works/data/potato cargo test --release -p homevoice-server \
//!     --bin homevoice-server -- --ignored wake_eval --nocapture
//!
//! The data dir is a copy of the server's data (voicetests/, missed/, audio/,
//! utterances.json from the utterances table) plus syn/ (dry TTS clips: pos-*.wav say the
//! wake phrase, neg-*.wav sound-alikes) and models/ (sherpa-onnx KWS releases).

use std::path::{Path, PathBuf};

use rustfft::FftPlanner;
use rustfft::num_complex::Complex;
use sherpa_onnx::{KeywordSpotter, KeywordSpotterConfig};

use crate::audio::{Channels, Frontend, Layout, MIC_RATE};

pub struct Clip {
    pub name: String,
    pub set: &'static str,
    pub positive: bool,
    pub pcm: Vec<i16>,
}

fn data() -> PathBuf {
    PathBuf::from(std::env::var("POTATO_DATA").expect("POTATO_DATA").replace('~', &std::env::var("HOME").unwrap()))
}

pub fn read_wav(path: &Path) -> (Vec<i16>, usize) {
    let b = std::fs::read(path).unwrap();
    let ch = u16::from_le_bytes([b[22], b[23]]) as usize;
    let at = b.windows(4).position(|w| w == b"data").unwrap() + 8;
    (b[at..].as_chunks::<2>().0.iter().map(|x| i16::from_le_bytes(*x)).collect(), ch)
}

fn has_wake(text: &str) -> bool {
    crate::session::has_wake_phrase(text)
}

/// A deterministic generator, so every run mixes the same noise.
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> f64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (self.0 >> 11) as f64 / (1u64 << 53) as f64
    }
    fn gauss(&mut self) -> f64 {
        let (u, v) = (self.next().max(1e-12), self.next());
        (-2.0 * u.ln()).sqrt() * (2.0 * std::f64::consts::PI * v).cos()
    }
}

fn rms(x: &[f64]) -> f64 {
    (x.iter().map(|v| v * v).sum::<f64>() / x.len().max(1) as f64).sqrt()
}

/// A room: exponentially decaying noise tail after the direct sound (RT60 in seconds).
fn reverb(x: &[f64], rt60: f64, rng: &mut Rng) -> Vec<f64> {
    let taps = (rt60 * MIC_RATE as f64) as usize;
    let mut h: Vec<f64> = (0..taps).map(|n| rng.gauss() * 0.12 * (-6.9 * n as f64 / taps as f64).exp()).collect();
    h[0] = 1.0;
    let n = (x.len() + taps).next_power_of_two();
    let mut fft = FftPlanner::new();
    let (f, i) = (fft.plan_fft_forward(n), fft.plan_fft_inverse(n));
    let pad = |v: &[f64]| -> Vec<Complex<f64>> { (0..n).map(|k| Complex::new(*v.get(k).unwrap_or(&0.0), 0.0)).collect() };
    let (mut a, mut b) = (pad(x), pad(&h));
    f.process(&mut a);
    f.process(&mut b);
    let mut c: Vec<Complex<f64>> = a.iter().zip(&b).map(|(p, q)| p * q).collect();
    i.process(&mut c);
    let y: Vec<f64> = c[..x.len() + taps / 2].iter().map(|v| v.re / n as f64).collect();
    let k = rms(x) / rms(&y).max(1e-9);
    y.iter().map(|v| v * k).collect()
}

/// Speech at `level_db` dBFS over room noise at `snr_db` below it, in a room.
fn mix_into_room(speech: &[i16], noise: &[i16], level_db: f64, snr_db: f64, rt60: f64, rng: &mut Rng) -> Vec<i16> {
    let lead = MIC_RATE; // a second of room before the speech
    let s: Vec<f64> = speech.iter().map(|&v| v as f64).collect();
    let wet = reverb(&s, rt60, rng);
    let speech_gain = 32768.0 * 10f64.powf(level_db / 20.0) / rms(&s).max(1e-9);
    let len = lead + wet.len() + MIC_RATE / 2;
    let start = (rng.next() * (noise.len().saturating_sub(len)) as f64) as usize;
    let nz: Vec<f64> = (0..len).map(|j| noise[(start + j) % noise.len()] as f64).collect();
    let noise_gain = 32768.0 * 10f64.powf((level_db - snr_db) / 20.0) / rms(&nz).max(1e-9);
    (0..len)
        .map(|j| {
            let sp = if j >= lead && j - lead < wet.len() { wet[j - lead] * speech_gain } else { 0.0 };
            (sp + nz[j] * noise_gain).round().clamp(-32768.0, 32767.0) as i16
        })
        .collect()
}

/// Every recording, labeled.
pub fn clips() -> Vec<Clip> {
    let d = data();
    let mut out = Vec::new();

    // The day's transcript: the cleaned audio Potato listened to, labeled by its text.
    let utts: serde_json::Value = serde_json::from_slice(&std::fs::read(d.join("utterances.json")).unwrap()).unwrap();
    for u in utts.as_array().unwrap() {
        let (Some(text), Some(audio)) = (u["text"].as_str(), u["audio"].as_str()) else { continue };
        if u["who"] != "room" {
            continue;
        }
        let Ok(bytes) = std::fs::read(d.join(audio)) else { continue };
        let Ok(pcm) = crate::archive::decode_ogg_opus(&bytes) else { continue };
        let positive = has_wake(text);
        out.push(Clip { name: format!("{audio} {text}"), set: if positive { "real+" } else { "real-" }, positive, pcm });
    }

    // Missed wakes (old false wakes, TV, kids): long negatives, raw mic mix and cleaned.
    let mut noise: Vec<i16> = Vec::new();
    let mut files: Vec<_> = std::fs::read_dir(d.join("missed")).unwrap().flatten().map(|e| e.path()).collect();
    files.sort();
    for f in files {
        let name = f.file_name().unwrap().to_string_lossy().to_string();
        let (pcm, ch) = read_wav(&f);
        let mono: Vec<i16> = if ch == 1 {
            pcm
        } else {
            Channels::split(&pcm.iter().flat_map(|s| s.to_le_bytes()).collect::<Vec<_>>(), ch, &Layout::assumed(ch)).mix()
        };
        if name.ends_with("-raw.wav") {
            noise.extend(&mono);
        }
        out.push(Clip { name, set: "missed-", positive: false, pcm: mono });
    }

    // The voice test: what was read, through the live paths.
    if let Ok(dir) = std::fs::read_dir(d.join("voicetests")) {
        for t in dir.flatten() {
            let test: serde_json::Value = serde_json::from_slice(&std::fs::read(t.path().join("test.json")).unwrap()).unwrap();
            for line in test["lines"].as_array().unwrap() {
                let n = line["n"].as_u64().unwrap();
                let path = t.path().join(format!("take-{n}.wav"));
                if !path.exists() {
                    continue;
                }
                let (pcm, ch) = read_wav(&path);
                let bytes: Vec<u8> = pcm.iter().flat_map(|s| s.to_le_bytes()).collect();
                let c = Channels::split(&bytes, ch, &Layout::assumed(ch));
                let mix = c.mix();
                let text = line["text"].as_str().unwrap();
                let positive = has_wake(text);
                let set = if positive { "test+" } else { "test-" };
                let station = line["station"].as_str().unwrap();
                out.push(Clip { name: format!("raw {station}: {text}"), set, positive, pcm: mix.clone() });
                out.push(Clip { name: format!("clean {station}: {text}"), set, positive, pcm: Frontend::new().process(&mix, &c.loopback) });
            }
        }
    }

    // Generated: many voices, near and far, in the room's own noise.
    let mut rng = Rng(7);
    let mut files: Vec<_> = std::fs::read_dir(d.join("syn")).unwrap().flatten().map(|e| e.path()).collect();
    files.sort();
    for f in files {
        let name = f.file_name().unwrap().to_string_lossy().to_string();
        let positive = name.starts_with("pos-");
        let (pcm, _) = read_wav(&f);
        for (cond, level, snr, rt60) in [("near", -30.0, 20.0, 0.3), ("far", -42.0, 8.0, 0.5)] {
            let set = match (positive, cond) {
                (true, "near") => "syn+near",
                (true, _) => "syn+far",
                (false, _) => "syn-",
            };
            out.push(Clip { name: format!("{cond} {name}"), set, positive, pcm: mix_into_room(&pcm, &noise, level, snr, rt60, &mut rng) });
        }
    }
    out
}

pub struct Model {
    pub name: &'static str,
    pub dir: &'static str,
    pub encoder: &'static str,
    pub decoder: &'static str,
    pub joiner: &'static str,
}

pub fn spotter(m: &Model, keywords: &str) -> KeywordSpotter {
    let dir = data().join("models").join(m.dir);
    let file = |f: &str| Some(dir.join(f).to_string_lossy().into_owned());
    let mut c = KeywordSpotterConfig::default();
    c.model_config.transducer.encoder = file(m.encoder);
    c.model_config.transducer.decoder = file(m.decoder);
    c.model_config.transducer.joiner = file(m.joiner);
    c.model_config.tokens = file("tokens.txt");
    c.model_config.num_threads = 1;
    c.keywords_buf = Some(keywords.to_string());
    KeywordSpotter::create(&c).expect("model")
}

/// How many times `keywords` fire on `pcm` (one fire per 2 s), after `gain`.
pub fn fires(kws: &KeywordSpotter, keywords: &str, pcm: &[i16], gain: f32) -> Vec<usize> {
    let stream = kws.create_stream_with_keywords(keywords);
    let mut at = Vec::new();
    let mut cooldown = 0usize;
    let tail = vec![0i16; MIC_RATE];
    for (i, c) in pcm.chunks(MIC_RATE / 10).chain(tail.chunks(MIC_RATE / 10)).enumerate() {
        let samples: Vec<f32> = c.iter().map(|&s| (s as f32 * gain / 32768.0).clamp(-1.0, 1.0)).collect();
        stream.accept_waveform(MIC_RATE as i32, &samples);
        cooldown = cooldown.saturating_sub(1);
        while kws.is_ready(&stream) {
            kws.decode(&stream);
            if let Some(r) = kws.get_result(&stream)
                && !r.keyword.is_empty()
            {
                kws.reset(&stream);
                if cooldown == 0 {
                    at.push(i * MIC_RATE / 10);
                    cooldown = 20;
                }
            }
        }
    }
    at
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    const MODELS: &[Model] = &[
        Model {
            name: "zh-en int8 (live)",
            dir: "sherpa-onnx-kws-zipformer-zh-en-3M-2025-12-20",
            encoder: "encoder-epoch-13-avg-2-chunk-16-left-64.int8.onnx",
            decoder: "decoder-epoch-13-avg-2-chunk-16-left-64.onnx",
            joiner: "joiner-epoch-13-avg-2-chunk-16-left-64.int8.onnx",
        },
        Model {
            name: "zh-en fp32",
            dir: "sherpa-onnx-kws-zipformer-zh-en-3M-2025-12-20",
            encoder: "encoder-epoch-13-avg-2-chunk-16-left-64.onnx",
            decoder: "decoder-epoch-13-avg-2-chunk-16-left-64.onnx",
            joiner: "joiner-epoch-13-avg-2-chunk-16-left-64.onnx",
        },
        Model {
            name: "wenetspeech fp32",
            dir: "sherpa-onnx-kws-zipformer-wenetspeech-3.3M-2024-01-01",
            encoder: "encoder-epoch-12-avg-2-chunk-16-left-64.onnx",
            decoder: "decoder-epoch-12-avg-2-chunk-16-left-64.onnx",
            joiner: "joiner-epoch-12-avg-2-chunk-16-left-64.onnx",
        },
    ];

    /// Runs every config over every clip, in parallel; prints a table.
    #[test]
    #[ignore]
    fn wake_eval() {
        if std::env::var_os("POTATO_DATA").is_none() {
            return eprintln!("POTATO_DATA not set: skipped");
        }
        let clips = clips();
        let mut sets: BTreeMap<&str, (usize, f64)> = BTreeMap::new();
        for c in &clips {
            let e = sets.entry(c.set).or_default();
            e.0 += 1;
            e.1 += c.pcm.len() as f64 / MIC_RATE as f64;
        }
        for (s, (n, secs)) in &sets {
            println!("{s:10} {n:4} clips {:6.1} min", secs / 60.0);
        }
        let variants = std::env::var("KW").unwrap_or_else(|_| "base".into());
        let phrases: Vec<&str> = match variants.as_str() {
            "tones" => vec!["x iǎo t ǔ d òu", "x iáo t ǔ d òu", "x iāo t ǔ d òu", "x iào t ǔ d òu"],
            _ => vec!["x iǎo t ǔ d òu"],
        };
        let thresholds: Vec<f32> =
            std::env::var("THR").unwrap_or_else(|_| "0.1,0.15,0.2,0.25,0.3,0.35".into()).split(',').map(|t| t.parse().unwrap()).collect();
        let boosts: Vec<f32> = std::env::var("BOOST").unwrap_or_else(|_| "1.0".into()).split(',').map(|t| t.parse().unwrap()).collect();
        let gains: Vec<f32> = std::env::var("GAIN").unwrap_or_else(|_| "1".into()).split(',').map(|t| t.parse().unwrap()).collect();
        let models: Vec<&Model> = MODELS.iter().filter(|m| std::env::var("MODEL").map_or(true, |f| m.name.contains(&f))).collect();
        let set_names: Vec<&str> = sets.keys().copied().collect();
        println!(
            "\n{:18} {:>4} {:>4} {:>4} {}  | false wakes per hour of real audio",
            "model",
            "thr",
            "boost",
            "gain",
            set_names.iter().map(|s| format!("{s:>9}")).collect::<String>()
        );
        for m in &models {
            for &boost in &boosts {
                for &gain in &gains {
                    for &thr in &thresholds {
                        let keywords: String = phrases.iter().map(|p| format!("{p} :{boost} #{thr} @小土豆\n")).collect();
                        let chunks: Vec<&[Clip]> = clips.chunks(clips.len().div_ceil(10)).collect();
                        let results: Vec<(usize, usize)> = std::thread::scope(|s| {
                            let handles: Vec<_> = chunks
                                .iter()
                                .map(|part| {
                                    let keywords = keywords.clone();
                                    s.spawn(move || {
                                        let kws = spotter(m, &keywords);
                                        part.iter().map(|c| (fires(&kws, &keywords, &c.pcm, gain).len(), 0)).collect::<Vec<_>>()
                                    })
                                })
                                .collect();
                            handles.into_iter().flat_map(|h| h.join().unwrap()).collect()
                        });
                        let mut row = String::new();
                        let (mut fa, mut hours) = (0usize, 0f64);
                        for s in &set_names {
                            let idx: Vec<usize> = (0..clips.len()).filter(|&i| clips[i].set == *s).collect();
                            if clips[idx[0]].positive {
                                let hit = idx.iter().filter(|&&i| results[i].0 > 0).count();
                                row.push_str(&format!("{:>9}", format!("{}/{}", hit, idx.len())));
                            } else {
                                let f: usize = idx.iter().map(|&i| results[i].0).sum();
                                row.push_str(&format!("{:>9}", format!("{f} fw")));
                                if !s.starts_with("syn") {
                                    fa += f;
                                    hours += idx.iter().map(|&i| clips[i].pcm.len()).sum::<usize>() as f64 / MIC_RATE as f64 / 3600.0;
                                }
                            }
                        }
                        println!("{:18} {thr:>4} {boost:>4} {gain:>4} {row}  | {:.1}/h", m.name, fa as f64 / hours.max(1e-9));
                        if std::env::var("SHOW").is_ok() {
                            for (i, c) in clips.iter().enumerate() {
                                if (c.positive && results[i].0 == 0) || (!c.positive && results[i].0 > 0) {
                                    println!("    {} {}: {}", if c.positive { "MISS" } else { "FALSE" }, c.set, c.name);
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod sanity {
    use super::*;

    /// The model's own example recordings and keywords, then our dry TTS clips.
    #[test]
    #[ignore]
    fn wake_sanity() {
        if std::env::var_os("POTATO_DATA").is_none() {
            return eprintln!("POTATO_DATA not set: skipped");
        }
        let m = &tests_models::LIVE;
        let dir = data().join("models").join(m.dir).join("test_wavs");
        let keywords: String = std::fs::read_to_string(dir.join("keywords.txt"))
            .unwrap()
            .lines()
            .filter(|l| !l.contains("AH") && !l.contains("AY"))
            .map(|l| format!("{l}\n"))
            .collect();
        let kws = spotter(m, &keywords);
        for i in 0..7 {
            let (pcm, _) = read_wav(&dir.join(format!("zh_{i}.wav")));
            let stream = kws.create_stream_with_keywords(&keywords);
            let mut found = Vec::new();
            let tail = vec![0i16; MIC_RATE];
            for c in pcm.chunks(1600).chain(tail.chunks(1600)) {
                stream.accept_waveform(16000, &c.iter().map(|&s| s as f32 / 32768.0).collect::<Vec<_>>());
                while kws.is_ready(&stream) {
                    kws.decode(&stream);
                    if let Some(r) = kws.get_result(&stream)
                        && !r.keyword.is_empty()
                    {
                        found.push(r.keyword.clone());
                        kws.reset(&stream);
                    }
                }
            }
            println!("zh_{i}: {found:?}");
        }
        let wake = "x iǎo t ǔ d òu @小土豆\n";
        let kws = spotter(m, wake);
        let mut files: Vec<_> = std::fs::read_dir(data().join("syn"))
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.file_name().unwrap().to_string_lossy().starts_with("pos-"))
            .collect();
        files.sort();
        let mut hit = 0;
        for f in &files {
            let (pcm, _) = read_wav(f);
            let mut padded = vec![0i16; MIC_RATE / 2];
            padded.extend(&pcm);
            if !fires(&kws, wake, &padded, 1.0).is_empty() {
                hit += 1
            } else {
                print!("{} ", f.file_name().unwrap().to_string_lossy());
            }
        }
        println!("\ndry TTS: {hit}/{}", files.len());
    }
}

#[cfg(test)]
mod tests_models {
    pub const LIVE: super::Model = super::Model {
        name: "zh-en int8 (live)",
        dir: "sherpa-onnx-kws-zipformer-zh-en-3M-2025-12-20",
        encoder: "encoder-epoch-13-avg-2-chunk-16-left-64.int8.onnx",
        decoder: "decoder-epoch-13-avg-2-chunk-16-left-64.onnx",
        joiner: "joiner-epoch-13-avg-2-chunk-16-left-64.int8.onnx",
    };
}

#[cfg(test)]
pub mod asr {
    use super::*;
    use std::collections::BTreeMap;

    /// What a failed call returns: counted and reported, never taken as "nothing heard".
    pub const ERROR: &str = "<recognizer error>";

    /// One clip through the recognizer, with an optional context (words to expect).
    pub async fn transcribe_with(http: &reqwest::Client, base: &str, pcm: &[i16], context: Option<&str>) -> String {
        use base64::Engine;
        let bytes: Vec<u8> = pcm.iter().flat_map(|s| s.to_le_bytes()).collect();
        let audio = base64::engine::general_purpose::STANDARD.encode(crate::audio::wav(&bytes, MIC_RATE as u32, 1));
        let mut messages = Vec::new();
        if let Some(c) = context {
            messages.push(serde_json::json!({"role": "system", "content": c}));
        }
        messages.push(
            serde_json::json!({"role": "user", "content": [{"type": "input_audio", "input_audio": {"data": audio, "format": "wav"}}]}),
        );
        let body = serde_json::json!({"messages": messages, "temperature": 0});
        let Ok(r) = http.post(format!("{base}/v1/chat/completions")).json(&body).send().await else { return ERROR.into() };
        let v: serde_json::Value = r.json().await.unwrap_or_default();
        let Some(raw) = v["choices"][0]["message"]["content"].as_str() else { return ERROR.into() };
        raw.rsplit("<asr_text>").next().unwrap_or_default().trim().to_string()
    }

    /// The homelab recognizer as the wake detector: text contains 小土豆 (or a
    /// sound-alike spelling the transcript wake already accepts). ASR=<base url>.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn asr_eval() {
        if std::env::var_os("POTATO_DATA").is_none() {
            return eprintln!("POTATO_DATA not set: skipped");
        }
        let base = std::env::var("ASR").unwrap_or_else(|_| "http://127.0.0.1:18080".into());
        let http = reqwest::Client::new();
        let only = std::env::var("SETS").unwrap_or_default();
        let clips: Vec<Clip> = clips()
            .into_iter()
            .filter(|c| if only.is_empty() { !c.set.starts_with("real") } else { only.split(',').any(|s| c.set.starts_with(s)) })
            .collect();
        let mut by_set: BTreeMap<&str, (usize, usize, f64)> = BTreeMap::new();
        let mut errors = 0;
        let mut times = Vec::new();
        for c in &clips {
            let t = std::time::Instant::now();
            let text = transcribe_with(&http, &base, &c.pcm, std::env::var("CONTEXT").ok().as_deref()).await;
            let secs = t.elapsed().as_secs_f64();
            errors += (text == ERROR) as usize;
            times.push((c.pcm.len() as f64 / MIC_RATE as f64, secs));
            let woke = has_wake(&text);
            let e = by_set.entry(c.set).or_default();
            e.0 += 1;
            e.1 += woke as usize;
            e.2 += secs;
            if woke != c.positive && std::env::var("SHOW").is_ok() {
                println!("    {} {}: {} → {text}", if c.positive { "MISS" } else { "FALSE" }, c.set, c.name);
            }
        }
        for (s, (n, w, secs)) in &by_set {
            println!("{s:10} woke {w}/{n}   {:.2} s per clip", secs / *n as f64);
        }
        if errors > 0 {
            println!("RECOGNIZER ERRORS: {errors} of {} calls failed; these results are not valid", clips.len());
        }
        let short: Vec<f64> = times.iter().filter(|(d, _)| *d < 5.0).map(|(_, s)| *s).collect();
        println!("clips under 5 s: mean {:.2} s to transcribe", short.iter().sum::<f64>() / short.len().max(1) as f64);
    }
}

#[cfg(test)]
mod echo {
    use super::*;

    /// Talking over Potato: a voice test line (all channels) overlaid on Potato talking
    /// (echo-only.wav, all channels) at a few volumes, with 3 s of echo first so the echo
    /// canceller has converged, as it has live. Scored by the keyword model and the
    /// recognizer. ECHO_DB = Potato's level at the mics, dBFS (several, comma separated).
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn echo_eval() {
        if std::env::var_os("POTATO_DATA").is_none() {
            return eprintln!("POTATO_DATA not set: skipped");
        }
        let d = data();
        let (echo, ech) = read_wav(&d.join("echo-only.wav"));
        let eb: Vec<u8> = echo.iter().flat_map(|s| s.to_le_bytes()).collect();
        let e = Channels::split(&eb, ech, &Layout::assumed(ech));
        // The speech part of the echo recording.
        let (from, to) = (5 * MIC_RATE, 18 * MIC_RATE);
        let e_level = rms(&e.mics[0][from..to].iter().map(|&v| v as f64).collect::<Vec<_>>());
        let test = std::fs::read_dir(d.join("voicetests")).unwrap().flatten().next().unwrap().path();
        let meta: serde_json::Value = serde_json::from_slice(&std::fs::read(test.join("test.json")).unwrap()).unwrap();
        let base = std::env::var("ASR").unwrap_or_else(|_| "http://127.0.0.1:18080".into());
        let http = reqwest::Client::new();
        let kws_words = "x iǎo t ǔ d òu @小土豆\n";
        let kws = spotter(&tests_models::LIVE, kws_words);
        let levels: Vec<f64> =
            std::env::var("ECHO_DB").unwrap_or_else(|_| "-22,-32,-40".into()).split(',').map(|v| v.parse().unwrap()).collect();
        for echo_db in levels {
            let g = 32768.0 * 10f64.powf(echo_db / 20.0) / e_level;
            println!("\nPotato at {echo_db} dBFS at the mics");
            for n in [0usize, 2, 5, 3, 6] {
                let line = &meta["lines"][n];
                let (pcm, ch) = read_wav(&test.join(format!("take-{n}.wav")));
                let sb: Vec<u8> = pcm.iter().flat_map(|s| s.to_le_bytes()).collect();
                let s = Channels::split(&sb, ch, &Layout::assumed(ch));
                let speech_from = (1.5 * MIC_RATE as f64) as usize;
                let warm = 3 * MIC_RATE;
                let len = warm + s.mics[0].len() - speech_from;
                let mics: Vec<Vec<i16>> = (0..4)
                    .map(|m| {
                        (0..len)
                            .map(|j| {
                                let ec = e.mics[m][from + j % (to - from)] as f64 * g;
                                let sp = if j >= warm { s.mics[m][speech_from + j - warm] as f64 } else { 0.0 };
                                (ec + sp).clamp(-32768.0, 32767.0) as i16
                            })
                            .collect()
                    })
                    .collect();
                let loopback: Vec<i16> =
                    (0..len).map(|j| (e.loopback[from + j % (to - from)] as f64 * g).clamp(-32768.0, 32767.0) as i16).collect();
                let mix = crate::beam::mix(&mics);
                let noise = MIC_RATE / 4..warm - MIC_RATE / 4; // echo alone: the beam learns where it comes from
                let variants: Vec<(&str, Vec<i16>)> = vec![
                    ("mix", mix.clone()),
                    ("live", Frontend::new().process(&mix, &loopback)),
                    ("echo", Frontend::echo_only().process(&mix, &loopback)),
                    ("beam_live", Frontend::new().process(&crate::beam::mvdr(&mics, noise.clone()), &loopback)),
                    ("beam_echo", Frontend::echo_only().process(&crate::beam::mvdr(&mics, noise), &loopback)),
                ];
                println!("  {}", line["text"].as_str().unwrap());
                for (name, out) in variants {
                    let tail = &out[warm.min(out.len())..];
                    let woke =
                        !fires(&kws, kws_words, &out, 1.0).iter().filter(|&&at| at >= warm - MIC_RATE / 2).collect::<Vec<_>>().is_empty();
                    let text = asr::transcribe_with(&http, &base, tail, None).await;
                    let lvl = 20.0 * (rms(&tail.iter().map(|&v| v as f64).collect::<Vec<_>>()) / 32768.0).max(1e-6).log10();
                    println!(
                        "    {name:10} {lvl:6.1} dBFS  kws {}  asr {}  {text}",
                        if woke { "WOKE" } else { "  - " },
                        if has_wake(&text) { "WAKE" } else { "  - " }
                    );
                }
            }
        }
    }
}

#[cfg(test)]
mod two_pass {
    use super::*;

    use crate::session::two_pass_wake;

    #[test]
    fn keeps_misheard_names_and_drops_invented_ones() {
        assert!(two_pass_wake("都现在几点了？", "小土豆，现在几点了？"));
        assert!(two_pass_wake("徐州现在几点了？", "小土豆，现在几点了？"));
        assert!(two_pass_wake("小朋友，帮我定个十分钟的闹钟。", "小土豆，帮我定个十分钟的闹钟。"));
        assert!(two_pass_wake("小土豆。", ""));
        assert!(!two_pass_wake("嗯。", "小土豆。"));
        assert!(!two_pass_wake("手机，你看。", "小土豆，你看。"));
        assert!(!two_pass_wake("对，学习的。", "对，小土豆。"));
        assert!(!two_pass_wake("都比较新。", "小土豆，你看。"));
        assert!(!two_pass_wake("你看，你下面有两个呀。", "你看，你小土豆是哪个呀？"));
        assert!(!two_pass_wake("我但是我最想去当个导游。", "小土豆，我今天就发多少钱一根？"));
    }

    /// Both passes on every clip; prints the rule's hits and false wakes by set.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn two_pass_eval() {
        if std::env::var_os("POTATO_DATA").is_none() {
            return eprintln!("POTATO_DATA not set: skipped");
        }
        use std::collections::BTreeMap;
        let base = std::env::var("ASR").unwrap_or_else(|_| "http://127.0.0.1:18080".into());
        let http = reqwest::Client::new();
        let clips = clips();
        let mut by_set: BTreeMap<&str, (usize, usize, usize)> = BTreeMap::new();
        let mut errors = 0;
        for c in &clips {
            let (plain, biased) =
                tokio::join!(asr::transcribe_with(&http, &base, &c.pcm, None), asr::transcribe_with(&http, &base, &c.pcm, Some("小土豆")));
            errors += (plain == asr::ERROR || biased == asr::ERROR) as usize;
            let woke = two_pass_wake(&plain, &biased);
            let e = by_set.entry(c.set).or_default();
            e.0 += 1;
            e.1 += woke as usize;
            e.2 += has_wake(&plain) as usize;
            if woke != c.positive {
                println!("    {} {}: {} | plain: {plain} | biased: {biased}", if c.positive { "MISS" } else { "FALSE" }, c.set, c.name);
            } else if woke && !has_wake(&plain) {
                println!("    RESCUED {}: {} | plain: {plain} | biased: {biased}", c.set, c.name);
            }
        }
        for (s, (n, w, p)) in &by_set {
            println!("{s:10} two-pass woke {w}/{n}   (plain alone {p}/{n})");
        }
        if errors > 0 {
            println!("RECOGNIZER ERRORS: {errors}; results not valid");
        }
    }
}

#[cfg(test)]
mod export {
    use super::*;

    /// Writes every labeled clip as a 16 kHz WAV for training: export/<set>/<n>.wav and
    /// export/labels.jsonl ({"file", "set", "positive", "name"}).
    #[test]
    #[ignore]
    fn export_clips() {
        if std::env::var_os("POTATO_DATA").is_none() {
            return eprintln!("POTATO_DATA not set: skipped");
        }
        let out = data().join("export");
        let mut labels = String::new();
        for (i, c) in clips().iter().enumerate() {
            let dir = out.join(c.set.replace('+', "_pos_").replace('-', "_neg"));
            std::fs::create_dir_all(&dir).unwrap();
            let file = dir.join(format!("{i}.wav"));
            let bytes: Vec<u8> = c.pcm.iter().flat_map(|s| s.to_le_bytes()).collect();
            std::fs::write(&file, crate::audio::wav(&bytes, MIC_RATE as u32, 1)).unwrap();
            let rel = file.strip_prefix(&out).unwrap().to_string_lossy().to_string();
            labels.push_str(&serde_json::json!({"file": rel, "set": c.set, "positive": c.positive, "name": c.name}).to_string());
            labels.push('\n');
        }
        std::fs::write(out.join("labels.jsonl"), labels).unwrap();
    }
}
