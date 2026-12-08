#!/usr/bin/env python3
"""Build the Remote ID over Bluetooth test corpus for xng-mode-rid-bt.

This is deliberately a second implementation, in another language, of the
capture formats and Bluetooth framing the crate reads: the Rust code never
writes these files, so the tests are not an encode/decode loop.

Inputs (not vendored; fetch them next to this script to regenerate):

  odid_bt5_lr_sample.pcapng   opendroneid/wireshark-dissector (Apache-2.0),
                              already in this directory
  c_packs.jsonl               output of opendroneid-core-c for every pack of
                              the public sample captures, as published in
                              Mattbusel/remoteid tests/data
                              (c_reference_packs.jsonl)

Outputs:

  odid_bt5_lr_sample.expected.jsonl  one line per packet of the real capture
  bt4_legacy_sniffle.pcap            DLT 256, each event on 37/38/39
  bt4_legacy_ll.pcap                 DLT 251, big-endian nanosecond pcap
  bt4_legacy_btmon.btsnoop           btmon format, LE Advertising Report
  bt4_legacy_android.btsnoop         H4 format, LE Extended Advertising Report
  bt5_lr_hci.pcap                    DLT 201, packs split 229 + 5 by the controller
  bt4_legacy_nrf_v2.pcap             DLT 272, protocol 2 with the padding byte
  synthetic.expected.json            what each synthetic file must decode to
"""
import json
import struct
import sys

SRC = sys.argv[1] if len(sys.argv) > 1 else "."
ADV_AA = 0x8E89BED6


