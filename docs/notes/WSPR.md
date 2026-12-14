# WSPR: implementation notes

`crates/xng-mode-wspr` decodes WSPR (Weak Signal Propagation Reporter,
the two-minute WSPR-2 form), the beacon mode amateurs use to map HF
propagation. A station sends its callsign, grid square and power in a
transmission 110.6 s long and 6 Hz wide, starting one second into an even
UTC minute. All stations on a band share a 200 Hz slot, and a good
receiver digs them out down to about -30 dB in a voice bandwidth.

Mode: `--mode wspr`.

## Status: decodes real recordings, more of them than WSJT-X's wsprd

Measured on 102 real two-minute recordings of the 20 m WSPR slot (xng-corpus
`iq/wspr/`: N6OL in Nebraska and AF9W in Washington state, 21 August 2017,
both CC BY 4.0) with `bench/wspr-compare.sh`. Counts are distinct messages
per period. wsprd is WSJT-X 2.7.0-rc3 at its three settings: default, `-d`
and `-d -o 4`, its deepest.

Both decoders learn from earlier periods, so there are two comparisons.

**As used: every decoder gets the files in time order and keeps what it
learnt.**

| Set | Periods | xng | xng live | wsprd | wsprd -d | wsprd -d -o 4 |
|---|---|---|---|---|---|---|
| `n6ol-20m-2017-08-21` | 66 | **1148** | 1107 | 824 | 901 | 954 |
| `af9w-20m-2017-08-21` | 36 | **314** | 299 | 259 | 263 | 276 |
| **Both** | 102 | **1462** | 1406 | 1083 | 1164 | 1230 |
| CPU seconds for all 102 (12240 s of audio) | | 265 | 126 | 327 | 988 | 1206 |
| Peak memory, MiB | | 15 | 15 | 22 | 22 | 22 |

**Memory off on both sides: each period decoded on its own** (xng
`--no-history`; wsprd `-H`, one process per file in an empty directory).

| Set | Periods | xng | wsprd | wsprd -d | wsprd -d -o 4 |
|---|---|---|---|---|---|
| `n6ol-20m-2017-08-21` | 66 | **962** | 824 | 900 | 899 |
| `af9w-20m-2017-08-21` | 36 | **272** | 259 | 263 | 262 |
| **Both** | 102 | **1234** | 1083 | 1163 | 1161 |
| CPU seconds | | 237 | 328 | 983 | 1282 |
| Peak memory, MiB | | 15 | 21 | 21 | 21 |

CPU seconds are user plus system time of the whole decoder process on a
4-core x86 cloud machine; they move by about 10% from run to run there.

What the numbers say, and what they do not:

- **Decodes.** xng decodes more than wsprd at every wsprd setting, on both
  sets, with memory on both sides and with memory off on both sides. With
  no memory at all xng (1,234) is level with wsprd's deepest setting with
  its memory (1,230).
- **What memory adds.** WSPR beacons repeat the same message every few
  periods. xng remembers the messages it has decoded (for 60 periods, two
  hours) and looks for them again in signals too weak to decode from
  nothing; 228 of the 1,462 are such repeats, marked `aid: history`.
  wsprd's memory is its callsign hash table, which its ordered-statistics
  step (`-o`) leans on: without it `-d -o 4` decodes no more than `-d`.
- **Search window.** xng searches 112 Hz either side of the slot centre,
  wsprd 110 Hz by default. 22 of xng's 1,462 spots (21 of the 1,234) are
  stations 1 to 2 Hz outside wsprd's window. Leaving them out changes no
  comparison above: memory off, 944 against 900 and 269 against 263.
- **CPU.** At full depth xng uses about 80% of the CPU time of wsprd's
  default setting, and a fifth to a quarter of its deeper settings. The
  live setting (`--demod-effort live`) uses about 40% of wsprd's default
  and still decodes more than wsprd's deepest (1,406 against 1,230).
- **Memory.** 15 MiB peak for xng's decoder process, 21 to 22 MiB for
  wsprd.
- **False decodes.** Four checks.
  Noise alone gives none.
  With every candidate's soft bits flipped by a fixed random pattern, so
  that nothing sent can decode (`wspr_wav --scramble`), the 102 periods
  give one message: one false decode from a long search in about 6,000
  candidates. Two rules keep it there: every decode must clear a
  correlation level on its single-symbol soft bits, and a compound
  callsign or six-character locator that comes out of a long search needs
  a better fit, because five in six random messages are of those kinds and
  few real ones are.
  A repeat found from memory must beat the second-best remembered message
  by a margin; with 1,000 made-up messages added to the memory in each of
  the 102 periods (102,000 chances), none was accepted.
  Every message xng decodes once and no wsprd run decodes anywhere in the
  two sets was read: three, each a callsign whose prefix and grid square
  agree. Nobody has the ground truth of an on-air recording, so this is a
  plausibility check. wsprd's own lists hold a few messages that cannot be
  real (`8/8O0EQE 33`); they are counted in its totals as they come.
