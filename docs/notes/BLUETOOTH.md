# Bluetooth Low Energy and Bluetooth Classic

`crates/xng-mode-bluetooth` is a native receiver for the two Bluetooth
radios, built for finding and identifying devices, drones and their
controllers included:

- **`ble`**: Bluetooth Low Energy advertising on the LE 1M PHY. Every
  legacy advertising PDU is decoded (ADV_IND, ADV_DIRECT_IND,
  ADV_NONCONN_IND, ADV_SCAN_IND, SCAN_REQ, SCAN_RSP, CONNECT_IND) and
  ADV_EXT_IND is recognised. The advertising data is parsed into names,
  flags, services, service data, manufacturer data, appearance and TX power.
- **`bt-classic`**: Bluetooth Classic (BR) baseband. The receiver finds the
  access code of any piconet (so it needs no address in advance), reads
  packet headers, recovers the master's UAP, and decodes FHS packets and
  Extended Inquiry Responses, which carry the full device address, class of
  device and name.

It is the radio layer the drone modes build on. Remote ID over Bluetooth,
Open Drone ID and the Bluetooth 5 long-range receiver read
`ble::AdvReport`; this crate does not parse the Remote ID messages itself,
it only marks an advertisement that carries ASTM F3411 service data
(UUID 0xFFFA) with the tags `remote_id` and `drone` and reports the
message type and counter.

## Usage

```sh
# BLE advertising on channel 37 (2402 MHz); 4 MS/s is enough for one channel
xng listen --sdr driver=hackrf --mode ble -r 4000000 -c 2402M --channels 2402 \
    --http 0.0.0.0:8080

# Bluetooth Classic on three channels between Wi-Fi channels 1 and 6
xng listen --sdr driver=hackrf --mode bt-classic -r 4000000 -c 2425M \
    --channels 2424,2425,2426

# A recording
xng decode capture.cs8 -m ble -r 4000000 -c 2402M --channels 2402
```

The three BLE advertising channels (2402, 2426 and 2480 MHz) span 78 MHz,
so a 4 MS/s receiver holds one of them, and a 20 MS/s receiver centred on
2414 MHz holds 37 and 38. A legacy advertiser repeats every event on all
three, so one channel sees every advertiser. A Classic piconet hops over 79
channels 1600 times a second, so one channel sees about one packet in 79:
enough to list the piconets in range, slower to confirm each one. An
RTL-SDR cannot tune 2.4 GHz; HackRF, Airspy R2 with a downconverter,
bladeRF, USRP, LimeSDR and PlutoSDR can.

The capture rate must be an integer multiple of 2 MS/s. The receiver runs
at four samples per symbol when the capture is 4 MS/s or faster, otherwise
at two.

### In the web dashboard

`--http` adds a **Bluetooth** tab to the entity table: one row per device
address (BLE) or per piconet (Classic) with name, radio, address and
address type, vendor, tags, signal level and packet count. Devices tagged
`drone` or `drone_vendor` are highlighted. The same list is in
`/api/state` under `bt_devices`. Bluetooth devices have no position, so
they are not drawn on the map.

### Message shape

Both modes emit `MessageBody::Bluetooth { kind, details }` (JSON
`body.type = "bluetooth"`). `kind` is the PDU type for BLE and `inquiry`,
`fhs`, `eir` or `piconet` for Classic.

```json
{"address":"60:60:1F:12:34:56","address_type":"public","pdu_type":"adv_ind",
 "channel":37,"phy":"1M","crc_ok":true,"connectable":true,"scannable":true,
 "name":"DJI-RC-N1","name_complete":true,
 "flags":{"set":["le_general_discoverable","br_edr_not_supported"],"value":6},
 "manufacturer":{"company":"DJI","company_id":2218,"data":"0102"},
 "vendor":"DJI","tags":["drone_vendor"],
 "adv_data":"0201060a09444a492d52432d4e3105ffaa080102","pdu":"001a5634…"}
```

