//! homevoice speaker client for the Xiaomi LX01 (Allwinner R16, Tina Linux).
//!
//! Streams the microphones to the homevoice server and plays what it sends back. The
//! server does the wake word, echo cancellation and everything else; this stays dumb.
//! Protocol: see PROTOCOL.md at the repo root.

mod buttons;
mod capture;
mod player;

use std::cell::Cell;
use std::process::Command;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

use buttons::Button;
use player::Player;

/// The server pings every 10 s; this long without a word means the connection is dead.
const SERVER_SILENT: Duration = Duration::from_secs(30);
const SEND_TIMEOUT: Duration = Duration::from_secs(10);

struct Args {
    server: String,
    token: String,
    name: String,
}

/// The volume (0-31, the protocol's scale), changed by the buttons and by the server.
///
/// The LX01's amplifier hangs off the codec's headphone output: `headphone volume`
/// (0-63, 1 dB a step) is what changes loudness; `lineout volume` does nothing
/// (measured 2026-12-13: beeps at lineout 9 and 27 reached the mics at the same level).
/// 1-31 map to 25-55 dB steps (Xiaomi left it at 54); 0 is silent.
struct Volume(Cell<i32>);

impl Volume {
    fn set(&self, v: i32) {
        let v = v.clamp(0, 31);
        self.0.set(v);
        let hw = if v == 0 { 0 } else { 24 + v };
        if let Err(e) = Command::new("amixer").args(["-q", "-c", "0", "cset", "name=headphone volume", &hw.to_string()]).status() {
            log::warn!("volume: {e}");
        }
    }

    fn step(&self, by: i32) {
        self.set(self.0.get() + by);
    }
}

/// Mute: while on, no microphone audio leaves the speaker. Kept on /data so a reboot
/// doesn't quietly turn the microphones back on.
struct Mute {
    on: Cell<bool>,
    file: std::path::PathBuf,
}

impl Mute {
    fn load(file: std::path::PathBuf) -> Self {
        Mute { on: Cell::new(file.exists()), file }
    }

    fn set(&self, on: bool) {
        self.on.set(on);
        let r = if on { std::fs::write(&self.file, b"1") } else { std::fs::remove_file(&self.file).or(Ok(())) };
        if let Err(e) = r {
            log::warn!("mute file: {e}");
        }
        log::info!("microphones {}", if on { "muted" } else { "on" });
    }

