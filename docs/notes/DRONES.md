# Drones: Open Drone ID and the shared drone model

Two things live here: the Open Drone ID message layer (`crates/xng-odid`)
and the model every drone source in xng shares. Radio transports
(Bluetooth, Wi-Fi beacon, Wi-Fi NAN) and non-Remote-ID sources (vendor
telemetry, RF and video detections) are separate crates that plug into
both.

## The shared drone model

Every drone source emits one body:

```rust
MessageBody::Drone { protocol: String, kind: String, details: serde_json::Value }
```

`protocol` names what was heard (`open_drone_id`, a link family, ...),
`kind` the message or event type. `details` follows the schema in
[`crates/xng-types/src/drone.rs`](../../crates/xng-types/src/drone.rs):
`id` is required, and the common keys (`lat`, `lon`, `alt_geo_m`,
`height_m`, `speed_mps`, `track_deg`, `status`, `ua_type`, `serial`,
`description`, `operator`, `emergency`, `confidence`, `link`) mean the
same thing whichever source wrote them. Units are SI and part of the key.
Anything else a source knows goes under its own keys.

A new drone source adds a `Mode` and emits this body. It does not add a
body variant, a dashboard layer or a detail panel. A detection with no
position must still set `decode.crc_ok = true` to become an entity.

### Dashboard

`/api/state` carries `drones`: one entity per `<protocol>:<id>`, the running
merge of that drone's messages (scalars and arrays replace, objects merge
one level deep), plus `mode`, `protocol`, `kind`, `freq_hz`, `rssi`, `snr`,
`first_seen`, `seen`, `pos_seen`, `msgs` and `trail`. When a source first
knows a drone only by its transmitter address and later learns its ID, the
address-keyed entity is folded into the ID-keyed one (`details.sender`).
A drone declaring an emergency is also in the cross-mode `alerts` list.