```json
{"kind":"piconet","lap":"5F2A1C","uap":"4E","bd_addr":"??:??:4E:5F:2A:1C",
 "verified":true,"channel":24,"packet_type":"DH1","lt_addr":1,"clk6":33,
 "packets":4,"ac_errors":0}
```

Tags are hints, not verdicts: `remote_id`, `drone`, `drone_vendor` (a
public address or company ID of a drone maker, or a name such as
`Anafi-…`), `beacon`, `tracker`, `exposure_notification`, `aircraft`,
`mesh`. An address is public only if the advertiser says so; a random
address has no vendor.

## What goes over the air

### BLE (Core Specification Vol 6 Part B)

- GFSK, 1 Msym/s, modulation index 0.45 to 0.55, BT 0.5. 40 channels 2 MHz
  apart; advertising channels 37, 38, 39 are at 2402, 2426 and 2480 MHz.
- Packet: preamble `0xAA` (one byte, alternating bits ending opposite to
  the first access-address bit), access address `0x8E89BED6` on the
  advertising channels, PDU (2-byte header, up to 255 bytes), CRC-24.
- CRC polynomial `0x00065B`, initial value `0x555555` when advertising,
  computed over the PDU, transmitted most significant bit first. All other
  fields go least significant bit first.
- Whitening over PDU and CRC: LFSR x⁷+x⁴+1, seeded with the channel index
  and bit 6 set.
- Header: PDU type (4 bits), ChSel, TxAdd, RxAdd, length. Addresses are
  six bytes, least significant first; TxAdd/RxAdd say public or random, and
  the top two bits of a random address give static, resolvable private or
  non-resolvable private.
- Advertising data: length, type, value triplets (Core Specification
  Supplement Part A; type numbers in Assigned Numbers).

### Bluetooth Classic (Core Specification Vol 2 Part B)

- GFSK, 1 Msym/s, modulation index 0.28 to 0.35, BT 0.5. 79 channels 1 MHz
  apart from 2402 MHz, 1600 hops a second.
- Access code: 4-bit preamble, 64-bit sync word, 4-bit trailer. The sync
  word is a (64,30) expurgated BCH codeword of the 24-bit LAP plus a 6-bit
  Barker sequence, scrambled by a fixed 64-bit PN word. The generator is
  octal `260534236651`; the PN word is `0x83848D96BBCC54FC`.
- Header: LT_ADDR (3), type (4), flow, ARQN, SEQN, then an 8-bit HEC
  seeded with the UAP; the 18 bits are sent three times each.
- Whitening over header and payload: the same x⁷+x⁴+1 LFSR, seeded with
  clock bits CLK1 to CLK6.
- Payload CRC-16 (CCITT polynomial `0x1021`) seeded with the UAP; DM
  packets and FHS use the (15,10) shortened Hamming code (FEC 2/3).
- FHS payload: 34 parity bits, LAP, EIR flag, SR, SP, UAP, NAP, class of
  device, LT_ADDR, CLK27-2, page scan mode.
- Inquiry uses the general inquiry access code (LAP `0x9E8B33`) and the
  default check initialisation 0, so inquiry responses decode without any
  prior knowledge.

## How the receiver works

Both radios share one front end (`gfsk.rs`): a channel filter and a
one-symbol differential phase detector, `arg(x[n]·conj(x[n−sps]))`, whose
output is a soft value per sample.

**BLE** (`ble/demod.rs`). For every sample the receiver slices the last 40
symbol-spaced values and compares them with the preamble and access
address, allowing two errors. On a hit it takes the DC offset from the
preamble (so a carrier offset within the ±150 kHz tolerance is absorbed), keeps the
sampling phase for the whole packet, de-whitens, reads the length and
checks the CRC. If the CRC fails it retries with one or two of the eight
least certain bits flipped; a repaired packet is marked `repaired_bits`
and the 24-bit CRC keeps the false-accept rate negligible (none seen in
any test run).

