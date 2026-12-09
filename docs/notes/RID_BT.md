# Drone Remote ID over Bluetooth: implementation notes

`--mode rid-bt` (`xng-mode-rid-bt`) receives broadcast Remote ID (ASTM
F3411-22a, ASD-STAN EN 4709-002, the FAA and EU direct Remote ID rules) on
its Bluetooth transports and hands the Open Drone ID messages to the shared
message layer, `xng-odid`. Decoded drones are `MessageBody::Drone` messages
with `protocol = "open_drone_id"`, so every output and the dashboard's drone
view treat them like any other drone source.

## What is on the air

| | Bluetooth 4 legacy | Bluetooth 5 long range |
|---|---|---|
| PDU | `ADV_NONCONN_IND` on 37/38/39 | `ADV_EXT_IND` on 37/38/39 pointing to `AUX_ADV_IND` on a data channel |
| PHY | LE 1M | LE Coded, S=8 (125 kbit/s) |
| Content | one 25-byte message | a message pack, up to 9 messages |
| Rule | US: mandatory with BT5; EU and Japan: optional | US: mandatory with BT4; EU and Japan: one of the mandatory choices |

Both put the broadcast in one *Service Data, 16-bit UUID* AD structure:

```text
len | 0x16 | FA FF | 0x0D | counter | one message, or F0 19 nn + nn messages
            UUID    app    wraps at 255
            0xFFFA  code
```

One message plus this header is 31 bytes, exactly a legacy advertisement. A
full pack is 234 bytes, so it needs extended advertising, and a host
controller reports it in two pieces (229 + 5).

## Pipeline

```text
capture record ──► advertisement ──► Remote ID frame ──► Open Drone ID ──► Message
 capture.rs         ll.rs / hci.rs     ad.rs, receiver.rs   xng-odid          decoder.rs
IQ ──► xng-mode-bluetooth ──┘ (sdr.rs)
```

- **`ad.rs`**: walks the AD structures and returns the counter and payload,
  or says why ASTM service data was unusable (unknown application code,
  truncated).
- **`receiver.rs`**: drops frames with a bad CRC, folds the copies of one
  legacy advertising event heard on a second and third primary channel
  (same counter and payload within 15 ms) into one frame, and counts the
  broadcasts each transmitter's counter says were sent but not received.
  Legacy transmitters differ in how they count (one counter per message
  type, or one for all), so the receiver learns which from three frames in a
  row and reports a lower bound until then.
- **`decoder.rs`**: `xng_odid::Frame::parse`, the per-transmitter tracker,
  then the normalized message. The Bluetooth facts go in the drone schema's
  `link` object: `bearer`, `advertising` (`legacy` / `extended`), `phy`,
  `channel`, `address`, `address_type`, `source` (`link_layer` / `hci`),
  `counter`, `missed`. `transport` is `bt_legacy`, `bt_long_range`, or
  `bt_extended` for a pack sent by extended advertising on an uncoded PHY.

## Inputs

`rid-bt` reads packet captures, as a file, a named pipe, or stdin:

```sh
xng decode --mode rid-bt flight.pcapng --http 0.0.0.0:8080
mkfifo /tmp/rid.pcap
sniff_receiver.py -l -e -a -o /tmp/rid.pcap &      # Sniffle, long range + extended
xng decode --mode rid-bt /tmp/rid.pcap --http 0.0.0.0:8080
```

| Capture | Link type | Written by |
|---|---|---|
| link layer with radio header | 256 | Sniffle (TI CC26x2/CC1352, Sonoff dongle), ice9-bluetooth-sniffer, Ubertooth |
| link layer, bare | 251 | Ubertooth, btlejack (CRC checked here) |
| Nordic BLE | 272 | nRF Sniffer for Bluetooth LE (nRF52840 dongle), protocol 1 to 3 |
| HCI | 187, 201 | Wireshark Bluetooth capture, hcidump |
| btsnoop | 1001, 1002, 2001 | `btmon -w`, hcidump, Android HCI snoop log |

A sniffer capture carries the channel, the PHY and coding scheme, RSSI and
the CRC verdict. A host trace carries RSSI and the PHY family only, and the
controller has already dropped bad packets; `frequency_hz` is 0 for those.

### From an SDR

`rid-bt` also takes IQ, live (`listen`, `tui`) or recorded (`decode` with an
IQ file extension or `--format`). Each listed channel must be a Bluetooth
advertising channel, 2402, 2426 or 2480 MHz, and the capture at least 2 MS/s:

```sh
xng listen --mode rid-bt -r 4000000 -c 2402M --channels 2402 --http 0.0.0.0:8080
xng decode --mode rid-bt -r 4000000 -c 2402M --channels 2402 flight.cf32
```

