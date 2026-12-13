//! HFDL system-table reassembly: 0xD0 HFNPDU partials carry slices of the
//! ground-station table (id, position, frequencies, master frame slots).
//! Facts from ICAO Annex 10 Vol III Ch. 11 and dumphfdl's systable handling
//! (GPL — read for the wire layout only); see docs/notes/HFDL.md.
//!
//! Each partial repeats a 5-octet header (type, 0xD0, total/seq, 12-bit
//! version split across octets 3-4); the remainder is one slice of the
//! table. Slices keyed by (version, total) accumulate until every sequence
//! number is present, then concatenate in order and parse as consecutive
//! ground-station records.

use serde::{Deserialize, Serialize};

/// Frequencies per station are bounded by the 20-bit frequency bitmaps
/// used in SPDUs and frequency-data HFNPDUs.
const MAX_FREQS: usize = 20;
const GS_RECORD_MIN: usize = 8; // 7-octet fixed part + at least one frequency/slot octet

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GsFrequency {
    pub freq_hz: u32,
    pub master_frame_slot: u8,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GroundStation {
    pub gs_id: u8,
    /// Human-readable station name from the built-in public ARINC HFDL GS
    /// list (mirrors dumphfdl's per-station `name` JSON field, which it
    /// fills from its config systable). Populated on decode; `None` for the
    /// 12 unassigned IDs in 1..=17 and any ID outside that range.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gs_name: Option<String>,
    pub utc_sync: bool,
    pub lat: f64,
    pub lon: f64,
    pub spdu_version: u8,
    pub frequencies: Vec<GsFrequency>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SystemTable {
    pub version: u16,
    pub stations: Vec<GroundStation>,
}

impl SystemTable {
    /// Serialize the learned system table to `path` as pretty JSON.
    ///
    /// Cold-start enrichment counterpart to [`SystemTable::load`]: a
    /// long-running receiver writes the most recent reassembled table so a
    /// later run starts with known GS positions/frequencies instead of
    /// waiting for the next over-the-air 0xD0 set. This is the serde
    /// equivalent of dumphfdl's libconfig `systable_save_config()`
    /// (src/systable.c) — same persisted facts (id 0..=127, optional name,
    /// lat/lon, frequencies), JSON rather than libconfig so it round-trips
    /// through the crate's existing serde_json channel with no new
    /// dependency.
    pub fn save(&self, path: impl AsRef<std::path::Path>) -> std::io::Result<()> {
        let path = path.as_ref();
        let json = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("json"));
        let text = if json {
            serde_json::to_string_pretty(self)
                .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?
        } else {
            // dumphfdl's own file format, so the file can go back to either
            // program (HFDL Observer hands the decoder one file for both).
            self.to_libconfig()
        };
        std::fs::write(path, text)
    }

    /// Load a system table from `path`: one [`saved`](SystemTable::save) as
    /// JSON, or one in dumphfdl's format (its `etc/systable.conf`, and what
    /// its `--system-table-save` writes).
    pub fn load(path: impl AsRef<std::path::Path>) -> std::io::Result<Self> {
        let bytes = std::fs::read(path)?;
        let invalid = |e: String| std::io::Error::new(std::io::ErrorKind::InvalidData, e);
        let text = std::str::from_utf8(&bytes).map_err(|e| invalid(e.to_string()))?;
        if text.trim_start().starts_with('{') {
            serde_json::from_str(text).map_err(|e| invalid(e.to_string()))
        } else {
            Self::from_libconfig(text).map_err(invalid)
        }
    }

    /// The table in dumphfdl's libconfig layout.
    pub fn to_libconfig(&self) -> String {
        let mut out = format!("version = {};\nstations = ( \n", self.version);
        for (i, st) in self.stations.iter().enumerate() {
            let freqs: Vec<String> = st.frequencies.iter().map(|f| format!("{:.1}", f.freq_hz as f64 / 1000.0)).collect();
            out.push_str("  {\n");
            out.push_str(&format!("    id = {};\n", st.gs_id));
            out.push_str(&format!("    lat = {};\n", libconfig_float(st.lat)));
            out.push_str(&format!("    lon = {};\n", libconfig_float(st.lon)));
            out.push_str(&format!("    frequencies = ( {} );\n", freqs.join(", ")));
            if let Some(name) = &st.gs_name {
                out.push_str(&format!("    name = \"{}\";\n", name.replace('\\', "\\\\").replace('"', "\\\"")));
            }
            out.push_str(if i + 1 < self.stations.len() { "  }, \n" } else { "  } );\n" });
        }
        if self.stations.is_empty() {
            out.push_str(");\n");
        }
        out
    }

    /// Read dumphfdl's libconfig layout: `version`, and `stations` with
    /// `id`, `lat`, `lon`, `frequencies` (kHz, by frequency ID) and `name`.
    pub fn from_libconfig(text: &str) -> Result<Self, String> {
        let root = libconfig::parse(text)?;
        let version = root
            .get("version")
            .and_then(|v| v.as_u64())
            .filter(|v| *v <= 4095)
            .ok_or("version: missing or not in 0..=4095")? as u16;
        let list = root.get("stations").and_then(|v| v.as_array()).ok_or("stations: missing or not a list")?;
        let mut stations = Vec::new();
        for st in list {
            let id = st.get("id").and_then(|v| v.as_u64()).filter(|v| *v <= 127).ok_or("station id: missing or not in 0..=127")? as u8;
            let num = |k: &str| st.get(k).and_then(|v| v.as_f64());
            let freqs = st
                .get("frequencies")
                .and_then(|v| v.as_array())
                .ok_or_else(|| format!("station {id}: frequencies missing or not a list"))?;
            if freqs.len() > MAX_FREQS {
                return Err(format!("station {id}: more than {MAX_FREQS} frequencies"));
            }
            let mut frequencies = Vec::new();
            for f in freqs {
                let khz = f.as_f64().filter(|k| *k > 0.0 && *k < 30_000.0).ok_or_else(|| format!("station {id}: bad frequency {f}"))?;
                frequencies.push(GsFrequency { freq_hz: (khz * 1000.0).round() as u32, master_frame_slot: 0 });
            }
            stations.push(GroundStation {
                gs_id: id,
                gs_name: st
                    .get("name")
                    .and_then(|v| v.as_str())
                    .map(str::to_string)
                    .or_else(|| crate::pdu::gs_name(id).map(str::to_string)),
                utc_sync: true,
                lat: num("lat").unwrap_or(0.0),
                lon: num("lon").unwrap_or(0.0),
                spdu_version: 0,
                frequencies,
            });
        }
        Ok(SystemTable { version, stations })
    }
}

/// A float as libconfig writes one: always with a decimal point.
fn libconfig_float(v: f64) -> String {
    let s = format!("{v}");
    if s.contains('.') || s.contains('e') {
        s
    } else {
        format!("{s}.0")
    }
}

/// The part of the libconfig grammar a system table file uses: settings
/// (`name = value;`), groups `{ }`, lists `( )` and arrays `[ ]`, numbers,
/// strings, booleans and comments.
mod libconfig {
    use serde_json::{Map, Value};

    struct P<'a> {
        s: &'a [u8],
        i: usize,
    }

    pub fn parse(text: &str) -> Result<Value, String> {
        let mut p = P { s: text.as_bytes(), i: 0 };
        let v = p.settings(None)?;
        Ok(Value::Object(v))
    }

    impl P<'_> {
        fn err<T>(&self, what: &str) -> Result<T, String> {
            let line = self.s[..self.i.min(self.s.len())].iter().filter(|&&b| b == b'\n').count() + 1;
            Err(format!("line {line}: {what}"))
        }

        fn skip(&mut self) {
            loop {
                while self.i < self.s.len() && self.s[self.i].is_ascii_whitespace() {
                    self.i += 1;
                }
                let rest = &self.s[self.i..];
                if rest.starts_with(b"#") || rest.starts_with(b"//") {
                    while self.i < self.s.len() && self.s[self.i] != b'\n' {
                        self.i += 1;
                    }
                } else if rest.starts_with(b"/*") {
                    match rest.windows(2).position(|w| w == b"*/") {
                        Some(n) => self.i += n + 2,
                        None => self.i = self.s.len(),
                    }
                } else {
                    return;
                }
            }
        }

        fn peek(&mut self) -> Option<u8> {
            self.skip();
            self.s.get(self.i).copied()
        }

        /// `name = value;` settings up to `end` (or the end of the text).
        fn settings(&mut self, end: Option<u8>) -> Result<Map<String, Value>, String> {
            let mut m = Map::new();
            loop {
                match self.peek() {
                    None if end.is_none() => return Ok(m),
                    None => return self.err("unexpected end of file"),
                    Some(c) if Some(c) == end => {
                        self.i += 1;
                        return Ok(m);
                    }
                    Some(c) if c.is_ascii_alphabetic() || c == b'*' || c == b'_' => {
                        let start = self.i;
                        while self.i < self.s.len()
                            && (self.s[self.i].is_ascii_alphanumeric() || matches!(self.s[self.i], b'_' | b'-' | b'*'))
                        {
                            self.i += 1;
                        }
                        let name = String::from_utf8_lossy(&self.s[start..self.i]).into_owned();
                        match self.peek() {
                            Some(b'=') | Some(b':') => self.i += 1,
                            _ => return self.err("expected = after a setting name"),
                        }
                        let v = self.value()?;
                        m.insert(name, v);
                        if matches!(self.peek(), Some(b';') | Some(b',')) {
                            self.i += 1;
                        }
                    }
                    Some(_) => return self.err("expected a setting name"),
                }
            }
        }

        fn value(&mut self) -> Result<Value, String> {
            match self.peek() {
                Some(b'{') => {
                    self.i += 1;
                    Ok(Value::Object(self.settings(Some(b'}'))?))
                }
                Some(open @ (b'(' | b'[')) => {
                    self.i += 1;
                    let close = if open == b'(' { b')' } else { b']' };
                    let mut items = Vec::new();
                    loop {
                        match self.peek() {
                            Some(c) if c == close => {
                                self.i += 1;
                                return Ok(Value::Array(items));
                            }
                            Some(b',') => self.i += 1,
                            Some(_) => items.push(self.value()?),
                            None => return self.err("list not closed"),
                        }
                    }
                }
                Some(b'"') => {
                    // Adjacent strings join, as in C.
                    let mut out = String::new();
                    while self.peek() == Some(b'"') {
                        self.i += 1;
                        let mut bytes = Vec::new();
                        loop {
                            match self.s.get(self.i).copied() {
                                None => return self.err("string not closed"),
                                Some(b'"') => {
                                    self.i += 1;
                                    break;
                                }
                                Some(b'\\') => {
                                    let c = self.s.get(self.i + 1).copied().unwrap_or(b'\\');
                                    bytes.push(match c {
                                        b'n' => b'\n',
                                        b't' => b'\t',
                                        b'r' => b'\r',
                                        other => other,
                                    });
                                    self.i += 2;
                                }
                                Some(c) => {
                                    bytes.push(c);
                                    self.i += 1;
                                }
                            }
                        }
                        out.push_str(&String::from_utf8_lossy(&bytes));
                    }
                    Ok(Value::String(out))
                }
                Some(_) => {
                    let start = self.i;
                    while self.i < self.s.len()
                        && (self.s[self.i].is_ascii_alphanumeric() || matches!(self.s[self.i], b'.' | b'+' | b'-'))
                    {
                        self.i += 1;
                    }
                    let t = String::from_utf8_lossy(&self.s[start..self.i]).into_owned();
                    let lower = t.to_ascii_lowercase();
                    if lower == "true" || lower == "false" {
                        return Ok(Value::Bool(lower == "true"));
                    }
                    let digits = lower.trim_end_matches('l');
                    if let Some(h) = digits.strip_prefix("0x") {
                        if let Ok(n) = u64::from_str_radix(h, 16) {
                            return Ok(Value::from(n));
                        }
                    }
                    if let Ok(n) = digits.parse::<i64>() {
                        return Ok(Value::from(n));
                    }
                    match digits.parse::<f64>() {
                        Ok(f) if f.is_finite() => Ok(Value::from(f)),
                        _ => self.err(&format!("not a value: {t:?}")),
                    }
                }
                None => self.err("expected a value"),
            }
        }
    }
}

