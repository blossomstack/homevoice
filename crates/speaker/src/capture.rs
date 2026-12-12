//! The LX01's AC108 mic array, through arecord.
//!
//! The AC108 gives 8 TDM slots of 24-bit samples left-justified in 32 bits: 4 mics, the
//! speaker loopback right after them, and 3 unused slots. Which slot comes first rotates
//! every time the device opens, so the mics are found by loudness: room noise on a mic is
//! ~15 dB above the unused slots and the loopback (silent unless something plays).

use std::io::Read;
use std::process::{Command, Stdio};
use std::thread;
use std::time::Duration;

use tokio::sync::mpsc;

pub const RATE: usize = 16_000;
const CHUNK_FRAMES: usize = RATE / 10; // 100 ms
const SLOTS: usize = 8;
const LEARN_CHUNKS: usize = 5; // 500 ms to find the mics, sent as nothing

/// Runs forever on its own thread: emits 100 ms chunks of PCM16 LE stereo 16 kHz,
/// channel 0 = the 4 mics mixed, channel 1 = the loopback. Drops chunks nobody takes.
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
    let mut energy = [0f64; SLOTS];
    let mut first = 0;
    for n in 0.. {
        r.read_exact(&mut buf)?;
        let slot = |frame: usize, s: usize| -> i32 {
            let o = (frame * SLOTS + s) * 4;
            i32::from_le_bytes(buf[o..o + 4].try_into().unwrap()) >> 16
        };
        if n < LEARN_CHUNKS {
            for f in 0..CHUNK_FRAMES {
                for (s, e) in energy.iter_mut().enumerate() {
                    let v = slot(f, s) as f64;
                    *e += v * v;
                }
            }
            if n == LEARN_CHUNKS - 1 {
                first = (0..SLOTS)
                    .max_by(|&a, &b| {
                        let sum = |k: usize| (0..4).map(|i| energy[(k + i) % SLOTS]).sum::<f64>();
                        sum(a).total_cmp(&sum(b))
                    })
                    .unwrap();
                log::info!("mics at slots {first}..{}, loopback at {}", (first + 3) % SLOTS, (first + 4) % SLOTS);
            }
            continue;
        }
        let mut chunk = Vec::with_capacity(CHUNK_FRAMES * 4);
        for f in 0..CHUNK_FRAMES {
            let mic: i32 = (0..4).map(|i| slot(f, (first + i) % SLOTS)).sum::<i32>() / 4;
            let reference = slot(f, (first + 4) % SLOTS);
            chunk.extend_from_slice(&(mic as i16).to_le_bytes());
            chunk.extend_from_slice(&(reference as i16).to_le_bytes());
        }
        let _ = out.try_send(chunk); // full = disconnected or slow: stale audio is useless
    }
    Ok(())
}
