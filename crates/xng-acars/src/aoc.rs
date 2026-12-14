//! Airline operations (AOC) messages written with character tables: labels
//! 1L (downlink), 3L and 4L (uplink) from the Lufthansa group, Austrian,
//! Eurowings, Air Dolomiti and the German Air Force. A port of
//! acars-decoder-typescript `lib/utils/aoc_cipher.ts` and
//! `Label_1L_3L_4L_AocCipher`; the tables are that decoder's
//! `aoc_cipher_tables.ts`, shared as `aoc_cipher_tables.json` (also read by
//! [`crate::bizjet`]). All three decoders test
//! `tests/fixtures/aoc-cipher-fixtures.json`; change them together.
//!
//! Downlink (1L): `CCCCC TTT F a b <body>`: five-digit counter, three-digit
//! message type (209 position report, 234 progress, 201 free text, ...), the
//! trigger (2, 7 or 9), then the step and the starting table, one digit
//! each. Some feeds keep the ACARS message number and flight id in front
//! (`M85ALH0742`).
//!
//! Uplink (3L, 4L): `<sequence and title>,00dd,a b <body>`.
//!
//! The body is written in table b of a table set. When a set steps, each
//! time a sent character repeats one already sent since the last step, the
//! table moves on by a (mod 10); line breaks and tabs do not count. Table 0
//! is plain text. The set is not in the message: it is narrowed by label and
//! type, each candidate is decoded, and the one whose text fits the type's
//! layout (or reads clearly as text) wins. If none fits, nothing is decoded.

use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

// --- tables ---------------------------------------------------------------

#[derive(Deserialize)]
struct TablesDoc {
    unread: String,
    alphabets: HashMap<String, String>,
    sets: HashMap<String, SetDoc>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SetDoc {
    alphabet: String,
    stepping: bool,
    uplink_inverse: bool,
    literals: Option<LiteralsDoc>,
    tables: Vec<String>,
}

#[derive(Deserialize)]
struct LiteralsDoc {
    downlink: HashMap<String, String>,
    uplink: HashMap<String, String>,
}

/// A table set read into lookups by received character.
pub(crate) struct TableSet {
    alphabet: HashSet<char>,
    stepping: bool,
    uplink_inverse: bool,
    literals: Option<[HashMap<char, char>; 2]>,
    /// Index 1..=9 (0 unused): received -> plain.
    forward: Vec<HashMap<char, char>>,
    /// The same tables read backwards (plain -> sent), for uplinks.
    inverse: Vec<HashMap<char, char>>,
}

/// Printed for a received character no table position covers yet.
pub const UNREAD: char = '¤';

static SETS: LazyLock<HashMap<String, TableSet>> = LazyLock::new(|| {
    let doc: TablesDoc = serde_json::from_str(include_str!("aoc_cipher_tables.json"))
        .expect("aoc_cipher_tables.json");
    let unread = doc.unread.chars().next().unwrap_or(UNREAD);
    doc.sets
        .into_iter()
        .map(|(name, s)| {
            let alphabet: Vec<char> = doc.alphabets[&s.alphabet].chars().collect();
            let mut forward = vec![HashMap::new()];
            let mut inverse = vec![HashMap::new()];
            for t in &s.tables {
                let mut f = HashMap::new();
                let mut i = HashMap::new();
                for (k, p) in t.chars().enumerate() {
                    if p == unread || k >= alphabet.len() {
                        continue;
                    }
                    f.insert(alphabet[k], p);
                    i.insert(p, alphabet[k]);
                }
                forward.push(f);
                inverse.push(i);
            }
            let one = |m: &HashMap<String, String>| -> HashMap<char, char> {
                m.iter()
                    .filter_map(|(k, v)| Some((k.chars().next()?, v.chars().next()?)))
                    .collect()
            };
            let literals = s
                .literals
                .as_ref()
                .map(|l| [one(&l.downlink), one(&l.uplink)]);
            (
                name,
                TableSet {
                    alphabet: alphabet.into_iter().collect(),
                    stepping: s.stepping,
                    uplink_inverse: s.uplink_inverse,
                    literals,
                    forward,
                    inverse,
                },
            )
        })
        .collect()
});

pub(crate) fn table_set(name: &str) -> Option<&'static TableSet> {
    SETS.get(name)
}

/// Text decoded with one table set, and the characters no position covers.
pub(crate) fn decode_tables(
    set: &str,
    uplink: bool,
    table: u32,
    step: u32,
    body: &str,
) -> (String, usize) {
    let Some(s) = table_set(set) else {
        return (body.to_string(), 0);
    };
    let tables = if uplink && s.uplink_inverse {
        &s.inverse
    } else {
        &s.forward
    };
    let literals = s.literals.as_ref().map(|l| &l[usize::from(uplink)]);
    let mut k = table % 10;
    let mut seen: HashSet<char> = HashSet::new();
    let mut text = String::with_capacity(body.len());
    let mut unread = 0;
    for c in body.chars() {
        let p = if k == 0 {
            Some(c)
        } else if s.alphabet.contains(&c) {
            tables.get(k as usize).and_then(|t| t.get(&c)).copied()
        } else if literals.is_none() || c == '\r' || c == '\n' {
            Some(c)
        } else {
            literals.and_then(|l| l.get(&c)).copied()
        };
        if p.is_none() {
            unread += 1;
        }
        text.push(p.unwrap_or(UNREAD));
        if step != 0 && c != '\r' && c != '\n' && c != '\t' {
            if seen.contains(&c) {
                k = (k + step) % 10;
                seen.clear();
            } else {
                seen.insert(c);
            }
        }
    }
    (text, unread)
}

