# Provenance: xng-mode-itc

All code here is original. No code was copied from itcmon (no license,
receiver distributed as binaries only) or from OpenITC (GPL-2.0). Only
facts about the on-air format were taken from their documentation, and
each was then checked against a real recording where the recording has
the packet type.

The radio layers (modulation, coding, packet types) were written with
no AAR or Meteorcomm document. Later, three AAR standards the project
owner holds a licence for and one public Meteorcomm patent were read
for the wayside status fields, the message envelope and unicast
fragments; what was taken from each is listed below. Only facts were
used: no text, table or figure from the standards is in this
repository.

Both monitors were run on the two real recordings for the comparison in
docs/notes/ITC.md (itcmon's `s2p` binary under emulation, OpenITC's
decoder built from source). That was after this decoder was written and
only compared outputs; nothing was taken from the runs except that the
decoded bytes agree. `s2p` was later also fed generated unicast packets
to learn how it joins fragments (below).

## Sources of facts

- itcmon documentation, https://github.com/katsojuna/itcmon (`doc/`):
  packet structure in outline, the link packet types and their meaning,
  the channel number formula and channel table, the half and full rate
  modes, the wayside identifier format and the railroad numbers seen on
  ITC. Its `decoders.json`: the field order of unicast packets.
- OpenITC documentation, https://github.com/SarahRoseLives/OpenITC
  (`docs/how-itc-works.md`, `docs/reverse-engineering.md`): modulation and
  bit mapping, the unique word, the header code's tap masks and field
  layout, the two header code words of a real beacon, the interleaver,
  the Reed-Solomon parameters, the CRC, the trailer rule, the beacon,
  time and control layouts, and one real beacon's field values. Its
  source was consulted for two points its documents leave open (the
  number of blocks when the length is a multiple of 12, and the sign of
  the phase step); no code was reused.
- "PTC Communications: Cybersecurity Technology Review and Concept of
  Operations", DOT/FRA/ORD-23/39 (public FRA report): what is and is not
  authenticated or encrypted, wayside status repetition.

- itcmon's published data files and gateway source (no license; read
  for facts, nothing copied): the three bytes before a wayside unit's
  indication bits, the field widths (switch 2 bits, signal 5 bits sent
  low bit first, hazard 1 bit), the per-unit file format (read as a
  format so users can reuse their files), that slot request,
  acknowledgement and acquisition packets start with two radio ids, the
  field order at the start of a unicast fragment and of its kinds 1
  and 0xE, the form of locomotive routing names, and inner message
  numbers and titles (a short list of them is in `packet.rs`). Its
  signal aspect tables are not included.
- itcmon's receiver `s2p` (binary only), run as a black box: generated
  unicast packets were fed to it to learn when it gives out a joined
  fragment (see docs/notes/ITC.md, "Unicast packets and fragments").
  Its messages on the console were read; the program was not
  disassembled.
- US patent 8,340,056 (Meteorcomm, public): the unicast link header
  (serial number, sequence number of the first segment, priority,
  number of segments), the 12-byte segment, at most 15 segments per
  packet, and what the acknowledgement packet carries.
- AAR standards, read under the project owner's licence. Facts only
  (field names, sizes, values, behaviour); no text, tables or figures
  from them are in this repository, and the documents themselves must
  not be added to it.
  - S-9354 (Edge Message Protocol): the envelope's fields and sizes,
    flag bits, the quality-of-service subfields, the address grammar,
    that the integrity value can be a CRC-32 (the common Ethernet/zip
    one, implemented here from its public definition) or an
    application's own code, and that fragmentation is left to the
    network below.
  - S-9362 (wayside to locomotive interface): the wayside status
    fields after the identifier (keep-sending bit, message type,
    version, time modulo 16, sequence number), device codes sent least
    significant bit first, switch code values, hazard detector
    polarity, the 32-bit authentication code, and that radio messages
    can travel with the envelope header removed.
  - S-9202 (wayside unit requirements): when a unit sends and stops
    sending, and the timing ranges.

## Found here, from the real recordings

- The header code is tail-biting. The published tap masks with a zero
  start state do not reproduce the published code words; starting in the
  state of the last six header bits does, exactly.
- The wayside identifier is 40 bits (not 24). (The bytes after it,
  first found here as "three bytes before the bits", are now read by
  the S-9362 field list.)
- Receive filter roll-off 0.5 (assumption from the signal's width).
- The layout of the base control packet's list of remotes (total, entry
  count, radio id and amount per entry), from the 101 real control
  packets; see docs/notes/ITC.md.
- Aspect 15 as "stop": the value most real signals show, and the one
  the public tables agree on.

## Checks

- `fec.rs`: the two published header code words; CRC-16/ARC check value
  0xBB3D; Reed-Solomon errors and erasures round trips.
- `link.rs`: a real wayside burst, byte for byte through our encoder.
- `packet.rs`: a real time packet and a real control packet from the
  base channel recording.
- `packet.rs`, `wayside.rs`: real control packets with entries, a real
  slot request, real wayside indication bits.
- The corpus recordings: 15 CRC-good half rate bursts and 102 CRC-good
  full rate base bursts (docs/notes/ITC.md).
- The detection and decoding methods (coherent detection, erasure
  search, adding repeats) are standard techniques written here; neither
  monitor's receiver code was a source (itcmon's is closed).

## Synthetic tests

`modulate.rs` is our own modulator. Loopback through it shows the
demodulator and the coding agree with each other. Of the base packets,
the beacon and unicast fragments go through it. Beacon and unicast have
no real example: the beacon's parser test is built from the open
monitors' layout, and the fragment tests in `network.rs` and
`tests/end_to_end.rs` from the layouts described above. The fragment
joining gives the same bytes as itcmon's receiver on the same generated
signal (`bench/itc/README.md`).
