# Provenance: xng-mode-fpv

Clean-room analog FPV video transmitter detector. No code from any other
detector, receiver or firmware was copied or ported. The design (regions in
an averaged spectrum, a line-rate correlation on the discriminator output
and on the envelope, PAL/NTSC from long lags, tracking across hops) is
xng's own.

## Facts used

- **Composite video timing**: ITU-R BT.470 / BT.1700. 625-line systems:
  64 µs line (15 625 Hz), 4.7 µs line sync, 2.5-line field sync with
  equalizing pulses, 4.43361875 MHz colour subcarrier. 525-line systems:
  63.556 µs line (4.5 MHz / 286 = 15 734.27 Hz), 3-line field sync,
  3.579545 MHz subcarrier. Used by the detector (the two line periods) and
  by the synthetic generator in `modulate.rs`.
- **Channel plans**: the published 5.8 GHz tables (bands A, B, E, F, R and
  the low and extended bands) as charted by Oscar Liang
  (https://oscarliang.com/fpv-channels/) and listed in the PortaPack
  Mayhem FPV Detect wiki and OnAir's `docs/fpv.md`; the 1.2/1.3 GHz plan
  as listed in OnAir's `docs/fpv.md`. Frequencies are facts; `channels.rs`
  tests the well-known entries.
- **That analog FPV is FM PAL/NTSC with an optional 6.0/6.5 MHz sound
  subcarrier, and that its line rate shows in the demodulated signal**:
  PySDR, "Analog FPV Video Signals" (Marc Lichtman,
  https://pysdr.org/content/fpv_video.html). No code from the chapter is
  used.

## Other detectors (read as documentation only)

- PortaPack Mayhem "FPV Detect" (GPL-3.0): its wiki page was read to learn
  what it does (750 kHz channel power, a five-look verification, neighbour
  comparison, hold counter, and its stated false positives). Its source was
  not read.
- OnAir (GPL-3.0): `docs/fpv.md` and `MODES.md` were read (channel level
  within ±5 MHz, 8 dB over a learned floor, scan to the strongest). The
  repository was searched only to find out whether its command line
  receiver has an FPV mode (it does not); no FPV source was read.
- rx5808-pro-diversity (MIT), SkySweep32 (GPL-3.0), C5VRX (GPL-3.0),
  drone-locator: READMEs, project pages and the thesis only.

`bench/fpv/run.py` contains two reference models, `channel-power` and
`band-level`. They are written here from the decision rules those projects
document, to have power-only detectors to compare with on identical IQ.
They are not those projects' code and make no claim to match their
behaviour on real hardware.

## Verification posture

- Synthetic: `modulate.rs` renders PAL/NTSC FM video transmitters and the
  signals a detector must not mistake for them (bursty and continuous
  OFDM-like carriers, bare carriers, hoppers). `tests/loopback.rs` runs
  them through the real detector, including a simulated radio that is
  retuned across the band.
- Off-air: one public recording, the 50 ms NTSC clip at 5925 MHz from the
  PySDR chapter (CC BY-NC-SA 4.0). It is not stored in this repository;
  `bench/fpv/fetch-offair.sh` fetches it and `tests/offair.rs` uses it
  when present (detected as E7, NTSC).
- Not verified: live band scanning on hardware, and any transmitter other
  than the one in that recording.
