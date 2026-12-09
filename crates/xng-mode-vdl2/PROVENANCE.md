# Provenance — xng-mode-vdl2

Clean-room implementation. Sources used (protocol facts and standards text
only; **no code, tables or text from dumpvdl2/vdlm2dec (GPL) were used**;
dumpvdl2 is only a reference to compare decodes against):

- ICAO Annex 10 Volume III Part I, Chapter 6 (§6.4.2–6.4.3, Tables
  6-1..6-4, Figures 6-1/6-2): D8PSK Gray mapping, burst structure (5-symbol
  ramp, 16-symbol unique word, reserved symbol, 17-bit transmission length,
  (25,20) header FEC with its H matrix), scrambler (x^15+x+1, initial state
  1101001010110 01, additive, starts after the unique word), RS(255,249)
  over GF(2^8) with p(x)=x^8+x^7+x^2+x+1 and generator roots α^120..α^125,
  shortening rules (≤2 octets: no FEC; 3–30: 2 of 6 checks; 31–67: 4;
  ≥68: 6), and the c×255 column-interleaver.
- ETSI EN 301 841-1 V1.4.1 and EN 301 841-2 V1.2.1 (freely published):
  AVLC frame structure per ISO/IEC 13239 (flags, bit stuffing, 16-bit FCS),
  4+4 octet address fields (27-bit DLS addresses, A/G and C/R bits, address
  type codes), control field repertoire.
- ISO/IEC TR 9577 conventions and public ecosystem documentation (Wiley
  air-ground data link text excerpt, GE patent US2016/0134682A1): AVLC
  information fields beginning 0xFF carry ACARS (AOA), followed by the
  classic SOH-prefixed ACARS block; 0x81/0x82/0x83 mark CLNP/ES-IS/IDRP.
- Textbook DSP and coding theory (D8PSK demodulation, Berlekamp-Massey
  errors-and-erasures decoding).

Spec-derived self-test vectors encoded in the test suite: unique-word
phase sequence, first 48 scrambler keystream bits, header-FEC parity for
TL ∈ {1, 100, 1000, 131071}, AVLC FCS residue.

Items flagged for live-capture verification (free spec ambiguity):
which 2/4 of the 6 RS check octets are transmitted for short rows
(assumed: first by transmission order). The AVLC FCS octet order is now
pinned to little-endian (low octet transmitted first) per ISO/IEC 13239
§4.4 — confirmed against the off-air fixture, which decodes only under
little-endian, and consistent with dumpvdl2's GOOD_FCS=0xF0B8 residue
check. The earlier "accept either order" behaviour was dropped to remove
a false-accept path (the byte-swapped FCS matched ~1 bad frame in 65536).

## Off-air validation (2026-06)

Validated against the sigidwiki VDL-M2 IQ recording (CC BY-SA, 46.9 s,
Amsterdam area; the capture's I/Q convention is inverted — dumpvdl2
2.6.0 also decodes nothing until the spectrum is conjugated). With
dumpvdl2 as ground truth (41 frames), two real-signal fixes:

1. **Quarter-sample UW timing refinement** (the broad differential-peak
   bias seen on HFDL): a 1-2 sample error at 4.76 samples/symbol
   degrades every later symbol decision, failing the header FEC or RS.
2. **Consistency gate relaxed 0.25 → 0.01·mean**: symbol-spaced
   interpolations legitimately dip on phase transitions, and the strict
   gate rejected most real preambles (2 frames decoded vs 11 after).
   The remaining weak gate still kills burst-edge false locks, and a
   false lock that passes the header FEC with a bogus length no longer
   swallows the real burst (re-hunt resumes at the false UW start).

Result: 11 frames decoded including CRC-valid ACARS from HB-IJW
(label B9, /EHAM.TI2/...) and TC-JRA, plus AVLC supervisory traffic —
all also present in dumpvdl2's output. dumpvdl2 decodes 41 frames from
the same file; the gap is acquisition sensitivity (proper symbol-timing
recovery is the planned follow-up). A 6 s slice is vendored as a CI
fixture (tests/data/, attributed) guarded by tests/offair.rs.

## Sensitivity investigation round 2 (2026-06)

