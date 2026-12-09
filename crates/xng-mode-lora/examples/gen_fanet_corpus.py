#!/usr/bin/env python3
"""Independent FANET corpus generator.

Written from the FANET protocol specification (3s1d/fanet-stm32
protocol.md) in a different language from the Rust decoder, sharing no
code with it. For each frame it emits the bytes and the values a correct
decoder must report: the quantized values the frame really carries, worked
out here with this script's own arithmetic.

Encoding follows the rounding the reference firmware documents (scale bits
set above the unscaled range, values rounded to the nearest step).

Output: one JSON object per line: {"id", "hex", "kind", "expect"}.

The whole corpus belongs in airframesio/xng-corpus, and the crate keeps
only a small slice of it (the first frames of each kind) so that CI still
checks the decoder:

  python3 gen_fanet_corpus.py > $XNG_CORPUS/frames/fanet/fanet_corpus.jsonl
  python3 gen_fanet_corpus.py --fixture > ../tests/data/fanet_fixture.jsonl
"""
import json
import sys
import random
import struct

rng = random.Random(0xFA4E7)
out = []


def r(v, n):
    # Round half away from zero, as Rust's f64::round does.
    k = 10 ** n
    x = v * k
    x = int(x + 0.5) if x >= 0 else -int(-x + 0.5)
    return x / k


def le24(v):
    return struct.pack("<i", v)[:3]


def pos(lat, lon):
    la, lo = round(lat * 93206), round(lon * 46603)
    return le24(la) + le24(lo), r(la / 93206, 5), r(lo / 46603, 5)


def header(ftype, manu, dev, forward=False, ack=0, dest=None, sig=None):
    ext = ack != 0 or dest is not None or sig is not None
    b = bytes([(ext << 7) | (forward << 6) | ftype, manu]) + struct.pack("<H", dev)
    exp = {"type": ftype, "address": "%02X%04X" % (manu, dev), "forward": forward}
    if ext:
        b += bytes([(ack << 6) | ((dest is not None) << 5) | ((sig is not None) << 4)])
        exp["ack_request"] = ["none", "requested", "requested_via_forward", "reserved"][ack]
        if dest is not None:
            b += bytes([dest[0]]) + struct.pack("<H", dest[1])
            exp["to"] = "%02X%04X" % dest
        if sig is not None:
            b += struct.pack("<I", sig)
            exp["signature"] = "%08x" % sig
    return b, exp


