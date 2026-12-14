# FT8 and FT4: implementation notes

`crates/xng-mode-ft8` decodes FT8 and FT4, the weak-signal digital modes
that carry most amateur HF contacts today. Stations take turns in fixed
periods locked to UTC (15 s for FT8, 7.5 s for FT4) and send one 77-bit
message per period: callsigns, a grid square or a signal report. A 2.5 kHz
slice of a busy band holds dozens of overlapping signals, most of them
below the noise in a voice bandwidth.

Modes: `--mode ft8` and `--mode ft4`.

## Status: decodes real recordings, more of them than WSJT-X

Measured on 198 real receiver recordings (xng-corpus `iq/ft8/`, `iq/ft4/`)
with `bench/ft8-compare.sh`. Counts are distinct messages per period. jt9
is WSJT-X 2.7.0-rc3 at its deepest setting (`-d 3`).

Both decoders use what they heard in earlier periods, so there are two
comparisons: as used (every decoder gets the files of a set in time order
in one run), and with that memory off on both sides (xng `--no-history`;
jt9 as one process per file), which compares the decoding of a period on
its own.

| FT8 set | Periods | xng | xng live | jt9 -d 3 | jt9 -d 3, wide | ft8_lib | xng, no memory | jt9, no memory |
|---|---|---|---|---|---|---|---|---|
| `ft8lib-20m-busy` (crowded 20 m) | 38 | **1084** | 1040 | 1037 | 1030 | 694 | **1084** | 1032 |
| `ft8lib-test` | 24 | **435** | 417 | 432 | 431 | 285 | **435** | 429 |
| `ic8tem-40m-2026-11-26` (40 m evening) | 73 | **2591** | 2426 | 2399 | 2387 | 1014 | **2344** | 2142 |
| `ic8tem-n5j-pileup-2024-08-11` (DXpedition pile-up) | 21 | **220** | 219 | 203 | 198 | 140 | **212** | 196 |
| `ic8tem-misc` | 2 | **44** | 43 | 39 | 35 | 23 | **44** | 39 |
| **All FT8** | 158 | **4374** | 4145 | 4110 | 4081 | 2156 | **4119** | 3838 |
| CPU seconds for all 158 (2370 s of audio) | | 200 | 87 | 399 | 445 | 3 | 198 | 498 |
| Peak memory, MiB | | 14 | 15 | 70 | 70 | 15 | 15 | 70 |

| FT4 set | Periods | xng | xng live | jt9 -d 3 | jt9 -d 3, wide | ft8_lib | xng, no memory | jt9, no memory |
|---|---|---|---|---|---|---|---|---|
| `ic8tem-40m-2026-11-26` | 40 | **197** | 196 | 187 | 187 | 148 | **188** | 187 |
| CPU seconds (300 s of audio) | | 7.4 | 5.8 | 10.0 | 12.7 | 0.4 | 7.3 | 34 |
| Peak memory, MiB | | 14 | 14 | 60 | 60 | 15 | 14 | 60 |

CPU seconds are user plus system time of the whole decoder process on a
4-core x86 cloud machine; they move by about 10% from run to run there.
jt9's "no memory" CPU includes starting the program once per file, so
compare CPU against the `jt9 -d 3` column.

What the numbers say, and what they do not:

- **Decodes.** At full depth xng decodes more than `jt9 -d 3` on every FT8
  set and on the FT4 set, both as used and with memory off on both sides:
  6% more over all FT8 periods as used, 7% more with memory off. jt9 is
  shown at its default audio range (200 to 4007 Hz) and with the range
  opened to the 100 to 5000 Hz xng searches; it decodes slightly fewer
  with the wide range.
- **What memory is.** xng remembers who called whom in the last two
  periods and looks for the replies it expects (marked `aid: history` in
  the output). jt9 does something similar across the files of one run
  (its `a7` decodes: 257 on the 40 m set). Running jt9 one file at a time
  switches that off, which is the "no memory" column.
- **The margins that are thin.** `ft8lib-test`: 435 against 432. FT4 with
  memory off: 188 against 187. There is only one FT4 set, so the FT4
  figures rest on 40 periods from one evening.
- **The live setting** (`--demod-effort live`, the default when listening
  to a radio) trades decodes for CPU: about a fifth of jt9's CPU on FT8
  and still more decodes than jt9 over all sets (4,145 against 4,110),
  but fewer than jt9 on one set (`ft8lib-test`, 417 against 432).
- **CPU.** FT8 at full depth costs half of jt9's CPU time. FT4 at full
  depth costs about three quarters of jt9's (7.4 s against 10.0 s).
- **Memory.** About 14 MiB peak for xng's decoder process against 60 to 70
  MiB for jt9.
- **ft8_lib** (the small MIT decoder used in embedded projects) is far
  faster than both and decodes about half as much on these sets.
- **False decodes.** Noise alone gives none (test `noise_gives_no_decodes`).
  Every message xng decodes and jt9 does not, anywhere in the same set,
  was checked for a callsign that jt9 decodes somewhere in that set or
  that xng decodes more than once: seven messages in the 158 periods have
  neither, and in each the callsign prefix and grid square agree (an
  Italian call in JN33, a Hawaiian one in BL01, and so on). That is a
  plausibility check, not a proof: nobody has the ground truth of an
  on-air recording.
