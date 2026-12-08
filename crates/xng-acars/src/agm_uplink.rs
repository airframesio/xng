//! Ground uplinks in the SITA Type B "AGM" form (label C1) that carry a
//! D-ATIS or a pre-departure clearance as free text, and uplinks the network
//! sends back undelivered on label HX.
//!
//! ```text
//! .SYDAXQF 080557
//! AGM
//! AN VH-ABC/FI QF1234/MA 018I
//! -  / PDC 080515
//! QF1234 A320 YPPH 0600
//! CLEARED TO YANG VIA
//! ...
//! ```
//!
//! Port of acars-decoder-typescript `lib/utils/agm_uplink.ts`
//! (microservice-event-digger has another port in `pkg/fanstext/agm.go`);
//! all three are tested against `tests/fixtures/agm-uplink-fixtures.json`,
//! so change them together.

use crate::fans_text::{self, AtisMessage, FansText};
use regex::Regex;
use serde::Serialize;
use std::sync::LazyLock;

macro_rules! re {
    ($name:ident, $pat:expr) => {
        static $name: LazyLock<Regex> = LazyLock::new(|| Regex::new($pat).unwrap());
    };
}

re!(
    AGM_ENVELOPE,
    r"^\.([A-Z0-9]{7}) (\d{6}) *(?:\r?\n\t?)+AGM *(?:\r?\n\t?)+AN ([^\r\n]*)(?:\r?\n\t?)+-"
);
re!(REGISTRATION, r"^[A-Z0-9-]{3,8}$");
re!(BODY_LINE, r"\r\n|\r|\n");
re!(DASHED_EOM, r"^-+\s*END OF MESSAGE\s*-+$");
re!(ATIS_MARKER, r"^(/|ATIS)?$");
re!(REPEATED_ZULU, r"^\d{4}Z$");
re!(REPEATED_ATIS, r"^ATIS [A-Z]{4} [A-Z]\s+\d{6}$");
re!(SID, r"^[A-Z]{2,5}\d[A-Z]?$");
re!(AU_PDC_LINE, r"(?:^|[\s/])PDC (\d{6})$");
re!(
    AU_FLIGHT_LINE,
    r"^([A-Z0-9]{3,8}) ([A-Z0-9]{2,4}) ([A-Z]{4}) ((?:[01]\d|2[0-3])[0-5]\d)$"
);
re!(
    AU_CLEARED,
    r"\bCLEARED TO ([A-Z]{4}) VIA (?:(\d{2}[LRC]?) )?(.+?) DEP: ?([A-Z0-9]+)\b"
);
re!(AU_ROUTE_STOP, r"^(CLIMB|DEP FREQ|SQUAWK|-|END OF)");
re!(
    AU_CLIMB,
    r"\bCLIMB(?: VIA SID)? TO:? ?(\d{3,5}|FL\d{3}|A\d{3})\b"
);
re!(AU_DEP_FREQ, r"\bDEP FREQ:? ?(\d{3}\.\d{1,3})\b");
re!(AU_SQUAWK, r"\bSQUAWK:? ?([0-7]{4})\b");
re!(FAA_FLIGHT_LINE, r"^([A-Z0-9]{3,8}) ([0-7]{4}) ([A-Z]{4})$");
re!(
    FAA_EQUIPMENT,
    r"^(?:[A-Z]/)?([A-Z0-9]{2,4})(?:/[A-Z])? P((?:[01]\d|2[0-3])[0-5]\d)$"
);
re!(FAA_ALTITUDE, r"^\d{3}$");
re!(
    FAA_ROUTE_STOP,
    r"^(EDCT|USE SID|DEPARTURE RUNWAY|DESTINATION|CONTACT|END OF MESSAGE|CLIMB|EXPECT|DEP FREQ|DEPARTURE FREQ)\b"
);
re!(FAA_EDCT, r"\bEDCT ((?:[01]\d|2[0-3])[0-5]\d)\b");
re!(FAA_SID, r"\bUSE SID ([A-Z0-9]+)\b");
re!(FAA_RUNWAY, r"\bDEPARTURE RUNWAY (\d{2}[LRC]?)\b");
re!(FAA_DESTINATION, r"\bDESTINATION ([A-Z]{4})\b");
re!(
    FAA_CLEARANCE_FREQ,
    r"\bCLEARANCE DELIVERY (\d{3}\.\d{1,3})\b"
);
re!(FAA_IDENTIFIER, r"\bIDENTIFIER ([A-Z0-9]{3,6})\b");
re!(END_OF_MESSAGE, r"\bEND OF MESSAGE\b");
re!(SPACES, r"\s+");
re!(
    UNDELIVERED,
    r"^/([A-Z0-9]{7})\.([A-Z0-9]{2}) ([A-Z0-9]{3}) (/[A-Z0-9]{7}\.[\s\S]*)$"
);

