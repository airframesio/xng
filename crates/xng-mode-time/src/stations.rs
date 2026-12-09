//! Minute frame parsers (and encoders, for synthesis and tests) for the
//! pulse-width time codes: WWVB, DCF77, MSF and JJY, plus the WWV/WWVH
//! adapter onto [`crate::wwv`].
//!
//! Each parser takes the 60 symbol codes of one minute ([`crate::keyed`]
//! codes; index 0 = the second that starts the frame) and returns the UTC the
//! frame names, the frame index that UTC refers to (0 = this minute's start;
//! 60 = the next minute's start, for DCF77 and MSF which announce the
//! following minute), and the extra fields each code carries.
//!
//! Field layouts are from the operators' published descriptions (NIST
//! SP 432 / the WWVB time code format, PTB's DCF77 description, NPL's "MSF
//! 60 kHz time and date code", NICT's JJY description); see PROVENANCE.md.

use crate::keyed::{HOLE, MARK, MSF_M, ONE, ZERO};
use crate::wwv;
use chrono::{DateTime, Datelike, Duration, NaiveDate, TimeZone, Timelike, Utc};
use serde_json::{Map, Value};

/// One decoded minute.
#[derive(Debug, Clone, PartialEq)]
pub struct Decoded {
    /// UTC at the top of the minute at `at_index`.
    pub utc: DateTime<Utc>,
    /// Frame second the UTC refers to: 0 (this frame) or 60 (the next).
    pub at_index: usize,
    pub dut1_s: Option<f32>,
    pub leap_pending: bool,
    /// Parity result, for codes that carry parity.
    pub parity_ok: Option<bool>,
    /// Station-specific fields (local time zone, weekday, flags...).
    pub extra: Map<String, Value>,
}

fn bit(c: u8) -> u32 {
    (c == ONE) as u32
}

/// Sum of `codes[i] * w` over `(i, w)` pairs (bit = code ONE).
fn val(codes: &[u8], pairs: &[(usize, u32)]) -> u32 {
    pairs.iter().map(|&(i, w)| bit(codes[i]) * w).sum()
}

fn is_data(c: u8) -> bool {
    c == ZERO || c == ONE
}

fn doy_date(year: i32, doy: u32) -> Option<NaiveDate> {
    NaiveDate::from_yo_opt(year, doy)
}

fn utc_at(date: NaiveDate, h: u32, m: u32) -> Option<DateTime<Utc>> {
    Some(Utc.from_utc_datetime(&date.and_hms_opt(h, m, 0)?))
}

// --------------------------------------------------------------------------
// WWVB
// --------------------------------------------------------------------------

const WWVB_MARKS: [usize; 7] = [0, 9, 19, 29, 39, 49, 59];
const WWVB_ZEROS: [usize; 11] = [4, 10, 11, 14, 20, 21, 24, 34, 35, 44, 54];

/// Parse a WWVB minute (frame index 0 = the minute's first marker).
pub fn wwvb(c: &[u8]) -> Option<Decoded> {
    if c.len() < 60 {
        return None;
    }
    if WWVB_MARKS.iter().filter(|&&i| c[i] == MARK).count() < 7 {
        return None;
    }
    if (0..60)
        .filter(|i| !WWVB_MARKS.contains(i))
        .any(|i| !is_data(c[i]))
    {
        return None;
    }
    if WWVB_ZEROS.iter().filter(|&&i| c[i] != ZERO).count() > 0 {
        return None;
    }
    let minute = val(
        c,
        &[(1, 40), (2, 20), (3, 10), (5, 8), (6, 4), (7, 2), (8, 1)],
    );
    let hour = val(c, &[(12, 20), (13, 10), (15, 8), (16, 4), (17, 2), (18, 1)]);
    let doy = val(
        c,
        &[
            (22, 200),
            (23, 100),
            (25, 80),
            (26, 40),
            (27, 20),
            (28, 10),
            (30, 8),
            (31, 4),
            (32, 2),
            (33, 1),
        ],
    );
    let yy = val(
        c,
        &[
            (45, 80),
            (46, 40),
            (47, 20),
            (48, 10),
            (50, 8),
            (51, 4),
            (52, 2),
            (53, 1),
        ],
    );
    let dut1_mag = val(c, &[(40, 8), (41, 4), (42, 2), (43, 1)]);
    let sign = match (bit(c[36]), bit(c[37]), bit(c[38])) {
        (1, 0, 1) => 1.0,
        (0, 1, 0) => -1.0,
        _ => return None,
    };
    if minute > 59 || hour > 23 || dut1_mag > 9 {
        return None;
    }
    let year = 2000 + yy as i32;
    let date = doy_date(year, doy)?;
    // Leap-year indicator must agree with the year.
    let leap_year = NaiveDate::from_ymd_opt(year, 2, 29).is_some();
    if (bit(c[55]) == 1) != leap_year {
        return None;
    }
    let dst = match (bit(c[57]), bit(c[58])) {
        (0, 0) => "standard",
        (1, 0) => "dst-begins-today",
        (1, 1) => "dst",
        _ => "dst-ends-today",
    };
    let mut extra = Map::new();
    extra.insert("dst".into(), dst.into());
    extra.insert("leap_year".into(), leap_year.into());
    Some(Decoded {
        utc: utc_at(date, hour, minute)?,
        at_index: 0,
        dut1_s: Some(sign * dut1_mag as f32 / 10.0),
        leap_pending: bit(c[56]) == 1,
        parity_ok: None,
        extra,
    })
}

