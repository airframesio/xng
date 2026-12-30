# Off-air decode benchmarks vs oracle decoders

xng (v0.36.0) is benchmarked against the strongest open decoder for each
mode on real off-air captures.

Method: one capture per mode, each decoder fed its native preferred
rate/format (resampled with scipy `resample_poly` where needed), unique
frames compared (unique raw frames unless noted). Where the capture is
small enough to vendor, the decode count is fenced by CI: `bench/run.sh`
decodes the fixture and fails if the count drops below its committed
floor in `bench/baselines.json`. Keys ending in `_max` are ceilings
(false-positive gates) instead. Aero, STD-C, and Iridium are fenced
separately by exact-result `cargo test` fixtures (their captures are too
large to vendor).

## Methodology — three gate types (BENCH-4)

xng verifies decode quality with three complementary mechanisms; a mode uses
whichever its oracle/capture situation allows, and several use more than one:

1. **Off-air count gate** (preferred) — decode a vendored real-RF fixture and
   fail if the count drops below a committed floor (`bench/run.sh` +
   `baselines.json`). Requires both a capture small enough to vendor and a way
   to set an honest floor (an oracle head-to-head, or the decoder's own
   stable count). This is the strongest gate: it catches real sensitivity loss.
2. **Synthetic AWGN BER/recovery floor** — for modes with **no public peer
   decoder** (STD-C, Aero, Iridium) or no vendorable capture, a
   modulate → complex-AWGN → demod test asserts frame recovery at a target SNR
   (an explicitly-allowed synthetic oracle, *not* a noiseless loopback). These
   run as ordinary `#[test]`s, so CI already gates them; they catch demod
   regressions without a capture but do not establish real-RF performance.