/// The Type B AGM header.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AgmEnvelope {
    /// Originator (Type B address), `SYDAXQF`.
    pub ground_address: String,
    /// Header time `ddhhmm` (UTC).
    pub sent: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub registration: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub flight: Option<String>,
    /// Message sequence number (`MA 018I`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub msn: Option<String>,
    /// Text after the `-` line, as sent.
    #[serde(skip)]
    pub body: String,
}

pub fn parse_envelope(text: &str) -> Option<AgmEnvelope> {
    let m = AGM_ENVELOPE.captures(text)?;
    let mut env = AgmEnvelope {
        ground_address: m[1].to_owned(),
        sent: m[2].to_owned(),
        registration: None,
        flight: None,
        msn: None,
        body: text[m.get(0).unwrap().end()..].to_owned(),
    };
    for (i, field) in m[3].trim().split('/').enumerate() {
        let f = field.trim();
        if let Some(v) = f.strip_prefix("FI ") {
            env.flight = Some(v.trim().to_owned());
        } else if let Some(v) = f.strip_prefix("MA ") {
            env.msn = Some(v.trim().to_owned());
        } else if i == 0 && REGISTRATION.is_match(f) {
            env.registration = Some(f.to_owned());
        }
    }
    Some(env)
}

fn body_lines(body: &str) -> Vec<&str> {
    BODY_LINE.split(body).map(|l| l.trim_end()).collect()
}

/// Body lines without the blank lines and dashed trailer at the end, and
/// without blank lines at the start.
fn trimmed_lines(body: &str) -> Vec<&str> {
    let mut lines = body_lines(body);
    while lines
        .last()
        .is_some_and(|l| l.trim().is_empty() || DASHED_EOM.is_match(l.trim()))
    {
        lines.pop();
    }
    let start = lines
        .iter()
        .position(|l| !l.trim().is_empty())
        .unwrap_or(lines.len());
    lines.split_off(start)
}

/// The D-ATIS an AGM body carries (Jetstar `.ATISAXS`, Qantas `-  ATIS`):
/// always an [`AtisMessage::Report`] with an airport.
pub fn parse_atis(body: &str) -> Option<AtisMessage> {
    let mut lines = trimmed_lines(body);
    let start = lines
        .iter()
        .position(|l| !ATIS_MARKER.is_match(l.trim()))
        .unwrap_or(lines.len());
    lines.drain(..start);
    if lines.is_empty() {
        return None;
    }
    let mut atis = fans_text::parse_atis(&lines.join("\r\n"));
    let AtisMessage::Report { airport, text, .. } = &mut atis else {
        return None;
    };
    airport.as_ref()?;
    // Jetstar puts the request header first (`YSSY ENR ATIS N` / `0527Z`)
    // and the ATIS's own header line after it (`ATIS YSSY N   080527`).
    let t = body_lines(text);
    let mut i = 0;
    for re in [&*REPEATED_ZULU, &*REPEATED_ATIS] {
        if i < t.len() && re.is_match(t[i].trim()) {
            i += 1;
        }
    }
    if i > 0 {
        *text = t[i..].join("\r\n").trim().to_owned();
    }
    Some(atis)
}

