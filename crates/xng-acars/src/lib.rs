//! ACARS application-layer decoding: the part of the stack shared by every
//! ACARS carrier (VHF POA, VDL-2 AOA, HFDL, Inmarsat Aero, Iridium).
//!
//! Ported from MIT-licensed libacars (see PROVENANCE.md). Decodes ARINC 622
//! ATS envelopes (ADS-C in full; CPDLC envelopes with verified payloads,
//! ASN.1 body decode pending), media advisory, and H1 sublabel/MFI
//! extraction.

mod bits;

pub mod adsc;
pub mod agm_uplink;
pub mod airbus_dmu;
pub mod airline5z;
pub mod aoc;
pub mod arinc622;
pub mod arinc702;
pub mod bizjet;
pub mod cpdlc;
pub mod block;
pub mod cfb;
pub mod fans_text;
pub mod fpn;
pub mod gate;
pub mod loadsheet;
pub mod maintenance;
pub mod media_adv;
pub mod met;
pub mod miam;
pub mod miam_apps;
pub mod lzma;
pub mod military;
pub mod min;
pub mod ohma;
pub mod oooi;
pub mod position;
pub mod qseries;
pub mod reasm;
pub mod short_ops;
pub mod sublabel;
pub mod wxrq;
pub mod wxobs;

use serde::Serialize;

