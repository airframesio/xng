//! Business aviation messages (ARINCDirect, Satcom Direct, FDF), plain or
//! keyed with the `BIZJET` character tables (shared with [`crate::aoc`],
//! `aoc_cipher_tables.json`): uplinks on labels 41 (`MSG0x`) and 42
//! (weather replies), downlink reports on 17, 41-43, 48, 49, 4A, 4E, 88 and
//! 8X (`TYPEnn,position,altitude,departure,destination,...`, label 17
//! `POA01` automatic position reports, label 8X `REJ01` reject notices),
//! and label 44 reports (`POS0x`, `ETA0x`, `IN0x`, `ON0x`, `OFF0x`), keyed
//! (`08,suL}...`) or plain. A port of acars-decoder-typescript
//! `lib/utils/bizjet.ts`, `bizjet_report.ts`, `Label_41_42_Bizjet`,
//! `Label_Bizjet_Downlink`, `Label_44_Bizjet` and the `Label_44_*` report
//! plugins; all three decoders test `tests/fixtures/bizjet-fixtures.json`,
//! so change them together.
//!
//! A key `01`-`09` in front picks the table the rest is written in; `00`
//! or no key is plain text.

use crate::aoc::decode_tables;
use regex::Regex;
use serde::Serialize;
use std::sync::LazyLock;

fn re(p: &str) -> Regex {
    Regex::new(p).unwrap()
}

fn decode(key: Option<u32>, uplink: bool, body: &str) -> (String, usize) {
    match key {
        Some(k) if k > 0 => decode_tables("BIZJET", uplink, k, 0, body),
        _ => (body.to_string(), 0),
    }
}

/// One part of a label 41/42 uplink.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct UplinkPart {
    /// MSG01-MSG09, or the label 42 request type and version (TWX03).
    pub message_type: String,
    /// 1-9, 0 for an explicit plain key (`00`), none when sent with no key.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub table_key: Option<u32>,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    /// `YYYY-MM-DD` when the header carries a date (label 42 version 01).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub date: Option<String>,
    /// MESSAGE, SDALERT, `KTEB TERM WX`, ...; empty when the part ends
    /// inside it.
    pub kind: String,
    pub text: String,
    /// False when a later part starts before this one ends, or it ends
    /// inside the kind.
    pub complete: bool,
    #[serde(skip)]
    unread: usize,
}

/// A decoded business aviation message.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct BizjetMessage {
    /// `uplink` (41/42), `report` (TYPEnn downlinks), `position` (17
    /// POA), `reject` (8X REJ) or `label44`.
    pub form: &'static str,
    pub description: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message_type: Option<String>,
    /// 1-9 keyed, 0 plain key `00`; none when sent with no key.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub table_key: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preamble: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub parts: Vec<UplinkPart>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub flight_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latitude: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub longitude: Option<f64>,
    /// Feet.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub altitude: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub departure: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub arrival: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub month: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub day: Option<u32>,
    /// Report or message time, seconds since midnight UTC (uplinks: since
    /// the start of the month, day x 86400 + time, as the decoder).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub time: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub eta: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub out_time: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub off_time: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub on_time: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub in_time: Option<u32>,
    /// Label 44 ETA/IN/ON/OFF fuel field, as sent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fuel_remaining: Option<f64>,
    /// Label 44 POS fuel field (tons, as sent).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fuel_in_tons: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wind_direction: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wind_speed: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub report_kind: Option<String>,
    /// Weather request: kind (Terminal weather, Winds aloft, SIGMET,
    /// Weather, ATIS) and the stations asked for.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub weather_request: Option<(String, Vec<String>)>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub track_request: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub part_numbers: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reject_reason: Option<String>,
    /// AAI/AMI/SPN03 report date and time: month, day, seconds since
    /// midnight.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub report_time: Option<(u32, u32, u32)>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remaining: Option<String>,
    /// False when a character no table position covers was received, or an
    /// uplink part was cut.
    pub complete: bool,
}

/// Fields after the last one read; empty fields left by a trailing comma are
/// not unread text.
fn unknown_rest(r: &mut BizjetMessage, rest: &[&str]) {
    let mut n = rest.len();
    while n > 0 && rest[n - 1].is_empty() {
        n -= 1;
    }
    if n > 0 {
        r.unknown(&rest[..n].join(","));
    }
}