3. **Field-exact oracle test** — a vendored frame is decoded and every field
   compared bit/field-for-field against a reference (pyModeS, pyais, dumpvdl2
   debug, rs41mod, fldigi, iridium-toolkit's parser…). Proves *correctness* of
   the bit layout; orthogonal to sensitivity.

Per-mode coverage matrix (✓ = present):

| mode | off-air count | synthetic BER | field-exact | oracle |
|---|---|---|---|---|
| ADS-B / Mode S | ✓ | — | ✓ | readsb / dump1090-fa / pyModeS |
| ACARS | ✓ (BENCH-1) | — | ✓ | acarsdec / libacars |
| VDL2 | ✓ | — | ✓ | dumpvdl2 2.6.0 |
| HFDL | ✓ (two captures) | ✓ | ✓ | dumphfdl 1.7.0 |
| AIS | ✓ (local phase) | ✓ (MLSE) | ✓ | AIS-catcher / pyais |
| UAT | — (none public) | ✓ (real frames re-modulated) | ✓ | dump978-fa |
| Radiosonde (RS41 and 9 more types) | ✓ | ✓ (noise added to the recordings) | ✓ | rs1729 rs41mod / radiosonde_auto_rx |
| NAVTEX | ✓ | — | ✓ | fldigi / YaND |
| SARSAT (first and second generation) | ✓ (real EPIRB, 2 SGB bursts) | ✓ | ✓ | amsa-code fgb-decoder / dec406 (published) |
| DSC | ✓ (VHF channel 70) | ✓ | ✓ | vhf-dsc (published) |
| STD-C | — | ✓ | ✓ | Scytale-C (facts) |
| Aero (L-band P channel) | (cargo test, JAERO's samples) | ✓ (noise added to the recordings) | ✓ | JAERO, run headless |
| Aero (C-band bursts) | (cargo test, JAERO's samples) | ✓ (noise added) | ✓ | JAERO (not run) |
| Iridium | — | (follow-up) | ✓ | iridium-toolkit parser |
| Airband voice | ✓ | ✓ (noise added) | — | RTLSDR-Airband 7.0.1 |
| APRS | (WA8LMF TNC test CD, in xng-corpus) | ✓ | ✓ | Dire Wolf 1.7 / multimon-ng 1.3.0 |
| POCSAG / FLEX 1600 | ✓ (audio WAV) | ✓ | ✓ | multimon-ng test expectations |
| EOT | ✓ (audio WAV) | ✓ | ✓ | PyEOT recording, BCH |
| ATCS | ✓ (xng-corpus, when present) | ✓ | ✓ | AAR S-5800 (spec vectors) |
| FT8 / FT4 | ✓ (one vendored FT8 period; 198 periods in xng-corpus) | ✓ | ✓ (`ft8code`, `ft4code`) | WSJT-X jt9 2.7.0-rc3 / ft8_lib |
| WSPR | ✓ (xng-corpus, 102 periods) | ✓ | ✓ (`wsprcode`) | WSJT-X wsprd 2.7.0-rc3 |
| DME / VOR / ILS | ✓ | ✓ | ✓ | gr-dme, OnAir, vortrack, voracious, dumpils (synthetic IQ) |
| LoRa (Meshtastic, MeshCore, FANET) | (EPFL LoRaIQ slice, not gated yet) | ✓ | ✓ | dataset payloads / gr-lora_sdr tables |
| DJI DroneID | (DroneSecurity captures via `XNG_CORPUS`) | ✓ | ✓ | RUB-SysSec/DroneSecurity receiver |
| Remote ID over Wi-Fi (beacon, NAN) | ✓ (pcap) | ✓ (DSSS from IQ) | ✓ | tshark 4.2 / opendroneid-core-c |
| Remote ID over Bluetooth | (cargo test, real sniffer capture) | — | ✓ | opendroneid-core-c / Mattbusel remoteid |
| BLE / Bluetooth Classic | ✓ (BLE) | ✓ | ✓ | tshark / libbtbb |
| Bluetooth 5 (`ble5`) | — (sniffer capture only) | ✓ | ✓ | tshark 4.2.2 |
| Drone RF fingerprinting | (RFUAV via `XNG_CORPUS`; 3 real bursts in cargo test) | ✓ | — | none run (RFUAV models not run) |
| Encrypted drone links | (Tampere set via `XNG_CORPUS`) | ✓ | — | energy baseline written here |
| Analog FPV detection / analog video | (one off-air NTSC clip, fetched) | ✓ | — | models of the documented methods |
| ADS-L / FANET | — | ✓ | ✓ | independent Python encoders (spec) |
| VDES | — | ✓ | ✓ | spec (facts) |

Sensitivity targets, where measured: ADS-B ahead of readsb (185 vs 171 unique, at equal quiet-RF CPU); AIS ≥
AIS-catcher (87 vs its default model's 80, the same 87 as its model 2 in 60 % of its CPU); HFDL ahead of dumphfdl 1.7.0 on 21931 kHz (38 vs 37 frames, 198 vs 184 summed over the noise sweep) and on 6661 kHz (19 vs 18); VDL2 leads dumpvdl2 on both
vendored captures; ACARS ahead of acarsdec (18 vs 18 as recorded, 13 vs 7 with +2 dB noise); Iridium IDA
exceeds gr-iridium (+32%); Aero ahead of JAERO at every noise level on JAERO's own 600 bps and 10.5 kbps
samples; APRS ahead of Dire Wolf on the WA8LMF TNC test CD (1038 / 1026 vs 1035 / 1020 at its best
settings); airband 23 of 23 calls vs RTLSDR-Airband's 11; DJI DroneID 14 of 14 bursts vs the DroneSecurity
receiver's 8. The new sections at the end of this file carry those tables.

## Results

| mode | xng | oracle | capture | CI gate |
|---|---|---|---|---|
| ADS-B / Mode S | 185 live / 187 max | readsb 171 (167 `--no-fix`) | modes1 @2.4 MS/s | floor 335 session frames (modes1 @2 MS/s) |
| ADS-B / Mode S | 173 live / 176 max | dump1090-fa 162 | modes1 @2 MS/s | floor |
| VDL2 | 44 | dumpvdl2 41 | sigidwiki | floor 42 |
| VDL2 (2nd path) | 13 | dumpvdl2 2.6.0 12 | Opflasher 2.5 MS/s (105k slice) | floor 10 |
| HFDL | 38 | dumphfdl 1.7.0 37 | 21931 kHz sigidwiki, 127 s, 48 kS/s | floor 45 session frames |
| HFDL, six channels | 52 | dumphfdl 1.7.0 51 | same capture, 21925-21940 kHz | — |
| HFDL (2nd path) | 19 LPDUs | dumphfdl 1.7.0 18 | 6661 kHz, KuupaOrk, 24 kS/s, 15 min | floor 24 session frames |
| AIS | 87 (53 unique) | AIS-catcher v0.71 80 default (m12), 87 model 2 | 5 min, Sacramento, 96 kS/s | floor 85 |
| Iridium IDA | 758 | gr-iridium 573 | 300 s Airspy R2 | oracle tests |
| Radiosonde (RS41) | 119 | rs1729 `rs41mod` 119 (100%) | radiosonde_auto_rx 96 kS/s | floor 110 |
| NAVTEX | 2 | fldigi/YaND (real USCG msg, char-identical) | SDRplay navtex.zip 62.5 kS/s | exactly 2 |
| UAT 978 | 1142/1143 at 6 dB, 1105 at 5 dB | dump978-fa 52 at 6 dB, 7 at 5 dB | **generated**: 1143 real frames re-modulated, 8-bit, 2.083 MS/s | floor 350 of 408 at 5 dB, noise ceiling 0 |
| ACARS (POA) | 18 CRC-OK | acarsdec 3.7 18 (17 clean + 1 corrected) | Opflasher 3.0 MS/s (100k slice) | floor 17 |
| POCSAG | 3/3 messages exact | multimon-ng test suite 3/3 | multimon-ng samples 512/1200/2400 (audio) | floor 3, ceiling 3 |
| FLEX 1600/2 | 34 pages, 7 of 7 FLEX_NEXT lines (split pages joined, group calls with members) | multimon-ng FLEX_NEXT 7 lines | multimon-ng P2000 sample (audio) | floor 34 |
| EOT | 3/3 BCH-clean | PyEOT (no published counts) | PyEOT demo3eot.wav (audio) | floor 3, ceiling 3 |
| FT8 | 4374 messages (4145 live setting; 4119 with memory off) | jt9 -d 3 4110 (3838 with memory off), ft8_lib 2156 | 158 real periods, 20 m and 40 m receiver audio | floor 29 on one vendored period; 1044 on 38 corpus periods |
| FT4 | 197 (196 live setting; 188 with memory off) | jt9 -d 3 187 (187 with memory off), ft8_lib 148 | 40 real periods, 40 m receiver audio | floor 179 (corpus, each period alone) |
| WSPR | 1462 spots (1406 live setting; 1234 with memory off) | wsprd 1083, -d 1164, -d -o 4 1230 (memory off: 1083, 1163, 1161) | 102 real two-minute periods, 20 m | floor 103 on 5 corpus periods |
| Aero 600 bps P channel | 36 unique ISUs | JAERO 30 | JAERO's off-air sample, 78 s | cargo test (exact decode) |
| Aero 10.5 kbps P channel | 372 unique ISUs | JAERO 366 | JAERO's off-air sample, 240 s | cargo test (exact decode) |
| Aero C-band 1200 bps bursts | 2 of 2 recordings, every CRC good | JAERO (not run) | JAERO's two burst samples | cargo test (exact decode) |
| APRS | 1038 / 1026 / 100 (tracks 1, 2, 3) | Dire Wolf 1.7 best settings 1035 / 1020 / 100 (default 1005 / 982 / 100); multimon-ng 958 / 533 / 100 | WA8LMF TNC Test CD v2 (audio, xng-corpus) | — |
| Radiosonde, other types | at or above auto_rx on every sample (table below) | radiosonde_auto_rx 99a617a | auto_rx decoder-performance samples | floors per type |
| SARSAT first gen | 1 of 1 real EPIRB; AMSA kit 114/114 | dec406 decodes it (published); AMSA fgb-decoder 114/114 | sigidwiki EPIRB; AMSA compliance kit | floor 1 |
| SARSAT second gen | 2 of 2, bit-exact with dec406 | dec406 2/2 (published) | F4MLV bursts | floor 2 |
| DSC VHF channel 70 | 5 of 5, ECC good | vhf-dsc 5/5 (published) | 5 real off-air calls | floor 5, ceiling 5 |
| DME | ident CNR, 919 pairs/s | independent peak count 919/s | Colmenar VOR-DME, Estévez (CC BY) | ident, 950-1100 pp/s gate |
| VOR | KLO 118.9°/119.6°, ARL 115.1°-115.3° | voracious ~119° / ~115° | voracious off-air fixtures rebuilt as IQ | radial within 2°, idents |
| ILS localizer | DDM +0.129 | 0.128 from the envelope's own tones | voracious off-air fixture, 110.70 MHz | DDM within 0.010 |
| ATCS | 30 frames, both CRCs good (15 outbound base frames) | — (no open decoder to run) | two sigidwiki recordings and three ATCS Monitor site samples (xng-corpus) | floors 4, 2, 6, 15, 2 |
| LoRa PHY | 14 of 14 frames, payloads match | dataset ground truth | EPFL LoRaIQ slice (SF7/125 k, SF10/250 k) | — |
| DJI DroneID | 14 of 14 bursts | DroneSecurity receiver 8 of 14 | RUB-SysSec Mini 2 + Mavic Air 2 captures | corpus test (skips without `XNG_CORPUS`) |
| Remote ID Wi-Fi beacon | 42 of 42 beacons; 3,383 across 7 captures, 0 field differences | tshark 4.2 (identical) | Open Drone ID samples + synthetic captures | floor 42 |
| Remote ID Wi-Fi NAN | 21 of 21 | opendroneid-core-c 21; tshark field-identical | Open Drone ID sample (ESP32) | cargo test |
| Remote ID Bluetooth | 244 of 244 frames, same accept/reject | opendroneid-core-c; Mattbusel/remoteid 225/225 | Open Drone ID long-range sniffer sample | cargo test |
| BLE advertising | 3 of 3 packets | tshark agrees on all 51 written packets | BTLE project off-air sample | floor 3 |
| Drone RF fingerprinting | 42 of 45 held-out, 42 of 45 validation | none run | RFUAV, 37 devices at 100 MS/s | corpus bench |
| Encrypted drone links | 15 of 19 recordings named | energy baseline alarms on 11 | Tampere University chamber set | corpus test |
| Airband voice | 23/23 calls, 98% of airtime | RTLSDR-Airband 7.0.1 11/23, 54% | SDRangel airband.zip, London, 3 MS/s | floor 15 / ceiling 18 / quiet 0 (1 MS/s cut) |

## ADS-B / Mode S

Capture: `modes1.bin`, the canonical dump1090 test capture
(antirez/dump1090 testfiles; 2.0 MS/s UC8, ~0.18 s, dense traffic). xng
decodes it natively at 2 MS/s; the oracles get it resampled to their
preferred rate (2.4 MS/s SC16).

Approach (rewritten 2026-12-08, PR feature/adsb-cpu): a cheap screen picks
candidates, and only candidates get the expensive timing passes.

- Noise floor: 5th percentile of 32-sample power-chunk means (÷0.728 bias,
  0.25 s EMA). A plain mean is inflated 7-30× on busy captures and hid weak
  frames; the old 1.2× mean gate let about a third of noise samples through
  on every pass, which is where the CPU went.
- Screen: pulse energy minus half the quiet-slot energy over the four
  preamble pulses, from box-filter rows at 2 phases, in vectorised 4096-
  sample strips. Candidates are local peaks (radius 3) at ≥ 3× noise.
- Per peak: each timing pass (8 at live, 16 at max for 2.4 MS/s; integer,
  lerp or fractional grids by rate) is tried once at the sample nearest the
  peak, gated on stat ≥ 3× noise and pulse/quiet contrast (one damaged
  slot allowed). Looks are tried strongest first.
- Bits: power at half-bit centres in the held-sample frame; early reject
  when the DF can't be accepted (overlay DFs need a known ICAO); damaged
  preambles need mean bit confidence ≥ 0.5.
- Soft repair: DF17/18 with a CRC error that isn't a single-bit fix try
  pairs of flips among the 12 least confident bits (syndrome table, never
  changing the DF).
- Overlap: inside a decoded frame a new candidate needs 2× that frame's
  screen value.
- CRC-24 is table driven.

xng now decodes all but about 6 of readsb's frames (snipped or garbled
preambles in the dump1090 test file) and about 20 readsb doesn't.

Synthetic SNR sweep (400 DF17 frames per file, scipy AWGN, 2.4 MS/s;
`syn_score.sh`): 8 dB xng 28 live / 31 max vs readsb 2; 10 dB 326 / 336 vs
readsb 90; 0 false frames at every level.

Standing falsifications (do not retry without a stronger prior):
- In-frame collision rescanning pollutes the ICAO cache: false
  mid-frame DF11/DF17-shaped candidates fill the cache and evict real
  aircraft (−7 unique). No cache-clock policy fixes this; a cache large
  enough to be pollution-proof would weaken the overlay-DF trust model.
- Two-bit syndrome-pair repair for DF17 over all bit pairs
  (known-ICAO-gated) gains zero frames and halves max-effort throughput.
  The soft repair above is different: only the 12 least confident bits,
  so 66 pairs, and it does gain frames.
- Restricting the timing passes to the screen's best phase loses frames:
  try every pass near the peak instead.
- Replacing the on-grid stream with an interpolated one loses frames
  (the midpoint samples blur pulse/quiet contrast): the phases must be
  scanned independently and unioned, never substituted.

Reproduce:

```
xng decode modes1.cu8 -f cu8 -m adsb -r 2000000 -c 1090000000 --channels 1090
readsb --ifile modes1_24m.sc16 --iformat SC16 --no-fix --raw
dump1090 --ifile modes1_24m.sc16 --iformat SC16 --no-fix --raw
```

## VDL2

Capture: the sigidwiki off-air VDL2 capture. CI floor 42.

Approach: D8PSK burst demod. Differential correlation against the
16-symbol unique word gives the per-symbol carrier rotation; symbol-
spaced differential phase maps to the nearest π/4 multiple and inverse
Gray triplet, with decision-directed phase-drift tracking. Single-sample
symbol decisions, no matched filter. The Annex-10 transmit pulse is full
raised-cosine (α = 0.6, already Nyquist at the symbol instants), so an
RRC RX matched filter does not belong here: cascading RRC onto a
full-RC TX pulse produces an RC^1.5 response that injects ISI and
collapses off-air decode (1 frame vs 17 in testing). Differential
detection also beats coherent/absolute D8PSK on this capture (the
oscillator has phase wander that differential cancels).

The long-standing 19/41 gap was an MSB-vs-LSB Reed-Solomon symbol-
assembly bug (the RS code operates on octets in HDLC LSB-first wire
order; MSB packing makes the RS reject perfect codewords). It was found
via octet-level oracle ground truth from dumpvdl2's debug output; see
docs/notes/VDL2.md.

Residual gap: none on this capture (xng leads 44 vs 41). The remaining
RS failures on accepted bursts are soft-decision territory (per-symbol
confidence into RS erasure marking).

Second real-RF path (BENCH-2): the Opflasher off-air capture
(`discord-opflasher-vdl1.cf32`, complex float32, **2.5 MS/s**, 144 s,
single VDL2 channel at the capture center) — real **Air New Zealand**
traffic (reg ZK-NNB, flight NZ0142, **ADS-C over VDL2** + AVLC). Downconverted
to 105 kS/s and vendored as `bench/data/vdl2_opflasher_105k.cs16` (release
asset). Head-to-head on that fixture: **xng 13 vs dumpvdl2 2.6.0 12** (same
ZK-NNB / C8274F→2138B7 traffic) — xng leads by one, confirming the parity
generalizes across a second antenna/RF path. CI floor 10 (`vdl2_offair2`).

Multi-channel VDL2 from a wide capture (v0.36.0, PR 225): the channelizer
passband for VDL2 was narrowed from 10.5 kHz to 7.5 kHz. On a 5 minute
Airspy R2 recording at 10 MS/s the same file went from **166 to 190 VDL2
frames**, and the synthetic sweep shows about 1 dB better sensitivity (66%
to 96% decoded at 19 dB). This is xng against its own previous build, not a
head-to-head, and it applies only when VDL2 shares a wide capture. The
single-channel path and both bench fixtures above are unchanged.

## HFDL

2026-12-13: the 21931 kHz floor went from 52 to 45 session frames with no
decode lost. A logon confirm is 8 octets; the parser took 5, so the three
unused octets after the assigned ID were counted as a second frame
(`unnumbered-data`) for each of the capture's 9 logon confirms. The capture
now gives 45 session frames (54 before), the same 38 dumphfdl-comparable
messages, and all 37 of dumphfdl 1.7.0's.

Capture: the 21931 kHz sigidwiki capture. CI floor 45 session frames (52 before 2026-12-13)
(the run gives 45, 54 before that date).

Head to head (2026-12-08, PR 341, dumphfdl 1.7.0, 4 vCPU x86). Frames
are squitters plus LPDUs, CRC-good, one count per LPDU. Noise rows add
white noise raising the floor by N dB:

| noise added | dumphfdl 1.7.0 | xng 0.35.8 | xng now |
|---|---|---|---|
| none | 37 | 36 | 38 |
| +3 dB | 35 | 32 | 36 |
| +6 dB | 29 | 29 | 34 |
| +9 dB | 30 | 27 | 32 |
| +12 dB | 27 | 26 | 29 |
| +15 dB | 26 | 23 | 29 |
| sum | 184 | 173 | 198 |
| CPU (clean) | 0.29-0.40 s | 0.96-1.18 s | 0.16-0.22 s |

Six channels (21925-21940 kHz) from the same capture: xng 52 frames in
1.24 s, dumphfdl 51 in 1.36 s. What changed (repetition gate ahead of the
A correlator, peak search, coarse A1+A2 timing/carrier search, a
selectivity filter after the DDC, Euclidean soft decisions) is in
[HFDL.md](HFDL.md). The approach and the residual-gap paragraphs below
describe the demod before that work and are kept for history.

Approach: burst demod with a T/2-spaced 15-tap LMS feed-forward
equalizer trained on the known T training segments, plus decision-
directed carrier tracking. Hunt is differential correlation against the
127-chip A sequence (CFO-immune); A1→A2 coherent phases refine the
carrier and resolve the global π ambiguity; M1 is matched against its 8
cyclic shifts to learn the rate/slot setting. When every PDU CRC in a
detected burst fails, the demod re-runs at small timing (±0.5/±1 sample)
and carrier (±2/±5 Hz) offsets with the PDU header CRC arbitrating (only
on failed bursts). Parser policy: no CRC-valid LPDU is ever silently
dropped (unparsable HFNPDUs emit an envelope event).

Residual gap: 1 frame vs dumphfdl. The frame-exact diff shows the data
LPDUs match the oracle one-for-one; the misses are the weakest bursts
(4.0-5.0 dB SNR at 300 bps), a sensitivity tail, not a convention bug.

Second real-RF path (2026-12-09): KuupaOrk's 6661 kHz capture (24 kS/s
cs16, 15 min, ground station 4 frequency, aircraft downlinks only, all
300 bps at 2-5 dB). dumphfdl 1.7.0 decodes 18 LPDUs over the whole file.
xng decoded 15: several bursts matched the preamble cleanly (M1 and T
coherent metrics 0.5-0.8) yet their embedded-T EVM was ~0.5 dB and every
CRC failed, i.e. the 7-tap / mu 0.10 equalizer and the 0.08 / 0.002
decision-directed carrier loop were tracking noise. Retuned to 5 taps,
mu 0.06, loop gains 0.04 / 0.0005 (a plateau: 0.02-0.04 and
0.0002-0.0005 decode the same on both captures): **19 LPDUs vs
dumphfdl's 18**, the 21931 kHz capture unchanged (26 bursts, 54 session
frames), and the synthetic 1200 bps sweep at -5.8 dB goes from 1/40 to
15/40. Frame-exact diff: dumphfdl alone gets UAL844 (performance data);
xng alone gets AMX026 (performance data) and the UAL158 logon resume.
Decoding 8 s slices with dumphfdl turns up three more (LPE248, ACA86, a
B-LXN ACARS) that neither decoder gets on the whole file, so 23 LPDUs are
known on it. xng's hunt never locks on the UAL844 and LPE248 bursts; the
B-LXN and ACA86 bursts lock but fail CRC, as do seven bursts at
50-872 s that dumphfdl gets nothing from either. Next levers: hunt
sensitivity for the two unlocked bursts, and soft-decision work on the
locked failures (embedded-T EVM ~0.8-1.1 dB on them).

Standing falsifications: wider ±2/±3-sample retry shifts gain nothing;
lowering the A1 detection threshold 0.4 → 0.32 is catastrophic (false A1
anchors consume real bursts, dropping to 19 events).

## AIS

Capture: 5 min at 162.000 MHz (Airspy Mini + VHF whip, Sacramento;
inland, so mostly weak distant base stations: 3669712 and 3669146 sending
type 4 every 10 s and type 20 every 20 s on both channels), stored as
96 kS/s cs16 (`bench/data/ais_96k.cs16`). CI fixture floor.

Result (2026-12-09, x86 4 vCPU, `xng decode ... --json`, messages counted
from the printed NMEA, CPU = user + sys, best of 5 runs taken in turn on
the same machine): **87 messages (53 unique payloads) in 1.18 s of CPU**
at max effort (the file default; 0.94 s at live effort). AIS-catcher
v0.71 (dd40d59) on the same file: model 2 87 messages, the same set as
xng's, in 1.96 s; default model 12 80 messages (50 unique), all of them
also in xng's 87, in 2.04 s. So xng decodes the five minutes in 60 % of
the CPU AIS-catcher model 2 needs, for the same messages. The day
before, xng took 3.59 s on this machine (34.2 billion instructions under
callgrind, now 12.3); xng 0.35.8 printed 61 (48 unique) and spent 28 s
(live) to 53 s (max). No false frames on the fixture, on 120 s of the
sonde capture or on 20 s of quiet 1090 RF decoded as AIS.

Where the 3.59 s went, and what changed (2026-12-09): a third of it was
the coherent path hunting its template wherever 16 bits of noise held 3×
the floor, a fifth the discriminator's arctangent on every sample, a
fifth the local-phase lanes. All three were mostly working on squelch
openings that cannot hold a frame: of the 4 250 openings in the five
minutes, 3 600 lasted under 100 bits (a noise bump plus the 48-bit hang),
and they were two thirds of the open time. The shortest AIS frame is 200
bits on the air, so the squelch now looks ahead: the lanes run 200 bits
behind the input and only inside openings that have lasted that long,
the coherent path hunts only inside those (from 16 bits before, the
squelch needs a few bits to open) and the discriminator only runs while
the squelch is open. The coherent decode also makes its carrier and
timing estimate once per anchor instead of once per hypothesis (60 per
anchor), with the branch waveforms as a table instead of a sine and
cosine per sample.

Three paths run per channel:

1. **Local-phase demod** (`localphase.rs`, the main path). GMSK with
   h = 0.5 is offset-QPSK with near-half-sine pulses at the bit instants
   (MSK ≡ OQPSK; Laurent's main pulse), so rotating the k-th bit sample by
   −k·π/2 leaves a BPSK sequence `±A·e^{jθ}`. θ comes from the
   magnitude-normalised squares of the 9 bit samples around each bit (no
   preamble, no loop to converge, and it follows the phase wander real
   transmitters show over a burst); the BPSK sign is the parity of the
   levels so far, so the NRZI data bit is `b_k == b_{k−2}`. Each of the 5
   sample phases is its own lane (no timing recovery), and a 17-step
   carrier-offset grid (±1200 Hz, 150 Hz steps) gives 85 lanes, each with
   its own HDLC deframer. Lanes only run inside squelch openings (8-bit
   power ≥ 3.5× floor, 48-bit hang) that last at least 200 bits, the
   shortest frame (they run 200 bits behind the input to know), so an
   idle channel costs only the power bookkeeping. 85 lanes find random FCS-16 passes in noise (two in
   5 min here, one with message type 41), so a frame must carry ≥ 3× the
   noise floor over its own span (real frames: ≥ 5.2×, noise passes:
   ≤ 2.3×) and a message type 1-27.
2. **Discriminator demod** (the old streaming path): nearly free now that
   it only runs while the squelch is open, and its DC tracker follows
   strong bursts beyond the offset grid.
3. **Coherent MLSE** (`coherent.rs`): the weak-signal path for AWGN-like
   bursts, ~1.5 dB below the local-phase demod at the low end of the
   sweep. It now skips anchors inside bursts another path decoded (it
   cancels them once, so a colliding burst still gets a pass, and their
   MMSIs count as confirmed), hunts only inside the squelch openings the
   lanes run in and where 16 bits hold ≥ 3× the floor, decodes only
   anchors whose next 64 bits hold ≥ 3× the floor (after a cancellation
   too), and memoizes template metrics across overlapping hunts. A hunt
   picks the highest template peak of its 64-bit span; when that anchor
   does not decode, the best earlier peak over the threshold gets a
   turn, because a stretch of a burst's own data can match the template
   better than its noisy training sequence does (this was hidden while
   hunts started at random places in the noise before a burst, and it
   is where the sweep's extra decodes at max effort come from).

What was wrong before: the discriminator's DC tracker is pulled by the
data inside a burst, so weak bursts arrived with a residual offset the
slicer could not take; the coherent path's noise floor was seeded at 1e-6
and only learned from bits under twice the floor, so on real channel
noise it never closed and hunted (and rescue-decoded false anchors)
everywhere: that was the 53 s. The quantile noise floor (`NoiseFloor`,
30th percentile of per-bit power, ≈ 0.45× the mean on this channel
filter) now serves both paths. On the output side, the runtime's
cross-channel dedup dropped the channel B copy of every base-station
message and, with its 2.5 s wall-clock window, repeats inside ~15 s of a
file decoded at 6x real time; AIS now skips it (the decoder dedups each
burst within its channel by sample time).

Synthetic sweep (`cargo run --release -p xng-mode-ais --example sweep`,
90 bursts per point, random offset ±1000 Hz, timing and phase, AWGN at
96 kS/s through the DDC; SNR = signal over noise in 9.6 kHz):

| SNR dB | 4 | 5 | 6 | 7 | 8 | 10 |
|---|---|---|---|---|---|---|
| xng 0.35.8 | 6 | 9 | 27 | 50 | 59 | 72 |
| this change | 6 | 9 | 34 | 63 | 81 | 89 |

The 2026-12-09 CPU work against the day before, 400 bursts per point
(`TRIALS=400`; `AIS_LIVE=1` for live effort):

| SNR dB | 4 | 5 | 6 | 7 | 8 | 10 | sum |
|---|---|---|---|---|---|---|---|
| max, before | 3 | 42 | 137 | 258 | 362 | 399 | 1201 |
| max, after | 3 | 44 | 141 | 260 | 366 | 398 | 1212 |
| live, before | 2 | 33 | 109 | 219 | 350 | 397 | 1110 |
| live, after | 2 | 33 | 110 | 219 | 350 | 397 | 1111 |

Standing falsifications: a discriminator with five parallel timing lanes
gets 8 of the 79 located bursts (the offset, not the timing, is what
fails); a 4th-power or discriminator AFC instead of the offset grid lost
20-50 of them; a decision-directed phase refinement and wider matched
filters (5 and 7 taps) gave nothing over the squared-sample estimate and
the 3-tap box. Soft-bit list repair is still out: it forged MMSIs under
FCS-16 (below), and nothing here repairs bits.

The earlier MLSE notes still hold for the coherent path: the wide
hypothesis fan-out makes random FCS-16 passes a real rate, so
rescue-decoded frames require a sane message type (1-27) and a confirmed
source MMSI (already seen, or a second held frame from the same MMSI).
A max-log soft-output trellis with a Chase-style search flipping the K
least-reliable bits recovered none of the genuine misses and instead
forged a valid-FCS frame from a foreign MMSI; it even subverted the
two-sighting MMSI guard. FCS-16 is too weak to gate a search that large.

Reproduce:

```
xng decode bench/data/ais_96k.cs16 -f cs16 -m ais -r 96000 -c 162000000 --channels 161.975,162.025 --json
AIS-catcher -r CS16 bench/data/ais_96k.cs16 -s 96000 -n            # -m 2 for model 2
```

## Iridium

Capture: a 300 s off-air capture (Airspy R2, 1622 MHz, 10 MS/s, KSMF).
xng decodes 758 CRC-OK IDA frames vs gr-iridium's 573 (iridium-extractor
+ iridium-parser.py on the same file; total IDA 1577 vs 1214, ~48% pass-
rate on both, 587 distinct-content). The whole gap was IDA-frame
production, not CRC quality: a gr-style FFT detector, squared-FFT fine
CFO, multi-frame-per-burst decode, and a gr peak-relative end-of-frame
rule (trim only after 3 consecutive symbols below peak/8, instead of
breaking on the first payload symbol below an absolute noise×4 threshold
that was truncating weak frames early).

Not CI-count-gated (the capture is 11 GB, too large to vendor); fenced
instead by bit-exact and field-exact oracle tests. Full campaign in
[IRIDIUM.md](IRIDIUM.md). STD-C and Aero are oracle-validated field-exact
with no count-style comparison yet.

## Radiosonde (RS41)

Capture: `radiosonde_auto_rx` decoder-performance sample `rs41_96k_float.bin`
(serial N3920808, Adelaide AU, 2019), 96 kS/s cf32, 120 s (`bench/data/sonde_96k.cf32`,
release asset). xng `-m sonde` decodes **119 frames / 119 CRC-OK**; the rs1729/RS
`rs41mod` reference (built from source) decodes **119** on the same file —
**exact parity**, serial + GPS frame-by-frame identical (sub-meter). CI floor 110.
First real off-air IQ for this mode (was synthetic + byte-oracle only).

### Weak signal (RS41)

Same capture with calibrated white noise added at falling Eb/N0, the method
of radiosonde_auto_rx's `auto_rx/test/generate_lowsnr.py` (variance of the
samples above -20 dB, noise variance = var · fs / (baud · Eb/N0), normalized
to peak 1). auto_rx was measured, not quoted: its current RS41 chain
(`fsk_demod --cs16 -b -10000 -u 10000 -s --nsym=300 -p 5 --mask 5000 2 48000
4800` into `rs41mod --ecc --ptu --crc --softin -i`, built from a
radiosonde_auto_rx checkout) ran on the very same noisy files at 48 kS/s.
Frames of 119, 3 noise seeds per point (`bench/sonde-weak.sh`, 2026-12-02):

| Eb/N0 (dB) | 6.0 | 6.5 | 7.0 | 7.5 | 8.5 | 9.0 | 9.5 | 10.0 |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| xng | 0.3 | 68.7 | 113.7 | 119 | 119 | 119 | 119 | 119 |
| auto_rx | 0 | 0 | 0 | 0 | 2.3 | 42.7 | 105.7 | 117.0 |

50% frame loss: **xng 6.45 dB, auto_rx 9.1 dB, old xng (hard decisions)
13.05 dB**. With the signal 3 kHz off center: xng 6.7 dB, auto_rx 9.1 dB.
Stage gains (xng with each stage off): demodulator alone 6.85 dB, erasure
retries 0.05 dB, hints from earlier frames 0.4 dB. CI gates 7.0 dB (seed 1:
113 frames, floor 105). Details in [SONDE.md](SONDE.md).

## NAVTEX

Capture: SDRplay's official `navtex.zip` IQ demo (`bench/data/navtex_62500.cs16`,
release asset), 62.5 kS/s cs16, center 516 kHz, NAVTEX at 518 kHz. xng `-m navtex`
decodes the real US Coast Guard message **character-identical** to the
fldigi-derived CCIR-476/FEC-B oracle (and the YaND output in the bundled
screenshot). This exercises the narrow-passband DDC fix — at 62.5 kS/s the old
final-stage filter buried the ±85 Hz FSK (0 frames). The recording
holds two messages, EA13 and the start of EA26; both are reported, once each. (Until
December 2026 the count was 29: EA13 again each time it grew, and never EA26.) CI
gates exactly 2, and EA13's text.