/// Encode a WWVB minute for `utc` (the top of that minute).
pub fn encode_wwvb(
    utc: DateTime<Utc>,
    dut1_tenths: i8,
    leap_pending: bool,
    dst: (bool, bool),
) -> [u8; 60] {
    let mut c = [ZERO; 60];
    for i in WWVB_MARKS {
        c[i] = MARK;
    }
    let mut put = |pairs: &[(usize, u32)], mut v: u32| {
        for &(i, w) in pairs {
            if v >= w {
                c[i] = ONE;
                v -= w;
            }
        }
    };
    put(
        &[(1, 40), (2, 20), (3, 10), (5, 8), (6, 4), (7, 2), (8, 1)],
        utc.minute(),
    );
    put(
        &[(12, 20), (13, 10), (15, 8), (16, 4), (17, 2), (18, 1)],
        utc.hour(),
    );
    put(
        &[
            (22, 200),
            (23, 100),
            (25, 80),
            (26, 40),
            (27, 20),
            (28, 10),
            (30, 8),
            (31, 4),
            (32, 2),
            (33, 1),
        ],
        utc.ordinal(),
    );
    put(
        &[
            (45, 80),
            (46, 40),
            (47, 20),
            (48, 10),
            (50, 8),
            (51, 4),
            (52, 2),
            (53, 1),
        ],
        (utc.year() % 100) as u32,
    );
    put(
        &[(40, 8), (41, 4), (42, 2), (43, 1)],
        dut1_tenths.unsigned_abs() as u32,
    );
    if dut1_tenths >= 0 {
        c[36] = ONE;
        c[38] = ONE;
    } else {
        c[37] = ONE;
    }
    if NaiveDate::from_ymd_opt(utc.year(), 2, 29).is_some() {
        c[55] = ONE;
    }
    if leap_pending {
        c[56] = ONE;
    }
    if dst.0 {
        c[57] = ONE;
    }
    if dst.1 {
        c[58] = ONE;
    }
    c
}

// --------------------------------------------------------------------------
// DCF77
// --------------------------------------------------------------------------

fn even(c: &[u8], range: std::ops::RangeInclusive<usize>) -> bool {
    range.map(|i| bit(c[i])).sum::<u32>() % 2 == 0
}

