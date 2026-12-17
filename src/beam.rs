//! Iridium 48-beam pattern, projected under each tracked satellite.
//!
//! Every Iridium NEXT satellite carries the same 48 beams, fixed to its
//! inertially aligned body. Rather than learning the pattern station by
//! station, this module draws it from a measured table: 157,891 ring alerts
//! from all 66 satellites over three days (2026-11-17 to 11-20, both
//! directions), pairing ground ring alerts (beam centres) with orbital ones
//! (the satellite) on a fitted track. The layout is three rings of 6 / 12 /
//! 30 beams, about 23 / 42 / 57 degrees off nadir, and matches Figure A of
//! FCC filing SAT-MOD-20131227-00148 Exhibit A beam for beam (off-nadir
//! within 1.6 degrees rms). The older 3 / 9 / 15 / 21 tier model is the
//! Block 1 layout, retired in 2019.
//!
//! Each beam is drawn as a cone from the satellite, cast onto the Earth and
//! cut only at the horizon: an ellipse in the satellite's view angles with
//! three half-widths (toward nadir, away from nadir, across) that cover the
//! beam's service cell. Outer cones stretch on the ground as the real beams
//! do, so the petals end a little past the edge of service, as Iridium's own
//! drawings show them.
//!
//! The body heading comes from a straight-line fit through the satellite's
//! own position reports over up to 90 s (at least 20 s apart): fixes a second
//! or two apart give headings 5-20 degrees off. The beam azimuths are
//! measured from the inertial heading (Earth-fixed velocity plus the Earth's
//! rotation), which is the frame the pattern is fixed in: the ground-track
//! heading leaves the pattern turned about 3 degrees, one way northbound and
//! the other southbound.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap};

/// Ground footprints sit on this sphere (km), as in the table's fit.
const R_EARTH_KM: f64 = 6371.0;
/// Earth rotation rate (rad/s), for the inertial heading.
const OMEGA_EARTH: f64 = 7.292_115_9e-5;
/// Altitude bands (km above the surface) that tell a satellite's own
/// position report from a ground beam footprint, and reject decodes whose
/// altitude is physically impossible. A BCH false-pass can yield a garbage
/// position; on the live map one bad satellite fix both plants a phantom
/// marker and bends the fitted track, so altitudes outside these bands are
/// dropped. Operational Iridium flies at ~780 km; footprints sit on the ground.
const SAT_ALT_MIN_KM: f64 = 600.0;
const SAT_ALT_MAX_KM: f64 = 1100.0;
const GROUND_ALT_MIN_KM: f64 = -150.0;
const GROUND_ALT_MAX_KM: f64 = 200.0;
/// Track fit: fixes from the last this many seconds...
const FIT_WINDOW_S: f64 = 90.0;
/// ...spanning at least this long, and at least this many of them.
const MIN_SPAN_S: f64 = 20.0;
const MIN_FIXES: usize = 3;
/// A fix further than this from the fitted track (km) is a bad decode; it is
/// dropped and the track refitted.
const FIT_OUTLIER_KM: f64 = 30.0;
/// A beam counts as "active" (currently illuminating, drawn bright) if this
/// satellite was seen on it within this many seconds.
const ACTIVE_WINDOW_S: f64 = 30.0;
/// Vertices per beam outline.
const RING_POINTS: usize = 36;