impl BizjetMessage {
    fn unknown_sep(&mut self, s: &str, sep: &str) {
        match &mut self.remaining {
            Some(r) => {
                r.push_str(sep);
                r.push_str(s);
            }
            None => self.remaining = Some(s.to_string()),
        }
    }
    fn unknown(&mut self, s: &str) {
        self.unknown_sep(s, ",");
    }

    /// One line for the console.
    pub fn summary(&self) -> String {
        let mut s = format!("BIZJET {}", self.description);
        if let Some(t) = &self.message_type {
            s.push_str(&format!(" {t}"));
        }
        if let Some(k) = self.table_key.filter(|k| *k > 0) {
            s.push_str(&format!(" key {k:02}"));
        }
        if let (Some(la), Some(lo)) = (self.latitude, self.longitude) {
            s.push_str(&format!(" {la:.3},{lo:.3}"));
        }
        if let Some(a) = self.altitude {
            s.push_str(&format!(" {a}ft"));
        }
        for v in [&self.departure, &self.arrival].into_iter().flatten() {
            s.push_str(&format!(" {v}"));
        }
        let text = self
            .text
            .as_deref()
            .or(self.parts.first().map(|p| p.text.as_str()));
        if let Some(t) = text.filter(|t| !t.trim().is_empty()) {
            let one: String = t.split_whitespace().collect::<Vec<_>>().join(" ");
            let cut: String = one.chars().take(80).collect();
            s.push_str(&format!(": {cut}"));
        }
        s
    }
}

// --- label 41/42 uplinks ------------------------------------------------------------

static PART41: LazyLock<Regex> = LazyLock::new(|| re(r"MSG0([1-9])([0-9][0-9])?"));
static PART42: LazyLock<Regex> = LazyLock::new(|| re(r"(?:TWX|WTA|SIG|MWX)0[1-9]([0-9][0-9])"));
static HEADER: LazyLock<Regex> = LazyLock::new(|| re(r"^,([0-9][0-9])([0-9][0-9])([0-9][0-9]),"));
static DATED_HEADER: LazyLock<Regex> = LazyLock::new(|| {
    re(r"^,([0-9][0-9])([0-9][0-9])([0-9][0-9])([0-9][0-9])([0-9][0-9])([0-9][0-9]),")
});

struct Clock {
    day: u32,
    hour: u32,
    minute: u32,
    month: Option<u32>,
    year: Option<u32>,
    length: usize,
}

fn clock(day: u32, hour: u32, minute: u32) -> bool {
    (1..=31).contains(&day) && hour <= 23 && minute <= 59
}

fn days_in_month(year: u32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400)) => {
            29
        }
        2 => 28,
        _ => 0,
    }
}

fn header(text: &str, dated: bool) -> Option<Clock> {
    let n = |c: &regex::Captures, i: usize| c[i].parse::<u32>().unwrap_or(99);
    if dated {
        let c = DATED_HEADER.captures(text)?;
        let (month, mday, year) = (n(&c, 1), n(&c, 2), n(&c, 3));
        let (day, hour, minute) = (n(&c, 4), n(&c, 5), n(&c, 6));
        if !clock(day, hour, minute)
            || day != mday
            || !(1..=12).contains(&month)
            || mday > days_in_month(2000 + year, month)
        {
            return None;
        }
        return Some(Clock {
            day,
            hour,
            minute,
            month: Some(month),
            year: Some(year),
            length: 14,
        });
    }
    let c = HEADER.captures(text)?;
    let (day, hour, minute) = (n(&c, 1), n(&c, 2), n(&c, 3));
    clock(day, hour, minute).then_some(Clock {
        day,
        hour,
        minute,
        month: None,
        year: None,
        length: 8,
    })
}

fn slice(text: &str, start: usize, end: usize) -> &str {
    let end = end.min(text.len());
    text.get(start.min(end)..end).unwrap_or("")
}

fn valid_start(key: Option<u32>, text: &str, body_start: usize, dated: bool) -> bool {
    let w = if dated { 14 } else { 8 };
    header(
        &decode(key, true, slice(text, body_start, body_start + w)).0,
        dated,
    )
    .is_some()
}

struct Start {
    start: usize,
    body_start: usize,
    message_type: String,
    key: Option<u32>,
    dated: bool,
}