- **SNR** reads 1 to 2 dB lower than wsprd's on the same spot. Frequency
  and time offset agree.
- **What was not measured.** No live reception. One band, one day, two
  receivers. Decoding from an SDR's IQ is tested on generated signals only.
  On generated signals in white noise xng and wsprd both stop between -30
  and -32 dB; that is a diagnostic and not a result to quote.

## Using it

Saved audio (mono WAV of an upper-sideband receiver, the file WSJT-X or
WSPR saves):

```
xng decode 170821_1642.wav -m wspr -c 14.0956
16:42:00.000 [wspr] 14.096 MHz WSPR -10  1.0 14.096996 -1  KM4LLF FM18 27
```

`-c` is the dial frequency; the WSPR slot is 1400 to 1600 Hz above it. A
file named `YYMMDD_HHMM.wav` is dated from its name. The columns are the
period's UTC start, SNR in dB (2500 Hz), time offset in seconds, the
signal's radio frequency in MHz, its drift in Hz over the transmission,
and the message.

From a radio, give the dial frequency as the channel:

```
xng listen -m wspr -c 14.1 -r 240000 --channels 14.0956
```

`xng scan -m wspr` knows the dial frequency of each band (1.8366 to 50.293
MHz). FT8, FT4 and WSPR channels can share one capture. The computer's
clock must be right to within a second or two.

JSON output carries `body.type = "wspr"` with `details`: `text`, `call`,
`grid`, `power_dbm`, `message_type` (1 plain, 2 compound callsign, 3
hashed callsign with a six-character grid), `snr_db`, `dt_s`, `drift_hz`,
`audio_hz`, `dial_hz`, `rf_hz`, `period_utc`, and `aid` for a repeat found
from memory.

## How the decoder works

One period of 12 kHz audio in, spots out (`src/decode.rs`):

1. **Baseband.** One filter takes the 375 Hz around 1500 Hz down to
   complex baseband at 375 samples per second (256 per symbol).
2. **Search.** A spectrogram is compared with the fixed 162-symbol sync
   pattern over frequency, start time (-4.2 to +4.5 s) and linear drift
   (up to 5 Hz over the transmission). A strong candidate with a second
   good fit at another drift gives two candidates (two stations on one
   frequency drifting apart).
3. **Per candidate.** A 47 Hz slice around the candidate is refined in
   frequency, time and drift, first on the sync pattern and then on how
   well neighbouring symbols add up in phase.
4. **Soft bits** several ways: single symbols (plain, and scaled by the
   local signal level so a fade does not shout), blocks of two to six
   symbols detected together, which gain when the signal's phase holds
   still, and single symbols weighed by the noise around them. For that
   last kind the sync pattern helps twice: it says which two of the four
   tones a symbol cannot be on, so those two show what else is there (a
   carrier, a burst, another station), tone by tone and symbol by symbol,
   and a covered symbol then counts for little instead of for a lot.
5. **Decoding.** The constraint length 32 code is decoded by a Fano
   sequential decoder, run from the start of the message and, if that
   fails, from its end: a stretch of covered symbols near one end stops
   the search from that end and hardly slows the other. A quick pass with
   a small search budget runs on every candidate. Only when a round finds
   nothing new does the deep pass run: it also fits drift that bends
   (transmitters warming up), follows a clear signal whose frequency
   wanders in no such shape (nine-symbol stretches, joined by the path
   with the most sync), allows a long search, and then tries the
   remembered messages.
6. **Subtraction.** Each decoded signal is rebuilt with its measured
   amplitude and phase and subtracted; the search repeats on what is left,
   up to eight rounds.

`src/protocol.rs` holds the message packing (three message types and the
15-bit callsign hash), the code, the interleaver and a signal generator.
The UTC period slicing is shared with FT8 (`xng-mode-ft8/src/slots.rs`).

## Open gaps

- No live reception test with a radio.
- Spots are not uploaded to WSPRnet. That is what most WSPR receivers are
  for, so it is the natural next step.
- Only WSPR-2. WSPR-15 and FST4W are not decoded.
- The real-signal gate needs the corpus (each recording is 2.7 MB); the
  public repository's tests use the `wsprcode` vectors and generated
  signals.
- The dashboard shows spots in the message log only.

Sources and the clean-room boundary are in
[`crates/xng-mode-wspr/PROVENANCE.md`](../../crates/xng-mode-wspr/PROVENANCE.md).
