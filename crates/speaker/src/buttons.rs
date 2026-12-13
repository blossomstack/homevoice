//! The LX01's top buttons (`sunxi-keyboard`, /dev/input/event1).
//!
//! Volume down/up are KEY_VOLUMEDOWN/KEY_VOLUMEUP (114/115), acting on press. The
//! other buttons (139 on this unit; 28 or 102 on others) act on release: a short press
//! is "talk" (listen as if the wake word was said), holding it a second toggles mute.

use std::fs::File;
use std::io::Read;
use std::thread;
use std::time::{Duration, Instant};

use tokio::sync::mpsc;

pub enum Button {
    VolumeDown,
    VolumeUp,
    Talk,
    ToggleMute,
}

const EV_KEY: u16 = 1;
const TALK_DEBOUNCE: Duration = Duration::from_secs(2);
const HOLD_FOR_MUTE: Duration = Duration::from_millis(1000);
const EVENT_SIZE: usize = 16; // struct input_event on 32-bit ARM: timeval (2 × u32), u16, u16, i32

pub fn spawn(path: String, out: mpsc::UnboundedSender<Button>) {
    thread::spawn(move || {
        loop {
            match File::open(&path) {
                Ok(mut f) => {
                    let mut ev = [0u8; EVENT_SIZE];
                    let mut last_talk: Option<Instant> = None;
                    let mut pressed: Option<Instant> = None;
                    while f.read_exact(&mut ev).is_ok() {
                        let kind = u16::from_le_bytes([ev[8], ev[9]]);
                        let code = u16::from_le_bytes([ev[10], ev[11]]);
                        let value = i32::from_le_bytes(ev[12..16].try_into().unwrap());
                        if kind != EV_KEY || value == 2 {
                            continue; // auto-repeat
                        }
                        let b = match (code, value) {
                            (114, 1) => Button::VolumeDown,
                            (115, 1) => Button::VolumeUp,
                            (114 | 115, _) => continue,
                            (_, 1) => {
                                pressed = Some(Instant::now());
                                continue;
                            }
                            _ => {
                                let held = pressed.take().map(|t| t.elapsed()).unwrap_or_default();
                                if held >= HOLD_FOR_MUTE {
                                    Button::ToggleMute
                                } else if last_talk.is_some_and(|t| t.elapsed() < TALK_DEBOUNCE) {
                                    continue; // a burst of presses is one request, not six chimes
                                } else {
                                    last_talk = Some(Instant::now());
                                    Button::Talk
                                }
                            }
                        };
                        log::info!("button {code}");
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
