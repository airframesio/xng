# ADS-L (EASA ADS-L 4 SRD860) — implementation notes

ADS-L is EASA's open, low-power, direct-broadcast electronic-conspicuity
standard for light aircraft, gliders, paragliders and drones on the European
860 MHz short-range-device band. `xng-mode-adsl` decodes it from IQ to
structured JSON: every radio channel of the standard, both published issues
of the specification, and every payload type that is defined today.

| | |
|---|---|
| Specification | ED Decision 2022/024/R, "Technical Specification for ADS-L transmissions using SRD860": [Issue 1](https://www.easa.europa.eu/sites/default/files/dfu/ads-l_4_srd860_issue_1.pdf) (protocol version 0) and [Issue 2](https://www.easa.europa.eu/en/downloads/142821/en) (protocol version 1) |
| Mode | `--mode ads-l` (also `adsl`) |
| Default channels | 868.2 and 868.4 MHz; the scan plan adds 869.525 MHz |
| Crate | `crates/xng-mode-adsl` (sourcing in its `PROVENANCE.md`) |

```bash
# Both M-band channels from one 2 MS/s capture
xng listen --mode ads-l -c 868.3M --sample-rate 2000000 --channels 868.2,868.4 --http 0.0.0.0:8080
# A recorded capture of the O-band
xng decode --mode ads-l -f cs8 -r 2000000 -c 869.525M --channels 869.525 capture.cs8
```

## Radio channels

| Band | Frequency | Modulation | Line code | Sync | Framing | Used for |
|---|---|---|---|---|---|---|
| M-band ("MDR") | 868.2, 868.4 MHz | 2-GFSK BT 0.5, 100 kchip/s, ±50 kHz | Manchester, 50 kbit/s | `72 4B` | length byte + packet | air-to-air and air-to-ground Traffic and Status |
| O-band LDR | 869.525 MHz | 2-GFSK BT 1.0, 38.4 kbit/s, ±12.5 kHz | NRZ | `B4 2B` | fixed `00 00 00 00 18 71`, 24-byte packet, CRC-8 | long-range Traffic (PilotAware-compatible framing) |
| O-band HDR | 869.525 MHz | GMSK BT 0.5, 200 kbit/s | NRZ | `2D D4` | length byte + packet | ground-to-air Traffic Uplink and FIS-B, airborne Traffic |

Traffic and Status alternate between the two M-band frequencies on every
transmission, so a receiver that listens to one of them sees at most half the
reports. `AdslChannelDecoder::for_frequency` picks the modulation from the
channel frequency: 869.525 MHz runs the LDR and HDR demodulators side by
side, anything lower runs the M-band demodulator.

On the M-band the Manchester code (`1` → `01`, `0` → `10`) covers the sync
word, the Packet Length byte and the packet alike; only the preamble (`01`
repeated, then `1001` twice) is sent as raw chips. Bytes go out most
significant bit first.

## Demodulator (`demod.rs`)

One burst demodulator serves the three modulations, each at five samples per
chip behind its own DDC (500 kS/s, 192 kS/s and 1 MS/s).

1. **Soft chips for every sample.** On the O-band, an FM discriminator and a
   one-chip boxcar. On the M-band, where a bit is spread over two chips and
   the per-chip signal-to-noise ratio is too low for a discriminator, the
   difference in magnitude of two tone correlators (carrier ±50 kHz).
2. **Sync by soft correlation** against the last preamble chips plus the sync
   word, at every sample. The pattern has as many ones as zeros, so the
   normalized correlation ignores carrier offset. Its peak gives chip timing,
   polarity (an inverted spectrum correlates negative) and carrier offset.
3. **Soft bits at fixed timing.** An O-band bit is its chip minus the offset
   measured over the sync. An M-band bit is detected over both chips at once:
   the modulation index is 1, so the two tones keep a fixed phase relation
   through the burst; the sync word measures it and the two chips of each
   Manchester hypothesis are added as complex values before the magnitudes
   are compared. That is non-coherent orthogonal detection with the whole bit
   energy, and it is worth about 3.5 dB over deciding chip by chip.
4. **CRC-guided bit repair.** When the CRC-24 fails on a burst whose sync
   correlation is at least 0.78, up to two of the ten least reliable bits are
   flipped where the CRC syndrome says that makes the packet consistent. The
   number of repaired bits is reported as `decode.fec_corrected`.
5. **Reed-Solomon.** A packet whose length says it carries 32 parity bytes
   (Issue 2 long packets, see below) is corrected with RS(255,223), up to 16
   byte errors. `decode.fec_corrected` then counts corrected bytes. The
   length byte is outside the code and a codeword followed by zeros is again
   a codeword, so a length read too long is caught by its zero tail.

Each packet carries its burst power (`signal.rssi_db`), signal-to-noise ratio
(`snr_db`) and carrier offset (`freq_skew_hz`).

## Packet layer (`lib.rs`)

- **Packet Length** counts network header + ADS-L data + CRC, not itself.
  Lengths are 4n (≥ 12): Traffic is 24, Status 16, a Traffic Uplink with ten
  targets 200.
- **Network header** (1 byte): protocol version (bits 0–3), secure-signature
  flag (4), scrambling key index (5–6: 0 = zero key, 3 = not scrambled),
  error-control mode (7: 0 = CRC-24, 1 = Reed-Solomon).
- **CRC-24**: the Mode S polynomial, zero initial value, over network header
  and scrambled data, sent most significant byte first.
- **Scrambling**: XXTEA with the all-zero key and 6 rounds over the ADS-L
  data as little-endian 32-bit words. It is whitening, not secrecy.
- **ADS-L header** (5 bytes): payload type, 6-bit Address Mapping Table
  (0 random, 5 ICAO, 6 FLARM, 7 OGN, 8 FANET, 9–63 manufacturer pages),
  24-bit address, relay flag.

## Payloads (`payload.rs`)

Fields are read at the specification's bit offsets (bit 0 is the least
significant bit, multi-byte values little-endian).