/// A decoded application-layer payload.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "app", rename_all = "snake_case")]
pub enum AcarsApp {
    /// ADS-C (FANS-1/A) message or disconnect, from an ARINC 622 envelope.
    Adsc {
        #[serde(flatten)]
        envelope: arinc622::Envelope,
        #[serde(flatten)]
        message: adsc::AdscMessage,
    },
    /// MIAM (ARINC 841) frame: single-transfer CORE PDUs (decompressed)
    /// or file-transfer signalling.
    Miam {
        #[serde(flatten)]
        frame: miam::MiamFrame,
        /// The ACARS message inside a single transfer, decoded like any
        /// other (A350 ACMS reports on H1, ...): when the CRC matches, or,
        /// for a PDU received cut short, its text up to the last `/`.
        #[serde(skip_serializing_if = "Option::is_none")]
        inner: Option<Box<AppDecode>>,
    },
    /// OHMA aircraft-health JSON (Boeing), inflated and parsed.
    Ohma { message: serde_json::Value },
    /// CPDLC (FANS-1/A) message in an ARINC 622 envelope, fully decoded:
    /// header and every message element with its arguments (text and
    /// typed values, the shared CPDLC structure).
    Cpdlc {
        #[serde(flatten)]
        envelope: arinc622::Envelope,
        /// `message` (AT1), `connect_request` (CR1), `connect_confirm`
        /// (CC1) or `disconnect` (DR1).
        kind: &'static str,
        #[serde(flatten, skip_serializing_if = "Option::is_none")]
        message: Option<cpdlc::CpdlcMessage>,
        payload_hex: String,
    },
    /// Media advisory (label SA): datalink availability report.
    MediaAdvisory(media_adv::MediaAdvisory),
    /// `Q`-series link-test / squitter / OOOI-event label classification.
    QSeries(qseries::QSeries),
    /// H1 `#CFB` ("Crew Flight Bag") maintenance-telemetry family.
    Cfb(cfb::Cfb),
    /// ARINC 702 flight plan (H1 `FPN/` preamble).
    FlightPlan(fpn::FlightPlan),
    /// ARINC 702 FMS report on H1: RES responses, REQ element lists,
    /// progress reports (PRG) and position reports with a `/DT`
    /// destination, PWI winds and LDI takeoff data.
    Fms(Box<arinc702::FmsReport>),
    /// Label 5Z "Airline Designated Downlink" (United telex / structured
    /// free-text).
    Airline5z(airline5z::Airline5z),
    /// Military (AMC-style) ARINC 702 report: `<KIND>/ID<tail>,<callsign>,
    /// <mission>/…` on H1 (`MD` sublabel) and many other labels.
    Military(Box<military::MilitaryReport>),
    /// Weight and balance loadsheet (IATA AHM 517 and airline layouts), its
    /// acceptance by the crew, or a request for one; on any label.
    Loadsheet(Box<loadsheet::Loadsheet>),
    /// Gate assignment: arrival gate uplinks on label RA (United GATE ASSIGN
    /// / GATE CHANGE, Republic, SkyWest, Air Wisconsin, Frontier, American
    /// and its regionals), pre-departure clearance departure gates (B3), and
    /// airline gate, stand and parking messages on 10, 11, 21, 25, 3M, 3T,
    /// 40, 41, 42, 5Z and C1.
    Gate(gate::GateInfo),
    /// Weather report request (label 5U, and the label 32/17 CSV header).
    WeatherRequest(wxrq::WeatherRequest),
    /// ARINC 622 character application: D-ATIS (TI2), AFN logon (AFN),
    /// departure (DC1) and oceanic (OC1) clearances, flight system
    /// messages (FS1).
    FansText(Box<fans_text::FansText>),
    /// D-ATIS or pre-departure clearance sent as free text behind a Type B
    /// AGM header on label C1 (Jetstar/Qantas D-ATIS, Airservices
    /// Australia and FAA / NAV CANADA layout PDCs).
    AgmUplink(Box<agm_uplink::AgmUplink>),
    /// Label HX: an ARINC 622 text uplink (D-ATIS, clearance, AFN) the
    /// network could not deliver, sent back with its original label.
    Undelivered(Box<agm_uplink::Undelivered>),
    /// Maintenance or engine monitoring report on H1: MDC pages, PLF faults,
    /// flight deck effects, APM/ACMF/ACMS snapshots, GE engine reports,
    /// Airbus ACMS headers.
    Maintenance(Box<maintenance::MaintenanceReport>),
    /// Weather observations (position, altitude, temperature, wind) on H1:
    /// Boeing AMDAR style `ABS`/`SB0`/`EB0`, `A3M`/`D3M` climb and descent
    /// reports, and `TRP`/`C1TRP` weather track reports.
    WeatherObs(wxobs::WeatherReport),
    /// OOOI, door and operations reports on short labels (Delta header on
    /// 24/30/32/39/44/4J/4T, one-line OOOI on 23/24, KLM ETA/RST, Finnair
    /// slash reports, Air Canada 4R), the label 52 ground clock and a few
    /// request and ground messages.
    ShortOps(short_ops::ShortOps),
    /// Airline operations message on 1L (downlink), 3L or 4L (uplink) from
    /// the Lufthansa group, Austrian, Eurowings, Air Dolomiti and the German
    /// Air Force, read with the AOC character tables or sent plain.
    Aoc(Box<aoc::AocMessage>),
    /// Business aviation message (ARINCDirect, Satcom Direct, FDF), plain
    /// or keyed with the BIZJET tables: label 41/42 uplinks, downlink
    /// reports, label 17 automatic position reports, 8X reject notices and
    /// label 44 reports.
    Bizjet(Box<bizjet::BizjetMessage>),
}

/// Result of running the application layer over one ACARS message.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct AppDecode {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sublabel: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mfi: Option<String>,
    /// OOOI (OUT/OFF/ON/IN) gate/wheels times + departure/destination
    /// airports + ETA extracted from the text (acarsdec
    /// `depa`/`dsta`/`eta`/`gtout`/`gtin`/`wloff`/`wlin` fields). Flattened
    /// so the fields appear at the top level like acarsdec's JSON.
    #[serde(flatten, skip_serializing_if = "Option::is_none")]
    pub oooi: Option<oooi::Oooi>,
    /// Latitude/longitude extracted from a free-text position report
    /// (labels `20`/POS, `4J`, `H1` POS and `*POS`, `16`, `17`/`32` CSV).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub position: Option<position::Position>,
    /// Winds-aloft / met fields from a position-weather report (label `4J`
    /// POSWX), and the altitude, winds and temperature of label `16`,
    /// `17`/`32` and H1 `*POS` position reports.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub met: Option<met::Met>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app: Option<AcarsApp>,
}

