# Analog FPV detection (`--mode fpv`)

Finds analog FPV video transmitters (VTX): the wideband FM carriers that
carry a drone camera's PAL or NTSC picture on 5.8 GHz (and 1.2/1.3 GHz for
long range). An analog VTX sends no identifier and no telemetry, so a
detection is a channel, a signal and the proof that it is video. xng shows
which channel is in use, whether the picture is PAL or NTSC, how strong it
is, and when it went away. It does not show the picture; the analog video
mode does.

```bash
# Scan the 5.8 GHz bands A, B, E, F and Raceband with a HackRF
xng listen --sdr driver=hackrf -m fpv -r 20000000 -c 5800M --fpv-scan 5g8 --http 0.0.0.0:8080
# Everything: 5.8 GHz, the low 5 GHz bands and 1.2 GHz
xng listen --sdr driver=hackrf -m fpv -r 20000000 -c 5800M --fpv-scan all
# Watch one frequency, no retuning (two neighbouring channels fit 20 MS/s)
xng listen --sdr driver=hackrf -m fpv -r 20000000 -c 5800M
# 1.2 GHz on an Airspy or RTL-SDR
xng listen --sdr driver=airspy -m fpv -r 10000000 -c 1280M --fpv-scan 1g2
# A recording
xng decode -m fpv -r 10000000 -c 5925M recording.cf32
```

```text
23:01:20.733 [fpv] 5800.000 MHz DRONE analog_fpv detect 5800 active conf=1.0 | Analog FPV video (PAL) on F4 (5800 MHz)
23:01:37.646 [fpv] 5800.000 MHz DRONE analog_fpv status 5800 active conf=1.0 | Analog FPV video (PAL) on F4 (5800 MHz)
23:02:10.101 [fpv] 5800.000 MHz DRONE analog_fpv lost 5800 lost conf=1.0 | Analog FPV video (PAL) on F4 (5800 MHz)
```

Options: `--fpv-scan <groups>` (`5g8` = bands A/B/E/F/R, `5g8x` = H, `5g3` =
D/U/O/L, `1g2`, `all`), `--fpv-threshold <dB>` (default 5 over the noise
floor), `--fpv-confirmed-only` (report nothing without line sync),
`--fpv-dwell-ms <ms>` (default 40). In a station file the same settings are
`[session.fpv]`: `scan = ["5g8"]`, `threshold-db`, `confirmed-only`,
`dwell-ms`, `settle-ms`.

## Radios

5.8 GHz needs a radio that tunes there: HackRF One, bladeRF, USRP B2xx,
LimeSDR, or a PlutoSDR with the extended range. 1.2/1.3 GHz is within reach
of an Airspy R2/Mini and an RTL-SDR.

| capture rate | what the detector sees |
|---|---|
| 8 MS/s and up (20 MS/s recommended) | the whole carrier: width, power, duty cycle, and line sync |
| 1 to 6 MS/s | a slice of the carrier: line sync alone decides (the envelope of a slice of an FM video carrier pulses at line rate) |

Scanning retunes the radio (`IqSource::retune`: SoapySDR devices and the
native Airspy backend). At 20 MS/s the 39 distinct channels of bands
A/B/E/F/R take 23 hops; with the default 40 ms dwell and 15 ms settling a
sweep takes about 1.3 s (56 hops and about 3 s for `all`). A file or a shared capture cannot retune: the
session logs that and watches the tuned centre.

## Messages

Every report is a `MessageBody::Drone` with `protocol = "analog_fpv"` (the
shared drone model, [DRONES.md](DRONES.md)), so transmitters appear in the
dashboard's Drones tab and detail card. `kind` is `detect` (first seen),
`status` (every 5 s while on the air) or `lost`. A transmitter has no
position, so it is listed, not mapped.

