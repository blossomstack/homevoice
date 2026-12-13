# homevoice server. The wake word "小土豆" runs on sherpa-onnx's zh-en keyword
# spotter (Apache-2.0), linked statically into the binary; its model is fetched here.
FROM rust:1-trixie AS build
# cmake: libopus is built from source into the binary (opusic-sys).
RUN apt-get update && apt-get install -y --no-install-recommends cmake && rm -rf /var/lib/apt/lists/*
WORKDIR /src
COPY . .
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --release --locked -p homevoice-server \
    && cp target/release/homevoice-server /homevoice-server

FROM debian:trixie-slim
LABEL org.opencontainers.image.source=https://github.com/blossomstack/homevoice
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates curl \
    && rm -rf /var/lib/apt/lists/*
ARG KWS=sherpa-onnx-kws-zipformer-zh-en-3M-2025-12-20
ADD --checksum=sha256:68447f4fbc67e70eee3a93961f36e81e98f47aef73ce7e7ca00885c6cd3616a6 \
    https://github.com/k2-fsa/sherpa-onnx/releases/download/kws-models/${KWS}.tar.bz2 /tmp/kws.tar.bz2
RUN apt-get update && apt-get install -y --no-install-recommends bzip2 && rm -rf /var/lib/apt/lists/* \
    && mkdir -p /models/kws && tar xjf /tmp/kws.tar.bz2 -C /tmp \
    && cp /tmp/${KWS}/encoder-epoch-13-avg-2-chunk-16-left-64.int8.onnx /models/kws/encoder.int8.onnx \
    && cp /tmp/${KWS}/decoder-epoch-13-avg-2-chunk-16-left-64.onnx /models/kws/decoder.onnx \
    && cp /tmp/${KWS}/joiner-epoch-13-avg-2-chunk-16-left-64.int8.onnx /models/kws/joiner.int8.onnx \
    && cp /tmp/${KWS}/tokens.txt /models/kws/tokens.txt \
    && rm -rf /tmp/kws.tar.bz2 /tmp/${KWS}
# Voice detection for the transcript: Silero VAD v5.
ADD --checksum=sha256:6b99cbfd39246b6706f98ec13c7c50c6b299181f2474fa05cbc8046acc274396 \
    https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/silero_vad_v5.onnx /models/silero_vad_v5.onnx
RUN chmod -R a+rX /models
COPY --from=build /homevoice-server /usr/local/bin/homevoice-server
ENV HOMEVOICE_MODELS=/models HOMEVOICE_DATA=/data
EXPOSE 8795
HEALTHCHECK --interval=30s --timeout=3s CMD curl -fsS http://127.0.0.1:8795/health || exit 1
CMD ["homevoice-server"]
