# EOT / HOT (AAR S-9152 rail End/Head-of-Train) — implementation notes

Native rail End-of-Train / Head-of-Train telemetry decode core for
`xng-mode-eot`. North-American freight rail uses a short two-way
telemetry link between the locomotive (HOT, Head-of-Train, at the front)
and the rear-car device (EOT, End-of-Train): the EOT periodically reports
brake-pipe pressure, motion, marker-light and battery status to the head
end, and the head end can command the EOT (e.g. emergency brake). On air
it is narrowband FM carrying **1200 bit/s audio FSK**: NRZ bits, mark
(logical 1) on a **1200 Hz** tone and space (logical 0) on **1800 Hz**, on
two channels:

- EOT → HOT (rear-to-front telemetry): **457.9375 MHz**
- HOT → EOT (front-to-rear command):   **452.9375 MHz**

Direction comes from the layout: the rear unit's 144-bit telemetry
block is `kind: "eot"`, the head end's 672-bit command frame is
`kind: "hot"` (`hot.rs`).

The link standard is AAR S-5701 (MSRP Section K Part I). It is not public;
Kevin's licensed copy was read in December 2026 (not redistributed, facts
only) and confirms everything below; see "S-5701 check". Before that the
bit layout, field semantics, and the BCH check are anchored to
the field map shared byte-for-byte by two independent public decoders
(ereuter/PyEOT and russinnes/EOTDecode). The modulation comes from PyEOT's
GNU Radio flowgraph (NBFM receive to audio, shift the audio by 1500 Hz,
quadrature demod, clock recovery at 1200 bit/s, slice; no Manchester
step) and from its sample recording, whose energy all sits between 900
and 2100 Hz.

Status: **OFF-AIR CHECKED.** PyEOT's `demo3eot.wav` (three EOT bursts)
decodes 3 of 3 packets, all BCH-clean (units 39572, 10690, 19472). Until
December 2026 xng modelled the link as direct FSK on the carrier with
Manchester chips and decoded **0** of those packets; the self-made
modulator matched that wrong model, so the synthetic tests passed.

## Pipeline

```
wideband capture IQ
  → Ddc                      mix by freq_offset_hz, decimate to CHANNEL_RATE (24 000 S/s)
  → FM discriminator         arg(x · conj(x_prev)) = receiver audio
receiver audio (or a WAV recording: EotAudioDecoder / xng decode FILE.wav)
  → demod::AfskDemod         1200/1800 Hz one-bit tone correlators, 2 slicers x 8 clock phases
  → hunt                     101010 + 11-bit frame sync (one error allowed in each)
  → bch::repair              up to 2 bit errors over the 63 protected bits (hunt errors + repairs <= 2)
  → acceptance checks        inexact packets: bit sync behind them; 2-bit repairs on weak bits only
  → frame::parse_packet      LSB-first field map
  → frame::EotFrame          (serde JSON) → to_message → xng_types::Message bus form
```

Entry points:

- `EotChannelDecoder::new(input_rate, freq_offset_hz)` — channelized IQ
  (mirrors the NAVTEX `NavtexChannelDecoder` contract). `CHANNEL_RATE =
  24 000` (20 samples per bit), `CHANNEL_PASSBAND_HZ = 6 000` (one-sided:
  about ±3 kHz deviation plus the 1800 Hz tone and some tuning offset).
- `EotAudioDecoder::new(rate)` — receiver audio at any rate ≥ 8 kS/s
  (`examples/eot_wav.rs` decodes a WAV with it; `xng decode FILE.wav -m eot`
  FM-modulates a mono WAV back into IQ and goes through the channel
  decoder).
- `scan_bits(bits)` — hard-bit helper: hunt + parse over a logical bit
  stream.

## AFSK demod (`demod.rs`)

- Mark and space tone correlators: the audio is mixed with 1200 Hz and
  1800 Hz oscillators and summed over a one-bit sliding window; the tone
  magnitudes `|M|`, `|S|` drive the slicers.