## Airband voice (AM)

Capture: SDRangel's public `airband.zip` IQ sample (sdrangel.org/iq-files,
no license stated), 45.5 s of London-area airband recorded 2021-12-16
14:38:30 UTC, 3 MS/s s16 WAV centered 119.5 MHz (`auxi` chunk), so
118.2-120.75 MHz is usable. Seven channels carry traffic (118.500, 118.700,
118.825, 118.955, 120.400, 120.525, 120.625; 118.955 is an offset carrier,
+5 kHz off the 118.950 slot). Saved in xng-corpus `iq/airband/`.

**Reference.** There is no decoder oracle for voice, so the reference is the
carrier itself: for each channel the strongest ~92 Hz FFT bin within ±1.2 kHz
of the channel against the median of guard bins 5.5-6.5 kHz out, every 10 ms,
median-smoothed over 90 ms, on above 12 dB and off below 9.5 dB, gaps under
150 ms merged, calls under 300 ms dropped. That finds 20 calls; three fainter
carriers (118.700 at 0-0.9 s and 6.0-9.0 s, 500 Hz low; 120.625 at 22.8-24.85 s)
were added by eye from an 11.7 Hz spectrogram, for 23 calls and 83 s of
airtime. 13 are strong (carrier 25 dB or more over the bin noise). A call is
found when the detector's transmissions cover at least half of it. Four empty
channels (118.400, 119.100, 120.200, 120.700) count every open as false.