/// Parse a DCF77 minute: indices 0..=58 carry bits, 59 is the missing pulse.
/// The time is CET/CEST of the minute starting at index 60.
pub fn dcf77(c: &[u8]) -> Option<Decoded> {
    if c.len() < 60 || c[59] != MARK || (0..59).any(|i| !is_data(c[i])) {
        return None;
    }
    if c[0] != ZERO || c[20] != ONE {
        return None;
    }
    let cest = bit(c[17]) == 1;
    if cest == (bit(c[18]) == 1) {
        return None;
    }
    let parity_ok = even(c, 21..=28) && even(c, 29..=35) && even(c, 36..=58);
    if !parity_ok {
        return None;
    }
    let minute = val(
        c,
        &[
            (21, 1),
            (22, 2),
            (23, 4),
            (24, 8),
            (25, 10),
            (26, 20),
            (27, 40),
        ],
    );
    let hour = val(c, &[(29, 1), (30, 2), (31, 4), (32, 8), (33, 10), (34, 20)]);
    let day = val(c, &[(36, 1), (37, 2), (38, 4), (39, 8), (40, 10), (41, 20)]);
    let wday = val(c, &[(42, 1), (43, 2), (44, 4)]);
    let month = val(c, &[(45, 1), (46, 2), (47, 4), (48, 8), (49, 10)]);
    let yy = val(
        c,
        &[
            (50, 1),
            (51, 2),
            (52, 4),
            (53, 8),
            (54, 10),
            (55, 20),
            (56, 40),
            (57, 80),
        ],
    );
    if minute > 59 || hour > 23 || !(1..=7).contains(&wday) {
        return None;
    }
    let date = NaiveDate::from_ymd_opt(2000 + yy as i32, month, day)?;
    if date.weekday().number_from_monday() != wday {
        return None;
    }
    let local = utc_at(date, hour, minute)?;
    let utc = local - Duration::hours(if cest { 2 } else { 1 });
    let mut extra = Map::new();
    extra.insert("timezone".into(), if cest { "CEST" } else { "CET" }.into());
    extra.insert(
        "local_time".into(),
        local.format("%Y-%m-%dT%H:%M:00").to_string().into(),
    );
    extra.insert("weekday".into(), wday.into());
    extra.insert("dst_change_pending".into(), (bit(c[16]) == 1).into());
    extra.insert("call_bit".into(), (bit(c[15]) == 1).into());
    Some(Decoded {
        utc,
        at_index: 60,
        dut1_s: None,
        leap_pending: bit(c[19]) == 1,
        parity_ok: Some(true),
        extra,
    })
}

/// Encode the DCF77 minute that announces `local` (CET/CEST wall time of
/// the following minute).
pub fn encode_dcf77(local: DateTime<Utc>, cest: bool) -> [u8; 60] {
    let mut c = [ZERO; 60];
    c[59] = MARK;
    c[20] = ONE;
    c[if cest { 17 } else { 18 }] = ONE;
    let mut put = |pairs: &[(usize, u32)], mut v: u32| {
        // LSB-first BCD: units then tens.
        let (units, tens) = (v % 10, v / 10);
        v = 0;
        let _ = v;
        for &(i, w) in pairs {
            let bitv = if w < 10 {
                (units / w) & 1
            } else {
                (tens / (w / 10)) & 1
            };
            if bitv == 1 {
                c[i] = ONE;
            }
        }
    };
    put(
        &[
            (21, 1),
            (22, 2),
            (23, 4),
            (24, 8),
            (25, 10),
            (26, 20),
            (27, 40),
        ],
        local.minute(),
    );
    put(
        &[(29, 1), (30, 2), (31, 4), (32, 8), (33, 10), (34, 20)],
        local.hour(),
    );
    put(
        &[(36, 1), (37, 2), (38, 4), (39, 8), (40, 10), (41, 20)],
        local.day(),
    );
    put(
        &[(42, 1), (43, 2), (44, 4)],
        local.weekday().number_from_monday(),
    );
    put(
        &[(45, 1), (46, 2), (47, 4), (48, 8), (49, 10)],
        local.month(),
    );
    put(
        &[
            (50, 1),
            (51, 2),
            (52, 4),
            (53, 8),
            (54, 10),
            (55, 20),
            (56, 40),
            (57, 80),
        ],
        (local.year() % 100) as u32,
    );
    for (p, r) in [(28usize, 21..=27usize), (35, 29..=34), (58, 36..=57)] {
        if r.map(|i| bit(c[i])).sum::<u32>() % 2 == 1 {
            c[p] = ONE;
        }
    }
    c
}

// --------------------------------------------------------------------------
// MSF
// --------------------------------------------------------------------------

