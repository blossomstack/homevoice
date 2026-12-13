# homevoice

小土豆 (Potato), a family voice assistant on a rooted Xiaomi Mi AI Speaker (LX01). Say "小土豆" and talk, in Chinese or English.

```
LX01 speaker ──LAN ws──▶ homevoice server (homelab) ──▶ Claude (answers, web search, tools)
 mics + loopback            echo cancel, wake word   ──▶ voice server (speech ⇄ text)
 ◀── reply audio ───────────────────────────────────────┘
```

- `crates/speaker`: the speaker client. One static ARMv7 binary (~1 MB) that streams the mic array and plays what comes back. No logic.
- `crates/server`: everything else. WebRTC echo cancellation, noise suppression and gain ([sonora](https://crates.io/crates/sonora), pure Rust); the "小土豆" wake word on sherpa-onnx's open-vocabulary keyword spotter; streaming speech-to-text and text-to-speech from a voice server that speaks Murmur's voice protocol; Claude over the Messages API with web search and the home tools.
- `os/`: rebuilds the speaker's firmware without Xiaomi's services, with the client built in.
- [PROTOCOL.md](PROTOCOL.md): the speaker ↔ server wire format.
- [API.md](API.md): the management API the iOS app uses (pairing by a spoken code, settings, memory, conversations, Google Calendar).
- `ios/`: the homevoice iOS app.

## What Potato can do

Open conversation, answers from the web, timers ("set a pasta timer for nine minutes"), volume, and remembering facts about the family ("remember that Mia is allergic to peanuts"). Say it in one breath ("小土豆，明天天气怎么样？") or pause after the chime. After a reply it keeps listening for 8 seconds, so a follow-up needs no wake word. Speaking over a reply stops it; its own voice leaking back into the mics doesn't. Talk that isn't meant for it (family talking to each other while it listens) gets no answer. "Talk slower" or "faster" changes how fast it speaks.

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
| `HOMEVOICE_PUBLIC_URL` | `http://localhost:8795` | Where phones reach the server; Google sends people back to `<this>/oauth/google/callback` |
| `GOOGLE_CLIENT_ID`, `GOOGLE_CLIENT_SECRET` | unset | Google Calendar (see API.md); without them Calendar is off |
| `HOMEVOICE_DATA` | `/data` | `homevoice.db` (settings, memory, conversation log, paired phones, calendar accounts) and `missed/` (audio of wakes that heard no request, at most 40) |
| `ASR_URL` | unset | The transcript's speech recognizer (the `asr/` image: Qwen3-ASR in llama-server on a Vulkan GPU). Without it audio is kept and transcribed once it's there |
| `QWEN4_BASE_URL`, `QWEN4_API_KEY` | unset | An OpenAI-style LAN model for summaries when "Keep summaries at home" is on |
| `TZ` | `UTC` | Potato's clock, the calendar's time zone, and what "a day" means for the transcript |

Settings (speed, wake sensitivity, model, effort, location, starting volume) live in the database and are changed from the app. On the very first start they are seeded from `SPEAKING_SPEED` (0.9), `WAKE_THRESHOLD` (0.35), `CLAUDE_MODEL` (`claude-opus-5-5`; `claude-haiku-5-5` answers faster with the basic web search and no refusal fallback), `CLAUDE_EFFORT` (`low`) and `HOMEVOICE_LOCATION`; after that these variables are ignored.

## The speaker

See [os/README.md](os/README.md) for rooting notes, the firmware rebuild and the flash procedure. The client alone:

```bash
cargo zigbuild --release -p homevoice-speaker --target armv7-unknown-linux-musleabihf
homevoice-speaker --server ws://<server>:8795/speaker --token-file /data/homevoice/token --name kitchen
```

## Licences

Code: MIT. The wake word model is sherpa-onnx's zh-en keyword spotter (Apache-2.0).

## The transcript

Everything said near a speaker is cut into utterances (Silero VAD v5), kept as Opus audio under `audio/<day>/`, transcribed by the recognizer on the homelab GPU a second or two later, and summarized every night at 23:50 (Claude Haiku by default; the LAN Qwen4 with "Keep summaries at home"). Potato's own replies are added to it; its echo isn't. A 小土豆 the keyword spotter missed but the transcript caught still wakes Potato. Potato can search the transcript ("what did we decide about Saturday?"). Audio expires after the retention setting (90 days by default); text stays until deleted. Research and numbers: [docs/listening.md](docs/listening.md).

## Mute

Hold the play/mic button for a second: the speaker stops sending microphone audio (nothing is heard or kept), says "麦克风已关闭", and remembers it across reboots. Hold again to turn the microphones back on. The app shows the state and can switch it too.
