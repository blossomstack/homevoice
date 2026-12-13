//! Speaker audio in (echo cancellation) and sounds out (chimes).

use sonora::config::{EchoCanceller, GainController2, HighPassFilter, NoiseSuppression};
use sonora::{AudioProcessing, Config, StreamConfig};

pub const MIC_RATE: usize = 16_000;
pub const PLAY_RATE: usize = 24_000;
const FRAME: usize = MIC_RATE / 100; // WebRTC processing works on 10 ms frames

/// One chunk from the speaker split into its channels: the mics (one or four) and the
/// loopback of its own output, which is always the last channel.
pub struct Channels {
    pub mics: Vec<Vec<i16>>,
    pub loopback: Vec<i16>,
}

impl Channels {
    pub fn split(chunk: &[u8], channels: usize) -> Self {
        let channels = channels.max(2);
        let samples: Vec<i16> = chunk.as_chunks::<2>().0.iter().map(|b| i16::from_le_bytes(*b)).collect();
        let frames = samples.len() / channels;
        let column = |c: usize| (0..frames).map(|f| samples[f * channels + c]).collect::<Vec<_>>();
        Channels { mics: (0..channels - 1).map(column).collect(), loopback: column(channels - 1) }
    }

    pub fn mix(&self) -> Vec<i16> {
        crate::beam::mix(&self.mics)
    }
}

/// Cleans the speaker's mics with WebRTC's AEC3, noise suppression and AGC2.
///
/// The speaker sends its own output (the AC108 loopback slot) as the last channel,
/// captured in the same frame as the mics, so the echo reference is already time-aligned.
pub struct Frontend {
    apm: AudioProcessing,
}

impl Frontend {
    /// Echo cancellation, noise suppression and gain: what Potato listens to.
    pub fn new() -> Self {
        Self::with(true)
    }

    /// Echo cancellation only (and the high-pass filter), for comparing in the voice test.
    pub fn echo_only() -> Self {
        Self::with(false)
    }