// --- header -----------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct Header {
    pub uplink: bool,
    /// Downlink: counter, type, trigger, and the message number and flight
    /// id some feeds leave in front.
    pub counter: String,
    pub msg_type: String,
    pub trigger: String,
    pub preamble: Option<String>,
    /// Uplink: everything before `,00dd,` (sequence, routing, title), the
    /// readable title, and `00dd`.
    pub prefix: String,
    pub title: String,
    pub subcode: String,
    pub step: u32,
    pub table: u32,
    pub body: String,
}

fn re(p: &str) -> Regex {
    Regex::new(p).unwrap()
}

static PREAMBLE: LazyLock<Regex> =
    LazyLock::new(|| re(r"^[A-Z][0-9][0-9][A-Z][A-Z0-9]{2}[0-9]{4}[0-9]{8}[279][0-9]{2}"));
static DOWNLINK: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?s)^([0-9]{5})([0-9]{3})([279])([0-9])([0-9])(.*)$"));
static UPLINK: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?s)^(.*?,)(00[0-9]{1,2}),([0-9])([0-9])(.*)$"));
static UPLINK_TITLE: LazyLock<Regex> = LazyLock::new(|| {
    re(r"(?s)(?:[0-9A-F]{6,12}[0-9A-Z]{2,4}[120][MZ]|^[0-9]{4,8}[0-9A-Z]{2,4}[120][MZ])(.*)$")
});

fn uplink_title(prefix: &str) -> String {
    let clean = prefix.strip_suffix(',').unwrap_or(prefix);
    if let Some(c) = UPLINK_TITLE.captures(clean) {
        let t = c[1].trim();
        if !t.is_empty() {
            return t.to_string();
        }
    }
    clean.rsplit(',').next().unwrap_or("").trim().to_string()
}

/// Reads the header for the label's direction.
pub fn parse_header(text: &str, label: &str) -> Option<Header> {
    let empty = Header {
        uplink: false,
        counter: String::new(),
        msg_type: String::new(),
        trigger: String::new(),
        preamble: None,
        prefix: String::new(),
        title: String::new(),
        subcode: String::new(),
        step: 0,
        table: 0,
        body: String::new(),
    };
    match label {
        "1L" => {
            let pre = PREAMBLE.is_match(text).then(|| text[..10].to_string());
            let rest = if pre.is_some() { &text[10..] } else { text };
            let m = DOWNLINK.captures(rest)?;
            let step: u32 = m[4].parse().ok()?;
            let table: u32 = m[5].parse().ok()?;
            if table == 0 && step != 0 {
                return None;
            }
            Some(Header {
                counter: m[1].to_string(),
                msg_type: m[2].to_string(),
                trigger: m[3].to_string(),
                preamble: pre,
                step,
                table,
                body: m[6].to_string(),
                ..empty
            })
        }
        "3L" | "4L" => {
            let m = UPLINK.captures(text)?;
            let step: u32 = m[3].parse().ok()?;
            let table: u32 = m[4].parse().ok()?;
            if table == 0 && step != 0 {
                return None;
            }
            Some(Header {
                uplink: true,
                prefix: m[1].to_string(),
                title: uplink_title(&m[1]),
                subcode: m[2].to_string(),
                step,
                table,
                body: m[5].to_string(),
                ..empty
            })
        }
        _ => None,
    }
}

// --- picking the table set ----------------------------------------------------

const FLEET_ORDER: [&str; 8] = [
    "LH_MAIN", "EW_V", "LH_A350", "LH_NEO", "OS_OE", "EN_DOL", "GAF_319", "GAF_350",
];
const AUSTRIAN_TYPES: [&str; 4] = ["266", "207", "220", "248"];
const EUROWINGS_TYPES: [&str; 4] = ["297", "273", "237", "295"];
const A350_SUBCODES: [&str; 3] = ["0002", "0007", "0008"];

#[derive(Clone, Copy)]
struct Candidate {
    fleet: &'static str,
    stepping: Option<bool>,
}

fn cand(fleet: &'static str) -> Candidate {
    Candidate {
        fleet,
        stepping: None,
    }
}

fn candidates(h: &Header, label: &str) -> Vec<Candidate> {
    let all = |skip: Option<&str>| -> Vec<Candidate> {
        let mut list: Vec<Candidate> = FLEET_ORDER
            .iter()
            .filter(|f| Some(**f) != skip)
            .map(|f| cand(f))
            .collect();
        if h.step != 0 {
            list.push(Candidate {
                fleet: "EW_V",
                stepping: Some(false),
            });
        }
        list
    };
    if label == "4L" {
        return vec![cand("EN_DOL")];
    }
    if h.uplink {
        if A350_SUBCODES.contains(&h.subcode.as_str()) {
            return vec![cand("LH_A350"), cand("GAF_350"), cand("LH_MAIN")];
        }
        let mut l = all(Some("EN_DOL"));
        l.push(cand("EN_DOL"));
        return l;
    }
    let t = h.msg_type.as_str();
    if AUSTRIAN_TYPES.contains(&t) {
        return vec![cand("OS_OE")];
    }
    if EUROWINGS_TYPES.contains(&t) {
        let mut l = vec![Candidate {
            fleet: "EW_V",
            stepping: Some(true),
        }];
        if h.step != 0 {
            l.push(Candidate {
                fleet: "EW_V",
                stepping: Some(false),
            });
        }
        return l;
    }
    if t == "284" {
        return vec![cand("LH_MAIN")];
    }
    all(None)
}

/// A body decoded with one table set (`fleet` None: plain).
#[derive(Debug, Clone)]
pub struct Decoded {
    pub header: Header,
    pub fleet: Option<&'static str>,
    pub stepping: bool,
    pub text: String,
    pub unread: usize,
}

