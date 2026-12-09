#!/usr/bin/env python3
"""Drone link benchmark: xng-mode-dronelink on a labelled corpus.

  python3 bench/dronelink/run.py <workdir> [--quick] [--corpus manifest.csv]
                                  [--scenarios a,b,...] [--append]

--scenarios runs only the named synthetic scenarios; --append adds to the
rows already in <workdir>/results.json (to run the corpus in parts).

Synthetic corpus (always): every scenario of `dronelink_bench list` at a
range of signal levels, plus signals that are not drone links (Wi-Fi,
Bluetooth, LTE, noise). Each capture is scored on three questions: was a
drone link reported (detection), was the right family named, and how long
after the link came up. The same captures go through `baseline.py`, an
energy-and-shape detector after the method the open drone-band monitors
document, which answers the first question only.

Recorded corpus (--corpus): a CSV with one capture per line,
`path,rate,center_hz,family`, where family is the link family a detector
should name or `none`. Formats by extension: cf32, cs16, cs8, cu8. Use it for
your own recordings and for public sets (see README.md).

Writes <workdir>/results.json and prints a table.
"""
import csv
import json
import os
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(os.path.dirname(HERE))
BENCH = os.path.join(ROOT, "target", "release", "examples", "dronelink_bench")
WIDE = {"ocusync-10", "ocusync-20", "ofdm-unknown", "wifi", "lte"}


def sh(*args):
    return subprocess.run(args, check=True, capture_output=True, text=True).stdout


def fmt_of(path, fmt=None):
    return (fmt or path.rsplit(".", 1)[-1]).lower()


def run_xng(path, rate, center, fmt=None):
    env = dict(os.environ, DRONELINK_FORMAT=fmt_of(path, fmt))
    return json.loads(subprocess.run([BENCH, "run", path, str(rate), str(center)], check=True, capture_output=True,
                                     text=True, env=env).stdout)


def run_baseline(path, rate, center, fmt=None):
    if fmt_of(path, fmt) not in ("cf32", "cs16"):
        return None
    try:
        return json.loads(sh(sys.executable, os.path.join(HERE, "baseline.py"), path, str(rate), str(center),
                             fmt_of(path, fmt)))
    except (subprocess.CalledProcessError, FileNotFoundError):
        return None


def score(expect, x, base):
    fams = sorted({l["family"] for l in x["links"]})
    first = min((l["reported_after_s"] for l in x["links"]), default=None)
    return {
        "expect": expect,
        "xng_families": fams,
        "xng_detected": bool(fams),
        "xng_named": expect in fams if expect else None,
        "xng_false_links": [f for f in fams if f != expect],
        "xng_reported_after_s": first,
        "xng_confidence": max((l["confidence"] for l in x["links"] if l["family"] == expect), default=None),
        "xng_realtime_factor": round(x["realtime_factor"], 2),
        "xng_rejected": x["rejected"],
        "baseline_alarm": base["alarm"] if base else None,
        "baseline_class": base["class"] if base else None,
        "baseline_alarm_after_s": base["alarm_after_s"] if base else None,
    }


