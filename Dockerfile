# Build stages follow cargo-chef: the third-party crates are compiled in a
# layer of their own, keyed on the manifests and Cargo.lock only, so a change
# to xng's source rebuilds xng and nothing else. CI builds each platform on a
# runner of that architecture and keeps these layers in a registry cache
# (.github/workflows/docker.yml).
#
# The build stages always run on the build machine's own architecture
# ($BUILDPLATFORM). For amd64 and arm64 that is the image's architecture too.
# The armv7 image is cross-compiled (on arm64 in CI, or on amd64), because
# not every arm64 machine can run 32-bit ARM code and emulating the compiler
# takes most of an hour. Only the final stage's two short RUN steps execute
# armv7 code.
FROM --platform=$BUILDPLATFORM rust:bookworm AS chef

RUN apt-get update && apt-get install -y --no-install-recommends \
    pkg-config libssl-dev libclang-dev clang cmake \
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
# below source it, so the dependencies and xng are built the same way. The
# Bookworm's soapysdr-module-all includes Airspy R2/Mini, but no HF+
# driver. Enable native HF+ in both the cross and native builds.
# armv7 settings mirror packaging/build-linux-release.sh (armhf).
ARG TARGETARCH
RUN set -e; \
    if [ "$TARGETARCH" = "arm" ]; then \
        dpkg --add-architecture armhf; \
        apt-get update; \
        apt-get install -y --no-install-recommends \
            gcc-arm-linux-gnueabihf g++-arm-linux-gnueabihf \
            libsoapysdr-dev:armhf libairspyhf-dev:armhf libopus-dev:armhf; \
        rm -rf /var/lib/apt/lists/*; \
        rustup target add armv7-unknown-linux-gnueabihf; \
        mkdir -p /opt/libopus/lib; \
        ln -s /usr/lib/arm-linux-gnueabihf/libopus.a /opt/libopus/lib/; \
        { \
            echo 'export LIBOPUS_LIB_DIR=/opt/libopus'; \
            echo 'export CC_armv7_unknown_linux_gnueabihf=arm-linux-gnueabihf-gcc'; \
            echo 'export CXX_armv7_unknown_linux_gnueabihf=arm-linux-gnueabihf-g++'; \
            echo 'export AR_armv7_unknown_linux_gnueabihf=arm-linux-gnueabihf-ar'; \
            echo 'export CARGO_TARGET_ARMV7_UNKNOWN_LINUX_GNUEABIHF_LINKER=arm-linux-gnueabihf-gcc'; \
            echo 'export PKG_CONFIG_ALLOW_CROSS=1'; \
            echo 'export PKG_CONFIG_LIBDIR=/usr/lib/arm-linux-gnueabihf/pkgconfig:/usr/share/pkgconfig'; \
            echo 'export BINDGEN_EXTRA_CLANG_ARGS_armv7_unknown_linux_gnueabihf="--target=arm-linux-gnueabihf --sysroot=/usr/arm-linux-gnueabihf -idirafter /usr/include"'; \
            echo 'CARGO_ARGS="--features airspyhf --target armv7-unknown-linux-gnueabihf"'; \
            echo 'OUT=target/armv7-unknown-linux-gnueabihf/release/xng'; \
        } > /opt/xng-build-env; \
    else \
        apt-get update; \
        apt-get install -y --no-install-recommends libsoapysdr-dev libairspyhf-dev; \
        rm -rf /var/lib/apt/lists/*; \
        { \
            echo 'CARGO_ARGS="--features sherpa,airspyhf"'; \
            echo 'OUT=target/release/xng'; \
        } > /opt/xng-build-env; \
    fi

FROM chef AS planner
COPY . .
RUN cargo chef prepare --recipe-path recipe.json

FROM chef AS builder
COPY --from=planner /usr/src/app/recipe.json recipe.json
RUN . /opt/xng-build-env && \
    cargo chef cook --release --recipe-path recipe.json --bin xng $CARGO_ARGS
COPY . .
RUN . /opt/xng-build-env && \
    cargo build --release --bin xng $CARGO_ARGS && \
    readelf -d "$OUT" | grep -F 'libairspyhf.so' && \
    cp "$OUT" /usr/local/bin/xng

# SoapySDR module for SDRplay RSPs (SoapySDRPlay3, MIT license), built for
# the image's architecture. It compiles against SDRplay's API headers and
# library, fetched from sdrplay.com for this stage only: the image carries
# none of SDRplay's files. A device downloads the API itself once its owner
# accepts SDRplay's license (XNG_SDRPLAY_LICENSE, packaging/docker/entrypoint.sh).
FROM debian:bookworm-slim AS soapy-sdrplay
ARG SDRPLAY_API_VERSION=3.15.2
ARG SOAPY_SDRPLAY3_TAG=soapy-sdrplay3-0.5.3
ARG SOAPY_SDRPLAY3_COMMIT=6cc31316b730503cee3e30906ff1975175a16400
ARG SDRPLAY_API_URL=https://www.sdrplay.com/software/SDRplay_RSP_API-Linux-${SDRPLAY_API_VERSION}.run
RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates curl git g++ cmake make libsoapysdr-dev \
    && rm -rf /var/lib/apt/lists/*
WORKDIR /build
# SDRplay's files are removed in the same step: build caches export every
# layer, and none of SDRplay's files may be published.
RUN set -e; \
    curl -fsSL --retry 3 -o api.run "$SDRPLAY_API_URL"; \
    sh ./api.run --noexec --target api </dev/null >/dev/null 2>&1 \
        || sh ./api.run --accept --noexec --target api </dev/null >/dev/null; \
    lib="$(ls "api/$(dpkg --print-architecture)"/libsdrplay_api.so.* | head -n 1)"; \
    git clone -q --depth 1 --branch "$SOAPY_SDRPLAY3_TAG" https://github.com/pothosware/SoapySDRPlay3 src; \
    test "$(git -C src rev-parse HEAD)" = "$SOAPY_SDRPLAY3_COMMIT"; \
    cmake -S src -B b -DCMAKE_BUILD_TYPE=Release \
        -DLIBSDRPLAY_INCLUDE_DIRS=/build/api/inc -DLIBSDRPLAY_LIBRARIES="/build/$lib"; \
    cmake --build b -j"$(nproc)"; \
    mkdir -p /out; cp b/libsdrPlaySupport.so /out/; \
    cd /; rm -rf /build/api.run /build/api /build/b /build/src

# librtlsdr with RTL-SDR Blog V4 and V4L support (osmocom rtl-sdr 2.0.3,
# GPL-2.0-or-later), built for the image's architecture. Bookworm's
# librtlsdr0 is 0.6.0, which predates both: it tunes a V4 to the wrong
# frequencies. This one has the same soname (librtlsdr.so.0) and a superset
# of the interface, so Bookworm's SoapyRTLSDR module loads it unchanged from
# /opt/librtlsdr/lib, which the final stage puts first on the loader's path.
FROM debian:bookworm-slim AS librtlsdr
ARG LIBRTLSDR_TAG=v2.0.3
ARG LIBRTLSDR_COMMIT=797f8143266d983c56d8f35d2d442527529dd8a5
RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates git gcc libc6-dev cmake make pkg-config libusb-1.0-0-dev \
    && rm -rf /var/lib/apt/lists/*
WORKDIR /build
RUN set -e; \
    git clone -q --depth 1 --branch "$LIBRTLSDR_TAG" https://github.com/osmocom/rtl-sdr src; \
    test "$(git -C src rev-parse HEAD)" = "$LIBRTLSDR_COMMIT"; \
    cmake -S src -B b -DCMAKE_BUILD_TYPE=Release -DDETACH_KERNEL_DRIVER=ON; \
    cmake --build b -j"$(nproc)" --target rtlsdr; \
    mkdir -p /out/lib /out/doc; \
    cp -a b/src/librtlsdr.so* /out/lib/; \
    cp src/COPYING src/AUTHORS /out/doc/; \
    grep -q 'Blog V4L' /out/lib/librtlsdr.so.0

# libfobos (LGPL-2.1), which xng loads at run time for a RigExpert Fobos SDR,
# built for the image's architecture at the commit the script pins.
FROM debian:bookworm-slim AS libfobos
RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates git gcc libc6-dev cmake make pkg-config libusb-1.0-0-dev \
    && rm -rf /var/lib/apt/lists/*
WORKDIR /build
COPY packaging/build-libfobos.sh packaging/
COPY packaging/libfobos/ packaging/libfobos/
RUN packaging/build-libfobos.sh /out

FROM debian:bookworm-slim

# curl fetches SDRplay's API on devices that accept its license.
RUN apt-get update && apt-get install -y --no-install-recommends \
    libsoapysdr0.8 libairspyhf1 libusb-1.0-0 soapysdr-module-all ca-certificates curl \
    && rm -rf /var/lib/apt/lists/*

COPY --from=builder /usr/local/bin/xng /usr/local/bin/xng
# In place of Bookworm's librtlsdr 0.6.0 (see the librtlsdr stage). Its
# folder gets a loader entry of its own that sorts before every other:
# /usr/local/lib would not do, since on arm64 and armv7 the loader reads the
# system library folder (aarch64-linux-gnu.conf, arm-linux-gnueabihf.conf)
# before it (libc.conf). The check fails the build if SoapyRTLSDR would
# still load the old one.
COPY --from=librtlsdr /out/lib/ /opt/librtlsdr/lib/
COPY --from=librtlsdr /out/doc/ /usr/share/doc/librtlsdr-2.0.3/
RUN echo /opt/librtlsdr/lib > /etc/ld.so.conf.d/00-librtlsdr.conf && ldconfig && \
    ldd /usr/lib/*/SoapySDR/modules0.8/librtlsdrSupport.so | grep -F '/opt/librtlsdr/lib/librtlsdr.so.0'