/// Beam table, beam 1 first: off-nadir angle, azimuth clockwise from the
/// body's forward axis, then half-widths toward nadir / away / across, all in
/// degrees. Positions are the 3-day measurement; half-widths are an ellipse
/// covering the beam's service cell out to 8.2 degrees elevation.
#[rustfmt::skip]
static BEAMS: [[f64; 5]; 48] = [
    [57.1,200.4,8.4,5.2,11.4], // 1
    [57.0,223.7,12.5,5.3,10.9], // 2
    [57.3,259.9,8.9,4.9,11.3], // 3
    [57.1,211.8,9.1,5.2,11.5], // 4
    [57.4,272.0,9.1,4.9,11.6], // 5
    [57.1,284.3,12.6,5.1,10.6], // 6
    [57.1,296.5,11.1,5.1,11.8], // 7
    [44.9,205.4,11.5,7.3,13.6], // 8
    [57.3,188.4,9.7,5.0,11.9], // 9
    [56.8,235.3,10.9,5.4,12.4], // 10
    [56.9,248.4,10.2,5.3,12.1], // 11
    [44.4,266.1,12.9,7.8,14.5], // 12
    [40.3,182.8,14.3,9.5,12.9], // 13
    [39.2,241.6,12.2,10.0,13.1], // 14
    [22.5,268.7,23.1,12.0,21.9], // 15
    [25.8,213.3,21.5,12.0,16.7], // 16
    [57.1,319.4,9.3,5.2,11.2], // 17
    [56.7,343.2,12.4,5.5,11.3], // 18
    [56.8,20.7,9.5,5.4,11.9], // 19
    [57.5,331.2,8.0,4.8,11.7], // 20
    [56.9,32.3,9.2,5.4,11.8], // 21
    [56.7,44.2,12.8,5.5,12.0], // 22
    [56.3,56.4,11.6,6.0,12.2], // 23
    [44.8,326.7,12.8,7.4,14.3], // 24
    [57.1,307.8,10.3,5.1,11.0], // 25
    [56.5,355.4,11.2,5.8,12.7], // 26
    [57.0,8.3,10.7,5.3,12.0], // 27
    [43.1,26.9,11.8,7.9,13.9], // 28
    [39.2,302.2,13.1,9.8,13.7], // 29
    [38.5,1.9,13.2,10.3,13.1], // 30
    [23.2,34.7,23.0,12.3,17.3], // 31
    [22.9,328.5,22.7,11.8,22.1], // 32
    [57.3,81.2,9.2,5.0,11.8], // 33
    [57.2,104.5,12.2,5.0,10.9], // 34
    [57.5,140.3,10.3,4.8,11.2], // 35
    [57.4,92.6,8.3,4.9,11.3], // 36
    [57.7,151.6,7.6,4.6,11.1], // 37
    [57.4,163.1,12.2,4.9,10.9], // 38
    [57.0,175.5,11.1,5.2,12.2], // 39
    [44.6,87.9,12.3,7.7,14.0], // 40
    [56.7,68.8,10.2,5.6,12.4], // 41
    [57.2,116.7,10.7,5.0,11.2], // 42
    [57.4,128.5,10.7,4.9,11.5], // 43
    [44.9,148.8,12.5,7.3,14.3], // 44
    [38.4,64.1,12.0,10.1,13.5], // 45
    [40.1,122.4,12.9,9.7,13.1], // 46
    [24.2,147.3,22.9,11.1,19.4], // 47
    [23.6,90.4,23.1,11.6,23.4], // 48
];

/// How an IRA altitude reading is interpreted.
pub enum AltClass {
    /// The broadcasting satellite's own position (~780 km).
    Satellite,
    /// A ground beam footprint.
    Footprint,
    /// Physically impossible — a decode error to be ignored.
    Implausible,
}

/// Classify an IRA altitude (km above the surface) into satellite /
/// footprint / implausible. Shared by the projector and the dashboard so
/// the map and the pattern agree on what is real.
pub fn classify_altitude(alt_km: f64) -> AltClass {
    if (SAT_ALT_MIN_KM..=SAT_ALT_MAX_KM).contains(&alt_km) {
        AltClass::Satellite
    } else if (GROUND_ALT_MIN_KM..=GROUND_ALT_MAX_KM).contains(&alt_km) {
        AltClass::Footprint
    } else {
        AltClass::Implausible
    }
}

type V3 = [f64; 3];

fn add(a: V3, b: V3) -> V3 {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}
fn mul(a: V3, s: f64) -> V3 {
    [a[0] * s, a[1] * s, a[2] * s]
}
fn dot(a: V3, b: V3) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
fn cross(a: V3, b: V3) -> V3 {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}
fn unit(a: V3) -> V3 {
    mul(a, 1.0 / dot(a, a).sqrt())
}

/// Geocentric latitude and longitude (degrees) of an ECEF point, the same
/// conversion the ring-alert decoder uses, so the pattern and the decoded
/// beam centres share one frame.
fn lat_lon(p: V3) -> (f64, f64) {
    (p[2].atan2((p[0] * p[0] + p[1] * p[1]).sqrt()).to_degrees(), p[1].atan2(p[0]).to_degrees())
}

/// Great-circle distance (km) between two ECEF points on the ground sphere.
fn ground_km(a: V3, b: V3) -> f64 {
    dot(unit(a), unit(b)).clamp(-1.0, 1.0).acos() * R_EARTH_KM
}

