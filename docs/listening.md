# Always-on listening: plan and research

Living document for the next stage of homevoice: rename to **Potato** with the wake word **小土豆**, a transcript of everything said near the speaker (kept, searchable, summarized), and a mute button whose state the app shows. Research results are dated; newer sections supersede older ones.

## Plan

| Step | What | Status |
|---|---|---|
| 1 | Rename the app and assistant to Potato (土豆); wake word 小土豆 | todo |
| 2 | Wake word on homelab with a dedicated keyword model; a request said in the same breath ("小土豆，明天天气怎么样") is taken from the utterance's transcript | todo |
| 3 | 24-hour transcription on homelab: voice detection cuts the stream into utterances, each is transcribed within seconds and stored in `homevoice.db` | todo |
| 4 | Audio kept as Opus (speech only), retention to be decided by the user | todo |
| 5 | Summaries (hourly, daily) by the LAN Qwen4 model, so household talk never leaves the house; Claude Haiku as fallback | todo |
| 6 | App: a "Today" view (summary + searchable transcript) | todo |
| 7 | Mute: the play/mic button toggles recording and listening off; the speaker says so, and the app shows it (and can toggle it) | todo |
| 8 | Better models: homelab GPU, a better voice detector, better microphone capture on the speaker | researching |

Live conversations keep using the Mac mini voice server (streaming captions, barge-in). Transcription for the archive moves to homelab.

Privacy: everyone at home should know the speaker records; guests too. In Canada, recording private conversations you are not part of can be illegal interception. The mute button and the app's status exist for this.

## Research, 2026-12-12

### Where to run continuous transcription

- **Mac mini (Murmur's voice server, MLX on the GPU):** one continuous speech stream kept the GPU 85-94% busy and the server at ~18% of a CPU core. Murmur needs that GPU for its own calls. It heard 小土豆 as "消土豆"; the text arrived 0.6-0.9 s after the phrase.
- **Homelab:** AMD Ryzen 5 3400G (4 cores / 8 threads, AVX2), mostly idle (load ~0.5). Its GPU is the built-in Radeon Vega 11 (gfx902): not supported by ROCm, so out of the box everything runs on the CPU. 243 GB free on `/disk1`.

### Models on the homelab CPU

sherpa-onnx 2.0.4, one thread each, int8 models. Test set: macOS `say` voices (Tingting, Meijia, Sinji, Samantha): 6 Chinese, 3 English, 2 mixed sentences with known text; 小土豆 alone and leading a question (5 clips), the same 5 with reverb and talking behind at ~5 dB ("far + noisy"); 8 near-misses (土豆丝, 小豆豆, 小土狗, 小兔子, potato salad, 小涂…); one hour of household-like speech without the wake word (38 min of it speech) for false wakes and cost. Character error rate (CER) with punctuation removed. "CPU" is a share of one core over that hour; the clips column is CPU per second of clip audio.

| Model | CPU (hour) | CPU (clips) | CER zh | CER en | CER mixed | 小土豆 clean | far + noisy | False wakes |
|---|---|---|---|---|---|---|---|---|
| Keyword spotter zh-en 3M (2025-12-20) | 2.7% | 3.5% | – | – | – | 4/5 | 0/5 | 0 / hour |
| SenseVoice small int8 (2025-09-09) | 10.6% | 16% | 0.8% | 8.3% | 21% | 4/5 | 0/5 | 0 |
| Paraformer-zh int8 (2025-10-07) | 8.2% | 12% | 0.0% | 38% (spells letters) | 38% | 3/5 | 1/5 | 0 |
| Streaming Zipformer zh int8 (2025-06-30) | 11% | 17% | 0.7% | 98% | 52% | 4/5 | 0/5 | 0 |
| Qwen3-ASR 0.6B int8 (2026-03-25) | 55% | 99% | 0.0% | 0.0% | 12.5% | 5/5 | 1/5 | 0 |

- The keyword spotter answers 0.42 s after the phrase ends; lowering its threshold to 0.08 changed nothing on this set.
- Qwen3-ASR costs about one core-second per second of speech; a real day has far less speech than this test hour.
- Transcript-based wake detection needs leniency: 小 comes back as 消/晓, 嘿 as 黑.
- Everything fails on the far + noisy clips (raw reverb plus talking at 5 dB). On the speaker the models hear echo-cancelled, noise-suppressed audio, so this set is harsher than reality; only real recordings settle it.

Limits: synthetic voices, synthetic room. Real-room numbers come from the speaker's own recordings (`missed/`, and the transcription archive once it exists).

### Storage

Opus at 16 kbps ≈ 7 MB per hour of audio.

| Kept | Per day | Per year |
|---|---|---|
| Speech only (~6 h of talking a day) | ~43 MB | ~16 GB |
| All 24 h | ~173 MB | ~63 GB |
| Transcripts | < 0.5 MB | < 0.2 GB |

Off-site copy on Cloudflare R2: $0.015 per GB-month (~$0.25/month in the first year of speech-only audio). Summaries by Claude Haiku would cost ~$0.20/month; by the LAN Qwen4, nothing.
