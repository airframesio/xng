//! OOOI, door and operations reports on short labels, plus the label 52
//! ground clock and a few request/ground messages.
//!
//! A port of acars-decoder-typescript `Label_Delta_Header`,
//! `Label_11Through14_OOOI` (one-line, version 02 and ANA forms),
//! `Label_10_ETA`, `Label_20_RST`, `Label_Finnair_Slash`, `Label_52`,
//! `Label_2F_PACE`, `Label_44_PSO` and `Label_4R_AC`. All three decoders
//! (with microservice-event-digger `pkg/handlers/short_ops.go`) test
//! `tests/fixtures/short-label-ops-fixtures.json`, so change them together.
//!
//! - Delta/Endeavor/Republic header on 24, 30, 32, 39, 44, 4J, 4T:
//!   `<DD><HH><label> <origin> <destination><n> /FN <flight> <body>`.
//!   4J doors (`/L1 DOOR OPEN 055912`, coded `0412PO055611 PAX LEFT`:
//!   P passenger / C cargo / G service, O open / C closed), 4T `IN TIME`,
//!   30 free text. 24/32/39/44 bodies are not understood (`remaining`).
//! - `INN01YX4410/08080559KLGAKDSM055912 61` (23/24),
//!   `ONN020245/08080554NZQNYSSY 055431 ...`, ANA
//!   `INN01A080557120561RJCC0554...` (station only).
//! - KLM `ETA53A08055901KLM82C LKPREHAM080648EHAM 35`, `RST31A08...`.
//! - Finnair `/AY1173/OFF01/081226/EFHK/EPKK//2JK0 0601/...`,
//!   `/FIN7K/ETA01/...`.
//! - Label 52 `2612082055931` (YYMMDD, weekday 1-7, HHMMSS).
//! - Finnair 2F `PACEPOSREQ`, JetBlue 44 `PSO01,080553,MESSAGE, <text>`,
//!   Air Canada 4R `C32AAA 1OSAFL AC0189/07/08 YYZ YEG 152 0556Z ...` and
//!   `C32APF 1APUOF 841 0556Z ...`.

use regex::{Captures, Regex};
use serde::Serialize;
use std::sync::LazyLock;

/// One decoded short-label report.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ShortOps {
    /// `delta_header`, `oooi`, `eta`, `rst`, `finnair`, `clock`,
    /// `position_request`, `ground_message`, `air_canada_status`, `apu_off`.
    pub kind: &'static str,
    pub description: &'static str,
    /// The time the report is about: `out`, `off`, `on`, `in`, `eta`,
    /// `door`, `apu_off` or `clock`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub event: Option<&'static str>,
    /// HHMM or HHMMSS as sent (the event time, else the report time).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub time: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub flight: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub callsign: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub departure: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub arrival: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub day: Option<u32>,
    /// `YYYY-MM-DD` (label 52 clock).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub date: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub door: Option<String>,
    /// `OPEN` or `CLSD`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub door_state: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Fields not understood, joined like the TypeScript decoder does.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remaining: Option<String>,
}

impl ShortOps {
    pub fn summary(&self) -> String {
        let mut s = self.description.to_string();
        if let Some(f) = self.flight.as_ref().or(self.callsign.as_ref()) {
            s.push_str(&format!(" {f}"));
        }
        if let (Some(d), Some(a)) = (&self.departure, &self.arrival) {
            s.push_str(&format!(" {d}-{a}"));
        } else if let Some(a) = &self.arrival {
            s.push_str(&format!(" {a}"));
        }
        if let (Some(door), Some(state)) = (&self.door, &self.door_state) {
            s.push_str(&format!(" {door} {state}"));
        }
        if let (Some(e), Some(t)) = (self.event, &self.time) {
            s.push_str(&format!(" {} {t}", e.to_uppercase()));
        }
        s
    }

    /// The OOOI fields (acarsdec names, HHMM) of an OUT/OFF/ON/IN/ETA report.
    pub fn oooi(&self) -> Option<crate::oooi::Oooi> {
        let event = self.event?;
        let hhmm = self
            .time
            .as_ref()
            .and_then(|t| t.get(..4))
            .map(str::to_string);
        let mut o = crate::oooi::Oooi {
            depa: self.departure.clone(),
            dsta: self.arrival.clone(),
            ..Default::default()
        };
        match event {
            "out" => o.gtout = hhmm,
            "off" => o.wloff = hhmm,
            "on" => o.wlin = hhmm,
            "in" => o.gtin = hhmm,
            "eta" => o.eta = hhmm,
            _ => return None,
        }
        Some(o)
    }

