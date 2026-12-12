# Drone Remote ID over Wi-Fi (`rid-wifi`)

Drones and add-on Remote ID modules announce identity, position and
operator location in ordinary Wi-Fi frames. This mode covers the **beacon**
transport of ASTM F3411-22a / ASD-STAN EN 4709-002 and the French
"signalement électronique" beacon. The message content (Basic ID, Location,
System, ...) is decoded by the shared `xng-odid` crate; Wi-Fi NAN and the
Bluetooth transports are separate modes that reuse the same pieces.

## Three ways to receive

| Input | Command | Notes |
|---|---|---|
| Capture file | `xng wifi --pcap flight.pcapng` | pcap or pcapng, radiotap (link type 127) or bare 802.11 (105). `--pcap -` reads a stream, e.g. `tcpdump -I -i en0 -w - \| xng wifi --pcap -`. `--realtime` replays at the recorded pace. |
| Wi-Fi adapter | `sudo xng wifi --iface wlan1` | Linux, interface already in monitor mode. Hops channels with `iw` (6 most of the time, plus 1, 11 and the 5 GHz channels drones use); `--channels 6,149`, `--dwell-ms`, `--no-hop`. |
| SDR | `xng listen -m rid-wifi --sdr driver=hackrf -r 20000000 -c 2437M --channels 2437` | 802.11b DSSS 1 and 2 Mb/s demodulated from IQ. Needs 11 MS/s or more of complex bandwidth (20 MS/s recommended): HackRF, bladeRF, USRP, LimeSDR. An RTL-SDR or Airspy is too narrow. `xng decode file.cf32 -m rid-wifi ...` works the same on recordings. |

Monitor mode on Linux:

```bash
sudo ip link set wlan1 down
sudo iw dev wlan1 set type monitor
sudo ip link set wlan1 up
sudo xng wifi --iface wlan1 --http 0.0.0.0:8080
```

Capture needs `CAP_NET_RAW` (and `CAP_NET_ADMIN` to change channel): run as
root or `sudo setcap cap_net_raw,cap_net_admin+ep $(command -v xng)`.

All three feed the console, `--json`/`--jsonl`, the web dashboard's drone
layer (`--http`) and asf-2.0; the SDR route also has every other `listen`
output. Remote ID is not sent to the Airframes gateway (there is no ingest
for it yet).

### Which input hears what

| | Wi-Fi adapter / pcap | SDR (`rid-wifi`) |
|---|---|---|
| 2.4 GHz beacons at 1 or 2 Mb/s DSSS (ESP32-class modules, most drones) | yes | yes |
| Beacons at 6 Mb/s OFDM (5 GHz, some 2.4 GHz drones) | yes | no (OFDM PHY is separate work) |
| 5.5 / 11 Mb/s CCK | yes | recognised and skipped (beacons do not use it) |
| Channels at once | one (hops) | one (the tuned channel) |
| Signal level | dBm | dBFS |

A Wi-Fi adapter is the better receiver when one is available: it does every
PHY rate and costs a tenth of a wideband SDR. The SDR path exists so a
station that already has a HackRF-class radio can watch channel 6 without
extra hardware, and so recordings can be decoded offline.

## What a detection looks like

One message per Remote ID element, as `MessageBody::Drone` with protocol
`open_drone_id` (or `french_rid`), following the common drone schema in
`xng_types::drone`. Besides the decoded content, this transport adds:

```json
"link": {
  "bearer": "wifi", "frame": "beacon", "ssid": "GBR-OP-123ABCD",
  "bssid": "84:cc:a8:60:43:24", "channel": 6, "tx_channel": 6,
  "rate_kbps": 1000, "fcs": "not_captured", "rssi_unit": "dBm"
}
```