fn decode_with(h: &Header, fleet: &'static str, stepping: Option<bool>) -> Decoded {
    let stepping = stepping.unwrap_or_else(|| table_set(fleet).is_some_and(|s| s.stepping));
    let steps = stepping && h.step != 0;
    let (text, unread) = decode_tables(
        fleet,
        h.uplink,
        h.table,
        if steps { h.step } else { 0 },
        &h.body,
    );
    Decoded {
        header: h.clone(),
        fleet: Some(fleet),
        stepping: steps,
        text,
        unread,
    }
}

const BIGRAMS: [&str; 60] = [
    "ER", "EN", "IN", "AN", "TE", "CH", "ST", "TH", "HE", "RE", "ON", "DE", "ES", "NE", "AT", "TO",
    "OR", "AR", "AL", "LE", "RA", "RI", "RO", "ND", "NT", "TI", "LI", "LA", "GE", "IE", "EI", "UN",
    "SE", "NG", "IT", "IS", "IC", "ED", "AS", "ME", "BE", "HA", "CO", "FO", "FL", "GA", "PA", "ET",
    "TA", "NO", "EL", "SI", "MA", "CA", "AC", "CK", "PR", "", "", "",
];

static POS_STD: LazyLock<Regex> =
    LazyLock::new(|| re(r"^([NS])([0-9]{2})([0-9]{3})([EW])([[0-9] ]{3})([0-9]{3})"));
static POS_TIME: LazyLock<Regex> = LazyLock::new(|| re(r"^[^,]*,([0-9]{2})([0-9]{2})([0-9]{2})"));
static ROUTE_207: LazyLock<Regex> =
    LazyLock::new(|| re(r"^[A-Z]{4},[A-Z]{4},([0-9]{2})([0-9]{2}),([0-9]{2})([0-9]{2}),[NS]"));
static PROGRESS: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"^\s*(?:LH|EW|4Y|VL|EN|OS|GAF)[A-Z0-9]{2,5},[CDEMABF],(?:[A-Z]{4}|----),(?:([0-9]{2})([0-9]{2}))?,",
    )
});
static PROGRESS_ALT: LazyLock<Regex> = LazyLock::new(|| {
    re(r"^\s*[A-Z0-9]{4,7},[CDEMABF],(?:[A-Z]{4}|----),(?:([0-9]{2})([0-9]{2}))?,")
});
static STAND: LazyLock<Regex> =
    LazyLock::new(|| re(r"^(?:(?:EW|4Y|LH|EWG)[A-Z0-9]{1,5},|-*,\.[A-Z0-9-]{4,7},)"));
static FLIGHT_LAYOUTS: LazyLock<HashMap<&'static str, Regex>> = LazyLock::new(|| {
    HashMap::from([
        (
            "221",
            re(
                r"^\s*[A-Z][A-Z0-9][0-9]{1,4}[A-Z]?,[A-Z]{4},[0-9]+,[A-Z]{3},[0-9]{3,4},[0-9]+,[A-Z]{1,3},",
            ),
        ),
        (
            "237",
            re(r"^\s*[A-Z][A-Z0-9][0-9]{1,4}[A-Z]?,[A-Z]{4},[0-9]+,[0-9]+,"),
        ),
        (
            "295",
            re(r"^\s*[A-Z][A-Z0-9][0-9]{1,4}[A-Z]?,[0-9]{1,2},[A-Z]{4},[A-Z]{3},[0-9]*,[0-9]+,"),
        ),
        (
            "296",
            re(r"^\s*[A-Z][A-Z0-9][0-9]{1,4}[A-Z]?,[A-Z]{4},[0-9]+(?:,[0-9]+){4}"),
        ),
        ("248", re(r"^[0-9]+,[A-Z]{1,3},[0-9]{3,4},[A-Z]{3},")),
    ])
});
static FLIGHT_TIME_SCORE: LazyLock<Regex> = LazyLock::new(|| {
    re(r"^\s*(?:[A-Z][A-Z0-9][0-9]{1,4}[A-Z]? *,[A-Z]{4},)?([0-9]{2})([0-9]{2})([0-9]{2})?\s*$")
});
static FLIGHT_LEG: LazyLock<Regex> =
    LazyLock::new(|| re(r"^\s*[A-Z][A-Z0-9][0-9]{1,4}[A-Z]?,[A-Z]{4},[A-Z]{3},"));
static FLIGHT_COUNT: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"^\s*(?:[A-Z][A-Z0-9][0-9]{1,4}[A-Z]?|[A-Z]{3}[0-9][A-Z0-9]{0,3}|D[A-Z]{4}|OE[A-Z]{3}|I[A-Z]{4}|9H[A-Z]{3}|HB[A-Z]{3}|[0-9]{4}) *,[0-9]{0,3}\s*$",
    )
});
static AIRPORT_LIST_SCORE: LazyLock<Regex> =
    LazyLock::new(|| re(r"^(?:[A-Z]{4})?(?:,(?:[A-Z]{4})?)*\s*$"));
static FOUR_LETTERS: LazyLock<Regex> = LazyLock::new(|| re(r"[A-Z]{4}"));
static ADDRESS: LazyLock<Regex> =
    LazyLock::new(|| re(r"^(?:[COSTM][A-Z]{4}|OM[A-Z]{4}|TAIR2AIR|CC[A-Z]{3,5}|OPS[A-Z]{2,4}),"));