**Results** (same 11 channels, defaults, the cu8 copy of the file for both):

| | calls found | strong found | airtime covered | false opens |
|---|---|---|---|---|
| xng before this work | 8 / 23 | 8 / 13 | 37% | 0 |
| RTLSDR-Airband 7.0.1 (file input) | 11 / 23 | 11 / 13 | 54% | 0 |
| xng with the carrier squelch | **23 / 23** | **13 / 13** | **98%** | 0 |

Weaker signals: the same cu8 file with white noise added (fixed seed,
iq/airband/tools/add_noise.py in xng-corpus) so the noise floor rises 6 and
12 dB:

| noise floor | xng calls (strong) | xng airtime | xng without carrier squelch | RTLSDR-Airband calls (strong) | RTLSDR-Airband airtime |
|---|---|---|---|---|---|
| as recorded | 23 (13) | 98% | 11 (11) | 11 (11) | 54% |
| +6 dB | 19 (13) | 91% | 7 (7) | 8 (7) | 24% |
| +12 dB | 14 (13) | 72% | 7 (7) | 7 (7) | 26% |

RTLSDR-Airband was run on the MacBook Pro (`type = "file"`, which reads cu8
only, `speedup_factor = 1`); its timing comes from its file names (1 s
resolution, fitted to the strong calls), so only detection and coverage are
compared. It missed every weak call, the call on the air when the file
starts on 118.825, and split the 14 s weak call on 120.625 into five files.
CPU: xng 1.7 s user on 4 x86 vCPUs for 11 channels (0.04x real time), up from
1.3 s before the carrier detector; RTLSDR-Airband 2.6 s on an M2 Max.

