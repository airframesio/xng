#!/usr/bin/env python3
"""Write the xng-corpus manifest for the drone-rf excerpts.

  corpus.py DATA OUT

DATA is the folder fetch_rfuav.py filled; OUT becomes `iq/dronerf/` of
airframesio/xng-corpus: `manifest.jsonl` (one line per excerpt with its
checksum and where in RFUAV it came from) and `SOURCES.md`. The excerpts
themselves are about 0.4 GB each, so they are not copied: with the manifest,
`fetch_rfuav.py` rebuilds them and the checksums prove they are the same.
"""
import glob, hashlib, json, os, re, sys

RATE = 100_000_000
SOURCES = """# drone-rf corpus sources

## RFUAV excerpts (`enr/`, `test/`, `val/`)

- Origin: RFUAV, https://huggingface.co/datasets/BEBO0o/RFUAV
  (code and description: https://github.com/kitoweeknd/RFUAV).
- Paper: Shi et al., "RFUAV: A Benchmark Dataset for Unmanned Aerial Vehicle
  Detection and Identification", arXiv 2503.09033.
- License: Apache-2.0. Attribution as above.
- Recorded with a USRP X310 at 100 MS/s, complex float32, one-second files,
  one RAR5 archive per drone or controller.
- Changes: each file here is the first part (see `seconds` in the manifest)
  of one one-second member, otherwise untouched. `enr` is the first second
  of a recording folder, `test` the last, `val` the middle one.
- Rebuild: `bench/dronerf/fetch_rfuav.py DIR` in airframesio/xng fetches
  exactly these members; `manifest.jsonl` has the SHA-256 of each.

## Fixture slices (`fixtures/`)

The three files in `crates/xng-mode-dronerf/tests/data` of airframesio/xng:
single bursts cut from the excerpts above, shifted, filtered, decimated and
stored as signed 8-bit I/Q. See the README next to them.
"""


def sha(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        while chunk := f.read(1 << 24):
            h.update(chunk)
    return h.hexdigest()


def center(data, tag):
    """RF centre from the recording's XML sidecar. A few sidecars do not
    extract; then another setting of the same device is used, then 2.44 GHz
    (the dataset's usual centre). Returns (hz, read_from_own_sidecar)."""
    slug = tag.partition("@")[0]
    own = [os.path.join(data, "meta", t + ".xml") for t in (tag, slug)]
    for p in own + sorted(glob.glob(os.path.join(data, "meta", slug + "@*.xml"))):
        if os.path.exists(p):
            m = re.search(r"<CenterFrequency>([0-9.]+)", open(p, errors="replace").read())
            if m:
                return int(float(m.group(1))), p in own
    return 2_440_000_000, False


def main():
    data, out = sys.argv[1], sys.argv[2]
    os.makedirs(out, exist_ok=True)
    devices = json.load(open(os.path.join(os.path.dirname(os.path.abspath(__file__)), "devices.json")))
    with open(os.path.join(out, "manifest.jsonl"), "w") as man:
        for s in ("enr", "test", "val"):
            for f in sorted(glob.glob(os.path.join(data, s, "*.cf32"))):
                tag = os.path.basename(f)[:-5]
                slug, _, variant = tag.partition("@")
                size = os.path.getsize(f)
                make, model = devices.get(slug, ["", ""])
                hz, own = center(data, tag)
                man.write(json.dumps({
                    "file": f"{s}/{tag}.cf32", "mode": "drone-rf", "format": "cf32", "rate": RATE,
                    "center": hz, "center_from_sidecar": own, "bytes": size, "seconds": size / 8 / RATE,
                    "sha256": sha(f), "set": s, "device": slug, "variant": variant, "make": make, "model": model,
                    "stored": False,
                    "source": {"dataset": "BEBO0o/RFUAV", "member": open(f[:-5] + ".src").read().strip()},
                    "what": "off-air, RFUAV excerpt",
                }) + "\n")
    with open(os.path.join(out, "SOURCES.md"), "w") as f:
        f.write(SOURCES)


if __name__ == "__main__":
    main()
