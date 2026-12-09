//! Character-oriented ATS applications in the ARINC 622 envelope (ARINC
//! 623 and the FANS-1/A AFN): D-ATIS (`TI2`), departure clearance (`DC1`),
//! oceanic clearance (`OC1`), flight system messages (`FS1`) and the ATS
//! Facilities Notification (`AFN`, logon to an ATC centre).
//!
//! Port of acars-decoder-typescript `lib/utils/arinc_622.ts` and
//! `lib/utils/fans_text.ts`; both are tested against
//! `tests/fixtures/fans-text-fixtures.json`, so change them together.
//!
//! Layout: `[/]<gs_addr 7 or 4>.<IMI>/<text><CRC as 4 hex digits>`. The CRC
//! is CRC-16/GENIBUS (IBM-3740 inverted) over the IMI and everything after
//! it. JAERO rewrites line breaks as `\n\t`; the CRC was computed over
//! `\r\n`. A message cut short (the first blocks of a multi-block D-ATIS)
//! has no CRC; its last characters stay in the text.

use crc::{Crc, CRC_16_IBM_3740};
use regex::Regex;
use serde::Serialize;
use std::sync::LazyLock;

const ARINC_CRC: Crc<u16> = Crc::<u16>::new(&CRC_16_IBM_3740);

macro_rules! re {
    ($name:ident, $pat:expr) => {
        static $name: LazyLock<Regex> = LazyLock::new(|| Regex::new($pat).unwrap());
    };
}

/// A clock time `hhmm` (00:00 to 23:59), for `concat!` into patterns.
macro_rules! hhmm {
    () => {
        r"(?:[01]\d|2[0-3])[0-5]\d"
    };
}

/// A NAT track: a letter, or the word some centers send (`FOXTROT`).
macro_rules! nat_track {
    () => {
        r"[A-Z]|ALPHA|BRAVO|CHARLIE|DELTA|ECHO|FOXTROT|GOLF|HOTEL|INDIA|JULIETT|KILO|LIMA|MIKE|NOVEMBER|OSCAR|PAPA|QUEBEC|ROMEO|SIERRA|TANGO|UNIFORM|VICTOR|WHISKEY|XRAY|YANKEE|ZULU"
    };
}

// H1 sublabel: `#M1B` on downlinks, `- #M1` / `- #M1B` on uplinks.
re!(
    ENVELOPE,
    r"^((?:- ?#[A-Z0-9]{2}B?|#[A-Z0-9]{2}B)?)/?([A-Z0-9]{7}|[A-Z0-9]{4})\.(AFN|TI2|DC1|OC1|FS1)/"
);
re!(TEXT_CRC, r"([0-9A-Fa-f]{4})\s*$");
re!(HHMM, concat!("^", hhmm!(), "$"));
re!(HHMMSS, concat!("^", hhmm!(), r"[0-5]\d$"));
re!(ICAO_HEX, r"^[0-9A-F]{6}$");
re!(LINE_BREAK, r"\r\n|\n\t|\r|\n");
re!(JAERO_BREAK, r"\r?\n\t");
re!(SPACES, r"\s+");
// `/PIKCLYA.CLA 1042 261201 EGGX CLRNCE 797...`: oceanic clearance
// acknowledgements sent without the OC1 IMI and CRC.
re!(
    BARE_CLEARANCE,
    r"^/?([A-Z0-9]{7})\.((?:RCD|CDA|RCL|CLA) \d{4} \d{6} [A-Z]{4}[\s\S]*)$"
);

/// A decoded character application.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FansText {
    /// Ground station address (7 characters, 4 on some uplinks).
    pub gs_addr: String,
    /// `TI2`, `AFN`, `DC1`, `OC1`, `FS1`; absent for a bare `.CLA`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub imi: Option<String>,
    /// CRC as sent; absent when the text has none (cut short).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub crc: Option<u16>,
    pub crc_ok: bool,
    #[serde(flatten)]
    pub message: FansMessage,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)] // boxed in AcarsApp
pub enum FansMessage {
    Atis(AtisMessage),
    Afn(AfnMessage),
    Clearance(Clearance),
    /// Text this module does not understand, as sent.
    Text(String),
}