    fn status(&self) -> Message {
        Message::text(serde_json::json!({"type": "muted", "muted": self.on.get()}).to_string())
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    let mut pargs = pico_args::Arguments::from_env();
    let token_file: String = pargs.value_from_str("--token-file").unwrap_or("/data/homevoice/token".into());
    let args = Args {
        server: pargs.value_from_str("--server").context("--server ws://<host>:8795/speaker is required")?,
        token: std::fs::read_to_string(&token_file).with_context(|| format!("reading {token_file}"))?.trim().into(),
        name: pargs.value_from_str("--name").unwrap_or("lx01".into()),
    };
    // ALSA's softvol sits at 160/255 (about -37 dB) unless something raises it; Xiaomi's
    // media player used to. Keep it at 0 dB so the line-out is the only volume control.
    if let Err(e) = Command::new("amixer").args(["-q", "-c", "0", "cset", "name=mysoftvol", "255,255"]).status() {
        log::warn!("softvol: {e}");
    }
    let volume = Volume(Cell::new(0));
    volume.set(pargs.value_from_str("--volume").unwrap_or(20));
    let buttons_path: String = pargs.value_from_str("--buttons").unwrap_or("/dev/input/event1".into());

    let (mic_tx, mut mic) = mpsc::channel(8);
    capture::spawn(mic_tx);
    let (play_tx, mut playback) = mpsc::unbounded_channel();
    let player = Player::new(play_tx);
    let (button_tx, mut buttons) = mpsc::unbounded_channel();
    buttons::spawn(buttons_path, button_tx);
    let mute = Mute::load(std::path::Path::new(&token_file).with_file_name("muted"));
    let local = Local { player, volume, mute };

    let mut backoff = Duration::from_secs(1);
    loop {
        let started = Instant::now();
        let err = session(&args, &local, &mut mic, &mut playback, &mut buttons).await;
        log::warn!("disconnected: {err:#}");
        local.player.stop();
        if started.elapsed() > Duration::from_secs(30) {
            backoff = Duration::from_secs(1);
        }
        tokio::time::sleep(backoff).await;
        backoff = (backoff * 2).min(Duration::from_secs(10));
    }
}

struct Local {
    player: Player,
    volume: Volume,
    mute: Mute,
}

async fn session(
    args: &Args,
    local: &Local,
    mic: &mut mpsc::Receiver<Vec<u8>>,
    playback: &mut mpsc::UnboundedReceiver<bool>,
    buttons: &mut mpsc::UnboundedReceiver<Button>,
) -> anyhow::Error {
    let run = async {
        let mut req = args.server.as_str().into_client_request()?;
        req.headers_mut().insert("authorization", format!("Bearer {}", args.token).parse()?);
        let (ws, _) =
            tokio::time::timeout(Duration::from_secs(10), tokio_tungstenite::connect_async(req)).await.context("connect timed out")??;
        log::info!("connected to {}", args.server);
        let (mut tx, mut rx) = ws.split();
        while mic.try_recv().is_ok() {} // captured while disconnected: stale
        while playback.try_recv().is_ok() {}
        // Pressed while disconnected: nobody heard a talk press, but mute still counts.
        while let Ok(b) = buttons.try_recv() {
            if let Button::ToggleMute = b {
                local.mute.set(!local.mute.on.get());
            }
        }
        // A dead connection (the network dropped without a close) shows up as silence or
        // a send that never finishes: reconnect instead of streaming into it for minutes.
        macro_rules! send {
            ($m:expr) => {
                tokio::time::timeout(SEND_TIMEOUT, tx.send($m)).await.context("send stalled")??
            };
        }
        let hello = serde_json::json!({"type": "hello", "name": args.name, "muted": local.mute.on.get(), "channels": capture::CHANNELS});
        send!(Message::text(hello.to_string()));
        let mut heard = Instant::now();
        let mut check = tokio::time::interval(Duration::from_secs(5));
        loop {
            tokio::select! {
                Some(chunk) = mic.recv() => {
                    if !local.mute.on.get() {
                        send!(Message::binary(chunk));
                    }
                }
                Some(playing) = playback.recv() => {
                    send!(Message::text(serde_json::json!({"type": "playback", "playing": playing}).to_string()));
                }
                Some(b) = buttons.recv() => match b {
                    Button::VolumeDown => local.volume.step(-3),
                    Button::VolumeUp => local.volume.step(3),
                    Button::Talk => send!(Message::text(serde_json::json!({"type": "button", "name": "talk"}).to_string())),
                    Button::ToggleMute => {
                        local.mute.set(!local.mute.on.get());
                        send!(local.mute.status());
                    }
                },
                msg = rx.next() => {
                    heard = Instant::now();
                    match msg.context("server closed")?? {
                        Message::Binary(pcm) => local.player.play(pcm.to_vec()),
                        Message::Text(t) => {
                            if handle(&t, local) {
                                send!(local.mute.status());
                            }
                        }
                        Message::Close(_) => anyhow::bail!("server closed"),
                        _ => {} // pings: tungstenite answers them
                    }
                }
                _ = check.tick() => {
                    if heard.elapsed() > SERVER_SILENT {
                        anyhow::bail!("nothing from the server for {}s", heard.elapsed().as_secs());
                    }
                }
            }
        }
    };
    match run.await {
        Ok(()) => anyhow::anyhow!("session ended"),
        Err(e) => e,
    }
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum Control {
    Stop,
    Volume { value: i32 },
    Mute { muted: bool },
}

/// Applies a server command; true when the mute state changed (to report it back).
fn handle(text: &str, local: &Local) -> bool {
    match serde_json::from_str::<Control>(text) {
        Ok(Control::Stop) => local.player.stop(),
        Ok(Control::Volume { value }) => local.volume.set(value),
        Ok(Control::Mute { muted }) => {
            local.mute.set(muted);
            return true;
        }
        Err(e) => log::warn!("bad message {text}: {e}"),
    }
    false
}