fn starts41(text: &str) -> Vec<Start> {
    let mut out = Vec::new();
    for m in PART41.captures_iter(text) {
        let at = m.get(0).unwrap().start();
        let t = format!("MSG0{}", &m[1]);
        let key = m.get(2).map(|k| k.as_str().parse::<u32>().unwrap_or(99));
        if let Some(k) = key.filter(|k| *k <= 9) {
            if valid_start(Some(k), text, at + 7, false) {
                out.push(Start {
                    start: at,
                    body_start: at + 7,
                    message_type: t,
                    key: Some(k),
                    dated: false,
                });
                continue;
            }
        }
        if (key.is_none() || &m[1] == "1") && valid_start(None, text, at + 5, false) {
            out.push(Start {
                start: at,
                body_start: at + 5,
                message_type: t,
                key: None,
                dated: false,
            });
        }
    }
    out
}

fn starts42(text: &str) -> Vec<Start> {
    let mut out = Vec::new();
    for m in PART42.captures_iter(text) {
        let at = m.get(0).unwrap().start();
        let key: u32 = m[1].parse().unwrap_or(99);
        if key > 9 {
            continue;
        }
        let plain = valid_start(Some(key), text, at + 7, false);
        let dated = !plain && valid_start(Some(key), text, at + 7, true);
        if dated || plain {
            out.push(Start {
                start: at,
                body_start: at + 7,
                message_type: m[0][..5].to_string(),
                key: Some(key),
                dated,
            });
        }
    }
    out
}

/// Splits a label 41/42 uplink into its parts; `None` when it does not open
/// with a part whose decoded header is a valid day and time.
pub fn uplink_parts(label: &str, text: &str) -> Option<Vec<UplinkPart>> {
    if !text.is_ascii() {
        return None;
    }
    let starts = match label {
        "41" => starts41(text),
        "42" => starts42(text),
        _ => return None,
    };
    if starts.first()?.start != 0 {
        return None;
    }
    let n = starts.len();
    Some(
        starts
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let end = starts.get(i + 1).map_or(text.len(), |x| x.start);
                let (body, unread) = decode(s.key, true, slice(text, s.body_start, end));
                let h = header(&body, s.dated).expect("checked");
                let rest = &body[h.length..];
                let k = rest.find([',', '\r', '\n']);
                let kind = k.map_or(String::new(), |k| rest[..k].trim().to_string());
                let after = match k {
                    None => rest.to_string(),
                    Some(k) => {
                        let a = &rest[k..];
                        if let Some(x) = a.strip_prefix(',') {
                            x.to_string()
                        } else {
                            let a = a.strip_prefix('\r').unwrap_or(a);
                            let a = a.strip_prefix('\n').unwrap_or(a);
                            a.strip_prefix('\t').unwrap_or(a).to_string()
                        }
                    }
                };
                UplinkPart {
                    message_type: s.message_type.clone(),
                    table_key: s.key,
                    day: h.day,
                    hour: h.hour,
                    minute: h.minute,
                    date: h
                        .month
                        .zip(h.year)
                        .map(|(m, y)| format!("20{y:02}-{m:02}-{:02}", h.day)),
                    kind,
                    text: after,
                    complete: i + 1 == n && k.is_some(),
                    unread,
                }
            })
            .collect(),
    )
}

fn uplink(label: &str, text: &str) -> Option<BizjetMessage> {
    let parts = uplink_parts(label, text)?;
    let last = parts.last()?;
    let description = match &last.message_type[..3] {
        "TWX" => "Terminal Weather Reply",
        "WTA" => "Winds Aloft Reply",
        "SIG" => "SIGMET Reply",
        "MWX" => "Weather Reply",
        _ => "Uplink Message",
    };
    let first = &parts[0];
    Some(BizjetMessage {
        form: "uplink",
        description: description.into(),
        message_type: Some(first.message_type.clone()),
        table_key: Some(first.table_key.unwrap_or(0)),
        time: Some(first.day * 86400 + first.hour * 3600 + first.minute * 60),
        text: Some(first.text.clone()),
        complete: parts.iter().all(|p| p.complete && p.unread == 0),
        parts,
        ..Default::default()
    })
}

// --- downlink reports ------------------------------------------------------------------

static PREAMBLE: LazyLock<Regex> =
    LazyLock::new(|| re(r"^[A-Z][0-9][0-9][A-Z][A-Z0-9]{6}(?:0[0-9]|[A-Z]{2,3}[0-9][0-9],)"));
static TYPE: LazyLock<Regex> =
    LazyLock::new(|| re(r"^([A-Z]{2,3})([0-9]{2,3})(,|[NS][0-9]{5}[EW][0-9]{6})"));
