# Provenance — xng-mode-bluetooth

Clean-room implementation. Protocol facts come from the published
specifications; no code from any Bluetooth decoder was read or ported.

- **Bluetooth Core Specification** (Bluetooth SIG, public), Vol 6 Part B
  (LE link layer): advertising access address, PDU header and layouts,
  CRC-24 (polynomial and initial value), whitening LFSR and seed, channel
  index to frequency map, address types. Vol 2 Part B (BR/EDR baseband):
  access code and sync word construction (BCH generator, PN word, Barker
  sequences), packet header and HEC, whitening, FEC 1/3 and 2/3, payload
  CRC, packet types, FHS payload, inquiry access codes. Vol 3 Part C
  (extended inquiry response format).
- **Core Specification Supplement** Part A: advertising data types.
- **Bluetooth Assigned Numbers**: a hand-picked subset of AD types, 16-bit
  service UUIDs, company identifiers and appearance values, written out in
  `src/ble/tables.rs`. The SIG's data files are not copied; the subset
  covers what is useful for telling devices apart (drone makers, trackers,
  beacons, common consumer vendors).
- **IEEE OUI registry** (public): a hand-picked subset of address prefixes
  for drone makers and common vendors.
- **ASTM F3411** as summarised in public Open Drone ID documentation: only
  the service UUID (0xFFFA), the application code (0x0D) and the position
  of the message counter and type nibble. Message parsing lives in
  `xng-odid`, not here.
- **pcap link-type registry** (tcpdump.org): layouts of link types 251,
  256 and 272.
- Textbook DSP: differential phase detection of GFSK, FIR channel filter.

## Verification against independent implementations

- **Wireshark / tshark** (GPL-2.0), run as a separate program on pcap files
  written by xng: PDU type, addresses, CRC verdict and local name agree on
  every packet of the off-air and generated corpora.
- **libbtbb** (GPL-2.0), loaded as a separate shared library by
  `bench/bluetooth/check_libbtbb.py` and given xng's encoder output as
  bit strings: it reads back the same LAP, UAP, packet type and payload
  for all 17 vectors. The vectors are vendored in
  `tests/data/classic_vectors_libbtbb.txt`. Nothing of libbtbb is linked
  into or copied into xng.
- **Off-air recording**: `tests/data/btle_offair_ch37_4msps.cs8` is
  cropped from `matlab/sample_iq_4msps.txt` of the BTLE project by Xianjun
  Jiao (Apache-2.0). Only the recording is used.

Protocol notes and the reference-decoder survey are in
`docs/notes/BLUETOOTH.md`.
