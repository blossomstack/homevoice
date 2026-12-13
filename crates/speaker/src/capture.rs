//! The LX01's AC108 mic array, through arecord.
//!
//! The AC108 gives 8 TDM slots of 24-bit samples left-justified in 32 bits: 4 mics, the
//! speaker loopback right after them, and 3 unused slots. Which slot comes first rotates
//! every time the device opens, so the mics are found from the audio: room noise reaches
//! the four mics nearly alike (correlation ~0.8), unused slots and a silent loopback not
//! at all. Loudness alone once picked [3 mics, loopback] after a boot. The server checks
//! the layout again on its side (audio::LayoutFinder).

use std::io::Read;
use std::process::{Command, Stdio};
use std::thread;
use std::time::Duration;

use tokio::sync::mpsc;

pub const RATE: usize = 16_000;
const CHUNK_FRAMES: usize = RATE / 10; // 100 ms
const SLOTS: usize = 8;
const SETTLE_CHUNKS: usize = 10; // the first second after opening, skipped
const LEARN_CHUNKS: usize = 10; // then a second to find the mics, sent as nothing
const MIC_CORRELATION: f64 = 0.4;

/// Channels sent: the 4 mics, then the loopback. The server mixes and beamforms.
pub const CHANNELS: usize = 5;

/// Runs forever on its own thread: emits 100 ms chunks of PCM16 LE 16 kHz with
/// [`CHANNELS`] interleaved. Drops chunks nobody takes.
pub fn spawn(out: mpsc::Sender<Vec<u8>>) {
    thread::spawn(move || {
        loop {
            match Command::new("arecord")
                .args(["-q", "-D", "hw:1,0", "-c", "8", "-f", "S24_LE", "-r", "16000", "-t", "raw"])
                .stdout(Stdio::piped())
                .spawn()
            {
                Ok(mut child) => {
                    let stdout = child.stdout.take().expect("piped");
                    if let Err(e) = read(stdout, &out) {
                        log::warn!("capture: {e}");
                    }
                    let _ = child.kill();
                    let _ = child.wait();
                }
                Err(e) => log::warn!("arecord: {e}"),
            }
            thread::sleep(Duration::from_secs(1));
        }
    });
}

fn read(mut r: impl Read, out: &mpsc::Sender<Vec<u8>>) -> std::io::Result<()> {
    let mut buf = vec![0u8; CHUNK_FRAMES * SLOTS * 4];
    let mut sum = [0f64; SLOTS];
    let mut squares = [0f64; SLOTS];
    let mut cross = [0f64; SLOTS]; // slot s with slot s+1, cyclic
    let mut frames = 0f64;
    let mut first = 0;
    for n in 0.. {
        r.read_exact(&mut buf)?;
        let slot = |frame: usize, s: usize| -> i32 {
            let o = (frame * SLOTS + s) * 4;
            i32::from_le_bytes(buf[o..o + 4].try_into().unwrap()) >> 16
        };
        if n < SETTLE_CHUNKS + LEARN_CHUNKS {
            if n < SETTLE_CHUNKS {
                continue;
            }
            for f in 0..CHUNK_FRAMES {
                for s in 0..SLOTS {
                    let v = slot(f, s) as f64;
                    sum[s] += v;
                    squares[s] += v * v;
                    cross[s] += v * slot(f, (s + 1) % SLOTS) as f64;
                }
                frames += 1.0;
            }
            if n == SETTLE_CHUNKS + LEARN_CHUNKS - 1 {
                let var = |s: usize| (squares[s] / frames - (sum[s] / frames).powi(2)).max(1e-9);
                let corr = |s: usize| {
                    let t = (s + 1) % SLOTS;
                    (cross[s] / frames - sum[s] / frames * sum[t] / frames) / (var(s) * var(t)).sqrt()
                };
                let energy = |k: usize| (0..4).map(|i| squares[(k + i) % SLOTS]).sum::<f64>();
                // Four mics = three correlated neighbours in a row; loudness only if none are.
                first = (0..SLOTS)
                    .find(|&k| (0..3).all(|i| corr((k + i) % SLOTS) > MIC_CORRELATION) && corr((k + SLOTS - 1) % SLOTS) <= MIC_CORRELATION)
                    .unwrap_or_else(|| (0..SLOTS).max_by(|&a, &b| energy(a).total_cmp(&energy(b))).unwrap());
                log::info!("mics at slots {first}..{}, loopback at {}", (first + 3) % SLOTS, (first + 4) % SLOTS);
            }
            continue;
        }
        let mut chunk = Vec::with_capacity(CHUNK_FRAMES * CHANNELS * 2);
        for f in 0..CHUNK_FRAMES {
            for c in 0..CHANNELS {
                chunk.extend_from_slice(&(slot(f, (first + c) % SLOTS) as i16).to_le_bytes());
            }
        }
        let _ = out.try_send(chunk); // full = disconnected or slow: stale audio is useless
    }
    Ok(())
}