| Type | `kind` | Decoded |
|---|---|---|
| 2 Traffic (Issue 1: iConspicuity) | `traffic` | fix time, flight state, aircraft category, emergency, latitude/longitude, WGS-84 height, ground speed, track, vertical rate, SIL, design assurance, NIC, horizontal/vertical/velocity accuracy |
| 3 Status | `status` | highest protocol version, reception capability per band, ADS-L Mobile state, other systems received and transmitted (FLARM, PilotAware, FANET, OGN, ADS-B 1090, UAT, Mode S), transponder, uplink clients |
| 4 Traffic Uplink | `traffic_uplink` | one message per relayed aircraft, same fields as Traffic, with `uplink_station` |
| 5 FIS-B Uplink | `fisb_uplink` | station position and flags; the DO-358B application data is passed through as hex |
| 6 Remote Identification | `remote_id` | passed through as hex. Issue 2 reserves the type for an EN 4709-002 direct remote ID block and leaves the encapsulation to a later issue |
| 0x42 OGN diagnostics | `ogn_diagnostics` | info records (registration, pilot, model, …) and device telemetry (GNSS, pressure, battery, radio). Not an EASA payload: the layout is the OGN tracker's |
| anything else | `unknown` | type, key index, bytes |

Every message also carries `address`, `address_type`, `relay`,
`protocol_version` and `band` (`m`, `o-ldr`, `o-hdr`).

Issue 1 and Issue 2 share the Traffic layout but not its special values, so
the decode follows the packet's protocol version:

| Field | Issue 1 (version 0) | Issue 2 (version 1) |
|---|---|---|
| No position | latitude `0xFFFFFF` | latitude `0x800000` |
| Ground speed `0xFF` | 238 m/s | invalid |
| Altitude `0x3FFF` | 61112 m | invalid |
| Vertical rate | `0x100` = none | `0x1FF` = invalid |
| Ground track | always given | absent when speed is zero or invalid |
| Aircraft categories | 0–13 | adds model plane, heavy rotorcraft, hang-glider, paramotor |

Ground speed, altitude and vertical rate use the specification's exponential
encoding, `value = 2^e·(2^N + base) − 2^N` (`vr.rs`), which reproduces every
worked example in the specification. SoftRF and the OGN tracker decode the
upper ranges to the middle of each step instead (ground-speed field `0xFE` is
236 m/s in the specification and 237 m/s there); xng follows the
specification.

## Web interface

An ADS-L aircraft appears on the map once it has reported a position, with an
icon for its category (glider, helicopter, drone, …) turned to its track and
coloured red during an emergency. Its card shows the address and address
type, category, flight state, channel and band, height, climb, speed and
track, position quality, signal level, how it was relayed, and what its
Status packets say it can receive and transmit. An OGN info record adds the
registration. Aircraft relayed by a ground station appear the same way, each
under its own address.

## Reference decoders

These are the implementations xng is measured against. None of their code is
used; what was taken from each is listed in `PROVENANCE.md`.

