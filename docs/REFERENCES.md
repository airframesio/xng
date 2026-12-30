# References

Every external source used while building xng, by area. Per-crate
PROVENANCE.md files record what each decode core took from where; this is
the master list for later referral.

Sourcing policy: protocol *facts* may come from any source including
existing decoder source code (facts are not copyrightable); code/text is
ported only from permissively licensed projects (MIT/BSD), with
attribution. GPL projects are listed as fact references only.

## Specifications and standards

| Document | Used for | Access |
|---|---|---|
| ICAO Annex 10 Vol III Part I, Ch. 6 | VDL2 PHY: D8PSK Gray map (Table 6-1), burst/training structure, header FEC H matrix (Table 6-2), scrambler (Fig 6-2), RS(255,249) + interleaver | https://ffac.ch/wp-content/uploads/2020/09/ICAO-Annex-10-Aeronautical-Telecommunications-Vol-III-Communication-Systems.pdf |
| ICAO Annex 10 Vol IV | Mode S PPM, preamble, CRC-24, DF formats | summarized via open references (1090 Riddle) |
| ARINC 618-6 (Air/Ground Character-Oriented Protocol) | ACARS framing: differential MSK (§4.4.2), odd parity LSB-first (§4.4.2.1), preamble (§4.2-4.3), block format (§2.1-2.3), BCS CRC + "K7" worked example (§2.2.10) | public copy: https://pdfcoffee.com/324981622-618-6-airground-character-oriented-protocol-specification-pdfpdf-pdf-free.html |
| ETSI EN 301 841-1 V1.4.1 | VDL2 radio conformance (mirrors Annex 10) | https://www.etsi.org/deliver/etsi_en/301800_301899/30184101/01.04.01_60/en_30184101v010401p.pdf |
| ETSI EN 301 841-2 V1.2.1 | AVLC link layer: frame structure (Table 5.1a), addresses (Table 5.2/5.3), control field (Table 5.5) | https://www.etsi.org/deliver/etsi_en/301800_301899/30184102/01.02.01_60/en_30184102v010201p.pdf |
| ICAO Doc 9776 (VDL2 Technical Manual) | XID: VDL private parameter set identifiers/names (connection management, destination airport, autotune, timers) | public ICAO manual |
| ISO/IEC 8885 | XID frame structure: FI octet, GI/GL groups, PI/PL/PV parameters | via Doc 9776 and EN 301 841-2 citations |
| ITU-R M.1371-5 | AIS: GMSK/NRZI, HDLC framing, training sequence, message bit ordering | freely published by ITU |
| ISO/IEC 13239 | HDLC framing conventions (flags, stuffing, FCS) referenced by AVLC and AIS | via EN 301 841-2 citations |
| ISO/IEC TR 9577 | AVLC payload protocol identification (0xFF ACARS escape, 0x81 CLNP, 0x82 ES-IS, 0x83 IDRP) | via Wiley excerpt + GE patent below |
| ARINC 622 / 745 (via libacars) | ATS envelope, ADS-C field layouts | via libacars source (MIT) |
| "The 1090 Megahertz Riddle" (Junzi Sun, TU Delft, CC BY-SA) | Mode S/ADS-B decode procedures as published: CPR global/local algorithms + NL function, TC 19 velocity layouts, AC/ID field bit orders (Gillham/squawk), with the book's worked examples vendored as test vectors | https://mode-s.org/decode/ |
| ITU-R BT.470-6 / BT.1700, SMPTE 170M | Analog video (xng-mode-atv): PAL and NTSC line and field timing, sync, equalizing and broad pulses, burst and subcarrier, levels | freely published by ITU; SMPTE 170M values as widely tabulated |
| reveng CRC catalogue | CRC-16/KERMIT identification for ACARS BCS | https://reveng.sourceforge.io/crc-catalogue/16.htm |
| NIST SP-432 + WWV/WWVH station pages | Time signals (xng-mode-time): WWV/WWVH carriers, 100 Hz subcarrier BCD time-code format (modified IRIG-H: 0=170ms / 1=470ms / marker=770ms, 30ms suppressed lead-in, sec-0 hole, LSB-first 1-2-4-8 weights, 60-s field map), 1000/1200 Hz tick station labels | https://www.nist.gov/pml/time-and-frequency-division/time-distribution/radio-station-wwv |
| NRC CHU broadcast format + NTP refclock_chu (driver7) | Time signals (xng-mode-time): CHU carriers (3330/7850/14670 kHz), Bell-103 AFSK (2225/2025 Hz, 300 baud, 8N2), per-second timing, 10-byte packet (5 data + 5 redundancy), Format A (copy) / Format B (ones-complement) BCD nibble layouts | https://nrc.canada.ca/en/certifications-evaluations-standards/canadas-official-time/3-chu-broadcast-format ; https://www.eecis.udel.edu/~mills/ntp/html/drivers/driver7.html |
| National time-service station descriptions (PTB / NPL / NICT / NTSC / VNIIFTRI / ANFR / Cagigal) | Time signals (xng-mode-time) catalog-only carriers + modulation families: WWVB 60 kHz, DCF77 77.5 kHz, MSF 60 kHz, JJY 40/60 kHz, BPM, RWM, TDF 162 kHz, RBU 66.66 kHz, YVTO | respective national metrology institutes |
| Bluetooth Core Specification 5.x, Vol 6 Parts A and B | Bluetooth 5 (xng-mode-ble5): LE channel map, whitening, CRC-24, LE Coded PHY preamble / coding indicator / rate-1/2 K=4 FEC / S=8 pattern mapper, Common Extended Advertising Payload (ADI, AuxPtr, SyncInfo) | https://www.bluetooth.com/specifications/specs/core-specification/ |
| Bluetooth Core Specification (Vol 2 Part B, Vol 6 Part B), Core Specification Supplement, Assigned Numbers | Bluetooth (xng-mode-bluetooth): LE link layer (access address, CRC-24, whitening, PDUs), BR baseband (sync word, HEC, FEC, FHS), advertising data types; a hand-picked subset of assigned numbers | https://www.bluetooth.com/specifications/specs/ |

