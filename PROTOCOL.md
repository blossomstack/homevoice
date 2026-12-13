# Speaker ↔ server protocol

One WebSocket per speaker: `ws://<server>:8795/speaker` with `Authorization: Bearer <token>`.
A wrong token gets `401` before the upgrade. The speaker reconnects on its own (1 s, doubling to 10 s).

## Speaker → server

- **Binary:** 100 ms of audio, sent continuously: PCM16 little-endian, 16 kHz, `channels` interleaved (from `hello`; the LX01 sends 5). The last channel is the speaker's own output (the loopback the server cancels as echo); the others are the mics, in a fixed order, which the server mixes or beamforms. All come from the same capture frame, so they are already time-aligned. The server double-checks which channels are mics while nothing plays (mics correlate with each other, unused slots and a silent loopback don't) and follows the hardware order: the loopback is the channel after the last mic.
- **Text (JSON):**

| Message | When |
|---|---|
| `{"type": "hello", "name": "lx01", "muted": bool, "channels": 5}` | First message after connecting. |
| `{"type": "muted", "muted": bool}` | The microphones were turned off or on (the button, or a `mute` command). While muted the speaker sends no audio at all. |
| `{"type": "playback", "playing": true \| false}` | When playback starts, and when it ends or is stopped. Informational. |
| `{"type": "button", "name": "talk"}` | The talk button was pressed: listen as if the wake word was said. (Volume buttons are handled on the speaker.) |

## Server → speaker

- **Binary:** PCM16 little-endian mono 24 kHz to play, back to back, in order (chimes and speech).
- **Text (JSON):**

| Message | Meaning |
|---|---|
| `{"type": "stop"}` | Drop everything queued and stop playing at once (the person spoke over the reply). |
| `{"type": "volume", "value": 0-31}` | Set the speaker's volume (the LX01 maps it onto its headphone-output amplifier, 1 dB a step). |
| `{"type": "mute", "muted": bool}` | Turn the microphones off or on; the speaker answers with `muted`. |

Everything else (wake word, listening, replies, timers) is the server's business; the speaker only streams and plays.

## Debug

`POST /debug/dump` with the same bearer token asks every connected speaker's session to write its last 20 s of audio (`<name>-<time>-raw.wav` stereo as received, `-clean.wav` after echo cancellation) to the server's data dir.

While the app's voice test records a line on a speaker, its audio is kept for the test instead: no wake word, no transcript.