impl SystemTable {
    /// The HFDL system table as published (version 52, the version the
    /// ground stations broadcast in December 2026): ground-station positions
    /// and frequencies by frequency ID. Squitters and frequency data name
    /// frequencies only by ID, so a receiver needs a table to say which
    /// frequency a station is on before it has heard the table uplinked.
    /// Facts from the public ARINC table as distributed with dumphfdl
    /// (`etc/systable.conf`).
    pub fn builtin() -> &'static SystemTable {
        static TABLE: std::sync::OnceLock<SystemTable> = std::sync::OnceLock::new();
        TABLE.get_or_init(|| SystemTable {
            version: BUILTIN_VERSION,
            stations: BUILTIN_STATIONS
                .iter()
                .map(|&(gs_id, lat, lon, freqs)| GroundStation {
                    gs_id,
                    gs_name: crate::pdu::gs_name(gs_id).map(str::to_string),
                    utc_sync: true,
                    lat,
                    lon,
                    spdu_version: 0,
                    frequencies: freqs
                        .iter()
                        .map(|&freq_hz| GsFrequency { freq_hz, master_frame_slot: 0 })
                        .collect(),
                })
                .collect(),
        })
    }

    /// Frequency `freq_id` of ground station `gs_id`, in Hz.
    pub fn frequency_hz(&self, gs_id: u8, freq_id: usize) -> Option<u32> {
        self.stations
            .iter()
            .find(|s| s.gs_id == gs_id)
            .and_then(|s| s.frequencies.get(freq_id))
            .map(|f| f.freq_hz)
    }

    /// The frequencies set in a 20-bit frequency bitmap (bit i = frequency
    /// ID i), as dumphfdl's `[{"id": i, "freq": kHz}]` list. IDs this table
    /// does not know are left out.
    pub fn frequency_list(&self, gs_id: u8, bitmap: u32) -> Vec<serde_json::Value> {
        (0..MAX_FREQS)
            .filter(|i| bitmap >> i & 1 == 1)
            .filter_map(|i| {
                self.frequency_hz(gs_id, i).map(|hz| {
                    serde_json::json!({ "id": i, "freq": hz as f64 / 1000.0 })
                })
            })
            .collect()
    }
}

