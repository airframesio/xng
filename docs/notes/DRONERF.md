# Drone RF fingerprinting (`drone-rf`)

Most drones never broadcast Remote ID, and many links are encrypted. They
still transmit, and how they transmit gives them away: the control link's
hop rate and symbol rate, the video downlink's OFDM numerology, the burst
lengths, the way the transmitter ramps up. `drone-rf` watches a wide slice
of spectrum, measures every burst, groups bursts into emitters and names
the emitter: first a **link family** from protocol facts (ExpressLRS, DJI
OcuSync, FlySky, FrSky, ...), then a **make and model** by comparing it
with a table of measured device profiles.

It reads no payload. It works the same on encrypted links.

```bash
# 2.4 GHz, as wide as the radio goes (20 MS/s or more is best; 2 MS/s minimum)
xng listen --sdr driver=hackrf -m drone-rf -r 20000000 -c 2440M --channels 2440M --http 0.0.0.0:8080
# a recording
xng decode -m drone-rf -r 100000000 -c 2440M --channels 2440M --json capture.cf32
```

The mode takes the whole capture (one channel equal to the centre), like
ADS-B. Detections are shared drone-model messages
(`MessageBody::Drone`, protocol `rf_fingerprint`, kind `emitter`; see
[DRONES.md](DRONES.md)), so they appear in the dashboard's Drones tab and
detail card without any page change. An RF detection has no position, so it
is listed, not mapped.

## How it works

1. **Burst finding** (`segment.rs`). A spectrogram with about 100 kHz bins
   and 40 µs rows. Each bin keeps its own noise floor (25th percentile, so
   a busy bin does not raise it). Cells 6 dB over the floor are linked
   across time and frequency into boxes; the box edges are walked out from
   the peak to 15 dB below it. Every burst gets a start time, duration,
   centre, bandwidth, power and SNR.
2. **Burst measurement** (`features.rs`). The burst is mixed to baseband
   and decimated to 2.5 times its width, then measured:
   - bandwidth holding 98 % of the power (noise subtracted);
   - envelope variation, corrected for noise: constant-envelope (FSK,
     LoRa) or not (OFDM);
   - **chirp rate**, from the spectral line of a lag product, which
     survives noise far better than a slope fit; with the bandwidth it
     gives the LoRa spreading factor;
   - **FSK symbol rate**, from the line in the spectrum of the
     frequency-step magnitude;
   - **OFDM useful symbol time**, from the cyclic-prefix autocorrelation
     peak (66.7 µs is a 15 kHz subcarrier spacing);
   - rise time and droop of the envelope.
3. **Emitter tracking** (`track.rs`). Bursts with the same modulation,
   width, length and clock are one emitter, wherever they hop. The emitter
   gets a burst period (commonest gap, refined by least squares), a hop
   count, the hop raster (channel step and offset) and its span.
4. **Naming** (`profiles.rs`). `link_family` applies protocol facts (table
   below). `ProfileDb` scores the emitter against every enrolled profile
   emitter: each shared measurement contributes `exp(-z²/2)` with a
   per-feature tolerance. The decoder names each emitter by its closest
   profile emitter (`ProfileDb::candidates`). The benchmark instead scores
   a whole capture against a device (`ProfileDb::classify`): how much of
   the device's profile was seen and how much of what was seen the profile
   explains (the geometric mean of the two), so a profile with one vague
   emitter cannot win by matching everything a little. Enrolment leaves
   Wi-Fi and Bluetooth out of a profile.
5. **Reporting** (`lib.rs`). One-second windows. An emitter keeps one id
   (`rf-` plus a hash of its stable features) across windows. Wi-Fi,
   Bluetooth and unidentified emitters are dropped unless asked for; Wi-Fi and Bluetooth
   stay out even when a profile matches them. A burst belongs to the
   window it starts in, and a window is reported once no burst that
   started in it is still open.

### Link families from protocol facts

| family | rule |
|---|---|
| `elrs` | LoRa chirps 0.7–0.95 MHz wide in 2.4 GHz (SX1280, 812.5 kHz), or 0.5 MHz below 1 GHz at an ExpressLRS packet rate |
| `crossfire` | 0.5 MHz LoRa chirps below 1 GHz at another rate |
| `dji-ocusync` | OFDM with 66.7 µs symbols (15 kHz spacing) about 9 MHz wide, or 142.9 µs symbols (7 kHz spacing, the newer DJI links) |
| `wifi` | OFDM with 3.2 µs symbols (312.5 kHz spacing) more than 14 MHz wide |
| `ofdm-video` | any other OFDM (Autel, Herelink, SIYI, ...) |
| `flysky` | 500 kBd FSK, one burst every 3.85 ms (AFHDS 2A) |
| `frsky` | narrow FSK on a 9 ms (ACCST) or 7 ms (ACCESS) frame |
| `spektrum` | about 1 MHz FSK on an 11 or 22 ms frame |
| `bluetooth` | 1 MBd FSK on three carriers or fewer |
| `fhss-control` | any other periodic hopper over eight or more channels |
| `lora-control`, `unknown` | the rest |

