# Encrypted drone link detection (`--mode drone-link`)

Most drones can be heard long before they can be decoded. Remote ID and DJI
DroneID are broadcasts meant to be read; the control and video links
themselves (DJI OcuSync, ExpressLRS, Crossfire, FrSky, ...) are encrypted or
proprietary. Each still has a recognisable shape on air. This mode watches a
whole capture and reports the links it finds from signal characteristics
alone. It reads no content, breaks no encryption and never transmits.

```bash
# 2.4 GHz with a HackRF, 20 MS/s: a whole OcuSync carrier and a slice of every hop set
xng listen --sdr driver=hackrf -m drone-link -r 20000000 -c 2440M --channels 2440 --http 0.0.0.0:8080
# 868 MHz long-range control links with an RTL-SDR
xng listen --sdr driver=rtlsdr -m drone-link -r 2400000 -c 868M --channels 868
# A recording
xng decode capture.cs8 -m drone-link -r 20000000 -c 5800M --channels 5800
```

```text
23:05:00.630 [drone-link] 2440.000 MHz DRONE elrs rf_link 2g4:elrs:150-hz-lora conf=0.9 | ExpressLRS (150 Hz LoRa), encrypted or proprietary link detected by its signal
```

The one channel is the capture centre (the mode uses the whole capture, like
ADS-B). Any rate from 250 kS/s works; what the capture can show depends on
its width:

| Capture | Shows |
|---|---|
| 2 to 3 MS/s (RTL-SDR) | sub-GHz control links completely; at 2.4 GHz the hops that land in the slice (the packet clock still identifies the link); OFDM video as a signal "wider than the capture" |
| 10 MS/s (Airspy) | a whole 10 MHz OcuSync carrier with its width |
| 20 MS/s and up (HackRF, bladeRF, USRP, Pluto+) | 20 MHz carriers, Wi-Fi told apart by width as well as symbol length |

## What it reports

Each link is a drone message (`MessageBody::Drone`, see
[DRONES.md](DRONES.md)): `protocol` is the link family, `kind` is `rf_link`.
Links have no position, so they appear in the dashboard's Drones list and
detail card, not on the map. A link is reported after it has been seen in two
evaluations one second apart (about 2 s after it comes up), then every second
while it lasts.

| family | what | how it is recognised |
|---|---|---|
| `dji-ocusync` | DJI OcuSync / O3 / O4 video and control | OFDM with 15 kHz subcarrier spacing in the 2.4, 5.2 or 5.8 GHz band |
| `elrs` | ExpressLRS, 2.4 GHz and 868/915 MHz, every published packet rate | airtime and packet clock from the ExpressLRS table, width, band |
| `crossfire` | TBS Crossfire | 150 Hz or 50 Hz clock at 868/915 MHz that is not an ExpressLRS airtime |
| `frsky`, `flysky`, `spektrum` | FrSky ACCST, FlySky AFHDS / AFHDS 2A, Spektrum DSMX | frame clock (9 ms; 1.46 / 3.85 ms; 11 / 22 ms with each frame sent twice) |
| `fhss-control`, `lora-control` | a hopping control link of no known family | equal bursts over three or more channels on a strict clock |
| `ofdm-video` | other wideband digital video | OFDM at 30/60 kHz spacing, or a wide noise-like signal on air 30 % of the time or more in a video band |

`details` fields:

| field | |
|---|---|
| `id` | `<band>:<variant>`, stable while the link lasts (`2g4:elrs:500-hz-lora`, `5g8:20mhz@5800`) |
| `confidence` | 0 to 1; 0.8 and up means airtime, clock and band all fit |
| `description`, `reason` | readable name; the evidence in words |
| `band`, `center_hz`, `bandwidth_hz` | band name, centre of the link or its hop set, burst width |
| `burst_ms`, `period_ms`, `packet_rate_hz` | airtime, packet clock |
| `hops`, `hop_span_hz` | channels seen and their spread (limited by the capture width) |
| `duty`, `bursts` | share of time on air and bursts in the last 3 s |
| `modulation`, `variant` | `lora`, `flrc`, `fsk`, `gfsk`, `dsss`, `ofdm`; e.g. `500 Hz LoRa`, `20 MHz` |
| `subcarrier_spacing_hz`, `cp_corr` | OFDM links: spacing found and cyclic-prefix correlation |
| `snr_db`, `power_db` | in the link's own bandwidth; dBFS |
| `wider_than_capture` | the link fills the capture, so its width is a lower bound |

