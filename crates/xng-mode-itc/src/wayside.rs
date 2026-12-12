//! Reading the indication bits of a wayside status message.
//!
//! The bits after the message's 24-bit header are device codes packed
//! one after another, each sent least significant bit first: a switch
//! position takes 2 bits (2 normal, 1 reverse, 0 not known, 3 fault), a
//! signal aspect 5 bits (its meaning is set by each railroad), a hazard
//! detector 1 bit (1 while nothing is detected). Which devices a unit
//! has, and in what order, is set per unit by its railroad and is not
//! sent.
//!
//! Two ways to get that order:
//!
//! - a file that lists it per unit ([`WaysideBook`]), in the same shape
//!   as the per-unit files of the open monitor itcmon, so those can be
//!   used as they are;
//! - failing that, a guess ([`Guesser`]): the shapes "switches then
//!   signals" and "signals then switches" that fit every message heard
//!   from the unit, best fit first. A guess is marked as a guess.

use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FieldKind {
    Switch,
    Signal,
    Hazard,
    Bit,
}

impl FieldKind {
    fn bits(self) -> usize {
        match self {
            FieldKind::Switch => 2,
            FieldKind::Signal => 5,
            FieldKind::Hazard | FieldKind::Bit => 1,
        }
    }

    fn name(self) -> &'static str {
        match self {
            FieldKind::Switch => "switch",
            FieldKind::Signal => "signal",
            FieldKind::Hazard => "hazard",
            FieldKind::Bit => "bit",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Field {
    pub kind: FieldKind,
    pub name: String,
}

/// One field's value in a message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Indication {
    pub kind: FieldKind,
    pub name: String,
    /// Switch: 0 to 3. Signal: aspect number 0 to 31. Hazard, bit: 0 or 1.
    pub value: u8,
}

impl Indication {
    /// Short state text. Switch codes: 2 normal, 1 reverse, 0 position
    /// not known, 3 fault. A hazard detector sends 1 while it detects
    /// nothing. Signals give the aspect number (its meaning is set by
    /// each railroad).
    pub fn state(&self) -> String {
        match (self.kind, self.value) {
            (FieldKind::Switch, 2) => "normal".into(),
            (FieldKind::Switch, 1) => "reverse".into(),
            (FieldKind::Switch, 0) => "indeterminate".into(),
            (FieldKind::Switch, _) => "error".into(),
            (FieldKind::Hazard, 0) => "detected".into(),
            (FieldKind::Hazard, _) => "clear".into(),
            (FieldKind::Bit, 0) => "off".into(),
            (FieldKind::Bit, _) => "on".into(),
            (_, v) => v.to_string(),
        }
    }
}

fn bit(status: &[u8], i: usize) -> u8 {
    status.get(i / 8).map_or(0, |b| b >> (7 - i % 8) & 1)
}

/// Reads `fields` from the status bits. Fields past the end of the
/// message are left out.
pub fn read(fields: &[Field], status: &[u8]) -> Vec<Indication> {
    let mut at = 0;
    let mut out = Vec::with_capacity(fields.len());
    for f in fields {
        let n = f.kind.bits();
        if at + n > status.len() * 8 {
            break;
        }
        let mut value = 0u8;
        for k in 0..n {
            // Every code is sent least significant bit first.
            value |= bit(status, at + k) << k;
        }
        at += n;
        out.push(Indication {
            kind: f.kind,
            name: f.name.clone(),
            value,
        });
    }
    out
}

/// What is known about one unit from a file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Unit {
    pub name: Option<String>,
    /// Name of the signal aspect table to use.
    pub signals: Option<String>,
    pub fields: Vec<Field>,
}

/// Per-unit field lists and signal aspect names loaded from files.
///
/// A file is a JSON object. Keys that are all digits are unit
/// identifiers; each holds `name`, `sig` (aspect table name) and `ind`,
/// a list of one-key objects `{"switch": "1"}`, `{"signal": "1E"}`,
/// `{"hazard": "slide"}`, `{"bit": "x"}`. A key `signal_tables` holds
/// `{table: {"15": "Stop", ...}}`.
#[derive(Debug, Clone, Default)]
pub struct WaysideBook {
    units: HashMap<String, Unit>,
    tables: HashMap<String, HashMap<u8, String>>,
}

