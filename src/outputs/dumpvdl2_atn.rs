//! ATN application layers (ACSE, CPDLC, CM, ADS-C v2) in dumpvdl2's
//! `decoded:json` shape, for the dumpvdl2-shaped Airframes feed.
//!
//! xng decodes these PDUs with its table-driven PER decoder
//! (`xng_mode_vdl2::asn1per`), which yields a plain JSON tree named after the
//! ASN.1 definitions. dumpvdl2 prints the same values through per-type
//! formatter tables: each ASN.1 type has a JSON key and a way to print it
//! (an object of members, a choice, a number with a unit, a label list...).
//! Those key names, units and label dictionaries are the output interface
//! the Airframes ingest reads, and live in `dumpvdl2_atn_labels.json`
//! (see PROVENANCE.md in xng-mode-vdl2). A type with no entry is omitted,
//! as in dumpvdl2.

use std::collections::HashMap;
use std::sync::OnceLock;

use serde::Deserialize;
use serde_json::{json, Map, Value};
use xng_mode_vdl2::asn1per::{Schema, Type};

/// Which formatter table a value is printed with.
#[derive(Clone, Copy)]
pub enum Table {
    /// ACSE (X.227) types.
    Acse,
    /// The ICAO applications: CPDLC, CM, ADS-C v2.
    Icao,
}

#[derive(Deserialize)]
struct Labels {
    /// Type name -> [formatter, JSON key]; a null formatter omits the type.
    icao: HashMap<String, (Option<String>, String)>,
    acse: HashMap<String, (Option<String>, String)>,
    /// Formatter -> [unit, multiplier] for numbers printed with a unit.
    units: HashMap<String, (String, f64)>,
    /// Formatter -> dictionary of bit labels (BIT STRING flags).
    bit_labels: HashMap<String, String>,
    /// Formatter -> dictionary of value labels (INTEGER printed as an enum).
    int_enums: HashMap<String, String>,
    /// Formatter -> dictionary of choice labels (CPDLC message elements).
    choice_labels: HashMap<String, String>,
    dicts: HashMap<String, Vec<(i64, String)>>,
}

fn labels() -> &'static Labels {
    static L: OnceLock<Labels> = OnceLock::new();
    L.get_or_init(|| {
        serde_json::from_str(include_str!("dumpvdl2_atn_labels.json"))
            .expect("embedded dumpvdl2 ATN labels parse")
    })
}

fn dict<'a>(name: &str, id: i64) -> Option<&'a str> {
    labels()
        .dicts
        .get(name)?
        .iter()
        .find(|(k, _)| *k == id)
        .map(|(_, v)| v.as_str())
}

/// The JSON object dumpvdl2 prints for a decoded value of ASN.1 type
/// `type_name` (`{key: value}`), or an empty object when the type is not
/// printed.
pub fn node(table: Table, type_name: &str, value: &Value) -> Value {
    let s = Schema::atn();
    let mut out = Map::new();
    if let Some(t) = s.type_id(type_name) {
        Printer { s, table }.put(&mut out, t, value);
    }
    Value::Object(out)
}

struct Printer {
    s: &'static Schema,
    table: Table,
}

/// libacars prints doubles with "%f": six decimals.
fn f6(v: f64) -> Value {
    let r: f64 = format!("{v:.6}").parse().unwrap_or(v);
    json!(r)
}

fn with_unit(v: &Value, unit: &str, mult: f64) -> Option<Value> {
    Some(json!({ "val": f6(v.as_f64()? * mult), "unit": unit }))
}

fn bytes(v: &Value) -> Vec<u8> {
    xng_mode_vdl2::asn1per::value_bytes(v).unwrap_or_default()
}

/// The chosen alternative of a decoded CHOICE: (member index, value).
fn chosen<'a>(ty: &Type, v: &'a Value) -> Option<(usize, &'a Value)> {
    let (name, val) = v.as_object()?.iter().next()?;
    Some((ty.el.iter().position(|m| &m.n == name)?, val))
}

/// Member `i` of a decoded SEQUENCE.
fn member<'a>(ty: &Type, v: &'a Value, i: usize) -> Option<&'a Value> {
    v.get(&ty.el.get(i)?.n)
}

impl Printer {
    /// Print `v` (of type `t`) into `out` under its key, when the table has
    /// the type.
    fn put(&self, out: &mut Map<String, Value>, t: usize, v: &Value) {
        let ty = self.s.ty(t);
        let table = match self.table {
            Table::Acse => &labels().acse,
            Table::Icao => &labels().icao,
        };
        let Some((Some(fmt), label)) = table.get(&ty.n) else {
            return;
        };
        if let Some(x) = self.format(fmt, label, ty, v) {
            out.insert(label.clone(), x);
        }
    }