/// The structured application object inside a body's `app` value (see
/// [`AppDecode::app_value`]): nested under `app` when flat text fields (OOOI,
/// position, met) sit beside it, else the value itself.
pub fn structured_app(app: &serde_json::Value) -> &serde_json::Value {
    match app.get("app") {
        Some(nested @ serde_json::Value::Object(_)) => nested,
        _ => app,
    }
}

impl AppDecode {
    /// The single `app` JSON value a message body carries: the structured
    /// application decode plus the flat text-extracted fields (OOOI times and
    /// airports, free-text position, met). `None` when nothing decoded. Flat
    /// fields sit at the top level (like acarsdec's flat JSON); the structured
    /// app object is nested under `app` when both are present.
    ///
    /// The free-text position is kept only for downlinks: a message to the
    /// aircraft names other places (forecast winds at fixes along the route,
    /// weather), so a coordinate in an uplink is not where the aircraft is.
    pub fn app_value(&self, downlink: bool) -> Option<serde_json::Value> {
        let mut flat = serde_json::Map::new();
        if let Some(serde_json::Value::Object(m)) =
            self.oooi.as_ref().and_then(|o| serde_json::to_value(o).ok())
        {
            flat.extend(m);
        }
        if downlink {
            if let Some(pos) = self.position.as_ref().and_then(|p| serde_json::to_value(p).ok()) {
                flat.insert("position".to_string(), pos);
            }
        }
        if let Some(serde_json::Value::Object(m)) =
            self.met.as_ref().and_then(|m| serde_json::to_value(m).ok())
        {
            flat.extend(m);
        }
        let app = self.app.as_ref().map(|a| serde_json::to_value(a).unwrap_or_default());
        match (flat.is_empty(), app) {
            (true, a) => a,
            (false, None) => Some(serde_json::Value::Object(flat)),
            (false, Some(a)) => {
                flat.insert("app".to_string(), a);
                Some(serde_json::Value::Object(flat))
            }
        }
    }
}