Fixed a decode livelock: a burst whose RS decode failed was re-hunted
from one sample past its UW, deterministically re-refined to the same
position, and retried — ~1700 times per burst, escaping only when the
(symmetric) noise-floor EMA rose above the burst. The retry storms also
consumed the timeline so later bursts were never hunted. The demod now
remembers the last RS-failed UW position and skips past it on
re-detection. Result: every burst in the sigidwiki capture that passes
the header now also passes RS (14 bursts, 0 RS row failures), and the
wasted work is gone.

Remaining gap to dumpvdl2 on the same capture: four ground-station XID
bursts decode RS-"clean" but fail the AVLC FCS — running dumpvdl2's
exact destuffing algorithm over our post-RS bits fails identically, so
the corruption is upstream: our symbol decisions carry enough errors
that RS (at capacity, fixed=3 on k=6 rows) miscorrects into a nearby
codeword. Phase-gain and sampling-offset sweeps are already at their
optima; closing this needs a matched filter + symbol-timing tracking in
the demod (planned).

## Coherent preamble sync (2026-06, demod v2 step 1)

The UW hunt's quarter-sample differential refinement is replaced by a
coherent joint fit (dumpvdl2's sync in least-squares form): over a fine
timing grid, the unwrapped per-symbol phase trajectory of all 16 UW
symbols is compared against the known cumulative UW phase ramp and fit
to residual ≈ a + b·k, weighted by sample energy. The minimum-cost grid
point yields timing and the per-symbol CFO (b) jointly — far less noisy
than the differential correlation argument, which uses 15 transitions
non-coherently. Off-air result: 13 frames (from 10), including the
ground-station XID bursts whose symbol errors previously drove RS into
miscorrection. Remaining gap to dumpvdl2 is hunt trigger sensitivity on
the weakest bursts.

## AVLC structured bodies + XID parameters (2026-06)

Non-ACARS frames emit structured bodies (addresses, control, payload
class) — all from the existing EN 301 841-2 clean-room parse. The XID
parameter walk (FI octet, GI/GL groups, PI/PL/PV) follows ISO/IEC 8885
as cited by EN 301 841-2; the VDL private parameter set names
(connection-management, destination-airport, autotune-frequency, ...)
are from ICAO Doc 9776 (public manual). Values are rendered as hex plus
printable text where applicable; binary parameter layouts we have not
verified against the spec are deliberately left as hex rather than
guessed. ATN payloads are labeled by IPI per ISO TR 9577 (0x81 CLNP,
0x82 ES-IS, 0x83 IDRP).

## ATN transport (2026-06)

X.25 packet layer (ISO/IEC 8208: GFI/LCN, data with M-bit, call/clear
with causes, supervisory), CLNP full header (ISO/IEC 8473: NLPID 0x81,
type, NSAP addresses), and COTP TPDU identification (ISO/IEC 8073)
implemented clean-room from the public ISO framings as profiled by
ICAO Doc 9776/9705 — dumpvdl2 (GPL) was not consulted for this module.
X.25 M-bit sequences reassemble per logical channel before network-
layer parsing. ATN's LREF/deflate-compressed CLNP variants are labeled
but deliberately left as hex (layouts not yet verified against the
spec). XID ground-station list parameters decode as AVLC addresses via
the standard EN 301 841-2 address parser (see the XID completion note
below).

## XID parameter completion (2026-06, VDL2-3)

The VDL-private parameter-set table (group 0xF0) was completed and
corrected. The earlier table mis-numbered every entry in the 0x40–0x49
range (e.g. it labelled 0x42 "destination-airport" — that is parameter
0x83; 0x42 is Timer T4). The corrected numbering and the added IDs
(autotune-frequency 0x40, replacement-GS 0x41, T4 0x42, MAC-persistence
0x43, counter-M1 0x44, TM2 0x45, TG5 0x46, T3min 0x47, GS-address-filter
0x48, broadcast-connection 0x49, modulation-support 0x81, alternate-GS
0x82, destination-airport 0x83, aircraft-location 0x84, frequency-
support-list 0xC0, airport-coverage 0xC1, nearest-airport-id 0xC3,
ATN-router-NETs 0xC4, system-mask 0xC5, TG3 0xC6, TG4 0xC7, GS-location
0xC8) plus the public ISO 8885 HDLC parameter set (group 0x80: 0x01–0x0B)
were cross-checked against the *parameter-ID dictionary* in dumpvdl2's
`xid.c` (`xid_vdl_params` / `xid_pub_params`) — protocol facts (the
integer→name assignment and the frequency encoding), not code or
formatter text. The 2-octet VDL2 frequency field (autotune 0x40 and each
frequency-support-list entry) decodes to MHz via the SARPs encoding
`freq_khz = (raw12 + 10000)·10`, rounded up to the next 25 kHz step, with
the modulation-support nibble in the top 4 bits; timer/counter parameters
also decode to a big-endian integer alongside the preserved raw hex.
Address-list parameters (replacement-GS 0x41, GS-address-filter 0x48,
alternate-GS 0x82, system-mask 0xC5) decode as 4-octet AVLC addresses.

## IDRP + ES-IS completion (2026-06, VDL2-6)

The IDRP (ISO/IEC 10747) decoder gained the sixth BISPDU type RIB-REFRESH
(type 6), the OPEN PDU body's reliably-framed leading fields (version,
hold-time, max-PDU-size, source RDI — the variable RIB-Atts-Set /
Confed-IDs / auth-mech tail stays in raw hex), the credit-offered/avail
header octets, and named ERROR code + subcode text. The ES-IS (ISO/IEC
9542) decoder now parses the trailing option TLVs on ESH/ISH PDUs:
Mobile-Subnetwork-Capabilities (0x81), ATN-Data-Link-Capabilities (0x88),
Priority (0xCF), and Security (0xC5). The BISPDU-type number (6), the
error-code/subcode dictionaries, and the ES-IS option-type IDs/names were
cross-checked against dumpvdl2's `idrp.c`/`idrp.h` and `esis.c` — protocol
facts (the integer→name assignments) only, not code or formatter text.

