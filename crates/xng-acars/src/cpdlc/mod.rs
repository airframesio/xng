//! FANS-1/A CPDLC (ARINC 622 `AT1`/`CR1`/`CC1`/`DR1` payloads).
//!
//! The payload is an ATCUplinkMessage or ATCDownlinkMessage in unaligned
//! PER (ASN.1 module FANSACTwoWayDataLinkCommunications). The type
//! definitions in `fans_cpdlc_schema.json` are generated from libacars'
//! asn1c output and message texts (MIT, see ../PROVENANCE.md) by
//! acars-decoder-typescript `scripts/gen_fans_cpdlc_schema.py`, so every
//! message element and argument decodes. acars-decoder-typescript and
//! microservice-event-digger use the same schema and produce the same
//! structure (the shared `v1.aircraft.cpdlc.message` shape): per element its
//! id (`UM20`), ASN.1 tag, template, rendered text and typed values.

use serde::Serialize;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::sync::OnceLock;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CpdlcMessage {
    /// `uplink` or `downlink`.
    pub direction: &'static str,
    /// Message identification number.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min: Option<u8>,
    /// Message reference number.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mrn: Option<u8>,
    /// `hh:mm:ss` when the message carries a timestamp.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timestamp: Option<String>,
    pub elements: Vec<CpdlcElement>,
    /// Elements' texts joined with `, `.
    pub text: String,
    /// False when the payload ran out or held an invalid value part way.
    pub complete: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CpdlcElement {
    /// `UM20`, `DM6`.
    pub id: String,
    /// libacars ASN.1 name, e.g. `uM20Altitude`.
    pub tag: String,
    /// Template, e.g. `CLIMB TO AND MAINTAIN [altitude]`.
    pub label: String,
    /// Rendered text, e.g. `CLIMB TO AND MAINTAIN FL350`.
    pub text: String,
    /// Arguments keyed by the template's bracket names in snake case.
    pub values: Map<String, Value>,
}

// ---------------------------------------------------------------- schema

#[derive(Debug, Default)]
struct Fmt {
    label: Option<String>,
    unit: Option<String>,
    scale: f64,
    decimals: usize,
    as_: Option<String>,
}

#[derive(Debug)]
enum Ty {
    Int {
        lb: i64,
        bits: usize,
        /// Largest legal value, when the bits can hold more.
        ub: Option<i64>,
    },
    Bool,
    Null,
    Enum {
        bits: usize,
        values: Vec<String>,
    },
    Str {
        lb: usize,
        len_bits: usize,
        char_bits: usize,
        alphabet: Option<Vec<char>>,
        ub: Option<usize>,
    },
    Seq(Vec<(String, String, bool)>),
    Choice {
        bits: usize,
        alts: Vec<(String, String)>,
    },
    SeqOf {
        lb: usize,
        len_bits: usize,
        ub: Option<usize>,
        of: String,
    },
    Alias(String),
}

struct TypeDef {
    ty: Ty,
    fmt: Fmt,
}

struct Schema {
    labels: HashMap<String, String>,
    types: HashMap<String, TypeDef>,
}

fn schema() -> &'static Schema {
    static S: OnceLock<Schema> = OnceLock::new();
    S.get_or_init(|| {
        let v: Value = serde_json::from_str(include_str!("fans_cpdlc_schema.json"))
            .expect("valid FANS schema");
        let labels = v["labels"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(k, l)| (k.clone(), l.as_str().unwrap().to_string()))
            .collect();
        let n = |t: &Value, k: &str| t[k].as_i64().unwrap_or(0);
        let s = |x: &Value| x.as_str().unwrap().to_string();
        let mut types = HashMap::new();
        for (name, t) in v["types"].as_object().unwrap() {
            let ty = match t["k"].as_str().unwrap() {
                "int" => Ty::Int {
                    lb: n(t, "lb"),
                    bits: n(t, "bits") as usize,
                    ub: t["ub"].as_i64(),
                },
                "bool" => Ty::Bool,
                "null" => Ty::Null,
                "enum" => Ty::Enum {
                    bits: n(t, "bits") as usize,
                    values: t["values"].as_array().unwrap().iter().map(s).collect(),
                },
                "str" => Ty::Str {
                    lb: n(t, "lb") as usize,
                    len_bits: n(t, "lenBits") as usize,
                    char_bits: n(t, "charBits") as usize,
                    alphabet: t["alphabet"].as_str().map(|a| a.chars().collect()),
                    ub: t["ub"].as_u64().map(|u| u as usize),
                },
                "seq" => Ty::Seq(
                    t["m"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|m| (s(&m[0]), s(&m[1]), m.get(2).is_some()))
                        .collect(),
                ),
                "choice" => Ty::Choice {
                    bits: n(t, "bits") as usize,
                    alts: t["m"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|m| (s(&m[0]), s(&m[1])))
                        .collect(),
                },
                "seqof" => Ty::SeqOf {
                    lb: n(t, "lb") as usize,
                    len_bits: n(t, "lenBits") as usize,
                    ub: t["ub"].as_u64().map(|u| u as usize),
                    of: s(&t["of"]),
                },
                "alias" => Ty::Alias(s(&t["of"])),
                k => panic!("unknown kind {k}"),
            };
            let f = &t["fmt"];
            let fmt = Fmt {
                label: f["label"].as_str().map(str::to_string),
                unit: f["unit"].as_str().map(str::to_string),
                scale: f["scale"].as_f64().unwrap_or(1.0),
                decimals: f["decimals"].as_u64().unwrap_or(0) as usize,
                as_: f["as"].as_str().map(str::to_string),
            };
            types.insert(name.clone(), TypeDef { ty, fmt });
        }
        Schema { labels, types }
    })
}