/// A pre-departure clearance sent as free text.
#[derive(Debug, Clone, PartialEq, Default, Serialize)]
pub struct Pdc {
    /// `australia` (Airservices: `CLEARED TO <dest> VIA ... DEP: ...`) or
    /// `faa` (FAA / NAV CANADA layout: callsign, squawk and airport on one
    /// line).
    pub format: String,
    /// `ddhhmm` the clearance was issued (Australian layout).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub issued: Option<String>,
    pub flight: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub aircraft_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub departure: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub destination: Option<String>,
    /// Off-blocks (Australia) or proposed (FAA `P0610`) time `hhmm`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub departure_time: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub runway: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sid: Option<String>,
    /// SID as spoken (`AVNEX FIVE`) when the designator is sent too.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sid_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub route: Option<String>,
    /// `CLIMB VIA SID TO: 5000`, as sent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub climb_altitude: Option<String>,
    /// FAA filed altitude in hundreds of feet (`370`), as sent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub filed_altitude: Option<String>,
    /// Departure frequency (MHz).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frequency: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub squawk: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub edct: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clearance_frequency: Option<String>,
    /// FAA: identifier to read back to clearance delivery.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub identifier: Option<String>,
    pub end_of_message: bool,
    /// The body, blank lines and dashed trailer removed.
    pub text: String,
}

fn cap(re: &Regex, s: &str) -> Option<String> {
    re.captures(s).map(|c| c[1].to_owned())
}

fn joined(lines: &[&str]) -> String {
    SPACES.replace_all(&lines.join(" "), " ").into_owned()
}

/// The pre-departure clearance an AGM body carries.
pub fn parse_pdc(body: &str) -> Option<Pdc> {
    let lines = trimmed_lines(body);
    let trimmed: Vec<&str> = lines
        .iter()
        .map(|l| l.trim())
        .filter(|l| !l.is_empty())
        .collect();
    let text = lines.join("\r\n").trim().to_owned();
    // From the body as sent: the dashed trailer is removed from the text.
    let end_of_message = END_OF_MESSAGE.is_match(body);

    if let Some(at) = trimmed.iter().position(|l| AU_PDC_LINE.is_match(l)) {
        let f = AU_FLIGHT_LINE.captures(trimmed.get(at + 1)?)?;
        let rest = &trimmed[at + 2..];
        let all = joined(rest);
        let mut p = Pdc {
            format: "australia".into(),
            issued: cap(&AU_PDC_LINE, trimmed[at]),
            flight: f[1].to_owned(),
            aircraft_type: Some(f[2].to_owned()),
            departure: Some(f[3].to_owned()),
            departure_time: Some(f[4].to_owned()),
            end_of_message,
            text,
            ..Default::default()
        };
        if let Some(c) = AU_CLEARED.captures(&all) {
            p.destination = Some(c[1].to_owned());
            p.runway = c.get(2).map(|m| m.as_str().to_owned());
            let name = c[3].trim();
            if SID.is_match(&c[4]) {
                p.sid = Some(c[4].to_owned());
                if name != &c[4] {
                    p.sid_name = Some(name.to_owned());
                }
            } else if SID.is_match(name) {
                p.sid = Some(name.to_owned());
            } else {
                p.sid_name = Some(name.to_owned());
            }
        }
        if let Some(r) = rest.iter().position(|l| l.starts_with("ROUTE:")) {
            let mut parts = vec![rest[r]["ROUTE:".len()..].trim()];
            parts.extend(
                rest[r + 1..]
                    .iter()
                    .take_while(|l| !AU_ROUTE_STOP.is_match(l)),
            );
            let route = parts.join(" ").trim().to_owned();
            if !route.is_empty() {
                p.route = Some(route);
            }
        }
        p.climb_altitude = cap(&AU_CLIMB, &all);
        p.frequency = cap(&AU_DEP_FREQ, &all);
        p.squawk = cap(&AU_SQUAWK, &all);
        return Some(p);
    }

    if let Some(at) = trimmed.iter().position(|l| *l == "PDC") {
        let f = FAA_FLIGHT_LINE.captures(trimmed.get(at + 1)?)?;
        let mut p = Pdc {
            format: "faa".into(),
            flight: f[1].to_owned(),
            squawk: Some(f[2].to_owned()),
            departure: Some(f[3].to_owned()),
            end_of_message,
            text,
            ..Default::default()
        };
        let mut i = at + 2;
        if let Some(e) = trimmed.get(i).and_then(|l| FAA_EQUIPMENT.captures(l)) {
            p.aircraft_type = Some(e[1].to_owned());
            p.departure_time = Some(e[2].to_owned());
            i += 1;
        }
        if trimmed.get(i).is_some_and(|l| FAA_ALTITUDE.is_match(l)) {
            p.filed_altitude = Some(trimmed[i].to_owned());
            i += 1;
        }
        let route: Vec<&str> = trimmed[i..]
            .iter()
            .take_while(|l| !FAA_ROUTE_STOP.is_match(l))
            .copied()
            .collect();
        i += route.len();
        if !route.is_empty() {
            p.route = Some(route.join(" "));
        }
        let all = joined(&trimmed[i..]);
        p.edct = cap(&FAA_EDCT, &all);
        p.sid = cap(&FAA_SID, &all);
        p.runway = cap(&FAA_RUNWAY, &all);
        p.destination = cap(&FAA_DESTINATION, &all);
        p.clearance_frequency = cap(&FAA_CLEARANCE_FREQ, &all);
        p.identifier = cap(&FAA_IDENTIFIER, &all);
        return Some(p);
    }
    None
}