COPY --from=libfobos /out/libfobos.so.0 /usr/local/lib/xng/libfobos.so.0
COPY --from=libfobos /out/LICENSE-libfobos.txt /usr/share/doc/xng/
COPY packaging/check-libfobos.sh /tmp/
# Off SoapySDR's search path until the entrypoint finds the SDRplay API.
COPY --from=soapy-sdrplay /out/libsdrPlaySupport.so /usr/local/lib/xng/soapy-sdrplay/
COPY packaging/docker/entrypoint.sh /usr/local/bin/xng-entrypoint
COPY packaging/docker/xng-sdrplay-api /usr/local/bin/xng-sdrplay-api
# The binary starts on this architecture with the libraries installed above.
RUN xng --version && \
    sh /tmp/check-libfobos.sh xng /usr/local/lib/xng/libfobos.so.0 && rm /tmp/check-libfobos.sh

# Downloaded speech-to-text models live here; the volume keeps them across
# container restarts (or mount your own: -v xng-models:/var/cache/xng).
ENV XDG_CACHE_HOME=/var/cache
# Station UUIDs (station-uuids.json) live on the volume, so they survive
# image updates.
ENV XNG_STATE_DIR=/var/cache/xng
VOLUME /var/cache/xng

ENTRYPOINT ["xng-entrypoint"]
CMD ["--version"]
