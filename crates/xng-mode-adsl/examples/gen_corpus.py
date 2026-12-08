#!/usr/bin/env python3
"""Independent ADS-L test-corpus generator.

A second implementation of the ADS-L transmit side, written from the EASA
ADS-L 4 SRD860 specification (Issue 1 and Issue 2) in a different language
from the Rust decoder and sharing no code with it. It writes

  tests/data/corpus.json      packets (hex) with the field values that went in
  tests/data/iq/*.cs8         IQ captures of those packets (interleaved int8)

The Rust tests decode both and compare against the values recorded here, so
neither the frame layer nor the demodulator is checked against its own
encoder.

Fields are packed straight from the spec's bit-offset tables (B.3: bit 0 is
the LSB, multi-byte values little-endian). The older `gen_vector.py` packs
the same Traffic layout byte by byte the way the OGN `ADSL_Packet` struct
does; this script asserts that both give identical bytes for that vector.

    python3 crates/xng-mode-adsl/examples/gen_corpus.py

needs numpy. The output is deterministic (fixed seed).
"""

import json
import os

import numpy as np

HERE = os.path.dirname(os.path.abspath(__file__))
OUT = os.path.join(HERE, "..", "tests", "data")

M32 = 0xFFFFFFFF


# --- bit packing (B.3) -------------------------------------------------------

