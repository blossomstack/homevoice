# homevoice

"Jarvis", a family voice assistant on a rooted Xiaomi Mi AI Speaker (LX01). Say "Hey Jarvis" and talk, in English or Chinese.

```
LX01 speaker ──LAN ws──▶ homevoice server (homelab) ──▶ Claude (answers, web search, tools)
 mics + loopback            echo cancel, wake word   ──▶ voice server (speech ⇄ text)
 ◀── reply audio ───────────────────────────────────────┘
```

- `crates/speaker`: the speaker client. One static ARMv7 binary (~1 MB) that streams the mic array and plays what comes back. No logic.
- `crates/server`: everything else. WebRTC echo cancellation, noise suppression and gain ([sonora](https://crates.io/crates/sonora), pure Rust); the openWakeWord "hey jarvis" model through ONNX Runtime; streaming speech-to-text and text-to-speech from a voice server that speaks Murmur's voice protocol; Claude over the Messages API with web search and the home tools.
- `os/`: rebuilds the speaker's firmware without Xiaomi's services, with the client built in.
- [PROTOCOL.md](PROTOCOL.md): the speaker ↔ server wire format.

## What Jarvis can do

Open conversation, answers from the web, timers ("set a pasta timer for nine minutes"), volume, and remembering facts about the family ("remember that Mia is allergic to peanuts"). Say it in one breath ("Hey Jarvis, what's the weather?") or pause after the chime. After a reply it keeps listening for 8 seconds, so a follow-up needs no wake word. Speaking over a reply stops it; its own voice leaking back into the mics doesn't. Talk that isn't meant for it (family talking to each other while it listens) gets no answer. "Talk slower" or "faster" changes how fast it speaks.

## Running the server

```bash
docker run -p 8795:8795 -v homevoice-data:/data \
  -e HOMEVOICE_TOKEN=... -e ANTHROPIC_API_KEY=... -e VOICE_URL=ws://voice-host:8788 \
  ghcr.io/blossomstack/homevoice:sha-...
```

| Variable | Default | |
|---|---|---|
| `HOMEVOICE_TOKEN` | required | Bearer token speakers send |
| `ANTHROPIC_API_KEY` | required | |
| `VOICE_URL` | required | Voice server: `/listen` (speech to text) and `/speak` |
| `CLAUDE_MODEL` | `claude-opus-5-5` | `claude-haiku-5-5` answers faster (it gets the basic web search and no refusal fallback) |
| `CLAUDE_EFFORT` | `low` | Spoken replies need speed more than depth |
| `HOMEVOICE_LOCATION` | unset | Where the home is, for weather and local questions |
| `WAKE_THRESHOLD` | `0.35` | Raise if it wakes by itself, lower if it misses you |
| `SPEAKING_SPEED` | `0.9` | Starting speed (0.6-1.2); "talk slower" changes it until the server restarts |
| `TZ` | `UTC` | Jarvis's clock |
| `HOMEVOICE_DATA` | `/data` | `memory.md` (what Jarvis remembers), debug dumps, and `missed/`: the last 20 s of audio each time Jarvis woke but heard no request (at most 40), for tuning the wake word |

## The speaker

See [os/README.md](os/README.md) for rooting notes, the firmware rebuild and the flash procedure. The client alone:

```bash
cargo zigbuild --release -p homevoice-speaker --target armv7-unknown-linux-musleabihf
homevoice-speaker --server ws://<server>:8795/speaker --token-file /data/homevoice/token --name kitchen
```

## Licences

Code: MIT. The wake word models are openWakeWord's pretrained releases, licensed CC BY-NC-SA 4.0: fine for a family assistant, not for anything sold.
