# Provenance — xng-mode-iridium

Layer 2 ported from **iridium-toolkit** (https://github.com/muccc/iridium-toolkit,
BSD-2-Clause, muccc) — porting permitted with attribution, which this
file and the crate documentation provide. Ported structures (from
`bitsparser.py` / `bch.py`):

- 24-bit access codes (the differential decode of the 12-symbol UW),
  IMS messaging header, frame classification order (IMS header → IBC
  via BCH(7,3) poly 29 + 2-way deinterleave → IRA via 3-way
  deinterleave + triple ringalert BCH).
- Symbol-pair deinterleavers (bits swapped within each pair, symbols
  read from the end backwards): 2-way 64→2×32, 3-way 96→3×32.
- BCH blocks: 32 bits = 31 BCH (21 data + 10 check, polys
  ringalert 1207 / messaging 1897) + whole-block even parity; repair
  by 1–2 bit flip search.
- 64-bit FILL pattern removal (≤2 bitdiff per half).
- IRA field layout (sat/beam/x/y/z/interval/timeslot/EPI/sub-band +
  42-bit pages terminated by an all-ones page) and the geocentric
  position conversion.
- MS messaging frame layout incl. the acquisition group ("AQ", group
  "A" / ms_type==1) header: `unknown1`/`secondary` (header bits 19/20)
  and the 12-bit pre-message counter `ctr1`, per toolkit
  `IridiumMSMessage`. IRID-1 note: the toolkit/sniffer have no distinct
  `IridiumNXTMessage` or a `10`-prefixed sync type — only the `11`-prefix
  Time-Location (ISY) header is a real typed frame, so NXT is left out
  (no reference to verify against) and the acquisition path exposes the
  group-A fields rather than discarding them.

PHY facts (no code) from **gr-iridium** and **iridium-sniffer**
(https://github.com/alphafox02/iridium-sniffer, both GPL-3): 25 000
sym/s DQPSK, 40 kHz channels, tone preamble (16/64 symbols) + UW,
`dqpsk_map = [0,2,3,1]` with MSB-first bit emission, frame length
limits, burst detector parameters. iridium-sniffer's ARCHITECTURE.md
is the single best pipeline reference (and documents the IDA/SBD→ACARS
chain for wave-2 follow-up).

The demodulator itself is original: power-boxcar burst gate, tone-DFT
coarse CFO, and the coherent UW fit (joint timing/phase/CFO weighted
least squares over the 12 known UW symbols) developed for the VDL2 and
HFDL demods in this codebase, plus a decision-directed phase trim
(α=0.2 as in gr-iridium).

Additional ports from iridium-toolkit (BSD-2) for the SBD chain:
the 46-bit LCW permutation + BCH components (polys 29/465/41, the
transmitted-bit-short lcw2), the DA frame block mapping (124-bit
chunks → 2-way deinterleave → BCH(31,20) poly 3545 blocks in
[b4,b2,b3,b1] order), DA field layout + CRC-CCITT placement, the IDA
fragment reassembly rules (counter continuity, expiry) and the SBD
transport framing (0x0600/0x76xx types, prehdr variants, 0x10
len/count header, multi-message merge) from
iridiumtk/reassembler/{ida,sbd}.py. The ACARS payload is a standard
SOH-prefixed parity ACARS block, parsed by xng-acars and emitted as a
first-class ACARS message.

Broadcast-time (`iri_time` / `tmsi_expiry`) conversion follows
iridium-toolkit `util.fmt_iritime` (90 ms ticks, the two ERA2-window
leap seconds 2015-06-30 / 2016-12-31) but extends it for the network's
periodic **re-epoch** (L-Band Frame Number base moved), which the stock
toolkit does not handle. Each era has a base (its counter 0) and a
switchover (when satellites start broadcasting it); per MetOcean's
re-epoch bulletin, ERA3's base is 2025-02-14T18:14:17Z and its switchover
2026-01-14T18:08:00Z. That base is ERA2's LBFN 0xE1000000 less ERA2's two
leap seconds, and live broadcast frames decode against it to within
0.1 s of the receiver's clock. `ira::iri_time_unix` uses the era being
broadcast at the frame's wall-clock receive time. With the toolkit's
ERA2-only formula, every frame since the switchover decodes ~11 years
into the past. The ERA2 path remains bit-identical to
`fmt_iritime` (pinned in `ira::time_tests` against toolkit-generated
values and in the off-air `tmsi_expiry` oracle).

GSM layer-3 message labelling (`gsm.rs`, IRID-3) extends the
CC/MM/SMS transaction-identifier map with the Radio Resource (RR, PD
0x06), GPRS-MM (0x08) and SS (0x0b) protocol discriminators.
iridium-toolkit only forwards the raw L2 bytes over GSMTAP for
Wireshark to dissect (`-m lap`), so the on-air RR subset is taken from
the toolkit's `IDA-GSM.txt` (06.05 SI-5bis, 06.07 SI-2quater, 06.3a
Immediate-Assignment-reject, 06.3b Additional-Assignment, 08.05 GMM
Detach, 0b.3b Register) and the Immediate-Assignment / Paging /
System-Information families are the standard GSM 04.08 / 3GPP TS 44.018
§10.4 message-type values. The 0x0600 opcode is left to the SBD/ACARS
transport path (it is the Register/SBD-uplink type, not RR). The LCW
link-control layer is already exposed as structured JSON
(`lib::lcw_descriptor`) on duplex traffic / U3 frames. Each GSM message
also carries `body_hex`, the verbatim L3 body — the toolkit always prints
the message payload as hex (the trailing-bytes line in
`ReassembleIDAPP`), so no message (CP-DATA / Setup / Paging / the RR
information bodies the toolkit does not field-parse) loses its content.