fn def(name: &str) -> &'static TypeDef {
    schema()
        .types
        .get(name)
        .unwrap_or_else(|| panic!("unknown FANS type {name}"))
}

/// Follows aliases to the type that has the encoding.
fn resolve(mut name: &str) -> (&str, &'static Ty) {
    loop {
        match &def(name).ty {
            Ty::Alias(of) => name = of,
            ty => return (name, ty),
        }
    }
}

/// The first format with a unit or formatter along the alias chain.
fn format_of(mut name: &str) -> &'static Fmt {
    loop {
        let d = def(name);
        if d.fmt.unit.is_some() || d.fmt.as_.is_some() {
            return &d.fmt;
        }
        match &d.ty {
            Ty::Alias(of) => name = of,
            _ => return &d.fmt,
        }
    }
}

fn label_of(mut name: &str) -> Option<&'static str> {
    loop {
        let d = def(name);
        if let Some(l) = &d.fmt.label {
            return Some(l);
        }
        match &d.ty {
            Ty::Alias(of) => name = of,
            _ => return None,
        }
    }
}

// ---------------------------------------------------------------- UPER

struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
}

impl Bits<'_> {
    fn read(&mut self, n: usize) -> Option<u64> {
        let mut v = 0u64;
        for _ in 0..n {
            let byte = *self.data.get(self.pos / 8)?;
            v = (v << 1) | ((byte >> (7 - self.pos % 8)) & 1) as u64;
            self.pos += 1;
        }
        Some(v)
    }

    fn remaining(&self) -> usize {
        self.data.len() * 8 - self.pos
    }
}

/// Decoded ASN.1 value: SEQUENCE → object, CHOICE → `{alternative: value}`,
/// SEQUENCE OF → array.
fn decode_type(name: &str, b: &mut Bits) -> Option<Value> {
    Some(match resolve(name).1 {
        Ty::Int { lb, bits, ub } => {
            let v = lb + b.read(*bits)? as i64;
            // The codes above the range are not legal values (a heading of 512).
            if ub.is_some_and(|ub| v > ub) {
                return None;
            }
            json!(v)
        }
        Ty::Bool => json!(b.read(1)? == 1),
        Ty::Null => Value::Null,
        Ty::Enum { bits, values } => json!(values.get(b.read(*bits)? as usize)?),
        Ty::Str {
            lb,
            len_bits,
            char_bits,
            alphabet,
            ub,
        } => {
            let len = lb + b.read(*len_bits)? as usize;
            if ub.is_some_and(|ub| len > ub) {
                return None;
            }
            let mut s = String::with_capacity(len);
            for _ in 0..len {
                let c = b.read(*char_bits)? as u32;
                match alphabet {
                    Some(a) => s.push(*a.get(c as usize)?),
                    None => s.push(char::from_u32(c)?),
                }
            }
            json!(s)
        }
        Ty::Seq(members) => {
            let present: Vec<bool> = members
                .iter()
                .map(|m| {
                    if m.2 {
                        b.read(1).map(|v| v == 1)
                    } else {
                        Some(true)
                    }
                })
                .collect::<Option<_>>()?;
            let mut out = Map::new();
            for (m, p) in members.iter().zip(present) {
                if p {
                    out.insert(m.0.clone(), decode_type(&m.1, b)?);
                }
            }
            Value::Object(out)
        }
        Ty::Choice { bits, alts } => {
            let (alt, ty) = alts.get(b.read(*bits)? as usize)?;
            let mut out = Map::new();
            out.insert(alt.clone(), decode_type(ty, b)?);
            Value::Object(out)
        }
        Ty::SeqOf {
            lb,
            len_bits,
            ub,
            of,
        } => {
            let n = lb + b.read(*len_bits)? as usize;
            if ub.is_some_and(|ub| n > ub) {
                return None;
            }
            let mut out = Vec::with_capacity(n);
            for _ in 0..n {
                out.push(decode_type(of, b)?);
            }
            Value::Array(out)
        }
        Ty::Alias(_) => unreachable!(),
    })
}

// ---------------------------------------------------------------- text

fn choice_parts(v: &Value) -> (&str, &Value) {
    let (k, x) = v.as_object().unwrap().iter().next().unwrap();
    (k.as_str(), x)
}

