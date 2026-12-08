# Provenance — xng-mode-rid-nan

Clean-room decoder for Wi-Fi NAN (Neighbor Awareness Networking) frames
and the drone Remote ID service carried in them. Sources were used for
protocol facts (frame layouts, constants, required values) only. No code
was copied or ported from any of them, including the permissively
licensed ones.

## Specifications

1. **ASTM F3411-22a**, Standard Specification for Remote ID and Tracking
   (and ASD-STAN EN 4709-002, its EU counterpart). Defines the Wi-Fi NAN
   transport: a NAN publish on channel 6 (and optionally channel 149, or
   44 where 149 is not permitted) whose service info is one message
   counter byte followed by a message pack; service name
   `org.opendroneid.remoteid`; fixed cluster ID `50-6F-9A-01-00-FF`. The
   standard is paywalled, so the values here were taken from the public
   implementations below, which cite it.
2. **Wi-Fi Aware Specification** (Wi-Fi Alliance, v4.0 public) is the
   authority for NAN framing, but **its text could not be read while
   this crate was written** (only the first two sections were
   retrievable). Nothing here was taken from it directly. Each NAN fact
   in the crate rests on the sources below instead:

   | Fact | Rests on |
   |---|---|
   | Attribute format (ID, 2-byte little-endian length); Service Descriptor, Extension, Master Indication, Cluster layouts | opendroneid-core-c structs, Wireshark dissector, and agreement with tshark on 57 frames |
   | Order of optional Service Descriptor fields; Extension control bits `0x0100` range limit, `0x0200` update indicator | Wireshark dissector; exercised against tshark by synthetic frames 8 and 15 |
   | NAN Network ID `51-6F-9A-01-00-00`, cluster ID prefix `50-6F-9A-01` | opendroneid-core-c, unix_rid_capture, the sample capture |
   | Sync beacon = 512 TU, discovery beacon = 100 TU | tshark labels the synthetic beacons that way |
   | Service ID = first 6 bytes of SHA-256 of the service name | recomputed: `org.opendroneid.remoteid` gives `8869199d9209` |
   | Discovery channels 6 and 149 | opendroneid-core-c comments and README |
   | Discovery channel 44 as the lower 5 GHz alternative | **memory only, not verified** |
   | NAN frames use OFDM rates, not DSSS/CCK | **memory only, not verified**; the sample capture is 1 Mbit/s DSSS |

   The two unverified rows only affect the `off_discovery_channel` and
   `non_ofdm_rate` anomaly flags, never whether a frame is decoded.
3. **IEEE 802.11**: management header, Public Action category 4, vendor
   specific action 9, vendor element 221, the HT Control field announced
   by the Order bit on management frames.

## Reference implementations (facts only)

| Project | Licence | What was taken |
|---|---|---|
| [opendroneid-core-c](https://github.com/opendroneid/opendroneid-core-c) `libopendroneid/wifi.c`, `odid_wifi.h` | Apache-2.0 | Field order and constants of the SDF and sync beacon an F3411 transmitter builds; the checks its receiver applies (listed in `docs/notes/RID_NAN.md`). |
| [Wireshark](https://gitlab.com/wireshark/wireshark) `epan/dissectors/packet-wifi-nan.c` | GPL-2.0 | Attribute ID names, the order of optional Service Descriptor fields, Service Descriptor Extension control bits. Read for facts; used at test time as an oracle through `tshark`. |
| [opendroneid/wireshark-dissector](https://github.com/opendroneid/wireshark-dissector) | Apache-2.0 | The sample capture (below). |
| [sxjack/unix_rid_capture](https://github.com/sxjack/unix_rid_capture) | MIT | How a libpcap receiver recognises NAN Remote ID (by cluster ID in address 3). |
| [Mattbusel/remoteid](https://github.com/Mattbusel/remoteid) | MIT | README and docs only: its corpus and test method. Its source was not read. |
| [alphafox02/DroneID](https://github.com/alphafox02/DroneID) | GPL-3.0 | README and the frame filter of `wifi_receiver.py` (subtypes it listens to). |

## Test data

* `tests/data/odid_wifi_sample.pcap` — from
  [opendroneid/wireshark-dissector](https://github.com/opendroneid/wireshark-dissector)
  (`odid_wifi_sample.pcap`, Apache-2.0, licence text in
  `tests/data/LICENSE-APACHE-opendroneid`), unmodified. SHA-256
  `651077b29e9d6916333a2cab627acc02b71d411f9a61cbd1392025bd32001546`.
* `tests/data/synthetic.pcap`, `synthetic-malformed.pcap` — written by
  `bench/rid-nan/gen_corpus.py`, an encoder in another language built
  from the layouts above, not from this crate.
* `tests/data/*.tshark.tsv` — output of `bench/rid-nan/tshark-ref.sh`
  with TShark 4.2.2 on the captures above.

## Verification

`tests/corpus.rs` requires this crate to report every NAN frame of the
public sample (42 frames) and the synthetic corpus (15 frames) exactly
as tshark does, field for field, from the stored `.tshark.tsv` files.
That comparison was run and passes.

`bench/rid-nan/compare.sh` additionally runs the opendroneid-core-c
receiver over the same captures. It was run on 2026-12-08: both accept
the same 21 Remote ID frames of the public sample, and the reference
accepts no frame, real or synthetic, that this crate drops. The numbers
and the frames only this crate reads are in `bench/rid-nan/README.md`.
The reference is compiled at comparison time and is not a test
dependency; nothing of it is stored here.
