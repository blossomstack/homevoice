"""Trains Potato's own 小土豆 wake-word model on the speaker's recorded audio.

  .venv/bin/python -I tools/train_wake.py <export dir> <out.onnx> [--hold N]

Input: export/labels.jsonl + WAVs (from wake_eval::export::export_clips) and, when present,
wakeclips/<day>/*-{wake,other}.wav from the server. Output: an ONNX model that takes 1.5 s
of 16 kHz audio (float32 [1, 24000], -1..1) and returns the probability that the window
holds "小土豆". Features (log-mel) are computed inside the model, so the server feeds raw
audio and can't compute them differently from training.

Alignment is unknown (we only know a clip contains the name somewhere), so training is
multiple-instance: a clip's score is the max over its sliding windows.
"""
import json, math, os, random, sys, wave
import numpy as np
import torch, torch.nn as nn, torch.nn.functional as F

RATE, WIN, HOP_EVAL = 16000, 24000, 1600
N_FFT, HOP, N_MELS = 400, 160, 40

# Transcript labels that were wrong: calls the plain recognizer misheard.
RELABEL_POSITIVE = ("lx01-1797141273764", "lx01-1797144884832")


def read_wav(path):
    with wave.open(path) as w:
        x = np.frombuffer(w.readframes(w.getnframes()), dtype=np.int16)
        if w.getnchannels() > 1:
            x = x.reshape(-1, w.getnchannels())[:, : max(1, w.getnchannels() - 1)].mean(1)
    return x.astype(np.float32) / 32768.0