**Classic** (`classic/demod.rs`). A Classic packet has only a four-bit
preamble, so the slicing threshold has to come from the sync word. The
receiver keeps the mean and variance of the last 64 soft values; noise
through a phase detector is uniform while a burst is two tight clusters,
so a low variance gates the search. It then slices the 64 values, reads
the LAP out of the word, regenerates that LAP's sync word and counts
disagreements over the other 40 bits. For each access code it tries all 64
whitening seeds; each gives one UAP that satisfies the HEC, and a payload
CRC (or an FHS parity check) confirms the right pair. A piconet is reported
as `verified` once a CRC has confirmed its UAP.

## Drones flown over Bluetooth

Small drones such as the Parrot Mambo are flown over a Bluetooth LE
connection and keep advertising a device name that carries the model
(`Mambo_675393`). When an advertising packet's name matches the drone maker
table (`xng_types::drone_maker`, shared with the Wi-Fi decoder), the `ble`
mode sends a drone message beside the usual Bluetooth one: `protocol`
`ble_drone`, `kind` `sighting`, `id` the advertiser address, with
`manufacturer`, `model`, `matched_by: name` and a `confidence`. One per
address and channel every 5 seconds. `xng ble-sniff` (a sniffer dongle, no
SDR) sends the same sighting, one per address every 5 seconds.

Checked off air on the Tampere University recording
`Parrot_mambo_control_2G` (doi:10.5281/zenodo.4264467, CC BY 4.0), cut to
4 MS/s around each advertising channel: 16 of 16 packets pass CRC on each of
2402, 2426 and 2480 MHz and the drone is reported as Parrot Mambo on all
three. The real packet is the fixture in `tests/drone_name.rs`. A device
name can be set by anyone and LE addresses are usually random, so this is a
sighting with a confidence, not proof.

`drone-link` starts this receiver by itself on an advertising channel where
it sees Bluetooth-shaped bursts and passes on the drone sightings only
(DRONELINK.md, hand-off).

## Reference decoders

Projects that receive or parse the same signals, and how each was used.
None of their code is in xng. GPL projects were used as separate programs
or as sources of protocol facts only.

