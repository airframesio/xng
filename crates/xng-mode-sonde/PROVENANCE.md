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

## Calibrated PTU — still a documented scope boundary

The raw-PTU vs calibrated-value boundary above is unchanged: a single-frame
decoder emits the raw 24-bit channels + that frame's calibration sub-frame.

# Other sonde types (shared FSK front end)

M10/M20 use one front end (`fsk.rs`): an FM discriminator with slow DC
removal and, per symbol rate, an integrate-and-dump slicer with
zero-crossing timing. The other non-RS41 types use `narrow.rs`: a carrier
tracker (midway between the two strongest tone peaks of an averaged
spectrum), per-type low-pass filters as narrow as each signal, and a
non-coherent tone detector per type (one-symbol correlation with each tone,
magnitude difference) ahead of the same slicers; iMet-4 keeps a
discriminator behind its narrow filter. These are textbook FSK receiver
methods; the tone deviations and filter widths were measured on the sample
recordings. Each type then finds its header in the soft symbols (either
tone polarity) and applies its own line coding and FEC. `SondeChannelDecoder::process_frames` runs every type
on the channel at once and returns `SondeFrame::Rs41` or
`SondeFrame::Report` (the shared shape in `report.rs`).

All non-RS41 decoders are clean-room: formats come from published notes and
are checked against real recordings. rs1729/RS and radiosonde_auto_rx are
GPL; they were read for protocol facts only and no code was copied.

Recordings: the radiosonde_auto_rx demodulator test samples
(`sonde_samples.tar.gz`, 96 kS/s float IQ, signal near DC; kept in the
private airframesio/xng-corpus release `sonde-samples-v1`, with the bench
copies as xng release assets).

## Graw DFM-06 / DFM-09 / DFM-17 (`dfm/`)

Facts, from rs1729/RS `dfm/dfm06.txt` (format notes): 2500 symbols/s
Manchester (1250 bit/s); 280-bit frame with header `0x45CF`; blocks CFG
(7 codewords), DAT1 and DAT2 (13 each), interleaved column-wise (L x 8);
systematic extended Hamming [8,4] with data in the first 4 bits, big-endian;
DAT packet id in the last nibble; packet 0 counter, 1 PRN bitmap and UTC
milliseconds, 2 latitude (1e-7 deg) and ground speed (cm/s), 3 longitude and
course (0.01 deg), 4 altitude (cm) and climb (cm/s, signed), 8 date and
time; CFG serial in two 16-bit halves (`AC00070` + `ACDB131` ->
0x0007DB13 = 514835, the worked example used in `dfm::tests`), DFM-06 BCD
serial; float24 sensor values; the EPCOS B57540G0502 thermistor (R25 =
5 kOhm). The parity-check matrix is the standard extended Hamming [8,4]
matrix printed in those notes.

Verified:
- `dfm::frame::tests`: every single-bit error in every codeword is
  corrected and two-bit errors are detected.
- `tests/dfm_frames.rs`: 150 real frames (the first 34 s of the auto_rx
  `dfm09_96k_float.bin` sample, dumped by `examples/dfm_frames.rs`): every
  frame passes all 33 codewords; 25 reports, all at the Adelaide launch
  site on 2019-02-10, serial **637797** (the serial the sample is published
  with) and subtype DFM09 once both serial halves have been seen twice.
- Full sample through `xng decode`: **94 reports** (one per second with a
  full packet set; the sample is published as "96 packets"). The two
  missing seconds are the first cycle (recording starts mid-cycle) and the
  first full set, held back until the frame counter / GPS second offset is
  confirmed, as auto_rx does. No other sample (RS41, M10, M20, iMet-4,
  iMet-54, LMS6, MRZ, MTS01) produces a DFM report, and RS41 still decodes
  119/119.

Temperature: computed when the sonde sends the three thermistor channels
(this DFM-09 sends only channels 0-2 and 5-A, so none is reported here).