- **What was not measured.** No live reception: all of this is from saved
  audio. The recordings are from two bands (20 m and 40 m) and three
  receivers. Decoding from an SDR's IQ is tested only on generated signals
  (`channel_decoder_finds_signals_in_iq`).

Generated-signal tests (white noise, 2500 Hz reference bandwidth) hold FT8
at -19 dB and FT4 at -15 dB. They guard against regressions; they are not a
claim about sensitivity on the air.

## Using it

Saved audio (12 kHz or any other rate, mono WAV of an upper-sideband
receiver, one or many periods):

```
xng decode 191111_110130.wav -m ft8 -c 14.074
11:01:30.000 [ft8] 14.074 MHz FT8  -9  0.7  683  CQ TA6CQ KN70
11:01:30.000 [ft8] 14.074 MHz FT8 -19  1.2 2479  TK4LS YC1MRF 73
```

`-c` is the dial frequency the audio was recorded on. A file named the way
WSJT-X names its recordings (`YYMMDD_HHMMSS.wav`) is dated from its name;
any other file is taken to start on a period boundary. The columns are the
period's UTC start, SNR in dB (2500 Hz bandwidth), time offset in seconds,
audio frequency in Hz and the message.

From a radio, give the dial frequency as the channel. The channel is the
3 kHz above it:

```
xng listen -m ft8 -c 14.1 -r 240000 --channels 14.074
```

Several dial frequencies inside one capture decode side by side. `xng scan
-m ft8` knows the usual dial frequency of each band (1.840 to 50.313 MHz
for FT8, 3.575 to 50.318 MHz for FT4).

Live decoding needs the computer's clock right to within about a second
(NTP is enough): periods are cut on UTC. Decoding a period starts when it
ends and runs on its own thread; if a period is still being decoded when
the next one ends (a very slow machine), the next one is dropped and
counted rather than queued.

JSON output (`--json`, `--jsonl`, the feeds) carries `body.type = "ft8"`
for both modes with `details`: `protocol` (`FT8`/`FT4`), `text`,
`message_type`, the callsigns, `grid`, `report`, `snr_db`, `dt_s`,
`audio_hz`, `dial_hz`, `rf_hz`, `period_utc`, and `aid` when the decode
leaned on an assumption (`cq` or `history`). `raw` is the 77 message bits.

## How the decoder works

One period of 12 kHz audio in, messages out (`src/decode.rs`):

1. **Search.** A spectrogram at half-symbol, half-tone steps is correlated
   with the Costas sync arrays (three 7-symbol arrays in FT8, four
   4-symbol arrays in FT4) over frequency and time.
2. **Per candidate.** The signal is brought to baseband at 32 samples per
   symbol, and its frequency and timing are refined on the sync symbols.
3. **Soft bits** are computed several ways: one symbol at a time, and
   jointly over two, three and four symbols (better when the signal is
   steady, worse when it fades).
4. **Decoding.** The (174,91) code is decoded by belief propagation
   (min-sum), then by ordered-statistics decoding of the most reliable
   bits when that fails. The 14-bit CRC must pass.
5. **Two stations on one frequency.** When the sync is clear and nothing
   decodes, the strongest and second-strongest tone of each symbol are
   taken as two stations; where they differ, each stretch of symbols is
   tried with the stronger and with the weaker one on top.
6. **Assumptions.** If nothing decodes, the first 29 bits are assumed to be
   a plain CQ and decoding is tried again; then the messages expected from
   stations heard in the last two periods are compared with the signal.
7. **Subtraction.** Each decoded signal is rebuilt (GFSK, with its measured
   amplitude and phase over time), subtracted from the audio, and the
   search runs again on what is left: up to four passes. A candidate that
   failed is tried again in a later pass only if something was subtracted
   near it.

Hashed callsigns (`<...>`) are resolved from a table of the 10, 12 and
22-bit hashes of every callsign heard in the session.

`src/slots.rs` turns a channel of IQ into periods of audio (shared with
WSPR): a down-converter to 12 kHz centred 3 kHz above the dial, then
slicing on UTC from the wall clock when live or from the file's own time
when replaying. `src/channel.rs` is the xng channel decoder.

## Open gaps

- No live reception test with a radio.
- The dashboard shows these messages in the message log only: there is no
  band activity view or map of grid squares yet.
- Decodes are not uploaded to PSK Reporter.
- FT8's contest and DXpedition message types are unpacked and checked
  against `ft8code`, but the corpus recordings hold few of them.
- No real FT4 recording with an open licence was found, so the public
  repository's FT4 tests use generated signals; the real FT4 set is in the
  private corpus.
- SNR is estimated our own way and reads within a few dB of WSJT-X's.

Sources and the clean-room boundary are in
[`crates/xng-mode-ft8/PROVENANCE.md`](../../crates/xng-mode-ft8/PROVENANCE.md).
