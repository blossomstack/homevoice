//! The LX01's top buttons (`sunxi-keyboard`, /dev/input/event1).
//!
//! Volume down/up are KEY_VOLUMEDOWN/KEY_VOLUMEUP (114/115). The other two buttons
//! report 28, 102 or 139 depending on the unit; any of them means "talk": start
//! listening as if the wake word had been said.

use std::fs::File;
use std::io::Read;
use std::thread;
use std::time::{Duration, Instant};

use tokio::sync::mpsc;

pub enum Button {
    VolumeDown,
    VolumeUp,
    Talk,
}

const EV_KEY: u16 = 1;
const TALK_DEBOUNCE: Duration = Duration::from_secs(2);
const EVENT_SIZE: usize = 16; // struct input_event on 32-bit ARM: timeval (2 × u32), u16, u16, i32

pub fn spawn(path: String, out: mpsc::UnboundedSender<Button>) {
    thread::spawn(move || {
        loop {
            match File::open(&path) {
                Ok(mut f) => {
                    let mut ev = [0u8; EVENT_SIZE];
                    let mut last_talk: Option<Instant> = None;
                    while f.read_exact(&mut ev).is_ok() {
                        let kind = u16::from_le_bytes([ev[8], ev[9]]);
                        let code = u16::from_le_bytes([ev[10], ev[11]]);
                        let value = i32::from_le_bytes(ev[12..16].try_into().unwrap());
                        if kind != EV_KEY || value != 1 {
                            continue; // only presses, not releases or auto-repeat
                        }
                        log::info!("button {code}");
                        let b = match code {
                            114 => Button::VolumeDown,
                            115 => Button::VolumeUp,
                            _ => {
                                // A burst of presses is one request, not six chimes.
                                if last_talk.is_some_and(|t| t.elapsed() < TALK_DEBOUNCE) {
                                    continue;
                                }
                                last_talk = Some(Instant::now());
                                Button::Talk
                            }
                        };
                        if out.send(b).is_err() {
                            return;
                        }
                    }
                }
                Err(e) => log::warn!("buttons {path}: {e}"),
            }
            thread::sleep(Duration::from_secs(5));
        }
    });
}
