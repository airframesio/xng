# ATCS (Advanced Train Control System): implementation notes

`crates/xng-mode-atcs` decodes the ATCS data radio (AAR Manual of Standards
and Recommended Practices, Section K Part II, S-5800 series; the older name is
"Specification 200"). Railroads use it on 900 MHz channel pairs between the
dispatch network (base stations and cluster controllers), locomotives and
wayside equipment (code line, switches, detectors).

## Status: decodes real recordings

| Recording (xng-corpus `iq/atcs/`) | Frames synced | Packet CRC good | Contents |
|---|---|---|---|
| `ATCSspec200.mp3` (FM audio) | 4 | 4 (IQ path and audio example) | Inbound locomotive `1802211701` to host `2802025002` (railroad 802), text `800M-C Ver 4.0 AMCI 02189` |
| `Atcssample1.mp3` (FM audio) | 2 | 2 | Inbound wayside `78026750380202` to host `2802015675`, P(S) 18 and 19, 13-byte indications |
| `Atcs_AF.mp3` | 0 | 0 | No S-5800 frame sync in the clip |
| `atcs_IQ.wav` | 0 | 0 | Only an unmodulated carrier |
| `atcsmon/atcsmcp.wav` (FM audio, SCRRA Tustin, 896.9875 MHz) | 6 | 6 | Inbound code line indications from five control points `7.340.504.0xx.02.02` to host `2.340.04.5504`, one acknowledgement; one repeat shows `unchanged` |
| `atcsmon/atcsbcp.wav` (FM audio, SCRRA Sierra Peak base, 935.9875 MHz) | 15 | 15 (4 corrected symbols in all) | **Outbound** base traffic: 7 group 2 commands from host `2.340.06.5506` to wayside radios `5.340.01.06.30`/`.28`, one group 2 message to locomotive `1.340.1008760202`, 7 acknowledgements to waysides and the locomotive |
| `atcsmon/atcs.wav` (FM audio, 2004) | 3 | 3 on the audio example, 2 on the IQ path | Base acknowledgements to three control points |

Bench gates (private corpus only): `atcs_real_spec200 >= 4`,
`atcs_real_sample1 >= 2`, `atcs_real_atcsmon_mcp >= 6`,
`atcs_real_atcsmon_bcp >= 15`, `atcs_real_atcsmon_ack >= 2` (CRC-good
frames, `bench/run.sh`). The base clip decodes 15 of 15 at 11.025, 22.05,
44.1 and 48 kHz too.

The SCRRA (Metrolink, ATCS network 340) indications use the same layout as
the Union Pacific ones (address octet 00, one-octet count and bit count),
so that on-air layout is now seen on two railroads and in a Siemens manual.
The group 2 labels the base sends (2.3.4, 2.6.0) are not in Specification
250 revision 3.0; group 2 also holds Siemens' own labels, so they are
probably vendor messages and are left unnamed.

## What a decoded message carries

```
[atcs] 896.888 MHz ATCS indication src=7.802.675.038.02.02 dst=2.802.01.5675 grp=8 ps=19 pr=0 rr=UP label=9.2.11 msg=13 bits=21200000 set=[0,5,13] unchanged
[atcs] 896.888 MHz ATCS data src=1.802.2117.01 dst=2.802.02.5002 grp=8 ps=25 pr=0 rr=UP label=98.2.3 msg=58 · 800M-C Ver 4.0 AMCI 02189
```

- Addresses split into their fields (`source_line`, `source_group`,
  `source_subnode`, `source_device`, `..._node`, `..._vehicle`) and written
  with dots; the railroad's reporting mark and name from the AAR number
  (510 carriers, `railroads.rs`).
- The application message (`app.rs`): message number, part and part
  count, the more, end-to-end acknowledgement and vital flags, label,
  layout version. 362 labels have names (`labels.rs`): every message of
  groups 3 to 22 (databases, health, locomotive status, authorities and
  location, track forces, wayside and code line, track bulletins, work
  orders, radio and coverage, end-of-train) and the network groups 106 and
  107, with a class from the label's major number (query, report, command,
  network).
- Named fields (`fields.rs`, JSON `fields`) for about 60 of those labels,
  from the 1993 message formats specification: health, self test and
  malfunction reports (equipment, status, revisions, serial number,
  description), control point status bits, train location reports
  (railroad, line, track, milepost, speed, authority limits, reason),
  radio channel and contact status, end-of-train reports, transport
  acknowledgements and rejects with their reason, address tables and
  time. A message is decoded this way only when its length is exactly
  what the layout gives.
- Priority 0-7 and its use (emergency, time critical, operational, normal,
  long messages, low priority) from the channel group.