| field | |
|---|---|
| `id` | the channel frequency in MHz (`"5800"`): the entity is `analog_fpv:5800` |
| `description` | `Analog FPV video (PAL) on F4 (5800 MHz)` |
| `status` | `active` or `lost` |
| `confidence` | 0..1: 0.6 to 0.99 with line sync, at most 0.5 without |
| `video`, `signal` | line sync confirmed; `analog_video` or `fm_unconfirmed` |
| `standard`, `line_hz` | `pal` (15625.0) or `ntsc` (15734.3), when the two can be told apart |
| `line_corr` | line-rate correlation, 0..1 |
| `band`, `channel`, `channel_label`, `band_name` | `F`, `4`, `F4`, `Fat Shark / ImmersionRC` |
| `channels` | every plan name of that frequency (`["R7", "F8"]` for 5880 MHz) |
| `channel_hz`, `center_hz` | nominal channel and measured carrier centre |
| `bandwidth_hz`, `power_dbfs`, `snr_db`, `peak_snr_db` | measured occupied width, power, and carrier over the noise in that width |
| `duty`, `envelope_cv2` | fraction of the dwell on the air; envelope variance (0 = constant envelope) |
| `clipped` | the capture never held the whole carrier |
| `hits`, `age_s` | dwells it was seen in; seconds since first seen |
| `transport` | `analog_fm` |
| `video_url` | `/video?f=<Hz>`: the live picture of this transmitter, present only while an `analog-video` channel ([ANALOG_VIDEO.md](ANALOG_VIDEO.md)) is decoding a carrier within 4 MHz of it; the Drones detail card links to it |

`GET /api/fpv/scan` (and `fpv_scan` in `/api/state`) gives the detector's own
view: the scan state (`scanning`, `hops`, `sweeps`, `sweep_s`), the
transmitters on the air (`active`) and `levels`, the last measured level of
every plan channel over the noise floor. The dashboard draws it under SDR
status as a band-scanner strip, like the bar display of an RX5808 scanner.

## How it works

1. **Spectrum.** Each dwell (40 ms) is a Welch-averaged power spectrum
   (about 5 kHz bins, one frame in four at 20 MS/s). The noise floor is the
   20th percentile of the bins; a tracker keeps the lowest floor seen and
   lets it rise 0.5 dB per dwell, so a dwell filled by a transmitter does
   not hide itself. The LO spike at DC and the outer 6 % of the capture are
   left out.
2. **Regions.** The spectrum is smoothed to 300 kHz; stretches more than
   5 dB over the floor, joined across gaps under 1.5 MHz and at least
   1.5 MHz wide, are candidates. Each gets a width, a power-weighted centre,
   signal-to-noise ratio, spectral flatness, the share of its power in its
   strongest 300 kHz, and a duty cycle (the fraction of the dwell's frames
   in which it was on).
3. **Line sync.** The first 12 ms of the dwell are mixed to the region's
   centre, filtered to its width (at most ±4 MHz), FM-discriminated and
   averaged down to about 1.5 MS/s. Composite video repeats every line, so
   the discriminator output correlates with itself 1, 2, 3 and 4 lines
   later. The score is the lowest of those four correlations minus the
   correlation between lines (what a slowly varying picture gives anyway).
   0.10 confirms video; noise, OFDM and hoppers measure under 0.02, a clean
   picture over 0.9. The same score is taken on the envelope, for captures
   that hold only a slice of the carrier. PAL and NTSC lines differ by
   0.44 µs, too little to see one line apart, so the standard is decided 8,
   16 and 32 lines apart, where they are 3.5 to 14 µs apart.
4. **Classes.** Line sync makes a region `analog_video`. Without it, a
   region that is continuous (duty 95 % or more), 2.5 to 26 MHz wide, 8 dB
   or more over the floor, constant-envelope and not dominated by one
   narrow carrier is `fm_unconfirmed` and reported at low confidence after
   three times the evidence (a scrambled or badly distorted link; turn
   these off with `--fpv-confirmed-only`). Everything else is ignored:
   bursty carriers (Wi-Fi), noise-like envelopes (OFDM video links), bare
   carriers.
5. **Tracking.** Observations within 4 MHz are one transmitter. Two dwells
   with line sync make a `detect`; three visits without it, after a report,
   make a `lost`. While scanning, only the captures that cover a
   transmitter's frequency count as visits, and the scan stays up to three
   more dwells on a carrier it has not yet confirmed. A carrier cut off by
   the edge of a capture is left to the hop that sees it whole, so its skirt
   does not become a ghost on the next channel.