const BUILTIN_VERSION: u16 = 52;
/// (gs_id, lat, lon, frequencies in Hz by frequency ID)
const BUILTIN_STATIONS: &[(u8, f64, f64, &[u32])] = &[
    (1, 38.384587, -121.759647, &[21934000, 17919000, 13276000, 11327000, 10081000, 8927000, 6559000, 5508000]),
    (2, 21.184428, -157.186846, &[21937000, 17919000, 13324000, 13312000, 13276000, 11348000, 11312000, 10027000, 8936000, 8912000, 6565000, 5514000]),
    (3, 63.847168, -22.455754, &[17985000, 15025000, 11184000, 8977000, 6712000, 5720000, 3900000]),
    (4, 40.881922, -72.63762, &[21931000, 17919000, 13276000, 11387000, 8912000, 6661000, 5652000]),
    (5, -37.015757, 174.809637, &[17916000, 13351000, 10084000, 8921000, 6535000, 5583000]),
    (6, 6.937536, 100.388451, &[21949000, 17928000, 13270000, 10066000, 8825000, 6535000, 5655000]),
    (7, 52.744089, -8.926752, &[11384000, 10081000, 8942000, 8843000, 6532000, 5547000, 3455000, 2998000]),
    (8, -26.129658, 28.206078, &[21949000, 17922000, 13321000, 11321000, 8834000, 5529000, 4681000, 3016000]),
    (9, 71.25849, -156.577447, &[21937000, 21928000, 17934000, 17919000, 11354000, 10093000, 10027000, 8936000, 8927000, 6646000, 5544000, 5538000, 5529000, 4687000, 4654000, 3497000, 3007000, 2992000, 2944000]),
    (10, 35.032377, 126.238644, &[21931000, 17958000, 13342000, 10060000, 8939000, 6619000, 5502000, 2941000]),
    (11, 9.084681, -79.373969, &[17901000, 13264000, 10063000, 8894000, 6589000, 5589000]),
    (13, -17.671199, -63.157088, &[21997000, 17916000, 13315000, 11318000, 8957000, 6628000, 4660000]),
    (14, 56.152603, 92.583337, &[21990000, 17912000, 13321000, 10087000, 8886000, 6596000, 5622000]),
    (15, 26.308529, 50.472318, &[21982000, 17967000, 13312000, 10030000, 8885000, 6646000, 5544000, 2986000]),
    (16, 13.488833, 144.828233, &[21928000, 17919000, 13312000, 11306000, 8927000, 6652000, 5451000]),
    (17, 27.960945, -15.405608, &[21955000, 17928000, 13303000, 11348000, 8948000, 6529000]),
];

