# FANET (Flying Ad-hoc Network)

FANET is the open LoRa network that paraglider and hang glider
instruments, UAV trackers, weather stations and ground stations use to
tell each other where they are. xng receives it with its native LoRa
receiver (`crates/xng-mode-lora`) and decodes every frame type of the
public specification in `crates/xng-mode-lora/src/fanet.rs`.

| Zone | Frequency | Bandwidth | Preset |
| --- | --- | --- | --- |
| Europe (default), India 866.2 MHz | 868.2 MHz | 250 kHz | `fanet-eu` |
| Americas, Australia, New Zealand | 920.8 MHz | 500 kHz | `fanet-us` |
| Korea / Asia 923.2 MHz, Israel 918.5 MHz | 923.2 / 918.5 MHz | 125 kHz | `fanet-as` |

Always SF7, explicit header, payload CRC, sync word 0xF1. The coding rate
(4/5 to 4/8, raised by devices as the channel gets busy) is read from each
frame's header.

## Usage

```sh
# Europe
xng listen --sdr driver=rtlsdr --mode fanet -r 1000000 -c 868.2M \
    --channels 868.2 --http 0.0.0.0:8080

# Americas / Australia / New Zealand
xng listen --sdr driver=rtlsdr --mode fanet -r 1000000 -c 920.8M \
    --channels 920.8
```

The preset follows the channel frequency. `--lora-preset fanet-eu|fanet-us|fanet-as`
and `--lora-bw` override it. `xng scan --mode fanet` surveys 868.2 and
920.8 MHz. FANET shares 868.2 MHz with ADS-L, so one capture can feed a
`fanet` and an `ads-l` session together. An `ads-l` session on 868.2
or 920.8 MHz also decodes FANET by itself and reports it as ADS-L
messages with `protocol: "fanet"` (see [ADSL.md](ADSL.md)); that path has
its own, smaller parser (`fanet_adsl.rs`) and field names. The `fanet`
mode described here is the full one: every frame type, the FANET tab, and
UAVs in the Drones layer.

Without a radio:

```sh
cargo run -p xng-mode-lora --release --example gen_fanet_iq -- fanet.cf32
xng decode fanet.cf32 -m fanet -r 1000000 -c 868.2M --channels 868.2
```

## What is decoded

Every frame gives the sender's address (`MMIIII`: manufacturer byte and
device id, the form OGN shows), the manufacturer name, the forward bit and,
from the extended header, the ack request, unicast destination, signature
and geo-forward flag.

| Type | `kind` | Fields |
| --- | --- | --- |
| 0 | `ack` | header only |
| 1 | `tracking` | position, altitude, aircraft type (paraglider, hang glider, balloon, glider, powered aircraft, helicopter, **UAV**), online-tracking flag, speed, climb, heading, turn rate, QNE offset and QNE altitude |
| 2 | `name` | name (UTF-8 or ISO 8859-1) |
| 3 | `message` | subheader, text, destination |
| 4 | `service` | gateway and remote-configuration flags, position, temperature, wind direction / speed / gusts, humidity, pressure, battery |
| 5 | `landmarks` | time to live, layer, wind sectors, and the shape: text, line, arrow, area, circle, 3D line, 3D area, 3D cylinder, with compressed coordinates expanded |
| 6 | `remote_config` | acknowledge, request, position, geofence, broadcast-reply slots |
| 7 | `ground_tracking` | position, state (walking, vehicle, landed well, need a ride, need medical help, distress call ...), online-tracking flag |
| 8, A | `hw_info` | device type by manufacturer (Skytraxx, Naviter, Skybean ...), firmware build date, experimental flag, uptime, ICAO address, reported RSSI, ping requests |
| 9 | `thermal` | position, altitude, confidence, average climb, wind |

Frames that are shorter than their type needs are reported with
`error: "truncated"` and no invented values. Positions outside the globe
are flagged `position_valid: false`. Signatures are shown, not verified
(they use a key shared between the devices).

## Outputs

Messages carry `mode: fanet`, a `kind` and `details`, plus the `lora`
object (SF, bandwidth, coding rate, sync word, preset, SNR, carrier
offset). They go to every output except the Airframes feed.

On the web dashboard each device that has reported a position is a beacon
on the map: an aircraft icon by type and heading for trackers (a drone icon
for UAVs), a person for ground tracking, a wind sign for weather stations.
The popup and the **FANET** tab show address, name, type, maker, altitude,
speed, climb, weather, last text message and SNR. Names are remembered for
a day, so a device is labelled even when its name frame came first. A
ground state of "need medical help" or a distress call also raises a
cross-mode alert.

### UAVs as drones

A tracker that flies as aircraft type 7 (UAV) is also reported in the
common drone schema, as a second message with a `drone` body and
`protocol: fanet`, so it sits in the dashboard's **Drones** layer and tab
next to Remote ID detections. The message carries `id` (the FANET address),
`transport: lora`, `ua_type: uav`, `description` (the device name once
heard), `status`, `lat`, `lon`, `alt_msl_m`, `alt_baro_m` when the QNE
offset is sent, `speed_mps`, `vspeed_mps` and `track_deg`. Name, hardware
info and ground tracking frames from a device already seen flying as a UAV
update the same drone. A device that later reports another aircraft type
stops being reported as one. FANET has no operator position and no serial
number, so those keys are never set. On the map the drone marker replaces
the FANET beacon for that device; the FANET tab still lists it.

