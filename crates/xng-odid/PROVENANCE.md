# Provenance — xng-odid

Clean-room implementation of the Open Drone ID message layer. Sources were
the standards' field definitions and the public reference implementation
read for layout facts. No decoder code was copied into this crate.

## Sources

1. **ASTM F3411-22a** (Standard Specification for Remote ID and Tracking)
   and **ASD-STAN prEN 4709-002**: message types, field order, scalings,
   enumerations and "unknown" sentinels. **ANSI/CTA-2063-A** for the serial
   number format.
2. **opendroneid-core-c** (Apache-2.0),
   <https://github.com/opendroneid/opendroneid-core-c>, commit 9af94af:
   `libopendroneid/opendroneid.h` and `opendroneid.c` were read for the
   bit positions within the packed bytes, the constants (message size 25,
   pack limit 9, 17/23 authentication bytes per page, sentinel values) and
   for which inputs the reference decoder rejects.
3. **opendroneid/wireshark-dissector** (Apache-2.0),
   <https://github.com/opendroneid/wireshark-dissector>, commit d12670f: the
   sample captures. `tests/data/wireshark_samples.txt` holds the Open Drone
   ID payloads extracted from them (the bytes after each transport's
   message counter), with the radio framing removed.

## Where xng-odid deliberately differs from the reference

- "Unknown" sentinels decode to `None` instead of the sentinel number.
- Ground speed above 254.25 m/s, vertical speed beyond ±62 m/s, track above
  360 degrees, a fix time past 3600 s and lat/lon off the globe are treated
  as unknown: the standard does not define them.
- A pack with a damaged or undefined member still yields its other members.
- Text fields are cut at the first NUL and stripped of control characters.

## Verification

- `tests/sample_captures.rs` asserts hand-derived values for real frames
  of all three sample captures; the derivation is in the test comments.
- `tests/oracle/gen_corpus.c` generates a differential corpus from
  opendroneid-core-c, and `tests/reference_corpus.rs` compares against it.
  The corpus file has not been generated and committed yet (see
  `tests/oracle/README.md`); until then that comparison does not run.