/// Decode the application layer of an ACARS message. `text` is the message
/// text after the downlink MSN/flight-id header (i.e. [`xng-types`]'
/// `AcarsCore::text`); `downlink` from the block-id class.
pub fn decode(label: &str, text: &str, downlink: bool) -> AppDecode {
    let mut out = AppDecode::default();
    let mut body = text;

    if label == "H1" {
        let (sublabel, mfi, rest) = sublabel::extract(text, downlink);
        out.sublabel = sublabel;
        out.mfi = mfi;
        body = rest;
    }

    out.app = match label {
        "A6" | "AA" | "B6" | "BA" => arinc622::parse(body, downlink),
        // D-ATIS (A9/B9), AFN (A0/B0), clearances (A1/B1/B2, A3/B4), FSM (A4).
        // B3 clearance requests stay with the gate report below.
        "A0" | "B0" | "A1" | "B1" | "A2" | "B2" | "A3" | "A4" | "B4" | "A9" | "B9" => {
            fans_text::parse(body).map(|f| AcarsApp::FansText(Box::new(f)))
        }
        // H1 carries ARINC 622, OHMA, or the #CFB maintenance family; #CFB
        // is recognized from the original text (the `#CFB` preamble is the
        // H1 `CF` sublabel, already stripped from `body`).
        "H1" => h1_miam(body, downlink)
            .or_else(|| arinc622::parse(body, downlink))
            .or_else(|| fans_text::parse(body).map(|f| AcarsApp::FansText(Box::new(f))))
            .or_else(|| military::parse(body).map(|m| AcarsApp::Military(Box::new(m))))
            .or_else(|| fpn::parse(body).map(AcarsApp::FlightPlan))
            .or_else(|| arinc702::parse(body).map(|r| AcarsApp::Fms(Box::new(r))))
            // Airbus ACMS weather (REP281/286 WX02) before the maintenance
            // parsers, which would take the ACMS header
            .or_else(|| {
                wxobs::airbus_wx02(body)
                    .and_then(|_| wxobs::parse(body))
                    .map(AcarsApp::WeatherObs)
            })
            .or_else(|| maintenance::parse(body).map(|m| AcarsApp::Maintenance(Box::new(m))))
            .or_else(|| {
                // 787 `- #EIEM07R0` uplinks: only the sublabel tells them apart.
                (out.sublabel.as_deref() == Some("EI"))
                    .then(|| maintenance::parse_ei_command(body))
                    .flatten()
                    .map(|m| AcarsApp::Maintenance(Box::new(m)))
            })
            .or_else(|| wxobs::parse(body).map(AcarsApp::WeatherObs))
            .or_else(|| {
                // A headerless MDC block behind a bare `#CFB` sublabel is
                // decoded rather than labeled a generic CFB message.
                let cfb = cfb::classify(text);
                match cfb {
                    Some(c) if c.kind != cfb::CfbKind::Generic => Some(AcarsApp::Cfb(c)),
                    _ => maintenance::parse_mdc_continuation(body)
                        .map(|m| AcarsApp::Maintenance(Box::new(m)))
                        .or_else(|| cfb.map(AcarsApp::Cfb)),
                }
            })
            .or_else(|| ohma::parse(body).map(|message| AcarsApp::Ohma { message }))
            .or_else(|| {
                maintenance::parse_mdc_continuation(body)
                    .map(|m| AcarsApp::Maintenance(Box::new(m)))
            }),
        "MA" => miam::parse(body).map(|frame| {
            let inner = miam_inner(&frame, downlink).map(Box::new);
            AcarsApp::Miam { frame, inner }
        }),
        "SA" => media_adv::parse(body).map(AcarsApp::MediaAdvisory),
        "5Z" => airline5z::parse(body).map(AcarsApp::Airline5z),
        "RA" => gate::parse(text)
            .map(AcarsApp::Gate)
            .or_else(|| military::parse(text).map(|m| AcarsApp::Military(Box::new(m)))),
        // Weather requests (5U, and the 17/32 CSV header) before the
        // generic short-label parsers.
        _ => matches!(label, "5U" | "17" | "32")
            .then(|| wxrq::parse(label, text))
            .flatten()
            .map(AcarsApp::WeatherRequest)
            .or_else(|| aoc::parse(label, text).map(|a| AcarsApp::Aoc(Box::new(a))))
            // A gate message in the MSG01 layout stays a gate report (below).
            .or_else(|| {
                (!matches!(label, "41" | "42") || gate::parse_report(label, text).is_none())
                    .then(|| bizjet::parse(label, text))
                    .flatten()
                    .map(|b| AcarsApp::Bizjet(Box::new(b)))
            })
            .or_else(|| qseries::decode(label, text).map(AcarsApp::QSeries))
            .or_else(|| military::parse(text).map(|m| AcarsApp::Military(Box::new(m))))
            // A loadsheet behind a short-label header (label 30) is richer
            // than the header alone, so it is tried first.
            .or_else(|| {
                loadsheet::may_be_loadsheet(text)
                    .then(|| loadsheet::parse(text))
                    .flatten()
                    .map(|l| AcarsApp::Loadsheet(Box::new(l)))
            })
            .or_else(|| short_ops::parse(label, text).map(AcarsApp::ShortOps)),
    };
    // D-ATIS and PDCs behind an AGM header (C1), undelivered text uplinks
    // (HX).
    if out.app.is_none() && label == "C1" {
        out.app = agm_uplink::parse(text).map(|a| AcarsApp::AgmUplink(Box::new(a)));
    }
    if out.app.is_none() && label == "HX" {
        out.app = agm_uplink::parse_undelivered(text).map(|u| AcarsApp::Undelivered(Box::new(u)));
    }
    // Loadsheets travel on many labels (RA, C1, 2A, 10, 3L, 22, ...); try
    // them on any label whose text mentions one and nothing else decoded.
    if out.app.is_none() && loadsheet::may_be_loadsheet(text) {
        out.app = loadsheet::parse(text).map(|l| AcarsApp::Loadsheet(Box::new(l)));
    }
    // Gate reports (B3 clearances, airline gate/stand messages on 10/11/21/
    // 25/3M/3T/40/41/42/5Z/C1, and the label RA families after the uplinks above) come last, so
    // they never replace a richer decode of the same text.
    if out.app.is_none() {
        out.app = gate::parse_report(label, text).map(AcarsApp::Gate);
    }

    // OOOI fields can be embedded in many labels' text (Q-series and several
    // airline-application labels); run the extractor on the original text.
    out.oooi = oooi::decode(label, text).or_else(|| match &out.app {
        Some(AcarsApp::ShortOps(r)) => r.oooi(),
        _ => None,
    });
    // Free-text position reports (labels 20/POS, 4J, H1 POS) → lat/lon. On
    // H1 the report can sit behind a sublabel (`#M1BPOS...`), so use `body`.
    out.position = position::decode(label, body).or_else(|| out.app.as_ref().and_then(app_position));
    // Winds-aloft / met from the 4J POSWX position-weather report.
    out.met = met::decode(label, body);
    out
}