/// The envelope of a character application, as the TypeScript decoder
/// returns it (the shared fixtures compare it).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TextEnvelope {
    pub prefix: String,
    pub ground_address: String,
    pub imi: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub crc: Option<u16>,
    pub crc_ok: bool,
    /// Text after `<IMI>/`, without the CRC when it checks (JAERO's `\n`
    /// line ends turned back into `\r\n` when that is what matched). When the
    /// CRC fails, the last four characters stay in the text and `crc` holds them.
    pub text: String,
}

fn crc_matches(body: &str, crc: u16) -> bool {
    ARINC_CRC.checksum(body.as_bytes()) ^ 0xFFFF == crc
}

/// Parse the ARINC 622 envelope of a character application.
pub fn parse_envelope(text: &str) -> Option<TextEnvelope> {
    let m = ENVELOPE.captures(text)?;
    let prefix = m[1].to_owned();
    let ground_address = m[2].to_owned();
    let imi = m[3].to_owned();
    let signed = &text[m.get(3).unwrap().start()..];

    let (body, crc, crc_ok): (String, Option<u16>, bool) = match TEXT_CRC.captures(signed) {
        None => (signed.trim_end().to_owned(), None, false),
        Some(c) => {
            let crc = u16::from_str_radix(&c[1], 16).unwrap();
            let body = &signed[..c.get(0).unwrap().start()];
            // JAERO "\n\t": the text is given back as the "\r\n" the CRC
            // covered. A mismatch keeps the digits in the text and reports
            // them as the candidate.
            let normalized = JAERO_BREAK.replace_all(body, "\r\n");
            if crc_matches(body, crc) {
                (body.to_owned(), Some(crc), true)
            } else if body.contains("\n\t") && crc_matches(&normalized, crc) {
                (normalized.into_owned(), Some(crc), true)
            } else {
                (signed.trim_end().to_owned(), Some(crc), false)
            }
        }
    };
    Some(TextEnvelope {
        prefix,
        ground_address,
        imi,
        crc,
        crc_ok,
        text: body[4..].to_owned(),
    })
}

/// Lines, trimmed, without empty ones.
pub fn fans_lines(text: &str) -> Vec<&str> {
    LINE_BREAK
        .split(text)
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect()
}

/// One line, single spaces: for fields that senders wrap anywhere.
pub fn fans_joined(text: &str) -> String {
    SPACES
        .replace_all(&fans_lines(text).join(" "), " ")
        .into_owned()
}

/// `hhmm` + `yymmdd` to ISO 8601 UTC, when it is a real time (not
/// 31 February).
pub fn fans_timestamp(hhmm: &str, yymmdd: &str) -> Option<String> {
    if !HHMM.is_match(hhmm) || yymmdd.len() != 6 || !yymmdd.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let s = format!("{yymmdd}{hhmm}");
    let n = |i: usize| s[i..i + 2].parse::<u32>().unwrap();
    let (yy, mo, dd) = (n(0), n(2), n(4));
    let year = 2000 + yy;
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days = match mo {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return None,
    };
    if !(1..=days).contains(&dd) {
        return None;
    }
    Some(format!(
        "20{}-{}-{}T{}:{}:00Z",
        &s[0..2],
        &s[2..4],
        &s[4..6],
        &s[6..8],
        &s[8..10]
    ))
}

// ---------------------------------------------------------------------------
// D-ATIS (TI2)

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AtisMessage {
    Report {
        #[serde(skip_serializing_if = "Option::is_none")]
        airport: Option<String>,
        /// `arrival`, `departure`, `enroute`, `combined`.
        #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
        atis_type: Option<String>,
        /// Information letter; absent when the service has none.
        #[serde(skip_serializing_if = "Option::is_none")]
        letter: Option<String>,
        /// `hhmm` UTC.
        #[serde(skip_serializing_if = "Option::is_none")]
        time: Option<String>,
        /// False when the opening lines say "information not available" or
        /// "contract terminated".
        available: bool,
        text: String,
    },
    Request {
        code: String,
        airport: String,
        #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
        atis_type: Option<String>,
        type_code: String,
    },
    /// A METAR (or other report) instead of an ATIS.
    Other { text: String },
}