## Meteomodem M10 / M20 (`m10/`)

Facts, from the public M10/M20 format notes in rs1729/RS (`m10/` and the
frame layout comments of its M10/M20 decoder) and Trimble's Copernicus II
manual (packet 0x8F-20): Manchester symbols at about 9615/s (M10) and
9600/s (M20, 2025+ M10), differentially coded (a bit is 1 when two
successive Manchester bits are equal); frame byte 0 = length (0x64 M10,
0x45 M20), byte 1 = type (0x9F Trimble M10, 0xAF GTop M10+, 0x20 M20, 0x49
satellite levels); a 16-bit linear checksum over the frame before its last
two bytes (state update: rotate the byte right by one, xor with itself
shifted right by two, xor with the low state byte with parity bits in
positions 6 and 7 and with the state shifted right by 7 and xored with itself
shifted by 2; the old low byte becomes the high byte); M10 Trimble fields
(velocities in 0.005 m/s, TOW ms, lat/lon in 2^32/360 units, altitude in mm
above the ellipsoid, fix flags, satellites, GPS-UTC offset, week; serial
bytes 0x5D-0x61, counter 0x62); M10+ GTop fields (1e-6 deg, cm, hhmmss,
ddmmyy); M20 fields (altitude 24-bit cm, velocities cm/s, TOW s, week,
lat/lon 1e-6 deg, 24-bit little-endian serial at 0x12, counter 0x15).

Verified:
- `m10::tests`: the checksum is linear (g(a^b) = g(a)^g(b)).
- `tests/m10_frames.rs`: the first 40 frames of each auto_rx sample pass the
  checksum byte for byte (a strong check of the checksum algorithm: a wrong
  one passes no real frame), a flipped bit fails it; the M10 serial is
  stable on every frame and its no-fix frames report no position; the M20
  reports the Adelaide launch site on 2022-07-23 (the sample's date), with
  frame counter and GPS seconds stepping together.
- Full samples through the channel decoder: **M10 120/120** frames (the
  sample is published as 120 packets), **M20 120/120** (120 s at one frame a
  second). No other sample yields an M10/M20 frame; RS41 119/119 and DFM 94
  unchanged.

Weather (`m10/ptu.rs`): main temperature from the Shibaura PB5-41E bead
thermistor's published R/T table (Steinhart-Hart fitted here, within
0.006 C from -50 to 40 C) and the three divider ranges (series 12.1k,
36.5k, 475k; parallel none, 330k, 2M; frame layout as noted in rs1729/RS
and ra-firmware). M10 humidity from the U.P.S.I. sensor's published
transfer function (C/C55 = 0.8955 + 0.002 RH) and the 555 counts at
0x32/0x35, moved from the sensor's NTC temperature (R25 2.2k, B 3650) to
the air temperature by the saturation vapor pressure ratio (Magnus). M20
humidity, humidity sensor temperature and pressure: formulas from DF9DQ's
ra-firmware `src/modem/m20payload.c` and `m20private.h` (BSD-3-Clause,
notice above), rewritten in Rust. Checked on the auto_rx samples
(`tests/m10_frames.rs`): M10 23.6 C / 48 % on the ground, M20 19.8 C /
63 % / 1010.5 hPa at Adelaide.

## InterMet iMet-1-RS / iMet-4 (`imet/`)

Facts: InterMet's "Appendix A - Binary Radiosonde Packet Definition"
(published with rs1729/RS as `imet/imet1rs-binary.pdf`: packet ids
0x01-0x05, offsets, scales, little-endian fields, IEEE floats, altitude
offset 5000 m); Bell 202 tones (1200 Hz mark, 2200 Hz space) at 1200 baud
with 8N1 bytes, and the CRC (CCITT polynomial 0x1021, initial 0x1D0F, sent
big-endian), from the iMet-1-RS notes in rs1729/RS.

