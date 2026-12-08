//! Standard Airbus A318-A321 DMU reports (AIDS reports <01>-<19>): the C0,
//! C1 and CE lines every report shares, and the body lines of the engine,
//! APU, load and ECS reports, read with their layouts.
//!
//! ```text
//! A320,303671,1,1,TB000000/REP004,01,01,1/CCC-FAAA,NOV30,212631,CYYZ,CYUL,1007/
//! C0SC055048550006                         maker, engine letter, software
//! C105,82402,4000,51,0010,0,0100,50,X      phase, counter, trigger, packs, bleeds
//! CE0055,01522,161,249,6504,323,C32055     TAT, altitude, CAS, Mach, weight, CG, DMU software
//! EC573195,27800,02521,09188,23            body lines: a two-character id, then values
//! S10848,0848,0945,7070,3453,3285,0902
//! ```
//!
//! The layouts, field table and trigger codes are data shared with
//! acars-decoder-typescript (`lib/utils/airbus_dmu_layouts.ts`,
//! `airbus_dmu.ts`, `airbus_dmu_triggers.ts`) and microservice-event-digger
//! (`pkg/maintenance`): `airbus_dmu_layouts.json` is written by that
//! decoder's `scripts/gen_airbus_dmu_shared.ts`, and all three test
//! `tests/fixtures/airbus-dmu-fixtures.json`. Change them together.
//!
//! A body line is read only when it has as many values as its layout has
//! fields; engine reports lay out their engine lines by engine type (the
//! first letter of the DMU software id: C CFM56, I IAE V2500). Engine and
//! APU reports from A320neo engines (W, F) are not read; load and ECS
//! reports are read on every engine type. The last line of a cut report
//! (one that does not end with `/` or `:`) is not read.

use std::collections::HashMap;
use std::sync::{LazyLock, OnceLock};

use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::maintenance::{MaintenanceReport, Parameter};

macro_rules! re {
    ($name:ident, $pat:expr) => {
        static $name: LazyLock<Regex> = LazyLock::new(|| Regex::new($pat).unwrap());
    };
}

#[derive(Deserialize)]
struct FieldDef {
    label: String,
    kind: Option<String>,
    decimals: Option<i32>,
    unit: Option<String>,
    mass: Option<String>,
    cabin: Option<bool>,
}

#[derive(Deserialize)]
struct ReportDef {
    title: String,
    engine: bool,
    #[serde(rename = "allEngines")]
    all_engines: Option<bool>,
    lines: Vec<(String, String)>,
    cfm: Option<Vec<(String, String)>>,
}

#[derive(Deserialize)]
struct Layouts {
    fields: HashMap<String, FieldDef>,
    reports: HashMap<String, ReportDef>,
    phases: HashMap<String, String>,
    engines: HashMap<String, String>,
    vendors: HashMap<String, String>,
    common_triggers: HashMap<String, String>,
    report_triggers: HashMap<String, HashMap<String, String>>,
    tentative_triggers: HashMap<String, HashMap<String, String>>,
}

fn layouts() -> &'static Layouts {
    static L: OnceLock<Layouts> = OnceLock::new();
    L.get_or_init(|| serde_json::from_str(include_str!("airbus_dmu_layouts.json")).unwrap())
}

/// What the shared lines of a standard A318-A321 report say.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct DmuReport {
    /// Flight phase code (C1 field 1: `05`; `51` is phase 5.1), when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub phase: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub phase_name: Option<String>,
    /// Report counter, which steps by one per report, and the number of the
    /// report sent before this one (C1 field 2).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub counter: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous_report: Option<String>,
    /// Why the report was taken (C1 field 3) and what that code means.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trigger: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trigger_meaning: Option<String>,
    /// Total air temperature, C.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tat: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub altitude_ft: Option<i64>,
    /// Calibrated airspeed, knots.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cas: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mach: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gross_weight: Option<i64>,
    /// `kg` or `lb`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gross_weight_unit: Option<String>,
    /// Centre of gravity, % MAC.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cg: Option<f64>,
    /// DMU software id (`C32055`); its first letter names the engine maker.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dmu_software: Option<String>,
    /// Engine type (`CFM56`, `IAE V2500`, `Pratt & Whitney PW1100G`, `CFM LEAP-1A`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub engine: Option<String>,
    /// Maker of the data management unit (C0 line).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vendor: Option<String>,
}