fn a(c: u8) -> u32 {
    (c & 1) as u32
}
fn b(c: u8) -> u32 {
    ((c >> 1) & 1) as u32
}
fn aval(c: &[u8], pairs: &[(usize, u32)]) -> u32 {
    pairs.iter().map(|&(i, w)| a(c[i]) * w).sum()
}
fn odd_with(c: &[u8], r: std::ops::RangeInclusive<usize>, pb: usize) -> bool {
    (r.map(|i| a(c[i])).sum::<u32>() + b(c[pb])) % 2 == 1
}

/// Parse an MSF minute (index 0 = the 500 ms minute marker). The time is UK
/// civil time (GMT or BST) of the minute starting at index 60.
pub fn msf(c: &[u8]) -> Option<Decoded> {
    if c.len() < 60 || c[0] != MSF_M || (1..60).any(|i| c[i] > 3) {
        return None;
    }
    let ident = [0, 1, 1, 1, 1, 1, 1, 0];
    if (52..60).zip(ident).any(|(i, v)| a(c[i]) != v) {
        return None;
    }
    let parity_ok = odd_with(c, 17..=24, 54)
        && odd_with(c, 25..=35, 55)
        && odd_with(c, 36..=38, 56)
        && odd_with(c, 39..=51, 57);
    if !parity_ok {
        return None;
    }
    let yy = aval(
        c,
        &[
            (17, 80),
            (18, 40),
            (19, 20),
            (20, 10),
            (21, 8),
            (22, 4),
            (23, 2),
            (24, 1),
        ],
    );
    let month = aval(c, &[(25, 10), (26, 8), (27, 4), (28, 2), (29, 1)]);
    let day = aval(c, &[(30, 20), (31, 10), (32, 8), (33, 4), (34, 2), (35, 1)]);
    let wday = aval(c, &[(36, 4), (37, 2), (38, 1)]);
    let hour = aval(c, &[(39, 20), (40, 10), (41, 8), (42, 4), (43, 2), (44, 1)]);
    let minute = aval(
        c,
        &[
            (45, 40),
            (46, 20),
            (47, 10),
            (48, 8),
            (49, 4),
            (50, 2),
            (51, 1),
        ],
    );
    if minute > 59 || hour > 23 || wday > 6 {
        return None;
    }
    let date = NaiveDate::from_ymd_opt(2000 + yy as i32, month, day)?;
    // MSF numbers Sunday 0.
    if date.weekday().num_days_from_sunday() != wday {
        return None;
    }
    let bst = b(c[58]) == 1;
    let local = utc_at(date, hour, minute)?;
    let utc = local - Duration::hours(bst as i64);
    let pos = (1..=8).map(|i| b(c[i])).sum::<u32>();
    let neg = (9..=16).map(|i| b(c[i])).sum::<u32>();
    let mut extra = Map::new();
    extra.insert("timezone".into(), if bst { "BST" } else { "GMT" }.into());
    extra.insert(
        "local_time".into(),
        local.format("%Y-%m-%dT%H:%M:00").to_string().into(),
    );
    extra.insert("weekday".into(), wday.into());
    extra.insert("dst_change_pending".into(), (b(c[53]) == 1).into());
    Some(Decoded {
        utc,
        at_index: 60,
        dut1_s: Some((pos as f32 - neg as f32) / 10.0),
        leap_pending: false,
        parity_ok: Some(true),
        extra,
    })
}