The slugs are shared with the encrypted-link mode (`xng-mode-dronelink`).

### What the recordings showed

Measured by this crate on RFUAV (2.4 GHz and 5.8 GHz, 100 MS/s):

| device | signature |
|---|---|
| FlySky FS-i6X, NV14 | 500 kBd FSK, 1.35 ms bursts every 3.85 ms on 16 channels; the two differ in rise time (about 20 µs against 1 µs) |
| FrSky X9D+ 2019, X14 | about 77 kBd FSK, 4.2–4.3 ms bursts every 9.0 ms on 47 channels (the X9D's clock runs 9.033 ms) |
| FrSky X20R | 125 kBd, 2.9 ms bursts every 7.0 ms |
| Jumper T14 (ExpressLRS) | LoRa down-chirps 0.80–0.83 MHz wide, SF 8, 10.9 ms every 20 ms (50 Hz) |
| DJI Mini 3, Mavic 3 Pro, FPV | OFDM about 9 MHz wide, 66.7 µs symbols, cyclic-prefix correlation about 0.07 |
| DJI Avata 2, Mini 4 Pro | OFDM, 142.7 µs symbols |
| Autel EVO Nano | OFDM 18.4 MHz wide, 66.7 µs symbols |
| Herelink, Yunzhuo H16 | OFDM, 22.2 µs symbols |
| Futaba T16IZ, T18SZ, T14SG | about 409 kBd FSK, 15 ms frame |
| WFLY ET10, ET16S | 500 kBd FSK, 3.6 ms bursts |

## Device profiles

`data/rfuav_profiles.json` ships 45 profiles for 37 devices
(DJI models have one per video-bandwidth setting), each the emitters this
crate measured in half a second of an RFUAV recording. A profile is a
handful of numbers per emitter; adding a device is one command on a
recording of it:

```bash
cargo run --release -p xng-mode-dronerf --example dronerf_bench -- \
  enroll "My Drone" "" Make Model "my recording" capture.cf32 20000000 2440000000 > mine.json
# wrap as {"profiles":[ ... ]} and point xng at it:
XNG_DRONERF_PROFILES=mine.json xng decode -m drone-rf ...
```

Profiles also carry the clock: when a symbol rate or burst period matches a
profile, the detection reports the offset from it in ppm (`clock_ppm`). It
is stable per transmitter and is the start of telling two units of one
model apart; one unit per model in the corpus is not enough to claim more.

## Benchmark

`bench/dronerf` ([README](../../bench/dronerf/README.md)). For each of the
37 RFUAV devices (45 recording folders), the first second is enrolled, and
other seconds of the same recording are identified against all profiles.
An answer is right when the best-scoring device is the file's own.

| added noise | strongest emitter SNR (median) | held-out test, 45 files | validation, 45 files |
|---|---|---|---|
| none | 40 dB | **42 (93.3 %)**, 44 in best three | **42 (93.3 %)**, 44 in best three |
| as strong as the recording | 24 dB | 42 (93.3 %), 44 in best three | 40 (88.9 %), 43 in best three |
| 10 dB stronger | 14 dB | 29 (64.4 %), 38 in best three | 28 (62.2 %), 36 in best three |
| 20 dB stronger | 8 dB | 14 (31.1 %), 21 in best three | not run |

Chance is 2.7 % (1 in 37). The misses on clean recordings are look-alikes:
the Autel EVO Nano (its profile is one vague emitter), the DJI Mini 4 Pro
at 20 MHz taken for the Avata 2 (same link generation, right answer
second), the SIYI MK32 taken for the MK15 (right answer second), and in
validation the WFLY ET10 taken for the ET16S (right answer second). "Added noise" is
white noise across the whole 100 MHz, measured against the recording's own
mean power, so "as strong as the recording" already buries everything but
the bursts' peaks.

The first version of the detector scored 34, 22 and 4 of 45 at the three
noise levels. Three changes brought that to 40, 26 and 15 (42, 29 and 14 after the
later measurement fixes): the bandwidth
estimate takes off the known noise floor (it used to count noise in the
filter skirts as signal), the constant-envelope test compares against what
a constant signal looks like at that SNR (Rician), and the OFDM
cyclic-prefix correlation is corrected for noise, with bursts the test
missed on folded into the emitter they match. Numbers are in
`bench/dronerf/results.json`.

How this compares with published work on the same kind of task (numbers
are the papers' own, on their own splits; none was re-run here):

| work | method | reports |
|---|---|---|
| RFUAV (Shi et al. 2025) | spectrogram images, YOLO detection then ResNet/ViT classification, 37 devices | ViT accuracies of about 56–58 % in its model-selection experiment; accuracy falls with added noise |
| DroneRF (Al-Sa'd et al. 2019) | DNN on FFT magnitudes, 3 drones | 99.7 % drone/no drone, 84.5 % for 4 classes, 46.8 % for 10 classes |
| Noisy Drone RF (Glüge et al. 2024) | VGG on spectrograms, 7 classes | about 93–94 % balanced accuracy, 85 % and up above −12 dB |
| CageDroneRF (2026) | ResNet-18 and hierarchical classifiers, 20+ types | 53.5 % (ResNet-18), 69.6 % model-level (hierarchical) |
| DroneDetect (Swinney & Woods 2021), CardRF (Medaiyese et al. 2022) | CNN features on PSD/spectrogram, wavelet scattering | not rechecked here; datasets need a login |

xng's approach is different in kind: no training, no GPU, a few
explainable numbers per emitter, and a new device is enrolled from one
recording. The cost is that it leans on clean measurements, which is where
noise hurts (see the table above).

### What is not proven

- **Same session.** Enrolment and test seconds come from the same
  recording of the same unit. Accuracy across sessions, distances, units
  and receivers is unknown and will be lower.
- **Tuning.** The scoring was tuned with the test seconds in view, and the
  noise changes were worked out on one DJI test file. The validation
  seconds (the middle of each recording, shorter excerpts) were only ever
  scored, never looked into.
- **No head-to-head yet.** RFUAV publishes trained models for the five DJI
  drones only (`weight/exp1`, `exp2`), not for all 37 devices.
  `bench/dronerf/rfuav_ref.py` runs those models on the same DJI files and
  the same noise, using a clone of their repository as a black box. It has
  not been run (it needs about 10 GB and a machine where third-party code
  may run), so "meets or exceeds" is not shown; the table above compares
  against published figures on different splits.
- **Other datasets.** DroneRF (Mendeley), DroneDetect and CardRF (IEEE
  DataPort) need a browser or a login to download; the bench takes a local
  folder of cf32 files, so they can be added when someone has them.
- **Noise.** Identification holds until added noise reaches the capture's
  own power and falls beyond that. A burst must still stand 6 dB over the
  floor in single spectrogram cells to be found. Finding wide bursts by
  averaging cells was tried: it found them several dB lower but they could
  not be told apart at that level, and the totals did not improve (43, 37,
  27 and 14 of 45 against 42, 40, 26 and 15 down the test column at the
  time), so it is
  not in.
- **Speed.** One thread runs at about half real time on 100 MS/s, and
  faster than real time at 20 MS/s.

## Follow-ups

- Swap the private segmenter for `xng_mode_dronelink`'s shared extractor.
- Cross-session and cross-unit recordings; per-unit fingerprints (clock
  offset, ramp shape, I/Q imbalance) need several units of one model.
- Run `bench/dronerf/rfuav_ref.py` (RFUAV's published DJI models) for a
  head-to-head; find or train a 37-device reference.
- Below 0 dB the limit is telling OFDM links apart, not finding them: pool
  the cyclic-prefix correlation over all bursts of an emitter.
- 5.8 GHz analog and digital FPV video is covered by the FPV and
  analog-video modes; this mode reports what it sees there as
  `ofdm-video` or `unknown`.

## References

- RFUAV: Shi et al., "RFUAV: A Benchmark Dataset for Unmanned Aerial
  Vehicle Detection and Identification", arXiv 2503.09033;
  github.com/kitoweeknd/RFUAV; huggingface.co/datasets/BEBO0o/RFUAV
  (Apache-2.0).
- DroneRF: Al-Sa'd et al., "RF-based drone detection and identification
  using deep learning approaches", FGCS 2019; Mendeley Data
  10.17632/f4c2b4n755.1 (CC BY 4.0).
- DroneDetect: Swinney & Woods, IEEE DataPort, 2021 (BladeRF, 60 MS/s,
  seven DJI/Parrot drones, with Wi-Fi/Bluetooth interference).
- CardRF: Medaiyese et al., "Hierarchical learning framework for UAV
  detection and identification", arXiv 2107.04908; IEEE DataPort.
- Noisy Drone RF Signal Classification v2: Glüge et al., arXiv 2406.18624;
  github.com/sgluege/noisy-drone-rf-signal-classification-v2.
- CageDroneRF: arXiv 2601.03302; github.com/DroneGoHome/U-RAPTOR-PUB.
- Schiller et al., "Drone Security and the Mysterious Case of DJI's
  DroneID", NDSS 2023 (OcuSync's LTE-like OFDM, 15 kHz subcarriers).
- ExpressLRS documentation (packet rates, SX1280 LoRa modes);
  IEEE 802.11 (OFDM numerology).
- layer400.com was checked: it is a community map of Remote ID and ADS-B
  reports and has nothing on RF fingerprinting.