    fn with(cleanup: bool) -> Self {
        let config = Config {
            high_pass_filter: Some(HighPassFilter::default()),
            echo_canceller: Some(EchoCanceller::default()),
            noise_suppression: cleanup.then(NoiseSuppression::default),
            gain_controller2: cleanup.then(GainController2::default),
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

    /// The mic signal and the loopback (same length) in, cleaned mono out.
    pub fn process(&mut self, mic: &[i16], reference: &[i16]) -> Vec<i16> {
        let frames = mic.len().min(reference.len());
        let mut out = Vec::with_capacity(frames);
        let mut scratch = vec![0i16; FRAME];
        let mut clean = vec![0i16; FRAME];
        for start in (0..frames - frames % FRAME).step_by(FRAME) {
            let (m, r) = (&mic[start..start + FRAME], &reference[start..start + FRAME]);
            if self.apm.process_render_i16(r, &mut scratch).is_err() || self.apm.process_capture_i16(m, &mut clean).is_err() {
                clean.copy_from_slice(m);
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

/// Changes speaking speed without changing pitch (WSOLA), streaming, for 24 kHz mono
/// PCM16. Each 20 ms output frame is copied from near where the input "should" be and
/// shifted to line up with the previous frame, then cross-faded in.
pub struct Stretch {
    speed: f32,
    input: Vec<f32>,
    out: Vec<f32>, // overlap-add accumulator; out[0] is output sample `emitted`
    emitted: usize,
    frame: usize,
    prev: Option<usize>,
    window: Vec<f32>,
}

const STRETCH_N: usize = 480; // 20 ms
const STRETCH_HOP: usize = STRETCH_N / 2;
const STRETCH_TOL: usize = 120; // 5 ms either way to find the best match

impl Stretch {
    /// `speed` < 1 is slower. 1.0 passes audio through untouched.
    pub fn new(speed: f32) -> Self {
        let window = (0..STRETCH_N).map(|n| 0.5 - 0.5 * (2.0 * std::f32::consts::PI * n as f32 / STRETCH_N as f32).cos()).collect();
        Stretch { speed, input: Vec::new(), out: Vec::new(), emitted: 0, frame: 0, prev: None, window }
    }

    pub fn push(&mut self, pcm: &[u8]) -> Vec<u8> {
        if (self.speed - 1.0).abs() < 0.01 {
            return pcm.to_vec();
        }
        self.input.extend(pcm.as_chunks::<2>().0.iter().map(|b| i16::from_le_bytes(*b) as f32));
        self.run(false)
    }

    /// The rest, once the input has ended.
    pub fn finish(&mut self) -> Vec<u8> {
        if (self.speed - 1.0).abs() < 0.01 {
            return Vec::new();
        }
        self.input.extend(std::iter::repeat_n(0.0, STRETCH_N + STRETCH_TOL + STRETCH_HOP));
        let mut out = self.run(true);
        out.extend(self.take(self.out.len()));
        out
    }

    fn run(&mut self, last: bool) -> Vec<u8> {
        let mut ready = 0;
        loop {
            let nominal = (self.frame as f32 * STRETCH_HOP as f32 * self.speed).round() as usize;
            let need = nominal + STRETCH_TOL + STRETCH_N + STRETCH_HOP;
            if need > self.input.len() || (last && nominal >= self.input.len() - STRETCH_N - STRETCH_TOL - STRETCH_HOP) {
                break;
            }
            let pos = match self.prev {
                None => nominal,
                Some(prev) => {
                    // The input that would naturally follow the previous frame, and the
                    // candidate near `nominal` that resembles it most.
                    let natural = &self.input[prev + STRETCH_HOP..prev + STRETCH_HOP + STRETCH_HOP];
                    let lo = nominal.saturating_sub(STRETCH_TOL);
                    (lo..=nominal + STRETCH_TOL)
                        .max_by(|&a, &b| {
                            let corr = |c: usize| natural.iter().zip(&self.input[c..c + STRETCH_HOP]).map(|(x, y)| x * y).sum::<f32>();
                            corr(a).total_cmp(&corr(b))
                        })
                        .unwrap()
                }
            };
            let at = self.frame * STRETCH_HOP - self.emitted;
            if self.out.len() < at + STRETCH_N {
                self.out.resize(at + STRETCH_N, 0.0);
            }
            for n in 0..STRETCH_N {
                self.out[at + n] += self.window[n] * self.input[pos + n];
            }
            self.prev = Some(pos);
            self.frame += 1;
            ready = at + STRETCH_HOP; // everything before the next frame's start is final
        }
        self.take(ready)
    }

    fn take(&mut self, n: usize) -> Vec<u8> {
        let n = n.min(self.out.len());
        self.emitted += n;
        self.out.drain(..n).flat_map(|v| (v.clamp(-32768.0, 32767.0) as i16).to_le_bytes()).collect()
    }
}

#[cfg(test)]
mod stretch_tests {
    use super::*;

    fn sine(hz: f32, secs: f32) -> Vec<u8> {
        (0..(PLAY_RATE as f32 * secs) as usize)
            .flat_map(|i| (((2.0 * std::f32::consts::PI * hz * i as f32 / PLAY_RATE as f32).sin() * 8000.0) as i16).to_le_bytes())
            .collect()
    }

    fn zero_crossings(pcm: &[u8]) -> usize {
        let s: Vec<i16> = pcm.as_chunks::<2>().0.iter().map(|b| i16::from_le_bytes(*b)).collect();
        s.windows(2).filter(|w| (w[0] < 0) != (w[1] < 0)).count()
    }

    #[test]
    fn slower_keeps_pitch() {
        let input = sine(220.0, 2.0);
        let mut st = Stretch::new(0.8);
        let mut out = Vec::new();
        for c in input.chunks(4800) {
            out.extend(st.push(c));
        }
        out.extend(st.finish());
        let ratio = out.len() as f32 / input.len() as f32;
        assert!((ratio - 1.25).abs() < 0.05, "length ratio {ratio}");
        // Same pitch: zero crossings per second stay at 2 × 220.
        let per_sec = zero_crossings(&out) as f32 / (out.len() as f32 / 2.0 / PLAY_RATE as f32);
        assert!((per_sec - 440.0).abs() < 15.0, "{per_sec} crossings/s");
    }

    #[test]
    fn normal_speed_passes_through() {
        let input = sine(220.0, 0.5);
        let mut st = Stretch::new(1.0);
        assert_eq!(st.push(&input), input);
        assert!(st.finish().is_empty());
    }
}
