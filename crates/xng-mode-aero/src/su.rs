//! Aero Signal Units (ported from JAERO `aerol.cpp`): 12-byte SUs with
//! CRC-16/X-25 trailers, ISU (0x71) + SSU (0xC0|seq) reassembly into user
//! data, ACARS extraction, and multi-block defragmentation.

use serde::Serialize;
use xng_acars::block::AcarsBlock;
use xng_dsp::checksum::HDLC_FCS;

pub const SU_LEN: usize = 12;

/// Check a 12-byte SU: CRC-16/X-25 over the first 10 bytes, little-endian
/// trailer. The all-zero SU is accepted (JAERO rule).
pub fn su_crc_ok(su: &[u8]) -> bool {
    if su.len() != SU_LEN {
        return false;
    }
    if su.iter().all(|&b| b == 0) {
        return true;
    }
    HDLC_FCS.checksum(&su[..10]) == u16::from_le_bytes([su[10], su[11]])
}

/// Compute and append the SU CRC (testing/modulation).
pub fn su_with_crc(mut su10: Vec<u8>) -> Vec<u8> {
    debug_assert_eq!(su10.len(), 10);
    let crc = HDLC_FCS.checksum(&su10);
    su10.extend(crc.to_le_bytes());
    su10
}

/// Decoded content of one reassembled user-data unit.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AeroUserData {
    pub aes_id: String,
    pub ges_id: u8,
    pub qno: u8,
    pub refno: u8,
    /// Raw reassembled user data (FF FF + ACARS block, or other).
    #[serde(skip_serializing)]
    pub data: Vec<u8>,
}

struct PendingIsu {
    aes_id: u32,
    ges_id: u8,
    qno: u8,
    refno: u8,
    seq_remaining: u8,
    last_ssu_octets: u8,
    data: Vec<u8>,
    age: u32,
}

/// ISU/SSU reassembler (keyed by AES/GES/QNO/REFNO, SSU SEQNO counts down).
pub struct Reassembler {
    pending: Vec<PendingIsu>,
}

impl Reassembler {
    pub fn new() -> Self {
        Self { pending: Vec::new() }
    }

    /// Feed one CRC-valid SU; returns completed user data when a message
    /// finishes reassembly.
    pub fn push(&mut self, su: &[u8]) -> Option<AeroUserData> {
        debug_assert_eq!(su.len(), SU_LEN);
        let kind = su[0];

        // Age out stale partial messages.
        for p in &mut self.pending {
            p.age += 1;
        }
        self.pending.retain(|p| p.age < 10);

        if kind == 0x71 {
            let isu = PendingIsu {
                aes_id: u32::from_be_bytes([0, su[1], su[2], su[3]]),
                ges_id: su[4],
                qno: su[5] >> 4,
                refno: su[5] & 0x0F,
                seq_remaining: su[6] & 0x3F,
                last_ssu_octets: (su[7] >> 4) & 0x0F,
                data: su[8..10].to_vec(),
                age: 0,
            };
            if isu.seq_remaining == 0 {
                return Some(finish(isu));
            }
            self.pending.push(isu);
            return None;
        }
        if kind & 0xC0 == 0xC0 {
            let seq = su[0] & 0x3F;
            let qno = su[1] >> 4;
            let refno = su[1] & 0x0F;
            let idx = self
                .pending
                .iter()
                .position(|p| p.seq_remaining == seq + 1 && p.qno == qno && p.refno == refno)?;
            let p = &mut self.pending[idx];
            p.seq_remaining = seq;
            p.age = 0;
            if seq == 0 {
                // Final SSU: only the declared tail octets.
                let take = p.last_ssu_octets.min(8) as usize;
                p.data.extend_from_slice(&su[2..2 + take]);
                let done = self.pending.swap_remove(idx);
                return Some(finish(done));
            }
            p.data.extend_from_slice(&su[2..10]);
            return None;
        }
        None
    }
}

impl Default for Reassembler {
    fn default() -> Self {
        Self::new()
    }
}

fn finish(p: PendingIsu) -> AeroUserData {
    AeroUserData {
        aes_id: format!("{:06X}", p.aes_id),
        ges_id: p.ges_id,
        qno: p.qno,
        refno: p.refno,
        data: p.data,
    }
}

/// Try to parse reassembled user data as an ACARS block (JAERO layout:
/// FF FF prefix then a standard SOH block).
pub fn parse_acars(data: &[u8]) -> Option<AcarsBlock> {
    let start = data.iter().position(|&b| b != 0xFF)?;
    xng_acars::block::parse(&data[start..])
}

/// Build the SU sequence for a user-data payload (testing/modulation):
/// one ISU + as many SSUs as needed.
pub fn build_isu_chain(aes_id: u32, ges_id: u8, qno: u8, refno: u8, data: &[u8]) -> Vec<Vec<u8>> {
    let rest = data.len().saturating_sub(2);
    let n_ssus = rest.div_ceil(8);
    let last_octets = if rest == 0 { 0 } else { rest - (n_ssus - 1) * 8 };
    let mut sus = Vec::with_capacity(1 + n_ssus);

    let aes = aes_id.to_be_bytes();
    let mut isu = vec![
        0x71,
        aes[1],
        aes[2],
        aes[3],
        ges_id,
        (qno << 4) | (refno & 0x0F),
        n_ssus as u8 & 0x3F,
        ((last_octets as u8) << 4) & 0xF0,
    ];
    isu.push(*data.first().unwrap_or(&0));
    isu.push(*data.get(1).unwrap_or(&0));
    sus.push(su_with_crc(isu));

    for k in 0..n_ssus {
        let seq = (n_ssus - 1 - k) as u8;
        let mut ssu = vec![0xC0 | seq, (qno << 4) | (refno & 0x0F)];
        let off = 2 + k * 8;
        for i in 0..8 {
            ssu.push(*data.get(off + i).unwrap_or(&0));
        }
        sus.push(su_with_crc(ssu));
    }
    sus
}

pub const R_SU_LEN: usize = 19;

/// Check a 19-byte R-channel SU (CRC-16/X-25 over the first 17 bytes).
pub fn r_su_crc_ok(su: &[u8]) -> bool {
    su.len() == R_SU_LEN
        && HDLC_FCS.checksum(&su[..17]) == u16::from_le_bytes([su[17], su[18]])
}

/// SEQINDICATOR nibble → (index k, total n), k and n 1-based. Verified
/// against JAERO `RISUData::update` / the R-channel switch in `aerol.cpp`
/// (1→(1,1), 2→(1,2), 3→(2,2), 4→(1,3), 5→(2,3), 6→(3,3); JAERO's SUindex
/// is 0-based so k = SUindex+1). See `seq_indicator_matches_jaero_switch`.
fn seq_indicator(v: u8) -> Option<(u8, u8)> {
    match v {
        1 => Some((1, 1)),
        2 => Some((1, 2)),
        3 => Some((2, 2)),
        4 => Some((1, 3)),
        5 => Some((2, 3)),
        6 => Some((3, 3)),
        _ => None,
    }
}

fn seq_indicator_for(k: u8, n: u8) -> u8 {
    match (k, n) {
        (1, 1) => 1,
        (1, 2) => 2,
        (2, 2) => 3,
        (1, 3) => 4,
        (2, 3) => 5,
        (3, 3) => 6,
        _ => 0,
    }
}

/// Classify a 19-byte R-channel SU into a named control event when it is
/// not user data. JAERO (`aerol.cpp`, R-channel branch) reads the message
/// type from the **third** byte (`infofield[2]` = su[2]); a set user-data
/// flag (`infofield[1] & 0x08`) overrides any type byte and routes the SU
/// to the ISU/SSU reassembler instead. The named control types are JAERO's
/// `AEROTypeR` enum (`aerol.h`):
/// 0x20 general access-request (telephone), 0x23 abbreviated access-request
/// (telephone), 0x22 access-request (data, R/T channel), 0x61 request-for-
/// acknowledgement, 0x62 acknowledgement, 0x12 log-on/log-off control,
/// 0x30 call-progress, 0x15 log-on/log-off acknowledgement, 0x17 log-control
/// ready-for-reassignment, 0x60 telephony-acknowledge.
///
/// Returns `None` for user-data SUs (handled by [`RIsuReassembler`]) and
/// for an unrecognized control byte. JAERO only *names* these control
/// types — for a control SU the type occupies the same byte (su[2]) the
/// user-data path uses for the AES high octet, so the AES/GES fields do
/// not apply; we surface just the named control event, matching JAERO.
pub fn parse_r_su(su: &[u8]) -> Option<serde_json::Value> {
    if su.len() < R_SU_LEN {
        return None;
    }
    // User-data flag (JAERO `infofield[1] & 0x08`) → not a control SU.
    if su[1] & 0x08 != 0 {
        return None;
    }
    let (su_type, kind) = match su[2] {
        0x20 => ("r-access-request", "general-telephone"),
        0x23 => ("r-access-request", "abbreviated-telephone"),
        0x22 => ("r-access-request", "data"),
        0x61 => ("r-request-for-acknowledgement", ""),
        0x62 => ("r-acknowledgement", ""),
        0x12 => ("r-log-on-off-control", ""),
        0x30 => ("r-call-progress", ""),
        0x15 => ("r-log-on-off-acknowledgement", ""),
        0x17 => ("r-log-control-ready-for-reassignment", ""),
        0x60 => ("r-telephony-acknowledge", ""),
        _ => return None,
    };
    let mut v = serde_json::json!({
        "su_type": su_type,
        "su_type_hex": format!("0x{:02X}", su[2]),
    });
    if !kind.is_empty() {
        v["request_kind"] = serde_json::json!(kind);
    }
    Some(v)
}

struct PendingRIsu {
    aes_id: u32,
    ges_id: u8,
    qno: u8,
    refno: u8,
    total: u8,
    parts: Vec<Option<Vec<u8>>>,
    age: u32,
}

/// R-channel SU reassembler: up to 3 SUs per message, 11 user bytes per
/// SU except the last (SUTYPE = user bytes in that SU).
pub struct RIsuReassembler {
    pending: Vec<PendingRIsu>,
}

impl RIsuReassembler {
    pub fn new() -> Self {
        Self { pending: Vec::new() }
    }