    fn unknown(&mut self, v: &str) {
        match &mut self.remaining {
            Some(r) => {
                r.push(',');
                r.push_str(v);
            }
            None => self.remaining = Some(v.to_string()),
        }
    }
}

fn re(p: &str) -> Regex {
    Regex::new(p).expect("short_ops regex")
}

const CLOCK4: &str = r"(?:[01][0-9]|2[0-3])[0-5][0-9]";
const CLOCK6: &str = r"(?:[01][0-9]|2[0-3])[0-5][0-9][0-5][0-9]";

static IS_CLOCK4: LazyLock<Regex> = LazyLock::new(|| re(&format!("^{CLOCK4}$")));
static IS_CLOCK6: LazyLock<Regex> = LazyLock::new(|| re(&format!("^{CLOCK6}$")));

static DELTA_HEADER: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"(?s)^(?P<day>0[1-9]|[12][0-9]|3[01]| {1,2})(?P<hour>[01][0-9]|2[0-3])(?P<label>[0-9A-Z]{2}) (?:(?P<origin>[A-Z]{3,4}) (?P<destination>[A-Z]{3,4}))?(?P<n>[0-9])(?: /FN (?P<flight>[0-9]{1,4}))?(?P<rest>(?: .*)?)$",
    )
});
static REPUBLIC_DOOR: LazyLock<Regex> = LazyLock::new(|| {
    re(&format!(
        r"^/(?P<door>[A-Z0-9]+) DOOR (?P<state>OPEN|CLSD) (?P<time>{CLOCK6})$"
    ))
});
static DELTA_DOOR: LazyLock<Regex> = LazyLock::new(|| {
    re(&format!(
        r"^(?P<flight>[0-9]{{4}})?(?P<kind>[PCG])(?P<state>[OC])(?P<time>{CLOCK6}) (?P<door>[A-Z0-9]+(?: [A-Z]+)?)(?: +(?P<tail>\S.*))?$"
    ))
});
static IN_TIME: LazyLock<Regex> = LazyLock::new(|| re(&format!(r" ?IN TIME :({CLOCK6})")));

static ONE_LINE_OOOI: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"(?s)^(?P<event>OUT|OFF|ONN|INN)0[12](?P<flight>[A-Z0-9]{1,10})/(?P<fday>0[1-9]|[12][0-9]|3[01])(?P<day>0[1-9]|[12][0-9]|3[01])(?P<rtime>[0-9]{4})(?P<origin>[A-Z0-9]{4})(?P<destination>[A-Z0-9]{4}) ?(?P<time>[0-9]{6})(?P<rest>.*)$",
    )
});
static STATION_OOOI: LazyLock<Regex> = LazyLock::new(|| {
    re(&format!(
        r"(?s)^(?P<event>OUT|OFF|ONN|INN)01A(?P<day>0[1-9]|[12][0-9]|3[01])(?P<rtime>{CLOCK6})(?P<flight>[0-9]{{4}})(?P<station>[A-Z]{{4}})(?P<time>{CLOCK4})(?P<rest>.*)$"
    ))
});
static KLM_HEADER: LazyLock<Regex> = LazyLock::new(|| {
    re(&format!(
        r"(?s)^(?P<code>ETA|RST)(?P<n>[0-9]{{2}})A(?P<day>0[1-9]|[12][0-9]|3[01])(?P<rtime>{CLOCK6})(?P<flight>[A-Z]{{3}}[0-9]{{1,4}}[A-Z]{{0,2}}) (?P<origin>[A-Z]{{4}})(?P<destination>[A-Z]{{4}})(?P<rest>.*)$"
    ))
});
static KLM_ETA_TAIL: LazyLock<Regex> = LazyLock::new(|| {
    re(&format!(
        r"(?s)^(?:0[1-9]|[12][0-9]|3[01])(?P<eta>{CLOCK4})(?P<rest>.*)$"
    ))
});
static FINNAIR: LazyLock<Regex> = LazyLock::new(|| {
    re(&format!(
        r"(?s)^/(?P<flight>[A-Z0-9]{{3,7}})/(?P<event>OUT|OFF|ONN|INN|ETA)0[0-9]/(?P<day>0[1-9]|[12][0-9]|3[01])(?P<month>0[1-9]|1[0-2])(?P<year>[0-9]{{2}})/(?P<origin>[A-Z]{{4}})/(?P<destination>[A-Z]{{4}}) ?/(?P<station>[A-Z]{{4}})?/(?P<code>[A-Z0-9]{{4}}) (?P<time>{CLOCK4})/(?P<rest>.*)$"
    ))
});
static CLOCK52: LazyLock<Regex> = LazyLock::new(|| {
    re(&format!(
        r"^([0-9]{{2}})(0[1-9]|1[0-2])(0[1-9]|[12][0-9]|3[01])([1-7])({CLOCK6})\s*$"
    ))
});
static PSO: LazyLock<Regex> = LazyLock::new(|| {
    re(&format!(
        r"(?s)^PSO[0-9]{{2}},(0[1-9]|[12][0-9]|3[01])({CLOCK4}),MESSAGE,\s*(.*?)\s*$"
    ))
});
static AC_STATUS: LazyLock<Regex> = LazyLock::new(|| {
    re(&format!(
        r"(?s)^(?P<header>C3\S{{4}}) 1(?P<code>OS[A-Z]FL) (?P<flight>[A-Z]{{2}}[0-9]{{4}})/(?:0[1-9]|[12][0-9]|3[01])/(?P<day>0[1-9]|[12][0-9]|3[01]) (?P<origin>[A-Z]{{3}}) (?P<destination>[A-Z]{{3}}) (?P<number>[0-9]{{3}}) (?P<time>{CLOCK4})Z ?(?P<rest>.*)$"
    ))
});
static AC_APU_OFF: LazyLock<Regex> = LazyLock::new(|| {
    re(&format!(
        r"(?s)^(?P<header>C3\S{{4}}) 1APUOF (?P<number>[0-9]{{3}}) (?P<time>{CLOCK4})Z ?(?P<rest>.*)$"
    ))
});

