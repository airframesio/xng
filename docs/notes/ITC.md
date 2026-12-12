# ITC (Interoperable Train Control, 220 MHz): implementation notes

`crates/xng-mode-itc` decodes the radio link of ITC, the network that
carries Positive Train Control (PTC) traffic for North American railroads
in 220-222 MHz: base stations, locomotives and wayside interface units
(the boxes wired to signals and switches). ITC replaced ATCS on many
lines; the radio, the coding and the messages are different (see
[ATCS.md](ATCS.md) for the older system).

## Status: decodes two real recordings

| Recording (xng-corpus `iq/itc/`) | Bursts with a valid header | CRC good | Contents |
|---|---|---|---|
| `ietms_sigidwiki_usb_96k.cs16` (from the Signal Identification Wiki I-ETMS sample, 3.1 s) | 21 | 13 | 13 wayside status messages from 13 units of two railroad numbers (731 and 707), half rate |
| `ptc_sigidwiki_ch114_96k.cs16` (from the Signal Identification Wiki PTC IQ sample, 21.9 s of channel 114, recorded 2015-12-13) | 106 | 102 | one base (radio 185872), full rate: 101 slot control packets, sequence 9 to 109 with none missing, and one time packet |

Bench gates (private corpus only): `itc_real_sigidwiki >= 13` and
`itc_real_sigidwiki_base >= 102` CRC-good bursts (`bench/run.sh`).

In the first recording the 8 bursts that fail are 4 more wayside messages, 3 short type 01
bursts and one long unicast burst. They are weak or overlapped in this
recording: the same bursts give different bytes when the tuning is moved
by a few hundred hertz.

```
[itc] 220.137 MHz ITC wayside HR wiu=7707648404605 status=82065d6f78
[itc] 220.137 MHz ITC wayside HR wiu=7731800115901 status=8207877def00
```

(The frequency in that example is a placeholder: the recording does not
say which channel it is from.)

The second recording is a strong, clean base signal:

```
[itc] 220.438 MHz ITC control FR base=185872 seq=10 slots=00004040c0f00000
[itc] 220.438 MHz ITC time FR base=185872 2015-12-13T20:36:06+00:00
```

Its four failures are three control bursts and one half rate type 01
burst from a distant remote.

## What is checked against real signals, and what is not

Checked on the real recordings:

- Modulation, bit mapping and spectrum sense (pi/4-DQPSK), at half rate
  (8000 symbols/s) and at full rate (16000 symbols/s, 102 bursts).
- The unique word (0 bit errors on the clean bursts).
- The header code, including that it is tail-biting, and the header
  layout for types 0x33, 0x01 and 0x70.
- The block interleaver, the RS(16,12) code and the CRC-16: 13 bursts
  pass the CRC, 8 of them with no correction at all. One is a unit test
  (`link::tests::real_wayside_burst`): our encoder reproduces the on-air
  bytes from the decoded data.
- The 4-byte trailer before the CRC on types 0x33 and 0x06, and its
  absence on type 0x05.
- The time packet: it reads 2015-12-13 20:36:06 UTC. The recording's
  file name gives a start of 20:35:48 and the packet is about 10 s in,
  so the two clocks agree to within 8 s.
- The control packet's radio id and sequence byte: the sequence counts
  9 to 109 without a gap. The slot plan after it is shown raw; its
  meaning is not checked.

Not checked on a real signal (generated signals only):

- **Base beacon and unicast packet layouts.** They follow the notes of
  the open monitors; neither recording has one with a good CRC. The
  parser has unit tests for both (the beacon one uses field values those
  notes publish for a real base); only the beacon also goes through the
  generated-signal test.
- Full rate from anything but one base, and any full rate burst longer
  than 30 bytes.
- The receive filter. The transmit pulse shape is in no public source;
  the filter is root raised cosine with roll-off 0.5, chosen from the
  width of the real signal.
- Sensitivity. `--example itc_sens` gives 85% of bursts at 10 dB and
  99% at 12 dB signal to noise (in the symbol rate bandwidth), with our
  own modulator. It is not a measurement against a real radio or against
  another decoder.

## Against itcmon and OpenITC

Measured 2026-12-12. First recording (3.1 s, half rate, wayside status
only, weak and overlapped bursts), distinct CRC-good messages:

| Decoder | Messages | How it was run |
|---|---|---|
| xng | **13** | `xng decode -m itc` |
| itcmon v1.1 receiver (`s2p`) | 9 in its best run, 10 over 24 runs | aarch64 build under qemu, fed over UDP as its front end does; 4 levels, 3 tunings (-100, 0, +100 Hz), two ways of cutting the stream into bursts |
| OpenITC (native decoder, commit b7d3e9d) | 6 | its `itc.cpp` over the same baseband, 7 tunings from -300 to +300 Hz |

Every message either reference decodes, xng decodes too, with the same
bytes. xng alone decodes three more (`...4105`, `...4107`, `...3101`), all
of which needed Reed-Solomon corrections. OpenITC decodes none of the
length-16 bursts: its header decoder starts from state zero, and the code
is tail-biting.

Second recording (21.9 s, full rate, one strong base): all three decode
the same 102 packets, byte for byte (xng; `s2p -m FR` fed at 192 kS/s;
OpenITC at 6 samples per symbol). A clean signal does not separate them.

Limits of this comparison: two recordings, one short and through a
12 kHz sideband receiver, one clean; itcmon's receiver was fed by our
script (`bench/itc/feed_s2p.py`), not by its own front end `mcr`, and
ran under emulation; there is no weak full rate signal, no beacon and no
unicast traffic in either. Tools and steps: `bench/itc/`.

