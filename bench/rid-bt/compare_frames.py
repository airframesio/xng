"""Compare remoteid-replay `frames` output with xng's JSONL, frame by frame.

A frame is (transmitter address, message counter, payload bytes). xng only
writes frames that decode to a message, so its frames must appear in the
reference's list in the same order; whatever the reference lists beyond
that is reported, split into all-zero message packs and anything else.
Exits 1 if xng has a frame the reference lacks, or misses a non-empty one.
"""
import json
import sys

name, ref_path, xng_path = sys.argv[1:4]
ref = [json.loads(line) for line in open(ref_path)]
ref = [(r["addr"], r["counter"], r["payload_hex"]) for r in ref if r["link"] == "ble"]
xng = []
for line in open(xng_path):
    m = json.loads(line)
    if m["body"].get("type") != "drone":
        continue
    link = m["body"]["details"]["link"]
    xng.append((link["address"], link["counter"], m["raw"]))

i = 0
ref_only = []
for frame in ref:
    if i < len(xng) and xng[i] == frame:
        i += 1
    else:
        ref_only.append(frame)
empty = sum(1 for f in ref_only if set(f[2][6:]) <= {"0"})
xng_only = len(xng) - i
print(
    f"{name}: reference {len(ref)} frames, xng {len(xng)} messages, "
    f"{i} identical in order, reference-only {len(ref_only)} "
    f"({empty} all-zero packs), xng-only {xng_only}"
)
sys.exit(1 if xng_only or len(ref_only) != empty else 0)