/// Shift a longitude (degrees) into the same ±180° window as a reference
/// longitude, so a footprint that crosses the antimeridian stays one
/// continuous coordinate cluster for Leaflet instead of spanning the map.
fn unwrap_lon(lon_deg: f64, ref_deg: f64) -> f64 {
    let mut l = lon_deg;
    while l - ref_deg > 180.0 {
        l -= 360.0;
    }
    while l - ref_deg < -180.0 {
        l += 360.0;
    }
    l
}

/// The satellite's body axes at one instant: position (km), then unit
/// vectors for nadir, forward (the inertial heading) and right.
struct Body {
    s: V3,
    nadir: V3,
    fwd: V3,
    right: V3,
}

impl Body {
    /// From an Earth-fixed position (km) and velocity (km/s).
    fn new(s: V3, v: V3) -> Self {
        let up = unit(s);
        let vi = [v[0] - OMEGA_EARTH * s[1], v[1] + OMEGA_EARTH * s[0], v[2]];
        let east = unit(cross([0.0, 0.0, 1.0], up));
        let north = cross(up, east);
        let h = dot(vi, east).atan2(dot(vi, north));
        let (sh, ch) = h.sin_cos();
        Body {
            s,
            nadir: mul(up, -1.0),
            fwd: add(mul(north, ch), mul(east, sh)),
            right: add(mul(north, -sh), mul(east, ch)),
        }
    }

    /// Unit look direction at `eta` degrees off nadir, azimuth `az` degrees
    /// clockwise from forward.
    fn dir(&self, eta: f64, az: f64) -> V3 {
        let (se, ce) = eta.to_radians().sin_cos();
        let (sa, ca) = az.to_radians().sin_cos();
        add(mul(self.nadir, ce), add(mul(self.fwd, se * ca), mul(self.right, se * sa)))
    }

    /// Where a look direction meets the ground sphere, if it does.
    fn hit(&self, d: V3) -> Option<V3> {
        let b = dot(self.s, d);
        let q = b * b - (dot(self.s, self.s) - R_EARTH_KM * R_EARTH_KM);
        if q < 0.0 {
            return None;
        }
        let t = -b - q.sqrt();
        (t > 0.0).then(|| add(self.s, mul(d, t)))
    }

    /// One beam's centre and outline on the ground (ECEF, km). The outline is
    /// an elliptical cone about the beam axis; a ray that misses the Earth is
    /// pulled back toward the axis until it lands on the horizon.
    fn beam(&self, b: &[f64; 5]) -> Option<(V3, Vec<V3>)> {
        let [eta, az, w_in, w_out, w_across] = *b;
        let centre = self.hit(self.dir(eta, az))?;
        let axis = self.dir(eta, az);
        let radial = self.dir(eta + 90.0, az);
        let (sa, ca) = az.to_radians().sin_cos();
        let across = add(mul(self.fwd, -sa), mul(self.right, ca));
        let ray = |ph: f64, m: f64| {
            let (s, c) = ph.sin_cos();
            let dr = if c >= 0.0 { w_out } else { w_in } * c * m;
            let dt = w_across * s * m;
            unit(add(axis, add(mul(radial, dr.to_radians().tan()), mul(across, dt.to_radians().tan()))))
        };
        let mut pts = Vec::with_capacity(RING_POINTS + 1);
        for i in 0..=RING_POINTS {
            let ph = std::f64::consts::TAU * i as f64 / RING_POINTS as f64;
            let p = self.hit(ray(ph, 1.0)).or_else(|| {
                let (mut lo, mut hi, mut best) = (0.0, 1.0, None);
                for _ in 0..16 {
                    let m = (lo + hi) / 2.0;
                    match self.hit(ray(ph, m)) {
                        Some(q) => {
                            lo = m;
                            best = Some(q);
                        }
                        None => hi = m,
                    }
                }
                best
            });
            pts.extend(p);
        }
        Some((centre, pts))
    }
}

/// One satellite position report: time (s), ECEF unit vector, altitude (km).
#[derive(Clone, Copy)]
struct Fix {
    t: f64,
    u: V3,
    alt: f64,
}