Verified:
- `imet::tests`: the CRC gives the standard CRC-16/AUG-CCITT check value
  (`"123456789"` -> 0xE5CC); a synthetic Bell 202 PTU packet goes through
  the tone detector, UART and packetizer byte for byte and its fields
  decode to the values encoded.
- `tests/imet_packets.rs`: the last 60 packets of the auto_rx
  `imet4_96k_float.bin` sample all pass the CRC; 30 GPS reports one second
  apart, the 9 with a fix at the Adelaide launch site; PTU values checked by
  hand from the packet bytes.
- Full sample: **119 GPS + 119 PTU packets** (published as 119 packets),
  119 reports. No other sample yields an iMet report; the other types'
  counts are unchanged.

## InterMet iMet-54 / iMet-50 (`imet54/`)

Facts, from rs1729/RS (`imet/imet54.txt`, `demod/mod/imet54mod.c`, used as a
reference only): 4800 bd GFSK carrying UART 8N1 characters; the `00 AA`
preamble (`00 55` as UART characters, LSB first) and `24 24 24 24 42` sync; the 8x8 bit interleaver over the
character data bits; the extended Hamming [8,4] parity-check matrix and
which codeword bits carry the nibble; field offsets, big-endian integers and
floats, `ddmm.mmmm` x 10^4 coordinates, decimeter altitude above mean sea
level, the `0x4E6E6B28` "no sensor" float, the Hyland and Wexler humidity
correction; the continuous-frame CRC-32 (polynomial 0x04C11DB7, final XOR
0x63D60875, word-swapped bytes); the iMet-50 test.

The standard-frame check was worked out here: rs1729/RS checks it with a
bitwise linear walk over the frame. Comparing frame pairs by linearity
(CRC of the XOR of two frames against the XOR of their check bytes) showed
it is a plain CRC-32 over the word-swapped frame with the check bytes
zeroed, read 48 bits back (divided by x^48 modulo the polynomial), whose
top 20 bits XOR the check bytes (106, 107, 100, 101) are the constant
0x1DAD5. All 242 sample frames satisfy it; the low 12 bits vary and are not
checked (as in rs1729/RS).

Verified:
- `imet54::tests`: the Hamming decoder corrects every single-bit error and
  rejects every double error for all 16 codewords; a real frame encoded back
  to UART bits (sync tail, interleaver, codewords) decodes byte for byte, and
  with one flipped bit in each of 27 codewords decodes with 27 corrections;
  coordinate conversion and saturation vapor pressure (about 2339 Pa at
  20 °C).
- `tests/imet54_frames.rs`: the first 60 frames of the auto_rx
  `imet54_96k_float.bin` sample pass the frame check, and single-bit flips
  across the covered bytes fail it; reports give serial 55064062 at
  -25.9031, 28.3349, 1517.8 m (the Irene, Pretoria launch site, about
  1520 m), one a second, temperatures 16-17.5 °C.
- Full sample: **242 frames in 240 s, all passing the check**. No other
  sample yields an iMet-54 report; RS41 119, DFM 94, M10 120, M20 120 and
  iMet-4 119 unchanged.

## Lockheed Martin LMS6-403 (`lms6/`)

