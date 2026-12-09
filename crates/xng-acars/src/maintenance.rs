//! Maintenance and engine monitoring reports on H1.
//!
//! Port of acars-decoder-typescript `lib/utils/maintenance.ts` and the
//! `Label_H1_Maintenance` / `Label_H1_Airbus_ACMS` plugins; keep the rules in
//! step with it. Families:
//!
//! | Family | Example start |
//! |---|---|
//! | Bombardier CRJ MDC pages | `PAGE 00001` / `MDC REPORT: ENGINE TREND` |
//! | Boeing PLF present leg faults | `PLF 1 01DEC26 1151 QR A7-BIA QTR51F OTHH/EGPH ...` |
//! | Flight deck effect lists | `FDE1722401130ABZ` |
//! | Boeing APM snapshots | `B03A` / `APM     N47569          UAL1385 KIADKLAX011226070620,...` |
//! | ACMF snapshot files | `ACMF230_CRUISE_20261201102500S.CSV` |
//! | Boeing 747/777 ACMS | `ACM01ACM230FSG-STBE  BAW8DS  KLAXEGLL011226  46ER051803...` |
//! | GE engine reports | `/ILNGE7X.TOF005UA N120211UAL945    261201081716EDDFKORD...` |
//! | United HYD / PNM | `HYDN27246011226KDENCYVR...`, `PNM4G941N15751...KIAHKDFWCRS ...` |
//! | Delta 239 | `239N391DA108012 126 33350777 3371-11163329-16-44278 88...KLAXKMEM` |
//! | Airbus ACMS | `A320,016354,1,1,TB000000/REP021,00,00,4/CCN393FR,DEC01,...` |
//! | Wrapped A330 ACMS | `239025602001010156059` / `R39/A33039,1,1` / body |
//! | Southwest engine snapshots | `8X201,0240,B737-700,261130,WN2443,KSAN,KLAS,...` |
//! | Boeing 787 LRU configuration | `CFG422002 1 30NOV26 1535 CZ B-1167 CSN320 YPPH/ZGGG ...` |
//! | APU start reports | `APU START REPORT` / `472#APU#30-1123:59:52#...` |
//! | Slashed Airbus ACMS | `A01/A32001,1,1/CCN112US,NOV30,231533,KSAT,KPHX,2252/...` |
//! | 701 engine reports | `<701>IEG` / ` CC-BMETAM8165   ER 155301126231834KBOSSBGR...` |
//! | 747-8 CMC real-time pages | `/BLVBOCR.` / ` A RPT15 PG1  L-ELECTRICAL REAL` / ` B OE-LRI 30NOV26 2359 ...` |
//! | 717 fault lists | `/BLVBOCR.` / `ACARS FAULT LIST (CURRENT LIST) PG 1` |
//! | Engine reports (round 6) | `<202>JEG 8` / ` A7-BDCQTR60C TI 440081226042419HKJKHKJK...` |
//! | Boeing named ACMS | `SS0340F_716` / `A6-EGJ UAE707OMDBFSIA081226055902ER`, `AHM321AA_218PH-BVA KLM1TR ...`, `EB0083AA_9 2` |
//! | Alaska B07B, Southwest B43C second block | `B07B` / `4N954AK 2517 KFLLKSEADC081226055654`, `FAUTOAUTOCLOSED110001ON ON` |
//! | A220 CSV reports | `R715V0102,180302,, N3298J,5318410-07,...,KDCA,KBOS,05:59:06,2026:12:08,JBU2355 ,...` |
//! | Embraer MM | `MM0559121208ACB` |
//! | Air France fuel | `OP DATAFUEL` / `0558 36994 ...`, `OP FUELPROBES` |
//! | Emirates doors page | `<REP512B PRECESION PILOT REPORT - DOORS PAGE>` |
//! | Headerless MDC blocks (parameters, engine trend with `LEG:`, fault rows) | `R OB L/E TEMP             -0.5 C` ([`parse_mdc_continuation`]) |
//!
//! `#DFB`/`#CFB` sublabels repeated mid-text where blocks were joined are
//! removed first.
//!
//! Headers are read everywhere; MDC and PLF faults (with the ATA chapter),
//! MDC parameters and the APM values are read from the body.

use regex::Regex;
use serde::Serialize;
use std::sync::LazyLock;

/// One fault, flight deck effect or maintenance message.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Fault {
    /// `fde`, `message` (maintenance/service message) or `fault` (MDC).
    pub kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    /// Two-digit ATA chapter.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ata_chapter: Option<String>,
    /// ATA chapter-section (`32-51`) when the report names it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ata: Option<String>,
    /// System named by the report, else the ATA chapter name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub system: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lru: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub time: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub date: Option<String>,
    /// Systems that reported the fault (717 fault lists, Airbus `/ID`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub reported_by: Vec<String>,
    /// Airbus CFDS flight phase (1 power on, 2 engine start, 3 takeoff roll,
    /// 4 takeoff, 5 climb, 6 cruise, 7 descent, 8 approach, 9 landing roll,
    /// 10 engine shutdown).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub flight_phase: Option<u32>,
    /// Fault time, seconds since the epoch, when the record has a full date.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timestamp: Option<i64>,
}

/// A measured value (engine trend, system parameters, APM).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Parameter {
    pub name: String,
    pub value: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
    /// Field code and line of a standard Airbus A318-A321 report value
    /// (`EGT`, `S1`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<String>,
    /// Named from the matching field of the other engine type, or from a
    /// later line laid out like an earlier one, not from a published layout.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tentative: Option<bool>,
}

/// A decoded maintenance or engine monitoring report.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct MaintenanceReport {
    /// `airbus_acms`, `mdc`, `plf`, `fde`, `apm`, `acmf_snapshot`,
    /// `boeing_acms`, `ge_engine`, `ual_hydraulic`, `ual_pneumatic`,
    /// `delta_239`, `swa_engine`, `lru_config`, `apu_start`, `boeing_ahm`,
    /// `cruise_report`, `acms_snapshot`, `ei_command`, `engine_report`,
    /// `a220_acms`, `embraer_mm`, `fuel_report`, `door_report`, `airbus_pfr`.
    pub family: &'static str,
    /// Report id as sent (`REP019`, `ENGINE TREND`, `ACM230`, `TOF`); empty
    /// on later parts of an Airbus report, which carry no REP block.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub report: String,
    /// Serial of this copy of the report (Airbus `016940`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub serial: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub aircraft_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub phase: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub part: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parts: Option<u32>,
    /// Engine position (GE engine reports).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub engine: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub flight: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub departure: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub arrival: Option<String>,
    /// Report time, seconds since the epoch, when the date is complete.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timestamp: Option<i64>,
    /// Report time of day (`HH:MM:SS`) when only that is known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub time: Option<String>,
    /// Year of a report whose time of day is not sent (doors page).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub year: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub month: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub day: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latitude: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub longitude: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub altitude_ft: Option<i64>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub faults: Vec<Fault>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub parameters: Vec<Parameter>,
    /// APU run (Airbus APU usage and start reports).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub apu: Option<Apu>,
    /// The unit a configuration report (787 CFG) is about.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lru: Option<Lru>,
    /// MDC leg number (`LEG:05651`) of a headerless engine trend block.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub leg: Option<String>,
    /// ACMS software part (`BCG3C-L200-0004`, A380 `S0586S0785T900200101`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub software: Option<String>,
    /// Door open and close times (Emirates doors page).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub doors: Vec<DoorEvent>,
    /// Shared lines of a standard Airbus A318-A321 report (AIDS <01>-<19>):
    /// phase, trigger, air data, engine type.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dmu: Option<crate::airbus_dmu::DmuReport>,
}

/// One unit and its part numbers, from a Boeing 787 CFG report.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Lru {
    pub name: String,
    /// ATA reference of the unit as sent (`42-20-02`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ata: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hardware_part_number: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hardware_serial_number: Option<String>,
    /// Hardware modification level (HWML).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hardware_mod_level: Option<String>,
}

/// One APU run, from an Airbus APU usage (REP230) or start (REP229) report.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Apu {
    /// APU serial number (ASN).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub serial: Option<String>,
    /// APU hours and cycles since new (AHRS, ACYC).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hours: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cycles: Option<u32>,
    /// APU start and stop clocks, HHMMSS UTC.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stop: Option<String>,
    /// Fuel the APU burned on this run, in kg (APU BURN).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fuel_burn_kg: Option<u32>,
    /// Minutes the APU ran (APU USAGE).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run_minutes: Option<u32>,
}

/// One value of a titled Airbus report table (`C2 ASN   AHRS ...`).
#[derive(Debug, Clone, PartialEq)]
pub struct TableCell {
    /// Table id as sent (`C2`).
    pub table: String,
    /// Value row in the table, from 0.
    pub row: usize,
    /// Column title (`APU START`).
    pub name: String,
    /// Value as sent, with its unit when printed (`87 kg`).
    pub value: String,
}

impl MaintenanceReport {
    fn new(family: &'static str, report: impl Into<String>) -> Self {
        MaintenanceReport {
            family,
            report: report.into(),
            ..Default::default()
        }
    }

    fn param(&mut self, name: &str, value: Option<f64>, unit: Option<&str>) {
        if let Some(value) = value {
            self.parameters.push(Parameter {
                name: name.to_string(),
                value,
                unit: unit.map(str::to_string),
                code: None,
                line: None,
                tentative: None,
            });
        }
    }

    /// One-line summary for console output.
    pub fn summary(&self) -> String {
        let mut s = format!("MAINT {}", self.name.as_deref().unwrap_or(&self.report));
        if let Some(t) = &self.tail {
            s.push_str(&format!(" {t}"));
        }
        if let (Some(d), Some(a)) = (&self.departure, &self.arrival) {
            s.push_str(&format!(" {d}-{a}"));
        }
        if !self.faults.is_empty() {
            s.push_str(&format!(" ({} faults)", self.faults.len()));
        }
        if let Some(m) = self.apu.as_ref().and_then(|a| a.run_minutes) {
            s.push_str(&format!(" (APU {m} min)"));
        }
        s
    }
}

/// ATA iSpec 2200 chapter name.
pub fn ata_system(chapter: &str) -> Option<&'static str> {
    Some(match chapter {
        "05" => "Time Limits / Maintenance Checks",
        "12" => "Servicing",
        "21" => "Air Conditioning",
        "22" => "Auto Flight",
        "23" => "Communications",
        "24" => "Electrical Power",
        "25" => "Equipment / Furnishings",
        "26" => "Fire Protection",
        "27" => "Flight Controls",
        "28" => "Fuel",
        "29" => "Hydraulic Power",
        "30" => "Ice and Rain Protection",
        "31" => "Indicating / Recording Systems",
        "32" => "Landing Gear",
        "33" => "Lights",
        "34" => "Navigation",
        "35" => "Oxygen",
        "36" => "Pneumatic",
        "37" => "Vacuum",
        "38" => "Water / Waste",
        "41" => "Water Ballast",
        "42" => "Integrated Modular Avionics",
        "44" => "Cabin Systems",
        "45" => "Central Maintenance System",
        "46" => "Information Systems",
        "47" => "Inert Gas System",
        "49" => "Airborne Auxiliary Power",
        "50" => "Cargo and Accessory Compartments",
        "51" => "Standard Practices and Structures",
        "52" => "Doors",
        "53" => "Fuselage",
        "54" => "Nacelles / Pylons",
        "55" => "Stabilizers",
        "56" => "Windows",
        "57" => "Wings",
        "61" => "Propellers",
        "71" => "Power Plant",
        "72" => "Engine",
        "73" => "Engine Fuel and Control",
        "74" => "Ignition",
        "75" => "Air",
        "76" => "Engine Controls",
        "77" => "Engine Indicating",
        "78" => "Exhaust",
        "79" => "Oil",
        "80" => "Starting",
        "83" => "Accessory Gearboxes",
        _ => return None,
    })
}

fn month_number(name: &str) -> Option<u32> {
    const M: [&str; 12] = [
        "JAN", "FEB", "MAR", "APR", "MAY", "JUN", "JUL", "AUG", "SEP", "OCT", "NOV", "DEC",
    ];
    let upper = name.to_ascii_uppercase();
    M.iter().position(|m| *m == upper).map(|i| i as u32 + 1)
}

/// Days from 1970-01-01 to a civil date (Howard Hinnant's algorithm).
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let m = m as i64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

fn days_in_month(y: i64, m: u32) -> u32 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        _ if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 => 29,
        _ => 28,
    }
}

/// UTC epoch seconds; `None` when a part is out of range. Two-digit years
/// are 20xx.
pub fn utc_epoch(year: i64, month: u32, day: u32, h: u32, mi: u32, s: u32) -> Option<i64> {
    if year < 0 {
        return None;
    }
    let year = if year < 100 { year + 2000 } else { year };
    // Reports carry four-digit years at most; larger ones would overflow.
    if !(0..=9999).contains(&year)
        || !(1..=12).contains(&month)
        || day < 1
        || day > days_in_month(year, month)
    {
        return None;
    }
    if h > 23 || mi > 59 || s > 59 {
        return None;
    }
    Some(days_from_civil(year, month, day) * 86400 + (h * 3600 + mi * 60 + s) as i64)
}

fn num<T: std::str::FromStr>(s: &str) -> Option<T> {
    s.trim().parse().ok()
}

/// True for a valid HHMMSS clock.
fn is_hhmmss(s: &str) -> bool {
    s.len() == 6
        && s.bytes().all(|b| b.is_ascii_digit())
        && s[0..2] < *"24"
        && s[2..4] < *"60"
        && s[4..6] < *"60"
}

fn hhmmss(s: &str) -> Option<String> {
    let b = s.as_bytes();
    if b.len() < 6 || !b[..6].iter().all(u8::is_ascii_digit) {
        return None;
    }
    Some(format!("{}:{}:{}", &s[0..2], &s[2..4], &s[4..6]))
}

fn lines(text: &str) -> Vec<&str> {
    static SPLIT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\r\n|\n\r|\n|\r").unwrap());
    SPLIT.split(text).collect()
}