static UPLINK_FLIGHT_DAY: LazyLock<Regex> = LazyLock::new(|| {
    re(r"^\s*(?:[A-Z][A-Z0-9] ?[0-9]{1,4}[A-Z]? ?/[0-9]{2}(?:\b|-R)|PART [0-9]+ OF [0-9]+\b)")
});
static UPLINK_STRONG: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"(?i)LAST UPDATE:|ARRIVAL PIL|STATUS CLOSED|DEPGATE |ARRGATE |\bLS01 |NEWTOBT|NEWTSAT|\bCI [0-9]|SNOWTAM|NOTAMN|ZFCG:|ETA:[0-9]{4}|ARR GATE |ARR POS |FLTNBR |OFP [0-9]+:|TAXI-IN:|TAXI-DIN:|WEIGHTS IN KILOGRAMS|LATEST ZFW:|WATER PRESELECT|SIGNATURE REPORT|TOBT[0-9]{4}|TSAT[0-9]{4}|MINTOF [0-9]|PAX [0-9]+/[0-9]+|MCD [0-9]+/[0-9]+|LOADSHEET|FLIGHT PLAN|METAR |TAF ",
    )
});
static KEYWORDS: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"(?i)\b(?:ETA|ETD|PAX|GATE|POS|OFP|ZFW|TOW|FOB|FL[0-9]{2,3}|EDDF|EDDM|EDDK|EDDL|EDDS|EDDB|EDDH|EDDN|EDDV|LOWW|LOWG|LOWI|LOWS|LIPZ|LIMC|LIRF|LTOP|ACCDF|DANKE|GRUSS|HALLO|PLEASE|PLS|THX|THANKS|REGARDS|FUEL|FLIGHT|CREW|STAND|SLOT|CTOT|DELAY|CAPT|INFO|MSG|SORRY|REQUEST|CONFIRM|CHECK|ARR|DEP|STD|STA|ATD|ATA|BAGGAGE|WHEELCHAIR|WCHR|MEDICAL|TECH|MAINT|DEICE|PUSHBACK|BOARDING|RAMP|OPS|DISP|DISPATCH|LIDO|CONNEX|SHL|BPC|EUK|TOT|SKT)\b",
    )
});

const STRICT_TYPES: [&str; 20] = [
    "209", "266", "207", "234", "297", "273", "203", "204", "226", "228", "251", "252", "253",
    "254", "255", "256", "257", "258", "259", "267",
];
const TIME_TYPES: [&str; 13] = [
    "203", "204", "226", "228", "251", "252", "253", "254", "255", "256", "257", "258", "259",
];
const TEXT_TYPES: [&str; 4] = ["201", "220", "281", "284"];

fn num(s: &str) -> f64 {
    s.trim().parse().unwrap_or(f64::NAN)
}

fn hhmm(h: &str, m: &str) -> bool {
    num(h) <= 23.0 && num(m) <= 59.0
}

/// Decimal degrees right-justified in three places before the point
/// (`N 38.993`, `E100.048`, `E   .228`): the value and the characters read.
fn dec_field(s: &str) -> Option<(f64, usize)> {
    let b = s.as_bytes();
    if b.len() < 7 || b[3] != b'.' {
        return None;
    }
    let lead = &s[..3];
    let digits = lead.trim_start_matches(' ');
    if !digits.bytes().all(|c| c.is_ascii_digit()) || !b[4..7].iter().all(u8::is_ascii_digit) {
        return None;
    }
    Some((format!("{digits}.{}", &s[4..7]).parse().ok()?, 7))
}

/// `[NS]ddd.ddd[EW]ddd.ddd` decimal degrees at the start: hemispheres,
/// values and the length read.
fn pos_dec(s: &str) -> Option<(char, f64, char, f64, usize)> {
    let mut it = s.char_indices();
    let (_, h1) = it.next()?;
    if h1 != 'N' && h1 != 'S' {
        return None;
    }
    let (lat, n1) = dec_field(s.get(1..)?)?;
    let h2 = s.get(1 + n1..)?.chars().next()?;
    if h2 != 'E' && h2 != 'W' {
        return None;
    }
    let (lon, n2) = dec_field(s.get(2 + n1..)?)?;
    Some((h1, lat, h2, lon, 2 + n1 + n2))
}

fn valid_position(d: &str) -> bool {
    let Some(t) = POS_TIME.captures(d) else {
        return false;
    };
    if !hhmm(&t[1], &t[2]) || num(&t[3]) > 59.0 {
        return false;
    }
    if let Some(s) = POS_STD.captures(d) {
        let lon_deg = num(&s[5]);
        if num(&s[2]) <= 90.0
            && num(&s[3]) < 600.0
            && !lon_deg.is_nan()
            && lon_deg <= 180.0
            && num(&s[6]) < 600.0
        {
            return true;
        }
    }
    pos_dec(d).is_some_and(|(_, lat, _, lon, _)| lat <= 90.0 && lon <= 180.0)
}

struct Score {
    score: i64,
    strong: bool,
    valid: bool,
}

fn js_round(x: f64) -> i64 {
    (x + 0.5).floor() as i64
}

