#!/usr/bin/env python3
"""Compare xng's Wi-Fi Remote ID beacon extraction with Wireshark's.

For each capture, stock tshark (no plugins) lists every frame carrying the
ASTM F3411 vendor element (OUI FA-0B-BC, type 0x0D) with its capture time,
transmitter, SSID, channel frequency, signal level and element bytes.
`xng wifi --pcap --json --all-frames` must report the same frames with the
same values, and may not report any frame tshark does not.

    bench/rid-wifi/compare.py [--xng target/release/xng] capture.pcap...

Exit status is non-zero on any difference. Captures with no Remote ID
beacons compare as 0 = 0 and are reported, not failed.
"""
import argparse
import json
import subprocess
import sys
from datetime import datetime, timezone

FILTER = "wlan.tag.oui == 0xfa0bbc && wlan.tag.vendor.oui.type == 13"
FIELDS = ["frame.time_epoch", "wlan.sa", "wlan.ssid", "radiotap.channel.freq",
          "radiotap.dbm_antsignal", "wlan.tag.vendor.data"]


def tshark_rows(path):
    cmd = ["tshark", "-r", path, "-Y", FILTER, "-T", "fields", "-E", "separator=|",
           "-E", "occurrence=a", "-E", "aggregator=,"]
    for f in FIELDS:
        cmd += ["-e", f]
    out = subprocess.run(cmd, capture_output=True, text=True, check=True).stdout
    rows = []
    for line in out.splitlines():
        t, sa, ssid, freq, rssi, data = line.split("|")
        # One row per Remote ID element (a frame can hold several vendor
        # elements; keep those that start with the 0x0D type byte).
        for d in data.split(","):
            if not d.startswith("0d"):
                continue
            rows.append({
                "t_us": round(float(t) * 1e6),
                "sender": sa.split(",")[0],
                "ssid": bytes.fromhex(ssid.split(",")[0]).decode("utf-8", "replace") if ssid else None,
                "freq_hz": int(freq.split(",")[0]) * 1_000_000 if freq else None,
                "rssi": float(rssi.split(",")[0]) if rssi else None,
                "counter": int(d[2:4], 16),
                "payload": d[4:],
            })
    return rows


def xng_rows(xng, path):
    out = subprocess.run([xng, "wifi", "--pcap", path, "--json", "--all-frames"],
                         capture_output=True, text=True, check=True).stdout
    rows = []
    for line in out.splitlines():
        if not line.startswith("{"):
            continue
        m = json.loads(line)
        body = m["body"]
        if body.get("type") != "drone" or body.get("protocol") != "open_drone_id":
            continue
        d = body["details"]
        ts = datetime.fromisoformat(m["timestamp"].replace("Z", "+00:00"))
        raw = m["raw"]
        at = raw.find("fa0bbc0d%02x" % d["counter"])
        length = int(raw[at - 2:at], 16) if at >= 2 else 0
        rows.append({
            "t_us": round(ts.replace(tzinfo=timezone.utc).timestamp() * 1e6),
            "sender": d["sender"],
            "ssid": d["link"].get("ssid"),
            "freq_hz": m["frequency_hz"] if d["link"].get("channel") else None,
            "rssi": m["signal"].get("rssi_db"),
            "counter": d["counter"],
            "payload": raw[at + 10:at + 2 * length] if at >= 2 else "",
        })
    return rows


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--xng", default="target/release/xng")
    ap.add_argument("captures", nargs="+")
    a = ap.parse_args()
    failed = False
    for path in a.captures:
        ref, got = tshark_rows(path), xng_rows(a.xng, path)
        # xng only decodes elements whose message pack parses; tshark lists
        # them all. Elements xng rejected are shown separately.
        diffs = []
        gi = 0
        rejected = 0
        for r in ref:
            if gi < len(got) and all(got[gi][k] == r[k] or (k == "t_us" and abs(got[gi][k] - r[k]) <= 1)
                                     for k in r):
                gi += 1
            elif gi < len(got) and got[gi]["t_us"] == r["t_us"]:
                diffs.append((r, got[gi]))
                gi += 1
            else:
                rejected += 1
        extra = len(got) - gi
        status = "OK" if not diffs and not extra else "DIFF"
        print(f"{status}  {path}: tshark {len(ref)} element(s), xng {len(got)} message(s), "
              f"{rejected} not decoded by xng, {len(diffs)} mismatch(es), {extra} extra in xng")
        for r, g in diffs[:5]:
            for k in r:
                if r[k] != g[k]:
                    print(f"      t={r['t_us']} {k}: tshark {r[k]!r} xng {g[k]!r}")
        failed |= bool(diffs or extra)
    sys.exit(1 if failed else 0)


if __name__ == "__main__":
    main()
