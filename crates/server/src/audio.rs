//! Speaker audio in (echo cancellation) and sounds out (chimes).

use sonora::config::{EchoCanceller, GainController2, HighPassFilter, NoiseSuppression};
use sonora::{AudioProcessing, Config, StreamConfig};

pub const MIC_RATE: usize = 16_000;
pub const PLAY_RATE: usize = 24_000;
const FRAME: usize = MIC_RATE / 100; // WebRTC processing works on 10 ms frames

/// Cleans the speaker's mic mix with WebRTC's AEC3, noise suppression and AGC2.
///
/// The speaker sends its own output (the AC108 loopback slot) as channel 1, captured in
/// the same frame as the mics, so the echo reference is already time-aligned.
pub struct Frontend {
    apm: AudioProcessing,
}

impl Frontend {
    pub fn new() -> Self {
        let config = Config {
            high_pass_filter: Some(HighPassFilter::default()),
            echo_canceller: Some(EchoCanceller::default()),
            noise_suppression: Some(NoiseSuppression::default()),
            gain_controller2: Some(GainController2::default()),
            ..Default::default()
        };
        let mut apm = AudioProcessing::builder()
            .config(config)
            .capture_config(StreamConfig::new(MIC_RATE as u32, 1))
            .render_config(StreamConfig::new(MIC_RATE as u32, 1))
            .build();
        let _ = apm.set_stream_delay_ms(0);
        Frontend { apm }
    }

    /// PCM16 LE stereo [mics, loopback] in, cleaned mono out.
    pub fn process(&mut self, chunk: &[u8]) -> Vec<i16> {
        let samples: Vec<i16> = chunk.as_chunks::<2>().0.iter().map(|b| i16::from_le_bytes(*b)).collect();
        let frames = samples.len() / 2;
        let mut out = Vec::with_capacity(frames);
        let (mut mic, mut reference) = (vec![0i16; FRAME], vec![0i16; FRAME]);
        let mut scratch = vec![0i16; FRAME];
        let mut clean = vec![0i16; FRAME];
        for start in (0..frames - frames % FRAME).step_by(FRAME) {
            for i in 0..FRAME {
                mic[i] = samples[(start + i) * 2];
                reference[i] = samples[(start + i) * 2 + 1];
            }
            if self.apm.process_render_i16(&reference, &mut scratch).is_err() || self.apm.process_capture_i16(&mic, &mut clean).is_err() {
                clean.copy_from_slice(&mic);
            }
            out.extend_from_slice(&clean);
        }
        out
    }
}

/// PCM16 LE 24 kHz mono: each note (Hz, seconds) with a soft attack and release.
pub fn tones(notes: &[(f32, f32)], volume: f32) -> Vec<u8> {
    let mut out = Vec::new();
    for &(hz, secs) in notes {
        let n = (PLAY_RATE as f32 * secs) as usize;
        for i in 0..n {
            let t = i as f32 / PLAY_RATE as f32;
            let env = (t / 0.01).min((secs - t) / 0.06).clamp(0.0, 1.0);
            let v = (2.0 * std::f32::consts::PI * hz * t).sin() * env * volume;
            out.extend_from_slice(&((v * 32767.0) as i16).to_le_bytes());
        }
    }
    out
}

pub fn chime_wake() -> Vec<u8> {
    tones(&[(660.0, 0.09), (990.0, 0.14)], 0.25)
}

pub fn chime_done() -> Vec<u8> {
    tones(&[(990.0, 0.09), (660.0, 0.14)], 0.15)
}

pub fn chime_alarm() -> Vec<u8> {
    let beep = [(880.0, 0.18), (0.0, 0.12)];
    let mut notes: Vec<(f32, f32)> = beep.iter().cycle().take(6).copied().collect();
    notes.push((1175.0, 0.4));
    tones(&notes, 0.35)
}

/// A PCM16 WAV file.
pub fn wav(pcm: &[u8], rate: u32, channels: u16) -> Vec<u8> {
    let mut out = Vec::with_capacity(44 + pcm.len());
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + pcm.len() as u32).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&(rate * channels as u32 * 2).to_le_bytes());
    out.extend_from_slice(&(channels * 2).to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&(pcm.len() as u32).to_le_bytes());
    out.extend_from_slice(pcm);
    out
}
