//! Flight exports (KML, CSV) and the sounding profile behind the Skew-T.

use serde_json::{json, Value};

use super::predict;
use super::tracker::{Flight, TrackPoint};

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

fn coords(points: impl Iterator<Item = (f64, f64, f64)>) -> String {
    points.map(|(lat, lon, alt)| format!("{lon:.6},{lat:.6},{alt:.0}")).collect::<Vec<_>>().join(" ")
}

/// KML: the flight track (absolute altitude, extruded to the ground), its
/// events as placemarks, and the predicted paths.
pub fn kml(f: &Flight) -> String {
    let mut s = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<kml xmlns=\"http://www.opengis.net/kml/2.2\"><Document>\n",
    );
    s.push_str(&format!("<name>{} {}</name>\n", xml_escape(&f.model), xml_escape(&f.serial)));
    s.push_str(&format!(
        "<description>{} on {:.3} MHz, first heard {}, highest {:.0} m, {} frames (xng)</description>\n",
        xml_escape(&f.model),
        f.freq_mhz,
        f.first_heard.format("%Y-%m-%d %H:%M:%SZ"),
        f.max_alt,
        f.frames
    ));
    s.push_str(
        "<Style id=\"track\"><LineStyle><color>ff00b4ff</color><width>3</width></LineStyle><PolyStyle><color>4000b4ff</color></PolyStyle></Style>\n\
         <Style id=\"predict\"><LineStyle><color>ffff8040</color><width>2</width></LineStyle></Style>\n\
         <Style id=\"sondehub\"><LineStyle><color>ff40c040</color><width>2</width></LineStyle></Style>\n",
    );
    s.push_str(&format!(
        "<Placemark><name>Track</name><styleUrl>#track</styleUrl><LineString><extrude>1</extrude><tessellate>1</tessellate><altitudeMode>absolute</altitudeMode><coordinates>{}</coordinates></LineString></Placemark>\n",
        coords(f.points.iter().map(|p| (p.lat, p.lon, p.alt)))
    ));
    for e in &f.events {
        s.push_str(&format!(
            "<Placemark><name>{}</name><TimeStamp><when>{}</when></TimeStamp><description>{:.0} m</description><Point><altitudeMode>absolute</altitudeMode><coordinates>{:.6},{:.6},{:.0}</coordinates></Point></Placemark>\n",
            xml_escape(&event_label(&e.kind)),
            e.t.to_rfc3339(),
            e.alt,
            e.lon,
            e.lat,
            e.alt
        ));
    }
    for (style, name, p) in [("predict", "Predicted path (xng)", &f.prediction), ("sondehub", "Predicted path (SondeHub)", &f.sondehub_prediction)] {
        if let Some(p) = p {
            s.push_str(&format!(
                "<Placemark><name>{name}</name><styleUrl>#{style}</styleUrl><LineString><altitudeMode>absolute</altitudeMode><coordinates>{}</coordinates></LineString></Placemark>\n",
                coords(p.path.iter().map(|q| (q[0], q[1], q[2])))
            ));
            s.push_str(&format!(
                "<Placemark><name>{name}: landing</name><Point><coordinates>{:.6},{:.6},{:.0}</coordinates></Point></Placemark>\n",
                p.landing_lon, p.landing_lat, p.landing_alt
            ));
        }
    }
    s.push_str("</Document></kml>\n");
    s
}

pub fn event_label(kind: &str) -> String {
    match kind {
        "first_heard" => "First heard".into(),
        "launch" => "Launch".into(),
        "burst" => "Burst".into(),
        "landing" => "Landing".into(),
        "signal_lost" => "Signal lost".into(),
        other => other.to_string(),
    }
}

fn opt(v: Option<f64>, digits: usize) -> String {
    v.map(|x| format!("{x:.digits$}")).unwrap_or_default()
}

/// CSV, one row per track point.
pub fn csv(f: &Flight) -> String {
    let mut s = String::from(
        "time,serial,frame,latitude,longitude,altitude_m,vel_v_ms,vel_h_ms,heading_deg,temp_c,humidity_pct,pressure_hpa,dewpoint_c,sats,battery_v,snr_db,freq_mhz\n",
    );
    for p in &f.points {
        s.push_str(&format!(
            "{},{},{},{:.6},{:.6},{:.1},{},{},{},{},{},{},{},{},{},{},{:.3}\n",
            p.t.format("%Y-%m-%dT%H:%M:%S%.3fZ"),
            f.serial,
            p.frame.map(|x| x.to_string()).unwrap_or_default(),
            p.lat,
            p.lon,
            p.alt,
            opt(p.vel_v, 1),
            opt(p.vel_h, 1),
            opt(p.heading, 0),
            opt(p.temp, 1),
            opt(p.humidity, 1),
            opt(p.pressure, 2),
            opt(p.dewpoint, 1),
            p.sats.map(|x| x.to_string()).unwrap_or_default(),
            opt(p.batt, 1),
            opt(p.snr, 1),
            f.freq_mhz
        ));
    }
    s
}

/// Pressure layers the profile is binned into (10 hPa below 100 hPa,
/// finer above), top down.
fn level_of(p: f64) -> i64 {
    if p >= 100.0 {
        ((p / 10.0).round() * 10.0) as i64
    } else {
        p.round().max(1.0) as i64
    }
}

