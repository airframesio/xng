# Remote ID over Wi-Fi NAN

Decoder notes for `crates/xng-mode-rid-nan`: drone Remote ID (ASTM
F3411-22a, ASD-STAN EN 4709-002) broadcast as a Wi-Fi NAN publish.
Sourcing is in the crate's `PROVENANCE.md`; the comparison harness is in
`bench/rid-nan/`.

## Status

| Piece | State |
|---|---|
| NAN Service Discovery Frame and NAN beacon parsing | implemented, tested |
| Remote ID service extraction (counter + Open Drone ID bytes) | implemented, tested |
| F3411 conformance flags, message-counter loss tracking | implemented, tested |
| Comparison with tshark (57 frames) | run, identical |
| Comparison with the opendroneid-core-c receiver | run: agrees on all 21 frames of the real capture; accepts nothing xng drops (see `bench/rid-nan/README.md`) |
| Hook into the Wi-Fi Remote ID session (`xng wifi`, `--mode rid-wifi`) | implemented; checked on the sample capture |
| Dashboard Drones view | NAN detections appear there (shared view from `xng-odid`) |
| Reception from an SDR, DSSS senders | through the DSSS receiver in `xng-wifi` (the Wi-Fi Remote ID work) |
| Reception from an SDR, OFDM senders | `xng-wifi-ofdm`, **loopback-tested only**, never run on a real signal |

`RidWifiDecoder::handle_frame` (`xng-mode-rid-wifi`) passes every frame
to this crate first; a NAN Service Discovery Frame with the Remote ID
service becomes a drone message with `transport: "wifi_nan"`, and the
NAN fields go in `details.link.nan`. Capture is `xng-wifi`'s:

```sh
xng wifi --pcap capture.pcap --http 127.0.0.1:8080   # replay a capture
xng wifi --iface wlan1 --http 0.0.0.0:8080           # monitor-mode adapter
```

A transmitter that sends beacons as well as NAN (the sample one does)
is one drone in the view. Its card's transport badge follows the latest
message, so it can read "Wi-Fi beacon" while the `link · nan` group below
holds what was learned from its NAN frames.

The crate's own example reads a capture without the rest of xng:

```sh
cargo run -p xng-mode-rid-nan --example nan_pcap -- capture.pcap
```

## What is on the air

A Remote ID transmitter using NAN sends two kinds of 802.11 management
frame on the NAN discovery channel:

```
Service Discovery Frame (Action, subtype 13)
  addr1  51-6F-9A-01-00-00          NAN Network ID
  addr2  transmitter
  addr3  50-6F-9A-01-00-FF          cluster ID fixed by F3411
  body   04 09 50-6F-9A 13          public action, vendor specific, WFA, NAN
         attribute 0x03 Service Descriptor
           service ID   88-69-19-9D-92-09
           instance 1, requestor 0, control 0x10 (publish, service info present)
           service info length, then:
             message counter (1 byte, +1 per frame)
             message pack: Fv 19 nn, then nn x 25-byte messages
         attribute 0x0E Service Descriptor Extension
           instance 1, control 0x0200, service update indicator

Sync beacon (Beacon, subtype 8, interval 512 TU)
  vendor element 221, 50-6F-9A 13, then attributes
    0x00 Master Indication, 0x01 Cluster, 0x02 Service ID List (Remote ID)
```

Attributes are `ID (1) | length (2, little endian) | body`. The Service
Descriptor's optional fields come in a fixed order, each announced by a
control bit: binding bitmap (0x40), matching filter (0x04), service
response filter (0x08), service info (0x10).

Channels: 6 (2437 MHz), and in 5 GHz 149 (5745 MHz). Channel 44
(5220 MHz) is listed as the alternative where 149 is not allowed; that
one is from memory and unverified.

## What the decoder does differently from the references

The opendroneid-core-c behaviour below was read from its source and then
confirmed by running it (`bench/rid-nan/compare.sh`, 2026-12-08);
unix_rid_capture was only read, not run:

* **opendroneid-core-c** (`odid_wifi_receive_message_pack_nan_action_frame`)
  accepts a frame only if it is subtype Action, addressed to the NAN
  Network ID, with the Service Descriptor as the first attribute,
  instance ID 1, control exactly `0x10`, an attribute length that equals
  the fixed part plus the service info, a pack that consumes the service
  info exactly, and a Service Descriptor Extension immediately after with
  length 4, instance 1 and control `0x0200`. Anything else is dropped
  without a reason.
* **unix_rid_capture** looks for NAN only when address 3 equals
  `50-6F-9A-01-00-FF`, then reads fixed offsets. The public sample
  capture uses cluster ID `50-6F-9A-01-01-79`, so by that test it would
  not be looked at.

xng instead walks the attribute list, takes the Remote ID descriptor
wherever it is, honours the optional fields, accepts Action No Ack and
any cluster ID, keeps what arrived of a cut-short frame, and reports each
departure from F3411 as a named anomaly in `details.link.anomalies`
(`cluster_id_not_f3411`, `non_ofdm_rate`, `instance_id_not_one`,
`extension_missing`, `malformed_pack`, `truncated`, ...). The set of
anomalies is stable per transmitter firmware, so it doubles as a
fingerprint. Synthetic frames 4, 5, 6, 8, 9 and 15 in
`bench/rid-nan/gen_corpus.py` are built to exercise exactly the cases the
strict receiver's checks reject, and the comparison run confirms it
rejects them (and frame 10, which has an HT Control field), while
accepting the plain frames 1, 2, 3, 11 and 16. On the real capture the
two decoders accept the same 21 frames.