Decode-depth additions cross-checked against iridium-toolkit
`bitsparser.py` (BSD-2): IBC (`ira::parse_bc`) now mirrors
`IridiumBCMessage` for non-zero `bc_type` (no descriptor/info block is
consumed — every 42-bit block runs the assignment loop), surfaces an
unrecognized / non-filler `info_type` payload as `info_raw`, recognizes
the one known type-4 filler constant, exposes the descriptor
`unknown01`/`unknown02` bits, and flags the `{LONG}`/`{SHORT}`
block-count anomaly. The LCW handoff candidate (`lib::lcw_descriptor`,
`hndof` code 12) exposes the 11-bit + 10-bit `lcw3` fields the toolkit
prints (`cand_a`/`cand_b`) instead of a bare string. The ISY sync
(ft==7) `sync_errors` metric now matches `IridiumSYMessage` exactly: the
count of 312-bit-payload bytes that differ from `0xAA`. Each is verified
against the reference class run on identical bits or against the existing
off-air oracle vectors, never an encode→decode loopback.

Upper-layer IP credential recovery (`iip.rs`, IRID-2) scans the
plaintext IIP/IIR data payloads (the IP channel is ~88% unencrypted) for
PPP PAP Authenticate-Request credentials (peer-id + password; framing per
RFC 1334 §2.2, PPP protocol id 0xC023) and HTTP Basic-Auth headers
(`Authorization: Basic <base64>` → user:pass, RFC 7617 + RFC 4648
base64). Neither iridium-toolkit nor iridium-sniffer decode this layer
(they stop at the "IP via PPP" framing), so the parser is verified
against the published RFC byte layouts and base64 test vectors rather
than a decoder oracle. Scope is per-frame plaintext (one PAP request or
HTTP header within a single IIP/IIR frame); cross-frame IP-session
reassembly is left for a future stateful pass.

## Weak-frame soft-decision recovery (IRID-5)

A soft-decision / Chase-style BCH decoder (`frame::bch_repair_soft`,
`ecc_blocks_soft`) and a UW (unique-word / access-code) error-correction
pre-classify step (`frame::correct_access`) extend the weak-frame reach beyond
the hard-decision path, gated behind a max-effort flag
(`XNG_IRIDIUM_MAX_EFFORT`); the default decode is bit-identical to before.

