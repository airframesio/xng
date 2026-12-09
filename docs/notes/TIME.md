# Radio time signals (WWV, WWVH, CHU, BPM, RWM, WWVB, DCF77, MSF, JJY)

`xng-mode-time` decodes the standard time and frequency stations on HF and LF,
measures how well each is received, and checks the receiver's clock against
them. Runtime mode `time` (`Mode::Time`), body `MessageBody::Time { station,
details }`, decoder `TimeChannelDecoder` (owns an `xng_dsp::Ddc` that brings
the channel to 12 kHz complex).

Status: **real off-air checked** against 25 KiwiSDR captures made on
2026-12-02 (WWV, WWVH, CHU, BPM, RWM, WWVB, DCF77, MSF, JJY 40 and 60 kHz),
plus synthetic loopback and noise tests in CI.

## Stations

| Station | Carriers | Signal | What xng gets |
|---|---|---|---|
| **WWV / WWVH** | 2.5, 5, 10, 15, 20 MHz (WWVH no 20) | AM, 100 Hz subcarrier BCD (0/1/marker = 200/500/800 ms), 1000 Hz (WWV) or 1200 Hz (WWVH) ticks | full UTC, DUT1, DST, leap; WWV vs WWVH from the tick tone |
| **CHU** | 3330, 7850, 14670 kHz | AM, Bell-103 AFSK in seconds 31–39 | full UTC (Format A), year, DUT1, TAI−UTC (Format B) |
| **BPM** | 2.5, 5, 10, 15 MHz | 1 kHz ticks: 10 ms seconds, 300 ms minute; sent 20 ms ahead of UTC | minute mark and clock check |
| **RWM** | 4996, 9996, 14996 kHz | keyed carrier: 100 ms seconds, 500 ms minute | minute mark and clock check |
| **WWVB** | 60 kHz | carrier drops 17 dB for 0.2/0.5/0.8 s (0/1/marker) | full UTC, DUT1, DST, leap |
| **DCF77** | 77.5 kHz | carrier to 15 % for 100/200 ms, parity per field | full time (next minute announced), CET/CEST, leap |
| **MSF** | 60 kHz | carrier off; bits A and B per second, odd parity | full time (next minute announced), BST, DUT1 |
| **JJY** | 40 and 60 kHz | full power for 0.8/0.5/0.2 s (0/1/marker), parity | full time (JST), leap |
| TDF, RBU, YVTO | | | catalog only (auto-scan lists them) |

60 kHz carries WWVB, MSF and JJY at once: a 60 kHz channel runs all three
decoders, and each reports only frames that pass its own format. 10 and 15 MHz
run WWV and BPM; BPM stays quiet while WWV decodes on the same channel.

## How it decodes

```
channel IQ (12 kHz) → front end, 1 kHz envelopes:
    carrier magnitude (LF, RWM) | 100 Hz subcarrier (WWV) | 1000 Hz / 1200 Hz ticks (BPM, WWV/WWVH label)
  → second sync: fold the envelope modulo 1 s, correlate with the station's
    mean keying pattern (coarse phase), refine to the steepest edge (±25 ms);
    locked while the fit's contrast over its residual is ≥ 2.5
  → per second: least-squares match against the station's symbol templates,
    using tracked keyed and unkeyed levels (updated only from confident
    seconds, so a fade does not drag them)
  → last 60 symbols → station frame parser (parity, markers, field ranges)
```

Validity: DCF77, MSF and JJY have parity. WWVB and WWV have none, so a minute
is `valid` only when the minute before it decoded and agrees (`confirmed`).
A WWV data second read as a hole (a fade) takes its runner-up symbol; a wrong
guess fails that confirmation. Unverified frames are still sent, with
`valid: false` and no clock check.