fn alt_type(ty: &'static Ty, alt: &str) -> &'static str {
    match ty {
        Ty::Choice { alts, .. } => {
            &alts
                .iter()
                .find(|a| a.0 == alt)
                .expect("decoded alternative")
                .1
        }
        _ => unreachable!("not a CHOICE"),
    }
}

fn enum_text(v: &str) -> String {
    match v {
        "at" => "AT".into(),
        "atorafter" => "AT OR AFTER".into(),
        "atorbefore" => "AT OR BEFORE".into(),
        "atorabove" => "AT OR ABOVE".into(),
        "atorbelow" => "AT OR BELOW".into(),
        // Equipment status: asn1c put the ICAO letter in front of each name.
        "aloranA" => "LORAN A".into(),
        "cloranC" => "LORAN C".into(),
        "ddme" => "DME".into(),
        "edecca" => "DECCA".into(),
        "fadf" => "ADF".into(),
        "ggnss" => "GNSS".into(),
        "hhfRTF" => "HF RTF".into(),
        "iinertialNavigation" => "INERTIAL NAVIGATION".into(),
        "lils" => "ILS".into(),
        "momega" => "OMEGA".into(),
        "ovor" => "VOR".into(),
        "pdoppler" => "DOPPLER".into(),
        "rrnavRouteEquipment" => "RNAV ROUTE EQUIPMENT".into(),
        "ttacan" => "TACAN".into(),
        "uuhfRTF" => "UHF RTF".into(),
        "vvhfRTF" => "VHF RTF".into(),
        "eitherSide" => "EITHER SIDE".into(),
        "northEast" => "NORTHEAST".into(),
        "northWest" => "NORTHWEST".into(),
        "southEast" => "SOUTHEAST".into(),
        "southWest" => "SOUTHWEST".into(),
        _ => {
            let mut s = String::new();
            let mut prev_lower = false;
            for c in v.chars() {
                if c.is_ascii_uppercase() && prev_lower {
                    s.push(' ');
                }
                prev_lower = c.is_ascii_lowercase() || c.is_ascii_digit();
                s.push(if c == '-' {
                    ' '
                } else {
                    c.to_ascii_uppercase()
                });
            }
            s
        }
    }
}

fn lat_lon_text(v: &Value, deg: &str, dir: &str) -> String {
    let d = v[deg].as_i64().unwrap_or(0);
    let c = v[dir]
        .as_str()
        .unwrap_or("?")
        .chars()
        .next()
        .unwrap_or('?')
        .to_ascii_uppercase();
    match v.get("minutesLatLon").and_then(Value::as_i64) {
        Some(m) => format!("{d}°{:.1}'{c}", m as f64 / 10.0),
        None => format!("{d}°{c}"),
    }
}

fn is_simple_seq(members: &[(String, String, bool)]) -> bool {
    members.iter().filter(|m| m.2).count() <= 1 && members.len() <= 4
}

fn is_compound(name: &str) -> bool {
    matches!(resolve(name).1, Ty::Seq(m) if !is_simple_seq(m))
}

fn i(v: &Value, k: &str) -> i64 {
    v[k].as_i64().unwrap_or(0)
}

/// Short text for an argument, used to fill the template brackets.
fn text_of(name: &str, v: &Value) -> String {
    let (_, ty) = resolve(name);
    let f = format_of(name);
    if name == "FANSAltitudeFlightLevel" {
        return format!("FL{v}");
    }
    if let (Some(unit), Some(n)) = (&f.unit, v.as_i64()) {
        let x = format!("{:.*}", f.decimals, n as f64 * f.scale);
        return if unit.is_empty() {
            format!("M{x}")
        } else {
            format!("{x}{unit}")
        };
    }
    match f.as_.as_deref() {
        Some("FANSTime") => return format!("{:02}:{:02}", i(v, "hours"), i(v, "minutes")),
        Some("FANSTimestamp") => {
            return format!(
                "{:02}:{:02}:{:02}",
                i(v, "hours"),
                i(v, "minutes"),
                i(v, "seconds")
            )
        }
        Some("FANSLatitude") => return lat_lon_text(v, "latitudeDegrees", "latitudeDirection"),
        Some("FANSLongitude") => return lat_lon_text(v, "longitudeDegrees", "longitudeDirection"),
        Some("FANSBeaconCode") => {
            return v
                .as_array()
                .map(|a| a.iter().map(|d| d.to_string()).collect())
                .unwrap_or_default()
        }
        _ => {}
    }
    match ty {
        Ty::Int { .. } => v.to_string(),
        Ty::Bool => if v.as_bool() == Some(true) {
            "YES"
        } else {
            "NO"
        }
        .into(),
        Ty::Null => String::new(),
        Ty::Enum { .. } => enum_text(v.as_str().unwrap_or("")),
        Ty::Str { .. } => v.as_str().unwrap_or("").trim().to_string(),
        Ty::Choice { .. } => {
            let (alt, x) = choice_parts(v);
            text_of(alt_type(ty, alt), x)
        }
        Ty::SeqOf { of, .. } => {
            let parts: Vec<String> = v
                .as_array()
                .unwrap()
                .iter()
                .map(|x| text_of(of, x))
                .collect();
            parts.join(if is_compound(of) { ", " } else { " " })
        }
        Ty::Seq(members) => {
            let simple = is_simple_seq(members);
            let mut parts = Vec::new();
            for (key, t, _) in members {
                let Some(x) = v.get(key) else { continue };
                let text = text_of(t, x);
                if text.is_empty() {
                    continue;
                }
                match label_of(t) {
                    Some(l) if !simple => parts.push(format!("{l} {text}")),
                    _ => parts.push(text),
                }
            }
            parts.join(if simple { " " } else { ", " })
        }
        Ty::Alias(_) => unreachable!(),
    }
}

// ---------------------------------------------------------------- values

fn snake(s: &str) -> String {
    let mut out = String::new();
    let mut prev_lower = false;
    for c in s.chars() {
        if c.is_ascii_uppercase() && prev_lower {
            out.push('_');
        }
        prev_lower = c.is_ascii_lowercase() || c.is_ascii_digit();
        out.push(if c == '-' {
            '_'
        } else {
            c.to_ascii_lowercase()
        });
    }
    out
}

/// Clearer names for some run-together ASN.1 member names.
fn rename(key: &str) -> Option<&'static str> {
    Some(match key {
        "positioncurrent" => "position",
        "timeatpositioncurrent" => "time",
        "fixnext" => "next_fix",
        "timeetaatfixnext" => "next_fix_eta",
        "fixnextplusone" => "next_next_fix",
        "timeetadestination" => "destination_eta",
        "speedground" => "ground_speed",
        "routeinformation-seqOf" => "route",
        "latitudeLongitude-seqOf" => "points",
        "aTWalongtrackwaypointsequence" => "along_track_waypoints",
        "rTArequiredtimearrivalsequenc" => "required_arrival_times",
        _ => return None,
    })
}

