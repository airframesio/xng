# Provenance: xng-mode-itc

All code here is original. No code was copied from itcmon (no license,
receiver distributed as binaries only) or from OpenITC (GPL-2.0). Only
facts about the on-air format were taken from their documentation, and
each was then checked against a real recording where the recording has
the packet type.

No AAR specification (S-9202 family or other) and no Meteorcomm document
was read for this crate.

Both monitors were run on the two real recordings for the comparison in
docs/notes/ITC.md (itcmon's `s2p` binary under emulation, OpenITC's
decoder built from source). That was after this decoder was written and
only compared outputs; nothing was taken from the runs except that the
decoded bytes agree.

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

## Found here, from the real recording

- The header code is tail-biting. The published tap masks with a zero
  start state do not reproduce the published code words; starting in the
  state of the last six header bits does, exactly.
- The wayside identifier is 40 bits (not 24), and the status bytes start
  with two bytes of unknown meaning.
- Receive filter roll-off 0.5 (assumption from the signal's width).

## Checks

- `fec.rs`: the two published header code words; CRC-16/ARC check value
  0xBB3D; Reed-Solomon errors and erasures round trips.
- `link.rs`: a real wayside burst, byte for byte through our encoder.
- `packet.rs`: a real time packet and a real control packet from the
  base channel recording.
- The corpus recordings: 13 CRC-good half rate wayside bursts and 102
  CRC-good full rate base bursts (docs/notes/ITC.md).

## Synthetic tests

`modulate.rs` is our own modulator. Loopback through it shows the
demodulator and the coding agree with each other. Of the base packets,
only the beacon goes through it. Beacon and unicast have no real example:
their parser unit tests in `packet.rs` are built from the open monitors'
layouts.