    fn format(&self, fmt: &str, label: &str, ty: &Type, v: &Value) -> Option<Value> {
        let l = labels();
        Some(match fmt {
            "SEQUENCE_icao" | "SEQUENCE_acse" => {
                let mut o = Map::new();
                for m in &ty.el {
                    if let Some(mv) = v.get(&m.n) {
                        self.put(&mut o, m.t, mv);
                    }
                }
                Value::Object(o)
            }
            "CHOICE_icao" | "CHOICE_acse" => self.choice(ty, v, None),
            "SEQUENCE_OF_icao" => {
                let et = ty.el.first()?.t;
                json!(v
                    .as_array()?
                    .iter()
                    .map(|e| {
                        let mut o = Map::new();
                        self.put(&mut o, et, e);
                        Value::Object(o)
                    })
                    .collect::<Vec<_>>())
            }
            "ENUM" | "long" | "bool" => v.clone(),
            "label_only" => {
                if label.is_empty() {
                    return None;
                }
                json!({})
            }
            "any_as_string" => match ty.k.as_str() {
                "STR" => v.clone(),
                // asn1c BIT_STRING_print: hex octets separated by spaces.
                _ => json!(bytes(v)
                    .iter()
                    .map(|b| format!("{b:02X}"))
                    .collect::<Vec<_>>()
                    .join(" ")),
            },
            "OCTET_STRING" => json!(bytes(v)),
            "OBJECT_IDENTIFIER" => json!(oid_arcs(&bytes(v))),
            "Code" => {
                let d: Vec<i64> = v.as_array()?.iter().filter_map(Value::as_i64).collect();
                json!(d.first()? * 1000 + d.get(1)? * 100 + d.get(2)? * 10 + d.get(3)?)
            }
            "DateTime" => {
                let date = &v["date"];
                let time = &v["time"];
                let dt = self.s.ty(ty.el.first()?.t);
                let tt = self.s.ty(ty.el.get(1)?.t);
                json!({
                    "year": member(dt, date, 0), "month": member(dt, date, 1), "day": member(dt, date, 2),
                    "hour": member(tt, time, 0), "min": member(tt, time, 1),
                })
            }
            "Timehhmmss" => {
                let hm = member(ty, v, 0)?;
                let tt = self.s.ty(ty.el.first()?.t);
                json!({ "hour": member(tt, hm, 0), "min": member(tt, hm, 1), "sec": member(ty, v, 1) })
            }
            "Time" => json!({ "hour": member(ty, v, 0), "min": member(ty, v, 1) }),
            "Latitude" | "Longitude" => {
                let ct = self.s.ty(ty.el.first()?.t);
                let mut o = Map::new();
                if let Some((i, c)) = member(ty, v, 0).and_then(|c| chosen(ct, c)) {
                    let mt = self.s.ty(ct.el[i].t);
                    match i {
                        0 => {
                            o.insert("deg".into(), c.clone());
                        }
                        1 => {
                            o.insert("deg".into(), member(mt, c, 0)?.clone());
                            o.insert("min".into(), f6(member(mt, c, 1)?.as_f64()? / 100.0));
                        }
                        _ => {
                            o.insert("deg".into(), member(mt, c, 0)?.clone());
                            o.insert("min".into(), member(mt, c, 1)?.clone());
                            o.insert("sec".into(), member(mt, c, 2)?.clone());
                        }
                    }
                }
                o.insert("dir".into(), member(ty, v, 1)?.clone());
                Value::Object(o)
            }
            "ADSv2Latitude" | "ADSv2Longitude" => json!({
                "deg": member(ty, v, 1),
                "min": member(ty, v, 2),
                "sec": f6(member(ty, v, 3)?.as_f64()? / 10.0),
                "dir": member(ty, v, 0),
            }),
            "RejectDetails" => {
                const NAMES: [&str; 8] = [
                    "ADS_service_unavailable",
                    "undefined_reason",
                    "max_capacity_exceeded",
                    "(reserved)",
                    "requested_waypoint_not_on_the_route",
                    "ADS_contract_not_supported",
                    "none_of_report_types_supported",
                    "none_of_event_types_supported",
                ];
                json!(chosen(ty, v)
                    .and_then(|(i, _)| NAMES.get(i))
                    .copied()
                    .unwrap_or("none"))
            }
            "ReportingRate" => {
                let (i, c) = chosen(ty, v)?;
                with_unit(c, if i == 0 { "sec" } else { "min" }, 1.0)?
            }
            f if l.units.contains_key(f) => {
                let (unit, mult) = &l.units[f];
                with_unit(v, unit, *mult)?
            }
            f if l.int_enums.contains_key(f) => {
                // libacars prints the value as a C int.
                let n = v.as_i64()? as i32 as i64;
                let mut o = json!({ "value": n });
                if let Some(d) = dict(&l.int_enums[f], n) {
                    o["value_descr"] = json!(d);
                }
                o
            }
            f if l.choice_labels.contains_key(f) => self.choice(ty, v, Some(&l.choice_labels[f])),
            f if l.bit_labels.contains_key(f) => bit_labels(v, &l.bit_labels[f]),
            _ => return None,
        })
    }

