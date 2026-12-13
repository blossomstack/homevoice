# Benchmarks speech models for docs/listening.md. Runs in a container with sherpa-onnx and numpy:
#   docker run --rm -v asrbench:/b -v $PWD/docs/bench/bench.py:/bench.py asrbench python /bench.py <kws|sensevoice|paraformer|zipformer|qwen3> [threads] [kws threshold]
# /b holds the models (sherpa-onnx releases) and /b/set the test clips with refs.json.
import json, re, sys, time, wave, numpy as np, sherpa_onnx as so

import os; HM=int(os.environ.get("HM","60")); B="/b"; S="/b/set"; T=int(sys.argv[2]) if len(sys.argv)>2 else 1
refs=json.load(open(f"{S}/refs.json"))
def load(name):
    w=wave.open(f"{S}/{name}.wav"); x=np.frombuffer(w.readframes(w.getnframes()),dtype="<i2").astype(np.float32)/32768
    return x
clips={n:load(n) for n in refs}
WAKE=re.compile(r"[小晓消笑肖筱]\s*土\s*豆")
def norm(s): return re.sub(r"[\W_]+","",s.lower())
def cer(ref,hyp):
    r,h=norm(ref),norm(hyp); d=list(range(len(h)+1))
    for i,a in enumerate(r,1):
        p,d[0]=d[0],i
        for j,b in enumerate(h,1): p,d[j]=d[j],min(d[j]+1,d[j-1]+1,p+(a!=b))
    return d[len(h)]/max(1,len(r))

def offline(rec):
    def run(x):
        s=rec.create_stream(); s.accept_waveform(16000,x); rec.decode_stream(s); return s.result.text
    return run

def vad_segments(x):
    cfg=so.VadModelConfig(); cfg.silero_vad.model=f"{B}/silero_vad.onnx"; cfg.silero_vad.min_silence_duration=0.4; cfg.sample_rate=16000
    v=so.VoiceActivityDetector(cfg, buffer_size_in_seconds=60); segs=[]
    for i in range(0,len(x),512):
        v.accept_waveform(x[i:i+512])
        while not v.empty(): segs.append(np.array(v.front.samples)); v.pop()
    v.flush()
    while not v.empty(): segs.append(np.array(v.front.samples)); v.pop()
    return segs

def report(name, run, hour_minutes):
    cpu=0; dur=0; rows=[]
    for n,x in clips.items():
        t=time.process_time(); hyp=run(x); cpu+=time.process_time()-t; dur+=len(x)/16000
        rows.append((n,hyp))
    acc=[cer(refs[n],h) for n,h in rows if n.startswith("acc")]
    accz=[cer(refs[n],h) for n,h in rows if n.startswith("acc_zh")]
    acce=[cer(refs[n],h) for n,h in rows if n.startswith("acc_en")]
    accm=[cer(refs[n],h) for n,h in rows if n.startswith("acc_mix")]
    pos=[bool(WAKE.search(h)) for n,h in rows if n.startswith("pos")]
    posn=[bool(WAKE.search(h)) for n,h in rows if n.startswith("posnoisy")]
    negs=[n for n,h in rows if n.startswith("neg") and WAKE.search(h)]
    # an hour of everyday speech, cut by VAD like a 24h pipeline would
    x=load("hour")[:hour_minutes*60*16000]
    t=time.process_time(); segs=vad_segments(x); vcpu=time.process_time()-t
    fw=0; t=time.process_time()
    for sgm in segs:
        if WAKE.search(run(sgm)): fw+=1
    hcpu=time.process_time()-t
    speech=sum(len(s) for s in segs)/16000
    print(f"## {name} ({T} thread{'s' if T>1 else ''})")
    print(f"clips: CPU {cpu/dur*100:.1f}% of real time | CER zh {np.mean(accz)*100:.1f}% en {np.mean(acce)*100:.1f}% mixed {np.mean(accm)*100:.1f}%")
    print(f"wake 小土豆 clean {sum(pos[:5])}/5, far+noisy {sum(posn)}/5 | false wake clips: {negs or 'none'}")
    print(f"{hour_minutes} min household audio: {speech/60:.1f} min speech, VAD {vcpu:.1f}s CPU, ASR {hcpu:.1f}s CPU → {(vcpu+hcpu)/(hour_minutes*60)*100:.1f}% of one core continuous, {fw} false wakes")
    for n,h in rows:
        if n.startswith(("acc_mix","pos2","posnoisy","acc_en0","neg6")): print(f"   {n:10} {h}")
    sys.stdout.flush()