/// A D-ATIS or pre-departure clearance behind an AGM header.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AgmUplink {
    pub agm: AgmEnvelope,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub atis: Option<AtisMessage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pdc: Option<Pdc>,
}

/// An AGM uplink carrying a D-ATIS or PDC; other AGM uplinks are left to
/// the gate and loadsheet parsers.
pub fn parse(text: &str) -> Option<AgmUplink> {
    let agm = parse_envelope(text)?;
    let pdc = parse_pdc(&agm.body);
    let atis = if pdc.is_none() {
        parse_atis(&agm.body)
    } else {
        None
    };
    if pdc.is_none() && atis.is_none() {
        return None;
    }
    Some(AgmUplink { agm, atis, pdc })
}

/// `/BJSATYA.A9 IV2 /BJSATYA.TI2/...`: an uplink sent back undelivered.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct UndeliveredUplink {
    /// Ground address the uplink came from.
    pub ground_address: String,
    /// Label the uplink was sent on (`A9`).
    pub label: String,
    /// Code after the label (`IV2`), as sent.
    pub code: String,
    /// The uplink text (`/BJSATYA.TI2/...`).
    #[serde(skip)]
    pub text: String,
}

pub fn parse_undelivered_header(text: &str) -> Option<UndeliveredUplink> {
    let m = UNDELIVERED.captures(text)?;
    Some(UndeliveredUplink {
        ground_address: m[1].to_owned(),
        label: m[2].to_owned(),
        code: m[3].to_owned(),
        text: m[4].to_owned(),
    })
}

/// An undelivered uplink with its ARINC 622 text application decoded.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Undelivered {
    pub undelivered: UndeliveredUplink,
    pub uplink: FansText,
}

/// An undelivered ARINC 622 text application (D-ATIS, clearance, AFN).
pub fn parse_undelivered(text: &str) -> Option<Undelivered> {
    let undelivered = parse_undelivered_header(text)?;
    let uplink = fans_text::parse(&undelivered.text)?;
    Some(Undelivered {
        undelivered,
        uplink,
    })
}

impl AgmUplink {
    /// One-line console summary.
    pub fn summary(&self) -> String {
        if let Some(p) = &self.pdc {
            let mut s = format!(
                "PDC {} {}->{}",
                p.flight,
                p.departure.as_deref().unwrap_or("?"),
                p.destination.as_deref().unwrap_or("?")
            );
            if let Some(sid) = &p.sid {
                s.push_str(&format!(" {sid}"));
            }
            if let Some(sq) = &p.squawk {
                s.push_str(&format!(" sq {sq}"));
            }
            return s;
        }
        match &self.atis {
            Some(AtisMessage::Report {
                airport,
                letter,
                time,
                ..
            }) => format!(
                "D-ATIS {} {}{} ({})",
                airport.as_deref().unwrap_or("?"),
                letter.as_deref().unwrap_or("n/a"),
                time.as_deref()
                    .map(|t| format!(" {t}Z"))
                    .unwrap_or_default(),
                self.agm.ground_address
            ),
            _ => format!("AGM uplink ({})", self.agm.ground_address),
        }
    }
}

impl Undelivered {
    /// One-line console summary.
    pub fn summary(&self) -> String {
        format!(
            "Undelivered {} uplink: {}",
            self.undelivered.label,
            self.uplink.summary()
        )
    }
}