The page shows a Drones map layer (heading-rotated marker, trail, and the
operator's position where reported), a Drones tab in the entities table,
and a detail card. Entities without a position are listed only. The card
lays out the common keys, then renders every other scalar and nested object
generically, so a source's own fields appear without UI changes. A string
`video_url` (same-site path or http(s) URL) becomes a "Live video" link.
Positioned drones are also in the GeoJSON, GPX and KML exports.

## Open Drone ID (ASTM F3411-22a / ASD-STAN prEN 4709-002)

Broadcast Remote ID is a 25-byte message: a header byte (type in the high
nibble, protocol version in the low nibble) and 24 bytes of payload. Six
types, plus a pack that carries up to nine of them:

| type | message | content |
|---|---|---|
| 0x0 | Basic ID | ID type, aircraft category, 20-byte ID (serial, CAA registration, UTM UUID, session ID) |
| 0x1 | Location | status, track, ground and vertical speed, lat/lon, pressure and geodetic altitude, height, accuracies, time of fix |
| 0x2 | Authentication | up to 16 pages of a signature: type, page, length, timestamp, data |
| 0x3 | Self-ID | description type and 23 characters of text |
| 0x4 | System | operator position and altitude, area count/radius/ceiling/floor, EU category and class, timestamp |
| 0x5 | Operator ID | operator registration |
| 0xF | Message pack | message size (25), count, then the messages |

All multi-byte fields are little-endian. Field scalings: lat/lon 1e-7
degree; altitudes and height 0.5 m steps offset by -1000 m; ground speed
0.25 m/s, or 0.75 m/s steps from 63.75 m/s with the multiplier bit; vertical
speed 0.5 m/s signed; track 0..179 plus 180 with the east/west bit; fix time
in tenths of a second after the UTC hour; System and Authentication
timestamps in seconds since 2019-01-01 UTC.

### What xng-odid does

- `parse_message` / `parse_messages`: typed messages; a pack is flattened.
  Sentinels ("unknown": 361 degrees, 255 m/s, 63 m/s, -1000 m, 0xFFFF,
  lat/lon 0/0) decode to `None`, never to a number. Reserved enumeration
  codes are kept (`reserved_<n>`), not rejected.
- Damaged packs keep what is usable: a pack cut short yields the members
  that arrived whole, and a member of an undefined type is skipped.
- `Tracker`: per-transmitter state. Bluetooth 4 sends one message per
  advertisement, so identity, position and operator arrive separately;
  the tracker reunites them and reassembles authentication pages in any
  order, restarting when a new signature begins.
- `to_message`: the normalized message. Identity and operator come from
  the tracker, so a position-only frame still names its aircraft. Position
  and motion come from the frame alone and are never repeated from an
  older one. `details.odid` holds exactly what the frame carried.
- IDs: serial numbers are checked against ANSI/CTA-2063-A and the
  manufacturer code is exposed; UTM IDs print as UUIDs; session IDs expose
  their scheme byte (1 = IETF DRIP, 2 = IEEE 1609.2).
- Anomalies: the tracker flags a track whose consecutive positions are
  further apart than the fastest encodable aircraft could fly
  (`position_jump`) or whose operator is reported more than 50 km from the
  aircraft (`operator_far`), and a frame that breaks the content rules the
  reference decoder enforces (`malformed_frame`: duplicate single-instance
  messages in a pack, impossible authentication headers). They appear as `details.anomalies` and on the
  detail card. A flag is a reason to look twice, not proof of a spoof.
- `Location::fix_time`: resolves the hour of the fix from reception time,
  including the rollover just after the hour.

### Feeding it without an xng radio

```sh
some-receiver | xng extern --format odid --http 0.0.0.0:8080
```

One frame per line, tokens or JSON. Only the hex payload (the bytes after
the transport's message counter) is required:

```text
wifi_beacon 208 mac=60:60:1f:aa:00:01 rssi=-71 freq=2437000000 f0190500...
{"transport":"bt_legacy","mac":"aa:bb:cc:dd:ee:ff","rssi":-60,"hex":"0212..."}
```

Lines should carry the transmitter address (`mac=`): it is the tracking
key. A frame with neither an address nor an ID is decoded on its own and
never merged with another.

This is how an ESP32 or nRF sniffer on a serial port, or a capture replay,
reaches every xng output today. Native capture belongs to the transport
crates.

## Reference decoders

Used as fact references and comparison targets. No code was copied.

| project | license | what it is | notes for comparison |
|---|---|---|---|
| [opendroneid-core-c](https://github.com/opendroneid/opendroneid-core-c) | Apache-2.0 | The reference encoder/decoder in C, with Wi-Fi beacon/NAN frame builders and MAVLink conversion | The oracle for field layout. Returns sentinels as numbers (-1000 m, 361 degrees); fails a whole pack on one bad member |
| [opendroneid/wireshark-dissector](https://github.com/opendroneid/wireshark-dissector) | Apache-2.0 | Lua dissector for Bluetooth and Wi-Fi captures, with sample captures | Source of the sample captures in `tests/data`. Per-packet only: no aggregation |
| [opendroneid/receiver-android](https://github.com/opendroneid/receiver-android) | Apache-2.0 | Android receiver app: Bluetooth 4/5, Wi-Fi NAN and beacon, map and detail view | The reference for what a receiver UI shows; aggregates by MAC |
| [remoteid](https://docs.rs/crate/remoteid) (Rust crate) | MIT | Decode and encode of all six messages and packs, transports, DRIP signature check, DJI DroneID | Closest in scope; has plausibility checks and signature verification that xng-odid does not have yet |
| [sxjack/remote_id_bt5](https://github.com/sxjack/remote_id_bt5), [sxjack/uav_electronic_ids](https://github.com/sxjack/uav_electronic_ids) | see repos | nRF52840 Bluetooth 5 scanner and ESP32 transmitter library, including the French format | Typical source of hex/JSON lines for `xng extern --format odid` |
| [Kismet](https://www.kismetwireless.net) | GPL-2.0 | Wi-Fi/Bluetooth monitor with UAV device tracking | Device-centric; fact reference only |
| [colonelpanichacks/drone-mesh-mapper](https://github.com/colonelpanichacks/drone-mesh-mapper) | see repo | ESP32 capture with a Flask map and Meshtastic alerts | Map UI comparison |
| [alphafox02/DragonSync](https://github.com/alphafox02/DragonSync) | see repo | Converts Remote ID and DJI DroneID detections to Cursor-on-Target, MQTT | Output-format comparison (CoT for TAK) |
| BlueMark DroneScout | commercial | Remote ID receivers with MQTT output | Field naming comparison |
| [ArduPilot/ArduRemoteID](https://github.com/ArduPilot/ArduRemoteID) | see repo | Transmitter firmware | A live signal source for testing |
| [layer400.com](https://layer400.com) | service | Community Remote ID and ADS-B map with history replay | Product comparison: labels test signals, leaves reception gaps undrawn |

Standards: ASTM F3411-22a; ASD-STAN prEN 4709-002; ANSI/CTA-2063-A (serial
numbers); RFC 9575 (DRIP authentication formats); the MAVLink
`OPEN_DRONE_ID_*` messages.

## Testing

- `tests/sample_captures.rs`: the Open Drone ID payloads of the three
  wireshark-dissector sample captures (Wi-Fi beacon, Wi-Fi NAN, Bluetooth 5
  long range; commit d12670f), 50 frames. Expected values were worked out by
  hand from the bytes and the standard's field definitions.
- `tests/tracker.rs`: aggregation, ID preference, authentication
  reassembly, fix-time rollover.
- `tests/reference_corpus.rs` with `tests/oracle/`: a field-by-field
  comparison against opendroneid-core-c over ~800 cases (encoder output,
  random bit patterns, packs). The generator is in the repo; the corpus
  file is not yet, see `tests/oracle/README.md`. The test is skipped, and
  says so, until `corpus.jsonl` exists.

## Not done yet

- DRIP / signature verification of authentication data (the pages are
  reassembled and exposed, not verified).
- An encoder, MAVLink `OPEN_DRONE_ID_*` input, the French pre-EU format.

## Feeding Airframes

Drone detections are not fed to Airframes by default: a report says where
someone nearby is flying, and Remote ID also says where the pilot stands.
`drones = true` under `[outputs.airframes]` (or `--airframes-drones` with
`--feed-airframes`) turns it on for `rid-wifi`, `rid-bt`, `dji-droneid`,
`drone-link`, `drone-rf` and `fpv`. They then go through the feed gateway
in xng's own message format once the gateway lists those modes
(`xng airframes ingests` shows what it takes and what this xng would send).
Drone sightings that come out of the general Bluetooth modes (`ble`,
`ble5`) follow those modes, not this switch.
