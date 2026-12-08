#!/usr/bin/env python3
"""Check xng's Bluetooth Classic encoding against libbtbb.

libbtbb (the Ubertooth / gr-bluetooth baseband library, GPL-2.0) is used
here only as a black box through its public C API: it is handed bit streams
produced by xng's encoder and asked what it sees. Nothing of it is linked
into or copied into xng.

    cargo run -q -p xng-mode-bluetooth --example bt_classic_vectors > vectors.txt
    python3 bench/bluetooth/check_libbtbb.py vectors.txt

Needs the libbtbb shared library (Debian/Ubuntu: `apt install libbtbb1`).
Exit status 0 when every vector is read back the same way.
"""
import ctypes
import ctypes.util
import sys

LAP_ANY = 0xFFFFFFFF
WHITENED, UAP_VALID, CLK6_VALID, CLK27_VALID = 0, 2, 4, 5


def load():
    name = ctypes.util.find_library("btbb") or "libbtbb.so.1"
    lib = ctypes.CDLL(name)
    lib.btbb_find_ac.argtypes = [ctypes.c_char_p, ctypes.c_int, ctypes.c_uint32, ctypes.c_int,
                                 ctypes.POINTER(ctypes.c_void_p)]
    lib.btbb_packet_set_data.argtypes = [ctypes.c_void_p, ctypes.c_char_p, ctypes.c_int, ctypes.c_uint8,
                                         ctypes.c_uint32]
    for f in ("btbb_packet_get_lap", "btbb_packet_get_type", "btbb_packet_get_lt_addr",
              "btbb_packet_get_ac_errors", "btbb_packet_get_payload_length", "btbb_decode",
              "btbb_decode_header", "btbb_decode_payload", "btbb_header_present"):
        getattr(lib, f).argtypes = [ctypes.c_void_p]
    lib.btbb_packet_get_lap.restype = ctypes.c_uint32
    lib.btbb_packet_set_uap.argtypes = [ctypes.c_void_p, ctypes.c_uint8]
    lib.btbb_packet_set_flag.argtypes = [ctypes.c_void_p, ctypes.c_int, ctypes.c_int]
    lib.btbb_packet_get_flag.argtypes = [ctypes.c_void_p, ctypes.c_int]
    lib.btbb_gen_syncword.restype = ctypes.c_uint64
    lib.btbb_gen_syncword.argtypes = [ctypes.c_int]
    lib.btbb_init(2)
    return lib


def main(path):
    lib = load()
    failures = 0
    for line in open(path):
        name, lap, uap, clk6, ptype, bits = line.split()
        lap, uap, clk6, ptype = int(lap, 16), int(uap, 16), int(clk6, 16), int(ptype)
        # A little idle air either side of the packet.
        stream = bytes([0, 1, 1, 0, 0, 0, 1, 0, 1, 1]) + bytes(int(b) for b in bits) + bytes(3200)
        pkt = ctypes.c_void_p()
        off = lib.btbb_find_ac(stream, len(stream) - 72, LAP_ANY, 2, ctypes.byref(pkt))
        problems = []
        if off < 0:
            problems.append("no access code found")
        else:
            # libbtbb reports where the sync word starts: after the ten idle
            # bits and the four-bit preamble.
            if off != 14:
                problems.append(f"sync word at {off}, expected 14")
            got_lap = lib.btbb_packet_get_lap(pkt)
            if got_lap != lap:
                problems.append(f"LAP {got_lap:06x}")
            if lib.btbb_packet_get_ac_errors(pkt) != 0:
                problems.append("access-code errors")
            if ptype != 255:
                # clkn counts 312.5 us ticks: CLK1-6 are bits 1-6.
                lib.btbb_packet_set_data(pkt, stream[off:], len(stream) - off, 0, clk6 << 1)
                lib.btbb_packet_set_uap(pkt, uap)
                lib.btbb_packet_set_flag(pkt, UAP_VALID, 1)
                lib.btbb_packet_set_flag(pkt, CLK6_VALID, 1)
                lib.btbb_packet_set_flag(pkt, CLK27_VALID, 1)
                lib.btbb_packet_set_flag(pkt, WHITENED, 1)
                if not lib.btbb_header_present(pkt):
                    problems.append("no header seen")
                # btbb_decode returns 1 for a header-only packet, 10 for a
                # data payload whose CRC verifies and 1000 for an FHS whose
                # CRC verifies; 0 or 2 mean a failed check.
                rv = lib.btbb_decode(pkt)
                want = {0: 1, 1: 1, 2: 1000}.get(ptype, 10)
                if rv != want:
                    problems.append(f"btbb_decode returned {rv}, expected {want}")
                got_type = lib.btbb_packet_get_type(pkt)
                if got_type != ptype:
                    problems.append(f"type {got_type}")
        print(f"{name:10s} {'ok' if not problems else 'MISMATCH: ' + '; '.join(problems)}")
        failures += bool(problems)
    # libbtbb holds the sync word with the first transmitted bit as bit 0.
    sw = lib.btbb_gen_syncword(0x9E8B33)
    if f"{sw:064b}"[::-1] != f"{0x475C58CC73345E72:064b}":
        print(f"GIAC sync word MISMATCH: {sw:016x}")
        failures += 1
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1]))