fn score(res: &Decoded) -> Score {
    let d = res.text.as_str();
    let (
        mut visible,
        mut letters,
        mut digits,
        mut spaces,
        mut punct,
        mut bad,
        mut commas,
        mut pairs,
        mut hits,
    ) = (
        0usize, 0usize, 0usize, 0usize, 0usize, 0usize, 0usize, 0usize, 0usize,
    );
    let mut prev: Option<char> = None;
    for ch in d.chars() {
        if ch == '\r' || ch == '\n' || ch == '\t' {
            prev = None;
            continue;
        }
        visible += 1;
        if ch.is_ascii_alphabetic() {
            letters += 1;
            let up = ch.to_ascii_uppercase();
            if let Some(p) = prev {
                pairs += 1;
                let pair: String = [p, up].iter().collect();
                if BIGRAMS.iter().any(|b| !b.is_empty() && *b == pair) {
                    hits += 1;
                }
            }
            prev = Some(up);
            continue;
        }
        prev = None;
        if ch.is_ascii_digit() {
            digits += 1;
        } else if ch == ' ' {
            spaces += 1;
        } else if ",./-:()".contains(ch) {
            punct += 1;
            if ch == ',' {
                commas += 1;
            }
        } else {
            bad += 1;
        }
    }
    if visible == 0 {
        return Score {
            score: -1000,
            strong: false,
            valid: false,
        };
    }
    let vis = visible as f64;
    let bad_ratio = bad as f64 / vis;
    let readable = (letters + digits + spaces + punct) as f64 / vis;
    let bigram = if pairs > 0 {
        hits as f64 / pairs as f64
    } else {
        0.0
    };
    let keywords = KEYWORDS.find_iter(d).count();
    let reads_as_text = pairs < 8 || bigram >= 0.25;

    let mut s: i64 = -(res.unread as i64) * 18;
    s += js_round(readable * 35.0);
    s -= js_round(bad_ratio * 120.0);
    if pairs >= 4 {
        s += js_round(bigram * 60.0);
    }
    s += keywords.min(8) as i64 * 12;

    let mut strong = false;
    let mut strict = false;
    let h = &res.header;
    if !h.uplink {
        let t = h.msg_type.as_str();
        if t == "209" || t == "266" {
            if valid_position(d) && bad_ratio < 0.12 {
                strong = true;
                s += 200;
            }
        } else if t == "207" {
            if let Some(m) = ROUTE_207.captures(d) {
                if hhmm(&m[1], &m[2]) && hhmm(&m[3], &m[4]) {
                    strong = true;
                    s += 200;
                }
            }
        } else if t == "234" {
            if let Some(m) = PROGRESS.captures(d).or_else(|| PROGRESS_ALT.captures(d)) {
                if m.get(1).is_none() || hhmm(&m[1], &m[2]) {
                    strong = true;
                    s += 200;
                }
            }
        } else if t == "297" || t == "273" {
            if STAND.is_match(d) && bad_ratio < 0.1 {
                strong = true;
                s += 180;
            }
        } else if TIME_TYPES.contains(&t) {
            let ok = FLIGHT_TIME_SCORE.captures(d).is_some_and(|m| {
                hhmm(&m[1], &m[2]) && m.get(3).is_none_or(|x| num(x.as_str()) <= 59.0)
            });
            if ok || (t == "228" && FLIGHT_LEG.is_match(d)) {
                strong = true;
                s += 200;
            }
        } else if t == "267" {
            if FLIGHT_COUNT.is_match(d) {
                strong = true;
                s += 200;
            }
        } else if let Some(r) = FLIGHT_LAYOUTS.get(t) {
            if r.is_match(d) && bad_ratio < 0.1 {
                strong = true;
                s += 170;
            }
        } else if t == "214" || t == "216" {
            if FOUR_LETTERS.is_match(d) && AIRPORT_LIST_SCORE.is_match(d) {
                strong = true;
                s += 160;
            }
        } else if TEXT_TYPES.contains(&t)
            && ADDRESS.is_match(d)
            && bad_ratio < 0.12
            && reads_as_text
        {
            strong = true;
            s += 140;
        }
        strict = STRICT_TYPES.contains(&t);
    } else if (UPLINK_STRONG.is_match(d) || UPLINK_FLIGHT_DAY.is_match(d))
        && bad_ratio < 0.04
        && reads_as_text
    {
        strong = true;
        s += 170;
    }

    if strong {
        let valid = bad_ratio < 0.15 && res.unread <= 2.max((vis * 0.15).floor() as usize);
        return Score {
            score: s,
            strong: valid,
            valid,
        };
    }
    if strict {
        return Score {
            score: s - 60,
            strong: false,
            valid: false,
        };
    }
    if visible < 8 || bad_ratio > 0.08 || res.unread > 1.max((vis * 0.1).floor() as usize) {
        return Score {
            score: s,
            strong: false,
            valid: false,
        };
    }
    let reads = (pairs >= 8 && bigram >= 0.34)
        || (pairs >= 5 && bigram >= 0.42 && spaces >= 1)
        || (keywords >= 2 && bigram >= 0.22 && bad_ratio <= 0.05)
        || (keywords >= 1 && commas >= 2 && bad_ratio <= 0.03 && bigram >= 0.28);
    Score {
        score: s,
        strong: false,
        valid: reads,
    }
}

/// Reads the header and decodes the body, picking the table set from the
/// text; `None` when the text is not one of these messages or no set gives
/// a confident reading.
pub fn decode_cipher(text: &str, label: &str) -> Option<Decoded> {
    let header = parse_header(text, label)?;
    if header.step == 0 && header.table == 0 {
        let body = header.body.clone();
        return Some(Decoded {
            header,
            fleet: None,
            stepping: false,
            text: body,
            unread: 0,
        });
    }
    let mut scored: Vec<(Decoded, Score)> = candidates(&header, label)
        .into_iter()
        .map(|c| {
            let r = decode_with(&header, c.fleet, c.stepping);
            let sc = score(&r);
            (r, sc)
        })
        .collect();
    // Stable sort, highest score first (as the TypeScript decoder).
    scored.sort_by_key(|x| std::cmp::Reverse(x.1.score));
    let (best, bs) = scored.first()?;
    if !bs.valid {
        return None;
    }
    let rival = scored.iter().skip(1).find(|x| x.0.text != best.text);
    if bs.strong {
        let strong_rival = scored
            .iter()
            .skip(1)
            .find(|x| x.1.strong && x.0.text != best.text);
        if strong_rival.is_some_and(|r| bs.score - r.1.score < 15) {
            return None;
        }
        return Some(best.clone());
    }
    if bs.score < 55 {
        return None;
    }
    if rival.is_some_and(|r| bs.score - r.1.score < 15) {
        return None;
    }
    Some(best.clone())
}

// --- reading the decoded message ------------------------------------------------