- On locomotives and other vehicles, what the addressed device is (radio,
  location system, display, end-of-train unit, ...).
- Code line traffic, the bulk of what is on the air: controls (9.0.1,
  office to field), indications (9.2.11, field to office) and recalls
  (9.1.8). Controls and indications carry their bytes, the number of bits in
  use and the list of bits that are 1. The message kind is `control`,
  `indication` or `recall`. Four layouts are accepted (see below),
  including the version 4 indication and the control with a code line
  address (`code_line_address`) that Siemens equipment sends.
- For indications, the bits that turned on and off since the same control
  point's last indication (`bits_turned_on`, `bits_turned_off`; both empty
  shows as `unchanged`). Control points repeat their state about once a
  minute, so this is what separates a train movement from a repeat.
- Any other label keeps its number, raw data and printable text (the
  locomotive radio's version report above is label 98.2.3).

Not done:

- Naming the bits. Which bit is which switch, signal or track circuit is
  wired per control point by the railroad and is in no standard. ATCS
  Monitor gets it from layout and MCP files its users maintain per
  territory, and draws track diagrams from them; xng has no such database
  and reports bit numbers.
- The field layouts are those of Specification 250 revision 3.0 (1993).
  None of them has been seen on a real recording yet (the 30 real frames
  are code line indications, acknowledgements and vendor messages), and equipment on the
  air sends revision 4 layouts for at least some messages. Revision 4.0 of
  the specification, its main body, the recall message 9.1.8 and the
  vendor group 98 are not in the copy that was read. Lists (health lists,
  defect and hot box records, locomotive status records, databases) and
  the track forces and work order messages are named but not split into
  fields.
- The 4-octet CRC of a vital message is cut off, not checked.
- Bit numbering is xng's own: bit 0 is the least significant bit of the
  first byte. It has not been lined up with ATCS Monitor's numbering.

## Against ATCS Monitor

Not measured. ATCS Monitor is closed-source Windows software distributed
to members of its user group, and no copy was available to run on these
recordings, so there is no head-to-head yet and no claim either way on
frames decoded. On features: xng now decodes code line messages to bits and
changes; ATCS Monitor additionally names bits and draws track diagrams from
its territory files.

## Pipeline

1. `demod.rs`: IQ at 24 kS/s (5 samples per bit), frequency discriminator,
   slicing threshold, integrate-and-dump with zero-crossing timing. While
   hunting for a frame sync the threshold is a fast average of the
   discriminator, which settles on the bit sync whatever the carrier error.
   At the frame sync it becomes the midpoint of the two tone levels,
   measured on the sync bits and tracked through the frame. `AudioDemod`
   feeds the same slicer from a scanner's discriminator audio through a
   windowed-sinc resampler.
2. `radio.rs`: frame sync hunt in both polarities, then 85-bit blocks. Each
   block drops its five busy bits and is RS-decoded. Block 1 carries the
   frame header; its CRC is checked before the rest of the frame is read.
   Failed blocks become zeros and are counted.
3. `rs.rs`: RS(16,12) over GF(32), corrects up to 2 symbols per block.
4. `spec200.rs`: datagram header and user data.
5. `address.rs`, `railroads.rs`: address fields and railroad.
6. `app.rs`: message number, label, code line messages, indication changes.

## Radio layer (from S-5800, in our words)

- 4800 bit/s NRZ 2-FSK in 12.5 kHz channels. The higher tone is a 0 bit.
  No bit stuffing, no NRZI, no scrambling.
- A transmission starts with 40 bits of alternating bit sync. Every frame
  starts with a 40-bit frame sync, `0x07092A446F` sent MSB first; up to 5 bit
  errors are accepted. Frames can follow each other with no gap.
- A frame is 1 to 41 blocks. A block is 80 code bits plus 5 busy bits, one
  after every 15 code bits (on-air positions 15, 31, 47, 63, 79). Mobiles send
  busy bits as 1; the base clears them when its inbound channel is free.
- RS(16,12) over GF(32) with field polynomial x^5+x^2+1, generator roots
  a^14..a^17, systematic. A fixed 16-symbol pattern is XORed onto each
  codeword (`rs::OFFSET`), so an all-zero block is not all zeros on air.
  Symbols go out highest coefficient first, each LSB first. The spec's four
  test codewords are unit tests.
- The 60 data bits per block are the frame octets, each LSB first.
- Frame header (5 octets): address type (`23` inbound to the ground, `01`
  locomotives, `04` other mobiles, `05` RF wayside, `06` portables, `25`
  emergency, `27` RF to RF, `FF` broadcast, `00` no call), pad bit count,
  block count, header CRC. Then the datagram, its CRC, and the pad. Both CRCs
  are CRC-16/X-25 sent low byte first. The base's idle frame is address 00,
  pad B8, 4 blocks; xng counts it as seen and does not emit it.

## Datagram (layer 3)

- Octet 1: Q bit, delivery confirmation, format bits `10`, channel group
  0-15 (three priority bits, then the A bit: odd groups are not
  acknowledged on the radio link). Priorities: 0 emergency, 1 time
  critical, 2 operational, 4 normal, 6 long messages, 7 low priority. The
  Union Pacific frames on the recordings use group 8; the Siemens R/Link
  manual describes groups 4 and 5. GFI `0011` is an ACK, `0000` a NACK,
  `0010` the RF-to-RF ACK; those short forms carry P(R) and one address.
- Full header: logical channel, P(S) and P(R) (mod 128, shifted left one),
  address lengths (source high nibble, destination low nibble), destination
  then source digits in packed BCD (digit 0 sent as `A`), facility length
  and facilities, then user data.
- Address digit 1 is the type: 0 network, 1 locomotive, 2 host, 3 wireline
  wayside, 4 other mobile, 5 RF wayside, 6 truck or portable, 7 hierarchical
  wayside. Digits 2-4 are the AAR railroad number (802 = Union Pacific).
- Field layouts (S-5800): `0.RRR.NN.DDDD` network service,
  `1.RRR.VVVV.DD` and `4.RRR.VVVV.DD` vehicle and device,
  `2.RRR.NN.DDDD` node and application, 15-digit `3.` and
  `5.RRR.WWWWWW.DD.XXX` wayside unit, device and object,
  `6.RRR.VVVVVVVV.DD`, `7.RRR.LLL.GGG.DD.XX` region or code line, location,
  device and object. The Siemens manuals add the forms their equipment
  uses: `1.RRR.VVVVVV.DD`, `3.RRR.NN.DDDD` base, `5.RRR.NN.LL.GG` node,
  code line and group. The real wayside above is `7.802.675.038.02.02`
  and the real locomotive `1.802.2117.01`, device 01 being its radio.

## Application message (user data)

- Octet 1: message number in the top 7 bits, low bit set when more parts
  follow. Octet 2: part number from 1, low bit asks for an end-to-end
  acknowledgement. Octet 3: number of parts, low bit marks a vital
  message, whose packets end with a 4-octet CRC (S-5800 transport header).
- Octets 4-5: label. Group in the top 7 bits, then a 9-bit number written
  major.minor with a 6-bit minor: `12 01` = 9.0.1, `12 48` = 9.1.8,
  `12 8B` = 9.2.11 (the three values the Siemens R/Link manual prints).
  S-5800 does not spell the split out; this one also fits every label
  number it quotes.
  Specification 250 revision 3.0 confirms it: label = group * 512 +
  subgroup * 64 + number, most significant octet first.
- Octet 6: revision level, the earliest specification version whose layout
  the message follows (3 or 4 on the traffic seen).
- Other integers are least significant octet first. Time is second,
  minute, hour, day, month (no year). Addresses inside a message are 8
  octets of BCD with zero written as A and the digit count in the last
  nibble. A location is railroad, line, track and a milepost in feet
  scaled to 5280 per mile. Speed is in tenths of a mile per hour.
- Controls and indications, four layouts, each accepted only when its
  lengths agree (otherwise the data is left raw):
  1. byte count, bits used in the last byte, bytes (R/Link manual);
  2. one octet, then the same: Union Pacific indications on the recording
     (octet 00) and the control in the Siemens Airlink manual (octet 01);
  3. two-octet count, bits, bytes: the version 4 indication in the
     Airlink manual (`04 01 00 08 B4`);
  4. the Specification 250 revision 3.0 layout: on controls a code line
     address octet, then time (5), count (2), bits in the last octet (2),
     bytes (up to 98).
  Layouts 1 to 3 look like layout 4 with the time left out and the
  counters shortened, which makes the leading octet of layout 2 the code
  line address. That reading is ours; no document read so far states it.

## Sources

- AAR MSRP Section K Part II (S-5800 series), read from Kevin's licensed
  copy. AAR's copyright forbids sharing it electronically, so it is not in
  any repository; only the parameters above are used, with our own code and
  comments.
- IEEE paper on the RS(16,12) ATCS codec (Le-Ngoc) and NTIA report 94-312
  confirmed the code family before the spec was available.
- Siemens (Safetran) manuals, public: COM-00-94-03 "R/Link ATCS Radio Code
  Line System" appendix A (labels and layouts of controls, indications and
  recalls, address layouts) and COM-00-97-10 "A53105 Wayside Communication
  Module" appendix A and B (address layouts, railroad number list).
