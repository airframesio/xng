//! Weather requests: label `5U` and the label `32`/`17` CSV header.
//!
//! Port of acars-decoder-typescript `Label_5U_WXRQ` and the weather request
//! branch of `Label_32_CSV_POS`. Layouts seen:
//!
//!   - `EGSH EHAM EDDH EDDC-SA`: stations, then the report kind.
//!   - `SA/ESGG EKCH ESKN ESGJ`: report kind, then stations.
//!   - `01 WXRQ   1015/30 KTTN/KPIE .N827NV\r\n/TYP 1/STA KPIE/STA     /STA`:
//!     flight/day, route, tail, request type and stations.
//!   - label 32/17 `P,E,2026-12-01 00:00:02,6740,METAR,KPSC,`: UTC time,
//!     fuel on board, kind (METAR, TAF, WINDS) and station.
//!
//! Report kinds are kept as sent (SA is METAR, FT/FC TAF).

use regex::Regex;
use serde::Serialize;
use std::sync::LazyLock;

/// A weather report request from the aircraft.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct WeatherRequest {
    /// Report kind as sent (`SA`, `FT`, `METAR`, `TAF`, `WINDS`, `TYP 1`).
    pub kind: String,
    /// Stations asked for (may be empty).
    pub stations: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub flight: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub day: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub departure: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub arrival: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tail: Option<String>,
}

static WXRQ: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^0?1 WXRQ\s+([A-Z0-9]{1,6})/(\d{2}) ([A-Z]{4})/([A-Z]{4}) \.([A-Z0-9-]{2,8})\s*\r?\n/TYP (\d)((?:/STA[ A-Z0-9]*)*)$").unwrap()
});
static TRAILING: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^((?:[A-Z]{3,4}\s+)*[A-Z]{3,4})-([A-Z]{2})$").unwrap());
static LEADING: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^([A-Z]{2})/([A-Z]{3,4}(?:\s+[A-Z]{3,4})*)$").unwrap());
static CSV: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^P,[A-Z],(?:\d{4}-\d{2}-\d{2}|\d{2}[A-Z]{3}\d{2}) \d{2}:\d{2}:\d{2},\d*,(METAR|TAF|WINDS),([A-Z0-9]*)\s*,").unwrap()
});

/// Report kinds seen in a day of production messages (2026-12-01); others
/// stay undecoded until they are understood.
const KINDS: &[&str] = &["SA", "SP", "FT", "FC", "FS", "AT"];

fn words(s: &str) -> Vec<String> {
    s.split_whitespace().map(str::to_owned).collect()
}

/// Parse a weather request for `label`; `None` when the text is not one.
pub fn parse(label: &str, text: &str) -> Option<WeatherRequest> {
    let text = text.trim();
    match label {
        "5U" => {
            if let Some(c) = WXRQ
                .captures(text)
                .filter(|c| (1..=31).contains(&c[2].parse::<u8>().unwrap_or(0)))
            {
                return Some(WeatherRequest {
                    kind: format!("TYP {}", &c[6]),
                    stations: c[7]
                        .split("/STA")
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                        .collect(),
                    flight: Some(c[1].to_owned()),
                    day: c[2].parse().ok(),
                    departure: Some(c[3].to_owned()),
                    arrival: Some(c[4].to_owned()),
                    tail: Some(c[5].to_owned()),
                });
            }
            if let Some(c) = TRAILING.captures(text).filter(|c| KINDS.contains(&&c[2])) {
                return Some(WeatherRequest {
                    kind: c[2].to_owned(),
                    stations: words(&c[1]),
                    ..Default::default()
                });
            }
            let c = LEADING.captures(text).filter(|c| KINDS.contains(&&c[1]))?;
            Some(WeatherRequest {
                kind: c[1].to_owned(),
                stations: words(&c[2]),
                ..Default::default()
            })
        }
        "17" | "32" => {
            let c = CSV.captures(text)?;
            Some(WeatherRequest {
                kind: c[1].to_owned(),
                stations: words(&c[2]),
                ..Default::default()
            })
        }
        _ => None,
    }
}

impl WeatherRequest {
    pub fn summary(&self) -> String {
        format!("WXRQ {} {}", self.kind, self.stations.join(" "))
            .trim_end()
            .to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wxrq_form() {
        let r = parse(
            "5U",
            "  01 WXRQ   1015/30 KTTN/KPIE .N827NV\r\n/TYP 1/STA KPIE/STA     /STA     ",
        )
        .unwrap();
        assert_eq!(r.kind, "TYP 1");
        assert_eq!(r.stations, vec!["KPIE"]);
        assert_eq!(r.flight.as_deref(), Some("1015"));
        assert_eq!(r.day, Some(30));
        assert_eq!(r.departure.as_deref(), Some("KTTN"));
        assert_eq!(r.arrival.as_deref(), Some("KPIE"));
        assert_eq!(r.tail.as_deref(), Some("N827NV"));

        let r = parse(
            "5U",
            "  01 WXRQ   0918/30 OTHH/VOBL .VT-NTA\r\n/TYP 1/STA OOMS/STA VOGA/STA VOKN/STA VAHS",
        )
        .unwrap();
        assert_eq!(r.stations, vec!["OOMS", "VOGA", "VOKN", "VAHS"]);
        assert_eq!(r.tail.as_deref(), Some("VT-NTA"));
    }

    #[test]
    fn station_lists() {
        let r = parse("5U", "EGSH EHAM EDDH EDDC-SA").unwrap();
        assert_eq!((r.kind.as_str(), r.stations.len()), ("SA", 4));
        let r = parse("5U", " SRQ  PBT-SA").unwrap();
        assert_eq!(r.stations, vec!["SRQ", "PBT"]);
        let r = parse("5U", "SA/ESGG EKCH ESKN ESGJ").unwrap();
        assert_eq!(r.kind, "SA");
        assert_eq!(r.stations, vec!["ESGG", "EKCH", "ESKN", "ESGJ"]);
        assert!(parse("5U", "OS KCLT /FTM").is_none());
        assert!(parse("5U", "XX/KJFK").is_none());
        assert!(parse("5U", "KJFK KLGA-ZZ").is_none());
        assert!(parse(
            "5U",
            "  01 WXRQ   1015/99 KTTN/KPIE .N827NV\r\n/TYP 1/STA KPIE"
        )
        .is_none());
    }

    #[test]
    fn csv_header() {
        let r = parse("32", "P,E,2026-12-01 00:00:02,6740,METAR,KPSC,").unwrap();
        assert_eq!(
            (r.kind.as_str(), r.stations.clone()),
            ("METAR", vec!["KPSC".to_owned()])
        );
        let r = parse("17", "P,E,2026-12-01 15:09:00,9310,WINDS,,").unwrap();
        assert_eq!(r.kind, "WINDS");
        assert!(r.stations.is_empty());
        assert!(parse("32", "P,E,2026-11-30 16:07:42,9650,74815,N 39.295 W 120.526,33998,268,140,-52,363,424,731,1722,").is_none());
    }
}