6. **Names.** The measured centre is matched to the nearest plan channel
   within 4 MHz. Bands overlap (F8 and R7 are both 5880 MHz; A4 5805 and R5
   5806 are a megahertz apart), which no receiver can resolve, so
   `channels` lists every name and `channel_label` is the most common one
   (Raceband, then Fat Shark, A, B, E).

The line-rate check is rationed to keep CPU low: a confirmed transmitter is
re-checked every fifth dwell, and a carrier that keeps failing (an access
point that is always there) at a falling rate down to every eighth.

## Channel plans

| band | channels 1 to 8, MHz |
|---|---|
| A (Boscam A) | 5865 5845 5825 5805 5785 5765 5745 5725 |
| B (Boscam B) | 5733 5752 5771 5790 5809 5828 5847 5866 |
| E (Boscam E) | 5705 5685 5665 5645 5885 5905 5925 5945 |
| F (Fat Shark / ImmersionRC) | 5740 5760 5780 5800 5820 5840 5860 5880 |
| R (Raceband) | 5658 5695 5732 5769 5806 5843 5880 5917 |
| H | 5653 5693 5733 5773 5813 5853 5893 5933 |
| D (low race) | 5362 5399 5436 5473 5510 5547 5584 5621 |
| U | 5325 5348 5366 5384 5402 5420 5438 5456 |
| O | 5474 5492 5510 5528 5546 5564 5582 5600 |
| L (low band) | 5333 5373 5413 5453 5493 5533 5573 5613 |
| 1G2 (1.2/1.3 GHz) | 1080 1120 1160 1200 1240 1280 1320 1360 |

Band letters for the low bands differ between vendors (the 5362 MHz series
is "D" on some charts and "L" or "Low race" on others); these follow the
widely used chart cited below. A transmitter off every plan is still
detected and reported by its frequency. `xng_mode_fpv::channels::lookup`,
`nearest` and `aliases` are the lookup other modes use.

## Other detectors

