#!/usr/bin/env python3
"""Fetch short excerpts of the RFUAV recordings for the drone-rf benchmark.

RFUAV (https://huggingface.co/datasets/BEBO0o/RFUAV, Apache-2.0) is 1.3 TB of
RAR5 archives, one per drone or controller, each holding one-second IQ files
(100 MS/s, interleaved float32) in one folder per recording setting. This
script never downloads an archive. It walks the RAR5 block headers with HTTP
range requests, then fetches single members: a member of a non-solid RAR5
archive is self-contained, so signature + main header + that member is a valid
archive that bsdtar (libarchive) extracts.

For every folder of every archive it takes three members:
  enr/   the first second   (enrolment)
  test/  the last second    (held-out test)
  val/   the middle second  (validation, never used for tuning)
and keeps the first --seconds of each. Files are named SLUG.cf32, or
SLUG@FOLDER.cf32 when the archive has several folders (DJI video bandwidths).

Usage: fetch_rfuav.py OUT [--sets enr,test,val] [--seconds 0.5] [--only SLUG,...]
Needs: curl, bsdtar (libarchive-tools) and unar (for the XML sidecars). About 0.4 GB per file at 0.5 s.
"""
import argparse, json, os, subprocess, tempfile, urllib.parse, urllib.request

REPO = "BEBO0o/RFUAV"
BASE = f"https://huggingface.co/datasets/{REPO}/resolve/main/"
RATE = 100_000_000


def rng(url, a, b):
    err = None
    for _ in range(4):
        try:
            req = urllib.request.Request(url, headers={"Range": f"bytes={a}-{b}"})
            return urllib.request.urlopen(req, timeout=60).read()
        except Exception as e:  # noqa: BLE001 - retried, then raised
            err = e
    raise err


def vint(buf, pos):
    v = shift = 0
    while True:
        b = buf[pos]
        pos += 1
        v |= (b & 0x7F) << shift
        shift += 7
        if not b & 0x80:
            return v, pos


def walk(url, size):
    """RAR5 blocks as dicts: offset, length, type (1 main, 2 file, 5 end), name, data size."""
    off, blocks = 8, []
    while off < size:
        buf = rng(url, off, min(off + 2047, size - 1))
        hsize, pos = vint(buf, 4)
        hstart = pos
        htype, pos = vint(buf, pos)
        hflags, pos = vint(buf, pos)
        dsize = 0
        if hflags & 1:
            _, pos = vint(buf, pos)
        if hflags & 2:
            dsize, pos = vint(buf, pos)
        name = None
        if htype == 2:
            fflags, pos = vint(buf, pos)
            _, pos = vint(buf, pos)  # unpacked size
            _, pos = vint(buf, pos)  # attributes
            if fflags & 2:
                pos += 4
            if fflags & 4:
                pos += 4
            _, pos = vint(buf, pos)  # compression
            _, pos = vint(buf, pos)  # host OS
            nlen, pos = vint(buf, pos)
            name = buf[pos:pos + nlen].decode("utf-8", "replace")
        total = hstart + hsize + dsize
        blocks.append({"off": off, "len": total, "type": htype, "name": name, "data": dsize})
        if htype == 5:
            break
        off += total
    return blocks


