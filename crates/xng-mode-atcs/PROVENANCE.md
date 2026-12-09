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

## Application messages (`app.rs`), address fields, railroads (`railroads.rs`)

From two public Siemens (Safetran) manuals, facts only:
- COM-00-94-03, "R/Link ATCS Radio Code Line System", appendix A: the
  label values of code line controls (9.0.1, `1201`), indications (9.2.11,
  `128B`) and recalls (9.1.8, `1248`), their layout (version, byte count,
  bits in the last byte, bytes), and the address layouts.
- COM-00-97-10, "A53105 Wayside Communication Module", appendix A.2
  (address layouts) and appendix B (the ATCS railroad number list, 510
  entries, as printed there).

Read from the real recordings, not from a document: the three octets
before the label (message number, then `02 02`), and the extra `00` octet
in Union Pacific indications. The code says so where it relies on them.

Nothing comes from ATCS Monitor: it is closed source and was not run.

## Demodulator (`demod.rs`)

Discriminator and timing recovery pattern from `xng-mode-ais` (our code),
retuned for 4800 bd. The threshold tracking and the audio resampler are
ours, tuned on the two real recordings and the synthetic sweep in
`examples/atcs_sens.rs`.

## Synthetic tests

`modulate.rs` is our own modulator. Loopback through it only shows that the
demodulator, framing and RS decoder agree with each other; the external
anchors are the spec test vectors and the real recordings above.
