# Inmarsat Aero: xng vs JAERO

Head-to-head on JAERO's own off-air samples (`samples/` in
github.com/jontio/JAERO, MIT), with JAERO's own demodulators and `AeroL`
built headless (`build-jaero.sh`) and xng's `xng-mode-aero` `bench` example.

```bash
WORK=/tmp/aero-bench bench/aero-jaero/build-jaero.sh
cargo build --release -p xng-mode-aero --example bench
ffmpeg -i /tmp/aero-bench/JAERO/samples/600bps_sample.ogg -f s16le -ac 1 -ar 48000 600.s16
ffmpeg -i /tmp/aero-bench/JAERO/samples/10.5k_sample.ogg -f s16le -ac 1 -ar 48000 10k.s16
bench/aero-jaero/compare.sh 600.s16 600 1066 4000 3 jaero target/release/examples/bench
bench/aero-jaero/compare.sh 10k.s16 10500 5761 2000 2 jaero target/release/examples/bench
```

**Metric**: unique reassembled ISU user-data units (ACARS blocks and
non-ACARS user data). JAERO merges multi-block ACARS into one message and
xng emits each block, so counting ACARS messages would compare different
things. Noise: the recording scaled by 0.25 plus white noise of the given
σ (s16 units, fixed seeds), summed over the seeds; σ = 0 is the clean
recording, counted once per seed.

## Results (2026-12-08, 4 vCPU x86)

600 bps (`600bps_sample.ogg`, 78 s; 3 seeds, max 36):

| σ | xng before | xng after | JAERO |
|---|---|---|---|
| 0 | 36 | 36 | 30 |
| 3000 | 24 | 32 | 28 |
| 3500 | 5 | 32 | 26 |
| 4000 | 0 | 33 | 22 |
| 4500 | 0 | 25 | 8 |
| 5000 | 0 | 11 | 0 |
| 5500 | 0 | 1 | 0 |

10.5 kbps (`10.5k_sample.ogg`, 240 s; 2 seeds, max 372):

| σ | xng before | xng after | JAERO |
|---|---|---|---|
| 0 | 372 | 372 | 366 |
| 1500 | 356 | 370 | 364 |
| 2000 | 165 | 368 | 328 |
| 2500 | 35 | 220 | 0 |
| 3000 | 0 | 12 | 0 |

Roughly, the point where half the traffic is lost moved from σ ≈ 3200 to
≈ 4800 at 600 bps (about 3.5 dB; JAERO ≈ 4300) and from ≈ 1950 to ≈ 2550
at 10.5 kbps (about 2.3 dB; JAERO between 2000 and 2500, where it drops
out entirely).

Decode CPU (user seconds from `time`, clean files, one run; compare.sh's
`elapsed_ms` is wall time): 600 bps file xng 1.46 s
(before 1.16 s), JAERO 3.87 s; 10.5k file xng 5.45 s (before 3.77 s),
JAERO 10.68 s. xng runs the 600, 1200 and 10 500 bps chains on every
channel at once; JAERO runs the one rate it was set to.

Not measured: 1200 bps continuous P channel (no off-air recording;
covered by the same demodulator and loopback tests).

C-band bursts: `jaero-harness file.s16 1200 <center> burst` runs JAERO's
`BurstMskDemodulator` (or `BurstOqpskDemodulator` at 10500) with AeroL in
burst mode and prints `RPKT`/`TPKT` lines per CRC-good packet besides the
`ISU` lines. xng's side is the `burst_bench` example
(`burst_bench file.s16 48000 <center>`). On JAERO's
`1200bps_burst_sample1.wav` (carrier ~1850 Hz) and `..._sample2.wav`
(~2086 Hz) xng decodes the one 20-SU ISU of each (two bursts each); the
JAERO side was not run (the cloud sandbox refuses to run JAERO; run it
on a desktop).
