#!/usr/bin/env python3
"""Fetch the Tampere University drone recordings named in the corpus manifest.

  XNG_CORPUS=../xng-corpus python3 bench/dronelink/fetch_tampere.py [name-part ...]

Reads $XNG_CORPUS/iq/drone-link/manifest.jsonl and downloads every row that
has a `url` and is not on disk yet (or only the rows whose file name holds
one of the given parts), then checks the SHA-256. 8.6 GB in all.

Source: Vuorenmaa, Marin, Heino, Turunen, Riihonen, "Radio-Frequency Control
and Video Signal Recordings of Drones", Zenodo, doi:10.5281/zenodo.4264467,
CC BY 4.0.
"""
import hashlib
import json
import os
import subprocess
import sys


def sha256(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        while block := f.read(1 << 24):
            h.update(block)
    return h.hexdigest()


def main():
    root = os.environ.get("XNG_CORPUS")
    if not root:
        sys.exit(__doc__)
    base = os.path.join(root, "iq", "drone-link")
    bad = 0
    with open(os.path.join(base, "manifest.jsonl")) as f:
        rows = [json.loads(line) for line in f if line.strip()]
    for row in rows:
        if not row.get("url") or (sys.argv[1:] and not any(p in row["file"] for p in sys.argv[1:])):
            continue
        path = os.path.join(base, row["file"])
        if not (os.path.exists(path) and os.path.getsize(path) == row["bytes"]):
            os.makedirs(os.path.dirname(path), exist_ok=True)
            subprocess.run(["curl", "-fL", "--retry", "5", "--retry-all-errors", "-C", "-", "-o", path, row["url"]],
                           check=True)
        ok = sha256(path) == row["sha256"]
        bad += not ok
        print("ok " if ok else "BAD", row["file"])
    sys.exit(1 if bad else 0)


if __name__ == "__main__":
    main()