Wi-Fi (802.11 symbol lengths), Bluetooth (625 µs slot clock) and steady
analog video carriers are recognised and left out; the log line every 10 s
counts them. LTE has the same OFDM as OcuSync and is told apart only by band:
15 kHz OFDM is reported in the 2.4, 5.2 and 5.8 GHz bands and nowhere else.

Detections stay on the receiver: they are not sent to Airframes.

## How it works

**Bursts** (`features.rs`). A Hann STFT with frames of about 50 µs (bins of
about 20 kHz) and 50 % overlap, smoothed over four hops and three bins. A
pixel is occupied 6 dB over the noise floor; a block of about 640 kHz is
occupied 2.5 dB over it, which finds wide OFDM whose single bins are in the
noise. The floor is the frame's lower quartile, followed down fast and up at
2 dB/s, so a burst that fills the capture does not raise it. Occupied runs
are linked across frames into bursts. Each burst gets a start, length,
centre, width (the band within 5 dB of its own mean level, so the width does
not grow with strength), power, SNR and spectral flatness.

**Cyclic prefix.** OFDM repeats the end of every symbol at its start. The
first 2 ms of a burst at least 1 MHz wide are mixed to zero, averaged over
an inverse bandwidth and correlated with themselves at the useful-symbol
lengths in use: 66.7 µs (15 kHz spacing: LTE and OcuSync), 33.3 and 16.7 µs,
and 3.2, 6.4 and 12.8 µs (802.11). The same correlation at two lags nobody
uses is the reference; a burst has a cyclic prefix when it stands 2.5 times
over it. This is what separates OcuSync from Wi-Fi of the same width, and it
works through a receiver narrower than the signal.

**Links** (`classify.rs`). Every second, the bursts of the last 3 s are
grouped. Wide bursts (4 MHz and up, or filling the capture) group by centre
and width and are named by symbol length and band. Narrow bursts group by
length and width; a group is a control link when its bursts keep a strict
packet clock. The test folds the start times by a candidate period, over
±100 ppm of clock error, and asks what share lands in one place: missing
packets, telemetry slots and hops outside the capture do not disturb it,
which is why a 2.4 MS/s slice of an 80 MHz hop set is enough. Period,
airtime, width and band pick the row of the link table (`RC_LINKS`).
Bluetooth also keeps a clock, of 625 µs slots; groups on it that fit no
control link are rejected.

The burst extractor is a library (`BurstExtractor::process` returns
`BurstFeatures`); the RF fingerprinting mode uses the same burst fields.

## Limits

- **Not verified off air.** Every number below is from synthetic signals with
  the documented shape. No real drone has been through it yet.
- Only ExpressLRS has a published airtime table. Crossfire, FrSky, FlySky and
  Spektrum are matched on clock, width and band, with lower confidence; two
  systems with the same frame clock cannot be told apart.
- OcuSync is recognised as "LTE-like OFDM in a drone band". Its narrow
  control side is reported as `dji-ocusync` too when it shows the 15 kHz
  spacing; that rule is an assumption about its waveform.
- OpenIPC / wfb-ng video is 802.11 OFDM and is left out as Wi-Fi.
- A link that fills the capture and never pauses for more than a second
  looks like a higher noise floor and is lost. Video links pause every few
  milliseconds; an analog carrier does not (the analog video mode covers it).
- The family is a property of the signal, not an identity: two ExpressLRS
  links at the same rate are one entry. Telling emitters apart is the
  fingerprinting mode's job.
- Throughput on one core of the test machine: 3 to 4 times real time at
  10 MS/s, 1 to 1.5 times at 20 MS/s with a 20 MHz carrier on air. A 20 MS/s
  live capture needs a desktop-class core.
- The mode takes the radio to itself (it cannot yet share a capture with
  other modes).

## References