fn s(c: &Captures, name: &str) -> Option<String> {
    c.name(name).map(|m| m.as_str().to_string())
}

fn event_of(code: &str) -> &'static str {
    match code {
        "OUT" => "out",
        "OFF" => "off",
        "ONN" => "on",
        "INN" => "in",
        _ => "eta",
    }
}

fn oooi_description(event: &str) -> &'static str {
    match event {
        "out" => "Out of Gate Report",
        "off" => "Takeoff Report",
        "on" => "Landing Report",
        "in" => "In Gate Report",
        _ => "ETA Report",
    }
}

fn days_in_month(y: i32, m: u32) -> u32 {
    match m {
        4 | 6 | 9 | 11 => 30,
        2 if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 => 29,
        2 => 28,
        _ => 31,
    }
}

/// Day of the week, 1 Monday ... 7 Sunday (Sakamoto).
fn weekday(y: i32, m: u32, d: u32) -> u32 {
    const T: [i32; 12] = [0, 3, 2, 5, 0, 3, 5, 1, 4, 6, 2, 4];
    let y = if m < 3 { y - 1 } else { y };
    let w = (y + y / 4 - y / 100 + y / 400 + T[(m - 1) as usize] + d as i32) % 7;
    if w == 0 {
        7
    } else {
        w as u32
    }
}

/// Decode a short-label report; `None` when the text is not one of them.
pub fn parse(label: &str, text: &str) -> Option<ShortOps> {
    match label {
        "10" => klm(text, "ETA"),
        "20" => klm(text, "RST"),
        "11" | "12" | "13" | "14" => finnair(text).or_else(|| oooi(text)),
        "23" => oooi(text),
        "24" => oooi(text).or_else(|| delta(label, text)),
        "2D" => finnair(text),
        "2F" => (text.trim() == "PACEPOSREQ").then(|| ShortOps {
            kind: "position_request",
            description: "Position Request",
            ..ShortOps::default()
        }),
        "44" => pso(text).or_else(|| delta(label, text)),
        "4R" => air_canada(text),
        "52" => clock(text),
        "30" | "32" | "39" | "4J" | "4T" => delta(label, text),
        _ => None,
    }
}