It also follows each sender's message counter, so a track can show how
many frames were missed (the sample capture has one gap: counter `0x2e`).

## Observations from the public sample

`odid_wifi_sample.pcap` (opendroneid/wireshark-dissector): an ESP32
(Espressif OUI) on channel 6 sending, about every 0.6 s, a NAN sync
beacon, a NAN SDF and an ordinary beacon.

* Every SDF carries a pack with a single message; the transmitter
  rotates Operator ID, Location, Self-ID and System across frames, so a
  full picture needs several frames (the tracker in `xng-odid` merges
  them).
* Pack header is `F0`: protocol version 0.
* Cluster ID is `50-6F-9A-01-01-79`, not the F3411 value.
* Radiotap rate is 1 Mbit/s DSSS on every NAN frame. A receiver built
  from an SDR therefore needs a DSSS demodulator, not only OFDM, to hear
  this class of transmitter.

One capture of one test transmitter is thin evidence. Real aircraft
captures are the main gap in this corpus.

## Reference decoders

| Project | Licence | NAN support | Notes |
|---|---|---|---|
| [opendroneid-core-c](https://github.com/opendroneid/opendroneid-core-c) | Apache-2.0 | builds and receives SDFs, builds sync beacons | The reference library. Strict receiver (above). |
| [Wireshark / tshark](https://www.wireshark.org) `wifi_nan` dissector | GPL-2.0 | full NAN attribute dissection | Used as the field-level oracle in the tests. |
| [opendroneid/wireshark-dissector](https://github.com/opendroneid/wireshark-dissector) | Apache-2.0 | Lua dissector for beacon, NAN, BT4 | Source of the sample capture. |
| [opendroneid/receiver-android](https://github.com/opendroneid/receiver-android) | Apache-2.0 | via Android Wi-Fi Aware | The phone's NAN stack does the radio work; README reports NAN reception tested on a Galaxy S10. |
| [sxjack/unix_rid_capture](https://github.com/sxjack/unix_rid_capture) | MIT | libpcap, monitor mode | JSON output; NAN matched by cluster ID. |
| [Mattbusel/remoteid](https://github.com/Mattbusel/remoteid) | MIT | `wifi::parse_nan_action` | Rust, `no_std`; checked against opendroneid-core-c on the same sample captures; adds spoofing verdicts. The closest peer to compare with. |
| [alphafox02/DroneID](https://github.com/alphafox02/DroneID) | GPL-3.0 | scapy, beacon + action frames | Python; ZMQ output; pcap replay. |
| [colonelpanichacks/oui-spy](https://github.com/colonelpanichacks/oui-spy), [lukeswitz/WiFi-RemoteID](https://github.com/lukeswitz/WiFi-RemoteID) | see repos | ESP32 promiscuous mode | READMEs list NAN action frames; not examined further. |
| [cyber-defence-campus/RemoteIDReceiver](https://github.com/cyber-defence-campus/RemoteIDReceiver) | see repo | none | Beacons only; its README names NAN as future work. |

The remoteid project's `docs/receivers.md` reports that one ESP32
scanner (Sky-Spy) crashes on its first NAN Remote ID frame. That is its
claim, not something checked here.

Layer400 (https://layer400.com), the network this work takes ideas
from, describes receivers built on a Raspberry Pi with an ALFA
AWUS036ACM (MT7612U) adapter in monitor mode, listening on one channel
at a time, with a second adapter for a second channel. Its public pages
do not say how NAN is handled.

## Receiving it

* **Monitor-mode adapter** on channel 6 (and a second on 149): the
  practical path, through `xng-wifi`.
* **pcap / pcapng** replay: same path.
* **SDR**: needs 20 MHz of bandwidth at 2437 or 5745 MHz (HackRF,
  bladeRF, USRP, LimeSDR class) and an 802.11 receiver: DSSS for
  1 Mbit/s senders like the sample, OFDM for the rest. `xng listen
  --mode rid-wifi` at 20 MS/s runs both: the DSSS receiver from
  `xng-wifi` and the OFDM receiver in `xng-wifi-ofdm` (6 to 54 Mbit/s).
  The OFDM receiver decodes its own modulator's output at every rate
  with noise, carrier offset and an echo, but it has not met a real
  802.11 signal, and its parameters were written from memory of the
  standard. Treat it as unproven until it has decoded an off-air
  recording.

## Message output

`link_json` gives the NAN metadata of a frame. In xng's drone messages
it sits under `details.link.nan`, without the first five keys below
(the Wi-Fi session reports those itself):

```json
{"phy": "wifi-nan", "frame": "sdf", "cluster_id": "50:6f:9a:01:01:79",
 "destination": "51:6f:9a:01:00:00", "seq": 101, "channel": 6,
 "frequency_hz": 2437000000, "rate_kbps": 1000, "instance_id": 1,
 "service_control": 16, "service_update_indicator": 34,
 "anomalies": ["cluster_id_not_f3411", "non_ofdm_rate"]}
```

The Open Drone ID fields (position, IDs, operator) come from `xng-odid`.
