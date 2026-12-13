import json, sys, time, wave, numpy as np, sherpa_onnx as so
S="/b/set"; R=16000; rng=np.random.default_rng(7)
refs=json.load(open(f"{S}/refs.json"))
def load(n):
    w=wave.open(f"{S}/{n}.wav"); return np.frombuffer(w.readframes(w.getnframes()),dtype="<i2").astype(np.float32)/32768
speech=[load(n) for n in refs if not n.startswith("posnoisy")]
def pink(n):
    w=rng.normal(0,1,n); f=np.fft.rfft(w); f/=np.sqrt(np.arange(1,len(f)+1)); x=np.fft.irfft(f,n); return x/np.abs(x).max()
def clatter(n):
    x=np.zeros(n)
    for _ in range(int(n/R*3)):
        s=rng.integers(0,n-800); L=rng.integers(200,800); x[s:s+L]+=rng.normal(0,1,L)*np.exp(-np.arange(L)/120)
    return x/max(1e-9,np.abs(x).max())
def music(n):
    t=np.arange(n)/R; x=np.zeros(n)
    for k in range(0,n,R//2):
        for f in rng.choice([262,294,330,349,392,440,494,523],3): x[k:k+R//2]+=np.sin(2*np.pi*f*t[k:k+R//2])
    return x/np.abs(x).max()
noises={"fan":pink,"clatter":clatter,"music":music,"quiet":lambda n: rng.normal(0,1,n)}
levels={"fan":0.03,"clatter":0.2,"music":0.05,"quiet":0.002}
# 30 minutes: alternate background stretches and utterances (at 0 / -10 / -20 dB) over a running background
audio=[]; label=[]
total=0
while total<30*60*R:
    kind=rng.choice(list(noises)); gap=int(rng.uniform(1,8)*R)
    bg=noises[kind](gap)*levels[kind]; audio.append(bg); label.append(np.zeros(gap,bool))
    s=speech[rng.integers(len(speech))]*10**(rng.choice([0,-10,-20])/20)
    s=s+noises[kind](len(s))*levels[kind]
    audio.append(s); label.append(np.abs(np.convolve(s!=0, np.ones(1),"same"))>0)
    total+=gap+len(s)
x=np.concatenate(audio).astype(np.float32); y=np.concatenate(label)
# Ground truth speech = where the clean clip had energy (ignore its leading/trailing silence)
truth=np.zeros(len(x),bool); pos=0
for a,l in zip(audio,label):
    if l.any():
        e=np.convolve(np.abs(a), np.ones(400)/400,"same"); idx=np.nonzero(e>np.abs(a).max()*0.02)[0]
        if len(idx): truth[pos+idx[0]:pos+idx[-1]]=True
    pos+=len(a)
def run(cfg):
    v=so.VoiceActivityDetector(cfg, buffer_size_in_seconds=120); out=np.zeros(len(x),bool)
    t=time.process_time()
    win=cfg.ten_vad.window_size if cfg.ten_vad.model else cfg.silero_vad.window_size
    for i in range(0,len(x),win):
        v.accept_waveform(x[i:i+win])
        while not v.empty():
            s=v.front; out[s.start:s.start+len(s.samples)]=True; v.pop()
    v.flush()
    while not v.empty():
        s=v.front; out[s.start:s.start+len(s.samples)]=True; v.pop()
    cpu=time.process_time()-t
    hit=(out&truth).sum()/truth.sum(); fa=(out&~truth).sum()/(~truth).sum()
    # utterances missed entirely
    missed=0; n=0; pos=0
    for a,l in zip(audio,label):
        if l.any():
            n+=1
            if not out[pos:pos+len(a)].any(): missed+=1
        pos+=len(a)
    return hit,fa,missed,n,cpu
def silero(path):
    c=so.VadModelConfig(); c.silero_vad.model=path; c.silero_vad.min_silence_duration=0.3; c.silero_vad.min_speech_duration=0.2; c.sample_rate=R; return c
def ten(path):
    c=so.VadModelConfig(); c.ten_vad.model=path; c.ten_vad.min_silence_duration=0.3; c.ten_vad.min_speech_duration=0.2; c.sample_rate=R; return c
print(f"30 min test: {truth.sum()/R/60:.1f} min speech; background fan / clatter / music / quiet; speech at 0, -10, -20 dB")
for name,cfg in [("Silero v4","/b/silero_vad_v4.onnx"),("Silero v5","/b/silero_vad_v5.onnx"),("TEN VAD","/b/ten-vad.onnx")]:
    c = ten(cfg) if "TEN" in name else silero(cfg)
    hit,fa,missed,n,cpu=run(c)
    print(f"{name:10} speech caught {hit*100:5.1f}% | non-speech flagged {fa*100:5.1f}% | utterances missed {missed}/{n} | CPU {cpu/(len(x)/R)*100:.2f}% of one core")
