# FPV detection benchmark

`run.py` generates synthetic 20 MS/s scenes with xng's own generator
(`fpv_bench sim`), runs xng's detector (`fpv_bench run`) and two power-only
reference models on the same IQ, and writes `results.json`. Method, tables
and caveats are in [docs/notes/FPV.md](../../docs/notes/FPV.md).

No third-party analog FPV detector can be run on an IQ file: PortaPack
Mayhem's FPV Detect is HackRF firmware, OnAir's FPV mode exists only in its
desktop application, and RX5808 scanners read a hardware RSSI pin. So the
reference models in `run.py` are our implementation of the decision rules
those projects document (750 kHz channel power with a five-look
verification; channel level within ±5 MHz, 8 dB over the floor). They are
not those projects' code.

```bash
cargo build --release -p xng-mode-fpv --example fpv_bench
bench/fpv/fetch-offair.sh                      # the public NTSC clip (optional)
python3 bench/fpv/run.py /tmp/fpv-bench \
    --offair bench/data/fpv_ntsc_e7_5925MHz_10Msps.cf32   # about 6 minutes; --quick for 1
```

Needs `numpy`. Scenes are 0.5 s (80 MB each), written and deleted one at a
time.

## Recordings

Real captures are what this mode still lacks. A recording for the corpus
is cf32 or cs16 at 8 MS/s or more (20 MS/s preferred), at least 0.2 s, with
the tuned centre, the transmitter's channel and PAL or NTSC as ground
truth; it goes to `xng-corpus` under `iq/fpv/`. To run one:

```bash
target/release/examples/fpv_bench run capture.cf32 20000000 5800000000
xng decode -m fpv -r 20000000 -c 5800M capture.cf32
```

## Files

- `run.py`: scenes, the three detectors, scoring, `results.json`.
- `fetch-offair.sh`: the PySDR NTSC clip (CC BY-NC-SA, fetched, not stored
  here), with its checksum.
- `results.json`: the run quoted in the notes.