/// The aircraft's position from a structured report the text-based
/// position parsers do not read (AOC position reports).
fn app_position(app: &AcarsApp) -> Option<position::Position> {
    match app {
        AcarsApp::Aoc(a) => Some(position::Position { latitude: a.latitude?, longitude: a.longitude? }),
        AcarsApp::Bizjet(b) => Some(position::Position { latitude: b.latitude?, longitude: b.longitude? }),
        _ => None,
    }
}

/// MIAM single transfers sent on H1 in base 41 (`TBB0...`), optionally
/// behind a `#T1B`/`#T2B` sublabel (taken off already on downlinks). A
/// whole frame must pass its CRC and name a printable application, or it
/// is not taken for MIAM at all.
fn h1_miam(body: &str, downlink: bool) -> Option<AcarsApp> {
    static FRAME: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"^T[AB.\-][AB][0-9A-Z:()*+#]{4,15}/").unwrap()
    });
    let b = body.as_bytes();
    let frame = if b.len() > 4 && b[0] == b'#' && b[1] == b'T' && b[2].is_ascii_digit() && b[3] == b'B' {
        &body[4..]
    } else {
        body
    };
    if !FRAME.is_match(frame) {
        return None;
    }
    let f = miam::parse(frame)?;
    let miam::MiamFrame::SingleTransfer(p) = &f else { return None };
    let app_id = p.app_id.as_deref().unwrap_or("");
    if (p.complete && p.crc_ok == Some(false))
        || app_id.is_empty()
        || !app_id.bytes().all(|c| (b'!'..=b'~').contains(&c))
    {
        return None;
    }
    let inner = miam_inner(&f, downlink).map(Box::new);
    Some(AcarsApp::Miam { frame: f, inner })
}

/// Decodes the ACARS message inside a MIAM single transfer: the whole text
/// when the CRC matches, the text up to its last `/` when the PDU arrived
/// cut short (the field after it may be cut), nothing otherwise.
fn miam_inner(frame: &miam::MiamFrame, downlink: bool) -> Option<AppDecode> {
    let miam::MiamFrame::SingleTransfer(p) = frame else { return None };
    let label = p.label.as_deref().filter(|l| *l != "MA")?;
    let text = p.text.as_deref()?;
    let text = if p.crc_ok == Some(true) {
        text
    } else if !p.complete {
        &text[..=text.rfind('/').filter(|&i| i > 0)?]
    } else {
        return None;
    };
    let mut d = decode(label, text, downlink);
    if d.sublabel.is_none() {
        d.sublabel = p.sublabel.clone();
    }
    Some(d)
}