/// A decoded AOC message.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct AocMessage {
    /// `downlink` or `uplink`.
    pub direction: &'static str,
    /// What it is: `Position Report`, `ETA Report`, `Uplink (CONNEX INFO)`,
    /// `Acknowledgement`, ...
    pub description: String,
    /// Downlink message type (209, 234, ...).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub aoc_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sequence_number: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preamble: Option<String>,
    /// Uplink header (sequence, routing, title and `00dd`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uplink_header: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Table set (`LH_MAIN`, ...) or `plain`; none for the forms sent
    /// without the table header.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tables: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latitude: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub longitude: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub waypoint: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_waypoint: Option<String>,
    /// Report time, seconds since midnight UTC.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub time: Option<u32>,
    /// Feet (flight level x 100).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub altitude: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wind_direction: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wind_speed: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fuel_on_board: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mach: Option<f64>,
    /// Seconds since midnight UTC.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub eta: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ground_speed: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub flight: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub departure: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub arrival: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub station: Option<String>,
    /// Flight event (251-259) time, seconds since midnight UTC.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub event_time: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub airports: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ground_address: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message_id: Option<String>,
    /// Free text (uplinks, crew messages).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// What is not read yet.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remaining: Option<String>,
    /// False when a character no table position covers was received.
    pub complete: bool,
}

impl AocMessage {
    /// One line for the console: `AOC 209 Position Report (LH_MAIN) N51.170 E11.198`.
    pub fn summary(&self) -> String {
        let mut s = String::from("AOC");
        if let Some(t) = &self.aoc_type {
            s.push_str(&format!(" {t}"));
        }
        s.push_str(&format!(" {}", self.description));
        if let Some(t) = &self.tables {
            s.push_str(&format!(" ({t})"));
        }
        if let (Some(la), Some(lo)) = (self.latitude, self.longitude) {
            s.push_str(&format!(" {la:.3},{lo:.3}"));
        }
        for v in [&self.flight, &self.departure, &self.arrival]
            .into_iter()
            .flatten()
        {
            s.push_str(&format!(" {v}"));
        }
        if let Some(t) = self.text.as_deref().filter(|t| !t.is_empty()) {
            let one: String = t.split_whitespace().collect::<Vec<_>>().join(" ");
            let cut: String = one.chars().take(80).collect();
            s.push_str(&format!(": {cut}"));
        }
        s
    }

    fn unknown(&mut self, s: &str) {
        self.unknown_sep(s, ",");
    }
    fn unknown_sep(&mut self, s: &str, sep: &str) {
        match &mut self.remaining {
            Some(r) => {
                r.push_str(sep);
                r.push_str(s);
            }
            None => self.remaining = Some(s.to_string()),
        }
    }
}

fn downlink_name(t: &str) -> Option<&'static str> {
    Some(match t {
        "201" | "220" | "281" => "Free Text",
        "203" | "204" | "226" => "ETA Report",
        "209" | "266" => "Position Report",
        "214" | "216" => "Airport List",
        "234" => "Progress Report",
        "251" | "252" | "253" | "254" | "255" | "256" | "257" | "258" | "259" => "Flight Event",
        "273" | "297" => "Stand Report",
        _ => return None,
    })
}

const FLIGHT: &str = r"[A-Z][A-Z0-9][0-9]{1,4}[A-Z]?";
static FLIGHT_TIME: LazyLock<Regex> = LazyLock::new(|| {
    re(&format!(
        r"^({FLIGHT}) *,([A-Z]{{4}}),([0-9]{{4}}|[0-9]{{6}})$"
    ))
});
static BARE_TIME: LazyLock<Regex> = LazyLock::new(|| re(r"^([0-9]{4}|[0-9]{6})$"));
static AIRPORT_LIST: LazyLock<Regex> = LazyLock::new(|| re(r"^(?:[A-Z]{4})?(?:,(?:[A-Z]{4})?)*$"));
static FREE_TEXT_ADDRESS: LazyLock<Regex> = LazyLock::new(|| re(r"^[A-Z][A-Z0-9]{3,7}$"));
static FLIGHT_FIELD: LazyLock<Regex> = LazyLock::new(|| re(&format!(r"^ *{FLIGHT}$")));
static FLIGHT_EXACT: LazyLock<Regex> = LazyLock::new(|| re(&format!(r"^{FLIGHT}$")));
static ACK: LazyLock<Regex> = LazyLock::new(|| re(r"(?s)^([0-9]{5})1AD([0-9]{3})(,.*)?$"));
static COMMAND: LazyLock<Regex> = LazyLock::new(|| re(r"^([0-9]{3})00001([A-Z]{2})/([^\r\n]*)$"));
static FIELDS: LazyLock<Regex> = LazyLock::new(|| re(r"^([0-9A-F]{7})1([0-9]{3}/[^\r\n]*)$"));
static WEATHER: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"\b(?:METAR|TAF|NOSIG|TEMPO|BECMG|CAVOK|Q[01][0-9]{3}|[0-9]{5}KT|RWY [0-9]{2}[LRC]? COND|(?:FEW|SCT|BKN|OVC)[0-9]{3})\b",
    )
});

fn valid_time(t: &str) -> bool {
    (t.len() == 4 || t.len() == 6)
        && t.bytes().all(|c| c.is_ascii_digit())
        && num(&t[0..2]) <= 23.0
        && num(&t[2..4]) <= 59.0
        && (t.len() == 4 || num(&t[4..6]) <= 59.0)
}

fn tod(t: &str) -> u32 {
    let n = |r: std::ops::Range<usize>| t.get(r).and_then(|x| x.parse::<u32>().ok()).unwrap_or(0);
    n(0..2) * 3600 + n(2..4) * 60 + n(4..6)
}