On features: both draw from user-maintained files to name each unit's
bits (itcmon also guesses the layout of new units and feeds ATCS Monitor
displays), and itcmon joins unicast fragments and decodes message
headers inside them; xng reports the raw status bytes and whether they
changed.

## What is readable on the air

- Wayside status (types 0x33, 0x34): in the clear. Each unit repeats
  its status every few seconds. The message carries an authentication
  code; without the railroad's key it cannot be verified, so a forged
  message cannot be told from a real one.
- Base beacons, time and slot control: in the clear.
- Unicast (0x70): link header in the clear. The content is the railroad
  messaging system's traffic (train to back office). xng shows the radio
  addresses, the raw bytes and any text in them, and does not decode the
  messages inside. Long messages are split over several bursts; xng does
  not join them.

## What a decoded message carries

Common: `packet_type`, `packet_type_name`, `rate` (HR or FR), `length`,
`payload` (hex), `corrected_bytes`, `failed_blocks`, `sync_bit_errors`,
`freq_offset_hz`, and `trailer` where the type has one.

| kind | type | fields |
|---|---|---|
| `beacon` | 02 | `radio_id`, `latitude`, `longitude`, `channel` and its frequency, `channel_list` (six nearby channels), `utilization`, `base_rate`, `flags` |
| `time` | 06 | `radio_id`, `time_utc` |
| `control` | 05 | `radio_id`, `sequence`, `slot_data` (raw slot plan) |
| `wayside`, `wayside_response` | 33 (31), 34 | `wayside` (13 digits), `railroad`, `line`, `railroad_mark` when known, `status` (hex), `bits_set`, `changed` |
| `unicast` | 70 | `transmitter`, `receiver`, `serial`, `priority`, `subtype`, `flags`, `data`, `text` |
| `slot_request`, `ack`, `acquisition`, `other` | 01, 03, 04, others | raw payload only |

Wayside details:

- The identifier is a 40-bit number, written the way the open monitors
  write it: a 7, then 12 decimal digits. Digits 2-4 are the railroad
  number, the next three a line or area. In the real messages the low
  digits count up unit by unit (`...4105`, `...4106`, `...4107`), which
  supports the decimal reading.
- `railroad_mark` is given only for numbers the open monitors confirm on
  ITC (BNSF 22/76/777, CN 103, CP 105, CSX 125, KCS 400/712, NS 550, SCAX
  340, UP 802). The old ATCS railroad list is not used: newer numbers
  differ from it. The two numbers in the recording (731, 707) are not
  identified.
- `status` is everything after the identifier. In all 13 real messages
  it starts with 0x82 and a small number (5 to 8); what those two bytes
  mean is not known. After them come the packed fields (per the open
  monitors: 2 bits per switch, 5 bits per signal aspect, 1 bit per
  hazard detector), in an order each railroad sets per unit. xng does not
  split them.
- `changed` compares with the last status from the same unit. It is
  absent the first time a unit is heard.
- On unicast packets `text` is present only when the data holds a run
  of four or more printable characters.

## Pipeline

1. `lib.rs`: DDC to 96 kS/s per channel, then two demodulators, 12
   samples per symbol (half rate) and 6 (full rate).
2. `demod.rs`: root raised cosine filter, differential detection. The
   32 differential symbols of the unique word are correlated at every
   sample; the peak gives the burst and its timing, the angle of the sum
   gives the carrier offset (about +/-3 kHz at half rate), which is then
   tracked from the decisions. The header is decoded from soft bits and
   gives the number of data symbols.
3. `fec.rs`, `link.rs`: header Viterbi decoder, de-interleaver, RS(16,12)
   with errors, then with the 2 and the 4 least sure bytes as erasures,
   CRC.
4. `packet.rs`: packet layouts, wayside change tracking.

## Radio link (facts, in our words)

- Channels are 25 kHz apart: `217.5875 MHz + 25 kHz x channel number`,
  channels about 101 to 176. Channel 102 (220.1375 MHz) is the common
  channel where bases beacon. `xng scan` and the default plan use the
  nationwide wayside channels 101, 113, 114, 125, 126, 127 and channel
  102.
- pi/4-DQPSK, two bits per symbol. The first bit is the sign of the
  phase step (1 = negative), the second its size (1 = 135 degrees).
  Half rate is 8000 symbols/s, full rate 16000.
- A burst is the 64-bit unique word `F337EEB637660672`, 48 header bits,
  then the data.
- Header: 24 bits (9 length, 4 mode = 1, 8 type, 3 check bits: the
  remainder by x^3+x+1 is zero) under a rate 1/2, constraint length 7,
  tail-biting convolutional code. With the 7-bit value `state*2 + input`,
  the two outputs are the parities under masks 0x6D and 0x4F.
- Data: `length` bytes ending in a CRC-16/ARC (low byte first), cut into
  12-byte groups with 4 Reed-Solomon parity bytes each (GF(256), field
  polynomial 0x11D, roots alpha^0..alpha^3). The number of blocks is
  `length/12 + 1`; the last block is shortened and only its data and
  parity are sent. Blocks are interleaved byte by byte (first byte of
  each block, then second byte of each, ...).
- Types above 5 other than 0x70 carry a 4-byte trailer before the CRC.

## Sources

See `crates/xng-mode-itc/PROVENANCE.md`. In short: the notes of itcmon
and OpenITC, the FRA report DOT/FRA/ORD-23/39 (public), and the two real
recordings. No AAR or Meteorcomm specification was used, and no code from
either monitor.

## Not done

- Messages inside unicast packets (the EMP header and message numbers)
  and joining of fragments.
- Naming wayside bits (needs per-unit files, as itcmon has).
- Layouts of types 01, 03, 04 and 07.
- Coherent detection, which would gain 2 to 3 dB over differential.
- A dashboard view (bases on the map from beacons, a wayside board).
