FROM debian:trixie-slim
RUN apt-get update -qq && apt-get install -y -qq git cmake g++ make libvulkan-dev glslc glslang-tools spirv-headers mesa-vulkan-drivers vulkan-tools curl ca-certificates python3 >/dev/null && rm -rf /var/lib/apt/lists/*
RUN git clone -q --depth 1 https://github.com/ggml-org/whisper.cpp /whisper && cd /whisper && cmake -B build -DGGML_VULKAN=1 -DCMAKE_BUILD_TYPE=Release 2>&1 | grep -iE "error|not found|vulkan" | head && cmake --build build -j 8 --target whisper-cli whisper-bench 2>&1 | grep -iE "error|warning: unused" | head -20; ls build/bin
