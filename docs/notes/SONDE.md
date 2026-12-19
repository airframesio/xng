# Radiosondes — implementation notes

**Types:** RS41 (below) and, since the multi-type work, Vaisala RS92, Graw DFM-06/09/17, Meteomodem M10/M20, InterMet iMet-4 and iMet-54/iMet-50, Lockheed Martin LMS6-403 and LMS6-1680, Vaisala RS92-NGP (1680 MHz), Meteo-Radiy MRZ-H1, Meteosis MTS01, Meisei iMS-100/RS-11G, Meteolabor SRS-C50/C34, Weathex WxR-301D (and its PN9 variant), Changfeng CF-06 and the Chinese 2400 bit/s family (CF-06AH, HT03G-1U/GTH3).
Every type emits `MessageBody::Sonde` in one shape (`report.rs`; keys
`serial`, `subtype`, `frame_num`, `gps_pos {lat, lon, alt_m, speed_ms,
course_deg, climb_ms, num_sv, alt_ref}`, `gps_time` or `datetime`,
`battery_v`, `temp_c`/`humidity_pct`/`pressure_hpa`/`dewpoint_c`,
`encrypted`, plus type-specific fields under `<kind>`).
`SondeChannelDecoder::process_frames` runs every type on the channel at once,
so a `sonde` channel needs no type setting. M10/M20 use one FM
discriminator and per-rate symbol slicers (`fsk.rs`); the other non-RS41
types get narrow filters and tone detectors (`narrow.rs`, see "Weak
signals" below). Each type lives in its own module (`dfm/`, ...). `types::SONDE_TYPES` lists each type's symbol rate,
line coding and sync pattern for detectors. Provenance and test evidence per
type: `crates/xng-mode-sonde/PROVENANCE.md`.

| Type | Module | Line coding | FEC | Real recording |
|---|---|---|---|---|
| RS41 | `frame.rs`, `rs.rs`, ... | 4800 bd NRZ GFSK | RS(255,231) | 120 frames (auto_rx 118) |
| DFM-06/09/17 | `dfm/` | 2500 bd Manchester | Hamming [8,4] | DFM-09: 96 frames, serial 637797 (auto_rx 95, all among xng's) |
| M10 / M20 | `m10/` | 9615 / 9600 bd Manchester + differential | 16-bit checksum | M10 120/120, M20 120/120 frames |
| iMet-1-RS / iMet-4 | `imet/` | Bell 202 AFSK 1200 bd, UART 8N1 | CRC-16 (0x1021, init 0x1D0F) | 119/119 GPS + 119 PTU packets |
| LMS6-403 | `lms6/` | 4800 bd NRZ, convolutional K=7 r=1/2 | Viterbi + RS(255,223) (CCSDS, conventional basis) + CRC-16 | 120/120 frames, serial 8097164 |
| MRZ-H1 (MP3-H1) | `mrz/` | 2399 bd Manchester (1200 bit/s) | CRC-16/MODBUS; repeated copies soft-combined | 30/30 frames, serial 5667-39155 |
| MTS01 | `mts01/` | 1200 bd NRZ, ASCII text | CRC-16 (0x8005, reflected out) | 54 frames (auto_rx 54), serial 10010365 |
| iMet-54 / iMet-50 | `imet54/` | 4800 bd NRZ GFSK, UART 8N1 | 8x8 interleaved Hamming [8,4] + CRC-32 | 242/242 frames, serial 55064062 |
| Meisei iMS-100 / RS-11G | `meisei/` | 2400 chip/s biphase-S (1200 bit/s) | BCH (46,34), 2 errors + Chase | RS-11G 1097 positions (auto_rx 585); iMS-100 1293 (auto_rx 1079) |
| LMS6-1680 | `lms6/l1680.rs` | 9616 bit/s wide FSK (±50 kHz), UART 8N1 | CRC-16 (0x1021, init 0) | 122/122 GPS subframes, serial 7336976 |
| RS92-SGP | `rs92/` | 4800 bd Manchester (2400 bit/s), UART 8N1 | RS(255,231) + block CRC-16 | 120 frames (auto_rx 120), PTU from frame 40 |
| RS92-NGP (1680 MHz) | `rs92/` (`Rs92Decoder::new_ngp`) | as RS92-SGP, wider deviation | as RS92-SGP | none public: the RS92-SGP recording sent again as NGP, 120/120 frames |
| SRS-C50 / SRS-C34 | `srs/` | AFSK 2400 bd on FM, UART | Fletcher-16 per packet | SRS-C50: 64 positions from an FM-audio capture |
| WxR-301D (+ PN9) | `wxr/` | 4800 bd NRZ (PN9: 5000 bd, whitened) | 16-bit checksum | 189 of 193 s (FM audio); PN9: synthetic only |
| CF-06 (600 bit/s pilot) | `cf06/` | 599 bd NRZ | CRC-16/XMODEM, 2-bit repair | 87 frames (reference log 58) |
| CF-06AH / HT03G-1U | `cf06/cn2400.rs` | 2400 bd NRZ, bytes LSB first | RS(255,249) / CRC-16 | none public: synthetic frames only |

iMet-4 sends calibrated temperature, humidity and pressure in its PTU
packets, so its reports carry `temp_c`, `humidity_pct` and `pressure_hpa`
directly. It sends no serial and its GPS time has no date (completed with
the day nearest the receive time).

iMet-54 sends its serial, GPS (time of day, position, altitude above mean
sea level, satellites used; no velocity) and temperature plus humidity
measured at the humidity sensor's own temperature. `humidity_pct` is scaled
to air temperature (saturation vapor pressure ratio, Hyland and Wexler) and
left out when the raw reading is pinned at 0 or 100 % (the heated sensor on
the ground). The iMet-50 sends the same frame with no PTU and is reported as
subtype `iMet-50`.
Each frame also carries one 8-byte fragment of an 88-byte housekeeping
block (index and fragment after the main block; layout from ra-firmware,
BSD-3, checked on the auto_rx sample): the decoder collects the 11
fragments per sonde (one cycle is 11 s) and adds `battery_v`, the CPU and
inner (LM75) temperatures (`cpu_temp_c`, `inner_temp_c`), `sats_visible`
and `satellites` (PRN in NMEA numbering, so GPS 1-32, SBAS 33-64, GLONASS
65-96, with system, C/N0 and used flag; the used flags match the main
block's satellite count when it did not change during the cycle). The
satellite list comes only from a cycle whose fragments 2-10 all arrived,
so it never mixes two cycles; values are dropped 30 s (list 60 s) after
their fragment was last heard, so a sonde heard again after a gap does not
show old readings as current. Sondes with the optional MS5607 pressure sensor
get `pressure_hpa` and `pressure_sensor_temp_c`; the sample has none (both
fields zero). auto_rx reports none of these for the iMet-54.

LMS6 sends GPS time of week without the week number (placed in the week
nearest the receive time, then GPS minus 18 s to UTC), position, ellipsoid
altitude and east/north/up velocity. Its PTU is not decoded: no decoder
(auto_rx, rs1729, ra-firmware) or document gives the channel equations, and
both recordings (LMS6-403 and LMS6-1680) are of sondes on the ground, so
there is nothing to fit them against either.

MRZ-H1 sends each 2-second frame six times; copies that fail the CRC are
summed (soft bits) with the earlier failed copies of the same frame, which
recovers frames no single copy carries. The serial (`<sonde>-<sensor>`) and
date come from rotating configuration slots, so the first frames of a
reception have no serial and use the receive date. Temperature and humidity
are sent calibrated.

MTS01 frames are comma-separated text padded with about 300 bits of NULs
before the CRC. That run of one tone lets a tracking symbol clock slip (and
pulled a running DC removal toward the low tone), so the MTS01 decoder
slices each frame again from its tone samples: the center level from the
frame's levels, the symbol period and phase from a fit to all of its
transitions.
Its thermistor reading is the resistance in kΩ. xng turns it into
`temp_c` with the beta equation auto_rx uses (R0 = 15 kΩ at 0 °C,
B = 3000 K): 19.4 °C on the auto_rx sample, the same as auto_rx. No
calibration is published, so this is an estimate. Humidity has no known
conversion (no decoder converts it, and the one recording is from the
ground) and stays raw under `details.mts01`, with both raw temperatures.
Field 10 is the number of satellites used (`num_sv`); fields 14-16 split it
by GNSS system (`sats_by_system`, adding up to field 10 in all 54 frames of
the sample; which system is which is not known).

Meisei sondes send their serial in rotating configuration slots (one slot
every half second, the serial slot every 8 s), so the first reports of a
reception have no serial. The iMS-100 sends no climb rate: it is taken from
the previous position when one is at most 5 s old. Values from BCH blocks
that needed corrections are used only when they follow on from the previous
fix. The two models' tones differ (about 3.6 and 2.4 kHz from the carrier),
so the decoder runs at both and keeps the copy that needed fewer
corrections. Temperature and humidity come from sensor counts over a
reference count and the calibration in the configuration slots (resistance
table interpolated in log R; humidity a cubic), so they start once the
slots have come round (about 32 s). On the two reference flights they
match auto_rx's logs to 0.05 °C and 0.08 %.

RS92 sends raw GPS (a code-phase counter and Doppler per satellite), not a
position. `rs92::gps` turns them into a position with broadcast ephemerides
or a SEM almanac (IS-GPS-200 orbits, least squares with the Earth's
rotation, the worst satellite dropped while the fit is poor). The app keeps
the orbits fresh (`[outputs.sonde] gps-orbits`, default `"auto"`: BKG
daily RINEX 3, else the USCG almanac; `"off"`; or a file or URL;
`XNG_GPS_NAV=<file>` for the library alone). The solver is checked on the
rs1729 example frame (2015-10-03, all ten satellites fit at 24 km off
Ireland with an almanac moved back two weeks); the auto_rx sample has the
sonde on the ground with no satellites locked. Temperature, humidity and
pressure use the 32 calibration fragments (66 coefficients; Haeberli 2001),
so they start after 32 frames. The transmit frequency comes from fragment
0.
The `68 05` auxiliary block is a status word and four signed 16-bit
channels: `aux_status` `0303` means nothing is attached, `0300` an ozone
sonde (`ozone`, from ra-firmware). The ozone interface (OIF92) sends the
cell current, the pump temperature and two voltages (Vaisala's RS92 ozone
manual), but nobody has published their order or scaling, so they are
reported as sent: `aux_channels`, and `aux` as four hex words, the string
rs92mod and auto_rx produce. SondeHub gets `aux` as `xdata`, as from
auto_rx.

SRS-C50 and SRS-C34 send 8-byte packets as AFSK on an FM carrier; the
decoder runs on the whole channel's FM discriminator. WxR-301D frames are
mostly zero bytes, which drags a DC-tracking discriminator off center, so
it has its own wide channel (192 kS/s, ±80 kHz; ±40 kHz at 96 kS/s), a raw
discriminator and a slicer centered between the two tone peaks. The CF-06
pilot sonde (600 bit/s) is centered with a coarse discriminator first, then
filtered to ±5 kHz. CF-06AH and HT03G-1U/GTH3 share a 2400 bit/s frame
(sync `2D D4 63`); no public recording exists, so they are tested on frames
built from the protocol notes.


LMS6-1680 channels (1680 MHz) use their own path: the runtime opens a
channel above 1 GHz with `SondeChannelDecoder::new_l_band`, which needs a
capture of at least 192 kS/s (the tones sit about ±50 kHz from the carrier)
and runs only the 1680 MHz types. Its GPS fields sit where the LMS6-403
frame has them; the full serial comes from the status subframe, so the
first report of a reception may have none.

The discriminator sees the noise of the whole ±90 kHz channel, so
LMS6-1680 also runs through a tone bank (`narrow::ToneBank`) on the
tracked carrier (`CarrierTracker::with_search`, ±75 kHz, tones at least
40 kHz apart): each side correlates one symbol with nine frequencies from
39 to 63 kHz off the carrier and keeps the strongest, because the tones
wander (each sags from about 63 to 42 kHz during a run of one bit), far
more than one 9616 bit/s symbol's correlator tolerates. The correlations
are sliding sums, so the bank costs about 1% of a core. Frames both paths
read are reported once (by frame number). On the auto_rx-method sweep (the
500 kS/s sample, 2 seeds, Eb/N0 at 9616 bit/s), half the subframes decode
at 13.3 dB, against 16.3 dB with the discriminator alone; no wrong frame.

RS92-NGP runs on the same 1680 MHz channel. It sends the RS92-SGP frame
with a wider deviation (auto_rx gives it a 28 kHz FM bandwidth against
12 kHz for the SGP) and drifts more, so its path follows the carrier up to
±60 kHz from the channel center (`CarrierTracker::with_search`, tones at
least 6 kHz apart), mixes it to 0 Hz, filters to ±18 kHz and reads it with
a discriminator, which works whatever the exact deviation. Its calibration
is scrambled, so its reports (subtype `RS92-NGP`) carry serial, frame
number, GPS and auxiliary data but no weather and no calibrated frequency.
No RS92-NGP recording is public: `tests/rs92_ngp.rs` sends the real
RS92-SGP frames as NGP (±6 to ±14 kHz, 0 to 40 kHz off center, weak), and
`examples/rs92_ngp_resend.rs` sends the RS92-SGP recording again (its
frequency widened, noise included). That decodes all 120 frames at
deviations 3 to 5 times the SGP's and 45 kHz off center, down to 3 dB
under the noise in the 192 kHz channel (120 frames at -3 dB, 21 at -5 dB,
none at -6 dB: the discriminator's threshold).

The non-RS41 types run at 96 kS/s with a 12 kHz one-sided passband (their
own DDC, `OTHER_RATE` / `OTHER_PASSBAND_HZ`) when the capture is at least
that wide: M10/M20 need the room (31 of 120 M10 frames at RS41's 48 kS/s /
7 kHz).

### Weak signals (`narrow.rs`, `softfec.rs`)

A frequency discriminator fails once the noise in its input bandwidth
nears the signal (the FM threshold). In the 24 kHz shared channel that hit
DFM, LMS6, MRZ, MTS01 and iMet-54 15 to 25 dB before their bits ran out.
Now:

1. `CarrierTracker` finds the sonde's carrier every 100 ms in a spectrum
   averaged over about a second: midway between the two strongest tone
   peaks at least 700 Hz apart (not the centroid: MTS01's NUL padding
   weights one tone). The channel is mixed down by it once.
2. One filter takes the channel to 48 kS/s; then the 4800 Bd types share a
   5.2 kHz filter, DFM has 4.0 kHz at 24 kS/s, MTS01 1.7 kHz at 12 kS/s
   and iMet-4 4.2 kHz at 24 kS/s (cutoffs one-sided).
3. `ToneDetector` correlates each symbol with both tones (deviations
   measured on the samples: iMet-54 2.35 kHz, LMS6 2.5, MRZ 2.0, MTS01
   0.55; DFM correlates at 2.2 kHz although its tones peak at 2.85, because
   its shaped transitions pull a symbol's mean frequency in) and outputs the magnitude difference, so a symbol's energy
   is collected before any decision. iMet-4 (audio tones on FM) keeps a
   discriminator, now behind its narrow filter, and one-bit matched tone
   filters on the audio.
4. Soft decisions: iMet-54 decodes each Hamming [8,4] codeword to the
   nearest of the 16 by the soft values (its CRC-32 catches a wrong pick);
   DFM resolves a two-bit error the same way only when the best codeword
   wins by 1.5 average bit confidences (DFM has no frame checksum), and
   takes each data block on its own instead of dropping a frame for one bad
   block. The symbol slicers' timing loop is slower (gain 0.02, was 0.08).

Measured with `examples/types_sweep.rs` (radiosonde_auto_rx's noise method:
noise variance = signal variance x fs / (baud x Eb/N0); 60 s of each auto_rx
sample, 3 seeds; Eb/N0 per symbol at the rate shown). Eb/N0 where half the
frames decode:

| Type (baud) | Before | Now |
|---|---|---|
| LMS6 (4800) | 22.7 dB | 5.8 dB (4.5 dB, see below) |
| iMet-54 (4800) | 31.6 dB | 6.4 dB |
| MRZ (2400) | 27.3 dB | 7.8 dB |
| DFM-09 (2500) | 24.9 dB | 8.9 dB (6.2 dB, see below) |
| MTS01 (1200) | over 34 dB | 11.5 dB (10.1 dB, see below) |
| iMet-4 (1200) | 21.2 dB | 16.8 dB (14.3 dB, see below) |
| M10 (9600) | 6.5 dB | 12.6 dB at auto_rx's -10 dB threshold (7.6 dB, see below) |
| M20 (9600) | 12.2 dB | 12.1 dB (7.3 dB, see below) |

```text
cargo run --release -p xng-mode-sonde --example types_sweep -- \
    --input dfm09_96k_float.bin --kind dfm --from 4 --to 14 --step 0.5 --seeds 3 --seconds 60
```

iMet-4 (whole sample, 2 seeds), the type that needed the most signal:

- iMet-4, 16.8 to 14.3 dB (auto_rx 18.9 dB on the same sweep). Bell 202 audio on FM stops decoding near the
  discriminator's FM threshold, so the tones are now detected on the
  complex channel: each bit is matched against both tones' FM waveforms
  `exp(j β sin(2π f t + φ))` (deviation 3.2 kHz, 16 audio phases, at
  12 kS/s, carrier centered from the mean phase step), sampled 0.4 of a
  bit after the zero crossing. The sonde sends each burst of packets as
  back-to-back bytes, so a 10-bit byte clock carries through a burst
  when a start edge is lost in noise. A packet whose CRC fails is
  repaired by flipping up to 2 of its 12 least certain bits; a repaired
  packet must continue the last PTU number or follow the last GPS time
  (and position, when both have a fix), else it waits for the next.

M10/M20 checksum repair: the 16-bit checksum is linear, so when it fails
the decoder flips up to two of the 16 least reliable Manchester bits whose
combined effect on the checksum matches (each Manchester bit feeds two data
bits through the differential step). Only frames whose length and type bytes
already read as M10 or M20 are repaired; random frames pass about 1 in 500
times. auto_rx's M10/M20 decoder has no error correction.

Cost: about 2.8 s of one core per 120 s of 96 kS/s signal with every type
running (was 1.6 s).

The M10 "Before" figure used the sweep's default -20 dB signal threshold;
auto_rx's `generate_lowsnr.py` uses -10 dB for M10 (-15 dB for M20, -100
for DFM and LMS6), and at -10 dB the old path needed 12.6 dB. Pass
`--threshold-db` to match auto_rx.

### Ahead of auto_rx on M10/M20, DFM and LMS6 (December 2026)

These four were the types where radiosonde_auto_rx (master 99a617a,
`decode.py`'s chains) still beat xng on weak signals. Changes:

- **M10/M20**: a tone-detector path per rate alongside the discriminator
  (`OtherTypes::m10_tones`), and a soft repair in `m10/mod.rs`: when the
  16-bit checksum fails, the 16 weakest Manchester pairs are candidates;
  flipping one flips two data bits, and since the checksum is linear over
  GF(2) every single flip or pair whose effect equals the residual is tried.
  A repaired frame is held 0.5 s, dropped if any path decodes that frame
  cleanly, and sent only if it fits the last report (same serial, clock
  moved by the elapsed time within 3 s, position within 200 m + 150 m/s and
  altitude within 100 m + 60 m/s of it). Repaired frames with no earlier report are dropped.
- **DFM**: the slicer samples the tone correlator half a symbol after a
  zero crossing, where its window covers exactly one symbol
  (`SymbolSlicer::process_peak`), instead of averaging it over a symbol
  (which spread each value over the neighbours); correlation at 2.2 kHz;
  and a frame clock: where the next frame is due (each 560 symbols, for up
  to 8 frames after the last frame with a good data block) a capture opens
  without looking at the header, and the Hamming checks, the plausibility
  limits and the position continuity check decide. Header search elsewhere
  still allows 3 of 32 half-bits wrong.
- **LMS6**: the same clock on its 4160-symbol coded blocks (up to 8 blocks,
  no header check); Reed-Solomon decides. Header search elsewhere allows 4
  of 64, which alone lost most blocks below 6 dB.

Tried and dropped: peak sampling for LMS6 (0.2 dB worse: its Viterbi
decoder likes the averaged values), a two-symbol Manchester correlator for
DFM (much worse: the real signal is not phase-continuous at any single
deviation), squared magnitudes for DFM soft values (no change).

Head-to-head with `xng decode` and auto_rx on the same noisy IQ (auto_rx's
noise method and thresholds, 120 s of each auto_rx sample, 2 seeds per
point; Eb/N0 where half of the clean capture's frames decode):

| Type | xng before | xng now | auto_rx |
|---|---|---|---|
| M10 | 12.4 dB | **7.5 dB** | 8.9 dB |
| M20 | 12.2 dB | **7.3 dB** | 8.6 dB |
| DFM-09 | 8.8 dB | **6.2 dB** | 6.8 dB |
| LMS6-403 | 5.9 dB | **4.5 dB** | 4.85 dB |

`types_sweep` now counts only frames the clean capture also gave and
prints any others as `wrong` (for DFM, reports built partly from packets a
few frames old show up there; they are not decoding errors). At the
threshold M10/M20 average 0.25 wrong frames per 120 s. Extra cost: about
10% more CPU with M10/M20's tone paths.

Combined with the v0.35.6 DFM frame clock and position checks, the DFM
data blocks trust at most 4 corrected codewords: 8 gave 5.8 dB but about
one position in a hundred off by a few hundred meters near the threshold;
4 gives 6.2 dB and none in 4 seeds.

### Frame counts at or above auto_rx on every sample (December 2026)

Per-frame comparison on the clean samples (frame numbers, not report
counts; auto_rx through `decode.py`'s fsk_demod chains, master 99a617a):

| Type | xng | auto_rx | Notes |
|---|---|---|---|
| RS41 | 120 | 118 | frames 110 to 229, none missing |
| RS92-SGP | 120 | 120 | the last frame is cut by the end of the file (below) |
| DFM-09 | 96 | 95 | every auto_rx frame is among xng's; two pairs share a time (stale date packet), as in auto_rx |
| iMS-100 | 1293 | 1079 | 4 auto_rx-only frames, 218 xng-only; positions agree on all 1075 shared |
| RS-11G | 1097 | 585 | 1 auto_rx-only frame; positions agree on all shared |

Earlier counts of 119/94 for RS41/DFM counted distinct reports, not frames.

- **Carrier tracker (all narrowband types)**: the mixer follows each new
  estimate at once (every 100 ms) instead of once per input chunk; the
  first lock waits for a second tone at least 2x the noise floor (noise
  alone stays under 1, a sonde at its decoding threshold is 2.5 or more);
  and a strong signal (10x) more than 300 Hz from the estimate is taken at
  once. Before, the tracker locked on a noise peak 2 kHz off before the
  first MTS01 burst and was still settling when the burst's 27 ms header
  went by, losing the first frame (53 of auto_rx's 54, now 54). Weak-signal
  thresholds unchanged: DFM 6.2, LMS6 4.45, M10 7.6, M20 7.3, MTS01 11.4 dB.
- **iMet-4 positions**: auto_rx's 118 positions on its sample include 110
  with no satellites (lat -44, lon 124, 10 km up, for a sonde on the ground
  in Adelaide); xng reports a position only with satellites (9), which is
  correct.

- **RS92**: a frame Reed-Solomon cannot rebuild (a long fade, or one cut
  short) is still reported when its configuration block's CRC holds; each
  other block is read only if its own CRC holds, as auto_rx does. At the
  end of the stream the decoder's `finish` erases what never arrived and
  reports such a frame (`SondeChannelDecoder::finish`, called from the
  runtime's end-of-stream flush).
- **Meisei**: the slicer samples the tone correlator at its peak
  (`symbols_peak`, as for DFM): biphase-S changes tone in most chips, and
  the averaged sample blurred each chip with its neighbours. That alone
  took the iMS-100 sample from 1019 to 1294 frames (1293 after the tracker change below) and RS-11G from 981 to
  1097. The sonde drifts about 2 kHz over this flight (+190 Hz to -1.5 kHz,
  matching auto_rx's f_error); the carrier tracker follows it.
- **Meisei first fix**: a fix with no recent fix to compare with needed
  every block uncorrected. It now takes blocks with at most one correction
  each (a hard-decision BCH fix one bit away whose two parity bits hold;
  a Chase result always differs in three or more bits). Added noise on 300
  s of the iMS-100 sample, frames that match the clean decode, 2 seeds:
  11 dB 5/0 to 30/23, 12 dB 6/27 to 41/40, 13 dB 49/45 to 54/51 (40/40
  and 54/52 after the tracker change below); one wrong position at 13 dB
  seed 0, there before the change too (auto_rx: 12 dB 17/18, 14 dB 45).
  Allowing two corrections added one frame and one more wrong position.

### MTS01 temperature and weak signal (December 2026)

- **Temperature**: the thermistor reading becomes `temp_c` with the beta
  equation auto_rx uses (19.4 C on the sample, as auto_rx).
- **CRC repair** (`mts01::repair`): MTS01 has only a CRC-16, no FEC. A
  frame that fails it gets the bits that are known set: the first byte
  (0x80), the top bit of every text byte (ASCII), and past the text's end
  each byte that reads as a NUL with weak one bits (the sample pads with
  NULs and one stray `0`). Then the 10 weakest remaining bits are flipped
  one and two at a time, and a candidate is kept only if the CRC checks
  and the text is printable. Near the threshold most failed frames had one
  to three wrong bits, half of them in those known bits.
- **Header from the waveform**: the symbol slicer drifts over the gap
  between bursts and sometimes missed a header outright at 12 to 14 dB.
  The decoder now also correlates the samples with the header's waveform
  and starts a capture a header length after the correlation's peak (the
  preamble's alternation matches it too, less well, a few symbols early).
  A capture within a header of another is not repeated.
- **Carrier tracker first lock**: the first lock now needs two searches in
  a row within 150 Hz of each other (both with the second tone 2x the
  floor). The first search after a burst starts still averages the noise
  before it; on the MTS01 sample it landed 300 Hz off, and with noise the
  first frame was lost before the estimate settled. Unlocked, the channel
  stays at 0 Hz.

Head to head, the same noise for both, 2 seeds, frames out of 54:

| Eb/N0 | 9 | 10 | 10.5 | 11 | 11.5 | 12 | 13 | 14 | 16 |
|---|---|---|---|---|---|---|---|---|---|
| xng before | 0 | 2 | 7.5 | 18.5 | 29.5 | 44 | 52.5 | 52 | 53 |
| xng now | 2.5 | 30.5 | 43.5 | 52 | 53 | 54 | 54 | 54 | 54 |
| auto_rx | 0 | 2 | 11 | 26.5 | 38.5 | 45.5 | 51.5 | 54 | 54 |

Half the frames: xng 10.1 dB (types_sweep), auto_rx about 11.0 dB. Every
frame xng reported at every point matched the clean decode. The other
types are unchanged: clean counts as before on all samples; DFM 6.2,
LMS6 4.45, M10 7.6, M20 7.3 dB. Head to head on the same noise: iMet-4
16.8 dB vs auto_rx 18.9, iMet-54 6.4 vs 8.7, MRZ 7.9 vs 10.6 (half of
each one's clean count).

Native Vaisala **RS41** radiosonde decoder (`crates/xng-mode-sonde`):
wideband IQ → GFSK demod → bit framer → byte-domain decode (de-whitening →
interleaved Reed-Solomon RS(255,231) FEC → `ID | LEN | DATA | CRC16`
sub-block parse) → structured STATUS / GPS / PTU fields → `MessageBody::Sonde`.
RS41-SG / RS41-SGP is the most widely flown operational radiosonde worldwide.
Clean-room: every protocol fact (whitening mask, CRC variant, RS
field/interleave, sub-block offsets, the ECEF→geodetic formula) is sourced
from **rs1729/RS** (the de-facto open RS41 reference) and verified in tests
against that project's *published worked example* — two real sample frames
with the per-sub-block CRC breakdown and an RS decoder input/output for a
frame with two correctable byte errors. No code was copied; the algorithms
are re-implemented and checked against the reference's *outputs*.

**Status: live mode, real-IQ validated.** The crate is wired to `--mode
sonde` (runtime + scan dispatch in the `xng` binary, `src/runtime.rs` /
`src/commands/scan.rs`), emits the normalized `MessageBody::Sonde`, and is
plotted on the dashboard as a position-bearing **beacon** (the
radiosonde / ADS-L / SARSAT / DSC map+table layer in `src/outputs/http.rs`).
The full IQ→bits GFSK front-end (`demod.rs` + `framer.rs`, wired through
`SondeChannelDecoder`) is implemented. The decode core is **oracle-anchored**
on the rs1729/RS published frames; the demod is validated both on
**self-generated IQ** (`tests/demod_synth.rs`) and, end to end, on a **real
off-air capture** — the bench fixture `sonde_96k.cf32` decodes **119/119
frames** (vs rs1729/RS `rs41mod` on the same capture; floor-gated in CI).
Source: `crates/xng-mode-sonde/src/`.

## Pipeline

wideband (or already channel-rate) IQ → `Ddc` (mix by `freq_offset_hz`,
decimate to `CHANNEL_RATE` = 48 kHz, 10 samples/symbol) → `soft::Rs41SoftDemod`
(carrier estimate, soft sync correlation, per-bit pattern detection with
symbol timing tracking → soft bits per frame) → `softdec::SoftDecoder`
(de-whiten, RS(255,231) with erasure retries and hints from earlier frames,
sub-block parse). Driven by `SondeChannelDecoder::process` in `lib.rs`;
`to_message` maps a `Decoded` to `MessageBody::Sonde`. See "Weak-signal
decoding" below. The older hard-decision front end (`demod.rs` +
`framer.rs`) is kept in the crate but no longer on the live path.

The byte-domain decode core has two direct entry points in `lib.rs`:

| Entry | Input | Does |
|---|---|---|
| `decode_on_air(&[u8])` | header-de-whitened / body-whitened stream | de-whiten body, then ↓ |
| `decode_dewhitened(&[u8])` | fully de-whitened stream (`86 35 F4 40 …`) | RS-correct (on a copy), then `decode_frame` |

Both return `Decoded { rs: RsResult, frame: Rs41Frame, wire_bytes: Vec<u8> }`
(`wire_bytes` = the de-whitened, RS-corrected frame). Frame length is 320
(standard) or up to 518 (extended / aux-xdata); a frame below 320 bytes is
rejected (`DecodeError::TooShort`).

## Weak-signal decoding (`soft.rs`, `softdec.rs`)

The live path decodes RS41 frames down to **6.5 dB Eb/N0** at 50% frame
loss, against **9.1 dB for radiosonde_auto_rx** (fsk_demod + `rs41mod
--softin`) and 13.0 dB for the old hard-decision path, on the same noisy
copies of the bench capture (table and method in
[BENCHMARKS.md](BENCHMARKS.md#weak-signal-rs41)). Stages and what each was
worth on that benchmark:

- **Demodulator** (`soft.rs`, 13.0 → 6.9 dB). A spectrum-averaged carrier
  estimate (both tones at carrier ± 2.4 kHz must be strong; once locked it
  tracks within ± 500 Hz, so the alternating preamble's lines cannot pull it
  2.4 kHz off) mixes the channel to 0 Hz. One-symbol tone correlators feed a
  soft 64-bit sync correlation (cosine similarity, threshold 0.55; noise
  alone gives a capture or two a minute), whose parabolic peak gives frame
  start, polarity and fractional timing. Each bit is then detected over the
  three symbols around it against the waveforms of all eight patterns of the
  bit and its neighbors (the Gaussian BT 0.5 filter spills each tone into
  the next symbol), giving a soft value. An early-late loop on the tone
  correlator follows the symbol clock (sonde and receiver clocks differ by
  tens of ppm; without it most errors piled up at the end of the frame).
  Frame length (320 or 518) comes from the type byte at 0x38.
- **Erasures** (`softdec.rs`, `rs::decode_errata` on xng-dsp's errata
  decoder, ~0.05 dB). A failing
  codeword is decoded again with its 2, 4, … 24 least confident bytes erased
  (`2v + e ≤ 24`). Candidates are ranked by sub-block CRCs.
- **Hints from earlier frames** (`softdec.rs`, ~0.4 dB). Bytes that held the
  same value in the last two good frames (block headers, serial, padding,
  GPS week), the predicted frame number, GPS time of week and calibration
  sub-frame are filled in for a second round when the first fails. A
  different serial resets them, and RS plus the CRCs still decide, so hints
  never force wrong data (`tests/soft_decode.rs`).

The demod costs about 230× realtime per channel on one x86 core (the old
path ran about 1000×). `examples/ebno_sweep.rs` and `bench/sonde-weak.sh`
reproduce the curve; `bench/run.sh` gates 7.0 dB (113 of 119 frames, floor
105; auto_rx decodes none there).

## Hard-decision GFSK front end (`demod.rs`, `framer.rs`; no longer on the live path)

The RS41 air interface is GFSK at 4800 baud (modulation index ≈ 1,
Gaussian-shaped, BT ≈ 0.5), NRZ data (the bit value maps straight to the FSK
tone — no NRZI / Manchester layer), one frame per second.

- `demod::GfskDemod` is a per-sample frequency discriminator (arg of the
  per-sample phase advance) + a slow DC tracker (`FREQ_ALPHA`) that absorbs
  the residual carrier offset the DDC did not remove + per-symbol
  integrate-and-dump with Gardner-style zero-crossing timing recovery
  (`TIMING_GAIN`), hard-slicing to NRZ bits (positive frequency / high tone →
  1). It reuses the AIS `GmskDemod` structure — GMSK and GFSK share the
  discriminator + integrate-and-dump path — per the workspace
  channelized-decoder contract. `level_dbfs()` exposes a smoothed channel
  power estimate.
- `framer::Framer` slides a 64-bit correlator over the bit stream for the
  on-air whitened sync header `10 B6 CA 11 22 96 12 F8`, with a Hamming-slack
  tolerance (`SYNC_TOL = 6`). GFSK has no inherent tone polarity, so it
  matches both the sync pattern **and its bitwise inverse** (on an inverted
  match every subsequent recovered bit is flipped). It then packs the
  following `CAPTURE_LEN` (= 320) bytes LSB-first across however many
  `process` calls it takes. Only the standard 320-byte frame is captured —
  all decoded sub-blocks live within it, and requiring the full extended
  length would stall on the far more common standard burst.
- `SondeChannelDecoder` de-whitens the recovered 8-byte header in place
  before handing the header-de-whitened / body-whitened frame to
  `decode_on_air`; the decode core is **not** rewritten for the live path.

## Data whitening (`whitening.rs`)

Vaisala scrambles every byte **after** the 8-byte header against a fixed
64-byte XOR mask: `frame[pos] = xframe[pos] ^ MASK[pos % 64]`. The mask is
the published `mask[]` from rs1729/RS `rs41mod.c` (also derivable from the
data-whitening notes in `rs41.txt`). `xor_mask(buf, start)` applies the mask
at absolute phase `(start + i) % 64` and is its own inverse (whitens =
de-whitens); `dewhiten_frame` passes the first 8 bytes through unchanged and
de-whitens the rest at their natural phase. The de-whitened header is the
RS41 sync constant `86 35 F4 40 93 DF 1A 60`.

## Reed-Solomon FEC (`rs.rs`, `gf256.rs`)

Two **interleaved RS(255,231)** codewords over GF(2^8), 24 parity bytes
each, correcting up to 12 byte errors per codeword. Systematic **parity
first**: `c[0..24]` parity, `c[24..255]` message; `c[n]` is the coefficient
of `x^n`, so the 24 roots are `alpha^0 .. alpha^23` (`b = 0`).

- **Field** (`gf256.rs`): GF(2)[x] / 0x11D (x⁸+x⁴+x³+x²+1), primitive
  element `alpha = 0x02`; antilog/log tables (`exp[512]`, `log[256]`) built
  once. Matches `bch_ecc_mod.c::GF256RS = { f: 0x11D, alpha: 0x02 }`.
- **Frame interleave** (`rs.rs::gather`/`scatter`): parity byte `8 + i` →
  cw1[i], `8 + 24 + i` → cw2[i]; message byte `56 + 2·i` → cw1 message,
  `56 + 2·i + 1` → cw2 message. Short (320-byte) frames are **zero-padded**
  out to the full 462 message bytes (2×231) before decoding, exactly as the
  reference does; corrected bytes are scattered back only to positions
  inside the actual frame.
- **Decoder**: syndromes → Berlekamp-Massey (error-locator) → Chien search
  (roots → error positions) → Forney (magnitudes), all in `decode_codeword`.
  Returns `Some(0)` when syndromes are already zero, `Some(n)` after
  correcting `n` errors, `None` if uncorrectable. A degree/roots mismatch or
  a post-correction syndrome recheck failure both yield `None` — corrections
  are **verified** to produce a valid codeword before being accepted.
- `RsResult { errors1, errors2 }` with `ok()` (both decoded) and
  `total_corrected()` helpers.

## CRC-16 (`crc.rs`)

Each variable-length sub-block (`ID | LEN | DATA[LEN] | CRC16`) carries a
**CRC-16/CCITT-FALSE** (poly 0x1021, init 0xFFFF, no reflect, no xorout),
matching `rs41mod.c::crc16()`. The stored CRC is little-endian. A sub-block
is accepted only when `crc16(body) == stored`.

## Frame / sub-block decode (`frame.rs`)

The de-whitened, post-FEC frame is the 8-byte sync header followed by a
positionally-fixed chain of `ID | LEN | DATA | CRC16` sub-blocks. Offsets
and packet IDs are the `pos_*` / `pck_*` defines from `rs41mod.c`; all
multi-byte integers are little-endian. **`decode_frame` requires the STATUS
sub-block CRC to pass** (else `DecodeError::StatusCrcFailed`); each other
sub-block is decoded only when its own CRC checks, leaving the field `None`
rather than emitting garbage.

| Sub-block | Pos | Pkt ID | Fields decoded |
|---|---|---|---|
| **STATUS** | 0x039 | 0x79 | frame number (u16 @0x03B); sonde serial (8 ASCII @0x03D, NUL-trimmed); battery (byte @0x045 ÷ 10 → volts); per-frame calibration sub-frame (counter @0x052 + 16 config bytes) |
| **PTU** | 0x065 | 0x7A | 12 raw 24-bit channels (@0x067, LE); signed-16 `p_aux` (@0x08D); cal index + cal bytes (shared with STATUS region @0x052) |
| **GPS-INFO** (RXM-RAW) | 0x093 | 0x7C | GPS full week (u16 @0x095); time-of-week ms (u32 @0x097) |
| **GPS-POS** (NAV-SOL) | 0x112 | 0x7B | ECEF position + velocity → lat/lon/alt + speed/course/climb; #SVs (@0x126) |

- **STATUS** → `serial`, `frame_num`, `battery_v` on `Rs41Frame` (always
  present once the frame is accepted).
- **GPS-INFO** → `Option<GpsTime { week, tow_ms }>`.
- **GPS-POS** → `Option<GpsPos>`. ECEF X/Y/Z are 3×i32 centimetres (@0x114,
  +4, +8) → metres → `ecef_to_geodetic` (WGS-84 Bowring closed-form,
  reproducing `ecef2elli()`). ECEF velocity is 3×i16 cm/s (@0x120) rotated
  into local North/East/Up → `speed_ms`, `course_deg` (0 = N, CW), `climb_ms`
  (up positive). `num_sv` from @0x126.
- **PTU** → `Option<Ptu { raw[12], p_aux, cal_index, cal_bytes[16] }>`. The
  12 channels are grouped [0..3] main-temperature ratio, [3..6] humidity,
  [6..9] humidity-sensor temperature, [9..12] pressure (sensor-dependent;
  zero on RS41-SG without the pressure transducer).
- `CrcStatus { status, ptu, gps_info, gps_pos }` is surfaced for
  diagnostics. `DecodeError` is `TooShort(n)`, `BadHeader`,
  `StatusCrcFailed`.

Note the standard frame also carries a **GPS2 sub-block (pkt 0x7D @0x0B5)**
between GPS-INFO and GPS-POS — its CRC is asserted in the FEC oracle test
but the crate does not yet break out its fields.

## Calibrated PTU, identity and flight values

`session::Rs41Session` (one per channel decoder) collects each sonde's
51-fragment calibration table, checks its CRC and fills calibrated
temperature, humidity (with the low-pressure correction) and pressure
(measured on RS41-SGP, else computed from GPS altitude), dew and frost
point, the sonde's variant, firmware, mainboard, transmit frequency and burst
timer, and a smoothed ascent rate, flight phase and burst detection. Extended
frames (518 bytes) are captured on the live path when byte 0x038 says so,
and the decoder walks every sub-block: GPS raw (0x7D), XDATA (0x7E), the
short metrology block (0x7F) and the RS41-SGM encrypted blocks (0x78, 0x80,
reported once a minute with `encrypted: true`). Sources (ra-firmware
BSD-3-Clause, sondedump MIT; no GPL code) and validation on a real capture:
[crates/xng-mode-sonde/PROVENANCE.md](../../crates/xng-mode-sonde/PROVENANCE.md).

## Validation / oracles

**rs1729/RS is the oracle**, via its published worked example in
`rs41/rs41.txt` — fetched with `gh api repos/rs1729/RS/contents/<path>`.
These are external published vectors, never an encode→decode loopback.

- **FEC layer** (`tests/fec_oracle.rs`): the two `rs41.txt` sample frames
  are pasted as hex.
  - `clean_frame_decodes_with_zero_errors` — the 320-byte K1930293 frame
    decodes with cw1 = 0, cw2 = 0 errors (matching rs1729) and is unchanged
    by correction.
  - `corrects_two_errors_to_oracle_frame` — the 518-byte K4020244 frame
    (received with two byte errors) corrects **exactly 2** errors in
    codeword 2 (rs1729: `errors: 2, pos: 234 252`) and the corrected frame
    equals rs1729's RS-decoder output **byte for byte**.
  - `subblock_crcs_pass_on_oracle_frame` — every sub-block (STATUS, PTU,
    GPS-INFO, GPS2, GPS-POS) CRC-checks, matching rs41.txt's CRC listing.
- **Field decode** (`tests/frame_decode.rs`): both sample frames decode to
  the oracle field values — serial `K1930293` / `K4020244`, frame numbers
  5910 / 5014, battery 2.6 / 2.8 V, GPS week 1800 / 1869 and TOW, ECEF →
  lat/lon/alt (Zagreb 46.05/16.11/28410 m, 8 SVs; 52.44/0.46/10022 m,
  9 SVs), and the 12 raw PTU channels + cal index. The errored extended
  frame is decoded **after** RS correction. Negative tests reject a
  short frame and an uncorrectable (STATUS region overwritten) frame rather
  than emitting a fabricated serial.
- **Unit anchors against the reference**: the whitening mask is anchored by
  de-whitening the published on-air header `10 B6 CA 11 22 96 12 F8` →
  `86 35 F4 40 93 DF 1A 60` (real on-air bytes, not self-consistency); CRC
  against the standard `crc16("123456789") == 0x29B1`; the RS generator is
  rebuilt from the field and matched against the degree-24 polynomial
  printed in rs41.txt (`1 7a 76 a9 … d9 90 75`); GF(2^8) log/exp roundtrip
  and inverse.
- **Demod — synthetic IQ** (`tests/demod_synth.rs`, `*_synth_iq`): there is
  no captured RS41 IQ *vendored in the crate*, so the IQ→bits→bytes front-end
  is exercised by GFSK-modulating a *known oracle frame* (the published
  K1930293 standard frame, the same vector `frame_decode.rs` decodes at the
  byte level) with the crate's own `modulate.rs`, running it through
  `SondeChannelDecoder::process`, and asserting the recovered fields equal
  the published oracle values (serial, frame#, battery, GPS week/TOW,
  ECEF→lat/lon/alt, SV count) and the recovered de-whitened wire bytes equal
  the oracle frame. Coverage includes the direct channel-rate path, the DDC
  mix+decimate path (offset carrier, 240 kS/s capture), and the `to_message`
  → `MessageBody::Sonde` emission. This modulate→demod loop is
  self-consistent **by construction**; the decode core stays oracle-anchored
  by the byte-level tests above.
- **Demod — real off-air IQ** (bench fixture, CI-gated, not in `cargo test`):
  `bench/data/sonde_96k.cf32` is the projecthorus/radiosonde_auto_rx
  decoder-performance sample (serial N3920808, Adelaide AU, 2019-02-10),
  96 kS/s cf32, 120 s. Run through `xng decode --mode sonde` it yields
  **119/119 frames**, matching what rs1729/RS `rs41mod` decodes on the same
  capture (oracle-anchored). `bench/run.sh` floor-gates this at
  `sonde_offair = 110` (see `bench/baselines.json`); the fixture is a release
  asset (`bench-fixtures-v1`), not vendored. Summarized in
  [docs/notes/BENCHMARKS.md](BENCHMARKS.md).

## Band scanning (`scanner.rs`, `src/sonde_scan.rs`)

A sonde session scans by default: the detector watches the part of the
400–406 MHz band the capture holds and opens a decoder on every sonde it
finds, without retuning the radio, so it shares the radio with other modes
and needs no separate scan radio.

- Every 0.5 s it averages the power spectra of 24 FFT frames (Hann window,
  bins about 1.2 kHz). The noise floor is the median bin inside the band and
  the usable 80% of the capture.
- A signal is a run of bins 8 dB (`threshold-db`) over the floor. It counts
  as a sonde when its bins within 6 dB of its top span at least 3 kHz
  (carriers and spurs stay about two bins wide however strong they are) and
  the run spans at most 40 kHz.
- A signal seen in two spectra opens a decoder at its center (snapped to the
  10 kHz step it sits next to), strongest first, up to `max-channels` (6).
  A sonde therefore gets a decoder about a second after it is first heard.
- A decoder that decodes nothing in 30 s is closed and its frequency skipped
  for 10 minutes. One that has decoded closes when it has had no frame for
  60 s and no signal for 10 s, or no frame for 5 minutes. An encrypted sonde
  (`details.encrypted`, RS41-SGM) is closed and skipped for 3 hours.
- `lockout` frequencies or ranges are never opened; channels listed for the
  session keep their own always-on decoders and the scanner leaves them
  alone. Channels that came only from the built-in plan are dropped when
  scanning.
- Status (watched range, floor, signals, open decoders, lockouts) is at
  `GET /api/sonde/scan` and in the dashboard's SDR status panel.
- With nothing tuned by hand, a sonde session on a fast radio (anything but
  an RTL-SDR) asks for 6 MS/s centered on 403 MHz: an Airspy Mini watches
  400.6–405.4 MHz, an Airspy R2 (10 MS/s) the whole band. An RTL-SDR keeps
  the plan's 2.4 MS/s.

Station file:

```toml
[[session]]
sdr = "driver=airspy"
mode = "sonde"

[session.sonde]
scan = true                                 # default
lockout = ["403.500", "401.100-401.200"]    # MHz; one frequency covers ±5 kHz
threshold-db = 8
max-channels = 6
band = "400-406"
```

Command line: `--sonde-scan false`, `--sonde-lockout 403.5,401.1-401.2`,
`--sonde-threshold`, `--sonde-max-channels`, `--sonde-band`.

Tests: `crates/xng-mode-sonde/tests/scanner_synth.rs` runs the detector on
self-generated captures (an RS41 burst once a second plus noise and a
carrier, a random-data FSK signal that never decodes, an encrypted sonde).

## Known limitations / intentional gaps

- **No public recordings** for RS92-NGP (1680 MHz), CF-06AH, HT03G/GTH,
  the WxR-301D PN9 variant, SRS-C34, Windsond, PilotSonde and M2K2. The
  ones xng decodes (CF-06AH, HT03G, PN9, SRS-C34) are tested on frames
  built from the protocol notes only. RS92-NGP is tested on the RS92-SGP
  recording sent again as NGP; its calibration is scrambled and is not
  decoded (no weather).
- **RS92 positions need GPS orbits** from the network (or a file); with
  none the frames carry serial, frame number, frequency and PTU only.
- **Not decoded, no format known:** LMS6 PTU and MTS01 humidity (its
  temperature is the same thermistor estimate auto_rx makes), the RS92
  ozone interface channels' scaling, and the iMet-54's XDATA block (no
  recording or layout). Every open decoder leaves them raw too, and the
  recordings are all of sondes on the ground.
- **M10 humidity** uses the U.P.S.I. sensor's published transfer function
  and moves the reading from the sensor's temperature to the air's; auto_rx
  adds an empirical cold correction below 0 C that xng does not have, so
  the two differ in the cold upper air.
- **XDATA:** OIF411 measurement and ID packets, the V7 ECC ozone interface
  (RS41 type 0x01 and iMet-4 extra-data packets) and CFH's raw fields are
  decoded; the ozone partial pressure assumes a 28.5 s/100 ml pump flow time
  and no background current. COBALD and other instruments are named and
  passed on as their raw text; SondeHub gets every packet (`xdata`) and
  decodes them itself, as with auto_rx.
- **Calibrated values checked on one ground capture.** The flight-level
  humidity pressure correction and the RS41-SGP pressure polynomial follow
  the published method but have no in-flight recording in the repo yet.
- **No carrier/AGC sophistication.** The demod relies on a slow DC tracker
  for residual carrier offset and a smoothed level estimate; there is no
  AFC search or per-burst gain control beyond that. Validated at the
  ~119-frame level on one real capture, not across many SDRs / SNRs.

## Gotchas

1. Header is **un-whitened**; the mask phase is absolute (`pos % 64`), so
   de-whitening a body slice must pass `start = 8`.
2. RS layout is **parity-first** (`b = 0`, roots `alpha^0..alpha^23`), and
   short 320-byte frames must be **zero-padded to 462 message bytes** before
   RS decode — both matching the reference.
3. STATUS CRC is a **hard gate**: no STATUS CRC, no frame (avoids fabricated
   serials).
4. ECEF position is i32 **centimetres**, velocity i16 **cm/s** — both
   divided by 100 before use.
5. PTU pressure channels [9..12] are zero on the non-pressure RS41-SG.

## Key references

- **rs1729/RS** (Zilog80) — the de-facto open RS41 reference; protocol facts
  and published vectors (facts only, no code copied):
  `rs41/rs41.txt` (worked example, sample frames, CRC + RS breakdown),
  `demod/mod/rs41mod.c` + `rs41/rs41.c` (offsets, packet IDs, whitening
  `mask[]`, `crc16()`, `ecef2elli()`), `demod/mod/bch_ecc_mod.c`
  (`GF256RS = { f: 0x11D, alpha: 0x02 }`).
- **ra-firmware** (einergehtnochrein, BSD-3-Clause) and **sondedump**
  (dbdexter-dev, MIT): calibration table layout and the PTU conversion.
- Vaisala RS41-SG / RS41-SGP radiosonde.
- `crates/xng-mode-sonde/PROVENANCE.md` — sourcing policy and per-component
  oracle notes.

## Chase tools, rotator and alerts

`[outputs.sonde.udp]` sends the payload summary to any hosts (default the
local broadcast on 55673, like auto_rx) for Chasemapper and OziMux.
`[outputs.sonde.rotator]` points an antenna through hamlib's `rotctld`
(`P az el`) at the sonde heard most recently, moves past a threshold, and
parks after a quiet spell. `[outputs.sonde.email]` sends alerts over SMTP
(TLS, STARTTLS or plain): new sonde, encrypted sonde, launch, burst,
landing, signal lost, and a sonde coming down near the station (its
predicted or actual landing within `nearby-km`). Settings are in the
module docs of `src/outputs/sonde/{udp,rotator,email}.rs`.

## Payload summary extras

The UDP payload summary xng feeds to Airframes (port 5573, auto_rx's layout) also carries,
when known: `dewpoint`, `firmware`, `mainboard`, `pressure_source`,
`frostpoint`, `humidity_sensor_temp`, `ascent_rate`, `flight_phase`, `burst`
(true once the burst is seen), `xdata` (each packet as type, chain and
fields, `#` between, as auto_rx sends it) and `ozone_ppbv`. Airframes'
sonde importer stores them with the frame (`sonde_messages.details`),
the firmware with the sonde and the burst point with the flight.