/// Free-function form of [`SystemTable::load`] matching the
/// `load_system_table(path)` API named in the task / CLI follow-up.
pub fn load_system_table(path: impl AsRef<std::path::Path>) -> std::io::Result<SystemTable> {
    SystemTable::load(path)
}

/// Free-function form of [`SystemTable::save`] matching the
/// `save_system_table(path)` API named in the task / CLI follow-up.
pub fn save_system_table(
    table: &SystemTable,
    path: impl AsRef<std::path::Path>,
) -> std::io::Result<()> {
    table.save(path)
}

/// 20-bit two's-complement coordinate, degrees ×180/2^19.
fn coordinate(v: u32) -> f64 {
    let r = ((v << 12) as i32) >> 12;
    r as f64 * 180.0 / (1 << 19) as f64
}

/// 3 octets of BCD, nibbles low→high, in units of 100 Hz.
fn bcd_frequency(b: &[u8]) -> u32 {
    let nib = |x: u8| (x & 0x0F) as u32;
    100 * nib(b[0])
        + 1_000 * nib(b[0] >> 4)
        + 10_000 * nib(b[1])
        + 100_000 * nib(b[1] >> 4)
        + 1_000_000 * nib(b[2])
        + 10_000_000 * nib(b[2] >> 4)
}