/// Least-squares straight line through the fixes (unit vectors vs time),
/// evaluated at the newest fix: position (km) and velocity (km/s). None
/// until the fixes span enough time to give a trustworthy heading.
fn fit_track(fixes: &[Fix]) -> Option<(V3, V3, f64)> {
    let t_ref = fixes.last()?.t;
    let mut o: Vec<Fix> = fixes.iter().copied().filter(|f| t_ref - f.t <= FIT_WINDOW_S).collect();
    for _ in 0..2 {
        if o.len() < MIN_FIXES || o.last()?.t - o[0].t < MIN_SPAN_S {
            return None;
        }
        let n = o.len() as f64;
        let mt = o.iter().map(|f| f.t).sum::<f64>() / n;
        let stt: f64 = o.iter().map(|f| (f.t - mt).powi(2)).sum();
        let mut a = [0.0; 3];
        let mut b = [0.0; 3];
        for k in 0..3 {
            let mv = o.iter().map(|f| f.u[k]).sum::<f64>() / n;
            b[k] = o.iter().map(|f| (f.t - mt) * (f.u[k] - mv)).sum::<f64>() / stt;
            a[k] = mv;
        }
        let at = |t: f64| add(a, mul(b, t - mt));
        let worst = o
            .iter()
            .map(|f| ground_km(at(f.t), f.u))
            .fold(0.0, f64::max);
        if worst > FIT_OUTLIER_KM {
            o.retain(|f| ground_km(at(f.t), f.u) <= FIT_OUTLIER_KM);
            continue;
        }
        let alt = o.iter().map(|f| f.alt).sum::<f64>() / n;
        let r = R_EARTH_KM + alt;
        let p = at(t_ref);
        let len = dot(p, p).sqrt();
        // d(p/|p|)/dt: the slope less its radial part.
        let u = mul(p, 1.0 / len);
        let du = mul(add(b, mul(u, -dot(b, u))), 1.0 / len);
        return Some((mul(u, r), mul(du, r), t_ref));
    }
    None
}

/// Per satellite: its recent position reports and when each of its beams
/// was last heard here.
#[derive(Default)]
struct SatTrack {
    fixes: Vec<Fix>,
    seen_beams: HashMap<u8, f64>,
}

/// One projected beam cell.
#[derive(Serialize)]
pub struct Cell {
    pub sat: u64,
    /// Beam number, 1..=48.
    pub beam: u8,
    /// Beam centre (degrees, geocentric like the decoded ring alerts).
    pub lat: f64,
    pub lon: f64,
    /// Mean distance (m) from the centre to the outline.
    pub radius_m: f64,
    /// Outline (lat, lon degrees), longitudes kept within 180° of the
    /// satellite so it draws across the date line.
    pub poly: Vec<(f64, f64)>,
    /// This satellite was heard on this beam within ACTIVE_WINDOW_S.
    pub active: bool,
    /// This station has heard this beam number from some satellite.
    pub decoded: bool,
}

/// On-disk form: the beam numbers this station has heard.
#[derive(Default, Serialize, Deserialize)]
struct Saved {
    heard: BTreeSet<u8>,
}

/// Live projector: fed every ring-alert frame, it tracks each satellite and
/// draws the 48-beam table under it.
#[derive(Default)]
pub struct BeamReconstructor {
    tracks: HashMap<u64, SatTrack>,
    heard: BTreeSet<u8>,
}

impl BeamReconstructor {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed one ring-alert: the satellite id, its decoded altitude (km),
    /// raw ECEF position (km), beam id, and time (s).
    pub fn observe(&mut self, sat: u64, alt_km: f64, ecef: [f64; 3], beam: u8, time: f64) {
        match classify_altitude(alt_km) {
            AltClass::Satellite => {
                let tr = self.tracks.entry(sat).or_default();
                let f = Fix { t: time, u: unit(ecef), alt: alt_km };
                let at = tr.fixes.partition_point(|g| g.t <= time);
                tr.fixes.insert(at, f);
                let newest = tr.fixes.last().map_or(time, |g| g.t);
                tr.fixes.retain(|g| newest - g.t <= 2.0 * FIT_WINDOW_S);
            }
            AltClass::Footprint if (1..=48).contains(&beam) => {
                self.heard.insert(beam);
                self.tracks.entry(sat).or_default().seen_beams.insert(beam, time);
            }
            _ => {}
        }
    }

