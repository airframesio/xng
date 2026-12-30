#!/usr/bin/env bash
# Print images.json for a release: every image in the folder, with its size and
# hash, and the part of it that updates a board over Wi-Fi or Bluetooth.
#
#   mini/release-index.sh dist > dist/images.json
set -euo pipefail
dist=$(cd "$1" && pwd)
cd "$(dirname "$0")"
# The firmware follows the boot loader and partition table.
offset=65536
version=$(sed -n '/^\[workspace.package\]/,/^$/s/^version = "\(.*\)"/\1/p' Cargo.toml)

hash() { sha256sum | cut -d' ' -f1; }
jq -r '.[] | [.image, .product, .idf // "-"] | @tsv' images.json | while IFS=$'\t' read -r image product idf; do
  file="$product-$version-$image.bin"
  size=$(stat -c %s "$dist/$file")
  entry=$(jq -n --arg image "$image" --arg file "$file" --argjson size "$size" --arg sha256 "$(hash < "$dist/$file")" '$ARGS.named')
  # The ESP-IDF images take no updates yet.
  if [ "$idf" = - ]; then
    # Boards refuse firmware that does not carry their image's name.
    name=$(tail -c "+$((offset + 81))" "$dist/$file" | head -c 32 | tr -d '\0' || true)
    if [ "$name" != "$image" ]; then
      echo "$file holds firmware for '$name'" >&2
      exit 1
    fi
    entry=$(jq --argjson offset $offset --argjson size $((size - offset)) \
      --arg sha256 "$(tail -c "+$((offset + 1))" "$dist/$file" | hash)" '.update = $ARGS.named' <<<"$entry")
  fi
  echo "$entry"
done | jq -s --arg version "$version" '{$version, images: .}'