`channel` is where the receiver was tuned and `tx_channel` what the
transmitter advertises (a DSSS beacon is often decodable one or two channels
off, so they can differ). `fcs` is `ok` when the capture included the frame
check sequence and it matched; frames whose FCS failed are never decoded.
The SDR path adds `"phy": "dsss"`, `short_preamble`, and the transmitter's
carrier offset as `signal.freq_skew_hz`. The whole 802.11 frame travels in
`raw`.

A transmitter repeats its beacon several times a second while the content
changes about once a second, so an element identical to the sender's
previous one is reported at most once per 900 ms. `--all-frames` reports
every beacon.

## Frame format

```text
802.11 beacon or probe response
└─ vendor-specific element 0xDD
   ├─ FA-0B-BC  0x0D  counter  Message Pack (0xF_, size 25, count, messages)   ASTM / EN 4709-002
   └─ 6A-5C-35  0x01  TLV records                                              France
```

French TLVs (big-endian): 1 version, 2 French ID (30 chars), 3 ANSI/CTA-2063
serial, 4/5 latitude/longitude (1e-5°), 6 altitude MSL (m), 7 height (m),
8/9 take-off latitude/longitude, 10 ground speed (m/s), 11 true course (°).
The take-off point is reported as the operator position with
`location_type: "takeoff"`.

## SDR receiver

`xng_wifi::dsss` (IEEE 802.11 DSSS and HR/DSSS PHY clauses):

1. Barker-11 matched filter. Preamble search folds its output energy over
   the 1 µs symbol period; a peak-to-mean ratio above 3 over 16 symbols
   starts a decode attempt. The search uses running sums (the Barker word
   is six runs of equal sign), a few operations per sample.
2. Differential detection, DBPSK for the long preamble and header. The
   carrier offset is estimated from the squared differential products of
   the preamble and removed, which matters for DQPSK (±40 ppm at 2.4 GHz
   is ±100 kHz, 35° per symbol).
3. Early/late symbol timing with a fractional estimate, so a 40 ppm clock
   error (about one chip over a full-length beacon) is followed.
4. Self-synchronising descrambler (1 + z⁻⁴ + z⁻⁷), SFD search for the long
   (`0xF3A0`) and short (time-reversed) preambles, PLCP header with CRC-16,
   PSDU at 1 Mb/s DBPSK or 2 Mb/s DQPSK, FCS check.

Measured on the sample capture's 21 beacons modulated at 20 MS/s with a
60 kHz carrier offset and white noise (`pcap_to_iq` example):

| SNR per sample | +3 dB | 0 dB | -2 dB | -3 dB | -4 dB |
|---|---|---|---|---|---|
| Beacons with valid FCS | 21 | 21 | 21 | 19 | 16 |

Ten seconds of 20 MS/s noise decode in 4.1 s on one x86 core (2.4× real
time) with no false frames.

## Validation and corpus

All seven captures belong in **airframesio/xng-corpus** under `iq/rid-wifi/`
(with `manifest.jsonl` and `SOURCES.md`, see `bench/README.md`); only the two
small Open Drone ID samples (12 KB) are vendored so CI checks without it.
With a clone, `XNG_CORPUS=../xng-corpus cargo test -p xng-mode-rid-wifi`
checks every capture's beacon count against the manifest, and
`bench/rid-wifi/compare.py $XNG_CORPUS/iq/rid-wifi/*.pcap` compares field
for field with tshark.

