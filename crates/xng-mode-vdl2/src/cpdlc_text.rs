//! ATN-B1 CPDLC message text from the decoded ASN.1 value.
//!
//! [`message`] turns an `ATCUplinkMessage` / `ATCDownlinkMessage` value from
//! the PER decoder ([`crate::asn1per`]) into the header fields and one entry
//! per message element: its name, the phraseology from the ICAO module
//! (`atn_cpdlc_tables`), the argument values as text and the phrase with the
//! values filled in. Argument types are read through the schema, so every
//! element the module defines gets its values; the common types (levels,
//! times, positions, speeds, frequencies, ...) are written the way
//! controllers and pilots read them.

use serde_json::{json, Value};

use crate::asn1per::{choice, Schema};
use crate::atn_cpdlc::{DOWNLINK_ELEMENTS, UPLINK_ELEMENTS};

/// Header and elements of an ATC uplink or downlink message.
pub fn message(v: &Value, downlink: bool) -> Value {
    let h = &v["header"];
    let mut out = json!({
        "msg_id": h["messageIdNumber"],
        "msg_ref": h.get("messageRefNumber").cloned().unwrap_or(Value::Null),
        "logical_ack": match h["logicalAck"].as_str() {
            Some("required") => "required",
            _ => "not-required",
        },
    });
    if let Some(ts) = timestamp(&h["dateTime"]) {
        out["timestamp"] = json!(ts);
    }
    let data = message_data(&v["messageData"], downlink);
    if let Value::Object(m) = data {
        if let Some(o) = out.as_object_mut() {
            o.extend(m);
        }
    }
    out
}

/// `elements` (and `route_clearances`) of an ATC message data value, also
/// the carried data of a forwarded message.
pub fn message_data(data: &Value, downlink: bool) -> Value {
    let s = Schema::atn();
    let (table, id_type): (&[(&str, &str, &str)], &str) = if downlink {
        (&DOWNLINK_ELEMENTS, "ATCDownlinkMsgElementId")
    } else {
        (&UPLINK_ELEMENTS, "ATCUplinkMsgElementId")
    };
    let id_ty = s.type_id(id_type).map(|t| s.ty(t));
    let elements: Vec<Value> = data["elementIds"]
        .as_array()
        .map(|a| a.as_slice())
        .unwrap_or_default()
        .iter()
        .filter_map(|e| {
            let (name, value) = choice(e)?;
            let (_, arg_ty, phrase) = table.iter().find(|(n, _, _)| *n == name).copied()?;
            let phrase = clean_phrase(phrase);
            let mut el = json!({ "element": name, "phrase": phrase });
            if arg_ty == "NULL" {
                el["text"] = json!(phrase);
                return Some(el);
            }
            el["argument_type"] = json!(arg_ty);
            let member = id_ty.and_then(|t| t.el.iter().find(|m| m.n == name));
            let mut args = Vec::new();
            if let Some(m) = member {
                format_value(s, m.t, value, &mut args);
            }
            el["text"] = json!(fill_phrase(phrase, &args));
            el["arguments"] = json!(args);
            Some(el)
        })
        .collect();
    let mut out = json!({ "elements": elements });
    if let Some(rcs) = data["constrainedData"]["routeClearanceData"].as_array() {
        if let Some(t) = s.type_id("RouteClearance") {
            let texts: Vec<Value> = rcs
                .iter()
                .map(|rc| {
                    let mut parts = Vec::new();
                    format_value(s, t, rc, &mut parts);
                    json!(parts.join(" "))
                })
                .collect();
            out["route_clearances"] = json!(texts);
        }
    }
    out
}

/// `YYYY-MM-DDTHH:MM:SSZ` from a DateTimeGroup value.
pub fn timestamp(dt: &Value) -> Option<String> {
    let d = &dt["date"];
    let t = &dt["timehhmmss"];
    let n = |v: &Value| v.as_i64();
    Some(format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        n(&d["year"])?,
        n(&d["month"])?,
        n(&d["day"])?,
        n(&t["hoursminutes"]["hours"])?,
        n(&t["hoursminutes"]["minutes"])?,
        n(&t["seconds"])?
    ))
}

