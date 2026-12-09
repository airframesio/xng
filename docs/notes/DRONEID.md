# DJI DroneID — implementation notes

`xng-mode-droneid`, `--mode dji-droneid` (also `droneid`, `dji`, `ocusync`).

DroneID is DJI's own identification broadcast. It predates standard
Remote ID and is separate from it (Open Drone ID is `xng-odid`): an
unencrypted record with the airframe serial, the drone's position,
height and velocity, the position of the pilot's phone, and the home
point. DJI's AeroScope receivers were built to read it. It is sent two
ways:

- **OcuSync** drones (Mini 2, Mavic Air 2, Air 2S, Mavic 2, Mavic 3,
  FPV, Matrice 30/300 ...) send a 0.6 ms OFDM burst roughly every 600 ms
  on one of thirteen fixed channels at 2.4 and 5.8 GHz.
- **Wi-Fi** drones (Spark, Mavic Air, Mavic Mini, Mini SE, Phantom 3/4
  Wi-Fi links) carry the same record in a vendor element of their
  802.11 beacons.

Sources for every fact are in
[`crates/xng-mode-droneid/PROVENANCE.md`](../../crates/xng-mode-droneid/PROVENANCE.md).

## Status

| Piece | State |
|---|---|
| OcuSync burst search, sync, demodulation | done, any capture rate from 10 MS/s |
| LTE turbo code, rate matching, CRC-24A, scrambler | done, soft decision |
| Telemetry record versions 1 and 2, flight purpose record | done |
| Wi-Fi beacon element (`wifi.rs`, `WifiDroneIdDecoder`) | done, fed by `xng wifi` (pcap/pcapng or a monitor-mode interface); tested on synthetic beacons only, no public DJI Wi-Fi capture found yet |
| `MessageBody::Drone` output (`protocol = "dji_droneid"`), dashboard Drones layer | done |
| Sighting of bursts that do not decode | done (`kind = "burst"`) |
| Hopping across the thirteen channels with one SDR | not yet: one session watches the channels given |
| Newer airframes whose DroneID payload is encrypted | sighting only |

## Hardware

The burst is 9 MHz wide, so the SDR must deliver at least 10 MS/s at
2.4 or 5.8 GHz: HackRF One, USRP B2xx, bladeRF, LimeSDR, AntSDR E200,
Airspy R2 (10 MS/s) with a 2.4 GHz downconverter. An RTL-SDR cannot do
this. 15.36 MS/s is the native rate and needs no resampling.

```bash
# One channel, native rate
xng listen --mode dji-droneid -r 15360000 -c 2429.5M --channels 2429.5 --http 0.0.0.0:8080

# A recording made at 50 MS/s centered on 2437 MHz
xng decode --mode dji-droneid -f cf32 -r 50000000 -c 2437M --channels 2429.5,2444.5 capture.cf32
```

Channels (MHz): 2399.5, 2414.5, 2429.5, 2444.5, 2459.5, 2474.5, 5741.5,
5756.5, 5771.5, 5786.5, 5801.5, 5816.5, 5831.5. The drone picks one and
moves now and then; it often sits in the band its video link is not
using. A capture of 30.72 MS/s or more can hold two neighbouring
channels.

Wi-Fi drones need no SDR: `xng wifi --pcap capture.pcap` or
`xng wifi --iface wlan1` reports DroneID elements alongside Remote ID.

For a recording whose tuning is unknown:

```bash
cargo run --release -p xng-mode-droneid --example droneid_decode -- capture.cf32 50e6 auto
```

## Pipeline

```
capture IQ ─ mix to channel ─ low-pass ─ resample to 15.36 MS/s
   └ matched filter for the first Zadoff-Chu symbol (FFT cross-correlation
     over every sample, normalized by the energy under it)
       └ per hit: fractional carrier offset from the cyclic prefixes
                  whole-carrier offset where both Zadoff-Chu symbols agree
                  timing from the channel's phase slope
                  channel = the two Zadoff-Chu estimates, smoothed, interpolated
                  QPSK soft bits, descrambled
           └ rate de-matching ─ turbo decode (max-log-MAP, ≤ 8 iterations, CRC-24A stop)
               └ frame length + CRC-16 ─ record ─ MessageBody::Drone
```

Points worth knowing:

- **Search by shape, not by power.** The matched filter output divided
  by the signal energy under it is about SNR/(1+SNR) on a burst and
  1/1024 on anything else, so the threshold (0.03) does not depend on
  gain or on how busy the band is, and Wi-Fi traffic does not trigger it.
- **Carrier offset and timing are entangled** on a single Zadoff-Chu
  symbol: the sequence shifted by one carrier looks like itself delayed.
  The two sync symbols have different roots, so the decoder picks the
  whole-carrier offset at which their channel estimates agree. Offsets of
  ±6 carriers (±90 kHz, 15 ppm at 5.8 GHz) are searched.
- **Eight- and nine-symbol bursts** decode alike: everything is placed
  relative to the first Zadoff-Chu symbol and the first symbol carries no
  data. The last symbol's prefix length differs between descriptions, so
  when the first reading fails the decoder retries with the last symbol
  read 8 samples earlier.