/// 12-bit wrapping version comparison: newer if it leads by < half the space.
pub fn version_is_newer(new: u16, old: u16) -> bool {
    let d = (new.wrapping_sub(old)) & 0x0FFF;
    d != 0 && d < 2048
}

/// Parse a reassembled table body (concatenated partial payloads) into
/// ground-station records. Returns None if any record is malformed.
pub fn parse_stations(mut buf: &[u8]) -> Option<Vec<GroundStation>> {
    let mut stations = Vec::new();
    while buf.len() >= GS_RECORD_MIN {
        let freq_cnt = ((buf[6] >> 3) & 0x1F) as usize;
        if freq_cnt > MAX_FREQS {
            return None;
        }
        let rec_len = 7 + freq_cnt * 4;
        if buf.len() < rec_len {
            return None;
        }
        let lat = coordinate(buf[1] as u32 | (buf[2] as u32) << 8 | ((buf[3] as u32 & 0x0F) << 16));
        let lon = coordinate((buf[3] as u32) >> 4 | (buf[4] as u32) << 4 | (buf[5] as u32) << 12);
        let frequencies = (0..freq_cnt)
            .map(|f| {
                let p = 7 + f * 4;
                GsFrequency {
                    freq_hz: bcd_frequency(&buf[p..p + 3]),
                    master_frame_slot: buf[p + 3] & 0x0F,
                }
            })
            .collect();
        let gs_id = buf[0] & 0x7F;
        stations.push(GroundStation {
            gs_id,
            gs_name: crate::pdu::gs_name(gs_id).map(str::to_string),
            utc_sync: buf[0] & 0x80 != 0,
            lat,
            lon,
            spdu_version: buf[6] & 0x07,
            frequencies,
        });
        buf = &buf[rec_len..];
    }
    // Trailing octets shorter than a record are padding; a table with no
    // stations at all is a parse failure, not an empty network.
    if stations.is_empty() {
        None
    } else {
        Some(stations)
    }
}

/// Accumulates 0xD0 partial payloads until a complete set reassembles.
#[derive(Debug, Default)]
pub struct SystableAssembler {
    version: u16,
    parts: Vec<Option<Vec<u8>>>,
}

impl SystableAssembler {
    pub fn new() -> Self {
        Self::default()
    }

    /// Store one partial's payload (the octets after the 5-byte header).
    /// Returns the decoded table when this part completes the set.
    pub fn store(
        &mut self,
        version: u16,
        seq: u8,
        total: u8,
        payload: &[u8],
    ) -> Option<SystemTable> {
        let (seq, total) = (seq as usize, total as usize);
        if total == 0 || seq >= total || payload.is_empty() {
            return None;
        }
        // A different version or set size obsoletes anything collected.
        if self.version != version || self.parts.len() != total {
            self.parts = vec![None; total];
            self.version = version;
        }
        // Same slot with different content: trust the newest copy.
        if self.parts[seq].as_deref() != Some(payload) {
            self.parts[seq] = Some(payload.to_vec());
        }
        if self.parts.iter().any(|p| p.is_none()) {
            return None;
        }
        let body: Vec<u8> = self.parts.drain(..).flatten().flatten().collect();
        parse_stations(&body).map(|stations| SystemTable { version, stations })
    }
}