| What | Source | Result |
|---|---|---|
| `odid_wifi_bcn_sample.pcap` (21 beacons) | opendroneid/wireshark-dissector, Apache-2.0, vendored in `crates/xng-wifi/tests/data` | 21/21, every field asserted in `crates/xng-mode-rid-wifi/tests/corpus.rs` |
| `odid_wifi_sample.pcap` (NAN capture; also holds 21 Remote ID beacons) | same | 21/21 beacons; NAN action frames left to the NAN mode |
| Agreement with Wireshark | `bench/rid-wifi/compare.py` against stock `tshark` 4.2 | identical frame set, time, sender, SSID, frequency, RSSI and element bytes |
| Five larger synthetic captures (1,173 / 782 / 391 / 199 / 796 beacons; radiotap and bare 802.11) | test data of the `remoteid` Rust crate (MIT), kept in the corpus repo | 3,341/3,341 identical to tshark |
| PLCP header CRC-16 | the worked example in the IEEE 802.11 DSSS PHY clause | bit-exact |
| SDR path | the corpus beacons through `xng_wifi::dsss::modulate` with noise, ±96 kHz offset, ±40 ppm clock error, 11 to 40 MS/s, long and short preambles | all recovered byte-exact (`tests/dsss_loopback.rs`) |
| CI gates | `bench/run.sh`: `rid_wifi_pcap` ≥ 42, `rid_wifi_sdr_m2db` ≥ 20 of 21 at -2 dB | pass |

```bash
cargo build --release
bench/rid-wifi/compare.py crates/xng-wifi/tests/data/*.pcap   # needs tshark
```

**Not yet anchored:** there is no public IQ recording of Remote ID beacons,
so the SDR receiver is validated only against xng's own modulator (real
frame bytes, synthetic waveform with rectangular chips). Real transmitters
are band-limited and arrive with multipath; expect to tune the detection
threshold and timing loop against an off-air capture. A 20 MS/s HackRF
recording of channel 6 near any Remote ID module would close this.

## Reference decoders

Used as references for protocol facts and as comparison targets. No code
was copied from any of them.