## X.25 completion (2026-06, VDL2-4)

The X.25 (ISO/IEC 8208) packet decoder gained RESTART-REQUEST (0xFB,
carrying cause + diagnostic) and RESTART-CONFIRM (0xFF) — previously
dropped — and now resolves the clearing/reset/restart cause and the
diagnostic code to text. Three separate cause tables (clear/reset/restart,
ITU-T X.25 Table 5-7) and one ~150-entry diagnostic table (X.25 Annex E +
ISO 8208 + ICAO Doc 9705 Table 5.7-3 / Doc 9880 extensions) are applied;
RESET-REQUEST now captures its cause + diagnostic too (it previously
carried neither). The X.25 Table 5-7 rule that a cause octet with bit 8
set carries the remote DTE's lower bits is honoured by normalising the
lookup key to 0. The packet-type constants (RESTART 0xFB/0xFF, DIAG 0xF1)
and the cause/diagnostic dictionaries were cross-checked against
dumpvdl2's `x25.c`/`x25.h` — protocol facts only, not code or formatter
text. Facility codes remain numeric (facility naming was out of this
task's scope).

## ATN-B1 CPDLC + CM (2026-06)

Protected-mode CPDLC (ProtectedAircraftPDUs/ProtectedGroundPDUs,
ATCUplink/DownlinkMessage header, the full 238/114 element tables with
standard phraseology) and CM logon-request decode implemented from the
ICAO Doc 9880/9705 ASN.1 modules, vendored as spec text in docs/asn1/
(obtained via Wireshark's transcription of the ICAO standard — module
text only; neither Wireshark's nor dumpvdl2's generated/dissector code
was consulted). Unaligned PER (X.691) hand-walked as for FANS-1/A.
v1 decodes element identity + phraseology; argument value rendering is
the planned follow-up. Validated with synthetic UPER vectors built
bit-by-bit from the module (WILCO downlink, CLIMB-TO uplink, CM logon).

## ATN-B1 CPDLC argument values (2026-06)

Argument readers for the common element types (Level with feet/meters/
FL/metric-FL variants, Time, Position incl. fix/navaid/airport/lat-lon,
Speed in all seven units, Degrees, Direction, and their two-component
compounds) implemented from the same vendored Doc 9880 module; decoded
values render into the module's phraseology templates ("CLIMB TO
FL360"). Elements whose argument type is not yet supported stop the
walk explicitly (sizes unknown), matching the staged FANS approach.

## ATN-B1 CPDLC argument coverage extension (2026-06, VDL2-1.1)

The CPDLC argument-type walk was extended from ~22 supported types to ~63
so the element walk no longer stops at the first previously-unsupported
argument. Added readers (all from the vendored Doc 9880 ASN.1 module
`docs/asn1/atn-cpdlc.asn`, unaligned PER per ITU-T X.691):

- **Frequency** CHOICE (HF kHz / VHF·0.005 MHz / UHF·0.025 MHz / 12-digit
  SAT NumericString) and the UnitNameFrequency, PositionUnitNameFrequency,
  TimeUnitNameFrequency compounds (UnitName = facilityDesignation +
  optional facilityName + facilityFunction enum).
- **Altimeter** CHOICE (english in·0.01 / metric hPa·0.1), and the
  FacilityDesignation, Facility (noFacility | designation),
  FacilityDesignationAltimeter, FacilityDesignationATISCode compounds.
- **Code** (4×octal squawk), **ATISCode** (single IA5 char), **FreeText**
  (IA5 1..256), **VersionNumber** (INTEGER 0..15).
- The ENUMERATED arguments **TrafficType**, **ClearanceType**,
  **ErrorInformation**, **ToFrom**, **SpeedType**, **FacilityFunction**
  (each with its X.691 extension bit when the module marks `...`).
- **ProcedureName** / **PositionProcedureName**, **RunwayRVR** (Runway +
  RVR CHOICE feet/meters), **VerticalRate** CHOICE (english·10 fpm /
  metric·10 m/min), **RemainingFuelPersonsOnBoard** (Time + INTEGER
  1..1024).
- The level/speed/time/position compound shapes whose layouts were
  previously unknown: LevelSpeedSpeed, PositionSpeedSpeed, TimeSpeed,
  SpeedTime, TimeSpeedSpeed, PositionLevelLevel, PositionLevelSpeed,
  PositionTimeTime, PositionTimeLevel, TimePositionLevel,
  TimePositionLevelSpeed, SpeedTypeSpeedTypeSpeedType and
  SpeedTypeSpeedTypeSpeedTypeSpeed.
- The distance/direction offset family DistanceSpecifiedDirection,
  PositionDistanceSpecifiedDirection, TimeDistanceSpecifiedDirection,
  DistanceSpecifiedDirectionTime; the to/from reports ToFromPosition,
  TimeToFromPosition, TimeDistanceToFromPosition.
- **HoldClearance** (position/level/degrees/direction + optional LegType
  CHOICE distance/time) and **DepartureClearance** (the mandatory flight
  id + clearance-limit position head is decoded; the deeply-nested
  FlightInformation / FurtherInstructions optional tail is flagged
  present-but-undecoded since it is last in the SEQUENCE).
- **PositionReport** (the 3 mandatory fields position/time/level are
  decoded; the 19 OPTIONAL meteorology/waypoint fields stop the walk
  explicitly when any are present, since their sizes are then unknown).

Oracle: each new decode is verified by a unit test whose vector is the
unaligned-PER encoding hand-assembled bit-by-bit from the type's ASN.1
definition, with the expected rendering derived from the module's
resolution/unit constraint comments (no encode→decode loopback).
Deliberately deferred (recorded as undecoded-but-flagged, not faked): the
full DepartureClearance optional tail and the full PositionReport optional
fields — both need a captured PDU to pin the nested SEQUENCE-OF/CHOICE
walks unambiguously.

## COTP TPDU completion (2026-06, VDL2-2.2 partial)

The COTP (ISO/IEC 8073 / ITU-T X.224) decoder was extended from 5 TPDU
types to all 10: it now decodes DC, ED, AK, EA and RJ in addition to the
existing CR/CC/DR/DT/ER. Each TPDU's full fixed header is parsed
(destination/source references, CR/CC protocol class + options, DR
disconnect reason, ER reject cause, DT/ED end-of-TPDU flag, and the TPDU
sequence numbers and flow-control credit for the data-flow TPDUs), in
both the normal (7-bit sequence) and extended (31-bit sequence) formats —
the extended format being signalled by an odd length-indicator per X.224.
The variable part is parsed as `type|length|value` parameters including
the **ATN checksum (0x08)** profiled by ICAO Doc 9705, the **TPDU-size
(0xC0, decoded to bytes as 2^value)**, priority (0x87), inactivity timer
(0xF2) and the rest of the X.224 parameter set; the DR disconnect-reason
and ER reject-cause dictionaries are applied to text. The TPDU code
values (CR 0xE0 … ER 0x70), the header octet layouts and variable-part
offsets, the parameter-code/name table, and the reason/cause dictionaries
were cross-checked against the ISO/IEC 8073 framing as profiled by ICAO
Doc 9705 and against dumpvdl2's `src/cotp.{c,h}` — protocol facts (the
integer→name/layout assignments) only, not code or formatter text. Tests
pin spec-derived TPDU vectors built octet-by-octet from the X.224 layout
(no encode→decode loopback). Multipart COTP reassembly and native ATN-B2
ADS-C over COTP remain the deferred big bet (VDL2-2.3).

