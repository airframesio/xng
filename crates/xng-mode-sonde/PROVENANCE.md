# Provenance — xng-mode-sonde (Vaisala RS41 radiosonde)

This crate decodes the Vaisala RS41 (RS41-SG / RS41-SGP) radiosonde frame —
the most widely flown operational radiosonde worldwide. Every protocol fact
is externally sourced and every assertion in the tests is anchored to a
public reference, never to an encode→decode loopback.

## Reference / oracle

- **rs1729/RS** (the de-facto open RS41 reference), files fetched via
  `gh api repos/rs1729/RS/contents/<path>`:
  - `rs41/rs41.txt` — the protocol notes and, crucially, a complete
    *worked example*: two real sample frames (a 320-byte standard frame for
    sonde `K1930293` and a 518-byte extended frame for sonde `K4020244`),
    the per-sub-block CRC breakdown, and the Reed-Solomon decoder
    input/output for a frame with two correctable byte errors.
  - `demod/mod/rs41mod.c` and `rs41/rs41.c` — the exact `pos_*` sub-block
    offsets, `pck_*` packet IDs, the 64-byte whitening `mask[]`, the
    `crc16()` routine, and the `ecef2elli()` ECEF→geodetic formula.
  - `demod/mod/bch_ecc_mod.c` — the GF(2^8) field used by the RS code
    (`GF256RS = { f: 0x11D, alpha: 0x02 }`).

These are protocol facts and published vectors. No code was copied; the
algorithms were re-implemented and checked against the reference's
*outputs*.

## What is verified, and how

### Data whitening (`whitening.rs`)
The 64-byte XOR mask is the published `mask[]` from `rs41mod.c`. The test
`dewhiten_published_header` de-whitens the published on-air header
`10 B6 CA 11 22 96 12 F8` (rs41.txt) and asserts it equals the RS41 sync
constant `86 35 F4 40 93 DF 1A 60` — anchoring the mask to real on-air
bytes, not self-consistency.

### CRC-16 (`crc.rs`)
CRC-16/CCITT-FALSE (poly 0x1021, init 0xFFFF, no reflect, no xorout), as in
`rs41mod.c::crc16()`. Checked against the standard published check value
`crc16("123456789") == 0x29B1`, and re-validated on every sub-block of the
oracle frame (`subblock_crcs_pass_on_oracle_frame`).

### Reed-Solomon RS(255,231) (`gf256.rs`, `rs.rs`)
Interleaved RS(255,231) over GF(2^8) with reducing polynomial 0x11D and
generator alpha = 0x02; two codewords, 24 parity bytes each, parity-first
systematic layout with roots alpha^0..alpha^23. Decoder is
syndromes → Berlekamp-Massey → Chien → Forney.
- `generator_poly_matches_oracle` rebuilds the degree-24 generator from the
  field and asserts it equals the polynomial printed in rs41.txt
  (`1 7a 76 a9 ... 90 75`).
- `clean_frame_decodes_with_zero_errors` decodes the clean 320-byte oracle
  frame and asserts both codewords report 0 errors (matching rs1729).
- `corrects_two_errors_to_oracle_frame` decodes the 518-byte oracle frame
  that has two byte errors; it asserts exactly 2 errors are corrected in
  codeword 2 (rs1729 reports `errors: 2, pos: 234 252`) and that the
  corrected frame equals rs1729's RS-decoder output **byte for byte**.

### Frame / sub-block decode (`frame.rs`)
Sub-block offsets and packet IDs are the `pos_*` / `pck_*` defines from
`rs41mod.c`. The ECEF→geodetic conversion reproduces `ecef2elli()`. The
test `decodes_oracle_frames` decodes both oracle sample frames and asserts:
- serial (`K1930293`, `K4020244`), frame number, battery voltage;
- GPS week / time-of-week;
- ECEF→lat/lon/alt and the derived ground speed / course / climb;
- the 12 raw PTU channels and this frame's calibration sub-frame index.
The asserted scalar values are computed directly from the published oracle
frame bytes via the documented offsets and formulas (independently
reproduced), so the test pins the decode of a real frame.