- Two slicers: raw `|M| - |S|`, and the same with each tone divided by
  its own peak envelope (24-bit time constant). De-emphasised or
  pre-emphasised audio tilts one tone well below the other; the
  normalised slicer still splits them.
- Eight bit-clock phases per slicer, free running at 1200 bit/s. A burst
  is about 100 bits, so crystal error never slips a bit inside one, and
  one of the eight phases always samples within 1/16 bit of the ideal
  point. No timing loop, so noise cannot walk the clock off.
- Each of the 16 lanes treats every new bit as the possible end of a
  packet: the 17 bits before the last 63 must be the hunt run (at most
  one error in the 6-bit tail and one in the frame sync), then
  `bch::repair` must succeed on the 63, with at most two fixes in all
  (hunt errors + BCH fixes).
- A packet that is not exact (any hunt error or repaired bit) must also
  pass two checks. Every lane tries every bit offset, so the BCH decoder
  sees a steady stream of words, and some land within two bits of a
  codeword:
  - a bit sync behind it: an alternating run of at least 16 bits in the
    96 bits before the frame sync. The run need not touch the frame sync:
    a repeater heard off air sends 16 non-alternating bits between the
    two.
  - for a two-bit repair, both flipped bits must be among the 16 least
    confident of the 63. A bit's confidence is the slicer output summed
    over the last half bit, signed so that it is negative when it
    disagrees with the bit. One-bit repairs are exempt: off air, real
    single errors on confident bits are common.
- The lanes of one burst finish within about a bit of each other. A
  packet is held for two bits while they vote on its trailer, each lane
  weighted by its trailer margin over the median margin of its 63 checked
  bits. When no lane's margin agrees with its reading, or the votes
  cancel exactly, the trailer is left out (unknown). At the end of the
  input the packets still held are reported.
- The same packet again within 0.5 s is reported once if its trailer
  matches too. A direct copy (trailer 1) and a repeater's copy (trailer 0)
  of the same packet are both reported: off air they come 0.12-0.48 s
  apart. An unknown trailer matches either. Identical packets further
  apart (a real retransmission) are reported again.

Measured on PyEOT's recording, FM-modulated (±3 kHz) with complex noise
added, 40 seeds per level, carrier-to-noise in 12.5 kHz: 120/120 packets
at 6 dB and above, 102/120 at 5 dB, 44/120 at 4 dB, 5/120 at 3 dB, and no
wrong packet at any level. No packet from ten minutes of pure noise.
Before the acceptance checks, the same run gave 118/120 at 6 dB, 98/120
at 5 dB and 45/120 at 4 dB, and a wrong packet at each of 12, 8 and
3 dB.

## Frame sync and packet hunt (`lib.rs` / `frame.rs`)

The logical bit stream is hunted for a **17-bit run**
`10101011100010010` (cited PyEOT/EOTDecode search):

- `BIT_SYNC_TAIL = 101010` — the 6-bit tail of the alternating bit-sync
  (clock) preamble;
- `FRAME_SYNC = 11100010010` — the 11-bit frame sync word that opens every
  packet.

The cited decoders take `buffer[6:]` after the match, so the frame sync
becomes `packet[0:11]`. `scan_bits` reproduces this: a match at index `i`
means the packet starts at `i + BIT_SYNC_TAIL.len()`; it slices the
following `PACKET_BITS = 74` bits, calls `parse_packet`, and on success
skips past the packet so it does not re-match inside it.

## AAR S-9152 packet layout (`frame.rs`)

Both cited decoders model a **74-bit packet** after the bit sync:

```text
  packet[ 0:11]  frame sync word  = 11100010010   (11 bits)
  packet[11:56]  data block       (45 bits, BCH-protected)
  packet[56:74]  BCH check word    (18 bits, ciphered)
  packet[74]     trailer bit      (1 bit, not covered by the check)
```

`DATA_START = 11`, `DATA_END = 56`, `PACKET_BITS = 74`. `parse_packet`
returns `None` if the slice is short or the frame sync word is wrong.

