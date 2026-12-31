//! Output sinks: subscribe to the message bus and deliver messages somewhere
//! (console, JSONL files, the Airframes feeds, network servers and so on).

pub mod acarsdec_json;
pub mod aiscatcher_json;
pub mod aircraft;
#[cfg(feature = "opus")]
pub mod airband_icecast;
pub mod airband_record;
pub mod airband_udp;
pub mod airband_web;
pub mod airframes;
pub mod airframes_quic;
pub mod beast;
pub mod beast_in;
#[cfg(feature = "opus")]
pub mod atc_feed;
mod channels;
pub mod console;
pub mod dbinfo;
pub mod display;
pub mod dumphfdl_json;
pub mod dumpvdl2_json;
pub mod gsmtap;
pub mod dumphfdl_text;
pub mod hfdl_output;
pub mod statsd;
pub mod tls_trust;
pub mod uat;
pub mod http;
mod iridium_telemetry;
pub mod iridium_toolkit_json;
pub mod jaero_json;
pub mod jsonl;
pub mod map;
pub mod metrics;
pub mod mqtt;
pub mod nmea_tcp;
pub mod nmea_udp;
pub mod sbs;
pub mod sonde;
pub mod sonde_summary;
pub mod station_link;
pub mod station_uuid;
pub mod video_web;
pub mod zmq;

/// Printed when a removed asf-2.0 option is still given (`--asf2-grpc`,
/// `--asf2-quic`, their station-config keys): the run goes on without it.
pub const ASF2_REMOVED: &str = "warning: asf-2.0 output was removed and is ignored \
(--asf2-grpc / --asf2-quic, station keys asf2-grpc / asf2-quic). Airframes feeding \
goes through the feed gateway: use --feed-airframes (see --airframes-transport).";