fn atis_type(s: &str) -> Option<String> {
    Some(
        match s {
            "ARR" | "A" => "arrival",
            "DEP" | "D" => "departure",
            "ENR" | "E" => "enroute",
            "COM" | "C" => "combined",
            _ => return None,
        }
        .to_owned(),
    )
}

// The TypeScript patterns use lookaheads after the letter and time; here
// the following character is matched and the header ends at the group.
re!(
    ATIS_HEADER,
    r"^([A-Z]{3,4})\s+(?:(ARR|DEP|ENR|COM)\s+)?(?:D-)?ATIS(?:\s+(ARR|DEP))?(?:\s+INFO(?:RMATION)?)?(?:\s+([A-Z])(?:[\s.]|$))?"
);
re!(ATIS_TIME_AFTER, concat!(r"^\s+(", hhmm!(), ")Z"));
re!(
    ATIS_HEADER_AIRPORT_AFTER,
    r"^ATIS\s+([A-Z]{4})(?:\s+([A-Z])(?:\s|$))?"
);
re!(
    ATIS_DDHHMM_AFTER,
    concat!(r"^\s+\d\d(", hhmm!(), r")(?:\s|$)")
);
re!(ATIS_REQUEST, r"^(\d{3})([A-Z]{4}|[A-Z]{3} )([A-Z])$");
re!(ATIS_ZULU, r"\b([01]\d|2[0-3])([0-5]\d)Z\b");
re!(
    ATIS_UNAVAILABLE,
    r"\b(INFORMATION NOT ?AVAILABLE|CONTRACT TERMINATED)\b"
);

pub fn parse_atis(text: &str) -> AtisMessage {
    let trimmed = text.trim();
    if let Some(r) = ATIS_REQUEST.captures(trimmed) {
        return AtisMessage::Request {
            code: r[1].to_owned(),
            airport: r[2].trim().to_owned(),
            atis_type: atis_type(&r[3]),
            type_code: r[3].to_owned(),
        };
    }

    let lines: Vec<&str> = LINE_BREAK.split(text).collect();
    let first = lines[0].trim();
    let (airport, typ, letter, mut time, end);
    if let Some(h) = ATIS_HEADER.captures(first) {
        airport = Some(h[1].to_owned());
        // No ARR/DEP/ENR/COM: the header does not say, which is not COM.
        typ = h.get(2).or(h.get(3)).and_then(|t| atis_type(t.as_str()));
        letter = h.get(4).map(|m| m.as_str().to_owned());
        let after = h.get(4).map_or(h.get(0).unwrap().end(), |m| m.end());
        match ATIS_TIME_AFTER.captures(&first[after..]) {
            Some(t) => {
                time = Some(t[1].to_owned());
                end = after + t.get(0).unwrap().end();
            }
            None => {
                time = None;
                end = after;
            }
        }
    } else if let Some(h) = ATIS_HEADER_AIRPORT_AFTER.captures(first) {
        airport = Some(h[1].to_owned());
        typ = None;
        letter = h.get(2).map(|m| m.as_str().to_owned());
        let after = h.get(2).map_or(h.get(1).unwrap().end(), |m| m.end());
        match ATIS_DDHHMM_AFTER.captures(&first[after..]) {
            Some(t) => {
                time = Some(t[1].to_owned());
                end = after + t.get(1).unwrap().end();
            }
            None => {
                time = None;
                end = after;
            }
        }
    } else {
        return AtisMessage::Other {
            text: text.to_owned(),
        };
    }

    let rest = lines[1..].join("\r\n");
    let rest_of_first = first[end..].trim();
    let body = if rest_of_first.is_empty() {
        rest
    } else {
        format!("{rest_of_first}\r\n{rest}")
    };
    let joined = fans_joined(&body);
    if time.is_none() {
        time = ATIS_ZULU
            .captures(&joined)
            .map(|t| format!("{}{}", &t[1], &t[2]));
    }
    let opening: String = joined.chars().take(80).collect();
    let available = !ATIS_UNAVAILABLE.is_match(&opening);
    AtisMessage::Report {
        airport,
        atis_type: typ,
        letter,
        time,
        available,
        text: body.trim().to_owned(),
    }
}