    /// The 48-beam pattern under every satellite whose track is current and
    /// fitted well enough to give a heading.
    pub fn project(&self, now: f64, max_age: f64) -> Vec<Cell> {
        let mut out = Vec::new();
        for (&sat, t) in &self.tracks {
            let Some((s, v, t_ref)) = fit_track(&t.fixes) else { continue };
            if now - t_ref > max_age {
                continue;
            }
            let body = Body::new(s, v);
            let sat_lon = lat_lon(s).1;
            for (i, b) in BEAMS.iter().enumerate() {
                let beam = (i + 1) as u8;
                let Some((c, pts)) = body.beam(b) else { continue };
                if pts.len() < 3 {
                    continue;
                }
                let radius_km = pts.iter().map(|&p| ground_km(c, p)).sum::<f64>() / pts.len() as f64;
                let (lat, lon) = lat_lon(c);
                out.push(Cell {
                    sat,
                    beam,
                    lat,
                    lon: unwrap_lon(lon, sat_lon),
                    radius_m: radius_km * 1000.0,
                    poly: pts
                        .iter()
                        .map(|&p| {
                            let (la, lo) = lat_lon(p);
                            (la, unwrap_lon(lo, sat_lon))
                        })
                        .collect(),
                    active: t.seen_beams.get(&beam).is_some_and(|&ts| now - ts < ACTIVE_WINDOW_S),
                    decoded: self.heard.contains(&beam),
                });
            }
        }
        out
    }

    /// Default on-disk location for the heard-beam list.
    pub fn default_path() -> std::path::PathBuf {
        std::env::temp_dir().join("xng_beamheard.json")
    }

