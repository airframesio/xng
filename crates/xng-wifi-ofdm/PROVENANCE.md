# Provenance — xng-wifi-ofdm

An 802.11a/g OFDM receiver and test modulator (20 MHz, 6 to 54 Mbit/s),
written for this project. No code was copied or ported; no other
implementation's source was read while writing it.

## Where the parameters come from

The authority is IEEE Std 802.11, clause 17 (OFDM PHY). **The standard
was not at hand.** Every parameter below was written from memory of it:

- Short and long training sequences, their timing (160 + 160 samples).
- SIGNAL field layout and the RATE codes.
- Scrambler x^7 + x^4 + 1 and its use for pilot polarity.
- Convolutional code (133, 171 octal) and the 2/3 and 3/4 puncturing.
- The two-step interleaver.
- Gray-coded BPSK/QPSK/16-QAM/64-QAM maps and their scale factors.
- Pilot subcarriers (±7, ±21) and their base values.

## What has been checked, and how

| Check | Kind |
|---|---|
| Receiver decodes the modulator's output, all 8 rates, with noise, ±96 kHz carrier offset, a 3-sample echo, streaming in small blocks | loopback (same author, same memory) |
| NAN frames from the sample capture, re-modulated as OFDM, reach `wifi_nan` drone messages through the SDR decoder | loopback |
| Scrambler output against a 127-bit string | the string was also recalled from memory: a cross-check of two recollections |
| CRC-32 against the standard check value `0xCBF43926` | well-known constant |
| Interleaver is a permutation; demapper inverts mapper; Viterbi corrects errors at each code rate | self-consistency |

## What has not been checked

Nothing here has been compared with the standard's text, its worked
example (the Annex I/G sample frame), another implementation, or a
recording of a real transmitter. A parameter remembered wrongly would be
wrong in both modulator and receiver and every test above would still
pass. The first thing to do with this crate is decode a 20 MS/s
recording of real 802.11g/a traffic, or the standard's sample frame.