def fetch_member(url, main, member, dst, keep_bytes):
    with tempfile.TemporaryDirectory(dir=os.path.dirname(dst)) as td:
        part = os.path.join(td, "one.rar")
        with open(part, "wb") as f:
            f.write(rng(url, 0, 7))
            f.write(rng(url, main["off"], main["off"] + main["len"] - 1))
        a, b = member["off"], member["off"] + member["len"] - 1
        small = member["len"] < 1 << 20
        if small:
            with open(part, "ab") as f:
                # A little of what follows: the decoder reads ahead.
                f.write(rng(url, a, b + 4096))
        else:
            subprocess.run(["curl", "-s", "-L", "-m", "900", "--retry", "3", "-r", f"{a}-{b}", "-o", part + ".m", url], check=False)
            with open(part, "ab") as f, open(part + ".m", "rb") as m:
                while chunk := m.read(1 << 24):
                    f.write(chunk)
            os.remove(part + ".m")
        if small:
            # libarchive writes zeros for these tiny compressed members.
            try:
                subprocess.run(["unar", "-q", "-f", "-o", td, part], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, check=False)
            except FileNotFoundError:  # no unar: the sidecar is optional
                pass
        else:
            subprocess.run(["bsdtar", "-xf", part, "-C", td], stderr=subprocess.DEVNULL, check=False)
        os.remove(part)
        for root, _, files in os.walk(td):
            for fn in files:
                src = os.path.join(root, fn)
                # Write beside the target and rename: a stopped run must not
                # leave a short file that looks complete.
                with open(src, "rb") as s, open(dst + ".tmp", "wb") as d:
                    left = keep_bytes
                    while left > 0 and (chunk := s.read(min(left, 1 << 24))):
                        d.write(chunk)
                        left -= len(chunk)
                os.replace(dst + ".tmp", dst)
                return True
    return False


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("out")
    ap.add_argument("--sets", default="enr,test,val")
    ap.add_argument("--seconds", type=float, default=0.5)
    ap.add_argument("--only", default="")
    args = ap.parse_args()
    sets = args.sets.split(",")
    only = set(filter(None, args.only.split(",")))
    for d in sets + ["index", "meta"]:
        os.makedirs(os.path.join(args.out, d), exist_ok=True)
    keep = int(args.seconds * RATE) * 8
    tree = json.load(urllib.request.urlopen(f"https://huggingface.co/api/datasets/{REPO}/tree/main?recursive=false"))
    for ent in tree:
        if not ent["path"].endswith(".rar"):
            continue
        slug = ent["path"][:-4].replace(" ", "_")
        if only and slug not in only:
            continue
        url = BASE + urllib.parse.quote(ent["path"])
        index = os.path.join(args.out, "index", slug + ".json")
        if os.path.exists(index):
            blocks = json.load(open(index))
        else:
            blocks = walk(url, ent["size"])
            json.dump(blocks, open(index, "w"))
        main_hdr = next(b for b in blocks if b["type"] == 1)
        folders = {}
        for b in blocks:
            if b["type"] == 2 and b["name"] and "/" in b["name"]:
                folders.setdefault(b["name"].rsplit("/", 1)[0], []).append(b)
        folders = {k: v for k, v in folders.items() if any(m["name"].endswith(".iq") for m in v)}
        for folder, members in sorted(folders.items()):
            tag = slug if len(folders) == 1 else slug + "@" + folder.rsplit("/", 1)[-1].replace(" ", "_")
            iq = [m for m in members if m["name"].endswith(".iq") and m["data"] > 50_000_000]
            xml = [m for m in members if m["name"].endswith(".xml")]
            meta = os.path.join(args.out, "meta", tag + ".xml")
            if xml and not (os.path.exists(meta) and any(open(meta, "rb").read())):
                for m in xml:
                    fetch_member(url, main_hdr, m, meta, 1 << 20)
                    if os.path.exists(meta) and any(open(meta, "rb").read()):
                        break
            if len(iq) < 3:
                print(tag, "fewer than three one-second files, skipped", flush=True)
                continue
            pick = {"enr": iq[0], "test": iq[-1], "val": iq[len(iq) // 2]}
            for s in sets:
                dst = os.path.join(args.out, s, tag + ".cf32")
                srcfile = dst[:-5] + ".src"
                # Done only when both the excerpt and its source note exist.
                if os.path.exists(dst) and os.path.exists(srcfile):
                    continue
                ok = fetch_member(url, main_hdr, pick[s], dst, keep)
                if ok:
                    with open(srcfile, "w") as f:
                        f.write(pick[s]["name"] + "\n")
                print(s, tag, pick[s]["name"], "ok" if ok else "FAILED", flush=True)


if __name__ == "__main__":
    main()