fn delta(label: &str, text: &str) -> Option<ShortOps> {
    let c = DELTA_HEADER.captures(text)?;
    if &c["label"] != label {
        return None;
    }
    let rest = c["rest"].trim();
    let mut r = ShortOps {
        kind: "delta_header",
        description: "Flight Report",
        ..ShortOps::default()
    };
    let mut body_flight = None;
    let mut extra: Vec<String> = Vec::new();
    if label == "4J" {
        if let Some(d) = REPUBLIC_DOOR.captures(rest) {
            r.door = s(&d, "door");
            r.door_state = s(&d, "state");
            r.time = s(&d, "time");
        } else {
            let d = DELTA_DOOR.captures(rest)?;
            r.door = s(&d, "door");
            r.door_state = Some(if &d["state"] == "O" { "OPEN" } else { "CLSD" }.to_string());
            r.time = s(&d, "time");
            body_flight = s(&d, "flight");
            extra.push(d["kind"].to_string());
            if let Some(t) = d.name("tail") {
                extra.push(t.as_str().trim().to_string());
            }
        }
        r.event = Some("door");
        r.description = "Door Event";
    }
    let day = c["day"].trim();
    if !day.is_empty() {
        r.day = day.parse().ok();
    }
    r.departure = s(&c, "origin");
    r.arrival = s(&c, "destination");
    // An all-zero /FN is no flight: fall back to the door body's flight.
    let real = |f: &String| !f.bytes().all(|b| b == b'0');
    r.flight = s(&c, "flight")
        .filter(real)
        .or(body_flight.filter(real))
        .map(|f| f.trim_start_matches('0').to_string());
    // The hour and the digit after the airports are not understood.
    r.unknown(&c["hour"]);
    r.unknown(&c["n"]);
    if r.event.is_some() {
        for e in &extra {
            r.unknown(e);
        }
        return Some(r);
    }
    if label == "4T" {
        if let Some(m) = IN_TIME.captures(rest) {
            r.event = Some("in");
            r.description = "In Gate Report";
            r.time = Some(m[1].to_string());
            let left = rest.replacen(&m[0], "", 1);
            let left = left.split_whitespace().collect::<Vec<_>>().join(" ");
            if !left.is_empty() {
                r.unknown(&left);
            }
            return Some(r);
        }
    }
    if label == "30" && !rest.is_empty() {
        r.description = "Free Text";
        r.text = Some(rest.to_string());
    } else if !rest.is_empty() {
        r.unknown(rest);
    }
    Some(r)
}

fn oooi(text: &str) -> Option<ShortOps> {
    if let Some(c) = ONE_LINE_OOOI.captures(text) {
        let time = &c["time"];
        let rtime = &c["rtime"];
        if !IS_CLOCK6.is_match(time) || !IS_CLOCK4.is_match(rtime) {
            return None;
        }
        let event = event_of(&c["event"]);
        let mut r = ShortOps {
            kind: "oooi",
            description: oooi_description(event),
            event: Some(event),
            time: Some(time.to_string()),
            flight: s(&c, "flight"),
            departure: s(&c, "origin"),
            arrival: s(&c, "destination"),
            day: c["day"].parse().ok(),
            ..ShortOps::default()
        };
        let rest = c["rest"].trim();
        if !rest.is_empty() {
            r.unknown(rest);
        }
        return Some(r);
    }
    let c = STATION_OOOI.captures(text)?;
    let event = event_of(&c["event"]);
    let mut r = ShortOps {
        kind: "oooi",
        description: oooi_description(event),
        event: Some(event),
        time: s(&c, "time"),
        flight: s(&c, "flight"),
        day: c["day"].parse().ok(),
        ..ShortOps::default()
    };
    if matches!(event, "out" | "off") {
        r.departure = s(&c, "station");
    } else {
        r.arrival = s(&c, "station");
    }
    let rest = c["rest"].trim();
    if !rest.is_empty() {
        r.unknown(rest);
    }
    Some(r)
}

fn klm(text: &str, code: &str) -> Option<ShortOps> {
    let c = KLM_HEADER.captures(text)?;
    if &c["code"] != code {
        return None;
    }
    let mut r = ShortOps {
        flight: s(&c, "flight"),
        departure: s(&c, "origin"),
        arrival: s(&c, "destination"),
        day: c["day"].parse().ok(),
        ..ShortOps::default()
    };
    r.unknown(&c["n"]);
    let mut rest = c["rest"].to_string();
    if code == "ETA" {
        let t = KLM_ETA_TAIL.captures(&rest)?;
        r.kind = "eta";
        r.description = "ETA Report";
        r.event = Some("eta");
        r.time = s(&t, "eta");
        rest = t["rest"].to_string();
    } else {
        r.kind = "rst";
        r.description = "RST Report";
    }
    if !rest.trim().is_empty() {
        r.unknown(rest.trim());
    }
    Some(r)
}

