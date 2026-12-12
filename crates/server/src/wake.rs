//! "Hey Jarvis": openWakeWord's pretrained model, its streaming pipeline ported from
//! openwakeword/utils.py (AudioFeatures._streaming_features) and model.py (predict).
//!
//! Every 80 ms of audio: a mel spectrogram over the last 1760 samples (scaled x/10 + 2),
//! then a 96-dim embedding of the last 76 mel frames, then the wake model over the last
//! 16 embeddings. Models: github.com/dscripka/openWakeWord releases v0.5.1 (.onnx).

use std::collections::VecDeque;
use std::path::Path;

use std::sync::OnceLock;

use anyhow::{Context, Result, anyhow};
use ort::session::Session;
use ort::value::Tensor;

pub const CHUNK: usize = 1280; // 80 ms at 16 kHz
const MEL_CONTEXT: usize = 160 * 3;
const MEL_WINDOW: usize = 76;
const MEL_BINS: usize = 32;
const EMBEDDINGS: usize = 16;
const EMBEDDING_DIM: usize = 96;
const WARMUP: usize = 5; // openWakeWord zeroes its first 5 predictions
const COOLDOWN: usize = 25; // 2 s: one phrase fires once

pub struct Wake {
    label: &'static str,
    mel_model: Session,
    embed_model: Session,
    wake_model: Session,
    threshold: f32,
    pending: Vec<i16>,
    raw: VecDeque<i16>,
    mel: VecDeque<[f32; MEL_BINS]>,
    embeddings: VecDeque<Vec<f32>>,
    predictions: usize,
    cooldown: usize,
}

fn load(path: &Path) -> Result<Session> {
    static ENV: OnceLock<ort::environment::Environment> = OnceLock::new();
    let env = match ENV.get() {
        Some(e) => e,
        None => {
            let e = ort::init().build().map_err(|e| anyhow!("onnxruntime: {e}"))?;
            ENV.get_or_init(|| e)
        }
    };
    let ort_err = |e: ort::Error<_>| anyhow!("{e}");
    Session::builder(env)
        .map_err(ort_err)?
        .with_intra_threads(1)
        .map_err(|e| anyhow!("{e}"))?
        .commit_from_file(path)
        .map_err(|e| anyhow!("{e}"))
        .with_context(|| format!("loading {}", path.display()))
}

impl Wake {
    pub fn new(models: &Path, threshold: f32, label: &'static str) -> Result<Self> {
        Ok(Wake {
            label,
            mel_model: load(&models.join("melspectrogram.onnx"))?,
            embed_model: load(&models.join("embedding_model.onnx"))?,
            wake_model: load(&models.join("hey_jarvis_v0.1.onnx"))?,
            threshold,
            pending: Vec::new(),
            raw: VecDeque::new(),
            mel: std::iter::repeat_n([1.0; MEL_BINS], MEL_WINDOW).collect(),
            embeddings: VecDeque::new(),
            predictions: 0,
            cooldown: 0,
        })
    }

    pub fn set_threshold(&mut self, threshold: f32) {
        self.threshold = threshold;
    }

    /// Feeds 16 kHz audio; true when "hey jarvis" was just said.
    pub fn feed(&mut self, pcm: &[i16]) -> Result<bool> {
        self.pending.extend_from_slice(pcm);
        let mut fired = false;
        while self.pending.len() >= CHUNK {
            let chunk: Vec<i16> = self.pending.drain(..CHUNK).collect();
            let score = self.step(&chunk)?;
            self.predictions += 1;
            if self.cooldown > 0 {
                self.cooldown -= 1;
            } else if self.predictions > WARMUP && score >= 0.2 && score < self.threshold {
                tracing::info!(score, path = self.label, "wake word near miss");
            } else if self.predictions > WARMUP && score >= self.threshold {
                tracing::info!(score, path = self.label, "wake word");
                fired = true;
                self.cooldown = COOLDOWN;
            }
        }
        Ok(fired)
    }