// ── builders (testing/modulation) ───────────────────────────────────────

/// Encode one ground-station record.
pub fn build_gs_record(gs: &GroundStation) -> Vec<u8> {
    let coord = |deg: f64| -> u32 {
        ((deg * (1 << 19) as f64 / 180.0).round() as i32 as u32) & 0xFFFFF
    };
    let (lat, lon) = (coord(gs.lat), coord(gs.lon));
    let mut v = vec![
        gs.gs_id & 0x7F | if gs.utc_sync { 0x80 } else { 0 },
        (lat & 0xFF) as u8,
        ((lat >> 8) & 0xFF) as u8,
        ((lat >> 16) & 0x0F) as u8 | (((lon & 0x0F) as u8) << 4),
        ((lon >> 4) & 0xFF) as u8,
        ((lon >> 12) & 0xFF) as u8,
        (gs.spdu_version & 0x07) | ((gs.frequencies.len() as u8 & 0x1F) << 3),
    ];
    for f in &gs.frequencies {
        let units = f.freq_hz / 100;
        let mut b = [0u8; 3];
        for (i, d) in (0..6).map(|i| (units / 10u32.pow(i)) % 10).enumerate() {
            b[i / 2] |= (d as u8) << ((i % 2) * 4);
        }
        v.extend_from_slice(&b);
        v.push(f.master_frame_slot & 0x0F);
    }
    v
}

