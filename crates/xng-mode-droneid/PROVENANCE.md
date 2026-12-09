# Provenance — xng-mode-droneid

Native decoder for **DJI DroneID**, the identification broadcast DJI
drones send alongside (and before) standard Remote ID. There is no public
specification. Every protocol fact here comes from published reverse
engineering; the code in this crate was written for xng from those facts
and from the 3GPP specifications the waveform borrows. No decoder code
was copied.

## References

| Project | License | What it does | Used for |
|---|---|---|---|
| [proto17/dji_droneid](https://github.com/proto17/dji_droneid) @ `7c6ddda` | MIT | Octave/MATLAB burst demodulator for the DJI Mini 2 plus a C++ turbo/rate-matching step built on turbofec; also a burst generator | Waveform facts (see below). The first public description of the OcuSync burst |
| [RUB-SysSec/DroneSecurity](https://github.com/RUB-SysSec/DroneSecurity) @ `9ff8198` and the paper *Drone Security and the Mysterious Case of DJI's DroneID* (NDSS 2023) | AGPL-3.0 | Python live/offline receiver for USRP at 50 MS/s, decodes Mini 2 / Mavic Air 2 / Mavic 2 | Facts only: frequencies searched, the eight-symbol variant on older airframes, field names of the telemetry record. Source of the two public off-air recordings in the corpus |
| [anarkiwi/samples2djidroneid](https://github.com/anarkiwi/samples2djidroneid) @ `e9895af` | Apache-2.0 | Wraps proto17's Octave scripts in Docker to decode a recording to JSON | Facts only: usable sample rates, its field table (which disagrees with the others on two orderings, see below) |
| [Kismet](https://github.com/kismetwireless/kismet) `dot11_ie_221_dji_droneid` | GPL-2.0 | Parses the DroneID element of Wi-Fi beacons | Facts only: element OUI `26:37:12`, header bytes, record types `0x10`/`0x11`, version 1 vs 2 field lists, status bits, product type codes |
| Department 13, *Anatomy of DJI's Drone ID Implementation* (white paper, 2017) | — | Describes the Wi-Fi beacon record and the coordinate scaling | Coordinate scale (radians × 10⁷) |
| C. Bender, *DJI drone IDs are not encrypted* ([arXiv:2207.10795](https://arxiv.org/abs/2207.10795)) | — | Independent analysis of both the Wi-Fi and OcuSync forms | Cross-check of the OFDM numerology, scrambler seed and record types |
| 3GPP TS 36.211 §7.2, TS 36.212 §5.1.1, §5.1.3.2, §5.1.4.1 | — | LTE Gold sequence, CRC-24A, turbo code with QPP interleaver, rate matching | `gold.rs`, `turbo.rs` are written from these sections |

Other receivers that exist and were surveyed but not used as sources:
DJI AeroScope (the commercial receiver this broadcast was made for),
[alphafox02/antsdr_dji_droneid](https://github.com/alphafox02/antsdr_dji_droneid)
(AntSDR E200 firmware; binary FPGA image, output format only),
[DroneDefence/dji_droneid_antsdr](https://github.com/DroneDefence/dji_droneid_antsdr)
(a port of proto17 to the AntSDR), and
[bkerler/dji_droneid](https://github.com/bkerler/dji_droneid) (a fork of
proto17).

## Facts taken from the references

- **Numerology** (proto17, confirmed by the NDSS paper): 15 kHz carriers,
  600 occupied plus an empty DC, native rate 15.36 MS/s with a 1024-point
  FFT; nine symbols, cyclic prefix 80 samples on the first and last and 72
  on the rest; the fourth and sixth symbols are Zadoff-Chu sequences of
  length 601 with roots 600 and 147 and the middle element dropped; the
  other symbols are QPSK. Older airframes leave out the first symbol.
- **Coding** (proto17): the first symbol is the scrambler run over zeros;
  the six data symbols carry 7200 bits scrambled with the LTE Gold
  sequence seeded with `0x12345678`; underneath is one LTE turbo code
  block of 1408 bits rate-matched to 7200 (redundancy version 0), ending
  in CRC-24A.
- **Frame** (proto17, DroneSecurity, Kismet): first byte is the length,
  then type and version; CRC-16 with the reflected CCITT polynomial and
  initial value `0x3692` over everything before it; little-endian fields.
- **Channels** (proto17 README, DroneSecurity receiver, Bender): 2399.5,
  2414.5, 2429.5, 2444.5, 2459.5, 2474.5 MHz and 5741.5 to 5831.5 MHz in
  15 MHz steps. Burst period about 600 ms.

## Where the references disagree, and what xng does

The references do not agree on the telemetry record, and Kismet's source
says outright that it cannot validate the fields past the position. xng
settles each point against the off-air frames in `tests/vectors.rs`
(decoded by xng from the DroneSecurity recordings):

| Point | References | xng | Evidence |
|---|---|---|---|
| Order of the two 16-bit fields after the position | altitude, height (DroneSecurity, Kismet v1) / height, altitude (proto17, samples2djidroneid) | altitude, height | Mavic Air 2 in flight: the first stays at 141 while the second climbs |
| Units of those fields | feet for both (DroneSecurity) / raw (others) / "height ÷ 10" (Kismet comment) | altitude in metres, height in decimetres | 141 m is the elevation of the recording site; the height rises 0.8 m in 1.8 s at a reported 0.28 m/s climb. Read as feet the drone would be 43 m above sea level in a city at 140 m |
| Pilot position order | latitude, longitude (all but one field table) | latitude, longitude | Drone, pilot and home decode to within 30 m of each other |
| Home position order | longitude, latitude (DroneSecurity, Kismet) / latitude, longitude (samples2djidroneid) | longitude, latitude | Same |

Still unverified, because no public recording exercises them: the
version 1 layout over OcuSync, pitch/roll scaling, whether "altitude" is
barometric or GNSS-derived (xng reports it as `alt_baro_m`; it is above
sea level, not above the ellipsoid), and the text fields of the flight
purpose record over OcuSync (the Mavic Air 2 sends binary filler there).
`altitude_raw` and `height_raw` are always in the output so a reader can
apply a different reading.

## What is xng's own

The receiver design is not taken from any reference: the normalized
matched-filter search over every sample (the references gate on energy
or correlate without normalization), using both Zadoff-Chu symbols to
separate carrier offset from timing, channel estimation with noise
estimate, soft-decision max-log-MAP turbo decoding with CRC early stop
(the references feed hard decisions to turbofec), the second reading of
the last symbol for the short-prefix variant, the wideband offset finder
(`scan.rs`), and running from any capture rate of 10 MS/s and up.

## Test data

- `tests/loopback.rs`: bursts from the crate's own modulator through
  noise, carrier offset, multipath and resampling.
- `tests/vectors.rs`: frames decoded off the air (above).
- `tests/corpus.rs` + `tests/corpus.tsv`: the two DroneSecurity sample
  recordings, fetched by `bench/fetch-droneid.sh` and not redistributed
  (their repository is AGPL-3.0).