    /// Feed one CRC-valid 19-byte R SU.
    pub fn push(&mut self, su: &[u8]) -> Option<AeroUserData> {
        debug_assert_eq!(su.len(), R_SU_LEN);
        // JAERO routes an R SU to the ISU/SSU reassembler only when the
        // user-data flag (`infofield[1] & 0x08`) is set; otherwise the SU
        // is a control type (classified by [`parse_r_su`]).
        if su[1] & 0x08 == 0 {
            return None;
        }
        let (k, n) = seq_indicator(su[0] >> 4)?;
        let sutype = su[0] & 0x0F;
        if sutype == 15 || sutype == 0 {
            return None; // signalling, not user data
        }
        let qno = su[1] >> 4;
        let refno = su[1] & 0x07;
        let aes_id = u32::from_be_bytes([0, su[2], su[3], su[4]]);
        let ges_id = su[5];
        let take = if k == n { sutype.min(11) as usize } else { 11 };
        let part = su[6..6 + take].to_vec();

        for p in &mut self.pending {
            p.age += 1;
        }
        self.pending.retain(|p| p.age < 10);

        let idx = self
            .pending
            .iter()
            .position(|p| {
                p.aes_id == aes_id && p.ges_id == ges_id && p.qno == qno && p.refno == refno
            })
            .unwrap_or_else(|| {
                self.pending.push(PendingRIsu {
                    aes_id,
                    ges_id,
                    qno,
                    refno,
                    total: n,
                    parts: vec![None; n as usize],
                    age: 0,
                });
                self.pending.len() - 1
            });
        let p = &mut self.pending[idx];
        p.parts[(k - 1) as usize] = Some(part);
        p.age = 0;
        if p.parts.iter().all(Option::is_some) {
            let done = self.pending.swap_remove(idx);
            let mut data = Vec::new();
            for part in done.parts.into_iter().flatten() {
                data.extend(part);
            }
            return Some(AeroUserData {
                aes_id: format!("{:06X}", done.aes_id),
                ges_id: done.ges_id,
                qno: done.qno,
                refno: done.refno,
                data,
            });
        }
        let _ = p.total;
        None
    }
}

impl Default for RIsuReassembler {
    fn default() -> Self {
        Self::new()
    }
}

/// Build R SUs for a user payload (testing): up to 3 SUs, 11 bytes each.
pub fn build_r_sus(aes_id: u32, ges_id: u8, qno: u8, refno: u8, data: &[u8]) -> Vec<Vec<u8>> {
    let n = data.len().div_ceil(11).clamp(1, 3) as u8;
    let aes = aes_id.to_be_bytes();
    (1..=n)
        .map(|k| {
            let off = (k as usize - 1) * 11;
            let chunk = &data[off..data.len().min(off + 11)];
            let sutype = if k == n { chunk.len() as u8 } else { 11 };
            let mut su = vec![
                (seq_indicator_for(k, n) << 4) | (sutype & 0x0F),
                // byte1: QNO (high nibble), user-data flag (bit 3, JAERO
                // `infofield[1] & 0x08`), REFNO (low 3 bits).
                (qno << 4) | 0x08 | (refno & 0x07),
                aes[1],
                aes[2],
                aes[3],
                ges_id,
            ];
            su.extend_from_slice(chunk);
            su.resize(17, 0);
            let crc = HDLC_FCS.checksum(&su);
            su.extend(crc.to_le_bytes());
            su
        })
        .collect()
}

/// Fill-in SU (type 0x01) used to pad frames.
/// Parse a C-channel assignment SU (P-channel types 0x31–0x34): the
/// ground station tells an aircraft which voice-circuit frequency pair
/// to use. Channel numbers step 2.5 kHz from 1510.0 (receive) and
/// 1611.5 MHz (transmit); bit 7 of each high byte flags a spot beam.
/// (JAERO `CreateCAssignmentItem`.)
pub fn parse_c_assignment(su: &[u8]) -> Option<serde_json::Value> {
    if su.len() < 10 || !(0x31..=0x34).contains(&su[0]) {
        return None;
    }
    let service = match su[0] {
        0x31 => "distress",
        0x32 => "flight-safety",
        0x33 => "other-safety",
        _ => "non-safety",
    };
    let (aes_id, ges_id) = aes_ges(su);
    let (rx_mhz, rx_spot, tx_mhz, tx_spot) = assignment_freqs(su);
    Some(serde_json::json!({
        "su_type": "c-channel-assignment",
        "service": service,
        "aes_id": aes_id,
        "ges_id": ges_id,
        "receive_mhz": rx_mhz,
        "transmit_mhz": tx_mhz,
        "receive_spotbeam": rx_spot,
        "transmit_spotbeam": tx_spot,
    }))
}

/// AES id (24-bit Inmarsat terminal address) from SU bytes 2–4 and GES id
/// (octet 5), as JAERO reads them in `SendLogOnOff` / `SendCAssignment`
/// (`AESID = su[2]<<16 | su[3]<<8 | su[4]`, `GESID = su[5]`; 1-based JAERO
/// octets, i.e. our `su[1..=4]`).
fn aes_ges(su: &[u8]) -> (String, u8) {
    (
        format!("{:06X}", u32::from_be_bytes([0, su[1], su[2], su[3]])),
        su[4],
    )
}

/// P-channel system log-on/log-off control SUs (0x10–0x17): the AES↔GES
/// session-management handshake. JAERO (`AEROTypeP`) names these eight
/// types; the AES id (octets 2–4) and GES id (octet 5) are the common
/// addressing fields (read exactly as `SendLogOnOff`). We surface a
/// structured session event keyed by the JAERO type name and the
/// originating direction.
///
/// Types (JAERO `aerol.h`): 0x10 log_on_request, 0x11 log_on_confirm,
/// 0x12 log_off_request, 0x13 log_on_reject, 0x14 log_on_interrogation,
/// 0x15 log_on/log_off_acknowledge, 0x16 log_on_prompt, 0x17
/// data_channel_reassignment.
pub fn parse_log_control(su: &[u8]) -> Option<serde_json::Value> {
    if su.len() < SU_LEN || !(0x10..=0x17).contains(&su[0]) {
        return None;
    }
    let (event, direction) = match su[0] {
        // Aircraft (AES) initiates the log-on / log-off request.
        0x10 => ("log-on-request", "aes-to-ges"),
        0x12 => ("log-off-request", "aes-to-ges"),
        // Ground station (GES) responses / interrogations / prompts.
        0x11 => ("log-on-confirm", "ges-to-aes"),
        0x13 => ("log-on-reject", "ges-to-aes"),
        0x14 => ("log-on-interrogation", "ges-to-aes"),
        0x16 => ("log-on-prompt", "ges-to-aes"),
        0x17 => ("data-channel-reassignment", "ges-to-aes"),
        // Acknowledge can flow either way; leave direction unspecified.
        0x15 => ("log-on-log-off-acknowledge", "either"),
        _ => return None,
    };
    let (aes_id, ges_id) = aes_ges(su);
    let mut v = serde_json::json!({
        "su_type": "log-control",
        "su_type_hex": format!("0x{:02X}", su[0]),
        "event": event,
        "direction": direction,
        "aes_id": aes_id,
        "ges_id": ges_id,
    });
    match su[0] {
        // ARINC 741P2 Attachment 2F-13A, example 2.
        0x11 => {
            // 63: the aircraft was not logged on through another satellite.
            let previous = su[6] >> 2;
            if previous != 63 {
                v["previous_satellite_id"] = serde_json::json!(previous);
            }
            v["spot_beam"] = serde_json::json!((su[6] & 0x03) << 4 | su[7] >> 4);
            v["initial_eirp_code"] = serde_json::json!(su[7] & 0x0F);
            v["aes_class_code"] = serde_json::json!(su[8] >> 6);
            v["voice_code"] = serde_json::json!(su[8] & 0x3F);
        }
        // Example 4: up to three SU types acknowledged, 0 = none.
        0x15 => {
            let types: Vec<String> =
                su[7..10].iter().filter(|&&t| t != 0).map(|t| format!("0x{t:02X}")).collect();
            v["acknowledged_types"] = serde_json::json!(types);
        }
        _ => {}
    }
    Some(v)
}

/// Q number and reference number (octet 6): together they name the message
/// or list a unit belongs to.
fn q_ref(b: u8) -> (u8, u8) {
    (b >> 4, b & 0x0F)
}

/// Channel number to MHz: downlink base 1510.0, uplink base 1611.5. The top
/// bit marks a spot-beam carrier.
fn channel_mhz(hi: u8, lo: u8, base: f64) -> f64 {
    let n = u16::from_be_bytes([hi & 0x7F, lo]);
    ((f64::from(n) * 0.0025 + base) * 1e4).round() / 1e4
}

/// The channel lists an aircraft gets after a log-on: 0x40 (P and R channels)
/// or 0x41 (T channels), then one 0xC0 unit with the same Q and reference
/// numbers. The high nibble of octet 7 is the number of channels in both units.
///
/// The layout was worked out from off-air units: the channel count and rates
/// fit all 131 lists of one recording.
#[derive(Default)]
pub struct ChannelLists {
    /// First units, with the SUs received since each.
    lists: Vec<([u8; SU_LEN], u8)>,
    /// Q and reference numbers whose next 0xC0 unit isn't a list's, or can't
    /// be told apart.
    taken: Vec<Taken>,
}

struct Taken {
    numbers: u8,
    /// SUs received since their last unit.
    age: u8,
    /// More than one 0xC0 unit can still come, so the first doesn't free them.
    several: bool,
}

/// SUs a channel list may wait for its 0xC0 unit, as in [`Reassembler`]. Every
/// long message ends in a 0xC0 unit too, and Q and reference numbers come round
/// again, so a list whose own unit was lost must not wait for the next one.
const MAX_LIST_AGE: u8 = 10;
impl ChannelLists {
    /// Forget half-received lists after a gap in the input.
    pub fn suspend(&mut self) {
        self.lists.clear();
        self.taken.clear();
    }

    /// Feed one CRC-valid SU; returns the list this unit completes.
    pub fn push(&mut self, su: &[u8]) -> Option<serde_json::Value> {
        if su.len() < SU_LEN {
            return None;
        }
        for age in self.lists.iter_mut().map(|l| &mut l.1).chain(self.taken.iter_mut().map(|t| &mut t.age)) {
            *age += 1;
        }
        self.lists.retain(|l| l.1 < MAX_LIST_AGE);
        self.taken.retain(|t| t.age < MAX_LIST_AGE);
        match su[0] {
            0x40 | 0x41 => {
                let waiting = self.lists.iter().position(|(f, _)| f[5] == su[5]).map(|i| self.lists.remove(i).0);
                if waiting.is_some_and(|f| f[..5] != su[..5]) || self.taken.iter().any(|t| t.numbers == su[5]) {
                    // Another list or message has the same numbers: the 0xC0 unit could be for either.
                    self.take(su[5], true);
                } else {
                    self.lists.push((su[..SU_LEN].try_into().ok()?, 0));
                }
                None
            }
            // A message with the same numbers, unless it is complete in one unit.
            0x71 if su[6] & 0x3F > 0 => {
                let several = self.taken.iter().any(|t| t.numbers == su[5]);
                self.take(su[5], several);
                None
            }
            0xC0 => {
                if let Some(i) = self.taken.iter().position(|t| t.numbers == su[1]) {
                    if !self.taken[i].several {
                        self.taken.remove(i);
                    }
                    return None;
                }
                let i = self.lists.iter().position(|(f, _)| f[5] == su[1])?;
                channel_list(&self.lists.remove(i).0, su)
            }
            0xC1..=0xFF => {
                self.take(su[1], false);
                None
            }
            _ => None,
        }
    }