What changed in xng (see `docs/notes/AIRBAND.md`):

- the **carrier squelch** (`crates/xng-mode-airband/src/carrier.rs`): a
  steady line in a 31 Hz FFT bin opens the squelch even when the 8 kHz
  channel power is under the threshold (11 of the misses);
- calls still open at the **end of a recording** are closed and reported (4);
- the call already on the air at start opens from its carrier (2);
- a **reply inside the hang time** from another transmitter (another carrier
  offset) is split into its own transmission.

CI gate: `bench/data/airband_1m_118750.cu8` (release asset), the same
recording cut to 1 MS/s cu8 at 118.75 MHz, channels 118.500/118.700/118.825/
118.955 hold 15 reference calls: xng opens 16 transmissions (floor 15,
ceiling 18; one faint call is heard in two parts), xng without the carrier
squelch 6, RTLSDR-Airband 6 of the 15 on the full file. 118.400/118.600/
119.050/119.150 must open nothing (`airband_quiet_max` 0).

## UAT (978 MHz)

No antenna recording of UAT is public (the canonical dump978 dataset is
decoded frames, not IQ), so the head-to-head is on a **generated signal**:
the 1143 real frames of dump978's `sample-data.txt.gz` re-modulated by
`crates/xng-mode-uat/examples/uat_synth.rs` (random modulation index,
carrier offset and timing per burst, only a two-bit power ramp ahead of
the sync word, white noise, 8-bit
samples at 2.083334 MS/s). `bench/uat-compare.sh` builds dump978-fa at a
pinned commit and runs both on the same file. Correct frames of 1143, two
seeds; SNR is burst power over noise power in the sample band:

| SNR | xng | dump978-fa |
|---|---|---|
| 12 dB and up | 1143, 1143 | 1141, 1141 |
| 9 dB | 1143, 1143 | 1118, 1117 |
| 8 dB | 1143, 1143 | 743, 733 |
| 7 dB | 1143, 1143 | 219, 223 |
| 6 dB | 1142, 1142 | 52, 48 |
| 5 dB | 1105, 1101 | 7, 5 |
| 4 dB | 919, 916 | 0, 0 |
| 3 dB | 242, 252 | 0, 0 |

No false frame from either decoder, including on noise alone, and none
from xng in a further 27,000 bursts at 2 to 5 dB. That is about 4 dB of
sensitivity (half the frames at 3.5 dB against 7.7 dB). The demod before
this change decoded 447 of the 1143 at 30 dB: it needed a lead-in before
the sync word that real bursts do not have.

Limits of the claim: real frames, identical input bytes for both decoders,
but a modelled channel. It has not been repeated on an antenna recording
(`bench/uat-compare.sh FILE.cu8` does that when one exists). An earlier
build decoded 879 CRC-OK frames from a live 50 s capture that was not kept.

FIS-B: every one of the 720 NEXRAD blocks dump978's legacy
`extract_nexrad` prints for the sample is in xng's output, which has 1342
(the extractor reads the empty-block bitmap one octet short); dump978-fa itself no longer decodes FIS-B contents
(the legacy tools were removed upstream). Details in
[UAT.md](UAT.md).

CI gate: 408 generated bursts at 5 dB, floor 350 (`uat_synth_5db`, xng
379); the same run 40 dB under the noise must decode nothing
(`uat_noise_max`).

## ACARS (POA)

Capture: a real off-air VHF ACARS capture contributed by **Opflasher**
(Airframes Discord) — `discord-opflasher-acars1.cf32`, complex float32,
**3.0 MS/s**, 120 s, quiet/sparse. A single active POA channel (≈ 50 kHz off
the capture center) carries one aircraft's maintenance download — real **Korean
Air** traffic, reg **HL8537**, flight **KE0402** (Sydney YSSY → Seoul RKSI,
17 Jun 2026), H1 `#CFB`/`#DFB` ARINC-622/Boeing maintenance + `5V`.

