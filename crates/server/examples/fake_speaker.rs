//! End-to-end check without a person in the room: plays a 16 kHz mono WAV into the
//! server as a speaker's four mics (silent loopback), then saves what the server sends back.
//!
//!   say -v Tingting -o /tmp/q.aiff "小土豆。十二乘以七是多少？"
//!   afconvert -f WAVE -d LEI16@16000 -c 1 /tmp/q.aiff /tmp/q.wav
//!   HOMEVOICE_TOKEN=… cargo run --example fake_speaker -- ws://host:8795/speaker /tmp/q.wav /tmp/reply.wav

use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let (url, input, output) = (&args[1], &args[2], &args[3]);
    let wav = std::fs::read(input)?;
    let data = wav.windows(4).position(|w| w == b"data").unwrap() + 8;
    let mut mic: Vec<i16> = vec![0; 16000];
    mic.extend(wav[data..].as_chunks::<2>().0.iter().map(|b| i16::from_le_bytes(*b)));
    mic.extend(vec![0; 16000 * 25]); // room for the reply and the follow-up window

    let mut req = url.as_str().into_client_request()?;
    req.headers_mut().insert("authorization", format!("Bearer {}", std::env::var("HOMEVOICE_TOKEN")?).parse()?);
    let (ws, _) = tokio_tungstenite::connect_async(req).await?;
    let (mut tx, mut rx) = ws.split();
    tx.send(Message::text(r#"{"type":"hello","name":"fake","channels":5}"#)).await?;

    let mut reply: Vec<u8> = Vec::new();
    let mut chunks = mic.chunks(1600);
    let mut tick = tokio::time::interval(Duration::from_millis(100));
    loop {
        tokio::select! {
            _ = tick.tick() => {
                let Some(c) = chunks.next() else { break };
                let frames: Vec<u8> = c.iter().flat_map(|s| [s.to_le_bytes(), s.to_le_bytes(), s.to_le_bytes(), s.to_le_bytes(), [0, 0]]).flatten().collect();
                tx.send(Message::binary(frames)).await?;
            }
            m = rx.next() => match m {
                Some(Ok(Message::Binary(b))) => reply.extend_from_slice(&b),
                Some(Ok(Message::Text(t))) => println!("server: {t}"),
                Some(Ok(_)) => {}
                _ => break,
            }
        }
    }
    let mut out = Vec::new();
    let (rate, len) = (24000u32, reply.len() as u32);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + len).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&[1, 0, 1, 0]);
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&(rate * 2).to_le_bytes());
    out.extend_from_slice(&[2, 0, 16, 0]);
    out.extend_from_slice(b"data");
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(&reply);
    std::fs::write(output, out)?;
    println!("{:.1} s of audio back", reply.len() as f64 / 48000.0);
    Ok(())
}
