# Provenance: xng-mode-atcs

All code here is original. No GPL or third-party decoder code was copied.

## Radio layer (`radio.rs`, `rs.rs`, `modulate.rs`)

Parameters come from AAR MSRP Section K Part II (S-5800 series), read from a
licensed copy that is not redistributed (AAR copyright). Only facts are used:
modulation and polarity, bit and frame sync, block size and busy-bit
positions, the RS(16,12) field polynomial, generator roots and codeword
offset, the frame header layout and the CRC-16/X-25 framing. The comments
are ours.

Checks:
- `rs.rs` tests: the four S-5800 example codewords (data and parity).
- CRC-16/X-25 catalogue check value 0x906E for "123456789".
- Real on-air frames from the Signal Identification Wiki recordings (see
  docs/notes/ATCS.md): header CRC and packet CRC both pass, which no wrong
  guess at the coding would produce.

## Datagram (`spec200.rs`) and addresses (`address.rs`)

S-5800 Part II layer 3 description and its address type appendix, again as
facts only. `tests/end_to_end.rs` uses the datagram recovered from the real
ATCSspec200 recording.

## Demodulator (`demod.rs`)

Discriminator and timing recovery pattern from `xng-mode-ais` (our code),
retuned for 4800 bd.

## Synthetic tests

`modulate.rs` is our own modulator. Loopback through it only shows that the
demodulator, framing and RS decoder agree with each other; the external
anchors are the spec test vectors and the real recordings above.
