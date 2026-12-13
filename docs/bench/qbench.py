import base64, io, json, re, sys, time, wave, urllib.request, numpy as np, sherpa_onnx as so
S="/b/set"; label=sys.argv[1]; mins=int(sys.argv[2])
refs=json.load(open(f"{S}/refs.json"))
WAKE=re.compile(r"[小晓消笑肖筱]\s*土\s*豆")
def norm(s): return re.sub(r"[\W_]+","",s.lower())
def cer(ref,hyp):
    r,h=norm(ref),norm(hyp); d=list(range(len(h)+1))
    for i,a in enumerate(r,1):
        p,d[0]=d[0],i
        for j,b in enumerate(h,1): p,d[j]=d[j],min(d[j]+1,d[j-1]+1,p+(a!=b))
    return d[len(h)]/max(1,len(r))
def wav_bytes(x):
    b=io.BytesIO(); w=wave.open(b,"wb"); w.setnchannels(1); w.setsampwidth(2); w.setframerate(16000); w.writeframes((x*32767).astype("<i2").tobytes()); w.close(); return b.getvalue()
def asr(x):
    body={"messages":[{"role":"user","content":[{"type":"input_audio","input_audio":{"data":base64.b64encode(wav_bytes(x)).decode(),"format":"wav"}}]}],"temperature":0}
    r=json.load(urllib.request.urlopen(urllib.request.Request("http://127.0.0.1:8899/v1/chat/completions",data=json.dumps(body).encode(),headers={"Content-Type":"application/json"})))
    t=r["choices"][0]["message"]["content"]
    return re.sub(r"^language \w+<asr_text>","",t)
def load(n):
    w=wave.open(f"{S}/{n}.wav"); return np.frombuffer(w.readframes(w.getnframes()),dtype="<i2").astype(np.float32)/32768
clips={n:load(n) for n in refs}
t0=time.time(); hyp={n:asr(x) for n,x in clips.items()}; wall=time.time()-t0; dur=sum(len(x) for x in clips.values())/16000
g=lambda p:[cer(refs[n],h) for n,h in hyp.items() if n.startswith(p)]; avg=lambda l:sum(l)/len(l)*100
print(f"## {label} on GPU (Vulkan, llama-server)")
print(f"clips: {wall:.0f}s for {dur:.0f}s audio → {wall/dur*100:.0f}% of real time | CER zh {avg(g('acc_zh')):.1f}% en {avg(g('acc_en')):.1f}% mixed {avg(g('acc_mix')):.1f}%")
pos=[bool(WAKE.search(hyp[f'pos{i}'])) for i in range(5)]; posn=[bool(WAKE.search(hyp[f'posnoisy{i}'])) for i in range(5)]
print(f"wake 小土豆 clean {sum(pos)}/5, far+noisy {sum(posn)}/5 | false: {[n for n in hyp if n.startswith('neg') and WAKE.search(hyp[n])] or 'none'}")
for n in ("acc_mix0","acc_mix1","acc_en0","pos2","posnoisy2","posnoisy3","neg6"): print(f"   {n:10} {hyp[n]}")
cfg=so.VadModelConfig(); cfg.silero_vad.model="/b/silero_vad.onnx"; cfg.silero_vad.min_silence_duration=0.4; cfg.sample_rate=16000
v=so.VoiceActivityDetector(cfg, buffer_size_in_seconds=60); segs=[]
x=load("hour")[:mins*60*16000]
for i in range(0,len(x),512):
    v.accept_waveform(x[i:i+512])
    while not v.empty(): segs.append(np.array(v.front.samples)); v.pop()
t0=time.time(); fw=sum(1 for s in segs if WAKE.search(asr(s))); wall=time.time()-t0
print(f"{mins} min household audio ({sum(len(s) for s in segs)/16000/60:.1f} min speech, {len(segs)} utterances): {wall:.0f}s → {wall/(mins*60)*100:.0f}% of real time | false wakes {fw}")
