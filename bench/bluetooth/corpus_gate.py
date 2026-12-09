#!/usr/bin/env python3
"""Check the Bluetooth files of a local xng-corpus clone against the
decode counts in their manifest.

    python3 bench/bluetooth/corpus_gate.py $XNG_CORPUS/iq/bluetooth target/release/examples/bt_corpus
"""
import hashlib
import json
import os
import subprocess
import sys


def main():
    folder, tool = sys.argv[1], sys.argv[2]
    bad = 0
    for line in open(os.path.join(folder, "manifest.jsonl")):
        row = json.loads(line)
        gate = row.get("gate")
        if not gate:
            continue
        path = os.path.join(folder, row["file"])
        data = open(path, "rb").read()
        if hashlib.sha256(data).hexdigest() != row["sha256"]:
            print(f"CHECKSUM MISMATCH: {row['file']} (an LFS pointer? run git lfs pull)")
            bad += 1
            continue
        cmd = [tool, "iq", path, "--rate", str(row["rate"])]
        if row["mode"] == "ble":
            cmd += ["--channel", "37"]
            key = "ble_crc_ok_min"
        else:
            cmd += ["--classic", "--raw"]
            key = "classic_access_codes_min"
        out = subprocess.run(cmd, capture_output=True, text=True, check=True).stdout
        n = sum(1 for l in out.splitlines() if l.startswith("{"))
        ok = n >= gate[key]
        print(f"{'ok' if ok else 'REGRESSION'}: {row['file']} = {n} (floor {gate[key]})")
        bad += not ok
    sys.exit(1 if bad else 0)


if __name__ == "__main__":
    main()