## Reference decoders

Read for protocol facts and behavior only. No code was copied or ported;
two of them publish no license at all.

| Project | What it is | License | FANET coverage | Notes |
| --- | --- | --- | --- | --- |
| [3s1d/fanet-stm32](https://github.com/3s1d/fanet-stm32) | Skytraxx's reference firmware and the protocol specification (`protocol.md`) | none published | MAC layer, tracking and ground tracking encode, serial `#FNF` reports | The specification xng follows. Payloads are passed to the host undecoded |
| [gereic/GXAirCom](https://github.com/gereic/GXAirCom) | ESP32 instrument and ground station, feeds OGN | none published | Types 1, 2, 3, 4, 7 | Heading scaled by 360/255 where the specification says 360/256 (up to 1.4 degrees off); service frames need an exact length and always a position; names and messages over 66 bytes dropped |
| [lyusupov/SoftRF](https://github.com/lyusupov/SoftRF) | Multi-protocol tracker firmware | GPL-3.0 | Type 1 only, no extended header | Heading by 360/256 as specified |
| [OGN receiver (rtlsdr-ogn)](http://wiki.glidernet.org/) | SDR ground station software, the only other SDR receiver of FANET found | closed binary | Tracking, names, weather to APRS (`OGNFNT`) | Output format documented in [glidernet/ogn-aprs-protocol](https://github.com/glidernet/ogn-aprs-protocol) |
| [glidernet/python-ogn-client](https://github.com/glidernet/python-ogn-client) | Parser for the OGN APRS stream | AGPL-3.0 | The `OGNFNT` beacons the receivers above produce | Decoded data only, no radio frames |
| [tapparelj/gr-lora_sdr](https://github.com/tapparelj/gr-lora_sdr) | GNU Radio LoRa transceiver | GPL-3.0 | LoRa physical layer only | The reference SDR LoRa receiver; FANET payloads would still need a decoder |
| Semtech SX1276 data sheet | The radio inside most FANET devices | n/a | Physical layer | Gives the SNR limit of -7.5 dB at SF7 used as the sensitivity yardstick |

[layer400.com](https://layer400.com) was checked for ideas as well. Its
public page covers Remote ID and ADS-B and says nothing about FANET.

Compared with these, xng decodes all eleven frame types (the firmware
decoders handle one to five), follows the specification's scaling, accepts
gateway-only service frames, expands landmark shapes, and reads Latin-1
names.

## Corpus testing

- The corpus is 175 frames with the values each one carries. Like every
  xng corpus it lives in **airframesio/xng-corpus**, at
  `iq/fanet/fanet_corpus.jsonl` (with a `manifest.jsonl` and a
  `SOURCES.md`). The crate keeps a 54-frame slice,
  `crates/xng-mode-lora/tests/data/fanet_fixture.jsonl` (the first eight
  frames of each kind), so CI checks every decoder path without the
  corpus repo. With `XNG_CORPUS=/path/to/xng-corpus` set, `cargo test -p
  xng-mode-lora --test fanet_corpus` also runs the whole corpus; without
  it that test is skipped. The corpus is written by
  `examples/gen_fanet_corpus.py`, an encoder made from the specification in
  Python that shares nothing with the Rust decoder. It covers the scale
  bits at their edges, all ground states, every combination of weather
  fields, both hardware-info formats, thermals, names in three encodings
  and extended headers.
- `tests/fanet_corpus.rs` decodes the corpus and compares every value. It
  then sends the corpus over the air: modulated as FANET, placed 300 kHz
  off the center of a 2 MS/s capture, each transmitter up to 4.5 kHz off
  frequency, with noise, in the 250 kHz zone and (all four coding rates)
  the 500 kHz zone.
- Sensitivity, same test file, SF7 / 250 kHz, bit-exact frames only:

  | In-band SNR | 0 dB | -5 dB | -7.5 dB | -9 dB |
  | --- | --- | --- | --- | --- |
  | Frames decoded | 100 % | 100 % | 94 % | 49 % |

  These are for the whole corpus. On the 54-frame fixture alone the
  figures are 96 % at -7.5 dB and 46 % at -9 dB.

  -7.5 dB is the SX1276's stated limit at SF7. A rough calculation for an
  ideal receiver gives about 97 % there and 45 % at -9 dB, so xng is at
  about the ideal figure. The timing estimate is the shared LoRa
  receiver's (peak positions for timing, phase advance for the carrier
  fraction, with the whole-chip grid as a second guess); FANET added the
  detection thresholds for weak SF7 chirps, the filter ahead of the
  demodulator at every capture rate and the payload retry at neighboring
  bin offsets.
- `examples/fanet_decode.rs` replays a frame log to JSON lines, for
  comparing with another decoder frame by frame. It reads hex frames and
  the `#FNF` reports that FANET serial modules and GXAirCom print:

  ```sh
  cargo run -p xng-mode-lora --example fanet_decode < station.log > xng.jsonl
  ```

## What has not been checked

- No off-air capture yet. All IQ is synthesized by this crate's own
  modulator, and no public FANET recording was found. A recording from a
  real instrument is the most useful next test.
- No side-by-side run against gr-lora_sdr or the OGN receiver. The corpus
  and the replay tool are ready for it once a capture or a station log
  exists.
- Remote configuration (type 6) is marked "do not use, in development" in
  the specification and may change.
