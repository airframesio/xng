# Analog video benchmark

```bash
bench/atv/run.sh            # the gate CI runs
bench/atv/run.sh --compare  # also score the reference receiver (needs numpy)
```

**Synthetic sweep.** `atv_sweep` (an example of `xng-mode-atv`) transmits
the test card with the crate's synthetic FM video transmitter at 20 MS/s
and 4 MHz deviation, adds noise for each carrier-to-noise ratio, decodes it
and prints lock state, the system it named and the luma PSNR of the last
picture against the transmitted card. The gate fails when the receiver does
not lock, names the wrong system, loses the lock, or the PSNR falls below
the floors in `run.sh` (PAL and NTSC, no noise / 12 dB / 6 dB).

**Reference.** `reshape_ref.py` is the receiver the public walk-throughs of
analog FPV reception describe (PySDR chapter 25, SigDigger's symbol view):
discriminator, 3 MHz low-pass, cut into lines of a fixed length, stretch
between the darkest and brightest values, gray. Those leave finding the
start of the picture to the user, so the script is given the transmitter's
true timing. It is an independent implementation written for this
benchmark. `--compare` runs it on the very samples xng decoded
(`--write-iq`) and prints both scores. Results are in
[docs/notes/ANALOG_VIDEO.md](../../docs/notes/ANALOG_VIDEO.md).

Other decoders can be scored the same way: decode the saved
`target/atv-bench/<standard>_<cnr>.cf32` (20 MS/s cf32), save the picture
as a PPM of the card's size, and compare with `<standard>_card.ppm`.
Candidates: SDRangel's ATV demodulator, SigDigger's analog TV viewer, uAVD
(Windows). hacktv is the independent transmitter to cross-check the
synthetic one with.

**Off-air.** PySDR's `ntsc_remy_10MHz_5925Hz_500ksamples_cf32.iq` (an NTSC
FPV camera on 5925 MHz, 10 MS/s, 50 ms, sha256 `8c2333ae…2481b581`) is
fetched from the PySDR repository and checked against its checksum. The
receiver must lock as NTSC, interlaced, color, at 15 734.5 ± 1 Hz lines.
The file is not vendored (the PySDR material is CC BY-NC-SA); if it cannot
be fetched the script says the off-air gate was skipped. Its durable home
is `airframesio/xng-corpus` under `iq/analog-video/` (with `manifest.jsonl`
and `SOURCES.md`): with `XNG_CORPUS=/path/to/xng-corpus` set the script
reads it from there and fetches nothing. `ATV_OFFAIR=/path/to/file`
overrides both. The crate's own tests use synthetic signals only, so CI
checks the receiver without any capture.
