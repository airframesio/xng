#!/usr/bin/env python3
"""drone-rf benchmark on RFUAV excerpts (see README.md).

  run.py [DATA] [--out results.json] [--write-profiles FILE] [--sets test,val]
              [--noise none,0,10,20] [--profiles FILE]

DATA is the folder fetch_rfuav.py filled; without it, `$XNG_CORPUS/iq/dronerf`
is used, and the run is skipped (exit 0) when neither holds excerpts. Every file in DATA/enr is enrolled
(first 0.5 s), then every file of the chosen sets is classified against all
profiles; the answer is right when the best-scoring device is the file's own.
`--noise X` adds white noise X dB above the excerpt's own mean power before
classifying ("none" leaves the recording as it is).
"""
import argparse, glob, json, os, re, statistics, subprocess

HERE = os.path.dirname(os.path.abspath(__file__))
BENCH = os.environ.get("DRONERF_BENCH", os.path.join(HERE, "../../target/release/examples/dronerf_bench"))
RATE = "100000000"


def split(tag):
    slug, _, variant = tag.partition("@")
    return slug, variant


def center(data, tag):
    """RF centre from the recording's XML sidecar. A few sidecars do not
    extract; then another setting of the same device is used, then 2.44 GHz
    (the dataset's usual centre). Returns (hz, read_from_own_sidecar)."""
    slug = tag.partition("@")[0]
    own = [os.path.join(data, "meta", t + ".xml") for t in (tag, slug)]
    for p in own + sorted(glob.glob(os.path.join(data, "meta", slug + "@*.xml"))):
        if os.path.exists(p):
            m = re.search(r"<CenterFrequency>([0-9.]+)", open(p, errors="replace").read())
            if m:
                return int(float(m.group(1))), p in own
    return 2_440_000_000, False


def enroll(data):
    devices = json.load(open(os.path.join(HERE, "devices.json")))
    profiles = []
    for f in sorted(glob.glob(os.path.join(data, "enr", "*.cf32"))):
        tag = os.path.basename(f)[:-5]
        slug, variant = split(tag)
        make, model = devices.get(slug, ["", ""])
        src = open(f[:-5] + ".src").read().strip()
        out = subprocess.run(
            [BENCH, "enroll", slug.replace("_", " "), variant, make, model, "RFUAV " + src, f, RATE, str(center(data, tag)[0]), "0.5"],
            capture_output=True, text=True, check=True).stdout
        profiles.append(json.loads(out))
    return {"profiles": profiles}


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("data", nargs="?")
    ap.add_argument("--out", default=os.path.join(HERE, "results.json"))
    ap.add_argument("--write-profiles")
    ap.add_argument("--profiles")
    ap.add_argument("--sets", default="test,val")
    ap.add_argument("--noise", default="none,0,10,20")
    args = ap.parse_args()
    if not args.data and os.environ.get("XNG_CORPUS"):
        args.data = os.path.join(os.environ["XNG_CORPUS"], "iq", "dronerf")
    # Enrolment excerpts are needed only when no profile database is given.
    # With profiles given, one set with excerpts is enough (empty sets are
    # skipped below).
    need = ["enr"] if not args.profiles else [s for s in args.sets.split(",") if s]
    if not args.data or not any(glob.glob(os.path.join(args.data, s, "*.cf32")) for s in need):
        print("drone-rf bench: no excerpts (pass DATA or set XNG_CORPUS); skipped")
        return

    if args.profiles:
        db_path = args.profiles
    else:
        db = enroll(args.data)
        db_path = args.write_profiles or os.path.join(args.data, "profiles.json")
        with open(db_path, "w") as f:
            json.dump(db, f, separators=(",", ":"))
            f.write("\n")
        print(f"enrolled {len(db['profiles'])} profiles -> {db_path}")

    results = {"summary": [], "files": []}
    for s in args.sets.split(","):
        files = sorted(glob.glob(os.path.join(args.data, s, "*.cf32")))
        if not files:
            continue
        for noise in args.noise.split(","):
            ok = top3 = 0
            snrs = []
            for f in files:
                tag = os.path.basename(f)[:-5]
                want = split(tag)[0].replace("_", " ")
                secs = min(0.5, os.path.getsize(f) / 8 / float(RATE))
                r = json.loads(subprocess.run(
                    [BENCH, "classify", db_path, f, RATE, f"{secs}", "nan" if noise == "none" else noise],
                    capture_output=True, text=True, check=True).stdout)
                rank = [x for x in r["ranking"] if x[1] > 0]
                hit = bool(rank) and rank[0][0] == want
                ok += hit
                top3 += any(x[0] == want for x in rank[:3])
                if r.get("max_snr_db") is not None:  # null: nothing was found
                    snrs.append(r["max_snr_db"])
                results["files"].append({
                    "set": s, "noise_db": noise, "file": tag, "source": open(f[:-5] + ".src").read().strip(),
                    "seconds": secs, "correct": hit, "strongest_emitter_snr_db": r.get("max_snr_db"),
                    "ranking": [[n, round(v, 3)] for n, v in rank[:3]],
                })
                if not hit:
                    print(f"  miss {s} noise={noise} {tag}: " + ", ".join(f"{n} {v:.2f}" for n, v in rank[:3]))
            row = {"set": s, "noise_db": noise, "files": len(files), "top1": ok, "top3": top3,
                   "top1_pct": round(100 * ok / len(files), 1),
                   "median_strongest_emitter_snr_db": round(statistics.median(snrs), 1) if snrs else None}
            results["summary"].append(row)
            print(row)
    with open(args.out, "w") as f:
        json.dump(results, f, indent=1)
        f.write("\n")


if __name__ == "__main__":
    main()