// ---------------------------------------------------------------------------
// AFN (ATS Facilities Notification)

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AfnApplication {
    /// `ATC` (CPDLC), `ADS` (ADS-C).
    pub name: String,
    /// Version (logon) or result code (acknowledgement).
    pub value: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AfnPosition {
    pub latitude: f64,
    pub longitude: f64,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize)]
pub struct AfnMessage {
    /// `contact` (FN_CON logon), `acknowledgement` (FN_AK), `contact_advisory`
    /// (FN_CAD), `response` (FN_RESP), `complete` (FN_COMP), `unknown`.
    #[serde(rename = "type")]
    pub message_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub flight: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub registration: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub icao_address: Option<String>,
    /// `hhmmss`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub time: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub position: Option<AfnPosition>,
    pub applications: Vec<AfnApplication>,
    /// FN_AK reason code (0 = accepted).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ack_code: Option<String>,
    /// FN_AK: ICAO code of the answering centre.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub facility: Option<String>,
    /// FN_CAD / FN_COMP: ARINC 622 address of the next centre.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_address: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    pub unknown: Vec<String>,
}

re!(
    AFN_POSITION,
    r"^([NS])(\d{2})(\d{2})(\d)([EW])(\d{3})(\d{2})(\d)$"
);

/// Degrees, minutes and tenths within the ARINC 623 Table 1-3A ranges;
/// anything outside them is not a position.
fn afn_position(s: &str) -> Option<AfnPosition> {
    let m = AFN_POSITION.captures(s)?;
    let f = |i: usize| m[i].parse::<f64>().unwrap();
    let lat_min = f(3) + f(4) / 10.0;
    let lon_min = f(7) + f(8) / 10.0;
    if f(3) > 59.0 || f(7) > 59.0 {
        return None;
    }
    if f(2) > 90.0
        || (f(2) == 90.0 && lat_min > 0.0)
        || f(6) > 180.0
        || (f(6) == 180.0 && lon_min > 0.0)
    {
        return None;
    }
    let lat = f(2) + lat_min / 60.0;
    let lon = f(6) + lon_min / 60.0;
    Some(AfnPosition {
        latitude: if &m[1] == "S" { -lat } else { lat },
        longitude: if &m[5] == "W" { -lon } else { lon },
    })
}

pub fn parse_afn(text: &str) -> Option<AfnMessage> {
    let groups: Vec<&str> = text.trim().split('/').collect();
    if !groups[0].starts_with("FMH") {
        return None;
    }
    let mut msg = AfnMessage {
        message_type: "unknown".into(),
        ..Default::default()
    };
    let some = |s: Option<&&str>| s.filter(|s| !s.is_empty()).map(|s| s.to_string());
    for g in groups {
        let id = g.get(..3).unwrap_or(g);
        let f: Vec<&str> = g.get(3..).unwrap_or("").split(',').collect();
        match id {
            "FMH" => {
                msg.flight = some(f.first()).map(|s| s.trim().to_owned());
                msg.registration =
                    some(f.get(1)).map(|s| s.trim_start_matches('.').trim().to_owned());
                if let Some(v) = some(f.get(2)) {
                    if ICAO_HEX.is_match(&v) {
                        msg.icao_address = Some(v);
                    } else {
                        msg.unknown.push(v);
                    }
                }
                if let Some(v) = some(f.get(3)) {
                    if HHMMSS.is_match(&v) {
                        msg.time = Some(v);
                    } else {
                        msg.unknown.push(v);
                    }
                }
            }
            "FPO" => {
                msg.message_type = "contact".into();
                match afn_position(f[0]) {
                    Some(p) => {
                        msg.position = Some(p);
                        // The value after the position (`,0` on every logon
                        // seen) is not documented: kept as unknown until it is.
                        msg.unknown.extend(f[1..].iter().map(|v| v.to_string()));
                    }
                    None => msg.unknown.push(g.to_owned()),
                }
            }
            "FCO" => {
                msg.message_type = "contact".into();
                msg.applications.push(AfnApplication {
                    name: f[0].to_owned(),
                    value: f.get(1).unwrap_or(&"").to_string(),
                    address: None,
                });
            }
            "FAK" => {
                msg.message_type = "acknowledgement".into();
                msg.ack_code = Some(f[0].to_owned());
                msg.facility = some(f.get(1));
            }
            "FAR" => msg.applications.push(AfnApplication {
                name: f[0].to_owned(),
                value: f.get(1).unwrap_or(&"").to_string(),
                address: some(f.get(2)),
            }),
            "FCA" | "FCP" => {
                msg.message_type = if id == "FCA" {
                    "contact_advisory"
                } else {
                    "complete"
                }
                .into();
                msg.next_address = Some(f[0].to_owned());
                msg.code = f.get(1).map(|s| s.to_string());
            }
            "FRP" => {
                msg.message_type = "response".into();
                msg.code = Some(f[0].to_owned());
            }
            _ => msg.unknown.push(g.to_owned()),
        }
    }
    Some(msg)
}