fn scaled(name: &str, n: i64) -> Value {
    let f = format_of(name);
    let x = n as f64 * f.scale;
    let r = 10f64.powi(f.decimals as i32);
    let x = (x * r).round() / r;
    if x.fract() == 0.0 && x.abs() < 1e15 {
        json!(x as i64)
    } else {
        json!(x)
    }
}

fn round5(x: f64) -> f64 {
    (x * 1e5).round() / 1e5
}

fn lat_lon(v: &Value) -> Value {
    let part = |p: &Value, deg: &str, dir: &str| {
        let d = i(p, deg) as f64
            + p.get("minutesLatLon").and_then(Value::as_i64).unwrap_or(0) as f64 / 600.0;
        let neg = matches!(p[dir].as_str(), Some("south") | Some("west"));
        round5(if neg { -d } else { d })
    };
    json!({
        "lat": part(&v["latitude"], "latitudeDegrees", "latitudeDirection"),
        "lon": part(&v["longitude"], "longitudeDegrees", "longitudeDirection"),
    })
}

fn merge(into: &mut Map<String, Value>, v: Value) {
    if let Value::Object(m) = v {
        into.extend(m);
    }
}

fn trimmed(v: &Value) -> Value {
    json!(v.as_str().unwrap_or("").trim())
}

/// A fix (with its coordinates when sent) and a bearing.
fn place_bearing(v: &Value) -> Map<String, Value> {
    let mut out = Map::new();
    out.insert("fix".into(), trimmed(&v["fixName"]));
    if let Some(ll) = v.get("latitudeLongitude") {
        merge(&mut out, lat_lon(ll));
    }
    merge(&mut out, value_of("FANSDegrees", &v["degrees"]));
    out
}

/// `31L` style: the direction and L/R/C.
fn runway(v: &Value) -> Value {
    let config = match v["runwayConfiguration"].as_str() {
        Some("left") => "L",
        Some("right") => "R",
        Some("center") => "C",
        _ => "",
    };
    json!(format!("{:02}{}", i(v, "runwayDirection"), config))
}

fn procedure(v: &Value) -> Value {
    let mut out = Map::new();
    out.insert("name".into(), trimmed(&v["procedure"]));
    if let Some(t) = v.get("procedureTransition") {
        out.insert("transition".into(), trimmed(t));
    }
    Value::Object(out)
}

/// One element of a route: `{fix}` (plus lat/lon when sent), `{lat, lon}`,
/// `{fix, deg, nm}`, `{place_bearings: [{fix, deg}, {fix, deg}]}`,
/// `{airway}` or `{track, points: [{lat, lon}]}`.
fn route_item(v: &Value) -> Value {
    let (alt, x) = choice_parts(v);
    match alt {
        "publishedIdentifier" => {
            let mut out = Map::new();
            out.insert("fix".into(), trimmed(&x["fixName"]));
            if let Some(ll) = x.get("latitudeLongitude") {
                merge(&mut out, lat_lon(ll));
            }
            Value::Object(out)
        }
        "latitudeLongitude" => lat_lon(x),
        "placeBearingPlaceBearing" => json!({
            "place_bearings": x
                .as_array()
                .unwrap()
                .iter()
                .map(|pb| Value::Object(place_bearing(pb)))
                .collect::<Vec<_>>(),
        }),
        "placeBearingDistance" => {
            let mut out = place_bearing(x);
            merge(&mut out, value_of("FANSDistance", &x["distance"]));
            Value::Object(out)
        }
        "airwayIdentifier" => json!({"airway": trimmed(x)}),
        "trackDetail" => json!({
            "track": trimmed(&x["trackName"]),
            "points": x["latitudeLongitude-seqOf"]
                .as_array()
                .unwrap()
                .iter()
                .map(lat_lon)
                .collect::<Vec<_>>(),
        }),
        _ => {
            let (_, ty) = resolve("FANSRouteInformation");
            json!({ snake(alt): value_of(alt_type(ty, alt), x) })
        }
    }
}

/// The route-plans shape of a `[routeclearance]`: airports, runways,
/// procedures, airway intercept, the route items and the clearance as text.
/// Absent parts are left out.
fn route_clearance(v: &Value) -> Value {
    let mut out = Map::new();
    for (key, as_) in [
        ("airportDeparture", "departure_airport"),
        ("airportDestination", "destination_airport"),
        ("airwayIntercept", "airway_intercept"),
    ] {
        if let Some(x) = v.get(key) {
            out.insert(as_.into(), trimmed(x));
        }
    }
    for (key, as_) in [
        ("runwayDeparture", "departure_runway"),
        ("runwayArrival", "arrival_runway"),
    ] {
        if let Some(x) = v.get(key) {
            out.insert(as_.into(), runway(x));
        }
    }
    for (key, as_) in [
        ("procedureDeparture", "departure_procedure"),
        ("procedureApproach", "approach_procedure"),
        ("procedureArrival", "arrival_procedure"),
    ] {
        if let Some(x) = v.get(key) {
            out.insert(as_.into(), procedure(x));
        }
    }
    if let Some(items) = v.get("routeinformation-seqOf").and_then(Value::as_array) {
        out.insert(
            "route".into(),
            Value::Array(items.iter().map(route_item).collect()),
        );
    }
    if let Some(x) = v.get("routeInformationAdditional") {
        out.insert(
            "additional".into(),
            value_of("FANSRouteInformationAdditional", x),
        );
    }
    out.insert("text".into(), json!(text_of("FANSRouteClearance", v)));
    Value::Object(out)
}