## Calibrated PTU and the other RS41 blocks (`calib.rs`, `ptu.rs`, `session.rs`, `track.rs`, `xdata.rs`)

The RS41 sends its 816-byte calibration and configuration table one 16-byte
fragment per frame (index 0x00..0x32). `calib::CalibrationTable` collects the
fragments per serial (inside `session::Rs41Session`, one per channel
decoder), checks the table CRC once fragments 0..49 are in (bytes 0..2 hold
CRC-16/CCITT-FALSE over 0x002..0x31F; a mismatch drops the table and
collection starts again) and reads coefficients only from fragments that are
present, so temperature appears as soon as fragments 3..7 are in.

Sources for the table layout and the conversion, all permissively licensed:

- **ra-firmware** (einergehtnochrein, BSD-3-Clause):
  `src/rs41/rs41private.h` (calibration table field offsets, STATUS flags,
  GPS raw block, SGM crypto modes, subframe types) and
  `src/rs41/rs41metrology.c` (temperature, humidity with its pressure
  correction, pressure polynomial, saturation vapor pressure). The formulas
  were re-written in Rust in `ptu.rs`. BSD-3-Clause notice:
  "Copyright (c) 2017, einergehtnochrein. All rights reserved.
  Redistribution and use in source and binary forms, with or without
  modification, are permitted provided that the conditions of the
  BSD-3-Clause license are met." (full text:
  https://github.com/einergehtnochrein/ra-firmware/blob/master/LICENSE)
- **sondedump** (dbdexter-dev, MIT): `sonde/rs41/protocol.h` (the same table
  offsets, independently found, and the frame type flag), `sonde/rs41/parser.c`
  and `xdata/xdata.c` (OIF411 ozone field layout).
- Published standards: the ICAO standard atmosphere (pressure from altitude),
  the Magnus formula with Alduchov and Eskridge coefficients (dew and frost
  point), the ozone sonde partial pressure equation.

radiosonde_auto_rx and rs1729/RS are GPL: no code from either was used for
this part (rs1729/RS stays the oracle for the frame layer above, as before).

### Validation

- **Real capture**: the bench capture `sonde_96k.cf32` (RS41-SG N3920808 on the
  ground near Adelaide, 2019-02-10 05:17 UTC) decodes 119 frames; the table
  CRC passes after 51 of them and every later frame reports 26.0-26.5 C and
  38-39 % humidity (dew point 11.0 C), firmware 2.02.13, mainboard RSM412,
  402.50 MHz. `tests/calibration.rs` pins the collected table and three
  frames.
- **Independent implementation**: a separate script written from sondedump's
  formulas computes the same frames' temperature within 0.005 C and humidity
  within 0.07 % (sondedump has no pressure correction, which is that
  difference at 1004 hPa).
- Unit tests anchor the standard atmosphere, saturation vapor pressure, dew
  and frost point to published table values.

### What a frame carries now

Calibrated `temp_c`, `humidity_pct`, `pressure_hpa` (`pressure_source`
"sensor" on RS41-SGP, else "computed" from GPS altitude), `dewpoint_c`,
`frostpoint_c`, `humidity_sensor_temp_c`, `pressure_sensor_temp_c`,
`pressure_altitude_m`; identity (`subtype`, `mainboard`, `firmware`,
`tx_frequency_mhz`), `burst_timer_s` (kill countdown, 0x320), `cal_progress`
/ `cal_complete`; STATUS flags, board temperature, heater PWM, TX power;
GPS PDOP, satellites with PRN and, from the GPS raw block (0x7D),
pseudorange and Doppler plus jamming / AGC indicators; XDATA packets
(OIF411 ozone decoded with partial pressure and mixing ratio estimates;
other instruments by name and raw text); `ascent_rate_ms` (10 s
least-squares), `flight_phase`, `burst`, `max_alt_m`; `encrypted` for
RS41-SGM crypto blocks (0x78, 0x80, crypto mode 3..4), which are reported
once a minute instead of every second.

