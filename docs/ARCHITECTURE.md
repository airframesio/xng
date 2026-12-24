# xng — architecture

xng is one Rust binary that decodes ACARS (POA), VDL Mode 2, HFDL,
Inmarsat Aero (L and C), Inmarsat STD-C/EGC, Iridium, AIS, and Mode
S/ADS-B. Every mode shares one capture layer, one normalized message
model, one application layer, and one set of outputs. Native cores are
self-contained (no external decoder binaries or libraries); wrapping an
external client is supported but second-class.

This document is the system architecture. Per-mode PHY/FEC/protocol
detail lives in [`docs/notes/`](notes/); sourcing in
[`docs/REFERENCES.md`](REFERENCES.md) and per-crate `PROVENANCE.md`.

## Licensing model

Dual MIT OR Apache-2.0. The discipline is enforced per source:

- **GPL projects** (dumphfdl, dumpvdl2, AIS-catcher, gr-iridium, readsb,
  SatDump, Scytale-C) are used as *fact* references only. Protocol facts
  are not copyrightable; the code is clean-roomed from public specs
  (ICAO, ARINC, ITU-R, ETSI) and the facts.
- **MIT/BSD projects** (libacars, JAERO, iridium-toolkit) are ported
  directly with attribution.

Every mode crate carries a `PROVENANCE.md` recording exactly what came
from where.

## Pipeline

```
                    ┌───────────────────────────────────────────────────────────┐
                    │                       xng runtime                         │
  SDR ──Soapy/───►  │  Capture ──► channelizer ──► ch0..chN (narrowband IQ)     │
       native       │  Capture ──► channelizer ──► ...                          │
  file/stdin ─────► │  (IQ replay)                                              │
                    │        ▼ per channel                                      │
                    │  DemodCore (MSK / D8PSK / PSK / GMSK / BPSK / PPM / DQPSK) │
                    │        ▼                                                  │
                    │  FrameCore (AVLC / MPDU-LPDU / SU / HDLC / Mode S / ...)   │
                    │        ▼                                                  │
                    │  AppLayer (xng-acars: ACARS, ADS-C, CPDLC, MIAM, ARINC620)│
                    │        ▼                                                  │
                    │  Normalized Message ──► message bus                       │
                    └───────────────┬───────────────────────────────────────────┘
                                    │ fan-out (broadcast)
      ┌──────────┬─────────────┬────┴──────────┬──────────────┬───────────────┐
      ▼          ▼             ▼               ▼              ▼               ▼
  Airframes   MQTT /       native JSON     console/log    metrics         local sinks
  feed gate-  ZMQ          (acarsdec/      (pretty/JSON)  (Prometheus,    (JSONL, SBS,
  way (QUIC)               dumpvdl2/...)                  web dashboard)  Beast, NMEA)
```

Key properties:

- **Capture sharing.** One SDR capture feeds many channels, and channels
  of different modes can share a capture when their bands overlap (ACARS
  + VDL2 in 136-137 MHz; Aero + STD-C in 1537-1547 MHz). The channelizer
  is mode-agnostic; mode cores subscribe to channel outputs at their
  required rates. This is the central win over one-decoder-per-SDR tools.
  Multi-channel ACARS, VDL2, Aero, STD-C and airband sessions on one radio
  also share its wideband work: the capture is cut into overlap-save blocks,
  each is transformed once (on up to two threads of its own), and every
  session reads its channels from that spectrum.
- **Per-mode decode contract.** Each mode is a crate that turns channel
  IQ into raw frames and raw frames into normalized messages. Adding a
  mode is adding a crate; the runtime, outputs, stats, TUI, and feeding
  all work unchanged.
- **Channelizer vs burst pipeline.** Fixed-channel modes run a DDC per
  channel (two-stage windowed-sinc). Iridium instead runs a wideband
  FFT burst detector across the whole capture and channelizes each
  detected burst on demand (see [IRIDIUM.md](notes/IRIDIUM.md)); the
  downstream contract is identical.
- **Extern wrappers (second-class).** `xng extern` spawns an external
  client (dumphfdl, dumpvdl2, acarsdec, JAERO), parses its output, and
  injects normalized messages onto the same bus, so wrapped decoders get
  every xng output, the application layer (ADS-C/CPDLC even from wrapped
  ACARS), and stats. Used for gap-bridging and A/B validation, not
  encouraged for primary decode.

## Workspace layout