class Bits:
    def __init__(self):
        self.acc = 0
        self.off = 0

    def put(self, value, width):
        assert 0 <= value < (1 << width), (value, width)
        self.acc |= value << self.off
        self.off += width
        return self

    def bytes(self):
        assert self.off % 8 == 0, self.off
        return self.acc.to_bytes(self.off // 8, "little")


# --- exponential encoding (G.1.6): value = 2^e * (2^N + base) - 2^N -----------

def vr_encode(value, n):
    for e in range(4):
        base = ((value + (1 << n)) >> e) - (1 << n)
        if 0 <= base < (1 << n):
            return (e << n) | base
    raise ValueError(value)


def vr_encode_signed(value, n):
    return ((1 if value < 0 else 0) << (n + 2)) | vr_encode(abs(value), n)


# --- scrambling (E.2): XXTEA, zero key, 6 rounds -----------------------------

def xxtea_encrypt_zero_key(words, rounds=6):
    n = len(words)
    v = list(words)
    total = 0
    z = v[n - 1]
    for _ in range(rounds):
        total = (total + 0x9E3779B9) & M32
        for p in range(n):
            y = v[(p + 1) % n]
            mx = ((((z >> 5) ^ (y << 2)) + ((y >> 3) ^ (z << 4))) ^ ((total ^ y) + z)) & M32
            v[p] = (v[p] + mx) & M32
            z = v[p]
    return v


# --- error control -----------------------------------------------------------

def crc24(data):
    """Mode S polynomial x^24+x^23+...+x^10+x^3+1, zero initial value."""
    crc = 0
    for b in data:
        crc ^= b << 16
        for _ in range(8):
            crc <<= 1
            if crc & 0x1000000:
                crc ^= 0x1FFF409
    return crc


def crc8_ldr(data):
    crc = 0x71
    for b in data:
        crc ^= b
        for _ in range(8):
            crc = ((crc << 1) ^ 0x07) & 0xFF if crc & 0x80 else (crc << 1) & 0xFF
    return crc


# Reed-Solomon RS(255,223), E.3.2: field 1+x^2+x^3+x^4+x^8, primitive element
# 11, first consecutive root 121, 32 parity symbols. The spec has no worked
# example; "primitive element 11" is read as generator roots a^(11*(121+i)).

GF_EXP = [1] * 255
for _i in range(1, 255):
    _v = GF_EXP[_i - 1] << 1
    GF_EXP[_i] = _v ^ 0x11D if _v & 0x100 else _v
GF_LOG = {v: i for i, v in enumerate(GF_EXP)}


def gf_mul(a, b):
    return 0 if a == 0 or b == 0 else GF_EXP[(GF_LOG[a] + GF_LOG[b]) % 255]


def rs_generator():
    g = [1]                                   # highest degree first
    for i in range(32):
        root = GF_EXP[(11 * (121 + i)) % 255]
        nxt = g + [0]
        for j, c in enumerate(g):
            nxt[j + 1] ^= gf_mul(c, root)
        g = nxt
    return g


RS_GEN = rs_generator()


def rs_parity(protected):
    """Remainder of (zero padding + protected) * x^32 divided by the generator."""
    msg = [0] * (223 - len(protected)) + list(protected) + [0] * 32
    for i in range(223):
        c = msg[i]
        if c:
            for j, g in enumerate(RS_GEN):
                msg[i + j] ^= gf_mul(c, g)
    return bytes(msg[223:])


# --- packets -----------------------------------------------------------------

def adsl_header(ptype, amt, address, relay=0):
    return Bits().put(ptype, 8).put(amt, 6).put(address, 24).put(0, 1).put(relay, 1).bytes()


def traffic_payload(t):
    lat = round(t["lat"] * 93206) & 0xFFFFFF if t.get("lat") is not None else t["lat_raw"]
    lon = round(t["lon"] * 46603) & 0xFFFFFF if t.get("lon") is not None else t["lon_raw"]
    b = Bits()
    b.put(t["timestamp_q"], 6).put(t["flight_state"], 2)
    b.put(t["category"], 5).put(t["emergency"], 3)
    b.put(lat, 24).put(lon, 24)
    b.put(t["speed_raw"] if "speed_raw" in t else vr_encode(round(t["speed"] / 0.25), 6), 8)
    b.put(t["alt_raw"] if "alt_raw" in t else vr_encode(t["alt"] + 320, 12), 14)
    b.put(t["climb_raw"] if "climb_raw" in t else vr_encode_signed(round(t["climb"] / 0.125), 6), 9)
    b.put(round(t["track"] / (360 / 512)) % 512, 9)
    b.put(t["sil"], 2).put(t["da"], 2).put(t["nic"], 4)
    b.put(t["hacc"], 3).put(t["vacc"], 2).put(t["velacc"], 2).put(0, 1)
    return b.bytes()


def status_payload(s):
    b = Bits()
    b.put(s["max_version"], 4).put(s["m_rx"], 2).put(s["ldr_rx"], 2).put(s["hdr_rx"], 2)
    b.put(s["mobile"], 2).put(s["rx_bitmap"], 8).put(s["tx_bitmap"], 8)
    b.put(s["xpdr"], 2).put(s["uplink_client"], 1).put(s["fisb_client"], 1).put(0, 24)
    return b.bytes()


def uplink_payload(targets):
    out = b""
    for amt, address, t in targets:
        out += Bits().put(amt, 6).put(address, 24).put(0, 2).bytes() + traffic_payload(t)
    while len(out) % 4 != 3:
        out += b"\x00"
    return out


def packet(net_header, data):
    """Network header + scrambled ADS-L data + CRC-24, or Reed-Solomon parity
    when the header's error control bit is set (what Packet Length counts)."""
    assert len(data) % 4 == 0
    key_index = (net_header >> 5) & 3
    if key_index == 0:
        words = [int.from_bytes(data[i:i + 4], "little") for i in range(0, len(data), 4)]
        scrambled = b"".join(w.to_bytes(4, "little") for w in xxtea_encrypt_zero_key(words))
    else:
        scrambled = data
    body = bytes([net_header]) + scrambled
    if net_header & 0x80:
        return body + rs_parity(body)
    return body + crc24(body).to_bytes(3, "big")


# --- physical layer (Subpart C) ----------------------------------------------

PHY = {
    #        chip rate, deviation, BT
    "m":     (100_000.0, 50_000.0, 0.5),
    "o-ldr": (38_400.0, 12_500.0, 1.0),
    "o-hdr": (200_000.0, 50_000.0, 0.5),
}


def bits_msb(data):
    return [(b >> i) & 1 for b in data for i in range(7, -1, -1)]


def manchester(bits):
    out = []
    for bit in bits:
        out += [0, 1] if bit else [1, 0]
    return out


def chips(phy, pkt):
    if phy == "m":
        return [0, 1] * 8 + [1, 0, 0, 1] * 2 + manchester(bits_msb(b"\x72\x4B" + bytes([len(pkt)]) + pkt))
    if phy == "o-hdr":
        return [1, 0] * 12 + bits_msb(b"\x2D\xD4" + bytes([len(pkt)]) + pkt)
    if phy == "o-ldr":
        assert len(pkt) == 24
        return [1, 0] * 40 + bits_msb(
            b"\xB4\x2B" + b"\x00\x00\x00\x00\x18\x71" + pkt + bytes([crc8_ldr(pkt)]))
    raise ValueError(phy)


def gfsk(phy, chip_list, fs, offset_hz=0.0, invert=False):
    rate, dev, bt = PHY[phy]
    spc = fs / rate
    n = int(round(len(chip_list) * spc))
    idx = np.minimum(((np.arange(n) + 0.5) / spc).astype(int), len(chip_list) - 1)
    nrz = np.where(np.array(chip_list)[idx] > 0, 1.0, -1.0)
    sigma = np.sqrt(np.log(2)) / (2 * np.pi * bt) * spc
    half = int(np.ceil(3 * sigma))
    k = np.arange(-half, half + 1)
    taps = np.exp(-k ** 2 / (2 * sigma ** 2))
    taps /= taps.sum()
    freq = np.convolve(np.pad(nrz, half, mode="edge"), taps, mode="valid")
    if invert:
        freq = -freq
    phase = 2 * np.pi * np.cumsum(offset_hz + dev * freq) / fs
    return np.exp(1j * phase)


def capture(fs, length_s, bursts, snr_db, rng, amp=0.35):
    """`bursts`: (start_s, phy, packet, channel_offset_hz, extra_offset_hz, invert, gain_db)."""
    n = int(fs * length_s)
    iq = np.zeros(n, dtype=complex)
    for start, phy, pkt, ch, extra, invert, gain_db in bursts:
        sig = gfsk(phy, chips(phy, pkt), fs, ch + extra, invert) * amp * 10 ** (gain_db / 20)
        s = int(start * fs)
        iq[s:s + len(sig)] += sig
    noise_power = amp ** 2 / 10 ** (snr_db / 10)
    iq += (rng.normal(size=n) + 1j * rng.normal(size=n)) * np.sqrt(noise_power / 2)
    out = np.empty(2 * n, dtype=np.int8)
    out[0::2] = np.clip(np.round(iq.real * 127), -127, 127)
    out[1::2] = np.clip(np.round(iq.imag * 127), -127, 127)
    return out


# --- the corpus ----------------------------------------------------------------

GLIDER = dict(timestamp_q=40, flight_state=2, category=4, emergency=1, lat=47.5, lon=8.5,
              speed=120.0, alt=1000, climb=10.0, track=90.0, sil=3, da=2, nic=11, hacc=6, vacc=3,
              velacc=2)
DRONE = dict(timestamp_q=7, flight_state=2, category=11, emergency=1, lat=52.3731, lon=4.8922,
             speed=12.5, alt=95, climb=-1.5, track=247.5, sil=0, da=0, nic=10, hacc=6, vacc=2,
             velacc=2)
PARAGLIDER = dict(timestamp_q=59, flight_state=2, category=7, emergency=1, lat=-33.9249,
                  lon=18.4241, speed=9.0, alt=1450, climb=2.5, track=12.65625, sil=0, da=0, nic=9,
                  hacc=5, vacc=2, velacc=1)
HELI_EMERGENCY = dict(timestamp_q=0, flight_state=2, category=15, emergency=3, lat=46.2044,
                      lon=6.1432, speed=61.0, alt=2400, climb=-10.0, track=180.0, sil=1, da=1,
                      nic=8, hacc=4, vacc=1, velacc=1)
NO_FIX_V1 = dict(timestamp_q=63, flight_state=0, category=1, emergency=0, lat=None, lon=None,
                 lat_raw=0x800000, lon_raw=0x800000, speed_raw=0xFF, alt_raw=0x3FFF,
                 climb_raw=0x1FF, track=0.0, sil=0, da=0, nic=0, hacc=0, vacc=0, velacc=0)
PARKED_V1 = dict(timestamp_q=12, flight_state=1, category=1, emergency=1, lat=51.4775,
                 lon=-0.4614, speed=0.0, alt=-12, climb=0.0, track=45.0, sil=0, da=0, nic=11,
                 hacc=7, vacc=3, velacc=3)
STATUS = dict(max_version=1, m_rx=3, ldr_rx=1, hdr_rx=0, mobile=2, rx_bitmap=0b1011101,
              tx_bitmap=0b001101, xpdr=2, uplink_client=1, fisb_client=0)


def expect_traffic(t, version):
    e = {
        "flight_state": ["undefined", "on_ground", "airborne", "reserved"][t["flight_state"]],
        "aircraft_category_code": t["category"],
        "emergency": ["undefined", "no_emergency", "general_emergency", "lifeguard_medical",
                      "no_communications", "unlawful_interference", "downed_aircraft",
                      "reserved"][t["emergency"]],
        "sil": t["sil"], "design_assurance": t["da"], "nic": t["nic"],
        "horizontal_accuracy": t["hacc"], "vertical_accuracy": t["vacc"],
        "velocity_accuracy": t["velacc"],
    }
    if t["timestamp_q"] < 60:
        e["timestamp_s"] = t["timestamp_q"] * 0.25
    if t.get("lat") is not None:
        e["lat"] = t["lat"]
        e["lon"] = t["lon"]
    if "speed" in t:
        e["ground_speed_mps"] = t["speed"]
        if not (version >= 1 and t["speed"] == 0):
            e["track_deg"] = t["track"]
    if "alt" in t:
        e["alt_hae_m"] = t["alt"]
    if "climb" in t:
        e["vertical_rate_mps"] = t["climb"]
    return e


def absent_traffic(t, version):
    keys = []
    if t["timestamp_q"] >= 60:
        keys.append("timestamp_s")
    if t.get("lat") is None:
        keys += ["lat", "lon"]
    if "speed" not in t:
        keys += ["ground_speed_mps", "track_deg"]
    elif version >= 1 and t["speed"] == 0:
        keys.append("track_deg")
    if "alt" not in t:
        keys.append("alt_hae_m")
    if "climb" not in t:
        keys.append("vertical_rate_mps")
    return keys


def traffic_case(name, net, amt, address, t, relay=0):
    version = net & 0xF
    pkt = packet(net, adsl_header(2, amt, address, relay) + traffic_payload(t))
    expect = dict(address="%06X" % address, address_table=amt, relay=bool(relay),
                  protocol_version=version, **expect_traffic(t, version))
    return dict(name=name, packet=pkt.hex(),
                records=[dict(kind="traffic", expect=expect, absent=absent_traffic(t, version))])


def build_cases():
    cases = [
        traffic_case("traffic_glider_icao_v0", 0x00, 5, 0x3C5EE2, GLIDER),
        traffic_case("traffic_drone_open_v1", 0x01, 9, 0x2A0F31, DRONE),
        traffic_case("traffic_paraglider_fanet_relayed", 0x00, 8, 0x11ABCD, PARAGLIDER, relay=1),
        traffic_case("traffic_heavy_rotorcraft_medical_v1", 0x01, 6, 0xDD4E21, HELI_EMERGENCY),
        traffic_case("traffic_no_fix_v1", 0x01, 0, 0x7F00FF, NO_FIX_V1),
        traffic_case("traffic_parked_v1", 0x01, 5, 0x400A1B, PARKED_V1),
        traffic_case("traffic_unscrambled_key3_v1", 0x61, 7, 0x123456, DRONE),
    ]

    pkt = packet(0x01, adsl_header(3, 5, 0x3C5EE2) + status_payload(STATUS))
    assert len(pkt) == 16
    cases.append(dict(name="status_v1", packet=pkt.hex(), records=[dict(kind="status", expect=dict(
        address="3C5EE2", address_table=5, protocol_version=1, max_protocol_version=1,
        m_band_receive="full", o_band_ldr_receive="occasional", o_band_hdr_receive="none",
        mobile="online", receives=["flarm", "fanet", "ogn_tracker", "adsb_1090", "mode_s"],
        transmits=["flarm", "fanet", "ogn_tracker"], transponder="mode_s",
        traffic_uplink_client=True, fisb_client=False), absent=[])]))

    targets = [(5, 0x3C5EE2, GLIDER), (9, 0x2A0F31, DRONE), (6, 0xDD4E21, HELI_EMERGENCY)]
    pkt = packet(0x01, adsl_header(4, 7, 0x0A0B0C) + uplink_payload(targets))
    assert len(pkt) == 1 + 5 + 59 + 3
    cases.append(dict(name="traffic_uplink_three_targets_v1", packet=pkt.hex(), records=[
        dict(kind="traffic_uplink", expect=dict(address="%06X" % a, address_table=amt,
                                                uplink_station="0A0B0C", **expect_traffic(t, 1)),
             absent=absent_traffic(t, 1))
        for amt, a, t in targets]))

    # The same uplink with four targets, long enough (> 64 bytes) that Issue 2
    # recommends Reed-Solomon instead of the CRC.
    targets = targets + [(8, 0x11ABCD, PARAGLIDER)]
    pkt = packet(0x81, adsl_header(4, 7, 0x0A0B0C) + uplink_payload(targets))
    assert len(pkt) == 1 + 5 + 79 + 32
    cases.append(dict(name="traffic_uplink_four_targets_fec_v1", packet=pkt.hex(), records=[
        dict(kind="traffic_uplink", expect=dict(address="%06X" % a, address_table=amt,
                                                uplink_station="0A0B0C", **expect_traffic(t, 1)),
             absent=absent_traffic(t, 1))
        for amt, a, t in targets]))

    info = bytes([(1 << 6) | 5]) + b"D-KXNG".ljust(14, b"\x00")
    pkt = packet(0x00, adsl_header(0x42, 7, 0x123456) + info)
    cases.append(dict(name="ogn_info_registration", packet=pkt.hex(), records=[dict(
        kind="ogn_diagnostics", expect=dict(address="123456", record="info",
                                            info_key="registration", info_value="D-KXNG"),
        absent=[])]))

    pkt = packet(0x01, adsl_header(6, 9, 0x2A0F31) + bytes(range(27)))
    cases.append(dict(name="remote_id_placeholder", packet=pkt.hex(), records=[dict(
        kind="remote_id", expect=dict(address="2A0F31", data=bytes(range(27)).hex()),
        absent=[])]))
    return cases


LEGACY_VECTOR = bytes([
    0x00, 0x57, 0xee, 0x00, 0x23, 0xd8, 0x06, 0x67, 0x95, 0x5b, 0x5b, 0x52, 0x47, 0xbe, 0xf2,
    0x49, 0x41, 0xc8, 0xd5, 0x6a, 0xaa, 0xcd, 0x0d, 0x5f,
])


def main():
    cases = build_cases()
    by_name = {c["name"]: bytes.fromhex(c["packet"]) for c in cases}
    # Cross-check: the spec-offset packing here reproduces the bytes that
    # gen_vector.py builds the OGN-struct way.
    assert by_name["traffic_glider_icao_v0"] == LEGACY_VECTOR, by_name["traffic_glider_icao_v0"].hex()

    rng = np.random.default_rng(868)
    os.makedirs(os.path.join(OUT, "iq"), exist_ok=True)
    glider, drone = by_name["traffic_glider_icao_v0"], by_name["traffic_drone_open_v1"]
    status, uplink = by_name["status_v1"], by_name["traffic_uplink_three_targets_v1"]
    uplink_fec = by_name["traffic_uplink_four_targets_fec_v1"]
    para, heli = by_name["traffic_paraglider_fanet_relayed"], by_name["traffic_heavy_rotorcraft_medical_v1"]

    captures = [
        # One M-band channel at twice its channel rate: a clean burst, a
        # short Status packet, a burst 9 kHz off frequency, and one from a
        # spectrally inverted receiver.
        dict(file="m_band_1000k.cs8", rate=1_000_000, center_hz=868_200_000,
             channels=[868_200_000], length=0.036, snr_db=18.0, bursts=[
                 (0.002, "m", glider, 0, 0, False, 0), (0.010, "m", status, 0, 0, False, 0),
                 (0.017, "m", drone, 0, 9_000, False, -3), (0.026, "m", para, 0, -6_000, True, 0)],
             expect=["traffic_glider_icao_v0", "status_v1", "traffic_drone_open_v1",
                     "traffic_paraglider_fanet_relayed"]),
        # Both M-band channels in one 2 MS/s capture centered between them,
        # bursts overlapping in time on the two channels, at 1 dB SNR in the
        # 2 MHz bandwidth (Eb/N0 about 17 dB).
        dict(file="m_band_both_2000k.cs8", rate=2_000_000, center_hz=868_300_000,
             channels=[868_200_000, 868_400_000], length=0.022, snr_db=1.0, bursts=[
                 (0.002, "m", glider, -100_000, 2_000, False, 0),
                 (0.004, "m", drone, 100_000, -4_000, False, 0),
                 (0.011, "m", heli, 100_000, 5_000, False, -2),
                 (0.013, "m", status, -100_000, 0, False, 0)],
             expect=["traffic_glider_icao_v0", "traffic_drone_open_v1",
                     "traffic_heavy_rotorcraft_medical_v1", "status_v1"]),
        # O-band: an LDR burst, an HDR Traffic burst, a three-target HDR
        # Traffic Uplink and a four-target one with Reed-Solomon parity, all
        # on 869.525 MHz.
        dict(file="o_band_2000k.cs8", rate=2_000_000, center_hz=869_525_000,
             channels=[869_525_000], length=0.032, snr_db=15.0, bursts=[
                 (0.002, "o-ldr", glider, 0, 1_500, False, 0),
                 (0.014, "o-hdr", drone, 0, -8_000, False, 0),
                 (0.019, "o-hdr", uplink, 0, 3_000, False, 0),
                 (0.024, "o-hdr", uplink_fec, 0, -2_000, False, 0)],
             expect=["traffic_glider_icao_v0", "traffic_drone_open_v1",
                     "traffic_uplink_three_targets_v1",
                     "traffic_uplink_four_targets_fec_v1"]),
    ]
    manifest = []
    for c in captures:
        data = capture(c["rate"], c["length"], c["bursts"], c["snr_db"], rng)
        data.tofile(os.path.join(OUT, "iq", c["file"]))
        manifest.append(dict(
            file="iq/" + c["file"], format="cs8", sample_rate=c["rate"], center_hz=c["center_hz"],
            channels=c["channels"], snr_db=c["snr_db"], expect=c["expect"],
            bursts=[dict(start_s=b[0], band=b[1], channel_offset_hz=b[3], carrier_error_hz=b[4],
                         inverted=b[5], gain_db=b[6]) for b in c["bursts"]]))
    with open(os.path.join(OUT, "corpus.json"), "w") as f:
        json.dump(dict(packets=cases, captures=manifest), f, indent=1)
        f.write("\n")
    print(f"{len(cases)} packets, {len(captures)} captures -> {os.path.normpath(OUT)}")


if __name__ == "__main__":
    main()