| Project | License | What it does | How it was used |
|---|---|---|---|
| [libbtbb](https://github.com/greatscottgadgets/libbtbb) | GPL-2.0 | Bluetooth baseband library behind Ubertooth and gr-bluetooth: access-code search, header and UAP recovery, pcap output | **Oracle, as a separate library**: xng's encoder output is handed to it through its public C API and it reads back the same LAP, UAP, type and payload for all 17 vectors (`bench/bluetooth/check_libbtbb.py`) |
| [Wireshark / tshark](https://www.wireshark.org) | GPL-2.0 | `btle` and `btcommon` dissectors | **Oracle, as a separate program**: every packet xng decodes is written to pcap and dissected; type, addresses, CRC verdict and name must match (`bench/bluetooth/compare_tshark.py`) |
| [BTLE](https://github.com/JiaoXianjun/BTLE) (Xianjun Jiao) | Apache-2.0 | BLE transmitter and sniffer for HackRF and bladeRF | **Off-air sample**: its 4 MS/s channel 37 recording is the vendored real-signal fixture (3 of 3 packets decode). Code not read |
| [Ubertooth](https://github.com/greatscottgadgets/ubertooth) | GPL-2.0 | CC2400 dongle and host tools for BLE and Classic sniffing | Feature reference: survey mode (LAP and UAP listing), what a passive Classic monitor can and cannot learn |
| [gr-bluetooth](https://github.com/greatscottgadgets/gr-bluetooth) | GPL-2.0 | GNU Radio blocks for multi-channel Classic reception on wideband SDRs | Feature reference for wideband reception |
| [ice9-bluetooth-sniffer](https://github.com/mikeryan/ice9-bluetooth-sniffer) | GPL-2.0 | Polyphase channelizer that receives all BLE and Classic channels at once from a wideband SDR | Feature reference; the target for a head-to-head run (not yet run, see below) |
| [Sniffle](https://github.com/nccgroup/Sniffle) | GPL-3.0 | TI CC26x2/CC1352 firmware and tools; BLE 5 extended advertising, coded PHY, connection following | Feature reference for the long-range thread |
| nRF Sniffer for Bluetooth LE (Nordic) | proprietary firmware | nRF52 dongle feeding Wireshark | Source of the pcap pseudo-header format xng reads (link type 272) |
| [BlueZ `btmon`](https://git.kernel.org/pub/scm/bluetooth/bluez.git) | GPL-2.0 | HCI monitor with advertising-data decoding | Feature reference for which AD types are worth decoding |
| [Kismet](https://www.kismetwireless.net) | GPL-2.0 | Wireless monitor with Bluetooth device tracking through HCI, Ubertooth and nRF sources | Feature reference for the device list |
| [layer400.com](https://layer400.com) | n/a | Community drone and aircraft map fed by small receivers | Product reference named in the request; its public page describes Remote ID and ADS-B receivers and no decoding detail |

Pcap formats read (`pcap.rs`): link types 251 (`BLUETOOTH_LE_LL`), 256
(`BLUETOOTH_LE_LL_WITH_PHDR`) and 272 (`NORDIC_BLE`), classic pcap and
pcapng. xng writes type 256, which lets any of the tools above read its
output.

## Corpus and results

`bench/bluetooth/run.sh` runs all of this; see `bench/bluetooth/README.md`.

| Corpus | Result |
|---|---|
| Off-air BLE, channel 37, 4 MS/s (BTLE project sample) | 3 of 3 packets, CRC good, no repair; tshark agrees on every field |
| Generated BLE, 16 PDU kinds × 3, 30 dB | 48 of 48; tshark agrees on every packet |
| Generated Classic, 25 packets × 3, 30 dB | 75 of 75 access codes |
| Classic encoding vectors | libbtbb reads 17 of 17 the same way |

Sensitivity in white noise, 200 packets a step (Es/N0 in the 1 MHz symbol
bandwidth; BLE PDUs are 9 to 39 bytes, Classic are ID to DH1):

| Es/N0 | BLE CRC good | BLE with repair | Classic access code | Classic payload CRC |
|---|---|---|---|---|
| 8 dB | 6% | 22% | 13% | 1% |
| 10 dB | 48% | 76% | 41% | 11% |
| 12 dB | 84% | 99% | 51% | 29% |
| 14 dB | 99% | 100% | 79% | 66% |
| 16 dB | 100% | 100% | 87% | 85% |
| 18 dB | 100% | 100% | 97% | 97% |
| 22 dB | 100% | 100% | 100% | 100% |

No packet with a wrong payload and no false access code appeared at any
step. The repair step moves the point where half the BLE packets decode
about 1 dB lower, from 10 dB to 9 dB.

### What is not verified

- **No head-to-head receiver run yet.** tshark and libbtbb confirm the
  parsing and the encoding. Neither is a receiver for IQ, so there is no
  measurement yet of xng against ice9-bluetooth-sniffer, gr-bluetooth or
  the BTLE sniffer on the same recording. The generated corpus
  (`bt_corpus synth`) is the input for that run.
- **No off-air Bluetooth Classic recording.** Classic is verified on
  generated signals and by libbtbb reading xng's encoding. A real
  recording with a known piconet is still needed.
- **Classic is weaker than BLE** by about 2 to 3 dB. The modulation index is
  lower (0.32 against 0.5), and the access-code search uses hard decisions
  gated by a variance threshold. A correlation search is the next step.
- The only real BLE recording is strong (40 dB) and has three packets.
- LE 2M, LE Coded and extended advertising chains are not in this crate.
  ADV_EXT_IND on a primary channel is recognised and passed on; the
  long-range receiver decodes it.
- Connections are not followed. CONNECT_IND is decoded (access address,
  CRC init, hop, channel map), which is what a follower would need.
- EDR payloads (DPSK) are not demodulated; EDR packets are counted by
  their GFSK header.
