# UAT (978 MHz, DO-282B) — implementation notes

Native UAT (Universal Access Transceiver, 978 MHz, RTCA DO-282B) mode for
`xng-mode-uat`: a wideband IQ front-end (2-ary CPFSK demod → 36-bit sync hunt
→ bit slice) feeding a decode core (bytes/bits → structured fields) for the
ADS-B downlink (state-vector / mode-status / target-state) and the FIS-B
uplink (APDU framing + DLAC text weather products), plus the Reed-Solomon FEC
that fronts both. Protocol facts are anchored to DO-282B / DO-358 /
FAA AC 00-63B, and every **decode-core** test asserts against a real reference
decoder's output (FlightAware **dump978**) rather than an encode→decode
loopback. Source: `crates/xng-mode-uat/src/`.

> **STATUS — runnable mode.** `--mode uat` is wired end-to-end: the
> `xng-types::Mode::Uat` variant, the `MessageBody::Uat { kind, details }`
> body, the `UatChannelDecoder` in `src/runtime.rs`, and CLI / TUI / scan /
> JSON output all exist. UAT is treated as **wideband like ADS-B** — it
> consumes the whole capture, so the runtime forces offset 0 and refuses a
> non-zero `-c` offset ("tune -c to 978.000M and pass --channels 978").
> **Sensitivity is measured head-to-head with dump978-fa** on a generated
> signal (no antenna recording of UAT is public): see *Validation*. An
> earlier build decoded ~879 CRC-OK frames from a live 50 s capture; that
> capture was not kept, and the demodulator has been rewritten since, so
> the current demod has **not** run on a real antenna recording. The
> standalone `decode_frame` entry (raw with-parity frames, hard decision)
> still exists and is independent of how the bits were recovered.

## Pipeline

wideband IQ @ capture rate → `Ddc` to `CHANNEL_RATE` (2 samples/bit, bypassed
at an exact-rate capture) → `demod::FskDemod` (channel filter, differential
products, sync hunt, soft bits) → `fec` (Reed-Solomon with erasures on the
least reliable octets; uplink deinterleaves octets and their confidences) →
corrected payload → `UatDownlink::decode` /
`UatUplink::decode` → `UatMessage` → `to_message` → `xng_types::Message`.

`UatChannelDecoder::new(input_rate).process(&[Complex<f32>]) -> Vec<UatFrame>`
mirrors the ADS-B wideband interface (single 978 MHz signal, offset 0,
`level_dbfs()`). Each `UatFrame` carries the decoded `UatMessage`, the RS
symbols corrected, the with-parity wire bytes as sliced, the corrected
`payload`, and the burst level. `to_message(frame, freq, source)` maps it to a normalized
`Message` (`Mode::Uat`, `crc_ok = true` since the frame passed RS, the
corrected count surfaced as `fec_corrected`, `rssi_db` = the channel level,
and `MessageBody::Uat { kind: "adsb"|"fisb", details: <decoded JSON> }`).

Below the front-end, `decode_frame(raw)` dispatches purely by frame length:

| Raw length | `UatFrameKind` | FEC | Decoder |
|---|---|---|---|
| 30 B | `DownlinkShort` | RS(30,18) | `UatDownlink` (18-byte payload) |
| 48 B | `DownlinkLong` | RS(48,34) | `UatDownlink` (34-byte payload) |
| 552 B | `Uplink` | 6× RS(92,72) interleaved | `UatUplink` (432-byte MDB) |

Constants: `UAT_FREQUENCY_HZ` = 978 000 000 (single channel);
`UAT_BIT_RATE` = 1.041667 Mbit/s nominal; `CHANNEL_RATE` = 2 × bit rate
(≈2.083 MS/s, ~2 samples/bit); `CHANNEL_PASSBAND_HZ` = 625 000 (one-sided,
covers the h≈0.6 ±312.5 kHz CPFSK deviation). `UatMessage` boxes both variants
so the enum stays small.

`Message::raw` is the frame as it was sent (`fec::encode_frame` over the
corrected payload), not as it was sliced: a frame only soft decision could
save would not decode again from the sliced octets, and two receivers of one
frame agree on it. `fec::strip_parity` gives the payload back.

## Outputs in dump978's formats (`src/outputs/uat.rs`)

