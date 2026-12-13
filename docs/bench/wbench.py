import json, re, subprocess, sys, time, wave, os
B="/b"; S="/b/set"; model=sys.argv[1]; gpu=sys.argv[2]=="gpu"; mins=int(sys.argv[3]) if len(sys.argv)>3 else 3
refs=json.load(open(f"{S}/refs.json"))
WAKE=re.compile(r"[小晓消笑肖筱]\s*土\s*豆")
def norm(s): return re.sub(r"[\W_]+","",s.lower())
def cer(ref,hyp):
    r,h=norm(ref),norm(hyp); d=list(range(len(h)+1))
    for i,a in enumerate(r,1):
        p,d[0]=d[0],i
        for j,b in enumerate(h,1): p,d[j]=d[j],min(d[j]+1,d[j-1]+1,p+(a!=b))
    return d[len(h)]/max(1,len(r))
base=["/whisper/build/bin/whisper-cli","-m",f"{B}/{model}","-t","4","-l","auto","-nt","--prompt","以下是普通话和英语的句子。"]
if not gpu: base.append("-ng")
def run(path, extra=()):
    out=subprocess.run(base+list(extra)+["-f",path],capture_output=True,text=True)
    return " ".join(l.strip() for l in out.stdout.splitlines() if l.strip())
t0=time.time(); hyp={n:run(f"{S}/{n}.wav") for n in refs}; wall=time.time()-t0
dur=sum(wave.open(f"{S}/{n}.wav").getnframes()/16000 for n in refs)
g=lambda p:[cer(refs[n],h) for n,h in hyp.items() if n.startswith(p)]
avg=lambda l:sum(l)/len(l)*100
print(f"## Whisper {model} on {'GPU (Vulkan)' if gpu else 'CPU 4 threads'}")
print(f"clips: {wall:.0f}s wall for {dur:.0f}s audio (one process per clip, model load included) | CER zh {avg(g('acc_zh')):.1f}% en {avg(g('acc_en')):.1f}% mixed {avg(g('acc_mix')):.1f}%")
pos=[bool(WAKE.search(hyp[f'pos{i}'])) for i in range(5)]; posn=[bool(WAKE.search(hyp[f'posnoisy{i}'])) for i in range(5)]
print(f"wake 小土豆 clean {sum(pos)}/5, far+noisy {sum(posn)}/5 | false: {[n for n in hyp if n.startswith('neg') and WAKE.search(hyp[n])] or 'none'}")
for n in ("acc_mix0","acc_mix1","acc_en0","pos2","posnoisy2","posnoisy3","neg6"): print(f"   {n:10} {hyp[n]}")
# household audio through whisper.cpp's own Silero VAD, the way a 24h pipeline would run it
w=wave.open(f"{S}/hour.wav"); x=w.readframes(mins*60*16000); o=wave.open("/tmp/part.wav","wb"); o.setnchannels(1); o.setsampwidth(2); o.setframerate(16000); o.writeframes(x); o.close()
t0=time.time(); txt=run("/tmp/part.wav",["--vad","-vm",f"{B}/ggml-silero-v5.1.2.bin"]); wall=time.time()-t0
print(f"{mins} min household audio with VAD: {wall:.0f}s wall → {wall/(mins*60)*100:.0f}% of real time | false wakes: {len(WAKE.findall(txt))}")
