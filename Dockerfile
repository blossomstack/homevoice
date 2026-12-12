# homevoice server. The wake word models are openWakeWord's pretrained releases
# (CC BY-NC-SA 4.0: fine for a family assistant, not for anything sold).
FROM rust:1-trixie AS build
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
ADD --chmod=644 --checksum=sha256:ba2b0e0f8b7b875369a2c89cb13360ff53bac436f2895cced9f479fa65eb176f \
    https://github.com/dscripka/openWakeWord/releases/download/v0.5.1/melspectrogram.onnx /models/
ADD --chmod=644 --checksum=sha256:70d164290c1d095d1d4ee149bc5e00543250a7316b59f31d056cff7bd3075c1f \
    https://github.com/dscripka/openWakeWord/releases/download/v0.5.1/embedding_model.onnx /models/
ADD --chmod=644 --checksum=sha256:94a13cfe60075b132f6a472e7e462e8123ee70861bc3fb58434a73712ee0d2cb \
    https://github.com/dscripka/openWakeWord/releases/download/v0.5.1/hey_jarvis_v0.1.onnx /models/
COPY --from=build /homevoice-server /usr/local/bin/homevoice-server
ENV HOMEVOICE_MODELS=/models HOMEVOICE_DATA=/data
EXPOSE 8795
HEALTHCHECK --interval=30s --timeout=3s CMD curl -fsS http://127.0.0.1:8795/health || exit 1
CMD ["homevoice-server"]