Facts, from rs1729/RS (`lms6/lms6.txt`, `demod/mod/lms6Xmod.c`, used as a
reference only): 4800 bd FSK; rate 1/2, K = 7 convolutional code with
generators x^6+x^3+x^2+x+1 and x^6+x^5+x^3+x^2+1 and the second output
inverted (these are the CCSDS generators 0o171 / 0o133 written oldest bit
first, so xng-dsp's `Viterbi::k7()` decodes them); decoded bytes LSB first;
260-byte blocks of sync `00 58 F3 3F B8` plus an RS(255,223) codeword
(field 0x187, roots (α^11)^112.., first byte highest degree); 223-byte data
frames `24 54 00 00` / `24 54 00 05` carried across the blocks' message
bytes; CRC-16 0x1021 (initial 0) over 221 bytes; field offsets, the 2^31 =
180° coordinate scale, millimeter altitude and 24-bit mm/s velocities.

Shared code: `xng_dsp::rs::ReedSolomon::with_generator` (new) builds the
field tables on β = α^11 so the existing Berlekamp-Massey/Forney decoder
handles codes whose roots are powers of β.

Verified:
- `lms6::tests`: the coded block sync computed with `Viterbi::k7()` equals
  the on-air header; CRC-16 check value; time-of-week placement around week
  boundaries; a synthetic two-block stream (frame across the block boundary,
  symbol errors, both polarities) decodes through Viterbi, RS and the frame
  search. `xng_dsp::rs` test: RS(255,223) with β roots corrects 16 errors.
- `tests/lms6_frames.rs`: the first 40 frames of the auto_rx
  `lms6-400_96k_float.bin` sample pass the CRC; serial 8097164, counters
  404.. one second apart, on the ground at 37.778, -77.609.
- Full sample: **120 frames in 120 s, counters 404 to 523 with none
  missing**. No other sample yields an LMS6 report; the other types' counts
  are unchanged.

## Meteo-Radiy MRZ-H1 / MP3-H1 (`mrz/`)

Facts, from rs1729/RS (`demod/mod/mp3h1mod.c`, used as a reference only):
Manchester at 2399 half-bit symbols a second (1 = high then low), MSB-first
bytes; the preamble and `AA BF 35` frame start; frame repeated six times;
CRC-16 with reflected polynomial 0xA001 and initial value 0xFFFF (this is
CRC-16/MODBUS) over bytes 3..48, little-endian; field offsets (time, ECEF
position in cm and velocity in cm/s, satellites, temperature and humidity
x 100, configuration slot and value), the slot meanings (12/13 serials, 15
date `ddmmyy`) and the lat/lon variant marked by `FF FF` at 30.

Combining failed copies is our own addition.

Verified:
- `mrz::tests`: CRC-16/MODBUS check value (0x4B37); the header decodes to
  the preamble and the start of `AA BF`; ECEF-to-ENU velocity at the
  equator; three copies of a real frame, each failing the CRC on a
  different weak bit, combine into the original frame.
- `tests/mrz_frames.rs`: the 28 frames from the auto_rx `mrz_96k_float.bin`
  sample pass the CRC and fail it with a flipped bit; serial 5667-39155 once
  slots 12 and 13 arrive, date 2021-02-22 from slot 15, climbing through
  14 km at about 5 m/s near Kaliningrad, -60 °C, 19-21 satellites.
- Full sample (60 s, a frame every 2 s from 12:17:16 to 12:18:14): **28 of
  30 frames**; the frames of 12:18:00 and 12:18:02 are not found at all
  while the signal fades. Without combining, 23. No other sample yields an
  MRZ report; the other types' counts are unchanged.

## Meteosis MTS01 (`mts01/`)

Facts, from rs1729/RS (`demod/mod/mts01mod.c`, used as a reference only):
1200 bd NRZ, MSB-first bytes; header `AA AA B4 2B`, then a `80` byte, 128
bytes of comma-separated ASCII and a CRC-16 (polynomial 0x8005, initial
value 0xFFFF, MSB first, result bit-reversed, sent little-endian); the field
order (id, counter, `YYMMDDhhmmss`, battery mV, latitude, longitude,
altitude, heading, speed, raw temperatures and humidity).

Our own: slicing each frame again from the raw frequency with the tone
center from its levels and the symbol period and phase fitted to all of its
transitions. With the shared front end alone (running DC removal, tracking
symbol clock) no frame of the sample passed the CRC: the ~300-bit NUL
padding before the CRC pulled the DC estimate toward the low tone and the
clock slipped half a bit.

Also our own: CRC repair of a failed frame from its known bits (0x80
first byte, ASCII top bits, NUL padding) and its weakest bits
(`mts01::repair`), and a header search on the samples' waveform beside
the symbol slicer's.

Temperature: the thermistor reading (field 11, kΩ) goes through the
standard beta equation with the constants rs1729 uses (R0 = 15 kΩ at 0 °C,
B = 3000 K); our own implementation, `mts01::thermistor_c`. Humidity stays
raw under `details.mts01`.

Verified:
- `mts01::tests`: the CRC equals CRC-16/MODBUS on bit-reversed bytes; a text
  frame decodes field by field and fails with a flipped bit; a synthetic
  frame sent 0.2 % slow with a carrier offset, through the same drifting DC
  removal as the channel decoder, decodes byte for byte.
- `tests/mts01_frames.rs`: the first 20 frames of the auto_rx
  `mts01_96k_float.bin` sample pass the CRC and fail it with a flipped bit;
  the first reads 19.4 C, as auto_rx reports;
  serial 10010365, counters 1251.., a frame every 2 s from
  2022-11-10 20:12:27 UTC, 40.9232, 29.3021, 125 m, battery 4.8 V.
- Full sample (110 s): **54 frames, counters 1251 to 1304 with none
  missing** with the shared discriminator; 53 with the tone detector (1251,
  at the very start of the file, is cut before the receiver settles). No other sample yields an MTS01 report; the other types'
  counts are unchanged.

## Meisei iMS-100 / RS-11G (`meisei/`)

Facts, from rs1729/RS (`meisei/meisei-rs.txt`, read as a reference only):
2400 chip/s biphase-S FSK, two 600-bit frames a second split into 300-bit
subframes with headers `04 9D CE` / `FB 62 30`; six 46-bit blocks per
subframe, each the (63,51) BCH code with g(x) = x^12+x^10+x^8+x^5+x^4+x^3+1
shortened to (46,34) with 16+1+16+1 data and parity bits; the half-second
counter, `30xx`/`31xx` with the model byte, the configuration float slot
`cnt % 64` (serial in slots 0, 16, 32, 48), GPS time, and the GPS fields of
both layouts (iMS-100 `ddmm.mmmm`, RS-11G degrees x 10^7).

Found on the recordings (sonde-samples-v2, auto_rx logs as ground truth):
a 1 is two equal chips; the RS-11G's configuration floats are Microsoft
binary format (serial 7136399 = `1E C9 59 97`), the iMS-100's IEEE with the
16-bit halves swapped; the iMS-100 time is big-endian on even counters and
belongs to the same frame's position, the RS-11G's little-endian on odd
counters for the previous frame's position; the iMS-100 speed is knots x
100; the RS-11G date bytes are year (low byte), month, day; the RS-11G's
tones sit about 2.4 kHz from the carrier, the iMS-100's about 3.6 kHz.

Our own: soft chip pairs (|a+b| - |a-b|), BCH by syndrome table plus Chase
flips of the 5 weakest bits checked by the parity bits; values from blocks
that needed corrections are used only when they follow on from the previous
fix (position, altitude, speed), counter (chips counted) or time.

Verified:
- `meisei::tests`: two-error BCH correction, four weak errors through
  Chase, both float formats on the sample serials, NMEA conversion.
- `tests/meisei_frames.rs`: one minute of each recording's subframes
  reproduces auto_rx's logged position, altitude, speed, course, climb,
  time and serial (iMS-100 2104772 frame 10646, RS-11G 7136399 frame 6388).
- Full recordings (38 and 32 min, 48 kS/s cs16) against auto_rx's logs:
  RS-11G **981 positions vs auto_rx 584, every one of auto_rx's matched**;
  iMS-100 1019 vs 1035 (961 in both, 1 altitude 1.3 m off).
  Temperature and humidity (odd-counter second subframes) are not decoded
  yet.

## Lockheed Martin LMS6-1680 (`lms6/l1680.rs`)

Facts, from rs1729/RS (`mk2a/mk2a.txt` and `mk2a/mk2a1680mod.c`, used as a
reference only): 9616 bit/s FSK sent as 8N1 UART characters, LSB first;
subframes `24 52 4D` and `24 52 54`; CRC-16 polynomial 0x1021, initial
value 0, big-endian after the data; the ID, counter, GPS time of week,
latitude/longitude (2^32 = 360°), altitude (mm) and east/north/up velocity
(i24 mm/s) offsets; the full ID in the status subframe at 50..54.

Found on the recording: the tones sit about ±50 kHz from the carrier (so
the 96 kS/s / 12 kHz sonde channel cannot carry it); fill bytes `CA` and
`4E` between subframes; each subframe sent twice (byte 3 `31`, `32`); the
subframe length varies, so the CRC position is searched.

Verified:
- `tests/lms6_1680_frames.rs`: 32 subframes of the auto_rx sample
  `lms6-1680_500k_float.bin` pass the CRC and fail it with a flipped bit;
  the GPS ones decode once each, consecutive counters, serial 7336976, on
  the ground near Adelaide (-34.7208, 138.6926, 83 m).
- Full sample (121.6 s at 500 kS/s): **122 of 122 GPS subframes**, counters
  292 to 413 with none missing; the 6.4 s `lms6-1680_307712_9616.c16`
  capture gives all 6.

## Weak-signal decoding (`narrow.rs`, `softfec.rs`, `examples/types_sweep.rs`)

Our own; the noise method is radiosonde_auto_rx's (`generate_lowsnr.py`:
signal variance over samples above a level, noise variance = variance x fs /
(baud x Eb/N0)), re-implemented in `types_sweep` and run on 60 s of each
sample with 3 noise seeds. Eb/N0 where half the frames decode, before and
after: LMS6 22.7 to 5.8 dB, iMet-54 31.6 to 6.4, MRZ 27.3 to 7.8, DFM-09
24.9 to 8.9, MTS01 over 34 to 11.5, iMet-4 21.2 to 16.8 (M10 6.4 and M20
12.1, unchanged). No frames decode from noise alone (DFM at -30 dB, 6 seeds;
DFM is the one type without a frame checksum).

