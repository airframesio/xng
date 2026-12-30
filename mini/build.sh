#!/usr/bin/env bash
# Build one firmware image (or all of them) into mini/dist, ready to flash at
# address 0. The images are listed in images.json.
#
#   mini/build.sh                      list the images
#   mini/build.sh esp32-c5-devkitc-1   build one
#   mini/build.sh all
#
# Needs jq, espflash and a Rust toolchain with the chip's target; the ESP32-S3
# needs Espressif's toolchain (`espup install`). The images with an `idf` entry
# need ESP-IDF 5.5 instead of espflash (`. export.sh`). See README.md.
set -euo pipefail
cd "$(dirname "$0")"

want=${1:-}
if [ -z "$want" ]; then
  jq -r '.[] | "\(.image)\t\(.about)"' images.json
  exit 0
fi

version=$(sed -n '/^\[workspace.package\]/,/^$/s/^version = "\(.*\)"/\1/p' Cargo.toml)
rows=$(jq -r --arg want "$want" \
  '.[] | select($want == "all" or .image == $want) | [.image, .product, .chip, .target // "-", .features // "-", .flash, .idf // "-"] | @tsv' images.json)
if [ -z "$rows" ]; then
  echo "no image called $want; run $0 to list them" >&2
  exit 1
fi

mkdir -p dist
while IFS=$'\t' read -r image product chip target features flash idf; do
  if [ "$idf" != - ]; then
    echo "== $image"
    out="$PWD/target/idf/$image"
    # A stale sdkconfig would win over changed defaults.
    rm -f "$out/sdkconfig"
    idf.py -C firmware-p4 -B "$out" -DSDKCONFIG="$out/sdkconfig" -DSDKCONFIG_DEFAULTS="$idf" build </dev/null
    (cd "$out" && esptool.py --chip "$chip" merge_bin -o image.bin @flash_args)
    mv "$out/image.bin" "dist/$product-$version-$image.bin"
    continue
  fi
  toolchain=()
  case "$target" in
    # Xtensa is not in upstream LLVM: Espressif's compiler, and a core library
    # built from source.
    xtensa-*) toolchain=(+esp -Zbuild-std=core,alloc) ;;
  esac
  echo "== $image"
  cargo ${toolchain[0]+"${toolchain[0]}"} build --locked --release -p xng-mini \
    --target "$target" --features "$features" ${toolchain[1]+"${toolchain[1]}"} </dev/null
  elf="${CARGO_TARGET_DIR:-target}/$target/release/xng-mini"
  # Boot loader, partition table and application in one file.
  espflash save-image --chip "$chip" --flash-size "$flash" --merge --skip-padding \
    --partition-table partitions.csv "$elf" "dist/$product-$version-$image.bin" </dev/null
done <<<"$rows"
ls -l dist
