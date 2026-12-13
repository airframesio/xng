//! Output sinks: subscribe to the message bus and deliver messages somewhere
//! (console, JSONL files; Airframes asf-2.0 gRPC/QUIC and legacy JSON compat
//! land in M3).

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
pub mod asf2_grpc;
pub mod asf2_quic;
#[cfg(feature = "opus")]
pub mod atc_feed;
pub mod console;
pub mod dbinfo;
pub mod dumphfdl_json;
pub mod dumpvdl2_json;
pub mod gsmtap;
pub mod dumphfdl_text;
pub mod hfdl_output;
pub mod statsd;
pub mod http;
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