/// A speed by its FANSSpeed alternative name and raw value.
fn speed_value(alt: &str, n: i64) -> Value {
    match alt {
        "speedIndicated" => json!({"kt": n * 10}),
        "speedIndicatedMetric" => json!({"kmh": n * 10}),
        "speedTrue" => json!({"kt": n * 10, "true_airspeed": true}),
        "speedTrueMetric" => json!({"kmh": n * 10, "true_airspeed": true}),
        "speedGround" => json!({"kt": n * 10, "ground": true}),
        "speedGroundMetric" => json!({"kmh": n * 10, "ground": true}),
        _ => json!({"mach": n as f64 / 100.0}),
    }
}

/// Structured value of an argument (see the shared CPDLC structure).
fn value_of(name: &str, v: &Value) -> Value {
    let (rname, ty) = resolve(name);
    match rname {
        "FANSRouteClearance" => return route_clearance(v),
        "FANSAltitude" => {
            let (alt, x) = choice_parts(v);
            let n = x.as_i64().unwrap_or(0);
            return match alt {
                "altitudeQNH" => json!({"ft": n * 10}),
                "altitudeQNHMeters" => json!({"m": n}),
                "altitudeQFE" => json!({"ft": n * 10, "qfe": true}),
                "altitudeQFEMeters" => json!({"m": n, "qfe": true}),
                "altitudeGNSSFeet" => json!({"ft": n, "gnss": true}),
                "altitudeGNSSMeters" => json!({"m": n, "gnss": true}),
                "altitudeFlightLevel" => json!({"fl": n}),
                _ => json!({"m": n * 10, "metric_fl": true}),
            };
        }
        "FANSSpeed" => {
            let (alt, x) = choice_parts(v);
            return speed_value(alt, x.as_i64().unwrap_or(0));
        }
        // Typed directly (a position report's ground speed): same shape as
        // one chosen in the FANSSpeed CHOICE.
        "FANSSpeedIndicated"
        | "FANSSpeedIndicatedMetric"
        | "FANSSpeedTrue"
        | "FANSSpeedTrueMetric"
        | "FANSSpeedGround"
        | "FANSSpeedGroundMetric"
        | "FANSSpeedMach"
        | "FANSSpeedMachLarge" => {
            return speed_value(&format!("s{}", &rname[5..]), v.as_i64().unwrap_or(0));
        }
        "FANSFrequencyhf" => return json!({"khz": v}),
        "FANSFrequencyvhf" | "FANSFrequencyuhf" => {
            return json!({"mhz": v.as_i64().unwrap_or(0) as f64 / 1000.0})
        }
        "FANSLatitudeLongitude" => return lat_lon(v),
        "FANSTime" | "FANSRemainingFuel" => return json!({"hh": v["hours"], "mm": v["minutes"]}),
        "FANSBeaconCode" => return json!(text_of(name, v)),
        "FANSFrequency" => {
            let (alt, x) = choice_parts(v);
            return match alt {
                "frequencyhf" => json!({"khz": x}),
                "frequencysatchannel" => json!({"satchannel": x}),
                _ => json!({"mhz": x.as_i64().unwrap_or(0) as f64 / 1000.0}),
            };
        }
        "FANSICAOUnitName" => {
            let (_, facility) = choice_parts(&v["iCAOFacilityIdentification"]);
            return json!({
                "facility": facility.as_str().unwrap_or("").trim(),
                "function": v["iCAOFacilityFunction"],
            });
        }
        "FANSPosition" => {
            let (alt, x) = choice_parts(v);
            return match alt {
                "fixName" => json!({"fix": x.as_str().unwrap_or("").trim()}),
                "navaid" | "airport" => json!({alt: x.as_str().unwrap_or("").trim()}),
                "placeBearingDistance" => {
                    let mut out = Map::new();
                    out.insert(
                        "fix".into(),
                        json!(x["fixName"].as_str().unwrap_or("").trim()),
                    );
                    if let Some(ll) = x.get("latitudeLongitude") {
                        merge(&mut out, lat_lon(ll));
                    }
                    merge(&mut out, value_of("FANSDegrees", &x["degrees"]));
                    merge(&mut out, value_of("FANSDistance", &x["distance"]));
                    Value::Object(out)
                }
                _ => value_of(alt_type(ty, alt), x),
            };
        }
        "FANSDegrees" => {
            let (alt, x) = choice_parts(v);
            return if alt == "degreesTrue" {
                json!({"deg": x, "true": true})
            } else {
                json!({"deg": x})
            };
        }
        "FANSDistance" | "FANSLegDistance" => {
            let (alt, x) = choice_parts(v);
            let n = scaled(alt_type(ty, alt), x.as_i64().unwrap_or(0));
            let lower = alt.to_ascii_lowercase();
            return if lower.contains("km") || lower.contains("metric") {
                json!({"km": n})
            } else {
                json!({"nm": n})
            };
        }
        "FANSWindSpeed" => {
            let (alt, x) = choice_parts(v);
            return if alt == "windSpeedMetric" {
                json!({"kmh": x})
            } else {
                json!({"kt": x})
            };
        }
        _ => {}
    }
    match ty {
        Ty::Int { .. } => scaled(name, v.as_i64().unwrap_or(0)),
        Ty::Str { .. } => json!(v.as_str().unwrap_or("").trim()),
        Ty::Choice { .. } => {
            let (alt, x) = choice_parts(v);
            let inner = value_of(alt_type(ty, alt), x);
            if inner.is_object() {
                inner
            } else {
                json!({ snake(alt): inner })
            }
        }
        Ty::SeqOf { of, .. } => Value::Array(
            v.as_array()
                .unwrap()
                .iter()
                .map(|x| value_of(of, x))
                .collect(),
        ),
        Ty::Seq(members) => {
            let mut out = Map::new();
            for (key, t, _) in members {
                if let Some(x) = v.get(key) {
                    let k = rename(key)
                        .map(str::to_string)
                        .unwrap_or_else(|| snake(key));
                    out.insert(k, value_of(t, x));
                }
            }
            Value::Object(out)
        }
        _ => v.clone(),
    }
}