/// Decodes a 1L/3L/4L AOC message: table-encoded or plain, or one of the
/// forms sent without the table header (1L acknowledgements, 3L commands
/// and field records, 4L weather text).
pub fn parse(label: &str, text: &str) -> Option<AocMessage> {
    if !matches!(label, "1L" | "3L" | "4L") {
        return None;
    }
    // Only line breaks are dropped: a trailing space is an encoded character.
    let text = text.trim_end_matches(['\r', '\n']);
    let Some(d) = decode_cipher(text, label) else {
        return plain_form(label, text);
    };
    let h = &d.header;
    let mut m = AocMessage {
        complete: d.unread == 0,
        ..Default::default()
    };
    if h.uplink {
        m.direction = "uplink";
        m.description = if h.title.is_empty() {
            "Uplink".into()
        } else {
            format!("Uplink ({})", h.title)
        };
        m.uplink_header = Some(format!("{}{}", h.prefix, h.subcode));
        if !h.title.is_empty() {
            m.title = Some(h.title.clone());
        }
    } else {
        m.direction = "downlink";
        m.description = downlink_name(&h.msg_type).unwrap_or("Downlink").to_string();
        m.preamble = h.preamble.clone();
        m.aoc_type = Some(h.msg_type.clone());
        m.sequence_number = h.counter.parse().ok();
    }
    m.tables = Some(d.fleet.unwrap_or("plain").to_string());
    let body = d.text.replace("\r\n", "\n");
    let body = body.trim_end();
    if d.unread > 0 {
        // A character the tables do not cover yet: the text, no fields.
        m.unknown(body);
        return Some(m);
    }
    if h.uplink {
        m.text = Some(body.to_string());
        return Some(m);
    }
    downlink_fields(&mut m, &h.msg_type, body);
    Some(m)
}

fn downlink_fields(m: &mut AocMessage, t: &str, body: &str) {
    match t {
        "209" | "266" => return position_report(m, body),
        "203" | "204" | "226" | "251" | "252" | "253" | "254" | "255" | "256" | "257" | "258"
        | "259" => {
            let ft = FLIGHT_TIME.captures(body);
            let time = match &ft {
                Some(c) => Some(c[3].to_string()),
                None => BARE_TIME.captures(body).map(|c| c[1].to_string()),
            };
            if let Some(time) = time.filter(|t| valid_time(t)) {
                let event = t.starts_with("25");
                if let Some(c) = ft {
                    m.flight = Some(c[1].to_string());
                    if event {
                        m.station = Some(c[2].to_string());
                    } else {
                        m.arrival = Some(c[2].to_string());
                    }
                }
                if event {
                    m.event_time = Some(tod(&time));
                } else {
                    m.eta = Some(tod(&time));
                }
                return;
            }
        }
        "214" | "216" => {
            if AIRPORT_LIST.is_match(body) {
                m.airports = Some(
                    body.split(',')
                        .filter(|a| !a.is_empty())
                        .map(String::from)
                        .collect(),
                );
                return;
            }
        }
        "234" => {
            let p: Vec<&str> = body.split(',').collect();
            if p.len() >= 4
                && FLIGHT_FIELD.is_match(p[0])
                && p[2].len() == 4
                && p[2].bytes().all(|c| c.is_ascii_uppercase())
                && (p[3].is_empty() || valid_time(p[3]))
            {
                m.flight = Some(p[0].trim().to_string());
                m.arrival = Some(p[2].to_string());
                if !p[3].is_empty() {
                    m.eta = Some(tod(p[3]));
                }
                let mut rest = vec![p[1]];
                rest.extend(&p[4..]);
                m.unknown(&rest.join(","));
                return;
            }
        }
        "297" | "273" => {
            let p: Vec<&str> = body.split(',').collect();
            let icao = |s: &str| s.len() == 4 && s.bytes().all(|c| c.is_ascii_uppercase());
            let reg = |s: &str| {
                s.strip_prefix('.').is_some_and(|r| {
                    (4..=7).contains(&r.len())
                        && r.bytes()
                            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == b'-')
                })
            };
            if p.len() >= 5 && FLIGHT_EXACT.is_match(p[0]) && reg(p[1]) && icao(p[3]) && icao(p[4])
            {
                m.flight = Some(p[0].to_string());
                m.tail = Some(p[1][1..].to_string());
                m.departure = Some(p[3].to_string());
                m.arrival = Some(p[4].to_string());
                let mut rest = vec![p[2]];
                rest.extend(&p[5..]);
                m.unknown(&rest.join(","));
                return;
            }
        }
        "201" | "220" => {
            if let Some(i) = body.find(',').filter(|&i| i > 0) {
                if FREE_TEXT_ADDRESS.is_match(&body[..i]) {
                    m.ground_address = Some(body[..i].to_string());
                    m.text = Some(body[i + 1..].to_string());
                    return;
                }
            }
        }
        "281" => {
            m.text = Some(body.to_string());
            return;
        }
        _ => {}
    }
    if !body.is_empty() {
        m.unknown(body);
    }
}

static TIME_LEVEL: LazyLock<Regex> =
    LazyLock::new(|| re(r"^([0-9]{6})([[0-9] -]{3})([A-Z0-9-]*)$"));
static SAT: LazyLock<Regex> = LazyLock::new(|| re(r"^(M|MS|P|PS)([0-9]{1,3})$"));
static WIND: LazyLock<Regex> =
    LazyLock::new(|| re(r"^([[0-9] ]{3}|---)([[0-9] ]{3}|---)([0-9]{1,5})$"));
static MACH_ETA: LazyLock<Regex> = LazyLock::new(|| re(r"^([0-9]{3}|---)([0-9]{4})([0-9])$"));
static FL: LazyLock<Regex> = LazyLock::new(|| re(r"^ *[0-9]+$"));
static GS: LazyLock<Regex> = LazyLock::new(|| re(r"^ *([0-9]{1,3})$"));
static POS_STD_FULL: LazyLock<Regex> =
    LazyLock::new(|| re(r"^([NS])([0-9]{2})([0-9]{3})([EW])([[0-9] ]{3})([0-9]{3})([A-Z0-9-]*)$"));
static WAYPOINT: LazyLock<Regex> = LazyLock::new(|| re(r"^[A-Z0-9-]*$"));

