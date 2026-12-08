#!/usr/bin/env python3
"""Generate synthetic Wi-Fi NAN Remote ID captures for xng's NAN decoder.

An independent encoder (another language, written from the frame layouts
in ASTM F3411-22a and the Wi-Fi Aware specification, not from xng's
parser), so decoding its output is not an encode/decode loop.

    gen_corpus.py OUTDIR

writes
    synthetic.pcap            well-formed frames; tshark and xng must agree
    synthetic-malformed.pcap  cut-short and inconsistent frames; xng must
                              survive them (tshark's view is not a reference)

The frames cover what the public sample capture does not: conformant
F3411 addressing, 5 GHz, full nine-message packs, Action No Ack, extra
attributes around the Service Descriptor, several services in one frame,
optional Service Descriptor fields, an HT Control field, an FCS left on
the frame, non-Remote-ID NAN traffic and non-NAN action frames.
"""
import struct
import sys

WFA = bytes.fromhex("506f9a")
NAN_NET = bytes.fromhex("516f9a010000")
RID_CLUSTER = bytes.fromhex("506f9a0100ff")
RID_SVC = bytes.fromhex("8869199d9209")
OTHER_SVC = bytes.fromhex("a1b2c3d4e5f6")
BCAST = b"\xff" * 6
SA = bytes.fromhex("0200c0ffee01")


def crc32(data):
    import zlib
    return struct.pack("<I", zlib.crc32(data) & 0xFFFFFFFF)


def radiotap(freq, rate_500k, fcs=False, signal=-50):
    # present: flags, rate, channel, dbm antenna signal
    chan_flags = 0x00C0 if freq < 3000 else 0x0140  # OFDM | 2GHz / 5GHz
    if rate_500k in (2, 4, 11, 22):
        chan_flags = 0x00A0  # CCK | 2GHz
    body = struct.pack("<BBHHb", 0x10 if fcs else 0, rate_500k, freq, chan_flags, signal)
    hdr = struct.pack("<BBHI", 0, 0, 8 + len(body), 0x2E)
    return hdr + body


def mgmt(subtype, da, sa, bssid, seq, body, htc=False):
    fc = struct.pack("<BB", subtype << 4, 0x80 if htc else 0)
    h = fc + b"\x00\x00" + da + sa + bssid + struct.pack("<H", seq << 4)
    if htc:
        h += b"\x00\x00\x00\x00"
    return h + body


def attr(i, body):
    return struct.pack("<BH", i, len(body)) + body


def sda(svc, info=None, instance=1, requestor=0, control=None, bitmap=None, mf=None, srf=None):
    c = 0
    b = b""
    if bitmap is not None:
        c |= 0x40
        b += struct.pack("<H", bitmap)
    if mf is not None:
        c |= 0x04
        b += bytes([len(mf)]) + mf
    if srf is not None:
        c |= 0x08
        b += bytes([len(srf)]) + srf
    if info is not None:
        c |= 0x10
        b += bytes([len(info)]) + info
    if control is not None:
        c = control
    return attr(0x03, svc + bytes([instance, requestor, c]) + b)


def sdea(instance=1, control=0x0200, update=None, range_limit=None):
    b = struct.pack("<BH", instance, control)
    if range_limit is not None:
        b += struct.pack("<HH", *range_limit)
    if update is not None:
        b += bytes([update])
    return attr(0x0E, b)


def sdf(attrs):
    return bytes([0x04, 0x09]) + WFA + bytes([0x13]) + attrs


def msg(mtype, version, fill):
    return bytes([(mtype << 4) | version]) + bytes([(fill + i) & 0xFF for i in range(24)])


def auth(version, page, pages, fill):
    # Authentication pages need a real header (type, page number, and on
    # page 0 the last page index, length and timestamp) or a receiver that
    # checks them, as opendroneid-core-c does, rejects the whole pack.
    head = bytes([(2 << 4) | version, (1 << 4) | page])
    if page == 0:
        head += bytes([pages - 1, 17 + 23 * (pages - 1)]) + struct.pack("<I", 0x01020304)
    return head + bytes([(fill + i) & 0xFF for i in range(25 - len(head))])


def pack(types, version=2):
    out, page, pages = [], 0, types.count(2)
    for n, t in enumerate(types):
        if t == 2:
            out.append(auth(version, page, pages, 0x10 * (n + 1)))
            page += 1
        else:
            out.append(msg(t, version, 0x10 * (n + 1)))
    return bytes([0xF0 | version, 25, len(types)]) + b"".join(out)