**Parameters / oracle.** The RA/IBC blocks use iridium-toolkit's
BCH(31,21) generator polynomial **1207** (`RINGALERT_BCH_POLY`; messaging
**1897**), 31 = 21 data + 10 check, with a whole-block even-parity bit
(toolkit `bch.py` / `bitsparser.py`, BSD-2). The **true minimum distance of
the poly-1207 (31,21) code is 5** (verified exhaustively over all 2²¹
codewords offline; pinned cheaply in the `bch_min_distance_is_5` test by the
minimum weight-≤2 message encoding), so the guaranteed bounded-distance
correction capacity is t = ⌊(d−1)/2⌋ = **2** — which the existing hard
`bch_repair` already attains. Beyond two errors no bounded-distance decoder
can uniquely resolve the codeword, so the only honest lever past t is to use
the channel's soft information.

**Chase-2** (D. Chase, "A class of algorithms for decoding block codes with
channel measurement information," *IEEE Trans. IT* IT-18(1), 1972, algorithm
2): form 2^p test patterns by flipping the `p` least-reliable received bits in
every combination, hard-decode each through the existing `bch_repair`, and
keep the codeword with the smallest reliability-weighted (soft) distance to
the received word. The per-bit reliabilities are derived in the demod from
each DQPSK symbol's amplitude × decision-boundary margin
(`derot.norm() · cos(2·residual)`), taken as the weaker of the two symbols a
differential bit spans, and threaded (parallel to `bits`) through
`DemodBurst`/`WidebandBurst` → `lib::decode_bits_soft`.

The UW pre-classify step snaps a near-threshold differential access code (the
decode of the 12-symbol unique word, toolkit `ACCESS_DL`/`ACCESS_UL`) to its
exact valid downlink/uplink word when within 5 of 24 bits; the two words
differ in 12 of 24 positions, so for <6 errors the nearer word is unambiguous.

**Verification (oracle-grounded, not loopback).** Test vectors are built by
encoding known data words with the published BCH generator (1207), injecting a
specific weight-3 error, and decoding: `chase_soft_corrects_weight3_beyond_hard_t2`
shows Chase recovers the exact data word where the hard decoder (at its t=2
limit) cannot; `chase_p0_equals_hard` confirms p=0 reduces to the hard decoder;
`soft_ecc_recovers_weight3_ra_block` and the e2e `soft_decode_recovers_weight3_ring_alert`
exercise the full deinterleave + soft-ECC chain (the soft path reproduces the
sat/beam/position/TMSI of a clean decode, where the hard path truncates);
`soft_decode_recovers_corrupted_access_code` covers the UW correction.
**Measured sensitivity delta** (`soft_decode_sensitivity_delta_awgn`, an AWGN
Monte Carlo over the *shipped* hard vs soft decoders): at a near-threshold
operating point the per-block decode-success rate rises from ≈77 % (hard) to
≈96 % (soft Chase-2, p=5) — a ~19-point lift, recovering ~80 % of the blocks
the hard decoder fails. (A local gr-iridium harness exists on this machine for
end-to-end off-air comparison, but the unit tests are self-contained against
the published BCH generator and do not depend on it.)

## Validation

- **Oracle-validated against iridium-toolkit**: a generated ring-alert
  frame decodes bit-identically in `bitsparser.py` (the reference
  implementation) and in this crate — sat/beam/xyz/position/interval/
  flags/sub-band/TMSIs all agree. The exact vector is vendored in
  tests/e2e.rs. (Interop note: gr-iridium `RAW:` lines carry each
  symbol's two bits swapped; `RWA:` is the normalized form this crate
  uses internally.)
- RF loopback: tone+UW+payload burst with CFO and noise through the
  full chain (burst gate, tone CFO, UW fit, DQPSK, deinterleave, BCH,
  field parse).