Soft decisions: iMet-54 decodes every Hamming [8,4] codeword to the nearest
codeword by its soft values (checked by the frame's CRC-32); DFM accepts a
soft resolution of a two-bit error only with a margin of 1.5 average bit
confidences over the next codeword, and accepts each 13-codeword data block
on its own (at most 4 corrected codewords).

Verified: `narrow::tests` (the tracker finds an FSK carrier at +3.15 kHz
within 150 Hz; the filter passes the tones and decimates; the tone detector
tells the tones apart), `softfec::tests`, `dfm::frame::tests` (codebook
equals the encoder; clear two-bit errors resolve, confident ones still
fail), the frame tests on the recordings, and full-sample counts: DFM 94
reports, iMet-4 119, iMet-54 242, LMS6 121 (120 counters, one twice), MRZ
30 (was 28), MTS01 53, M10/M20 120, RS41 119.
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

### RS41 clock reference and DFM channel A

- [SondeHub telemetry validation](https://github.com/projecthorus/sondehub-infra/wiki/Sonde-Telemetry-Validation#common-telemetry-problems)
  specifies native GPS for RS41 GPS-INFO and UTC for POSDATETIME. The
  0x8226 offsets follow [rs41mod.c](https://github.com/rs1729/RS/blob/master/demod/mod/rs41mod.c)
  (`get_posdatetime`). The test combines the published legacy example's
  ECEF fields with a synthetic UTC date. Satellite count is unknown in this block.
- [dfm09mod.c](https://github.com/rs1729/RS/blob/master/demod/mod/dfm09mod.c)
  uses inverted Manchester polarity and a serial of at least 23000000
  to recognize DFM-17 on channel A. Receiver inversion can affect this
  heuristic. Tests cover synthetic symbols on either side of the cutoff.
  The DFM-09 bit fixture has already lost the original polarity.