static POSITION: LazyLock<Regex> = LazyLock::new(|| re(r"^[NS][0-9]{5}[EW][0-9]{6}$"));
static STATION: LazyLock<Regex> = LazyLock::new(|| re(r"^[A-Z0-9]{3,5}$"));
static AIRPORT: LazyLock<Regex> = LazyLock::new(|| re(r"^[A-Z0-9]{3,4}$"));
static MASK: LazyLock<Regex> = LazyLock::new(|| re(r"^(\**|-*)$"));
static HHMM: LazyLock<Regex> = LazyLock::new(|| re(r"^([01][0-9]|2[0-3])[0-5][0-9]$"));
static ALT3: LazyLock<Regex> = LazyLock::new(|| re(r"^-?[0-9]{1,3} *$"));
static ALT45: LazyLock<Regex> = LazyLock::new(|| re(r"^[0-9]{4,5}$"));
static NUMBER: LazyLock<Regex> = LazyLock::new(|| re(r"^ *[0-9]+$"));
static POA: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"^(POA[0-9][0-9])([A-Z0-9]{0,8})/([0-9][0-9])([0-9][0-9])([0-9]{4})([A-Z0-9*]{4})([A-Z0-9*]{4})/([NS])([0-9][0-9]) ([0-9][0-9]\.[0-9])/([EW])([0-9]{3}) ([0-9][0-9]\.[0-9])/([^/]{3})/([^/]{3})/([^/]{3})/([-+ ][^/]{2,3})/([A-Z]+)/([0-9]+)",
    )
});
static REJECT: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"(?s)^(REJ[0-9][0-9])([A-Z0-9]{0,8})/([0-9][0-9])([0-9][0-9])([0-9]{4})\r?\n([^\r\n]*)(?:\r?\n(.*))?$",
    )
});
static ECHO: LazyLock<Regex> = LazyLock::new(|| re(r"^([A-Z]{3}[0-9][0-9])(0[1-9])"));
static TEMP: LazyLock<Regex> = LazyLock::new(|| re(r"^([-+ ]) *([0-9]+)$"));

/// The preamble and key split off, and the rest decoded.
fn unkey(text: &str) -> (Option<String>, Option<u32>, String, usize) {
    let pre = PREAMBLE.is_match(text).then(|| text[..10].to_string());
    let t = if pre.is_some() { &text[10..] } else { text };
    let b = t.as_bytes();
    if b.len() >= 2 && b[0] == b'0' && (b'1'..=b'9').contains(&b[1]) {
        let key = u32::from(b[1] - b'0');
        let (body, unread) = decode_tables("BIZJET", false, key, 0, &t[2..]);
        return (pre, Some(key), body, unread);
    }
    if b.len() >= 3 && b[0] == b'0' && b[1] == b'0' && b[2].is_ascii_uppercase() {
        return (pre, Some(0), t[2..].to_string(), 0);
    }
    (pre, None, t.to_string(), 0)
}

fn tod(t: &str) -> u32 {
    let n = |r: std::ops::Range<usize>| t.get(r).and_then(|x| x.parse::<u32>().ok()).unwrap_or(0);
    n(0..2) * 3600 + n(2..4) * 60 + n(4..6)
}

/// `DateTimeUtils.convertHHMMSSToTod` with JavaScript numbers: a field
/// that is not digits gives no time.
fn tod_opt(t: &str) -> Option<u32> {
    let t = if t.len() == 4 {
        format!("{t}00")
    } else {
        t.to_string()
    };
    let part = |a: usize, b: usize| js_number(t.get(a..b.min(t.len())).unwrap_or(""));
    let (h, m, s) = (part(0, 2)?, part(2, 4)?, part(4, 6)?);
    // Hours over 23 or minutes/seconds over 59 are not a clock.
    if !(0.0..24.0).contains(&h) || !(0.0..60.0).contains(&m) || !(0.0..60.0).contains(&s) {
        return None;
    }
    Some((h * 3600.0 + m * 60.0 + s) as u32)
}

fn js_number(s: &str) -> Option<f64> {
    let t = s.trim();
    if t.is_empty() {
        return Some(0.0);
    }
    t.parse::<f64>().ok().filter(|v| v.is_finite())
}