    /// The next 0xC0 unit with these numbers is not for a list, nor are those
    /// after it if `several` can come: for a list still waiting, too.
    fn take(&mut self, numbers: u8, several: bool) {
        let mut several = several || self.lists.iter().any(|(f, _)| f[5] == numbers);
        self.lists.retain(|(f, _)| f[5] != numbers);
        self.taken.retain(|t| {
            several |= t.several && t.numbers == numbers;
            t.numbers != numbers
        });
        self.taken.push(Taken { numbers, age: 0, several });
    }
}

/// The channel list of a 0x40 or 0x41 unit and the 0xC0 unit after it.
fn channel_list(first: &[u8; SU_LEN], rest: &[u8]) -> Option<serde_json::Value> {
    let (aes_id, ges_id) = aes_ges(first);
    let count = usize::from(first[6] >> 4);
    let mut v = serde_json::json!({ "aes_id": aes_id, "ges_id": ges_id });
    let entry = |hi: u8, lo: u8, base: f64, code: u8| {
        let mut e = serde_json::json!({ "mhz": channel_mhz(hi, lo, base), "spotbeam": hi & 0x80 != 0 });
        if let Some(rate) = control_isu_bitrate(code) {
            e["bit_rate"] = serde_json::json!(rate);
        }
        e
    };
    if first[0] == 0x40 {
        // One P channel and up to four R channels, all at one rate.
        let r = rest[2..10].chunks_exact(2).take(count.checked_sub(1)?);
        v["su_type"] = serde_json::json!("pr-channel-list");
        v["p_channel"] = entry(first[8], first[9], 1510.0, first[7] >> 4);
        v["r_channels"] = r.map(|c| entry(c[0], c[1], 1611.5, first[7] & 0x0F)).collect();
    } else {
        // Up to four T channels, each with its own rate, low nibble first.
        let codes = [first[7] & 0x0F, rest[8] & 0x0F, rest[8] >> 4, rest[9] & 0x0F];
        let t = [&first[8..10], &rest[2..4], &rest[4..6], &rest[6..8]];
        v["su_type"] = serde_json::json!("t-channel-list");
        v["t_channels"] =
            t.iter().zip(codes).take(count).map(|(c, q)| entry(c[0], c[1], 1611.5, q)).collect();
    }
    Some(v)
}

/// The spot-beam map a P channel broadcasts (types 0x18 and 0x19, not named by
/// JAERO). Octet 3 counts the parts down to 0; 0x18 is the first part. The
/// seven bytes of each part, joined, hold the number of beams, then for each
/// beam a byte with its number (low 6 bits), a point count and the outline's
/// points, 16 bits each: (latitude + 90) x 360 + (longitude + 180), in degrees.
///
/// The layout was worked out from off-air units: 23 beams of two satellites
/// give closed outlines that share their corners.
#[derive(Default)]
pub struct SpotBeamMap {
    beams: Option<BeamParts>,
    /// The last map reported, which repeats every few seconds, and the SUs
    /// received since.
    reported: Vec<u8>,
    since_report: u32,
    /// A new map, reported once it is received the same again: its parts can
    /// be from several broadcasts, so it could be part old, part new.
    unsure: Vec<u8>,
}

struct BeamParts {
    /// Satellite series and table revision (octet 2).
    revision: u8,
    /// Part 0 last, so the first part (type 0x18) sets the size.
    parts: Vec<Option<[u8; 7]>>,
    first: bool,
}

/// An unchanged map is reported again after this many SUs (about half an hour
/// at 600 bps), for consumers that missed it.
const REPORT_AGAIN_SUS: u32 = 5_000;

impl SpotBeamMap {
    /// Forget a half-received map after a gap in the input.
    pub fn suspend(&mut self) {
        self.beams = None;
        self.unsure.clear();
    }

    /// Feed one CRC-valid SU; returns the map when this unit confirms it.
    pub fn push(&mut self, su: &[u8]) -> Option<serde_json::Value> {
        if su.len() < SU_LEN {
            return None;
        }
        self.since_report = self.since_report.saturating_add(1);
        if !matches!(su[0], 0x18 | 0x19) {
            return None;
        }
        let index = usize::from(su[2]);
        let part: [u8; 7] = su[3..10].try_into().ok()?;
        // Parts of another revision, or of a map that changed without one.
        let other = |b: &BeamParts| {
            b.revision != su[1]
                || b.parts.get(index).is_some_and(|p| p.is_some_and(|p| p != part))
                || (b.first && (index >= b.parts.len() || (su[0] == 0x18 && index + 1 != b.parts.len())))
        };
        if self.beams.as_ref().is_none_or(other) {
            self.beams = Some(BeamParts { revision: su[1], parts: Vec::new(), first: false });
        }
        let table = self.beams.as_mut()?;
        if su[0] == 0x18 {
            table.first = true;
            table.parts.resize(index + 1, None);
        } else if index >= table.parts.len() {
            table.parts.resize(index + 1, None);
        }
        table.parts[index] = Some(part);
        if !table.first {
            return None;
        }
        let parts: Vec<[u8; 7]> = table.parts.iter().rev().copied().collect::<Option<_>>()?;
        // The next map is put together from new parts only.
        self.beams = None;
        let bytes = parts.concat();
        if bytes == self.reported && self.since_report < REPORT_AGAIN_SUS {
            return None;
        }
        let beams = spot_beams(&bytes)?;
        if bytes != self.reported && bytes != self.unsure {
            self.unsure = bytes;
            return None;
        }
        self.unsure.clear();
        self.reported = bytes;
        self.since_report = 0;
        Some(serde_json::json!({
            "su_type": "spot-beam-map",
            "revision": su[1] & 0x3F,
            "beams": beams,
        }))
    }
}

/// The beams of a joined spot-beam map, or `None` if it does not parse whole
/// (parts missing at the front, or anything but zeros left over).
fn spot_beams(bytes: &[u8]) -> Option<Vec<serde_json::Value>> {
    let (&count, mut rest) = bytes.split_first()?;
    let mut beams = Vec::with_capacity(usize::from(count));
    for _ in 0..count {
        let [number, points, tail @ ..] = rest else { return None };
        let len = usize::from(*points) * 2;
        if *points < 3 || tail.len() < len {
            return None;
        }
        let outline = tail[..len]
            .chunks_exact(2)
            .map(|p| {
                let v = i32::from(u16::from_be_bytes([p[0], p[1]]));
                let (lat, lon) = (v / 360 - 90, v % 360 - 180);
                (lat <= 90).then(|| serde_json::json!([lat, lon]))
            })
            .collect::<Option<Vec<_>>>()?;
        beams.push(serde_json::json!({ "beam": number & 0x3F, "outline": outline }));
        rest = &tail[len..];
    }
    (count > 0 && rest.len() < 7 && rest.iter().all(|&b| b == 0)).then_some(beams)
}

/// Classify one CRC-valid 12-byte P-channel SU into a structured value,
/// when its type carries non-user-data control information we decode.
/// Returns `None` for user-data ISU/SSU (0x71/0xC0|seq) and fill (0x01),
/// which are handled by the reassembler, and for types we only frame but
/// don't yet interpret. The `kind` field in each result is the message
/// `MessageBody::Aero` kind tag. (Type table: JAERO `AEROTypeP`.)
pub fn parse_p_su(su: &[u8]) -> Option<serde_json::Value> {
    if su.len() < SU_LEN {
        return None;
    }
    match su[0] {
        0x31..=0x34 => parse_c_assignment(su),
        0x10..=0x17 => parse_log_control(su),
        0x21 => parse_call_announcement(su),
        0x51 => parse_t_channel_assignment(su),
        0x05 => parse_smc_channels(su),
        0x07 => parse_beam_support(su),
        0x0A => parse_broadcast_index(su),
        0x0C => parse_satellite_id(su),
        0x28 => parse_eirp_table(su),
        0x40 => parse_pr_control_isu(su),
        0x41 => parse_t_control_isu(su),
        0x61 => parse_rqa(su),
        0x62 => parse_rack_tack(su),
        0x74 | 0x76 => parse_lsdu(su),
        _ => None,
    }
}

/// JAERO's P/R-channel-control bit-rate code → bps map (`aerol.cpp`
/// `P_R_channel_control_ISU` handler, byte8 high nibble). Code 8 is
/// reserved (JAERO falls through to default −1).
fn control_isu_bitrate(code: u8) -> Option<u32> {
    match code {
        0 => Some(600),
        1 => Some(1200),
        2 => Some(2400),
        3 => Some(4800),
        4 => Some(6000),
        5 => Some(5250),
        6 => Some(10500),
        7 => Some(8400),
        9 => Some(21000),
        _ => None, // JAERO bitrate = -1
    }
}

/// Data EIRP-table broadcast, complete sequence (P-channel type 0x28).
/// JAERO (`AEROTypeP::Data_EIRP_table_broadcast_complete_sequence`) names
/// this type and decodes no further fields; we surface the named event.
pub fn parse_eirp_table(su: &[u8]) -> Option<serde_json::Value> {
    if su.len() < SU_LEN || su[0] != 0x28 {
        return None;
    }
    Some(serde_json::json!({ "su_type": "eirp-table-broadcast" }))
}

/// P/R-channel control ISU (P-channel type 0x40): the GES advertises a
/// Pd (packet-data) carrier — its frequency, bit rate, and whether it is
/// a spot-beam carrier. JAERO (`aerol.cpp` `P_R_channel_control_ISU`):
/// - GES   = octet 5                                   [byte5 = su[4]]
/// - bitrate code = (byte8 >> 4) & 0x0F → bps table    [byte8 = su[7]]
/// - channel = ((byte9 & 0x7F) << 8) | byte10          [byte9/10 = su[8]/su[9]]
/// - freq = channel × 0.0025 + 1510.0 MHz; spot beam = byte9 bit 7.
/// (byteN = our su[N-1], JAERO's 1-based octet indexing.)
pub fn parse_pr_control_isu(su: &[u8]) -> Option<serde_json::Value> {
    if su.len() < SU_LEN || su[0] != 0x40 {
        return None;
    }
    let ges_id = su[4];
    let bitrate_code = (su[7] >> 4) & 0x0F;
    let channel = (((su[8] & 0x7F) as u32) << 8) | su[9] as u32;
    let freq = channel as f64 * 0.0025 + 1510.0;
    let mut v = serde_json::json!({
        "su_type": "pr-channel-control-isu",
        "aes_id": aes_ges(su).0,
        "ges_id": ges_id,
        "pd_mhz": freq,
        "spotbeam": su[8] & 0x80 != 0,
    });
    // JAERO maps the bit-rate code through a table; reserved codes (8 and
    // ≥10) become −1 there — we omit the field rather than emit a bogus rate.
    if let Some(br) = control_isu_bitrate(bitrate_code) {
        v["bit_rate"] = serde_json::json!(br);
    }
    Some(v)
}

