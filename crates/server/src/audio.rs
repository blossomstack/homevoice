//! Speaker audio in (echo cancellation) and sounds out (chimes).

use sonora::config::{EchoCanceller, GainController2, HighPassFilter, NoiseSuppression};
use sonora::{AudioProcessing, Config, StreamConfig};

pub const MIC_RATE: usize = 16_000;
pub const PLAY_RATE: usize = 24_000;
const FRAME: usize = MIC_RATE / 100; // WebRTC processing works on 10 ms frames

/// Which of a speaker's channels are mics and which is the loopback of its output.
///
/// The LX01's AC108 slots run 4 mics, the loopback, 3 unused. A speaker that locks onto
/// the wrong slot at boot sends e.g. [mic, mic, mic, loopback, unused].
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Layout {
    pub mics: std::ops::Range<usize>,
    pub loopback: Option<usize>,
}

impl Layout {
    /// What the protocol says: the mics, then the loopback last.
    pub fn assumed(channels: usize) -> Self {
        let channels = channels.max(2);
        Layout { mics: 0..channels - 1, loopback: Some(channels - 1) }
    }

    /// Mics tell themselves apart by correlation: room noise reaches all of them nearly
    /// alike (r ≈ 0.8 on the LX01), while unused slots and a silent loopback carry
    /// independent noise (r ≈ 0). The loopback is the slot after the last mic.
    /// `corr[i]` is the correlation of channels i and i+1; None without two mics.
    fn from_correlations(corr: &[f64]) -> Option<Self> {
        // A quiet room leaves the mics' own noise on top and their correlation sags:
        // a window with any pair in between says nothing either way.
        if corr.iter().any(|&c| c > NOT_MICS && c <= MIC_CORRELATION) {
            return None;
        }
        let channels = corr.len() + 1;
        let mut best: Option<std::ops::Range<usize>> = None;
        let mut i = 0;
        while i < corr.len() {
            if corr[i] > MIC_CORRELATION {
                let start = i;
                while i < corr.len() && corr[i] > MIC_CORRELATION {
                    i += 1;
                }
                let run = start..i + 1;
                if best.as_ref().is_none_or(|b| run.len() > b.len()) {
                    best = Some(run);
                }
            }
            i += 1;
        }
        best.map(|mics| Layout { loopback: (mics.end < channels).then_some(mics.end), mics })
    }
}

const MIC_CORRELATION: f64 = 0.5;
const NOT_MICS: f64 = 0.15;

/// Works out the [`Layout`] from audio while nothing plays (echo would make the loopback
/// look like a mic). A new layout must show up in two windows in a row.
pub struct LayoutFinder {
    pub layout: Layout,
    channels: usize,
    n: usize,
    sum: Vec<f64>,
    squares: Vec<f64>,
    cross: Vec<f64>,
    pending: Option<Layout>,
}

impl LayoutFinder {
    const WINDOW: usize = 2 * MIC_RATE;

    pub fn new(channels: usize) -> Self {
        let channels = channels.max(2);
        LayoutFinder {
            layout: Layout::assumed(channels),
            channels,
            n: 0,
            sum: vec![0.0; channels],
            squares: vec![0.0; channels],
            cross: vec![0.0; channels - 1],
            pending: None,
        }
    }