## CLNP options + ATN security label (2026-06, VDL2-2.1 partial)

The full (uncompressed) CLNP (ISO/IEC 8473) decoder now walks the header's
options part (the optional 6-octet segmentation part — data-unit id,
segment offset, total length — is decoded and skipped when the SP flag is
set) as standard `type|length|value` options, naming the X.233 set (QoS
maintenance 0xC3, discard reason 0xC1, padding 0xCC, priority 0xCD,
security 0xC5, source routing 0xC8, record route 0xCB, …). The **Security
option (0xC5)** is decoded as the ATN Security Label (ICAO Doc 9705 §5.6 /
Doc 9880): the leading globally-unique security-format octet (0xC0), then
the security-registration-ID octet string, then the length-prefixed
security-information part. Each security tag set is a
`name-len(1)=1 | name(1) | set-len(1) | value` block parsed against the
ATN security-tag dictionary: **traffic-type (tag 0x0F)** with its
type/category/route-policy sub-fields, **security classification (0x03)**,
**subnetwork type (0x05)** with subnet name + permitted-traffic-types
bitfield, and **supported ATSC classes (0x06/0x07)** as an A..H class
bitfield. The CLNP option codes/names, the security-label structure, the
security-tag codes, and the traffic-type/ATSC-class/subnet/security-class
dictionaries were cross-checked against ISO/IEC 8473 (X.233) and ICAO Doc
9705 and against dumpvdl2's `src/clnp.c` and `src/atn.c` — protocol facts
(the integer→name/structure assignments) only, not code or formatter text.
Tests pin spec-derived security-label examples built octet-by-octet (no
loopback).