/// T-channel control ISU (P-channel type 0x41): the first unit of a list of
/// T channels for one aircraft; [`ChannelLists`] reports the whole list.
pub fn parse_t_control_isu(su: &[u8]) -> Option<serde_json::Value> {
    if su.len() < SU_LEN || su[0] != 0x41 {
        return None;
    }
    let (aes_id, ges_id) = aes_ges(su);
    Some(serde_json::json!({
        "su_type": "t-channel-control-isu",
        "aes_id": aes_id,
        "ges_id": ges_id,
    }))
}

/// Request for acknowledgement, RQA (P-channel type 0x61, JAERO
/// `Request_for_acknowledgement_RQA_P_channel`), with the Q and reference
/// numbers of the message it asks about.
pub fn parse_rqa(su: &[u8]) -> Option<serde_json::Value> {
    if su.len() < SU_LEN || su[0] != 0x61 {
        return None;
    }
    let ((aes_id, ges_id), (qno, refno)) = (aes_ges(su), q_ref(su[5]));
    Some(serde_json::json!({
        "su_type": "request-for-acknowledgement",
        "aes_id": aes_id,
        "ges_id": ges_id,
        "qno": qno,
        "refno": refno,
    }))
}

/// Acknowledge, RACK/TACK (P-channel type 0x62, JAERO
/// `Acknowledge_RACK_TACK_P_channel`), with the Q and reference numbers of
/// the message. Octet 7 is `8E` or `0E` when all of it arrived; `10` or `20`
/// asks for one or two units again, whose sequence numbers follow.
pub fn parse_rack_tack(su: &[u8]) -> Option<serde_json::Value> {
    if su.len() < SU_LEN || su[0] != 0x62 {
        return None;
    }
    let ((aes_id, ges_id), (qno, refno)) = (aes_ges(su), q_ref(su[5]));
    let mut v = serde_json::json!({
        "su_type": "acknowledge",
        "aes_id": aes_id,
        "ges_id": ges_id,
        "qno": qno,
        "refno": refno,
    });
    match su[6] {
        0x8E | 0x0E => v["complete"] = serde_json::json!(true),
        0x10 | 0x20 => {
            let n = usize::from(su[6] >> 4);
            v["complete"] = serde_json::json!(false);
            v["resend_seq"] = serde_json::json!(&su[7..7 + n]);
        }
        _ => {}
    }
    Some(v)
}

/// Short LSDU user-data ISU (P-channel types 0x74/0x76): JAERO names the
/// 3-octet (0x74) and 4-octet (0x76) LSDU RLS P-channel user-data types
/// and decodes no further fields (they are not run through the ISU/SSU
/// reassembler), so we surface the named event with the LSDU length.
pub fn parse_lsdu(su: &[u8]) -> Option<serde_json::Value> {
    if su.len() < SU_LEN {
        return None;
    }
    let octets = match su[0] {
        0x74 => 3,
        0x76 => 4,
        _ => return None,
    };
    Some(serde_json::json!({ "su_type": "short-lsdu", "lsdu_octets": octets }))
}

/// `MessageBody::Aero` kind tag for a structured P-SU value.
pub fn p_su_kind(v: &serde_json::Value) -> String {
    v["su_type"].as_str().unwrap_or("aero-su").to_owned()
}

/// Receive/transmit channel frequencies (MHz) for an assignment-style SU,
/// from octets 7/8 (rx) and 9/10 (tx) — our `su[6..=9]`. The high bit of
/// each high octet flags a spot beam; the low 15 bits index 2.5 kHz steps
/// from 1510.0 MHz (receive, AES→GES Pd/voice) and 1611.5 MHz (transmit,
/// GES→AES). (JAERO `SendCAssignment` / `CreateCAssignmentItem`.)
fn assignment_freqs(su: &[u8]) -> (f64, bool, f64, bool) {
    let rx_chan = (((su[6] & 0x7F) as u32) << 8) | su[7] as u32;
    let tx_chan = (((su[8] & 0x7F) as u32) << 8) | su[9] as u32;
    (
        rx_chan as f64 * 0.0025 + 1510.0,
        su[6] & 0x80 != 0,
        tx_chan as f64 * 0.0025 + 1611.5,
        su[8] & 0x80 != 0,
    )
}

/// Call_announcement SU (P-channel type 0x21): the GES announces an
/// incoming call to an aircraft, naming the receive/transmit channel pair
/// it should use. JAERO routes this through `SendCAssignment`, i.e. it
/// reuses the C-channel-assignment octet layout (AES octets 2–4, GES
/// octet 5, rx octets 7/8, tx octets 9/10, spot-beam flags in the high
/// octets).
pub fn parse_call_announcement(su: &[u8]) -> Option<serde_json::Value> {
    if su.len() < SU_LEN || su[0] != 0x21 {
        return None;
    }
    let (aes_id, ges_id) = aes_ges(su);
    let (rx_mhz, rx_spot, tx_mhz, tx_spot) = assignment_freqs(su);
    Some(serde_json::json!({
        "su_type": "call-announcement",
        "aes_id": aes_id,
        "ges_id": ges_id,
        "receive_mhz": rx_mhz,
        "transmit_mhz": tx_mhz,
        "receive_spotbeam": rx_spot,
        "transmit_spotbeam": tx_spot,
    }))
}

/// T_channel_assignment SU (P-channel type 0x51): the GES assigns a
/// reservation (TDMA) T channel to an aircraft for burst data return.
/// JAERO names this type but decodes no further fields beyond the common
/// AES/GES addressing, so we surface just the named assignment event with
/// AES (octets 2–4) and GES (octet 5).
pub fn parse_t_channel_assignment(su: &[u8]) -> Option<serde_json::Value> {
    if su.len() < SU_LEN || su[0] != 0x51 {
        return None;
    }
    let (aes_id, ges_id) = aes_ges(su);
    // Octet 7: Q and reference numbers of the message the time is for.
    let (qno, refno) = q_ref(su[6]);
    Some(serde_json::json!({
        "su_type": "t-channel-assignment",
        "aes_id": aes_id,
        "ges_id": ges_id,
        "qno": qno,
        "refno": refno,
    }))
}

/// AES system-table broadcast: satellite_identification (P-channel type
/// 0x0C). The GES broadcasts which satellite serves this beam, its orbital
/// longitude, and the Psmc (P-channel) carrier frequencies. JAERO
/// (`aerol.cpp`):
/// - seqno  = (byte3 >> 2) & 0x3F                  [byte3 = su[2]]
/// - satid  = ((byte3 << 4) & 0x30) | ((byte4 >> 4) & 0x0F)   [byte4 = su[3]]
/// - longitude = byte6 × 1.5 degrees (>180 ⇒ west)  [byte6 = su[5]]
/// - Psmc1 = (((byte7&0x7F)<<8 | byte8) × 0.0025) + 1510.0 MHz, spot-beam
///   in byte7 bit 7                                 [byte7/8 = su[6]/su[7]]
/// - Psmc2 likewise from byte9/byte10 (omitted when its channel is 0).
pub fn parse_satellite_id(su: &[u8]) -> Option<serde_json::Value> {
    if su.len() < SU_LEN || su[0] != 0x0C {
        return None;
    }
    let byte3 = su[2] as u16;
    let byte4 = su[3] as u16;
    let seqno = (byte3 >> 2) & 0x3F;
    let satid = ((byte3 << 4) & 0x30) | ((byte4 >> 4) & 0x0F);
    let longitude = su[5] as f64 * 1.5;
    let (lon_value, lon_dir) = if longitude > 180.0 {
        (360.0 - longitude, "W")
    } else {
        (longitude, "E")
    };
    let channel1 = (((su[6] & 0x7F) as u32) << 8) | su[7] as u32;
    let channel2 = (((su[8] & 0x7F) as u32) << 8) | su[9] as u32;
    let psmc1 = channel1 as f64 * 0.0025 + 1510.0;
    let mut v = serde_json::json!({
        "su_type": "satellite-id",
        "seq": seqno,
        "satellite_id": satid,
        "longitude_deg": lon_value,
        "longitude_dir": lon_dir,
        "psmc1_mhz": psmc1,
        "psmc1_spotbeam": su[6] & 0x80 != 0,
    });
    // JAERO only reports Psmc2 when its channel is non-zero.
    if channel2 != 0 {
        let psmc2 = channel2 as f64 * 0.0025 + 1510.0;
        v["psmc2_mhz"] = serde_json::json!(psmc2);
        v["psmc2_spotbeam"] = serde_json::json!(su[8] & 0x80 != 0);
    }
    Some(v)
}

/// AES system-table broadcast: GES Psmc and Rsmc channels (P-channel type
/// 0x05). A GES broadcasts its P-channel (Psmc, AES receive) and R-channel
/// (Rsmc, AES transmit) carrier frequencies across a sequence of SUs
/// indexed by `lsu`. JAERO (`aerol.cpp`):
/// - seqno = (byte3 >> 2) & 0x3F, lsu = byte3 & 0x03   [byte3 = su[2]]
/// - ges   = byte4                                      [byte4 = su[3]]
/// - three 16-bit channels at byte5/6, byte7/8, byte9/10 → ×0.0025 +1510.0
/// - the Rsmc (transmit) carriers sit +101.5 MHz from the channel base:
///   for lsu ≤ 1 the first carrier is the Psmc (RX) and carriers 2,3 are
///   Rsmc0,Rsmc1 (TX, +101.5); for lsu ≥ 2 all three are Rsmc carriers
///   (TX, +101.5) — Rsmc2..4 (lsu 2) / Rsmc5..7 (lsu 3).
pub fn parse_smc_channels(su: &[u8]) -> Option<serde_json::Value> {
    if su.len() < SU_LEN || su[0] != 0x05 {
        return None;
    }
    let byte3 = su[2];
    let seqno = (byte3 >> 2) & 0x3F;
    let lsu = byte3 & 0x03;
    let ges_id = su[3];
    // As in the other channel fields, the top bit marks a spot-beam carrier.
    let ch = |hi: u8, lo: u8| -> u32 { (((hi & 0x7F) as u32) << 8) | lo as u32 };
    let mut f1 = ch(su[4], su[5]) as f64 * 0.0025 + 1510.0;
    let mut f2 = ch(su[6], su[7]) as f64 * 0.0025 + 1510.0;
    let mut f3 = ch(su[8], su[9]) as f64 * 0.0025 + 1510.0;
    let names: [&str; 3] = if lsu <= 1 {
        // Psmc (RX) + two Rsmc (TX, +101.5).
        f2 += 101.5;
        f3 += 101.5;
        ["psmc_rx", "rsmc0_tx", "rsmc1_tx"]
    } else {
        // All three are Rsmc (TX, +101.5).
        f1 += 101.5;
        f2 += 101.5;
        f3 += 101.5;
        if lsu == 2 {
            ["rsmc2_tx", "rsmc3_tx", "rsmc4_tx"]
        } else {
            ["rsmc5_tx", "rsmc6_tx", "rsmc7_tx"]
        }
    };
    Some(serde_json::json!({
        "su_type": "smc-channels",
        "seq": seqno,
        "lsu": lsu,
        "ges_id": ges_id,
        "channels": [
            { "name": names[0], "mhz": f1, "spotbeam": su[4] & 0x80 != 0 },
            { "name": names[1], "mhz": f2, "spotbeam": su[6] & 0x80 != 0 },
            { "name": names[2], "mhz": f3, "spotbeam": su[8] & 0x80 != 0 },
        ],
    }))
}