fn title_case(value: &str) -> String {
    value
        .split_whitespace()
        .map(|w| {
            let lower = w.to_ascii_lowercase();
            if w.len() <= 3 {
                w.to_ascii_uppercase()
            } else {
                let mut c = lower.chars();
                c.next()
                    .map(|f| f.to_ascii_uppercase().to_string() + c.as_str())
                    .unwrap_or_default()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

macro_rules! re {
    ($name:ident, $pat:expr) => {
        static $name: LazyLock<Regex> = LazyLock::new(|| Regex::new($pat).unwrap());
    };
}

/// Decodes an H1 maintenance report (the text after any sublabel prefix).
/// H1 decoding calls this for every H1 body; call it directly only on text
/// whose `- #M1B`-style prefix is already removed. Fields the report does not
/// carry are `None`.
///
/// ```
/// let r = xng_acars::maintenance::parse(
///     "PLF 2 01DEC26 1151 QR A7-BIA QTR51F OTHH/EGPH\r\nFDE 34211500 A 1010 01DEC26\r\nEOR",
/// )
/// .unwrap();
/// assert_eq!(r.tail.as_deref(), Some("A7-BIA"));
/// assert_eq!(r.faults[0].ata_chapter.as_deref(), Some("34"));
/// assert_eq!(r.engine, None);
/// ```
pub fn parse(text: &str) -> Option<MaintenanceReport> {
    let unwrapped;
    let text = if text.contains("#DFB") || text.contains("#CFB") {
        unwrapped = text.replace("#DFB", "").replace("#CFB", "");
        unwrapped.as_str()
    } else {
        text
    };
    let b = text.as_bytes();
    match b.first()? {
        b'P' if text.starts_with("PAGE ") => parse_mdc(text),
        b'M' if text.starts_with("MDC REPORT:") => parse_mdc(text),
        b'M' if text.starts_with("MPF") => parse_post_flight(text),
        b'P' if text.starts_with("PLF ") => parse_plf(text),
        b'P' if text.starts_with("PNM") => parse_ual_pneumatic(text),
        b'F' if text.starts_with("FDE") => parse_fde(text),
        b'B' | b'A' if text.starts_with("B03A") || text.starts_with("APM ") => parse_apm(text),
        b'A' if text.starts_with("ACMF") || text.starts_with("APM_REPORT") => parse_acmf(text),
        b'A' if text.starts_with("ACM") => parse_boeing_acms(text),
        b'A' if text.starts_with("A38")
            && text.as_bytes().get(3).is_some_and(u8::is_ascii_digit) =>
        {
            parse_a380(text).or_else(|| parse_airbus(text))
        }
        b'A' if text.starts_with("A3") => parse_airbus(text),
        b'A' | b'B'
            if text.starts_with("A53A")
                || text.starts_with("A86B")
                || text.starts_with("B31B")
                || text.starts_with("B43C") =>
        {
            parse_boeing_ahm(text)
        }
        b'C' if text.starts_with("CRZN") => parse_cruise(text),
        b'S' if text.starts_with("SB01") => parse_sb01(text),
        b'A' if AIRBUS_SLASHED.is_match(text) => parse_airbus_slashed(text),
        b'<' if text.starts_with("<701>") => parse_engine_701(text),
        b'<' => parse_engine_report(text).or_else(|| parse_doors_page(text)),
        b'S' => parse_named_acms(text).or_else(|| parse_737_acms(text)),
        b'A' | b'E' if text.starts_with("AHM") || text.starts_with("EB") => parse_named_acms(text),
        b'B' if text.starts_with("B07B") => parse_737_acms(text),
        b'F' if text.starts_with("FAUTO") => parse_737_acms(text),
        b'R' => parse_wrapped(text).or_else(|| parse_a220(text)),
        b'M' if text.starts_with("MM") => parse_embraer_mm(text),
        b'O' if text.starts_with("OP ") => parse_fuel_report(text),
        b'/' if text.starts_with("/ILNGE7X.") => parse_ge(text),
        b'/' => parse_downlink(text),
        b'H' if text.starts_with("HYD") => parse_ual_hydraulic(text),
        b'2' if text.starts_with("239") => parse_delta_239(text)
            .or_else(|| parse_wrapped(text))
            .or_else(|| parse_mdc(text)),
        b'C' if text.starts_with("CFG") => parse_cfg(text),
        b'A' if text.starts_with("APU START REPORT") => parse_apu_start(text),
        // Wrapped A330 reports, Southwest snapshots (8X201, 7X773) and CRJ
        // MDC pages numbered `2-115`.
        b'0'..=b'9' => parse_wrapped(text)
            .or_else(|| parse_swa(text))
            .or_else(|| parse_mdc(text)),
        _ => None,
    }
}

// --- Airbus post-flight report (CFDS PFR, H1 MPF) ---------------------------
//
//   MPF/               /AN.N562UW/FIAAL792D   /DM261207204900/DAKSEA/DSKPHL
//   /WN26120722200027000006F/CTL\r,26120722210030310006ANTI ICE STBY PITOT\r
//   /FR26120720490028460002FUEL LEVEL SENSINGFLSCU2 9QJ\r/IDFUEL\r
//
// Sent after landing: every warning (WN; the following ones of the list
// after a comma) and failure (FR, each with the reporting systems after
// /ID) of the flight, in the record layout of the live WRN/FLR messages:
// YYMMDD HHMM SS(or two spaces) ATA(6) phase(2) text. /AN is the
// registration, /FI the flight, /DM the report start (YYMMDDHHMMSS), /DA and
// /DS the departure and destination. Texts contain slashes and commas
// (L/G SHOCK ABSORBER FAULT, MASTER LEVER, HMU ENG1B), so records are found
// by their 20-digit heads, not by splitting. A record cut at the end of a
// block (one block of a longer report) is left out. Same rules as
// microservice-event-digger pkg/maintenance/post_flight.go and
// acars-decoder-typescript parseAirbusPostFlight.

re!(
    PFR_HEADER,
    r"^MPF/\s*/AN\.?([A-Z0-9-]*)\s*/FI([A-Z0-9]*)\s*/DM(\d\d)(\d\d)(\d\d)(\d\d)(\d\d)(\d\d)/DA([A-Z0-9]{0,4})\s*/DS([A-Z0-9]{0,4})\s*/"
);
re!(PFR_RECORD, r"(/WN|/FR|,)(\d{10}(?:\d{2}| {2})\d{8})");
// The start of a record cut at the end of a block, after the line break
// that ended the record before it.
re!(PFR_CUT_HEAD, r"[\r\n] *((?:/W|/WN|/F|/FR|,|/)[\d ]*)$");
// Receivers end lines with CR, LF, CRLF or LFCR.
re!(PFR_LINE_END, r"[\r\n] *$");

/// The longest text one ACARS block carries.
const PFR_SINGLE_BLOCK: usize = 220;

fn parse_post_flight(text: &str) -> Option<MaintenanceReport> {
    let h = PFR_HEADER.captures(text)?;
    let n = |i: usize| h[i].parse::<u32>().unwrap_or(99);
    let body = &text[h.get(0)?.end() - 1..];
    let has_break = body.contains(['\r', '\n']);
    let heads: Vec<_> = PFR_RECORD.captures_iter(body).collect();
    let mut faults = Vec::new();
    let mut kind = "";
    for (i, head) in heads.iter().enumerate() {
        let whole = head.get(0)?;
        let lead = &head[1];
        match lead {
            "/WN" => kind = "WN",
            "/FR" => kind = "FR",
            _ => {}
        }
        if kind.is_empty() {
            continue;
        }
        let at = whole.start();
        let mut end = heads
            .get(i + 1)
            .map_or(body.len(), |c| c.get(0).unwrap().start());
        if i + 1 == heads.len() {
            let mut seg = &body[at..];
            // Drop the start of a record the block cut off.
            if let Some(cut) = PFR_CUT_HEAD.captures(seg).and_then(|c| c.get(1)) {
                end = at + cut.start();
                seg = &seg[..cut.start()];
            }
            // A complete record ends with a line break; a text without any
            // (a source that dropped them) is whole when longer than one block.
            let complete = if has_break {
                PFR_LINE_END.is_match(seg)
            } else {
                text.len() > PFR_SINGLE_BLOCK
            };
            if !complete {
                break;
            }
        }
        let record = format!("{}{}", kind, &body[at + lead.len()..end]);
        if let Some(f) = parse_airbus_record(&record) {
            faults.push(f);
        }
    }
    if faults.is_empty() {
        return None;
    }
    let opt = |s: &str| (!s.is_empty()).then(|| s.to_owned());
    Some(MaintenanceReport {
        family: "airbus_pfr",
        report: "MPF".into(),
        name: Some("Post Flight Report".into()),
        tail: opt(&h[1]),
        flight: opt(&h[2]),
        departure: opt(&h[9]),
        arrival: opt(&h[10]),
        timestamp: utc_epoch(i64::from(n(3)), n(4), n(5), n(6), n(7), n(8)),
        faults,
        ..Default::default()
    })
}

re!(
    AIRBUS_RECORD,
    r"^(WN|FR)(\d{6})(\d{4})(\d{2}| {2})(\d{6})(\d{2,3})(\D[\s\S]*)$"
);

/// One Airbus CFDS warning (`WN...`) or failure (`FR...`) record:
/// YYMMDD HHMM SS ATA(6) phase(2) text, failures with `/ID` reporters.
fn parse_airbus_record(record: &str) -> Option<Fault> {
    let c = AIRBUS_RECORD.captures(record)?;
    let ss = if c[4].trim().is_empty() { "00" } else { &c[4] };
    let clock = format!("{}{}", &c[3], ss);
    let num = |s: &str| s.parse::<u32>().ok();
    let (hh, mm, sec) = (num(&clock[0..2])?, num(&clock[2..4])?, num(&clock[4..6])?);
    if hh > 23 || mm > 59 || sec > 59 {
        return None;
    }
    let body = &c[7];
    let (text, ids) = match body.find("/ID") {
        Some(at) => (&body[..at], Some(&body[at + 3..])),
        None => (body, None),
    };
    let description = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if description.is_empty() {
        return None;
    }
    let reference = &c[5];
    let chapter = &reference[0..2];
    let date = &c[2];
    let phase = &c[6];
    Some(Fault {
        kind: if &c[1] == "WN" { "warning" } else { "failure" },
        // The ATA reference is in `ata`.
        code: None,
        ata_chapter: Some(chapter.to_owned()),
        ata: Some(format!(
            "{}-{}-{}",
            chapter,
            &reference[2..4],
            &reference[4..6]
        )),
        system: ata_system(chapter).map(str::to_owned),
        description: Some(description),
        date: Some(date.to_owned()),
        time: Some(clock.clone()),
        reported_by: ids
            .map(|v| {
                v.split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default(),
        flight_phase: num(phase).filter(|p| phase.len() == 2 && (1..=10).contains(p)),
        timestamp: utc_epoch(
            i64::from(num(&date[0..2])?),
            num(&date[2..4])?,
            num(&date[4..6])?,
            hh,
            mm,
            sec,
        ),
        ..Default::default()
    })
}

// --- Bombardier MDC --------------------------------------------------------

re!(MDC_PAGE, r"^PAGE ([0-9]+)\s*$");
re!(MDC_DASHED_PAGE, r"^([0-9]{1,3})-([0-9]{1,4})\s*$");
re!(MDC_FAULT_TABLE, r"(?m)^\s*ATA/LRU/STATUS");
re!(MDC_TITLE, r"^MDC REPORT:\s*(.*?)\s*$");
re!(
    MDC_KV,
    r"^(WRITE OPTION|FILENAME|TIME|DATE|MDC APPLICATION PN|MDC TABLES PN):\s*(.*?)\s*$"
);
re!(
    MDC_PARAM,
    r"^\s*([A-Z][A-Z0-9 /().+,-]*?[A-Z0-9)])\s{2,}(-?[0-9]+(?:\.[0-9]+)?)(?:\s+(%|[A-Z][A-Z/]*))?\s*$"
);
re!(
    MDC_ATA,
    r"^\s*ATA\s?([0-9][0-9])-([0-9][0-9])\s+(\S.*?)\s*$"
);
re!(
    MDC_LRU,
    r"^\s+(\S.*?)(?:\s{2,}([A-Z0-9-]+))?(?:\s+([0-9][0-9][A-Za-z]{3}[0-9]{4}))?\s*$"
);
re!(
    MDC_STATUS,
    r"^\s+(\S.*?)(?:\s{2,}([0-9]{4,5})\s+([0-9][0-9]:[0-9][0-9]))?\s*$"
);
re!(MDC_DATE, r"^([0-9][0-9])([A-Za-z]{3})([0-9]{4})$");
re!(
    MDC_SKIP,
    r"^[-\s]+$|^\s*(ATA/LRU|FAULT MESSAGE/|PARAMETER\s)"
);

fn parse_mdc(text: &str) -> Option<MaintenanceReport> {
    let ls = lines(text);
    let mut i = 0;
    // Later pages are numbered `PAGE 00002`, or `2-115` on some CRJ
    // operators' reports, which are only taken with the fault table's column
    // titles.
    let dashed = !MDC_PAGE.is_match(ls[0]) && MDC_DASHED_PAGE.is_match(ls[0]);
    if dashed && !MDC_FAULT_TABLE.is_match(text) {
        return None;
    }
    let page = MDC_PAGE
        .captures(ls[0])
        .or_else(|| MDC_DASHED_PAGE.captures(ls[0]))
        .and_then(|c| num::<u32>(&c[1]));
    if page.is_some() {
        i += 1;
    }
    let title = ls
        .get(i)
        .and_then(|l| MDC_TITLE.captures(l))
        .map(|c| c[1].to_string());
    let title = title.filter(|t| !t.is_empty());
    if title.is_none() && !page.is_some_and(|p| p > 1) {
        return None;
    }
    if title.is_some() {
        i += 1;
    }
    let mut r = MaintenanceReport::new("mdc", title.clone().unwrap_or_default());
    r.name = Some(match &title {
        Some(t) => format!("MDC {}", title_case(t)),
        None => "MDC Report".to_string(),
    });
    r.part = page;
    let (mut date, mut time) = (None, None);
    while i < ls.len() {
        let Some(kv) = MDC_KV.captures(ls[i]) else {
            break;
        };
        match &kv[1] {
            "DATE" => date = Some(kv[2].to_string()),
            "TIME" => time = Some(kv[2].to_string()),
            _ => {}
        }
        i += 1;
    }
    if let (Some(d), Some(t)) = (date.as_deref().and_then(|d| MDC_DATE.captures(d)), time) {
        // Exactly HH:MM; a malformed clock (21::23) leaves the time unset.
        let parts: Vec<&str> = t.split(':').collect();
        let tp: Vec<u32> = parts.iter().filter_map(|p| num(p)).collect();
        if parts.len() == 2 && tp.len() == 2 {
            r.timestamp = month_number(&d[2])
                .and_then(|m| utc_epoch(num(&d[3])?, m, num(&d[1])?, tp[0], tp[1], 0));
        }
    }
    // A message cut at the block boundary ends mid-line; skip that line.
    let cut = !text.trim_end_matches([' ', '\t']).ends_with(['\r', '\n']) && ls.len() > i;
    let end = if cut { ls.len() - 1 } else { ls.len() };
    let mut fault_line = 0;
    let mut in_diag = false;
    for line in &ls[i..end] {
        if line.trim().is_empty() {
            continue;
        }
        if let Some(c) = MDC_ATA.captures(line) {
            r.faults.push(Fault {
                kind: "fault",
                ata_chapter: Some(c[1].to_string()),
                ata: Some(format!("{}-{}", &c[1], &c[2])),
                system: Some(c[3].to_string()),
                ..Default::default()
            });
            fault_line = 1;
            in_diag = false;
            continue;
        }
        if line.starts_with("LEG:") {
            continue;
        }
        if let Some(f) = r.faults.last_mut() {
            if let Some(eq) = line.trim().strip_prefix("Equation ID:") {
                f.code = eq.split_whitespace().next().map(str::to_string);
                in_diag = true;
                continue;
            }
            if in_diag {
                continue;
            }
            match fault_line {
                1 => {
                    if let Some(c) = MDC_LRU.captures(line) {
                        f.lru = Some(c[1].to_string());
                        f.date = c.get(3).map(|m| m.as_str().to_string());
                    }
                }
                2 => {
                    if let Some(c) = MDC_STATUS.captures(line) {
                        f.status = Some(c[1].to_string());
                        f.time = c.get(3).map(|m| m.as_str().to_string());
                    }
                }
                3 => f.description = Some(line.trim().to_string()),
                _ => {}
            }
            fault_line += 1;
            continue;
        }
        if MDC_SKIP.is_match(line) {
            continue;
        }
        if let Some(c) = MDC_PARAM.captures(line) {
            let name = c[1].split_whitespace().collect::<Vec<_>>().join(" ");
            r.param(&name, num(&c[2]), c.get(3).map(|m| m.as_str()));
        }
    }
    Some(r)
}

// --- Boeing PLF -------------------------------------------------------------

re!(
    PLF_HEADER,
    r"^PLF ([0-9]+) ([0-9][0-9])([A-Z]{3})([0-9][0-9]) ([0-9][0-9])([0-9][0-9]) (?:([A-Z0-9]{2}) )?(\S+) (\S+) ([A-Z0-9]{4})/([A-Z0-9]{4})\b"
);
re!(
    PLF_ENTRY,
    r"^(?:FDE ([0-9]{6,10})|MSG ([0-9]{5,8})) ([A-Z]) ([0-9]{4}) ([0-9]{2}[A-Z]{3}[0-9]{2})"
);

fn parse_plf(text: &str) -> Option<MaintenanceReport> {
    let ls = lines(text);
    let h = PLF_HEADER.captures(ls[0])?;
    let mut r = MaintenanceReport::new("plf", "PLF");
    r.name = Some("Present Leg Faults".into());
    r.part = num(&h[1]);
    r.tail = Some(h[8].to_string());
    r.flight = Some(h[9].to_string());
    r.departure = Some(h[10].to_string());
    r.arrival = Some(h[11].to_string());
    r.timestamp = month_number(&h[3])
        .and_then(|m| utc_epoch(num(&h[4])?, m, num(&h[2])?, num(&h[5])?, num(&h[6])?, 0));
    // The fault a `DB` (LRU) line belongs to: the entry just before it, and
    // none after an FDE/MSG line that did not read.
    let mut db_target: Option<usize> = None;
    for line in &ls[1..] {
        let t = line.trim();
        if let Some(c) = PLF_ENTRY.captures(t) {
            let (kind, code) = match (c.get(1), c.get(2)) {
                (Some(fde), _) => ("fde", fde.as_str()),
                (_, Some(msg)) => ("message", msg.as_str()),
                _ => continue,
            };
            let chapter = code[..2].to_string();
            r.faults.push(Fault {
                kind,
                code: Some(code.to_string()),
                system: ata_system(&chapter).map(str::to_string),
                ata_chapter: Some(chapter),
                status: Some(c[3].to_string()),
                time: Some(c[4].to_string()),
                date: Some(c[5].to_string()),
                ..Default::default()
            });
            db_target = Some(r.faults.len() - 1);
        } else if let Some(db) = t.strip_prefix("DB ") {
            if let Some(f) = db_target.and_then(|i| r.faults.get_mut(i)) {
                if !db.trim().is_empty() {
                    f.lru = Some(db.trim().to_string());
                }
            }
        } else if t.starts_with("FDE") || t.starts_with("MSG") {
            db_target = None;
        }
    }
    Some(r)
}

// --- Flight deck effect lists ----------------------------------------------

re!(
    FDE_HEADER,
    r"^FDE([0-9]{6})([0-9][0-9])([0-9][0-9])(\S*)\s*$"
);
re!(
    FDE_ENTRY,
    r"^([0-9]{6})([0-9]{4,5})\s+([0-9]+)\s+([0-9]+)\s*$"
);

fn parse_fde(text: &str) -> Option<MaintenanceReport> {
    let ls = lines(text);
    let h = FDE_HEADER.captures(ls[0])?;
    let (hh, mm, ss): (u32, u32, u32) = (num(&h[1][0..2])?, num(&h[1][2..4])?, num(&h[1][4..6])?);
    let (month, day): (u32, u32) = (num(&h[2])?, num(&h[3])?);
    if hh > 23 || mm > 59 || ss > 59 || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let mut r = MaintenanceReport::new("fde", "FDE");
    r.name = Some("Flight Deck Effects".into());
    r.time = hhmmss(&h[1]);
    r.month = num(&h[2]);
    r.day = num(&h[3]);
    for line in &ls[1..] {
        if let Some(c) = FDE_ENTRY.captures(line) {
            r.faults.push(Fault {
                kind: "fde",
                code: Some(c[2].to_string()),
                time: Some(c[1].to_string()),
                ..Default::default()
            });
        }
    }
    Some(r)
}

// --- Boeing APM ---------------------------------------------------------------

re!(
    APM_HEADER,
    r"^(?:B03A\s*(?:\r\n|\n))?APM\s+([0-9]*)\s+(\S+)\s+(\S+)\s+([A-Z]{4})([A-Z]{4})([0-9][0-9])([0-9][0-9])([0-9][0-9])([0-9][0-9])([0-9][0-9])([0-9][0-9]),"
);

re!(APM_NUMBER, r"^-?(?:[0-9]+(?:\.[0-9]*)?|\.[0-9]+)$");

fn parse_apm(text: &str) -> Option<MaintenanceReport> {
    let h = APM_HEADER.captures(text)?;
    let mut r = MaintenanceReport::new("apm", "APM");
    r.name = Some("Airplane Performance Monitoring".into());
    r.part = num(&h[1]);
    r.tail = Some(h[2].to_string());
    r.flight = Some(h[3].to_string());
    r.departure = Some(h[4].to_string());
    r.arrival = Some(h[5].to_string());
    r.timestamp = utc_epoch(
        num(&h[8])?,
        num(&h[7])?,
        num(&h[6])?,
        num(&h[9])?,
        num(&h[10])?,
        num(&h[11])?,
    );
    let body: String = text[h.get(0)?.end()..]
        .chars()
        .filter(|c| *c != '\r' && *c != '\n')
        .collect();
    let f: Vec<&str> = body.split(',').collect();
    // Decimal fields only (`.776`, `-27.25`, `33989`): `NaN` or `inf` are not
    // readings.
    let n = |i: usize| {
        f.get(i)
            .map(|v| v.trim())
            .filter(|v| APM_NUMBER.is_match(v))
            .and_then(num::<f64>)
            .filter(|v| v.is_finite())
    };
    if let Some(model) = f.first().map(|m| m.trim()).filter(|m| !m.is_empty()) {
        r.aircraft_type = Some(model.to_string());
    }
    // Positions checked against each other: TAT and Mach give an ISA-like
    // static temperature at the reported level, TAS matches Mach.
    r.param("MACH", n(2), None);
    r.param("TAS", n(4), Some("KT"));
    r.param("CAS", n(5), Some("KT"));
    r.param("TAT", n(8), Some("C"));
    r.altitude_ft = n(11).map(|a| a as i64);
    r.param("GROSS WEIGHT", n(14), Some("LB"));
    r.param("ENG 1 FUEL FLOW", n(17), Some("LB/HR"));
    r.param("ENG 2 FUEL FLOW", n(18), Some("LB/HR"));
    r.param("ENG 1 N1", n(21), Some("%"));
    r.param("ENG 2 N1", n(22), Some("%"));
    if let (Some(lat), Some(lon)) = (n(43), n(46)) {
        if lat.abs() <= 90.0 && lon.abs() <= 180.0 {
            r.latitude = Some(lat);
            r.longitude = Some(lon);
        }
    }
    Some(r)
}

// --- ACMF snapshot files ----------------------------------------------------

re!(
    ACMF_FILE,
    r"^([A-Z0-9_]+?)_([0-9]{4})([0-9][0-9])([0-9][0-9])([0-9][0-9])([0-9][0-9])([0-9][0-9])S\.CSV\s*$"
);
re!(ACMF_NAMED, r"^(ACMF[0-9]+)_([A-Z_]+)$");

fn parse_acmf(text: &str) -> Option<MaintenanceReport> {
    let ls = lines(text);
    let f = ACMF_FILE.captures(ls[0])?;
    if !ls
        .get(1)
        .and_then(|l| l.strip_prefix("ACMF SNAPSHOT REPORT"))
        .is_some_and(|rest| !rest.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_'))
    {
        return None;
    }
    let mut report = f[1].to_string();
    let mut phase = None;
    if let Some(c) = ACMF_NAMED.captures(&f[1]) {
        report = c[1].to_string();
        phase = Some(c[2].to_string());
    }
    let mut r = MaintenanceReport::new("acmf_snapshot", report.clone());
    r.name = Some(match &phase {
        Some(p) => format!("{report} {}", title_case(&p.replace('_', " "))),
        None => report.replace('_', " "),
    });
    r.phase = phase;
    r.timestamp = utc_epoch(
        num(&f[2])?,
        num(&f[3])?,
        num(&f[4])?,
        num(&f[5])?,
        num(&f[6])?,
        num(&f[7])?,
    );
    r.tail = ls[2..]
        .iter()
        .find_map(|l| l.strip_prefix("A/C ").map(|t| t.trim().to_string()));
    Some(r)
}

// --- Boeing 747/777 ACMS --------------------------------------------------------

re!(
    BOEING_ACMS,
    r"^ACM([0-9][0-9])ACM([0-9]{3})([A-Z])S(.+?)\s*([A-Z]{3}[0-9]{1,4}[A-Z]{0,2})\s+([A-Z]{4})([A-Z]{4})([0-9][0-9])([0-9][0-9])([0-9][0-9])\s*([0-9]+)([A-Z]{2})([0-9][0-9])([0-9][0-9])([0-9][0-9])"
);

fn parse_boeing_acms(text: &str) -> Option<MaintenanceReport> {
    let h = BOEING_ACMS.captures(text)?;
    let mut r = MaintenanceReport::new("boeing_acms", format!("ACM{}", &h[2]));
    let phase = match &h[12] {
        "TR" => Some("Takeoff"),
        "CL" => Some("Climb"),
        "ER" => Some("Cruise"),
        _ => None,
    };
    r.name = Some(match phase {
        Some(p) => format!("ACMS {} {p}", &h[2]),
        None => format!("ACMS {}", &h[2]),
    });
    r.phase = Some(h[12].to_string());
    r.tail = Some(h[4].trim().to_string());
    r.flight = Some(h[5].to_string());
    r.departure = Some(h[6].to_string());
    r.arrival = Some(h[7].to_string());
    r.timestamp = utc_epoch(
        num(&h[10])?,
        num(&h[9])?,
        num(&h[8])?,
        num(&h[13])?,
        num(&h[14])?,
        num(&h[15])?,
    );
    Some(r)
}

// --- Boeing 737 ACMS (B31B, B43C, A53A, A86B) --------------------------------
//
// Port of acars-decoder-typescript `parseBoeingAhm`. Fixed-width headers:
//   B31BN1801U  306868 KBURKLASCL301126151801 7593...BCG3C-L200-0004 ...
//   B43C\r\nN8906K  4053138KMSYKAUSER301126233252\r\n...
// B31B (climb) and B43C (cruise): 11 characters holding the tail and a
// counter, the flight (4), route, phase, DDMMYY and HHMMSS.
//   A53A\r\nN8969S 01120018  65 264\r\n1  17KMCOKMCOESBSM23-H200-0005
//   A86BBSM25-H200-0003\r\nN37368 3011152626112253\r\n10942CLKORDKTPA...
// A53A and A86B: tail (7, either aligned), DDMMhhmm, 8 characters not read,
// then the flight (4), one digit, route and phase (A53A) or phase and route
// (A86B). Data rows are not read.

re!(
    AHM_CLIMB_CRUISE,
    r"^(B31B|B43C)(?:\r\n|\n|\r)?(.{11})(.{4})([A-Z0-9]{4})([A-Z0-9]{4})([A-Z]{2})([0-9][0-9])([0-9][0-9])([0-9][0-9])([0-9]{6})"
);
re!(
    AHM_A53A,
    r"^A53A(?:\r\n|\n|\r)(.{7})([0-9][0-9])([0-9][0-9])([0-9]{4}).{8}(?:\r\n|\n|\r)(.{4})[0-9]([A-Z0-9]{4})([A-Z0-9]{4})([A-Z]{2})([A-Z]{3}[0-9A-Z]{2}-[A-Z][0-9]{3}-[0-9]{4})"
);
re!(
    AHM_A86B,
    r"^A86B([A-Z]{3}[0-9A-Z]{2}-[A-Z][0-9]{3}-[0-9]{4})(?:\r\n|\n|\r)(.{7})([0-9][0-9])([0-9][0-9])([0-9]{4}).{8}(?:\r\n|\n|\r)(.{4})[0-9]([A-Z]{2})([A-Z0-9]{4})([A-Z0-9]{4})"
);
re!(
    AHM_SOFTWARE,
    r"([A-Z]{3}[0-9A-Z]{2}-[A-Z][0-9]{3}-[0-9]{4})"
);
re!(AHM_TAIL, r"^[A-Z0-9]{1,2}-?[A-Z0-9]{2,5}$");
re!(AHM_FLIGHT, r"^[A-Z0-9]{1,4}$");

fn ahm_tail(field: &str) -> Option<String> {
    let t = field.trim();
    (t.len() >= 4 && AHM_TAIL.is_match(t)).then(|| t.to_string())
}

/// A flight field without leading zeros; None when blank or zero.
fn ahm_flight(field: &str) -> Option<String> {
    let f = field.trim().trim_start_matches('0');
    AHM_FLIGHT.is_match(f).then(|| f.to_string())
}

/// Day and month when they are a real calendar day; the year is not sent,
/// so 29 February is allowed.
fn day_month(day: &str, month: &str) -> Option<(u32, u32)> {
    let (d, m): (u32, u32) = (num(day)?, num(month)?);
    let max = *[31, 29, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31].get(m.checked_sub(1)? as usize)?;
    (d >= 1 && d <= max).then_some((d, m))
}

fn acms_phase_name(code: &str) -> Option<&'static str> {
    match code {
        "TR" => Some("Takeoff"),
        "CL" => Some("Climb"),
        "ER" => Some("Cruise"),
        _ => None,
    }
}

fn acms_name(report: &str, phase: &str) -> String {
    match acms_phase_name(phase) {
        Some(p) => format!("ACMS {report} {p}"),
        None => format!("ACMS {report}"),
    }
}

fn parse_boeing_ahm(text: &str) -> Option<MaintenanceReport> {
    if let Some(c) = AHM_CLIMB_CRUISE.captures(text) {
        let mut r = MaintenanceReport::new("boeing_ahm", c[1].to_string());
        // Tail and counter share 11 characters: `N8906K  405`, ` N8848Q 438`.
        let mut words: Vec<&str> = c[2].split_whitespace().collect();
        if words.len() > 1 {
            words.pop();
        }
        r.tail = ahm_tail(&words.join(" "));
        r.flight = ahm_flight(&c[3]);
        r.departure = Some(c[4].to_string());
        r.arrival = Some(c[5].to_string());
        r.phase = Some(c[6].to_string());
        r.name = Some(acms_name(&c[1], &c[6]));
        let t = &c[10];
        r.timestamp = utc_epoch(
            num(&c[9])?,
            num(&c[8])?,
            num(&c[7])?,
            num(&t[0..2])?,
            num(&t[2..4])?,
            num(&t[4..6])?,
        );
        r.software = AHM_SOFTWARE
            .captures(&text[c.get(0)?.end()..])
            .map(|m| m[1].to_string());
        return Some(r);
    }
    // tail, DD, MM, hhmm, flight, dep, arr, phase, software
    let (report, g): (&str, [String; 9]) = if let Some(a) = AHM_A53A.captures(text) {
        let f = |i: usize| a[i].to_string();
        (
            "A53A",
            [f(1), f(2), f(3), f(4), f(5), f(6), f(7), f(8), f(9)],
        )
    } else {
        let b = AHM_A86B.captures(text)?;
        let f = |i: usize| b[i].to_string();
        (
            "A86B",
            [f(2), f(3), f(4), f(5), f(6), f(8), f(9), f(7), f(1)],
        )
    };
    let mut r = MaintenanceReport::new("boeing_ahm", report);
    r.tail = ahm_tail(&g[0]);
    if let Some((d, m)) = day_month(&g[1], &g[2]) {
        r.day = Some(d);
        r.month = Some(m);
    }
    let clock = format!("{}00", g[3]);
    r.time = is_hhmmss(&clock).then(|| hhmmss(&clock)).flatten();
    r.flight = ahm_flight(&g[4]);
    r.departure = Some(g[5].clone());
    r.arrival = Some(g[6].clone());
    r.name = Some(acms_name(report, &g[7]));
    r.phase = Some(g[7].clone());
    r.software = Some(g[8].clone());
    Some(r)
}

// --- Cruise reports (CRZN) -----------------------------------------------------
//
// Port of acars-decoder-typescript `parseCruiseReport`:
//   CRZN69885KEWRKFLL011200013861-1975-470 34001077515768016421SCR24G3
//   CRZN357PV1736MCI DFW 0112000835581732 -267-530 3599807681301200562
// The tail without its N, the route (ICAO on United; IATA with spaces and 4
// characters before it on American) and DDMMhhmm. United's first line ends
// with the flight, a digit, `SCR` and a code; American's with the flight.

re!(
    CRZN_UA,
    r"^CRZN([1-9](?:[0-9]{4}|[0-9]{3}[A-HJ-NP-Z]|[0-9]{2}[A-HJ-NP-Z]{2}))([A-Z]{4})([A-Z]{4})([0-9][0-9])([0-9][0-9])([0-9]{4})"
);
re!(
    CRZN_AA,
    r"^CRZN([1-9](?:[0-9]{4}|[0-9]{3}[A-HJ-NP-Z]|[0-9]{2}[A-HJ-NP-Z]{2})).{4}([A-Z]{3}) ([A-Z]{3}) ([0-9][0-9])([0-9][0-9])([0-9]{4})"
);
re!(CRZN_UA_FLIGHT, r"([0-9]{4})[0-9]SCR[0-9A-Z]*\s*$");
re!(CRZN_AA_FLIGHT, r"([0-9]{4})\s*$");

fn parse_cruise(text: &str) -> Option<MaintenanceReport> {
    let line = lines(text).into_iter().next()?;
    let (c, ua) = match CRZN_UA.captures(line) {
        Some(c) => (c, true),
        None => (CRZN_AA.captures(line)?, false),
    };
    let mut r = MaintenanceReport::new("cruise_report", "CRZN");
    r.name = Some("Cruise Report".into());
    r.tail = Some(format!("N{}", &c[1]));
    r.departure = Some(c[2].to_string());
    r.arrival = Some(c[3].to_string());
    if let Some((d, m)) = day_month(&c[4], &c[5]) {
        r.day = Some(d);
        r.month = Some(m);
    }
    let clock = format!("{}00", &c[6]);
    r.time = is_hhmmss(&clock).then(|| hhmmss(&clock)).flatten();
    let rest = &line[c.get(0)?.end()..];
    let flight = if ua {
        CRZN_UA_FLIGHT.captures(rest)
    } else {
        CRZN_AA_FLIGHT.captures(rest)
    };
    r.flight = flight.and_then(|f| ahm_flight(&f[1]));
    Some(r)
}

// --- 777 SB01 snapshots ---------------------------------------------------------
//
// `SB016BA_ 23030-193  3112   30001\r\n030-193 ...\r\nER001620  02 ...`: the
// third line starts with a phase code (ER, DC, ...) and the HHMMSS time.
// AMDAR (`SB0122BA_` with a tail) does not match.

re!(SB01_HEAD, r"^SB01[0-9][A-Z]{2}_");
re!(SB01_PHASE, r"^([A-Z]{2})([0-9]{6})");

fn parse_sb01(text: &str) -> Option<MaintenanceReport> {
    if !SB01_HEAD.is_match(text) {
        return None;
    }
    let c = SB01_PHASE.captures(lines(text).get(2)?)?;
    if !is_hhmmss(&c[2]) {
        return None;
    }
    let mut r = MaintenanceReport::new("acms_snapshot", "SB01");
    r.name = Some(acms_name("SB01", &c[1]));
    r.phase = Some(c[1].to_string());
    r.time = hhmmss(&c[2]);
    Some(r)
}

// --- 787 `#EI` uplinks ------------------------------------------------------------

re!(EI_COMMAND, r"^([A-Z]{2})([0-9][0-9])[A-Z][A-Z0-9]?\s*$");

/// The body of a 787 `- #EI` uplink (`EM07R0`, `EM26A1`, `EM10S`): the
/// command and its number. Only called for the `EI` sublabel.
pub fn parse_ei_command(body: &str) -> Option<MaintenanceReport> {
    let c = EI_COMMAND.captures(body)?;
    let mut r = MaintenanceReport::new("ei_command", format!("{}{}", &c[1], &c[2]));
    r.name = Some(format!("Command {} {}", &c[1], &c[2]));
    Some(r)
}

// --- A380 ACMS ---------------------------------------------------------------------
//
// Port of the A380 branch of acars-decoder-typescript Label_H1_Airbus_ACMS.
// The serial follows the type without a comma and blocks end with `;`:
//   A380000064,1,1,TB000000;REP520,44;H0152044500300014.D-AIMK10301126152938080;
//   H02KSFO EDDMDLH459    S0586S0685A1ACC11C02;H03OIQ Consumption Exceedance Engine 3 ;
// H01: report, counter, 9 digits, `.`, tail, 2 digits, DDMMYYhhmmss, 3 digits.
// H02: 19 columns of route and flight (19 dashes before they are entered),
// then the ACMS software. H03: the trigger, used as the name. REP511 (takeoff path) starts
// `02P010346OMDB GMMN...`. `PRM` and `MODA` messages have no REP block.

re!(
    A380_HEADER,
    r"^(A38[0-9])([0-9]{6}),([0-9]),([0-9]),([A-Z0-9]{8});(?:REP([0-9]{3}),([0-9][0-9]);)?"
);
re!(
    A380_H01,
    r"^H01[0-9]{3}[0-9]{2}[0-9]{9}\.(.+?)[0-9]{2}([0-9]{2})([0-9]{2})([0-9]{2})([0-9]{2})([0-9]{2})([0-9]{2})[0-9]{3}$"
);
re!(A380_ROUTE, r"^([A-Z]{4}) ([A-Z]{4})$");
re!(A380_FLIGHT, r"^[A-Z0-9]*$");
re!(A380_PATH, r"^[0-9]{2}[A-Z][0-9]{6}([A-Z]{4}) ([A-Z]{4})");
re!(A380_TAIL, r"^[A-Z0-9-]{3,8}$");

fn parse_a380(text: &str) -> Option<MaintenanceReport> {
    let h = A380_HEADER.captures(text)?;
    let rep = h.get(6).map(|m| m.as_str().to_string());
    let mut r = MaintenanceReport::new(
        "airbus_acms",
        rep.as_ref().map(|n| format!("REP{n}")).unwrap_or_default(),
    );
    r.serial = Some(h[2].to_string());
    r.aircraft_type = Some(h[1].to_string());
    r.part = num(&h[3]);
    r.parts = num(&h[4]);
    let body = &text[h.get(0)?.end()..];
    let mut trigger = String::new();
    for block in body.split(';') {
        if let Some(c) = A380_H01.captures(block) {
            let tail = c[1].trim();
            if A380_TAIL.is_match(tail) {
                r.tail = Some(tail.to_string());
            }
            let n = |i: usize| num::<u32>(&c[i]);
            r.timestamp = (|| utc_epoch(num(&c[4])?, n(3)?, n(2)?, n(5)?, n(6)?, n(7)?))();
        } else if block.starts_with("H02") && block.len() >= 22 && block.is_char_boundary(22) {
            // 19 columns: `DEPT ARRV` and the flight (10, padded), or dashes.
            let field = &block[3..22];
            let flight = field[9..].trim();
            if let Some(c) = A380_ROUTE.captures(&field[..9]) {
                if A380_FLIGHT.is_match(flight) {
                    r.departure = Some(c[1].to_string());
                    r.arrival = Some(c[2].to_string());
                    // An all-zero flight is a blank field, not a flight.
                    r.flight = flight
                        .bytes()
                        .any(|b| b != b'0')
                        .then(|| flight.to_string());
                }
            }
            let sw = block[22..].trim();
            if !sw.is_empty() {
                r.software = Some(sw.to_string());
            }
        } else if let Some(t) = block.strip_prefix("H03") {
            trigger = t.trim().to_string();
        } else if rep.as_deref() == Some("511") {
            if let Some(c) = A380_PATH.captures(block) {
                r.departure = Some(c[1].to_string());
                r.arrival = Some(c[2].to_string());
            }
        }
    }
    r.name = Some(if !trigger.is_empty() {
        trigger
    } else if let Some(n) = &rep {
        format!("Airbus ACMS Report {n}")
    } else if body.starts_with("PRM;") {
        "Airbus ACMS Parameters".into()
    } else if body.starts_with("MODA;") {
        "Airbus ACMS Modes".into()
    } else {
        format!("Airbus ACMS Report (part {} of {})", &h[3], &h[4])
    });
    Some(r)
}

// --- GE engine reports --------------------------------------------------------

re!(GE_ENV, r"^/([A-Z0-9]{7})\.([A-Z0-9]{3})([0-9]{3})");
re!(
    GE_TAIL_FIRST,
    r"^(.{7})([A-Z0-9]{2})([0-9])(\S+)\s*([0-9]{12})([A-Z0-9]{4})([A-Z0-9]{4})"
);
re!(
    GE_AIRLINE_FIRST,
    r"^([A-Z0-9]{2})(.{7})([0-9])(\S+)\s*([0-9]{12})([A-Z0-9]{4})([A-Z0-9]{4})"
);

fn parse_ge(text: &str) -> Option<MaintenanceReport> {
    let env = GE_ENV.captures(text)?;
    let body = &text[env.get(0)?.end()..];
    let tail_first = env[3].starts_with('1');
    let m = if tail_first {
        GE_TAIL_FIRST.captures(body)?
    } else {
        GE_AIRLINE_FIRST.captures(body)?
    };
    let tail = if tail_first { &m[1] } else { &m[2] };
    let ts = &m[5];
    let mut r = MaintenanceReport::new("ge_engine", env[2].to_string());
    let kind = match &env[2] {
        "TOF" => "Takeoff",
        "CLB" => "Climb",
        "SCR" => "Stable Cruise",
        other => other,
    };
    r.name = Some(format!("GE Engine {kind}"));
    r.tail = Some(tail.trim_start_matches(['.', ' ']).trim().to_string());
    r.engine = num(&m[3]);
    r.flight = Some(m[4].to_string());
    r.timestamp = Some(utc_epoch(
        num(&ts[0..2])?,
        num(&ts[2..4])?,
        num(&ts[4..6])?,
        num(&ts[6..8])?,
        num(&ts[8..10])?,
        num(&ts[10..12])?,
    )?);
    let is_airport = |s: &str| s.len() == 4 && s.bytes().all(|b| b.is_ascii_uppercase());
    r.departure = Some(m[6].to_string()).filter(|s| is_airport(s));
    r.arrival = Some(m[7].to_string()).filter(|s| is_airport(s));
    Some(r)
}

// --- United HYD / PNM ---------------------------------------------------------

re!(
    UAL_HYD,
    r"^HYD(N[0-9A-Z]{5})([0-9][0-9])([0-9][0-9])([0-9][0-9])([A-Z]{4})([A-Z]{4})"
);
re!(
    UAL_PNM,
    r"^PNM([0-9][A-Z0-9]{4})?(N[0-9A-Z]{5})([[0-9] ]+?)([A-Z]{4})([A-Z]{4})([A-Z][A-Z0-9 ]{3})"
);

fn parse_ual_hydraulic(text: &str) -> Option<MaintenanceReport> {
    let c = UAL_HYD.captures(text)?;
    let mut r = MaintenanceReport::new("ual_hydraulic", "HYD");
    r.name = Some("Hydraulic Report".into());
    r.tail = Some(c[1].to_string());
    r.day = num(&c[2]);
    r.month = num(&c[3]);
    r.departure = Some(c[5].to_string());
    r.arrival = Some(c[6].to_string());
    Some(r)
}

fn parse_ual_pneumatic(text: &str) -> Option<MaintenanceReport> {
    let c = UAL_PNM.captures(text)?;
    let mut r = MaintenanceReport::new("ual_pneumatic", "PNM");
    r.name = Some("Pneumatic Report".into());
    r.aircraft_type = c.get(1).map(|m| m.as_str().to_string());
    r.tail = Some(c[2].to_string());
    r.departure = Some(c[4].to_string());
    r.arrival = Some(c[5].to_string());
    // A 4-character field, space padded: CRS, CLMB, DESC, TOFF, SCR1, SCR2.
    r.phase = Some(c[6].trim_end().to_string());
    Some(r)
}

// --- Delta 239 ---------------------------------------------------------------

// After the five- or six-character tail; both widths are tried.
re!(
    DELTA_239_FIELDS,
    r"^([0-9][[0-9] ]{3})[[0-9] ]{6}([[0-9] ]{6})[[0-9] ]{3}([- [0-9]]{5})([- [0-9]]{6})([[0-9] ]{3})([- [0-9]]{3})([- [0-9]]{3})([[0-9] ]{3})([[0-9] ]{3})"
);
re!(ROUTE_END, r"([A-Z]{4})([A-Z]{4})\s*$");

fn parse_delta_239(text: &str) -> Option<MaintenanceReport> {
    if !text.starts_with("239") {
        return None;
    }
    // A six-character tail ending in a digit (N12345) also reads as a
    // five-character tail with a shifted flight number. Take the width whose
    // fields are valid; when both are, the report is ambiguous and not read.
    match (delta_239_layout(text, 5), delta_239_layout(text, 6)) {
        // The date (MMDDYY or DDMMYY, spaces read as zeros) settles it when
        // only one width gives a real date.
        (Some(five), Some(six)) => {
            match (delta_239_real_date(text, 5), delta_239_real_date(text, 6)) {
                (true, false) => Some(five),
                (false, true) => Some(six),
                _ => None,
            }
        }
        (five, six) => five.or(six),
    }
}

fn delta_239_real_date(text: &str, width: usize) -> bool {
    let Some(d) = text.get(3 + width + 4..3 + width + 10) else {
        return false;
    };
    if !d.is_ascii() {
        return false;
    }
    let d = d.replace(' ', "0");
    let (Some(a), Some(b), Some(y)) = (
        num::<u32>(&d[0..2]),
        num::<u32>(&d[2..4]),
        num::<i64>(&d[4..6]),
    ) else {
        return false;
    };
    utc_epoch(y, a, b, 0, 0, 0).is_some() || utc_epoch(y, b, a, 0, 0, 0).is_some()
}

fn delta_239_layout(text: &str, width: usize) -> Option<MaintenanceReport> {
    let tail = text.get(3..3 + width)?;
    if !tail
        .bytes()
        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b' ')
    {
        return None;
    }
    let fields = &text[3 + width..];
    let c = DELTA_239_FIELDS.captures(fields)?;
    // A330 reports pad after the sign (`- 9457`).
    let int = |s: &str| -> Option<i64> {
        let t = s.trim();
        let unsigned = t.strip_prefix('-').map(str::trim_start);
        let joined;
        let t = match unsigned {
            Some(u) => {
                joined = format!("-{u}");
                joined.as_str()
            }
            None => t,
        };
        if t.is_empty()
            || !t
                .trim_start_matches('-')
                .bytes()
                .all(|b| b.is_ascii_digit())
        {
            return None;
        }
        t.parse().ok()
    };
    let time = c[2].replace(' ', "0");
    let lat = int(&c[3])? as f64 / 100.0;
    let lon = int(&c[4])? as f64 / 100.0;
    if lat.abs() > 90.0 || lon.abs() > 180.0 {
        return None;
    }
    let (h, m, sec): (u32, u32, u32) = (num(&time[0..2])?, num(&time[2..4])?, num(&time[4..6])?);
    if h > 23 || m > 59 || sec > 59 {
        return None;
    }
    let mut r = MaintenanceReport::new("delta_239", "239");
    r.name = Some("Delta 239 Report".into());
    r.tail = Some(tail.trim().to_string());
    // A330 reports pad the flight number with spaces (`386 `).
    r.flight = Some(c[1].trim().to_string());
    // The date order differs between fleets: only the time is read.
    r.time = hhmmss(&time);
    r.latitude = Some(lat);
    r.longitude = Some(lon);
    r.altitude_ft = int(&c[5]).map(|fl| fl * 100);
    r.param("TAT", int(&c[6]).map(|v| v as f64), Some("C"));
    r.param("SAT", int(&c[7]).map(|v| v as f64), Some("C"));
    if let Some(dir) = int(&c[8]).filter(|d| (0..=360).contains(d)) {
        r.param("WIND DIRECTION", Some(dir as f64), Some("DEG"));
        r.param("WIND SPEED", int(&c[9]).map(|v| v as f64), Some("KT"));
    }
    if let Some(route) = ROUTE_END.captures(&fields[c.get(0)?.end()..]) {
        r.departure = Some(route[1].to_string());
        r.arrival = Some(route[2].to_string());
    }
    Some(r)
}

// --- Airbus ACMS ---------------------------------------------------------------

re!(
    AIRBUS_HEADER,
    r"^(A3[0-9A-Z]{2}),([0-9]{6}),([0-9]),([0-9]),([A-Z0-9]{8})/(?:REP([0-9]{3}),([0-9][0-9]),([0-9][0-9])(?:,([0-9])/|;))?"
);
re!(AIRBUS_TITLE, r"([A-Z][A-Z ]*[A-Z])\s*<([0-9]{2,3})>");
re!(AIRBUS_TITLE2, r"^([A-Z]+),REPORT,");
re!(
    AIRBUS_TABLE,
    r"(?m)^C1 (\S+) ([A-Z]{3})([0-9][0-9]) ([0-9][0-9])\.([0-9][0-9])\.([0-9][0-9])(?: +([A-Z]{4}|-{4}) +([A-Z]{4}|-{4}))?(?: +([0-9]{1,4}|-{1,4}))?[ \t]*\r?$"
);
re!(TABLE_LINE, r"^(C[2-9]) +(\S.*?)\s*$");
re!(SPACES2, r"\s{2,}");
re!(TABLE_UNIT, r"(?i)^(kg|lbs?|min|hrs?|sec|deg|psi|%)$");
re!(TABLE_NUMBER, r"^-?[0-9]+(\.[0-9]+)?$");
re!(
    AIRBUS_H01,
    r"^H01,[0-9]{3},[0-9][0-9],[0-9][0-9],[0-9]+,[0-9]+,\.*([A-Z0-9-]{2,8}),[0-9]+,[0-9]+,([0-9][0-9]),([0-9][0-9]),([0-9][0-9]),([0-9][0-9]),([0-9][0-9]),([0-9][0-9]),"
);
re!(AIRBUS_H02, r"/H02,([A-Z]{4}) ([A-Z]{4}),([A-Z0-9]+)\s*,");
// A350 report 081 names the route in an `NX,DEPT ARRV` block.
re!(AIRBUS_NX, r"^NX,([A-Z]{4}) ([A-Z]{4})$");
re!(AIRBUS_CC, r"^C[C1]\.?[A-Z0-9-]{2,8},");
// Wrapped A330 reports send the C1 block comma separated with a full date:
// `C1,F-UJCS ,26NOV30,15.34.24,EHEH,EHEH,FAF4135   ,7000,379`.
re!(
    AIRBUS_COMMA_C1,
    r"(?m)^C1,\.?([A-Z0-9-]{2,8}) *,([0-9][0-9])([A-Z]{3})([0-9][0-9]),([0-9][0-9])\.([0-9][0-9])\.([0-9][0-9]),([A-Z]{4})?,([A-Z]{4})?,([A-Z0-9]*) *,"
);
// A330 reports wrapped in a digit line and an `R39/A33039,1,1` line; Qantas,
// Lufthansa and China Eastern send them without the digit line. Lines may
// end CR LF, LF CR, LF or a bare CR.
re!(
    AIRBUS_WRAPPED,
    r"^(?:([0-9]{12,30})(?:\r\n|\n\r|\n|\r)(?:\r\n|\n\r|\n|\r)?)?R([0-9][0-9])/(A3[0-9])([0-9]{3}),([0-9]),([0-9])[ \t]*(?:\r\n|\n\r|\n|\r)"
);

fn parse_airbus(text: &str) -> Option<MaintenanceReport> {
    let h = AIRBUS_HEADER.captures(text)?;
    let mut rep = h.get(6).map(|m| m.as_str().to_string());
    let mut body = &text[h.get(0)?.end()..];
    // A bare `REPnnn/` block before the data: its number is the report's.
    if body.len() > 7 && body.starts_with("REP") && body.as_bytes()[6] == b'/' {
        if rep.is_none() && body.as_bytes()[3..6].iter().all(u8::is_ascii_digit) {
            rep = Some(body[3..6].to_string());
        }
        body = &body[7..];
    }
    let mut r = MaintenanceReport::new(
        "airbus_acms",
        rep.as_ref().map(|n| format!("REP{n}")).unwrap_or_default(),
    );
    r.serial = Some(h[2].to_string());
    r.aircraft_type = Some(h[1].to_string());
    r.part = num(&h[3]);
    r.parts = num(&h[4]);
    let title = AIRBUS_TITLE
        .captures(body)
        .map(|c| c[1].to_string())
        .or_else(|| AIRBUS_TITLE2.captures(body).map(|c| c[1].to_string()));
    let standard = standard_title(&h[1], rep.as_deref(), title.is_some());
    r.name = Some(match (title, &rep) {
        (Some(t), _) => title_case(&if t.contains("REPORT") {
            t
        } else {
            format!("{t} REPORT")
        }),
        (None, Some(n)) => {
            standard.map_or_else(|| format!("Airbus ACMS Report {n}"), str::to_string)
        }
        (None, None) => format!("Airbus ACMS Report (part {} of {})", &h[3], &h[4]),
    });
    airbus_block(&mut r, body);
    if is_narrow_body(&h[1]) {
        crate::airbus_dmu::read(
            &mut r,
            body,
            rep.as_deref(),
            h.get(9).map(|m| m.as_str()),
            is_cut(text),
            standard.is_some(),
        );
    }
    Some(r)
}

fn is_narrow_body(aircraft_type: &str) -> bool {
    matches!(aircraft_type, "A318" | "A319" | "A320" | "A321")
}

/// A complete Airbus report ends with `/` or `:`; otherwise its last line
/// was cut.
fn is_cut(text: &str) -> bool {
    !text.trim_end().ends_with(['/', ':'])
}

/// The title of a standard A318-A321 report (`004`: Engine Take-Off
/// Report) when the body prints none.
fn standard_title(aircraft_type: &str, rep: Option<&str>, titled: bool) -> Option<&'static str> {
    let rep = rep.filter(|n| n.len() == 3 && n.starts_with('0'))?;
    (!titled && is_narrow_body(aircraft_type))
        .then(|| crate::airbus_dmu::report_title(&rep[1..]))
        .flatten()
}

/// A330 reports wrapped in a digit line and `R<nn>/A33<nnn>,<part>,<parts>`;
/// the R number is the report number's last two digits. A Delta 239 body is
/// read as such, with the Airbus report around it.
fn parse_wrapped(text: &str) -> Option<MaintenanceReport> {
    let w = AIRBUS_WRAPPED.captures(text)?;
    let report: u32 = num(&w[4])?;
    if num::<u32>(&w[2])? != report % 100 {
        return None;
    }
    // The body's line patterns only know LF: a bare CR (or LF CR) is one.
    let body = text[w.get(0)?.end()..]
        .replace("\r\n", "\n")
        .replace("\n\r", "\n")
        .replace('\r', "\n");
    let body = body.as_str();
    let mut r = parse_delta_239(body).unwrap_or_default();
    r.family = "airbus_acms";
    r.report = format!("REP{}", &w[4]);
    r.name = Some(format!("Airbus ACMS Report {}", &w[4]));
    r.aircraft_type = Some(format!("{}0", &w[3]));
    r.part = num(&w[5]);
    r.parts = num(&w[6]);
    if r.tail.is_none() && !qantas_apu(&mut r, body) {
        airbus_block(&mut r, body);
    }
    Some(r)
}

// Qantas A330 APU usage report (R86) as a table: ACID, FLT NO, TIME, DATE
// (YYMMMDD), FROM, TO, FLT CNT and SW VER (not read), then TAT, ASN (APU
// serial), ACYC (cycles) and APU USAGE (hours:minutes:seconds since new).
re!(
    QANTAS_APU_IDENT,
    r"ACID\s+FLT NO\s+TIME\s+DATE\s+FROM\s+TO\s+FLT CNT\s+SW VER\s+\.?([A-Z0-9-]{3,8})\s+([A-Z0-9]{2,8})\s+([0-9]{2}):([0-9]{2}):([0-9]{2})\s+([0-9]{2})([A-Z]{3})([0-9]{2})\s+([A-Z]{4})\s+([A-Z]{4})\s+([0-9]+)\s+(\S+)"
);
re!(
    QANTAS_APU_VALUES,
    r"TAT\s+ASN\s+ACYC\s+APU USAGE\s+(-?[0-9]+(?:\.[0-9]+)?)\s+([A-Z0-9]+)\s+([0-9]+)(?:\s+([0-9]+):([0-9]{2}):([0-9]{2}))?"
);

fn qantas_apu(r: &mut MaintenanceReport, body: &str) -> bool {
    let Some(id) = QANTAS_APU_IDENT.captures(body) else {
        return false;
    };
    r.name = Some("APU Usage Report".to_string());
    r.tail = Some(id[1].to_string());
    r.flight = Some(id[2].to_string());
    let n = |i: usize| num::<u32>(&id[i]);
    r.timestamp = (|| {
        utc_epoch(
            2000 + num::<i64>(&id[6])?,
            month_number(&id[7])?,
            n(8)?,
            n(3)?,
            n(4)?,
            n(5)?,
        )
    })();
    r.departure = Some(id[9].to_string());
    r.arrival = Some(id[10].to_string());
    if let Some(v) = QANTAS_APU_VALUES.captures(body) {
        r.apu = Some(Apu {
            serial: Some(v[2].to_string()),
            cycles: num(&v[3]),
            hours: v.get(4).and_then(|h| num(h.as_str())),
            ..Default::default()
        });
        r.param("TAT", num(&v[1]), Some("C"));
    }
    true
}

fn airbus_block(r: &mut MaintenanceReport, body: &str) {
    if let Some(c) = AIRBUS_H01.captures(body) {
        // DD,MM,YY,hh,mm,ss after the tail (dashes: not entered yet).
        if c[1].bytes().any(|b| b.is_ascii_alphanumeric()) {
            r.tail = Some(c[1].to_string());
        }
        let n = |i: usize| num::<u32>(&c[i]);
        r.timestamp = (|| utc_epoch(num(&c[4])?, n(3)?, n(2)?, n(5)?, n(6)?, n(7)?))();
        if r.timestamp.is_some() {
            r.day = n(2);
            r.month = n(3);
        }
        if let Some(h2) = AIRBUS_H02.captures(body) {
            r.departure = Some(h2[1].to_string());
            r.arrival = Some(h2[2].to_string());
            r.flight = Some(h2[3].to_string());
        }
        // A350 blocks: H02 ends with the ACMS software fields (route and
        // flight are dashes before they are entered); H03 is what triggered
        // the report (`FAILURE: TOO MUCH WASTE IN LEFT HAND TANK`), the name
        // when sent, as on the A380.
        for block in body.split('/') {
            if let Some(h2) = block.strip_prefix("H02,") {
                let sw: Vec<&str> =
                    h2.split(',').skip(2).map(str::trim).filter(|v| !v.is_empty()).collect();
                if !sw.is_empty() {
                    r.software = Some(sw.join(","));
                }
            } else if let Some(t) = block.strip_prefix("H03,") {
                let t = t.trim();
                if t.bytes().any(|b| b.is_ascii_alphabetic()) {
                    r.name = Some(t.to_string());
                }
            }
        }
        return;
    }
    // Only report 081 is known to carry the route this way.
    if let Some(c) = (r.report == "REP081")
        .then(|| body.split('/').find_map(|b| AIRBUS_NX.captures(b)))
        .flatten()
    {
        r.departure = Some(c[1].to_string());
        r.arrival = Some(c[2].to_string());
        return;
    }
    if let Some(c) = AIRBUS_TABLE.captures(body) {
        r.tail = Some(c[1].to_string());
        r.month = month_number(&c[2]);
        r.day = num(&c[3]);
        let clock = format!("{}{}{}", &c[4], &c[5], &c[6]);
        r.time = is_hhmmss(&clock).then(|| hhmmss(&clock)).flatten();
        // Airports and flight are dashes or blank when not entered.
        let entered = |i: usize| c.get(i).map(|m| m.as_str()).filter(|v| !v.starts_with('-'));
        r.departure = entered(7).map(str::to_string);
        r.arrival = entered(8).map(str::to_string);
        if let Some(f) = entered(9).filter(|f| !f.bytes().all(|b| b == b'0')) {
            r.flight = Some(f.to_string());
        }
        r.apu = apu_from_tables(&parse_airbus_tables(&lines(body)));
        return;
    }
    if let Some(c) = AIRBUS_COMMA_C1.captures(body) {
        if let Some(month) = month_number(&c[3]) {
            r.tail = Some(c[1].to_string());
            r.month = Some(month);
            r.day = num(&c[4]);
            let n = |i: usize| num::<u32>(&c[i]);
            r.timestamp = (|| utc_epoch(num(&c[2])?, month, n(4)?, n(5)?, n(6)?, n(7)?))();
            let some = |i: usize| {
                c.get(i)
                    .map(|m| m.as_str().to_string())
                    .filter(|v| !v.is_empty())
            };
            r.departure = some(8);
            r.arrival = some(9);
            r.flight = some(10).filter(|f| !f.bytes().all(|b| b == b'0'));
            return;
        }
    }
    let Some(section) = body.split('/').find(|s| AIRBUS_CC.is_match(s)) else {
        return;
    };
    let f: Vec<&str> = section.split(',').collect();
    let is_c1 = f[0].starts_with("C1");
    let mut i = 1;
    let mut date: Option<(u32, u32)> = None;
    let get = |i: usize| f.get(i).copied().unwrap_or("");
    let d1 = get(1);
    if d1.len() == 5 && d1.is_char_boundary(3) {
        if let (Some(m), Some(d)) = (month_number(&d1[..3]), num::<u32>(&d1[3..])) {
            date = Some((m, d));
            i = 2;
        }
    }
    if date.is_none() {
        if let (Some(m), Some(d)) = (
            month_number(d1),
            num::<u32>(get(2)).filter(|_| get(2).len() == 2),
        ) {
            date = Some((m, d));
            i = 3;
        } else if is_c1 {
            // C1 starts other blocks too (C14001,63736 ...).
            return;
        }
    }
    r.tail = Some(f[0][2..].trim_start_matches('.').to_string());
    if let Some((m, d)) = date {
        r.month = Some(m);
        r.day = Some(d);
    }
    if get(i).len() == 6 && get(i).bytes().all(|b| b.is_ascii_digit()) {
        // A clock-shaped field is consumed even when out of range, so the
        // route and flight that follow stay in place.
        if is_hhmmss(get(i)) {
            r.time = hhmmss(get(i));
        }
        i += 1;
    }
    let rest: Vec<&str> = f.get(i..).unwrap_or(&[]).iter().map(|v| v.trim()).collect();
    let is_icao = |s: &str| s.len() == 4 && s.bytes().all(|b| b.is_ascii_uppercase());
    // Departure and arrival are the first two fields; either may be blank.
    // Both must be an airport or blank (other blocks start with C1 too).
    let slot = |s: &str| s.is_empty() || is_icao(s);
    if rest.len() >= 2 && slot(rest[0]) && slot(rest[1]) {
        r.departure = Some(rest[0].to_string()).filter(|v| !v.is_empty());
        r.arrival = Some(rest[1].to_string()).filter(|v| !v.is_empty());
    }
    if rest.len() >= 3 {
        let last = rest[rest.len() - 1];
        let digits = last.trim_end_matches(|c: char| c.is_ascii_uppercase());
        if !digits.is_empty()
            && digits.len() <= 4
            && last.len() - digits.len() <= 1
            && digits.bytes().all(|b| b.is_ascii_digit())
            && !last.bytes().all(|b| b == b'0')
        {
            r.flight = Some(last.to_string());
        }
    }
}

/// Column titles of a table line: split on two or more spaces, and where the
/// first word repeats (`APU START APU STOP`).
fn table_columns(header: &str) -> Vec<String> {
    let mut cols = Vec::new();
    for group in SPACES2.split(header.trim()) {
        let mut words: Vec<&str> = group.split_whitespace().collect();
        while words.len() > 1 {
            let Some(k) = words[1..].iter().position(|w| *w == words[0]) else {
                break;
            };
            cols.push(words[..=k].join(" "));
            words.drain(..=k);
        }
        cols.push(words.join(" "));
    }
    cols
}

fn table_values(row: &str, count: usize) -> Option<Vec<String>> {
    let t = row.trim();
    let spaced: Vec<String> = SPACES2.split(t).map(str::to_string).collect();
    if spaced.len() == count {
        return Some(spaced);
    }
    let mut values: Vec<String> = Vec::new();
    for token in t.split_whitespace() {
        match values.last_mut() {
            Some(last) if TABLE_UNIT.is_match(token) && TABLE_NUMBER.is_match(last) => {
                last.push(' ');
                last.push_str(token);
            }
            _ => values.push(token.to_string()),
        }
    }
    (values.len() == count).then_some(values)
}

/// Reads the C2, C3, ... tables of a titled Airbus report: a `Cn` line of
/// column titles, then indented value rows until a blank line. Tables whose
/// values do not line up with the titles are left out.
pub fn parse_airbus_tables(ls: &[&str]) -> Vec<TableCell> {
    let mut cells = Vec::new();
    let mut i = 0;
    while i < ls.len() {
        let Some(m) = TABLE_LINE.captures(ls[i]) else {
            i += 1;
            continue;
        };
        let cols = table_columns(&m[2]);
        let mut found = Vec::new();
        let mut j = i + 1;
        while j < ls.len() && ls[j].starts_with([' ', '\t']) && !ls[j].trim().is_empty() {
            let Some(values) = table_values(ls[j], cols.len()) else {
                break;
            };
            for (k, value) in values.into_iter().enumerate() {
                found.push(TableCell {
                    table: m[1].to_string(),
                    row: j - i - 1,
                    name: cols[k].clone(),
                    value,
                });
            }
            j += 1;
        }
        if j < ls.len() && !ls[j].trim().is_empty() {
            i += 1;
            continue;
        }
        if !found.is_empty() {
            cells.append(&mut found);
            i = j;
        } else {
            i += 1;
        }
    }
    cells
}

/// APU run data from the cells of an APU usage or start report.
fn apu_from_tables(cells: &[TableCell]) -> Option<Apu> {
    let mut a = Apu::default();
    let digits = |v: &str| {
        (!v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()))
            .then(|| v.parse().ok())
            .flatten()
    };
    let with_unit = |v: &str, unit: &str| {
        let (n, u) = v.split_once(' ')?;
        u.eq_ignore_ascii_case(unit).then(|| digits(n)).flatten()
    };
    for c in cells.iter().filter(|c| c.row == 0) {
        let v = c.value.as_str();
        match c.name.as_str() {
            "ASN"
                if !v.is_empty()
                    && v.bytes()
                        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit()) =>
            {
                a.serial = Some(v.to_string())
            }
            "AHRS" => a.hours = digits(v),
            "ACYC" => a.cycles = digits(v),
            "APU START" if is_hhmmss(v) => a.start = Some(v.to_string()),
            "APU STOP" if is_hhmmss(v) => a.stop = Some(v.to_string()),
            "APU BURN" => a.fuel_burn_kg = with_unit(v, "kg"),
            "APU USAGE" => a.run_minutes = with_unit(v, "min"),
            _ => {}
        }
    }
    (a != Apu::default()).then_some(a)
}

// --- Southwest 737 engine snapshots -------------------------------------------
//
//   8X201,0240,B737-700,261130,WN2443,KSAN,KLAS,2833,SW2501
//   15.25.41,TO,1690,-0008,092.2,.150,025.0,026.3,N3243.8,W11710.8,120640
//    N1L   N2L   EGT    FF   TLA    VSV    VBV    PS3    T25    T3
//   086.6,095.9,...
// Report id, ship number, type, YYMMDD, flight, route; then time, phase (TO
// takeoff, CR cruise), altitude, CAS, mach, SAT, TAT, position and gross
// weight (LB); then column titles and one row per engine (cruise rows start
// with ENG1; takeoff rows are numbered in order). A row shorter than the
// titles without a trailing comma was cut, so its last value is dropped.

re!(
    SWA_HEADER,
    r"^([0-9][A-Z][0-9]{3}),([0-9]{4}),(B7[0-9]7-[0-9]00),([0-9]{2})([0-9]{2})([0-9]{2}),([A-Z]{2,3}[0-9]{1,4}[A-Z]?),([A-Z]{4}),([A-Z]{4}),([0-9]+),([A-Z0-9]+)\r?\n"
);
re!(
    SWA_DATA,
    r"^([0-9]{2})\.([0-9]{2})\.([0-9]{2}),([A-Z]{2}),([0-9]+),(-?[0-9]+),([0-9]+\.[0-9]),(\.[0-9]+),(-?[0-9]+\.[0-9]),(-?[0-9]+\.[0-9]),([NS])([0-9]{2})([0-9]{2}\.[0-9]),([EW])([0-9]{3})([0-9]{2}\.[0-9]),([0-9]+)[ \t]*(?:\r?\n|$)"
);
re!(SWA_ROW, r"^(?:ENG([0-9]),)?((?:[ 0-9.-]*,)*[ 0-9.-]*)$");
re!(SWA_TITLE, r"^[A-Z][A-Z0-9]*$");
re!(SWA_VALUE, r"^-?([0-9]+\.?[0-9]*|\.[0-9]+)$");

fn parse_swa(text: &str) -> Option<MaintenanceReport> {
    let h = SWA_HEADER.captures(text)?;
    let body = &text[h.get(0)?.end()..];
    let d = SWA_DATA.captures(body)?;
    let n = |c: &regex::Captures, i: usize| num::<u32>(&c[i]);
    let timestamp = utc_epoch(
        num(&h[4])?,
        n(&h, 5)?,
        n(&h, 6)?,
        n(&d, 1)?,
        n(&d, 2)?,
        n(&d, 3)?,
    )?;
    let degrees = |sign: &str, deg: &str, min: &str| -> Option<f64> {
        let (deg, min) = (num::<f64>(deg)?, num::<f64>(min)?);
        let limit = if sign == "N" || sign == "S" {
            90.0
        } else {
            180.0
        };
        let v = deg + min / 60.0;
        if !(0.0..60.0).contains(&min) || v > limit {
            return None;
        }
        let v = (v * 1000.0).round() / 1000.0;
        Some(if sign == "S" || sign == "W" { -v } else { v })
    };
    let phase = d[4].to_string();
    let mut r = MaintenanceReport::new("swa_engine", &h[1]);
    r.name = Some(match phase.as_str() {
        "TO" => "Engine Takeoff Report".to_string(),
        "CR" => "Engine Cruise Report".to_string(),
        p => format!("Engine Report {p}"),
    });
    r.aircraft_type = Some(h[3].to_string());
    r.phase = Some(phase);
    r.flight = Some(h[7].to_string());
    r.departure = Some(h[8].to_string());
    r.arrival = Some(h[9].to_string());
    r.timestamp = Some(timestamp);
    r.latitude = degrees(&d[11], &d[12], &d[13]);
    r.longitude = degrees(&d[14], &d[15], &d[16]);
    r.altitude_ft = num(&d[6]);
    r.param("CAS", num(&d[7]), Some("KT"));
    r.param("MACH", num(&d[8]), None);
    r.param("SAT", num(&d[9]), Some("C"));
    r.param("TAT", num(&d[10]), Some("C"));
    r.param("GROSS WEIGHT", num(&d[17]), Some("LB"));

    let rest = &body[d.get(0)?.end()..];
    // A block that ends without a line break was cut inside its last row.
    let cut = !rest.trim_end_matches([' ', '\t']).ends_with(['\r', '\n']);
    let rows: Vec<&str> = rest
        .split('\n')
        .map(|l| l.trim_end_matches('\r'))
        .filter(|l| !l.trim().is_empty())
        .collect();
    let last_row = rows.len().saturating_sub(1);
    let mut ls = rows
        .into_iter()
        .enumerate()
        .map(|(i, l)| (i == last_row, l));
    let Some((_, first)) = ls.next() else {
        return Some(r);
    };
    let titles: Vec<&str> = first.split_whitespace().collect();
    if titles.is_empty() || !titles.iter().all(|t| SWA_TITLE.is_match(t)) {
        return Some(r);
    }
    // Engines are numbered by row, also when a row has no values.
    let mut row_number = 0;
    for (is_last, line) in ls {
        let Some(row) = SWA_ROW.captures(line) else {
            continue;
        };
        row_number += 1;
        let values = row.get(2).map_or("", |m| m.as_str());
        let mut cells: Vec<&str> = values.split(',').collect();
        // The last row of a cut block: its last value may be cut too,
        // unless a comma closes it.
        if cut && is_last && !values.ends_with(',') {
            cells.pop();
        }
        let engine = row
            .get(1)
            .and_then(|m| num::<u32>(m.as_str()))
            .unwrap_or(row_number);
        for (i, c) in cells.iter().enumerate() {
            let v = c.trim();
            if i < titles.len() && SWA_VALUE.is_match(v) {
                r.param(&format!("ENG {engine} {}", titles[i]), num(v), None);
            }
        }
    }
    Some(r)
}

// --- Boeing 787 LRU configuration ---------------------------------------------
//
//   CFG422002 1 30NOV26 1535 CZ B-1167 CSN320 YPPH/ZGGG BCG4F-45LD-0077 C L
//   LRU Left 5 General Processor Module
//   HW / HWPN 182513-001 / HWML 14 / HWSN 150903903 / SW / LOC ...
// or `TXT Hardware Part Number:` / `TXT 822-2023-101` / `TXT Serial Number:`.
// The unit's ATA reference, page, date and time, airline (IATA), tail,
// flight and route.

re!(
    CFG_HEADER,
    r"^CFG([0-9]{2})([0-9]{2})([0-9]{2}) ([0-9]+) ([0-9]{2})([A-Z]{3})([0-9]{2}) ([0-9]{4}) ([A-Z0-9]{2}) (\S+) (\S+) ([A-Z]{4})/([A-Z]{4})"
);
re!(CFG_LRU, r"^LRU (.+?)\s*$");
re!(CFG_KV, r"^(HWPN|HWML|HWSN)\s+(\S+)$");
re!(
    CFG_TXT_TITLE,
    r"^TXT (Hardware Part Number|Serial Number):\s*$"
);
re!(CFG_TXT_VALUE, r"^TXT (\S+)$");

fn parse_cfg(text: &str) -> Option<MaintenanceReport> {
    let ls = lines(text);
    let h = CFG_HEADER.captures(ls[0])?;
    let name = CFG_LRU.captures(ls.get(1)?)?[1].to_string();
    let mut lru = Lru {
        name,
        ata: Some(format!("{}-{}-{}", &h[1], &h[2], &h[3])),
        ..Default::default()
    };
    let rest: Vec<&str> = ls[2..].iter().map(|l| l.trim()).collect();
    // A report cut at the end of a block ends mid-line.
    let cut = !text.ends_with('\n') && !text.trim_end_matches([' ', '\t']).ends_with(['\r', '\n']);
    let end = if cut {
        rest.len().saturating_sub(1)
    } else {
        rest.len()
    };
    let mut i = 0;
    while i < end {
        let line = rest[i];
        if let Some(kv) = CFG_KV.captures(line) {
            let v = Some(kv[2].to_string());
            match &kv[1] {
                "HWPN" => lru.hardware_part_number = v,
                "HWML" => lru.hardware_mod_level = v,
                _ => lru.hardware_serial_number = v,
            }
        } else if let (Some(t), Some(v)) = (
            CFG_TXT_TITLE.captures(line),
            rest.get(i + 1)
                .filter(|_| i + 1 < end)
                .and_then(|l| CFG_TXT_VALUE.captures(l)),
        ) {
            let value = Some(v[1].to_string());
            if &t[1] == "Serial Number" {
                lru.hardware_serial_number = value;
            } else {
                lru.hardware_part_number = value;
            }
            i += 1;
        }
        i += 1;
    }
    let mut r = MaintenanceReport::new("lru_config", "CFG");
    r.name = Some("LRU Configuration Report".into());
    r.part = num(&h[4]);
    r.tail = Some(h[10].to_string());
    r.flight = Some(h[11].to_string());
    r.departure = Some(h[12].to_string());
    r.arrival = Some(h[13].to_string());
    r.timestamp = (|| {
        utc_epoch(
            num(&h[7])?,
            month_number(&h[6])?,
            num(&h[5])?,
            num(&h[8][0..2])?,
            num(&h[8][2..4])?,
            0,
        )
    })();
    r.lru = Some(lru);
    Some(r)
}

// --- APU start reports ------------------------------------------------------------
//
// Alaska: `APU START REPORT` / `472#APU#30-1123:59:52#-031.5#035799#0.782#`
// (ship, DD-MM and time, a temperature not read yet, altitude, mach; the
// other rows are not read). Qantas: `DEPT:YBBN DEST:YSSY  SID:W0713 FNO: 701
// A/C:N37`.

re!(
    APU_START_ROW,
    r"^[A-Z0-9]+#APU#([0-9]{2})-([0-9]{2})([0-9]{2}):([0-9]{2}):([0-9]{2})#\s*-?[0-9]+\.[0-9]#([0-9]+)#([0-9]?\.[0-9]+)#\s*$"
);
re!(
    APU_START_PAGE,
    r"^DEPT:([A-Z]{4}) DEST:([A-Z]{4})\s+SID:\S+ FNO:\s*(\S+) A/C:\S+"
);

fn parse_apu_start(text: &str) -> Option<MaintenanceReport> {
    let ls = lines(text);
    let second = ls.get(1)?;
    let mut r = MaintenanceReport::new("apu_start", "APU START");
    r.name = Some("APU Start Report".into());
    if let Some(c) = APU_START_ROW.captures(second) {
        // DD-MM without a year: February 29 is allowed (2000 is a leap year).
        let (day, month) = (num::<u32>(&c[1])?, num::<u32>(&c[2])?);
        if (1..=12).contains(&month) && day >= 1 && day <= days_in_month(2000, month) {
            r.day = Some(day);
            r.month = Some(month);
        }
        let clock = format!("{}{}{}", &c[3], &c[4], &c[5]);
        if is_hhmmss(&clock) {
            r.time = hhmmss(&clock);
            r.apu = Some(Apu {
                start: Some(clock),
                ..Default::default()
            });
        }
        r.altitude_ft = num(&c[6]);
        r.param("MACH", num(&c[7]), None);
    } else {
        let c = APU_START_PAGE.captures(second)?;
        r.departure = Some(c[1].to_string());
        r.arrival = Some(c[2].to_string());
        // FNO (c[3]) is not the flight number (701 and 929 were sent on
        // QF519 and QF654).
    }
    Some(r)
}

// --- Slashed Airbus ACMS header ------------------------------------------

// `A01/A32001,1,1/`: the report number, the aircraft type with the report
// number again, part and parts. A02 and the C1TRP weather reports are read
// elsewhere.
re!(
    AIRBUS_SLASHED,
    r"^A([0-9]{2})/(A3[0-9][0-9A-Z])([0-9]{2}),([0-9]),([0-9])/"
);

fn parse_airbus_slashed(text: &str) -> Option<MaintenanceReport> {
    let s = AIRBUS_SLASHED.captures(text)?;
    let body = text[s.get(0)?.end()..].trim_start_matches(['\r', '\n']);
    let b = body.as_bytes();
    if s[1] != s[3] || &s[1] == "02" || body.starts_with("C1TRP") || b.len() < 3 {
        return None;
    }
    if b[0] != b'C' || !(b[1] == b'C' || b[1] == b'1') {
        return None;
    }
    let rep = format!("0{}", &s[1]);
    let mut r = MaintenanceReport::new("airbus_acms", format!("REP{rep}"));
    let standard = standard_title(&s[2], Some(&rep), false);
    r.name = Some(standard.map_or_else(|| format!("Airbus ACMS Report {rep}"), str::to_string));
    r.aircraft_type = Some(s[2].to_string());
    r.part = num(&s[4]);
    r.parts = num(&s[5]);
    airbus_block(&mut r, body);
    if is_narrow_body(&s[2]) {
        crate::airbus_dmu::read(
            &mut r,
            body,
            Some(&rep),
            None,
            is_cut(text),
            standard.is_some(),
        );
    }
    Some(r)
}

// --- 701 engine reports ----------------------------------------------------

re!(ENGINE_701_HEAD, r"^<701>([A-Z]{3})\s*$");
// Tail and flight run together (`CC-BMETAM8165`): the flight is the ICAO
// airline code and number at the end. Then ER, a counter, DDMMYY, HHMMSS,
// departure and arrival.
re!(
    ENGINE_701_ID,
    r"^ ?([A-Z0-9-]+?)([A-Z]{3}[0-9][0-9A-Z]{0,4}) +ER[ 0-9]{4}([0-9]{2})([0-9]{2})([0-9]{2})([0-9]{2})([0-9]{2})([0-9]{2})([A-Z]{4})([A-Z]{4})[0-9]+ ?C +[0-9]+\s*$"
);
re!(SIGNED_INT, r"^ *-?[0-9]+$");

/// Header, then the first data line: altitude (5), a field not read (4),
/// Mach in thousandths (3), TAT in tenths (4), latitude (7) and longitude
/// (8) in ten-thousandths of a degree.
fn parse_engine_701(text: &str) -> Option<MaintenanceReport> {
    let ls = lines(text);
    if !ENGINE_701_HEAD.is_match(ls.first()?) {
        return None;
    }
    let m = ENGINE_701_ID.captures(ls.get(1)?)?;
    let mut r = MaintenanceReport::new("engine_report", "701");
    r.name = Some("Engine Report <701>".to_string());
    r.tail = Some(m[1].to_string());
    r.flight = Some(m[2].to_string());
    r.departure = Some(m[9].to_string());
    r.arrival = Some(m[10].to_string());
    let n = |i: usize| num::<u32>(&m[i]);
    r.timestamp = (|| utc_epoch(num(&m[5])?, n(4)?, n(3)?, n(6)?, n(7)?, n(8)?))();
    let data = ls
        .get(2)
        .map(|l| l.strip_prefix(' ').unwrap_or(l))
        .unwrap_or("");
    let field = |from: usize, to: usize| -> Option<f64> {
        let v = data.get(from..to)?;
        SIGNED_INT.is_match(v).then(|| v.trim().parse().ok())?
    };
    if let (Some(alt), Some(mach), Some(tat), Some(lat), Some(lon)) = (
        field(0, 5),
        field(9, 12),
        field(12, 16),
        field(16, 23),
        field(23, 31),
    ) {
        let (lat, lon) = (lat / 10000.0, lon / 10000.0);
        if lat.abs() <= 90.0 && lon.abs() <= 180.0 {
            r.altitude_ft = Some(alt as i64);
            r.latitude = Some(lat);
            r.longitude = Some(lon);
            r.param("MACH", Some(mach / 1000.0), None);
            r.param("TAT", Some(tat / 10.0), Some("C"));
        }
    }
    Some(r)
}

// --- Answers sent to a ground address (`/BLVBOCR.`) ------------------------

re!(DOWNLINK_HEAD, r"^/[A-Z0-9]{7}\.[ \t]*\r?\n");
re!(
    CMC_PAGE_A,
    r"^\s*A RPT([0-9]+)\s+PG([0-9]+)\s+L-(.+?) REAL\s*$"
);
re!(
    CMC_PAGE_B,
    r"^\s*B \.?([A-Z0-9-]{2,8}) ([0-9]{2})([A-Z]{3})([0-9]{2}) ([0-9]{2})([0-9]{2}) ([A-Z0-9]+)\s+([A-Z]{4})/([A-Z]{4}) (\S+) (\S+)\s+([A-Z]{2})\s*$"
);
re!(
    FAULT_LIST_TITLE,
    r"^ACARS FAULT LIST \((.+?)\) PG ([0-9]+)\s*$"
);
re!(
    FAULT_LIST_SENT,
    r"^([0-9]{3})\s+([0-9]{2})([A-Z]{3}) ([0-9]{2})([0-9]{2}) [0-9]+\s*$"
);
re!(
    FAULT_LIST_ENTRY,
    r"^([A-Z0-9-]+)//([0-9]{2}[A-Z]{3})//([0-9]{4})//[0-9]+//[0-9]+//(.*)$"
);

/// A 747-8 CMC real-time parameter page (the rows are not read) or a 717
/// fault list (reporting system, date, time, two numbers not read, then its
/// faults separated by `//` until a blank line; no year).
fn parse_downlink(text: &str) -> Option<MaintenanceReport> {
    let head = DOWNLINK_HEAD.find(text)?;
    let ls = lines(&text[head.end()..]);
    let first = ls.iter().position(|l| !l.trim().is_empty())?;
    if let Some(a) = CMC_PAGE_A.captures(ls[first]) {
        let b = CMC_PAGE_B.captures(ls.get(first + 1)?)?;
        let mut r = MaintenanceReport::new("cmc_parameters", format!("RPT{}", &a[1]));
        r.name = Some(format!("Real-Time Parameters: {}", &a[3]));
        r.part = num(&a[2]);
        r.phase = Some(b[12].to_string());
        r.tail = Some(b[1].to_string());
        r.flight = Some(b[7].to_string());
        r.departure = Some(b[8].to_string());
        r.arrival = Some(b[9].to_string());
        let n = |i: usize| num::<u32>(&b[i]);
        r.timestamp = (|| utc_epoch(num(&b[4])?, month_number(&b[3])?, n(2)?, n(5)?, n(6)?, 0))();
        return Some(r);
    }
    let title = FAULT_LIST_TITLE.captures(ls[first])?;
    let sent = FAULT_LIST_SENT.captures(ls.get(first + 1)?)?;
    let month = month_number(&sent[3])?;
    let mut r = MaintenanceReport::new("fault_list", title[1].to_string());
    r.name = Some(format!("Fault List ({})", title_case(&title[1])));
    r.aircraft_type = Some(format!("B{}", &sent[1]));
    r.part = num(&title[2]);
    r.day = num(&sent[2]);
    r.month = Some(month);
    if num::<u32>(&sent[4]).is_some_and(|h| h < 24) && num::<u32>(&sent[5]).is_some_and(|m| m < 60)
    {
        r.time = Some(format!("{}:{}:00", &sent[4], &sent[5]));
    }
    let mut entry: Option<(String, String, String)> = None;
    for line in &ls[first + 2..] {
        let l = line.trim();
        if l.is_empty() {
            entry = None;
            continue;
        }
        // Nothing after the end marker is a fault.
        if l == "END OF RPT" {
            break;
        }
        let rest = if let Some(e) = FAULT_LIST_ENTRY.captures(l) {
            entry = Some((e[1].to_string(), e[2].to_string(), e[3].to_string()));
            e.get(4).map_or("", |m| m.as_str())
        } else if entry.is_some() {
            l
        } else {
            continue;
        };
        let Some((system, date, time)) = &entry else {
            continue;
        };
        for t in rest.split("//").map(str::trim).filter(|t| !t.is_empty()) {
            r.faults.push(Fault {
                kind: "fault",
                description: Some(t.to_string()),
                reported_by: vec![system.clone()],
                date: Some(date.clone()),
                time: Some(time.clone()),
                ..Default::default()
            });
        }
    }
    Some(r)
}

// --- Headerless MDC pages ----------------------------------------------------

re!(
    COLUMN_LINE,
    r"^\s*[A-Z][A-Z0-9 /().+,=-]*?[A-Z0-9)]\s{2,}\S"
);
re!(MDC_LEG_LINE, r"^LEG:\s*([0-9]+)\s*(.*?)\s*$");
// A block boundary rarely falls on a line start, so a first row that looks
// complete is often the tail of a longer name (`AL AIR TEMP` from `TOTAL AIR
// TEMP`). It counts only when it starts the way MDC names do: an engine or
// wheel side, or APU.
re!(
    MDC_NAME_START,
    r"^\s*(L|R|LA|RA|LB|RB|LOB|LIB|ROB|RIB|APU) "
);
re!(DASHES, r"^-{3,}\s*$");

/// The later ACARS blocks of a long MDC parameter page (SYSTEM PARAMETERS,
/// ENGINE TREND, engine exceedance), sent without the page header. They have
/// no preamble, so the caller tries this last. Read when at least 80% of the
/// lines are laid out as `NAME   value` (numeric or not) and either four or
/// more such lines after the first, three of them numeric with a unit, or
/// three or more numeric lines named for an engine or wheel side (`L N1`,
/// `RA FLEX DELTA 4`), two of them with a unit; or two with units when every
/// line is laid out that way; or four such lines without units (FLEX DELTA
/// counters). A `LEG:05651  DATE:01DEC26 TIME:00:00` line and the dashes
/// under it count as part of the page. Same rules as acars-decoder-typescript
/// `parseMdcContinuation`.
pub fn parse_mdc_continuation(text: &str) -> Option<MaintenanceReport> {
    parse_mdc_parameter_continuation(text).or_else(|| parse_mdc_fault_continuation(text))
}

fn parse_mdc_parameter_continuation(text: &str) -> Option<MaintenanceReport> {
    let ls = lines(text);
    let first = ls.first()?;
    let whole_first = MDC_LEG_LINE.is_match(first)
        || ((MDC_PARAM.is_match(first) || COLUMN_LINE.is_match(first))
            && MDC_NAME_START.is_match(first));
    let start = usize::from(!whole_first);
    let cut = !text.trim_end_matches([' ', '\t']).ends_with(['\r', '\n']);
    let end = if cut { ls.len() - 1 } else { ls.len() };
    let mut r = MaintenanceReport::new("mdc", "");
    r.name = Some("MDC Report (continued)".to_string());
    let (mut count, mut columns) = (0usize, 0usize);
    for line in ls.get(start..end)? {
        if line.trim().is_empty() || DASHES.is_match(line) {
            continue;
        }
        if let Some(l) = MDC_LEG_LINE.captures(line) {
            r.leg = Some(l[1].to_string());
            continue;
        }
        count += 1;
        if COLUMN_LINE.is_match(line) {
            columns += 1;
        }
        if let Some(p) = MDC_PARAM.captures(line) {
            r.param(
                &p[1].split_whitespace().collect::<Vec<_>>().join(" "),
                num(&p[2]),
                p.get(3).map(|u| u.as_str()),
            );
        }
    }
    // MDC pages give a unit on nearly every value; Airbus ACMS pages, which
    // look alike, give none.
    let with_unit = r.parameters.iter().filter(|p| p.unit.is_some()).count();
    let sided: Vec<&Parameter> = r
        .parameters
        .iter()
        .filter(|p| MDC_NAME_START.is_match(&p.name) && !p.name.starts_with("APU "))
        .collect();
    let sided_with_unit = sided.iter().filter(|p| p.unit.is_some()).count();
    let laid_out = columns > 0 && columns * 10 >= count * 8;
    let general = with_unit >= 3 && columns >= 4;
    let engine_sides = (sided.len() >= 3 && sided_with_unit >= 2)
        || (sided_with_unit >= 2 && columns == count)
        || sided.len() >= 4;
    (laid_out && (general || engine_sides)).then_some(r)
}

re!(
    MDC_FAULT_LRU,
    r"^\s+(\S.*?)\s{2,}([A-Z0-9-]+)\s+([0-9][0-9][A-Za-z]{3}[0-9]{4})\s*$"
);
re!(
    MDC_FAULT_STATUS,
    r"^\s+(\S.*?)\s{2,}([0-9]{4,5})\s+([0-9][0-9]:[0-9][0-9])\s*$"
);
re!(MDC_INTERMITTENT, r"^\s*INTERMITNT:\s*[0-9]+");
re!(MDC_EQUATION, r"^\s*Equation ID:\s*(\S+)\s*$");
re!(
    MDC_DIAG_TITLE,
    r"^\s*(LRU DIAGNOSTIC DATA|LRU NAME\s+DATA|DATA USED TO DETERMINE MESSAGE|ATA/LRU/STATUS/.*|FAULT MESSAGE/STORAGE.*)\s*$"
);
// `  350A  ACSC 1               100000`: label, LRU and the raw word.
re!(
    MDC_DIAG_ROW,
    r"^\s+[0-9]{3}[A-Z]?\s+\S.*?\s{2,}[0-9A-F]{6}\s*$"
);
// The end of an ATA line cut at the block start: `1-61 TEMPERATURE CONTROL`.
re!(
    MDC_CUT_ATA,
    r"^(?:A?TA ?)?[0-9]{0,2}-[0-9]{2}\s+([A-Z][A-Z0-9 /().,&-]*?)\s*$"
);
re!(BLANK_OR_DASHES, r"^[-\s]+$");

/// The later ACARS blocks of a Bombardier MDC fault page (fault history,
/// current faults), sent without the page header. Faults are read as on a
/// whole page; one that started in the previous block keeps only what this
/// block shows. Only read with two or more lines that only MDC fault pages
/// carry (ATA, LRU with date, status with leg and time, INTERMITNT, Equation
/// ID, diagnostic titles; every two diagnostic rows count as one, up to two),
/// and at least 60% of the lines recognised. Same rules as
/// acars-decoder-typescript `parseMdcFaultContinuation`.
fn parse_mdc_fault_continuation(text: &str) -> Option<MaintenanceReport> {
    let ls = lines(text);
    let strong = |line: &str| {
        MDC_ATA.is_match(line)
            || MDC_INTERMITTENT.is_match(line)
            || MDC_EQUATION.is_match(line)
            || MDC_DIAG_TITLE.is_match(line)
    };
    let first = *ls.first()?;
    let start = usize::from(!strong(first));
    let cut = !text.trim_end_matches([' ', '\t']).ends_with(['\r', '\n']);
    let end = if cut { ls.len() - 1 } else { ls.len() };
    let mut faults: Vec<Fault> = Vec::new();
    // Next line expected after the ATA line: 1 LRU, 2 status, 3 message.
    let mut fault_line = 0u8;
    if start == 1 {
        // A cut ATA line still names the system; its chapter is lost.
        if let Some(c) = MDC_CUT_ATA.captures(first) {
            faults.push(Fault {
                kind: "fault",
                system: Some(c[1].to_string()),
                ..Default::default()
            });
            fault_line = 1;
        }
    }
    let (mut in_diag, mut count, mut known, mut marks, mut diag_rows) =
        (false, 0usize, 0usize, 0usize, 0usize);
    fn orphan(faults: &mut Vec<Fault>) -> &mut Fault {
        if faults.is_empty() {
            faults.push(Fault {
                kind: "fault",
                ..Default::default()
            });
        }
        faults.last_mut().unwrap()
    }
    let body = ls.get(start..end)?;
    for (i, line) in body.iter().enumerate() {
        let line = *line;
        if line.trim().is_empty() || BLANK_OR_DASHES.is_match(line) {
            continue;
        }
        count += 1;
        if let Some(a) = MDC_ATA.captures(line) {
            faults.push(Fault {
                kind: "fault",
                ata_chapter: Some(a[1].to_string()),
                ata: Some(format!("{}-{}", &a[1], &a[2])),
                system: Some(a[3].to_string()),
                ..Default::default()
            });
            fault_line = 1;
            in_diag = false;
            known += 1;
            marks += 1;
            continue;
        }
        if MDC_DIAG_TITLE.is_match(line) {
            if line.contains("LRU") || line.contains("DATA USED") {
                in_diag = true;
            }
            known += 1;
            marks += 1;
            continue;
        }
        if let Some(e) = MDC_EQUATION.captures(line) {
            orphan(&mut faults).code = Some(e[1].to_string());
            in_diag = true;
            fault_line = 0;
            known += 1;
            marks += 1;
            continue;
        }
        if MDC_INTERMITTENT.is_match(line) {
            orphan(&mut faults);
            fault_line = 0;
            known += 1;
            marks += 1;
            continue;
        }
        if MDC_DIAG_ROW.is_match(line) && (in_diag || fault_line == 0) {
            diag_rows += 1;
            known += 1;
            continue;
        }
        if in_diag {
            continue;
        }
        // Right after the ATA line the component id and date may be
        // missing; elsewhere the date must be there.
        let dated = MDC_FAULT_LRU.captures(line);
        let is_dated = dated.is_some();
        let lru = dated.or_else(|| (fault_line == 1).then(|| MDC_LRU.captures(line)).flatten());
        if let Some(l) = lru.filter(|_| fault_line == 1 || faults.is_empty()) {
            let f = orphan(&mut faults);
            f.lru = Some(l[1].to_string());
            f.date = l.get(3).map(|d| d.as_str().to_string());
            fault_line = 2;
            known += 1;
            marks += usize::from(is_dated);
            continue;
        }
        let timed = MDC_FAULT_STATUS.captures(line);
        let is_timed = timed.is_some();
        let status = timed.or_else(|| {
            (fault_line == 2)
                .then(|| MDC_STATUS.captures(line))
                .flatten()
        });
        if let Some(st) = status.filter(|_| fault_line <= 2) {
            let f = orphan(&mut faults);
            f.status = Some(st[1].to_string());
            f.time = st.get(3).map(|t| t.as_str().to_string());
            fault_line = 3;
            known += 1;
            marks += usize::from(is_timed);
            continue;
        }
        // The fault message follows the status line, or comes right before
        // the INTERMITNT line on a fault whose status was in the previous
        // block.
        let next = body[i + 1..]
            .iter()
            .chain(ls.get(end..).unwrap_or_default())
            .find(|l| !l.trim().is_empty())
            .copied()
            .unwrap_or("");
        let indented = line.starts_with([' ', '\t']) && !line.trim().is_empty();
        if indented && (fault_line == 3 || (fault_line == 0 && MDC_INTERMITTENT.is_match(next))) {
            let f = orphan(&mut faults);
            if f.description.is_none() {
                f.description = Some(line.trim().to_string());
                fault_line = 4;
                known += 1;
                continue;
            }
        }
    }
    marks += (diag_rows / 2).min(2);
    if marks < 2 || known * 10 < count * 6 {
        return None;
    }
    let mut r = MaintenanceReport::new("mdc", "");
    r.name = Some("MDC Report (continued)".to_string());
    r.faults = faults;
    Some(r)
}

// --- Round 6 layouts (latest 50,000 messages, 2026-12-08) -------------------
//
// Port of acars-decoder-typescript `lib/utils/maintenance_reports.ts`; both
// read `tests/fixtures/maintenance-round6-fixtures.json`. Only the headers
// are read; body values are not named yet.

/// Flight phase names of the ACMS phase codes that are known.
fn report_phase_name(code: &str) -> Option<&'static str> {
    match code {
        "TR" | "TO" => Some("Takeoff"),
        "CL" => Some("Climb"),
        "ER" => Some("Cruise"),
        _ => None,
    }
}

fn named_acms(report: &str, phase: Option<&str>) -> String {
    match phase.and_then(report_phase_name) {
        Some(p) => format!("ACMS {report} {p}"),
        None => format!("ACMS {report}"),
    }
}

/// DDMMYY + HHMMSS; two-digit years outside 2020-2039 are not dates (an
/// Emirates SS0340 sends `240746` in the date's place on some legs).
fn ddmmyy(date: &str, time: &str) -> Option<i64> {
    let year: i64 = num(date.get(4..6)?)?;
    if !(20..=39).contains(&year) {
        return None;
    }
    utc_epoch(
        2000 + year,
        num(date.get(2..4)?)?,
        num(date.get(0..2)?)?,
        num(time.get(0..2)?)?,
        num(time.get(2..4)?)?,
        num(time.get(4..6)?)?,
    )
}

// `<nnn>XXX` engine reports (not `<701>`): tail and flight run together,
// then phase, counter, DDMMYY hhmmss, route; or route, DDMMYY hhmmss,
// counter, phase.
re!(
    ENGINE_REPORT,
    r"^<([0-9]{3})>([A-Z]{3})([0-9]?)((?:\s+[0-9]{1,2})?)\s+([A-Z0-9][A-Z0-9-]*?)([A-Z]{3}[0-9][0-9A-Z]{0,4})\s+(?:([A-Z]{2})\s*([0-9]{0,4}?)([0-9]{6})([0-9]{6})\s*([A-Z]{4})([A-Z]{4})|([A-Z]{4})([A-Z]{4})([0-9]{6})([0-9]{6})\s*([0-9]{1,4})([A-Z]{2}))"
);

fn parse_engine_report(text: &str) -> Option<MaintenanceReport> {
    let m = ENGINE_REPORT.captures(text)?;
    if &m[1] == "701" {
        return None;
    }
    let first = m.get(7).is_some();
    let g = |i: usize| m.get(i).map(|x| x.as_str()).unwrap_or("");
    let (phase, date, time, dep, arr) = if first {
        (g(7), g(9), g(10), g(11), g(12))
    } else {
        (g(18), g(15), g(16), g(13), g(14))
    };
    let mut r = MaintenanceReport::new("engine_report", &m[1]);
    r.name = Some(format!("Engine Report <{}>", &m[1]));
    r.phase = Some(phase.to_string());
    r.tail = Some(m[5].to_string());
    r.flight = Some(m[6].to_string());
    r.departure = Some(dep.to_string());
    r.arrival = Some(arr.to_string());
    r.timestamp = ddmmyy(date, time);
    Some(r)
}

// Boeing 777/787 ACMS reports named `<report><variant>_<n>`.
re!(
    SS_REPORT,
    r"^(SS[0-9]{4})([A-Z]{1,2})_([0-9]*)\s+([A-Z0-9][A-Z0-9-]{2,7})\s+([A-Z]{3}[0-9][0-9A-Z]{0,4}?)([A-Z]{4})([A-Z]{4})([0-9]{6})([0-9]{6})([A-Z]{2})"
);
re!(
    AHM_REPORT,
    r"^(AHM[0-9]{3})([A-Z]{1,2})_([0-9]+)([A-Z][A-Z0-9-]{2,7})\s+([A-Z]{3}[0-9][0-9A-Z]{0,4})\s+([0-9]+)([A-Z]{4})([A-Z]{4})"
);
re!(
    EB_REPORT,
    r"^(EB[0-9]{4})([A-Z]{1,2})_([0-9]*)\s+([0-9]+)\s+([A-Z0-9][A-Z0-9-]*?)([A-Z]{3}[0-9][0-9A-Z]{0,4})\s+([A-Z]{2})\s*([0-9]{0,4}?)([0-9][0-9])/([0-9][0-9])/([0-9][0-9])([0-9][0-9]):([0-9][0-9]):([0-9][0-9])"
);

fn parse_named_acms(text: &str) -> Option<MaintenanceReport> {
    if let Some(m) = SS_REPORT.captures(text) {
        let mut r = MaintenanceReport::new("boeing_acms", &m[1]);
        r.name = Some(named_acms(&m[1], Some(&m[10])));
        r.phase = Some(m[10].to_string());
        r.tail = Some(m[4].to_string());
        r.flight = Some(m[5].to_string());
        r.departure = Some(m[6].to_string());
        r.arrival = Some(m[7].to_string());
        r.timestamp = ddmmyy(&m[8], &m[9]);
        return Some(r);
    }
    if let Some(m) = AHM_REPORT.captures(text) {
        let mut r = MaintenanceReport::new("boeing_acms", &m[1]);
        r.name = Some(named_acms(&m[1], None));
        r.tail = Some(m[4].to_string());
        r.flight = Some(m[5].to_string());
        r.departure = Some(m[7].to_string());
        r.arrival = Some(m[8].to_string());
        return Some(r);
    }
    let m = EB_REPORT.captures(text)?;
    let mut r = MaintenanceReport::new("boeing_acms", &m[1]);
    r.name = Some(named_acms(&m[1], Some(&m[7])));
    r.phase = Some(m[7].to_string());
    r.tail = Some(m[5].to_string());
    r.flight = Some(m[6].to_string());
    r.timestamp = ddmmyy(
        &format!("{}{}{}", &m[9], &m[10], &m[11]),
        &format!("{}{}{}", &m[12], &m[13], &m[14]),
    );
    Some(r)
}

// Alaska B07B, and the second block of a Southwest B43C (it starts inside
// `OFFOFFAUTOAUTOCLOSED110001ON ON`, four characters later when the head
// was sent behind `#DFB`).
re!(
    B07B,
    r"^B07B\s*([0-9]?)([A-Z][A-Z0-9-]{2,7})\s+([0-9]{1,4})\s*([A-Z]{4})([A-Z]{4})([A-Z]{2})([0-9]{6})([0-9]{6})"
);
re!(B43C_CONTINUED, r"^(?:FAUTOAUTOCLOSED|SED)([0-9]{6})ON ON");
re!(
    SOFTWARE_PART,
    r"([A-Z]{3}[0-9A-Z]{2}-[A-Z][0-9]{3}-[0-9]{4})"
);

fn parse_737_acms(text: &str) -> Option<MaintenanceReport> {
    if let Some(m) = B07B.captures(text) {
        let mut r = MaintenanceReport::new("boeing_ahm", "B07B");
        r.name = Some(named_acms("B07B", Some(&m[6])));
        r.phase = Some(m[6].to_string());
        r.tail = Some(m[2].to_string());
        r.flight = Some(m[3].to_string());
        r.departure = Some(m[4].to_string());
        r.arrival = Some(m[5].to_string());
        r.timestamp = ddmmyy(&m[7], &m[8]);
        let rest = &text[m.get(0)?.end()..];
        r.software = SOFTWARE_PART.captures(rest).map(|c| c[1].to_string());
        return Some(r);
    }
    B43C_CONTINUED.is_match(text).then(|| {
        let mut r = MaintenanceReport::new("boeing_ahm", "B43C");
        r.name = Some("ACMS B43C Cruise (continued)".to_string());
        r.part = Some(2);
        r
    })
}

// Airbus A220 CSV reports: report and version, serial, blank, tail, a part
// number and three fields not read, route, hh:mm:ss, YYYY:MM:DD, flight.
// R715 ends with the position in decimal degrees.
re!(
    A220,
    r"^R([0-9]{3})V([0-9]{4}),([0-9]*),([^,]*),\s*([A-Z0-9-]{3,8}),([^,]*),([^,]*),([^,]*),([^,]*),([A-Z]{4}),([A-Z]{4}),([0-9][0-9]):([0-9][0-9]):([0-9][0-9]),([0-9]{4}):([0-9][0-9]):([0-9][0-9]),([^,]*),"
);
re!(
    A220_POSITION,
    r",(-?[0-9]{1,2}\.[0-9]{3,6}),(-?[0-9]{1,3}\.[0-9]{3,6}),?:?\s*$"
);

fn parse_a220(text: &str) -> Option<MaintenanceReport> {
    let m = A220.captures(text)?;
    let report = format!("R{}", &m[1]);
    let mut r = MaintenanceReport::new("a220_acms", report.clone());
    r.name = Some(format!("A220 ACMS Report {report}"));
    r.tail = Some(m[5].to_string());
    r.departure = Some(m[10].to_string());
    r.arrival = Some(m[11].to_string());
    let flight = m[18].trim();
    if !flight.is_empty()
        && flight.len() <= 8
        && flight
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
        && !flight.bytes().all(|b| b == b'0')
    {
        r.flight = Some(flight.to_string());
    }
    let n = |i: usize| num::<u32>(&m[i]);
    r.timestamp = (|| utc_epoch(num(&m[15])?, n(16)?, n(17)?, n(12)?, n(13)?, n(14)?))();
    let rest = &text[m.get(0)?.end()..];
    // Only R715 has been seen ending with a position.
    let pos = if report == "R715" {
        A220_POSITION.captures(rest)
    } else {
        None
    };
    if let Some(p) = pos {
        let (lat, lon): (f64, f64) = (num(&p[1])?, num(&p[2])?);
        if lat.abs() <= 90.0 && lon.abs() <= 180.0 && (lat != 0.0 || lon != 0.0) {
            r.latitude = Some(lat);
            r.longitude = Some(lon);
        }
    }
    Some(r)
}

// Embraer E-Jet `MM<hhmmss><MMDD>` reports: then a three-letter code and
// lines of values, or three digits and a position (`11854.81313/-1.86531`).
re!(
    EMBRAER_MM,
    r"^MM([0-9]{2})([0-9]{2})([0-9]{2})([0-9]{2})([0-9]{2})"
);
re!(EMBRAER_MM_NEXT, r"^(?:[A-Z]{3}\s|[0-9]{3}-?[0-9]{1,2}\.)");
re!(
    EMBRAER_MM_POSITION,
    r"^([0-9]{3})(-?[0-9]{1,2}\.[0-9]{3,6})/(-?[0-9]{1,3}\.[0-9]{3,6})"
);

fn parse_embraer_mm(text: &str) -> Option<MaintenanceReport> {
    let m = EMBRAER_MM.captures(text)?;
    let v: Vec<u32> = (1..=5).map(|i| num(&m[i])).collect::<Option<_>>()?;
    // No year is sent: 2000 is a leap year, so February 29 is allowed.
    if v[0] > 23 || v[1] > 59 || v[2] > 59 || utc_epoch(2000, v[3], v[4], 0, 0, 0).is_none() {
        return None;
    }
    let rest = &text[m.get(0)?.end()..];
    if !EMBRAER_MM_NEXT.is_match(rest) {
        return None;
    }
    let mut r = MaintenanceReport::new("embraer_mm", "MM");
    r.name = Some("Embraer MM Report".to_string());
    r.month = Some(v[3]);
    r.day = Some(v[4]);
    r.time = hhmmss(&format!("{}{}{}", &m[1], &m[2], &m[3]));
    if let Some(p) = EMBRAER_MM_POSITION.captures(rest) {
        let (lat, lon): (f64, f64) = (num(&p[2])?, num(&p[3])?);
        if lat.abs() <= 90.0 && lon.abs() <= 180.0 && (lat != 0.0 || lon != 0.0) {
            r.latitude = Some(lat);
            r.longitude = Some(lon);
        }
    }
    Some(r)
}

// Air France `OP DATAFUEL` (hhmm and altitude, the fuel values not named)
// and `OP FUELPROBES` (not read).
re!(FUEL_REPORT, r"^OP (DATAFUEL|FUELPROBES)(?:\s|$)");

fn parse_fuel_report(text: &str) -> Option<MaintenanceReport> {
    let m = FUEL_REPORT.captures(text)?;
    let datafuel = &m[1] == "DATAFUEL";
    let mut r = MaintenanceReport::new("fuel_report", &m[1]);
    r.name = Some(
        if datafuel {
            "Fuel Data Report"
        } else {
            "Fuel Probes Report"
        }
        .to_string(),
    );
    if datafuel {
        let mut words = text[m.get(0)?.end()..].split_whitespace();
        if let (Some(hhmm), Some(alt)) = (words.next(), words.next()) {
            let clock = format!("{hhmm}00");
            if hhmm.len() == 4 && is_hhmmss(&clock) {
                r.time = hhmmss(&clock);
                // Same window as the Southwest snapshot: anything else is
                // another column.
                r.altitude_ft = num::<i64>(alt).filter(|a| (-2000..=60000).contains(a));
            }
        }
    }
    Some(r)
}

/// One door open or close time from a doors page.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct DoorEvent {
    pub door: String,
    /// `open` or `closed`.
    pub state: &'static str,
    /// Day of the month as sent.
    pub day: u32,
    /// HHMMSS
    pub time: String,
}

