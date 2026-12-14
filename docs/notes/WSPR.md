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
both CC BY 4.0) with `bench/wspr-compare.sh`. Every decoder gets the files
in time order. Counts are distinct messages per period.

| Set | Periods | xng | xng live | xng, memory off | wsprd | wsprd -d | wsprd -d -o 4 |
|---|---|---|---|---|---|---|---|
| `n6ol-20m-2017-08-21` | 66 | **1079** | 1041 | 889 | 824 | 901 | 954 |
| `af9w-20m-2017-08-21` | 36 | **307** | 282 | 259 | 259 | 263 | 276 |
| **Both** | 102 | **1386** | 1323 | 1148 | 1083 | 1164 | 1230 |
| CPU seconds for all 102 (12240 s of audio) | | 236 | 121 | 196 | 327 | 988 | 1206 |
| Peak memory, MiB | | 14 | 14 | 14 | 22 | 22 | 22 |

CPU seconds are user plus system time of the whole decoder process on a
4-core x86 cloud machine; they move by about 10% from run to run there.

What the numbers say, and what they do not:

- **Decodes.** At full depth xng decodes 1,386 spots where wsprd (WSJT-X
  2.7.0-rc3) decodes 1,083 at its default setting, 1,164 with `-d` and
  1,230 with `-d -o 4`, its deepest.
- **Part of the lead is memory.** WSPR beacons repeat the same message
  every few periods. xng remembers the messages it has decoded (for 60
  periods, two hours) and looks for them again in signals too weak to
  decode from nothing; 238 of the 1,386 are such repeats, marked
  `aid: history`. With memory off xng decodes 1,148: more than wsprd's
  default and less than its two deeper settings (which cost three to four
  times wsprd's default CPU).
- **CPU.** At full depth xng uses about 70% of the CPU time of wsprd's
  default setting, and a fifth to a quarter of its deeper settings. The
  live setting (`--demod-effort live`) uses about 40% of wsprd's default
  and still decodes more than wsprd's deepest (1,323 against 1,230).
- **Memory.** 14 MiB peak for xng's decoder process, 22 MiB for wsprd.
- **False decodes.** Three checks. Noise alone gives none. A repeat found
  from memory must beat the second-best remembered message by a margin;
  with 300 made-up messages added to the memory in each of the 102 periods
  (30,600 chances), none was ever accepted. And every decode must clear a
  correlation level on its plain single-symbol soft bits; that rule was
  added after three nonsense decodes (callsigns that cannot exist) came
  out of long searches, and it costs one plausible decode. The xng-only
  decodes from callsigns wsprd never decodes in a set were read one by one:
  callsign prefix and grid square agree in each. Nobody has the ground
  truth of an on-air recording, so this is a plausibility check.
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
   (up to 5 Hz over the transmission).
3. **Per candidate.** A 47 Hz slice around the candidate is refined in
   frequency, time and drift, first on the sync pattern and then on how
   well neighbouring symbols add up in phase.
4. **Soft bits** several ways: single symbols (plain, and scaled by the
   local signal level so a fade does not shout), and blocks of two to six
   symbols detected together, which gain when the signal's phase holds
   still.
5. **Decoding.** The constraint length 32 code is decoded by a Fano
   sequential decoder. A quick pass with a small search budget runs on
   every candidate. Only when a round finds nothing new does the deep pass
   run: it also fits drift that bends (transmitters warming up), allows a
   long search, and then tries the remembered messages.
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
