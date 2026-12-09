#!/usr/bin/env python3
"""Compare xng's BLE decode of a capture with Wireshark's dissector.

    bt_corpus iq capture.cs8 --rate 4000000 --channel 37 --pcap out.pcap > out.jsonl
    python3 bench/bluetooth/compare_tshark.py out.jsonl out.pcap [truth.jsonl]

xng writes each CRC-good packet twice: as a JSON line (its own parse) and
as a pcap record (the raw link-layer bytes). tshark (GPL, used here as a
separate program) dissects the pcap, and this script checks that the two
agree packet by packet on PDU type, advertiser address, CRC verdict and
local name. With a truth file from `bt_corpus synth`, it also reports how
many of the transmitted PDUs were recovered.

Exit status 0 when every packet agrees (and, with a truth file, when
nothing that was not transmitted was reported).
"""
import collections
import json
import subprocess
import sys

TYPES = {0: "adv_ind", 1: "adv_direct_ind", 2: "adv_nonconn_ind", 3: "scan_req", 4: "scan_rsp",
         5: "connect_ind", 6: "adv_scan_ind", 7: "adv_ext_ind"}
FIELDS = ["btle.advertising_header.pdu_type", "btle.advertising_address", "btle.scanning_address",
          "btle.initiator_address", "btle.crc", "btle.crc.incorrect", "btcommon.eir_ad.entry.device_name"]


def tshark(pcap):
    cmd = ["tshark", "-r", pcap, "-T", "fields", "-E", "separator=|", "-E", "occurrence=f"]
    for f in FIELDS:
        cmd += ["-e", f]
    out = subprocess.run(cmd, capture_output=True, text=True, check=True).stdout
    return [dict(zip(FIELDS, line.split("|"))) for line in out.splitlines()]


def main():
    if len(sys.argv) < 3:
        sys.exit(__doc__)
    ours = [json.loads(l) for l in open(sys.argv[1]) if l.startswith("{")]
    theirs = tshark(sys.argv[2])
    bad = 0
    if len(ours) != len(theirs):
        print(f"MISMATCH: xng reported {len(ours)} packets, tshark read {len(theirs)}")
        bad += 1
    for i, (a, b) in enumerate(zip(ours, theirs)):
        want_type = TYPES.get(int(b[FIELDS[0]], 16))
        addr = (b[FIELDS[2]] or b[FIELDS[3]] or b[FIELDS[1]]).upper()
        problems = []
        if a["pdu_type"] != want_type:
            problems.append(f"type {a['pdu_type']} vs {want_type}")
        # In SCAN_REQ and CONNECT_IND the sender is the scanner / initiator,
        # which is the address xng reports as the packet's own.
        if addr and a.get("address", "").upper() != addr:
            problems.append(f"address {a.get('address')} vs {addr}")
        if b[FIELDS[5]]:
            problems.append("tshark says the CRC is wrong")
        name = b[FIELDS[6]]
        if name and a.get("name", "").rstrip("\0") != name.rstrip("\0"):
            problems.append(f"name {a.get('name')!r} vs {name!r}")
        if problems:
            bad += 1
            print(f"MISMATCH packet {i}: " + "; ".join(problems))
    print(f"tshark: {len(theirs)} packets, {bad} disagreement(s)")
    if len(sys.argv) > 3:
        sent = collections.Counter(json.loads(l)["pdu"] for l in open(sys.argv[3]) if '"ble"' in l)
        got = collections.Counter(p["pdu"] for p in ours)
        extra = sum((got - sent).values())
        print(f"truth: {sum((got & sent).values())} of {sum(sent.values())} transmitted PDUs recovered, {extra} not transmitted")
        bad += extra
    sys.exit(1 if bad else 0)


if __name__ == "__main__":
    main()
