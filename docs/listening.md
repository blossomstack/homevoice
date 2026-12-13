# Always-on listening: plan and research

Living document for the next stage of homevoice: rename to **Potato** with the wake word **小土豆**, a transcript of everything said near the speaker (kept, searchable, summarized), and a mute button whose state the app shows. Research results are dated; newer sections supersede older ones.

## Plan

| Step | What | Status |
|---|---|---|
| 1 | Rename the app and assistant to Potato (土豆); wake word 小土豆 | done (homevoice#9) |
| 2 | Wake word on homelab with a dedicated keyword model; a request said in the same breath ("小土豆，明天天气怎么样") is taken from the utterance's transcript | done (#9, second chance from the transcript in the archive PR) |
| 3 | 24-hour transcription on homelab: voice detection cuts the stream into utterances, each is transcribed within seconds and stored in `homevoice.db` | done: Silero v5 → Qwen3-ASR 1.7B on the GPU, ~2-3 s after each utterance |
| 4 | Audio kept as Opus (speech only), retention to be decided by the user | done: 90 days by default, a setting |
| 5 | Daily summaries | done, but Claude Haiku by default: Qwen4 didn't follow instructions reliably (below); "Keep summaries at home" switches to it |
| 6 | App: a "Today" view (summary + searchable transcript) | done |
| 7 | Mute: the play/mic button toggles recording and listening off; the speaker says so, and the app shows it (and can toggle it) | done (#9), verified on the speaker |
| 8 | Better models: homelab GPU, a better voice detector, better microphone capture on the speaker | researched (below); capture tuning needs real recordings |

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

## Research, 2026-12-13: homelab GPU, voice detection, the speaker's mics

### The homelab GPU works through Vulkan

ROCm doesn't support the Vega 11 (gfx902), but Mesa's RADV Vulkan driver does: `AMD Radeon Vega 11 Graphics (RADV RAVEN)`, 2 GB carve-out plus 3 GB shared, fp16, no int8 dot products or matrix cores. Containers get it with `--device /dev/dri`. whisper.cpp and llama.cpp both run on it with `-DGGML_VULKAN=1` (the build needs `glslc`, `glslang-tools`, `spirv-headers`). No custom kernels were needed: llama.cpp already supports Qwen3-ASR (`tools/mtmd/models/qwen3a.cpp`, GGUFs `ggml-org/Qwen3-ASR-0.6B-GGUF`, `-1.7B-GGUF`).

Same test set as above; "speed" is GPU wall time as a share of real time, model kept loaded (llama-server); the CPU stays free.

| Model on the GPU | Speed, household audio | Speed, clips | CER zh | CER en | CER mixed | 小土豆 clean | far + noisy |
|---|---|---|---|---|---|---|---|
| Whisper large-v3-turbo q5_0 (whisper.cpp, its own VAD) | 11% | – | 0.6% | 0.0% | 10.7% | 5/5 | 0/5 |
| **Qwen3-ASR 0.6B Q8** (llama-server) | **8%** | 15% | 0.0% | 0.0% | 12.5% | 5/5 | 1/5 |
| Qwen3-ASR 1.7B Q8 (llama-server) | 18% | 33% | 0.0% | 0.0% | 12.5% | 5/5 | 0/5 |

- A 4-second utterance takes ~1.2 s with Qwen3-ASR 0.6B, so the archive keeps up within a second or two of each utterance.
- The synthetic set is saturated: these three can't be separated on it. Real recordings decide between 0.6B and 1.7B (1.7B is the better model on public benchmarks and still fits in real time).
- No false wakes on either Qwen3 or Whisper.

### Voice detection

Labelled 30-minute mix: the test utterances at 0, -10 and -20 dB over fan noise, dish clatter, music-like chords and room hiss (11.5 min of speech, 234 utterances). Scored per sample against where speech really is.

| Detector | Speech caught | Non-speech flagged | Utterances missed | CPU |
|---|---|---|---|---|
| Silero v4 | 71.0% | 6.1% | 42 / 234 | 0.75% |
| **Silero v5** | 85.9% | **3.0%** | 6 / 234 | 0.61% |
| TEN VAD | 85.1% | 6.8% | 14 / 234 | 0.68% |
| Silero v5, threshold 0.4 | 88.6% | 3.4% | 5 / 234 | |
| **Silero v5, threshold 0.3** | **90.3%** | 3.9% | 5 / 234 | |
| Silero v5, threshold 0.2 | 91.8% | 4.7% | 5 / 234 | |

For the archive, use Silero v5 at 0.3 (a missed utterance is worse than transcribing a little noise). The first benchmark above used the older `silero_vad.onnx`. FireRed VAD exists in sherpa-onnx releases but this Python build has no config for it; not tested.

### The speaker's microphones

- Two AC108 ADC chips on I2C bus 1 (`MicArray_0` at 0x3b, `MicArray_1` at 0x35), 4 channels each; 4 are microphones, 1 is the speaker loopback, 3 unused.
- The driver exposes no ALSA gain controls, but registers are reachable through `/sys/bus/i2c/devices/1-00{3b,35}/ac108_debug/ac108` (write `0xRRNN` to read NN registers from RR, `0x1RRVV` to write VV to RR; results in `dmesg`).
- Current settings: digital volume 0x70-0x73 = 0xA0 (0 dB); analog PGA 0x90-0x93 = 0x2E (gain field = 23 dB of a 0-31 dB range; the loopback channel 0x32 = 25 dB).
- The room-noise floor (-72 dBFS on the mixed mics) is far above the ADC's own noise, so more PGA gain mostly raises the noise with the voice; +4 to +6 dB is still worth trying for far talkers as long as nothing clips when the speaker plays loudly.

Capture improvements, most promising first; all need real recordings to judge:

1. **Feed transcription the echo-cancelled audio without noise suppression.** WebRTC's noise suppressor and AGC are tuned for human listeners; speech models usually do better on the linear echo-cancelled signal.
2. **Beamform the four mics** instead of averaging them (averaging is a beam pointed straight up). Delay-and-sum steered by GCC-PHAT direction finding, or MVDR, typically gains 3-6 dB against room noise with four mics. This means sending the 4 mic channels + loopback separately (5 × 16 kHz × 16 bit = 160 KB/s on the LAN).
3. **Keep 24-bit samples to the server** (the client cuts to 16 bits); minor, since the noise floor sits far above 16-bit quantization.
4. **A short calibration recording:** the app shows sentences to read at a few spots in the room while the speaker records all raw channels. That gives the real-room test set every decision above is waiting for.

#### Measured 2026-12-13

- **PGA writes don't take.** `0x1903e` is logged as "Write 0x3e to REG:0x90" on either chip, but reading back seconds later gives 0x2e again and no slot's level moves (probed one register at a time, mid-recording). Gain is not the bottleneck anyway: the room sits 35-45 dB above the empty slots. Dropped.
- **MVDR beamforming on a real 12 s room recording** (TV/room noise, a synthetic talker added): 2-3 dB less noise overall, because most of this room's noise is below 300 Hz where four close mics can't steer, but **5-7 dB less in 300-1000 Hz and ~4.5 dB in 1-4 kHz**, the band speech recognition lives on. A TV playing from one spot should do better than this mostly diffuse noise.
- The speaker now sends all four mics + loopback (5 channels); the server mixes them for live listening as before. The app's **voice test** (Home → Voice test) records the reading at four stations (close, across the room, TV on, while Potato talks) and scores five ways of processing each take with Qwen3-ASR and the wake word: today's cleanup, plain mics, echo cancel only, MVDR, MVDR + cleanup. The winner goes live next.
- A Sonos/Apple TV playing in the room can't be tapped in software (Sonos has no output stream). An HDMI audio extractor into a USB sound card would give a reference for echo cancellation, but its clock and delay differ from the speaker's mics; beamforming toward/away from fixed spots comes first.

### Recommendation, revised

- Wake word 小土豆: the keyword spotter on the CPU (2.7% of a core, 0.42 s), plus a second chance from the transcript of each utterance.
- Voice detection: Silero v5 at 0.3.
- Archive transcription: Qwen3-ASR on the homelab GPU through llama-server (0.6B now; 1.7B if real recordings show it is better). CPU left free.
- Capture: send the raw channels, beamform on the server, transcribe the echo-cancelled signal; tune with a calibration recording.

## Research, 2026-12-13: who writes the summary

Same 8-line Chinese transcript (dinner plan at 幸运酒楼 on Saturday with a booking to make, a piano lesson moved, two weather questions, recognizer slips like 定位 for 订位):

- **Qwen4-35B-A3B (LAN), English prompt:** answered in English twice, called the talk "garbled", dropped the dinner plan, used markdown despite being told not to; 5-39 s.
- **Qwen4, Chinese system prompt:** Chinese and plain bullets, but every run (3/3) dropped the Saturday dim sum plan; with a stricter "always include plans" prompt two of three runs came back empty (its reasoning ate the 1,500-token budget) and the third ignored the format. `qwen4-instant` (no reasoning) answered in 2-5 s, still without the main plan, once claiming the transcript was cut off. `qwen4-reasoner` returned nothing within 1,500 tokens.
- **Claude Haiku 5.5, same Chinese prompt:** every plan with place, day and time, who books the table, the piano lesson (correcting the recognizer's 妈呦 to Mya), the unanswered weather questions; plain bullets, 1.5 s, ~520 tokens in / ~200 out (≈ $0.0002).

So summaries default to Claude; the transcript already goes to Claude whenever someone talks to Potato. The server picks the prompt language from the day's text and strips markdown either way.
