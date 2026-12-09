# ATCS (Advanced Train Control System): implementation notes

`crates/xng-mode-atcs` decodes the ATCS data radio (AAR Manual of Standards
and Recommended Practices, Section K Part II, S-5800 series; the older name is
"Specification 200"). Railroads use it on 900 MHz channel pairs between the
dispatch network (base stations and cluster controllers), locomotives and
wayside equipment (code line, switches, detectors).

## Status: decodes real recordings

| Recording (xng-corpus `iq/atcs/`) | Frames synced | Packet CRC good | Contents |
|---|---|---|---|
| `ATCSspec200.mp3` (FM audio) | 4 | 4 (IQ path), 3 (audio example) | Inbound locomotive `1802211701` to host `2802025002` (railroad 802), text `800M-C Ver 4.0 AMCI 02189` |
| `Atcssample1.mp3` (FM audio) | 2 | 2 | Inbound wayside `78026750380202` to host `2802015675`, P(S) 18 and 19, 13-byte indications |
| `Atcs_AF.mp3` | 0 | 0 | No S-5800 frame sync in the clip |
| `atcs_IQ.wav` | 0 | 0 | Only an unmodulated carrier |

Bench gates (private corpus only): `atcs_real_spec200 >= 4`,
`atcs_real_sample1 >= 2` (CRC-good frames, `bench/run.sh`).

The application messages inside the user data (code line controls and
indications, locomotive messages, S-5810 and later) are not decoded: xng shows
the addresses, sequence numbers, channel group, raw user data and any
printable text. That is about where ATCS Monitor's packet view starts; its
railroad-specific code line and MCP displays are not reproduced.

## Pipeline

1. `demod.rs`: IQ at 24 kS/s (5 samples per bit), frequency discriminator,
   DC tracker, integrate-and-dump with zero-crossing timing. `AudioDemod`
   does the same from a scanner's discriminator audio.
2. `radio.rs`: frame sync hunt in both polarities, then 85-bit blocks. Each
   block drops its five busy bits and is RS-decoded. Block 1 carries the
   frame header; its CRC is checked before the rest of the frame is read.
   Failed blocks become zeros and are counted.
3. `rs.rs`: RS(16,12) over GF(32), corrects up to 2 symbols per block.
4. `spec200.rs`: datagram header and user data.
5. `address.rs`: address type and railroad number.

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
  (0-7, even groups use ARQ), A bit. GFI `0011` is an ACK, `0000` a NACK,
  `0010` the RF-to-RF ACK; those short forms carry P(R) and one address.
- Full header: logical channel, P(S) and P(R) (mod 128, shifted left one),
  address lengths (source high nibble, destination low nibble), destination
  then source digits in packed BCD (digit 0 sent as `A`), facility length
  and facilities, then user data.
- Address digit 1 is the type: 0 network, 1 locomotive, 2 host, 3 wireline
  wayside, 4 other mobile, 5 RF wayside, 6 truck or portable, 7 hierarchical
  wayside. Digits 2-4 are the AAR railroad number (802 = Union Pacific).

## Sources

- AAR MSRP Section K Part II (S-5800 series), read from Kevin's licensed
  copy. AAR's copyright forbids sharing it electronically, so it is not in
  any repository; only the parameters above are used, with our own code and
  comments.
- IEEE paper on the RS(16,12) ATCS codec (Le-Ngoc) and NTIA report 94-312
  confirmed the code family before the spec was available.
- Real recordings: Signal Identification Wiki ATCS page (xng-corpus
  `iq/atcs/SOURCES.md`).
- No GPL code (ATCS Monitor is closed source anyway; nothing was copied).

## History

- Before 2026-12-09 the crate assumed HDLC/NRZI framing (as in the
  Spec-200 summaries found online). Real recordings decoded nothing.
- 2026-12-09: blind search (all GF(16/32/256) RS variants, interleaves,
  busy-bit spacings) failed; S-5800 Part II gave the exact coding and the
  first real frame decoded with both CRCs passing.

## Limitations

- Hard decisions only. A block with 3+ symbol errors fails (one of the
  ATCSspec200 copies loses a block on the audio path). Erasure decoding from
  soft levels could recover some.
- Outbound base frames (continuous transmission, busy bits toggling) have not
  been seen on a real recording yet.
- Application layer not decoded (see Status).