**Trailer.** The demod hands over the trailer as a 75th bit, one bit
after the check ends. `EotFrame.repeater` is `Some(trailer == 0)`, or
`None` when the slice stops at 74 bits. Later revisions of the standard
send 1 from an EOT unit and 0 from a repeater; the initial standard
always sent 1. The
bit has no check of its own, so it is reported as the lanes vote it.
Within one burst duplicates are matched on the 74 checked bits only, so a
lane that misreads the trailer cannot make a second packet. In a
13-minute off-air EOT recording (January 2024):
- **Repeater traffic.** 285 of the 291 packets xng decodes read 0, from
  22 units. Those frames all carry one transmitter's marks: the same
  discriminator DC level and deviation, the same nonstandard bit-sync
  ending (`0100011001` then `101010`), and the same schedule of three
  pairs 0.5 s apart.
- **Direct traffic.** The one unit also heard directly has its own carrier
  offset and a plain 73-bit alternating bit sync, and reads 1 on its
  direct copies.
- **Repeater frames that read 1.** Four frames with the repeater's marks
  read 1 in every lane, and in another decoder too. They are reported as
  read; the bit alone can't tell them from a direct copy.
- **Misreads.** Another decoder reads the trailer differently on 2 of
  the 291 packets, both weak reads on its side.

### Data-block field map

Bit indices into the 74-bit packet, sliced exactly as the cited decoders
slice them. **Multi-bit fields are stored LSB-first on the wire**: the
decoders reverse each slice before `int(..., 2)`, which equals reading the
original slice LSB-first — reproduced here by `field_rev`.

