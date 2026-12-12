# Drone link benchmark

Scores `xng-mode-dronelink` on labelled captures: was a drone link reported,
was the right family named, how soon, and what was reported on captures that
hold no drone link (Wi-Fi, Bluetooth, LTE, noise).

```bash
python3 bench/dronelink/run.py /tmp/dronelink-bench          # about 15 minutes; --quick for 5
python3 bench/dronelink/run.py /tmp/dronelink-bench --corpus my-captures.csv
```

Needs Python 3 with numpy (for the baseline only). Results and method are in
[docs/notes/DRONELINK.md](../../docs/notes/DRONELINK.md); the last run is in
`results.json`.

## Synthetic corpus

`dronelink_bench sim` (an example of the crate) writes each scenario of
`dronelink_bench list` as a cf32 capture: hopping control links at 10 MS/s
and wideband links at 20 MS/s, 4 s each, at five signal levels (dB over the
noise in the signal's own bandwidth). Hoppers use as many 1 MHz channels as
fit the capture and leave every eighth slot empty (the telemetry slot). Each
capture is scored on the families reported by the end of it.

## Recorded corpus

Recordings belong in the private corpus repository, **airframesio/xng-corpus**,
under `iq/drone-link/` (see [bench/README.md](../README.md)), not in this
repository. With `XNG_CORPUS` pointing at a clone, `run.py` reads
`$XNG_CORPUS/iq/drone-link/manifest.jsonl` on its own and skips the recorded
part when it is absent. One capture per line; `expect` is the family slug, or
`null` for a capture with no drone link:

```json
{"file": "mini3_2437.cs16", "format": "cs16", "rate": 20000000, "center": 2437000000, "expect": "dji-ocusync"}
```

`format` (`cf32`, `cs16`, `cs8`, `cu8`) overrides the file extension, and a
row whose file is not on disk is skipped.

A row may also carry `sightings`, a list of `protocol:manufacturer:model`
strings the Wi-Fi and Bluetooth hand-off must report for that file (an empty
list means none); the test in `src/drone_handoff.rs` checks them, for
cs16 recordings that are on disk.

The manifest lists the Tampere University recordings (19 files, 8.6 GB,
CC BY 4.0, doi:10.5281/zenodo.4264467). They are not stored in the corpus
repository; fetch them with

```bash
XNG_CORPUS=../xng-corpus python3 bench/dronelink/fetch_tampere.py
```

`--corpus` takes a manifest anywhere else, either that JSON lines form or a
CSV, one capture per line:

```csv
# path, sample rate, centre frequency (Hz), family expected (or none)
mini3_2437.cs16, 20000000, 2437000000, dji-ocusync
elrs_250hz.cf32, 10000000, 2440000000, elrs
office_wifi.cu8, 2400000,  2437000000, none
```

Formats by extension: `cf32`, `cs16`, `cs8` (HackRF), `cu8` (RTL-SDR).
Families are the slugs of `xng_mode_dronelink::classify::family`.

Other public sets worth converting to raw IQ for this (large, under their
own licences, not fetched yet): DroneDetect V2 (BladeRF,
60 MS/s, 2.4375 GHz), RFUAV (USRP, 100 MS/s), DRFF-R2 (USRP, 100 MS/s, DJI
OcuSync 2/3/4 at 5.745 GHz, CC BY 4.0), the "noisy drone RF" set of
arXiv:2406.18624 (14 MS/s). DroneRF and CardRF are not complex IQ at RF and
do not fit this detector as they are.

## The baseline

`baseline.py` is a yardstick, not a reference tool. The open drone-band
monitors (sdr-scanner, AerixRF, WarDragon's DragonSig) are interactive or
closed and take a radio, not a file, so they cannot be scripted here. Their
documentation describes one method: classify 40 ms blocks by noise floor,
occupied bandwidth, duty cycle, burst count and flatness over an 8 dB
threshold, and alarm after three blocks. `baseline.py` implements that
description (it follows sdr-scanner's class table) and nothing else. It says
"something drone-like is here"; it does not name a family, and where its
classes are ambiguous the choice is ours. Treat its column as what
block-level energy features give, not as a score of those tools.

To compare against a real tool, record the same scene with both, or replay
a capture into the tool where it supports files (sdr-scanner imports cf32,
AerixRF replays cs8/cs16 sessions) and put what it reported next to the
`results.json` row for that capture.

## Files

- `run.py`: builds the helper, generates the corpus, runs xng and the
  baseline, scores, writes `results.json`.
- `baseline.py`: the energy-and-shape baseline.
- `../../crates/xng-mode-dronelink/examples/dronelink_bench.rs`: `list`,
  `sim`, `run`.