impl WaysideBook {
    /// Loads one file, or every `.json` file under a directory (two
    /// levels deep). Files that do not parse are skipped. Files are read
    /// in path order; when two define the same unit or table, the later
    /// one is used.
    pub fn load(path: &Path) -> Self {
        let mut book = Self::default();
        book.load_path(path, 0);
        book
    }

    fn load_path(&mut self, path: &Path, depth: usize) {
        if path.is_dir() {
            if depth > 2 {
                return;
            }
            let Ok(entries) = std::fs::read_dir(path) else {
                return;
            };
            let mut paths: Vec<_> = entries.flatten().map(|e| e.path()).collect();
            paths.sort();
            for p in paths {
                self.load_path(&p, depth + 1);
            }
        } else if path.extension().is_some_and(|e| e == "json") || depth == 0 {
            if let Ok(text) = std::fs::read_to_string(path) {
                if let Ok(v) = serde_json::from_str::<Value>(&text) {
                    self.add(&v);
                }
            }
        }
    }

    /// Adds the units and tables of one parsed file.
    pub fn add(&mut self, v: &Value) {
        let Some(obj) = v.as_object() else {
            return;
        };
        if let Some(tables) = obj.get("signal_tables").and_then(Value::as_object) {
            for (name, t) in tables {
                let Some(t) = t.as_object() else { continue };
                let map = t
                    .iter()
                    .filter_map(|(k, v)| Some((k.parse().ok()?, v.as_str()?.to_string())))
                    .collect();
                self.tables.insert(name.clone(), map);
            }
        }
        for (key, u) in obj {
            if key.is_empty() || !key.bytes().all(|b| b.is_ascii_digit()) {
                continue;
            }
            let Some(u) = u.as_object() else { continue };
            let mut unit = Unit {
                name: u.get("name").and_then(Value::as_str).map(str::to_string),
                signals: u.get("sig").and_then(Value::as_str).map(str::to_string),
                fields: Vec::new(),
            };
            for item in u.get("ind").and_then(Value::as_array).into_iter().flatten() {
                let Some((k, name)) = item.as_object().and_then(|o| o.iter().next()) else {
                    continue;
                };
                let kind = match k.to_ascii_lowercase().as_str() {
                    "switch" => FieldKind::Switch,
                    "signal" => FieldKind::Signal,
                    "hazard" => FieldKind::Hazard,
                    _ => FieldKind::Bit,
                };
                let name = match name {
                    Value::String(s) => s.clone(),
                    other => other.to_string(),
                };
                unit.fields.push(Field { kind, name });
            }
            self.units.insert(key.clone(), unit);
        }
    }

    pub fn unit(&self, address: &str) -> Option<&Unit> {
        self.units.get(address)
    }

    pub fn is_empty(&self) -> bool {
        self.units.is_empty() && self.tables.is_empty()
    }

    /// Aspect name from the named table.
    pub fn aspect(&self, table: Option<&str>, value: u8) -> Option<&str> {
        self.tables
            .get(table?)
            .and_then(|t| t.get(&value))
            .map(String::as_str)
    }
}

/// A guessed field order: switches and signals in two groups.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Shape {
    pub switches_first: bool,
    pub switches: u8,
    pub signals: u8,
}

impl Shape {
    pub fn fields(self) -> Vec<Field> {
        let group = |kind, n: u8| {
            (1..=n).map(move |i| Field {
                kind,
                name: i.to_string(),
            })
        };
        let sw = group(FieldKind::Switch, self.switches);
        let sg = group(FieldKind::Signal, self.signals);
        if self.switches_first {
            sw.chain(sg).collect()
        } else {
            sg.chain(sw).collect()
        }
    }

    fn used_bits(self) -> usize {
        usize::from(self.switches) * 2 + usize::from(self.signals) * 5
    }
}