/// Title of a standard report number (two digits), as `Engine Take-Off Report`.
pub fn report_title(report: &str) -> Option<&'static str> {
    layouts().reports.get(report).map(|r| r.title.as_str())
}

/// What a trigger code means in report `report` (two digits; `None` for an
/// airline's own report, whose codes only the common ones name).
pub fn trigger_meaning(code: &str, report: Option<&str>) -> Option<String> {
    let l = layouts();
    if let Some(table) = report.and_then(|r| l.report_triggers.get(r)) {
        if let Some(m) = table.get(code) {
            return Some(m.clone());
        }
        // `600X` covers a programmed series 6001-6009.
        if code.len() == 4
            && code.is_char_boundary(3)
            && matches!(code.as_bytes()[3], b'1'..=b'9')
            && code[..3].bytes().all(|b| b.is_ascii_digit())
        {
            if let Some(m) = table.get(&format!("{}X", &code[..3])) {
                return Some(m.clone());
            }
        }
    }
    if let Some(m) = l.common_triggers.get(code) {
        return Some(m.clone());
    }
    // the 3xxx block is left to the airline's own start logics
    if code.len() == 4 && code.starts_with('3') && code.bytes().all(|b| b.is_ascii_digit()) {
        return l.common_triggers.get("3000").cloned();
    }
    report
        .and_then(|r| l.tentative_triggers.get(r))
        .and_then(|t| t.get(code))
        .map(|m| format!("{m} (tentative)"))
}

re!(
    C1,
    r"^C1([0-9X]{2}),([0-9A-Z]{5}),([0-9]{4}),([-0-9X]{2}),([-0-9X]{4}),([-0-9X]),([-0-9X]{4}),([-0-9X]{2}),([-0-9X])$"
);
re!(
    CE,
    r"^CE([-N0-9X]{4}),([-N0-9X]{5}),([-0-9X]{3}),([-0-9X]{3}),([-0-9X]{4}),([-0-9X]{3}),([A-Z0-9]{6})$"
);
re!(C0, r"^C0([A-Z])([A-Z])([A-Z0-9]{12})$");
re!(BODY_LINE, r"^[A-Z0-9]{2}[-N0-9X_,]");
re!(VALUE, r"^([N-])?([0-9]+)$");

/// A signed number (`N` or `-` before the digits is negative).
fn signed(v: &str) -> Option<i64> {
    let (neg, digits) = match v.as_bytes().first()? {
        b'N' | b'-' => (true, &v[1..]),
        _ => (false, v),
    };
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let n: i64 = digits.parse().ok()?;
    Some(if neg { -n } else { n })
}

/// The gross weight unit, from the value: hundreds of pounds (500-2600) or
/// tens of kilograms (3000-11000); for an A318-A321 the ranges do not overlap.
fn mass_unit(gross_weight: &str) -> Option<&'static str> {
    if gross_weight.len() != 4 || !gross_weight.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    match gross_weight.parse::<u32>().ok()? {
        500..=2600 => Some("lb"),
        3000..=11000 => Some("kg"),
        _ => None,
    }
}

fn read_c1(d: &mut DmuReport, line: &str, report: Option<&str>) -> bool {
    let Some(m) = C1.captures(line) else {
        return false;
    };
    if let Some(name) = layouts().phases.get(&m[1]) {
        d.phase = Some(m[1].to_string());
        d.phase_name = Some(name.clone());
    }
    let c = &m[2];
    if c != "00000" && c.bytes().all(|b| b.is_ascii_digit()) {
        d.counter = c[..3].parse().ok();
        d.previous_report = Some(c[3..].to_string());
    }
    d.trigger = Some(m[3].to_string());
    d.trigger_meaning = trigger_meaning(&m[3], report);
    true
}

