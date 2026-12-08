# Provenance — xng-mode-adsl

Clean-room implementation of an ADS-L (EASA ADS-L 4 SRD860) receiver. The
sources below were read for protocol facts: field layouts, constants,
framing. No code from any of them is in this crate. The OGN tracker and
SoftRF are open source (SoftRF under GPL-3); this crate is MIT/Apache-2.0.

## Sources

1. **EASA ADS-L 4 SRD860, Issue 1** (ED Decision 2022/024/R, December 2022)
   <https://www.easa.europa.eu/sites/default/files/dfu/ads-l_4_srd860_issue_1.pdf>
   and **Issue 2** <https://www.easa.europa.eu/en/downloads/142821/en>.
   The authority for everything in `payload.rs`, `vr.rs`, `bits.rs` and the
   packet layer of `lib.rs`:
   - B.3 bit and byte order; D.1 Packet Length; E.1 network header; E.2
     XXTEA scrambling (zero key, 6 rounds); E.3.1 CRC-24.
   - C.2 M-band (100 kchip/s, Manchester `1`→`01`, preamble, sync `72 4B`),
     C.3 O-band LDR (38.4 kbit/s, sync `B4 2B`, fixed header
     `00 00 00 00 18 71`, CRC-8 polynomial `0x07` initial `0x71`), C.4 O-band
     HDR (200 kbit/s, sync `2D D4`).
   - F.2 ADS-L header, payload type identifiers and Address Mapping Table.
   - G.1 Traffic bit offsets, LSBs, enumerations, exponential encoding and
     its worked examples, and the special values of each issue; G.2 Status;
     G.3 Traffic Uplink; G.4 FIS-B Uplink header; G.5 Remote Identification
     (a placeholder in Issue 2).

2. **pjalocha/ogn-tracker** <https://github.com/pjalocha/ogn-tracker>
   (`src/adsl.h`, `src/ogn-radio.cpp`, `src/manchester.h`, `src/paw.h`).
   Read for: the radio configuration of the three modulations as actually
   transmitted (chip rates, sync bytes, that the M-band payload is Manchester
   coded with the same polarity as its sync word, that LDR appends a CRC-8
   seeded `0x71` over the 24 packet bytes and is not whitened), and the
   layout of the OGN diagnostics payload (type 0x42), which EASA does not
   define.

3. **lyusupov/SoftRF** <https://github.com/lyusupov/SoftRF>
   (`ADSL.{h,cpp}`, the OGN `ads-l.h` it bundles, `radiohead.cpp`). Read
   for: the M-band chip-level sync pattern `55 99 95 A6 9A 65 A9 6A`
   (preamble tail + Manchester of `72 4B 18`), the O-band sync word, and as
   a second witness for the Traffic byte layout.

4. **OGN wiki, ADS-L page** <https://wiki.glidernet.org/ads-l> and
   **VirusPilot's ADS-L overview**
   <https://gist.github.com/VirusPilot/689ac1b023209a5a776621433cbb980b>:
   which bands and devices are in use, and which receivers handle what.

## Where the sources disagree

- **Exponential decode.** SoftRF and the OGN tracker decode the upper
  exponent ranges to the middle of each quantization step; the specification
  formula `2^e·(2^N + base) − 2^N` gives the bottom of the step and matches
  the specification's own worked examples. This crate follows the
  specification.
- **Payload polarity.** SoftRF's protocol table marks the ADS-L payload
  "inverted". That flag belongs to its radio drivers' conventions; on air,
  per the specification and the OGN tracker's transmit code, sync word and
  packet use one Manchester mapping. An earlier version of this crate
  inverted the payload relative to the sync and ran the M-band at twice the
  chip rate; both were wrong and no real transmission would have decoded.

## Verification

- `examples/gen_corpus.py` is an independent Python transmit chain written
  from the specification: field packing by bit offset, XXTEA, CRC-24 in its
  plain 25-bit-polynomial form, CRC-8, the chip streams of the three
  modulations and GFSK synthesis. `tests/corpus.rs` decodes its packets and
  IQ captures and compares every value. The decoder is never checked against
  its own encoder there.
- `examples/gen_vector.py` (older) packs one Traffic packet the way the OGN
  `ADSL_Packet` structure lays it out. `gen_corpus.py` asserts that its
  specification-offset packing produces the same 24 bytes.
- `tests/demod.rs` uses the crate's own modulator (`src/modulate.rs`) for
  what an independent corpus cannot give cheaply: sensitivity in noise,
  false-alarm behaviour, and repair correctness over thousands of bursts.

## Not verified

No off-air ADS-L recording exists in public, so nothing here has been
checked against a real transmitter. The FIS-B Uplink header and the OGN
telemetry record are decoded from their published layouts without an
external example to compare against. The Reed-Solomon error control
(`src/fec.rs`, on the `xng-dsp` codec) follows the Issue 2 parameters; the
specification has no test vector and no reference implementation uses it, so
the reading of "primitive element 11" and the parity byte order are
assumptions. See `docs/notes/ADSL.md`, Known limits.
