FROM debian:trixie-slim
RUN apt-get update -qq && apt-get install -y -qq git cmake g++ make libvulkan-dev glslc glslang-tools spirv-headers mesa-vulkan-drivers vulkan-tools curl ca-certificates python3 libssl-dev >/dev/null && rm -rf /var/lib/apt/lists/*
RUN git clone -q --depth 1 https://github.com/ggml-org/llama.cpp /llama && cd /llama && cmake -B build -DGGML_VULKAN=1 -DCMAKE_BUILD_TYPE=Release -DLLAMA_CURL=OFF 2>&1 | grep -iE "error|vulkan" | head -5 && cmake --build build -j 8 --target llama-mtmd-cli llama-server 2>&1 | grep -iE " error" | head; ls build/bin