/// Score of `shape` for one message, or `None` when it cannot be the
/// layout. Higher is a better fit.
///
/// A shape can be the layout when its fields fit and less than a byte
/// is left after them. It scores higher when switches are normal or
/// reverse (a switch that is moving or faulty counts against it but
/// does not rule it out) and when signals show aspect 15 (stop on the
/// railroads whose tables are public, and by far the most common value
/// in real messages) or another plausible number.
pub fn fit(shape: Shape, status: &[u8]) -> Option<i32> {
    let bits = status.len() * 8;
    let used = shape.used_bits();
    if used == 0 || used > bits || bits - used >= 8 {
        return None;
    }
    let mut score = 0;
    for ind in read(&shape.fields(), status) {
        score += match (ind.kind, ind.value) {
            (FieldKind::Switch, 1 | 2) => 2,
            (FieldKind::Switch, _) => -3,
            (FieldKind::Signal, 15) => 7,
            (FieldKind::Signal, 0) => -4,
            (FieldKind::Signal, 28 | 29) => -2,
            (FieldKind::Signal, _) => 1,
            _ => 0,
        };
    }
    // Bits set after the fields would be single inputs we cannot tell
    // from padding; count them against the shape.
    score -= (used..bits).filter(|&i| bit(status, i) == 1).count() as i32 * 2;
    Some(score)
}

/// Collects, per unit, the shapes that fit every message so far.
#[derive(Debug, Clone, Default)]
pub struct Guesser {
    /// Shape -> summed score; shapes that failed once are removed.
    scores: Option<HashMap<Shape, i32>>,
    bytes: usize,
}

impl Guesser {
    pub fn update(&mut self, status: &[u8]) {
        if self.bytes != status.len() {
            // A different length is a different layout: start again.
            self.scores = None;
            self.bytes = status.len();
        }
        match &mut self.scores {
            None => {
                let mut map = HashMap::new();
                for switches_first in [true, false] {
                    for switches in 0..=8u8 {
                        for signals in 0..=8u8 {
                            if !switches_first && (switches == 0 || signals == 0) {
                                // Same as the switches-first shape.
                                continue;
                            }
                            let shape = Shape {
                                switches_first,
                                switches,
                                signals,
                            };
                            if let Some(s) = fit(shape, status) {
                                map.insert(shape, s);
                            }
                        }
                    }
                }
                self.scores = Some(map);
            }
            Some(map) => map.retain(|shape, total| match fit(*shape, status) {
                Some(s) => {
                    *total += s;
                    true
                }
                None => false,
            }),
        }
    }

    /// The best shape so far, when one has a positive score.
    pub fn best(&self) -> Option<Shape> {
        self.scores
            .as_ref()?
            .iter()
            .filter(|(_, &s)| s > 0)
            // The key takes in every part of the shape, so equal scores
            // always give the same answer.
            .max_by_key(|(shape, &s)| (s, shape.switches_first, shape.signals, shape.switches))
            .map(|(shape, _)| *shape)
    }
}

/// How the fields of a message were named.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayoutSource {
    File,
    Guessed,
}

/// A wayside message read into fields.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reading {
    pub source: LayoutSource,
    pub unit_name: Option<String>,
    pub indications: Vec<Indication>,
    /// Aspect names for the signal fields, where a table has them.
    pub aspects: Vec<Option<String>>,
}

impl Reading {
    pub(crate) fn fill_details(&self, obj: &mut Map<String, Value>) {
        obj.insert(
            "layout".into(),
            match self.source {
                LayoutSource::File => "file",
                LayoutSource::Guessed => "guessed",
            }
            .into(),
        );
        if let Some(n) = &self.unit_name {
            obj.insert("unit_name".into(), n.clone().into());
        }
        let list: Vec<Value> = self
            .indications
            .iter()
            .zip(&self.aspects)
            .map(|(i, aspect)| {
                let mut v = json!({
                    "kind": i.kind.name(),
                    "name": i.name,
                    "value": i.value,
                    "state": i.state(),
                });
                if let Some(a) = aspect {
                    v["aspect"] = a.clone().into();
                }
                v
            })
            .collect();
        obj.insert("indications".into(), list.into());
        obj.insert("summary".into(), self.summary().into());
    }