/// The sounding for a Skew-T: temperature, dew point and wind per pressure
/// level from the ascent (the descent too when no ascent was heard). Each
/// level carries where its pressure came from (`sensor` or `computed` from
/// the altitude by the standard atmosphere).
pub fn sounding(f: &Flight) -> Value {
    let burst_i = f.points.iter().enumerate().max_by(|a, b| a.1.alt.total_cmp(&b.1.alt)).map(|(i, _)| i).unwrap_or(0);
    let heard_ascent = burst_i > 30;
    let (part, leg): (&[TrackPoint], &str) = if heard_ascent { (&f.points[..=burst_i], "ascent") } else { (&f.points[..], "descent") };
    // Wind per point from the track (the sonde drifts with the air).
    let winds = predict::WindProfile::from_track(part);
    struct Acc {
        alt: f64,
        t: f64,
        nt: u32,
        td: f64,
        ntd: u32,
        rh: f64,
        nrh: u32,
        n: u32,
        sensor: bool,
    }
    let mut levels: std::collections::BTreeMap<i64, Acc> = Default::default();
    let mut any_sensor = false;
    for p in part {
        let (pres, sensor) = match p.pressure {
            Some(x) if x > 0.5 && x < 1100.0 => (x, true),
            _ => (predict::pressure_hpa(p.alt), false),
        };
        any_sensor |= sensor;
        let a = levels.entry(level_of(pres)).or_insert(Acc { alt: 0.0, t: 0.0, nt: 0, td: 0.0, ntd: 0, rh: 0.0, nrh: 0, n: 0, sensor });
        a.alt += p.alt;
        a.n += 1;
        if let Some(t) = p.temp {
            a.t += t;
            a.nt += 1;
        }
        if let Some(td) = p.dewpoint {
            a.td += td;
            a.ntd += 1;
        }
        if let Some(rh) = p.humidity {
            a.rh += rh;
            a.nrh += 1;
        }
    }
    let rows: Vec<Value> = levels
        .iter()
        .map(|(lvl, a)| {
            let alt = a.alt / a.n as f64;
            let (u, v) = winds.at(alt);
            let speed = u.hypot(v);
            // Meteorological direction: where the wind blows from.
            let dir = ((u.atan2(v).to_degrees() + 180.0) + 360.0) % 360.0;
            json!({
                "p": lvl,
                "alt": alt.round(),
                "t": (a.nt > 0).then(|| (a.t / a.nt as f64 * 10.0).round() / 10.0),
                "td": (a.ntd > 0).then(|| (a.td / a.ntd as f64 * 10.0).round() / 10.0),
                "rh": (a.nrh > 0).then(|| (a.rh / a.nrh as f64).round()),
                "wind_dir": (!winds.is_empty()).then(|| dir.round()),
                "wind_ms": (!winds.is_empty()).then(|| (speed * 10.0).round() / 10.0),
                "p_source": if a.sensor { "sensor" } else { "computed" },
            })
        })
        .collect();
    let has_temp = rows.iter().any(|r| !r["t"].is_null());
    json!({
        "id": f.id,
        "serial": f.serial,
        "model": f.model,
        "leg": leg,
        "launch": f.event("launch").map(|e| e.t).unwrap_or(f.first_heard),
        "pressure": if any_sensor { "sensor" } else { "computed" },
        "has_temperature": has_temp,
        "levels": rows,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{Duration, Utc};

    fn flight() -> Flight {
        let t0 = Utc::now();
        let mut points = Vec::new();
        for s in 0..2000 {
            let alt = if s < 1500 { 100.0 + s as f64 * 6.0 } else { 9100.0 - (s - 1500) as f64 * 12.0 };
            points.push(TrackPoint {
                t: t0 + Duration::seconds(s),
                lat: 47.0,
                lon: 8.0 + s as f64 * 1e-4,
                alt,
                temp: Some(15.0 - alt * 0.0065),
                humidity: Some(50.0),
                dewpoint: Some(15.0 - alt * 0.0065 - 9.0),
                ..Default::default()
            });
        }
        let json = json!({
            "id": "S9-202612020700", "serial": "S9", "kind": "rs41", "model": "RS41",
            "freq_mhz": 403.0, "first_heard": t0, "last_heard": t0, "frames": 2000,
            "phase": "descent", "max_alt": 9094.0, "points": points,
            "events": [{"kind": "burst", "t": t0, "lat": 47.0, "lon": 8.15, "alt": 9094.0}],
        });
        serde_json::from_value(json).unwrap()
    }

    #[test]
    fn kml_and_csv() {
        let f = flight();
        let k = kml(&f);
        assert!(k.contains("<name>RS41 S9</name>"));
        assert!(k.contains("<name>Burst</name>"));
        assert!(k.contains("8.000000,47.000000,100"));
        let c = csv(&f);
        assert_eq!(c.lines().count(), 2001);
        assert!(c.lines().nth(1).unwrap().contains(",S9,,47.000000,8.000000,100.0,"));
    }

    #[test]
    fn sounding_uses_the_ascent_with_wind() {
        let s = sounding(&flight());
        assert_eq!(s["leg"], "ascent");
        assert_eq!(s["pressure"], "computed");
        let levels = s["levels"].as_array().unwrap();
        // Top down: lowest pressure first.
        assert!(levels[0]["p"].as_i64().unwrap() < levels[levels.len() - 1]["p"].as_i64().unwrap());
        let low = levels.last().unwrap();
        assert!(low["t"].as_f64().unwrap() > 10.0);
        // 1e-4 deg lon per s at 47 N is about 7.6 m/s from the west (270).
        assert!((low["wind_ms"].as_f64().unwrap() - 7.6).abs() < 0.3, "{low}");
        assert_eq!(low["wind_dir"], 270.0);
    }
}