fn finnair(text: &str) -> Option<ShortOps> {
    let c = FINNAIR.captures(text)?;
    let year = 2000 + c["year"].parse::<i32>().ok()?;
    let month: u32 = c["month"].parse().ok()?;
    let day: u32 = c["day"].parse().ok()?;
    if day > days_in_month(year, month) {
        return None;
    }
    let event = event_of(&c["event"]);
    let mut r = ShortOps {
        kind: "finnair",
        description: oooi_description(event),
        event: Some(event),
        time: s(&c, "time"),
        departure: s(&c, "origin"),
        arrival: s(&c, "destination"),
        day: Some(day),
        date: Some(format!("{year:04}-{month:02}-{day:02}")),
        ..ShortOps::default()
    };
    let flight = c["flight"].to_string();
    if flight.starts_with("FIN") {
        r.callsign = Some(flight);
    } else {
        r.flight = Some(flight);
    }
    if let Some(st) = c.name("station") {
        if st.as_str() != &c["destination"] {
            r.unknown(st.as_str());
        }
    }
    r.unknown(&c["code"]);
    let rest = c["rest"].trim();
    if !rest.replace('/', "").is_empty() {
        r.unknown(rest);
    }
    Some(r)
}

fn clock(text: &str) -> Option<ShortOps> {
    let c = CLOCK52.captures(text)?;
    let year = 2000 + c[1].parse::<i32>().ok()?;
    let month: u32 = c[2].parse().ok()?;
    let day: u32 = c[3].parse().ok()?;
    if day > days_in_month(year, month) || weekday(year, month, day) != c[4].parse::<u32>().ok()? {
        return None;
    }
    Some(ShortOps {
        kind: "clock",
        description: "Ground UTC Clock",
        event: Some("clock"),
        time: Some(c[5].to_string()),
        day: Some(day),
        date: Some(format!("{year:04}-{month:02}-{day:02}")),
        ..ShortOps::default()
    })
}

fn pso(text: &str) -> Option<ShortOps> {
    let c = PSO.captures(text)?;
    Some(ShortOps {
        kind: "ground_message",
        description: "Ground Message",
        time: Some(c[2].to_string()),
        day: c[1].parse().ok(),
        text: Some(c[3].to_string()).filter(|t| !t.is_empty()),
        ..ShortOps::default()
    })
}

fn air_canada(text: &str) -> Option<ShortOps> {
    if let Some(c) = AC_STATUS.captures(text) {
        let mut r = ShortOps {
            kind: "air_canada_status",
            description: "Status Report",
            time: s(&c, "time"),
            flight: s(&c, "flight"),
            departure: s(&c, "origin"),
            arrival: s(&c, "destination"),
            day: c["day"].parse().ok(),
            ..ShortOps::default()
        };
        r.unknown(&format!("{} 1{}", &c["header"], &c["code"]));
        r.unknown(&c["number"]);
        if !c["rest"].trim().is_empty() {
            r.unknown(c["rest"].trim());
        }
        return Some(r);
    }
    let c = AC_APU_OFF.captures(text)?;
    let mut r = ShortOps {
        kind: "apu_off",
        description: "APU Off Report",
        event: Some("apu_off"),
        time: s(&c, "time"),
        ..ShortOps::default()
    };
    r.unknown(&c["header"]);
    r.unknown(&c["number"]);
    if !c["rest"].trim().is_empty() {
        r.unknown(c["rest"].trim());
    }
    Some(r)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn weekday_matches_known_dates() {
        assert_eq!(weekday(2026, 12, 8), 2);
        assert_eq!(weekday(2026, 12, 13), 7);
        assert_eq!(weekday(2024, 2, 29), 4);
    }

    #[test]
    fn delta_header_needs_its_label() {
        assert!(parse("24", "070539 KATL EDDF8 /FN 0028").is_none());
    }

    #[test]
    fn unknown_door_body_is_not_decoded() {
        assert!(parse("4J", "08054J KLGA KDSM7 /FN 4410 SOMETHING ELSE").is_none());
    }

    #[test]
    fn clock_with_wrong_weekday_is_not_decoded() {
        assert!(parse("52", "2612083055931").is_none());
    }
}