def rid_info(counter, types, version=2):
    return bytes([counter]) + pack(types, version)


def nan_beacon(sa, cluster, seq, interval, attrs):
    body = struct.pack("<QHH", 0x1122334455, interval, 0x0420)
    ie = WFA + bytes([0x13]) + attrs
    body += bytes([0xDD, len(ie)]) + ie
    return mgmt(8, BCAST, sa, cluster, seq, body)


def well_formed():
    f = []  # (radiotap, mpdu, fcs)
    r24 = radiotap(2437, 12)
    r5 = radiotap(5745, 12)
    five = [0, 1, 3, 4, 5]
    # 1 conformant F3411-22a publish, 2.4 GHz, five-message pack
    f.append((r24, mgmt(13, NAN_NET, SA, RID_CLUSTER, 1,
              sdf(sda(RID_SVC, rid_info(1, five)) + sdea(update=1)))))
    # 2 the same on channel 149 with a full nine-message pack
    f.append((r5, mgmt(13, NAN_NET, SA, RID_CLUSTER, 2,
              sdf(sda(RID_SVC, rid_info(2, [0, 0, 1, 2, 2, 2, 3, 4, 5])) + sdea(update=2)))))
    # 3 channel 44
    f.append((radiotap(5220, 12), mgmt(13, NAN_NET, SA, RID_CLUSTER, 3,
              sdf(sda(RID_SVC, rid_info(3, [1])) + sdea(update=3)))))
    # 4 Action No Ack
    f.append((r24, mgmt(14, NAN_NET, SA, RID_CLUSTER, 4,
              sdf(sda(RID_SVC, rid_info(4, five)) + sdea(update=4)))))
    # 5 attributes ahead of the Service Descriptor (device capability, vendor)
    devcap = attr(0x0F, bytes(9))
    vendor = attr(0xDD, bytes.fromhex("0018de") + b"\x01\x02\x03")
    f.append((r24, mgmt(13, NAN_NET, SA, RID_CLUSTER, 5,
              sdf(devcap + vendor + sda(RID_SVC, rid_info(5, five)) + sdea(update=5)))))
    # 6 another service published ahead of Remote ID in the same frame
    f.append((r24, mgmt(13, NAN_NET, SA, RID_CLUSTER, 6,
              sdf(sda(OTHER_SVC, b"hello", instance=7) + sdea(instance=7, control=0)
                  + sda(RID_SVC, rid_info(6, five), instance=1) + sdea(update=6)))))
    # 7 a NAN publish that is not Remote ID
    f.append((r24, mgmt(13, NAN_NET, bytes.fromhex("0200c0ffee02"), bytes.fromhex("506f9a01abcd"), 7,
              sdf(sda(OTHER_SVC, b"\x01\x02", instance=3)))))
    # 8 matching filter and binding bitmap ahead of the service info
    f.append((r24, mgmt(13, NAN_NET, SA, RID_CLUSTER, 8,
              sdf(sda(RID_SVC, rid_info(8, five), bitmap=0x0001, mf=b"\x02ab") + sdea(update=8)))))
    # 9 no Service Descriptor Extension
    f.append((r24, mgmt(13, NAN_NET, SA, RID_CLUSTER, 9, sdf(sda(RID_SVC, rid_info(9, five))))))
    # 10 HT Control field in the management header
    f.append((r24, mgmt(13, NAN_NET, SA, RID_CLUSTER, 10,
              sdf(sda(RID_SVC, rid_info(10, five)) + sdea(update=10)), htc=True)))
    # 11 FCS left on the frame by the capture (radiotap flag 0x10)
    m = mgmt(13, NAN_NET, SA, RID_CLUSTER, 11, sdf(sda(RID_SVC, rid_info(11, five)) + sdea(update=11)))
    f.append((radiotap(2437, 12, fcs=True), m + crc32(m)))
    # 12 a vendor-specific public action frame that is not NAN (Wi-Fi Direct)
    f.append((r24, mgmt(13, BCAST, SA, SA, 12, bytes([0x04, 0x09]) + WFA + bytes([0x09, 0x07, 0x01]))))
    # 13 sync beacon of a conformant Remote ID transmitter
    mi = attr(0x00, bytes([0xFE, 0xEA]))
    cl = attr(0x01, SA + bytes([0xEA, 0xFE, 0x00]) + struct.pack("<I", 0))
    sil = attr(0x02, RID_SVC)
    f.append((r24, nan_beacon(SA, RID_CLUSTER, 13, 512, mi + cl + sil)))
    # 14 discovery beacon (100 TU) of a NAN device that is not a drone
    f.append((r24, nan_beacon(bytes.fromhex("0200c0ffee02"), bytes.fromhex("506f9a01abcd"), 14, 100,
              attr(0x00, bytes([0x80, 0x11])) +
              attr(0x01, bytes.fromhex("0200c0ffee03") + bytes([0x22, 0x90, 0x01]) + struct.pack("<I", 0x12345678)))))
    # 15 range limit and update indicator in the extension, 1 Mbit/s DSSS,
    #    counter that does not match the update indicator, unicast address
    f.append((radiotap(2437, 2), mgmt(13, bytes.fromhex("0200c0ffee99"), SA, RID_CLUSTER, 15,
              sdf(sda(RID_SVC, rid_info(15, five), instance=2) +
                  sdea(instance=2, control=0x0300, range_limit=(1, 2), update=99)))))
    # 16 legacy F3411-19 pack (version 0, single message), off channel
    f.append((radiotap(2412, 12), mgmt(13, NAN_NET, SA, RID_CLUSTER, 16,
              sdf(sda(RID_SVC, rid_info(16, [1], version=0)) + sdea(update=16)))))
    return f


