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
while it lasts. A recording that ends before the second evaluation (a 1 s
file, say) is looked at again when it ends: it is cut into equal parts and a
link has to show in the first part by itself and still be on air in the last, so `xng decode -m drone-link` reports a
link from a file of about a second too.

| family | what | how it is recognised |
|---|---|---|
| `dji-ocusync` | DJI OcuSync / O3 / O4 video and control | OFDM with 15 kHz (or, on newer aircraft, 30 kHz) subcarrier spacing in the 2.4, 5.2 or 5.8 GHz band |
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

- **Barely verified off air.** One public set of chamber recordings (DJI
  Lightbridge, OcuSync and Wi-Fi drones) has been through it; see the
  benchmark below. The ExpressLRS, Crossfire, FrSky, FlySky and Spektrum
  rows have only seen synthetic signals.
- Only ExpressLRS has a published airtime table. Crossfire, FrSky, FlySky and
  Spektrum are matched on clock, width and band, with lower confidence; two
  systems with the same frame clock cannot be told apart.
- OcuSync is recognised as "LTE-like OFDM in a drone band" (15 kHz
  spacing, or 30 kHz on newer aircraft). Its narrow control side is
  reported as `dji-ocusync` too when it shows the 15 kHz spacing; that rule
  is an assumption about its waveform. Any other OFDM system with those
  spacings in the same bands would get the same name.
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

Last run (`bench/dronelink/results.json`): 69 synthetic captures and 19
off-air recordings.

### Off-air recordings

The Tampere University set (Vuorenmaa, Marin, Heino, Turunen, Riihonen,
"Radio-Frequency Control and Video Signal Recordings of Drones", Zenodo,
doi:10.5281/zenodo.4264467, CC BY 4.0): ten drones with their controllers in
an anechoic chamber, 16-bit IQ, 120 MS/s for 1 s at 2.44 GHz and 200 MS/s for
0.5 s at 5.8 GHz. `bench/dronelink/fetch_tampere.py` fetches it (8.6 GB) into
`$XNG_CORPUS/iq/drone-link/tampere/`.

| Recording | Link on air | xng | baseline |
|---|---|---|---|
| DJI Inspire 2, Matrice 100, Matrice 210, Phantom 4, Phantom 4 Pro Plus (11 files, 2.4 and 5.8 GHz) | Lightbridge | `dji-lightbridge`, video and control side, in all 11 | alarm (VIDEO_DIGITAL) in all 11 |
| DJI Mavic Pro | OcuSync | `dji-ocusync`, video (18 MHz, 15 kHz spacing) and control side | no alarm |
| DJI Mavic Mini | Wi-Fi in a 5 MHz channel | `wifi`, 5 MHz channel | no alarm |
| Yuneec Typhoon H at 2.4 GHz (2 files) | control link hopping over IEEE 802.15.4 channels | `yuneec` in both | no alarm |
| Parrot Disco, Parrot Mambo video, Yuneec Typhoon H at 5.7 GHz | ordinary 20 MHz Wi-Fi | no link; named from the beacon by the hand-off (below) | no alarm |
| Parrot Mambo control | Bluetooth Low Energy connection | no link; named from the advertised name by the hand-off (below) | no alarm |

The link rules name 15 of 19 recordings, and the hand-off to the frame
decoders names the other four; the baseline alarmed on 11 and names none. One recording (Inspire 2 at 2.4 GHz) also gave a second,
unexplained report: 0.3 ms bursts on a 3.5 ms clock as `fhss-control`.

