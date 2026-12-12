//! Clients for Murmur's voice server on macmini-1 (murmur/voice/server.py):
//! `/listen` (streaming speech to text) and any other path (speak).

use anyhow::{Context, Result};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;

pub enum Heard {
    /// The utterance so far.
    Partial(String),
    /// The whole utterance, once the speaker paused.
    Final(String),
}

/// One streaming speech-to-text session. Drop it to close.
pub struct Listener {
    audio: mpsc::Sender<Vec<i16>>,
    task: tokio::task::JoinHandle<()>,
}

impl Listener {
    pub fn open(voice_url: &str, heard: mpsc::UnboundedSender<Heard>) -> Self {
        let url = format!("{voice_url}/listen?vad_silence_threshold_secs=0.7");
        let (audio, rx) = mpsc::channel(200);
        let task = tokio::spawn(async move {
            if let Err(e) = listen(&url, rx, heard).await {
                tracing::warn!("listener: {e:#}");
            }
        });
        Listener { audio, task }
    }

    pub fn push(&self, pcm: Vec<i16>) {
        let _ = self.audio.try_send(pcm); // a stalled voice host: dropping beats piling up
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn listen(url: &str, mut audio: mpsc::Receiver<Vec<i16>>, heard: mpsc::UnboundedSender<Heard>) -> Result<()> {
    let (ws, _) = tokio_tungstenite::connect_async(url).await.context("connecting to /listen")?;
    let (mut tx, mut rx) = ws.split();
    loop {
        tokio::select! {
            pcm = audio.recv() => {
                let Some(pcm) = pcm else { return Ok(()) };
                let bytes: Vec<u8> = pcm.iter().flat_map(|s| s.to_le_bytes()).collect();
                let msg = json!({"message_type": "input_audio_chunk", "audio_base_64": B64.encode(bytes), "sample_rate": 16000, "commit": false});
                tx.send(Message::text(msg.to_string())).await?;
            }
            msg = rx.next() => {
                let Message::Text(t) = msg.context("listen closed")?? else { continue };
                let v: Value = serde_json::from_str(&t)?;
                let text = v["text"].as_str().unwrap_or("").trim().to_string();
                match v["message_type"].as_str() {
                    Some("partial_transcript") if !text.is_empty() => { let _ = heard.send(Heard::Partial(text)); }
                    Some("committed_transcript") => { let _ = heard.send(Heard::Final(text)); }
                    Some("error") => tracing::warn!("listen error: {}", v["error"]),
                    _ => {}
                }
            }
        }
    }
}

/// Speaks phrases as they arrive, sending PCM16 24 kHz mono chunks to `audio`.
/// Returns when everything has been spoken; aborting the task cancels it.
pub async fn speak(voice_url: &str, mut phrases: mpsc::Receiver<String>, audio: mpsc::Sender<Vec<u8>>) -> Result<()> {
    let (ws, _) = tokio_tungstenite::connect_async(format!("{voice_url}/speak")).await.context("connecting to speak")?;
    let (mut tx, mut rx) = ws.split();
    tx.send(Message::text(json!({"text": " "}).to_string())).await?;
    let mut text_done = false;
    loop {
        tokio::select! {
            p = phrases.recv(), if !text_done => match p {
                Some(p) => tx.send(Message::text(json!({"text": format!("{p} ")}).to_string())).await?,
                None => {
                    text_done = true;
                    tx.send(Message::text(json!({"text": ""}).to_string())).await?;
                }
            },
            msg = rx.next() => {
                let Message::Text(t) = msg.context("speak closed")?? else { continue };
                let v: Value = serde_json::from_str(&t)?;
                if let Some(a) = v["audio"].as_str() {
                    audio.send(B64.decode(a)?).await?;
                } else if v["isFinal"].as_bool() == Some(true) {
                    return Ok(());
                }
            }
        }
    }
}