/// `N39310W101130`: degrees and decimal minutes, five and six digits.
fn decimal_minutes(v: &str) -> Option<(f64, f64)> {
    let b = v.as_bytes();
    let (h1, h2, lat_d, lon_d) = if b.get(6) == Some(&b' ') {
        (*b.first()?, *b.get(7)?, v.get(1..6)?, v.get(8..14)?)
    } else {
        (*b.first()?, *b.get(6)?, v.get(1..6)?, v.get(7..13)?)
    };
    if !matches!(h1, b'N' | b'S') || !matches!(h2, b'E' | b'W') {
        return None;
    }
    let la: f64 = js_number(lat_d)?;
    let lo: f64 = js_number(lon_d)?;
    let lat =
        ((la / 1000.0).trunc() + (la % 1000.0) / 10.0 / 60.0) * if h1 == b'S' { -1.0 } else { 1.0 };
    let lon =
        ((lo / 1000.0).trunc() + (lo % 1000.0) / 10.0 / 60.0) * if h2 == b'W' { -1.0 } else { 1.0 };
    Some((lat, lon))
}

impl BizjetMessage {
    fn header(&mut self, t: &str, key: Option<u32>, preamble: Option<String>) {
        self.message_type = Some(t.to_string());
        self.table_key = key;
        self.preamble = preamble;
    }

    fn position(&mut self, field: Option<&str>) {
        let v = field.unwrap_or("").trim();
        if !POSITION.is_match(v) {
            return;
        }
        let lat_min = js_number(&v[3..6]).unwrap_or(99.0) / 10.0;
        let lon_min = js_number(&v[10..13]).unwrap_or(99.0) / 10.0;
        match decimal_minutes(v) {
            Some((la, lo))
                if lat_min < 60.0 && lon_min < 60.0 && la.abs() <= 90.0 && lo.abs() <= 180.0 =>
            {
                self.latitude = Some(la);
                self.longitude = Some(lo);
            }
            _ => self.unknown(v),
        }
    }

    fn altitude_field(&mut self, field: Option<&str>) {
        let Some(field) = field else { return };
        let v = field.trim();
        if field.len() == 3 && ALT3.is_match(field) {
            self.altitude = js_number(v).map(|a| a * 100.0);
        } else if ALT45.is_match(v) {
            self.altitude = js_number(v);
        } else if v == "GRD" {
            self.altitude = Some(0.0);
        } else if !MASK.is_match(v) {
            self.unknown(field);
        }
    }

    fn airport(&mut self, field: Option<&str>, departure: bool) {
        let Some(field) = field else { return };
        let v = field.trim();
        if AIRPORT.is_match(v) {
            if departure {
                self.departure = Some(v.to_string());
            } else {
                self.arrival = Some(v.to_string());
            }
        } else if !MASK.is_match(v) {
            self.unknown(field);
        }
    }

    /// The rejected message sent back: an uplink sent keyed comes back
    /// still encoded (with `"` and `|` exchanged) and is decoded again.
    fn rejected(&mut self, echo: &str) -> usize {
        if echo.is_empty() {
            return 0;
        }
        let Some(m) = ECHO.captures(echo) else {
            self.text = Some(echo.to_string());
            return 0;
        };
        let swapped: String = echo[m[0].len()..]
            .chars()
            .map(|c| match c {
                '"' => '|',
                '|' => '"',
                c => c,
            })
            .collect();
        let key = u32::from(m[2].as_bytes()[1] - b'0');
        let (d, unread) = decode_tables("BIZJET", true, key, 0, &swapped);
        self.text = Some(format!("{}{d}", &m[0]));
        unread
    }

    fn slash_header(&mut self, flight_id: &str, day: &str, day_again: &str, time: &str) {
        if !flight_id.is_empty() {
            self.flight_id = Some(flight_id.to_string());
        }
        let d: u32 = day.parse().unwrap_or(0);
        if day == day_again && (1..=31).contains(&d) {
            self.day = Some(d);
        } else {
            self.unknown_sep(&format!("{day}{day_again}"), "/");
        }
        if HHMM.is_match(time) {
            self.time = Some(tod(&format!("{time}00")));
        } else {
            self.unknown_sep(time, "/");
        }
    }

