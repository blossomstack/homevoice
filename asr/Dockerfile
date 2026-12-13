# The transcript's speech recognizer: Qwen3-ASR in llama.cpp's server, on the homelab's
# Radeon Vega iGPU through Vulkan (Mesa RADV; ROCm doesn't support the chip). Run with
# --device /dev/dri. See docs/listening.md for why this model and this route.
FROM debian:trixie-slim AS build
RUN apt-get update && apt-get install -y --no-install-recommends git cmake g++ make ca-certificates \
    libvulkan-dev glslc glslang-tools spirv-headers && rm -rf /var/lib/apt/lists/*
ARG LLAMA_CPP=6790357d4f99d81e3ead72b4e7f64e33467d6066
RUN git clone https://github.com/ggml-org/llama.cpp /llama && cd /llama && git checkout ${LLAMA_CPP} \
    && cmake -B build -DGGML_VULKAN=1 -DLLAMA_CURL=OFF -DBUILD_SHARED_LIBS=OFF -DCMAKE_BUILD_TYPE=Release \
    && cmake --build build -j "$(nproc)" --target llama-server

FROM debian:trixie-slim
LABEL org.opencontainers.image.source=https://github.com/blossomstack/homevoice
RUN apt-get update && apt-get install -y --no-install-recommends libvulkan1 mesa-vulkan-drivers libgomp1 curl ca-certificates \
    && rm -rf /var/lib/apt/lists/*
COPY --from=build /llama/build/bin/llama-server /usr/local/bin/llama-server
COPY entrypoint.sh /entrypoint.sh
ENV MODEL_DIR=/models
EXPOSE 8080
HEALTHCHECK --interval=30s --timeout=5s --start-period=10m CMD curl -fsS http://127.0.0.1:8080/health || exit 1
ENTRYPOINT ["/entrypoint.sh"]