def u7(value_units, scale):
    """7-bit unsigned + scale bit; returns (byte, units carried)."""
    v = round(value_units)
    if v > 127:
        q = min((v + scale // 2) // scale, 127)
        return 0x80 | q, q * scale
    return v, v


def s7(value_units, scale):
    """7-bit two's complement + scale bit; returns (byte, units carried)."""
    v = round(value_units)
    if abs(v) > 63:
        q = int((v + (scale // 2 if v >= 0 else -(scale // 2))) / scale)
        q = max(-64, min(63, q))
        return 0x80 | (q & 0x7F), q * scale
    return v & 0x7F, v


AIRCRAFT = ["other", "paraglider", "hangglider", "balloon", "glider", "powered_aircraft", "helicopter", "uav"]
GROUND = {0: "other", 1: "walking", 2: "vehicle", 3: "bike", 4: "boot", 8: "need_a_ride", 9: "landed_well",
          12: "need_technical_support", 13: "need_medical_help", 14: "distress_call", 15: "distress_call_auto"}
MANUS = [0x01, 0x04, 0x06, 0x07, 0x08, 0x11, 0x20, 0xE0, 0xFC, 0xFD, 0x42]


def emit(name, kind, hdr, payload, exp):
    b, e = hdr
    e = dict(e)
    e.update(exp)
    out.append({"id": name, "hex": (b + payload).hex(), "kind": kind, "expect": e})


def rand_hdr(ftype, n):
    manu = rng.choice(MANUS)
    dev = rng.randint(1, 0xFFFE)
    kw = {"forward": rng.random() < 0.3}
    if n % 7 == 3:
        kw["ack"] = rng.randint(1, 2)
    if n % 11 == 5:
        kw["dest"] = (rng.choice(MANUS), rng.randint(1, 0xFFFE))
    if n % 13 == 6:
        kw["sig"] = rng.getrandbits(32)
    return header(ftype, manu, dev, **kw)


def tracking(n, lat, lon, alt, ac, online, speed, climb, hdg, turn=None, qne=None):
    p, la, lo = pos(lat, lon)
    if alt > 2047:
        a = min((alt + 2) // 4, 2047)
        word, alt_c = 0x800 | a, a * 4
    else:
        word, alt_c = alt, alt
    word |= (online << 15) | (ac << 12)
    p += struct.pack("<H", word)
    sb, su = u7(speed * 2, 5)
    cb, cu = s7(climb * 10, 5)
    hb = round(hdg * 256 / 360) % 256
    p += bytes([sb, cb, hb])
    exp = {"lat": la, "lon": lo, "online_tracking": online, "aircraft_type": AIRCRAFT[ac],
           "alt_m": alt_c, "speed_kmh": su * 0.5, "climb_ms": r(cu * 0.1, 1),
           "heading_deg": r(hb * 360 / 256, 1)}
    if turn is not None:
        tb, tu = s7(turn * 4, 4)
        p += bytes([tb])
        exp["turn_rate_dps"] = tu * 0.25
        if qne is not None:
            qb, qu = s7(qne, 4)
            p += bytes([qb])
            exp["qne_offset_m"] = float(qu)
            exp["alt_qne_m"] = float(alt_c + qu)
    emit("tracking-%03d" % n, "tracking", rand_hdr(1, n), p, exp)


# Tracking: edges first, then a random spread.
tracking(0, 0.0, 0.0, 0, 1, False, 0, 0, 0)
tracking(1, 89.9999, 179.9999, 8188, 7, True, 317.5, 31.5, 359.9, 63.5, 254)
tracking(2, -89.9999, -179.9999, 2047, 4, False, 63.5, -6.3, 180, -15.75, -63)
tracking(3, 46.5, 8.25, 2048, 1, True, 64.0, 6.4, 90, 15.75, 64)
tracking(4, 47.0707, 15.4395, 1234, 7, True, 43.5, -31.5, 271.4, -64.0, -254)
for i in range(5, 90):
    turn = rng.uniform(-60, 60) if i % 3 else None
    qne = rng.randint(-250, 250) if (turn is not None and i % 2) else None
    tracking(i, rng.uniform(-70, 70), rng.uniform(-180, 180), rng.choice([rng.randint(0, 2047), rng.randint(2048, 8188)]),
             rng.randint(0, 7), rng.random() < 0.5, rng.uniform(0, 317), rng.uniform(-31, 31), rng.uniform(0, 359.9),
             turn, qne)

# Ground tracking: every defined state.
for i, (t, name) in enumerate(sorted(GROUND.items())):
    p, la, lo = pos(rng.uniform(-60, 60), rng.uniform(-170, 170))
    online = bool(i & 1)
    exp = {"lat": la, "lon": lo, "ground_type": name, "online_tracking": online}
    if t >= 13:
        exp["distress"] = True
    emit("ground-%02d" % t, "ground_tracking", rand_hdr(7, i), p + bytes([(t << 4) | online]), exp)

# Names and messages (ASCII, UTF-8, ISO 8859-1, NUL terminated).
NAMES = ["Kevin", "D-1234", "Skytraxx 5", "LZ Nord", "X", "a" * 40]
for i, nm in enumerate(NAMES):
    emit("name-%02d" % i, "name", rand_hdr(2, i), nm.encode(), {"name": nm})
emit("name-utf8", "name", header(2, 0x11, 0x0A01), "Jürg Müller".encode("utf-8"), {"name": "Jürg Müller"})
emit("name-latin1", "name", header(2, 0x11, 0x0A02), "Jürg Müller".encode("latin-1"), {"name": "Jürg Müller"})
emit("name-nul", "name", header(2, 0x11, 0x0A03), b"Anna\x00\x00junk", {"name": "Anna"})
TEXTS = ["landed ok", "Retrieve at LZ2 please", "Thermik +4 bei Kandel", "?"]
for i, t in enumerate(TEXTS):
    emit("message-%02d" % i, "message", header(3, 0x11, 0x0B00 + i, dest=(0x08, 0x1000 + i), ack=1),
         b"\x00" + t.encode(), {"subheader": 0, "text": t})
emit("message-broadcast", "message", header(3, 0x08, 0x0B10), b"\x00" + "Flugbetrieb ab 10 Uhr".encode(),
     {"subheader": 0, "text": "Flugbetrieb ab 10 Uhr"})

# Service (weather): every combination of the five measurement bits.
for bits in range(32):
    gw, rc = bool(bits & 1) ^ bool(bits & 4), bool(bits & 2)
    h = (gw << 7) | (rc << 2)
    p, la, lo = pos(rng.uniform(35, 60), rng.uniform(-10, 25))
    tail = b""
    exp = {"internet_gateway": gw, "remote_config_support": rc, "lat": la, "lon": lo}
    if bits & 16:
        t = rng.randint(-60, 90)
        h |= 0x40
        tail += struct.pack("b", t)
        exp["temperature_c"] = t * 0.5
    if bits & 8:
        h |= 0x20
        hb = rng.randint(0, 255)
        sb, su = u7(rng.uniform(0, 120) * 5, 5)
        gb, gu = u7(rng.uniform(0, 127) * 5, 5)
        tail += bytes([hb, sb, gb])
        exp["wind_heading_deg"] = r(hb * 360 / 256, 1)
        exp["wind_speed_kmh"] = r(su * 0.2, 1)
        exp["wind_gust_kmh"] = r(gu * 0.2, 1)
    if bits & 4:
        h |= 0x10
        hu = rng.randint(0, 250)
        tail += bytes([hu])
        exp["humidity_pct"] = r(hu * 0.4, 1)
    if bits & 2:
        h |= 0x08
        pr = rng.randint(4300, 6700)
        tail += struct.pack("<H", pr)
        exp["pressure_hpa"] = r(pr / 10 + 430, 1)
    if bits & 1:
        h |= 0x02
        c = rng.randint(0, 15)
        tail += bytes([c])
        exp["battery_pct"] = r(c * 100 / 15, 0)
    emit("service-%02d" % bits, "service", rand_hdr(4, bits), bytes([h]) + p + tail, exp)
emit("service-gateway-only", "service", header(4, 0xFB, 0x77AA), bytes([0x80]),
     {"internet_gateway": True, "remote_config_support": False})

# Thermals.
for i in range(12):
    p, la, lo = pos(rng.uniform(-50, 60), rng.uniform(-120, 150))
    alt = rng.choice([rng.randint(0, 2047), rng.randint(2048, 8188)])
    if alt > 2047:
        a = (alt + 2) // 4
        word, alt_c = 0x800 | a, a * 4
    else:
        word, alt_c = alt, alt
    q = rng.randint(0, 7)
    cb, cu = s7(rng.uniform(-10, 20) * 10, 5)
    wb, wu = u7(rng.uniform(0, 120) * 2, 5)
    hb = rng.randint(0, 255)
    emit("thermal-%02d" % i, "thermal", rand_hdr(9, i),
         p + struct.pack("<H", word | (q << 12)) + bytes([cb, wb, hb]),
         {"lat": la, "lon": lo, "alt_m": alt_c, "confidence_pct": r(q * 100 / 7, 0),
          "climb_ms": r(cu * 0.1, 1), "wind_speed_kmh": wu * 0.5, "wind_heading_deg": r(hb * 360 / 256, 1)})

# Hardware info, both formats.
DEVICES = {(0x11, 0x01): "Skytraxx 3.0", (0x11, 0x07): "Skytraxx SIX", (0x11, 0x10): "Naviter Oudie 5",
           (0x11, 0x20): "Skybean Strato", (0x01, 0x01): "Skytraxx wind station",
           (0xFB, 0x01): "Skytraxx WiFi base station", (0x08, 0x33): None}
for i, ((manu, dev), name) in enumerate(sorted(DEVICES.items())):
    y, m, d, expm = rng.randint(2019, 2040), rng.randint(1, 12), rng.randint(1, 28), bool(i & 1)
    word = (expm << 15) | ((y - 2019) << 9) | (m << 5) | d
    base = {"device_type_id": dev, "firmware_build": "%04d-%02d-%02d" % (y, m, d), "firmware_experimental": expm}
    if name:
        base["device_type"] = name
    up = rng.randint(0, 4095)
    e8 = dict(base)
    e8["uptime_min"] = up * 0.5
    emit("hwinfo8-%02d" % i, "hw_info", header(8, manu, 0x0100 + i),
         bytes([dev]) + struct.pack("<H", word) + struct.pack("<H", up << 4), e8)
    icao = rng.getrandbits(24)
    upm = rng.randint(0, 65535)
    eA = dict(base)
    eA.update({"icao": "%06X" % icao, "uptime_min": upm})
    emit("hwinfoA-%02d" % i, "hw_info", header(0x0A, manu, 0x0200 + i),
         bytes([0x40 | 0x20 | 0x10, dev]) + struct.pack("<H", word) + le24(icao) + struct.pack("<H", upm), eA)

# Landmarks: a text label.
p, la, lo = pos(46.6863, 7.8632)
emit("landmark-text", "landmarks", header(5, 0x01, 0x0123), bytes([0x20, 0x01]) + p + b"Seil!\x00",
     {"ttl_min": 30, "subtype": "text", "layer": "warning", "lat": la, "lon": lo, "text": "Seil!"})

if "--fixture" in sys.argv[1:]:
    # The first frames of each kind, in corpus order.
    seen = {}
    kept = []
    for o in out:
        seen[o["kind"]] = seen.get(o["kind"], 0) + 1
        if seen[o["kind"]] <= 8:
            kept.append(o)
    out = kept

for o in out:
    print(json.dumps(o, ensure_ascii=False, sort_keys=True))