// Emirates doors page: up to five DD,hh:mm:ss times per door and state.
re!(DOORS_TITLE, r"^<REP([0-9]{3}[A-Z]?) (.+?)>");
re!(
    DOOR_LINE,
    r"\b([LR][0-9]|[A-Z]{2,5}) DOOR (OPEN|CLOSED)\s*:"
);
re!(DOOR_TIME, r"([0-9]{2}),([0-9]{2}):([0-9]{2}):([0-9]{2})");
re!(DOORS_DATE, r"DATE:([0-9]{2})-([0-9]{2})-([0-9]{2})");

fn parse_doors_page(text: &str) -> Option<MaintenanceReport> {
    let t = DOORS_TITLE.captures(text)?;
    if !t[2].contains("DOOR") {
        return None;
    }
    let mut r = MaintenanceReport::new("door_report", format!("REP{}", &t[1]));
    r.name = Some(title_case(&t[2]));
    let marks: Vec<_> = DOOR_LINE.captures_iter(text).collect();
    for (i, mark) in marks.iter().enumerate() {
        let start = mark.get(0)?.end();
        let end = marks
            .get(i + 1)
            .and_then(|n| n.get(0))
            .map_or(text.len(), |n| n.start());
        for tm in DOOR_TIME.captures_iter(&text[start..end]) {
            let clock = format!("{}{}{}", &tm[2], &tm[3], &tm[4]);
            let day: u32 = num(&tm[1])?;
            if !is_hhmmss(&clock) || !(1..=31).contains(&day) {
                continue;
            }
            r.doors.push(DoorEvent {
                door: mark[1].to_string(),
                state: if &mark[2] == "OPEN" { "open" } else { "closed" },
                day,
                time: clock,
            });
        }
    }
    // A title alone does not make a doors page.
    if r.doors.is_empty() {
        return None;
    }
    if let Some(d) = DOORS_DATE.captures(text) {
        let (day, month, year): (u32, u32, i32) = (num(&d[1])?, num(&d[2])?, num(&d[3])?);
        if utc_epoch(2000 + i64::from(year), month, day, 0, 0, 0).is_some() {
            r.year = Some(2000 + year);
            r.day = Some(day);
            r.month = Some(month);
        }
    }
    Some(r)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mdc_engine_trend_skips_the_cut_line() {
        let text =
            "PAGE 00001\nMDC REPORT: ENGINE TREND   \r\nWRITE OPTION: ACARS AUTO          \r\n\
            FILENAME: AC15435B.ETD \r\nTIME: 21:23 \r\nDATE: 30Nov2026 \r\n\
            MDC APPLICATION PN: 832-6207-426 \r\nMDC TABLES PN:      810-0042-115 \r\n\n\r\n\
            LEG:16073  DATE:30NOV26 TIME:21:22  \r\n\n------------------------------------\r\n\
            L N1                      82.1 %    \r\nL ITT                      720 C    \r\n\
            L FUEL FLOW               1";
        let r = parse(text).unwrap();
        assert_eq!(r.family, "mdc");
        assert_eq!(r.name.as_deref(), Some("MDC Engine Trend"));
        assert_eq!(r.timestamp, Some(1_796_073_780)); // 2026-11-30T21:23:00Z
        assert_eq!(r.parameters.len(), 2);
        assert_eq!(
            r.parameters[0],
            Parameter {
                name: "L N1".into(),
                value: 82.1,
                unit: Some("%".into()),
                code: None,
                line: None,
                tentative: None,
            }
        );
        assert_eq!(r.parameters[1].value, 720.0);
    }

    #[test]
    fn mdc_faults() {
        let text = "MDC REPORT: CURRENT FAULTS\r\nFILENAME: AC15428L.CFM \r\nTIME: 16:57 \r\n\
            DATE: 30Nov2026 \r\n\r\n   ATA/LRU/STATUS/FAULT MESSAGE\r\n-----------------------------------\r\n\
            ATA33-42 NAVIGATION LIGHTS         \r\n R SEC NAV LT       DS26   \r\n  FAILED/WIRING      \r\n\
            \x20 BULB FAILED/OPEN CIRCUIT          \r\nEquation ID: B1-007838   \r\n\r\n\
            \x20       LRU DIAGNOSTIC DATA\r\n  252   AIRCRAFT DISCR L     084001\r\n";
        let r = parse(text).unwrap();
        assert_eq!(
            r.faults,
            vec![Fault {
                kind: "fault",
                code: Some("B1-007838".into()),
                ata_chapter: Some("33".into()),
                ata: Some("33-42".into()),
                system: Some("NAVIGATION LIGHTS".into()),
                lru: Some("R SEC NAV LT".into()),
                status: Some("FAILED/WIRING".into()),
                description: Some("BULB FAILED/OPEN CIRCUIT".into()),
                ..Default::default()
            }]
        );
    }

    #[test]
    fn plf() {
        let text =
            "PLF 1 01DEC26 1151 QR A7-BIA QTR51F OTHH/EGPH BCG47-45LD-0080 C L 0457 01DEC26\r\n\
            FDE 34211500 A 1010 01DEC26\r\nMSG 3420113 A 0901 01DEC26 ER I 3 PL\r\n\
            DB LEFT AHRU SENSOR\r\nFRC 35322  \r\nEOR";
        let r = parse(text).unwrap();
        assert_eq!(r.tail.as_deref(), Some("A7-BIA"));
        assert_eq!(r.flight.as_deref(), Some("QTR51F"));
        assert_eq!(r.departure.as_deref(), Some("OTHH"));
        assert_eq!(r.timestamp, Some(1_796_125_860)); // 2026-12-01T11:51:00Z
        assert_eq!(r.faults.len(), 2);
        assert_eq!(r.faults[0].kind, "fde");
        assert_eq!(r.faults[1].system.as_deref(), Some("Navigation"));
        assert_eq!(r.faults[1].lru.as_deref(), Some("LEFT AHRU SENSOR"));
    }

    #[test]
    fn fde_list() {
        let r = parse("FDE1722401130ABZ\n17203907301   0   0\n17204507310   0   0\n").unwrap();
        assert_eq!(r.time.as_deref(), Some("17:22:40"));
        assert_eq!((r.month, r.day), (Some(11), Some(30)));
        assert_eq!(r.faults.len(), 2);
        assert_eq!(r.faults[1].code.as_deref(), Some("07310"));
    }

    #[test]
    fn apm() {
        let text = "B03A     \r\nAPM     N47569          UAL1385 KIADKLAX011226070620,737789     ,BCG3AL2000002,\
            .776,,448.8,269.2,,,-26.68,,,33989,,,168073,,,2592,2598,,, 84.76, 84.77,,, 2.8,352.7,,,\
            0,0,,0,0,,0,0,0,0,0,0,,, 38.1748,,,-103.3712,,,-101.59\r\n";
        let r = parse(text).unwrap();
        assert_eq!(r.tail.as_deref(), Some("N47569"));
        assert_eq!(r.aircraft_type.as_deref(), Some("737789"));
        assert_eq!(r.timestamp, Some(1_796_108_780)); // 2026-12-01T07:06:20Z
        assert_eq!(r.altitude_ft, Some(33989));
        assert_eq!((r.latitude, r.longitude), (Some(38.1748), Some(-103.3712)));
        let names: Vec<&str> = r.parameters.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "MACH",
                "TAS",
                "CAS",
                "TAT",
                "GROSS WEIGHT",
                "ENG 1 FUEL FLOW",
                "ENG 2 FUEL FLOW",
                "ENG 1 N1",
                "ENG 2 N1"
            ]
        );
    }

    #[test]
    fn acmf_and_boeing_acms() {
        let r = parse(
            "ACMF230_CRUISE_20261201102500S.CSV\nACMF SNAPSHOT REPORT 2026DEC01 10:25:01\nA/C N307LH\n",
        )
        .unwrap();
        assert_eq!(r.report, "ACMF230");
        assert_eq!(r.name.as_deref(), Some("ACMF230 Cruise"));
        assert_eq!(r.tail.as_deref(), Some("N307LH"));

        let r =
            parse("ACM01ACM221ASB-16732 EVA272  RPLLRCTP011226  71CL053813 65803103EVA77P30\r\n")
                .unwrap();
        assert_eq!(r.report, "ACM221");
        assert_eq!(r.name.as_deref(), Some("ACMS 221 Climb"));
        assert_eq!(r.tail.as_deref(), Some("B-16732"));
        assert_eq!(r.timestamp, Some(1_796_103_493)); // 2026-12-01T05:38:13Z
    }

    #[test]
    fn ge_engine() {
        let r =
            parse("/ILNGE7X.TOF005UA N120211UAL945    261201081716EDDFKORD-1220504958").unwrap();
        assert_eq!(r.name.as_deref(), Some("GE Engine Takeoff"));
        assert_eq!(r.tail.as_deref(), Some("N12021"));
        assert_eq!(r.engine, Some(1));
        assert_eq!(r.flight.as_deref(), Some("UAL945"));
        let r = parse("/ILNGE7X.CLB103.N859GT5Y1GTI537    261130174645PANCZSPD+00007").unwrap();
        assert_eq!(r.tail.as_deref(), Some("N859GT"));
        assert_eq!(r.flight.as_deref(), Some("GTI537"));
    }

    #[test]
    fn ual_and_delta() {
        let r = parse("HYDN27246011226KDENCYVR10862000 4000").unwrap();
        assert_eq!((r.day, r.month), (Some(1), Some(12)));
        let r = parse("PNM4G941N1375012010057 733170726050KMCIKIAHSCR1874461888674RBTL231\r\n")
            .unwrap();
        assert_eq!(r.tail.as_deref(), Some("N13750"));
        assert_eq!(r.phase.as_deref(), Some("SCR1"));
        assert_eq!(r.aircraft_type.as_deref(), Some("4G941"));
        let r =
            parse("PNMN24202011215203227195919810KAUSKLAXCRS 3WB09890667875505SCRS401").unwrap();
        assert_eq!(r.phase.as_deref(), Some("CRS"));
        let r = parse("239N391DA108012 126 33350777 3371-11163329-16-44278 88AA-528 18920\r\n 275 5400051 6385003020)KLAXKMEM")
            .unwrap();
        assert_eq!(r.tail.as_deref(), Some("N391DA"));
        assert_eq!(r.time.as_deref(), Some("03:33:50"));
        assert_eq!((r.latitude, r.longitude), (Some(33.71), Some(-111.63)));
        assert_eq!(r.altitude_ft, Some(32900));
        assert_eq!(r.arrival.as_deref(), Some("KMEM"));
        // Impossible seconds are rejected; a wind direction over 360 is skipped.
        assert!(parse("239N391DA108012 126 33996777 3371-11163329-16-44278 88KLAXKMEM").is_none());
        let r = parse("239N391DA108012 126 33350777 3371-11163329-16-44999 88KLAXKMEM").unwrap();
        assert!(r.parameters.iter().all(|p| !p.name.starts_with("WIND")));
    }

    #[test]
    fn airbus() {
        let r = parse(
            "A320,016940,1,1,TB000000/REP019,00,00,1/CCG-EUYN,NOV30,204904,EGLL,EHAM,0048/C0TIA050BA210101",
        )
        .unwrap();
        assert_eq!(r.report, "REP019");
        assert_eq!(r.name.as_deref(), Some("ECS Report"));
        assert_eq!(r.tail.as_deref(), Some("G-EUYN"));
        assert_eq!((r.month, r.day), (Some(11), Some(30)));
        assert_eq!(r.time.as_deref(), Some("20:49:04"));
        assert_eq!(r.flight.as_deref(), Some("0048"));

        let r =
            parse("A320,015096,1,1,TB000000/REP021,00,00,4/CCN368FR,DEC01,    ,    ,0000/C1XXXX")
                .unwrap();
        assert_eq!(r.tail.as_deref(), Some("N368FR"));
        assert_eq!(r.departure, None);
        assert_eq!(r.flight, None);

        let r = parse(
            "A321,004791,1,1,TB000000/REP230,00,00,1/\r\n          APU USAGE REPORT <230>\r\n\r\n\
             C1 VH-OYD DEC01 02.04.50 YPPH WADD 0110\r\n",
        )
        .unwrap();
        assert_eq!(r.name.as_deref(), Some("APU Usage Report"));
        assert_eq!(r.tail.as_deref(), Some("VH-OYD"));
        assert_eq!(r.flight.as_deref(), Some("0110"));

        let r = parse("A350,000354,1,1,TB000000/REP035,01,02;H01,035,01,02,4000,00066,.F-HREV,3,0,08,12,19,06,58,42,071/H02,KSFO LFPO,FBU711  ,S0285").unwrap();
        assert_eq!(r.tail.as_deref(), Some("F-HREV"));
        assert_eq!(r.flight.as_deref(), Some("FBU711"));
        // H01 is DD,MM,YY,hh,mm,ss: 8 December 2019, 06:58:42.
        assert_eq!((r.day, r.month), (Some(8), Some(12)));
        assert_eq!(r.timestamp, utc_epoch(2019, 12, 8, 6, 58, 42));

        let r = parse("A321,021092,2,2,TB000000/0,00000/I000000").unwrap();
        assert_eq!(r.name.as_deref(), Some("Airbus ACMS Report (part 2 of 2)"));
        assert_eq!((r.part, r.parts), (Some(2), Some(2)));
        assert_eq!(r.serial.as_deref(), Some("021092"));
        assert!(serde_json::to_value(&r).unwrap().get("report").is_none());
    }

    #[test]
    fn airbus_apu_usage() {
        let r = parse(
            "A320,012329,1,1,TB000000/REP230,00,00,1/\r\n\r\n\r\n          APU USAGE REPORT <230>\r\n\r\n\
             \x20  ACID   DATE  UTC      FROM TO   FLT\r\nC1 VH-X3H NOV30 22.37.28 YSSY YBBN 0812\r\n\r\n\
             C2 ASN   AHRS  ACYC  APU START APU STOP\r\n    5615 23121 24024 214642    223728\r\n\r\n\
             C3 APU BURN   APU USAGE\r\n      87 kg      51 min\r\n\r\n",
        )
        .unwrap();
        assert_eq!(r.name.as_deref(), Some("APU Usage Report"));
        assert_eq!(r.tail.as_deref(), Some("VH-X3H"));
        assert_eq!(r.departure.as_deref(), Some("YSSY"));
        assert_eq!(r.flight.as_deref(), Some("0812"));
        assert_eq!(r.time.as_deref(), Some("22:37:28"));
        assert_eq!(
            r.apu,
            Some(Apu {
                serial: Some("5615".into()),
                hours: Some(23121),
                cycles: Some(24024),
                start: Some("214642".into()),
                stop: Some("223728".into()),
                fuel_burn_kg: Some(87),
                run_minutes: Some(51),
            })
        );
    }

    #[test]
    fn airbus_apu_start_without_route() {
        let r = parse(
            "A320,010688,1,1,TB000000/REP229,00,00,1/\r\n\r\n          APU START REPORT <229>\r\n\r\n\
             \x20  ACID   DATE  UTC      FROM TO   FLT\r\nC1 VH-UVQ DEC01 04.36.23 ---- ---- ----\r\n\r\n\
             C2 ASN   AHRS  ACYC  APU START\r\n    2899 41137 41127 023829\r\n\r\n",
        )
        .unwrap();
        assert_eq!(r.tail.as_deref(), Some("VH-UVQ"));
        assert_eq!(r.departure, None);
        assert_eq!(r.flight, None);
        let a = r.apu.unwrap();
        assert_eq!(
            (a.hours, a.start.as_deref(), a.stop),
            (Some(41137), Some("023829"), None)
        );
    }

    #[test]
    fn airbus_tables() {
        let cells = parse_airbus_tables(&[
            "C3 DOOR                      UTC CLOSED",
            "   L1                        233429",
            "   FWD Cargo                 230224",
            "",
        ]);
        let got: Vec<(usize, &str, &str)> = cells
            .iter()
            .map(|c| (c.row, c.name.as_str(), c.value.as_str()))
            .collect();
        assert_eq!(
            got,
            vec![
                (0, "DOOR", "L1"),
                (0, "UTC CLOSED", "233429"),
                (1, "DOOR", "FWD Cargo"),
                (1, "UTC CLOSED", "230224"),
            ]
        );
    }

    #[test]
    fn review_fixes() {
        let d = parse("239N12345108012 126 33350777 3371-11163329-16-44278 88KLAXKMEM").unwrap();
        assert_eq!(d.tail.as_deref(), Some("N12345"));
        assert_eq!(d.flight.as_deref(), Some("1080"));
        let cc =
            parse("A320,016940,1,1,TB000000/REP019,00,00,1/CCG-EUYN,NOV30,204904,    ,EHAM,0048/")
                .unwrap();
        assert_eq!(cc.departure, None);
        assert_eq!(cc.arrival.as_deref(), Some("EHAM"));
        let c1 = parse(
            "A320,010688,1,1,TB000000/REP229,00,00,1/\r\n          APU START REPORT <229>\r\n\r\n\
             C1 VH-UVQ DEC01 04.36.23\r\n\r\nC2 ASN   AHRS  ACYC  APU START\r\n    2899 41137 41127 023829\r\n",
        )
        .unwrap();
        assert_eq!(
            (c1.tail.as_deref(), c1.flight.as_deref()),
            (Some("VH-UVQ"), None)
        );
        assert_eq!(c1.apu.and_then(|a| a.hours), Some(41137));
        let mdc = parse("PAGE 00001\nMDC REPORT: ENGINE TREND\r\nTIME: 21:23\r\nDATE: 30Nov2026\r\nL FUEL FLOW               1").unwrap();
        assert!(mdc.parameters.is_empty());
    }

    #[test]
    fn rejects_malformed_fields() {
        // Non-ASCII digits never reach the byte slicing.
        assert!(parse("FDE１722401130ABZ\n").is_none());
        assert!(parse("239N391DA１08012 126 33350777 3371-11163329-16-44278 88KLAXKMEM").is_none());
        // PLF code widths by entry kind.
        let plf = parse(
            "PLF 1 01DEC26 1151 QR A7-BIA QTR51F OTHH/EGPH\r\nFDE 12345 A 1010 01DEC26\r\n\
             MSG 123456789 A 1010 01DEC26\r\nMSG 3420113 A 0901 01DEC26\r\nEOR",
        )
        .unwrap();
        assert_eq!(plf.faults.len(), 1);
        // MDC clock with an empty field.
        let mdc =
            parse("PAGE 00001\nMDC REPORT: ENGINE TREND\r\nTIME: 21::23\r\nDATE: 30Nov2026\r\n")
                .unwrap();
        assert_eq!(mdc.timestamp, None);
        // ACMF marker needs a word boundary.
        assert!(parse("ACMF230_CRUISE_20261201102500S.CSV\nACMF SNAPSHOT REPORTING\n").is_none());
        // APM readings must be decimal numbers.
        let apm = parse(
            "APM     N47569          UAL1385 KIADKLAX011226070620,737789,,NaN,,,,,,,,,inf,\r\n",
        )
        .unwrap();
        assert!(apm.parameters.iter().all(|p| p.name != "MACH"));
        assert_eq!(apm.altitude_ft, None);
        let finite = parse(
            "APM     N47569          UAL1385 KIADKLAX011226070620,737789,,NaN,,,,,,,,,33989,\r\n",
        )
        .unwrap();
        assert_eq!(finite.altitude_ft, Some(33989));
        // Airbus clocks out of range.
        let c1 = parse("A320,010688,1,1,TB000000/REP229,00,00,1/\r\nC1 VH-UVQ DEC01 24.00.00 YSSY YBBN 0418\r\n").unwrap();
        assert_eq!((c1.time, c1.departure.as_deref()), (None, Some("YSSY")));
        let cc =
            parse("A320,016940,1,1,TB000000/REP019,00,00,1/CCG-EUYN,NOV30,240000,EGLL,EHAM,0048/")
                .unwrap();
        assert_eq!((cc.time, cc.departure.as_deref()), (None, Some("EGLL")));
        assert_eq!(utc_epoch(1_000_000_000_000, 3, 1, 0, 0, 0), None);
    }

    #[test]
    fn rejects_other_text() {
        for t in [
            "PAGE 00001\nHELLO",
            "PLF NOT A REPORT",
            "FDE INVALID",
            "FDE1722401330ABZ\n",
            "FDE2522401130ABZ\n",
            "APM x",
            "ACMF",
            "ACM01 x",
            "/ILNGE7X.TOF",
            "HYD",
            "PNM",
            "239 TEST",
            "A320,not",
        ] {
            assert!(parse(t).is_none(), "{t}");
        }
    }

    #[test]
    fn wrapped_a330_delta_239() {
        let r = parse(
            "239025602001010156059\r\nR39/A33039,1,1\r\n239N820NW386 120126091421816 3831- 9457390-26-56273 59AG0516 30720 254 524 000 66620030W/XPHNLKDTW  681  693  70837984039",
        )
        .unwrap();
        assert_eq!(r.family, "airbus_acms");
        assert_eq!(r.report, "REP039");
        assert_eq!(r.aircraft_type.as_deref(), Some("A330"));
        assert_eq!(r.tail.as_deref(), Some("N820NW"));
        assert_eq!(r.flight.as_deref(), Some("386"));
        assert_eq!((r.latitude, r.longitude), (Some(38.31), Some(-94.57)));
        assert_eq!(r.time.as_deref(), Some("09:14:21"));
        // The R number must match the report number.
        assert!(parse("239025602001010156059\r\nR38/A33039,1,1\r\nX").is_none());
    }

    #[test]
    fn delta_239_width_by_date() {
        let r = parse("239N12345100201000110110112000000001011102121212102112011000011201KLAXKMEM")
            .unwrap();
        assert_eq!(r.tail.as_deref(), Some("N1234"));
        assert_eq!(r.flight.as_deref(), Some("5100"));
    }

    #[test]
    fn wrapped_a330_comma_c1() {
        let r = parse(
            "001014800301010734166\r\nR01/A33001,1,1\r\nC1,F-UJCS ,26NOV30,15.34.24,EHEH,EHEH,FAF4135   ,7000,379\r\nC2,009\r\n",
        )
        .unwrap();
        assert_eq!(r.report, "REP001");
        assert_eq!(r.tail.as_deref(), Some("F-UJCS"));
        assert_eq!(r.timestamp, Some(1796052864));
        assert_eq!(r.departure.as_deref(), Some("EHEH"));
        assert_eq!(r.flight.as_deref(), Some("FAF4135"));
    }

    #[test]
    fn southwest_engine_snapshots() {
        let to = parse(
            "8X201,0240,B737-700,261130,WN2443,KSAN,KLAS,2833,SW2501\r\n15.25.41,TO,1690,-0008,092.2,.150,025.0,026.3,N3243.8,W11710.8,120640\r\n\r\n N1L   N2L   EGT    FF   TLA    VSV    VBV    PS3    T25    T3\r\n086.6,095.9,",
        )
        .unwrap();
        assert_eq!(to.family, "swa_engine");
        assert_eq!(to.name.as_deref(), Some("Engine Takeoff Report"));
        assert_eq!(to.timestamp, Some(1796052341));
        assert_eq!((to.latitude, to.longitude), (Some(32.73), Some(-117.18)));
        assert_eq!(to.altitude_ft, Some(-8));
        let names: Vec<String> = to
            .parameters
            .iter()
            .map(|p| format!("{}={}", p.name, p.value))
            .collect();
        assert_eq!(
            names,
            [
                "CAS=92.2",
                "MACH=0.15",
                "SAT=25",
                "TAT=26.3",
                "GROSS WEIGHT=120640",
                "ENG 1 N1L=86.6",
                "ENG 1 N2L=95.9"
            ]
        );
        let cr = parse(
            "7X773,8681,B737-800,261130,WN0845,KMDW,KTPA,2816,SW2501\r\n15.34.42,CR,0735,36986,254.7,.786,-53.3,-26.0,N3832.7,W08700.3,144280\r\n     N1  N1C  N1T  N1I N2  N2C  N2T  LPT\r\nENG1, 85,0.45,1.06,203, 91,0.12,0.07",
        )
        .unwrap();
        let engine: Vec<&str> = cr.parameters[5..].iter().map(|p| p.name.as_str()).collect();
        assert_eq!(
            engine,
            [
                "ENG 1 N1",
                "ENG 1 N1C",
                "ENG 1 N1T",
                "ENG 1 N1I",
                "ENG 1 N2",
                "ENG 1 N2C"
            ]
        );
    }

    #[test]
    fn lru_configuration() {
        let r = parse(
            "CFG422002 1 30NOV26 1535 CZ B-1167 CSN320 YPPH/ZGGG BCG4F-45LD-0077 C L\r\nLRU Left 5 General Processor Module\r\nHW\r\nHWPN 182513-001 \r\nHWML 14                            \r\nHWSN 150903903\r\nSW\r\nLOC LS1876125 CCR",
        )
        .unwrap();
        assert_eq!(r.family, "lru_config");
        assert_eq!(r.tail.as_deref(), Some("B-1167"));
        assert_eq!(r.timestamp, utc_epoch(2026, 11, 30, 15, 35, 0));
        assert_eq!(
            r.lru,
            Some(Lru {
                name: "Left 5 General Processor Module".into(),
                ata: Some("42-20-02".into()),
                hardware_part_number: Some("182513-001".into()),
                hardware_serial_number: Some("150903903".into()),
                hardware_mod_level: Some("14".into()),
            })
        );
        let txt = parse(
            "CFG231500 1 01DEC26 0015 JQ VH-VKB JST48 RKSI/YSSY BCG4F-45LD-0077 C L\r\nLRU Left Satellite Receiver Transmitter\r\nTXT Hardware Part Number:\r\nTXT 822-2023-101\r\nTXT Serial Number:\r\nTXT 203108\r\nTXT Software Loc",
        )
        .unwrap();
        let lru = txt.lru.unwrap();
        assert_eq!(lru.hardware_part_number.as_deref(), Some("822-2023-101"));
        assert_eq!(lru.hardware_serial_number.as_deref(), Some("203108"));
    }

    #[test]
    fn apu_start_and_dashed_mdc_page() {
        let r = parse(
            "APU START REPORT\r\n472#APU#30-1123:59:52#-031.5#035799#0.782#\r\n-----#-----.-#-----#-99#\r\n",
        )
        .unwrap();
        assert_eq!(r.family, "apu_start");
        assert_eq!((r.day, r.month), (Some(30), Some(11)));
        assert_eq!(r.altitude_ft, Some(35799));
        assert_eq!(r.apu.unwrap().start.as_deref(), Some("235952"));

        let mdc = parse(
            "2-115 \r\n\nATA/LRU/STATUS/      COMP-ID  DATE/\r\nFAULT MESSAGE/STORAGE  LEG    TIME\r\n---------------------  ----- -----\r\nATA21-31 CABIN PRESSURE CONTROL    \r\n SAFETY VLV1       V07     30Nov2026  \r\n  FAILED/WI",
        )
        .unwrap();
        assert_eq!(mdc.part, Some(2));
        assert_eq!(mdc.faults[0].ata.as_deref(), Some("21-31"));
        assert_eq!(mdc.faults[0].lru.as_deref(), Some("SAFETY VLV1"));
        assert!(parse("2-115 \r\nSOMETHING\r\n").is_none());
    }

    #[test]
    fn round4_layouts() {
        let a =
            parse("A01/A31901,1,1/CCN712US,NOV30,151054,KCLT,KROC,2218/C106,00438,5000/").unwrap();
        assert_eq!(
            (a.report.as_str(), a.aircraft_type.as_deref()),
            ("REP001", Some("A319"))
        );
        assert_eq!(a.tail.as_deref(), Some("N712US"));
        assert!(parse("A38/A32138,1,1/C1TRP,153419,KBOS,KDFW,08,8,64238/").is_none());

        let joined = parse("A321,121260,1,1,TB000000/REP019,01,01,4/CCN349DX,NOV30,160819,KMSP,KTPA,2301/C0TC#DFBF05/").unwrap();
        assert_eq!(joined.tail.as_deref(), Some("N349DX"));

        let e = parse(
            "<701>KER\r\n N785AVAVA120    ER 769301126094056SKBOEGLL3890948 C  3\r\n 409982503843-284 243957 -573804  339 318432\r\n",
        )
        .unwrap();
        assert_eq!(
            (e.tail.as_deref(), e.flight.as_deref()),
            (Some("N785AV"), Some("AVA120"))
        );
        assert_eq!(e.timestamp, Some(1796031656));
        assert_eq!(
            (e.latitude, e.longitude, e.altitude_ft),
            (Some(24.3957), Some(-57.3804), Some(40998))
        );
        assert_eq!(e.parameters[0].value, 0.843);
        assert_eq!(e.parameters[1].value, -28.4);

        let c = parse(
            "/BLVBOCR.\r\n\n\n\n A RPT15 PG1  L-ELECTRICAL REAL\r\n B OE-LRI 30NOV26 2359 CHG1542 KJFK/KIAD 685-2270-012 GE-508 DC\r\n 1    2   0 115\r\n",
        )
        .unwrap();
        assert_eq!(c.name.as_deref(), Some("Real-Time Parameters: ELECTRICAL"));
        assert_eq!(
            (c.report.as_str(), c.timestamp),
            ("RPT15", Some(1796083140))
        );

        let f = parse(
            "/BLVBOCR.\r\nACARS FAULT LIST (CURRENT LIST) PG 1 \r\n717   30NOV 1542 2968\r\n\r\nCFDIU//30NOV//1449//6395//252//ATC-1//ATC-2\r\n\r\nVIA-1//30NOV//1450//9451//250//DU-1 LOW BRIGHTNESS..\r\nDU-6 LOW BRIGHTNESS..\r\n\r\nEND OF RPT",
        )
        .unwrap();
        assert_eq!(f.family, "fault_list");
        assert_eq!(f.faults.len(), 4);
        assert_eq!(f.faults[3].reported_by, vec!["VIA-1".to_string()]);
        assert_eq!(
            f.faults[3].description.as_deref(),
            Some("DU-6 LOW BRIGHTNESS..")
        );

        let m = parse_mdc_continuation(
            " C  \r\nR OB L/E TEMP             -0.5 C  \r\nL OB WHEEL SPEED           0.0 KTS\r\nAPU TOTAL OPER HOURS   ------- HRS\r\nL SELECTED T2             2.75 C  \r\nLOB SLAT DIS PROX SFEC1      NEAR \r\nLIB SLATDISPROX ",
        )
        .unwrap();
        assert_eq!(m.parameters.len(), 3);
        assert_eq!(m.parameters[0].name, "R OB L/E TEMP");
        assert!(parse_mdc_continuation(
            "MACH             0804\r\nCAS              2730\r\nTAT              -210\r\nALT              35012\r\nGS FMC           4899\r\n"
        )
        .is_none());
    }

    #[test]
    fn decoder_review_fixes() {
        let swa = parse(
            "8X201,0240,B737-700,261130,WN2443,KSAN,KLAS,2833,SW2501\r\n15.25.41,TO,1690,-0008,092.2,.150,025.0,026.3,N3243.8,W11710.8,120640\r\n N1L   N2L\r\n-,-\r\n86.6,9",
        )
        .unwrap();
        let names: Vec<&str> = swa.parameters.iter().map(|p| p.name.as_str()).collect();
        assert!(names.contains(&"ENG 2 N1L"));
        assert!(!names.contains(&"ENG 2 N2L"));
        let f = parse(
            "/BLVBOCR.\r\nACARS FAULT LIST (CURRENT LIST) PG 1 \r\n717   30NOV 1542 2968\r\n\r\nVIA-1//30NOV//1450//9451//250//DU-1 LOW BRIGHTNESS..\r\nEND OF RPT\r\nTRAILER\r\n",
        )
        .unwrap();
        assert_eq!(f.faults.len(), 1);
        let apu =
            parse("APU START REPORT\r\n472#APU#31-1123:59:52#-031.5#035799#0.782#\r\n").unwrap();
        assert_eq!((apu.day, apu.month), (None, None));
    }

    #[test]
    fn coderabbit_round2_fixes() {
        assert_eq!(utc_epoch(-1, 1, 1, 0, 0, 0), None);
        assert!(utc_epoch(26, 1, 1, 0, 0, 0).is_some());

        // A DB line after an entry that did not read belongs to no fault.
        let plf = parse(
            "PLF 1 01DEC26 1151 QR A7-BIA QTR51F OTHH/EGPH\r\nMSG 3420113 A 0901 01DEC26\r\n\
             FDE 12345 A 1010 01DEC26\r\nDB LEFT AHRU SENSOR\r\n",
        )
        .unwrap();
        assert_eq!(plf.faults.len(), 1);
        assert_eq!(plf.faults[0].lru, None);

        // Southwest coordinates out of range are left unset.
        let to = parse(
            "8X201,0240,B737-700,261130,WN2443,KSAN,KLAS,2833,SW2501\r\n15.25.41,TO,1690,-0008,092.2,.150,025.0,026.3,N9100.0,W11760.0,120640\r\n",
        )
        .unwrap();
        assert_eq!((to.latitude, to.longitude), (None, None));
        assert_eq!(to.altitude_ft, Some(-8));

        // Bare REPnnn/ block keeps its number.
        let rep =
            parse("A320,016940,1,1,TB000000/REP019/CCG-EUYN,NOV30,204904,EGLL,EHAM,0048/").unwrap();
        assert_eq!(rep.report, "REP019");

        // Fault list clock out of range.
        let f = parse(
            "/BLVBOCR.\r\nACARS FAULT LIST (CURRENT LIST) PG 1 \r\n717   30NOV 2460 2968\r\n\r\nCFDIU//30NOV//1449//6395//252//ATC-1\r\n",
        )
        .unwrap();
        assert_eq!((f.time, f.faults.len()), (None, 1));

        // Slashed Airbus body after a line break.
        let a = parse("A01/A31901,1,1/\r\nCCN712US,NOV30,151054,KCLT,KROC,2218/C106,00438,5000/")
            .unwrap();
        assert_eq!(a.tail.as_deref(), Some("N712US"));

        // A dashed MDC page numbered 239.
        let mdc = parse(
            "239-115 \r\n\nATA/LRU/STATUS/      COMP-ID  DATE/\r\nFAULT MESSAGE/STORAGE  LEG    TIME\r\n---------------------  ----- -----\r\nATA21-31 CABIN PRESSURE CONTROL    \r\n SAFETY VLV1       V07     30Nov2026  \r\n  FAILED/WI",
        );
        assert_eq!(mdc.map(|m| m.family), Some("mdc"));

        // A complete first row counts.
        let m = parse_mdc_continuation(
            "R OB L/E TEMP             -0.5 C  \r\nL OB WHEEL SPEED           0.0 KTS\r\nL SELECTED T2             2.75 C  \r\nAPU TOTAL OPER HOURS   ------- HRS\r\nLOB SLAT DIS PROX SFEC1      NEAR \r\n",
        )
        .unwrap();
        assert_eq!(m.parameters[0].name, "R OB L/E TEMP");
    }

    // Headerless MDC blocks: the cases of acars-decoder-typescript
    // Label_H1_MDC_Continuation.test.ts.
    fn params(r: &MaintenanceReport) -> Vec<(String, f64, Option<String>)> {
        r.parameters
            .iter()
            .map(|p| (p.name.clone(), p.value, p.unit.clone()))
            .collect()
    }

    fn p(name: &str, value: f64, unit: Option<&str>) -> (String, f64, Option<String>) {
        (name.to_string(), value, unit.map(str::to_string))
    }

    #[test]
    fn mdc_block_leg_header_and_engine_trend() {
        let r = parse_mdc_continuation(
            "LEG:05651  DATE:01DEC26 TIME:00:00  \r\n\n------------------------------------\r\n\
             L N1                      83.3 %    \r\nR N1                      83.3 %    \r\n\
             L N2                      86.9 %    \r\nR N2           ",
        )
        .unwrap();
        assert_eq!(r.leg.as_deref(), Some("05651"));
        assert_eq!(
            params(&r),
            vec![
                p("L N1", 83.3, Some("%")),
                p("R N1", 83.3, Some("%")),
                p("L N2", 86.9, Some("%"))
            ]
        );
    }

    #[test]
    fn mdc_block_flex_delta_counters() {
        let r = parse_mdc_continuation(
            "TA 3            117      \r\nRA FLEX DELTA 4            434      \r\n\
             RA FLEX DELTA 5           2974      \r\nRA FLEX DELTA 6            165      \r\n\
             RA FLEX DELTA 7              0      \r\nLA FLEX AV DELTA N1       5",
        )
        .unwrap();
        assert_eq!(
            params(&r),
            vec![
                p("RA FLEX DELTA 4", 434.0, None),
                p("RA FLEX DELTA 5", 2974.0, None),
                p("RA FLEX DELTA 6", 165.0, None),
                p("RA FLEX DELTA 7", 0.0, None),
            ]
        );
    }

    #[test]
    fn mdc_block_cut_first_row_is_not_named() {
        let r = parse_mdc_continuation(
            "AL AIR TEMP           -16.8 C    \r\nL FADEC BLEED STATUS      1040 INT  \r\n\
             R FADEC BLEED STATUS      1048 INT  \r\n",
        )
        .unwrap();
        assert_eq!(
            params(&r),
            vec![
                p("L FADEC BLEED STATUS", 1040.0, Some("INT")),
                p("R FADEC BLEED STATUS", 1048.0, Some("INT"))
            ]
        );
    }

    #[test]
    fn mdc_block_sides_lb_rb() {
        let r = parse_mdc_continuation(
            "B MCT DURATION              0 MIN  \r\nRB HI-POWER                  0 CNT  \r\n\
             LA FLEX                   4069 CNT  \r\nLB FLEX                   4069 CNT  \r\n\
             LA FLEX DELTA 1            861      \r\nLA FLEX DELTA 2  ",
        )
        .unwrap();
        assert_eq!(
            params(&r),
            vec![
                p("RB HI-POWER", 0.0, Some("CNT")),
                p("LA FLEX", 4069.0, Some("CNT")),
                p("LB FLEX", 4069.0, Some("CNT")),
                p("LA FLEX DELTA 1", 861.0, None),
            ]
        );
    }

    #[test]
    fn mdc_block_fault_started_in_previous_block() {
        let r = parse_mdc_continuation(
            " 08797  15:38\r\n  NO CONTROL/POS DISAGREE           \r\n\
             \x20 INTERMITNT: 0   FN5647     AIR   \r\nEquation ID: B1-006170   \r\n\n\
             \x20       LRU DIAGNOSTIC DATA\r\n       LRU NAME              DATA\r\n\
             \x20  DATA USED TO DETERMIN",
        )
        .unwrap();
        assert!(r.parameters.is_empty());
        assert_eq!(
            r.faults,
            vec![Fault {
                kind: "fault",
                description: Some("NO CONTROL/POS DISAGREE".into()),
                code: Some("B1-006170".into()),
                ..Default::default()
            }]
        );
    }

    #[test]
    fn mdc_block_fault_after_diagnostic_data() {
        let r = parse_mdc_continuation(
            "O DETERMINE MESSAGE\r\n       LRU NAME              DATA\r\n\
             \x20 350  CPC 1                100001\n\r\n\n\
             ATA31-30 CREW FORCE MEAS SYS       \r\n R AIL FDR CFS     MT238   30Nov2026  \r\n\
             \x20 FAILED/WIRING       07974  23:50\r",
        )
        .unwrap();
        assert_eq!(
            r.faults,
            vec![Fault {
                kind: "fault",
                ata_chapter: Some("31".into()),
                ata: Some("31-30".into()),
                system: Some("CREW FORCE MEAS SYS".into()),
                lru: Some("R AIL FDR CFS".into()),
                date: Some("30Nov2026".into()),
                status: Some("FAILED/WIRING".into()),
                time: Some("23:50".into()),
                ..Default::default()
            }]
        );
    }

    #[test]
    fn mdc_block_cut_ata_line_keeps_system() {
        let r = parse_mdc_continuation(
            "1-61 TEMPERATURE CONTROL       \r\n LAVATORY FAN       B04    \r\n\
             \x20 FAILED/WIRING      \r\n  LOW FAN SPEED                     \r\n\
             Equation ID: B1-007306   \r\n\n        LRU DIAGNOSTIC DATA\r\n       LRU NAME           ",
        )
        .unwrap();
        assert_eq!(
            r.faults,
            vec![Fault {
                kind: "fault",
                system: Some("TEMPERATURE CONTROL".into()),
                lru: Some("LAVATORY FAN".into()),
                status: Some("FAILED/WIRING".into()),
                description: Some("LOW FAN SPEED".into()),
                code: Some("B1-007306".into()),
                ..Default::default()
            }]
        );
    }

    #[test]
    fn mdc_block_only_diagnostic_data() {
        let r = parse_mdc_continuation(
            "#CFB             000000\r\n\n  271B  ACSC 1               000001\r\n\n\
             \x20 350A  ACSC 1               100000\r\n\n  350B  ACSC 1               100001\r\n\n\
             \x20 351A  ACSC 1               0E0000\r\n\n  351B  ACSC 1               000",
        )
        .unwrap();
        assert!(r.faults.is_empty() && r.parameters.is_empty());
    }

    #[test]
    fn mdc_block_leaves_lookalikes_alone() {
        for text in [
            "#CFB2       NORM         NORM   \n\t 3       NORM         NORM   \n\t 4   NORM  NORM\n\t 5  NORM\n\t 6  NORM NORM\n\t 7  30NOV26 16:32:40\n\t 8   ",
            "L GEAR   DOWN\r\nR GEAR   DOWN\r\n",
            "PLS CALL OPS\r\nGATE 12 AT 1530\r\nTHANKS",
            "MACH             0804\r\nCAS              2730\r\nTAT              -210\r\nALT              35012\r\nGS FMC           4899\r\nINIT GW         291200\r\n",
        ] {
            assert!(parse_mdc_continuation(text).is_none(), "{text:?}");
        }
    }

    // Boeing 737 ACMS, cruise, SB01 and A380 reports; same messages as the
    // acars-decoder-typescript Label_H1_Maintenance_ACMS tests.

    #[test]
    fn boeing_b31b_climb_report() {
        let r = parse("B31BN1801U  306868 KBURKLASCL301126151801 7593040602982602987BCG3C-L200-0004  4630 -850220122690361").unwrap();
        assert_eq!(r.family, "boeing_ahm");
        assert_eq!(r.report, "B31B");
        assert_eq!(r.name.as_deref(), Some("ACMS B31B Climb"));
        assert_eq!(r.tail.as_deref(), Some("N1801U"));
        assert_eq!(r.flight.as_deref(), Some("868"));
        assert_eq!(r.departure.as_deref(), Some("KBUR"));
        assert_eq!(r.arrival.as_deref(), Some("KLAS"));
        assert_eq!(r.timestamp, utc_epoch(2026, 11, 30, 15, 18, 1));
        assert_eq!(r.software.as_deref(), Some("BCG3C-L200-0004"));
    }

    #[test]
    fn boeing_b43c_tail_with_leading_space() {
        let r = parse("B43C\r\n N8848Q 4382198KINDKAUSER011226015853\r\n 115 46360A79660B017BCG3C-L200-0004\r\n").unwrap();
        assert_eq!(r.tail.as_deref(), Some("N8848Q"));
        assert_eq!(r.flight.as_deref(), Some("2198"));
        assert_eq!(r.name.as_deref(), Some("ACMS B43C Cruise"));
        assert_eq!(r.timestamp, utc_epoch(2026, 12, 1, 1, 58, 53));
    }

    #[test]
    fn boeing_a53a_cut_tail() {
        let r = parse(
            "A53A\r\nC      3011201818533318\r\n21214MMSDCYVRESBSM22-H200-0004\r\n60B356\r\n",
        )
        .unwrap();
        assert_eq!(r.tail, None);
        assert_eq!(r.flight.as_deref(), Some("2121"));
        assert_eq!(r.departure.as_deref(), Some("MMSD"));
        assert_eq!(r.arrival.as_deref(), Some("CYVR"));
        assert_eq!((r.day, r.month), (Some(30), Some(11)));
        assert_eq!(r.time.as_deref(), Some("20:18:00"));
        assert_eq!(r.phase.as_deref(), Some("ES"));
        assert_eq!(r.name.as_deref(), Some("ACMS A53A"));
        assert_eq!(r.software.as_deref(), Some("BSM22-H200-0004"));
    }

    #[test]
    fn boeing_a86b() {
        let r = parse("A86BBSM25-H200-0003\r\nN37368 3011152626112253\r\n10942CLKORDKTPA60C25160C253\r\n60C-      \r\n").unwrap();
        assert_eq!(r.tail.as_deref(), Some("N37368"));
        assert_eq!(r.flight.as_deref(), Some("1094"));
        assert_eq!(r.departure.as_deref(), Some("KORD"));
        assert_eq!(r.arrival.as_deref(), Some("KTPA"));
        assert_eq!(r.time.as_deref(), Some("15:26:00"));
        assert_eq!(r.name.as_deref(), Some("ACMS A86B Climb"));
    }

    #[test]
    fn cruise_reports() {
        let r =
            parse("CRZN69885KEWRKFLL011200013861-1975-470 34001077515768016421SCR24G3\r\n900863")
                .unwrap();
        assert_eq!(r.family, "cruise_report");
        assert_eq!(r.tail.as_deref(), Some("N69885"));
        assert_eq!(r.flight.as_deref(), Some("1642"));
        assert_eq!(r.departure.as_deref(), Some("KEWR"));
        assert_eq!((r.day, r.month), (Some(1), Some(12)));
        assert_eq!(r.time.as_deref(), Some("00:01:00"));
        let r = parse(
            "CRZN928AN 880STL CLT 30111546 275 812 -128-413 3099307851394803198\r\n1SCR1AFA20",
        )
        .unwrap();
        assert_eq!(r.tail.as_deref(), Some("N928AN"));
        assert_eq!(r.flight.as_deref(), Some("3198"));
        assert_eq!(r.departure.as_deref(), Some("STL"));
        assert_eq!(r.arrival.as_deref(), Some("CLT"));
        assert_eq!(r.time.as_deref(), Some("15:46:00"));
    }

    #[test]
    fn sb01_snapshot() {
        let r = parse("SB016BA_ 23030-193  3112   30001\r\n030-193  3137   50001\r\nER001620  02  26 12-19237001837000M07\r\n").unwrap();
        assert_eq!(r.family, "acms_snapshot");
        assert_eq!(r.name.as_deref(), Some("ACMS SB01 Cruise"));
        assert_eq!(r.time.as_deref(), Some("00:16:20"));
        // AMDAR keeps going to wxobs.
        assert!(parse("SB0122BA_F-GZNT  LFPGKLAX 73\r\n 55218-0032221046").is_none());
    }

    #[test]
    fn review_edge_cases() {
        // Bare CR line breaks.
        let r = parse("A53A\rN77578 3011223636942492\r563 1KBOSKORDESBSM25-H200-0003\r60B558\r")
            .unwrap();
        assert_eq!(r.flight.as_deref(), Some("563"));
        assert_eq!(r.time.as_deref(), Some("22:36:00"));
        // An impossible day is not stored; CRZN claims no phase.
        let r =
            parse("CRZN69885KEWRKFLL311100013861-1975-470 34001077515768016421SCR24G3").unwrap();
        assert_eq!((r.day, r.month), (None, None));
        assert_eq!(r.phase, None);
        assert!(parse("CRZNABCDEKEWRKFLL011200013861").is_none());
        // A380 H02 by column: blank flight, and a flight with no padding.
        let r = parse("A380000282,1,1,TB000000;REP212,81;H0121281602200303.VH-OQG10011226013752020;H02YSSY WSSS          S0586S0785T900200101;H03;:").unwrap();
        assert_eq!(r.departure.as_deref(), Some("YSSY"));
        assert_eq!(r.flight, None);
        assert_eq!(r.software.as_deref(), Some("S0586S0785T900200101"));
        let r = parse("A380000282,1,1,TB000000;REP212,81;H0121281602200303.VH-OQG10011226013752020;H02YSSY WSSSUAE1234AB1S0586S0785T900200101;H03;:").unwrap();
        assert_eq!(r.flight.as_deref(), Some("UAE1234AB1"));
        assert_eq!(r.software.as_deref(), Some("S0586S0785T900200101"));
        // Other A38x types, and an all-zero flight.
        let r = parse("A388000282,1,1,TB000000;REP212,81;H0121281602200303.VH-OQG10011226013752020;H02YSSY WSSS0000000000S0586S0785T900200101;H03;:").unwrap();
        assert_eq!(r.departure.as_deref(), Some("YSSY"));
        assert_eq!(r.flight, None);
    }

    #[test]
    fn ei_command() {
        let r = parse_ei_command("EM07R0").unwrap();
        assert_eq!(r.family, "ei_command");
        assert_eq!(r.report, "EM07");
        assert!(parse_ei_command("HELLO").is_none());
    }

    #[test]
    fn a380_reports() {
        let r = parse("A380000282,1,1,TB000000;REP212,81;H0121281602200303.VH-OQG10011226013752020;H02YSSY WSSSQFA81     S0586S0785T900200101;H03PARK BRAKE DEACTIVATED RIGHT BLG                                  ;:").unwrap();
        assert_eq!(r.family, "airbus_acms");
        assert_eq!(r.report, "REP212");
        assert_eq!(r.serial.as_deref(), Some("000282"));
        assert_eq!(r.aircraft_type.as_deref(), Some("A380"));
        assert_eq!(r.tail.as_deref(), Some("VH-OQG"));
        assert_eq!(r.timestamp, utc_epoch(2026, 12, 1, 1, 37, 52));
        assert_eq!(r.departure.as_deref(), Some("YSSY"));
        assert_eq!(r.arrival.as_deref(), Some("WSSS"));
        assert_eq!(r.flight.as_deref(), Some("QFA81"));
        assert_eq!(r.software.as_deref(), Some("S0586S0785T900200101"));
        assert_eq!(r.name.as_deref(), Some("PARK BRAKE DEACTIVATED RIGHT BLG"));

        let r = parse("A380000101,1,1,TB000000;REP212,80;H0121280602125844.9V-SKW10011226003134110;H02-------------------S0586S0785ACMSCDAM09;H03PARK BRAKE DEACTIVATED LEFT BLG ;:").unwrap();
        assert_eq!(r.tail.as_deref(), Some("9V-SKW"));
        assert_eq!(r.departure, None);
        assert_eq!(r.software.as_deref(), Some("S0586S0785ACMSCDAM09"));

        let r = parse(
            "A380000831,1,1,TB000000;REP511,44;02P010346OMDB GMMNN25262E055355010414####P248",
        )
        .unwrap();
        assert_eq!(r.departure.as_deref(), Some("OMDB"));
        assert_eq!(r.arrival.as_deref(), Some("GMMN"));
        assert_eq!(r.name.as_deref(), Some("Airbus ACMS Report 511"));

        let r =
            parse("A380000176,1,1,TBS32230;PRM;DS1,1,041514;PR17949.22422.68,4943.0664;:").unwrap();
        assert_eq!(r.name.as_deref(), Some("Airbus ACMS Parameters"));
    }

    // Airbus post-flight reports (H1 MPF), the same texts as event-digger
    // pkg/maintenance/post_flight_test.go and the TS decoder tests.
    const PFR_A321: &str = "MPF/               /AN.N562UW/FIAAL792D   /DM261207204900/DAKSEA/DSKPHL/WN26120722200027000006F/CTL\r,26120722210030310006ANTI ICE STBY PITOT\r,26120723020032000006L/G SHOCK ABSORBER FAULT\r,26120723020022000006AUTO FLT AP OFF\r,26120723020022000006AUTO FLT A/THR OFF\r,26120723390030310006ANTI ICE STBY PITOT\r/FR26120720490028460002FUEL LEVEL SENSINGFLSCU2 9QJ\r/IDFUEL\r/FR26120720500034530002NO ADF 1 DATA\r/IDCFDS\r/FR26120720590034120002ADIRU1(1FP1) IR BUS/WXR1(1SQ1)\r/IDRADAR 1\r/FR26120722200032310006CHECK LGCIU2 DISC INPUTS\r/IDEFCS 1\r,PHC 3\r,EFCS 2\r,AFS 1\r/FR26120722210032310006N LG EXTPROX SNSR(25GA)TGT POS\r/IDLGCIU 2\r,PHC 3\r,EFCS 2\r,AFS 1\r/FR26120723020032310006CHECK LGCIU1 DISC INPUTS\r/IDEFCS 1\r,EFCS 2\r,AFS 1\r/FR26120723020032210006N LG SHOCK ABSORBER(2526GM)\r/IDLGCIU 1\r/FR26120723020032210006N LG SHOCK ABSORBER(2526GM)\r/IDLGCIU 2\r ";

    #[test]
    fn post_flight_report() {
        let r = parse(PFR_A321).unwrap();
        assert_eq!(r.family, "airbus_pfr");
        assert_eq!(r.tail.as_deref(), Some("N562UW"));
        assert_eq!(r.flight.as_deref(), Some("AAL792D"));
        assert_eq!(r.departure.as_deref(), Some("KSEA"));
        assert_eq!(r.arrival.as_deref(), Some("KPHL"));
        assert_eq!(r.timestamp, utc_epoch(26, 12, 7, 20, 49, 0));
        assert_eq!(r.faults.len(), 14);
        let w = &r.faults[2];
        assert_eq!(w.kind, "warning");
        assert_eq!(w.description.as_deref(), Some("L/G SHOCK ABSORBER FAULT"));
        assert_eq!(w.ata.as_deref(), Some("32-00-00"));
        assert_eq!(w.flight_phase, Some(6));
        assert_eq!(w.timestamp, utc_epoch(26, 12, 7, 23, 2, 0));
        assert_eq!(
            r.faults[4].description.as_deref(),
            Some("AUTO FLT A/THR OFF")
        );
        let f = &r.faults[10];
        assert_eq!(f.kind, "failure");
        assert_eq!(
            f.description.as_deref(),
            Some("N LG EXTPROX SNSR(25GA)TGT POS")
        );
        assert_eq!(f.ata.as_deref(), Some("32-31-00"));
        assert_eq!(f.reported_by, ["LGCIU 2", "PHC 3", "EFCS 2", "AFS 1"]);
        assert_eq!(r.faults[6].flight_phase, Some(2));
        assert_eq!(
            r.faults[8].description.as_deref(),
            Some("ADIRU1(1FP1) IR BUS/WXR1(1SQ1)")
        );
    }

    #[test]
    fn post_flight_report_comma_in_text() {
        let r = parse("MPF/               /AN.N182UW/FIAAL9794   /DM261207233600/DAKSEA/DSKPHL/WN26120801280077000006ENG 1 SHUT DOWN\r,26120801280028000006FUEL ENG 1 LP VALVE OPEN\r/FR26120801280076120006MASTER LEVER, HMU  ENG1B\r/IDEIU1FADEC\r/FR26120801300073250006CHECK ECB(59KD)/EIU CIRCUIT OR EIU2\r/IDEIU2FADEC\r  ").unwrap();
        assert_eq!(r.faults.len(), 4);
        assert_eq!(
            r.faults[2].description.as_deref(),
            Some("MASTER LEVER, HMU ENG1B")
        );
        assert_eq!(
            r.faults[3].description.as_deref(),
            Some("CHECK ECB(59KD)/EIU CIRCUIT OR EIU2")
        );
        assert_eq!(r.faults[3].ata.as_deref(), Some("73-25-00"));
        assert_eq!(r.faults[3].reported_by, ["EIU2FADEC"]);
    }

    #[test]
    fn post_flight_report_first_block_only() {
        let head = "MPF/               /AN.N562UW/FIAAL792D   /DM261207204900/DAKSEA/DSKPHL/WN26120722200027000006F/CTL\r,26120722210030310006ANTI ICE STBY PITOT\r";
        let r = parse(&format!(
            "{head},26120723020032000006L/G SHOCK ABSORBER FAULT\r,261207230200220000"
        ))
        .unwrap();
        assert_eq!(r.faults.len(), 3);
        let r = parse(&head.replace("PITOT\r", "PI")).unwrap();
        assert_eq!(r.faults.len(), 1);
        // #CFB sublabel copies are unwrapped first.
        assert_eq!(parse(&format!("#CFB{head}")).unwrap().faults.len(), 2);
    }

    #[test]
    fn post_flight_report_line_endings() {
        let head = "MPF/               /AN.N562UW/FIAAL792D   /DM261207204900/DAKSEA/DSKPHL/WN26120722200027000006F/CTL";
        assert_eq!(parse(&format!("{head}\n")).unwrap().faults.len(), 1);
        let r = parse(&format!(
            "{head}\n,26120722210030310006ANTI ICE STBY PITOT\n"
        ))
        .unwrap();
        assert_eq!(r.faults.len(), 2);
        assert_eq!(r.faults[0].code, None);
        let r = parse(&format!("{head}\r\n,261207230200220000")).unwrap();
        assert_eq!(r.faults.len(), 1);
        // LF breaks and a torn head: the tear is not a reporting system.
        let lf = PFR_A321.replace('\r', "\n");
        let r = parse(&format!("{}\n,261207230200220000", lf.trim_end())).unwrap();
        assert_eq!(r.faults.len(), 14);
        assert_eq!(r.faults[13].reported_by, ["LGCIU 2"]);
    }
}
