# Training Potato's own wake-word model

Offline tooling (PyTorch, on a Mac); nothing here runs in Potato. The server runs the
result with tract (`crates/server/src/wake_model.rs`).

1. Copy the server's data (`voicetests/`, `missed/`, `audio/`, `wakeclips/`, and
   `utterances.json` from the utterances table) to `$POTATO_DATA`.
2. Export labeled clips: `POTATO_DATA=… cargo test --release -p homevoice-server --bin homevoice-server -- --ignored export_clips`
3. Train: `uv venv .venv && uv pip install torch numpy onnx onnxscript onnxruntime`, then
   `.venv/bin/python tools/wake/train_wake.py $POTATO_DATA/export $POTATO_DATA/train/wake.onnx`.
   It holds out some real calls and real talk and prints how it does on them.
4. Check tract matches: `tools/wake/parity.py`, then the ignored `matches_training` test.
5. Put the model at `<server data>/models/wake.onnx`; it is loaded at start.

The model runs in shadow (logs "own wake model would wake") until it beats the two-pass
transcript wake on real speech.