def main():
    args = [a for i, a in enumerate(sys.argv[1:], 1) if not a.startswith("--") and sys.argv[i - 1] not in ("--corpus", "--scenarios")]
    if not args:
        sys.exit(__doc__)
    work = args[0]
    quick = "--quick" in sys.argv
    os.makedirs(work, exist_ok=True)
    subprocess.run(["cargo", "build", "--release", "-p", "xng-mode-dronelink", "--example", "dronelink_bench"],
                   check=True, cwd=ROOT)
    rows = []
    out = os.path.join(work, "results.json")
    if "--append" in sys.argv and os.path.exists(out):
        with open(out) as f:
            rows = json.load(f)["captures"]
    scenarios = json.loads(sh(BENCH, "list"))
    if "--scenarios" in sys.argv:
        want = sys.argv[sys.argv.index("--scenarios") + 1].split(",")
        scenarios = [s for s in scenarios if s["name"] in want]
    for sc in scenarios:
        wide = sc["name"] in WIDE
        rate = 20_000_000 if wide or sc["name"] == "bluetooth" else 10_000_000
        if sc["family"] is None:
            levels, secs = [15], (12 if not quick else 6)
        elif wide:
            levels, secs = ([0, 2, 4, 8, 14] if not quick else [2, 14]), 4
        else:
            levels, secs = ([4, 6, 8, 12, 20] if not quick else [6, 20]), 4
        for snr in levels:
            path = os.path.join(work, f"{sc['name']}_{snr}.cf32")
            sh(BENCH, "sim", sc["name"], path, str(rate), str(secs), str(snr))
            x = run_xng(path, rate, sc["center_hz"])
            b = run_baseline(path, rate, sc["center_hz"])
            os.remove(path)
            r = {"capture": sc["name"], "what": sc["what"], "snr_db": snr, "rate": rate, "seconds": secs,
                 **score(sc["family"], x, b)}
            rows.append(r)
            show(r)
    manifest = None
    if "--corpus" in sys.argv:
        manifest = sys.argv[sys.argv.index("--corpus") + 1]
    elif os.environ.get("XNG_CORPUS"):
        m = os.path.join(os.environ["XNG_CORPUS"], "iq", "drone-link", "manifest.jsonl")
        manifest = m if os.path.exists(m) else None
    if manifest:
        base_dir = os.path.dirname(os.path.abspath(manifest))
        with open(manifest) as f:
            lines = [l for l in f if l.strip() and not l.startswith("#")]
        if manifest.endswith(".jsonl"):
            caps = [(c["file"], c["rate"], c["center"], str(c.get("expect") or "none"), c.get("format"))
                    for c in map(json.loads, lines)]
        else:
            caps = [[c.strip() for c in line[:4]] + [None] for line in csv.reader(lines)]
        for path, rate, center, fam, fmt in caps:
            path = path if os.path.isabs(path) else os.path.join(base_dir, path)
            if not os.path.exists(path):
                print(f"skipped, not on disk: {path}", file=sys.stderr)
                continue
            expect = None if fam.lower() in ("none", "") else fam
            x = run_xng(path, float(rate), float(center), fmt)
            b = run_baseline(path, float(rate), float(center), fmt)
            r = {"capture": os.path.basename(path), "what": "recorded", "snr_db": None, "rate": float(rate),
                 "seconds": x["seconds"], **score(expect, x, b)}
            rows.append(r)
            show(r)
    links = [r for r in rows if r["expect"]]
    others = [r for r in rows if not r["expect"]]
    summary = {
        "captures_with_a_link": len(links),
        "xng_detected": sum(r["xng_detected"] for r in links),
        "xng_named_correctly": sum(bool(r["xng_named"]) for r in links),
        "xng_wrong_family": sum(bool(r["xng_false_links"]) for r in links),
        "baseline_detected": sum(bool(r["baseline_alarm"]) for r in links),
        "captures_without_a_link": len(others),
        "xng_false_alarms": sum(r["xng_detected"] for r in others),
        "baseline_false_alarms": sum(bool(r["baseline_alarm"]) for r in others),
    }
    with open(out, "w") as f:
        json.dump({"summary": summary, "captures": rows}, f, indent=1)
    print(json.dumps(summary, indent=1))


def show(r):
    snr = "" if r["snr_db"] is None else f"{r['snr_db']:>3} dB"
    xng = ",".join(r["xng_families"]) or "-"
    after = "" if r["xng_reported_after_s"] is None else f"{r['xng_reported_after_s']:.1f}s"
    base = "-" if not r["baseline_alarm"] else r["baseline_class"]
    print(f"{r['capture']:<14} {snr:>6}  expect {str(r['expect']):<13} xng {xng:<22} {after:>5} "
          f"x{r['xng_realtime_factor']:<5} baseline {base}", flush=True)


if __name__ == "__main__":
    main()
