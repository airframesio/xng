# Provenance — xng-wifi

Clean-room IEEE 802.11 frame input: capture-file reading, radiotap,
MAC header and information-element parsing, FCS, Linux monitor-mode
capture, and an 802.11b DSSS receiver. Written from the public
specifications below; no code was copied from another project.

## Sources

1. **IEEE Std 802.11** (facts recalled from the standard; the text was
   not open during this work, so clause numbers are deliberately not
   cited). Frame formats (Frame Control, address fields, sequence control,
   HT Control presence), information elements (ID 0 SSID, 3 DS Parameter
   Set, 221 vendor specific with a 3-byte OUI and type), the FCS (CRC-32),
   and channel numbering. DSSS PHY: Barker word, DBPSK/DQPSK mapping,
   scrambler 1 + z⁻⁴ + z⁻⁷, long PLCP preamble, SFD `0xF3A0`,
   SIGNAL/SERVICE/LENGTH, CRC-16. HR/DSSS short preamble: 56 scrambled
   zeros, time-reversed SFD, 2 Mb/s header. The standard's header CRC
   worked example (SIGNAL 0x0A, SERVICE 0, LENGTH 192 µs) is asserted
   bit-for-bit in `dsss::tests::plcp_crc_matches_the_standard_example`;
   the implementation reproducing it is the check on both.
2. **Radiotap** field definitions, <https://www.radiotap.org/fields/defined>:
   header layout, present-word chaining, field order, sizes and alignment
   (TSFT, Flags, Rate, Channel, FHSS, dBm antenna signal/noise), and the
   Flags bits for "FCS included" and "bad FCS".
3. **pcap** and **pcapng** file formats: IETF opsawg
   draft-ietf-opsawg-pcap and draft-ietf-opsawg-pcapng (magic numbers,
   nanosecond variant, Section Header / Interface Description / Enhanced
   Packet / Simple Packet blocks, `if_tsresol`), and the tcpdump.org link
   type registry (105 IEEE802_11, 127 IEEE802_11_RADIOTAP).
4. **Linux** `packet(7)` and `/sys/class/net/<if>/type`
   (ARPHRD_IEEE80211_RADIOTAP = 803) for the capture socket; channel
   changes run the `iw` tool.

## Test data

`tests/data/odid_wifi_bcn_sample.pcap` and `odid_wifi_sample.pcap` are the
public sample captures of the Open Drone ID project
(<https://github.com/opendroneid/wireshark-dissector>), Apache-2.0
(`tests/data/LICENSE-APACHE-opendroneid`), unmodified.

## Verification

- CRC-32 against the standard check value; pcap/pcapng readers against
  files built in the tests in both byte orders and both timestamp
  resolutions; radiotap against the sample captures' headers.
- Frame extraction from the sample captures agrees with stock `tshark`
  on every frame (`bench/rid-wifi/compare.py`).
- **DSSS receiver: self-generated loopback only.** No public IQ recording
  of 802.11b beacons was found, so `tests/dsss_loopback.rs` (tests
  suffixed `_synth_iq`) modulates the real sample-capture frames with
  `dsss::modulate` and impairs them (noise, ±96 kHz carrier offset,
  ±40 ppm clock error, 11–40 MS/s). The frame bytes are external; the
  waveform is not. The PLCP header CRC is the one externally anchored PHY
  element.