## Source code used as reference or ported

| Project | License | How used | URL |
|---|---|---|---|
| libacars (szpajder) | MIT | **Ported** (attributed): ARINC 622 envelope, ADS-C decoder, media advisory, sublabel/MFI rules; CPDLC FANS-1/A element tables + UPER layout from the asn1c-generated FANSAC* constraint tables and asn1-format-cpdlc-text.c labels; 4 real ADS-C test vectors from examples/adsc_get_position.c | https://github.com/szpajder/libacars |
| JAERO (jontio) | MIT | **Ported** (attributed): P-channel framing, interleaver, scrambler, SU/ISU/SSU layer, ACARS carriage; 10.5k OQPSK demod ported from oqpskdemodulator.cpp + coarsefreqestimate.cpp (square-law timing, tanh cross-product carrier loop, squared-signal two-tone coarse CFO); 600/1200 MSK demod intentionally diverges (see xng-mode-aero/PROVENANCE.md). Off-air samples **used for validation** (600bps: 11 ACARS decoded; 10.5k: 144 ACARS decoded; 12 s vendored as CI fixture with attribution) | https://github.com/jontio/JAERO |
| iridium-toolkit (muccc) | BSD-2 | **Ported** (attributed): access codes, symbol-pair deinterleavers, BCH(31,21) blocks + parity, FILL removal, frame classification, IRA field layout; bitsparser.py used as a decode oracle (generated frames must parse bit-identically) | https://github.com/muccc/iridium-toolkit |
| opendroneid-core-c, opendroneid/wireshark-dissector | Apache-2.0 | **Fact reference** for the Wi-Fi beacon Remote ID element (OUI FA-0B-BC, type 0x0D) and the French beacon TLVs; the dissector repo's two sample captures are vendored as test data. Full list of Remote ID reference decoders in docs/notes/RID-WIFI.md | https://github.com/opendroneid |
| PortaPack Mayhem "FPV Detect" | GPL-3.0 | **Documentation only** (wiki; source not read): what a power-based FPV scanner does (750 kHz channel power, five-look verification, neighbour comparison) and its stated false positives. Modelled in `bench/fpv/run.py` from that description | https://github.com/portapack-mayhem/mayhem-firmware/wiki/FPV-Detect |
| OnAir, FPV video mode | GPL-3.0 | **Documentation only** (`docs/fpv.md`): channel plans, its level rule (±5 MHz, 8 dB over a learned floor). No command line FPV mode, so not run | https://github.com/adswill/OnAir |
| rx5808-pro-diversity and other RX5808 scanners | MIT / GPL-3.0 | **Documentation only**: RSSI band scanning as the common hobby detector, the band-scanner bar display | https://github.com/pcarrigg/rx5808-pro-diversity |
| RTLSDR-Airband (charlie-foxtrot) | GPL-2.0 | **Fact reference only** (no code): which features an airband receiver is expected to have (multichannel and scan modes, mixers, squelch with hang time, CTCSS, notch, AFC, NFM, recordings split per transmission or continuous, Icecast/UDP outputs) and the 25 kHz / 8.33 kHz channel conventions. xng's DSP, squelch and outputs are its own designs | https://github.com/rtl-airband/RTLSDR-Airband |
| airband-hub (ap-andersson) | GPL-2.0-or-later | **Fact reference only** (no code): how a hub collects airband streams from several receivers and presents them to listeners; informed the scan/mix stream split and the per-transmission metadata xng publishes | https://github.com/ap-andersson/airband-hub |
| airspyone_host / libairspy (Airspy) | BSD-3 | **FFI**: airspy.h API declarations transcribed for the native Airspy R2/Mini backend (xng-sdr `airspy` feature); airspy.c read to confirm that a rate the device doesn't list is passed to the firmware | https://github.com/airspy/airspyone_host |
| airspyone_firmware (Airspy) | GPL-2.0 | **Facts only** (no code): which unlisted rates the firmware accepts (the Mini's 10 MS/s) | https://github.com/airspy/airspyone_firmware |
| airspyhf / libairspyhf (Airspy) | BSD-3 | **FFI**: airspyhf.h API declarations transcribed for the native Airspy HF+/Discovery backend (xng-sdr `airspyhf` feature); bias-tee API avoided (needs >= 1.8, absent from packaged 1.6.x) | https://github.com/airspy/airspyhf |
| LimeSuite (Myriad-RF / Lime Microsystems) | Apache-2.0 | **FFI**: `lime/LimeSuite.h` API declarations transcribed for the native LimeSDR backend (xng-sdr `limesdr` feature); v23.11.0 source read for how the device list, receive ports, stream FIFO and its counters behave (see `crates/xng-sdr/PROVENANCE.md`) | https://github.com/myriadrf/LimeSuite |
| LimeSuiteNG (Myriad-RF / Lime Microsystems) | Apache-2.0 | **FFI**: its legacy API library (`limesuiteng-legacyapi`, the same `lime/LimeSuite.h` C API) linked by the `limesdr-ng` feature for the LimeSDR XTRX; `LMS_APIWrapper.cpp` and the board files read (v25.1.0-era `develop`) for where it differs from LimeSuite | https://github.com/myriadrf/LimeSuiteNG |
| iridium-sniffer (alphafox02) | GPL-3 | **Facts only**: ARCHITECTURE.md + iridium.h read for the full pipeline parameters (burst detect, downmix, demod, UW patterns, dqpsk_map, IDA/SBD→ACARS chain) | https://github.com/alphafox02/iridium-sniffer |
| FANET: fanet-stm32 (3s1d), GXAirCom (gereic), SoftRF (lyusupov), ogn-aprs-protocol and python-ogn-client (glidernet), gr-lora_sdr (tapparelj) | none published / none published / GPL-3 / n-a / AGPL-3 / GPL-3 | **Facts only**: the FANET specification (`protocol.md`) and how deployed devices encode and accept frames; comparison table in docs/notes/FANET.md | https://github.com/3s1d/fanet-stm32 |
| acars crate (xoolive) | MIT | Inspected for API/coverage comparison; test fixtures noted as borrowable | https://crates.io/crates/acars |
| ship162 (xoolive) | MIT | Noted as AIS reference (our core ended up independent) | https://github.com/xoolive/ship162 |
| rs1090/jet1090 (xoolive) | MIT | Architectural comparison; candidate dep for deep Mode S decode | https://github.com/xoolive/jet1090 |
| dumpvdl2 (szpajder) | GPL-3 | **Facts only** (not read for xng so far; clean-room held for VDL2) | https://github.com/szpajder/dumpvdl2 |
| dumphfdl (szpajder) | GPL-3 | **Facts only**: src/systable.c + src/hfnpdu.c read for the system-table wire layout; src/hfdl.c read for A/M/T sequence values and framer thresholds; the compiled binary used as ground truth for off-air validation (sigidwiki 21931 kHz capture) | https://github.com/szpajder/dumphfdl |
| sigidwiki HFDL sample (skip.land) | CC BY-SA | Off-air 21931 kHz IQ capture used for HFDL validation; 8 s vendored as CI fixture with attribution | https://www.sigidwiki.com/wiki/High_Frequency_Data_Link_(HFDL) |
| libbtbb (Great Scott Gadgets) | GPL-2.0 | **Oracle as a separate library** (no code): reads back xng's Bluetooth Classic encoder output (17/17 vectors); see bench/bluetooth | https://github.com/greatscottgadgets/libbtbb |
| Wireshark / tshark | GPL-2.0 | **Oracle as a separate program** (no code): dissects the pcap xng writes for each BLE decode; fields must agree | https://www.wireshark.org |
| BTLE (Xianjun Jiao) | Apache-2.0 | Off-air 4 MS/s BLE channel 37 sample used for validation; 7.5 ms vendored as CI fixture with attribution. Code not read | https://github.com/JiaoXianjun/BTLE |
| Ubertooth, gr-bluetooth, ice9-bluetooth-sniffer, Sniffle, BlueZ btmon, Kismet | GPL | **Fact / feature reference only** (no code): surveyed in docs/notes/BLUETOOTH.md | see that note |
| sigidwiki VDL-M2 sample | CC BY-SA | Off-air VDL2 IQ capture (Amsterdam area, inverted I/Q convention) used for VDL2 validation with dumpvdl2 2.6.0 as ground truth; 6 s vendored as CI fixture with attribution | https://www.sigidwiki.com/wiki/VHF_Data_Link_-_Mode_2_(VDL-M2) |
| sigidwiki Inmarsat-C TDM sample | CC BY-SA | Off-air STD-C TDM/EGC IQ capture (AOR-E) used for STD-C validation; 14 s vendored as CI fixture with attribution | https://www.sigidwiki.com/wiki/Inmarsat-C_TDM |
| Opflasher off-air ACARS + VDL2 captures (Airframes Discord) | contributed for benchmarking, with thanks | Real-RF VHF captures (complex float32). **ACARS** (3.0 MS/s) → acarsdec head-to-head + CI gate (`bench/data/acars_100k.cs16`, real Korean Air HL8537; xng 18 clean vs acarsdec 3.7 18 (17 clean + 1 corrected), xng ahead with noise added). **VDL2** (2.5 MS/s) → dumpvdl2 head-to-head + CI gate (`bench/data/vdl2_opflasher_105k.cs16`, real Air NZ ZK-NNB ADS-C-over-VDL2; xng 13 vs dumpvdl2 2.6.0 12). | Airframes Discord (#contributors) |
| PlaneWatch pw-silhouettes | CC BY-NC-SA 4.0, **used with permission** | Aircraft silhouette artwork rendered on the web-dashboard map (fetched at page load from the upstream repo via CDN — not vendored); resolved by ICAO type designator through the repo's `airframes/*.json` metadata | https://github.com/plane-watch/pw-silhouettes |
| RFUAV dataset (Shi et al., arXiv 2503.09033) | Apache-2.0 | **Measurement source and benchmark corpus** for `drone-rf`: 37 drones/controllers at 100 MS/s. xng measured its built-in device profiles on these recordings and benchmarks on held-out seconds; three converted burst slices are vendored as CI fixtures with attribution. Its code was not used | https://github.com/kitoweeknd/RFUAV |
| DroneRF (Al-Sa'd et al. 2019), DroneDetect (Swinney & Woods 2021), CardRF (Medaiyese et al. 2022), Noisy Drone RF (Glüge et al. 2024), CageDroneRF (2026) | CC BY / paper | **Facts only**: what the published RF drone classifiers do and report (see docs/notes/DRONERF.md). No code read for implementation; datasets not redistributed | see docs/notes/DRONERF.md |
| acarsdec (TLeconte / f00b4r0) | LGPL/GPL-2 | Facts only (display conventions) | https://github.com/TLeconte/acarsdec |
| AIS-catcher (jvde-github) | GPL-3 | Facts only (landscape research) | https://github.com/jvde-github/AIS-catcher |
| gr-iridium (muccc) | GPL-3 | Facts only: PHY parameters (25 ksym/s DQPSK, channel/burst structure, PLL α, UW symbol patterns) | https://github.com/muccc/gr-iridium |
| SatDump | GPL-3 | Facts only (landscape research) | https://github.com/SatDump/SatDump |
| Scytale-C | GPL-3 | STD-C facts reference (see docs/notes/STDC.md) | https://bitbucket.org/scytalec/scytalec |
| inmarsatc (cropinghigh) | GPL-3 | STD-C facts reference (Scytale-C port; constants cross-verified) | https://github.com/cropinghigh/inmarsatc |
| dump1090-fa / readsb | GPL | Facts only (landscape research) | https://github.com/flightaware/dump1090 |

## Protocol documentation and articles

| Source | Used for |
|---|---|
| "The 1090 MHz Riddle" (junzis) — https://mode-s.org/decode/ | Mode S field layouts, ident charset, Q-bit altitude, published example frames (8D4840D6... → KLM1023; 8D40621D... → 38000 ft) |
| gpsd AIVDM documentation — https://gpsd.gitlab.io/gpsd/AIVDM.html | Canonical AIVDM test sentence (type 1, MMSI 477553000, channel B, *5C), armoring conventions |
| sigidwiki ACARS + Talk page — https://www.sigidwiki.com/wiki/Aircraft_Communications_Addressing_and_Reporting_System_(ACARS) | Bit-level walkthrough cross-check |
| WAVECOM ACARS / VDL-M2 decoder docs — https://www.wavecom.ch/content/ext/DecoderOnlineHelp/worddocuments/acars.htm | Odd-parity confirmation, label `_d` display convention, VDL2 burst corroboration |
| Universal Radio "ACARS Introduction" — https://www.universal-radio.com/catalog/decoders/acarsweb.pdf | Address dot-padding, MSN conventions |
| PySDR, "Analog FPV Video Signals" (M. Lichtman, CC BY-NC-SA) — https://pysdr.org/content/fpv_video.html | Analog FPV signal structure (FM PAL/NTSC, line rates, sound subcarrier); source of the one public off-air recording (fetched by `bench/fpv/fetch-offair.sh`, not stored) |
| Oscar Liang, "5.8GHz FPV Channels & Frequency Chart" — https://oscarliang.com/fpv-channels/ | FPV channel tables (bands A, B, E, F, R, D, U, O, L, H) |
| ITU-R BT.470 / BT.1700 | Composite video line and field timing used by the FPV line-rate check and generator |
| R. R. Matsar, "Feasibility of Low-cost Drone Direction Finding via Software-defined Radio" (Univ. of Tartu, 2024) | Prior art: spectrum-peak FPV detection and direction finding with a HackRF |
| US Patent 4,569,061 | ACARS differential MSK confirmation |
| GE Patent US2016/0134682A1 — https://patents.google.com/patent/US20160134682A1/en | AOA 0xFF IPI + SOH EPI structure |
| Wiley *Aeronautical Air-Ground Data Link Communications* excerpt — https://catalogimages.wiley.com/images/db/pdf/9781848217416.excerpt.pdf | AOA vs ATN multiplexing on AVLC |
| J.-M. Friedt SDRA-2020 ACARS slides — http://jmfriedt.free.fr/sdra_acars.pdf | Preamble waveform cross-check |
| sigidwiki Inmarsat-C TDM — https://www.sigidwiki.com/wiki/Inmarsat-C_TDM | STD-C IQ test capture (Inmarsat-C_TDM_EGC_IQ.zip) |
| IMO/IHO SafetyNET manual — https://iho.int/uploads/user/Inter-Regional%20Coordination/WWNWS/Document%20Review/DRWG17/DRWG17_2019_3_EN-Inmarsat_SafetyNET_Manual-30.09.2018-track_Change.pdf | EGC area address bit layouts |

## Airframes ecosystem (ingest/compat targets)

| Source | Used for |
|---|---|
| docs.airframes.io feeding guide + decoder developer guidelines — https://github.com/airframesio/docs | Port/format table, station id conventions, metadata requirements |
| airframesio/aggregation-server — https://github.com/airframesio/aggregation-server | Legacy port plan, dormant gRPC proto (port 6001), asf-1.0 envelope |
| airframesio/airframes-client — https://github.com/airframesio/airframes-client | Prior protobuf art for the removed asf-2.0 feed |
| airframesio/stack (53labs) — https://github.com/airframesio/stack | Go/NATS ingest architecture (context for the removed asf-2.0 feed) |
| airframesio/aggregator-atc — https://github.com/airframesio/aggregator-atc | ATC feeder protocol v0.2 (docs/PROTOCOL.md section 4) implemented by the airband ATC feeder; `--dev` server and the pkg/feeder Go client used as the executable spec |
| RFC 6716 (Opus) | Opus packets: airband recordings, the Icecast stream, and the ATC feed's AUDIO frames (bare Opus packets, not Ogg) |
| RFC 7845 (Ogg Opus), RFC 3533 (Ogg) | Ogg framing for airband recordings and the Icecast stream only (OpusHead/OpusTags, granule positions, page CRC) |
| RFC 8628 (OAuth 2.0 Device Authorization Grant) | `xng atc login` device flow |
| sdr-enthusiasts/acars_router — https://github.com/sdr-enthusiasts/acars_router | JSON normalization/dedup conventions, port-per-class scheme |
| sdr-enthusiasts/docker-acarshub — https://github.com/sdr-enthusiasts/docker-acarshub | Prometheus metric family conventions |

## Drone Remote ID over Bluetooth

Full table with what each project does in [notes/RID_BT.md](notes/RID_BT.md); sourcing in `crates/xng-mode-rid-bt/PROVENANCE.md`.

| Source | Used for |
|---|---|
| opendroneid/opendroneid-core-c (Apache-2.0) — https://github.com/opendroneid/opendroneid-core-c | Transport framing summary, regional rules; reference decoder output (via Mattbusel/remoteid test data) |
| opendroneid/wireshark-dissector (Apache-2.0) — https://github.com/opendroneid/wireshark-dissector | Public Bluetooth 5 long range sample capture (vendored) |
| opendroneid/receiver-android, opendroneid/transmitter-linux (Apache-2.0) | Receiver and transmitter behaviour: scan API limits, counter, BT4/BT5 layout |
| nccgroup/Sniffle (GPL-3.0, facts only) — https://github.com/nccgroup/Sniffle | Link type 256 pseudo-header values Sniffle writes |
| sxjack/unix_rid_capture — https://github.com/sxjack/unix_rid_capture | nRF Sniffer protocol 3 header order |
| Mattbusel/remoteid (MIT) — https://github.com/Mattbusel/remoteid | Byte layout summary; published C library output for the sample captures |
| bkerler/DroneID, alphafox02/DragonSync + droneid-go, colonelpanichacks/drone-mesh-mapper, mikeryan/ice9-bluetooth-sniffer, ArduPilot/ArduRemoteID | Survey of existing receivers and transmitters (comparison targets) |
| Layer400 — https://layer400.com | Community receiver network: hardware notes for Bluetooth Remote ID |
| Bluetooth Core Specification Vol 3 Part C, Vol 4 Part E, Vol 6 Part B | AD structures, HCI advertising reports, advertising PDUs, CRC-24, channel map |
| tcpdump.org link-layer header types 187, 201, 251, 256, 272; btsnoop format | Capture file inputs |

## Rust ecosystem decisions (researched 2026-06)

| Crate | Decision |
|---|---|
| soapysdr 0.4/0.5 (BSL-1.0) | SDR backend (mandatory for SDRplay); behind our IqSource trait |
| seify (Apache-2.0) | Deferred; avoid seify-rtlsdr (GPL-3 fork on crates.io) |
| rustfft/realfft, num-complex | DSP foundation |
| tonic 0.12 + prost 0.13 | gRPC; upgrade path to tonic 0.14 (grpc-rust org) noted |
| quinn 0.11 + rustls 0.23 (ring) | QUIC transport; gRPC-over-HTTP/3 (tonic-h3/h3) not yet stable |
| ratatui + crossterm | TUI (M8); sdrrat studied (no license — reference only) |
| crc 3.x | All CRC variants |
| Written in-house (no suitable crate) | PFB channelizer, DDC, RS errors-and-erasures, Viterbi (M6), all demodulators |