/// The phrase without the module's urgency, alert and response notes
/// (`NEGATIVE Urg(N)/Alr(L)/Resp(N)` -> `NEGATIVE`).
fn clean_phrase(phrase: &str) -> &str {
    match phrase.find(" Urg(") {
        Some(i) => phrase[..i].trim_end(),
        None => phrase,
    }
}

/// Replace each `[placeholder]` of a phrase with the next value.
pub fn fill_phrase(phrase: &str, vals: &[String]) -> String {
    let mut out = String::new();
    let mut vi = 0;
    let mut rest = phrase;
    while let Some(i) = rest.find('[') {
        out.push_str(&rest[..i]);
        // A few phrases in the module run into their placeholder
        // (`ETA[position][time]`).
        if out.ends_with(|c: char| c.is_ascii_alphanumeric() || c == ']') {
            out.push(' ');
        }
        match rest[i..].find(']') {
            Some(j) => {
                match vals.get(vi) {
                    Some(v) => out.push_str(v),
                    None => out.push_str(&rest[i..i + j + 1]),
                }
                vi += 1;
                rest = &rest[i + j + 1..];
            }
            None => break,
        }
    }
    out.push_str(rest);
    out
}

/// Append the text of a value of type `t`: one string for each of the
/// common argument types, else the values of its parts in order.
fn format_value(s: &Schema, t: usize, v: &Value, out: &mut Vec<String>) {
    let ty = s.ty(t);
    if let Some(text) = known(ty.n.as_str(), v) {
        out.push(text);
        return;
    }
    match ty.k.as_str() {
        "CHOICE" => {
            if let Some((alt, val)) = choice(v) {
                if let Some(m) = ty.el.iter().find(|m| m.n == alt) {
                    format_value(s, m.t, val, out);
                }
            }
        }
        "SEQUENCE" => {
            for m in &ty.el {
                if let Some(x) = v.get(&m.n) {
                    format_value(s, m.t, x, out);
                }
            }
        }
        "SEQUENCE_OF" => {
            if let (Some(items), Some(m)) = (v.as_array(), ty.el.first()) {
                for x in items {
                    format_value(s, m.t, x, out);
                }
            }
        }
        "NULL" => {}
        "ENUM" => out.push(words(v.as_str().unwrap_or_default())),
        "STR" => out.push(v.as_str().unwrap_or_default().to_string()),
        "INT" | "BOOL" => out.push(v.to_string()),
        _ => out.push(
            v.get("hex")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
        ),
    }
}

/// `eitherSide` -> `EITHER SIDE`, `at-or-less` -> `AT OR LESS`.
fn words(name: &str) -> String {
    let mut out = String::new();
    for (i, c) in name.chars().enumerate() {
        if c == '-' || c == '_' {
            out.push(' ');
        } else {
            if c.is_ascii_uppercase() && i > 0 && !out.ends_with(' ') {
                out.push(' ');
            }
            out.push(c.to_ascii_uppercase());
        }
    }
    out
}

fn int(v: &Value) -> Option<i64> {
    v.as_i64()
}