/// Encode the MSF minute announcing UK civil time `local` (next minute).
pub fn encode_msf(local: DateTime<Utc>, bst: bool, dut1_tenths: i8) -> [u8; 60] {
    let mut av = [0u8; 60];
    let mut bv = [0u8; 60];
    let mut put = |pairs: &[(usize, u32)], mut v: u32| {
        for &(i, w) in pairs {
            if v >= w {
                av[i] = 1;
                v -= w;
            }
        }
    };
    put(
        &[
            (17, 80),
            (18, 40),
            (19, 20),
            (20, 10),
            (21, 8),
            (22, 4),
            (23, 2),
            (24, 1),
        ],
        (local.year() % 100) as u32,
    );
    put(
        &[(25, 10), (26, 8), (27, 4), (28, 2), (29, 1)],
        local.month(),
    );
    put(
        &[(30, 20), (31, 10), (32, 8), (33, 4), (34, 2), (35, 1)],
        local.day(),
    );
    put(
        &[(36, 4), (37, 2), (38, 1)],
        local.weekday().num_days_from_sunday(),
    );
    put(
        &[(39, 20), (40, 10), (41, 8), (42, 4), (43, 2), (44, 1)],
        local.hour(),
    );
    put(
        &[
            (45, 40),
            (46, 20),
            (47, 10),
            (48, 8),
            (49, 4),
            (50, 2),
            (51, 1),
        ],
        local.minute(),
    );
    for (i, v) in (52..60).zip([0, 1, 1, 1, 1, 1, 1, 0]) {
        av[i] = v;
    }
    for (r, p) in [
        (17..=24usize, 54usize),
        (25..=35, 55),
        (36..=38, 56),
        (39..=51, 57),
    ] {
        if r.map(|i| av[i] as u32).sum::<u32>() % 2 == 0 {
            bv[p] = 1;
        }
    }
    if bst {
        bv[58] = 1;
    }
    let n = dut1_tenths.unsigned_abs() as usize;
    let first = if dut1_tenths >= 0 { 1 } else { 9 };
    for i in first..first + n.min(8) {
        bv[i] = 1;
    }
    let mut c = [0u8; 60];
    c[0] = MSF_M;
    for i in 1..60 {
        c[i] = av[i] + 2 * bv[i];
    }
    c
}

// --------------------------------------------------------------------------
// JJY
// --------------------------------------------------------------------------

const JJY_MARKS: [usize; 7] = [0, 9, 19, 29, 39, 49, 59];

/// Parse a JJY minute (index 0 = the minute marker M). The time is JST
/// (UTC+9) of this minute. At minutes 15 and 45 seconds 40–48 carry the call
/// sign instead of the year and weekday; `year_hint` supplies the year then.
pub fn jjy(c: &[u8], year_hint: Option<i32>) -> Option<Decoded> {
    if c.len() < 60 || JJY_MARKS.iter().any(|&i| c[i] != MARK) {
        return None;
    }
    let minute = val(
        c,
        &[(1, 40), (2, 20), (3, 10), (5, 8), (6, 4), (7, 2), (8, 1)],
    );
    let call_sign_minute = minute == 15 || minute == 45;
    for i in 1..59 {
        if JJY_MARKS.contains(&i) || (call_sign_minute && (40..=48).contains(&i)) {
            continue;
        }
        if !is_data(c[i]) {
            return None;
        }
    }
    let hour = val(c, &[(12, 20), (13, 10), (15, 8), (16, 4), (17, 2), (18, 1)]);
    let doy = val(
        c,
        &[
            (22, 200),
            (23, 100),
            (25, 80),
            (26, 40),
            (27, 20),
            (28, 10),
            (30, 8),
            (31, 4),
            (32, 2),
            (33, 1),
        ],
    );
    let pa1 = (12..=18).map(|i| bit(c[i])).sum::<u32>() % 2 == bit(c[36]);
    let pa2 = (1..=8).map(|i| bit(c[i])).sum::<u32>() % 2 == bit(c[37]);
    if !(pa1 && pa2) || minute > 59 || hour > 23 {
        return None;
    }
    let (year, wday) = if call_sign_minute {
        (year_hint?, None)
    } else {
        let yy = val(
            c,
            &[
                (41, 80),
                (42, 40),
                (43, 20),
                (44, 10),
                (45, 8),
                (46, 4),
                (47, 2),
                (48, 1),
            ],
        );
        (2000 + yy as i32, Some(val(c, &[(50, 4), (51, 2), (52, 1)])))
    };
    let date = doy_date(year, doy)?;
    if let Some(w) = wday {
        if w > 6 || date.weekday().num_days_from_sunday() != w {
            return None;
        }
    }
    let local = utc_at(date, hour, minute)?;
    let utc = local - Duration::hours(9);
    let mut extra = Map::new();
    extra.insert("timezone".into(), "JST".into());
    extra.insert(
        "local_time".into(),
        local.format("%Y-%m-%dT%H:%M:00").to_string().into(),
    );
    if let Some(w) = wday {
        extra.insert("weekday".into(), w.into());
    }
    let ls = (bit(c[53]), bit(c[54]));
    if ls != (0, 0) {
        extra.insert(
            "leap_second".into(),
            if ls == (1, 1) { "insert" } else { "delete" }.into(),
        );
    }
    Some(Decoded {
        utc,
        at_index: 0,
        dut1_s: None,
        leap_pending: ls != (0, 0),
        parity_ok: Some(true),
        extra,
    })
}

