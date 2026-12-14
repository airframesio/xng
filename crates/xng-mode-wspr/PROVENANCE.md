# Provenance: xng-mode-wspr

WSPR (Weak Signal Propagation Reporter, WSPR-2) decoder: 12 kHz receiver
audio in, decoded spots out.

## Sources

- The public descriptions of the WSPR signal and coding: the WSJT-X User
  Guide (protocol section) and Andy Talbot G4JNT's "The WSPR Coding
  Process". From these: 162 symbols of 4-FSK at 12000/8192 baud, the
  tone = sync + 2 x data rule, the 28 + 15 + 7 bit message, the rate 1/2
  constraint length 32 convolutional code (polynomials 0xF2D05351 and
  0xE4613C47), the bit-reversal interleaver, and the callsign, locator and
  power packing.
- The 15-bit callsign hash is Bob Jenkins' lookup3 `hashlittle` (public
  domain) with the seed WSPR uses, written from its published definition.

## Reference programs: run, never read into this code

WSJT-X is GPL-3. Its source was not copied or translated. Two of its
programs were run as oracles:

- `wsprcode` (WSJT-X 2.7.0-rc3): the 50 message bits and 162 channel
  symbols of 51 messages (plain, compound callsign, and six-character
  locator with hashed call) are in `tests/data/wsprcode_vectors.tsv`. The
  protocol tests check the packer, the unpacker, the encoder, the
  interleaver, the sync pattern and the hash against them.
- `wsprd`: the decoder the bench compares against (`bench/wspr-compare.sh`).
  Its output is compared spot by spot with ours.

## What is ours

The receiver is written from the signal definition: the 375 Hz baseband,
the sync search over frequency, time and drift, the refinement of each
candidate (including drift that bends over the two minutes, and following
a frequency that wanders stretch by stretch), soft bits from single symbols
and from blocks of two to six symbols detected together, soft bits weighed
by the noise measured on each tone around each symbol (the sync bit names
two tones a symbol cannot be on, so they show the noise and any other
signal there), the Fano sequential decoder (the textbook algorithm, with
our own metric settings) run from both ends of the message, signal
reconstruction and subtraction, the rules that reject weak-evidence
decodes, and the memory that looks again for messages heard in earlier
periods.

Decoding from the end of the message uses only the code's definition: the
encoder starts and ends with an empty register, so the coded bits read
backwards are a convolutional code with the tap order reversed.

## Tests

- Field-exact: the `wsprcode` vectors.
- Generated signal with noise: four transmissions at -18 to -27 dB (2500
  Hz reference bandwidth) with drift and time offsets; a repeat too weak to
  decode alone that the memory finds; the channel path from 48 kHz IQ.
- Noise only: no decodes. The backward search returns the same message as
  the forward one.
- Real signal: 102 recordings in the corpus (`bench/wspr-compare.sh`, bench
  gate `wspr_corpus_20m`). None is small enough to vendor (2.7 MB each).
