//! Per-sonde state across frames: the calibration table, the flight
//! tracker and the encrypted (RS41-SGM) lockout.
//!
//! A single frame carries raw sensor counts and one sixteenth-of-a-kilobyte
//! fragment of the calibration table; [`Rs41Session::enrich`] keeps the
//! fragments per serial and, once the needed ones are in, fills the frame's
//! calibrated weather, the sonde's identity (variant, firmware, frequency),
//! the burst timer and the derived flight values.

use std::collections::HashMap;

use crate::calib::CalibrationTable;
use crate::frame::Rs41Frame;
use crate::ptu;
use crate::track::FlightTracker;
use crate::xdata;

/// Sondes remembered at once; the least recently heard is dropped first.
pub const MAX_SONDES: usize = 32;
/// Seconds between the messages an encrypted sonde produces.
pub const ENCRYPTED_REPORT_INTERVAL_S: f64 = 60.0;

#[derive(Debug, Default)]
struct SondeState {
    table: CalibrationTable,
    tracker: FlightTracker,
    last_used: u64,
    encrypted: bool,
    /// Receive time (seconds) of the last emitted encrypted frame.
    last_encrypted_emit: Option<f64>,
}

/// Per-serial RS41 state. One per channel decoder.
#[derive(Debug, Default)]
pub struct Rs41Session {
    sondes: HashMap<String, SondeState>,
    tick: u64,
}

impl Rs41Session {
    pub fn new() -> Self {
        Self::default()
    }

    fn state(&mut self, serial: &str) -> &mut SondeState {
        self.tick += 1;
        if !self.sondes.contains_key(serial) && self.sondes.len() >= MAX_SONDES {
            if let Some(oldest) = self
                .sondes
                .iter()
                .min_by_key(|(_, s)| s.last_used)
                .map(|(k, _)| k.clone())
            {
                self.sondes.remove(&oldest);
            }
        }
        let tick = self.tick;
        let s = self.sondes.entry(serial.to_string()).or_default();
        s.last_used = tick;
        s
    }

    /// The calibration table collected for a serial so far.
    pub fn calibration(&self, serial: &str) -> Option<&CalibrationTable> {
        self.sondes.get(serial).map(|s| &s.table)
    }

    /// Serials heard sending encrypted frames (RS41-SGM). A band scanner
    /// can skip their frequency.
    pub fn encrypted_serials(&self) -> impl Iterator<Item = &str> {
        self.sondes
            .iter()
            .filter(|(_, s)| s.encrypted)
            .map(|(k, _)| k.as_str())
    }

    /// Fill the calibrated and derived fields of a decoded frame. Returns
    /// false when the frame should not be emitted: an encrypted sonde is
    /// reported once a minute (`now_s` is the receive time in seconds)
    /// rather than once a second with nothing but its serial.
    pub fn enrich(&mut self, f: &mut Rs41Frame, now_s: f64) -> bool {
        if f.serial.is_empty() {
            return true;
        }
        let serial = f.serial.clone();
        let st = self.state(&serial);

        if let (Some(status), Some(frag)) = (f.status, f.cal_fragment) {
            st.table.ingest(status.cal_index, &frag);
        }
        let table = &st.table;
        f.cal_progress = Some(table.received() as u8);
        f.cal_complete = table.crc_ok();
        f.subtype = table.variant();
        f.mainboard = table.mainboard();
        f.firmware = table.firmware();
        f.tx_frequency_mhz = table.frequency_mhz().map(|m| (m * 1e5).round() / 1e5);
        f.burst_timer_s = table.kill_countdown_s();

        if f.encrypted {
            st.encrypted = true;
            f.subtype = Some("RS41-SGM".into());
            let due = st
                .last_encrypted_emit
                .is_none_or(|t| now_s - t >= ENCRYPTED_REPORT_INTERVAL_S || now_s < t);
            if due {
                st.last_encrypted_emit = Some(now_s);
            }
            return due;
        }
        if f.subtype.as_deref().is_some_and(|v| v.ends_with("SGM")) {
            // Unencrypted SGM (crypto mode 1..2): readable, no pressure sensor.
            st.encrypted = false;
        }

        // GPS altitude, only with a navigation solution.
        let fix = f
            .gps_pos
            .as_ref()
            .filter(|p| p.num_sv != Some(0) && (-90.0..=90.0).contains(&p.lat))
            .map(|p| p.alt_m);

        // Calibrated weather.
        if let Some(raw) = f.ptu.as_ref() {
            let w = ptu::calibrate(&raw.raw, raw.p_aux, &st.table, fix);
            f.temp_c = w.temp_c.map(round2);
            f.humidity_sensor_temp_c = w.humidity_sensor_temp_c.map(round2);
            f.humidity_pct = w.humidity_pct.map(round2);
            f.pressure_sensor_temp_c = w.pressure_sensor_hpa.and(w.pressure_sensor_temp_c);
            if let Some(p) = w.pressure_sensor_hpa {
                f.pressure_hpa = Some(round2(p));
                f.pressure_source = Some("sensor".into());
                f.pressure_altitude_m = pressure_altitude(p).map(|a| a.round());
            } else if let Some(p) = fix.and_then(ptu::standard_pressure) {
                f.pressure_hpa = Some(round2(p));
                f.pressure_source = Some("computed".into());
            }
            if let (Some(t), Some(rh)) = (w.temp_c, w.humidity_pct) {
                f.dewpoint_c = ptu::dew_point(t, rh).map(round2);
                f.frostpoint_c = ptu::frost_point(t, rh).map(round2);
            }
        }

        // Ozone mixing ratio needs the air pressure.
        if let Some(p) = f.pressure_hpa {
            for pkt in &mut f.xdata {
                if let Some(o) = pkt.ozone.as_mut() {
                    o.mixing_ratio_ppbv =
                        xdata::ozone_mixing_ratio_ppbv(o.partial_pressure_mpa, p).map(round2);
                }
            }
        }

        if let (Some(alt), Some(secs)) = (fix, tracker_seconds(f)) {
            let flags = f.status.unwrap_or_default();
            let s = st
                .tracker
                .update(secs, alt, flags.flight_mode(), flags.descending());
            f.ascent_rate_ms = s.ascent_rate_ms.map(round2);
            f.flight_phase = Some(s.phase.as_str().into());
            f.burst = s.burst;
            f.max_alt_m = Some(s.max_alt_m.round());
        }
        true
    }
}