def crc24(data, init=0x555555):
    """Bit-serial CRC per Core Vol 6 Part B 3.1.1 (figure 3.4): 24-bit shift
    register, position 0 fed by the input XOR position 23, taps at
    1, 3, 4, 6, 9, 10. Preset loads the least significant bit into position 0."""
    reg = [(init >> i) & 1 for i in range(24)]
    for byte in data:
        for i in range(8):
            fb = reg[23] ^ ((byte >> i) & 1)
            reg = [fb] + reg[:23]
            for tap in (1, 3, 4, 6, 9, 10):
                reg[tap] ^= fb
    # Position 23 is transmitted first.
    bits = reg[::-1]
    out = bytearray(3)
    for i, b in enumerate(bits):
        out[i // 8] |= b << (i % 8)
    return bytes(out)


def rid_ad(counter, payload):
    body = bytes([0x16, 0xFA, 0xFF, 0x0D, counter]) + payload
    return bytes([len(body)]) + body


def legacy_pdu(addr, adv_data, pdu_type=2, random=True):
    payload = bytes(reversed(addr)) + adv_data
    return bytes([pdu_type | (0x40 if random else 0), len(payload)]) + payload


def pcap_header(linktype, be=False, nanos=False):
    magic = 0xA1B23C4D if nanos else 0xA1B2C3D4
    return struct.pack(">IHHiIII" if be else "<IHHiIII", magic, 2, 4, 0, 0, 65535, linktype)


def pcap_rec(t, data, be=False, nanos=False):
    frac = int(round((t - int(t)) * (1e9 if nanos else 1e6)))
    return struct.pack(">IIII" if be else "<IIII", int(t), frac, len(data), len(data)) + data


def rf_chan(idx):
    return {37: 0, 38: 12, 39: 39}.get(idx, idx + 1 if idx <= 10 else idx + 2)


def phdr256(idx, rssi, crc_ok=True, coded=False):
    flags = 0x0413 | (0x0800 if crc_ok else 0) | ((2 if coded else 0) << 14)
    return struct.pack("<BbbBIH", rf_chan(idx), rssi, -128, 0, ADV_AA, flags)


def hci_legacy_report(addr, data, rssi):
    p = bytes([0x02, 1, 0x03, 0x01]) + bytes(reversed(addr)) + bytes([len(data)]) + data
    p += struct.pack("b", rssi)
    return bytes([0x3E, len(p)]) + p


def hci_ext_report(addr, data, rssi, evt_type, primary, secondary):
    p = bytes([0x0D, 1]) + struct.pack("<H", evt_type) + bytes([0x01]) + bytes(reversed(addr))
    p += bytes([primary, secondary, 0x00, 0x7F]) + struct.pack("b", rssi) + bytes(2) + bytes([0]) + bytes(6)
    p += bytes([len(data)]) + data
    return bytes([0x3E, len(p)]) + p


BTSNOOP_EPOCH = 0x00DCDDB30F2F8000


def btsnoop_header(datalink):
    return b"btsnoop\0" + struct.pack(">II", 1, datalink)


def btsnoop_rec(t, data, flags):
    return struct.pack(">IIIIq", len(data), len(data), flags, 0, int(t * 1e6) + BTSNOOP_EPOCH) + data


def read_pcapng(path):
    d = open(path, "rb").read()
    o = 0
    while o < len(d):
        t, l = struct.unpack_from("<II", d, o)
        b = d[o + 8 : o + l - 4]
        if t == 6:
            _, th, tl, cap, _ = struct.unpack_from("<IIIII", b, 0)
            yield ((th << 32) | tl) / 1e6, b[20 : 20 + cap]
        o += l


def main():
    packs = {}
    for line in open(f"{SRC}/c_packs.jsonl"):
        j = json.loads(line)
        packs[j["hex"]] = j

    # --- the real long range capture: what a correct receiver gets from it
    good_packs = []
    with open("odid_bt5_lr_sample.expected.jsonl", "w") as out:
        for t, p in read_pcapng("odid_bt5_lr_sample.pcapng"):
            # board, len(2), protover, counter(2), id | hdr(10) | AA(4) CI(1) PDU CRC(3)
            assert p[3] == 3 and p[6] == 2 and p[7] == 10
            crc_flag = bool(p[8] & 1)
            pdu = p[22:-3]
            assert pdu[1] == len(pdu) - 2
            crc_calc = crc24(pdu) == p[-3:]
            ext_len = pdu[2] & 0x3F
            adv = pdu[3 + ext_len :]
            row = {"crc_ok": crc_flag, "crc_computed_ok": crc_calc, "channel": p[9], "rssi_dbm": -p[10]}
            if adv[1:5] == bytes([0x16, 0xFA, 0xFF, 0x0D]) and adv[0] == len(adv) - 1:
                payload = adv[6:]
                row["counter"] = adv[5]
                row["payload"] = payload.hex()
                c = packs.get(payload.hex())
                if c is not None:
                    row["c"] = {k: c[k] for k in ("result", "basic", "location", "auth", "selfid", "system", "operator")}
                if crc_flag:
                    good_packs.append((adv[5], payload))
            out.write(json.dumps(row) + "\n")

    # --- synthetic Bluetooth 4 traffic from the messages in those packs
    # The distinct messages inside the real capture's good-CRC packs, in order
    # of first appearance: real on-air content that the C library accepted.
    msgs = []
    for _, payload in good_packs:
        for k in range(payload[2]):
            m = payload[3 + 25 * k : 28 + 25 * k]
            if m not in msgs:
                msgs.append(m)
    # A Bluetooth 4 transmitter cycles through its messages.
    distinct = len(msgs)
    msgs = [msgs[i % distinct] for i in range(24)]
    drones = [bytes.fromhex("c0ffee123456"), bytes.fromhex("0211223344aa")]
    expected = {}
    t0 = 1_760_000_000.0

    # Per-type counters for drone 0, one shared counter for drone 1.
    events = []
    per_type = {}
    shared = 200
    for i, m in enumerate(msgs):
        d = i % 2
        if d == 0:
            c = per_type.get(m[0] >> 4, 10)
            per_type[m[0] >> 4] = (c + 1) & 0xFF
        else:
            c = shared
            shared = (shared + 1) & 0xFF
        events.append((t0 + i * 0.11, drones[d], c, m, -60 - d * 15))
    exp_events = [{"sender": e[1].hex(), "counter": e[2], "payload": e[3].hex(), "rssi_dbm": e[4]} for e in events]

    # Sniffle-style DLT 256: every event on all three primary channels, with
    # one copy of event 5 corrupted (bad CRC, flag says so) and an unrelated
    # advertiser in between.
    f = bytearray(pcap_header(256))
    for n, (t, addr, c, m, rssi) in enumerate(events):
        for k, ch in enumerate((37, 38, 39)):
            pdu = legacy_pdu(addr, rid_ad(c, m))
            crc = crc24(pdu)
            ok = True
            if n == 5 and k == 1:
                pdu = pdu[:12] + bytes([pdu[12] ^ 0x40]) + pdu[13:]
                ok = False
            f += pcap_rec(t + k * 0.0012, phdr256(ch, rssi, ok) + struct.pack("<I", ADV_AA) + pdu + crc)
        other = legacy_pdu(bytes.fromhex("a1a2a3a4a5a6"), bytes.fromhex("0201060909786e672d74657374"), 0)
        f += pcap_rec(t + 0.02, phdr256(37, -80) + struct.pack("<I", ADV_AA) + other + crc24(other))
    open("bt4_legacy_sniffle.pcap", "wb").write(f)
    expected["bt4_legacy_sniffle.pcap"] = {"frames": exp_events, "duplicates": 2 * len(events) - 1, "crc_bad": 1}

    # DLT 251 (no pseudo-header: the reader must check the CRC itself),
    # big-endian, nanosecond timestamps. Event 13 has a bad CRC.
    f = bytearray(pcap_header(251, be=True, nanos=True))
    exp = []
    for n, (t, addr, c, m, rssi) in enumerate(events):
        pdu = legacy_pdu(addr, rid_ad(c, m))
        crc = crc24(pdu)
        if n == 13:
            crc = bytes([crc[0] ^ 1]) + crc[1:]
        else:
            exp.append({"sender": addr.hex(), "counter": c, "payload": m.hex()})
        f += pcap_rec(t, struct.pack("<I", ADV_AA) + pdu + crc, be=True, nanos=True)
    open("bt4_legacy_ll.pcap", "wb").write(f)
    expected["bt4_legacy_ll.pcap"] = {"frames": exp, "duplicates": 0, "crc_bad": 1}

    # btmon: monitor records; opcode 3 = event, others (2 = command) ignored.
    f = bytearray(btsnoop_header(2001))
    for t, addr, c, m, rssi in events:
        f += btsnoop_rec(t - 0.001, bytes.fromhex("0c200100"), 2)
        f += btsnoop_rec(t, hci_legacy_report(addr, rid_ad(c, m), rssi), 3)
    open("bt4_legacy_btmon.btsnoop", "wb").write(f)
    expected["bt4_legacy_btmon.btsnoop"] = {"frames": exp_events, "duplicates": 0, "crc_bad": 0}

    # Android snoop log: H4, legacy PDUs through the extended report (0x0010).
    f = bytearray(btsnoop_header(1002))
    for t, addr, c, m, rssi in events:
        f += btsnoop_rec(t, b"\x04" + hci_ext_report(addr, rid_ad(c, m), rssi, 0x0010, 1, 0), 1)
    open("bt4_legacy_android.btsnoop", "wb").write(f)
    expected["bt4_legacy_android.btsnoop"] = {"frames": exp_events, "duplicates": 0, "crc_bad": 0}

    # Host view of long range: the first 40 non-empty good packs of the real capture as
    # LE Extended Advertising Reports on the coded PHY, 234 bytes of AdvData
    # split 229 + 5 as a controller does.
    f = bytearray(pcap_header(201))
    exp = []
    addr = bytes.fromhex("e07deaeb2f1c")
    for i, (c, payload) in enumerate([p for p in good_packs if p[1][2] > 0][:40]):
        ad = rid_ad(c, payload)
        assert len(ad) == 234
        t = t0 + i * 0.3
        f += pcap_rec(t, struct.pack(">I", 1) + b"\x04" + hci_ext_report(addr, ad[:229], -70, 0x0020, 3, 3))
        f += pcap_rec(t + 0.001, struct.pack(">I", 1) + b"\x04" + hci_ext_report(addr, ad[229:], -70, 0x0000, 3, 3))
        exp.append({"sender": addr.hex(), "counter": c, "payload": payload.hex(), "rssi_dbm": -70})
    open("bt5_lr_hci.pcap", "wb").write(f)
    expected["bt5_lr_hci.pcap"] = {"frames": exp, "duplicates": 0, "crc_bad": 0}

    # nRF Sniffer protocol 2 (DLT 272): 1M PHY, padding byte after the header.
    f = bytearray(pcap_header(272))
    exp = []
    for n, (t, addr, c, m, rssi) in enumerate(events[:8]):
        pdu = legacy_pdu(addr, rid_ad(c, m))
        ll = struct.pack("<I", ADV_AA) + pdu[:2] + b"\x00" + pdu[2:] + crc24(pdu)
        hdr = bytes([10, 0x01, 37, -rssi]) + struct.pack("<HI", n, n * 1000)
        body = hdr + ll
        f += pcap_rec(t, bytes([0]) + struct.pack("<HBHB", len(body), 2, n, 0x06) + body)
        exp.append({"sender": addr.hex(), "counter": c, "payload": m.hex(), "rssi_dbm": rssi})
    open("bt4_legacy_nrf_v2.pcap", "wb").write(f)
    expected["bt4_legacy_nrf_v2.pcap"] = {"frames": exp, "duplicates": 0, "crc_bad": 0}

    json.dump(expected, open("synthetic.expected.json", "w"), indent=1)


main()
