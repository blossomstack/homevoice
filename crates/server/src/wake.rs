//! The wake word "小土豆": sherpa-onnx's open-vocabulary keyword spotter (zipformer
//! zh-en, 3M parameters). The phrase is written as the model's tokens (toned pinyin), so
//! no training is needed. Measured on homelab: ~3% of a core, 0.42 s after the phrase,
//! no false wakes in an hour of household speech (docs/listening.md).
//!
//! Model: k2-fsa/sherpa-onnx releases, kws-models/sherpa-onnx-kws-zipformer-zh-en-3M-2025-12-20,
//! flattened into `<models>/kws/{encoder.int8.onnx,decoder.onnx,joiner.int8.onnx,tokens.txt}`.

use std::path::Path;
use std::sync::Arc;

use anyhow::{Result, anyhow};
use sherpa_onnx::{KeywordSpotter, KeywordSpotterConfig, OnlineStream};

/// The wake phrase in the model's tokens, and what it reports when heard.
const PHRASE: &str = "x iǎo t ǔ d òu";
const LABEL: &str = "小土豆";
/// 100 ms chunks: one phrase fires once.
const COOLDOWN: usize = 20;

/// The loaded model, shared by every speaker.
pub struct Spotter(Arc<KeywordSpotter>);

impl Spotter {
    pub fn load(models: &Path) -> Result<Self> {
        let dir = models.join("kws");
        let file = |f: &str| Some(dir.join(f).to_string_lossy().into_owned());
        let mut c = KeywordSpotterConfig::default();
        c.model_config.transducer.encoder = file("encoder.int8.onnx");
        c.model_config.transducer.decoder = file("decoder.onnx");
        c.model_config.transducer.joiner = file("joiner.int8.onnx");
        c.model_config.tokens = file("tokens.txt");
        c.model_config.num_threads = 1;
        c.keywords_buf = Some(format!("{PHRASE} @{LABEL}\n"));
        let kws = KeywordSpotter::create(&c).ok_or_else(|| anyhow!("loading the keyword model from {}", dir.display()))?;
        Ok(Spotter(Arc::new(kws)))
    }
}

/// One audio path of one speaker listening for the wake phrase.
pub struct Wake {
    kws: Arc<KeywordSpotter>,
    stream: OnlineStream,
    threshold: f32,
    label: &'static str,
    cooldown: usize,
}

/// The phrase with its trigger threshold: lower wakes more easily.
fn keywords(threshold: f32) -> String {
    format!("{PHRASE} #{threshold:.2} @{LABEL}")
}

impl Wake {
    pub fn new(spotter: &Spotter, threshold: f32, label: &'static str) -> Self {
        let kws = spotter.0.clone();
        let stream = kws.create_stream_with_keywords(&keywords(threshold));
        Wake { kws, stream, threshold, label, cooldown: 0 }
    }

    /// Applies a new sensitivity (a fresh stream: the threshold is part of the phrase).
    pub fn set_threshold(&mut self, threshold: f32) {
        if (threshold - self.threshold).abs() > 1e-3 {
            self.threshold = threshold;
            self.stream = self.kws.create_stream_with_keywords(&keywords(threshold));
        }
    }

    /// Feeds 16 kHz audio; true when "小土豆" was just said.
    pub fn feed(&mut self, pcm: &[i16]) -> Result<bool> {
        let samples: Vec<f32> = pcm.iter().map(|&s| s as f32 / 32768.0).collect();
        self.stream.accept_waveform(16000, &samples);
        self.cooldown = self.cooldown.saturating_sub(1);
        let mut fired = false;
        while self.kws.is_ready(&self.stream) {
            self.kws.decode(&self.stream);
            if let Some(r) = self.kws.get_result(&self.stream)
                && !r.keyword.is_empty()
            {
                self.kws.reset(&self.stream);
                if self.cooldown == 0 {
                    tracing::info!(path = self.label, "wake word");
                    fired = true;
                    self.cooldown = COOLDOWN;
                }
            }
        }
        Ok(fired)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::Frontend;

    fn models() -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../models")
    }

    fn clip(name: &str) -> Vec<i16> {
        let wav = std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data").join(name)).unwrap();
        let data = wav.windows(4).position(|w| w == b"data").unwrap() + 8;
        let mut pcm = vec![0i16; 16000];
        pcm.extend(wav[data..].as_chunks::<2>().0.iter().map(|b| i16::from_le_bytes(*b)));
        pcm.extend(vec![0i16; 16000]);
        pcm
    }

    fn hears(pcm: &[i16], through_frontend: bool) -> bool {
        let spotter = Spotter::load(&models()).unwrap();
        let mut w = Wake::new(&spotter, 0.25, "test");
        let mut front = Frontend::new();
        let mut heard = false;
        for c in pcm.chunks(1600) {
            let audio: Vec<i16> = if through_frontend {
                let stereo: Vec<u8> = c.iter().flat_map(|s| [s.to_le_bytes(), [0, 0]]).flatten().collect();
                front.process(&stereo)
            } else {
                c.to_vec()
            };
            heard |= w.feed(&audio).unwrap();
        }
        heard
    }

    /// Needs the model in ../../models/kws (CI downloads it). The clips are macOS `say`.
    #[test]
    #[ignore]
    fn hears_xiaotudou() {
        assert!(hears(&clip("xiaotudou.wav"), false));
        assert!(hears(&clip("xiaotudou.wav"), true), "after the echo canceller too");
        assert!(hears(&clip("xiaotudou_question.wav"), true), "in one breath with a question");
    }

    #[test]
    #[ignore]
    fn ignores_near_misses() {
        for c in ["tudousi.wav", "xiaodoudou.wav", "potato.wav"] {
            assert!(!hears(&clip(c), true), "{c} woke it");
        }
    }
}
