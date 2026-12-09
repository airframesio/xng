# Provenance: xng-mode-dronelink

Clean-room detector for encrypted and proprietary drone links. No detector
code was copied or ported. Nothing in this crate reads payload: it measures
the shape of a signal (bandwidth, burst length, packet clock, hop set, OFDM
symbol length) and compares it with public descriptions of each link.
Protocol facts are not copyrightable; the implementation, the synthetic
signal generator and the tests are original.

## Where the signal facts come from

| Fact | Source |
|---|---|
| ExpressLRS packet rates, TX durations and intervals (the airtime table in `classify::RC_LINKS`) | ExpressLRS documentation, "Signal Health" (expresslrs.org/info/signal-health) |
| ExpressLRS radios: SX128x LoRa at 812.5 kHz / FLRC on 2.4 GHz, SX127x LoRa at 500 kHz on 868/915 MHz | ExpressLRS documentation and Semtech SX1280 / SX1276 data sheets |
| DJI OcuSync is LTE-like OFDM: 15.36 MS/s for a 10 MHz carrier (15 kHz subcarrier spacing), LTE normal cyclic prefix (144/2048), 10/20/40 MHz carriers in the 2.4 and 5.8 GHz bands | proto17/dji_droneid wiki; Schiller et al., "Drone Security and the Mysterious Case of DJI's DroneID", NDSS 2023 (text only) |
| 802.11 OFDM symbol lengths (3.2 µs, 12.8 µs) | IEEE 802.11-2020 |
| Bluetooth BR/EDR 625 µs slots, one/three/five-slot packets, 79 channels | Bluetooth Core Specification |
| Crossfire 150 Hz FSK / 50 Hz LoRa, FrSky ACCST 9 ms, FlySky AFHDS 2A 3.85 ms and AFHDS 1.46 ms, Spektrum DSMX 11/22 ms with each frame sent twice | vendor manuals and the public protocol notes of the DIY Multiprotocol TX Module and Deviation projects (documentation only) |

Only the ExpressLRS rows carry a published airtime. The other families are
matched on packet clock, width and band alone, score lower, and have not been
checked against an off-air recording.

## Reference tools (read for method and behaviour, never for code)

These are the open drone-band detectors found; see `docs/notes/DRONELINK.md`
for what each does. Only their documentation was read.

- MaxBond7/sdr-scanner (GPL-3.0): README.
- PiMo131/AerixRF (no licence stated): README.
- alphafox02/WarDragon: `docs/software/detection-capabilities.md` (DragonSig
  itself is a closed binary).
- Olafseisler/dji-drone-detector: README.
- sgluege/noisy-drone-rf-signal-classification-v2 and its paper
  (arXiv:2406.18624): method and data set description.

`bench/dronelink/baseline.py` is a small detector written for the benchmark
from the method those READMEs describe. It is not any of those tools and
contains none of their code.

## Verification posture: mostly synthetic, one off-air set

Tests and the synthetic benchmark come from `modulate.rs`: signals with the
documented shape and random payload, in white noise.

Off air, the detector has been run on the Tampere University recordings
(doi:10.5281/zenodo.4264467, CC BY 4.0; ten drones in an anechoic chamber).
Four things in `classify.rs` are measurements from those recordings, not
from any document: the DJI Lightbridge frame (14 ms; 9.5 MHz video bursts of
10 ms; 1.2 MHz control bursts), the DJI OcuSync control uplink (two 0.5 ms,
1.1 MHz bursts per 10 ms) and Wi-Fi in a 5 MHz channel on the DJI Mavic Mini
(78.125 kHz subcarrier spacing), and the Yuneec Typhoon H control link
(2.4 MHz bursts hopping over the IEEE 802.15.4 channel raster). Each rests on one to five aircraft of one
generation, at chamber signal levels. The control-link families of the table
(ExpressLRS, Crossfire, FrSky, FlySky, Spektrum) have still never been
checked against a recording.