    fn read_rest(&mut self, name: &str, full_type: &str, rest: &[&str]) -> usize {
        if rest.is_empty() {
            return 0;
        }
        let weather = match name {
            "TWX" => Some("Terminal weather"),
            "WTA" => Some("Winds aloft"),
            "SIG" => Some("SIGMET"),
            "MWX" => Some("Weather"),
            "ATI" => Some("ATIS"),
            _ => None,
        };
        if name == "MSG" {
            let time = rest[0].trim();
            if HHMM.is_match(time) {
                self.time = Some(tod(&format!("{time}00")));
            } else if !MASK.is_match(time) {
                self.unknown(rest[0]);
            }
            if rest.len() > 1 {
                self.text = Some(rest[1..].join(","));
            }
            return 0;
        }
        if let Some(kind) = weather {
            let skip = name == "TWX"
                && rest[0].trim().len() == 1
                && rest[0].trim().bytes().all(|c| c.is_ascii_digit());
            let list = if skip { &rest[1..] } else { rest };
            if skip {
                self.unknown(rest[0]);
            }
            let stations: Vec<&str> = list
                .iter()
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .collect();
            let good = stations
                .iter()
                .filter(|s| STATION.is_match(s))
                .map(|s| s.to_string())
                .collect();
            let bad: Vec<&str> = stations
                .iter()
                .filter(|s| !STATION.is_match(s))
                .copied()
                .collect();
            self.weather_request = Some((kind.to_string(), good));
            if !bad.is_empty() {
                self.unknown(&bad.join(","));
            }
            return 0;
        }
        if name == "OTS" || name == "NAT" {
            self.track_request = Some(rest.iter().map(|s| s.to_string()).collect());
            return 0;
        }
        if name == "AAI" || name == "AMI" || full_type == "SPN03" {
            let date = rest[0];
            let time = rest.get(1).copied();
            let mm: u32 = date.get(0..2).and_then(|x| x.parse().ok()).unwrap_or(0);
            let dd: u32 = date.get(2..).and_then(|x| x.parse().ok()).unwrap_or(0);
            const DAYS: [u32; 12] = [31, 29, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
            let ok = date.len() == 4
                && date.bytes().all(|c| c.is_ascii_digit())
                && (1..=12).contains(&mm)
                && dd >= 1
                && dd <= DAYS[(mm - 1) as usize]
                && HHMM.is_match(time.unwrap_or(""));
            if ok {
                self.report_time = Some((mm, dd, tod(&format!("{}00", time.unwrap()))));
                if rest.len() > 2 {
                    self.unknown(&rest[2..].join(","));
                }
            } else if MASK.is_match(date) && MASK.is_match(time.unwrap_or("")) {
                if rest.len() > 2 {
                    self.unknown(&rest[2..].join(","));
                } else {
                    self.unknown("");
                }
            } else {
                self.unknown(&rest.join(","));
            }
            return 0;
        }
        if name == "SPN" {
            self.part_numbers = Some(
                rest.iter()
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty())
                    .map(String::from)
                    .collect(),
            );
            return 0;
        }
        if name == "REJ" {
            self.reject_reason = Some(rest[0].trim().to_string());
            return self.rejected(&rest[1..].join(","));
        }
        self.unknown(&rest.join(","));
        0
    }
}

fn trim_line_end(text: &str) -> &str {
    text.trim_end_matches(['\r', '\n'])
}

fn report(text: &str) -> Option<BizjetMessage> {
    let (pre, key, body, unread) = unkey(text);
    let m = TYPE.captures(&body)?;
    let consumed = if &m[3] == "," {
        m[0].len()
    } else {
        m[1].len() + m[2].len()
    };
    let fields: Vec<&str> = body[consumed..].split(',').collect();
    let position = fields[0].trim();
    let blank = if key.is_some_and(|k| k > 0) {
        position.bytes().all(|c| c == b'*')
    } else {
        position.len() == 13 && position.bytes().all(|c| c == b'-')
    };
    if !POSITION.is_match(position) && !blank {
        return None;
    }
    let name = m[1].to_string();
    let description = match name.as_str() {
        "MSG" => "Downlink Message",
        "TWX" => "Terminal Weather Request",
        "WTA" => "Winds Aloft Request",
        "SIG" => "SIGMET Request",
        "MWX" => "Weather Request",
        "ATI" => "ATIS Request",
        "OTS" | "NAT" => "Oceanic Track Request",
        "SPN" => "Software Part Numbers",
        "REJ" => "Reject Notice",
        "TST" => "Test Message",
        _ => "Report",
    };
    let full_type = format!("{}{}", &m[1], &m[2]);
    let mut r = BizjetMessage {
        form: "report",
        description: description.into(),
        ..Default::default()
    };
    r.header(&full_type, key, pre);
    r.position(fields.first().copied());
    r.altitude_field(fields.get(1).copied());
    r.airport(fields.get(2).copied(), true);
    r.airport(fields.get(3).copied(), false);
    let more = r.read_rest(&name, &full_type, fields.get(4..).unwrap_or(&[]));
    r.complete = unread + more == 0;
    Some(r)
}

