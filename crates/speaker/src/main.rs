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

struct Args {
    server: String,
    token: String,
    name: String,
}

/// The line-out level (0-31), changed by the buttons and by the server.
struct Volume(Cell<i32>);

impl Volume {
    fn set(&self, v: i32) {
        let v = v.clamp(0, 31);
        self.0.set(v);
        if let Err(e) = Command::new("amixer").args(["-q", "-c", "0", "cset", "name=lineout volume", &v.to_string()]).status() {
            log::warn!("volume: {e}");
        }
    }

    fn step(&self, by: i32) {
        self.set(self.0.get() + by);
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
    let local = Local { player, volume };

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
        tx.send(Message::text(serde_json::json!({"type": "hello", "name": args.name}).to_string())).await?;
        while mic.try_recv().is_ok() {} // captured while disconnected: stale
        while playback.try_recv().is_ok() {}
        while buttons.try_recv().is_ok() {} // pressed while disconnected: nobody heard
        loop {
            tokio::select! {
                Some(chunk) = mic.recv() => tx.send(Message::binary(chunk)).await?,
                Some(playing) = playback.recv() => {
                    tx.send(Message::text(serde_json::json!({"type": "playback", "playing": playing}).to_string())).await?;
                }
                Some(b) = buttons.recv() => match b {
                    Button::VolumeDown => local.volume.step(-3),
                    Button::VolumeUp => local.volume.step(3),
                    Button::Talk => tx.send(Message::text(serde_json::json!({"type": "button", "name": "talk"}).to_string())).await?,
                },
                msg = rx.next() => match msg.context("server closed")?? {
                    Message::Binary(pcm) => local.player.play(pcm.to_vec()),
                    Message::Text(t) => handle(&t, local),
                    Message::Close(_) => anyhow::bail!("server closed"),
                    _ => {}
                },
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
}

fn handle(text: &str, local: &Local) {
    match serde_json::from_str::<Control>(text) {
        Ok(Control::Stop) => local.player.stop(),
        Ok(Control::Volume { value }) => local.volume.set(value),
        Err(e) => log::warn!("bad message {text}: {e}"),
    }
}