What exists, what each does, and how xng relates to it. None of their code
is in xng (see the crate's PROVENANCE.md).

| project | what it does | licence |
|---|---|---|
| [PortaPack Mayhem, FPV Detect](https://github.com/portapack-mayhem/mayhem-firmware/wiki/FPV-Detect) | Steps a HackRF over the 40 channels of A/B/E/F/R measuring power in 750 kHz. A threshold crossing is verified with five looks and a comparison with the neighbouring channels, then locked with a hold counter. Its documentation says detection is power only and that Wi-Fi, wireless cameras and HDMI senders cause false locks. | GPL-3.0 |
| [OnAir, FPV video mode](https://github.com/adswill/OnAir/blob/main/docs/fpv.md) | Level of every channel (power within ±5 MHz, 8 dB over a learned floor), a scan that tunes to the strongest, then demodulates the picture and sound. Desktop application only; its command line receiver has no FPV mode. Its notes say it was tested on synthetic signals only. | GPL-3.0 |
| [rx5808-pro-diversity](https://github.com/pcarrigg/rx5808-pro-diversity) and other RX5808 scanners (RX5808-Quadfinder, DroneMesh FPV Drone Finder, SkySweep32) | The RX5808 receiver module's analog RSSI pin, read channel by channel: a band-scanner bar display and "auto search" for the strongest channel. RSSI must be calibrated per module. No check of what the signal is. | MIT / GPL-3.0 |
| [C5VRX](https://github.com/Twotoz/C5VRX) | An ESP32-C5 that demodulates analog video from its Wi-Fi radio's sample stream (48 channels, scan to the strongest centred signal). A receiver, not a detector. | GPL-3.0 |
| [drone-locator](https://github.com/peregrinefalc0n/drone-locator) (R. R. Matsar, University of Tartu thesis, 2024) | HackRF and a steered helical antenna: the direction of the strongest 20 MHz spectrum peak. A peak inside an FPV channel is assumed to be the drone. | - |
| [PySDR, "Analog FPV Video Signals"](https://pysdr.org/content/fpv_video.html) | Textbook chapter: FM-demodulates a recording and rasterizes it into a picture by hand. Source of the public off-air clip. | CC BY-NC-SA 4.0 |
| SigDigger, SDRangel (ATV demodulator), HackRF analog TV receivers | General analog TV receivers a person points at a known frequency. | GPL-3.0 |
| [layer400](https://layer400.com/features/) SENSE | Receiver feature on a HackRF: "local analog video previews" and RF fingerprints alongside Remote ID. No published method. | closed |

Every detector above decides on power. xng adds the line-rate check, which
is what makes a detection mean "analog video" instead of "something on that
channel".

## Benchmark

`bench/fpv/run.py` (details in [bench/fpv/README.md](../../bench/fpv/README.md))
runs xng and two models of the power rules above on the same synthetic
20 MS/s scenes: `channel-power` (750 kHz at the channel centre, 6 dB
threshold, four of five looks, 3 dB over neighbouring positions) and
`band-level` (±5 MHz, 8 dB over the floor). The models are our
implementation of those projects' documented rules, given the true noise
floor; they are not the projects' code, and no third-party detector could
be run on files (Mayhem is firmware, OnAir's FPV mode has no command line).
Carrier-to-noise is the carrier over the noise in 10 MHz; ten scenes per
point (PAL and NTSC, five seeds), 0.5 s each.

Detected on the right channel:

| C/N, dB | xng | channel-power | band-level |
|---|---|---|---|
| -9, -6 | 0 / 10 | 0 / 10 | 0 / 10 |
| -3 | **10 / 10** | 0 / 10 | 0 / 10 |
| 0, 3, 6 | 10 / 10 | 10 / 10 | 0 / 10 |
| 9, 12, 15 | 10 / 10 | 10 / 10 | 10 / 10 |

Reported as a transmitter when there is none (20 dB carriers on the channel,
five scenes each):

| scene | xng, as video | xng, unconfirmed | channel-power | band-level |
|---|---|---|---|---|
| noise only | 0 | 0 | 0 | 0 |
| Wi-Fi-like bursts (8 MHz, 40 % duty) | **0** | 0 | 5 | 5 |
| continuous OFDM video link (10 MHz) | **0** | 0 | 5 | 5 |
| bare carrier | **0** | 0 | 5 | 5 |
| constant-envelope hopper over 5 MHz | **0** | 5 | 5 | 5 |

The hopper is the one scene xng reports at all: as `fm_unconfirmed` with
confidence under 0.5, and not at all with `--fpv-confirmed-only`. PAL or
NTSC was right in 70 of 70 detections. A 12 dB transmitter with Wi-Fi
bursts 7 MHz below it was found and named in 5 of 5 scenes. The detector
ran at 4 times real time on one core of the cloud container (20 MS/s, a
transmitter and a bursty neighbour in view), 10 times on an empty band.

Off the air: the PySDR recording (NTSC, 5925 MHz, 10 MS/s, 50 ms) is
detected as `E7`, NTSC, line correlation 0.96, confidence 0.99
(`crates/xng-mode-fpv/tests/offair.rs`, run when
`bench/fpv/fetch-offair.sh` has fetched it).

## Limits and what is not verified

- One 50 ms off-air recording has been through the detector. Everything
  else is synthetic: the generator has no pre-emphasis, no multipath and an
  idealized camera. Real captures (several VTX models, 25 mW to 1 W, with
  range and with Wi-Fi nearby) belong in `xng-corpus` under `iq/fpv/`.
- Band scanning was tested against a simulated radio. No SDR has been
  retuned by this code yet; the 15 ms settling time is a guess from
  published HackRF and bladeRF figures and is a setting (`settle-ms`).
- Digital FPV links (DJI, HDZero, Walksnail) are not analog video and are
  ignored here by design; the drone link and DroneID modes cover them.
- A VTX with no camera sends a bare carrier, which is not reported.
- Not done: the 6.0/6.5 MHz sound subcarrier as a second confirmation,
  2.4 GHz and 3.3 GHz channel plans (carriers there are still found and
  reported by frequency), field rate (50/60 Hz) as a second PAL/NTSC vote,
  and a bearing from two antennas.