- ATCS Specification 250 "Message Formats" revision 3.0 (1993), appendix
  C (message list and layouts) and appendix B (data types), and
  Specification 200 revision 3.0, from an archived public copy. AAR
  documents: only names, numbers, field order, sizes, units and code
  values are used, and the files are in no repository. The archive copy
  is cut short: the main body and the appendices after N are missing.
- Siemens COM-00-21-02 "A53682 Airlink Base Communications" manual: hex
  dumps of a real indication, control and acknowledgement, used as tests
  (`tests/siemens_manual.rs`).
- Siemens COM-00-19-01 (Office Communications Gateway, 2023): one logged
  indication from a nine-byte control point, also a test. Siemens
  COM-00-05-03 and COM-00-02-10: three Siemens labels in group 2 and the
  time message 107.4.2.
- Rail Watch Monitor page (rail.watch): nine base-to-wayside frames as
  printed by its decoder. Their frame header and header CRC read the same
  in xng; the datagram CRCs as printed do not check (two lines carry one
  CRC over different octets), so they are a header test only. All fifteen
  packets are in xng-corpus `iq/atcs/packets.jsonl`.
- ATCS Monitor site audio samples (atcsmon.com/samples.html, 2004-2007
  Wayback captures; xng-corpus `iq/atcs/atcsmon/`).