fn poa(text: &str) -> Option<BizjetMessage> {
    let (pre, key, body, unread) = unkey(text);
    let m = POA.captures(&body)?;
    let mut r = BizjetMessage {
        form: "position",
        description: "Automatic Position Report".into(),
        ..Default::default()
    };
    r.header(&m[1], key, pre);
    r.slash_header(&m[2], &m[3], &m[4], &m[5]);
    r.airport(Some(&m[6]), true);
    r.airport(Some(&m[7]), false);
    let n = |i: usize| m[i].parse::<f64>().unwrap_or(f64::NAN);
    let lat = n(9) + n(10) / 60.0;
    let lon = n(12) + n(13) / 60.0;
    if lat <= 90.0 && lon <= 180.0 && n(10) < 60.0 && n(13) < 60.0 {
        r.latitude = Some(if &m[8] == "S" { -lat } else { lat });
        r.longitude = Some(if &m[11] == "W" { -lon } else { lon });
    } else {
        r.unknown_sep(&format!("{}{} {}", &m[8], &m[9], &m[10]), "/");
        r.unknown_sep(&format!("{}{} {}", &m[11], &m[12], &m[13]), "/");
    }
    let dir = NUMBER
        .is_match(&m[14])
        .then(|| m[14].trim().parse::<f64>().ok())
        .flatten();
    let speed = NUMBER
        .is_match(&m[15])
        .then(|| m[15].trim().parse::<f64>().ok())
        .flatten();
    match (dir, speed) {
        (Some(d), Some(s)) if d <= 360.0 => {
            r.wind_direction = Some(d);
            r.wind_speed = Some(s);
        }
        _ => r.unknown_sep(&format!("{}/{}", &m[14], &m[15]), "/"),
    }
    if NUMBER.is_match(&m[16]) {
        r.altitude = m[16].trim().parse::<f64>().ok().map(|f| f * 100.0);
    } else {
        r.unknown_sep(&m[16], "/");
    }
    match TEMP.captures(&m[17]) {
        Some(t) if &t[1] != " " => {
            let v: f64 = t[2].parse().unwrap_or(0.0);
            r.temperature = Some(if &t[1] == "-" { -v } else { v });
        }
        _ => r.unknown_sep(&m[17], "/"),
    }
    r.report_kind = Some(m[18].to_string());
    r.unknown_sep(&m[19], "/");
    let rest = &body[m[0].len()..];
    if !rest.is_empty() {
        r.unknown_sep(rest, "/");
    }
    r.complete = unread == 0;
    Some(r)
}

fn reject(text: &str) -> Option<BizjetMessage> {
    let (pre, key, body, unread) = unkey(text);
    let m = REJECT.captures(&body)?;
    let mut r = BizjetMessage {
        form: "reject",
        description: "Reject Notice".into(),
        ..Default::default()
    };
    r.header(&m[1], key, pre);
    r.slash_header(&m[2], &m[3], &m[4], &m[5]);
    r.reject_reason = Some(m[6].trim().to_string());
    let more = r.rejected(m.get(7).map_or("", |x| x.as_str()));
    r.complete = unread + more == 0;
    Some(r)
}

// --- label 44 ---------------------------------------------------------------------------

static REPORT44: LazyLock<Regex> = LazyLock::new(|| re(r"^([A-Z]{2,3})0[0-9](,|[NS][0-9])"));
static POS44: LazyLock<Regex> = LazyLock::new(|| {
    re(r"^[^,]*,([^,]*),([^,]*),([^,]*),([^,]*),([^,]*),([^,]*),([^,]*),([^,]*)$")
});
static ETA_NO_COMMA: LazyLock<Regex> = LazyLock::new(|| re(r"^((?:00)?ETA0[0-9])([NS][0-9])"));

fn starts_with_any(text: &str, kinds: &[&str]) -> bool {
    kinds.iter().any(|k| {
        (1..=3).any(|v| {
            text.starts_with(&format!("{k}0{v}")) || text.starts_with(&format!("00{k}0{v}"))
        })
    })
}

fn date44(r: &mut BizjetMessage, f: &str) {
    r.month = f.get(0..2).and_then(js_number).map(|v| v as u32);
    r.day = f.get(2..4).and_then(js_number).map(|v| v as u32);
}

fn position44(r: &mut BizjetMessage, f: &str) {
    if let Some((la, lo)) =
        decimal_minutes(f).filter(|&(la, lo)| la.abs() <= 90.0 && lo.abs() <= 180.0)
    {
        r.latitude = Some(la);
        r.longitude = Some(lo);
    }
}