fn bracket_key(b: &str) -> &str {
    match b {
        "icaounitname" => "unit_name",
        "routeclearance" => "route_clearance",
        "distanceoffset" => "distance_offset",
        "verticalrate" => "vertical_rate",
        "procedurename" => "procedure_name",
        "freetext" => "free_text",
        "icaofacilitydesignation" => "facility_designation",
        "tofrom" => "to_from",
        "errorinformation" => "error_information",
        "beaconcode" => "beacon_code",
        "atiscode" => "atis_code",
        "versionnumber" => "version_number",
        "remainingsouls" => "remaining_souls",
        "remainingfuel" => "remaining_fuel",
        "predepartureclearance" => "predeparture_clearance",
        "positionreport" => "position_report",
        "legtype" => "leg_type",
        "tp4table" => "tp4_table",
        "" => "value",
        b => b,
    }
}

/// Splits an element's value into the arguments its template names.
fn element_args<'a>(
    ty_name: &'a str,
    v: &'a Value,
    count: usize,
) -> Vec<(&'a str, Option<&'a Value>)> {
    if count == 0 {
        return Vec::new();
    }
    match resolve(ty_name).1 {
        Ty::Seq(members) if count > 1 && members.len() == count => members
            .iter()
            .map(|m| (m.1.as_str(), v.get(&m.0)))
            .collect(),
        // A member that is a SEQUENCE OF fills one bracket per item (`CROSS
        // [position] BETWEEN [time] AND [time]` is a position and a SEQUENCE
        // OF two times).
        Ty::Seq(members) if count > 1 => {
            let mut out = Vec::new();
            for m in members {
                match (resolve(&m.1).1, v.get(&m.0)) {
                    (Ty::SeqOf { of, .. }, Some(Value::Array(items))) => {
                        out.extend(items.iter().map(|x| (of.as_str(), Some(x))))
                    }
                    (_, x) => out.push((m.1.as_str(), x)),
                }
            }
            if out.len() == count {
                out
            } else {
                vec![(ty_name, Some(v))]
            }
        }
        Ty::SeqOf { of, .. } if count > 1 && v.as_array().map(Vec::len) == Some(count) => v
            .as_array()
            .unwrap()
            .iter()
            .map(|x| (of.as_str(), Some(x)))
            .collect(),
        _ => vec![(ty_name, Some(v))],
    }
}

fn element(choice_type: &str, v: &Value) -> CpdlcElement {
    let ty = resolve(choice_type).1;
    let (tag, value) = choice_parts(v);
    let arg_type = alt_type(ty, tag);
    let label = schema()
        .labels
        .get(tag)
        .cloned()
        .unwrap_or_else(|| tag.to_string())
        .replace("][", "] [");
    // Bracket names in order.
    let mut brackets = Vec::new();
    let mut rest = label.as_str();
    while let Some(s) = rest.find('[') {
        let Some(e) = rest[s..].find(']') else { break };
        brackets.push(&rest[s + 1..s + e]);
        rest = &rest[s + e + 1..];
    }
    let args = element_args(arg_type, value, brackets.len());
    // The template's spacing is collapsed; argument text (free text) is kept
    // as sent.
    let collapse = |s: &str| {
        let mut out = String::new();
        let mut space = false;
        for c in s.chars() {
            if c.is_whitespace() {
                space = true;
            } else {
                if space {
                    out.push(' ');
                }
                space = false;
                out.push(c);
            }
        }
        if space {
            out.push(' ');
        }
        out
    };
    let mut values = Map::new();
    let mut text = String::new();
    let mut literal = String::new();
    let mut rest = label.as_str();
    for (n, bracket) in brackets.iter().enumerate() {
        let s = rest.find('[').unwrap();
        let e = s + rest[s..].find(']').unwrap();
        literal.push_str(&rest[..s]);
        rest = &rest[e + 1..];
        let Some((t, Some(x))) = args.get(n) else {
            continue;
        };
        let base = bracket_key(bracket);
        let mut key = base.to_string();
        let mut k = 2;
        while values.contains_key(&key) {
            key = format!("{base}_{k}");
            k += 1;
        }
        values.insert(key, value_of(t, x));
        let arg = text_of(t, x);
        if arg.is_empty() {
            continue;
        }
        text.push_str(&collapse(&literal));
        text.push_str(&arg);
        literal.clear();
    }
    literal.push_str(rest);
    text.push_str(&collapse(&literal));
    let text = text.trim().to_string();
    let digits: String = tag[2..].chars().take_while(char::is_ascii_digit).collect();
    let id = format!("{}M{digits}", tag[..1].to_ascii_uppercase());
    CpdlcElement {
        id,
        tag: tag.to_string(),
        label,
        text,
        values,
    }
}