- Real recordings: Signal Identification Wiki ATCS page (xng-corpus
  `iq/atcs/SOURCES.md`).
- No GPL code (ATCS Monitor is closed source anyway; nothing was copied).

## History

- Before 2026-12-09 the crate assumed HDLC/NRZI framing (as in the
  Spec-200 summaries found online). Real recordings decoded nothing.
- 2026-12-09: blind search (all GF(16/32/256) RS variants, interleaves,
  busy-bit spacings) failed; S-5800 Part II gave the exact coding and the
  first real frame decoded with both CRCs passing.

- 2026-12-09 (later): application layer (labels, code line messages,
  changes), address fields and railroad names; new threshold tracking and
  audio resampler. On the scanner-audio path the two recordings went from
  5 of 6 frames at four of five sample rates (6 of 6 only at 24 kHz) to
  6 of 6 at all five (11.025, 22.05, 24, 44.1, 48 kHz), with 6 to 7
  corrected symbols in total instead of about 20.

## Demodulator measurements

Synthetic bursts (our modulator, one 6-block indication, white noise, SNR
in the 24 kHz channel, 400 bursts per cell, `cargo run --release -p
xng-mode-atcs --example atcs_sens 400`). Percent of bursts decoded, by
carrier error:

| SNR | before: 0 Hz | 900 Hz | 1800 Hz | 2700 Hz | now: 0 Hz | 900 Hz | 1800 Hz | 2700 Hz |
|---|---|---|---|---|---|---|---|---|
| 20 dB | 100 | 100 | 100 | 71 | 100 | 100 | 100 | 100 |
| 12 dB | 99 | 99 | 80 | 22 | 100 | 100 | 100 | 100 |
| 10 dB | 93 | 86 | 50 | 10 | 99 | 99 | 99 | 100 |
| 9 dB | 69 | 59 | 28 | 7 | 98 | 98 | 97 | 98 |
| 8 dB | 36 | 31 | 10 | 3 | 88 | 90 | 86 | 88 |
| 7 dB | 11 | 6 | 2 | 0 | 65 | 62 | 61 | 60 |

This compares xng with its previous version only. 1 ppm of tuner error is
900 Hz at 900 MHz, so the old tracker lost most frames from an
uncalibrated RTL-SDR.

## Limitations

- Hard decisions only. A block with 3+ symbol errors fails. Erasure
  decoding from soft levels could recover some.
- 30 real frames from five scanner-audio recordings, two railroads; no
  off-air IQ recording yet.
- Outbound base frames: 15 on one 8 s clip (busy bits clear, as the
  radio layer expects). The clip is a single burst sequence; a long
  continuous base recording would test frame-to-frame tracking more.
- Application layer: code line messages only, bits unnamed (see above).
- 2026-12-12: full label list (362 names) and field layouts for about 60
  labels from Specification 250 revision 3.0; code line layouts 3 and 4;
  the Airlink manual's three real packets decode and are kept as tests.
- 2026-12-13: search for more public recordings found none beyond the
  Signal Identification Wiki ones; added real packets from two more
  Siemens manuals and the Rail Watch page as tests instead.
- 2026-12-14: the ATCS Monitor site's samples (via the Wayback Machine)
  added 24 CRC-good frames, the first 15 from a base station; gated.
