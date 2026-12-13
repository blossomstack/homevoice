# Reference logits from the exported ONNX for a few real windows (the Rust tract test
# must match): parity.json = [{"file", "offset", "logit"}].
import json, os, sys, numpy as np
sys.path.insert(0, os.path.dirname(__file__))
from train_wake import read_wav, WIN
import onnxruntime as ort
model, export = sys.argv[1], sys.argv[2]
sess = ort.InferenceSession(model)
out = []
for name in ["real_pos_", "real_neg", "syn_pos_near"]:
    d = os.path.join(export, name); f = sorted(os.listdir(d))[0]
    x = read_wav(os.path.join(d, f))
    x = np.pad(x, (max(0, WIN - len(x)), 0))[:WIN].astype(np.float32)
    logit = float(sess.run(None, {"audio": x[None, :]})[0][0])
    out.append({"file": os.path.join(name, f), "offset": 0, "logit": logit})
json.dump(out, open(os.path.join(os.path.dirname(model), "parity.json"), "w"), indent=1)
print(out)