    /// Feeds a chunk recorded while nothing played; returns the layout when it changes.
    pub fn feed(&mut self, chunk: &[u8]) -> Option<Layout> {
        if self.channels < 3 {
            return None; // one mic and the loopback: nothing to find
        }
        let c = self.channels;
        for frame in chunk.chunks_exact(2 * c) {
            let x: Vec<f64> = frame.as_chunks::<2>().0.iter().map(|b| i16::from_le_bytes(*b) as f64).collect();
            for i in 0..c {
                self.sum[i] += x[i];
                self.squares[i] += x[i] * x[i];
                if i + 1 < c {
                    self.cross[i] += x[i] * x[i + 1];
                }
            }
            self.n += 1;
        }
        if self.n < Self::WINDOW {
            return None;
        }
        let n = self.n as f64;
        let var = |i: usize| self.squares[i] / n - (self.sum[i] / n).powi(2);
        let corr: Vec<f64> = (0..c - 1)
            .map(|i| {
                let cov = self.cross[i] / n - (self.sum[i] / n) * (self.sum[i + 1] / n);
                cov / (var(i) * var(i + 1)).sqrt().max(1e-9)
            })
            .collect();
        self.n = 0;
        self.sum.fill(0.0);
        self.squares.fill(0.0);
        self.cross.fill(0.0);
        let found = Layout::from_correlations(&corr)?;
        if found == self.layout {
            self.pending = None;
            return None;
        }
        if self.pending.as_ref() == Some(&found) {
            self.pending = None;
            self.layout = found.clone();
            return Some(found);
        }
        self.pending = Some(found);
        None
    }

    /// Forget what was gathered (playback started).
    pub fn interrupt(&mut self) {
        self.n = 0;
        self.sum.fill(0.0);
        self.squares.fill(0.0);
        self.cross.fill(0.0);
    }
}

/// One chunk from the speaker split into its channels.
pub struct Channels {
    pub mics: Vec<Vec<i16>>,
    /// Silence when the speaker isn't sending its loopback.
    pub loopback: Vec<i16>,
}

impl Channels {
    pub fn split(chunk: &[u8], channels: usize, layout: &Layout) -> Self {
        let channels = channels.max(2);
        let samples: Vec<i16> = chunk.as_chunks::<2>().0.iter().map(|b| i16::from_le_bytes(*b)).collect();
        let frames = samples.len() / channels;
        let column = |c: usize| (0..frames).map(|f| samples[f * channels + c]).collect::<Vec<_>>();
        Channels {
            mics: layout.mics.clone().filter(|&c| c < channels).map(column).collect(),
            loopback: layout.loopback.filter(|&c| c < channels).map_or_else(|| vec![0; frames], column),
        }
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

#[cfg(test)]
mod layout_tests {
    use super::*;

    #[test]
    fn finds_the_mics_and_the_loopback_after_them() {
        let l = |c: &[f64]| Layout::from_correlations(c);
        assert_eq!(l(&[0.8, 0.8, 0.8, 0.0]), Some(Layout::assumed(5)));
        // Locked one slot late: [mic, mic, mic, loopback, unused].
        assert_eq!(l(&[0.8, 0.8, 0.0, 0.0]), Some(Layout { mics: 0..3, loopback: Some(3) }));
        // One slot early: [unused, mic, mic, mic, mic], no loopback sent.
        assert_eq!(l(&[0.0, 0.8, 0.8, 0.8]), Some(Layout { mics: 1..5, loopback: None }));
        assert_eq!(l(&[0.0, 0.1, 0.0, 0.0]), None);
        // Mic 0 sagging in a quiet room: undecided, not "mics 1-2".
        assert_eq!(l(&[0.3, 0.8, 0.0, 0.0]), None);
    }

    /// Correlated "room noise" on channels 0-2, independent noise on 3 and 4.
    #[test]
    fn switches_after_two_windows_that_agree() {
        let mut f = LayoutFinder::new(5);
        let mut seed = 1u64;
        let mut rnd = || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((seed >> 33) as f64 / (1u64 << 30) as f64 - 1.0) * 300.0
        };
        let mut chunk = || {
            let mut out = Vec::new();
            for _ in 0..1600 {
                let room = rnd();
                let v = [room + rnd() * 0.3, room + rnd() * 0.3, room + rnd() * 0.3, rnd() * 0.01, rnd() * 0.1];
                for x in v {
                    out.extend_from_slice(&(x as i16).to_le_bytes());
                }
            }
            out
        };
        let changes: Vec<Layout> = (0..40).filter_map(|_| f.feed(&chunk())).collect();
        assert_eq!(changes, vec![Layout { mics: 0..3, loopback: Some(3) }]);
        let split = Channels::split(&chunk(), 5, &f.layout);
        assert_eq!(split.mics.len(), 3);
    }
}
