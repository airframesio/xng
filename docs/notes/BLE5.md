# Bluetooth 5 extended advertising and long range (`ble5`)

`xng-mode-ble5` receives Bluetooth 5 advertising that a Bluetooth 4 receiver
cannot see: extended advertising (`ADV_EXT_IND` on the primary channels and
the `AUX_*` packets it points to on the 37 secondary channels) on all four
LE physical layers:

| PHY | Symbol rate | Coding | Typical use |
|---|---|---|---|
| LE 1M | 1 Msym/s | none | extended advertising, periodic advertising |
| LE 2M | 2 Msym/s | none | secondary channel only |
| LE Coded S=2 | 1 Msym/s | rate 1/2 convolutional (500 kb/s) | long range |
| LE Coded S=8 | 1 Msym/s | rate 1/2 plus 4x pattern mapping (125 kb/s) | long range, **Remote ID over Bluetooth 5** |

Legacy advertising on LE 1M (Bluetooth 4) belongs to the `ble` mode
(`xng-mode-bluetooth`). This crate reuses that crate's advertising-data
parser and report type and adds only what Bluetooth 5 introduced.

## Using it

```bash
# Live, 12 MS/s: primary channel 37 plus secondary channels 0 to 3.
xng run -m ble5 -c 2406M -r 12000000

# From a recording. With no --channels, every LE channel inside the capture
# is decoded.
xng decode capture.cf32 -m ble5 -r 12000000 -c 2406M

# Long range only (skips the LE 1M / 2M receivers, about half the CPU).
xng run -m ble5 -c 2406M -r 12000000 --ble5-coded-only
```

`xng scan -m ble5` checks the three primary channels (2402, 2426, 2480 MHz).

### What one radio can see

An extended advertisement is two or more packets on different channels: the
primary-channel `ADV_EXT_IND` carries no payload, only a pointer (channel,
offset, PHY) to an `AUX_ADV_IND` on a secondary channel chosen by the
advertiser. xng does not retune to follow the pointer. It decodes every LE
channel inside the capture at once, so coverage depends on capture width:

| Capture | Primary channels | Secondary channels | Chance the pointed-to packet is in view |
|---|---|---|---|
| 4 MS/s at 2402 MHz | 37 | none | 0% (advertisers are seen, payloads are not) |
| 12 MS/s at 2406 MHz | 37 | 0 to 3 | about 11% |
| 20 MS/s at 2410 MHz | 37 | 0 to 7 | about 22% |
| 100 MS/s at 2441 MHz | 37, 38, 39 | all 37 | 100% |

A channel is decoded when it lies at least 1 MHz inside the usable 90% of
the capture.

A narrow radio still sees every advertiser (address when present, set id,
PHY and the channel it points to) from the primary channel. The payload,
including Remote ID, needs the secondary channel in view. When it is, the
`ADV_EXT_IND`, the `AUX_ADV_IND` and any `AUX_CHAIN_IND` are matched by
advertising set and data id and the chained data is reassembled.

Each decoded channel costs about 0.16 to 0.23 s of one core per second of
signal at the 4 MS/s channel rate (`cargo run --release -p xng-mode-ble5
--example cpu`), so a full-band capture needs a many-core machine or
`--channels` to pick a subset.

## From a Bluetooth sniffer instead of an SDR

A sniffer built on a Bluetooth 5 radio demodulates LE Coded itself and
retunes to follow each auxiliary pointer, so it gets the payload of every
extended advertisement, long-range Remote ID included, from a dongle that
costs a few dollars. `xng ble-sniff` reads what such a sniffer captures
and reports it exactly as the `ble5` mode would (and Bluetooth 4
advertising as the `ble` mode would; `--bt5-only` leaves that out).