The four the link rules do not name cannot be named from the signal shape. Their signals are
standard 802.11 OFDM in a 20 MHz channel and a standard Bluetooth LE
connection (7.5 ms interval over the 37 data channels): the same shape,
clock and width as a laptop or a headset, so a rule that fired on them would
fire on every access point and phone. What tells such a drone from a router
is in the frames, not the waveform: the vendor part of the MAC address and
the network name (Parrot's access points announce the model). That is a job
for the Wi-Fi and Bluetooth decoders, which read frames; this mode's part is
to recognise the traffic as Wi-Fi or Bluetooth and stay quiet.

So the mode hands that traffic over. While it runs, a burst shaped like
Wi-Fi on a Wi-Fi channel starts an 802.11 beacon receiver for that channel
(the `rid-wifi` decoder, cut out of the wide capture at 20 MS/s), and a burst
shaped like a Bluetooth advertisement on 2402, 2426 or 2480 MHz starts a
Bluetooth LE advertising receiver there (the `ble` decoder). What they
produce comes out of `drone-link` as ordinary drone messages: Remote ID and
`wifi_drone` sightings from Wi-Fi beacons, and Remote ID (Bluetooth 4
legacy advertising, through the `rid-bt` decoder) and `ble_drone` sightings
from Bluetooth advertisements. Sightings are for access points and devices
whose name or address block is a drone maker's (RID-WIFI.md, BLUETOOTH.md).
Remote ID over Bluetooth long range (Coded PHY) is not received this way;
the `ble5` mode does that. Other
Wi-Fi and Bluetooth traffic is decoded and dropped.

The cost is bounded: at most three Wi-Fi receivers at once, a receiver that
decodes no good frame for 5 s (Wi-Fi) or 10 s (Bluetooth) is stopped and its
channel left alone for a minute, and a capture narrower than 20 MS/s starts
no Wi-Fi receiver. The whole channel has to be inside the capture (its
centre plus 9.5 MHz for Wi-Fi within 49% of the rate either side), so a
20 MS/s capture must be centred on the Wi-Fi channel and a wider one covers
the channels that fit. A fourth busy Wi-Fi channel waits until one of the
three receivers goes idle. A receiver sees the capture from the block in
which its first burst was measured, so a beacon or advertisement that is
sent once and never again can be missed; these repeat many times a second. The code is `src/drone_handoff.rs`.

With the hand-off, the four recordings come out of `drone-link` as:

| Recording | Receivers started | Frames with a good check | Reported |
|---|---|---|---|
| Parrot Disco | Wi-Fi ch 6 | 548 | `wifi_drone` Parrot Disco |
| Parrot Mambo video | Wi-Fi ch 1, Bluetooth x3 | 1535 Wi-Fi, 17 Bluetooth | `wifi_drone` and `ble_drone` Parrot Mambo |
| Parrot Mambo control | Wi-Fi ch 1, Bluetooth x3 | 78 Wi-Fi, 45 Bluetooth | `wifi_drone` and `ble_drone` Parrot Mambo |
| Yuneec Typhoon H at 5.7 GHz | Wi-Fi ch 136 | 207 | `wifi_drone` Yuneec CGO3+ camera |

All 19 recordings are now named in one pass: 15 by the link rules and 4 by
the hand-off. On the other 15 the hand-off started a receiver in 8 (other
people's Wi-Fi and Bluetooth, and DJI video that is 10 to 20 MHz wide) and
reported nothing, which is the wanted result. A test in
`src/drone_handoff.rs` checks each row's `sightings` in the manifest when
`XNG_CORPUS` is set. It skips rows whose recording is not on disk, so a
pass only covers the files that were fetched (all 19 for the numbers here),
and it reads cs16 only: a row in another format that expects sightings
fails rather than passes unread. Decoding a recording costs about the same as before
(8 to 24 s per file on four cores; these files are 120 and 200 MS/s).

### A second set: UCLA UAVSig

The Lightbridge rules were written from the Tampere files, so they needed a
set they had not seen. UAVSig (UCLA, doi:10.25346/S6/LVRRAE, CC0, 50 MS/s at
2443.5 MHz, 1 s files) has four DJI Matrice 100 and their controllers. Six
files were run (empty band, one and four controllers, one and two drones):

| File | On air | xng |
|---|---|---|
| no transmitter | nothing | nothing (no false alarm) |
| 1 controller, 4 controllers | Lightbridge control uplink, 1.2 MHz bursts | nothing |
| 1 drone (two files) | Lightbridge video, 9.5 MHz | `ofdm-video` at 9.47 MHz, not named Lightbridge |
| 2 drones | two Lightbridge videos side by side | one `ofdm-video` 19.5 MHz wide |

So on this set the drone video is found but not named, and the controller is
missed. The widths match the Tampere measurements (9.5 and 1.2 MHz). The
timing does not: every named family here is confirmed by its packet clock,
and these files have none. The authors note that the receiver dropped
sample segments at random, and it shows: the controller's bursts are 6.3 to
8 ms apart with no period that more than 10% of them fold onto, where a
real hopping clock is exact. A rule loose enough to pass here would also
fire on Bluetooth, so none was added. Two things follow: a radio that drops
samples will make this mode miss control links, and the Lightbridge rules
still have no clean second recording behind them.

### A third set: DRFF-R2 (newer DJI aircraft)

The OcuSync video rule (15 kHz spacing) was in place before any recording
was seen, but had only one aircraft behind it (Mavic Pro). DRFF-R2 (Science
Data Bank, doi:10.57760/sciencedb.36815, CC BY 4.0, 100 MS/s, 1.4 s files,
outdoors at 5.745 GHz and indoors at 2.437 GHz) has eight newer DJI models.
One hovering recording per model and the two empty-band recordings were run
first, with nothing changed:

| Recording | xng, as it was |
|---|---|
| Mavic 3, Mavic 3C, Mavic Air 2, Air 2S, Mini 3 Pro | `dji-ocusync` (15 kHz spacing, 9 to 25 MHz wide) |
| Mavic 3S, Mini 4 Pro, Mini 5 Pro | found, but only as `ofdm-video`: 18 MHz wide with 30 kHz spacing |
| indoor and outdoor, no drone | nothing (no false alarm; the indoor file has 1568 bursts of other traffic) |

So five of eight were named blind and three were found without a name. The
three all measure the same thing, a downlink with twice the subcarrier
spacing, so a second rule now names OFDM with 30 kHz spacing in a drone band
`dji-ocusync` (variant "... 30 kHz spacing", confidence 0.55 to 0.75). That
rule is a fit to these three aircraft.

It was then run on 13 recordings it was not written from (the same aircraft
cruising and landing, and indoors at 2.437 GHz among Wi-Fi): 11 named, 2
missed. The two misses were not the rule. In flight the measured width of
the carrier moves by a megahertz or two from one evaluation to the next, the
link id carries that width, and a link whose id changed was never seen twice
in a row. A wide link now keeps the id it was first given while its family,
centre and width stay close. With that, 13 of 13 are named.

Read this with care: the names in the table are the data set's labels; the
aircraft sit tens of metres from the receiver with 35 to 50 dB of signal;
and among Wi-Fi the one downlink is often reported as several entries
(pieces 4 to 18 MHz wide) because overlapping Wi-Fi frames cut it up. The
recordings are about 0.5 GB each and are not in xng-corpus.

### Control links with no recording

ExpressLRS, Crossfire, FrSky, FlySky and Spektrum are still tested on
synthetic signals only. A second search (2026-12-12) found no public IQ
recording that can be fetched: the sets that include hobby transmitters are
either short vectors (Noisy Drone RF, 16384 samples), spectrogram images
(Mendeley LoRa controller set), oscilloscope captures behind a login (IEEE
DataPort) or on request (CageDroneRF). A recording from a real transmitter
is still the way to close this: 5 to 10 s at 20 MS/s or more, centred near
2440 MHz (or 915/868 MHz for Crossfire and ExpressLRS 900), transmitter
bound and on.

Read this with care too:

- The Lightbridge rules (9.5 MHz video bursts of 10 ms on a 14 ms frame,
  1.2 MHz control bursts on the same frame), the OcuSync control row (two
  0.5 ms bursts per 10 ms), the 5 MHz Wi-Fi rule and the Yuneec 802.15.4
  hopping rule were written from these
  recordings. They were not known before, so the 15 are a fit to this set,
  not a blind test. Only the OcuSync video detection (15 kHz spacing) was in
  place beforehand, and it worked on the first real signal once the
  extractor fixes below were in.
- An anechoic chamber with the controller beside the receiver gives 45 to
  60 dB of signal. Nothing here says how the rules hold at range or among
  other traffic.
- Each recording is 0.5 or 1 s, shorter than the two one-second
  evaluations the live mode needs. The benchmark evaluates such a file
  three times over its length; the mode itself now splits a short stream in
  two when it ends (see "What it reports").
- 120 and 200 MS/s run at 0.15 to 0.3 times real time on four cores. These
  files are for scoring, not a rate the mode can follow live.

What the recordings changed in the detector:

- A strong transmitter's skirts (spectral regrowth 30 dB down, 40 MHz wide)
  were read as part of the signal and swallowed the control hops beside it.
  Bins more than 25 dB under a frame's peak now count only where they stand
  8 dB out of their surroundings.
- Control links were named ExpressLRS when their bursts merely sat on a
  multiple of an ExpressLRS clock (the OcuSync and Lightbridge uplinks did).
  A table row now needs at least 40 % of its packet slots filled, scaled for
  the part of the band the capture sees.
- The receiver's DC offset made hundreds of weak bursts at the capture
  centre; those are dropped.
- A wide link's id came from the mean centre of its bursts and flipped
  between two values, which blocked confirmation; it now uses the median.

### Synthetic captures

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
More recordings, at range and of the families with no recording yet
(ExpressLRS, Crossfire, FrSky, FlySky, Spektrum), are the test that counts.