```
xng/
├── crates/
│   ├── xng-types          # normalized message model, ids, time, units
│   ├── xng-dsp            # channelizer, DDC, FIR/NCO, Viterbi, Reed-Solomon,
│   │                      #   interleavers, scramblers, CRCs, sync/AGC
│   ├── xng-sdr            # SoapySDR + native Airspy (libairspy/libairspyhf),
│   │                      #   HackRF (libhackrf), LimeSDR (LimeSuite), Fobos SDR (libfobos)
│   │                      #   capture, device enumeration, IQ replay, rate negotiation
│   ├── xng-display        # displays: cards drawn at any size, display protocols (no_std)
│   ├── xng-acars          # application layer: ARINC 618/620/622, ADS-C, CPDLC, MIAM
│   └── xng-mode-*         # one decode core per mode (18: acars, vdl2, hfdl,
│                          #   aero, ais, adsb, stdc, iridium, uat, sarsat, dsc,
│                          #   navtex, sonde, ads-l, atcs, itc, ft8, wspr, aprs, pocsag, eot),
│                          #   each with a spec-faithful
│                          #   modulator for loopback tests, vendored fixtures, PROVENANCE.md
├── src/                   # the xng binary
│   ├── main.rs, commands/ # CLI (listen, scan, survey, decode, iq-info, devices,
│   │                      #   selftest, tui, station, status, extern, config)
│   ├── runtime.rs, bus.rs # session supervisor + message bus
│   ├── outputs/           # console, JSON/JSONL, acarsdec UDP, dumpvdl2 UDP/TCP,
│   │                      #   Airframes, Prometheus, SBS/Beast, NMEA, MQTT, ZMQ,
│   │                      #   and the web dashboard (map + geo export); airband audio
│   │                      #   outputs (recordings, UDP PCM, Icecast, ATC feeder)
│   ├── airband/           # airband runtime: channel sets, audio hub (channel/mix/scan
│   │                      #   streams), scanner, Opus, ATC protocol + sign-in
│   ├── tui.rs             # ratatui TUI
│   ├── beam.rs, satmap.rs # Iridium beam-pattern reconstruction + satellite naming
│   └── freq.rs, sdr_args.rs
├── bench/                 # off-air decode-count regression gate (run.sh + baselines.json)
└── docs/
```

The library crates useful beyond xng (`xng-acars`, `xng-dsp`,
`xng-types`) are the permissive building blocks the
ecosystem otherwise lacks. Outputs, stats, the TUI, and extern wrappers
live in the binary rather than as separate crates.

## Application layer

ACARS from every carrier (VHF POA, VDL2, HFDL, Aero, Iridium SBD) flows
through `xng-acars` (ported from MIT libacars): ARINC 618/620 text,
ARINC 622 ADS-C, CPDLC in both dialects (FANS-1/A over ACARS, ATN-B1
over VDL2/CLNP) rendered as readable text, MIAM (DEFLATE), OHMA, media
advisory, H1 sublabels, and multi-block reassembly. One implementation
serves five carriers.

## Outputs and feeding

Every mode, and every command that decodes (not `survey`, `scan` and `tui`),
shares one output set: pretty console, JSON/JSONL,
acarsdec-compatible UDP, Airframes feeding, Prometheus `/metrics`,
SBS/Beast (Mode S), NMEA AIVDM (AIS), MQTT, ZMQ and live figures on a
display ([DISPLAYS.md](notes/DISPLAYS.md)). Airframes feeding
goes over one QUIC connection to the feed gateway (ALPN
`airframes-feed/1`, TLS over TCP when UDP is blocked; `src/outputs/airframes_quic.rs`,
protocol in aggregation-server `gateway/docs/PROTOCOL.md`), one stream per
feed, each in the decoder-native JSON its Airframes ingest reads. The
per-port ingests are the fallback while the gateway is unreachable: ACARS feeds acarsdec flat JSON (UDP `:5550`),
VDL2 dumpvdl2 `decoded:json` (UDP `:5552`, verified field-for-field
against dumpvdl2 2.6.0), HFDL dumphfdl `decoded:json` (TCP `:5556`), AIS
AIS-catcher JSON batches (HTTP `:5599`), Aero JAERO JDUMP JSON (UDP `:5571` /
`:5561`), Iridium iridium-toolkit JSON (TCP `:5590`) and radiosondes as
radiosonde_auto_rx payload summaries (UDP `:5573`)
(`src/outputs/airframes.rs`). Modes without a per-port ingest go through
the gateway only, as xng's normalized message JSON, once it lists them.
(The earlier asf-2.0 protobuf feed over gRPC/QUIC and its `xng ingest`
reference server were removed in favour of the gateway.)