    fn step(&mut self, chunk: &[i16]) -> Result<f32> {
        self.raw.extend(chunk);
        let keep = CHUNK + MEL_CONTEXT;
        while self.raw.len() > keep {
            self.raw.pop_front();
        }
        // The melspectrogram model takes raw int16 values as float32, unscaled.
        let audio: Vec<f32> = self.raw.iter().map(|&s| s as f32).collect();
        let n = audio.len();
        let out = self.mel_model.run(ort::inputs![Tensor::from_array(([1usize, n], audio))?])?;
        let (_, mel) = out[0].try_extract_tensor::<f32>()?;
        for frame in mel.as_chunks::<MEL_BINS>().0 {
            let mut row = [0f32; MEL_BINS];
            for (r, v) in row.iter_mut().zip(frame) {
                *r = v / 10.0 + 2.0;
            }
            self.mel.push_back(row);
        }
        drop(out);
        while self.mel.len() > MEL_WINDOW {
            self.mel.pop_front();
        }

        let window: Vec<f32> = self.mel.iter().flatten().copied().collect();
        let out = self.embed_model.run(ort::inputs![Tensor::from_array(([1usize, MEL_WINDOW, MEL_BINS, 1], window))?])?;
        let (_, emb) = out[0].try_extract_tensor::<f32>()?;
        self.embeddings.push_back(emb[..EMBEDDING_DIM].to_vec());
        drop(out);
        while self.embeddings.len() > EMBEDDINGS {
            self.embeddings.pop_front();
        }
        if self.embeddings.len() < EMBEDDINGS {
            return Ok(0.0);
        }

        let features: Vec<f32> = self.embeddings.iter().flatten().copied().collect();
        let out = self.wake_model.run(ort::inputs![Tensor::from_array(([1usize, EMBEDDINGS, EMBEDDING_DIM], features))?])?;
        let (_, score) = out[0].try_extract_tensor::<f32>()?;
        Ok(score[0])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Needs the models in ../../models (CI downloads them). The clip is macOS `say`;
    /// WAKE_WAV overrides it with any 16 kHz mono WAV.
    #[test]
    #[ignore]
    fn hears_hey_jarvis() {
        let models = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../models");
        let wav =
            std::fs::read(std::env::var("WAKE_WAV").unwrap_or(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/hey_jarvis.wav").into()))
                .unwrap();
        let data = wav.windows(4).position(|w| w == b"data").unwrap() + 8;
        let mut pcm: Vec<i16> = vec![0; 16000];
        pcm.extend(wav[data..].as_chunks::<2>().0.iter().map(|b| i16::from_le_bytes(*b)));
        pcm.extend(vec![0; 16000]);
        let mut w = Wake::new(&models, 0.5, "test").unwrap();
        let mut best = 0f32;
        for c in pcm.chunks(CHUNK) {
            if c.len() == CHUNK {
                best = best.max(w.step(c).unwrap());
            }
        }
        println!("best score {best}");
        assert!(best > 0.5);

        let mut quiet = Wake::new(&models, 0.5, "test").unwrap();
        let noise: Vec<i16> = (0..16000 * 3).map(|i| ((i * 7919 % 2000) as i16) - 1000).collect();
        assert!(!quiet.feed(&noise).unwrap());
    }
}

#[cfg(test)]
mod frontend_tests {
    use super::*;
    use crate::audio::Frontend;

    /// How much the echo canceller's processing costs the wake score (WAKE_WAV as above).
    #[test]
    #[ignore]
    fn score_after_frontend() {
        let models = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../models");
        let wav =
            std::fs::read(std::env::var("WAKE_WAV").unwrap_or(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/hey_jarvis.wav").into()))
                .unwrap();
        let data = wav.windows(4).position(|w| w == b"data").unwrap() + 8;
        let mut pcm: Vec<i16> = vec![0; 32000];
        pcm.extend(wav[data..].as_chunks::<2>().0.iter().map(|b| i16::from_le_bytes(*b)));
        pcm.extend(vec![0; 16000]);
        let mut front = Frontend::new();
        let mut w = Wake::new(&models, 0.5, "test").unwrap();
        let mut best = 0f32;
        let mut clean = Vec::new();
        for c in pcm.chunks(1600) {
            let stereo: Vec<u8> = c.iter().flat_map(|s| [s.to_le_bytes(), [0, 0]]).flatten().collect();
            clean.extend(front.process(&stereo));
        }
        for c in clean.chunks(CHUNK) {
            if c.len() == CHUNK {
                best = best.max(w.step(c).unwrap());
            }
        }
        println!("after frontend: best score {best}");
        assert!(best > 0.5);
    }
}