/// The text of the common argument types, by ASN.1 type name.
fn known(name: &str, v: &Value) -> Option<String> {
    let alt = || choice(v);
    Some(match name {
        "Level" => match alt()? {
            ("singleLevel", l) => level_type(l)?,
            ("blockLevel", b) => {
                let b = b.as_array()?;
                format!("{} TO {}", level_type(b.first()?)?, level_type(b.get(1)?)?)
            }
            _ => return None,
        },
        "LevelType" => level_type(v)?,
        "Time" | "RemainingFuel" => time(v)?,
        "Timehhmmss" => format!("{}:{:02}", time(&v["hoursminutes"])?, int(&v["seconds"])?),
        "Position" => position(v)?,
        "PublishedIdentifier" => published(v)?,
        "PlaceBearingDistance" => format!(
            "{} {} {}",
            published(&v["publishedIdentifier"])?,
            degrees(&v["degrees"])?,
            distance(&v["distance"])?
        ),
        "PlaceBearing" => format!(
            "{} {}",
            published(&v["publishedIdentifier"])?,
            degrees(&v["degrees"])?
        ),
        "LatitudeLongitude" => lat_lon(v)?,
        "Speed" => speed(v)?,
        "Degrees" => degrees(v)?,
        "Distance" => distance(v)?,
        "DistanceSpecified" => match alt()? {
            ("distanceSpecifiedNm", n) => format!("{} NM", int(n)?),
            ("distanceSpecifiedKm", n) => format!("{} KM", int(n)?),
            _ => return None,
        },
        "Frequency" => match alt()? {
            ("frequencyhf", n) => format!("{} KHZ", int(n)?),
            ("frequencyvhf", n) => format!("{:.3} MHZ", int(n)? as f64 * 0.005),
            ("frequencyuhf", n) => format!("{:.3} MHZ", int(n)? as f64 * 0.025),
            ("frequencysatchannel", n) => format!("SATCOM {}", n.as_str()?),
            _ => return None,
        },
        "Altimeter" => match alt()? {
            ("altimeterEnglish", n) => format!("{:.2} IN", int(n)? as f64 / 100.0),
            ("altimeterMetric", n) => format!("{:.1} HPA", int(n)? as f64 / 10.0),
            _ => return None,
        },
        "VerticalRate" => match alt()? {
            ("verticalRateEnglish", n) => format!("{} FT/MIN", int(n)? * 10),
            ("verticalRateMetric", n) => format!("{} M/MIN", int(n)? * 10),
            _ => return None,
        },
        "RVR" => match alt()? {
            ("rVRFeet", n) => format!("{} FT", int(n)?),
            ("rVRMeters", n) => format!("{} M", int(n)?),
            _ => return None,
        },
        "Runway" => {
            let side = match v["configuration"].as_str()? {
                "left" => "L",
                "right" => "R",
                "center" => "C",
                _ => "",
            };
            format!("RWY {:02}{side}", int(&v["direction"])?)
        }
        "ProcedureName" => {
            let mut s = v["procedure"].as_str()?.to_string();
            if let Some(t) = v.get("transition").and_then(Value::as_str) {
                s = format!("{s}.{t}");
            }
            format!("{s} {}", words(v["type"].as_str()?))
        }
        "UnitName" => {
            let mut s = v["facilityDesignation"].as_str()?.to_string();
            if let Some(n) = v.get("facilityName").and_then(Value::as_str) {
                s = format!("{s} {n}");
            }
            format!("{s} {}", words(v["facilityFunction"].as_str()?))
        }
        "Facility" => match alt()? {
            ("facilityDesignation", f) => f.as_str()?.to_string(),
            _ => "NO FACILITY".into(),
        },
        "Code" => v
            .as_array()?
            .iter()
            .map(|d| int(d).map(|d| d.to_string()))
            .collect::<Option<String>>()?,
        "LegType" => match alt()? {
            ("legTime", n) => format!("{} MIN", int(n)?),
            ("legDistance", d) => match choice(d)? {
                ("legDistanceEnglish", n) => format!("{} NM", int(n)?),
                (_, n) => format!("{} KM", int(n)?),
            },
            _ => return None,
        },
        "Winds" => {
            let speed = match choice(&v["speed"])? {
                ("windSpeedEnglish", n) => format!("{} KT", int(n)?),
                (_, n) => format!("{} KM/H", int(n)?),
            };
            format!("{:03}/{speed}", int(&v["direction"])?)
        }
        "Temperature" => format!("{} C", int(v)?),
        "RouteClearanceIndex" => format!("(route clearance #{})", int(v)?),
        "VersionNumber" => format!("V{}", int(v)?),
        _ => return None,
    })
}

fn level_type(v: &Value) -> Option<String> {
    Some(match choice(v)? {
        ("levelFeet", n) => format!("{} FT", int(n)? * 10),
        ("levelMeters", n) => format!("{} M", int(n)?),
        ("levelFlightLevel", n) => format!("FL{:03}", int(n)?),
        ("levelFlightLevelMetric", n) => format!("{} M", int(n)? * 10),
        _ => return None,
    })
}

fn time(v: &Value) -> Option<String> {
    Some(format!(
        "{:02}:{:02}",
        int(&v["hours"])?,
        int(&v["minutes"])?
    ))
}

fn speed(v: &Value) -> Option<String> {
    Some(match choice(v)? {
        ("speedIndicated", n) => format!("{} KT", int(n)?),
        ("speedIndicatedMetric", n) => format!("{} KM/H", int(n)?),
        ("speedTrue", n) => format!("{} KT TAS", int(n)?),
        ("speedTrueMetric", n) => format!("{} KM/H TAS", int(n)?),
        ("speedGround", n) => format!("{} KT GS", int(n)?),
        ("speedGroundMetric", n) => format!("{} KM/H GS", int(n)?),
        ("speedMach", n) => format!("M{:.3}", int(n)? as f64 / 1000.0),
        _ => return None,
    })
}

