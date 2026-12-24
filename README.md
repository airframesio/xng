# xng

[![CI](https://github.com/airframesio/xng/actions/workflows/rust.yml/badge.svg?branch=master)](https://github.com/airframesio/xng/actions/workflows/rust.yml)
[![Benchmarks](https://github.com/airframesio/xng/actions/workflows/bench.yml/badge.svg?branch=master)](https://github.com/airframesio/xng/actions/workflows/bench.yml)
[![Docker](https://github.com/airframesio/xng/actions/workflows/docker.yml/badge.svg)](https://github.com/airframesio/xng/pkgs/container/xng)
[![Release](https://img.shields.io/github/v/release/airframesio/xng)](https://github.com/airframesio/xng/releases/latest)
[![License](https://img.shields.io/badge/license-MIT%2FApache--2.0-blue)](LICENSE-MIT)

**One native SDR decoder for the whole aviation + maritime radio stack.**

xng decodes **ACARS, VDL Mode 2, HFDL, Inmarsat Aero, Inmarsat STD-C/EGC,
Iridium, AIS, and Mode S/ADS-B** in a single Rust binary — replacing
acarsdec, vdlm2dec, dumpvdl2, dumphfdl, JAERO, Scytale-C, gr-iridium,
iridium-toolkit, AIS-catcher, and dump1090 with consistent, tested decode
cores that share one capture, one message model, one application layer,
and one set of outputs (including first-class
[airframes.io](https://airframes.io) feeding).

On off-air benchmark captures xng **decodes more than dumpvdl2 on VDL2,
gr-iridium on Iridium, dumphfdl on HFDL and readsb and dump1090-fa on
Mode S**, and **matches AIS-catcher's model 2 on AIS in about 60 % of
its CPU** — see the
[benchmarks](#benchmarks) below; every count-gated number is enforced
by a [CI regression gate](bench/) on each pull request.

Releases ship binaries for Linux (x86_64/arm64/armhf, tarball + .deb), macOS
(Apple Silicon and Intel), Windows (x86_64 and ARM64), and multi-arch Docker
images.

```bash
# Two ACARS channels from one RTL-SDR, fed to Airframes:
xng listen --sdr driver=rtlsdr -r 2400000 -c 131.500M \
    --channels 131.550,131.725 \
    --feed-airframes --station-id XX-KSEA-ACARS1
```

```text
12:01:13.402 [acars] 131.550 MHz ACARS N401UA UA1989 lbl=H1 ok | #M1B...
12:01:14.118 [acars] 131.725 MHz ACARS N831UA UA0233 lbl=B6 ok [ADS-C 47.5512 -122.3052 34000 ft]
```

## Why xng

| | Existing tools | xng |
|---|---|---|
| **Decoders** | One binary per mode (acarsdec, dumpvdl2, dumphfdl, JAERO, …), each with its own CLI, output format, and quirks | One binary, one CLI, every mode: aircraft data links, satcom, ADS-B, AIS, radiosondes, voice, navaids, paging, rail, mesh and drones (Remote ID, DJI DroneID, FPV video, RF fingerprinting) |
| **SDR usage** | One SDR per decoder | Many channels from a single capture; one dongle can watch 12 ACARS channels, and modes that fit one capture (ACARS + VDL2 on an Airspy) share a radio |
| **Validation** | Varies | Every decode core is validated against **real off-air recordings** or the reference implementation's own test vectors, with the captures vendored into CI so conventions can never silently regress |
| **Application layer** | libacars bolted on, or nothing | Built-in ARINC 622 (ADS-C positions, **CPDLC rendered as readable text** — `REQUEST CLIMB TO FL360`), media advisory, H1 sublabels — shared by every ACARS carrier (VHF, VDL2, HFDL, Aero, Iridium SBD) |
| **Outputs** | Per-tool formats | Pretty console, JSON/JSONL, acarsdec-compatible UDP, Airframes feeding (one QUIC connection to the feed gateway), Prometheus metrics, MQTT and ZMQ — identical across all modes |
| **Tooling** | None | Interactive TUI (spectrum, waterfall, message browser), auto-scanner that proposes ready-to-run configs, site survey/soak reports with gain tuning, IQ-file inspection, built-in self-test |
| **License** | Mostly GPL | MIT/Apache-2.0 dual license; cores are clean-room from public specs or ported from MIT/BSD projects with attribution |

The provenance discipline is part of the engineering: every core has a
`PROVENANCE.md` recording exactly what came from where, and the off-air
validation campaigns are documented finding-by-finding (several on-air
conventions — invisible to loopback testing — were caught only this way).

## Supported modes

| Mode | `--mode` | Band | What you get | Validation |
|---|---|---|---|---|
| VHF ACARS (ARINC 618) | `acars` (default) | 118–137 MHz | ACARS + **full application layer** (ARINC 622 ADS-C, **CPDLC rendered as readable text**, MIAM file transfer, OHMA, media advisory, Q-series/OOOI gate-wheels times + airports, free-text positions, label 16/32/17 and H1 `*POS` position reports, MIAM acks, 5U weather requests, 4J winds-aloft met, H1 weather observations (Boeing AMDAR style, A3M/D3M climb and descent, TRP track reports), weight and balance loadsheets, arrival gates and stands (label RA and airline gate messages) and PDC departure gates, free-text D-ATIS and pre-departure clearances on C1 (Jetstar/Qantas D-ATIS, Airservices Australia and FAA layout PDCs), undelivered uplinks on HX, H1/H2 #CFB/sublabels), parity+CRC bit repair (O(1) syndrome-table FEC), **multi-block reassembly**; many channels from one capture | Live off-air (RTL-SDR), CRC-verified, **fed to production Airframes end-to-end**; off-air benchmark 18 CRC-OK frames like acarsdec 3.7 and more once noise is added (13 vs 7 at 2 dB), CI-fenced |
| VDL Mode 2 (ICAO Annex 10) | `vdl2` | 136.6–137 MHz | ACARS-over-AVLC, AVLC link layer (addresses, I/S/U frames, **FRMR expansion**), XID handoff parameters (frequencies, timers, ground-station lists), **ATN-B1: X.25/CLNP/COTP transport (M-bit + CLNP segment reassembly, cause/diagnostic text, ES-IS, IDRP route updates with path attributes + NLRI), protected-mode CPDLC with the full 238/114 element tables, phraseology and decoded arguments (63 argument types, incl. route clearances), CM logon + full Context Management, ACSE association/release control, plain & protected CPDLC, COTP multi-segment (TSDU) reassembly**, ground-station naming via `--gs-file` | **44 frames vs dumpvdl2's 41** on the off-air benchmark, CI-fenced |
| HFDL (ARINC 635) | `hfdl` | 2.8–22 MHz | Squitters, logons (with **aircraft-ID → ICAO cache**), **aircraft positions (plotted on the map, merged by ICAO with ADS-B/UAT/ACARS) + per-burst SNR/CFO**, ACARS, **full performance & frequency-data records**, **over-the-air system table (save/load persistence)**; M-PSK 300/600/1200/1800 bps, LMS-equalized + decision-directed demod, channel-selectivity filtering (+4.5–5 dB measured) | Off-air 21 931 kHz capture, field-exact vs dumphfdl, **38 frames vs its 37** (198 vs 184 with noise added) at about half its CPU; 19 vs 18 on a second capture (6661 kHz); CI-fenced |
| Inmarsat Aero L (JAERO port) | `aero` | 1545–1547 MHz | P-channels **600/1200 bps (decision-directed coherent demod) + 10.5 kbps (OQPSK, decodes off-air)**, ACARS/ADS-C/CPDLC; **structured P-channel control SUs**: log-on/log-off session events, C-channel & call-announcement & T-channel assignments (voice-circuit frequencies), AES system-table broadcasts (satellite id/longitude, Psmc/Rsmc carriers), **self-configuring satellite/beam resolution + 16-bit P-channel frame header with a superframe-lock / AFC-DCD state machine**; **C-channel voice circuits (8.4 kbps OQPSK): AMBE voice-frame extraction + call-progress/telephony signal units** | Real Inmarsat recordings: 600 bps + 10.5k both decode off-air, **ahead of JAERO at every noise level** on its own samples (36 vs 30 and 372 vs 366 clean; [Benchmarks](#benchmarks)); C-channel RF loopback |
| Inmarsat Aero C bursts | `aero-c` | C-band | R/T-channel signal units from 600/1200 bps bursts (spectrum inversion handled) | **Real off-air** 1200 bps burst recordings (JAERO's two samples decode completely, every CRC good); 10.5 kbps bursts not decoded |
| Inmarsat STD-C / EGC | `std-c` | 1537–1542 MHz | NCS TDM frames (coherent BPSK, **RRC matched filter + per-frame UW BER + mid-frame polarity recovery**), **EGC SafetyNET/FleetNET messages with named services, priority, geographic-area decode (rectangular/circular/NAVAREA·METAREA/coastal → machine-readable coordinates, IMO manual) and ITA2/Baudot + IA5 text**, multi-part EGC + logical-channel reassembly, **named LES/ocean-region routing, MES IDs, TDM frame→UTC, signalling-channel uplink frequency** | Off-air EGC capture, field-exact vs reference |
| Iridium | `iridium` | 1616–1626.5 MHz | Ring alerts (live satellite positions), **IBC broadcasts + ITL time-location/satellite-ranging**, **ACARS over SBD (two-layer IDA + Layer-B reassembly for long messages)**, pager messages (IMS) with multi-part reassembly, **GSM CC/MM/RR/GMM/SS/SMS signalling (IMSI/IMEI/TMSI, LAI, call-control)**, voice-channel classification (VDA/VO6/VOD/VOZ/VOC) with AMBE extraction, IP-channel frames (IIP ARQ / IIQ / IIR) **with plaintext PPP-PAP + HTTP Basic-Auth credential recovery**, **mobile-terminal positions**, **LCW link control + U3 signalling**, wideband burst hunting across the band | Every layer validated: bit-perfect demod of gr-iridium's reference burst (direct *and* via the wideband hunter) + field-identical decode vs the iridium-toolkit oracle; on a shared 300 s off-air capture xng decodes **758 CRC-OK IDA frames vs gr-iridium's 573 (132 %)** — see [Benchmarks](#benchmarks) |
| AIS (ITU-R M.1371) | `ais` | 161.975/162.025 MHz (A/B), 156.775/156.825 MHz (long-range C/D, message 27) | NMEA AIVDM (TCP server + UDP push, optional tag-blocks) plus **field decode for types 1–27**: positions/kinematics (class A/B, SAR, long-range), static & voyage data, binary/safety messages, aids to navigation, DGNSS, link/channel management, group assignment, **Inland-AIS ASM (DAC=200: ship static, EMMA, water level, signal strength, ETA/RTA, persons-on-board)**, **regional AtoN-monitoring (DAC 235/250)**, and **IMO DAC=1 ASM (Circ.289: met/hydro, area-notice, route, tidal, …)**, and **SART/MOB/EPIRB-AIS distress tagging**; **own-ship AIVDO Type-1 emit** (periodic from the station receiver-pos) and an **output filter** (type/MMSI keep-drop + per-MMSI rate downsample + content dedup); **weak-signal coherent demod (16-state GMSK MLSE + SIC, +11–12 dB)** | pyais-exact field vectors; off-air benchmark **87 messages vs AIS-catcher's 80 (default) and 87 (model 2), zero false decodes**, CI-fenced |
| Mode S / ADS-B | `adsb` | 1090 MHz | **CPR positions** (airborne + surface via `--receiver-pos`, speed-gated, **graduated position trust** — global / NIC-contained / receiver-referenced), velocity, squawk, altitude replies, **Comm-B/BDS registers** (callsign, capability 1,0/1,7, **ACAS RA 3,0**, selected-altitude 4,0, track/turn 5,0, heading/speed 6,0, **MRAR/hazard met 4,4/4,5** — pyModeS field-exact), **target state 6,2 + operational status 6,5** (ADS-B version, NACp/SIL/NIC-supp/GVA), emergency/priority status, **DF18 TIS-B/ADS-R source tagging**, single-bit CRC repair, two-sighting phantom rejection, per-aircraft tracking, Mode A/C decode kernel, **SBS + Beast outputs** (Beast carries a monotonic sample-clock 12 MHz MLAT counter, not the wall clock); any rate ≥ 2 MS/s incl. **native 2.4 MS/s** | **185 unique frames vs readsb's 171** and 173 vs dump1090-fa's 162 on the dump1090 test capture, at readsb's CPU on quiet RF (see [Benchmarks](#benchmarks)); field-exact vs pyModeS |

| Airband voice (AM / NFM) | `airband` | 118–137 MHz (any VHF/UHF AM or NFM voice) | **Many voice channels from one capture** (8.33 and 25 kHz spacing), auto (noise-floor tracking) / manual / off squelch with hang time, AGC, AFC, CTCSS, notch; **mix and scan streams** (priority, hold, lockout, pin); **recordings** (WAV or Opus, per transmission or continuous), UDP PCM, **Icecast**, a **listen-in-the-browser dashboard page**, Prometheus metrics, and **feeding the Airframes ATC network** (`xng atc login`), **transcripts** (local Parakeet/Moonshine via sherpa-onnx, local whisper.cpp, or a Whisper server) — see [AIRBAND.md](docs/notes/AIRBAND.md) | **Real off-air, CI-gated** (London recording: 23 of 23 calls, RTLSDR-Airband 7.0.1 finds 11); synthetic AM/NFM IQ end to end; ATC feed verified against aggregator-atc |

### Newer modes (wired to `--mode`; demod maturity varies)

These are full runtime `--mode`s (IQ demod + decode + outputs, selectable on the
CLI/TUI, scannable, on the dashboard). Their **decode cores** are oracle/spec
anchored; **demod** validation ranges from live off-air to synthetic depending
on what real IQ exists. UAT plots as aircraft (and merges with 1090 ADS-B by
ICAO); radiosonde/ADS-L/SARSAT/DSC positions plot as map beacons.

| Mode | `--mode` | Decodes | Demod validation | Notes |
|---|---|---|---|---|
| UAT 978 MHz (DO-282B) | `uat` | ADS-B downlink (state vector) + FIS-B uplink (text products, **NEXRAD blocks, NOTAM/TFR, AIRMET, SIGMET and SUA records with their shapes**), soft-decision RS-FEC with erasures | **about 4 dB more sensitive than dump978-fa** on real frames re-modulated with noise (generated signal, no antenna recording yet); NEXRAD checked against dump978's legacy extractor; dump978 vectors | [UAT.md](docs/notes/UAT.md) |
| Radiosondes (RS41, DFM-06/09/17, M10, M20, iMet-4, iMet-54, LMS6, MRZ-H1, MTS01, Meisei iMS-100/RS-11G, LMS6-1680) | `sonde` | RS41: de-whiten + RS(255,231) + STATUS/PTU/GPS; DFM: Manchester + Hamming [8,4] + CFG/GPS packets; M10/M20: differential Manchester + checksum; iMet-4: Bell 202 AFSK + CRC-16; iMet-54: UART NRZ + interleaved Hamming [8,4] + CRC-32; LMS6: K=7 Viterbi + RS(255,223) + CRC-16; MRZ-H1: Manchester + CRC-16 with repeat combining; MTS01: NRZ text frames + CRC-16; Meisei: biphase-S + BCH (46,34); LMS6-1680: wide FSK UART + CRC-16 | **real off-air, CI-gated** (RS41 119/119 vs rs1729 `rs41mod`; DFM-09 94 reports; M10 and M20 120/120; iMet-4 119/119; iMet-54 242/242; LMS6 120/120; MRZ-H1 30/30; MTS01 53/54; RS-11G 981 vs auto_rx 584, iMS-100 1019 vs 1035; LMS6-1680 122/122; weak-signal sweep per type in SONDE.md) | [SONDE.md](docs/notes/SONDE.md) |
| NAVTEX (CCIR 476) | `navtex` | 4-of-7 + FEC-B time diversity + ZCZC framing | **real off-air, CI-gated** (decodes a real USCG message) | [NAVTEX.md](docs/notes/NAVTEX.md) |
| COSPAS-SARSAT 406 | `sarsat` | first-gen (C/S T.001, BCH) and second-gen (T.018 DSSS, BCH(250,202)) beacons; ELT/EPIRB/PLB ID + position | AMSA compliance kit 114/114; real EPIRB + 2 real SGB bursts decode (bench-gated) | [SARSAT.md](docs/notes/SARSAT.md) |
| DSC (GMDSS, ITU-R M.493) | `dsc` | MF/HF (100 Bd FSK) and VHF channel 70 (1200 Bd AFSK on FM); distress, relays, acknowledgements, all-ships/individual/group/area, DX/RX diversity + ECC | oracle vectors; 5 real off-air VHF calls decode (bench-gated); MF/HF demod synthetic | [DSC.md](docs/notes/DSC.md) |
| ADS-L (EASA SRD860, Issue 1 + 2) | `ads-l` | M-band (868.2/868.4), O-band LDR + HDR (869.525); Traffic, Status, Traffic Uplink, OGN diagnostics; CRC-24 or Reed-Solomon + XXTEA, soft-decision demod with bit repair | independent Python-generated packet + IQ corpus, CI sensitivity floors; no off-air IQ exists yet | [ADSL.md](docs/notes/ADSL.md) |
| DJI DroneID (OcuSync, Wi-Fi element) | `dji-droneid` | OFDM burst search (Zadoff-Chu), QPSK, soft LTE turbo decode; drone + pilot telemetry | **real off-air** DroneSecurity captures 14/14 vs 8/14 for the DroneSecurity receiver; still 10/10 with noise at −8 dB where the reference stops near +10 dB | [DRONEID.md](docs/notes/DRONEID.md) |
| Drone Remote ID over Wi-Fi (ASTM F3411 / EN 4709-002 beacon, French beacon) | `rid-wifi` | beacon vendor element → Open Drone ID messages; pcap/pcapng, monitor-mode interface (`xng wifi`), or SDR IQ via an 802.11b DSSS 1/2 Mb/s receiver | sample captures match Wireshark frame for frame; SDR demod synthetic (no public IQ) | [RID-WIFI.md](docs/notes/RID-WIFI.md) |
| Drone Remote ID over Bluetooth (ASTM F3411 / EN 4709-002) | `rid-bt` | Open Drone ID service data in Bluetooth 4 legacy and Bluetooth 5 long range advertisements, from sniffer and host captures (pcap, pcapng, btsnoop; file, pipe or stdin), and Bluetooth 4 legacy from SDR IQ on an advertising channel; CRC-24, cross-channel duplicate folding, loss from the message counter | **real capture, CI-gated** (public long range sample: 244/244 frames, accept/reject and message counts equal `opendroneid-core-c`); Bluetooth 4, host traces and the IQ path synthetic | [RID_BT.md](docs/notes/RID_BT.md) |
| ATCS (rail, AAR S-5800) | `atcs` | 4800 bd FSK, RS(16,12) FEC, frame + datagram headers, addresses and railroads, code line controls and indications with bit changes, 362 message names, fields of health, location and radio messages | real recordings decode (CRC-checked) | [ATCS.md](docs/notes/ATCS.md) |
| ITC (rail PTC, 220 MHz) | `itc` | pi/4-DQPSK bursts at 16 and 32 kbit/s, tail-biting convolutional header, RS(16,12) with erasures, CRC; wayside status with switch and signal fields (per-unit file or marked guess) and change detection, base beacons (position, channels), time, slot control with the remotes served, unicast fragments joined into messages (names, envelope, CRC); dashboard rail tab | two real recordings: 15 messages (CRC-checked, half rate) vs 10 for itcmon's receiver and 6 for OpenITC on a weak 3 s clip; 102 full rate base packets on a clean 22 s clip, where both references decode the same 102, and with noise added xng holds about 6 dB longer than itcmon and 7 dB longer than OpenITC; beacons and unicast are tested on generated data only | [ITC.md](docs/notes/ITC.md) |
| APRS / AX.25 | `aprs` | AFSK1200 (Bell 202) + AX.25 UI (callsign/SSID/digis, FCS) + APRS position/**Mic-E**/weather/message/status/object/item/bulletin/query/**telemetry (data + PARM/UNIT/EQNS/BITS definitions)** (uncompressed + Base-91 compressed course/speed/alt, PHG/DFS); **all-region 2m channel cluster** (NA 144.39 / EU 144.80 / AU / JP / … / **ISS 145.825**) in one window; **space-reception tagging + satellite ID** (digipeater callsign + TLE/overhead correlation with `receiver-pos`) | AX.25 2.2 + APRS 1.0.1 spec vectors; **real audio**: WA8LMF TNC test CD 1038 / 1026 packets on tracks 1 / 2 (Dire Wolf 1.7 at its best settings 1035 / 1020, multimon-ng 958 / 533) | [APRS.md](docs/notes/APRS.md) |
| FT8 / FT4 (amateur HF weak-signal) | `ft8`, `ft4` | every 77-bit message type (standard, compound and hashed callsigns, contest and DXpedition forms, telemetry, free text), (174,91) LDPC by belief propagation and ordered statistics, signal subtraction, replies expected from stations just heard; receiver audio (WAV) or SDR IQ with the dial frequency as the channel | **real recordings**: FT8 4374 messages in 158 periods vs 4110 for WSJT-X `jt9 -d 3` at half its CPU and a fifth of its memory (each period alone, memory off on both sides: 4119 vs 3838); FT4 197 vs 187 in 40 periods at three quarters of its CPU; no live radio test yet | [FT8.md](docs/notes/FT8.md) |
| WSPR (amateur HF beacons) | `wspr` | WSPR-2: callsign, grid, power (plain, compound and hashed forms), Fano sequential decoding from both ends of the message, soft bits that discount interference, drift and frequency tracking, signal subtraction, repeats found from memory of earlier periods | **real recordings**: 1462 spots in 102 periods vs 1083 for WSJT-X `wsprd`, 1230 at its deepest setting, at about 80% of wsprd's default CPU (each period alone, memory off on both sides: 1234 vs 1163); no live radio test yet | [WSPR.md](docs/notes/WSPR.md) |
| POCSAG paging | `pocsag` | 2-FSK 512/1200/2400 Bd (all at once) + BCH(31,21) with soft repair + numeric/alpha/tone | ITU-R M.584-2 spec codewords **and real recordings** (multimon-ng's 512/1200/2400 samples: same messages multimon-ng's tests expect) | [POCSAG.md](docs/notes/POCSAG.md) |
| FLEX paging | `flex` | **auto rate-detect** 1600 (2-FSK) / 3200 / 6400 (4-FSK) from the Sync-1 A-code + FIW/BIW + BCH(31,21) + alpha/numeric/tone, split pages joined, group messages | FLEX-spec words + synthetic AWGN-BER **and real off-air** (6400 4-level US paging capture: detects 6400, recovers real alpha pages; multimon-ng's 1600 P2000 recording: 34 pages, split pages joined, group calls with their members) | [FLEX.md](docs/notes/FLEX.md) |
| EOT/HOT (rail telemetry) | `eot` | 1200 bit/s AFSK (1200/1800 Hz) over FM + AAR S-5701 telemetry (brake-pipe pressure, motion, marker light, BCH with 2-bit repair) and HOT commands (unit ID, emergency/status) | documented frame layout **and a real recording** (PyEOT's sample: 3/3 packets, BCH-clean) | [EOT.md](docs/notes/EOT.md) |
| VDES ASM | `vdes` | GMSK 9600 + ASM transport (AIS Msg 6/8 header, source/dest MMSI + DAC/FID) + **7 spec-cited application payloads** (DAC=1 FID 11/16/17/18/31 met-hydro/POB/VTS/clearance/weather, DAC=200 FID 10/55 Inland static-voyage/persons), raw fallback otherwise | DAC=200 vs **pyais** + gpsd field tables; demod synthetic AWGN-BER (sparse public spec) | [VDES.md](docs/notes/VDES.md) |
| FANET (paragliders, UAVs, weather stations) | `fanet` | Native LoRa receiver (SF7, 250 kHz at 868.2 MHz, 500 kHz at 920.8 MHz, sync 0xF1) + all eleven FANET frame types: tracking with aircraft type (incl. UAV), ground tracking with distress states, names, messages, weather, landmarks, thermals, hardware info | 175-frame corpus from an independent encoder, sent over synthetic IQ in both zones; 100 % of frames at -5 dB SNR, 88 % at the SX1276's -7.5 dB limit (no real-RF capture yet) | [FANET.md](docs/notes/FANET.md) |
| Meshtastic / MeshCore (LoRa mesh) | `meshtastic`, `meshcore` | Native LoRa receiver (SF7–12, 62.5–500 kHz, CR 4/5–4/8, LDRO, several SFs at once) + Meshtastic header/AES-CTR/protobuf (text, position, nodeinfo, telemetry, routing, traceroute, neighbor info, waypoints, map reports) + MeshCore packets (adverts with Ed25519 check, group text on Public and hashtag channels, path/ack/trace); default public keys only, `--meshtastic-key`/`--meshcore-channel` add your own | LoRa coding checked against gr-lora_sdr tables; LongFast hash 8, US LongFast 906.875 MHz and MeshCore Public hash 0x11 match published values; synthetic IQ down to −12 dB SNR; LoRa receiver checked on real RF (EPFL LoRaIQ slice, 14 of 14 frames, payloads match), no off-air mesh traffic yet | [MESH.md](docs/notes/MESH.md) |
| Bluetooth 5 extended advertising and long range | `ble5` | LE Coded PHY (S=2, S=8), LE 1M and LE 2M extended advertising on every LE channel in the capture: `ADV_EXT_IND`, `AUX_ADV_IND`, chained data reassembly, periodic-sync info; **Remote ID over Bluetooth 5 long range** decoded into drone tracks; `xng ble-sniff` takes the same from an nRF52840 or TI sniffer's pcap, live or saved | parsing and CRC field-exact vs **tshark** on a 400-packet corpus; **real nRF Sniffer capture of long-range Remote ID decodes** via `xng ble-sniff`; demod synthetic (S=8 decodes at -1 dB Es/N0; no real IQ yet) | [BLE5.md](docs/notes/BLE5.md) |
| DME / TACAN (receive only) | `dme` | X/Y pulse pairs on 962–1213 MHz (matched filter, both pulses' energy in one decision), pair rate, **1350 pp/s Morse ident**, TACAN reference bursts, all 252 channels with the VOR/ILS pairing | **real off-air, CI-gated** (Colmenar CNR VOR-DME, Estévez's CC BY recording: ident CNR, pair rate within 0.1 % of an independent count; real-pulse sensitivity within 2 points of synthetic); **beats gr-dme and OnAir**: 97 % of pairs at 8 dB (gr-dme 46 %, OnAir 0 %), ident down to 3 dB (OnAir never read it), 5.3× less CPU than gr-dme | [DME.md](docs/notes/DME.md) |
| Drone RF fingerprinting | `drone-rf` | Names drones and controllers from how they transmit, with no payload read (works on encrypted links): burst finding over the whole capture, per-burst chirp rate / FSK symbol rate / OFDM symbol time, hop period and raster, then link family (ExpressLRS, DJI OcuSync, FlySky, FrSky, ...) and make/model against 45 built-in profiles for 37 devices; user profiles via `XNG_DRONERF_PROFILES` | **real off-air** (RFUAV, 37 devices at 100 MS/s): 42 of 45 held-out and 42 of 45 validation recordings identified (42 of 45 with white noise as strong as the recording, 29 at 10 dB more); same recording session as enrolment; three real bursts as CI fixtures | [DRONERF.md](docs/notes/DRONERF.md) |
| Encrypted drone links (receive only) | `drone-link` | Finds drone control and video links **without decoding them**, over the whole capture: DJI OcuSync-type OFDM (by its 15 kHz subcarrier spacing), ExpressLRS at every packet rate (airtime + packet clock), Crossfire, FrSky, FlySky, Spektrum, unknown hoppers and other OFDM video; Wi-Fi and Bluetooth are handed to the beacon and advertising decoders, which name drones among them by Remote ID or maker; shown in the dashboard's Drones list | synthetic, plus one public off-air set (DJI Lightbridge, OcuSync, 5 MHz Wi-Fi and Yuneec links in a chamber: 15 of 19 recordings named by the link rules, the other 4 by the hand-off); corpus benchmark in `bench/dronelink` | [DRONELINK.md](docs/notes/DRONELINK.md) |
| VOR / ILS (localizer, glideslope) | `vor`, `ils` | Coherent AM (PLL per carrier), VOR radial by maximum-likelihood reference phase, subcarrier frequency search, localizer/glideslope DDM and SDM (two-frequency systems per carrier), Morse ident with repetition folding, station status (normal / no ident / test), calibrated C/N0 | Real VOR (KLO, ARL) and localizer signals from voracious' off-air recordings, CI-gated (radials within 1° of voracious, idents, DDM within 0.001), plus a real one-minute VOR IQ; synthetic Annex 10 IQ benchmarked against vortrack, voracious and dumpils (no raw IQ of a known VOR or ILS yet) | [NAVAID.md](docs/notes/NAVAID.md) |
| Analog FPV detection | `fpv` | Finds analog FPV video transmitters on 5.8 GHz (bands A/B/E/F/R and the low and extended bands) and 1.2/1.3 GHz: wide carriers in an averaged spectrum, **line sync confirmed from the FM discriminator** (PAL 15625 Hz / NTSC 15734 Hz), channel naming, detect/status/lost tracking, **band scanning by retuning the radio**; shown in the dashboard's Drones tab and a band-scanner strip | synthetic scenes + one public off-air NTSC clip (detected as E7); against models of the power-only rule other scanners document: finds video 3 dB weaker and reports none of the Wi-Fi, OFDM and bare-carrier scenes they flag | [FPV.md](docs/notes/FPV.md) |
| Bluetooth LE / Classic | `ble`, `bt-classic` | BLE advertising on the LE 1M PHY (all legacy PDUs, advertising data, vendor and drone hints) + Bluetooth Classic access-code search for any piconet, header/UAP recovery, FHS and EIR | **real off-air BLE, CI-gated**; parsing matches tshark, Classic encoding read back by libbtbb; Classic demod synthetic (no public IQ) | [BLUETOOTH.md](docs/notes/BLUETOOTH.md) |
| Analog video (FPV drone video) | `analog-video` | PAL / NTSC composite on FM (or AM) carriers: sync found by folding at the line rate, line and field lock, system / interlace / color / deviation / S/N reports, **color picture live on the dashboard** (`/video`, MJPEG), recovery from dropped samples | **real off-air** NTSC drone capture (5925 MHz) in color + synthetic PAL/NTSC; **ahead of the reshape method the public decoders use at every noise level** (6 dB CNR: 16.5 vs 12.6 dB PSNR), holds lock to 3 dB CNR | [ANALOG_VIDEO.md](docs/notes/ANALOG_VIDEO.md) |
| Time stations (HF and LF) | `time` | WWV/WWVH 100 Hz BCD, CHU AFSK, WWVB, DCF77, MSF, JJY (40/60 kHz) time codes; BPM and RWM minute marks; reception SNR, and a clock check of the receiver against the station with path delay (`--receiver-pos`) | **real off-air** (KiwiSDR captures: DCF77, MSF, WWVB, JJY, RWM, BPM, WWV decode) + synthetic per-station tests | [TIME.md](docs/notes/TIME.md) |

All multi-channel modes decode any number of channels from one capture.
Wrapped external decoders (`xng extern`) remain available as a
second-class path — they get every xng output and the application layer.

## Supported hardware

| Device | `--sdr` | Backend | Notes |
|---|---|---|---|
| RTL-SDR | `driver=rtlsdr` | SoapySDR, or **native** (librtlsdr, `--features rtlsdr`) | The budget workhorse for VHF (ACARS, VDL2, AIS) and — with an L-band antenna + LNA — Aero, STD-C, Iridium, ADS-B. The native backend needs no SoapyRTLSDR module: `serial=…` (or `rtl=N`) selects a dongle, `--gain` snaps to the tuner's nearest step (`gain.TUNER=` does the same), `ppm=` takes fractions (whole ppm go to the dongle, the rest to the tuning), `bias=1` powers an LNA, and SoapyRTLSDR's `set.direct_samp=1\|2` (HF direct sampling), `set.offset_tune`, `set.digital_agc` and `set.iq_swap` keep their meaning; `backend=soapy` keeps SoapySDR. Not yet tried on a dongle. **RTL-SDR Blog V4 / V4L:** recognized on either path; they need librtlsdr 2.0 or later (see [RTL-SDR Blog V4 and V4L](#rtl-sdr-blog-v4-and-v4l)) |
| Airspy R2 / Mini | `driver=airspy` | **native** (libairspy, `--features airspy`) | 24 MHz–1.75 GHz, 12-bit; `serial=…` (hex) selects a unit, `bias=1` powers an LNA, `ppm=` corrects the tuning for the radio's clock error. Validated live (Mini: off-air ACARS at 6 MS/s; R2: full-band Iridium at 10 MS/s). The Mini lists only 3 and 6 MS/s but also runs at 10: ask for it with `--sample-rate 10000000` (`sample-rate = 10000000` in a station file). xng never picks 10 by itself. Decoding at that rate is not yet tried on a Mini |
| Airspy HF+ / Discovery | `driver=airspyhf` | **native** (libairspyhf, `--features airspyhf`) | The classic HFDL receiver; 768 kS/s divides cleanly into every xng HF/VHF channel rate |
| SDRplay RSP1, RSP1A, RSP1B, RSP2/RSP2pro, RSPduo, RSPdx, RSPdx-R2 | `driver=sdrplay` | **native** (SDRplay's API, `--features sdrplay`) or SoapySDR (SoapySDRPlay3) | Needs SDRplay's API and its service (see below). Gain: AGC, or `gain.IFGR=20..59` (IF gain *reduction*) and `gain.RFGR=0..9` (LNA state; 27 on the RSPdx). Auto-tune runs 6 MS/s, where the IF filter is 6 MHz wide (below 5 MS/s it is 1.5 MHz). `antenna=Antenna B` on the RSP2/RSPdx, `bias=1`, `set.rfnotch_ctrl=true`. The native backend needs no SoapySDRPlay3 module, takes the same device strings, samples at any rate from 62.5 kS/s to 10.66 MS/s, and warns when samples are lost or the ADC overloads; it opens one tuner of an RSPduo (`antenna=Tuner 2 50 ohm` for the second), and `mode=DT`/`MA`/`SL` or `backend=soapy` keep SoapySDR. Not yet tried on a radio (see below) |
| HackRF One / HackRF Pro | `driver=hackrf` | **native** (libhackrf, `--features hackrf`) or SoapySDR | No AGC: without a gain xng sets `AMP`/`LNA`/`VGA` per mode (L-band: 14/40/20 dB, amplifier off when `bias=1` powers an active antenna; elsewhere 0/32/20); set your own with `gain.AMP=0\|14,gain.LNA=0..40,gain.VGA=0..62`. Auto-tune runs 8 MS/s or more (10 for Iridium, which then covers most of the band): lower rates alias. The baseband filter follows the rate unless `bandwidth=` is given. The native backend also takes `ppm=` (corrects tuning and rate) and warns when the firmware or xng drops samples; `backend=soapy` keeps SoapySDR |
| RX-888 mkII | `driver=rx888` | **native** (pure Rust USB, built in) | HF input, 0-64 MHz, 16-bit: the ADC samples the whole band (64 MS/s by default) and xng does the tuning, so one radio can hold every HF band at once (`-r 32M -c 16M` is 0-32 MHz) or any slice of it. xng uploads its firmware at each power-up. `gain.ATT=0..31.5` (attenuator, dB) and `gain.VGA=-25..34` (amplifier, dB), `bias=1`, `ppm=`, `set.adc_rate=128M` (nothing folds below 64 MHz, at twice the USB and CPU load). Written from the protocol documentation: **not yet tried on a radio**. The VHF tuner input is not supported; `backend=soapy` uses SoapySDDC |
| LimeSDR-USB, LimeSDR Mini (v1 and 2.0), LimeNET-Micro, LimeSDR-PCIe / QPCIe, and with LimeSuiteNG the LimeSDR XTRX | `driver=lime` | **native** (LimeSuite, `--features limesdr`; or LimeSuiteNG, `--features limesdr-ng`, which adds the XTRX) or SoapySDR (SoapyLMS7) | No AGC: `--gain` is one overall gain, 0–73 dB (50 when none is given), which LimeSuite spreads over the LNA, TIA and PGA. `antenna=LNAH\|LNAL\|LNAW` names the receive port: a LimeSDR-USB has one connector per port and starts on `LNAL`; a Mini switches by frequency by itself. `bandwidth=` sets the analog filter (the sample rate when not given), `ppm=` corrects the clock, `channel=1` takes the second receiver of a LimeSDR-USB, `calibrate=0` skips the calibration at start. Lost samples are counted exactly from the hardware sample counter. **Not yet run on a radio** |
| bladeRF x40 / x115, bladeRF 2.0 micro | `driver=bladerf` | **native** (libbladeRF, `--features bladerf`) or SoapySDR | `serial=…` selects a unit. Automatic gain without `--gain`; a gain in dB is clamped to the board's range. The analog filter follows the rate unless `bandwidth=` is given; `bias=1` powers an LNA on the 2.0 micro; `ppm=` corrects the tuning. Counts lost samples exactly, from the FPGA's sample counter. Not yet run on a real board |
| ADALM-Pluto (PlutoSDR) | `driver=plutosdr` | **native** (libiio, `--features pluto`) or SoapySDR | Finds a Pluto on USB by itself; `uri=usb:1.2.5`, `uri=ip:192.168.2.1` or `hostname=…` chooses one (a networked Pluto needs its address). 260.417 kS/s to 61.44 MS/s (USB 2 limits what arrives without loss to a few MS/s); rates below 2.083 MS/s use the FPGA's divide-by-8. Slow-attack AGC without `--gain`; `ppm=` corrects the tuning. Counts the FPGA's overflows. Checked against Analog Devices' emulator, not yet on a real Pluto |
| USRP (B200/B210 and minis, N2xx, X3xx, E3xx, …) | `driver=uhd` | **native** (UHD, `--features usrp`) or SoapySDR | The rest of the string goes to UHD as device arguments (`type=b200`, `serial=…`, `addr=…`, `master_clock_rate=…`). `antenna=RX2`, `gain.PGA=…`, `bandwidth=`, `set.clock_source=external\|gpsdo`, `set.subdev=A:0`, `ppm=`. AGC without `--gain` on the AD936x radios (B2xx, E3xx), else 60 % of the gain range. A rate the radio cannot do exactly is refused with the nearest one it offers. Counts UHD's overflows. Not yet run on a real USRP |
| RigExpert Fobos SDR | `driver=fobos` | **native** (libfobos, included in the release packages) or SoapySDR | 50 MHz–6.9 GHz, 14-bit, at 8, 10, 12.5, 16, 20, 25, 32, 40, 50 or 80 MS/s (auto-tune picks the lowest that fits the mode). No AGC: without a gain xng sets LNA 33 dB, VGA 20 dB; set your own with `gain.LNA=0\|17\|33,gain.VGA=0..62` (2 dB steps), or one overall `--gain`, which fills the LNA first. `serial=…` (or its last digits) selects a unit, `ppm=` corrects the tuning, `set.clock=external` takes the 10 MHz reference input. **HF:** `antenna=HF1` or `antenna=HF2` takes an HF input (0.1–25 MHz, fixed gain): the ADC samples it directly at 50 MS/s and xng converts it down to a 0.25, 0.4, 0.5, 1, 1.25, 2 or 2.5 MS/s capture anywhere in that range (about half of one desktop core), e.g. `--sdr driver=fobos,antenna=HF1 --mode hfdl`. Written against libfobos 2.4.1 and its sources, **not yet run on a radio**; which connector is HF1 and which HF2 follows the library's I/Q order and is the first thing to check |
| Anything else | per its Soapy module | SoapySDR | Any other radio with a SoapySDR module |

`bias=1` / `bias=0` switches the antenna bias tee on the native Airspy R2 /
Mini, HackRF, SDRplay and RTL-SDR backends (the HF+ has none) and on SoapySDR HackRF, SDRplay, RTL-SDR and Airspy radios.
`bandwidth=8M` sets a SoapySDR radio's analog filter.

The RX-888 keeps no firmware of its own: each time it is plugged in, xng
uploads the firmware it carries (ExtIO_sddc's `SDDC_FX3.img`, under its own
licences: see `crates/xng-sdr/firmware/`). Another build can be named with
`set.firmware=PATH` or `XNG_RX888_FIRMWARE`. On Linux the user running xng
needs access to USB devices `04b4:00f3` (before the upload) and `04b4:00f1`
(after), for example with a udev rule:

```
SUBSYSTEM=="usb", ATTRS{idVendor}=="04b4", ATTRS{idProduct}=="00f[13]", MODE="0666"
```

On Windows the radio needs the WinUSB driver (Zadig) in both states. It must
be on a USB 3 port. To see how much of one CPU core the sample conversion
takes on your computer: `cargo run --release -p xng-sdr --features rx888 --example rx888_ddc_bench`.

`--gain` is in dB everywhere, and omitting it selects hardware AGC. The
native Airspy backends map dB onto the actual hardware controls
(R2/Mini: a step of the 22-step linearity table, `round(dB / 45 × 21)`;
HF+: attenuator/preamp, bigger = more gain). With a native backend
compiled in, its driver name routes to it automatically; add
`backend=soapy` to force SoapySDR instead. IQ-file input (`xng decode`)
needs no hardware or SDR libraries at all.

The Airspy R2/Mini gain can also be set on the device string, and then
`--gain` is ignored (with a warning). libairspy has two tables that split
one overall gain between the tuner's LNA, mixer and VGA: *linearity*
keeps the front end lower, for strong signals nearby, and *sensitivity*
raises it, for weak ones. Or set the stages yourself:

| Key | Range | Sets |
|---|---|---|
| `linearity=N` | 0–21 | a step of the linearity table (what `--gain` picks) |
| `sensitivity=N` | 0–21 | a step of the sensitivity table |
| `lna=N,mixer=N,vga=N` | 0–14, 0–15, 0–15 | each stage directly, AGC off; all three together |

For example `--sdr driver=airspy,sensitivity=18`. The gain in use is logged
at start.

## Benchmarks

Decode counts on shared recordings, against the strongest open decoder
for each mode ([methodology, history, and every falsified
hypothesis](docs/notes/BENCHMARKS.md); fenced in CI by
[`bench/run.sh`](bench/) where the capture can be vendored):

| Mode | Reference decoder | Reference | xng | |
|---|---|---:|---:|---|
| Iridium (IDA) † | gr-iridium | 573 | **758** | **132 %** |
| VDL Mode 2 | dumpvdl2 | 41 | **44** | **107 %** |
| VDL Mode 2 (second capture) | dumpvdl2 2.6.0 | 12 | **13** | **108 %** |
| VHF ACARS | acarsdec 3.7 | 18 | **18** | 100 % (13 vs 7 with noise raised to 2 dB C/N) |
| HFDL, 21931 kHz | dumphfdl 1.7.0 | 37 | **38** | **103 %** (198 vs 184 over the noise sweep) |
| HFDL, 6661 kHz | dumphfdl 1.7.0 | 18 | **19** | **106 %** |
| Inmarsat Aero 600 bps | JAERO | 30 | **36** | **120 %** |
| Inmarsat Aero 10.5 kbps | JAERO | 366 | **372** | **102 %** (220 vs 0 at σ 2500 noise) |
| Mode S @2.4 MS/s | readsb | 171 | **185** | **108 %** |
| Mode S @2 MS/s | dump1090-fa | 162 | **173** | **107 %** |
| AIS | AIS-catcher v0.71 (default / model 2) | 80 / 87 | **87** | **109 %** / 100 %, in 1.18 s of CPU vs 2.04 s / 1.96 s |
| Radiosonde (RS41) | rs1729 `rs41mod` | 119 | **119** | 100 % |
| APRS, WA8LMF test CD track 1 / 2 | Dire Wolf 1.7 (`-P A+ -F 3`) | 1035 / 1020 | **1038** / **1026** | **100.3 %** / **100.6 %** |
| Airband voice (calls found) | RTLSDR-Airband 7.0.1 | 11 of 23 | **23 of 23** | |
| DJI DroneID (bursts) | DroneSecurity receiver | 8 of 14 | **14 of 14** | |

On weak signals, RS41 frames decode down to 6.5 dB Eb/N0 at 50% frame loss
against 9.1 dB for radiosonde_auto_rx on the same noisy files
([weak-signal benchmark](docs/notes/BENCHMARKS.md#weak-signal-rs41)), and
M10, M20, DFM-09, LMS6, MTS01, iMet-4, iMet-54 and MRZ each need less
signal than auto_rx too
([table](docs/notes/BENCHMARKS.md#radiosondes-other-types-vs-radiosonde_auto_rx)).

CI-gated fixtures also cover NAVTEX (a real USCG message), SARSAT (a real
EPIRB and two second-generation bursts), VHF DSC (5 of 5 real calls),
POCSAG, FLEX and EOT recordings, DME, VOR and ILS recordings, BLE, Remote
ID over Wi-Fi and the false-positive ceilings; UAT is gated on real frames
re-modulated with noise (no antenna recording of it is public), where it
holds about 4 dB more than dump978-fa. The
drone modes' results and what is still unverified for each are in the
[benchmark notes](docs/notes/BENCHMARKS.md#drone-and-short-range-modes).

**†** CRC-OK IDA frames over a shared 300 s off-air capture (Airspy R2,
1622 MHz, 10 MS/s). That capture is 11 GB — too large to vendor in CI,
so unlike the rows above it is not count-gated; the Iridium demod core is
fenced instead by bit-exact and field-exact oracle tests. xng decodes
**758** CRC-OK IDA frames to gr-iridium's **573** on that capture (total
IDA 1577 vs 1214), and even its **587 distinct-content** frames exceed
gr-iridium's raw 573 — the gap was weak-burst frame *production*, closed
by porting gr's peak-relative end-of-frame rule (xng had been truncating
weak frames on the first faded symbol). See [Iridium notes](docs/notes/IRIDIUM.md).

Where xng is still behind: ADS-B on saturated traffic costs about 5x
readsb's CPU (0.8 s vs 0.15 s for 3.6 s of a dense capture; quiet RF is
level at 0.24 s vs 0.26 s for 20 s), and about 6 readsb frames on the
dump1090 test file are still missed. Several comparisons rest on one
short recording, and the Aero, SARSAT and DSC rivals' numbers for some
rows are their published ones, not reruns; the notes say which. Decode
speed is in the [CPU section](docs/notes/BENCHMARKS.md#decode-cpu--realtime-apple-m-series-benchcpush):
every mode runs real-time on Pi-class hardware via `--demod-effort`.

## Installing

Grab a [release](https://github.com/airframesio/xng/releases/latest) —
tarballs for Linux x86_64/arm64/armhf and macOS Apple Silicon and Intel,
zips for Windows x86_64 and ARM64, `.deb`
packages for Debian/Ubuntu/Raspberry Pi OS (which declare the runtime
libraries), and `SHA256SUMS`. The Linux builds run on Ubuntu 22.04+, Debian
12+ and Pi OS Bookworm; armhf is for 32-bit Pi OS on a Pi 2 or newer (no
local speech-to-text there: use `--whisper-url`). The binaries need
`libsoapysdr` at runtime (plus `libairspy`/`libairspyhf` for native Airspy, `libhackrf` for native HackRF):

```bash
sudo apt install ./xng-0.48.0-arm64.deb    # pulls runtime deps (armhf: -armhf.deb)
# or
tar xzf xng-v0.48.0-x86_64-unknown-linux-gnu.tar.gz && sudo cp xng-v0.48.0-x86_64-unknown-linux-gnu/xng /usr/local/bin/
```

On Windows, unzip the `x86_64-pc-windows-msvc` release. To use a radio,
install [PothosSDR](https://downloads.myriadrf.org/builds/PothosSDR/), which
provides SoapySDR and its RTL-SDR, Airspy, HackRF and SDRplay modules; xng
finds it on `PATH`, in its default install folder, or under
`SOAPY_SDR_ROOT`. An RTL-SDR also needs the WinUSB driver (Zadig). Without
PothosSDR, `xng.exe` still runs, decodes IQ recordings and receives with a
Fobos SDR.

On Windows on ARM, the `aarch64-pc-windows-msvc` zip runs natively and
decodes IQ recordings with nothing else installed. PothosSDR is x64 only, so
for radios (RTL-SDR, Airspy, HackRF, SDRplay) install an ARM64 build of
SoapySDR and its modules, or try the x86_64 zip with PothosSDR, which
Windows 11 runs under its x64 emulation.

Docker builds include native Airspy HF+ support on amd64, arm64 and armv7.
Use `driver=airspyhf,serial=0123456789ABCDEF` with your own hexadecimal
serial. Omit the USB label prefix and leave off `backend=soapy`, since
the image's Soapy modules do not include HF+.

Multi-arch Docker images (amd64/arm64/armv7) are published per tag:

```bash
docker run --rm ghcr.io/airframesio/xng:latest --version
```

SDRplay radios in Docker: SDRplay's API is proprietary, so the image does
not contain it. Set `XNG_SDRPLAY_LICENSE=accept` once you have read and
accepted [SDRplay's license](https://www.sdrplay.com/api/); the container
then downloads the API from sdrplay.com into `/var/cache/xng` (once),
starts its service and opens RSPs as `driver=sdrplay`. The container needs
the RSP's USB device (`--device /dev/bus/usb` or `-v /dev/bus/usb:/dev/bus/usb
--device-cgroup-rule 'c 189:* rwm'`).

The amd64 and arm64 images include local airband transcription; downloaded
models are kept in the `/var/cache/xng` volume (`-v xng-models:/var/cache/xng`
keeps them across containers). The armv7 image has no local speech-to-text
engine; use `--whisper-url` there.

## Building

Requirements: a stable [Rust](https://rustup.rs) toolchain, **cmake** (builds the bundled Opus codec used by airband
recordings, Icecast and the ATC feed; `--no-default-features --features soapy`
skips it; the optional `whisper` feature for local airband transcription also
needs **libclang**; the optional `sherpa` feature downloads a prebuilt
sherpa-onnx library at build time), and (for live SDR use) **SoapySDR** with your vendor module.

```bash
# Debian / Ubuntu
sudo apt install cmake libsoapysdr-dev soapysdr-module-all

# macOS
brew install cmake soapysdr

# Windows: install PothosSDR and put its bin folder on PATH, then
#   choco install llvm cmake

# Build (binary at ./target/release/xng)
cargo build --release

# Run the test suite (includes the vendored off-air captures)
cargo test --workspace
```

Airspy, HackRF and LimeSDR owners can skip the SoapySDR shims: native
backends for the R2/Mini (libairspy), the HF+ / Discovery (libairspyhf), the
HackRF One / Pro (libhackrf) and the LimeSDR-USB / Mini (LimeSuite) are built
in with feature flags:

```bash
sudo apt install libairspy-dev libairspyhf-dev libhackrf-dev liblimesuite-dev   # or: brew install airspy airspyhf hackrf limesuite
cargo build --release --features airspy,airspyhf,hackrf,limesdr
```

A LimeSDR XTRX needs the newer LimeSuiteNG, which no distribution packages
yet: build and install it from https://github.com/myriadrf/LimeSuiteNG, then
build xng with `--features limesdr-ng` in place of `limesdr`. That links
LimeSuiteNG's `limesuiteng-legacyapi` library and opens every LimeSDR it
knows, the older boards included.

SDRplay RSPs have a native backend too, behind `--features sdrplay`. It
needs nothing extra to build: SDRplay's API is proprietary, so xng loads it
when an RSP is opened and ships none of it. Install the API from
[sdrplay.com/api](https://www.sdrplay.com/api/) (its service must be
running), then `driver=sdrplay` opens the radio without SoapySDR or the
SoapySDRPlay3 module. `XNG_SDRPLAY_API=/path/to/libsdrplay_api.so.3` names
the library when it is not in a standard place. This backend has been
tested against SDRplay's API library and service and against a simulated
radio, but not yet on an RSP: the release binaries and the Docker image
still open RSPs through SoapySDR.

An RTL-SDR has a native backend as well (librtlsdr), behind
`--features rtlsdr`:

```bash
sudo apt install librtlsdr-dev   # or: brew install librtlsdr
cargo build --release --features rtlsdr
```

The release packages are built without it, so there an RTL-SDR keeps using
SoapySDR.

#### RTL-SDR Blog V4 and V4L

The RTL-SDR Blog V4 (R828D tuner, built-in HF upconverter) and V4L ("V4
Lite", R828S tuner) only work with a librtlsdr that knows them:

| Dongle | Needs | Otherwise |
|--------|-------|-----------|
| V4 | librtlsdr 2.0.0 or later, or [RTL-SDR Blog's driver](https://github.com/rtlsdrblog/rtl-sdr-blog) | every frequency is tuned wrong, so nothing is received |
| V4L | any librtlsdr above 28.8 MHz; 2.0.3 or later (or RTL-SDR Blog's driver) for HF | HF hears nothing |

Debian 13, Ubuntu 24.04 and Homebrew have 2.0 or later. **Debian 12 and
Ubuntu 22.04 ship 0.6.0, which predates both**: install RTL-SDR Blog's driver
there (its README has the steps), or use the Docker image, which carries
librtlsdr 2.0.3.

xng checks this for you. `xng devices` names a V4 or V4L, and when the
library is too old for a V4, xng stops at start with what to install instead
of decoding nothing. It asks the library which clock it runs the tuner from,
so it reads the library actually in use whatever its version says;
`XNG_RTLSDR_V4_CHECK=0` skips the check.

HF on these two needs no direct sampling and no `offset=`: tune the HF
frequency itself (`-c 8.927M`) and the library switches the upconverter in.

#### Several RTL-SDRs

`xng devices` lists each dongle with the `--sdr` value that opens it:

```
3 device(s):
  [0] driver=rtlsdr,serial=00000001 Generic RTL2832U OEM :: 00000001 (soapysdr)
  [1] driver=rtlsdr,serial=00000004 Generic RTL2832U OEM :: 00000004 [RTL-SDR Blog V4] (soapysdr)
  [2] driver=rtlsdr,serial=00000001 Generic RTL2832U OEM :: 00000001 (soapysdr)
```

A dongle is picked by its serial: `--sdr driver=rtlsdr,serial=00000004`.
Most ship with the same one (`00000001`), and then the serial opens only the
first of them. Give each its own once, with rtl-sdr's tool, and replug it:

```bash
rtl_eeprom                      # lists the dongles with their index
rtl_eeprom -d 2 -s 00000003     # dongle 2 becomes serial 00000003
```

A serial that says what the dongle is for (`1090`, `acars`, `ais`) is easier
to keep straight. `xng devices` points out dongles that share a serial.

bladeRF, ADALM-Pluto and USRP have native backends too (libbladeRF, libiio,
UHD), each behind its own feature:

```bash
sudo apt install libbladerf-dev libiio-dev libuhd-dev   # or: brew install libbladerf libiio uhd
cargo build --release --features bladerf,pluto,usrp
```

A USRP also needs UHD's FPGA images (`uhd_images_downloader`). The release
packages are built without these three, so there the radios keep using
SoapySDR; `backend=soapy` forces that in any build.

#### RigExpert Fobos SDR

The Fobos SDR works out of the box in the release downloads, the desktop app
and the Docker image. They carry the radio's library,
[libfobos](https://github.com/rigexpert/libfobos), as a file of its own
(`libfobos.so.0`, `libfobos.0.dylib` or `fobos.dll` with `libusb-1.0.dll`).
Keep it beside the xng program, or for `/usr/local/bin/xng` in
`/usr/local/lib/xng/`.

```bash
xng devices                                           # driver=fobos,serial=... (native libfobos)
xng listen --sdr driver=fobos --mode acars -r 8000000 -c 131.55M --channels 131.550,131.725
xng listen --sdr driver=fobos,antenna=HF1 --mode hfdl -r 1000000 -c 8.927M --channels 8.927,8.948
```

- **Linux:** the `.deb` packages install the udev rule that lets you open the
  radio without root (replug it, and be in the `plugdev` group when you work
  over SSH). With the tarball, copy `70-xng-fobos-sdr.rules` to
  `/etc/udev/rules.d/`, then `sudo udevadm control --reload-rules` and replug.
- **macOS:** libfobos uses Homebrew's libusb, which `brew install airspy`
  brings. If macOS blocks the downloaded library, clear the folder's
  quarantine flag: `xattr -dr com.apple.quarantine xng-v*-apple-darwin`.
- **Windows:** the radio needs the WinUSB driver
  ([Zadig](https://zadig.akeo.ie/)), and works without PothosSDR.
- **Firmware:** xng needs the regular firmware. A radio loaded with
  RigExpert's "agile" firmware is reported by `xng devices` and not used.

A build from source has the backend too, but not the library:
`packaging/build-libfobos.sh DIR` builds the revision xng is tested against,
and `XNG_FOBOS_LIB=/path/to/libfobos.so.0` names any other build.
`cargo run --release -p xng-sdr --features fobos --example fobos_probe -- --freq 100.1M`
is a first-light check: it prints the unit's hardware and firmware versions,
the sample rate it measures, the signal level and the mean frequency offset of what it hears
(`--input hf1 --freq 10M --rate 1M` for an HF input).

No hardware? Everything works from IQ recordings (`xng decode`,
`xng tui --file`), and `cargo build --no-default-features` skips SoapySDR
entirely. A Dockerfile and a Debian packaging script are included.

```bash
docker build -t xng . && docker run --rm xng --version
```

## Quick start

```bash
xng devices                       # what SDRs are attached?
xng selftest                      # end-to-end pipeline sanity check

# No idea what's receivable at your site? Let the scanner find out:
xng scan --sdr driver=rtlsdr --gain 28 --modes acars,vdl2,ais --dwell 120 --out scan.json
# → prints verdicts per channel and ready-to-paste `xng listen` command lines.
#   For HFDL it even learns new frequencies from the over-the-air system table.

# Then qualify the site properly: a 15-minute soak across the whole ACARS
# plan, with an empirical gain sweep first, ending in a per-channel report
# (frames, CRC rate, levels) plus reception advice:
xng survey --sdr driver=rtlsdr --mode acars --tune-gain --out survey.json
```

## Examples

### Live decoding

```bash
# VDL Mode 2: four channels including the worldwide CSC
xng listen --sdr driver=rtlsdr --mode vdl2 -r 2400000 -c 136.800M \
    --channels 136.650,136.800,136.925,136.975

# HFDL on an HF-capable SDR (channels per the public system table)
xng listen --sdr driver=sdrplay --mode hfdl -r 768000 -c 10060.000k \
    --channels 10027k,10060k,10063k,10081k,10084k,10087k

# Same, on an Airspy HF+ Discovery via the native backend (no Soapy
# module needed; build with --features airspyhf). Hardware AGC unless
# --gain is given; add serial=... to pick among several units.
xng listen --sdr driver=airspyhf --mode hfdl -r 768000 -c 10060.000k \
    --channels 10027k,10060k,10063k,10081k,10084k,10087k

# Inmarsat Aero L-band (patch antenna + LNA)
xng listen --sdr driver=rtlsdr --mode aero -r 2400000 -c 1546.000M \
    --channels 1545.880,1546.045

# Inmarsat STD-C: maritime safety broadcasts in plain text
xng listen --sdr driver=rtlsdr --mode std-c -r 2400000 -c 1537.500M \
    --channels 1537.700,1537.100

# Iridium, wideband: point at the band, get everything — bursts are
# hunted across the whole capture (ring alerts, broadcasts, and the
# duplex-hopping SBD/ACARS traffic). Triggered by --channels equal to
# the capture center:
xng listen --sdr driver=rtlsdr --mode iridium -r 2000000 -c 1626.000M \
    --channels 1626.000

# Full-band Iridium on an Airspy R2 (native): 10 MS/s spans the whole
# 1616–1626.5 MHz downlink in one capture (ring alerts included). The
# wideband FFT + per-burst demod parallelize across cores; --decode-threads
# sets the worker count (default: auto = all available cores):
xng listen --sdr driver=airspy --mode iridium -r 10000000 -c 1622.000M \
    --channels 1622.000 --decode-threads 8

# Iridium, fixed channels: just the simplex ring-alert/messaging
# frequencies (cheaper; live satellite positions every few seconds)
xng listen --sdr driver=rtlsdr --mode iridium -r 2000000 -c 1626.250M \
    --channels 1626.271,1626.104

# AIS: both channels from one capture
xng listen --sdr driver=rtlsdr --mode ais -r 2400000 -c 162.000M \
    --channels 161.975,162.025

# AIS long-range channels C/D (message 27, the satellite AIS report)
xng listen --sdr driver=rtlsdr --mode ais -r 2400000 -c 156.800M \
    --channels 156.775,156.825

# AIS channels A-D at once (needs 8 MS/s or more, e.g. an Airspy R2)
xng listen --sdr driver=airspy --mode ais -r 10000000 -c 159.400M \
    --channels 156.775,156.825,161.975,162.025

# Mode S / ADS-B (consumes the whole capture; 2.4 MS/s — the
# RTL-SDR's best rate — decodes natively via the fractional path)
xng listen --sdr driver=rtlsdr --mode adsb -r 2400000 -c 1090.000M --channels 1090

# Airband voice: three tower/ground/approach channels from one RTL-SDR,
# a scanner stream, recordings, the browser listening page on :8080/airband,
# and a feed to the Airframes ATC network (run `xng atc login` once first)
xng listen --sdr driver=rtlsdr --mode airband -r 2400000 -c 121.15 \
    --channels 120.5,120.9,121.8 \
    --labels "120.5=SFO Tower,120.9=SFO Ground West,121.8=SFO Ground" \
    --scan --scan-priority 120.5 --record-dir ~/airband --http 0.0.0.0:8080 \
    --receiver-pos 37.62,-122.38 --atc-feed

# Or let xng pick the ATC channels near you from the Airframes ATC catalog
# (tower, approach, ground, ... that fit one dongle; preview with
# `xng atc nearby --lat 37.62 --lon -122.38`)
xng listen --sdr driver=rtlsdr --mode airband -r 2400000 --channels auto \
    --receiver-pos 37.62,-122.38 --atc-feed

# Several dongles: plan them all at once and run the station file it writes
# (each SDR takes the busiest slice of the band the others left; without
# --lat/--lon the position comes from a rough IP lookup)
xng atc setup --lat 37.62 --lon -122.38 --station-name "SFO west ridge"
xng station ~/.config/xng/atc-station.toml

# ...and transcribe them. Release binaries, the .deb and the amd64/arm64
# Docker images include sherpa-onnx: --transcribe runs the ATC-tuned
# skycontrol-atc-110m model, downloaded once (137 MB) on first use.
# (Source builds: add `--features sherpa`; or --whisper-url http://host:port
# for a Whisper server.)
xng listen --sdr driver=rtlsdr --mode airband -r 2400000 -c 121.15 \
    --channels 120.5,121.8 --labels "120.5=SFO Tower,121.8=SFO Ground" \
    --transcribe --receiver-pos 37.62,-122.38 --atc-feed
```

![Airband dashboard page](docs/screenshots/airband-dashboard.png?raw=true)

### Site survey / soak test

`xng survey` qualifies a site for one mode: it monitors every channel in
the mode's plan (rotating capture windows when the plan exceeds the SDR
bandwidth), prints interim tables as it goes, and ends with per-channel
statistics — frames, CRC pass rate, frames/min, levels — plus reception
advice and a ready-to-run `listen` command. Ctrl-C ends early but still
reports.

```bash
# 15-minute ACARS soak over the full plan, gain picked empirically
xng survey --sdr driver=rtlsdr --mode acars --tune-gain --out survey.json

# Scan first, then soak only active channels — plus the mode's core
# worldwide channels, which short scans routinely undersell
xng survey --sdr driver=rtlsdr --gain 28 --mode vdl2 --scan --duration 1800

# Specific channels, live message output, messages archived to JSONL
xng survey --sdr driver=rtlsdr --gain 28 --mode acars --duration 3600 \
    --channels 130.025,131.550,131.725 --show-messages --jsonl soak.jsonl
```

### Recordings

```bash
xng iq-info capture.cf32 -r 2000000 -c 131500000      # duration, power, spectral peaks
xng decode capture.cf32 -r 2400000 -c 131.500M --channels 131.550,131.425
xng decode vdl2.cf32 --mode vdl2 -r 50000 -c 136.975M --channels 136.975 --json
```

### Interactive TUI

Live message browser with a detail pane (press `v` to flip between a
human-readable rendering and raw JSON), per-channel statistics, spectrum
with channel markers, and a waterfall — over a live SDR or a replayed
file:

```bash
# Zero config: channels, center, and sample rate come from the mode's
# built-in plan — as many channels as fit the capture width and CPU.
# Native-backend devices are asked which rates they support (an Airspy
# Mini gets 3 MS/s automatically, not the plan's 2.4):
xng tui --sdr driver=rtlsdr
xng tui --sdr driver=airspy --mode vdl2

# Explicit tuning still works (and is required for --file replay)
xng tui --sdr driver=rtlsdr -r 2400000 -c 131.500M --channels 131.550,131.125
xng tui --file capture.cf32 -r 2400000 -c 131.500M --channels 131.550
```

### Whole-station mode

One process can run the entire receive site — several modes on several
SDRs, sharing one feed, one output set, and one metrics endpoint
(something no single-mode decoder can do):

```bash
xng station station.toml
```

```toml
station-id = "XX-KSEA-1"

[outputs]
feed-airframes = true
metrics = "0.0.0.0:9090"

[[session]]
sdr = "driver=rtlsdr,serial=00000001"
gain = 48
mode = "acars"
sample-rate = 2400000
center = "131.000M"
channels = ["130.025", "131.550", "131.725"]

[[session]]
sdr = "driver=airspy"   # rate/center/channels derive from the plan
mode = "vdl2"
```

**Several modes on one SDR.** Sessions that name the same `sdr` share it:
xng opens the radio once, at a rate and center that hold every session's
channels, and hands each decoder the same samples. ACARS and VDL2 fit one
Airspy R2 (10 MS/s holds 131.5 to 137 MHz), or an Airspy Mini with
`sample-rate = 10000000` set; AIS and VDES, or ADS-L and
Meshtastic in Europe, fit one RTL-SDR (Meshtastic needs its European
channel listed, `channels = ["869.525M"]` for EU_868 LongFast, since its
default is the US one). Sessions without `channels` take the mode plan's
channels nearest the others, and xng stops with a clear message when they
don't fit the radio (an RTL-SDR is held to 2.4 MS/s, where it stops dropping
samples). ADS-B and UAT decode the whole capture and can't share. The
sessions use one gain, and a `sample-rate` or `center` set on any of them is
the radio's (sessions that set one must agree). A session that can't keep up misses samples
without holding the others back.

```toml
[[session]]
sdr = "driver=airspy"
mode = "acars"
channels = ["131.525", "131.725", "131.825"]

[[session]]
sdr = "driver=airspy"   # the same radio: one 10 MS/s capture
mode = "vdl2"           # plan channels that fit beside ACARS
```

A full example config and a hardened systemd unit live in
[`contrib/`](contrib/). Sessions can also replay IQ files (`file =`
instead of `sdr =`) — useful for regression runs over recorded nights.

Airframes feeding is per-decoder. `feed-airframes = true` keeps the
classic behavior (ACARS only), now through the feed gateway by default, with
`feed.airframes.io:5550` as its per-port path; an optional
`[outputs.airframes]` block adds finer control — set a per-mode station id
(or `auto-suffix = true` to derive `…-ACARS` / `-VDL2` / `-HFDL` / `-AIS`
from a base id, each routed to that mode's own Airframes ingest in its
native format), disable feeding for one decoder with `feed = false` on its
`[[session]]`, or override a decoder's id with `airframes-station-id`.
Each mode goes to its own Airframes ingest in the format that ingest reads:

| Mode | Ingest | Format |
|---|---|---|
| ACARS | UDP `:5550` | acarsdec JSON |
| VDL2 | UDP `:5552` | dumpvdl2 `decoded:json` (`vdl2.station` set) |
| HFDL | TCP `:5556` | dumphfdl `decoded:json` (ACARS and performance data) |
| AIS | HTTP `:5599` | AIS-catcher JSON batches (every 5 s, gzip) |
| Aero L-band / C-band | UDP `:5571` / `:5561` | JAERO JDUMP JSON |
| Iridium | TCP `:5590` | iridium-toolkit ACARS JSON |
| Radiosonde | UDP `:5573` | radiosonde_auto_rx payload summary JSON (one per frame with a GPS fix) |

Iridium also sends decoded channel metadata when the gateway advertises
`xng:iridium`. This separate stream uses the same station and carries satellite
positions, beam and timing information, channel types and reception quality.
For private traffic it reports frame categories and selected counters only.
Raw frames, subscriber IDs, pager contents, terminal positions, voice and IP
payloads stay local. The direct TCP feed remains ACARS-only.

Each block (`[outputs.airframes.acars]`, `.vdl2`, `.hfdl`, `.ais`, `.aero`,
`.iridium`, `.sonde`) takes `enabled`, `station-id`, `station-uuid`, `host` and `port`. Modes
with no per-port ingest (STD-C, SARSAT, DSC, NAVTEX, ...) reach Airframes
through the feed gateway only, in xng's own message JSON, once the gateway
lists them. ADS-B and UAT are never fed to Airframes.

**Station UUIDs.** The ACARS, VDL2, HFDL, JAERO (aero), Iridium and AIS feeds
also carry a `station_uuid` (balloon summaries do not), and Airframes
finds the station by it before the name. Renaming a station, on the website
or with `station-id` here, keeps its feed, messages and stats on the same
station. xng keeps one UUID per station in `station-uuids.json` (in
`XNG_STATE_DIR`, else `~/.config/xng`); it starts as a UUID derived from the
station id, so it is the same on every run even where nothing is saved. A
station that already exists on Airframes has its own UUID: set it with
`station-uuid` (top level, `[outputs.airframes]`, or a mode block; a session's
`airframes-station-uuid`) or `XNG_STATION_UUID`. Airwaves OS sets it for you
at sign-in. The ATC feed sends one too (HELLO `station.uuid`): by default the
UUID Airframes already gave the feeder's ATC station, saved under the `atc`
slot, so a new `atc.json` (new feeder id) keeps the station. Point it at
another ATC station of your account with `station-uuid` in the ATC settings,
`--atc-station-uuid` or `XNG_ATC_STATION_UUID`.

**Stations on your account.** Once signed in (`xng atc login`), xng registers
each station it feeds with your Airframes account at start, every 6 hours and
as soon as a sign-in appears (`POST /feeder/station`). Airframes answers your
station with that UUID (even after a rename), else your station with that
name, else the ownerless station already feeding under that UUID (claimed
when it feeds from the same address), else a new one; it never makes a second
station. xng saves the answer for the station in `station-uuids.json`: the
UUID (unless you set one) and the station's name on Airframes, which then
replaces `station-id`. Rename stations on the website and xng follows; feeds
switch at once. The ATC station is only looked up, for its name (used from the
next start). `XNG_STATION_SYNC=off` turns registration off.

**One connection for every feed.** By default (`transport = "quic"` in
`[outputs.airframes]`, `--airframes-transport quic`) xng sends every feed
above as its own stream on one QUIC connection to the
Airframes feed gateway (`feed.airframes.io:5580`, ALPN `airframes-feed/1`),
with TLS over TCP on the same port when UDP is blocked. The gateway sees
each feed's health and last message, measures the link's round trip (and
each direction when the clock is NTP synced), and can ask xng read-only
diagnostics (`status`, `clock`, `net`). Messages go to the per-port ingests
while the connection is down or until the gateway accepts a feed, so
nothing is lost. A mode whose `host` points somewhere other than
Airframes (a private ingest) keeps its per-port feed. `transport = "ports"` (`--airframes-transport ports`) goes
back to the per-port ingests only; modes with no per-port ingest (STD-C,
SARSAT, NAVTEX, ...) are then not sent. `quic-only` and `tls` pin one transport;
`quic-endpoint`, `quic-ca` and `quic-insecure` (lab only) point it at a
self-hosted gateway. Drone detections (`rid-wifi`, `rid-bt`, `dji-droneid`,
`drone-link`, `drone-rf`, `fpv`) are not fed unless you ask: set
`drones = true` under `[outputs.airframes]` or pass `--airframes-drones`,
and they go through the gateway once it lists those modes. A saved `xng atc login` sign-in links the connection
to your account; without one it connects anonymously. The gateway lists the
modes it takes when xng connects, and xng sends every listed mode, in xng's
own message format for modes with no native Airframes format (STD-C, SARSAT,
NAVTEX, ...), so new modes start flowing as Airframes adds them, with no xng
update. `xng airframes ingests` shows the list and how each mode would go. The protocol is in
aggregation-server `gateway/docs/PROTOCOL.md`.

**Connected is not the same as hearing something.** xng opens each feed on
the gateway once its session is reading its radio (a few seconds after start,
and at once on reconnect), before the receiver has decoded anything,
so Airframes can tell a feed that is connected and quiet from one that is not
running. Every 30 s each feed reports how its receiver is doing: `ok`,
`overflow`, `error` (with the read error) or `stopped` (no samples for 15 s:
the reader gave up or the device hangs), samples lost, and the radio's
noise floor, strongest signal and burst rate, which is what separates a deaf
receiver (no antenna, wrong gain) from a quiet frequency. A clean exit closes
each feed with the reason `shutdown`. xng's own view is at `/api/airframes`
on the dashboard port (connected or not and why, transport, session, the
account the gateway linked the connection to, and each feed's state, gateway
feed id, counts and receiver health) and in the
`xng_airframes_gateway_*` metrics. Feeds from a file or `xng extern` have no
receiver to report and still open with their first message.

**Radiosonde station.** Sessions in `sonde` mode keep every flight they
hear: the track, launch, burst and landing (or where the signal was lost),
a landing prediction that needs no internet (winds measured by the sonde's
own ascent, parachute fall rate fitted to its descent), distance, bearing
and elevation from the station, and a history on disk
(`<state dir>/sondes`, 365 days by default). The dashboard serves them under
`/api/sondes` (list, one flight, `/skewt` sounding, `/export.kml`,
`/export.csv`). Uploads are off until configured: SondeHub (telemetry,
station position for the tracker map, and its landing predictions shown
next to xng's) and APRS-IS (each sonde as an object, plus a station beacon).
SondeHub data is CC BY-SA; credit SondeHub where it is shown.

```toml
[outputs.sonde]
callsign = "KE7ABC"
position = [47.6, -122.3, 120]   # default: the session's receiver-pos
antenna = "1/4 wave ground plane"

[outputs.sonde.sondehub]
contact-email = "me@example.com" # optional, lets SondeHub admins reach you

[outputs.sonde.aprs]
callsign = "KE7ABC-11"           # passcode computed unless `passcode` is set

[outputs.sonde.udp]              # Horus UDP payload summaries for Chasemapper / OziMux
targets = ["255.255.255.255:55673"]

[outputs.sonde.rotator]          # antenna rotator through hamlib's rotctld
host = "127.0.0.1:4533"

[outputs.sonde.email]            # alerts over SMTP
server = "smtp.example.com"
port = 587
username = "me@example.com"
password = "app password"
from = "xng@example.com"
to = ["me@example.com"]
events = ["new", "encrypted", "nearby"]   # also launch, burst, landing, lost
nearby-km = 30
```

On the command line: `--sondehub CALLSIGN` and `--aprs CALLSIGN`.

**Dashboard basemap.** The web dashboard (`http =`) draws
[OpenFreeMap](https://openfreemap.org) vector tiles by default: OpenStreetMap
data, no API key or account, and self-hostable. Pick a style under
`[outputs.map]` (dark, positron, bright, liberty, fiord), point `style-url` at
any MapLibre style (a self-hosted OpenFreeMap, say), or set
`format = "raster"` for OpenStreetMap raster tiles, which are also the
fallback on browsers without WebGL.

```toml
[outputs.map]
style = "positron"
```

`xng status` prints a live per-session table for a running station
(querying its dashboard endpoint, default `127.0.0.1:8080`, or
`--http host:port`):

```text
  KE-KSEA-1   up 3h12m   41 aircraft · 7 vessels
  ┌────────┬────────┬─────────┬─────────────────────┬───────────────────────────────────┐
  │ SDR    │ Serial │ Mode    │ Tuning              │ Status                            │
  ├────────┼────────┼─────────┼─────────────────────┼───────────────────────────────────┤
  │ rtlsdr │ 001    │ ACARS   │ 11 ch @ 130.940 MHz │ decoding · 4218 msgs · last now   │
  │ rtlsdr │ 002    │ VDL2    │ 4 ch @ 136.850 MHz  │ decoding · 86 msgs · last 12s ago │
  │ rtlsdr │ 003    │ AIS     │ 2 ch @ 162.000 MHz  │ decoding · 9304 msgs · last now   │
  │ rtlsdr │ 004    │ ADSB    │ 1 ch @ 1090.000 MHz │ decoding · 51k msgs · last now    │
  │ airspy │ —      │ IRIDIUM │ 1 ch @ 1624.000 MHz │ decoding · 240 msgs · last 4s ago │
  └────────┴────────┴─────────┴─────────────────────┴───────────────────────────────────┘
```

### Web dashboard

`--http 0.0.0.0:8080` (any command, or `http =` in the station config)
serves a built-in live dashboard: a dark map of decoded **aircraft**
(Mode S positions, callsigns, altitude/speed — merged across ADS-B / UAT /
HFDL / ACARS by ICAO) and **vessels** (AIS) with altitude-colored icons, a
**entity table** with per-type tabs, countries from the ICAO/MID
allocation tables, registrations/types from an optional `--aircraft-db`
CSV (tar1090/Mictronics format), and a streaming message panel with
per-mode **filter chips and live rates**, text search, and
click-to-expand full decoded JSON for any message — the tar1090 /
AIS-catcher-viewer experience, for every mode at once, with zero extra
software.

The **entity table is tabbed by type** — **All** (everything, generic
columns) plus a tab per present entity type (**✈️ Aircraft**, **🚢 Ships**,
**🎈 Beacons**, **🚆 Trains**, **📟 Pagers**, **🛰 Sats**), each with its own
columns (e.g. Pagers show capcode/function/baud/text; Trains show
unit/pressure/motion/marker). Tabs appear only for types currently
present, and the active tab is remembered. Rows expand:

- an **aircraft** expands to a **per-source breakdown** — one indented row
  per contributing carrier (ADS-B, UAT, HFDL, ACARS), so you can see which
  modes a merged track is built from (shown on both the All and Aircraft
  tabs);
- a **pager** (FLEX / POCSAG) expands to its **message history** — past
  pages as indented rows that line up under the table's columns. Clicking
  any pager row (or one of its history rows) opens a **resizable detail
  pane** below the table showing that message's full text plus a
  responsive metadata grid (capcode, protocol, function, baud, received,
  age).

A **position trail** is drawn for the selected entity; a **"Show All
Trails"** toggle reveals every entity's trail. The map's **layer control
is mode-aware** — it lists only overlays relevant to the running modes
(Flights, Ships, Beacons, and the Iridium satellite/spot-beam/
beam-pattern/terminal layers only when Iridium is decoding, and one
overlay per spot-beam map heard on an Aero P channel in the last six
hours). **Pause**
freezes only the message list (the map, entity table and the open message
details keep updating, and resuming catches the log up). The header shows
the station id, the running **xng version**, and uptime, with a
collapsible **SDR-status pane** — one compact row per receiver
(rx · mode · frequency · channels · a live/stale/dead status dot for
last-message age), and a **Channels pane** — every programmed channel with
its message count and last message, plus the channels the networks themselves
announce (Aero, STD-C, VDL2, HFDL, ACARS) that are not monitored; the same
list is `channels` in `/api/state`. The side-panel splits (table / detail pane / log) are
drag-resizable and persisted. The page is embedded in the binary (CDN
assets are SRI-pinned; RF-sourced strings are HTML-escaped).

The same port also serves the **readsb/tar1090 data API** —
`GET /data/aircraft.json` (every live aircraft in the readsb field schema:
`hex`/`flight`/`alt_baro`/`gs`/`track`/`squawk`/`lat`/`lon`/`seen`/…, plus a
provenance `type` per readsb's convention — `adsb_icao` / `tisb_icao` /
`adsr_icao` / `mode_s` / …, merged across ADS-B / UAT / HFDL by ICAO) and
`GET /data/receiver.json` (version + the `receiver-pos` location) — so xng
is a drop-in source for **tar1090 / graphs1090 / VRS** with no extra
software. `aircraft.json` accepts `?since=<unix>` for tar1090's incremental
poll (only aircraft heard at/after that time). The dashboard's
`GET /api/state` snapshot also carries a cross-mode **`alerts`** array — the
distress/emergency surface aggregating ADS-B emergency/7500/7600/7700,
AIS-SART/MOB/EPIRB, STD-C distress, DSC distress, and every COSPAS-SARSAT
406 beacon, keyed `mode:entity`.

Programs that embed xng can follow it cheaply: `GET /api/state?messages=0`
returns the snapshot without the (large) message log, and
`GET /api/messages?after=<id>&limit=<n>` returns only the log entries newer
than `<id>`, oldest first (at most 500), with `last_id`, the per-mode
`totals` and `started` (which changes when xng restarts and its ids start
again). The Airwaves OS manager uses these to show xng's messages, aircraft
and vessels.

`GET /api/radios` reports each radio's health: samples delivered against its
sample rate (`achieved_rate`, `dropped_samples`), USB `overflows`, read
`timeouts` and `errors` (also over the last 60 s), the CPU each mode's
decoders use on it (`modes[].cpu_percent`, percent of one core;
`behind_samples` and, for the last few seconds, `behind_samples_recent` when a mode on a shared radio cannot keep up), and what it
hears over the last 10 s (`signal`: `noise_floor_dbfs`, `peak_dbfs`,
`signal_margin_db`, `wide_signals` 50 kHz or wider and 10 dB over the floor,
`bursts_per_s` of short transmissions such as ADS-B or VDL2, and
`clipped_percent` of samples at full scale). The same counters are on
`/metrics` as `xng_radio_*`.

The same data is exportable as geographic files —
`GET /data/export.geojson` (RFC 7946), `GET /data/export.gpx` (GPX 1.1),
and `GET /data/export.kml` (OGC KML 2.2) — each carrying the current fix
plus a track for every positioned aircraft, vessel, beacon, and Iridium
mobile-terminal position.

For **Iridium** the map adds toggleable overlays (cf. the
iridium-toolkit live map): satellite positions with ground tracks and
resolved names, targeted spot-beam footprints, the reconstructed
**48-beam pattern** drawn under each satellite over its full intended
~4500 km coverage footprint (click a satellite to pin its pattern), and
self-reported mobile-terminal positions — each its own layer, visibility
persisted.

Aircraft on the map are drawn with type-specific silhouettes from
[PlaneWatch pw-silhouettes](https://github.com/plane-watch/pw-silhouettes)
(CC BY-NC-SA 4.0, **used with permission** — thank you, Plane Watch!),
resolved by the ICAO type designator from the aircraft database and
colored by altitude. Aircraft without a known type fall back to a
plain arrow. Vessels use a top-view hull marker (our own MIT artwork)
rotated by course and tinted by AIS ship-type category — cargo,
tanker, passenger, fishing, tug, sailing, high-speed, pilot/patrol —
with the class shown in the entity table and popup.

### Feeding and outputs

Every mode and every command shares the same output options:

```bash
--feed-airframes --station-id XX-KSEA-ACARS1   # Airframes (feed.airframes.io)
--udp host:5550                                # JSON datagrams: acarsdec-compatible for ACARS, dumphfdl-compatible for HFDL
--hfdl-output udp://host:5542                  # HFDL as dumphfdl sends it (HFDL Observer, acars_router, acarshub; see below)
--json                                         # raw JSON to stdout
--jsonl messages.jsonl                         # JSONL file
--metrics 0.0.0.0:9090                         # Prometheus (frames, CRC, levels, per-label ACARS, FEC-corrected)
--sbs 0.0.0.0:30003                            # SBS/BaseStation TCP (Mode S + UAT/HFDL positions)
--beast 0.0.0.0:30005                          # Beast binary TCP (Mode S + synthesized UAT/HFDL)
--mode-s-only                                  # keep UAT/HFDL/ACARS positions off --sbs and --beast (to feed ADS-B networks)
--uat-raw 0.0.0.0:30978                        # UAT frames as dump978-fa serves them (readsb uat_in, PiAware)
--uat-json 0.0.0.0:30979                       # UAT aircraft as dump978-fa's JSON (rbfeeder)
--beast-in pi.local:30005                      # remote Beast feed, dashboard display only (needs --http)
--nmea-tcp 0.0.0.0:10110                       # NMEA AIVDM TCP server (AIS)
--nmea-udp host:10110                          # NMEA AIVDM UDP push (AIS); repeat or comma separate to feed several networks
--nmea-tag-blocks                              # prefix NMEA with \s:<station>,c:<ts>*HH\
--mqtt mqtt://user:pass@broker:1883            # MQTT (JSON to <prefix>/<mode>)
--mqtt-topic xng                               # MQTT topic prefix
--zmq tcp://0.0.0.0:5555                        # ZMQ PUB ([mode, json]; repeatable; connect: to connect)
--display driver=timebox-evo,address=11:22:33:44:55:66   # live figures on a Divoom Timebox-Evo (see below)
```

**On a display.** `--display` rotates live figures over a screen near the
receiver: messages in the last minute, aircraft, the nearest aircraft (with
`--receiver-pos`), vessels, drones and the latest ACARS flight. A 7500, 7600 or
7700 squawk or a drone in distress comes up at once and takes every other turn.
Supported screens are the Divoom Timebox-Evo, over Bluetooth Classic, and the
Divoom Pixoo 64, over Wi-Fi:

```bash
xng display find                                          # paired displays and those on this network, as --display values
xng display show --display driver=terminal "HELLO"        # try it without one, in the terminal
xng display show --display driver=timebox-evo,address=11:22:33:44:55:66 "HELLO"
xng display show --display driver=pixoo-64,address=192.168.1.50 "HELLO"
xng listen --mode adsb ... --display driver=timebox-evo,address=11:22:33:44:55:66,show=aircraft+nearest,brightness=40
```

A Bluetooth address works on Linux and macOS, a network address everywhere. In a station config it
is `display = "driver=timebox-evo,..."` under `[outputs]`. The Airframes
logo is up for the first 5 seconds; `logo=` sets another time, 0 for none.
Settings, and how other programs can use the same displays: [DISPLAYS.md](docs/notes/DISPLAYS.md).

`--beast-in` is taken by `decode`, `listen`, `extern`, `wifi` and `ble-sniff`,
and by station files as `beast-in` under `[outputs]`; `tui`, `scan` and `survey`
do not accept it.

**In place of dumphfdl.** `--hfdl-output` sends every HFDL message as dumphfdl's
`decoded:json` object, one per datagram or line, so software built around
dumphfdl can take xng instead. It accepts dumphfdl's own `--output` value or a
short form, and can be given more than once:

```bash
--hfdl-output decoded:json:udp:address=127.0.0.1,port=5542   # as dumphfdl writes it
--hfdl-output udp://127.0.0.1:5542                           # the same target, short form
--hfdl-output decoded:json:tcp:address=acarshub.local,port=5556
--hfdl-output decoded:json:file:path=hfdl.log                # append to a file
--hfdl-output decoded:json:file:path=hfdl.log,rotate=daily   # hfdl_20261213.log, a new file each day (or hourly)
--hfdl-output decoded:text:file:path=hfdl.txt                # dumphfdl's text layout instead of JSON
--hfdl-output -                                              # stdout (replaces the console output)
```

For example, fed IQ on stdin the way [HFDL Observer](https://codeberg.org/hfdl-observer/hfdlobserver)
feeds dumphfdl:

```bash
xng decode - --format cs16 --sample-rate 24000 --center-freq 11.3855 --mode hfdl \
  --channels 11.384,11.387 --station-id XX-ABCD-HFDL \
  --hfdl-output decoded:json:udp:address=127.0.0.1,port=5542
```

`app.name` is `xng`; the rest follows dumphfdl 1.7.0 (see
[HFDL.md](docs/notes/HFDL.md#dumphfdl-compatible-output)). In a station config it is
`hfdl-output = ["udp://127.0.0.1:5542"]` under `[outputs]`, where the options
below are `hfdl-mpdus`, `hfdl-corrupted-pdus`, `hfdl-raw-frames`, `hfdl-utc`,
`hfdl-milliseconds`, `hfdl-system-table`, `hfdl-system-table-save`, `statsd`
and `statsd-prefix`.

A program that launches dumphfdl can launch xng with xng's own options. xng
keeps stdout for messages and writes its log to stderr (plain text when stderr
is not a terminal). It stops on SIGINT or SIGTERM and at the end of piped
input with exit code 0, also while a pipe on stdin is open and quiet; a second
signal forces exit code 130. A bad command line exits with 2, and a failure
such as a device that will not open exits with 1.

| dumphfdl | xng |
|---|---|
| `--iq-file - --sample-format CS16` | `xng decode - --format cs16 --mode hfdl` |
| `--soapysdr driver=sdrplay` | `xng listen --sdr driver=sdrplay --mode hfdl` |
| `--sample-rate 384000` | `--sample-rate 384000` |
| `--centerfreq 8885` (kHz, optional) | `--center-freq 8885k` (required) |
| `8834 8912 8927` (kHz) | `--channels 8834k,8912k,8927k` |
| `--gain 40` | `--gain 40` |
| `--antenna "Antenna B"` | `antenna=Antenna B` in `--sdr` |
| `--freq-correction 0.5` | `ppm=0.5` in `--sdr` |
| `--freq-offset 125000` (kHz) | `offset=125M` in `--sdr` |
| `--gain-elements IFGR=40,RFGR=2` | `gain.IFGR=40,gain.RFGR=2` in `--sdr` |
| `--device-settings rfnotch_ctrl=true` | `set.rfnotch_ctrl=true` in `--sdr` |
| `--station-id XX-ABCD-HFDL` | `--station-id XX-ABCD-HFDL` |
| `--output decoded:json:…` | `--hfdl-output decoded:json:…` (same value) |
| `--output decoded:json:tcp:address=feed.airframes.io,port=5556` | `--feed-airframes` (xng's own Airframes feed) |
| `--output decoded:text:…` | `--hfdl-output decoded:text:…` (same value; dumphfdl's text layout) |
| `--statsd host:8125` | `--statsd host:8125` (same per-channel counters under `xng.hfdl.<station>`; `--statsd-prefix` to change) |
| `--system-table FILE`, `--system-table-save FILE` | `--hfdl-system-table FILE`, `--hfdl-system-table-save FILE` (dumphfdl's file format) |
| `--output-mpdus` | `--hfdl-mpdus` |
| `--output-corrupted-pdus` | `--hfdl-corrupted-pdus` |
| `--raw-frames` | `--hfdl-raw-frames` (hex dumps in text output) |
| `--utc`, `--milliseconds` | `--hfdl-utc`, `--hfdl-milliseconds` (text output) |
| `--read-buffer-size` | not needed |
| `--output …basestation…` | none; `--sbs` serves BaseStation for every mode |

The `--sdr` keys `antenna`, `ppm`, `gain.NAME` and `set.KEY` are for
SoapySDR devices and work in `listen`, `tui` and station configs alike.
`ppm` also works on the native Airspy R2 / Mini, HackRF, LimeSDR, bladeRF,
Pluto, USRP and Fobos SDR backends (and `antenna` on the LimeSDR and USRP ones). There it
is the radio's clock error: carriers that read N ppm high need `ppm=-N`.
The Airspy HF+ has no `ppm` support on either backend.

`offset` works on every radio, native Airspy and Airspy HF+ included: it is a
frequency converter in front of the radio, and xng tunes the radio to the
wanted frequency plus the offset while channels, plans and output keep the
real frequencies. For HF through a SpyVerter: `--sdr
driver=airspy,offset=120M --mode hfdl` (a Ham It Up is `offset=125M`).
`upconverter=120M` says the same; a downconverter is `offset=-1998M` or
`downconverter=1998M`.

ACARS traffic can be filtered by label before it reaches any output:
`--filter-labels H1,Q0` passes only those labels; `--exclude-labels SQ`
drops the listed ones. Non-ACARS messages always pass. VDL2 console
lines can name ground stations via `--gs-file stations.json` (a JSON
object mapping hex AVLC addresses to names).

**asf-2.0 is gone.** The experimental asf-2.0 protobuf feed (`--asf2-grpc`,
`--asf2-quic`, `xng ingest`) was removed: Airframes has no ingest for
it, and the feed gateway (`--feed-airframes`, above) now carries every mode
over one QUIC connection. The old flags and station keys are still accepted
and print a notice; `xng ingest` exits with one. To collect several stations
on your own machine, point their `--mqtt`, `--zmq` or `--udp` output at it.

### Wrapped external decoders

Existing decoder deployments can join the xng bus (and get every output,
Airframes feeding, and the application layer — ADS-C and CPDLC decode
even from wrapped ACARS):

```bash
dumpvdl2 ... | xng extern --format dumpvdl2 --mqtt mqtt://broker:1883
xng extern --format dumphfdl --feed-airframes --station-id XX-... \
    -- dumphfdl --soapysdr driver=sdrplay ...
```

Drone Remote ID (Open Drone ID, ASTM F3411) from an external Bluetooth or
Wi-Fi receiver goes in the same way, one hex frame per line, and shows up
on the dashboard's Drones layer (see [docs/notes/DRONES.md](docs/notes/DRONES.md)):

```bash
my-remote-id-sniffer | xng extern --format odid --http 0.0.0.0:8080
```

Give each line the transmitter's address (`mac=aa:bb:cc:dd:ee:ff`). Bluetooth
4 sends a drone's ID and its position in separate frames, and the address is
what ties them together; without it only message packs that carry an ID can
be tracked, and other frames are shown on their own.

### xng-mini: microcontroller receivers

[xng-mini](mini/README.md) is firmware for ESP32-C5, ESP32-S3 and ESP32-P4
boards. With their own radio or an SX1262 they receive drone Remote ID, FANET,
ADS-L, Meshtastic and MeshCore and send it to xng over USB or Wi-Fi; an ESP32-P4
with an RTL-SDR decodes ACARS, ADS-B, AIS and more by itself. It is early, has
run on one board so far, and has its own versions and releases (`mini-v…`).

```bash
(stty 115200 raw -echo; xng extern --format mini --http 0.0.0.0:8080) < /dev/ttyACM0
```

## The application layer

ACARS from any carrier flows through one application layer
(`xng-acars`, ported from MIT libacars):

- **ADS-C** (ARINC 622): full decode — positions, altitudes, contract
  tags — conformance-tested against real off-air messages.
- **CPDLC, both dialects**: FANS-1/A (over ACARS) and ATN-B1
  (over VDL2/CLNP) rendered as readable text with decoded arguments —
  `REQUEST CLIMB TO FL360`, `AT 14:32 EXPECT M0.84`, free text,
  vertical rates, headings, multi-element messages, and **route
  clearances** (`ASSIGNED ROUTE DEST KSFO, ROUTE J501 OAK`).
- **MIAM** (ARINC 841): single-transfer CORE PDUs decompressed
  (DEFLATE), file-transfer signalling decoded.
- **OHMA**: Boeing aircraft-health JSON unwrapped (base64 + zlib) into
  structured output.
- **Multi-block reassembly**: long messages spanning ACARS blocks are
  stitched back together (libacars-equivalent keying and timeouts), and
  the application layer re-runs over the complete text.
- Media advisory, H1 sublabel/MFI handling.

## Workspace layout

| Crate | Role |
|---|---|
| `xng-types` | Normalized message model shared by everything |
| `xng-dsp` | Channelizer, DDC, FIR/NCO, Viterbi, Reed-Solomon, CRCs, scramblers |
| `xng-sdr` | SoapySDR, native Airspy (libairspy/libairspyhf), HackRF (libhackrf), LimeSDR (LimeSuite), RX-888 (USB), SDRplay (SDRplay's API), bladeRF (libbladeRF), Pluto (libiio), USRP (UHD) and Fobos SDR (libfobos), and IQ-file sample sources |
| `xng-acars` | ACARS application layer (ARINC 622, ADS-C, CPDLC, media advisory) |
| `xng-mode-*` | One decode core per mode, each with a spec-faithful modulator for loopback tests, vendored validation fixtures, and a `PROVENANCE.md` |

Each core also ships `examples/` harnesses (`offair`, `dumpbits`, …) used
for the validation campaigns — point them at your own captures.

Architecture, per-mode implementation notes, and benchmark methodology
live in [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md),
[`docs/notes/`](docs/notes/), and [`bench/`](bench/).

## License

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at
your option. Decode cores are implemented clean-room from public standards
(ICAO, ARINC, ITU-R, ETSI) or ported from permissively licensed projects
(libacars, JAERO, iridium-toolkit — MIT/BSD) with attribution; GPL
projects are used as *fact* references only, and the full sourcing record
is in [`docs/REFERENCES.md`](docs/REFERENCES.md) plus per-crate
`PROVENANCE.md` files.