    /// libacars `la_format_CHOICE_as_json`: `{choice_label?, choice, data}`.
    fn choice(&self, ty: &Type, v: &Value, labels: Option<&str>) -> Value {
        let mut o = Map::new();
        let c = chosen(ty, v);
        if let Some(d) = labels {
            let present = c.map(|(i, _)| i as i64 + 1).unwrap_or(0);
            o.insert("choice_label".into(), json!(dict(d, present).unwrap_or("")));
        }
        if let Some((i, cv)) = c {
            let m = &ty.el[i];
            o.insert("choice".into(), json!(m.n));
            let mut data = Map::new();
            self.put(&mut data, m.t, cv);
            o.insert("data".into(), Value::Object(data));
        }
        Value::Object(o)
    }
}

/// libacars `la_format_BIT_STRING_as_json`: the labels of the bits that are
/// set (bit 0 is the first bit), reading at most 32 bits.
fn bit_labels(v: &Value, dict_name: &str) -> Value {
    let buf = bytes(v);
    let nbits = v.get("bits").and_then(Value::as_u64).unwrap_or(0) as usize;
    let mut len = buf.len();
    let mut unused = (len * 8).saturating_sub(nbits);
    if len > 4 {
        len = 4;
        unused = 0;
    }
    let mut val: u32 = buf[..len].iter().fold(0u32, |a, &b| (a << 8) | b as u32);
    val &= (!0u32).checked_shl(unused as u32).unwrap_or(0);
    let mut out = Vec::new();
    if val != 0 {
        let width = (len * 8) as u32;
        let rev = val.reverse_bits() >> (32 - width);
        for (id, label) in labels().dicts.get(dict_name).into_iter().flatten() {
            if (0..32).contains(id) && (rev >> id) & 1 == 1 {
                out.push(json!(label));
            }
        }
    }
    json!(out)
}

/// OBJECT IDENTIFIER contents (BER) as arcs.
fn oid_arcs(bytes: &[u8]) -> Vec<u64> {
    let mut arcs = Vec::new();
    let mut v: u64 = 0;
    for b in bytes {
        v = (v << 7) | (b & 0x7F) as u64;
        if b & 0x80 == 0 {
            if arcs.is_empty() {
                let first = (v / 40).min(2);
                arcs.push(first);
                arcs.push(v - first * 40);
            } else {
                arcs.push(v);
            }
            v = 0;
        }
    }
    arcs
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_cover_the_roots() {
        let s = Schema::atn();
        for t in [
            "ATCDownlinkMessage",
            "ATCUplinkMessage",
            "CMAircraftMessage",
            "ADSReport",
        ] {
            assert!(s.type_id(t).is_some());
            assert!(labels().icao.contains_key(t), "{t}");
        }
        assert!(labels().acse.contains_key("ACSE-apdu"));
    }

    #[test]
    fn units_and_enums() {
        let v = json!({ "abrt": { "abort-source": 1 } });
        let n = node(Table::Acse, "ACSE-apdu", &v);
        assert_eq!(n["acse_apdu"]["choice"], "abrt");
        assert_eq!(
            n["acse_apdu"]["data"]["abort"]["abort_source"],
            json!({ "value": 1, "value_descr": "provider" })
        );
    }

    #[test]
    fn bit_string_labels_from_the_first_bit() {
        // VerticalType: bit 0 top of climb, bit 3 start of descent.
        let v = json!({ "bits": 9, "hex": "9000" });
        assert_eq!(
            bit_labels(&v, "VerticalType_bit_labels"),
            json!(["top of climb", "start of descent"])
        );
    }
}
