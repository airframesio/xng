#!/usr/bin/env bash
# Print the GitHub release notes for a tag: what changed, from
# mini/releases/<tag>.md, then the images and how to flash them.
set -euo pipefail
cd "$(dirname "$0")"
tag=$1
cat "releases/$tag.md"
cat <<EOF

## Images

| Image | For |
|---|---|
$(jq -r --arg v "${tag#mini-v}" '.[] | "| `xng-mini-\($v)-\(.image).bin` | \(.about) |"' images.json)

Each image holds the boot loader, partition table and firmware, and is written
at address 0:

\`\`\`bash
espflash write-bin 0x0 xng-mini-${tag#mini-v}-<image>.bin
\`\`\`

Then let xng read the board's serial port. Wiring, ports and the line format
are in the [xng-mini README](https://github.com/airframesio/xng/blob/$tag/mini/README.md).

xng-mini has its own version and schedule; for xng itself see the
[latest xng release](https://github.com/airframesio/xng/releases/latest).
EOF