fn degrees(v: &Value) -> Option<String> {
    Some(match choice(v)? {
        ("degreesMagnetic", n) => format!("{:03} DEG", int(n)?),
        ("degreesTrue", n) => format!("{:03} DEG TRUE", int(n)?),
        _ => return None,
    })
}

fn distance(v: &Value) -> Option<String> {
    Some(match choice(v)? {
        ("distanceNm", n) => format!("{:.1} NM", int(n)? as f64 / 10.0),
        ("distanceKm", n) => format!("{:.2} KM", int(n)? as f64 / 4.0),
        _ => return None,
    })
}

fn position(v: &Value) -> Option<String> {
    Some(match choice(v)? {
        ("fixName" | "navaid", p) => named_point(p)?,
        ("airport", a) => a.as_str()?.to_string(),
        ("latitudeLongitude", ll) => lat_lon(ll)?,
        ("placeBearingDistance", p) => known("PlaceBearingDistance", p)?,
        _ => return None,
    })
}

fn published(v: &Value) -> Option<String> {
    named_point(choice(v)?.1)
}

/// A fix or navaid name, with its coordinates when sent.
fn named_point(p: &Value) -> Option<String> {
    let name = p["name"].as_str()?.to_string();
    Some(match p.get("latlon").and_then(lat_lon) {
        Some(ll) => format!("{name} ({ll})"),
        None => name,
    })
}

fn lat_lon(v: &Value) -> Option<String> {
    let mut parts = Vec::new();
    if let Some(lat) = v.get("latitude") {
        let dir = if lat["latitudeDirection"].as_str()? == "south" {
            "S"
        } else {
            "N"
        };
        parts.push(format!("{}{dir}", angle(&lat["latitudeType"])?));
    }
    if let Some(lon) = v.get("longitude") {
        let dir = if lon["longitudeDirection"].as_str()? == "west" {
            "W"
        } else {
            "E"
        };
        parts.push(format!("{}{dir}", angle(&lon["longitudeType"])?));
    }
    (!parts.is_empty()).then(|| parts.join(" "))
}

/// A latitude or longitude in any of its three forms.
fn angle(v: &Value) -> Option<String> {
    let (alt, x) = choice(v)?;
    let whole = |x: &Value| {
        x.get("latitudeWholeDegrees")
            .or_else(|| x.get("longitudeWholeDegrees"))
            .and_then(int)
    };
    Some(if alt.ends_with("Degrees") {
        format!("{:.3}", int(x)? as f64 / 1000.0)
    } else if alt.ends_with("DegreesMinutes") {
        format!(
            "{} {:05.2}'",
            whole(x)?,
            int(&x["minutesLatLon"])? as f64 / 100.0
        )
    } else {
        format!(
            "{} {:02}'{:02}\"",
            whole(x)?,
            int(&x["latlonWholeMinutes"])?,
            int(&x["secondsLatLon"])?
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_split_camel_case_and_hyphens() {
        assert_eq!(words("eitherSide"), "EITHER SIDE");
        assert_eq!(words("at-or-less"), "AT OR LESS");
    }

    #[test]
    fn level_time_and_position_text() {
        let s = Schema::atn();
        let t = s.type_id("TimeLevel").unwrap();
        let v = json!({
            "time": { "hours": 9, "minutes": 39 },
            "level": { "singleLevel": { "levelFlightLevel": 350 } }
        });
        let mut args = Vec::new();
        format_value(s, t, &v, &mut args);
        assert_eq!(args, ["09:39", "FL350"]);
        assert_eq!(
            fill_phrase("AT [time] DESCEND TO [level]", &args),
            "AT 09:39 DESCEND TO FL350"
        );

        let p = json!({ "placeBearingDistance": {
            "publishedIdentifier": { "fixName": { "name": "BOREL" } },
            "degrees": { "degreesMagnetic": 90 },
            "distance": { "distanceNm": 125 }
        }});
        assert_eq!(position(&p).unwrap(), "BOREL 090 DEG 12.5 NM");
    }
}