## Multipart CLNP reassembly (2026-06, VDL2-2.1 reassembly part)

The CLNP (ISO/IEC 8473) decoder now exposes the full flags byte (§6.6):
the **more-segments (MS, 0x40)** and error-report (E/R, 0x20) flags
alongside the existing SP (0x80) flag, and marks a PDU `segmented` when MS
is set or its segment offset is non-zero. A non-initial fragment (offset
≠ 0) or a fragment with more segments to follow is no longer parsed as a
COTP TPDU — its data part is a partial byte stream, so COTP parsing waits
for the reassembled data unit.

A new `ClnpReassembler` performs §6.7 reassembly: derived PDUs of one
initial PDU share a data-unit identifier; each carries a fragment of the
data part at its *segment offset*, and the initial PDU's *total length*
(header + complete data) bounds the data unit. Fragments are placed by
offset (so out-of-order arrival reassembles correctly), the first
segment's header is preserved, and on completion a single de-segmented
CLNP PDU is reconstructed (more-segments flag cleared) and handed to the
normal CLNP/COTP walk. Reassembly is keyed by (src NSAP, dst NSAP,
data-unit id) with a 60 s timeout (mirroring the X.25 M-bit reassembler),
and is wired into the decode pipeline (`Vdl2ChannelDecoder` →
`decode_network`) after X.25 M-bit reassembly. The flags-byte bit
assignments, the segmentation-part layout (data-unit id, segment offset,
total length) and the reassembly-by-offset rule are from ISO/IEC 8473
(X.233) as profiled by ICAO Doc 9705. Tests pin spec-derived two-segment
vectors (in-order, out-of-order, unsegmented pass-through, and a complete
COTP DT recovered across two segments), built octet-by-octet from the
header layout (no loopback).

## X.25 SNDCF field (2026-06, VDL2-4 follow-up)