/// AES system-table broadcast: GES beam support (P-channel type 0x07).
/// JAERO names this type (`AEROTypeP`) but decodes no further fields. Octet 4
/// is the station and octets 5-7 are a bitmap, lowest bit first: bit 0 is the
/// global beam, bit n is beam n of the spot-beam map ([`SpotBeamMap`]).
pub fn parse_beam_support(su: &[u8]) -> Option<serde_json::Value> {
    if su.len() < SU_LEN || su[0] != 0x07 {
        return None;
    }
    let map = u32::from_le_bytes([su[4], su[5], su[6], 0]);
    let spot: Vec<u32> = (1..24).filter(|n| map >> n & 1 == 1).collect();
    Some(serde_json::json!({
        "su_type": "ges-beam-support",
        "ges_id": su[3],
        "global_beam": map & 1 == 1,
        "spot_beams": spot,
    }))
}

/// AES system-table broadcast: index (P-channel type 0x0A). JAERO names
/// this type but decodes no further fields; we surface the named broadcast.
/// With nothing after the sequence number (octet 3) it is filler, sent in turn
/// with type 0x26 wherever a traffic channel has nothing to say, and is not
/// reported.
pub fn parse_broadcast_index(su: &[u8]) -> Option<serde_json::Value> {
    if su.len() < SU_LEN || su[0] != 0x0A || su[3..10].iter().all(|&b| b == 0) {
        return None;
    }
    Some(serde_json::json!({ "su_type": "broadcast-index" }))
}