Open detectors and data sets for encrypted or undecodable drone links. All
were used as references for method and behaviour through their
documentation; no code from any of them is in xng (see the crate's
PROVENANCE.md).

| Project | What it does | How |
|---|---|---|
| [sdr-scanner](https://github.com/MaxBond7/sdr-scanner) (GPL-3.0) | passive drone-band monitor for Pluto+/HackRF and IQ files; classes FHSS, TELEMETRY, VIDEO_ANALOG, VIDEO_DIGITAL, WIFI | per 40 ms block: floor, occupied width, duty, burst count, flatness over 8 dB; alarm after 3 confirmations; no family |
| [AerixRF](https://github.com/PiMo131/AerixRF) | finds drones without Remote ID with an ANTSDR/HackRF | spectrogram, unsupervised shape stage (burst cadence, 10 MHz OFDM, FHSS signature), rule classifier to a generic `uas_link`, then DJI DroneID decode |
| [WarDragon / DragonSig](https://github.com/alphafox02/WarDragon) | kit: analog FPV, RFD900 and mLRS presence, DJI "activity" | closed binary: wideband FFT energy detector with adaptive threshold, FM envelope check against OFDM, YOLO/ONNX planned; ELRS "planned" |
| [dji-drone-detector](https://github.com/Olafseisler/dji-drone-detector) | OcuSync 2 downlink presence with a HackRF | time-domain correlation |
| [proto17/dji_droneid](https://github.com/proto17/dji_droneid), RUB-SysSec DroneSecurity | decode DJI DroneID (the DJI DroneID mode's references) | source of the OcuSync OFDM numerology used here |
| [noisy-drone-rf-signal-classification-v2](https://github.com/sgluege/noisy-drone-rf-signal-classification-v2) (arXiv:2406.18624) | classifies DJI and RC transmitters from 14 MS/s spectrograms | VGG CNN; at least 85 % balanced accuracy above -12 dB on its own set |
| iNTERCEPT, gr-inspector | general signal detection with a drone module / energy detection and OFDM estimation | energy detection; cyclostationary OFDM parameter estimation |
| [layer400.com](https://layer400.com) | community map of Remote ID and ADS-B | broadcast decode only: no encrypted link detection to compare with |

What xng adds to them: a link family with its packet rate rather than a
class, by packet clock and OFDM symbol length; Bluetooth and Wi-Fi rejected
by their own clocks rather than by width; and detection through a receiver
narrower than the link.

## Benchmark

`bench/dronelink/run.py` ([README](../../bench/dronelink/README.md)) writes
every scenario at five signal levels plus captures with no drone link, and
scores xng and an energy-and-shape baseline. The baseline is ours, written
from the method the monitors above document; it is not one of those tools,
which take a radio rather than a file. Recorded captures are scored the same
way with `--corpus`.

Last run (`bench/dronelink/results.json`), 69 synthetic captures:

| | xng | baseline |
|---|---|---|
| Captures with a link (65): link reported | 65 | 40 |
| ... and the right family named | 65 | names none |
| Wrong family reported | 0 | |
| Captures without a link (Wi-Fi, Bluetooth, LTE, noise): false alarm | 0 of 4 | 1 of 4 (Bluetooth as FHSS) |
| Time to report | 2.0 s | 0.12 s and up |

The links were at 4 to 20 dB (hopping control links, 10 MS/s) and 0 to 14 dB
(wideband OFDM, 20 MS/s) over the noise in their own bandwidth. xng named
every one, so this corpus does not yet show where it stops: the weakest
levels here are above its limit. The baseline misses high-duty hoppers
(ExpressLRS at 150 Hz and the 868/915 MHz rates are on air more than 75 % of
the time, outside its FHSS class), reads weak 10 MHz OFDM as FHSS or
telemetry, and cannot see a 20 MHz carrier that fills a 20 MS/s capture. It
alarms sooner because it needs only three 40 ms blocks.

Read this with care. The signals are synthetic, and the detector was
developed against the same generator that wrote them, so the table shows
that the method is consistent, not how it does on real drones. The baseline
is our reading of a documented method, not a run of any reference tool.
Off-air recordings through `--corpus` are the test that counts.