    /// One line, such as `sw1=normal sig1=stop sig2=9`.
    pub fn summary(&self) -> String {
        self.indications
            .iter()
            .zip(&self.aspects)
            .map(|(i, aspect)| {
                let tag = match i.kind {
                    FieldKind::Switch => "sw",
                    FieldKind::Signal => "sig",
                    FieldKind::Hazard => "haz",
                    FieldKind::Bit => "bit",
                };
                let state = aspect.clone().unwrap_or_else(|| i.state());
                format!("{tag}{}={state}", i.name)
            })
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// Builds the reading of one message. `stop_is_15` names aspect 15
/// "stop" when no table names it (true on every railroad whose table is
/// public except one that does not use 15).
pub fn reading(
    book: &WaysideBook,
    address: &str,
    status: &[u8],
    guess: Option<Shape>,
    stop_is_15: bool,
) -> Option<Reading> {
    let (source, unit_name, table, fields) = match book.unit(address) {
        Some(u) if !u.fields.is_empty() => (
            LayoutSource::File,
            u.name.clone(),
            u.signals.clone(),
            u.fields.clone(),
        ),
        other => (
            LayoutSource::Guessed,
            other.and_then(|u| u.name.clone()),
            other.and_then(|u| u.signals.clone()),
            guess?.fields(),
        ),
    };
    let indications = read(&fields, status);
    let aspects = indications
        .iter()
        .map(|i| {
            if i.kind != FieldKind::Signal {
                return None;
            }
            book.aspect(table.as_deref(), i.value)
                .map(str::to_string)
                .or_else(|| (stop_is_15 && i.value == 15).then(|| "stop".to_string()))
        })
        .collect();
    Some(Reading {
        source,
        unit_name,
        indications,
        aspects,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn guess(status: &[u8]) -> Shape {
        let mut g = Guesser::default();
        g.update(status);
        g.best().unwrap()
    }

    /// Status bits of real messages (corpus `ietms_sigidwiki_usb_96k.cs16`).
    #[test]
    fn guesses_on_real_messages() {
        // 01 11110 11110 11110: one switch normal, three signals at 15.
        let s = guess(&[0x7D, 0xEF, 0x00]);
        assert_eq!((s.switches_first, s.switches, s.signals), (true, 1, 3));
        let r = reading(
            &WaysideBook::default(),
            "x",
            &[0x7D, 0xEF, 0x00],
            Some(s),
            true,
        )
        .unwrap();
        assert_eq!(r.summary(), "sw1=normal sig1=stop sig2=stop sig3=stop");
        assert_eq!(r.source, LayoutSource::Guessed);
        // 01 10 11110 11110: two switches (normal, reverse), two signals.
        let s = guess(&[0x6F, 0x78]);
        assert_eq!((s.switches, s.signals), (2, 2));
        // 01 01 11110 x4.
        let s = guess(&[0x5F, 0x7B, 0xDE]);
        assert_eq!((s.switches, s.signals), (2, 4));
        // 01 11000 11110 11110: first signal shows aspect 3.
        let s = guess(&[0x71, 0xEF, 0x00]);
        let r = reading(
            &WaysideBook::default(),
            "x",
            &[0x71, 0xEF, 0x00],
            Some(s),
            true,
        )
        .unwrap();
        assert_eq!(r.summary(), "sw1=normal sig1=3 sig2=stop sig3=stop");
    }

    #[test]
    fn guess_narrows_with_more_messages() {
        let mut g = Guesser::default();
        g.update(&[0x7D, 0xEF, 0x00]);
        // The switch goes reverse and a signal clears: still 1 + 3.
        g.update(&[0xB1, 0xEF, 0x00]);
        let s = g.best().unwrap();
        assert_eq!((s.switches_first, s.switches, s.signals), (true, 1, 3));
    }

    #[test]
    fn file_layout_and_aspect_names() {
        let mut book = WaysideBook::default();
        book.add(&json!({
            "7802077509103": {"name": "Oak E", "sig": "UP", "ind": [
                {"switch": ""}, {"signal": "WN"}, {"signal": "WR"}, {"signal": "E"}]},
            "signal_tables": {"UP": {"1": "Clear", "15": "Stop"}}
        }));
        // 10 11110 10000 11110: reverse, 15, 1, 15.
        let r = reading(&book, "7802077509103", &[0xBD, 0x0F, 0x00], None, true).unwrap();
        assert_eq!(r.source, LayoutSource::File);
        assert_eq!(r.unit_name.as_deref(), Some("Oak E"));
        assert_eq!(r.summary(), "sw=reverse sigWN=Stop sigWR=Clear sigE=Stop");
    }
}