The web dashboard (`--http`) also exports positioned entities over
`/data/export.geojson` (RFC 7946), `/data/export.gpx` (GPX 1.1), and
`/data/export.kml` (OGC KML 2.2) — aircraft, vessels, beacons, and
Iridium mobile-terminal fixes, current position plus trail (GeoJSON/KML
are `[lon, lat]`, GPX uses `lat`/`lon` attributes) — and surfaces a
cross-mode distress array on `/api/state` aggregating ADS-B
emergency/7500-7600-7700, AIS SART/MOB/EPIRB, STD-C distress, DSC
distress, and every COSPAS-SARSAT 406 beacon, keyed `mode:entity`.

Airband voice is the one mode whose product is audio. Its transmissions
still reach the bus as `tx_start`/`tx_end` messages, but the audio travels
on a separate process-wide hub (`src/airband/hub.rs`) that the audio
outputs subscribe to: recordings, UDP PCM, Icecast, the dashboard's
`/airband` listening page, and the Airframes ATC feeder (aggregator-atc
protocol over QUIC or TLS/TCP). Details in [notes/AIRBAND.md](notes/AIRBAND.md).

## Statistics and control

Per-(sdr, channel, mode, output) counters track messages, frames, FEC
corrections, CRC failures, signal/noise, bandwidth, sample drops, and
uptime. They surface as log lines, JSONL, Prometheus (label families
compatible with acarshub's acars/vdlm/hfdl/imsl/irdm), the TUI, and the
web dashboard. `xng status` queries
a running station's dashboard endpoint for a live per-session table. The
Prometheus endpoint emits `xng_frames_total` / `xng_frames_crc_ok_total`
/ `xng_channel_level_dbfs` per `(mode, freq)`, `xng_samples_total` per
mode, `xng_acars_messages_total{mode,freq,label}` for per-ACARS-label
volume (CRC-valid frames only — a garbled bad-CRC label would otherwise
spawn unbounded junk series), and `xng_fec_corrected_total{mode,freq}` for
FEC-corrected units per channel. A first-party starter Grafana dashboard built
on these series ships at [`docs/grafana/xng-dashboard.json`](grafana/xng-dashboard.json).
In station mode all sessions feed one shared `LiveState`
counter set (previously the served state was a never-updated copy, so
station `/metrics` read all zeros).

The web dashboard adds a cross-mode distress surface (the `alerts` array
on `/api/state`, above): emergency/distress events across ADS-B, AIS,
STD-C, DSC, and SARSAT, keyed `mode:entity` and held longer than ordinary
entities (30 min vs 5 min) so a 7700 squawk or SARSAT burst stays on the
alerting surface after the transmitter goes quiet.

## Interfaces

- **CLI** (clap): `listen` (one or many modes), `scan` (auto-detect
  receivable channels and propose configs), `survey` (qualify a site
  with a gain sweep and per-channel report), `decode`/`iq-info`
  (IQ files), `tui`, `station` (whole-site TOML config), `status`,
  `ingest`, `extern`, `devices`, `selftest`, `config`.
- **TUI** (ratatui): live message browser with a detail pane, per-channel
  stats, spectrum with channel markers, and a waterfall, over a live SDR
  or a replayed file.
- **Web dashboard** (`--http`): an embedded dark map of decoded aircraft
  (Mode S / UAT / HFDL, merged by ICAO) and vessels (AIS), an entity table,
  a filterable streaming message panel, a **channel list** (programmed
  channels and the ones the networks name, `outputs/channels.rs`), and a
  **mode-aware layer control**
  (Flights/Ships/Beacons, plus Iridium overlays — satellite tracks,
  spot-beam footprints, the reconstructed 48-beam pattern, mobile terminals
  — shown only when the corresponding mode is running, and the spot-beam maps
  Inmarsat Aero broadcasts, each listed until six hours after it was last
  heard). Position trails draw for the selected entity (or all, via a toggle). Assets are embedded
  in the binary; RF-sourced strings are
  HTML-escaped.
- **Station mode**: one process runs a whole receive site — several
  modes on several SDRs sharing one feed, one output set, and one
  metrics endpoint, described by a TOML config (sessions can also replay
  IQ files for regression runs).

## DSP building blocks (`xng-dsp`)

Written in-house where no suitable permissive crate exists: a polyphase
channelizer and a two-stage DDC, a soft-decision K=7 Viterbi, Reed-
Solomon errors-and-erasures decoders and the per-mode interleavers and
scramblers, plus sync/AGC/NCO primitives. `rustfft`/`realfft` provide
the FFT; the `crc` crate provides CRC variants. Decode cores never see
the SDR backend — `xng-sdr` presents one `IqSource` trait over SoapySDR,
the native Airspy backends, and IQ replay.