/// Split a table body into `total` 0xD0 HFNPDUs (header + slice each).
pub fn build_systable_hfnpdus(version: u16, body: &[u8], total: u8) -> Vec<Vec<u8>> {
    let total = total.max(1) as usize;
    let chunk = body.len().div_ceil(total);
    (0..total)
        .map(|i| {
            let mut h = vec![
                0xFF,
                0xD0,
                (((total - 1) as u8) << 4) | i as u8,
                ((version & 0x0F) as u8) << 4,
                (version >> 4) as u8,
            ];
            h.extend_from_slice(&body[i * chunk..body.len().min((i + 1) * chunk)]);
            h
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_stations() -> Vec<GroundStation> {
        vec![
            GroundStation {
                gs_id: 1,
                gs_name: None,
                utc_sync: true,
                lat: 37.0179,
                lon: -122.9059,
                spdu_version: 2,
                frequencies: vec![
                    GsFrequency { freq_hz: 21_934_000, master_frame_slot: 0 },
                    GsFrequency { freq_hz: 17_919_000, master_frame_slot: 3 },
                    GsFrequency { freq_hz: 13_276_000, master_frame_slot: 7 },
                ],
            },
            GroundStation {
                gs_id: 13,
                gs_name: None,
                utc_sync: true,
                lat: -37.6691,
                lon: 144.8410,
                spdu_version: 2,
                frequencies: vec![
                    GsFrequency { freq_hz: 21_949_000, master_frame_slot: 1 },
                ],
            },
        ]
    }

    #[test]
    fn gs_record_roundtrip() {
        let stations = sample_stations();
        let body: Vec<u8> = stations.iter().flat_map(|g| build_gs_record(g)).collect();
        let parsed = parse_stations(&body).expect("parses");
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].gs_id, 1);
        assert_eq!(parsed[0].frequencies[0].freq_hz, 21_934_000);
        assert_eq!(parsed[0].frequencies[2].master_frame_slot, 7);
        assert!((parsed[0].lat - 37.0179).abs() < 0.001);
        assert!((parsed[0].lon + 122.9059).abs() < 0.001);
        assert_eq!(parsed[1].gs_id, 13);
        assert!((parsed[1].lat + 37.6691).abs() < 0.001);
        // Decode-side enrichment from the built-in ARINC GS list: id 1 =
        // San Francisco, id 13 = Santa Cruz, Bolivia (same public list
        // asserted by pdu::gs_name and mirroring dumphfdl's `name`).
        assert_eq!(parsed[0].gs_name.as_deref(), Some("San Francisco, USA"));
        assert_eq!(parsed[1].gs_name.as_deref(), Some("Santa Cruz, Bolivia"));
    }

    #[test]
    fn gs_name_none_for_unassigned_id() {
        // ID 12 is one of the 12 holes in the public 1..=17 GS list; the
        // decoded record must leave gs_name unset rather than invent a name.
        let mut gs = sample_stations()[0].clone();
        gs.gs_id = 12;
        let body = build_gs_record(&gs);
        let parsed = parse_stations(&body).expect("parses");
        assert_eq!(parsed[0].gs_id, 12);
        assert_eq!(parsed[0].gs_name, None);
    }

    #[test]
    fn bcd_frequency_decodes() {
        // 13,276,700 Hz = 132767 ×100Hz units; digits 7,6,7,2,3,1 low→high.
        assert_eq!(bcd_frequency(&[0x67, 0x27, 0x13]), 13_276_700);
        assert_eq!(bcd_frequency(&[0x00, 0x00, 0x00]), 0);
    }

    #[test]
    fn reassembly_out_of_order() {
        let body: Vec<u8> =
            sample_stations().iter().flat_map(|g| build_gs_record(g)).collect();
        let pdus = build_systable_hfnpdus(52, &body, 3);
        let mut asm = SystableAssembler::new();
        assert!(asm.store(52, 2, 3, &pdus[2][5..]).is_none());
        assert!(asm.store(52, 0, 3, &pdus[0][5..]).is_none());
        let table = asm.store(52, 1, 3, &pdus[1][5..]).expect("complete");
        assert_eq!(table.version, 52);
        assert_eq!(table.stations.len(), 2);
        assert_eq!(table.stations[1].frequencies[0].freq_hz, 21_949_000);
    }

    #[test]
    fn version_change_discards_partial_set() {
        let body: Vec<u8> =
            sample_stations().iter().flat_map(|g| build_gs_record(g)).collect();
        let old = build_systable_hfnpdus(51, &body, 2);
        let new = build_systable_hfnpdus(52, &body, 2);
        let mut asm = SystableAssembler::new();
        assert!(asm.store(51, 0, 2, &old[0][5..]).is_none());
        // Version bump: the stored part 0 must not combine with new part 1.
        assert!(asm.store(52, 1, 2, &new[1][5..]).is_none());
        assert!(asm.store(52, 0, 2, &new[0][5..]).is_some());
    }

    #[test]
    fn malformed_body_rejected() {
        // freq_cnt = 31 exceeds the 20-frequency bound.
        let mut body = build_gs_record(&sample_stations()[0]);
        body[6] |= 0x1F << 3;
        assert!(parse_stations(&body).is_none());
        assert!(parse_stations(&[]).is_none());
    }

    /// Unique temp path so concurrent test runs don't collide (no
    /// tempfile dependency in this crate).
    fn temp_path(tag: &str) -> std::path::PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("xng_hfdl_systable_{tag}_{}_{nanos}.json", std::process::id()))
    }

    #[test]
    fn systable_persistence_round_trip() {
        // Build a table the way the decoder would: real GS records run
        // through parse_stations so gs_name enrichment (id 1 = San
        // Francisco) and the None hole (id 12) are both present.
        let mut stations = sample_stations();
        stations[1].gs_id = 12; // force an unassigned-id (no name) record
        let body: Vec<u8> = stations.iter().flat_map(build_gs_record).collect();
        let parsed = parse_stations(&body).expect("parses");
        let table = SystemTable { version: 52, stations: parsed };
        assert_eq!(table.stations[0].gs_name.as_deref(), Some("San Francisco, USA"));
        assert_eq!(table.stations[1].gs_name, None);

        let path = temp_path("rt");
        // Both the method form and the free-function form must round-trip.
        save_system_table(&table, &path).expect("save");
        let loaded = load_system_table(&path).expect("load");
        // All integer/string/bool fields round-trip exactly; coordinates
        // are f64 and compared to ~sub-metre tolerance (text serialization
        // of f64 is round-trip-exact in practice but not guaranteed by the
        // serde contract, so coordinates are not asserted bit-identical).
        assert_eq!(loaded.version, 52);
        assert_eq!(loaded.stations.len(), table.stations.len());
        for (a, b) in loaded.stations.iter().zip(&table.stations) {
            assert_eq!(a.gs_id, b.gs_id);
            assert_eq!(a.gs_name, b.gs_name);
            assert_eq!(a.utc_sync, b.utc_sync);
            assert_eq!(a.spdu_version, b.spdu_version);
            assert_eq!(a.frequencies, b.frequencies);
            assert!((a.lat - b.lat).abs() < 1e-6, "lat {} vs {}", a.lat, b.lat);
            assert!((a.lon - b.lon).abs() < 1e-6, "lon {} vs {}", a.lon, b.lon);
        }
        // Enrichment and the None hole survive serialization.
        assert_eq!(loaded.stations[0].gs_name.as_deref(), Some("San Francisco, USA"));
        assert_eq!(loaded.stations[1].gs_name, None);
        assert_eq!(loaded.stations[0].frequencies[0].freq_hz, 21_934_000);
        assert_eq!(loaded.stations[0].frequencies[2].master_frame_slot, 7);

        // Once a table has been through one save→load cycle it is a fixed
        // point: saving the loaded table and loading again reproduces it
        // bit-for-bit (PartialEq, floats included). This pins exact
        // persistence without depending on f64 text round-trip being a
        // fixed point for freshly computed coordinates.
        let path2 = temp_path("rt2");
        loaded.save(&path2).expect("save method");
        let reloaded = SystemTable::load(&path2).expect("load method");
        assert_eq!(reloaded, loaded, "save→load must be a fixed point");

        // A station with no name serializes without a gs_name key, and
        // loading a doc that omits the key restores None (serde default).
        let json = serde_json::to_string(&table).unwrap();
        assert!(!json.contains("\"gs_name\":null"));

        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(&path2);
    }

    #[test]
    fn systable_load_missing_file_errors() {
        let path = temp_path("missing");
        let _ = std::fs::remove_file(&path);
        assert!(load_system_table(&path).is_err());
    }

    #[test]
    fn version_wraparound() {
        assert!(version_is_newer(1, 4095));
        assert!(version_is_newer(53, 52));
        assert!(!version_is_newer(52, 52));
        assert!(!version_is_newer(52, 53));
        assert!(!version_is_newer(4095, 1));
    }
}