pub fn fill_su() -> Vec<u8> {
    su_with_crc(vec![0x01, 0, 0, 0, 0, 0, 0, 0, 0, 0])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// VERIFY-8: the AEROTypeP / AEROTypeR / AEROTypeC enumerator hex
    /// values this crate dispatches on are pinned against the JAERO source
    /// (`JAERO/aerol.h`, namespaces `AEROTypeP` / `AEROTypeR` / `AEROTypeC`,
    /// fetched from github.com/jontio/JAERO master). Every value below is
    /// transcribed verbatim from that header; this test fails if a handler's
    /// type byte ever drifts from the JAERO enumerator it claims to decode.
    ///
    /// No mismatches were found during VERIFY-8 — every type byte already
    /// matched JAERO; this test locks that in.
    #[test]
    fn aero_type_enumerators_match_jaero_aerol_h() {
        // ---- AEROTypeP (aerol.h `namespace AEROTypeP`) ----------------
        // Build a CRC-valid 12-byte SU with the given type byte.
        let p = |su0: u8| -> serde_json::Value {
            let mut s = vec![0u8; 10];
            s[0] = su0;
            s[9] = u8::from(su0 == 0x0A); // an empty 0x0A is filler
            parse_p_su(&su_with_crc(s)).unwrap_or(serde_json::Value::Null)
        };
        // Fill (0x01) and the reserved types (0x00/0x18/0x19/0x26) are
        // named-but-not-classified in JAERO; parse_p_su returns None → Null.
        for reserved in [0x00u8, 0x01, 0x18, 0x19, 0x26] {
            assert!(p(reserved).is_null(), "P 0x{reserved:02X} not classified");
        }
        // AES system-table broadcasts.
        assert_eq!(p(0x05)["su_type"], "smc-channels");
        assert_eq!(p(0x07)["su_type"], "ges-beam-support");
        assert_eq!(p(0x0A)["su_type"], "broadcast-index");
        assert_eq!(p(0x0C)["su_type"], "satellite-id");
        // System log-on/log-off (0x10..=0x17).
        let log_events = [
            (0x10u8, "log-on-request"),
            (0x11, "log-on-confirm"),
            (0x12, "log-off-request"),
            (0x13, "log-on-reject"),
            (0x14, "log-on-interrogation"),
            (0x15, "log-on-log-off-acknowledge"),
            (0x16, "log-on-prompt"),
            (0x17, "data-channel-reassignment"),
        ];
        for (ty, event) in log_events {
            assert_eq!(p(ty)["su_type"], "log-control", "P 0x{ty:02X}");
            assert_eq!(p(ty)["event"], event, "P 0x{ty:02X}");
        }
        // Call initiation, EIRP, C-channel related, channel info, ack, LSDU.
        assert_eq!(p(0x21)["su_type"], "call-announcement");
        assert_eq!(p(0x28)["su_type"], "eirp-table-broadcast");
        // 0x30 Call_progress is named on the P channel but JAERO decodes no
        // P-channel fields for it (it is a C/R-channel event) — not in our
        // P dispatch, so None.
        assert!(p(0x30).is_null(), "P 0x30 Call_progress not classified");
        let c_assign = [
            (0x31u8, "distress"),
            (0x32, "flight-safety"),
            (0x33, "other-safety"),
            (0x34, "non-safety"),
        ];
        for (ty, service) in c_assign {
            assert_eq!(p(ty)["su_type"], "c-channel-assignment", "P 0x{ty:02X}");
            assert_eq!(p(ty)["service"], service, "P 0x{ty:02X}");
        }
        assert_eq!(p(0x40)["su_type"], "pr-channel-control-isu");
        assert_eq!(p(0x41)["su_type"], "t-channel-control-isu");
        assert_eq!(p(0x51)["su_type"], "t-channel-assignment");
        assert_eq!(p(0x61)["su_type"], "request-for-acknowledgement");
        assert_eq!(p(0x62)["su_type"], "acknowledge");
        // User data: ISU 0x71 routes to the reassembler (None from classifier);
        // the 3-/4-octet LSDU types are named events.
        assert!(p(0x71).is_null(), "P 0x71 ISU → reassembler");
        assert_eq!(p(0x74)["lsdu_octets"], 3);
        assert_eq!(p(0x76)["lsdu_octets"], 4);

        // ---- AEROTypeR (aerol.h `namespace AEROTypeR`) ----------------
        // (enumerator, hex value, our su_type, request_kind) verbatim.
        let r = |su2: u8| -> serde_json::Value {
            let mut s = vec![0u8; R_SU_LEN];
            s[1] = 0x00; // user-data flag clear → control SU
            s[2] = su2; // JAERO infofield[2] holds the R control type
            let crc = HDLC_FCS.checksum(&s[..17]);
            s[17] = (crc & 0xFF) as u8;
            s[18] = (crc >> 8) as u8;
            parse_r_su(&s).unwrap_or(serde_json::Value::Null)
        };
        let r_types = [
            (0x20u8, "r-access-request", Some("general-telephone")),
            (0x23, "r-access-request", Some("abbreviated-telephone")),
            (0x22, "r-access-request", Some("data")),
            (0x61, "r-request-for-acknowledgement", None),
            (0x62, "r-acknowledgement", None),
            (0x12, "r-log-on-off-control", None),
            (0x30, "r-call-progress", None),
            (0x15, "r-log-on-off-acknowledgement", None),
            (0x17, "r-log-control-ready-for-reassignment", None),
            (0x60, "r-telephony-acknowledge", None),
        ];
        for (ty, su_type, kind) in r_types {
            let v = r(ty);
            assert_eq!(v["su_type"], su_type, "R 0x{ty:02X}");
            assert_eq!(v["su_type_hex"], format!("0x{ty:02X}"), "R 0x{ty:02X}");
            match kind {
                Some(k) => assert_eq!(v["request_kind"], k, "R 0x{ty:02X}"),
                None => assert!(v.get("request_kind").is_none(), "R 0x{ty:02X}"),
            }
        }

        // ---- AEROTypeC (aerol.h `namespace AEROTypeC`) ----------------
        // Fill 0x01, Call_progress 0x30, Telephony_acknowledge 0x60.
        assert_eq!(crate::cchannel::su_type_name(0x01), "fill");
        assert_eq!(crate::cchannel::su_type_name(0x30), "call-progress");
        assert_eq!(crate::cchannel::su_type_name(0x60), "telephony-acknowledge");
        // Any type not in AEROTypeC names as "other".
        assert_eq!(crate::cchannel::su_type_name(0x71), "other");
    }

    #[test]
    fn c_assignment_parses_frequencies() {
        // type 0x32 flight-safety, AES ABCDEF, GES 0x44,
        // rx channel 4000 (spot beam), tx channel 2000.
        let mut su10 = vec![0u8; 10];
        su10[0] = 0x32;
        su10[1..4].copy_from_slice(&[0xAB, 0xCD, 0xEF]);
        su10[4] = 0x44;
        su10[6] = 0x80 | ((4000u16 >> 8) as u8);
        su10[7] = (4000u16 & 0xFF) as u8;
        su10[8] = (2000u16 >> 8) as u8;
        su10[9] = (2000u16 & 0xFF) as u8;
        let su = su_with_crc(su10);
        let a = parse_c_assignment(&su).unwrap();
        assert_eq!(a["service"], "flight-safety");
        assert_eq!(a["aes_id"], "ABCDEF");
        assert_eq!(a["ges_id"], 0x44);
        assert_eq!(a["receive_mhz"], 1520.0);
        assert_eq!(a["transmit_mhz"], 1616.5);
        assert_eq!(a["receive_spotbeam"], true);
        assert_eq!(a["transmit_spotbeam"], false);
        // non-assignment types pass through
        assert!(parse_c_assignment(&[0x71; 12]).is_none());
    }

    /// AERO-1.1: log-on/log-off control SUs (0x10–0x17).
    /// Oracle = JAERO `aerol.h` AEROTypeP names + `aerol.cpp` SendLogOnOff
    /// field layout (AESID = octets 2–4 → our su[1..4]; GESID = octet 5 →
    /// su[4]).
    #[test]
    fn log_control_classifies_all_eight_types() {
        // JAERO AEROTypeP enumerators for the log-on/log-off block.
        let expect = [
            (0x10u8, "log-on-request", "aes-to-ges"),
            (0x11, "log-on-confirm", "ges-to-aes"),
            (0x12, "log-off-request", "aes-to-ges"),
            (0x13, "log-on-reject", "ges-to-aes"),
            (0x14, "log-on-interrogation", "ges-to-aes"),
            (0x15, "log-on-log-off-acknowledge", "either"),
            (0x16, "log-on-prompt", "ges-to-aes"),
            (0x17, "data-channel-reassignment", "ges-to-aes"),
        ];
        for (ty, event, direction) in expect {
            // AES 0xABCDEF, GES 0x2A in JAERO's SendLogOnOff octet layout.
            let mut su10 = vec![0u8; 10];
            su10[0] = ty;
            su10[1..4].copy_from_slice(&[0xAB, 0xCD, 0xEF]);
            su10[4] = 0x2A;
            let su = su_with_crc(su10);
            let v = parse_log_control(&su).expect("log-control SU parses");
            assert_eq!(v["su_type"], "log-control");
            assert_eq!(v["su_type_hex"], format!("0x{ty:02X}"));
            assert_eq!(v["event"], event, "type 0x{ty:02X}");
            assert_eq!(v["direction"], direction, "type 0x{ty:02X}");
            assert_eq!(v["aes_id"], "ABCDEF");
            assert_eq!(v["ges_id"], 0x2A);
            // parse_p_su dispatches to the same handler.
            assert_eq!(parse_p_su(&su).unwrap()["event"], event);
        }
        // Out-of-range / non-log types are not classified as log-control.
        assert!(parse_log_control(&[0x01; 12]).is_none()); // fill
        assert!(parse_log_control(&[0x18; 12]).is_none()); // reserved_18
        assert!(parse_log_control(&[0x0F; 12]).is_none()); // below range
        assert!(parse_log_control(&[0x71; 12]).is_none()); // user-data ISU
    }

    /// AERO-1.2: Call_announcement 0x21 reuses JAERO's SendCAssignment
    /// octet layout — rx from octets 7/8 (+1510.0), tx from 9/10
    /// (+1611.5), spot-beam in the high octets. Same arithmetic as the
    /// verified C-assignment path.
    #[test]
    fn call_announcement_parses_channel_pair() {
        let mut su10 = vec![0u8; 10];
        su10[0] = 0x21;
        su10[1..4].copy_from_slice(&[0xAB, 0xCD, 0xEF]);
        su10[4] = 0x44;
        // rx channel 4000 (spot beam), tx channel 2000 (global).
        su10[6] = 0x80 | ((4000u16 >> 8) as u8);
        su10[7] = (4000u16 & 0xFF) as u8;
        su10[8] = (2000u16 >> 8) as u8;
        su10[9] = (2000u16 & 0xFF) as u8;
        let su = su_with_crc(su10);
        let v = parse_call_announcement(&su).unwrap();
        assert_eq!(v["su_type"], "call-announcement");
        assert_eq!(v["aes_id"], "ABCDEF");
        assert_eq!(v["ges_id"], 0x44);
        assert_eq!(v["receive_mhz"], 4000.0 * 0.0025 + 1510.0); // 1520.0
        assert_eq!(v["transmit_mhz"], 2000.0 * 0.0025 + 1611.5); // 1616.5
        assert_eq!(v["receive_spotbeam"], true);
        assert_eq!(v["transmit_spotbeam"], false);
        assert_eq!(parse_p_su(&su).unwrap()["su_type"], "call-announcement");
        // Other types are not call announcements.
        assert!(parse_call_announcement(&[0x32; 12]).is_none());
    }

    /// AERO-1.2: T_channel_assignment 0x51. JAERO names this type and
    /// decodes no further fields than the common AES/GES addressing, so we
    /// surface exactly that.
    #[test]
    fn t_channel_assignment_named_with_addressing() {
        let mut su10 = vec![0u8; 10];
        su10[0] = 0x51;
        su10[1..4].copy_from_slice(&[0x12, 0x34, 0x56]);
        su10[4] = 0x07;
        let su = su_with_crc(su10);
        let v = parse_t_channel_assignment(&su).unwrap();
        assert_eq!(v["su_type"], "t-channel-assignment");
        assert_eq!(v["aes_id"], "123456");
        assert_eq!(v["ges_id"], 0x07);
        assert_eq!(parse_p_su(&su).unwrap()["su_type"], "t-channel-assignment");
        assert!(parse_t_channel_assignment(&[0x21; 12]).is_none());
    }

    /// AERO-1.3: satellite_identification 0x0C. Field layout from JAERO
    /// `aerol.cpp` (seqno, satid split across byte3/byte4, longitude =
    /// byte6×1.5°, Psmc1/2 from byte7/8 and byte9/10). Two cases pin the
    /// satid bit-split and the east/west longitude rule.
    #[test]
    fn satellite_id_decodes_jaero_layout() {
        // satid = 20 (needs the high 2 bits), seqno = 10, longitude byte
        // 200 → 300.0° → 60.0°W, Psmc1 channel 0x0123 (global),
        // Psmc2 channel 0x0456 (spot beam).
        let mut su10 = vec![0u8; 10];
        su10[0] = 0x0C;
        // byte3 (su[2]): seqno<<2 | satid_hi(=(20>>4)&3=1) = 40|1 = 0x29.
        su10[2] = 0x29;
        // byte4 (su[3]): satid_lo(=20&0xF=4) << 4 = 0x40.
        su10[3] = 0x40;
        // byte6 (su[5]): longitude index 200 → 300.0° → 60.0°W.
        su10[5] = 200;
        // byte7/8 (su[6]/su[7]): Psmc1 channel 0x0123 (no spot beam).
        su10[6] = 0x01;
        su10[7] = 0x23;
        // byte9/10 (su[8]/su[9]): Psmc2 channel 0x0456 + spot beam bit.
        su10[8] = 0x80 | 0x04;
        su10[9] = 0x56;
        let su = su_with_crc(su10);
        let v = parse_satellite_id(&su).unwrap();
        assert_eq!(v["su_type"], "satellite-id");
        assert_eq!(v["seq"], 10);
        assert_eq!(v["satellite_id"], 20);
        assert_eq!(v["longitude_deg"], 60.0); // 360 - 300
        assert_eq!(v["longitude_dir"], "W");
        assert_eq!(v["psmc1_mhz"], 0x0123 as f64 * 0.0025 + 1510.0);
        assert_eq!(v["psmc1_spotbeam"], false);
        assert_eq!(v["psmc2_mhz"], 0x0456 as f64 * 0.0025 + 1510.0);
        assert_eq!(v["psmc2_spotbeam"], true);
        assert_eq!(parse_p_su(&su).unwrap()["su_type"], "satellite-id");

        // East longitude, satid in low nibble only, no Psmc2 (channel 0).
        let mut su10 = vec![0u8; 10];
        su10[0] = 0x0C;
        su10[2] = 40; // seqno 10, satid_hi 0
        su10[3] = 0x50; // satid_lo 5
        su10[5] = 100; // 150.0°E
        su10[6] = 0x02;
        su10[7] = 0x00; // Psmc1 channel 0x0200
        // su[8]/su[9] left 0 → no Psmc2 reported.
        let su = su_with_crc(su10);
        let v = parse_satellite_id(&su).unwrap();
        assert_eq!(v["satellite_id"], 5);
        assert_eq!(v["longitude_deg"], 150.0);
        assert_eq!(v["longitude_dir"], "E");
        assert!(v.get("psmc2_mhz").is_none());
        assert!(parse_satellite_id(&[0x05; 12]).is_none());
    }

    /// AERO-1.3: GES Psmc/Rsmc channels 0x05. Field layout from JAERO
    /// `aerol.cpp`: seqno/lsu from byte3, GES from byte4, three channels,
    /// the Rsmc (TX) carriers offset +101.5 MHz. Covers lsu≤1 (Psmc+Rsmc)
    /// and lsu≥2 (all-Rsmc) cases.
    #[test]
    fn smc_channels_decodes_jaero_layout() {
        let base = |ch: u32| ch as f64 * 0.0025 + 1510.0;
        // lsu = 0: first carrier is Psmc (RX), next two Rsmc (TX, +101.5).
        let mut su10 = vec![0u8; 10];
        su10[0] = 0x05;
        su10[2] = (7 << 2) | 0; // seqno 7, lsu 0
        su10[3] = 0x2A; // GES 0x2A
        su10[4] = 0x01;
        su10[5] = 0x00; // ch1 0x0100
        su10[6] = 0x02;
        su10[7] = 0x00; // ch2 0x0200
        su10[8] = 0x83;
        su10[9] = 0x00; // ch3 0x0300, on a spot beam
        let su = su_with_crc(su10);
        let v = parse_smc_channels(&su).unwrap();
        assert_eq!(v["su_type"], "smc-channels");
        assert_eq!((&v["channels"][0]["spotbeam"], &v["channels"][2]["spotbeam"]), (&false.into(), &true.into()));
        assert_eq!(v["seq"], 7);
        assert_eq!(v["lsu"], 0);
        assert_eq!(v["ges_id"], 0x2A);
        let ch = v["channels"].as_array().unwrap();
        assert_eq!(ch[0]["name"], "psmc_rx");
        assert_eq!(ch[0]["mhz"], base(0x0100));
        assert_eq!(ch[1]["name"], "rsmc0_tx");
        assert_eq!(ch[1]["mhz"], base(0x0200) + 101.5);
        assert_eq!(ch[2]["name"], "rsmc1_tx");
        assert_eq!(ch[2]["mhz"], base(0x0300) + 101.5);
        assert_eq!(parse_p_su(&su).unwrap()["su_type"], "smc-channels");

        // lsu = 2: all three are Rsmc (TX, +101.5), named Rsmc2..4.
        let mut su10 = vec![0u8; 10];
        su10[0] = 0x05;
        su10[2] = (3 << 2) | 2; // seqno 3, lsu 2
        su10[3] = 0x11;
        su10[4] = 0x04;
        su10[5] = 0x00; // ch1 0x0400
        let su = su_with_crc(su10);
        let v = parse_smc_channels(&su).unwrap();
        assert_eq!(v["lsu"], 2);
        let ch = v["channels"].as_array().unwrap();
        assert_eq!(ch[0]["name"], "rsmc2_tx");
        assert_eq!(ch[0]["mhz"], base(0x0400) + 101.5);
        assert_eq!(ch[1]["name"], "rsmc3_tx");
        assert_eq!(ch[2]["name"], "rsmc4_tx");
        assert!(parse_smc_channels(&[0x0C; 12]).is_none());
    }

    /// AERO-1.3: 0x07 GES beam support and 0x0A broadcast index are named
    /// by JAERO without further field decode; we surface the named events.
    #[test]
    fn beam_support_and_broadcast_index_named() {
        let mut su10 = vec![0u8; 10];
        su10[0] = 0x07;
        let su = su_with_crc(su10);
        assert_eq!(parse_beam_support(&su).unwrap()["su_type"], "ges-beam-support");
        assert_eq!(parse_p_su(&su).unwrap()["su_type"], "ges-beam-support");

        let mut su10 = vec![0u8; 10];
        su10[0] = 0x0A;
        assert!(parse_p_su(&su_with_crc(su10.clone())).is_none(), "idle filler");
        su10[5] = 0x15;
        let su = su_with_crc(su10);
        assert_eq!(parse_broadcast_index(&su).unwrap()["su_type"], "broadcast-index");
        assert_eq!(parse_p_su(&su).unwrap()["su_type"], "broadcast-index");

        assert!(parse_beam_support(&[0x0A; 12]).is_none());
        assert!(parse_broadcast_index(&[0x07; 12]).is_none());
    }

    /// AERO-1.4: P/R-channel control ISU 0x40. Field layout from JAERO
    /// `aerol.cpp` `P_R_channel_control_ISU`: GES = octet 5 (su[4]),
    /// bit-rate code = (byte8>>4)&0x0F mapped through JAERO's table,
    /// channel = ((byte9&0x7F)<<8)|byte10 → ×0.0025+1510.0 MHz, spot-beam =
    /// byte9 bit 7. byteN = su[N-1].
    #[test]
    fn pr_control_isu_decodes_jaero_layout() {
        // GES 0x2A, bit-rate code 1 → 1200 bps, channel 0x0123 (no spot
        // beam). byte8 = su[7] high nibble = code; byte9/10 = su[8]/su[9].
        let mut su10 = vec![0u8; 10];
        su10[0] = 0x40;
        su10[4] = 0x2A; // GES (octet 5)
        su10[7] = 0x10; // byte8: bit-rate code 1 in high nibble
        su10[8] = 0x01; // byte9 high (no spot-beam bit)
        su10[9] = 0x23; // byte10
        let su = su_with_crc(su10);
        let v = parse_pr_control_isu(&su).unwrap();
        assert_eq!(v["su_type"], "pr-channel-control-isu");
        assert_eq!(v["ges_id"], 0x2A);
        assert_eq!(v["bit_rate"], 1200);
        assert_eq!(v["pd_mhz"], 0x0123 as f64 * 0.0025 + 1510.0);
        assert_eq!(v["spotbeam"], false);
        assert_eq!(parse_p_su(&su).unwrap()["su_type"], "pr-channel-control-isu");

        // Spot-beam carrier, bit-rate code 6 → 10500 bps.
        let mut su10 = vec![0u8; 10];
        su10[0] = 0x40;
        su10[4] = 0x11;
        su10[7] = 0x60; // bit-rate code 6
        su10[8] = 0x80 | 0x02; // spot beam + channel high
        su10[9] = 0x00; // channel 0x0200
        let su = su_with_crc(su10);
        let v = parse_pr_control_isu(&su).unwrap();
        assert_eq!(v["bit_rate"], 10500);
        assert_eq!(v["spotbeam"], true);
        assert_eq!(v["pd_mhz"], 0x0200 as f64 * 0.0025 + 1510.0);

        // Reserved bit-rate code 8 → JAERO −1; we omit the field.
        let mut su10 = vec![0u8; 10];
        su10[0] = 0x40;
        su10[7] = 0x80; // code 8 (reserved)
        let su = su_with_crc(su10);
        let v = parse_pr_control_isu(&su).unwrap();
        assert!(v.get("bit_rate").is_none());

        // Whole JAERO bit-rate code table.
        assert_eq!(control_isu_bitrate(0), Some(600));
        assert_eq!(control_isu_bitrate(1), Some(1200));
        assert_eq!(control_isu_bitrate(2), Some(2400));
        assert_eq!(control_isu_bitrate(3), Some(4800));
        assert_eq!(control_isu_bitrate(4), Some(6000));
        assert_eq!(control_isu_bitrate(5), Some(5250));
        assert_eq!(control_isu_bitrate(6), Some(10500));
        assert_eq!(control_isu_bitrate(7), Some(8400));
        assert_eq!(control_isu_bitrate(8), None);
        assert_eq!(control_isu_bitrate(9), Some(21000));
        assert_eq!(control_isu_bitrate(10), None);

        assert!(parse_pr_control_isu(&[0x41; 12]).is_none());
    }

    /// AERO-1.4: the named-only P-channel control/user-data types JAERO
    /// enumerates in `AEROTypeP` but decodes no further fields — EIRP-table
    /// 0x28, T-channel-control-ISU 0x41, RQA 0x61, RACK/TACK 0x62, and the
    /// short 3-/4-octet LSDU user-data types 0x74/0x76. We surface each as
    /// its named event (LSDU also carries its octet length).
    #[test]
    fn named_only_control_types() {
        let named = [
            (0x28u8, "eirp-table-broadcast"),
            (0x41, "t-channel-control-isu"),
            (0x61, "request-for-acknowledgement"),
            (0x62, "acknowledge"),
        ];
        for (ty, name) in named {
            let mut su10 = vec![0u8; 10];
            su10[0] = ty;
            let su = su_with_crc(su10);
            assert_eq!(parse_p_su(&su).unwrap()["su_type"], name, "type 0x{ty:02X}");
        }
        // Each handler rejects other types.
        assert!(parse_eirp_table(&[0x41; 12]).is_none());
        assert!(parse_t_control_isu(&[0x28; 12]).is_none());
        assert!(parse_rqa(&[0x62; 12]).is_none());
        assert!(parse_rack_tack(&[0x61; 12]).is_none());

        // Short LSDU 0x74 (3 octets) / 0x76 (4 octets).
        let mut su10 = vec![0u8; 10];
        su10[0] = 0x74;
        let su = su_with_crc(su10);
        let v = parse_p_su(&su).unwrap();
        assert_eq!(v["su_type"], "short-lsdu");
        assert_eq!(v["lsdu_octets"], 3);

        let mut su10 = vec![0u8; 10];
        su10[0] = 0x76;
        let su = su_with_crc(su10);
        let v = parse_p_su(&su).unwrap();
        assert_eq!(v["su_type"], "short-lsdu");
        assert_eq!(v["lsdu_octets"], 4);

        assert!(parse_lsdu(&[0x71; 12]).is_none());
    }

    /// AERO-3: R-channel named control set. JAERO (`aerol.cpp` R-channel
    /// branch) reads the message type from the third byte (`infofield[2]` =
    /// su[2]) and routes to user-data only when `infofield[1] & 0x08` is
    /// set. The named types are JAERO's `AEROTypeR` enum (`aerol.h`).
    #[test]
    fn r_control_set_classifies_aerotype_r() {
        let expect = [
            (0x20u8, "r-access-request", Some("general-telephone")),
            (0x23, "r-access-request", Some("abbreviated-telephone")),
            (0x22, "r-access-request", Some("data")),
            (0x61, "r-request-for-acknowledgement", None),
            (0x62, "r-acknowledgement", None),
            (0x12, "r-log-on-off-control", None),
            (0x30, "r-call-progress", None),
            (0x15, "r-log-on-off-acknowledgement", None),
            (0x17, "r-log-control-ready-for-reassignment", None),
            (0x60, "r-telephony-acknowledge", None),
        ];
        for (ty, su_type, kind) in expect {
            // Control SU: user-data flag (su[1] bit 3) clear, type at su[2].
            let mut su = vec![0u8; R_SU_LEN];
            su[1] = 0x00; // user-data flag clear
            su[2] = ty;
            let crc = HDLC_FCS.checksum(&su[..17]);
            su[17] = (crc & 0xFF) as u8;
            su[18] = (crc >> 8) as u8;
            assert!(r_su_crc_ok(&su));
            let v = parse_r_su(&su).unwrap_or_else(|| panic!("R type 0x{ty:02X} classifies"));
            assert_eq!(v["su_type"], su_type, "type 0x{ty:02X}");
            assert_eq!(v["su_type_hex"], format!("0x{ty:02X}"));
            match kind {
                Some(k) => assert_eq!(v["request_kind"], k, "type 0x{ty:02X}"),
                None => assert!(v.get("request_kind").is_none(), "type 0x{ty:02X}"),
            }
        }

        // User-data flag set → not a control SU (handled by reassembler).
        let mut su = vec![0u8; R_SU_LEN];
        su[1] = 0x08; // user-data flag
        su[2] = 0x20; // would otherwise be access-request
        let crc = HDLC_FCS.checksum(&su[..17]);
        su[17] = (crc & 0xFF) as u8;
        su[18] = (crc >> 8) as u8;
        assert!(parse_r_su(&su).is_none());

        // Unrecognized control byte → None.
        let mut su = vec![0u8; R_SU_LEN];
        su[2] = 0xAA;
        let crc = HDLC_FCS.checksum(&su[..17]);
        su[17] = (crc & 0xFF) as u8;
        su[18] = (crc >> 8) as u8;
        assert!(parse_r_su(&su).is_none());

        // Wrong length → None.
        assert!(parse_r_su(&[0u8; 12]).is_none());
    }

    /// AERO-3 verify: SEQINDICATOR nibble → (SUindex, SUtotal) must match
    /// JAERO's `RISUData::update` switch exactly (`aerol.cpp` lines 59-87:
    /// 1→(1,1), 2→(1,2), 3→(2,2), 4→(1,3), 5→(2,3), 6→(3,3); k,n 1-based).
    #[test]
    fn seq_indicator_matches_jaero_switch() {
        // (SEQINDICATOR, SUindex 0-based in JAERO, SUtotal in JAERO).
        let jaero = [(1u8, 0u8, 1u8), (2, 0, 2), (3, 1, 2), (4, 0, 3), (5, 1, 3), (6, 2, 3)];
        for (ind, su_index, su_total) in jaero {
            let (k, n) = seq_indicator(ind).unwrap_or_else(|| panic!("SEQINDICATOR {ind}"));
            // Our k is 1-based; JAERO's SUindex is 0-based → k = SUindex+1.
            assert_eq!(k, su_index + 1, "SEQINDICATOR {ind} index");
            assert_eq!(n, su_total, "SEQINDICATOR {ind} total");
            // Round-trip the encoder against the same table.
            assert_eq!(seq_indicator_for(k, n), ind, "SEQINDICATOR {ind} encode");
        }
        // 0 and 7..=15 are not valid SEQINDICATOR values in JAERO's switch.
        assert!(seq_indicator(0).is_none());
        for v in 7..=15 {
            assert!(seq_indicator(v).is_none(), "SEQINDICATOR {v}");
        }
    }

    #[test]
    fn isu_chain_reassembles() {
        let payload: Vec<u8> = (0..27).map(|i| i as u8 + 0x40).collect();
        let sus = build_isu_chain(0xA1B2C3, 0x44, 2, 5, &payload);
        // 27 bytes: 2 in ISU + 25 rest → 4 SSUs (8+8+8+1).
        assert_eq!(sus.len(), 1 + 4);
        let mut r = Reassembler::new();
        let mut out = None;
        for su in &sus {
            assert!(su_crc_ok(su));
            out = r.push(su);
        }
        let u = out.expect("reassembly completes");
        assert_eq!(u.aes_id, "A1B2C3");
        assert_eq!(u.ges_id, 0x44);
        assert_eq!(u.data, payload);
    }

    #[test]
    fn acars_user_data_parses() {
        let mut data = vec![0xFF, 0xFF];
        data.extend(xng_acars::block::build(
            '2', "VT-ANB", None, "B6", '4', Some("M11A"), Some("AI0142"),
            "/BOMASAI.ADS.VT-ANB072501A070A988CA73248F0E5DC10200000F5EE1ABC000102B885E0A19F5",
            false,
        ));
        let b = parse_acars(&data).expect("ACARS parses");
        assert!(b.crc_ok);
        assert_eq!(b.core.label, "B6");
        assert_eq!(b.core.app.as_ref().unwrap()["app"], "adsc");
    }

    #[test]
    fn bad_crc_su_rejected() {
        let mut su = fill_su();
        su[3] ^= 1;
        assert!(!su_crc_ok(&su));
        assert!(su_crc_ok(&fill_su()));
        assert!(su_crc_ok(&[0u8; 12])); // all-zero rule
    }

    fn unit(hex: &str) -> Vec<u8> {
        su_with_crc(hex.split(' ').map(|b| u8::from_str_radix(b, 16).unwrap()).collect())
    }

    /// Channel lists after a log-on, off air except for the aircraft address.
    #[test]
    fn channel_lists_from_off_air_units() {
        let mut t = ChannelLists::default();
        assert!(t.push(&unit("40 AB CD EF 05 D3 41 01 36 D4")).is_none());
        assert!(t.push(&unit("41 AB CD EF 05 D4 41 06 34 94")).is_none());
        // The units after them, in the other order.
        let v = t.push(&unit("C0 D4 36 EE 36 CB 36 D4 11 01")).unwrap();
        assert_eq!(v["su_type"], "t-channel-list");
        assert_eq!((&v["aes_id"], &v["ges_id"]), (&"ABCDEF".into(), &5.into()));
        let rates: Vec<_> =
            v["t_channels"].as_array().unwrap().iter().map(|c| c["bit_rate"].as_u64().unwrap()).collect();
        assert_eq!(rates, [10500, 1200, 1200, 1200]);
        assert_eq!(v["t_channels"][0]["mhz"], 1645.15);

        let v = t.push(&unit("C0 D3 36 FD 36 FE 36 FF 00 00")).unwrap();
        assert_eq!(v["su_type"], "pr-channel-list");
        assert_eq!(v["p_channel"], serde_json::json!({ "mhz": 1545.09, "bit_rate": 600, "spotbeam": false }));
        assert_eq!(v["r_channels"].as_array().unwrap().len(), 3);
        assert_eq!(v["r_channels"][0], serde_json::json!({ "mhz": 1646.6925, "bit_rate": 1200, "spotbeam": false }));

        // User data units with no list waiting are left alone.
        assert!(t.push(&unit("C0 D3 36 FD 36 FE 36 FF 00 00")).is_none());
        // A list whose own unit was lost doesn't take a later message's.
        let first = unit("40 AB CD EF 05 D3 41 01 36 D4");
        let last = unit("C0 D3 36 FD 36 FE 36 FF 00 00");
        let other = build_isu_chain(0xABCDEF, 0xD0, 0xD, 0x3, b"0123456789");
        assert!(t.push(&first).is_none());
        assert!(other.iter().all(|su| t.push(su).is_none()));
        // Units after which numbers that were in doubt are free again.
        let filler = unit("0A 00 00 00 00 00 00 00 00 00");
        let settle = |t: &mut ChannelLists| assert!((0..MAX_LIST_AGE).all(|_| t.push(&filler).is_none()));
        settle(&mut t);
        // Nor one that falls inside that message.
        assert!(t.push(&other[0]).is_none() && t.push(&first).is_none());
        assert!(other[1..].iter().all(|su| t.push(su).is_none()));
        settle(&mut t);
        // Two aircraft's lists with the same numbers: neither is reported.
        let second = unit("40 12 34 56 05 D3 41 01 36 D4");
        assert!(t.push(&first).is_none() && t.push(&second).is_none());
        assert!(t.push(&last).is_none() && t.push(&last).is_none());
        settle(&mut t);
        // Nor a third that starts while one of their units can still come.
        let third = unit("40 65 43 21 05 D3 41 01 36 D4");
        for su in [&first, &second, &last, &third, &last, &last] {
            assert!(t.push(su).is_none());
        }
        settle(&mut t);
        // The same for a message that starts while a list waits.
        assert!(t.push(&first).is_none() && other.iter().all(|su| t.push(su).is_none()));
        assert!(t.push(&third).is_none() && t.push(&last).is_none());
        settle(&mut t);
        // After a message on its own, the numbers are free at once.
        assert!(other.iter().all(|su| t.push(su).is_none()));
        assert!(t.push(&first).is_none() && t.push(&last).is_some());
        // The same unit sent twice is one list.
        assert!(t.push(&first).is_none() && t.push(&first).is_none());
        assert!(t.push(&last).is_some() && t.push(&last).is_none());
        for (wait, complete) in [(8, true), (9, false)] {
            assert!(t.push(&first).is_none());
            assert!((0..wait).all(|_| t.push(&filler).is_none()));
            assert_eq!(t.push(&last).is_some(), complete, "after {wait} units");
        }
    }

    /// Fields worked out from off-air units, addresses replaced.
    #[test]
    fn log_on_and_acknowledge_fields() {
        let v = parse_p_su(&unit("11 AB CD EF 05 DE 00 09 83 1B")).unwrap();
        assert_eq!((&v["previous_satellite_id"], &v["spot_beam"]), (&0.into(), &0.into()));
        assert_eq!((&v["initial_eirp_code"], &v["aes_class_code"], &v["voice_code"]), (&9.into(), &2.into(), &3.into()));
        assert!(parse_p_su(&unit("11 AB CD EF 05 DE FC 0A 84 1C")).unwrap().get("previous_satellite_id").is_none());
        let v = parse_p_su(&unit("15 AB CD EF 05 D0 10 15 00 00")).unwrap();
        assert_eq!(v["acknowledged_types"], serde_json::json!(["0x15"]));

        let v = parse_p_su(&unit("62 AB CD EF 05 7E 8E 00 00 00")).unwrap();
        assert_eq!((&v["qno"], &v["refno"], &v["complete"]), (&7.into(), &14.into(), &true.into()));
        let v = parse_p_su(&unit("62 AB CD EF 05 7E 20 05 06 00")).unwrap();
        assert_eq!((&v["complete"], &v["resend_seq"]), (&false.into(), &serde_json::json!([5, 6])));
        let v = parse_p_su(&unit("51 AB CD EF 05 F0 7E 2E A4 0A")).unwrap();
        assert_eq!((&v["qno"], &v["refno"]), (&7.into(), &14.into()));
    }

    /// The four-beam map as received off air: complete once, then silent
    /// while it repeats, and reported again when it changes.
    #[test]
    fn spot_beam_map_from_off_air_units() {
        let units = [
            "18 1D 07 04 41 06 8A 1E 89 D3",
            "19 1D 06 B1 33 E1 13 EF 4B EF",
            "19 1D 05 5E 42 06 8A 1E EF 5E",
            "19 1D 04 EF 78 E1 91 B1 D1 8A",
            "19 1D 03 71 43 06 8A 1E 8A 71",
            "19 1D 02 4F 61 26 7D 2E C6 42",
            "19 1D 01 66 44 05 8A 1E 42 66",
            "19 1D 00 2E 80 4B F3 89 D3 00",
        ];
        // Joined in the middle of a cycle, so the first part comes late.
        for start in 0..units.len() {
            let mut t = SpotBeamMap::default();
            let mut got = Vec::new();
            for k in 0..3 * units.len() {
                got.extend(t.push(&unit(units[(start + k) % units.len()])));
            }
            assert_eq!(got.len(), 1, "start {start}");
            // Sent again after a while, for whoever missed it.
            let more = units.iter().cycle().take(6_000).filter(|u| t.push(&unit(u)).is_some()).count();
            assert_eq!(more, 1, "start {start}");
            let v = &got[0];
            assert_eq!(v["su_type"], "spot-beam-map");
            assert_eq!(v["revision"], 29);
            assert_eq!(v["beams"].as_array().unwrap().len(), 4);
            assert_eq!(v["beams"][3]["beam"], 4);
            assert_eq!(
                v["beams"][0]["outline"],
                serde_json::json!([[8, -102], [8, -177], [36, -177], [70, -161], [80, -121], [80, -102]])
            );
        }
        // Two corners moved under the same revision: one new map, no mixture.
        let mut t = SpotBeamMap::default();
        assert_eq!(units.iter().chain(&units).filter(|u| t.push(&unit(u)).is_some()).count(), 1);
        let mut moved = units;
        moved[3] = "19 1D 04 EF 78 E1 91 B1 D1 8B";
        moved[6] = "19 1D 01 66 44 05 8A 1F 42 66";
        let got: Vec<_> = moved.iter().cycle().take(3 * moved.len()).filter_map(|u| t.push(&unit(u))).collect();
        assert_eq!(got.len(), 1);
        let mut fresh = SpotBeamMap::default();
        assert_eq!(moved.iter().chain(&moved).find_map(|u| fresh.push(&unit(u))).as_ref(), Some(&got[0]));
        // The map changes while parts are lost, so that old and new ones fill
        // the gaps: the mixture is not reported, the new map is.
        let mut t = SpotBeamMap::default();
        let lossy = [(&units, 6), (&moved, 3)];
        for (map, lost) in lossy {
            assert!(map.iter().enumerate().filter(|(i, _)| *i != lost).all(|(_, u)| t.push(&unit(u)).is_none()));
        }
        let got: Vec<_> = moved.iter().cycle().take(3 * moved.len()).filter_map(|u| t.push(&unit(u))).collect();
        assert_eq!(got.len(), 1);
        let mut fresh = SpotBeamMap::default();
        assert_eq!(moved.iter().chain(&moved).find_map(|u| fresh.push(&unit(u))).as_ref(), Some(&got[0]));
        // The same with the second half of one broadcast and the first half of the next lost.
        let mut t = SpotBeamMap::default();
        assert!(units[..4].iter().chain(&moved[4..]).all(|u| t.push(&unit(u)).is_none()));
        let again: Vec<_> = moved.iter().chain(&moved).filter_map(|u| t.push(&unit(u))).collect();
        assert_eq!(again, got);
        // Each broadcast lost a part, but the map stays the same: reported.
        let mut t = SpotBeamMap::default();
        let got = (0..6 * units.len()).filter(|k| k % 9 != 4).filter_map(|k| t.push(&unit(units[k % units.len()]))).count();
        assert_eq!(got, 1);
        // A part missing: nothing is reported.
        let mut t = SpotBeamMap::default();
        for _ in 0..3 {
            for u in units.iter().filter(|u| !u.starts_with("19 1D 03")) {
                assert!(t.push(&unit(u)).is_none());
            }
        }
    }

    /// Off air: a station that uses the global beam and spot beams 1-19.
    #[test]
    fn beam_support_from_an_off_air_unit() {
        let v = parse_p_su(&unit("07 5D 00 D0 FF FF 0F 7E 00 27")).unwrap();
        assert_eq!((&v["ges_id"], &v["global_beam"]), (&0xD0.into(), &true.into()));
        assert_eq!(v["spot_beams"], serde_json::json!((1..20).collect::<Vec<u32>>()));
    }
}