// ---------------------------------------------------------------------------
// Departure and oceanic clearances (DC1, OC1) and FSM (FS1)

#[derive(Debug, Clone, PartialEq, Default, Serialize)]
pub struct Clearance {
    /// RCD, CLD, CDA (departure request, clearance, acknowledgement), RCL,
    /// CLX, CLA (oceanic), FSM (status of a request).
    pub message_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timestamp: Option<String>,
    /// Departure airport or oceanic centre (ICAO).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub facility: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sequence: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub flight: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub destination: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub runway: Option<String>,
    /// SID, or the oceanic entry point.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub via: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub altitude: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub squawk: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frequency: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub atis: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ctot: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tsat: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entry_time: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mach: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub track: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub route: Option<String>,
    /// RCL / FSM free text, or the `ATC/` instructions of an oceanic
    /// clearance.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remarks: Option<String>,
    /// Oceanic reclearance number (`RECLEARANCE 1`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reclearance: Option<String>,
    /// CLX / CLA: the `END OF MESSAGE` trailer is there. Without it the
    /// uplink lost data and the clearance must be ignored.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end_of_message: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    pub text: String,
}

re!(
    RCL,
    concat!(
        r"^RCL\s+(\d{3})\s+([A-Z0-9]{2,8})-([A-Z0-9]{2,11})/(",
        hhmm!(),
        r")\s+M(\d{3})F(\d{3})(?:\s+-RMK/(.*))?$"
    )
);
re!(
    CLEARANCE_HEADER,
    r"^(RCD|CLD|CDA|RCL|CLX|CLA|FSM)\s+(\d{4})\s+(\d{6})\s+([A-Z]{4})(?:\s+(?:PDC|CLRNCE))?(?:\s+(\d{3}))?\b"
);
re!(SEQUENCE, r"^(?:PDC\s+|CLRNCE\s+)?(\d{3})\b");
re!(
    FSM_STATUS,
    r"^([A-Z0-9]{2,8})\s+(RCD|CDA|RCL|CLA|ATIS|DCL|OCL)\s+([A-Z]+)\b\s*(.*)$"
);
re!(CLRD, r"\b([A-Z0-9]{2,8}) CLRD TO ([A-Z]{4})\b");
re!(RUNWAY, r"\bOFF (\d{2}[LRC]?)\b");
re!(VIA, r"\bVIA ([A-Z0-9]{2,})\b");
// Squawk digits are octal.
re!(SQUAWK, r"\bSQUAWK ([0-7]{4})\b");
re!(
    FREQ,
    r"\b(?:NEXT|AIRBORNE|DEP(?:ARTURE)?) FREQ (\d{3}\.\d{1,3})\b"
);
re!(ATIS_LETTER, r"\bATIS ([A-Z])\b");
re!(CTOT, concat!(r"\bCTOT (", hhmm!(), r")\b"));
re!(TSAT, concat!(r"\bTSAT (", hhmm!(), r")\b"));
re!(ALT_MNTN, r"\bMNTN (F\d{3})\b");
re!(ALT_CLRD, r"\bCLRD (FL\d{3})\b");
re!(
    ALT_INITIAL,
    r"\bINITIAL CLIMB (?:ALTITUDE )?(FL\d{3}|\d{3,5} ?(?:FT|FEET))\b"
);
re!(ALT_CLIMB, r"\bCLIMB TO (FL\d{3}|\d{3,5} ?(?:FT|FEET))\b");
re!(ALT_ALT, r"\bALT (\d{3,5} ?(?:FT|FEET))\b");
re!(ALT_OFF, r"\bOFF \d{2}[LRC]? (\d{3,5} FT)\b");
re!(
    FM,
    concat!(
        r"\bFM ([A-Z0-9]+)/(",
        hhmm!(),
        r") MNTN F(\d{3}) M(\d{3})\b"
    )
);
re!(NAT, concat!(r"\bNAT (", nat_track!(), r")\b"));
re!(
    ROUTE,
    concat!(
        r"\bVIA [A-Z0-9]+ (?:RANDOM ROUTE|NAT (?:",
        nat_track!(),
        r")) (.*?) FM [A-Z0-9]+/"
    )
);
re!(ATC, r"\bATC/");
re!(ATC_END, r" RECLEARANCE \d| END OF MESSAGE");
re!(RECLEARANCE, r"\bRECLEARANCE (\d+)\b");
re!(END_OF_MESSAGE, r"\bEND OF MESSAGE\b");