For CI the channel is downconverted to baseband and decimated 3.0 MS/s → 100 kS/s
(polyphase, gentle anti-alias so xng's own DDC does the final channelization),
vendored as `bench/data/acars_100k.cs16` (release asset). xng decodes **16
CRC-OK** on the slice (≥ the 15 on the full-rate file). CI floor 13, gated on
CRC-OK frames (ACARS also emits bad-CRC frames, which are noise-dependent).

Fair head-to-head on the same capture, each decoder fed its native input —
acarsdec gets a **channel-limited** 12.5 kHz AM WAV (the complex baseband
resampled to 12.5 kHz *then* envelope-detected; detecting the wideband envelope
first gives acarsdec garbage): **xng 16 CRC-OK vs acarsdec 3.7 17 clean** —
comparable, acarsdec ahead by one weak frame, both decoding the same HL8537 H1
maintenance blocks (sublabels C36I–M / D57A–C). This is xng's first real-RF
ACARS gate (previously ACARS was loopback + field-exact only — the long-deferred
ACARS-4.3). *(An earlier draft reported "xng 13 vs acarsdec 9"; that undercounted
acarsdec because its WAV was the full-band envelope, not the channel — corrected.)*

**2026-12-08, coherent demod:** xng **18 CRC-OK, all clean** (acarsdec 3.7: 17
clean + 1 corrected; xng 0.35.8 had 16 + 1 bad). With complex noise added to
the IQ (carrier-to-noise of the bursts in the 100 kHz capture; acarsdec fed the
12.5 kHz AM WAV made from the same noisy IQ), CRC-OK frames:

| added noise | new xng | xng 0.35.8 | acarsdec 3.7 |
|---|---|---|---|
| none | 18 | 16 | 18 |
| 6 dB | 17 | 7 | 14 |
| 4 dB | 17 | 6 | 12 |
| 2 dB | 13 | 4 | 7 |
| 0 dB | 9 | 1 | 3 |
| −2 dB | 4 | 0 | 1 |

CPU for the 120 s slice: 0.25 s vs 0.21 s before (min of 5, 1 channel incl.
DDC); the coherent AM stage runs on every sample, idle or not.

Reproduce:

```
xng decode bench/data/acars_100k.cs16 -f cs16 -m acars -r 100000 -c 131500000 --channels 131.500
acarsdec -f acars_12k5.wav -o1     # channel-limited 12.5 kHz mono AM WAV (resample complex, then abs)
```

## Inmarsat Aero vs JAERO

JAERO's own off-air samples, both decoders on the same files (PR 339;
`bench/aero-jaero/` builds JAERO's demodulators and AeroL headless). The
metric is unique reassembled ISU user-data units, because JAERO merges
multi-block ACARS and xng emits each block. Noise is the recording × 0.25
plus white noise of σ (s16 units), summed over fixed seeds.

600 bps (78 s, 3 seeds, max 36):

| σ | xng 0.35.8 | xng now | JAERO |
|---|---|---|---|
| 0 | 36 | 36 | 30 |
| 3000 | 24 | 32 | 28 |
| 3500 | 5 | 32 | 26 |
| 4000 | 0 | 33 | 22 |
| 4500 | 0 | 25 | 8 |
| 5000 | 0 | 11 | 0 |

10.5 kbps (240 s, 2 seeds, max 372):

| σ | xng 0.35.8 | xng now | JAERO |
|---|---|---|---|
| 0 | 372 | 372 | 366 |
| 1500 | 356 | 370 | 364 |
| 2000 | 165 | 368 | 328 |
| 2500 | 35 | 220 | 0 |
| 3000 | 0 | 12 | 0 |

About 3.5 dB more sensitive than before at 600 bps and about 2.3 dB at
10.5k. Decode CPU on the clean files (user seconds): 600 bps 1.46 vs
JAERO 3.87; 10.5k 5.45 vs 10.68. xng runs all three rates per channel,
JAERO one. Not measured off-air: 1200 bps continuous (no recording).

C-band bursts (PR 359): JAERO's two 1200 bps burst recordings decode
completely (every header and SU CRC good); with noise added, 6/6 up to
σ 1000, 4/6 at 1500, 0/6 at 2000. JAERO was not run on them. The 10.5 kbps
burst recording (an mp3) is not decoded. See [AERO.md](AERO.md).

## APRS vs Dire Wolf

WA8LMF TNC Test CD v2 (xng-corpus `iq/aprs/`), the same files for every
decoder (PR 344, 2026-12-08; Dire Wolf 1.7 `atest`, multimon-ng 1.3.0):

| Track | xng 0.35.8 | xng now | Dire Wolf default | Dire Wolf `-P A+ -F 1` | Dire Wolf `-P A+ -F 3` | multimon-ng |
|---|---|---|---|---|---|---|
| 1, 144.39 traffic | 951 | **1038** | 1005 | 1031 | 1035 | 958 |
| 2, same traffic de-emphasized | 561 | **1026** | 982 | 1016 | 1020 | 533 |
| 3, 100 Mic-E, flat | 100 | 100 | 100 | 100 | 100 | 100 |

Dire Wolf's generated test (`gen_packets -n 100`, rising noise):

| Set | xng 0.35.8 | xng now | Dire Wolf default | Dire Wolf `-P A+ -F 3` | multimon-ng |
|---|---|---|---|---|---|
| flat | 54 | **87** | 72 | 80 | 62 |
| de-emphasized (75 us) | 55 | **84** | 71 | 79 | 56 |
| pre-emphasized | 35 | **86** | 71 | 80 | 43 |
| flat, 48 kHz | n/a | **89** | 70 | 83 | 67 |

Through the IQ path the CD gives 1035 / 1027. Every frame only xng
repaired on the CD was checked; 10 min of white noise gives 0 frames.
About 225x real time per channel (Dire Wolf `atest` about 100x). See
[APRS.md](APRS.md).

## Radiosondes, other types vs radiosonde_auto_rx

Eb/N0 where half of the clean capture's frames decode, the same noisy IQ
for both decoders (auto_rx's noise method and thresholds; lower is
better). Details in [SONDE.md](SONDE.md).

| Type | xng | auto_rx |
|---|---|---|
| RS41 | 6.45 dB | 9.1 dB |
| M10 | 7.5 dB | 8.9 dB |
| M20 | 7.3 dB | 8.6 dB |
| DFM-09 | 6.2 dB | 6.8 dB |
| LMS6-403 | 4.5 dB | 4.85 dB |
| MTS01 | 10.1 dB | about 11.0 dB |
| iMet-4 | 14.3 dB | 18.9 dB |
| iMet-54 | 6.4 dB | 8.7 dB |
| MRZ | 7.9 dB | 10.6 dB |
| LMS6-1680 | 13.3 dB | 14.3 dB |
| RS-11G (300 s) | 12.2 dB | 17.3 dB |

Frames on the clean samples: RS41 120 vs 118, RS92-SGP 120 vs 120, DFM-09
96 vs 95, LMS6-1680 122 vs 118, iMS-100 1287 vs 1079, RS-11G 1093 vs 585
(the Meisei counts are after the course and climb check of PR 360).

LMS6-1680 and RS-11G were measured on 2026-12-19 with
`bench/sonde-types-autorx.sh` (auto_rx 1.9.1, master b5f4434; 2 seeds;
LMS6-1680 whole file, RS-11G its first 300 s). Each figure is the point
where the decoder reports half of its own clean count. auto_rx's RS-11G
output counts differently: meisei100mod writes at most one JSON report a
second, only when a GPS frame and the next frame both decode without a
block error (its text output has 1344 frames with a position on the whole
file, 585 of them reported), so against xng's clean count (256 on the
excerpt) it would reach half only at 23.8 dB. Frames missing from the
decoder's own clean decode (possibly wrong): xng RS-11G up to 6.5 a point
(9% at 10 dB, under 3% from 12 dB up), auto_rx RS-11G up to 4.5 (3%),
LMS6-1680 at most 1 for xng and none for auto_rx.

