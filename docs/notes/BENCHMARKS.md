# Off-air decode benchmarks vs oracle decoders

xng (v0.20.0) is benchmarked against the strongest open decoder for each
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
| HFDL | ✓ | — | ✓ | dumphfdl |
| AIS | ✓ (local phase) | ✓ (MLSE) | ✓ | AIS-catcher / pyais |
| UAT | ✓ (live) | — | ✓ | dump978 |
| Radiosonde (RS41) | ✓ | — | ✓ | rs1729 rs41mod |
| NAVTEX | ✓ | — | ✓ | fldigi / YaND |
| SARSAT | — | ✓ | ✓ | amsa-code fgb-decoder |
| STD-C | — | ✓ | ✓ | Scytale-C (facts) |
| Aero | — | ✓ | ✓ | JAERO (facts) |
| Iridium | — | (follow-up) | ✓ | iridium-toolkit parser |
| POCSAG / FLEX 1600 | ✓ (audio WAV) | ✓ | ✓ | multimon-ng test expectations |
| EOT | ✓ (audio WAV) | ✓ | ✓ | PyEOT recording, BCH |
| DSC/ADS-L/ATCS/VDES | — | ✓ | ✓ | spec (facts) |

Sensitivity targets, where measured: ADS-B ahead of readsb (185 vs 171 unique, at equal quiet-RF CPU); AIS ≥
AIS-catcher (87 vs its default model's 80, the same 87 as its model 2); HFDL ~97% of dumphfdl on 21931 kHz and ahead of it on 6661 kHz (19 vs 18); VDL2 leads dumpvdl2 on both
vendored captures; ACARS ahead of acarsdec (18 vs 18 as recorded, 13 vs 7 with +2 dB noise); Iridium IDA
exceeds gr-iridium (+32%).

## Results

| mode | xng | oracle | capture | CI gate |
|---|---|---|---|---|
| ADS-B / Mode S | 185 live / 187 max | readsb 171 (167 `--no-fix`) | modes1 @2.4 MS/s | floor 335 session frames (modes1 @2 MS/s) |
| ADS-B / Mode S | 173 live / 176 max | dump1090-fa 162 | modes1 @2 MS/s | floor |
| VDL2 | 44 | dumpvdl2 41 | sigidwiki | floor 42 |
| VDL2 (2nd path) | 13 | dumpvdl2 2.6.0 12 | Opflasher 2.5 MS/s (105k slice) | floor 10 |
| HFDL | 36 | dumphfdl 37 (97%) | 21931 kHz sigidwiki | floor 31 |
| HFDL (2nd path) | 19 LPDUs | dumphfdl 1.7.0 18 | 6661 kHz, KuupaOrk, 24 kS/s, 15 min | floor 24 session frames (private fixture) |
| AIS | 87 (53 unique) | AIS-catcher v0.71 80 default (m12), 87 model 2 | 5 min, Sacramento, 96 kS/s | floor 85 |
| Iridium IDA | 758 | gr-iridium 573 | 300 s Airspy R2 | oracle tests |
| Radiosonde (RS41) | 119 | rs1729 `rs41mod` 119 (100%) | radiosonde_auto_rx 96 kS/s | floor 110 |
| NAVTEX | 29 | fldigi/YaND (real USCG msg, char-identical) | SDRplay navtex.zip 62.5 kS/s | floor 25 |
| UAT 978 | 879 CRC-OK | (live; no oracle on this capture) | live 50 s, KSMF (not vendored) | — |
| ACARS (POA) | 18 CRC-OK | acarsdec 3.7 18 (17 clean + 1 corrected) | Opflasher 3.0 MS/s (100k slice) | floor 17 |
| POCSAG | 3/3 messages exact | multimon-ng test suite 3/3 | multimon-ng samples 512/1200/2400 (audio) | floor 3, ceiling 3 |
| FLEX 1600/2 | 34 pages, 7 of 7 FLEX_NEXT lines (split pages joined, group calls with members) | multimon-ng FLEX_NEXT 7 lines | multimon-ng P2000 sample (audio) | floor 34 |
| EOT | 3/3 BCH-clean | PyEOT (no published counts) | PyEOT demo3eot.wav (audio) | floor 3, ceiling 3 |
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

## HFDL

Capture: the 21931 kHz sigidwiki capture. CI floor 31.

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

Result (2026-12-08, x86 4 vCPU, `xng decode ... --json`, messages counted
from the printed NMEA): **87 messages (53 unique payloads), 2.9-3.6 s
CPU**. AIS-catcher v0.71 (dd40d59) on the same file: default model 12
80 messages (50 unique) in 1.8 s, all of them also in xng's 87; model 2
87, the same set as xng's. xng 0.35.8 printed 61 (48 unique) and spent
28 s (live) to 53 s (max). No false frames on the fixture, on 120 s of
the sonde capture or on 20 s of quiet 1090 RF decoded as AIS.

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
   its own HDLC deframer. Lanes only run while a squelch (8-bit power ≥
   3.5× floor, 48-bit hang) is open, so an idle channel costs only the
   power bookkeeping. 85 lanes find random FCS-16 passes in noise (two in
   5 min here, one with message type 41), so a frame must carry ≥ 3× the
   noise floor over its own span (real frames: ≥ 5.2×, noise passes:
   ≤ 2.3×) and a message type 1-27.
2. **Discriminator demod** (the old streaming path): nearly free, and its
   DC tracker follows strong bursts beyond the offset grid.
3. **Coherent MLSE** (`coherent.rs`): the weak-signal path for AWGN-like
   bursts, ~1.5 dB below the local-phase demod at the low end of the
   sweep. It now skips anchors inside bursts another path decoded (it
   cancels them once, so a colliding burst still gets a pass, and their
   MMSIs count as confirmed), hunts only where 16 bits hold ≥ 3× the floor,
   decodes only anchors whose next 64 bits hold ≥ 3× the floor, and
   memoizes template metrics across overlapping hunts.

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
final-stage filter buried the ±85 Hz FSK (0 frames); the fix recovers 29 frames.
CI floor 25.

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

No public UAT IQ exists (the canonical dump978 dataset is bits, not IQ), so this
is validated on a **live** capture: tuner on the 1090 antenna at 978 MHz for 50 s
→ **879 CRC-OK frames**, real GA aircraft (callsign/ICAO/position/track/altitude,
e.g. N402AA, N316ME). Not CI-gated (live capture, not vendored).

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
| ais | full | 8.6× (before 2026-12-08; now ~85× on 4 vCPU x86: 300 s in 3.6 s max, 3.1 s live) |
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