    /// Load the heard-beam list (tracks start empty). With no list yet, seed
    /// it from the beams the older learned pattern (xng_beampattern.json
    /// beside it) had recorded, which this build leaves untouched.
    pub fn load(path: &std::path::Path) -> Self {
        let mut s = Self::default();
        if let Some(saved) = std::fs::read_to_string(path)
            .ok()
            .and_then(|t| serde_json::from_str::<Saved>(&t).ok())
        {
            s.heard = saved.heard;
        } else if let Ok(txt) = std::fs::read_to_string(path.with_file_name("xng_beampattern.json")) {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&txt) {
                for dir in ["north", "south"] {
                    if let Some(cells) = v.pointer(&format!("/{dir}/cells")).and_then(|c| c.as_object()) {
                        s.heard.extend(cells.keys().filter_map(|k| k.parse::<u8>().ok()).filter(|b| (1..=48).contains(b)));
                    }
                }
            }
        }
        s
    }

    /// Persist the heard-beam list (best-effort): never with an empty list,
    /// and atomically via a temp file + rename.
    pub fn save(&self, path: &std::path::Path) {
        if self.heard.is_empty() {
            return;
        }
        let v = Saved { heard: self.heard.clone() };
        let tmp = path.with_extension("json.tmp");
        if let Ok(txt) = serde_json::to_string(&v) {
            if std::fs::write(&tmp, txt).is_ok() {
                let _ = std::fs::rename(&tmp, path);
            }
        }
    }

    /// Number of distinct beams heard here.
    pub fn beams_known(&self) -> usize {
        self.heard.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALT: f64 = 795.0;

    fn ecef(lat_deg: f64, lon_deg: f64, r: f64) -> [f64; 3] {
        let (la, lo) = (lat_deg.to_radians(), lon_deg.to_radians());
        [r * la.cos() * lo.cos(), r * la.cos() * lo.sin(), r * la.sin()]
    }

    /// A satellite on a circular 86.4-degree orbit, ascending node at `node`
    /// degrees east, at argument of latitude `u0` (deg) at t = 1000 s. Earth
    /// rotation is included, so the positions are Earth-fixed.
    fn sat_at(node: f64, u0: f64, northbound: bool, t: f64) -> [f64; 3] {
        let r = R_EARTH_KM + ALT;
        let n = (398_600.4418 / r.powi(3)).sqrt();
        let dt = t - 1000.0; // the fixtures sit at u0 around t = 1000 s
        let u = u0.to_radians() + if northbound { n * dt } else { -n * dt };
        let i = 86.4f64.to_radians();
        let (su, cu) = u.sin_cos();
        let o = node.to_radians() - OMEGA_EARTH * t;
        let (so, co) = o.sin_cos();
        let (x, y, z) = (r * cu, r * su * i.cos(), r * su * i.sin());
        [x * co - y * so, x * so + y * co, z]
    }

    /// Feed a satellite `span` seconds of fixes, one every 5 s, ending at t1.
    fn track(r: &mut BeamReconstructor, sat: u64, northbound: bool, t1: f64, span: f64) {
        let mut t = t1 - span;
        while t <= t1 + 1e-9 {
            r.observe(sat, ALT, sat_at(10.0, 40.0, northbound, t), 0, t);
            t += 5.0;
        }
    }

    #[test]
    fn table_is_the_6_12_30_layout() {
        let ring = |b: &[f64; 5]| if b[0] < 30.0 { 0 } else if b[0] < 50.0 { 1 } else { 2 };
        let mut n = [0; 3];
        for b in &BEAMS {
            n[ring(b)] += 1;
        }
        assert_eq!(n, [6, 12, 30]);
        // Panel position p = (beam-1)%16+1: inner p15-16, middle p8,12-14.
        for (i, b) in BEAMS.iter().enumerate() {
            let p = i % 16 + 1;
            let want = if p >= 15 { 0 } else if p == 8 || (12..=14).contains(&p) { 1 } else { 2 };
            assert_eq!(ring(b), want, "beam {}", i + 1);
        }
    }

    #[test]
    fn projects_all_48_beams_numbered() {
        let mut r = BeamReconstructor::new();
        track(&mut r, 5, true, 1000.0, 40.0);
        let cells = r.project(1001.0, 120.0);
        assert_eq!(cells.len(), 48);
        let ids: BTreeSet<u8> = cells.iter().map(|c| c.beam).collect();
        assert_eq!(ids, (1..=48).collect());
        assert!(cells.iter().all(|c| c.poly.len() >= 30));
    }

    #[test]
    fn beam_30_lies_ahead_and_follows_direction() {
        // Beam 30 is 38.5 degrees off nadir, 1.9 degrees right of forward:
        // ~650 km ahead of the satellite, north when northbound and south
        // when southbound.
        for north in [true, false] {
            let mut r = BeamReconstructor::new();
            track(&mut r, 7, north, 1000.0, 40.0);
            let s = sat_at(10.0, 40.0, north, 1000.0);
            let (slat, _) = lat_lon(s);
            let c = r.project(1000.0, 120.0).into_iter().find(|c| c.beam == 30).unwrap();
            let d = ground_km(s, ecef(c.lat, c.lon, R_EARTH_KM));
            assert!((600.0..720.0).contains(&d), "beam 30 at {d} km");
            assert_eq!(c.lat > slat, north, "beam 30 lat {} vs sat {slat}", c.lat);
        }
    }

    #[test]
    fn outer_petals_end_past_the_service_edge() {
        // The service edge (8.2 degrees elevation) is ~2,230 km from nadir;
        // outer petals reach a little past it, and stop at the horizon.
        let mut r = BeamReconstructor::new();
        track(&mut r, 9, true, 1000.0, 40.0);
        let s = sat_at(10.0, 40.0, true, 1000.0);
        let reach = r
            .project(1000.0, 120.0)
            .iter()
            .filter(|c| BEAMS[c.beam as usize - 1][0] > 50.0)
            .map(|c| c.poly.iter().map(|&(la, lo)| ground_km(s, ecef(la, lo, R_EARTH_KM))).fold(0.0, f64::max))
            .fold(0.0, f64::max);
        let horizon = (R_EARTH_KM / (R_EARTH_KM + ALT)).acos() * R_EARTH_KM;
        assert!(reach > 2230.0 && reach <= horizon + 1.0, "reach {reach}, horizon {horizon}");
    }

    #[test]
    fn short_or_sparse_track_draws_nothing() {
        let mut r = BeamReconstructor::new();
        track(&mut r, 3, true, 1000.0, 10.0); // 10 s span: heading untrustworthy
        assert!(r.project(1000.0, 120.0).is_empty());
        let mut r = BeamReconstructor::new();
        r.observe(3, ALT, sat_at(10.0, 40.0, true, 940.0), 0, 940.0);
        r.observe(3, ALT, sat_at(10.0, 40.0, true, 1000.0), 0, 1000.0);
        assert!(r.project(1000.0, 120.0).is_empty(), "two fixes are not a fit");
    }

    #[test]
    fn stale_track_is_dropped() {
        let mut r = BeamReconstructor::new();
        track(&mut r, 4, true, 1000.0, 40.0);
        assert!(!r.project(1100.0, 120.0).is_empty());
        assert!(r.project(1200.0, 120.0).is_empty());
    }

    #[test]
    fn bad_fix_is_rejected_by_the_fit() {
        let mut r = BeamReconstructor::new();
        track(&mut r, 6, true, 1000.0, 40.0);
        let good: Vec<(u8, f64, f64)> = r.project(1000.0, 120.0).iter().map(|c| (c.beam, c.lat, c.lon)).collect();
        // A plausible-altitude decode 800 km off the track.
        r.observe(6, ALT, ecef(30.0, -60.0, R_EARTH_KM + ALT), 0, 990.0);
        for c in r.project(1000.0, 120.0) {
            let &(_, la, lo) = good.iter().find(|g| g.0 == c.beam).unwrap();
            assert!((c.lat - la).abs() < 0.01 && (c.lon - lo).abs() < 0.01, "beam {} moved", c.beam);
        }
    }

    #[test]
    fn heard_and_active_flags() {
        let mut r = BeamReconstructor::new();
        track(&mut r, 2, true, 1000.0, 40.0);
        r.observe(2, 12.0, ecef(41.0, 11.0, R_EARTH_KM), 7, 1000.0);
        let c = r.project(1001.0, 120.0);
        let b7 = c.iter().find(|c| c.beam == 7).unwrap();
        assert!(b7.active && b7.decoded);
        let b8 = c.iter().find(|c| c.beam == 8).unwrap();
        assert!(!b8.active && !b8.decoded);
        // Past the active window: still heard, no longer lit.
        r.observe(2, ALT, sat_at(10.0, 40.0, true, 1040.0), 0, 1040.0);
        let b7 = r.project(1040.0, 120.0).into_iter().find(|c| c.beam == 7).unwrap();
        assert!(!b7.active && b7.decoded);
        // Another satellite's beam 7 is heard here too, but not active.
        track(&mut r, 3, false, 1040.0, 40.0);
        let o7 = r.project(1040.0, 120.0).into_iter().find(|c| c.sat == 3 && c.beam == 7).unwrap();
        assert!(!o7.active && o7.decoded);
    }

    #[test]
    fn rejects_implausible_altitude() {
        let mut r = BeamReconstructor::new();
        r.observe(9, 3836.0, ecef(47.0, -52.0, R_EARTH_KM + 3836.0), 21, 1000.0);
        r.observe(9, 1900.0, ecef(41.5, -119.0, R_EARTH_KM + 1900.0), 7, 1001.0);
        assert_eq!(r.beams_known(), 0);
        assert!(r.project(1002.0, 120.0).is_empty());
    }

    #[test]
    fn heard_list_survives_save_load_and_seeds_from_the_old_pattern() {
        let dir = std::env::temp_dir().join(format!("xng-beam-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("xng_beamheard.json");
        // Seed from an old learned pattern (keys are beam numbers).
        std::fs::write(
            dir.join("xng_beampattern.json"),
            r#"{"north":{"cells":{"12":[1,2,3,4],"0":[1,2,3,4]}},"south":{"cells":{"30":[1,2,3,4]}}}"#,
        )
        .unwrap();
        let mut r = BeamReconstructor::load(&path);
        assert_eq!(r.beams_known(), 2, "beams 12 and 30, not 0");
        r.observe(1, 12.0, ecef(41.0, 11.0, R_EARTH_KM), 44, 1.0);
        r.save(&path);
        let r2 = BeamReconstructor::load(&path);
        assert_eq!(r2.heard.iter().copied().collect::<Vec<_>>(), vec![12, 30, 44]);
        // An empty list never overwrites a saved one.
        BeamReconstructor::new().save(&path);
        assert_eq!(BeamReconstructor::load(&path).beams_known(), 3);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unwrap_lon_keeps_polys_continuous_across_antimeridian() {
        assert!((unwrap_lon(175.0, -178.0) - (-185.0)).abs() < 1e-9);
        assert!((unwrap_lon(-178.0, 175.0) - 182.0).abs() < 1e-9);
        let mut r = BeamReconstructor::new();
        let mut t = 960.0;
        while t <= 1000.0 {
            r.observe(11, ALT, sat_at(179.5, 40.0, true, t), 0, t);
            t += 5.0;
        }
        let cells = r.project(1000.0, 120.0);
        assert_eq!(cells.len(), 48);
        for c in &cells {
            for w in c.poly.windows(2) {
                assert!((w[0].1 - w[1].1).abs() < 180.0, "beam {} jumps", c.beam);
            }
        }
    }
}
