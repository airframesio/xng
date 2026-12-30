#!/bin/bash
# Build libfobos, the RigExpert Fobos SDR's library, at the revision xng was
# written against. xng loads it at run time, so the packages carry it as a
# file of its own, which its licence (LGPL-2.1) asks for: anyone can put
# their own build in its place.
#
#   packaging/build-libfobos.sh OUTPUT_DIR
#
# OUTPUT_DIR gets the library (libfobos.so.0, libfobos.0.dylib or fobos.dll)
# and its licence. Needs git and cmake; on Linux and macOS also pkg-config
# and libusb-1.0's development files. On Windows (Git Bash, Visual Studio)
# libusb's own release is downloaded and its DLL put beside fobos.dll.
# LIBFOBOS_CC names the C compiler for a cross build.
set -euo pipefail

COMMIT=1e0fab3d361ee553faa88f67d2ef0ae502483151 # v2.4.1
LIBUSB=1.0.29
LIBUSB_SHA256=964a38152ca9a104cd00ec8d2f0617b89cd814f9b635e29763c68563d951521d

OUT=${1:?usage: build-libfobos.sh OUTPUT_DIR}
mkdir -p "$OUT"
OUT=$(cd "$OUT" && pwd)
WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT

git init -q "$WORK/src"
for try in 1 2 3; do
  git -C "$WORK/src" fetch -q --depth 1 https://github.com/rigexpert/libfobos "$COMMIT" && break
  [ "$try" = 3 ] && { echo "cannot fetch libfobos" >&2; exit 1; }
  sleep $((try * 5))
done
git -C "$WORK/src" -c advice.detachedHead=false checkout -q "$COMMIT"

ARGS=(-DCMAKE_BUILD_TYPE=Release)
case "$(uname -s)" in
  MINGW* | MSYS*)
    # The Windows system's architecture: bash itself may be emulated.
    case "${PROCESSOR_ARCHITEW6432:-$PROCESSOR_ARCHITECTURE}-${RUNNER_ARCH:-}" in
      ARM64-* | *-ARM64) ARGS+=(-A ARM64); DLL=MinGW-llvm-aarch64/dll/libusb-1.0.dll; LIB=MinGW-llvm-aarch64/static/libusb-1.0.dll.a ;;
      *) ARGS+=(-A x64); DLL=VS2022/MS64/dll/libusb-1.0.dll; LIB=VS2022/MS64/dll/libusb-1.0.lib ;;
    esac
    curl -fsSL --retry 4 -o "$WORK/libusb.7z" \
      "https://github.com/libusb/libusb/releases/download/v$LIBUSB/libusb-$LIBUSB.7z"
    echo "$LIBUSB_SHA256  $WORK/libusb.7z" | sha256sum -c -
    (cd "$WORK" && 7z x -y -olibusb libusb.7z >/dev/null)
    mkdir "$WORK/usb"
    cp "$WORK/libusb/$DLL" "$WORK/usb/libusb-1.0.dll"
    cp "$WORK/libusb/$LIB" "$WORK/usb/libusb-1.0.lib"
    ARGS+=("-DLIBUSB_INCLUDE_DIRS=$(cygpath -m "$WORK/libusb/include")" "-DLIBUSB_LIBRARIES=$(cygpath -m "$WORK/usb")")
    ;;
  *)
    pkg-config --exists --print-errors libusb-1.0
    EXT=so
    if [ "$(uname -s)" = Darwin ]; then
      EXT=dylib
      ARGS+=(-DCMAKE_OSX_DEPLOYMENT_TARGET=11.0)
    fi
    ARGS+=("-DLIBUSB_INCLUDE_DIRS=$(pkg-config --variable=includedir libusb-1.0)/libusb-1.0"
      "-DLIBUSB_LIBRARIES=$(pkg-config --variable=libdir libusb-1.0)/libusb-1.0.$EXT")
    [ -n "${LIBFOBOS_CC:-}" ] && ARGS+=("-DCMAKE_C_COMPILER=$LIBFOBOS_CC")
    ;;
esac
cmake -S "$WORK/src" -B "$WORK/build" "${ARGS[@]}"
cmake --build "$WORK/build" --config Release --target libfobos

HERE=$(cd "$(dirname "$0")" && pwd)
case "$(uname -s)" in
  MINGW* | MSYS*)
    cp "$(find "$WORK/build" -name fobos.dll | head -1)" "$OUT/fobos.dll"
    cp "$WORK/usb/libusb-1.0.dll" "$OUT/"
    ;;
  Darwin) cp "$WORK/build/libfobos.0.dylib" "$OUT/" ;;
  *) cp "$WORK/build/libfobos.so.0" "$OUT/" ;;
esac
{
  cat "$HERE/libfobos/NOTICE.txt"
  echo
  cat "$WORK/src/LICENSE"
} | tr -d '\r' > "$OUT/LICENSE-libfobos.txt"
ls -l "$OUT"