#[cfg(test)]
mod libconfig_tests {
    use super::*;

    const SAMPLE: &str = r#"
# a comment
version = 52;
stations = (
  {
    id = 1;
    lat = 38.384587;
    lon = -121.759647;
    frequencies = ( 21934.0, 17919.0, 5508 );
    name = "San Francisco, California";
  },
  {
    id = 99; // not in the public list
    lat = 1.5; lon = 2;
    frequencies = ( 2998.5 );
  } );
"#;

    #[test]
    fn reads_the_dumphfdl_file_format() {
        let t = SystemTable::from_libconfig(SAMPLE).unwrap();
        assert_eq!(t.version, 52);
        assert_eq!(t.stations.len(), 2);
        assert_eq!(t.stations[0].gs_name.as_deref(), Some("San Francisco, California"));
        assert_eq!(t.frequency_hz(1, 0), Some(21_934_000));
        assert_eq!(t.frequency_hz(1, 2), Some(5_508_000));
        assert_eq!(t.frequency_hz(99, 0), Some(2_998_500));
        assert_eq!(t.stations[1].gs_name, None);
        assert_eq!(t.stations[1].lon, 2.0);
    }

    #[test]
    fn what_it_writes_reads_back_the_same() {
        let t = SystemTable::from_libconfig(SAMPLE).unwrap();
        let text = t.to_libconfig();
        assert!(text.starts_with("version = 52;\nstations = ( \n  {\n    id = 1;\n    lat = 38.384587;\n"), "{text}");
        assert!(text.contains("frequencies = ( 21934.0, 17919.0, 5508.0 );"), "{text}");
        assert!(text.contains("lon = 2.0;"), "{text}");
        assert_eq!(SystemTable::from_libconfig(&text).unwrap(), t);
    }

    #[test]
    fn the_built_in_table_survives_a_round_trip_through_a_file() {
        let dir = std::env::temp_dir().join(format!("xng-systable-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for name in ["systable.conf", "systable.json"] {
            let path = dir.join(name);
            SystemTable::builtin().save(&path).unwrap();
            assert_eq!(&SystemTable::load(&path).unwrap(), SystemTable::builtin(), "{name}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_broken_file_names_the_line() {
        let e = SystemTable::from_libconfig("version = 52;\nstations = ( { id = 1;\n lat 5; } );").unwrap_err();
        assert!(e.starts_with("line 3:"), "{e}");
        assert!(SystemTable::from_libconfig("stations = ();").unwrap_err().contains("version"));
    }
}