/// Decode a FANS-1/A ATC message body (the octets after the ARINC 622
/// IMI + aircraft registration, before the CRC). None when not even the
/// header and first element decode.
pub fn decode(body: &[u8], downlink: bool) -> Option<CpdlcMessage> {
    let (msg_type, elem_type) = if downlink {
        ("FANSATCDownlinkMessage", "FANSATCDownlinkMsgElementId")
    } else {
        ("FANSATCUplinkMessage", "FANSATCUplinkMsgElementId")
    };
    let Ty::Seq(members) = resolve(msg_type).1 else {
        unreachable!()
    };
    // A regenerated schema must keep header, first element, further elements.
    if members.len() != 3 || members[0].0 != "aTCMessageheader" || !members[2].0.ends_with("seqOf")
    {
        return None;
    }
    let mut b = Bits { data: body, pos: 0 };
    let has_more = b.read(1)? == 1;
    let header = decode_type(&members[0].1, &mut b)?;
    let mut m = CpdlcMessage {
        direction: if downlink { "downlink" } else { "uplink" },
        min: header["msgIdentificationNumber"].as_u64().map(|v| v as u8),
        mrn: header
            .get("msgReferenceNumber")
            .and_then(Value::as_u64)
            .map(|v| v as u8),
        timestamp: header.get("timestamp").map(|t| text_of("FANSTimestamp", t)),
        elements: vec![element(elem_type, &decode_type(elem_type, &mut b)?)],
        text: String::new(),
        complete: false,
    };
    m.complete = true;
    if has_more {
        match decode_type(&members[2].1, &mut b) {
            Some(Value::Array(more)) => {
                m.elements
                    .extend(more.iter().map(|e| element(elem_type, e)));
            }
            _ => m.complete = false,
        }
    }
    // Unaligned PER pads to a whole octet only.
    if b.remaining() >= 8 {
        m.complete = false;
    }
    m.text = m
        .elements
        .iter()
        .map(|e| e.text.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    Some(m)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn schema_loads_every_type() {
        assert!(schema().types.len() > 200);
        assert_eq!(
            schema().labels["uM20Altitude"],
            "CLIMB TO AND MAINTAIN [altitude]"
        );
    }

    #[test]
    fn route_clearances_use_the_route_plans_shape() {
        // Encoded from the schema; acars-decoder-typescript and
        // event-digger decode the same vectors to the same values.
        let m = decode(
            &hex("263822543EA972A34B8B1E64C78D62458B6AD3590A2D4A915A44853A73182142428B52A458E73164CCD90009425969362D293505900F08A0C287161448B192BACE8352081B30011E00368002280040"),
            false,
        )
        .unwrap();
        assert!(m.complete);
        assert_eq!(m.elements[0].id, "UM80");
        let mut rc = m.elements[0].values["route_clearance"].clone();
        rc.as_object_mut().unwrap().remove("text");
        assert_eq!(
            rc,
            json!({
                "departure_airport": "KJFK",
                "destination_airport": "EGLL",
                "departure_runway": "31L",
                "departure_procedure": {"name": "DEEZZ5", "transition": "BETTE"},
                "arrival_runway": "27R",
                "arrival_procedure": {"name": "BNN1A"},
                "route": [
                    {"fix": "BETTE"},
                    {"airway": "N123"},
                    {"lat": 50.0, "lon": -40.5},
                    {"fix": "MERIT", "deg": 90, "nm": 12},
                    {"place_bearings": [
                        {"fix": "ABC", "deg": 45, "true": true},
                        {"fix": "DEF", "deg": 300},
                    ]},
                    {"track": "NATA", "points": [
                        {"lat": 51.0, "lon": -30.0},
                        {"lat": 52.0, "lon": -20.0},
                    ]},
                ],
            })
        );

        let m = decode(
            &hex("06A789327CDA72406545CB9023294FA732CD48F6A300D8A53772"),
            false,
        )
        .unwrap();
        let text = "Airway intercept Q99, Route ROSLY 41\u{b0}12.3'N 70\u{b0}0.6'W J79";
        assert_eq!(m.text, format!("CLEARED TO LOMSI VIA {text}"));
        assert_eq!(
            Value::Object(m.elements[0].values.clone()),
            json!({
                "position": {"fix": "LOMSI"},
                "route_clearance": {
                    "airway_intercept": "Q99",
                    "route": [{"fix": "ROSLY", "lat": 41.205, "lon": -70.01}, {"airway": "J79"}],
                    "text": text,
                },
            })
        );
    }

    #[test]
    fn wilco_downlink() {
        // H1 USADCXA.AT1.N872CB6A96B8E600EE01 (payload without CRC).
        let m = decode(&hex("6A96B8E600"), true).unwrap();
        assert_eq!((m.min, m.mrn), (Some(21), Some(11)));
        assert_eq!(m.timestamp.as_deref(), Some("11:35:38"));
        assert_eq!(m.text, "WILCO");
        assert_eq!(m.elements[0].id, "DM0");
        assert!(m.complete);
    }

    #[test]
    fn contact_with_position_unit_and_frequency() {
        // libacars programming guide: /AKLCDYA.AT1.9V-SVG21D0755D84...
        let m = decode(
            &hex("21D0755D84AD067448398722949A7521C8AB4A1C8EAB5C"),
            false,
        )
        .unwrap();
        assert_eq!(m.min, Some(3));
        assert_eq!(m.timestamp.as_deref(), Some("20:07:21"));
        let e = &m.elements[0];
        assert_eq!(e.id, "UM118");
        assert_eq!(e.text, "AT VANDA CONTACT CHRISTCHURCH CONTROL 128.100 MHz");
        assert_eq!(
            Value::Object(e.values.clone()),
            json!({
                "position": {"fix": "VANDA"},
                "unit_name": {"facility": "CHRISTCHURCH", "function": "control"},
                "frequency": {"mhz": 128.1},
            })
        );
    }

    #[test]
    fn climb_and_report_two_elements() {
        // /NYCODYA.AT1.PH-TFME208239514CB910397203565
        let m = decode(&hex("E208239514CB91039720"), false).unwrap();
        assert_eq!((m.min, m.mrn), (Some(4), Some(4)));
        assert_eq!(m.text, "CLIMB TO AND MAINTAIN FL400, REPORT LEVEL FL400");
        assert_eq!(m.elements[1].id, "UM129");
        assert_eq!(
            Value::Object(m.elements[0].values.clone()),
            json!({"altitude": {"fl": 400}})
        );
    }

    #[test]
    fn position_report() {
        // libacars cpdlc_get_position example /MSTEC7X.AT1.VT-ANK...
        let body = hex("A094D88C3D903BB465D0723053B2E5123CFA53279400014B0894A2C6A73CBD8F52447AF1244CB4C9B94600089D65C84314892694587510528B1A9CF41169D440C1AB36A0");
        let m = decode(&body, true).unwrap();
        assert!(m.complete);
        assert_eq!(
            m.elements.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(),
            ["DM48", "DM67"]
        );
        let pr = &m.elements[0].values["position_report"];
        assert_eq!(pr["position"], json!({"lat": 52.67833, "lon": 7.23333}));
        assert_eq!(pr["altitude"], json!({"fl": 400}));
        assert_eq!(
            pr["next_fix"],
            json!({"fix": "GORLO", "deg": 161, "nm": 0.5})
        );
        assert_eq!(pr["speed"], json!({"mach": 0.84}));
        assert_eq!(
            pr["winds"],
            json!({"wind_direction": 330, "wind_speed": {"kt": 35}})
        );
        assert!(m.elements[0]
            .text
            .starts_with("POSITION REPORT 52°40.7'N 7°14.0'E, "));
        assert_eq!(m.elements[1].text, "DIRECT REFSO EST 0535");
    }

    #[test]
    fn connect_request_and_confirm() {
        // /ABJCAYA.CR1.N199512023A268E2499326F9 (uplink)
        let m = decode(&hex("2023A268E2499326"), false).unwrap();
        assert_eq!(m.text, "DIII LABEL B");
        assert_eq!(
            Value::Object(m.elements[0].values.clone()),
            json!({"facility_designation": "DIII", "tp4_table": "labelB"})
        );
        // /USADCXA.CC1.N935JB600145D3491002E2 (downlink)
        let m = decode(&hex("600145D34910"), true).unwrap();
        assert_eq!(m.elements[0].id, "DM73");
        assert_eq!(m.elements[0].values["version_number"], json!(1));
    }

    fn body(text: &str) -> Vec<u8> {
        // ARINC 622 text without the envelope and the CRC trailer.
        let h = &text["/KZNYCYA.AT1.N123AB".len()..];
        hex(&h[..h.len() - 4])
    }

    #[test]
    fn a_pair_of_values_fills_both_brackets() {
        let cases = [
            (
                "/KZNYCYA.AT1.N123AB0399090A7C2A95725995408EEC",
                "CROSS BOBTU BETWEEN FL330 AND FL370",
                json!({"position": {"fix": "BOBTU"}, "altitude": {"fl": 330}, "altitude_2": {"fl": 370}}),
            ),
            (
                "/KZNYCYA.AT1.N123AB039B297320D8600D78EBBA",
                "CROSS KLAX BETWEEN 12:00 AND 13:30",
                json!({"position": {"airport": "KLAX"}, "time": {"hh": 12, "mm": 0}, "time_2": {"hh": 13, "mm": 30}}),
            ),
            (
                "/KZNYCYA.AT1.N123AB03B3A4512150A31C",
                "AT 09:05 EXPECT 250 kts TO 280 kts",
                json!({"time": {"hh": 9, "mm": 5}, "speed": {"kt": 250}, "speed_2": {"kt": 280}}),
            ),
            (
                "/KZNYCYA.AT1.N123AB03B409362D29353475407F57",
                "AT MERIT EXPECT M0.78 TO M0.82",
                json!({"position": {"fix": "MERIT"}, "speed": {"mach": 0.78}, "speed_2": {"mach": 0.82}}),
            ),
            (
                "/KZNYCYA.AT1.N123AB03B4E348545C10AB",
                "AT FL240 EXPECT 280 kts TO 300 kts",
                json!({"altitude": {"fl": 240}, "speed": {"kt": 280}, "speed_2": {"kt": 300}}),
            ),
        ];
        for (text, sentence, values) in cases {
            let m = decode(&body(text), false).unwrap();
            assert!(m.complete, "{text}");
            assert_eq!(m.text, sentence);
            assert_eq!(Value::Object(m.elements[0].values.clone()), values);
        }
    }

    #[test]
    fn values_outside_the_legal_range_stop_the_decode() {
        // Heading 512 (1..360) and hour 31 (0..23) fit the bits but are
        // not legal.
        let m = decode(&body("/KZNYCYA.AT1.N123AB03AF03FEDB15"), false);
        assert!(m.map_or(true, |m| !m.complete && m.elements.is_empty()));
        let m = decode(&body("/KZNYCYA.AT1.N123AB23FC000000FED4"), true);
        assert!(m.map_or(true, |m| !m.complete));
    }

    #[test]
    fn truncated_is_incomplete() {
        let m = decode(&hex("A094D88C3D903BB465D0723053B2E5123CFA5327940001"), true);
        assert!(m.map_or(true, |m| !m.complete));
    }

    #[test]
    fn rejects_empty() {
        assert!(decode(&[], true).is_none());
    }
}
