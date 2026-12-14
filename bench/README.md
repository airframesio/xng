# Decode-count benchmark fixtures

Regression gate for demodulator sensitivity: `run.sh` decodes the
fixtures and fails if any count drops below its baseline
(`baselines.json`). CI runs it on every PR (`.github/workflows/bench.yml`).

| fixture | what | where |
|---|---|---|
| `data/modes1.cu8` | ADS-B/Mode S: the canonical dump1090 test capture (antirez/dump1090 `testfiles/modes1.bin`, BSD), 2 MS/s UC8, ~0.18 s of dense 1090 MHz traffic | vendored |
| `data/ais_96k.cs16` | AIS: 5 min at 162.000 MHz (Airspy Mini, Sacramento, 2026-06-11), 6 MS/s → 96 kS/s cs16; 87 mostly-weak base-station bursts (AIS-catcher v0.71: 80 default, 87 model 2) | [release asset](https://github.com/airframesio/xng/releases/tag/bench-fixtures-v1) (115 MB) |
| `data/adsb_quiet_24m.cu8` | ADS-B **false-positive ceiling**: 20 s of quiet live 1090 MHz RF (RTL-SDR, Sacramento, 2026-06-12), 2.4 MS/s UC8. Near-floor gates produce ~70 phantom CRC-clean frames/min on noise without the two-sighting ICAO confirmation; the gate fails if the count *exceeds* `adsb_quiet_max` | [release asset](https://github.com/airframesio/xng/releases/tag/bench-fixtures-v1) (96 MB) |
| `data/vdl2_opflasher_105k.cs16` | VDL2 (second RF path): Opflasher off-air capture, 2.5 MS/s downconverted to 105 kS/s cs16 single channel at 136.800 MHz (real Air NZ ZK-NNB ADS-C-over-VDL2); xng 13 vs dumpvdl2 2.6.0 12 on the same fixture | [release asset](https://github.com/airframesio/xng/releases/tag/bench-fixtures-v1) |
| `data/acars_100k.cs16` | ACARS (POA): Opflasher off-air capture, the single active POA channel at 131.500 MHz downconverted 3.0 MS/s → 100 kS/s cs16 (real Korean Air HL8537 traffic). Gated on **CRC-OK** frames only (`count_crc`) | [release asset](https://github.com/airframesio/xng/releases/tag/bench-fixtures-v1) |
| `data/hfdl_6661khz_24k.cs16` | HFDL (second path): 15 min at 6661 kHz contributed by community member **KuupaOrk**, 24 kS/s cs16; weak 300 bps aircraft downlinks at 2-5 dB. xng 19 LPDUs vs dumphfdl 1.7.0 18 (`xng decode` prints 26: logon resume + frequency data count as two) | [release asset](https://github.com/airframesio/xng/releases/tag/bench-fixtures-v1) (86 MB), published with KuupaOrk's OK |
| `data/sonde_96k.cf32` | Radiosonde (RS41): the projecthorus/radiosonde_auto_rx decoder-performance sample (serial N3920808, Adelaide AU, 2019-02-10), 96 kS/s cf32, 120 s. **Oracle-anchored: 119/119 frames vs rs1729/RS `rs41mod`** | [release asset](https://github.com/airframesio/xng/releases/tag/bench-fixtures-v1) (88 MB) |
| `data/navtex_62500.cs16` | NAVTEX (SITOR-B): SDRplay official `navtex.zip` IQ demo (USCG, 2020-09-04), 62.5 kS/s cs16, center 516 kHz / channel 518 kHz. Exercises the narrow-passband DDC; decodes the real USCG message (matches the fldigi/YaND ground truth) | [release asset](https://github.com/airframesio/xng/releases/tag/bench-fixtures-v1) (74 MB) |
| `data/pocsag_{512,1200,2400}_22050.wav` | POCSAG: the three receiver-audio test samples of multimon-ng (`test/samples/POCSAG_sample_-_*_bps.flac`, originally SIGIDWIKI; GPL-2.0 repo), FLAC → 16-bit WAV with `ffmpeg -map_metadata -1 -fflags +bitexact -flags +bitexact`. Read with `-f audio`. One message each, matching multimon-ng's expected output; gate counts exactly 3 | [release asset](https://github.com/airframesio/xng/releases/tag/bench-fixtures-v1) |
| `data/flex_p2000_22050.wav` | FLEX 1600 bps 2-level: multimon-ng's `FLEX_1600_2fsk_P2000_proef_alarm.flac` (Dutch P2000 network), converted the same way. 34 pages: split pages joined, two group calls with their member pagers | [release asset](https://github.com/airframesio/xng/releases/tag/bench-fixtures-v1) |
| `data/eot_pyeot_48000.wav` | EOT: PyEOT's `demo3eot.wav` (GPL-3.0 repo, ereuter/PyEOT), unchanged: 8-bit 48 kHz receiver audio with three end-of-train bursts, all BCH-clean; gate counts exactly 3 | [release asset](https://github.com/airframesio/xng/releases/tag/bench-fixtures-v1) |
| `data/airband_1m_118750.cu8` | Airband voice (AM): SDRangel's public `airband.zip` IQ sample (London, 2021-12-16, 3 MS/s at 119.5 MHz) cut to 1 MS/s cu8 at 118.75 MHz, 45.5 s. Channels 118.500/118.700/118.825/118.955 hold 15 calls by a carrier-level reference; gates `airband_offair` (floor), `airband_offair_max` and `airband_quiet_max` (four empty channels open nothing). Method in `docs/notes/BENCHMARKS.md` | [release asset](https://github.com/airframesio/xng/releases/tag/bench-fixtures-v1) (91 MB) |
| `data/sarsat_37500.cs16` | COSPAS-SARSAT 406 EPIRB: a real off-air first-generation burst (sigidwiki `Epirbsignal.zip`), 37.5 kS/s cs16, ~0.5 s, channel 406.028 MHz at +1.4 kHz. Decodes 1 frame (National Location PLB, one PDF-2 bit corrected); gate `sarsat_epirb` | vendored |
| `data/sgb/sgb_{normal,selftest}_153600.cs8` | COSPAS-SARSAT second-generation (T.018 DSSS) beacons: two real bursts recorded by F4MLV (the dec406 test recordings), cut from 2.4576 MS/s to 153.6 kS/s cs8 around 406.050 MHz. Both decode bit-exact with dec406's published messages; gate `sarsat_sgb` | vendored |
| `data/dsc_vhf_24000.cs8` | VHF DSC channel 70: five real off-air calls (UK south coast, RTL-SDR; FM audio from the MIT `vhf-dsc` samples) FM-modulated onto 24 kS/s cs8 at 156.525 MHz, then 6.5 s of empty channel. All 5 decode with good ECC, the empty channel decodes nothing; gates `dsc_vhf` and the ceiling `dsc_vhf_max` | vendored |

```bash
cargo build --release
bench/fetch-fixtures.sh      # release assets, checked against bench/fixtures.sha256
bench/run.sh
```

### The saved corpus (airframesio/xng-corpus)

Every capture above, plus the vendored `tests/data` fixtures, is kept in
the private Git LFS repo **airframesio/xng-corpus** under `iq/<mode>/`,
each folder with a `manifest.jsonl` (format, rate, center, channels,
checksum, gate) and a `SOURCES.md` (origin, license, attribution). That
repo is the durable copy and the place to add new captures, including
modes that have none yet (UAT, APRS, DSC, POCSAG, FLEX, EOT, ATCS, ADS-L,
VDES, time).

To run the bench from a local clone of it instead of the release assets:

```bash
git clone https://github.com/airframesio/xng-corpus ../xng-corpus   # needs git-lfs and access
XNG_CORPUS=../xng-corpus bench/fetch-fixtures.sh
bench/run.sh
```

CI keeps fetching the public release assets so it spends none of the
corpus repo's LFS bandwidth. When a fixture changes, update the release
asset, the corpus file and its manifest, and `bench/fixtures.sha256`
together.

`sonde-weak.sh` measures RS41 frames decoded vs Eb/N0 on the sonde
fixture with calibrated noise (radiosonde_auto_rx's method), and with
`FSK_DEMOD`/`RS41MOD` pointing at auto_rx's binaries runs auto_rx on the
same noisy files; `run.sh` gates the 7.0 dB point (`sonde_weak_7db`).

The DJI DroneID recordings are kept in the corpus repo under
`iq/dji-droneid/` (not redistributed here). With `XNG_CORPUS` set,
`cargo test -p xng-mode-droneid --test corpus` reads them from there;
without it, `fetch-droneid.sh` fetches the public ones from upstream; see
[docs/notes/DRONEID.md](../docs/notes/DRONEID.md).

`uat-compare.sh` runs xng and dump978-fa (built at a pinned commit) on the
same 978 MHz file and counts correct and false frames over a noise sweep.
No antenna recording of UAT is public, so the file is generated from real
frames by `crates/xng-mode-uat/examples/uat_synth.rs`; `run.sh` gates the
5 dB point (`uat_synth_5db`) and a noise-only ceiling (`uat_noise_max`).
Give the script a `.cu8` path to compare on a recording of your own.

`ft8-compare.sh` and `wspr-compare.sh` run xng beside WSJT-X's `jt9` and
`wsprd` (from the `wsjtx` package; ft8_lib too when `FT8_LIB_DECODE` names
its `decode_ft8`) on folders of one-period WAV recordings, and print
distinct decodes, overlap, CPU seconds and peak memory for each, with the
decoders' memory of earlier periods on and off. With no
arguments they run every set in `$XNG_CORPUS/iq/ft8`, `iq/ft4` and
`iq/wspr`. `run.sh` gates one vendored FT8 recording (`ft8_real_20m`) and,
with the corpus, `ft8_corpus_20m_busy`, `ft4_corpus_40m` and
`wspr_corpus_20m`. See [FT8.md](../docs/notes/FT8.md) and
[WSPR.md](../docs/notes/WSPR.md).

`cpu.sh` measures decode speed (×-realtime) per mode on the same
fixtures. Aero, STD-C, and Iridium are fenced separately: their
vendored `tests/data` fixtures assert exact decode results in
`cargo test` on every CI run.

Oracle calibration (what the strongest open decoders get on the same
fixtures, methodology, and the history of xng's numbers) lives in
[docs/notes/BENCHMARKS.md](../docs/notes/BENCHMARKS.md). Baselines are
floors for *our* counts — raise them when a demod improvement lands.
Keys ending in `_max` are ceilings (false-positive gates) instead.