fn first(re: &Regex, s: &str) -> Option<String> {
    re.captures(s).map(|c| c[1].to_owned())
}

/// Oceanic Mach is sent in hundredths: `080` is 0.80, `100` is 1.00.
fn mach(digits: &str) -> String {
    format!("{:.2}", digits.parse::<u32>().unwrap_or(0) as f64 / 100.0)
}

pub fn parse_clearance(text: &str) -> Option<Clearance> {
    let joined = fans_joined(text);
    if let Some(r) = RCL.captures(&joined) {
        return Some(Clearance {
            message_type: "RCL".into(),
            sequence: Some(r[1].to_owned()),
            flight: Some(r[2].to_owned()),
            via: Some(r[3].to_owned()),
            entry_time: Some(r[4].to_owned()),
            mach: Some(mach(&r[5])),
            altitude: Some(format!("F{}", &r[6])),
            remarks: r
                .get(7)
                .filter(|m| !m.as_str().is_empty())
                .map(|m| m.as_str().trim().to_owned()),
            text: text.trim().to_owned(),
            ..Default::default()
        });
    }

    let h = CLEARANCE_HEADER.captures(&joined)?;
    let mut c = Clearance {
        message_type: h[1].to_owned(),
        timestamp: fans_timestamp(&h[2], &h[3]),
        facility: Some(h[4].to_owned()),
        text: text.trim().to_owned(),
        ..Default::default()
    };
    let mut body = joined[h.get(0).unwrap().end()..].trim().to_owned();
    if let Some(s) = h.get(5) {
        c.sequence = Some(s.as_str().to_owned());
    } else if let Some(s) = SEQUENCE.captures(&body) {
        c.sequence = Some(s[1].to_owned());
        body = body[s.get(0).unwrap().end()..].trim().to_owned();
    }

    if c.message_type == "FSM" {
        if let Some(s) = FSM_STATUS.captures(&body) {
            c.flight = Some(s[1].to_owned());
            c.subject = Some(s[2].to_owned());
            c.status = Some(s[3].to_owned());
            c.remarks = Some(s[4].trim().to_owned()).filter(|s| !s.is_empty());
        } else if !body.is_empty() {
            c.remarks = Some(body);
        }
        return Some(c);
    }

    if let Some(m) = CLRD.captures(&body) {
        c.flight = Some(m[1].to_owned());
        c.destination = Some(m[2].to_owned());
    }
    c.runway = first(&RUNWAY, &body);
    c.via = first(&VIA, &body);
    c.squawk = first(&SQUAWK, &body);
    c.frequency = first(&FREQ, &body);
    c.atis = first(&ATIS_LETTER, &body);
    c.ctot = first(&CTOT, &body);
    c.tsat = first(&TSAT, &body);
    c.altitude = [
        &*ALT_MNTN,
        &*ALT_CLRD,
        &*ALT_INITIAL,
        &*ALT_CLIMB,
        &*ALT_ALT,
        &*ALT_OFF,
    ]
    .into_iter()
    .find_map(|re| first(re, &body));

    if c.message_type == "CLX" || c.message_type == "CLA" {
        if let Some(fm) = FM.captures(&body) {
            c.entry_time = Some(fm[2].to_owned());
            c.altitude = Some(format!("F{}", &fm[3]));
            c.mach = Some(mach(&fm[4]));
        }
        c.track = first(&NAT, &body);
        c.route = ROUTE.captures(&body).map(|r| r[1].trim().to_owned());
        // `ATC/LEVEL CHANGE NOT BEFORE 1426 AT 53N015W`
        if let Some(a) = ATC.find(&body) {
            let rest = &body[a.end()..];
            let rest = ATC_END.find(rest).map_or(rest, |e| &rest[..e.start()]);
            c.remarks = Some(rest.trim().to_owned());
        }
        c.reclearance = first(&RECLEARANCE, &body);
        c.end_of_message = Some(END_OF_MESSAGE.is_match(&body));
    }
    Some(c)
}