def mel_matrix():
    def hz2mel(f): return 2595 * np.log10(1 + f / 700)
    def mel2hz(m): return 700 * (10 ** (m / 2595) - 1)
    bins = np.floor((N_FFT + 1) * mel2hz(np.linspace(hz2mel(60), hz2mel(7600), N_MELS + 2)) / RATE).astype(int)
    m = np.zeros((N_MELS, N_FFT // 2 + 1), dtype=np.float32)
    for i in range(N_MELS):
        a, b, c = bins[i], bins[i + 1], bins[i + 2]
        for k in range(a, b): m[i, k] = (k - a) / max(1, b - a)
        for k in range(b, c): m[i, k] = (c - k) / max(1, c - b)
    return m


class LogMel(nn.Module):
    """STFT as a fixed convolution (exports to plain Conv/MatMul/Log for tract)."""
    def __init__(self):
        super().__init__()
        n = np.arange(N_FFT); k = np.arange(N_FFT // 2 + 1)[:, None]
        win = 0.5 - 0.5 * np.cos(2 * np.pi * n / N_FFT)
        self.register_buffer("cos", torch.tensor((np.cos(2 * np.pi * k * n / N_FFT) * win)[:, None, :], dtype=torch.float32))
        self.register_buffer("sin", torch.tensor((-np.sin(2 * np.pi * k * n / N_FFT) * win)[:, None, :], dtype=torch.float32))
        self.register_buffer("mel", torch.tensor(mel_matrix()))

    def forward(self, x):  # [B, T] -> [B, 1, mels, frames], mean-normalized per window
        x = x[:, None, :]
        re, im = F.conv1d(x, self.cos, stride=HOP), F.conv1d(x, self.sin, stride=HOP)
        p = torch.matmul(self.mel, re * re + im * im)
        m = torch.log(p + 1e-6)
        return (m - m.mean(dim=(1, 2), keepdim=True))[:, None]


class Wake(nn.Module):
    def __init__(self):
        super().__init__()
        self.feat = LogMel()
        def block(i, o): return nn.Sequential(nn.Conv2d(i, o, 3, padding=1), nn.BatchNorm2d(o), nn.ReLU())
        self.net = nn.Sequential(block(1, 16), nn.MaxPool2d(2), block(16, 32), nn.MaxPool2d(2), block(32, 64), nn.MaxPool2d(2), block(64, 64))
        self.out = nn.Linear(64, 1)

    def forward(self, x):  # [B, 24000] -> logits [B]
        h = self.net(self.feat(x))
        return self.out(torch.amax(h, dim=(2, 3))).squeeze(1)


def windows(x, hop=HOP_EVAL):
    if len(x) < WIN:
        x = np.pad(x, (WIN - len(x), 0))
    return np.stack([x[s:s + WIN] for s in range(0, len(x) - WIN + 1, hop)])


def load(export_dir, wakeclips_dir):
    clips = []
    for line in open(os.path.join(export_dir, "labels.jsonl")):
        r = json.loads(line)
        pos = r["positive"] or any(k in r["name"] for k in RELABEL_POSITIVE)
        clips.append((r["set"], pos, read_wav(os.path.join(export_dir, r["file"])), r["name"]))
    if wakeclips_dir and os.path.isdir(wakeclips_dir):
        for day in sorted(os.listdir(wakeclips_dir)):
            for f in sorted(os.listdir(os.path.join(wakeclips_dir, day))):
                if f.endswith(".wav"):
                    clips.append(("clip", f.endswith("-wake.wav"), read_wav(os.path.join(wakeclips_dir, day, f)), f))
    return clips


def augment(x, noise_bank, rng):
    x = x * 10 ** (rng.uniform(-12, 6) / 20)
    if noise_bank and rng.random() < 0.7:
        n = noise_bank[rng.randrange(len(noise_bank))]
        if len(n) > len(x):
            s = rng.randrange(len(n) - len(x)); n = n[s:s + len(x)]
        else:
            n = np.resize(n, len(x))
        snr = rng.uniform(3, 30)
        px, pn = np.mean(x ** 2) + 1e-9, np.mean(n ** 2) + 1e-9
        x = x + n * math.sqrt(px / pn / 10 ** (snr / 10))
    return np.clip(x, -1, 1).astype(np.float32)


def main():
    export_dir, out = sys.argv[1], sys.argv[2]
    hold = int(sys.argv[sys.argv.index("--hold") + 1]) if "--hold" in sys.argv else 4
    rng = random.Random(1); torch.manual_seed(1)
    clips = load(export_dir, os.path.join(os.path.dirname(export_dir.rstrip("/")), "wakeclips"))
    real = [c for c in clips if c[0] in ("real+", "real-", "clip")]
    rng.shuffle(real)
    real_pos = [c for c in real if c[1]]
    held = set(id(c) for c in real_pos[:hold]) | set(id(c) for c in [c for c in real if not c[1]][: len(real) // 4])
    train = [c for c in clips if id(c) not in held]
    test = [c for c in clips if id(c) in held]
    noise_bank = [c[2] for c in clips if c[0] == "missed-" and id(c) not in held]
    pos, neg = [c for c in train if c[1]], [c for c in train if not c[1]]
    print(f"train {len(pos)} positive / {len(neg)} negative clips; held out {sum(c[1] for c in test)} positive / {sum(not c[1] for c in test)} negative real clips")

    dev = "mps" if torch.backends.mps.is_available() else "cpu"
    model = Wake().to(dev)
    opt = torch.optim.AdamW(model.parameters(), lr=2e-3, weight_decay=1e-3)
    steps = int(os.environ.get("STEPS", "1500"))
    for step in range(steps):
        model.train()
        batch = [(rng.choice(pos), 1.0) if rng.random() < 0.4 else (rng.choice(neg), 0.0) for _ in range(24)]
        loss = 0.0
        for (s, p, x, _), y in batch:
            x = augment(x, noise_bank, rng)
            w = torch.tensor(windows(x, hop=3200), device=dev)
            score = model(w).max()  # multiple-instance: the best window decides
            loss = loss + F.binary_cross_entropy_with_logits(score, torch.tensor(y, device=dev))
        opt.zero_grad(); (loss / len(batch)).backward(); opt.step()
        if step % 250 == 0 or step == steps - 1:
            print(f"step {step} loss {loss.item() / len(batch):.3f}", flush=True)

    model.eval()
    with torch.no_grad():
        def best(x):
            return torch.sigmoid(model(torch.tensor(windows(x), device=dev)).max()).item()
        scored = [(c, best(c[2])) for c in test]
        hours = sum(len(c[2]) for c in test if not c[1]) / RATE / 3600
        for thr in (0.5, 0.7, 0.8, 0.9, 0.95):
            hit = sum(1 for c, p in scored if c[1] and p > thr)
            fa = sum(1 for c, p in scored if not c[1] and p > thr)
            print(f"held-out thr {thr}: {hit}/{sum(c[1] for c in test)} calls, {fa} false on {hours * 60:.1f} min of real talk")
        for c, p in sorted(scored, key=lambda t: -t[1])[:8]:
            print(f"   {p:.3f} {'CALL ' if c[1] else 'other'} {c[3][:70]}")
    model.cpu()
    torch.onnx.export(model, torch.zeros(1, WIN), out, input_names=["audio"], output_names=["logit"], opset_version=17, dynamo=False)
    print("wrote", out)


if __name__ == "__main__":
    main()