fn read_ce(d: &mut DmuReport, line: &str) -> bool {
    let Some(m) = CE.captures(line) else {
        return false;
    };
    d.tat = signed(&m[1]).map(|v| v as f64 / 10.0);
    d.altitude_ft = signed(&m[2]);
    d.cas = signed(&m[3]);
    d.mach = signed(&m[4]).map(|v| v as f64 / 1000.0);
    if let Some(unit) = mass_unit(&m[5]) {
        let v: i64 = m[5].parse().unwrap_or(0);
        d.gross_weight = Some(v * if unit == "lb" { 100 } else { 10 });
        d.gross_weight_unit = Some(unit.to_string());
    }
    d.cg = signed(&m[6]).map(|v| v as f64 / 10.0);
    if !m[7].bytes().all(|b| b == b'X') {
        d.dmu_software = Some(m[7].to_string());
        d.engine = layouts().engines.get(&m[7][..1]).cloned();
    }
    true
}

fn read_c0(d: &mut DmuReport, line: &str) -> bool {
    let Some(m) = C0.captures(line) else {
        return false;
    };
    let l = layouts();
    let (Some(vendor), Some(engine)) = (l.vendors.get(&m[1]), l.engines.get(&m[2])) else {
        return false;
    };
    d.vendor = Some(vendor.clone());
    if d.engine.is_none() {
        d.engine = Some(engine.clone());
    }
    true
}

/// The unit's settings from the REP block's unit code: 1 kg and C, 2 lb and
/// C, 3 kg and F, 4 lb and F.
fn rep_units(code: Option<&str>) -> (Option<&'static str>, Option<char>) {
    match code {
        Some("1") => (Some("kg"), Some('C')),
        Some("2") => (Some("lb"), Some('C')),
        Some("3") => (Some("kg"), Some('F')),
        Some("4") => (Some("lb"), Some('F')),
        _ => (None, None),
    }
}

/// Reads the shared lines and, for a standard report on an A318-A321
/// without a printed title, the body lines of `body` (the text after the
/// REP block) into `r`. `rep` is the report number as sent (`004`),
/// `unit_code` the REP block's fourth field, and `cut` says the message
/// does not end with `/` or `:`.
pub(crate) fn read(
    r: &mut MaintenanceReport,
    body: &str,
    rep: Option<&str>,
    unit_code: Option<&str>,
    cut: bool,
    read_body: bool,
) {
    // Reports every operator's unit sends: <01>-<19>, and <20>, <22>, <26>,
    // <27> of newer units; other numbers are the airline's own.
    let standard = rep.filter(|n| {
        n.len() == 3
            && n.starts_with('0')
            && (matches!(n.as_bytes()[1], b'0' | b'1')
                || matches!(&n[1..], "20" | "22" | "26" | "27"))
            && n[1..].bytes().all(|b| b.is_ascii_digit())
    });
    let standard = standard.map(|n| &n[1..]);
    let parts: Vec<&str> = body.split('/').collect();
    let mut d = DmuReport::default();
    let mut seen = false;
    let ce = parts.iter().position(|p| read_ce(&mut d, p.trim()));
    seen |= ce.is_some();
    let mut lines: Vec<(usize, &str)> = Vec::new();
    for (n, part) in parts.iter().enumerate() {
        if Some(n) == ce {
            continue;
        }
        let line = part.trim();
        if read_c1(&mut d, line, standard) || read_c0(&mut d, line) {
            seen = true;
            continue;
        }
        // The CC flight line is read by the report header.
        if !part.starts_with("CC") && BODY_LINE.is_match(part) {
            lines.push((n, part));
        }
    }
    if let Some(rep) = standard.filter(|_| read_body) {
        // Engine type from the DMU software id; without a CE line only the
        // reports read on every engine type are read.
        let engine = d.dmu_software.as_deref().map_or("", |s| &s[..1]);
        let (mut mass, cabin) = rep_units(unit_code);
        if let Some(u) = d.gross_weight_unit.as_deref() {
            mass = Some(if u == "lb" { "lb" } else { "kg" });
        }
        // the last line is only cut when it is the message's last part
        let last_cut = cut && lines.last().is_some_and(|(n, _)| *n == parts.len() - 1);
        let count = lines.len() - usize::from(last_cut);
        for (_, line) in &lines[..count] {
            read_line(r, rep, engine, line, mass, cabin);
        }
    }
    if seen {
        r.dmu = Some(d);
    }
}