// ---------------------------------------------------------------------------

/// Decode a character application from (sublabel-stripped) ACARS text.
pub fn parse(text: &str) -> Option<FansText> {
    let Some(env) = parse_envelope(text) else {
        let bare = BARE_CLEARANCE.captures(text)?;
        let c = parse_clearance(&bare[2])?;
        return Some(FansText {
            gs_addr: bare[1].to_owned(),
            imi: None,
            crc: None,
            crc_ok: false,
            message: FansMessage::Clearance(c),
        });
    };
    let message = match env.imi.as_str() {
        "TI2" => Some(FansMessage::Atis(parse_atis(&env.text))),
        "AFN" => parse_afn(&env.text).map(FansMessage::Afn),
        _ => parse_clearance(&env.text).map(FansMessage::Clearance),
    }
    .unwrap_or_else(|| FansMessage::Text(env.text.clone()));
    Some(FansText {
        gs_addr: env.ground_address,
        imi: Some(env.imi),
        crc: env.crc,
        crc_ok: env.crc_ok,
        message,
    })
}

impl FansText {
    /// One-line console summary.
    pub fn summary(&self) -> String {
        let crc = if self.crc_ok { "" } else { " (no CRC)" };
        match &self.message {
            FansMessage::Atis(AtisMessage::Report {
                airport,
                atis_type,
                letter,
                time,
                ..
            }) => {
                let mut parts = vec![airport.as_deref().unwrap_or("?").to_string()];
                parts.extend(atis_type.clone());
                parts.push(letter.as_deref().unwrap_or("n/a").to_string());
                parts.extend(time.as_deref().map(|t| format!("{t}Z")));
                format!("D-ATIS {}{crc}", parts.join(" "))
            }
            FansMessage::Atis(AtisMessage::Request {
                airport, atis_type, ..
            }) => match atis_type {
                Some(t) => format!("D-ATIS request {airport} {t}"),
                None => format!("D-ATIS request {airport}"),
            },
            FansMessage::Atis(AtisMessage::Other { .. }) => format!("D-ATIS report{crc}"),
            FansMessage::Afn(a) => {
                let who = a.flight.as_deref().unwrap_or("?");
                match a.message_type.as_str() {
                    "contact" => format!("AFN logon {who} via {}", self.gs_addr),
                    "acknowledgement" => format!(
                        "AFN logon {who} {} by {}",
                        if a.ack_code.as_deref() == Some("0") {
                            "accepted"
                        } else {
                            "answered"
                        },
                        a.facility.as_deref().unwrap_or(&self.gs_addr)
                    ),
                    "contact_advisory" => format!(
                        "AFN {who} contact {}",
                        a.next_address.as_deref().unwrap_or("?")
                    ),
                    "complete" => format!(
                        "AFN {who} contacted {}",
                        a.next_address.as_deref().unwrap_or("?")
                    ),
                    t => format!("AFN {t} {who}"),
                }
            }
            FansMessage::Clearance(c) => format!(
                "{} {} {}{}",
                c.message_type,
                c.flight.as_deref().unwrap_or("?"),
                c.facility.as_deref().unwrap_or(""),
                c.destination
                    .as_deref()
                    .map(|d| format!("->{d}"))
                    .unwrap_or_default()
            ),
            FansMessage::Text(_) => {
                format!(
                    "{} {}{crc}",
                    self.imi.as_deref().unwrap_or("?"),
                    self.gs_addr
                )
            }
        }
    }
}
