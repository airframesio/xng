//! The common drone details schema.
//!
//! Every drone source in xng (broadcast Remote ID, vendor telemetry, mesh
//! position reports, RF link and video detections, fingerprinting) emits
//! [`crate::MessageBody::Drone`] `{ protocol, kind, details }`. `details` is
//! a JSON object: the keys below mean the same thing whichever source wrote
//! them, and every output and the dashboard read only these. A source adds
//! whatever else it knows under its own keys, and those are passed through
//! and shown generically.
//!
//! Only [`ID`] is required. A detection without `lat`/`lon` is still an
//! entity (listed, not mapped). Units are SI and part of the key name.
//!
//! | key | meaning |
//! |---|---|
//! | `id` | track key within the protocol: the best stable identifier |
//! | `transport` | radio bearer, e.g. `bt_legacy`, `wifi_beacon` |
//! | `sender` | transmitter address, `aa:bb:cc:dd:ee:ff` |
//! | `serial` | airframe serial number (ANSI/CTA-2063-A where applicable) |
//! | `ua_type` | aircraft category, e.g. `helicopter_or_multirotor` |
//! | `description` | free text: self-ID, or the best make/model match |
//! | `status` | `ground`, `airborne`, `emergency`, ... |
//! | `lat`, `lon` | WGS-84 degrees |
//! | `alt_geo_m` | height above the WGS-84 ellipsoid, m |
//! | `alt_baro_m` | pressure altitude, m |
//! | `height_m` | height above takeoff or ground, m |
//! | `speed_mps` | ground speed, m/s |
//! | `vspeed_mps` | vertical speed, m/s, up positive |
//! | `track_deg` | track over ground, degrees true |
//! | `operator` | object: `id`, `lat`, `lon`, `alt_geo_m` of the pilot |
//! | `emergency` | `true` when the aircraft declares an emergency |
//! | `confidence` | 0..1, for detections that are inferences |
//! | `link` | object: bearer metadata (SSID, channel, PHY, ...) |
//!
//! The dashboard keys an entity as `<protocol>:<id>` and merges successive
//! messages: scalars and arrays replace, objects merge one level deep.

pub const ID: &str = "id";
pub const TRANSPORT: &str = "transport";
pub const SENDER: &str = "sender";
pub const SERIAL: &str = "serial";
pub const UA_TYPE: &str = "ua_type";
pub const DESCRIPTION: &str = "description";
pub const STATUS: &str = "status";
pub const LAT: &str = "lat";
pub const LON: &str = "lon";
pub const ALT_GEO_M: &str = "alt_geo_m";
pub const ALT_BARO_M: &str = "alt_baro_m";
pub const HEIGHT_M: &str = "height_m";
pub const SPEED_MPS: &str = "speed_mps";
pub const VSPEED_MPS: &str = "vspeed_mps";
pub const TRACK_DEG: &str = "track_deg";
pub const OPERATOR: &str = "operator";
pub const EMERGENCY: &str = "emergency";
pub const CONFIDENCE: &str = "confidence";
pub const LINK: &str = "link";