which=sys.argv[1]
if which=="sensevoice":
    d=f"{B}/sherpa-onnx-sense-voice-zh-en-ja-ko-yue-int8-2025-09-09"
    report("SenseVoice small int8", offline(so.OfflineRecognizer.from_sense_voice(model=f"{d}/model.int8.onnx",tokens=f"{d}/tokens.txt",num_threads=T,use_itn=True)), HM)
elif which=="paraformer":
    d=f"{B}/sherpa-onnx-paraformer-zh-int8-2025-10-07"
    report("Paraformer-zh int8", offline(so.OfflineRecognizer.from_paraformer(paraformer=f"{d}/model.int8.onnx",tokens=f"{d}/tokens.txt",num_threads=T)), HM)
elif which=="qwen3":
    d=f"{B}/sherpa-onnx-qwen3-asr-0.6B-int8-2026-03-25"
    report("Qwen3-ASR 0.6B int8", offline(so.OfflineRecognizer.from_qwen3_asr(conv_frontend=f"{d}/conv_frontend.onnx",encoder=f"{d}/encoder.int8.onnx",decoder=f"{d}/decoder.int8.onnx",tokenizer=f"{d}/tokenizer",num_threads=T)), HM)
elif which=="zipformer":
    d=f"{B}/sherpa-onnx-streaming-zipformer-zh-int8-2025-06-30"
    rec=so.OnlineRecognizer.from_transducer(tokens=f"{d}/tokens.txt",encoder=f"{d}/encoder.int8.onnx",decoder=f"{d}/decoder.onnx",joiner=f"{d}/joiner.int8.onnx",num_threads=T)
    def run(x):
        s=rec.create_stream()
        for i in range(0,len(x),1600):
            s.accept_waveform(16000,x[i:i+1600])
            while rec.is_ready(s): rec.decode_stream(s)
        s.accept_waveform(16000,np.zeros(8000,dtype=np.float32)); s.input_finished()
        while rec.is_ready(s): rec.decode_stream(s)
        return rec.get_result(s)
    report("Streaming Zipformer zh int8", run, HM)
elif which=="kws":
    d=f"{B}/sherpa-onnx-kws-zipformer-zh-en-3M-2025-12-20"
    open("/tmp/kw.txt","w").write("x iǎo t ǔ d òu @小土豆\n")
    th=float(sys.argv[3]) if len(sys.argv)>3 else 0.25
    k=so.KeywordSpotter(tokens=f"{d}/tokens.txt",encoder=f"{d}/encoder-epoch-13-avg-2-chunk-16-left-64.int8.onnx",decoder=f"{d}/decoder-epoch-13-avg-2-chunk-16-left-64.onnx",joiner=f"{d}/joiner-epoch-13-avg-2-chunk-16-left-64.int8.onnx",num_threads=T,keywords_file="/tmp/kw.txt",keywords_threshold=th)
    def spot(x, delays=None):
        s=k.create_stream(); hits=0; x=np.concatenate([x,np.zeros(16000,dtype=np.float32)])
        for i in range(0,len(x),1600):
            s.accept_waveform(16000,x[i:i+1600])
            while k.is_ready(s):
                k.decode_stream(s)
                if k.get_result(s):
                    hits+=1; k.reset_stream(s)
                    if delays is not None: delays.append((i+1600)/16000)
        return hits
    cpu=0; dur=0; res={}
    for n,x in clips.items():
        dl=[]; t=time.process_time(); res[n]=(spot(x,dl),dl); cpu+=time.process_time()-t; dur+=len(x)/16000
    pos=[res[f"pos{i}"][0]>0 for i in range(5)]; posn=[res[f"posnoisy{i}"][0]>0 for i in range(5)]
    negs=[n for n in res if n.startswith(("neg","acc")) and res[n][0]>0]
    # latency: detection time minus where 小土豆 ends (standalone clips: end of the speech)
    lat=[]
    for i in (0,1,4):
        x=clips[f"pos{i}"]; end=np.nonzero(np.abs(x)>0.01)[0][-1]/16000
        if res[f"pos{i}"][1]: lat.append(res[f"pos{i}"][1][0]-end)
    x=load("hour"); t=time.process_time(); fw=spot(x); hc=time.process_time()-t
    print(f"## Keyword spotter zh-en 3M, 小土豆, threshold {th}")
    print(f"clips CPU {cpu/dur*100:.1f}% of real time | wake clean {sum(pos)}/5, far+noisy {sum(posn)}/5 | false on clips: {negs or 'none'}")
    print(f"detect delay after the phrase ends: {', '.join(f'{l:.2f}s' for l in lat)} (100 ms audio chunks)")
    print(f"60 min household audio: {hc:.1f}s CPU → {hc/36:.1f}% of one core, {fw} false wakes")