/// One-line human summary of the most useful decoded content (for console
/// output); `None` when there is nothing succinct to say.
pub fn summary(app: &AcarsApp) -> Option<String> {
    match app {
        AcarsApp::Adsc { message, .. } => message.summary(),
        AcarsApp::Cpdlc { envelope, message, .. } => Some(match message {
            Some(m) if !m.text.is_empty() => {
                format!("CPDLC {} ({}) {}", envelope.imi.as_str(), envelope.gs_addr, m.text)
            }
            _ => format!("CPDLC {} ({})", envelope.imi.as_str(), envelope.gs_addr),
        }),
        AcarsApp::MediaAdvisory(m) => Some(format!("MEDIA-ADV {}", m.describe())),
        AcarsApp::QSeries(q) => Some(format!("{} {}", q.label, q.description)),
        AcarsApp::Cfb(c) => Some(if c.subtype.is_empty() {
            format!("CFB {}", c.description)
        } else {
            format!("CFB {} ({})", c.subtype, c.description)
        }),
        AcarsApp::FlightPlan(fp) => Some(format!(
            "FPN {}{}->{}",
            fp.flight_number.as_deref().map(|f| format!("{f} ")).unwrap_or_default(),
            fp.origin.as_deref().unwrap_or("?"),
            fp.destination.as_deref().unwrap_or("?"),
        )),
        AcarsApp::Fms(r) => Some(r.summary()),
        AcarsApp::Airline5z(a) => Some(match a {
            airline5z::Airline5z::Text { text } => format!("5Z TXT {text}"),
            airline5z::Airline5z::Typed { message_type, description, .. } => {
                format!("5Z {message_type} ({description})")
            }
        }),
        AcarsApp::Military(m) => Some(m.summary()),
        AcarsApp::Loadsheet(l) => Some(l.summary()),
        AcarsApp::Gate(g) => Some(g.summary()),
        AcarsApp::WeatherRequest(w) => Some(w.summary()),
        AcarsApp::FansText(f) => Some(f.summary()),
        AcarsApp::AgmUplink(a) => Some(a.summary()),
        AcarsApp::Undelivered(u) => Some(u.summary()),
        AcarsApp::Maintenance(m) => Some(m.summary()),
        AcarsApp::WeatherObs(w) => Some(w.summary()),
        AcarsApp::ShortOps(r) => Some(r.summary()),
        AcarsApp::Aoc(a) => Some(a.summary()),
        AcarsApp::Bizjet(b) => Some(b.summary()),
        AcarsApp::Miam { frame, inner } => Some(match frame {
            miam::MiamFrame::SingleTransfer(p) => format!(
                "MIAM v{} {}{}{}{}{}{}",
                p.version,
                p.pdu_type,
                p.app_id.as_deref().map(|a| format!(" app={a}")).unwrap_or_default(),
                p.application
                    .as_ref()
                    .map(|a| format!(" {}", a.summary()))
                    .unwrap_or_default(),
                if p.compressed { format!(" ({} bytes inflated)", p.data_len) } else { String::new() },
                if p.complete { "" } else { " incomplete" },
                inner
                    .as_ref()
                    .and_then(|d| d.app.as_ref())
                    .and_then(summary)
                    .map(|s| format!(": {s}"))
                    .unwrap_or_default()
            ),
            miam::MiamFrame::FileTransferReq { file_id, file_size } => {
                format!("MIAM file-transfer-req id={file_id} size={file_size}")
            }
            miam::MiamFrame::FileSegment { file_id, segment_id, .. } => {
                format!("MIAM file-segment id={file_id} seg={segment_id}")
            }
            f => format!("MIAM {}", serde_json::json!(f)["frame"].as_str().unwrap_or("frame")),
        }),
        AcarsApp::Ohma { message } => Some(format!(
            "OHMA {}",
            message
                .pointer("/message/sysid")
                .or_else(|| message.get("version"))
                .map(|v| v.to_string().trim_matches('"').to_owned())
                .unwrap_or_default()
        )),
    }
}