| Bits | Field | Notes |
|---|---|---|
| `[11:13]` | chaining | 2 bits, reversed; MSB = first block, LSB = last block; 11 = a message of one block |
| `[13:15]` | battery condition | 2 bits, reversed; 11 OK, 10 Low, 01 Dead, 00 Not Monitored (later revisions; the initial standard says "very weak", PyEOT "Very Low") |
| `[15:18]` | message type | 3 bits; `0b111` ⇒ status/arm message |
| `[18:35]` | unit address | 17 bits, reversed → integer (the device's programmed ID) |
| `[35:42]` | brake-pipe pressure | 7 bits, reversed → psig integer |
| `[42]` | spare | 1 bit (two-way units) |
| `[43:50]` | battery charge used | 7 bits, reversed → percent of charge used: 0-100, 101-127 invalid data (two-way units) |
| `[50]` | valve circuit / disconnect | 1 bit |
| `[51]` | conf / arm indicator | 1 bit; with message type `0b111`: 0 Arming, 1 Armed |
| `[52]` | turbine (charger running) | 1 bit |
| `[53]` | motion | 1 bit; 1 = EOT detects train motion |
| `[54]` | marker-light battery | 1 bit |
| `[55]` | marker-light status | 1 bit (on/off) |

`EotFrame` carries every field above plus `battery_condition_text`,
`bch_ok`, and (only for message type `0b111`) `arm_status`
(`"Arming"`/`"Armed"`). `arm_status` is `None` and skipped in JSON for
every other message type.

The 2 **chaining** bits (`[11:13]`) fall inside the BCH-protected data
block. The standard defines them: the MSB flags the first
block of a message and the LSB the last, so 11 is a message of one block
(every frame seen off air) and a chain of three is 10, 00, 01. The
initial standard and later revisions send them LSB first, like every
other field, so `packet[11]` is the last-block flag. xng read them the
other way round before December 2026, which only mattered for chained
messages.

## BCH(63,45) ciphered check (`bch.rs`)

The frame uses a systematic binary BCH(63,45) code narrowed in the field
decoders to an **18-bit check word**: modulo-2 polynomial division of the
45-bit data block by a 19-bit generator, with the remainder XOR-ed against
a fixed 18-bit "cipher" key. Both decoders agree byte-for-byte:

- `GENERATOR = 1111001101000001111` (19 bits → degree-18 generator);
- `CIPHER = 101011011101110000` (18 bits);
- `CHECK_BITS = 18`.

Verify path (`ciphered_check` / `verify`), reproducing the decoders'
arithmetic exactly:

1. reverse `packet[11:56]` to LSB-first;
2. `checkbits` = mod-2 long-division remainder by `GENERATOR` (append
   `len(gen)-1` zeros, XOR the generator in whenever the leading bit is 1,
   keep the trailing 18 bits — standard CRC-style systematic remainder,
   mirroring `helpers.checkbits` / `helpers.mod2div`);
3. XOR the remainder with `CIPHER`;
4. a frame is valid when that equals `packet[56:74]` (sets `bch_ok`).

`repair(word)` corrects up to **two** bit errors anywhere in the 63
protected bits (data + check), from a table of the syndromes of every one-
and two-bit error pattern (the code is linear: XOR-ing the cipher back out
leaves a plain BCH syndrome). BCH(63,45) has minimum distance 7, so three
could be corrected; the demod stops at two, and needs the acceptance
checks above for any packet that is not exact. Without them, off-air
recordings gave wrong packets: a damaged reading repaired into a
neighbouring codeword, 4-6 data bits from the real packet, or to a unit
address that never occurs exactly.

## Bus message mapping

`to_message` produces:

- `mode = Mode::Eot`;
- `body = MessageBody::Eot { kind, details }`, `kind` ∈ {`"eot"`,`"hot"`}
  from `is_hot`, `details` = `EotFrame` JSON;
- `decode.crc_ok = frame.bch_ok` (always true for packets the demod
  reports, which passed the check after any repair);
  `decode.fec_corrected` = bits the BCH repair flipped;
- `signal.rssi_db` from the channel `level_dbfs`;
- `raw` = the 74 packet bits as received (after repair), one byte per bit.

## Validation / oracles

| Layer | Fact / table | Oracle | How verified |
|---|---|---|---|
| Modulation | NBFM, 1200 bit/s NRZ AFSK, 1200 Hz mark / 1800 Hz space | **PyEOT** `EOT.grc` (audio shift by 1500 Hz, quadrature demod, 1200 bit/s clock) and its `demo3eot.wav` spectrum | `examples/eot_wav.rs` and `xng decode demo3eot.wav -m eot` give 3/3 BCH-clean packets; bench gate `eot_offair` |
| Packet layout + field map | frame sync `11100010010`, `[0:11]`/`[11:56]`/`[56:74]` split, every data-block slice, battery-condition table, arm-status, LSB-first field convention | **ereuter/PyEOT** `eot_decoder.py` and **russinnes/EOTDecode** `eot_decoder.py` | `decodes_spec_field_map_and_bch` hand-builds the 74 bits per the documented layout; the off-air packets pass BCH, which only a right field split allows |
| BCH check | `GENERATOR`, `CIPHER`, 18-bit ciphered remainder | **PyEOT/EOTDecode** `helpers.checkbits`/`mod2div` | `generator_and_cipher_match_cited_decoders`, `checkbits_matches_reference_mod2div`, `repair_fixes_one_and_two_bit_errors` |
| Hunt / sync | the `10101011100010010` search run | **PyEOT/EOTDecode** (`buffer[6:]` after match) | `hunt_pattern_is_cited_search_run` |
| RF facts | EOT→HOT 457.9375 MHz, HOT→EOT 452.9375 MHz | **SIGIDWIKI** "End of Train Device (EOTD)" | `params_are_documented_values` |

The `*_synth_iq` tests in `tests/end_to_end.rs` run the real
`EotChannelDecoder` on `modulate.rs` output (AFSK over FM, clean, through
the DDC at a +12 kHz offset, and with noise). The modulator is not an
external reference; the off-air recording is.

## Known limitations / deferred

- **One public recording.** PyEOT's three bursts are clean; more off-air
  EOT and any HOT recording would widen the check (SIGIDWIKI has an MP3
  that the cloud build host cannot fetch).
- **Two-way spare and battery charge.** The initial standard leaves data
  bits 31-38 to the manufacturer. Later revisions define bit 31 as spare
  and bits 32-38 as the percent of battery charge used (101-127 mean
  invalid data; the field may no longer carry
  a transmission count, which older units evidently did). PyEOT and EOTDecode
  read the charge from bits 31-37 and a spare at 38, and so did xng
  before December 2026. Off air, bit 31 was never set in 561 BCH-exact
  frames from 22 units (all charge values even under the old reading);
  bit 38 was set in 10. PyEOT's `demo3eot.wav` reads 90, 105 and 116, so
  two of its three units report invalid data, or are older or one-way
  units that use the bits their own way.
- **Discretionary bits.** Data bits 31-41 are left to the manufacturer by
  S-5701, except bit 39 (valve circuit) and 40 (confirmation) on two-way
  units. The battery charge, spare and turbine names follow PyEOT.
- **HOT check-bit order.** The standard sends the 33 check bits LSB
  first, and only that order is accepted. All 91 commands
  decoded from two off-air HOT recordings (not public) used it; accepting
  both orders doubled the noise words that pass.
- **No position output.** EOT carries no fix.

## S-5701 check (2026-12-09)

EOT -> HOT, all as xng already decoded it:
- 1200 bit/s FFSK, mark 1200 Hz = 1, space 1800 Hz = 0; EOT -> HOT on
  457.9375 MHz, HOT -> EOT on 452.9375 MHz.
- 69 bits of bit sync starting with 0, the 11-bit frame sync
  `11100010010`, 45 information bits sent field LSB first (chaining 0-1,
  battery condition 2-3, message type 4-6 with 111 = arming, unit address
  7-23, brake pipe pressure 24-30, discretionary 31-41, motion 42, marker
  battery 43, marker light 44), 18 check bits, one trailing bit.
- The check is BCH(63,45) with generator 0x782CF; the remainder is XORed
  with 0x03BB5 and sent lowest power first, with the first information bit
  as the highest power. That is exactly PyEOT's reversed generator and
  cipher strings (`bch.rs` tests both forms against each other).

HOT -> EOT (new, `hot.rs`): 456 bits of bit sync, a 24-bit frame sync
`100011110001000100101001`, then one 64-bit block sent three times. A block
is BCH(63,30) (generator 0x37CD0EB67, no mask) plus an odd parity bit. The
30 information bits are chaining (11), message type (000), the 17-bit unit
ID of the target EOT and an 8-bit command (0x55 status request, 0xAA
emergency), both LSB first. xng decodes each copy as an extended (64,30)
code (BCH repair plus the parity bit, at most two bits fixed in all), takes
the information word most good copies agree on, and falls back to a bitwise
majority of the three. A constant information word (all 0 or all 1, which
is what a frame sync followed by dead air repairs to) is rejected.

## Gotchas

1. The tones are **audio** on FM: never slice the RF discriminator sign
   (that was the old bug). The IQ path FM-demodulates first.
2. 1200 Hz is **1**, 1800 Hz is **0** (PyEOT multiplies its quadrature
   demod output by -1 after shifting by 1500 Hz).
3. The hunt key is **17 bits** (`101010` + the 11-bit sync); the packet
   begins at the match index **+ 6**.
4. Multi-bit fields are **LSB-first on the wire** (`field_rev`).
5. The BCH path reverses the data block, divides by `GENERATOR`, **then
   XORs `CIPHER`**.

## Key references

- **ereuter/PyEOT** (GPL-3.0; https://github.com/ereuter/PyEOT, also
  26hz/PyEOT) — field map, hunt run, BCH constants, the flowgraph that
  shows the modulation, and `demo3eot.wav` (facts and test data only; no
  code copied).
- **russinnes/EOTDecode** — the second independent decoder.
- **SIGIDWIKI** "End of Train Device (EOTD)" — channels.
- **AAR MSRP Section K Part I, S-5701** — the link standard (licensed copy,
  not redistributed; facts only).