The demodulator is `xng-mode-bluetooth`'s LE 1M receiver; `sdr.rs` converts
its advertising reports to this crate's `Advertisement` and runs the same
Remote ID layer as the capture path. That covers Bluetooth 4 legacy
advertising. Long range (LE Coded) from IQ waits for `xng-mode-ble5`, whose
extended advertising reports will convert the same way; until then long
range needs a sniffer. One advertising channel is enough to see every legacy
broadcast, since each is sent on all three. If more than one is listed, each
channel has its own receiver, so the copies of one broadcast are reported
once per channel.

`capture.rs` still carries its own reader for link types 251, 256 and 272
and `ll.rs` its own parser for the advertising PDU header, to be replaced by
the shared ones in `xng-mode-bluetooth`.

## Reference decoders

Used for protocol facts and as comparison targets. No code was copied; see
`crates/xng-mode-rid-bt/PROVENANCE.md`.

| Project | License | What it does for Bluetooth Remote ID | How it receives |
|---|---|---|---|
| [opendroneid-core-c](https://github.com/opendroneid/opendroneid-core-c) | Apache-2.0 | Reference encoder and decoder of the messages and packs | library only |
| [opendroneid/receiver-android](https://github.com/opendroneid/receiver-android) | Apache-2.0 | Reference receiver app: BT4, BT5 long range, Wi-Fi NAN and Beacon | Android scan API (HCI) |
| [opendroneid/wireshark-dissector](https://github.com/opendroneid/wireshark-dissector) | Apache-2.0 | Lua dissector for BT4 and Wi-Fi; source of the public sample captures | nRF Sniffer, HCI captures |
| [nccgroup/Sniffle](https://github.com/nccgroup/Sniffle) | GPL-3.0 | BLE 5 sniffer with coded PHY and extended advertising; the usual long range front end | TI CC26x2/CC1352 firmware |
| [bkerler/DroneID](https://github.com/bkerler/DroneID) | MIT | Sniffle in long range mode feeding a ZMQ Open Drone ID decoder | Sniffle |
| [alphafox02/droneid-go](https://github.com/alphafox02/droneid-go), [DragonSync](https://github.com/alphafox02/DragonSync) | see repos | WarDragon kit: native Sniffle BLE capture, Wi-Fi and DJI, output to ZMQ, CoT/TAK, MQTT | Sniffle firmware |
| [sxjack/unix_rid_capture](https://github.com/sxjack/unix_rid_capture) | see repo | C scanner for Wi-Fi and Bluetooth, JSON out | BlueZ HCI, nRF sniffer dongle |
| [Mattbusel/remoteid](https://github.com/Mattbusel/remoteid) | MIT | `no_std` Rust decoder with BLE and Wi-Fi extraction, tracker, DRIP checks; publishes the C library's output for the sample captures | pcap, caller-supplied service data |
| [colonelpanichacks/drone-mesh-mapper](https://github.com/colonelpanichacks/drone-mesh-mapper) | see repo | ESP32-S3 nodes scanning BLE and Wi-Fi, relayed over Meshtastic to a web map | ESP32 BLE scan |
| [mikeryan/ice9-bluetooth-sniffer](https://github.com/mikeryan/ice9-bluetooth-sniffer) | GPL-2.0 | Wideband SDR Bluetooth sniffer writing link type 256 | HackRF, bladeRF, USRP |
| [ArduPilot/ArduRemoteID](https://github.com/ArduPilot/ArduRemoteID), [opendroneid/transmitter-linux](https://github.com/opendroneid/transmitter-linux) | GPL-2.0 / Apache-2.0 | Transmitters: what real units send, counter behaviour, BT4 and BT5 framing | (transmit side) |
| [Layer400](https://layer400.com) | service | Community drone and aircraft map fed by Raspberry Pi receivers; its guides list Bluetooth adapters and note that long range needs controller, firmware and software support | host Bluetooth adapter, or an existing scanner |

What they do that shaped this mode:

- Every host-based receiver (Android, BlueZ, ESP32) sees advertising
  *reports*, not packets. That is why HCI traces are a first-class input, and
  why extended reports are reassembled.
- The sniffer-based ones (Sniffle, nRF Sniffer) are the only ones that see
  CRC failures and channels, which is what makes loss measurable.
- None of the open receivers reports loss. The counter makes it cheap, and
  on the public long range capture it shows 34 broadcasts missing where the
  sniffer flagged 30 packets: four were never captured at all.

## Corpus

`crates/xng-mode-rid-bt/tests/data`, run by `cargo test -p xng-mode-rid-bt`
and summarised by `bench/rid-bt/run.sh`.

| Capture | Source | Result |
|---|---|---|
| `odid_bt5_lr_sample.pcapng` | opendroneid/wireshark-dissector (Apache-2.0): 274 long range packets from an F3411-19 unit, nRF Sniffer | 244 of 244 good-CRC frames, payloads byte-identical to the reference; accept/reject and per-type message counts equal `opendroneid-core-c` on all 244 (225 accepted, 19 empty packs rejected); 30 bad-CRC packets rejected; computed CRC-24 agrees with the sniffer on all 274 |
| `bt4_legacy_sniffle.pcap` | synthetic, link type 256 | 24 of 24 events from two transmitters; 47 cross-channel copies folded; 1 corrupted copy rejected |
| `bt4_legacy_ll.pcap` | synthetic, link type 251, big-endian nanosecond pcap | 23 of 23; the frame with a bad CRC is rejected and shows as 1 missed |
| `bt4_legacy_nrf_v2.pcap` | synthetic, link type 272 protocol 2 (padding byte) | 8 of 8 |
| `bt4_legacy_btmon.btsnoop` | synthetic, `btmon` format | 24 of 24 |
| `bt4_legacy_android.btsnoop` | synthetic, Android snoop log, extended reports | 24 of 24 |
| `bt5_lr_hci.pcap` | synthetic, link type 201; real packs split 229 + 5 | 40 of 40 reassembled |

The synthetic captures are written by `tests/data/gen_fixtures.py`, a
separate Python implementation of the capture formats, the advertising PDUs
and the CRC, using the messages found in the real capture. The Rust code
never writes them. There is no public off-air Bluetooth 4 Remote ID capture
that we could find; one would replace the synthetic legacy files.

### Where the captures live

The durable copy of every capture is airframesio/xng-corpus, folder
`iq/rid-bt/` (see `bench/README.md`). `bench/rid-bt/xng-corpus/` holds that
folder's `manifest.jsonl` and `SOURCES.md`. The crate keeps the small slice
above in `tests/data` (about 340 kB) so `cargo test` and CI check it without
the corpus. Captures that are only in the corpus are tested when
`XNG_CORPUS` points at a clone and skipped otherwise:

```sh
XNG_CORPUS=../xng-corpus cargo test -p xng-mode-rid-bt --test corpus
```

Today that is one file, `cdc_ble_legacy_random2.pcap` (Bluetooth 4 legacy,
two spoofed transmitters, 188 frames; expected frames from
Mattbusel/remoteid). New captures go to the corpus, not to `tests/data`.

### Side by side with a second decoder

`bench/rid-bt/compare-remoteid.sh` builds Mattbusel/remoteid (MIT, pinned
commit) and runs its `remoteid-replay frames` and xng on the Bluetooth
captures that project ships, comparing transmitter address, message counter
and payload bytes frame by frame. Run on 2026-12-08:

| Capture | remoteid | xng | Agreement |
|---|---|---|---|
| `odid_bt5_lr_sample.pcapng` (real, long range) | 244 frames, 225 decodable, 19 undecodable | 244 frames, 225 messages, 19 not decodable | all 225 identical and in order; the 19 the reference lists beyond that are the all-zero packs |
| `spoof/cdc_ble_legacy_random2.pcap` (Bluetooth 4 legacy, link type 256, written by that project from the cyber-defence-campus spoofer's frames; two transmitters) | 188 frames | 188 messages | all 188 identical and in order |

Both give the same final state for the real unit (serial `SSEVTFG93700070`,
operator `FIN87astrdge12kxyz8`, airborne, height -0.5 m, no position). They
differ in one estimate: for the long range sample remoteid reports 28
broadcasts missed and xng 34. xng counts every gap in the counter between
good-CRC frames; the reason for the reference's lower figure was not looked
into. The script fetches and runs third-party code, so it is not part of
`cargo test` or CI.

To add a capture: drop it in `tests/data`, produce its expected frames with
the reference of your choice (the C library harness in Mattbusel/remoteid
`tools/c-reference` prints one line per pack), and add a test in
`tests/corpus.rs`.

## Limits

- From IQ, Bluetooth 4 legacy only. Long range needs a sniffer or host
  trace until `xng-mode-ble5` provides LE Coded reception.
- The IQ path is checked by a modulator loopback (`tests/sdr.rs`), which
  proves the join between the crates, not sensitivity. No off-air IQ
  recording of Bluetooth Remote ID has been through it.
- With several advertising channels in one IQ session, duplicates are not
  folded across channels.
- `AUX_CHAIN_IND` continuation is not followed in link-layer captures. A
  full pack fits one `AUX_ADV_IND`, so Remote ID does not need it.
- Authentication pages are reassembled by `xng-odid`; signatures are not
  verified.
- Not tested against live hardware in this change, only against captures.