`--uat-raw` (dump978's port 30978) and `--uat-json` (30979) serve what
dump978-fa serves, so a feeder built for dump978 takes UAT from xng: readsb
(`uat_in`) and PiAware's faup978 read the raw port, AirNav's rbfeeder the JSON.
Raw carries downlinks and uplinks, JSON downlinks only, as in dump978. Run
over the 51 frames in `tests/data/uat_frames.txt`, modulated and decoded
again, the raw port returned all 51 payloads, faup978 accepted the stream, and
readsb listed the same aircraft and address types as from dump978's own
lines. rbfeeder itself has not been tried.

`--sbs` and `--beast` also carry UAT aircraft, converted to 1090 MHz form for
maps. A station that feeds ADS-B networks from `--beast` should set
`--mode-s-only`, which keeps those (and HFDL and ACARS positions) off both.

## Front-end / demod (`demod.rs`)

UAT is binary continuous-phase FSK at 1.041667 Mbit/s, h ≥ 0.6 (deviation
≈ ±312.5 kHz): a `1` is the upper tone, `0` the lower. A burst is a 36-bit
sync word then the FEC-coded block (no further line coding — recovered bits
are the RS codeword octets, MSB-first). There is no preamble; the sync word
is the first thing on the air. `FskDemod` works on soft values throughout:

- **Channel filter** — an 11-tap low-pass at ±650 kHz. The signal sits
  inside about ±600 kHz of the ±1.04 MHz the samples span; the rest is only
  noise. Worth about 1.5 dB on its own in the bench below.
- **Differential products** — `d[n] = x[n]·conj(x[n-1])`, kept complex and
  unnormalized: the angle is the phase step (carrier offset ± πh/2), the
  magnitude is the signal power, so a sample in a fade weighs less. A bit
  cell is the sum of the two products inside the bit, on a half-sample
  timing grid. (dump978 takes one phase difference per bit and discards the
  amplitude; the previous xng demod took `arg(d)` and tracked the carrier
  with a slow filter that needed a lead-in real bursts do not have.)
- **Sync hunt** — at every sample and both grid phases. (An uplink sync
  that matches before the whole uplink has arrived is set aside and retried
  when it has; the scan carries on past it.) A hard-bit shift
  register pre-gate (≤ 12 of 36 wrong, no carrier correction) keeps it
  cheap; a near match gets the real test. The two sync words (downlink
  `0xEACDDA4E2`, uplink `0x153225B1D`) are bit complements, so one pass over
  the 36 cells gives the sums over the `1` cells and the `0` cells for both;
  their bisector is the **per-burst carrier offset**, and the angle between
  them the tone spacing. A hit is ≤ 5 wrong cells after that correction.
  Hits at neighbouring timings are tried best first.
- **Soft bits** — `Im(cell · e^{-jθ})` per message bit, with θ re-estimated
  once from every sliced bit (decision-directed; the tone spacing comes from
  the burst's own data when both tones have ≥ 48 bits behind them, else from
  the sync word — an empty uplink is nearly all zeros).
- **RS gate** — the caller (`decode_burst` in `lib.rs`) runs the soft FEC
  and tells the demod whether the burst decoded. Only a decoded burst is
  skipped, so a false sync in noise cannot hide a real frame behind it
  (the old demod skipped a whole uplink length after any sync hit). An
  all-zero payload is refused: it is a valid RS codeword and exactly what a
  bare carrier slices to.

`modulate.rs` is the inverse (CPFSK-modulate a known frame to IQ) used only
to build synthetic-IQ tests; it is not on the receive path.

## FEC (`fec.rs`)

Reed-Solomon over GF(2⁸), primitive polynomial **p(x) = 0x187**
(x⁸+x⁷+x²+x+1), first consecutive generator root **α¹²⁰** — identical
field/root parameters to dump978's libfec call
`init_rs_char(8, 0x187, 120, 1, nroots, pad)`. Codec is the shared
`xng_dsp::rs::ReedSolomon` (Berlekamp–Massey + Forney).

All three UAT codes are **shortened** RS codes — the full 255-symbol code with
the leading high-degree symbols held at zero:

| Code | data | parity (nroots) | corrects | pad (255−n) |
|---|---|---|---|---|
| RS(30,18) downlink short | 18 | 12 | 6 sym | 225 |
| RS(48,34) downlink long | 34 | 14 | 7 sym | 207 |
| RS(92,72) uplink block | 72 | 20 | 10 sym | 163 |

- **Encode** (`encode_short`) feeds only the real data bytes — leading zeros
  never change the systematic remainder — and returns the parity octets in
  transmission order (highest-degree first).
- **Correct** (`correct_block`) virtual-zero-fills the front to 255, runs
  `rs.correct`, then strips the pad and parity. Returns the number of
  corrected symbols.
- **Soft decision** (`correct_block_soft`, `correct_downlink_soft`,
  `correct_uplink_soft`) — each octet carries a confidence (its weakest
  soft bit). Hard decision is tried first; if it fails, the 2, 4, 6, …
  least reliable octets are erased and errors-and-erasures decoding is
  retried. An erased octet costs one parity octet instead of two, so a
  block with `e` erasures still corrects `(nparity − e)/2` unknown errors.
  The budget stops at `nparity − 10` erasures (`ERASURE_RESERVE`: 2 for a
  short downlink, 4 for a long one, 10 per uplink block): spending every
  parity octet on erasures would let any word "decode". An erasure decode
  is also refused if it changed an octet, outside the erased set, that was
  received with above-median confidence: real errors sit on weak octets, a
  miscorrection does not care. For the
  uplink the confidences are **deinterleaved with the octets**, so a fade
  across consecutive octets becomes a few known-weak octets in each of the
  six blocks. The long downlink code is accepted only for a non-zero MDB
  type and the short code only for type 0 (dump978's rule).
- **Uplink** (`correct_uplink`) deinterleaves the 552-byte frame into six
  RS(92,72) blocks where frame byte `i*6 + b` belongs to block `b`
  (DO-282B §2.4.4.2 / dump978 `FEC::CorrectUplink`), corrects each, and
  concatenates the six 72-byte data sections → 432 bytes. `interleave_uplink`
  is the inverse, used to build test frames.

## Downlink ADS-B (`downlink.rs`) — MDB, DO-282B §2.2.4.5

Field offsets, scaling, and the payload-type → element-set mapping follow
dump978's `uat_message.cc` (`AdsbMessage`); the structured `UatDownlink`
mirrors its **"emit only present fields"** JSON shape (every optional field is
`skip_serializing_if` so it appears only when the element is present and
carries data). Bit addressing is 1-based MSB-first `(byte, bit)` via
`BitReader`, matching DO-282B's field tables and dump978's `RawMessage::Bits`.

### HDR (§2.2.4.5.1)

`payload_type` = bits(1,1..1,5) (the MDB type); `address_qualifier` =
bits(1,6..1,8); `address` = bits(2,1..4,8) (24-bit, formatted 6 hex digits).

**Payload type → element set** (DO-282B Table 2-10, `match payload_type`):

| Type | Elements decoded |
|---|---|
| 0 | SV |
| 1 | SV + MS + AUX-SV |
| 2 | SV + AUX-SV |
| 3 | SV + MS + TS (TS @ byte 30) |
| 4 | SV + TS (TS @ byte 30) |
| 5 | SV + AUX-SV |
| 6 | SV + TS (TS @ byte 25) + AUX-SV |
| 7–10 | SV only |
| 11–31 | HDR only |

### State Vector (`decode_sv`)

- **Position**: raw lat bits(5,1..7,7), raw lon bits(7,8..10,7), each ×
  360/2²⁴; lat > 90 ⇒ −180, lon > 180 ⇒ −360; emitted (rounded to 5 dp) only
  when lat/lon/NIC are non-zero.
- **Altitude**: raw bits(11,1..12,4); when non-zero, (raw−41)×25 ft, routed by
  bit(10,8) to `geometric_altitude` or `pressure_altitude`.
- **NIC**: bits(12,5..12,8) (always emitted).
- **A/G state**: bits(13,1..13,2) → `airground_name` (airborne / supersonic /
  ground / reserved).
- **Airborne (0) / supersonic (1)**: N/S and E/W velocity (sign + magnitude,
  ×4 multiplier in supersonic), `ground_speed` = √(n²+e²), `true_track` =
  atan2(e,n); vertical velocity (raw−1)×64 ft/min routed by `vv_src`
  (geometric / barometric).
- **On ground (2)**: `ground_speed` (raw−1); track-or-heading-type
  bits(14,7..14,8) → `true_track` / `magnetic_heading` / `true_heading` from a
  ×360/512 angle; **aircraft size** (length/width) from DO-282B Table 2-35
  16-entry table; **GPS antenna offset** lateral/longitudinal (and the
  "offset applied" flag).
- **Address-qualifier tail**: for ADS-B/vehicle/fixed-beacon (0/1/4/5),
  `utc_coupled` + `uplink_feedback`; for TIS-B/ADS-R (2/3/6), `tisb_site_id`.

### Mode Status (`decode_ms`, type 1/3)

Base-40 packed **callsign / flightplan-id** (alphabet
`"0123456789…XYZ *??"`, trailing spaces and code-37 `*` trimmed); bit(27,7)
selects callsign vs. flightplan-id (the latter validated as four octal
digits — a squawk). `emitter_category` rendered as e.g. `A2`. Then
`emergency`, `mops_version`, `sil`, `transmit_mso`, `sda`, `nac_p`, `nac_v`,
`nic_baro`; `capability_codes` (uat_in / es_in / tcas_operational),
`operational_modes` (tcas_ra_active / ident_active / atc_services),
`sil_supplement`, `gva`, `single_antenna`, `nic_supplement`.

### Auxiliary State Vector (`decode_auxsv`, type 1/2/5/6)

Secondary altitude bits(30,1..31,4), (raw−41)×25 ft, routed to the *other*
altitude type vs. the SV (bit(10,8) inverted relative to the SV).

### Target State (`decode_ts`, type 3/4 @ byte 30, type 6 @ byte 25)

Selected altitude (MCP/FCU vs. FMS by the SAT bit, (raw−1)×32 ft); barometric
pressure setting 800 + (raw−1)×0.8 hPa; selected heading (signed, ×180/256);
`mode_indicators` (autopilot / vnav / altitude_hold / approach / lnav) when
the mode-bit-present flag is set.

`to_json()` serializes the struct directly (no transport/metadata wrapper).

## Uplink FIS-B (`uplink.rs`) — ground MDB, DO-282B §2.2.4.6 / DO-358

432-byte corrected MDB. Field offsets, the information-frame header, the
FIS-B APDU header, the time options, and segmentation flags follow dump978's
`legacy/uat_decode.c` (`uat_decode_uplink_mdb` / `uat_decode_info_frame`) —
the legacy decoder is the reference that actually decodes FIS-B contents.

### MDB header (`UatUplink`)

- **Site position**: 24-bit lat (mdb[0..2]) and lon (mdb[2..5]) each ×
  360/2²⁴ with the same >90/>180 wrap; decoded **regardless** of the
  `position_valid` flag (mdb[5]&1) — dump978's behaviour.
- `utc_coupled` (mdb[6]&0x80), `app_data_valid` (mdb[6]&0x20),
  `slot_id` (mdb[6]&0x1f), `tisb_site_id` (mdb[7]>>4).

### Information frames (`InfoFrame`)

When `app_data_valid`, walk the 424-byte application area: each frame is a
9-bit length (`(app[pos]<<1)|(app[pos+1]>>7)` & 0x1ff) + 4-bit `frame_type`
(app[pos+1]&0x0f) + `length` payload bytes. Stop on a zero-length type-0
frame, on overrun, or at 256 frames (`MAX_INFO_FRAMES`, dump978's cap).
`frame_type` 0 = FIS-B APDU, 15 = TIS-B/ADS-R Service Status; only type 0 is
parsed into a `FisbProduct`.

### FIS-B APDU (`parse_fisb`, `FisbProduct`)

Type-0 frames ≥ 4 bytes. Flags from data[0]: `a_flag` (Application
Method/AID present, 0x80), `g_flag` (geometric overlay, 0x40), `p_flag`
(position present, 0x20); `product_id` = `((data[0]&0x1f)<<6)|(data[1]>>2)`;
`s_flag` (segmentation, data[1]&0x02). **Time option** `t_opt` =
`((data[1]&1)<<1)|(data[2]>>7)` selects the `ProductTime` layout and payload
start:

| t_opt | Fields | Payload start |
|---|---|---|
| 0 | hours, minutes | byte 4 |
| 1 | hours, minutes, seconds | byte 5 |
| 2 | month, day, hours, minutes | byte 5 |
| 3 | month, day, hours, minutes, seconds | byte 6 |

`product_name` comes from the FAA AC 00-63B / DO-358 product table
(`dlac::product_name`). When the product is DLAC-text
(`is_dlac_text`: ids 20–27, 411, 412, 413), the payload is DLAC-decoded and
split into `reports`; otherwise `reports` is empty and the raw APDU payload is
kept (not serialized).

With the S flag, a 28-bit segmentation header follows the time (product
file id 10 bits, file length 9, APDU number 9; fisb-decode
`decodeApduHeader`) and is reported as `segment`. A segmented APDU is one
piece of a larger product file; its payload is kept but not decoded on its
own, and the pieces are **not reassembled**.

### Graphical products (`fisb.rs`)

- **NEXRAD global block** (63 regional, 64 CONUS) → `nexrad`: scale
  (0/1/2 = bins ×1/×5/×9), and `blocks`, each with its number, north and
  west edge, height and width in degrees, and for a run-length block the
  128 intensity digits (32 west→east × 4 north→south). The empty-block
  form (a bitmap of blocks with no echoes along one ring of latitude)
  expands to one block each without `bins`; `fill` says what every bin of
  those is (0 regional, 1 CONUS). Layout from dump978's legacy
  `extract_nexrad.c`, except the bitmap length, which counts the octets
  after the one that carries it (fisb-decode; the extractor is one short),
  and the two-number step of the wide blocks north of 60°.
- **Text with graphic overlay** (8 NOTAM/TFR, 11 AIRMET, 12 SIGMET, 13 SUA,
  14 G-AIRMET, 15 CWA, 16/17 TRA/TMOA) → `overlay`: record format 2 gives
  `text_records` (report number and year, active flag, the DLAC text);
  format 8 gives `graphic_records` (report number, label, object type and
  status, start/stop time, geometry `polygon` / `prism` / `point` /
  `polyline` with MSL or AGL altitudes, and the vertices: lat/lon/altitude,
  or for a circular prism the two centres, floor, ceiling and radii in NM).
  A TFR ring or an AIRMET outline is therefore available as coordinates;
  the dashboard does not draw them yet. Layout from fisb-decode
  `apdu_twgo.py`.
- **Service Status** (info frame type 15) → `service_status`: the aircraft
  the ground station is sending TIS-B/ADS-R traffic for.

Lightning, cloud tops, icing, turbulence and the CONUS-wide graphical
products other than 64 are still named only.

### DLAC text + product table (`dlac.rs`)

- **DLAC** ("Document Library and Application Codes") packs six bits per
  character, four chars per three bytes, via a 4-state step machine
  (`decode_dlac`) — a faithful port of dump978's `decode_dlac` including the
  quirk that **step 2 does not advance** the byte index. Code **28 is a TAB
  control**: the *following* code is the run-length of spaces to emit. The
  64-entry alphabet carries A–Z, 0–9, punctuation, and control codes
  (ETX 0x03, SUB 0x1a, RS 0x1e, LF). No fixed length is required — it decodes
  the whole payload.
- **`split_text_reports`** splits decoded text on RS (0x1e) / ETX (0x03) and
  peels up to three leading space-delimited tokens as type / location / time
  (DO-358 generic textual), the rest as body — mirroring dump978's
  product-413 handling.
- **`product_name`** is the full FAA/DO-358 product-id table (METAR/SPECI,
  TAF, SIGMET, AIRMET, PIREP, Winds & Temps Aloft, NOTAM, D-ATIS, NEXRAD
  regional/national/individual, echo tops, lightning, system/operational/
  ground-station status, the generic raster/text/vector/symbolic APDU formats,
  proprietary FISDL/WSI, …; unknown → `"unknown"`).

## Sourcing / oracles

dump978 is the bit-layout **and** test oracle. It is BSD-2 (modern) / GPL-2
(legacy); **no source was copied** — the layouts were re-expressed in Rust,
and the legacy `uat2text` and modern `uat_message.cc` were *built and run* on
this machine to generate the expected test values. These crates verify against
an external decoder, never a self-loopback.

| Fact | Oracle | How verified |
|---|---|---|
| RS poly/root, nroots, pads, uplink deinterleave | dump978 `uat_protocol.h` / `fec.cc` | parameters match `init_rs_char(8,0x187,120,1,…)` |
| RS parity octets (short + long) | libfec `encode_rs_char` (built/run here) | crate's 12/14 check octets equal libfec's for two real payloads |
| Downlink field offsets / scaling / element map / base-40 / JSON shape | dump978 `uat_message.cc` `AdsbMessage::ToJson` | two real `sample-data.txt` frames decode byte-for-field equal (incl. callsign `N5130E`) |
| Uplink MDB layout, info-frame header, APDU header, time options, DLAC, product ids | dump978 `legacy/uat_decode.c` (`uat2text`) | one real 432-byte MDB: site pos, slot/site id, NOTAM (prod 8) framing + time, three product-413 Winds-Aloft reports (RKS/BAM/PRC, 250000Z) |
| DLAC alphabet + TAB run-length + step machine | dump978 `decode_dlac` | a `METAR` word and a TAB-run sequence decode identically |
| Product names | FAA AC 00-63B / DO-358 via dump978 `get_fisb_product_name` | table values asserted |
| NEXRAD block numbering, empty-block bitmap | dump978 legacy `extract_nexrad` (built from git history, run here); bitmap length per fisb-decode `apdu_global_block.py` | every one of the 720 blocks it prints for the 200 NEXRAD APDUs in `sample-data.txt` is in xng's output (65 pinned in `tests/data/`). xng prints 1342: the extractor counts the bitmap one octet short, dropping the last octet and, for a length of 0, the header block. All 200 payloads are `4 + length` octets long, which settles it |
| NEXRAD run-length form | `extract_nexrad.c` (read) | **no reference line**: the sample has no block with echoes; one hand-built block is tested |
| Text/graphic overlay records, segmentation header, Service Status | fisb-decode `apdu_twgo.py`, `apdu_frame.py`, `service_status_frame.py` (read, **not run**) | internal agreement on real frames: SIGMET polygon vs the fixes its own text names, NOTAM point vs its airport, segments numbered 1–3 of 3, Service Status address = the receiving aircraft |

Decode-core test vectors are real off-air UAT from dump978's published
`sample-data.txt` (GA traffic near KPAO). `tests/vectors.rs` has 14 tests:
9 oracle-anchored decode-core / FEC tests, plus 5 demod tests suffixed
`_synth_iq` / `to_message_emits_uat_adsb_variant` that exercise the new
front-end. Unit tests also live in `bits.rs` / `dlac.rs`.

## Validation

- **Decode core + FEC** — oracle-anchored against dump978 (table above);
  these are the strong guarantees.
- **Sensitivity, head-to-head with dump978-fa (generated signal)** —
  `bench/uat-compare.sh` builds dump978-fa at a pinned commit and runs both
  decoders on the same CU8 file. The file is **not an antenna recording**:
  `examples/uat_synth.rs` re-modulates the 1143 real frames of dump978's
  `sample-data.txt.gz` (439 downlinks, 704 uplinks) with a random
  modulation index (0.60–0.68), carrier offset (±25 kHz) and timing per
  burst, a smoothed frequency pulse, a two-bit power ramp and nothing else
  ahead of the sync word, white noise and 8-bit samples. (With `--lead 0`
  the ramp falls on the first two sync bits instead; seed 1 then gives
  xng 1143 / 1142 / 1105 / 947 and dump978-fa 744 / 57 / 5 / 0 at
  8 / 6 / 5 / 4 dB, so the result does not depend on the carrier-only
  ramp.) Correct frames (payload equals one that was sent) / false
  frames, two seeds, SNR = burst power over noise power in the 2.083 MHz
  sample band (Eb/N0 is 3 dB higher):

  | SNR | xng | dump978-fa |
  |---|---|---|
  | 30 dB | 1143, 1143 | 1141, 1141 |
  | 12 dB | 1143, 1143 | 1141, 1141 |
  | 9 dB | 1143, 1143 | 1118, 1117 |
  | 8 dB | 1143, 1143 | 743, 733 |
  | 7 dB | 1143, 1143 | 219, 223 |
  | 6 dB | 1142, 1142 | 52, 48 |
  | 5 dB | 1105, 1101 | 7, 5 |
  | 4 dB | 919, 916 | 0, 0 |
  | 3 dB | 242, 252 | 0, 0 |
  | noise only | 0 false | 0 false |

  Neither decoder printed a false frame in this sweep, and xng printed none
  in a further 27,000 bursts at 2 to 5 dB (six seeds). xng holds half the
  frames to about 3.5 dB, dump978-fa to about 7.7 dB: roughly 4 dB. The
  demod this replaces decoded 447 of the 1143 at 30 dB and 385 at 9 dB (on
  an earlier cut of the file, with two more bit periods of carrier ahead
  of the sync word): it lost nearly every uplink, because its carrier
  tracker needed a lead-in a transmitter does not send. With the
  receiver's sample clock off by ±60 ppm the 6 dB result is unchanged to
  within 5 frames (`uat_synth --ppm`); at 100 ppm xng drops about 5%.

  An earlier setting of the erasure decoder (8 parity octets held back, no
  check on which octets were changed) was about 1% more sensitive at 4 dB
  but let through roughly one miscorrected frame per 3,000 bursts at 3 to
  4 dB; the reserve of 10 and the confident-octet check removed them.

  What this does and does not show: both decoders read identical bytes,
  and the frames are real, but the channel is a model. Real captures add
  multipath, co-channel bursts (a ground station under an aircraft) and
  receiver spurs, which are not modelled. The comparison should be
  repeated on an antenna recording (`bench/uat-compare.sh FILE.cu8`,
  `rtl_sdr -f 978000000 -s 2083334`).
- **CI gate** — `bench/run.sh` generates 408 bursts from the 51 frames in
  `tests/data/uat_frames.txt` at 5 dB and requires ≥ 350 frames
  (`uat_synth_5db`; xng decodes 379, dump978-fa 1), and requires zero
  frames from the same run 40 dB under the noise (`uat_noise_max`).
- **Front-end tests** — `tests/soft.rs`: all 51 fixture frames back to back
  without a lead-in, each at its own carrier offset and level, in noise,
  decode once each and nothing else; a bare carrier and noise decode
  nothing; a 78-octet fade in an uplink decodes with erasures where hard
  decision fails; 2000 random blocks with random confidences never decode.
  The older `*_synth_iq` tests in `tests/vectors.rs` still pass.
- **Real off-air** — none in the repo and none with the current demod (see
  STATUS above).

## Limitations / deferred

- **No antenna recording.** Sensitivity is proven against dump978-fa only
  on a generated signal. A real 978 MHz capture belongs in xng-corpus
  under `iq/uat/` and in the bench.
- **Speed.** The demod runs at about 4× real time on one x86 core (5 s of
  samples in 1.1 s); dump978-fa is several times faster. Fine on a PC,
  untested on a Raspberry Pi class board.
- **No timing tracking inside a burst.** Fine to ±60 ppm of receiver clock
  error; at 100 ppm long uplinks start to fail near the threshold.
- **On-ground SV and Target State unpinned.** `sample-data.txt` carries only
  airborne GA downlinks, so the on-ground branch (ground speed,
  track-or-heading, aircraft size, GPS antenna offsets) and the Target-State
  element are **ported faithfully from `uat_message.cc` but have no pinned
  reference vector** — and no loopback test was fabricated for them.
- **FIS-B graphics are decoded, not drawn.** NEXRAD blocks and overlay
  shapes are in the JSON; the dashboard has no weather or TFR layer.
  Segmented products are not reassembled. Overlay records are not pinned
  to a reference decoder's output (see *Sourcing*), and the NEXRAD
  run-length form has no reference line. Products 70/71/84/90/91/103
  (icing, turbulence, cloud tops, lightning) are named only.

## Dashboard / output

- The console line for a FIS-B uplink lists each product it carries: the
  NEXRAD block count, an overlay's shape and vertex count, or the first
  line of a report.
- UAT downlinks (`kind: "adsb"`) plot as **aircraft** on the HTTP dashboard
  and **merge with 1090 ADS-B by ICAO** (`src/outputs/http.rs`), so an
  aircraft seen on both links is one track with two sources (`adsb` + `uat`).
- The console renderer prints `UAT ADSB` / `UAT FISB` lines; the JSON outputs
  carry the `MessageBody::Uat { kind, details }` body.

### 1090-ES re-synthesis for raw-Beast consumers (XM-2.2, NEW-P0-1.3)

A UAT 978 state vector has no native 1090 frame, so a raw-Beast / readsb
consumer (tar1090, aggregators) that does not read SBS or `aircraft.json`
would never see it. To bridge that, the UAT `kind: "adsb"` fix is
**re-synthesized onto 1090 extended squitters** — the same trick `uat2esnt`
uses — by `xng_mode_adsb::synth` (`crates/xng-mode-adsb/src/synth.rs`), wired
in `src/outputs/beast.rs` (`format_beast`).

The synth source (`EsSource`) is picked from the UAT `address_qualifier`
(`aircraft_fix` in `src/outputs/aircraft.rs`), so the source class survives
onto 1090:

| UAT `address_qualifier` | `EsSource` | Downlink format / CF |
|---|---|---|
| `tisb_icao`, `tisb_trackfile` | `TisB` | **DF18, CF=2** (fine TIS-B) |
| `adsr_other` | `AdsR` | **DF18, CF=6** (ADS-R rebroadcast) |
| anything else (native ADS-B) | `Adsb` | **DF17, CA=5** |

`synth_frames` emits, per fix: the **even+odd airborne-position pair** (TC11,
both needed for a receiver to globally CPR-decode), a **callsign** frame
(TC4) when present, and a **ground-velocity** frame (TC19 subtype 1) when a
*true* ground speed + track are present (an airspeed-only fix encodes no
ground vector). Each frame appends a clean 24-bit Mode S parity.

Every encoder is the inverse of a `crate::decode` function and is **round-
trip-verified through this crate's own (benchmark/oracle-validated) decoder**
in `synth.rs`'s tests — position through `cpr_global_airborne`, callsign
through `IDENT_CHARSET`, velocity through `decode::velocity` — not by self-
consistency. Altitude is encoded by searching the real decoder for the AC12
field that reproduces it (`encode_alt12`), so there is no hand-rolled bit
layout to get wrong. The receive-side `decode_frame` is unaffected; this is a
transmit-only re-emission for downstream 1090 tooling. (HFDL position fixes
ride the same path, always as native `Adsb`.)

## Gotchas

1. Length-dispatched FEC: 30/48/552 raw bytes pick short/long/uplink; the MDB
   type in the header would also disambiguate downlink, but `decode_frame`
   goes by length.
2. Shortened RS: encode feeds only the real data bytes; correct virtual-
   zero-fills the front to 255 and strips the pad.
3. Uplink interleave is byte-of-six: frame byte `i*6 + b` → block `b`.
   The soft decoder deinterleaves the per-octet confidences the same way.
4. DLAC step 2 does **not** advance the byte index, and TAB (code 28) makes
   the *next* code a space run-length — both ported quirks of dump978.
5. AUX-SV altitude is the *opposite* type (geo vs. pressure) to the SV's,
   keyed by the same bit(10,8).
6. dump978 decodes uplink site lat/lon even when `position_valid` is clear;
   the crate matches that.

## Key references

- **RTCA DO-282B** — UAT MOPS: short/long downlink payloads, HDR, SV / MS /
  AUX-SV / TS elements, 432-byte uplink MDB + FIS-B framing, RS FEC.
- **FAA AC 00-63B / RTCA DO-358** — FIS-B product list, DLAC 6-bit text
  products.
- **FlightAware dump978** (`github.com/flightaware/dump978`) — bit-layout +
  test oracle: `uat_protocol.h`, `fec.cc` (FEC); `uat_message.cc` /
  `uat_message.h` (downlink); `legacy/uat_decode.c` (uplink FIS-B / DLAC /
  product table). BSD-2 / GPL-2; built and run as an oracle, not vendored.
- **rand-projects/fisb-decode** (BSD-2-Clause-Patent) — layout reference for
  the text/graphic overlay records, the segmentation header and the Service
  Status frame; read, not run, not copied.
- Shared DSP: `xng_dsp::rs::ReedSolomon`, `xng_dsp::Ddc`.
- `crates/xng-mode-uat/PROVENANCE.md` — sourcing policy, FEC notes, the IQ
  front-end + synthetic-IQ validation, and the runtime-wiring scope.