## GFSK demodulator front-end (`demod.rs`, `framer.rs`, `lib.rs`)

The RS41 air interface is GFSK at 4800 baud (modulation index ≈ 1,
Gaussian-shaped, BT ≈ 0.5), NRZ data (the bit value maps straight to the FSK
tone — no NRZI / Manchester layer), one frame per second. The channelized
front-end is wired through `SondeChannelDecoder`:

- `xng_dsp::Ddc` mixes the channel to baseband and decimates the capture-rate
  IQ to `CHANNEL_RATE` (48 kHz, 10 samples/symbol).
- `demod::GfskDemod` is a per-sample frequency discriminator + slow DC tracker
  (residual carrier offset) + per-symbol integrate-and-dump with zero-crossing
  timing recovery, hard-slicing to NRZ bits. This reuses the structure of the
  sibling `xng-mode-ais` `GmskDemod` (GMSK and GFSK share the discriminator +
  integrate-and-dump path), per the workspace channelized-decoder contract.
- `framer::Framer` slides a 64-bit correlator over the bit stream for the
  on-air whitened sync header `10 B6 CA 11 22 96 12 F8` (polarity-agnostic:
  matches the pattern and its inverse), then packs the following bytes
  LSB-first into the on-air whitened frame.
- The recovered on-air frame's 8-byte header is de-whitened in place, then
  handed to the existing `decode_on_air` (de-whiten body + interleaved
  RS(255,231) + sub-block parse) — the decode core is **not** rewritten.

### Validation — SYNTHETIC IQ (self-generated modulate→demod)

There is no captured RS41 IQ vector vendored here, so the demod is validated
end to end on **self-generated** IQ (user-approved where no oracle IQ exists).
`modulate.rs` GFSK-modulates a *known oracle frame* (the published K1930293
standard frame, the same vector `frame_decode.rs` decodes at the byte level)
into IQ; `tests/demod_synth.rs` (`*_synth_iq`) runs that IQ through
`SondeChannelDecoder::process` and asserts the recovered frame's decoded
fields equal the published oracle values (serial, frame#, battery, GPS
week/TOW, ECEF→lat/lon/alt, satellite count) and that the recovered
de-whitened wire bytes equal the oracle frame. Coverage includes the
direct-channel-rate path, the DDC mix+decimate path (offset carrier, 240 kS/s
capture), and the `to_message` → `MessageBody::Sonde` emission.

This modulate→demod path is self-consistent **by construction**; the DECODE
core (whitening / RS / sub-block parse) stays oracle-anchored by its existing
byte-level tests against the rs1729/RS published frames.

## Soft-decision live path (`soft.rs`, `softdec.rs`, `rs.rs` errata)

Designed here, no reference code. The demodulator (carrier estimate from
the averaged spectrum, soft sync correlation, three-symbol pattern detection
against waveforms from this crate's own `modulate.rs`, early-late timing
loop) and the decoder (erasure retries through xng-dsp's errors-and-erasures
Reed-Solomon decoder, hints from earlier frames) follow textbook methods.
`rs::decode_errata` maps the RS41 codeword onto `xng_dsp::rs::ReedSolomon`
(same field, 24 roots from alpha^0); it is tested to the `2v + e <= 24`
bound on random codewords and agrees with the oracle-anchored hard decoder
(`rs::errata_tests`).

### Weak-signal benchmark

`examples/ebno_sweep.rs` adds noise to the real auto_rx RS41 capture the way
radiosonde_auto_rx's test scripts describe (a formula from their notes,
re-implemented). radiosonde_auto_rx's own decoders (GPL) were only built
outside this repository and run as external programs on the same noisy
files (`bench/sonde-weak.sh`, which needs their paths); nothing of theirs is
vendored or copied.