| Decoder | What it is | ADS-L coverage | Licence / access |
|---|---|---|---|
| [ogn-rf + ogn-decode](http://wiki.glidernet.org/wiki:manual-installation-guide) (rtlsdr-ogn) | the Open Glider Network ground-station software, RTL-SDR | M-band only, from v0.3.2 | closed binaries |
| [pjalocha/ogn-tracker](https://github.com/pjalocha/ogn-tracker), [cubecell-ogn-tracker](https://github.com/pjalocha/cubecell-ogn-tracker) | tracker firmware on SX127x/SX126x radios; the de-facto reference transmitter | M-band, LDR and HDR, Traffic and OGN diagnostics | open source |
| [lyusupov/SoftRF](https://github.com/lyusupov/SoftRF) | multi-protocol tracker firmware | M-band and O-band Traffic | GPL-3 |
| [moshe-braner/SoftRF](https://github.com/moshe-braner/SoftRF) | SoftRF fork for gliders | M-band Traffic in and out | GPL-3 |
| [Stratux (EU edition)](https://github.com/stratux/stratux) | portable ADS-B/FLARM receiver for pilots | lists ADS-L reception alongside FLARM, OGN and FANET | open source project; its 868 MHz receiver was not examined |
| Commercial receivers (FLARM, AVIONIX, XC Tracer, Skytraxx, PilotAware) | certified or consumer hardware | varies; mostly M-band Traffic | closed |

Where xng goes further, as far as the open sources read for this work show:
the tracker firmwares take hard chip decisions from the radio chip's own FSK
demodulator and decode Manchester with a lookup table, and their ADS-L
packet code covers Traffic and the OGN diagnostics; ogn-rf is documented as
M-band only. xng receives all three modulations on SDR hardware, detects
M-band bits over the whole bit, repairs up to two bit errors, and also
decodes Status, Traffic Uplink and the Issue 2 special values. That
comparison is by reading and by synthetic measurement. It has not been run
against the references on a shared off-air recording, because no such
recording exists yet (see Known limits).

## Testing

- **Independent corpus** (`tests/corpus.rs`, `tests/data/`).
  `examples/gen_corpus.py` is a second implementation of the transmit side
  in Python, written from the specification and sharing no code with the
  decoder. It records the values it encoded next to 12 packets (both issues,
  five payload types, scrambled and clear, CRC-24 and Reed-Solomon, no-fix
  and emergency cases) and
  three IQ captures (one M-band channel, both M-band channels in one 2 MS/s
  capture at 1 dB SNR, and LDR + HDR on the O-band, with carrier error and
  one inverted-spectrum burst). The tests decode the bytes and the IQ and
  compare every value. The generator also checks that it reproduces, bit for
  bit, the Traffic vector that `examples/gen_vector.py` builds the way the
  OGN `ADSL_Packet` structure is laid out.
- **Demodulator behaviour** (`tests/demod.rs`): sensitivity floors per band,
  ±20 kHz carrier error, inverted spectrum, back-to-back bursts of mixed
  length, bit repair near threshold (every repaired packet must equal the one
  sent), Reed-Solomon packets at 9 to 10 dB Eb/N0 and two seconds of noise per band with no packet out.
- **Sensitivity sweep**: `cargo run --release -p xng-mode-adsl --example
  adsl_sensitivity`. See `bench/adsl/README.md` for the method and numbers.

## Known limits

- **No off-air recording yet.** There is no public ADS-L IQ recording, and
  ADS-L is only transmitted in Europe. Everything above is verified against
  the specification, an independent generator and the reference
  implementations' published framing, not against a real transmitter. A
  recording from any ADS-L device (or an OGN tracker on the bench) should go
  into `airframesio/xng-corpus` under `iq/ads-l/`; `bench/adsl/README.md`
  describes how to run it through xng and ogn-rf side by side.
- **Reed-Solomon is implemented from the parameters alone.** Issue 2 allows
  RS(255,223) instead of the CRC-24 and recommends it above 64 bytes, which
  in practice means long Traffic Uplink and FIS-B packets. The specification
  gives the field polynomial, "primitive element 11", first root 121 and the
  zero prefix, but no worked example and no parity byte order. xng reads
  them the way the common `init_rs(8, 0x11d, 121, 11, 32)` interface does
  (roots α^(11·(121+i)), parity highest degree first), and the Python
  generator does the same independently. None of the reference
  implementations sends or receives these packets, so this is unconfirmed
  until a packet from another implementation turns up.
- **Secure signatures are not verified.** The flag is reported (`signed`);
  the 68-byte Ed25519 trailer is ignored.
- **FIS-B application data and Remote Identification** are passed through
  undecoded (the latter has no defined content yet).
- **OGN flight and GNSS diagnostic records** are passed through as hex.

## FANET on ADS-L channels

An `ads-l` channel at 868.2 MHz (Europe) or 920.8 MHz (Americas, Australia)
also runs a LoRa receiver for FANET (sync word 0xF1, SF7, 250 kHz in Europe,
500 kHz at 920.8 MHz; `xng_mode_lora::fanet_decoder`). FANET frames come out
as ADS-L messages with `protocol: "fanet"` and a `lora` block. Decoded
payload types: tracking, name, message, service (gateway, temperature, wind,
humidity, pressure, state of charge), ground tracking, thermal and hardware
info; landmarks are kept as hex. Written from the public Skytraxx FANET
protocol description (`crates/xng-mode-lora/src/fanet_adsl.rs`), no code copied.
Tests: unit tests in `fanet_adsl.rs` and `tests/fanet_loopback.rs` (both bands
through the channel decoder). Not yet checked against a real FANET
recording.
