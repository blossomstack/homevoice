#!/bin/sh
# Fetches the model on first start (into the /models volume, checked against pinned
# hashes), then serves it. ASR_MODEL=0.6b picks the smaller, faster model.
set -eu
base=https://huggingface.co/ggml-org
case "${ASR_MODEL:-1.7b}" in
  1.7b) repo=Qwen3-ASR-1.7B-GGUF; m=Qwen3-ASR-1.7B-Q8_0.gguf; m_sha=b7ca2746c8f766c40c0c20a386b88e8ef78fc5814e7e7e05e85c2b0f27d63137
        p=mmproj-Qwen3-ASR-1.7B-Q8_0.gguf; p_sha=67d5292b76d31034b39db1d106d7ddfaf332027d16b388999c1c985e316367e3 ;;
  0.6b) repo=Qwen3-ASR-0.6B-GGUF; m=Qwen3-ASR-0.6B-Q8_0.gguf; m_sha=${ASR_0_6B_SHA:-}
        p=mmproj-Qwen3-ASR-0.6B-Q8_0.gguf; p_sha=${ASR_0_6B_MMPROJ_SHA:-} ;;
  *) echo "ASR_MODEL must be 1.7b or 0.6b" >&2; exit 1 ;;
esac
fetch() { # file, sha256 (empty = unchecked)
  if [ ! -s "$MODEL_DIR/$1" ]; then
    echo "downloading $1"
    curl -fsSL -o "$MODEL_DIR/$1.part" "$base/$repo/resolve/main/$1"
    if [ -n "$2" ]; then echo "$2  $MODEL_DIR/$1.part" | sha256sum -c -; fi
    mv "$MODEL_DIR/$1.part" "$MODEL_DIR/$1"
  fi
}
mkdir -p "$MODEL_DIR"
fetch "$m" "$m_sha"
fetch "$p" "$p_sha"
# Two slots (each half of -c): a live wake check never waits behind a long batch
# (the voice test scoring, the retry sweep). -n caps any one answer (a looping model
# once ran for an hour); --cache-ram 0: clips never repeat, the prompt cache only ate 8 GB.
exec llama-server -m "$MODEL_DIR/$m" --mmproj "$MODEL_DIR/$p" -ngl 99 --host 0.0.0.0 --port 8080 -c 4096 -np 2 -n 448 --cache-ram 0 --temp 0
