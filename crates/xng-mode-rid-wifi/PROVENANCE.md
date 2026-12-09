# Provenance — xng-mode-rid-wifi

Clean-room decoder for drone Remote ID carried in Wi-Fi beacons. Protocol
facts came from the sources below; no decoder code was copied.

## Sources

1. **ASTM F3411-22a** (Remote ID and Tracking) and **ASD-STAN
   EN 4709-002**, as implemented by the Open Drone ID reference library
   **opendroneid-core-c** (`libopendroneid/wifi.c`, Apache-2.0), read for
   facts only: the beacon carries a vendor-specific element with OUI
   `FA-0B-BC`, type `0x0D`, one message-counter byte, then a Message Pack.
   Message content is decoded by `xng-odid` (see its PROVENANCE.md).
2. **French "signalement électronique"**: arrêté du 27 décembre 2019,
   annex: vendor element OUI `6A-5C-35`, type `0x01`,
   TLV records 1–11 with big-endian values. Field numbers and scalings were
   cross-checked against two independent implementations, read for facts
   only: opendroneid-core-c (`frdid_*`) and the `remoteid` Rust crate
   (`src/france.rs`, MIT). The legal text itself could not be retrieved
   in this session; the layout rests on those two implementations
   agreeing.
3. Reference decoders compared against are listed in
   `docs/notes/RID-WIFI.md`.

## Verification

- `tests/corpus.rs` decodes the Open Drone ID project's sample captures
  end to end and asserts every field of the first beacon. The expected
  frame set and element bytes are confirmed independently by `tshark`
  (`bench/rid-wifi/compare.py`); message-layer values are anchored in
  `xng-odid` against the opendroneid-core-c reference output.
- The French decoder is tested on vectors built in the tests from the
  field table above (no public capture of a French beacon was found), so
  it is **not** anchored to an off-air frame.
- The SDR route is checked against the file route message for message
  (`sdr_path_recovers_the_same_messages_synth_iq`); see xng-wifi's
  PROVENANCE.md for the limits of that loopback.

## Drone access points named from beacons

`xng_types::drone_maker` (used here as `maker`) was written for this
project. No code or table was copied.

- Rows marked `seen` (`DISCO-`, `Mambo_`, `CGO3P_`) come from beacons this
  crate's SDR receiver decoded with a good FCS from the Tampere University
  recordings (doi:10.5281/zenodo.4264467, CC BY 4.0). The three beacons in
  `tests/data/drone_ap_beacons.hex` are from those recordings.
- The other SSID prefixes are the default network names the makers'
  products are publicly documented to use. They were written from memory
  and have not been checked against a capture.
- Address blocks: `a0:14:3d` was seen on the Disco. The other Parrot and DJI
  blocks are from memory of the IEEE registry and were not checked against
  the registry file in this work.