def malformed():
    r = radiotap(2437, 12)
    five = [0, 1, 3, 4, 5]
    good = mgmt(13, NAN_NET, SA, RID_CLUSTER, 1, sdf(sda(RID_SVC, rid_info(1, five)) + sdea(update=1)))
    f = []
    # 1 cut in the middle of the message pack
    f.append((r, good[:90]))
    # 2 cut inside the Service Descriptor header
    f.append((r, good[:36]))
    # 3 cut inside the public action header
    f.append((r, good[:27]))
    # 4 service info length says 200, attribute holds 30
    a = bytearray(sda(RID_SVC, rid_info(4, [1])))
    a[12] = 200
    f.append((r, mgmt(13, NAN_NET, SA, RID_CLUSTER, 4, sdf(bytes(a) + sdea(update=4)))))
    # 5 pack count says nine, one message present
    info = bytes([5, 0xF2, 25, 9]) + msg(1, 2, 0x10)
    f.append((r, mgmt(13, NAN_NET, SA, RID_CLUSTER, 5, sdf(sda(RID_SVC, info) + sdea(update=5)))))
    # 6 service info holds only the counter
    f.append((r, mgmt(13, NAN_NET, SA, RID_CLUSTER, 6, sdf(sda(RID_SVC, bytes([6])) + sdea(update=6)))))
    # 7 Remote ID service ID with no service info at all
    f.append((r, mgmt(13, NAN_NET, SA, RID_CLUSTER, 7, sdf(sda(RID_SVC)))))
    # 8 attribute length runs far past the frame
    f.append((r, mgmt(13, NAN_NET, SA, RID_CLUSTER, 8, sdf(struct.pack("<BH", 0x03, 0xFFFF) + RID_SVC))))
    # 9 bytes after the pack inside the service info
    f.append((r, mgmt(13, NAN_NET, SA, RID_CLUSTER, 9,
              sdf(sda(RID_SVC, rid_info(9, [1]) + b"\xde\xad") + sdea(update=9)))))
    # 10 beacon whose NAN element is cut short
    b = nan_beacon(SA, RID_CLUSTER, 10, 512, attr(0x00, bytes([0xFE, 0xEA])) + attr(0x02, RID_SVC))
    f.append((r, b[:-4]))
    # 11 empty attribute list
    f.append((r, mgmt(13, NAN_NET, SA, RID_CLUSTER, 11, sdf(b""))))
    return f


def write_pcap(path, frames):
    with open(path, "wb") as o:
        o.write(struct.pack("<IHHiIII", 0xA1B2C3D4, 2, 4, 0, 0, 262144, 127))
        for n, (rt, mpdu) in enumerate(frames):
            pkt = rt + mpdu
            o.write(struct.pack("<IIII", 1700000000 + n, 0, len(pkt), len(pkt)) + pkt)


if __name__ == "__main__":
    out = sys.argv[1] if len(sys.argv) > 1 else "."
    write_pcap(f"{out}/synthetic.pcap", well_formed())
    write_pcap(f"{out}/synthetic-malformed.pcap", malformed())