fn round3(x: f64) -> f64 {
    (x * 1000.0).round() / 1000.0
}

/// `N51102E011119` (degrees and tenths of minutes) or `N 39.580W 77.339`
/// (decimal degrees), followed by an optional waypoint name.
fn parse_position(s: &str) -> Option<(f64, f64, String)> {
    let (mut lat, mut lon, wpt);
    if let Some(c) = POS_STD_FULL.captures(s) {
        let lat_min = num(&c[3]) / 10.0;
        let lon_min = num(&c[6]) / 10.0;
        if lat_min >= 60.0 || lon_min >= 60.0 {
            return None;
        }
        lat = num(&c[2]) + lat_min / 60.0;
        lon = c[5].replace(' ', "0").parse::<f64>().ok()? + lon_min / 60.0;
        if &c[1] == "S" {
            lat = -lat;
        }
        if &c[4] == "W" {
            lon = -lon;
        }
        wpt = c[7].trim_start_matches('-').to_string();
    } else {
        let (h1, la, h2, lo, n) = pos_dec(s)?;
        let rest = &s[n..];
        if !WAYPOINT.is_match(rest) {
            return None;
        }
        lat = if h1 == 'S' { -la } else { la };
        lon = if h2 == 'W' { -lo } else { lo };
        wpt = rest.to_string();
    }
    if lat.abs() > 90.0 || lon.abs() > 180.0 {
        return None;
    }
    Some((round3(lat), round3(lon), wpt))
}

/// 209 and 266: `N51102E011119WPT,124748280NEXT,,M45,330005110,79013191,  450`:
/// position and waypoint; HHMMSS, flight level and next waypoint; blank;
/// SAT (optional); wind direction, speed and fuel on board; Mach x1000 (---
/// on the ground), ETA HHMM and one digit not yet read; ground speed.
fn position_report(m: &mut AocMessage, body: &str) {
    let p: Vec<&str> = body.split(',').collect();
    let pos = parse_position(p[0]);
    let tl = p.get(1).and_then(|f| TIME_LEVEL.captures(f));
    let (Some((lat, lon, wpt)), Some(tl)) = (pos, tl) else {
        m.unknown(body);
        return;
    };
    if !valid_time(&tl[1]) || p.get(2) != Some(&"") {
        m.unknown(body);
        return;
    }
    m.latitude = Some(lat);
    m.longitude = Some(lon);
    if !wpt.is_empty() {
        m.waypoint = Some(wpt);
    }
    m.time = Some(tod(&tl[1]));
    if FL.is_match(&tl[2]) {
        m.altitude = tl[2].trim().parse::<i64>().ok().map(|f| f * 100);
    }
    if !tl[3].is_empty() {
        m.next_waypoint = Some(tl[3].to_string());
    }
    let mut rest: Vec<String> = Vec::new();
    let mut i = 3;
    if let Some(s) = p.get(i).and_then(|f| SAT.captures(f)) {
        let v: i64 = s[2].parse().unwrap_or(0);
        m.temperature = Some(if s[1].starts_with('M') { -v } else { v });
        i += 1;
    }
    let wind_field = p.get(i).and_then(|f| WIND.captures(f));
    let wind = wind_field
        .as_ref()
        .filter(|w| num(&w[1]).is_nan() || num(&w[1]) <= 360.0);
    if let Some(w) = wind {
        let v = |s: &str| {
            (!s.trim().is_empty() && s != "---")
                .then(|| s.trim().parse::<u32>().ok())
                .flatten()
        };
        m.wind_direction = v(&w[1]);
        m.wind_speed = v(&w[2]);
        m.fuel_on_board = w[3].parse().ok();
        i += 1;
    }
    let me = if wind_field.is_some() && wind.is_none() {
        None
    } else {
        p.get(i).and_then(|f| MACH_ETA.captures(f))
    };
    let me = me.filter(|c| valid_time(&c[2]));
    if let Some(c) = &me {
        if &c[1] != "---" {
            m.mach = Some(num(&c[1]) / 1000.0);
        }
        m.eta = Some(tod(&c[2]));
        rest.push(c[3].to_string());
        i += 1;
    }
    if wind.is_some() && me.is_some() && i + 1 == p.len() {
        if let Some(g) = p.get(i).and_then(|f| GS.captures(f)) {
            m.ground_speed = g[1].parse().ok();
            i += 1;
        }
    }
    rest.extend(p[i.min(p.len())..].iter().map(|s| s.to_string()));
    if !rest.is_empty() {
        m.unknown(&rest.join(","));
    }
}

/// The forms sent without the table header.
fn plain_form(label: &str, text: &str) -> Option<AocMessage> {
    let mut m = AocMessage {
        complete: true,
        ..Default::default()
    };
    match label {
        "1L" => {
            let c = ACK.captures(text)?;
            m.direction = "downlink";
            m.description = "Acknowledgement".into();
            m.sequence_number = c[1].parse().ok();
            match c.get(3) {
                Some(x) => m.unknown(&format!("{},{}", &c[2], &x.as_str()[1..])),
                None => m.unknown(&c[2]),
            }
        }
        "3L" => {
            m.direction = "uplink";
            if let Some(c) = COMMAND.captures(text) {
                m.description = format!("Uplink Command {}", &c[2]);
                m.command = Some(c[2].to_string());
                m.unknown(&format!("{},{}", &c[1], &c[3]));
            } else {
                let c = FIELDS.captures(text)?;
                m.description = "Uplink Fields".into();
                m.message_id = Some(c[1].to_string());
                m.unknown(&c[2]);
            }
        }
        "4L" if WEATHER.is_match(text) => {
            m.direction = "uplink";
            m.description = "Weather Uplink".into();
            m.text = Some(text.replace("\r\n", "\n"));
        }
        _ => return None,
    }
    Some(m)
}
