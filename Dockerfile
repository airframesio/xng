# Build stages follow cargo-chef: the third-party crates are compiled in a
# layer of their own, keyed on the manifests and Cargo.lock only, so a change
# to xng's source rebuilds xng and nothing else. CI builds each platform on a
# runner of that architecture and keeps these layers in a registry cache
# (.github/workflows/docker.yml).
FROM rust:bookworm AS chef

RUN apt-get update && apt-get install -y --no-install-recommends \
    pkg-config libssl-dev libclang-dev protobuf-compiler cmake \
    libsoapysdr-dev \
    && rm -rf /var/lib/apt/lists/*
RUN cargo install cargo-chef --locked --version 0.1.78

WORKDIR /usr/src/app

# Local speech-to-text (sherpa-onnx) so `--transcribe` works out of the box.
# sherpa-onnx ships no 32-bit ARM library, so the armv7 image goes without it
# (transcripts there need --whisper-url).
#
# 32-bit ARM also cannot build the Opus source bundled with audiopus_sys: its
# CMake enables the NEON intrinsics files without -mfpu=neon, and GCC refuses
# them ("target specific option mismatch"). There xng links Debian's static
# libopus.a instead: LIBOPUS_LIB_DIR wins over building from source (it names
# a prefix, and audiopus_sys looks in its lib/), and OPUS_STATIC from
# .cargo/config.toml keeps it static, so the image still needs no libopus at
# run time.
#
# /opt/xng-build-env holds the per-architecture settings; both cargo steps
# below source it, so the dependencies and xng are built the same way.
ARG TARGETARCH
RUN set -e; \
    if [ "$TARGETARCH" = "arm" ]; then \
        apt-get update; \
        apt-get install -y --no-install-recommends libopus-dev; \
        rm -rf /var/lib/apt/lists/*; \
        mkdir -p /opt/libopus/lib; \
        ln -s "/usr/lib/$(gcc -dumpmachine)/libopus.a" /opt/libopus/lib/; \
        echo 'export LIBOPUS_LIB_DIR=/opt/libopus' > /opt/xng-build-env; \
        echo 'FEATURES=""' >> /opt/xng-build-env; \
    else \
        echo 'FEATURES="--features sherpa"' > /opt/xng-build-env; \
    fi

FROM chef AS planner
COPY . .
RUN cargo chef prepare --recipe-path recipe.json

FROM chef AS builder
COPY --from=planner /usr/src/app/recipe.json recipe.json
RUN . /opt/xng-build-env && \
    cargo chef cook --release --recipe-path recipe.json --bin xng $FEATURES
COPY . .
RUN . /opt/xng-build-env && \
    cargo build --release --bin xng $FEATURES

FROM debian:bookworm-slim

RUN apt-get update && apt-get install -y --no-install-recommends \
    libsoapysdr0.8 soapysdr-module-all ca-certificates \
    && rm -rf /var/lib/apt/lists/*

COPY --from=builder /usr/src/app/target/release/xng /usr/local/bin/xng

# Downloaded speech-to-text models live here; the volume keeps them across
# container restarts (or mount your own: -v xng-models:/var/cache/xng).
ENV XDG_CACHE_HOME=/var/cache
# Station UUIDs (station-uuids.json) live on the volume, so they survive
# image updates.
ENV XNG_STATE_DIR=/var/cache/xng
VOLUME /var/cache/xng

ENTRYPOINT ["xng"]
CMD ["--version"]