- **A burst that is found but does not decode** (two strong, mutually
  consistent sync symbols, turbo code not converging) is reported as a
  `burst` sighting with frequency, level and SNR and the id
  `undecoded-<MHz>MHz`. That is what a newer airframe with an encrypted
  payload looks like, and also a collision.

## Output

`MessageBody::Drone { protocol: "dji_droneid", kind, details }` with
`kind` = `flight_info`, `flight_purpose`, `burst` or `unknown`. Common
keys used: `id` (serial, else the pilot account UUID), `serial`,
`transport` (`ocusync` / `wifi`), `sender` (Wi-Fi), `ua_type`,
`description`, `status` (`ground` / `motors_on` / `airborne`), `lat`,
`lon`, `alt_baro_m`, `height_m`, `speed_mps`, `vspeed_mps`, `track_deg`,
`operator {lat, lon}`. Own keys: `model`, `product_type`, `version`,
`sequence`, `heading_deg`, `pitch_deg`, `roll_deg`, `home {lat, lon}`,
`app_time_ms`, `uuid`, `v_north_mps`, `v_east_mps`, `altitude_raw`,
`height_raw`, `state_info`, `state {…}`, and for the purpose record
`drone_name`, `flight_purpose`.

Fields the record flags invalid are left out; a position of 0, 0 is
"no fix" and is left out. `signal` carries burst RSSI (dBFS), SNR and
carrier offset; `decode.fec_corrected` is the number of channel bit
errors the turbo code repaired; `raw` is the frame (length, record,
CRC-16).

## Measured

Loopback (`cargo test -p xng-mode-droneid --test loopback -- --ignored
--nocapture sensitivity_curve`), SNR over the 15.36 MHz sampled band,
40 bursts per point, half of them eight-symbol:

| SNR | decoded |
|---|---|
| −6 dB | 1/40 (all 40 still reported as sightings) |
| −5 dB and up | 40/40 |

Off-air corpus (airframesio/xng-corpus `iq/dji-droneid/`, read through
`XNG_CORPUS`; or `bench/fetch-droneid.sh` for the public upstream copies;
then `cargo test -p xng-mode-droneid --test corpus`):

| Recording | Bursts present | xng |
|---|---|---|
| DroneSecurity `mini2_sm` (Mini 2, 50 MS/s) | 10 | 10 |
| DroneSecurity `mavic_air_2` (Mavic Air 2, 50 MS/s, two channel offsets) | 4 | 4 |

Against the reference (`bench/droneid-compare.sh`, 2026-12-08): the
RUB-SysSec/DroneSecurity offline receiver at commit `9ff8198`, run
unmodified on the same files at its defaults. Records with a good CRC:

| Recording | Bursts present | xng | DroneSecurity |
|---|---|---|---|
| `mini2_sm` | 10 | 10 | 7 (10 found; 2 CRC errors, 1 not demodulated) |
| `mavic_air_2` | 4 (3 telemetry, 1 flight purpose) | 4 | 1 (3 found) |

With white noise added to `mini2_sm` (SNR of the bursts over the 50 MS/s
band; three noise seeds per level, ten bursts each):

| Added-noise SNR | xng | DroneSecurity |
|---|---|---|
| 15 dB | 10, 10, 10 | 4, 5, 4 |
| 10 dB | 10, 10, 10 | 0, 3, 0 |
| 5 dB to −8 dB | 10, 10, 10 | 0, 0, 0 |
| −9 dB (one seed) | 10 | not run |
| −10 dB | 9, 9, 9 with the channel offset given; 0 when xng has to find the channel itself | 0, 0, 0 |

Caveats: the reference ran on Python 3.13 with current NumPy/SciPy rather
than the versions its requirements file pins (a launcher restores the
NumPy aliases it uses), which may cost it something; it is the only
reference run so far (proto17's Octave chain and samples2djidroneid need
Octave/Docker and were not run); and both recordings are strong, clean
captures, so the weak-signal comparison is with synthetic noise, not
real interference. xng's edge at low SNR is expected by design: it finds
bursts with a normalized matched filter where the reference gates on
energy, and it feeds soft decisions to the turbo decoder.

Speed, one core of a cloud x86 VM: 15.36 MS/s native input about 4×
real time; a 20 MS/s capture with an offset channel about 2× real time.

## Follow-ups

- Wi-Fi DroneID from SDR IQ: `xng wifi` feeds the decoder, the
  `rid-wifi` SDR session does not yet. Note that "enhanced Wi-Fi" DJI
  links use 5 and 10 MHz wide channels that an ordinary adapter (and a
  20 MHz DSSS receiver) will not demodulate.
- A hopping/scanning session that walks the thirteen channels and locks
  to the one in use, as the reference live receivers do.
- More recordings: weak signals, 5.8 GHz, Mavic 2 (eight symbols),
  Mavic 3 / O3 airframes, Wi-Fi beacons (pcap).