/// Encode the JJY minute for JST wall time `local`.
pub fn encode_jjy(local: DateTime<Utc>) -> [u8; 60] {
    let mut c = [ZERO; 60];
    for i in JJY_MARKS {
        c[i] = MARK;
    }
    let put = |c: &mut [u8; 60], pairs: &[(usize, u32)], mut v: u32| {
        for &(i, w) in pairs {
            if v >= w {
                c[i] = ONE;
                v -= w;
            }
        }
    };
    put(
        &mut c,
        &[(1, 40), (2, 20), (3, 10), (5, 8), (6, 4), (7, 2), (8, 1)],
        local.minute(),
    );
    put(
        &mut c,
        &[(12, 20), (13, 10), (15, 8), (16, 4), (17, 2), (18, 1)],
        local.hour(),
    );
    put(
        &mut c,
        &[
            (22, 200),
            (23, 100),
            (25, 80),
            (26, 40),
            (27, 20),
            (28, 10),
            (30, 8),
            (31, 4),
            (32, 2),
            (33, 1),
        ],
        local.ordinal(),
    );
    if (12..=18).map(|i| bit(c[i])).sum::<u32>() % 2 == 1 {
        c[36] = ONE;
    }
    if (1..=8).map(|i| bit(c[i])).sum::<u32>() % 2 == 1 {
        c[37] = ONE;
    }
    let m = local.minute();
    if m == 15 || m == 45 {
        // Call sign minute: Morse in 40–48 (sent as keyed tone; markers here
        // stand in for "not a data bit").
        for i in 40..=48 {
            c[i] = MARK;
        }
    } else {
        put(
            &mut c,
            &[
                (41, 80),
                (42, 40),
                (43, 20),
                (44, 10),
                (45, 8),
                (46, 4),
                (47, 2),
                (48, 1),
            ],
            (local.year() % 100) as u32,
        );
        put(
            &mut c,
            &[(50, 4), (51, 2), (52, 1)],
            local.weekday().num_days_from_sunday(),
        );
    }
    c
}

// --------------------------------------------------------------------------
// WWV / WWVH
// --------------------------------------------------------------------------

/// Parse a WWV/WWVH minute (index 0 = the second-0 hole).
pub fn wwv_minute(c: &[u8]) -> Option<Decoded> {
    if c.len() < 60 {
        return None;
    }
    let syms: Vec<wwv::Symbol> = c[..60]
        .iter()
        .map(|&x| match x {
            ZERO => wwv::Symbol::Zero,
            ONE => wwv::Symbol::One,
            MARK => wwv::Symbol::Marker,
            HOLE => wwv::Symbol::Hole,
            _ => wwv::Symbol::Hole,
        })
        .collect();
    // All six markers, and every data second a bit.
    let marks = [9usize, 19, 29, 39, 49, 59];
    if marks.iter().any(|&i| syms[i] != wwv::Symbol::Marker) {
        return None;
    }
    if (1..59)
        .filter(|i| !marks.contains(i))
        .any(|i| !is_data(c[i]))
    {
        return None;
    }
    let f = wwv::parse_minute(&syms)?;
    let date = doy_date(f.year as i32, f.day_of_year as u32)?;
    let mut extra = Map::new();
    extra.insert("dst1".into(), f.dst1.into());
    extra.insert("dst2".into(), f.dst2.into());
    Some(Decoded {
        utc: utc_at(date, f.hour as u32, f.minute as u32)?,
        at_index: 0,
        dut1_s: Some(f.dut1_s_tenths as f32 / 10.0),
        leap_pending: f.leap_pending,
        parity_ok: None,
        extra,
    })
}