Each frame reports reception quality: `snr_db` (keyed against unkeyed level
over the residual), `sync_strength` (the second sync's contrast) and
`symbol_confidence_min`.

## Clock check

Each valid frame (and each BPM/RWM minute mark) says how far the receiver's
clock is from the station: `clock_offset_ms` (positive: the local clock is
ahead), `propagation_ms` and `propagation_model`, `clock_reference`.

- **Live SDR** (`clock_reference: live`): the decoder notes the wall time each
  block of samples arrives; once 5 s of samples have arrived at the sample
  rate, any sample's time follows from the latest note. Recordings play faster
  than real time and get no clock check, unless the caller gives the
  recording's start time (`TimeChannelDecoder::set_stream_start`).
- **Path delay**: with `--receiver-pos`, ground wave at the speed of light for
  LF, and a simple F2-layer hop model for HF (300 km reflection height, hops of
  at most 4000 km). Real sky-wave paths vary by a millisecond or two.
- Envelope filter delays are calibrated per source (`front::Source::latency_ms`)
  so the synthetic tests read the on-air edge within 2 ms.
- USB and driver buffering on the receiver add delay the decoder cannot see;
  KiwiSDR streams in the captures were 0.1–0.8 s late. On a local SDR it is
  usually a few ms, roughly constant.

## CHU decoder (`chu.rs`) — the flagship

CHU (NRC Ottawa) broadcasts a digital time code in audio seconds 31–39 as
**Bell-103 AFSK: MARK = 2225 Hz (logical 1 / idle), SPACE = 2025 Hz (logical
0), 300 baud, 8N2** async (1 start = space, 8 data LSB-first, 2 stop = mark; 11
bits/char). A packet = **10 bytes (110 bits) = 5 data + 5 redundancy**, each
byte two BCD nibbles. Per second: 0–10 ms 1000 Hz tick, 10–133.3 ms MARK
preamble, 133.3–500 ms the 110 data bits.

- **Format A** (sec 32–39): `[6][D][D][D][H][H][M][M][S][S]` (day-of-year +
  UTC h/m/s); redundancy = **exact copy** → validity gate `data == copy`.
- **Format B** (sec 31): `[X][Z][Y][Y][Y][Y][T][T][A][A]` (year, DUT1, TAI−UTC,
  DST); redundancy = **ones-complement** → validity gate `data == ~copy`.

```
channel IQ → Ddc → am_envelope → bandpass ~1900–2350 Hz
  → mark/space Goertzel discriminator (2225/2025), falling-edge start hunt
  → 8N2 UART receiver (LSB-first, fs/300 samples/bit, 2 stop = mark)
  → 10 BCD bytes → parse_packet (A or B by redundancy match) → validity gate
```

Format A gives time-of-day; Format B gives the year. The runtime combines them.

## Off-air results (2026-12-02 KiwiSDR captures, 2.5 min each)

| Station | Captures | Result |
|---|---|---|
| DCF77 | 3 | all decode, parity good, SNR 16–35 dB |
| MSF | 3 | all decode, SNR 17–34 dB |
| WWVB | 2 | both decode (first minute unconfirmed, then valid) |
| JJY 40 / 60 kHz | 3 / 2 | 2 / 2 decode (the third 40 kHz site was too weak) |
| RWM | 2 | minute marks every minute |
| BPM | 2 | minute marks; on bv3un the clock check read +4.7 and −0.2 ms |
| WWV / WWVH | 5 | Denver WWV: the 08:48 minute read (one bit lost in a fade, so unconfirmed); the others faded too much for a whole minute |
| CHU | 3 | not received at those sites (no 1000 Hz ticks in the audio) |

The Maui WWVH site also heard BPM's 300 ms minute pulses on 10 MHz.

## Tests

`cargo test -p xng-mode-time`:

- Table tests for every format (`src/stations.rs` encoders and parsers,
  `src/chu.rs`, `src/wwv.rs`, `src/catalog.rs`) and the clock maths
  (`src/clock.rs`).
- `tests/stations_synth.rs`: each station keyed or modulated from its encoder
  over 4 minutes with noise; the decoded time must match and the clock check
  must read within 2 ms. Also MSF and WWVB sharing 60 kHz, WWVH labelling, a
  live stream with a clock 250 ms fast, receiver position path delay, and a
  WWVB noise sweep.
- `tests/loopback.rs`: CHU Format A/B and WWV through the DDC, with noise.
- `examples/time_wav.rs FILE.wav CARRIER_HZ [START_UTC] [LAT,LON]` decodes a
  KiwiSDR IQ WAV and prints each frame's details. `XNG_TIME_DEBUG=1` also
  prints every sliced second (symbol, confidence, SNR, sync phase).

## Sources

Formats come from the operators' published descriptions, not from other
decoders: NIST Special Publication 432 and 250-67 (WWV, WWVH, WWVB), NRC CHU
broadcast format, PTB DCF77 time code description, NPL MSF time and date code
specification, NICT JJY time code format, NTSC BPM broadcast schedule (20 ms
advance) and the VNIIFTRI RWM schedule.