fn read_line(
    r: &mut MaintenanceReport,
    report: &str,
    engine: &str,
    line: &str,
    mass: Option<&str>,
    cabin: Option<char>,
) {
    let l = layouts();
    let Some(def) = l.reports.get(report) else {
        return;
    };
    if !def.all_engines.unwrap_or(false) && engine != "C" && engine != "I" {
        return;
    }
    let code = &line[..2];
    let mut values: Vec<&str> = line[2..].split(',').collect();
    // a line may end with a comma before the next `/`
    if values.len() > 1 && values.last() == Some(&"") {
        values.pop();
    }
    let matching = |defs: &'static [(String, String)]| -> Vec<&'static str> {
        defs.iter()
            .filter(|(ids, _)| ids.split(' ').any(|id| id == code))
            .map(|(_, fields)| fields.as_str())
            .collect()
    };
    let mut candidates = matching(&def.lines);
    if def.engine && engine == "C" {
        let own = matching(def.cfm.as_deref().unwrap_or(&[]));
        // An engine line the CFM56 layouts do not list is not read with the IAE one.
        let shared = matches!(
            code.as_bytes(),
            [b'X', b'0'..=b'9'] | [b'0'..=b'9', b'X'] | [b'C', b'0'..=b'9']
        ) || code == "CN";
        if !own.is_empty() || !shared {
            candidates = own;
        }
    }
    let Some(fields) = candidates
        .into_iter()
        .map(|f| f.split(' ').collect::<Vec<_>>())
        .find(|f| f.len() == values.len())
    else {
        return;
    };
    for (key, raw) in fields.iter().zip(values.iter()) {
        read_value(r, code, key, raw.trim(), mass, cabin);
    }
}

fn read_value(
    r: &mut MaintenanceReport,
    line: &str,
    key: &str,
    raw: &str,
    mass: Option<&str>,
    cabin: Option<char>,
) {
    // all X, dashes or underscores: not available
    if raw.is_empty() || raw.bytes().all(|b| matches!(b, b'-' | b'X' | b'_')) {
        return;
    }
    let tentative = key.ends_with('?');
    let id = key.trim_end_matches('?');
    let Some(field) = layouts().fields.get(id) else {
        return;
    };
    if field.kind.is_some() {
        return;
    }
    let Some(m) = VALUE.captures(raw) else {
        return;
    };
    let Ok(digits) = m[2].parse::<f64>() else {
        return;
    };
    let n = if m.get(1).is_some() { -digits } else { digits } + 0.0;
    let value = n / 10f64.powi(field.decimals.unwrap_or(0));
    let (value, unit) = match (field.cabin, field.mass.as_deref()) {
        // Fahrenheit cabin temperatures come in tenths from some units and whole degrees from others
        (Some(true), _) => match cabin {
            Some('C') => (value, Some("C".to_string())),
            _ => return,
        },
        // kg/h as sent; a unit set to pounds sends lb/h divided by 10
        (_, Some("fuel")) => match mass {
            Some("kg") => (value, Some("kg/h".to_string())),
            Some("lb") => (value * 10.0, Some("lb/h".to_string())),
            _ => return,
        },
        // the scale of pack and bleed flow from a unit set to pounds is not settled
        (_, Some("flow")) => match mass {
            Some("kg") => (value, field.unit.clone()),
            _ => return,
        },
        (_, Some("weight")) => {
            let Some(own) = mass_unit(&m[2]).filter(|_| m.get(1).is_none()) else {
                return;
            };
            (
                n * if own == "lb" { 100.0 } else { 10.0 },
                Some(own.to_string()),
            )
        }
        _ => (value, field.unit.clone()),
    };
    // `_2` and later keys name the same field in another report
    let code = match id.rfind('_') {
        Some(i) if id[i + 1..].bytes().all(|b| b.is_ascii_digit()) && i + 1 < id.len() => &id[..i],
        _ => id,
    };
    r.parameters.push(Parameter {
        name: field.label.clone(),
        value,
        unit,
        code: Some(code.to_string()),
        line: Some(line.to_string()),
        tentative: tentative.then_some(true),
    });
}