/// A plain label 44 report (`POS02,N38338W121179,GRD,KMHR,KPDX,0807,0003,0112,005.1`).
fn plain44(text: &str) -> Option<BizjetMessage> {
    let mut r = BizjetMessage {
        form: "label44",
        complete: true,
        ..Default::default()
    };
    if starts_with_any(text, &["ETA"]) {
        let fixed = ETA_NO_COMMA.replace(text, "$1,$2");
        let d: Vec<&str> = fixed.split(',').collect();
        if d.len() < 9 {
            return None;
        }
        r.description = "ETA Report".into();
        position44(&mut r, d[1]);
        r.altitude = js_number(d[2]).map(|a| a * 100.0);
        r.departure = Some(d[3].to_string());
        r.arrival = Some(d[4].to_string());
        date44(&mut r, d[5]);
        r.time = tod_opt(d[6]);
        r.eta = tod_opt(d[7]);
        r.fuel_remaining = js_number(d[8]);
        unknown_rest(&mut r, &d[9..]);
        return Some(r);
    }
    for (kind, desc, min) in [
        ("IN", "In Gate Report", 7),
        ("OFF", "Off Runway Report", 8),
        ("ON", "On Runway Report", 7),
    ] {
        if !starts_with_any(text, &[kind]) {
            continue;
        }
        let d: Vec<&str> = text.split(',').collect();
        if d.len() < min {
            return None;
        }
        r.description = desc.into();
        position44(&mut r, d[1]);
        r.departure = Some(d[2].to_string());
        r.arrival = Some(d[3].to_string());
        date44(&mut r, d[4]);
        let t = tod_opt(d[5]);
        let fuel_at = match kind {
            "IN" => {
                r.in_time = t;
                6
            }
            "ON" => {
                r.on_time = t;
                6
            }
            _ => {
                r.off_time = t;
                r.eta = tod_opt(d[6]);
                7
            }
        };
        r.fuel_remaining = js_number(d[fuel_at]);
        unknown_rest(&mut r, d.get(fuel_at + 1..).unwrap_or(&[]));
        return Some(r);
    }
    if starts_with_any(text, &["POS"]) {
        let c = POS44.captures(text)?;
        r.description = "Position Report".into();
        position44(&mut r, &c[1]);
        let known = |s: &str| {
            let t = s.trim();
            (!t.is_empty() && !t.bytes().all(|c| c == b'*')).then(|| t.to_string())
        };
        let fl = if &c[2] == "GRD" || &c[2] == "***" {
            Some(0.0)
        } else {
            js_number(&c[2])
        };
        date44(&mut r, &c[5]);
        r.time = tod_opt(&format!("{}00", &c[6]));
        r.eta = tod_opt(&format!("{}00", &c[7]));
        r.fuel_in_tons = known(&c[8]).and_then(|f| js_number(&f));
        r.departure = known(&c[3]);
        r.arrival = known(&c[4]);
        r.altitude = fl.map(|f| f * 100.0);
        return Some(r);
    }
    None
}

fn label44(text: &str) -> Option<BizjetMessage> {
    let b = text.as_bytes();
    if b.len() >= 2 && b[0] == b'0' && (b'1'..=b'9').contains(&b[1]) {
        let key = u32::from(b[1] - b'0');
        let (decoded, unread) = decode_tables("BIZJET", false, key, 0, &text[2..]);
        let report = REPORT44.captures(&decoded)?;
        if unread > 0 {
            return None;
        }
        if let Some(mut r) = plain44(&decoded) {
            r.table_key = Some(key);
            return Some(r);
        }
        let description = match &report[1] {
            "TOC" => "Top of Climb Report",
            "OUT" => "Out Gate Report",
            _ => "Unknown Report",
        };
        return Some(BizjetMessage {
            form: "label44",
            description: description.into(),
            table_key: Some(key),
            text: Some(decoded),
            complete: true,
            ..Default::default()
        });
    }
    plain44(text)
}

/// Decodes a business aviation message on `label`, or `None`.
pub fn parse(label: &str, text: &str) -> Option<BizjetMessage> {
    if !text.is_ascii() {
        return None;
    }
    match label {
        "44" => label44(text),
        "17" => poa(trim_line_end(text)),
        "8X" => reject(trim_line_end(text)),
        "41" | "42" => uplink(label, text).or_else(|| report(trim_line_end(text))),
        "43" | "48" | "49" | "4A" | "4E" | "88" => report(trim_line_end(text)),
        _ => None,
    }
}
