# Provenance: xng-mode-ft8

FT8 and FT4 decoder: 12 kHz receiver audio in, decoded messages out.

## Sources

- **"The FT4 and FT8 Communication Protocols"**, Steve Franke K9AN, Bill
  Somerville G4WJS and Joe Taylor K1JT, QEX July/August 2020, and the
  support files published with it. The authority for everything on the
  air: symbol rates and tone spacing, the Costas sync arrays, the Gray
  map, the GFSK pulse (BT 2.0 for FT8, 1.0 for FT4), the FT4 scrambling
  sequence, the 14-bit CRC (polynomial 0x2757 over the message padded to
  82 bits), the (174,91) LDPC code, and the layout of every 77-bit message
  type (standard, non-standard call, DXpedition, Field Day, RTTY Roundup,
  EU VHF, telemetry, free text) with the 28-bit call, 15-bit grid/report
  and 10/12/22-bit hash fields.
- `src/tables.rs` (parity checks and generator matrix) was produced by a
  script from `parity.dat` and `generator.dat` of those support files. The
  ARRL/RAC section list and the RTTY Roundup state list are the published
  lists.

## Reference programs: run, never read into this code

WSJT-X is GPL-3. Its source was not copied or translated. Three of its
programs were run as oracles:

- `ft8code` and `ft4code` (WSJT-X 2.7.0-rc3): the 77 message bits and the
  channel symbols of 53 messages covering every message type are in
  `tests/data/ft8code_vectors.tsv`. `unpack_matches_ft8code` checks the
  unpacker against them, and the encoder tests check the CRC, the parity
  bits and the tone sequence.
- `hash22calc`: the 22-bit hashes of `K1ABC` and `PJ4/K1ABC` in the hash
  test.
- `jt9 -8` / `jt9 -5`: the decoder the bench compares against
  (`bench/ft8-compare.sh`). Its output is compared message by message with
  ours; nothing else is taken from it.

ft8_lib (Kārlis Goba, MIT) is the second reference decoder in the bench. It
is run as a program too. Its test recording `test/wav/20m_busy/test_01.wav`
and the message list beside it are vendored as
`tests/data/ft8_20m_busy_01.wav` and `.txt` (MIT, Copyright (c) 2018 Kārlis
Goba).

## What is ours

The receiver is written from the signal definition, not from another
decoder: the spectrogram and Costas search, the per-candidate baseband and
fine alignment, soft bits over one to four symbols, the min-sum belief
propagation schedule, the ordered-statistics decoder and when it is tried,
signal reconstruction and subtraction, the decoder for two strong stations
on one frequency (the second-strongest tone of each symbol carries the
weaker station where the two differ), and the memory of earlier periods
(who called whom, and so which messages to look for). Belief propagation
and ordered-statistics decoding are textbook algorithms (Fossorier and Lin,
1995, for the latter).

## Tests

- Field-exact: `unpack_matches_ft8code` (53 messages, all types).
- Real signal: `real_recording_20m` (every one of the 24 listed messages,
  and at least 29 in all; jt9 gives 27).
- Generated signal with noise: FT8 at 0 and -19 dB, FT4 at 0 and -15 dB
  (2500 Hz reference bandwidth), through the decoder and through the
  channel path from 48 kHz IQ.
- Noise only: no decodes in either protocol.
