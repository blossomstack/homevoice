//! Potato's own wake-word model, trained on audio the speaker itself recorded
//! (`wakeclips/`, see archive::keep_for_training): 1.5 s of 16 kHz audio in, the logit
//! that it holds "小土豆" out. The log-mel features are inside the model, so nothing here
//! can compute them differently from training.
//!
//! It starts in shadow: it logs when it would wake, next to what actually woke Potato,
//! until it beats the two-pass transcript wake on real speech. The model is a data file
//! (`<data>/models/wake.onnx`), absent until one is trained.

use std::collections::VecDeque;
use std::path::Path;
use std::sync::Arc;

use anyhow::Result;
use tract_onnx::prelude::*;

pub const WINDOW: usize = 24_000;
/// Scored every chunk (100 ms); one would-be wake per 2 s.
const COOLDOWN: usize = 20;

type Plan = TypedRunnableModel<TypedModel>;

#[derive(Clone)]
pub struct WakeModel(Arc<Plan>);

impl WakeModel {
    pub fn load(path: &Path) -> Result<Self> {
        let plan = tract_onnx::onnx()
            .model_for_path(path)?
            .with_input_fact(0, f32::fact([1, WINDOW]).into())?
            .into_optimized()?
            .into_runnable()?;
        Ok(WakeModel(Arc::new(plan)))
    }

    /// The logit for exactly `WINDOW` samples.
    pub fn logit(&self, pcm: &[i16]) -> Result<f32> {
        let input: Tensor = tract_ndarray::Array2::from_shape_fn((1, WINDOW), |(_, i)| pcm[i] as f32 / 32768.0).into();
        let out = self.0.run(tvec!(input.into()))?;
        Ok(out[0].to_array_view::<f32>()?.iter().next().copied().unwrap_or(f32::MIN))
    }
}

/// One speaker's sliding window over the cleaned audio.
pub struct Shadow {
    model: WakeModel,
    ring: VecDeque<i16>,
    cooldown: usize,
}

impl Shadow {
    pub fn new(model: WakeModel) -> Self {
        Shadow { model, ring: VecDeque::with_capacity(WINDOW + 1600), cooldown: 0 }
    }

    /// Feeds a chunk; the probability when the model would wake now.
    pub fn feed(&mut self, pcm: &[i16], threshold: f32) -> Option<f32> {
        self.ring.extend(pcm);
        let extra = self.ring.len().saturating_sub(WINDOW);
        self.ring.drain(..extra);
        self.cooldown = self.cooldown.saturating_sub(1);
        if self.ring.len() < WINDOW || self.cooldown > 0 {
            return None;
        }
        let window: Vec<i16> = self.ring.iter().copied().collect();
        let p = match self.model.logit(&window) {
            Ok(l) => 1.0 / (1.0 + (-l).exp()),
            Err(e) => {
                tracing::warn!("wake model: {e:#}");
                return None;
            }
        };
        (p > threshold).then(|| {
            self.cooldown = COOLDOWN;
            p
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// tract gives what onnxruntime gave in training (tools/parity.py writes parity.json).
    #[test]
    #[ignore]
    fn matches_training() {
        let Some(data) = std::env::var_os("POTATO_DATA") else { return eprintln!("POTATO_DATA not set: skipped") };
        let data = std::path::PathBuf::from(data);
        let model = WakeModel::load(&data.join("train/wake-v0.onnx")).unwrap();
        let refs: serde_json::Value = serde_json::from_slice(&std::fs::read(data.join("train/parity.json")).unwrap()).unwrap();
        for r in refs.as_array().unwrap() {
            let (pcm, _) = crate::wake_eval::read_wav(&data.join("export").join(r["file"].as_str().unwrap()));
            let mut w = vec![0i16; WINDOW.saturating_sub(pcm.len())];
            w.extend(&pcm[..pcm.len().min(WINDOW)]);
            let got = model.logit(&w).unwrap();
            let want = r["logit"].as_f64().unwrap() as f32;
            println!("{}: tract {got:.4}, onnxruntime {want:.4}", r["file"]);
            assert!((got - want).abs() < 1e-2 * want.abs().max(1.0), "{got} vs {want}");
        }
        let w = vec![0i16; WINDOW];
        let t = std::time::Instant::now();
        for _ in 0..50 {
            model.logit(&w).unwrap();
        }
        println!("{:.1} ms per window", t.elapsed().as_secs_f64() * 1000.0 / 50.0);
    }
}