| Sniffer | Hardware | Capture format |
|---|---|---|
| [nRF Sniffer for Bluetooth LE](https://www.nordicsemi.com/Products/Development-tools/nRF-Sniffer-for-Bluetooth-LE) | nRF52840 dongle or DK | pcapng, link type 272 |
| [Sniffle](https://github.com/nccgroup/Sniffle) | TI CC1352 / CC26x2 LaunchPad, SONOFF CC2652P dongle | pcap, link type 256 |
| Wireshark, SDR sniffers, xng itself | any | link types 251 and 256 |

```bash
# A saved capture (pcap or pcapng).
xng ble-sniff --pcap capture.pcapng

# Live, from a sniffer command that writes a capture to its stdout, with
# the dashboard.
xng ble-sniff --http 0.0.0.0:8080 -- tshark -i <nRF Sniffer interface> -w -

# Live, through a FIFO a sniffer is writing (Sniffle: extended
# advertising, long-range primary PHY).
mkfifo /tmp/ble.pcap
sniff_receiver.py -e -l -o /tmp/ble.pcap &
xng ble-sniff --pcap /tmp/ble.pcap
```

With neither `--pcap` nor a command it reads stdin. Messages carry the
capture's own timestamps and the sniffer's signal level in dBm. The CRC of
every advertising packet is recomputed, not taken from the capture.

A plain Bluetooth adapter (an HCI dongle, a laptop's radio, `btmon`) is not
a sniffer: it delivers scan results, not link-layer packets, and
`ble-sniff` says so if given such a capture.

What has and has not been tried: a real nRF Sniffer capture of long-range
Remote ID decodes (see below). The two live recipes above have not been
run against hardware, and no Sniffle capture has been tried; its format is
exercised only by captures xng wrote itself.

## Output

Remote ID carried in a long-range advertisement (service data, UUID 0xFFFA,
application code 0x0D) is handed to `xng-odid` and comes out as a `drone`
message, the same shape as every other drone source, so it appears on the
dashboard's Drones layer and in the entities table with no extra work. The
radio details ride along in a `link` object (PHY, channel, advertising set,
address).

Everything else is a `bluetooth` message with `kind` set to the PDU type
(`adv_ext_ind`, `aux_adv_ind`, `aux_chain_ind`, `aux_sync_ind`,
`aux_scan_rsp`, ...) and `details` holding the PHY, channel, addresses,
advertising set id and data id, the auxiliary pointer, periodic-sync
information, transmit power and the parsed advertising data (names,
services, manufacturer data, flags).

## Receiver design

One down-converter per LE channel (4 MS/s, or 2 MS/s when the capture is
slower) feeds two independent receivers.

**Coded PHY.** The 80-symbol preamble (`00111100` ten times) is periodic, so
a delay-and-correlate detector with a lag of one period finds it without
knowing the carrier offset. A matched filter over one period, tried at five
frequency aliases, confirms it and gives a first carrier estimate. The
access address is then located by a noncoherent correlation against its 64
known coded bits. The rate indicator and first termination have only two
valid values, so the receiver picks the likelier of the two known
codewords instead of decoding them. S=8 payload bits are detected
coherently: each bit's four-symbol pattern is matched against both
hypotheses using the phase of its neighbours as reference, with a
noncoherent fallback when the reference is poor, and timing and carrier are
tracked from block to block. S=2 uses symbol-differential detection with
zero-crossing timing. A soft-decision Viterbi decoder (K=4), de-whitening
and CRC-24 finish the packet.

**LE 1M and LE 2M.** Half-symbol integrations of the FM discriminator are
matched against the preamble and access address at five carrier-offset
hypotheses behind a power squelch. The packet is then fitted against the
steps the modulator would produce (so the Gaussian filter's inter-symbol
interference is modelled, not ignored) and sliced by a four-state
maximum-likelihood sequence detector.

## How well it works

Measured with the crate's own modulator and added white noise, 37-byte
payload (`cargo run --release -p xng-mode-ble5 --example sensitivity`):

| PHY | Packets decoded | Es/N0 |
|---|---|---|
| Coded S=8 | 92% / 100% | -2 dB / -1 dB |
| Coded S=2 | 82% / 99% | 6 dB / 8 dB |
| LE 1M | 91% | 12 dB |
| LE 2M | 80 to 90% | 12 to 16 dB |

Loopback tests also cover carrier offsets of ±150 kHz, clock error of
±100 ppm on the longest packet, streaming without a final flush, and S=8
at -6 dB signal-to-noise in the 4 MHz channel bandwidth.

## Testing against references

- **Wireshark / tshark** is the reference for packet parsing.
  `tests/fixtures/ext_adv_corpus.pcap` holds 400 generated packets covering
  every extended-header field and PDU type, 15 of them with a damaged CRC.
  `tests/corpus.rs` compares xng's reading of each packet with tshark
  4.2.2's (`ext_adv_corpus.tshark.tsv`): CRC verdict, header, addresses,
  set and data ids, auxiliary pointer, sync info, transmit power and data
  lengths all agree.
- **The full corpus is in airframesio/xng-corpus** under `iq/ble5/`
  (the whole real sniffer capture, 20,000 generated packets with
  tshark's reading, and a synthetic IQ capture). The
  crate keeps only the 400-packet slice above so CI can check without the
  corpus repo. With `XNG_CORPUS=/path/to/xng-corpus`,
  `cargo test -p xng-mode-ble5 --test corpus` also checks every
  `iq/ble5/*.pcap` or `.pcapng` that has a `.tshark.tsv` beside it; without it that
  test is skipped. New captures go to the corpus repo, not this one.
- **A real long-range capture.** `tests/fixtures/odid_bt5_lr_slice.pcapng`
  is the first 40 packets of the Open Drone ID project's nRF Sniffer
  sample (Apache-2.0): a Remote ID transmitter on LE Coded S=8. On the
  whole 274-packet capture xng's recomputed CRC passes the same 244
  packets the sniffer passed, reads 273 the way tshark does (the other is
  one the sniffer marked damaged, which tshark dissects anyway), and
  turns 225 into drone messages; the remaining 19 good packets are message
  packs the transmitter sent empty at start-up. This checks the extended
  header, CRC and Remote ID path on packets from a real radio. It does not
  check xng's demodulator, which the sniffer replaces.
- `bench/ble5/compare.sh CAPTURE.pcap` runs the same comparison on any
  link-type-256 capture, for example one from Sniffle or the nRF Sniffer.
- The whitening sequence was checked against an independently written
  spec-register form (the one `xng-mode-bluetooth` uses).

### Not yet verified

- **No real IQ has been demodulated.** Real packets have been decoded
  from a sniffer capture, but every IQ test uses this crate's own
  modulator. The Coded PHY convolutional code and pattern
  mapping in particular are checked only against themselves: an error made
  the same way in the encoder and decoder would pass every test here.
- No head-to-head against an SDR reference (Blue Dragon,
  ice9-bluetooth-sniffer) or a hardware sniffer has been run.
- LE 2M loses about 10% of packets even at high signal level, probably
  from the 1 MHz channel filter.
- AuxPtr offsets are not used for timing: the secondary packet is found
  by its own preamble, so two advertisers that reuse the same set and data
  id within 4 s can be mixed up.
- Periodic advertising trains (`AUX_SYNC_IND`) are parsed when their
  channel is in view but the sync channel map is not followed.
- Connections and scan requests are out of scope.

## Reference decoders

Read for behaviour and feature coverage only. No code was copied. GPL
projects are fact references.

| Project | License | What it does | How used |
|---|---|---|---|
| [Wireshark `btle` dissector](https://www.wireshark.org) | GPL-2.0 | Parses every LE link-layer PDU including extended advertising | Executable reference for the corpus test (run as a tool) |
| [Sniffle](https://github.com/nccgroup/Sniffle) | GPL-3.0 | TI CC26x2/CC1352 firmware and host tools: Coded PHY, extended advertising, follows auxiliary pointers by retuning | Benchmark for what a hardware sniffer reports; pcap source for `compare.sh` |
| [nRF Sniffer for Bluetooth LE](https://www.nordicsemi.com/Products/Development-tools/nRF-Sniffer-for-Bluetooth-LE) | Nordic proprietary | nRF52840 firmware with a Wireshark extcap; Coded PHY and extended advertising | Same; defines the Coded PHY pcap convention (rate indicator byte) |
| [Blue Dragon](https://github.com/alphafox02/blue-dragon) | GPL-2.0 | SDR sniffer: polyphase channelizer over the whole band, LE 1M / 2M / Coded and Classic | The closest like-for-like comparison. README read; not built or run yet |
| [ice9-bluetooth-sniffer](https://github.com/mikeryan/ice9-bluetooth-sniffer) | GPL-2.0 | SDR all-channel sniffer, LE 1M and Classic, pcap out | Architecture comparison (channelizer plus per-channel threads); no Coded PHY |
| [Kismet](https://www.kismetwireless.net) | GPL-2.0 | Device tracking from HCI, nRF and TI sniffer data sources | UI reference for device-centric display |
| [opendroneid receiver-android](https://github.com/opendroneid/receiver-android), [sxjack/remote_id_bt5](https://github.com/sxjack/remote_id_bt5) | Apache-2.0 / see repo | Remote ID receivers using a phone's or nRF52840's long-range scanner | Reference for Remote ID over Coded PHY behaviour |
| [MathWorks Bluetooth Toolbox](https://www.mathworks.com/help/bluetooth/) | commercial | LE waveform generator and ideal receiver | Documentation read for expected sensitivity figures |
| [layer400.com](https://layer400.com) | n/a | Lists Bluetooth 5 long range among drone detection data sources | Scope |

The specification facts (channel map, whitening, CRC, FEC, pattern mapping,
extended header) are from the Bluetooth Core Specification 5.x, Vol 6
Part B. See `crates/xng-mode-ble5/PROVENANCE.md`.
