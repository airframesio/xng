#!/usr/bin/env python3
"""Off-air navaid gates for bench/run.sh: decode the real VOR, ILS and DME
fixtures with `xng decode --json` and print one `name value` line per gate.

Fixtures (release assets, xng-corpus iq/vor, iq/ils, iq/dme):
  vor_klo_114850k_48k.cf32  KLO VOR 114.85 MHz, rebuilt from voracious' off-air
                            AM fixture (MIT); voracious expects a radial of
                            about 119 degrees and ident KLO.
  vor_arl_116000k_48k.cf32  ARL VOR 116.00 MHz, the same; about 115 degrees,
                            ident ARL, keyed twice in full in the file.
  ils_loc_110700k_48k.cf32  110.70 MHz localizer envelope (voracious); DDM
                            0.128 measured straight from the envelope tones.
  dme_cnr_1207M_2500k_12s.cs16  Colmenar CNR VOR-DME 120X reply channel,
                            12 s of Daniel Estevez's recording (CC BY 4.0):
                            ident CNR, about 920 strong pairs/s counted
                            independently, plus weak co-channel pairs.

Gates print tenths of a degree / thousandths of DDM so run.sh compares
integers. Usage: offair_check.py XNG_BINARY DATA_DIR
"""
import json, os, subprocess, sys

XNG, DATA = sys.argv[1], sys.argv[2]


def decode(name, fmt, mode, rate, center, chan):
    path = os.path.join(DATA, name)
    if not os.path.exists(path):
        return None
    out = subprocess.run(
        [XNG, "decode", path, "-f", fmt, "-m", mode, "-r", str(rate), "-c", center, "--channels", chan, "--json"],
        capture_output=True, text=True, check=True).stdout
    rows = []
    for line in out.splitlines():
        try:
            rows.append(json.loads(line)["body"]["details"])
        except (ValueError, KeyError):
            pass
    return rows


def ang_err(a, b):
    return abs((a - b + 180.0) % 360.0 - 180.0)


def vor(name, freq, radial, ident, key):
    rows = decode(name, "cf32", "vor", 48000, f"{freq}M", freq)
    if rows is None:
        print(f"skip {key}")
        return
    rads = [r["vor"]["radial_deg"] for r in rows if r.get("vor", {}).get("radial_deg") is not None]
    worst = max(ang_err(x, radial) for x in rads) if rads else 999.0
    print(f"{key}_reports {len(rads)}")
    print(f"{key}_radial_err_max {round(worst * 10)}")
    words = {r.get("ident_last") for r in rows}
    print(f"{key}_ident_heard {int(ident in words)}")
    if key == "vor_arl":  # only ARL is keyed twice in full in its file
        print(f"{key}_ident_voted {int(any(r.get('ident') == ident for r in rows))}")


vor("vor_klo_114850k_48k.cf32", "114.850", 119.0, "KLO", "vor_klo")
vor("vor_arl_116000k_48k.cf32", "116.000", 115.0, "ARL", "vor_arl")

rows = decode("ils_loc_110700k_48k.cf32", "cf32", "ils", 48000, "110.700M", "110.700")
if rows is None:
    print("skip ils_loc")
else:
    ddms = [r["ils"][0]["ddm"] for r in rows if r.get("ils")]
    print(f"ils_loc_reports {len(ddms)}")
    worst = max(abs(d - 0.128) for d in ddms) if ddms else 9.0
    print(f"ils_loc_ddm_err_max {round(worst * 1000)}")

rows = decode("dme_cnr_1207M_2500k_12s.cs16", "cs16", "dme", 2500000, "1207M", "1207.0")
if rows is None:
    print("skip dme_cnr")
else:
    idents = [r for r in rows if r.get("morse")]
    print(f"dme_cnr_ident {sum(1 for r in idents if r.get('ident') == 'CNR')}")
    print(f"dme_cnr_ident_wrong_max {sum(1 for r in idents if r.get('ident') != 'CNR')}")
    pps = [r["pps"] for r in rows if "pps" in r and r.get("spacing_us") == 12]
    print(f"dme_cnr_pps {round(max(pps)) if pps else 0}")
    print(f"dme_cnr_pps_max {round(max(pps)) if pps else 0}")