The X.25 (ISO/IEC 8208) Call-Request / Call-Accept decoder now decodes the
SNDCF (Subnetwork Dependent Convergence Function) field that the ATN
profile (ICAO Doc 9705 §5.7) places between the facility block and the call
user data. On a Call-Request the field is `id(0xC1) | length | version(=1) |
… | compression-bitfield` (the compression byte is the 4th octet of the
SNDCF value, length ≥ 4); on a Call-Accept it is a single compression
octet. The compression-support bitfield is decoded against the ATN
algorithm set (ACA 0x40, DEFLATE 0x20, LREF 0x02, LREF-CAN 0x01) plus the
M/I (maintenance/initialisation) bit 0x10. Previously the SNDCF field was
swallowed into the call user data, so the compression negotiation was
invisible and the network-protocol identifier in the CUD was offset by the
SNDCF length. The SNDCF identifier/version constants and the
compression-algorithm bitfield were cross-checked against ISO/IEC 8208 /
ICAO Doc 9705 and against dumpvdl2's `src/x25.{c,h}` (`X25_SNDCF_ID`,
`X25_SNDCF_VERSION`, `x25_comp_algos`) — protocol facts only, not code or
formatter text. Tests pin spec-derived Call-Request / Call-Accept SNDCF
vectors and verify the CUD is no longer offset (no loopback). General X.25
facility naming remains numeric (out of scope, as before).

## ATN application tables (2026-12)

ULCS/ACSE, CPDLC, CM and ADS-C v2 PDUs are decoded by a table-driven
unaligned PER decoder (`src/asn1per.rs`, written here from ITU-T X.691).
Its tables, `data/atn_asn1.json`, are compiled by `tools/asn1_tables.py`
(written here) from the ASN.1 module text in `docs/asn1/`: kind, members,
PER-visible constraints, extension additions, tags and canonical CHOICE
order, DEFAULT values and enumeration names. Regenerate with
`python3 crates/xng-mode-vdl2/tools/asn1_tables.py > crates/xng-mode-vdl2/data/atn_asn1.json`.

ICAO publishes no machine-readable ADS-C v2 module that we could vendor, so
`docs/asn1/atn-adsc.asn` was written here from the structure of the ICAO
Doc 9880 Part IV ADS-C v2 definitions. Where the text was unclear (mostly
the placement of extension markers), dumpvdl2's decoded output was used as a
reference to check our reading; nothing was copied from it.

Decoded values are turned into text by `src/cpdlc_text.rs` (CPDLC element
phrases from the Doc 9880 phraseology, levels, times, positions, speeds and
so on) and `src/ulcs.rs` (CM and ADS-C summaries). The output does not try to
match dumpvdl2's JSON; the Airframes feed keeps dumpvdl2's envelope keys
(avlc, x25, clnp, cotp) and puts xng's own decode under `cotp.atn`.

Where our tables follow the ICAO text and dumpvdl2 does not:
Fully-encoded-data and Association-information are SEQUENCE OF, as in the
standard; uM237 is an extension addition; LevelSpeed uses SpeedSpeed;
ErrorInformation spells `logicalAcknowledgmentNotAccepted`.

Verification, with dumpvdl2 2.6.0 built locally as a reference: 146 ATN
frames (random valid encodings, full and compressed CLNP, both directions)
and dumpvdl2's output for them are vendored in tests/data as reference test
data. The feed test compares the envelope exactly and the upper layers by
meaning (ACSE PDU, CPDLC message id and elements, CM, ADS-C positions within
1e-4 degrees). On 60 real vdlm2dec ATN packets from production, xng and
dumpvdl2 decode the same 14 CPDLC downlinks and the same ADS-C
acknowledgment.

The feed also carries CLNP options, COTP variable-part parameters, ACARS
reassembly status and the ACARS application decodes (ARINC 622 CPDLC/ADS-C,
media advisory, MIAM, OHMA), each written from the standards.

Behaviors that match the standards and dumpvdl2 alike, checked by that
comparison: a COTP DT with EOT set is a whole TSDU unless earlier segments
are pending (sequence numbers run on across TSDUs); applications are tried
in the frame's direction only (CPDLC, CM, then ADS-C), gated by the AARQ
AE-qualifier; ADS-C reports, acknowledgements and contract requests carry
the ADS message as a BIT STRING decoded in a second pass.

## dumpvdl2 JSON feed: burst fields (2026-11)

The dumpvdl2 `decoded:json` output (`src/outputs/dumpvdl2_json.rs`) carries
`burst_len_octets`, `idx` and `hdr_bits_fixed`. `burst_len_octets` is the
transmission length from the burst header (already decoded for framing), and
`hdr_bits_fixed` counts the header bits the existing header FEC corrected (0
or 1). Which fields are required comes from the public acars_vdlm2_parser
structs that acars_router decodes every VDL2 message into: `burst_len_octets`
and `idx` are non-optional there, so a message without them is dropped.