- **PHY cross-validated against gr-iridium**: the reference
  implementation's own generated test burst
  (test-data/prbs15-2M-20dB.sigmf-data, a synthetic frame with PRBS15
  payload at 20 dB channel SNR ≈ 3 dB full-band) demodulates
  bit-perfectly — access code recognized, zero PRBS15 recurrence
  violations across the whole payload. The DDC'd burst is vendored as a
  CI fixture (tests/data/, 32 KB) guarded by tests/crossval.rs. With
  the toolkit oracle covering layer 2, both layers are validated
  against their reference implementations.
- **DA layer also oracle-validated**: a generated ft==2 burst decodes
  in bitsparser as `IDA: cont=0 ctr=000 len=20 [..] CRC:OK` with every
  byte identical to our decode (LCW encode, DA block mapping,
  BCH(31,20), CRC all agree); vector vendored in tests.
- Off-air validation pending an L-band capture of the ring-alert
  channel (1626.270833 MHz; bursts every few seconds worldwide).

## Wideband front end (2026-06)

`wideband::IridiumWideband` hunts bursts across a whole capture
(gr-iridium's architecture, facts from iridium-sniffer's
ARCHITECTURE.md): per-frame FFT (~1 kHz bins, Blackman window), per-bin
noise floor as a slow symmetric EMA (a 512-frame-average equivalent —
an asymmetric min-tracker sits far below the mean of exponentially
distributed noise bins and fires constantly), 16 dB threshold,
contiguous hot-bin grouping with small-gap bridging, multi-frame burst
tracking, duplicate suppression for leakage-split detections, and
per-burst downmix (mix + boxcar decimate) into the existing 250 kHz
single-channel demodulator. Reported burst frequency = detection
centroid + the demod's fitted CFO. The demod's coarse tone scan covers
±30 kHz so leakage-skewed detection centroids still pull in.

Validated: three synthetic IRA bursts at −700/+123/+651 kHz in a 2 MHz
band all decode with correct satellite ids and offsets; gr-iridium's
real reference burst, re-upconverted to an arbitrary offset in a 2 MHz
band, is found and demodulates bit-perfectly (PRBS15) through the
wideband path.

## IMS pager + duplex traffic classes (2026-06)

IMS messaging decode (header/group/trailer block structure, odd-bit
stream, LSB-first RIC, format 5 ASCII with the 1023-mod-1024 block
checksum and multi-part counters, format 3 BCD) ported from BSD-licensed
iridium-toolkit bitsparser.py (IridiumMSMessage family; ref. US
5,596,315), validated by oracle: a synthetic page generated by our TX
helpers parses field-identically in bitsparser.py
(IridiumMessagingAscii, ric/fmt/seq/text), vendored as a CI vector.
Multi-part page reassembly is original (keyed by RIC, ctr/ctr_max).
LCW frame-type mapping for the duplex traffic classes (0 voice / 1 IP
data / 7 sync) is from the same toolkit source; voice payloads are
extracted as AMBE candidate bytes only — the codec is proprietary and
decoding it is out of scope (iridium-toolkit likewise defers to an
external ir77_ambe decoder). ITL time/location frames remain undecoded:
the toolkit's itl.py is orbital-mechanics tooling rather than a frame
parser, deferred.

## Burst demodulator and detector changes (burstdemod, 2026-12)

`burstdemod.rs` was written new for xng, not ported. Its techniques are
textbook: squared-signal frequency estimation, a windowed-sinc channel
filter, root-raised-cosine matched filtering, FFT correlation against the
preamble and unique word, and a first-order decision-directed carrier loop.
Its parameters (start threshold, late-sync retry, frame end at 1/8 of peak
level, unique-word tolerances) follow gr-iridium's documented behaviour and
were checked against recorded bursts.

Detector ideas credited to other receivers, implemented in xng's own code:
- the DC notch, from alphafox02's iridium-sniffer;
- centring an uplink burst between its preamble sidebands, and burst windows
  sized to the band's longest frame, from mebrown47's iridium-observatory;
- the 16 ms hold, gr-iridium's documented detector behaviour.

The peak-search range fix and the time-bounded duplicate filter correct xng's
own code.
