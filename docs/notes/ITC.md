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
| `ietms_sigidwiki_usb_96k.cs16` (from the Signal Identification Wiki I-ETMS sample, 3.1 s) | 21 | 15 | 13 wayside status messages from 13 units of two railroad numbers (731 and 707) and 2 slot requests from remotes to base 1857a7, half rate |
| `ptc_sigidwiki_ch114_96k.cs16` (from the Signal Identification Wiki PTC IQ sample, 21.9 s of channel 114, recorded 2015-12-13) | 106 | 102 | one base (radio 185872), full rate: 101 slot control packets, sequence 9 to 109 with none missing, and one time packet |

Bench gates (private corpus only): `itc_real_sigidwiki >= 15` and
`itc_real_sigidwiki_base >= 102` CRC-good bursts (`bench/run.sh`).

In the first recording the 6 bursts that fail are 4 more wayside
messages, one short type 01 burst and one long unicast burst. They are weak or overlapped in this
recording: the same bursts give different bytes when the tuning is moved
by a few hundred hertz.

```
[itc] 220.137 MHz ITC wayside HR wiu=7707648404605 status=6f78 sw1=normal sw2=reverse sig1=stop sig2=stop (layout guessed)
[itc] 220.137 MHz ITC wayside HR wiu=7731800115901 status=7def00 sw1=normal sig1=stop sig2=stop sig3=stop (layout guessed)
[itc] 220.137 MHz ITC slot_request HR a38073>1857a7
```

(The frequency in that example is a placeholder: the recording does not
say which channel it is from.)

The second recording is a strong, clean base signal:

```
[itc] 220.438 MHz ITC control FR base=185872 seq=9 grants=190f25:4,190fb9:4,191b2e:4,191bef:4
[itc] 220.438 MHz ITC control FR base=185872 seq=10 no grants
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
  9 to 109 without a gap.
- The control packet's list of remotes (worked out here from these 101
  packets, see below): in every one the length matches the entry count
  and the total matches the sum of the entries.
- The slot request's two radio ids (2 real packets), and the three
  bytes before a wayside unit's indication bits.

Not checked on a real signal (generated signals only):

- **Base beacon and unicast packet layouts.** Neither recording has one
  with a good CRC. The beacon follows the notes of the open monitors
  (its unit test uses field values those notes publish for a real
  base). Unicast packets and the joining of their fragments follow a
  public patent and were checked against itcmon's receiver with
  generated packets (see "Unicast packets and fragments"); both go
  through the generated-signal tests.
- Full rate from anything but one base, and any full rate burst longer
  than 30 bytes.
- The receive filter. The transmit pulse shape is in no public source;
  the filter is root raised cosine with roll-off 0.5, chosen from the
  width of the real signal.
- The content of fragments (names, message envelope): the field order
  itcmon publishes and the envelope of AAR S-9354; no real packet with
  a good CRC. Whether radio traffic carries the whole envelope or a
  shortened one is not known, so both are read (`message_layout`).
- Which wayside bits are which switch or signal, when the layout is a
  guess (see "Wayside indications").
- Adding repeats together: tested by playing the real base recording
  twice with different noise. Whether real units repeat a message bit
  for bit (the counter byte may change) is not known, so it may rarely
  apply to wayside status.
- Sensitivity on generated signals. `--example itc_sens` gives 84% of
  bursts at 8 dB and 99% at 10 dB signal to noise (in the symbol rate
  bandwidth) with our own modulator. The comparison with the other
  decoders below uses a real recording with noise added instead.

## Against itcmon and OpenITC

Measured 2026-12-12. First recording (3.1 s, half rate, weak and
overlapped bursts), distinct CRC-good messages:

| Decoder | Messages | How it was run |
|---|---|---|
| xng | **15** | `xng decode -m itc` |
| itcmon v1.1 receiver (`s2p`) | 9 in its best run, 10 over 24 runs | aarch64 build under qemu, fed over UDP as its front end does; 4 levels, 3 tunings (-100, 0, +100 Hz), two ways of cutting the stream into bursts |
| OpenITC (native decoder, commit b7d3e9d) | 6 | its `itc.cpp` over the same baseband, 7 tunings from -300 to +300 Hz |

Every message either reference decodes, xng decodes too, with the same
bytes. xng alone decodes five more: three wayside messages (`...4105`,
`...4107`, `...3101`) that needed Reed-Solomon corrections, and two slot
requests that only coherent detection recovers. OpenITC decodes none of the
length-16 bursts: its header decoder starts from state zero, and the code
is tail-biting.

Second recording (21.9 s, full rate, one strong base): all three decode
the same 102 packets, byte for byte (xng; `s2p -m FR` fed at 192 kS/s;
OpenITC at 6 samples per symbol). A clean signal does not separate them.

So the same recording with white noise added (`bench/itc/add_noise.py`;
the level is burst power over noise in 16 kHz). Packets decoded out of
102:

| Signal to noise | 16 dB | 14 | 13 | 12 | 11 | 10 | 9 | 8 | 7 | 6 |
|---|---|---|---|---|---|---|---|---|---|---|
| xng | 102 | 102 | 102 | 102 | 102 | 102 | 99 | 77 | 51 | 14 |
| itcmon `s2p` | 100 | 81 | 50 | 23 | 3 | 0 | 0 | 0 | 0 | not run |
| OpenITC | 75 | 29 | 12 | 3 | 0 | 0 | 0 | 0 | 0 | 0 |

xng decodes half the packets at about 7 dB, itcmon at 13 dB, OpenITC
between 14 and 15 dB: about 6 dB and 7 dB in xng's favor. Before coherent
detection xng's half point was 9.3 dB. xng gave no wrong packet at any
level (every packet was checked against the clean decode). `s2p` was
given the burst boundaries from the clean recording, which favors it:
its own front end would have to find the bursts in the noise.

Limits of this comparison: two recordings, one short and through a
12 kHz sideband receiver, one clean; the weak full rate signals are that
clean recording with computed noise, not a weak signal off the air
(no fading, no interference); itcmon's receiver was fed by our script
(`bench/itc/feed_s2p.py`) at one input level, not by its own front end
`mcr`, and ran under emulation; there is no beacon and no unicast
traffic in either recording. Tools and steps: `bench/itc/`.

On features: itcmon names each unit's bits from user-maintained files,
guesses the layout of new units and feeds ATCS Monitor displays; xng
reads the same files, guesses too (from every message a unit has sent,
not just one), and has no ATCS Monitor feed. Both join unicast
fragments: on six generated messages of 107 to 2,597 bytes, sent as 1
to 15 packets each, itcmon's receiver and xng gave the same bytes. xng
also joins packets that arrive out of order, keeps fragments with
different serial numbers between the same two radios apart (itcmon's
receiver dropped one of two interleaved fragments in our test), shows
what the first packet already tells, and reads the message envelope
with its CRC. Neither
reference's published material reads the base control packet's list of
remotes; xng does, and shows bases, wayside units and remotes in the
web dashboard.

## What is readable on the air

- Wayside status (types 0x33, 0x34): in the clear. Each unit repeats
  its status every few seconds. The message carries an authentication
  code; without the railroad's key it cannot be verified, so a forged
  message cannot be told from a real one.
- Base beacons, time and slot control: in the clear.
- Unicast (0x70): in the clear as far as the layouts here go. The
  content is the railroad messaging system's traffic (train to back
  office). Long messages are split over several bursts; xng joins them,
  shows the radio addresses, the names of both ends, the message number
  and its envelope, and gives the message body as bytes. It does not
  decode the bodies. A message body can be encrypted or signed by the
  application; the envelope's flags say so.

## What a decoded message carries

Common: `packet_type`, `packet_type_name`, `rate` (HR or FR), `length`,
`payload` (hex), `corrected_bytes`, `failed_blocks`, `sync_bit_errors`,
`freq_offset_hz`, and `trailer` where the type has one.

| kind | type | fields |
|---|---|---|
| `beacon` | 02 | `radio_id`, `latitude`, `longitude`, `channel` and its frequency, `channel_list` (six nearby channels), `utilization`, `base_rate`, `flags` |
| `time` | 06 | `radio_id`, `time_utc` |
| `control` | 05 | `radio_id`, `sequence`, `slot_data` (raw), `grants` (list of `radio_id`, `amount`), `granted_total` |
| `wayside`, `wayside_response` | 33 (31), 34 | `wayside` (13 digits), `railroad`, `line`, `railroad_mark` when known, `sequence`, `staying_on`, `message_type`, `time_mod16`, `status` (hex, the device codes only), `bits_set`, `changed`, and when the bits can be read: `indications`, `summary`, `layout` (`file` or `guessed`), `unit_name` |
| `unicast` | 70 | `transmitter`, `receiver`, `serial`, `sequence`, `priority`, `segments`, `data`, `text`; once the start of the fragment is known: `source_radio`, `destination_radio`, `fragment_kind`, `fragment_serial`, `fragment_length`, `fragment_segments`, `fragment_segments_received`, `fragment_packets`, `fragment_complete`, and `fragment_body` when complete; for kinds 1 and 0xE: `names`, `locomotive`, `origin_radio`, `message_number`, `message_name`, `message_version`, `message_flags`, `message_sequence`, `message_time_utc`, `message_length`, `message_layout`, `message_time_to_live`, `message_qos`, `message_source`, `message_destination`, `message_complete`, `message_length_ok`, `message_crc_ok`, `message_body` |
| `slot_request`, `ack`, `acquisition` | 01, 03, 04 | `transmitter`, `receiver`, `data` |
| `other` | others | raw payload only |

A burst decoded only after earlier failed copies of it were added in
carries `combined_repeats`.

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
- After the identifier come 24 bits (AAR S-9362 gives their sizes and
  meanings): 1 bit that says whether the unit will keep sending
  (`staying_on`; a unit sends only for a while after a train asks), 6
  bits message type (1 periodic, 2 answer to a request), 5 bits version
  (0), the low 4 bits of the time in seconds (`time_mod16`) and an
  8-bit counter (`sequence`). All 13 real messages read: staying on,
  type 1, version 0, times 5 to 8 across the 3 s clip. `status` is what
  follows: the device codes. The 4-byte trailer is a shortened
  authentication code (HMAC); it needs the unit's key to check.
- How units behave (AAR S-9202): a unit set to send all the time keeps
  `staying_on` at 1. Otherwise it starts when a locomotive asks, sends
  with the bit at 1 for a set time (1 to 30 minutes), then with the bit
  at 0 for another such time, then stops; while silent it still sends a
  status at a long interval (900 s unless changed) so the office can
  see it is alive. The repeat rate is set per unit between 1 and 60 s.
- `changed` compares the indication bits with the last ones from the
  same unit (the counter is left out, so a repeat is not a change). It
  is absent the first time a unit is heard.
- On unicast packets `text` is present only when the data holds a run
  of four or more printable characters.

## Wayside indications

The device codes are packed from the first bit, each sent least
significant bit first (AAR S-9362): 2 bits per switch (2 = normal, 1 =
reverse, 0 = position not known, 3 = fault), 5 bits per signal aspect
(meaning set by each railroad), 1 bit per hazard detector (1 = nothing
detected, shown as `clear`; 0 = `detected`). Which devices a unit has
and in what order is set per unit by the railroad and is not sent.

- With a file: set `XNG_ITC_WAYSIDES` to a JSON file or a directory of
  them. The format is the one itcmon uses for its per-unit files, so
  those work as they are: `{"7802077509103": {"name": "Oak E", "sig":
  "UP", "ind": [{"switch": ""}, {"signal": "WN"}, {"signal": "WR"},
  {"signal": "E"}]}}`, and optionally `"signal_tables": {"UP": {"15":
  "Stop", ...}}` to name aspects. Then `layout` is `file`.
- Without one, xng guesses: of the shapes "n switches then m signals"
  and "m signals then n switches", it keeps those that fit every message
  the unit has sent (less than a byte left over) and shows the one that
  scores best (switches normal or reverse and plausible aspects score
  up; a switch that is moving or faulty scores down but does not rule a
  shape out). `layout` is `guessed`, and
  the console says so. Of the 13 real units, 7 give a reading that looks
  right (for example one switch and three signals at stop); the others
  are open (`1080` can be two signals at aspect 8 or something else).
  A guess cannot find hazard bits and can be wrong. (A hazard detector
  sends 1 while all is well, so set bits after the guessed fields may be
  detectors; they are not named.)
- Aspect numbers are per railroad. Only 15 is named without a table
  (stop on every railroad whose table is public except KCS, which does
  not use 15); xng ships no aspect tables.

## Unicast packets and fragments

A unicast packet (type 0x70) carries part of a fragment:

| Bytes | Content |
|---|---|
| 3 | transmitter radio id |
| 3 | receiver radio id |
| 1 | serial number of the fragment |
| 1 | sequence: position in the fragment of this packet's first segment |
| 1 | priority (high 4 bits), number of segments in the packet (low 4) |
| 12 each | up to 15 segments |

The first segment of a fragment is a network header:

| Bytes | Content |
|---|---|
| 3 | source radio id |
| 3 | destination radio id |
| 1 | flags (not known) |
| 1 | serial number |
| 1 | priority (high 4 bits), kind (low 4: 1 and 0xE are known) |
| 1 | flags (not known) |
| 2 | length of what follows the header, in bytes |

A fragment is complete when every segment up to that length has
arrived; the last segment is padded with zeros. xng joins the packets
of one transmitter and receiver that share a serial number, in any
order, ignores repeats (radios resend what was not acknowledged), and
drops a fragment that stays incomplete for 120 s. Each packet's output
says how far its fragment has come; the packet that completes it
carries the whole fragment and what is in it. A monitor that misses a
packet never completes that fragment: the first packet's content (names,
message number) is shown anyway.

What a fragment holds, by kind (field order as itcmon publishes it):

- kind 1: a radio id and a name such as `l.up.up+1234` (shown as
  locomotive `UP 1234`);
- kind 0xE: 7 bytes of unknown meaning, the routing names of both ends,
  then a message in the Edge Message Protocol envelope (AAR S-9354):
  version, message number, message version, flags, body length, sequence
  number, time, then a variable part (time to live, quality of service,
  source and destination addresses such as `up.l.up.1234:itc`), the
  body, and a 4-byte integrity value. When the flags say that value is
  a CRC-32, xng checks it (`message_crc_ok`); it can also be an
  authentication code, which cannot be checked without the key. itcmon
  reads radio traffic with only two bytes between the time and the body
  (radios can carry messages with parts of the envelope removed), so
  xng accepts that form too and says which it used (`message_layout`:
  `standard` or `short`), going by which one accounts for every byte.

Where this comes from, and how sure it is:

- The link header (serial number, sequence number of the first
  segment, priority, segment count), the 12-byte segment and the limit
  of 15 per packet are in Meteorcomm's patent US 8,340,056 (its tables
  15 and 20). The fielded system moved the packet type into the burst
  header; the rest matches what itcmon's receiver accepts.
- The network header's field order is itcmon's (its notes list it as
  the start of a unicast packet; it is the start of the joined
  fragment).
- The joining rule was found by sending generated packets through
  itcmon's receiver and watching what it gives out: it starts a
  fragment at sequence 0, takes the length from the last two bytes of
  the first segment, wants each later packet's sequence to be the
  segment index, and gives out the fragment when the length is covered.
  That receiver was built against real traffic, so this is the best
  check short of a real recording. Its program was run, not taken
  apart.
- The Edge Message Protocol itself leaves fragmentation to the network
  under it, which is why none of this is in that specification.
- No real unicast packet has been decoded with a good CRC here. The one
  in the first recording is too weak.

## Base control packets: who is being served

Worked out from the 101 real control packets, and not described in
either open monitor's notes. After the radio id and the sequence byte:

| Bytes | Content |
|---|---|
| 1 | not known (zero in 99 of the 101; `04` and `09` once each) |
| 1 | total: the sum of the entries' amounts |
| 2 | not known (`0000`, `4040`, once `1616`) |
| 1 | top two bits set; low six bits = number of entries |
| 3 | not known (first byte `00`, `80`, `c0` or `f0`) |
| 4 per entry | 24-bit radio id of a remote, 1 byte amount |

The length fits the entry count and the total fits the sum in all 101
(67 with entries, 34 without).
What the amount counts is not confirmed (slots is the likely reading;
values seen: 4, 6, 8, 22, 28). The recording shows 22 remotes, one of
them (`49058a`) granted 8 in 53 of the 101 frames. xng reads a packet
this way only when both checks pass.

## Dashboard

`--http` shows a "Rail control" tab: bases (channel, base clock, share
of frames with grants), wayside units (switch and signal state, time of
the last change) and remotes (the base they talk to, locomotive name
when a unicast names it). A base whose beacon was heard is placed on
the map. Checked in a browser with the two recordings and a generated
beacon; no real beacon has been through it.

## Pipeline

1. `lib.rs`: DDC to 96 kS/s per channel, then two demodulators, 12
   samples per symbol (half rate) and 6 (full rate).
2. `demod.rs`: root raised cosine filter. The 32 differential symbols
   of the unique word are correlated at every sample; the peak gives the
   burst and its timing, the angle of the sum gives the carrier offset
   (about +/-3 kHz at half rate). The header is decoded from
   differential soft bits and gives the number of data symbols. The data
   is then detected coherently: the unique word and the decoded header
   are 56 known symbols that give the carrier phase, a finer offset and
   the amplitude; a decision-directed loop follows the phase, and each
   symbol is compared with the decided point before it. The differential
   bits are the fallback when that fails the CRC.
3. `fec.rs`, `link.rs`: header Viterbi decoder, de-interleaver,
   RS(16,12). Each block is decoded plainly and with sets of its least
   sure bytes as erasures (2 of the 4 least sure, 4 of the 6 least
   sure); if the first choices fail the CRC, up to 8 other combinations
   are tried, cheapest first. The limit keeps the chance of a wrong
   packet passing the 16-bit CRC small.
4. `demod.rs`: a burst that still fails is kept for 90 s. A later failed
   burst with the same header whose soft bits agree with it (correlation
   above 0.5) is added to it and the sum decoded.
5. `packet.rs`, `wayside.rs`: packet layouts, wayside change tracking
   and indication fields.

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
and OpenITC, the FRA report DOT/FRA/ORD-23/39 (public), Meteorcomm's
patent US 8,340,056 (public), the two real recordings, and facts from
three AAR standards read under a licence (S-9354 Edge Message Protocol,
S-9362 wayside to locomotive interface, S-9202 wayside unit
requirements): field sizes and meanings only, no text from them. No
code from either monitor.

## Not done

- The bodies of the messages inside fragments (they are defined in
  other standards), and the unknown bytes of the network header.
- Hazard bits and aspect names without a file; a way to save guessed
  layouts for editing.
- The unknown bytes of the control packet and of types 01, 03, 04, 07.
- Symbol timing finer than one sample (6 samples per symbol at full
  rate), and a soft-decision Reed-Solomon decoder.
- An ATCS Monitor feed like itcmon's.