RS-11G and LMS6-1680 (recordings in xng-corpus `sonde-samples-v2`):
`AUTORX=<built radiosonde_auto_rx/auto_rx> bench/sonde-types-autorx.sh
rs11g|lms6-1680 <recording>` adds the noise once (`types_sweep --write`,
resampled to auto_rx's rate), runs auto_rx's own chain on each file
(`fsk_demod` + `meisei100mod`, `mk2a1680mod`) and counts each decoder's
distinct frames; a frame the clean decode does not contain counts as
wrong. auto_rx is GPL: the script only runs it.

## SARSAT and DSC

Real recordings (PR 340). Rival numbers are their published results:
dec406 and the vhf-dsc script were not rerun.

| test | xng | rival (published) |
|---|---|---|
| Real first-gen EPIRB (sigidwiki) | 1 (National Location PLB, 1 PDF-2 bit corrected) | dec406: decodes |
| AMSA compliance kit, all fields | 114/114 | AMSA fgb-decoder: 114/114 (it is the kit) |
| First gen in noise, 180 Hz offset (SNR in 8 kHz) | 10/10 at −1 dB, 9/10 −2, 7/10 −3, 5/10 −4 | n/a |
| Second-gen (T.018) beacons | 2/2 real F4MLV bursts, bit-exact with dec406 | dec406: 2/2 |
| Second gen in noise (SNR in 153.6 kHz) | 10/10 at −14 dB, 0 at −16 | dec406: +2.5 dB at 192 kHz (~+3.5 dB at 153.6 kHz) |
| False decodes, 10 min of noise | 0 | |
| VHF DSC channel 70, 5 real off-air calls | 5/5, ECC good (audio and IQ paths) | vhf-dsc (Python): 5/5 |
| VHF DSC, empty channel 6.5 s + 60 s noise | 0 decodes | vhf-dsc: 0 |
| VHF DSC synthetic, AWGN (CNR in 25 kHz) | 20/20 down to 4 dB, 17/20 at 3 dB | n/a |

MF/HF DSC is still synthetic only. See [SARSAT.md](SARSAT.md) and
[DSC.md](DSC.md).

## Navaids (DME, VOR, ILS)

Real recordings, gated in `bench/run.sh` through
`bench/navaid/offair_check.py` (PR 363):

- DME, Colmenar (CNR) VOR-DME, Daniel Estévez's LimeSDR recording
  (CC BY 4.0): ident CNR every 30 s, channel 120X, 919 strong pairs/s, the
  same as an independent peak count. With noise added to the recording:
  7.6 / 17 / 36 / 62 / 85 / 97 / 100 % of pairs at 3 / 4 / 5 / 6 / 7 / 8 /
  10 dB, ident read at every level, within 2 points of the synthetic curve.
- VOR, voracious' off-air fixtures rebuilt as IQ: KLO 114.85 radial 118.9°
  and 119.6°, ARL 116.00 115.1° to 115.3° (voracious' own tests expect
  about 119° and about 115°).
- Localizer 110.70: DDM +0.129 (the envelope's own 90 and 150 Hz tones
  give 0.128).

The comparisons with gr-dme, OnAir, vortrack, voracious and dumpils are on
synthetic IQ only (rivals were not rebuilt for the real files): DME 97 %
of pairs at 8 dB against gr-dme 46 % and OnAir 0 %. See [DME.md](DME.md)
and [NAVAID.md](NAVAID.md).

## ATCS and LoRa

- ATCS (PR 368): two real recordings decode with the AAR S-5800 radio
  layer, ATCSspec200 4 of 4 frames and Atcssample1 2 of 2, header and
  packet CRC good. Code line controls, indications and recalls are decoded
  to bits and to changes since a control point's last indication; addresses
  split into fields with the railroad named. Not run against ATCS Monitor
  (closed source, no copy available), so there is no head-to-head. Against
  its own previous version on noisy synthetic bursts: 88 % decoded at 8 dB
  SNR (36 % before) and no loss up to 2.7 kHz of carrier error (71 % lost
  at 10 dB before). See [ATCS.md](ATCS.md).
- LoRa (PR 364): first check on real RF, a slice of the EPFL LoRaIQ
  dataset (14 frames, SF7/125 kHz and SF10/250 kHz, known payloads):
  14 of 14 with good CRC, payloads match (13 of 14 before). Meshtastic,
  MeshCore and FANET traffic itself has not been received off-air.
- FANET (PR 352): 175-frame corpus from an independent encoder over
  synthetic IQ: 100 % at −5 dB SNR, 88 % at −7.5 dB (SF7, 250 kHz).

## Drone and short-range modes

Added in v0.36.0. Each note lists its references and what was not
verified; the short version:

| mode | result | reference | not verified |
|---|---|---|---|
| `dji-droneid` | 14 of 14 off-air bursts (Mini 2 10/10, Mavic Air 2 4/4); 10/10 with noise down to −8 dB SNR | DroneSecurity receiver 7/10 and 1/4; 0 below 10 dB | Wi-Fi DroneID element is synthetic only ([DRONEID.md](DRONEID.md)) |
| `rid-wifi` (beacon) | sample captures 21/21 and 21/21; 3,383 beacons in 7 captures, 0 differences; DSSS from IQ 21/21 down to −2 dB SNR per sample | tshark 4.2 | the SDR receivers first met real signals in PR 377 (Parrot and Yuneec Wi-Fi, 558 of 858, 1627 of 1645 and 208 of 208 frames with a good check); no Remote ID beacon IQ yet ([RID-WIFI.md](RID-WIFI.md)) |
| `rid-wifi` (NAN) | 21 of 21 frames of the real sample; 57 frames field-identical to tshark | opendroneid-core-c accepts the same 21; tshark 4.2.2 | OFDM from IQ is loopback only for Remote ID ([RID_NAN.md](RID_NAN.md)) |
| `rid-bt` | 244 of 244 frames, byte-identical payloads, same accept/reject | opendroneid-core-c; Mattbusel/remoteid 225 / 188, every frame identical | Bluetooth 4 and host traces are synthetic; IQ path loopback only ([RID_BT.md](RID_BT.md)) |
| `ble`, `bt-classic` | off-air BLE 3 of 3; generated corpus 48 of 48 BLE, 75 of 75 Classic at 30 dB | tshark (51 packets agree); libbtbb reads back 17 of 17 Classic vectors | no head-to-head with another SDR receiver; no off-air Classic ([BLUETOOTH.md](BLUETOOTH.md)) |
| `ble5` | 400-packet corpus field-exact; real long-range Remote ID sniffer capture 244 of 274 packets pass as the sniffer's did, 225 drone messages; Coded S=8 100 % at −1 dB Es/N0 | tshark 4.2.2 | no real IQ demodulated ([BLE5.md](BLE5.md)) |
| `drone-rf` | RFUAV, 37 devices: 42 of 45 held-out and 42 of 45 validation recordings identified; 42 and 40 with noise as strong as the recording; 29 and 28 at 10 dB more | none run | same recording session as enrolment; RFUAV's models not run ([DRONERF.md](DRONERF.md)) |
| `drone-link` | 65 of 65 synthetic links, 0 false alarms; 15 of 19 Tampere chamber recordings named | energy baseline alarms on 11 | rules for 4 families were written from that set; ExpressLRS, Crossfire, FrSky, FlySky, Spektrum never met a recording ([DRONELINK.md](DRONELINK.md)) |
| `fpv` | weakest carrier found 10/10 at −3 dB C/N (10 MHz); 0 of 5 Wi-Fi, OFDM and bare-carrier scenes reported; one off-air NTSC clip detected as E7 | models of the documented power rules: 0 dB and 9 dB; 5 of 5 false reports each | band scanning never retuned a real radio ([FPV.md](FPV.md)) |
| `analog-video` | luma PSNR PAL 24.5 / 21.9 / 16.5 dB and NTSC 26.1 / 23.3 / 18.1 dB (clean / 12 dB / 6 dB CNR); off-air NTSC capture in color | reshape reference: PAL 22.5 / 20.5 / 12.6, NTSC 22.8 / 21.0 / 13.2 | no off-air PAL; other receivers not run ([ANALOG_VIDEO.md](ANALOG_VIDEO.md)) |
| `ads-l` | independent Python corpus (12 packets, 3 IQ captures) decodes value for value; Traffic packet 87.6 % at 10 dB Eb/N0 on the M-band | specification | no off-air recording exists ([ADSL.md](ADSL.md)) |

The four Tampere recordings `drone-link` cannot name (ordinary Wi-Fi and
Bluetooth LE) are named from their frames by `rid-wifi` and `ble` instead
(PR 377): Parrot Disco, Parrot Mambo (video and control) and the Yuneec
CGO3+ camera.

## ACARS message content (v0.36.0)

PR 270 added decoders for message bodies that were previously passed
through as text: label 16 position reports, label 32 and 17 `P,` CSV
positions (with wind, SAT and TAS), H1 `*POS` reports, MIAM v1 Ack PDUs and
label 5U weather requests. Counted on a sample of production Airframes
traffic (not a comparison against another decoder):

| body | decoded before | decoded now | of |
|---|---|---|---|
| label 16 position | 0 | 1,650 | 2,416 |
| label 32 position | 0 | 1,632 | 2,489 |
| H1 `*POS` | 0 | 316 | 331 |
| label 5U weather request | 0 | 507 | 747 |

The PR estimates roughly 90k more positions a day across the network.

## Synthetic demod validation (round 5/6)

These are **not** off-air benchmark runs and carry no real-IQ frame counts.
Each is a genuine modulate → complex-AWGN → demod noise/BER test (an
explicitly-allowed synthetic oracle, not a noiseless loopback): a waveform
is built with the crate's own `modulate`, complex Gaussian noise is added at
a controlled SNR, and the same decoder front end recovers it. They quantify
a sensitivity gain; they do not establish real-RF performance (STD-C and
Aero still lack vendorable off-air captures, see the Iridium section).

- **STD-C RRC matched filter.** The BPSK receive path now applies the
  receive-half RRC matched filter (TX RRC + RX RRC = a raised-cosine Nyquist
  pulse); it is on by default (`StdcChannelDecoder::new`), with a
  `with_matched_filter(false)` switch kept only for the test. The
  `matched_filter_recovers_at_lower_snr` test (xng-mode-stdc) sweeps the
  noise sigma into the marginal-SNR cliff and counts frames recovered with
  the matched filter ON vs OFF: ON never recovers fewer frames at any SNR
  and recovers materially more near the cliff (measured net ≈ +66/180 frames
  over the 10-trial × 6-frame × 3-sigma sweep), i.e. frame recovery at
  equal-or-lower SNR.
- **AERO-6 coherent carrier path.** A decision-directed (Costas-style)
  coherent MSK detector (`coherent::CoherentMskDemod`) is added alongside
  the existing non-coherent frequency-discriminator demod; both share the
  same front end and timing loop. It runs as a fallback for marginal bursts
  when the discriminator's packetizer fails to lock. The
  `coherent_beats_discriminator_ber_vs_snr` test (xng-mode-aero) sweeps a
  modulate → AWGN → demod BER curve and shows the coherent path is no worse
  at every point and clearly better (≥20% lower BER) at the mid-range points,
  reaching the discriminator's 8 dB error rate at ~1 dB lower SNR — recovery
  at lower SNR than the non-coherent path.

## Decode CPU (×-realtime, Apple M-series; `bench/cpu.sh`)

| mode | effort | speed |
|---|---|---|
| adsb | `live` (default for SDR) | 16.6× (before the 2026-12-08 rewrite) |
| adsb | `max` (default for files) | 5.3× (before the 2026-12-08 rewrite) |
| ais | full | 8.6× (before 2026-12-08; since 2026-12-09 ~250× on 4 vCPU x86: 300 s in 1.2 s max, 0.9 s live) |
| vdl2 | full | 85× |
| hfdl | full | 283× |

ADS-B after the rewrite (cloud x86, one core, min of 3 runs): the quiet
20 s capture takes 0.24 s live / 0.33 s max (readsb 0.26 s; before: 25 s
live, 98 s max), so ~80× real time on quiet RF. Dense traffic (modes1 ×20,
3.6 s) takes 0.80 s live / 1.4 s max vs readsb 0.15 s: busy RF is still
the gap.

Pi-class hardware runs ~5-8× slower than the bench machine: `live`
effort keeps ADS-B comfortably real-time there; AIS, after the 2026-12-08
local-phase rework, has ample headroom. ADS-B
and AIS earn their speed from cached GMSK/PPM waveform tables, a
traceback-matrix Viterbi (no O(n²) path clones), stride-2 template
hunting with low-metric span skipping, and the `--demod-effort` knob
(file decode = max, SDR commands = live).

### ACARS shared multi-channel front end

ACARS runs many narrowband channels from one wideband capture, so the
per-channel downconverter front end (not the bit demod, which is ~17×
cheaper) dominates and scales linearly with channel count. A shared front
end downconverts all channels from one pass; the default is a polyphase
channelizer whose cost is independent of channel count and channel spacing.

×-realtime on an 8-channel synthetic 2.4 MS/s capture (`bench/cpu.sh`,
32-core x86 dev box — *not* the M-series machine above, so not directly
comparable to that table), decoding the front end three ways:

| front end | 8 ch, tight cluster | 16 ch, wide span |
|---|---|---|
| per-channel DDC (old) | 3.7× | 1.9× |
| shared decimation (`SharedDdc`) | 7.7× | 2.5× |
| polyphase channelizer (`ChannelizedDdc`, default) | 27× | 18× |

The channelizer is span-independent (the shared-decimation win shrinks as
channels spread, because its coarse stage can only decimate as far as the
widest channel allows). Both front ends produce byte-identical decodes (a
`cargo test` asserts it); the choice is purely CPU. The same `xng-dsp`
front ends are intended for VDL2/AIS/Aero/STD-C next (all use the same
per-channel offset DDC today).

### Wide captures (v0.36.0)

Two changes cut the cost of running narrowband modes from a wide capture.
Both are xng against its own previous build.

- **2x channelizer bin count (PR 223).** The channelizer now picks an
  FFT-friendly bin count and no longer caps at 256 bins. The 16-channel US
  ACARS plan dropped from 32.08% to 9.37% of a core at 8 MS/s and from
  45.19% to 11.98% at 10 MS/s. Wide ACARS plans at 12.5 to 20 MS/s, which
  failed to build a channelizer before, now run.
- **Airspy R2/Mini sample conversion (PR 224).** The raw-sample conversion
  moved from libairspy into Rust (79-tap halfband) and costs about a fifth
  of what it did at 10 MS/s: 16.7% to 3.2% of a core on an i5-8500T, 7.2%
  to 1.6% on an M3 Max. Tested on an R2; the Mini uses the same path but was
  not tested.

## Live-capture authenticity: phantom frames and ICAO confirmation

Dense benchmark captures hide a defect that quiet live RF exposes: with
near-floor candidate gates and many sub-sample CRC trials, a random
112-bit Mode S candidate passes the 24-bit parity with probability 2⁻²⁴,
so a minute of pure noise yields ~140 expected false DF17s (a quiet
60 s 1090 capture produced 70 phantoms where both oracles reported ~0).
Worse, false DF11s (17 parity bits effectively checked) learn junk
ICAOs into the cache, which then validate junk address-overlaid
DF0/4/5 frames. The 0.18 s modes1 fixture expects ~0.4 phantoms, which
is why the count benchmarks never surface this.

Safeguard (load-bearing, the policy readsb uses for unreliable sources):
two-sighting ICAO confirmation. A CRC-clean DF17/18/11 whose address has
never been seen is held, not emitted; a second clean frame with the same
address confirms the aircraft, releases the held frame at its original
position, and admits the ICAO to the cache. Random phantoms never repeat
an address (P ≈ 2⁻²⁴ per pair), so they die in the pending table (capped
at 64, age-evicted). Address-overlaid frames already required a cached
ICAO, so they inherit confirmed-only trust. The staleness clock ticks on
sightings, not candidate attempts. A second sighting must be at least
16 samples from the first: the same reply decoded again on another timing
pass is not a second sighting.

Cost: zero on modes1 (a single heavily-repeated aircraft, the gate still
reads its floor). Benefit: the quiet live capture drops from 70 phantoms
to exactly 0, matching both oracles. CI fences this with a ceiling gate:
`adsb_quiet_max = 4` (measured 0 since the 2026-12-08 rewrite) on the first 20 s of the quiet capture,
so any future relaxation of the candidate gates that revives the phantoms
fails the bench job.

## FT8, FT4 and WSPR (receiver audio)

Recordings are one-period WAVs of upper-sideband receiver audio, read with
`xng decode FILE.wav -m ft8|ft4|wspr -c DIAL_MHZ`. All are real signals.
`bench/ft8-compare.sh` and `bench/wspr-compare.sh` produce the tables in
[FT8.md](FT8.md) and [WSPR.md](WSPR.md); the short form:

- FT8, 158 periods: xng 4374 distinct messages, `jt9 -d 3` 4110, ft8_lib
  2156. CPU 200 s against 399 s (xng's live setting: 4145 in 87 s). Peak
  memory 14 MiB against 70 MiB.
- FT4, 40 periods: xng 197, jt9 187, ft8_lib 148. CPU 7.4 s against
  10.0 s. Live setting: 196 in 5.8 s.
- WSPR, 102 periods: xng 1462 spots; wsprd 1083, 1164 with `-d`, 1230 with
  `-d -o 4`. CPU 265 s against 327, 988 and 1206 s. Peak memory 15 MiB
  against 22 MiB.

Two things to say whenever these are quoted. First, both sides remember
earlier periods (xng: the replies it expects from stations just heard, and
WSPR messages it has already decoded; jt9 and wsprd: their own forms of the
same), so each set was also run with that memory off on both sides, every
period decoded alone: FT8 4119 against 3838, FT4 188 against 187, WSPR 1234
against 1083, 1163 and 1161. xng is ahead on every set both ways; the
thinnest margins are FT4 with memory off (one decode in 40 periods) and one
FT8 set (435 against 432). Second, nothing here was received live: the
modes have not yet been run on a radio.

Gates: `ft8_real_20m` (a vendored MIT recording, floor 29; jt9 decodes 27
in it) runs in CI. `ft8_corpus_20m_busy`, `ft4_corpus_40m` and
`wspr_corpus_20m` run when the corpus is present; they decode each period
alone, so their counts are a little below the tables.

## Paging and EOT (receiver audio)

Recordings are FM receiver audio, so `xng decode FILE.wav -f audio` turns
them back into IQ (±3 kHz FM) and the normal channel decoders run.

- POCSAG (multimon-ng samples, originally SIGIDWIKI): each of 512 / 1200 /
  2400 bit/s gives the one message multimon-ng's tests expect, no BCH fixes.
  Before: 0 / partial / 0. Weak-signal sweep (FM ±4.5 kHz + complex noise, 5
  seeds, CNR in 12.5 kHz, whole message exact): 512 5/5 down to 1 dB, 1200
  5/5 down to 3 dB, 2400 4/5 at 6 dB, 3/5 at 5 dB, 2/5 at 4 dB. A minute of
  noise gives nothing.
- FLEX 1600 bps 2-level (multimon-ng P2000 sample): 0 → 34 pages, every
  line multimon-ng's FLEX_NEXT test expects: the 8 pages split over two
  frames are joined, both group calls come with their member pagers, and
  the short `test` page passes on its fragment check.
- EOT (PyEOT demo3eot.wav): 0 → 3 BCH-clean packets (units 39572, 10690,
  19472). Sweep (FM ±3 kHz + noise, 5 seeds): 15/15 at 6 dB and up, 10/15 at
  5 dB, 7/15 at 4 dB, 0 at 3 dB. A minute of noise gives nothing.