// Keep both formats on the same UTC timeline. The GPS offset matches
// the output tracker for modern sondes (18 seconds since 2017).
fn tracker_seconds(f: &Rs41Frame) -> Option<f64> {
    const GPS_EPOCH_UNIX: i64 = 315_964_800;
    const GPS_MINUS_UTC: i64 = 18;
    let ms = if let Some(utc) = f.datetime {
        utc.timestamp_millis()
    } else {
        let t = f
            .gps_time
            .filter(|t| t.week > 0 && t.tow_ms < 604_800_000)?;
        (GPS_EPOCH_UNIX - GPS_MINUS_UTC) * 1000
            + i64::from(t.week) * 604_800_000
            + i64::from(t.tow_ms)
    };
    Some(ms as f64 / 1000.0)
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

/// Standard atmosphere altitude for a pressure, metres (inverse of
/// [`ptu::standard_pressure`], by bisection).
pub fn pressure_altitude(p_hpa: f64) -> Option<f64> {
    if !(0.01..=1100.0).contains(&p_hpa) {
        return None;
    }
    let (mut lo, mut hi) = (-500.0f64, 80_000.0f64);
    for _ in 0..60 {
        let mid = 0.5 * (lo + hi);
        if ptu::standard_pressure(mid)? > p_hpa {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    Some(0.5 * (lo + hi))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tracker_clock_survives_format_changes() {
        let gps = Rs41Frame {
            gps_time: Some(crate::frame::GpsTime {
                week: 2394,
                tow_ms: 370,
            }),
            ..Default::default()
        };
        let utc = Rs41Frame {
            datetime: Some("2025-11-22T23:59:43.370Z".parse().unwrap()),
            ..Default::default()
        };
        assert_eq!(
            tracker_seconds(&utc).unwrap() - tracker_seconds(&gps).unwrap(),
            1.0
        );
    }

    #[test]
    fn pressure_altitude_round_trips() {
        for alt in [0.0, 1_000.0, 11_000.0, 25_000.0, 35_000.0] {
            let p = ptu::standard_pressure(alt).unwrap();
            assert!((pressure_altitude(p).unwrap() - alt).abs() < 0.5);
        }
    }

    #[test]
    fn encrypted_sonde_reports_once_a_minute() {
        let mut s = Rs41Session::new();
        let mut f = Rs41Frame {
            serial: "S1234567".into(),
            encrypted: true,
            ..Default::default()
        };
        let emitted: Vec<bool> = (0..130).map(|t| s.enrich(&mut f, t as f64)).collect();
        assert_eq!(emitted.iter().filter(|&&e| e).count(), 3);
        assert!(emitted[0] && emitted[60] && emitted[120]);
        assert_eq!(f.subtype.as_deref(), Some("RS41-SGM"));
        assert_eq!(s.encrypted_serials().collect::<Vec<_>>(), vec!["S1234567"]);
    }
}