| Project | What it is | Licence | How it was used |
|---|---|---|---|
| [opendroneid-core-c](https://github.com/opendroneid/opendroneid-core-c) | The reference C library; `wifi.c` builds and parses beacon and NAN frames, and builds the French beacon | Apache-2.0 | Fact reference: element OUI/type, counter, pack placement |
| [opendroneid/wireshark-dissector](https://github.com/opendroneid/wireshark-dissector) | Lua dissector plus the public sample captures | Apache-2.0 | Source of the vendored sample captures (Apache-2.0 notice kept) |
| [Wireshark / tshark](https://www.wireshark.org/) | General 802.11 dissection | GPL-2.0 | Independent oracle for frame extraction (`compare.py`), run as a tool |
| [remoteid (Rust)](https://github.com/Mattbusel/remoteid) | Rust crate: Wi-Fi beacon, NAN, Bluetooth, French beacon, DJI | MIT | Cross-check of the French TLV layout; its test captures as extra corpus |
| [RemoteIDReceiver](https://github.com/cyber-defence-campus/RemoteIDReceiver) | Python/Vue monitor for Wi-Fi beacon Remote ID with a map and replay | MIT | Feature comparison (beacon only; NAN and Bluetooth listed as future work) |
| [DroneAware node](https://github.com/fduflyer/DroneAware-Node-Releases), [DragonSync](https://github.com/alphafox02/DragonSync) | Receiver stacks that feed networks/TAK from Wi-Fi and Bluetooth sniffers | see repos | Feature comparison; not run here |
| [drone-mesh-mapper](https://github.com/colonelpanichacks/drone-mesh-mapper), [unix_rid_capture](https://github.com/sxjack/unix_rid_capture) | ESP32 and Unix Remote ID scanners | see repos | Listed for later comparison; not run here |
| [RemoteIDSpoofer](https://github.com/jjshoots/RemoteIDSpoofer) | ESP8266 test transmitter | see repo | Two of the synthetic comparison captures are modelled on its output |
| [bladeRF-wiphy](https://github.com/Nuand/bladeRF-wiphy) | Open VHDL 802.11 modem including DSSS | see repo | Evidence that DSSS reception from an SDR is practical; not consulted for design |
| [Layer400](https://layer400.com/guides/hardware/) | Community Remote ID network | n/a | Receiver practice: an ALFA AWUS036ACM (MT7612U) in monitor mode, one channel at a time, 2.4 and 5 GHz |

How xng compares today: on capture files it matches Wireshark frame for
frame and decodes the ASTM and French elements, with FCS-aware decoding
and per-transmitter aggregation. It also has a DSSS receive path for SDRs,
which none of the receivers above offer as far as their documentation
shows. The receivers that were not run here (marked above) have not been
compared on live traffic, and xng does not yet do OFDM from an SDR.

## Wi-Fi drones without Remote ID

Many consumer drones and their cameras are plain Wi-Fi access points and
send no Remote ID. Their radio signal is standard 802.11, the same as a home
router, so the encrypted-link detector (`drone-link`) cannot tell them
apart. The beacon can: these products announce a network name that carries
the model (`DISCO-012756`, `Mambo_675393`, `CGO3P_721AB4`), and some use an
address block registered to the maker.

When a beacon or probe response carries no Remote ID element, the decoder
looks its SSID and BSSID up in a small table (`xng_types::drone_maker`) and
reports a match as a drone message:

| Field | Value |
|---|---|
| `protocol`, `kind` | `wifi_drone`, `sighting` |
| `id` | the BSSID |
| `manufacturer`, `model` | from the table, e.g. `Parrot`, `Disco` |
| `matched_by` | `ssid`, `oui` or `ssid+oui` |
| `confidence` | 0.95 name and address block agree; 0.8 name seen off air; 0.65 name known but not checked here; 0.5 address block alone |
| `link` | SSID, BSSID, channel, as for Remote ID |

One sighting per BSSID every 5 seconds. It works on every input (pcap,
monitor interface, SDR) and shows in the dashboard's Drones view like any
other drone, without a position.

A network name is whatever its owner typed, and a Parrot address block is
also on Parrot car kits, so this is a sighting with a confidence, not proof.
Phones and routers match nothing.

Checked on three off-air recordings (Tampere University,
doi:10.5281/zenodo.4264467, CC BY 4.0, resampled from 120 and 200 MS/s to
20 MS/s around the Wi-Fi channel):

| Recording | Channel, PHY | Frames with FCS ok | Reported as |
|---|---|---|---|
| Parrot Disco | 6, OFDM | 558 of 858 | Parrot Disco, 0.95 |
| Parrot Mambo video | 1, DSSS | 1627 of 1645 | Parrot Mambo, 0.8 |
| Yuneec Typhoon H at 5.7 GHz | 136, OFDM | 208 of 208 | Yuneec CGO3+ camera, 0.8 |

One beacon from each is kept in `tests/data/drone_ap_beacons.hex`. These are
also the first real signals through the SDR receive path: until now the DSSS
and OFDM receivers had only seen their own loopback. The table rows for
other models (Bebop, Anafi, Tello, Spark and so on) are names the makers are
publicly known to use and have not been checked against a recording.

The fourth recording, Parrot Mambo control, is a Bluetooth LE link; the
`ble` mode names it the same way (see BLUETOOTH.md).

`drone-link` starts this decoder by itself on any Wi-Fi channel where it
sees Wi-Fi bursts, so a wide capture usually does not have to be re-run per
channel. It runs at most three such receivers at once and only on channels
that fit inside the capture (DRONELINK.md, hand-off).

The address blocks in the table were checked against the IEEE registry file
on 2026-12-12 (5 Parrot, 10 DJI, 1 Skydio). Of the name rows not seen off
air, `TELLO-` is confirmed by the maker's quick start guide, which tells the
user to join the `Tello-XXXXXX` network; no public monitor-mode capture of a
Bebop, Anafi, Tello or Spark was found to check the rest.

## Limits and follow-ups

- Live capture is Linux only (macOS and Windows: pipe `tcpdump`/`dumpcap`
  into `--pcap -`).
- Channel changes shell out to `iw`; a native nl80211 client would remove
  the dependency.
- One channel at a time per adapter. Several adapters need several
  `xng wifi` processes today.
- Authentication messages are carried through but signatures are not
  verified here.