/// Encode a WWV/WWVH minute for `utc` as keyed codes.
pub fn encode_wwv(utc: DateTime<Utc>, dut1_tenths: i8) -> [u8; 60] {
    let mut c = [ZERO; 60];
    c[0] = HOLE;
    for i in [9, 19, 29, 39, 49, 59] {
        c[i] = MARK;
    }
    let mut put = |pairs: &[(usize, u32)], v: u32| {
        let (u, t, h) = (v % 10, (v / 10) % 10, v / 100);
        for &(i, w) in pairs {
            let bv = match w {
                1 | 2 | 4 | 8 => (u / w) & 1,
                10 | 20 | 40 | 80 => (t / (w / 10)) & 1,
                _ => (h / (w / 100)) & 1,
            };
            if bv == 1 {
                c[i] = ONE;
            }
        }
    };
    put(
        &[
            (10, 1),
            (11, 2),
            (12, 4),
            (13, 8),
            (15, 10),
            (16, 20),
            (17, 40),
        ],
        utc.minute(),
    );
    put(
        &[(20, 1), (21, 2), (22, 4), (23, 8), (25, 10), (26, 20)],
        utc.hour(),
    );
    put(
        &[
            (30, 1),
            (31, 2),
            (32, 4),
            (33, 8),
            (35, 10),
            (36, 20),
            (37, 40),
            (38, 80),
            (40, 100),
            (41, 200),
        ],
        utc.ordinal(),
    );
    let yy = (utc.year() % 100) as u32;
    put(&[(4, 1), (5, 2), (6, 4), (7, 8)], yy % 10);
    put(&[(51, 10), (52, 20), (53, 40), (54, 80)], (yy / 10) * 10);
    put(
        &[(56, 1), (57, 2), (58, 4)],
        dut1_tenths.unsigned_abs() as u32,
    );
    if dut1_tenths >= 0 {
        c[50] = ONE;
    }
    c
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
    }

    fn ones(c: &[u8]) -> Vec<usize> {
        (0..60).filter(|&i| c[i] == ONE).collect()
    }

    /// WWVB, 2026-12-02 (day 336) 08:47 UTC, DUT1 −0.1, not a leap year:
    /// bits worked by hand from the NIST bit table (MSB-first BCD).
    #[test]
    fn wwvb_hand_vector() {
        let c = encode_wwvb(t("2026-12-02T08:47:00Z"), -1, false, (false, false));
        // minute 47 = 40 + 4+2+1 -> bits 1, 6, 7, 8
        // hour 08 -> bit 15
        // doy 336 = 200+100 + 20+10 + 4+2 -> 22, 23, 27, 28, 31, 32
        // DUT1 − -> 37; 0.1 -> 43; year 26 = 20 + 4+2 -> 47, 51, 52
        assert_eq!(
            ones(&c),
            vec![1, 6, 7, 8, 15, 22, 23, 27, 28, 31, 32, 37, 43, 47, 51, 52]
        );
        let d = wwvb(&c).unwrap();
        assert_eq!(d.utc, t("2026-12-02T08:47:00Z"));
        assert_eq!(d.dut1_s, Some(-0.1));
        assert_eq!(d.at_index, 0);
    }

    /// DCF77 announcing 2026-12-02 09:48 CET (Wednesday): LSB-first BCD.
    #[test]
    fn dcf77_hand_vector() {
        let c = encode_dcf77(t("2026-12-02T09:48:00Z"), false);
        // CET 18; start 20; min 48 = 8 + 40 -> 24, 27; P1 even(2) -> no 28
        // hour 09 = 1+8 -> 29, 32; P2 even -> no 35
        // day 02 -> 37; weekday 3 -> 42, 43; month 12 = 2 + 10 -> 46, 49
        // year 26 = 2+4 + 20 -> 51, 52, 55; bits 37,42,43,46,49,51,52,55 = 8 -> P3 0
        assert_eq!(
            ones(&c),
            vec![18, 20, 24, 27, 29, 32, 37, 42, 43, 46, 49, 51, 52, 55]
        );
        let d = dcf77(&c).unwrap();
        assert_eq!(d.utc, t("2026-12-02T08:48:00Z"));
        assert_eq!(d.at_index, 60);
        assert_eq!(d.extra["timezone"], "CET");
    }

    #[test]
    fn dcf77_parity_error_rejected() {
        let mut c = encode_dcf77(t("2026-07-15T14:05:00Z"), true);
        assert_eq!(dcf77(&c).unwrap().utc, t("2026-07-15T12:05:00Z"));
        c[22] = if c[22] == ONE { ZERO } else { ONE };
        assert!(dcf77(&c).is_none());
    }

    /// MSF announcing 2026-12-02 08:48 GMT (Wednesday = 3).
    #[test]
    fn msf_hand_vector() {
        let c = encode_msf(t("2026-12-02T08:48:00Z"), false, 0);
        let a_ones: Vec<usize> = (1..60).filter(|&i| c[i] & 1 == 1).collect();
        // year 26: 20 (19), 4 (22), 2 (23); month 12: 10 (25), 2 (28)
        // day 02: 2 (34); weekday 3: 2 (37), 1 (38); hour 08: 8 (41)
        // minute 48: 40 (45), 8 (48); ident 53..58
        assert_eq!(
            a_ones,
            vec![19, 22, 23, 25, 28, 34, 37, 38, 41, 45, 48, 53, 54, 55, 56, 57, 58]
        );
        let b_ones: Vec<usize> = (1..60).filter(|&i| c[i] & 2 == 2).collect();
        // Odd parity: year has 3 ones -> B54 0; month+day 3 -> B55 0;
        // weekday 2 -> B56 1; hour+minute 3 -> B57 0.
        assert_eq!(b_ones, vec![56]);
        let d = msf(&c).unwrap();
        assert_eq!(d.utc, t("2026-12-02T08:48:00Z"));
        assert_eq!(d.extra["timezone"], "GMT");
    }

    #[test]
    fn msf_bst_and_dut1() {
        let c = encode_msf(t("2026-06-08T13:00:00Z"), true, -3);
        let d = msf(&c).unwrap();
        assert_eq!(d.utc, t("2026-06-08T12:00:00Z"));
        assert_eq!(d.dut1_s, Some(-0.3));
    }

    /// JJY 2026-12-02 17:47 JST (= 08:47 UTC), day 336, Wednesday (3).
    #[test]
    fn jjy_hand_vector() {
        let c = encode_jjy(t("2026-12-02T17:47:00Z"));
        // minute 47: 1, 6, 7, 8; hour 17: 13 (10), 15 (8)? no: 17 = 10 + 4+2+1 -> 13, 16, 17, 18
        // doy 336: 22, 23, 27, 28, 31, 32; PA1 hour ones 4 -> 0; PA2 minute 4 -> 0
        // year 26: 43 (20), 46 (4), 47 (2); weekday 3: 51, 52
        assert_eq!(
            ones(&c),
            vec![1, 6, 7, 8, 13, 16, 17, 18, 22, 23, 27, 28, 31, 32, 43, 46, 47, 51, 52]
        );
        let d = jjy(&c, None).unwrap();
        assert_eq!(d.utc, t("2026-12-02T08:47:00Z"));
    }

    #[test]
    fn jjy_call_sign_minute_uses_year_hint() {
        let c = encode_jjy(t("2026-03-01T10:15:00Z"));
        assert!(jjy(&c, None).is_none());
        assert_eq!(jjy(&c, Some(2026)).unwrap().utc, t("2026-03-01T01:15:00Z"));
    }

    #[test]
    fn wwv_round_trip() {
        for s in [
            "2026-12-02T08:47:00Z",
            "2029-02-28T23:59:00Z",
            "2028-12-31T00:00:00Z",
        ] {
            let c = encode_wwv(t(s), -2);
            let d = wwv_minute(&c).unwrap();
            assert_eq!(d.utc, t(s));
            assert_eq!(d.dut1_s, Some(-0.2));
        }
    }

    #[test]
    fn wwvb_round_trip_and_rejects_shifted_frame() {
        let c = encode_wwvb(t("2028-02-29T23:59:00Z"), 3, true, (true, true));
        let d = wwvb(&c).unwrap();
        assert_eq!(d.utc, t("2028-02-29T23:59:00Z"));
        assert!(d.leap_pending);
        let mut shifted = [ZERO; 60];
        shifted[..59].copy_from_slice(&c[1..]);
        shifted[59] = c[0];
        assert!(wwvb(&shifted).is_none());
    }
}
