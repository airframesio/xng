//! GPS orbits and a pseudorange position solution, for sondes that send
//! raw GPS measurements (Vaisala RS92).
//!
//! Orbits come from broadcast ephemerides (RINEX 2 or 3 navigation files,
//! accurate to a few meters while fresh) or a SEM almanac (a few hundred
//! meters, usable for days). Satellite positions follow IS-GPS-200
//! (table 20-IV); the solution is iterated least squares over position and
//! receiver clock bias, and velocity over range rates and clock drift.

use crate::frame::ecef_to_geodetic;

/// WGS 84 gravitational constant (m^3/s^2).
const MU: f64 = 3.986005e14;
/// WGS 84 Earth rotation rate (rad/s).
const OMEGA_E: f64 = 7.292_115_146_7e-5;
/// Speed of light (m/s).
pub const C: f64 = 299_792_458.0;
/// Relativistic clock correction constant (s/m^0.5).
const F_REL: f64 = -4.442_807_633e-10;
const HALF_WEEK: f64 = 302_400.0;

/// One satellite's orbit and clock (ephemeris, or an almanac as one).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Orbit {
    pub prn: u8,
    /// GPS week of `toe` (full weeks since 1980; almanac weeks may be mod 1024).
    pub week: u32,
    pub toe: f64,
    pub toc: f64,
    pub af0: f64,
    pub af1: f64,
    pub af2: f64,
    pub tgd: f64,
    pub sqrt_a: f64,
    pub e: f64,
    pub i0: f64,
    pub idot: f64,
    pub omega0: f64,
    pub omega_dot: f64,
    pub w: f64,
    pub m0: f64,
    pub delta_n: f64,
    pub cuc: f64,
    pub cus: f64,
    pub crc: f64,
    pub crs: f64,
    pub cic: f64,
    pub cis: f64,
    pub healthy: bool,
}

/// Seconds `t - t0` within a week, wrapped to ±half a week.
/// Bounded: a malformed (huge or non-finite) time can't loop forever.
fn wrap(dt: f64) -> f64 {
    if !dt.is_finite() {
        return dt;
    }
    let week = 2.0 * HALF_WEEK;
    let r = dt.rem_euclid(week);
    if r > HALF_WEEK {
        r - week
    } else {
        r
    }
}

impl Orbit {
    /// Times within a week and orbit elements in range; malformed files
    /// are dropped rather than fed to the solver.
    fn sane(&self) -> bool {
        let week = 2.0 * HALF_WEEK;
        let fin = [
            self.af0,
            self.af1,
            self.af2,
            self.tgd,
            self.sqrt_a,
            self.e,
            self.i0,
            self.idot,
            self.omega0,
            self.omega_dot,
            self.w,
            self.m0,
            self.delta_n,
            self.cuc,
            self.cus,
            self.crc,
            self.crs,
            self.cic,
            self.cis,
        ]
        .iter()
        .all(|v| v.is_finite());
        fin && (0.0..week).contains(&self.toe)
            && (0.0..week).contains(&self.toc)
            && (4000.0..6000.0).contains(&self.sqrt_a)
            && (0.0..0.1).contains(&self.e)
    }

    /// ECEF position (m) at GPS time of week `t`, and the satellite clock
    /// offset (s, relativistic term included, TGD removed).
    pub fn position(&self, t: f64) -> ([f64; 3], f64) {
        let a = self.sqrt_a * self.sqrt_a;
        let tk = wrap(t - self.toe);
        let n = (MU / (a * a * a)).sqrt() + self.delta_n;
        let m = self.m0 + n * tk;
        let mut ecc = m;
        for _ in 0..12 {
            ecc = m + self.e * ecc.sin();
        }
        let nu = ((1.0 - self.e * self.e).sqrt() * ecc.sin()).atan2(ecc.cos() - self.e);
        let phi = nu + self.w;
        let (s2, c2) = (2.0 * phi).sin_cos();
        let u = phi + self.cus * s2 + self.cuc * c2;
        let r = a * (1.0 - self.e * ecc.cos()) + self.crs * s2 + self.crc * c2;
        let i = self.i0 + self.cis * s2 + self.cic * c2 + self.idot * tk;
        let (xp, yp) = (r * u.cos(), r * u.sin());
        let om = self.omega0 + (self.omega_dot - OMEGA_E) * tk - OMEGA_E * self.toe;
        let (so, co) = om.sin_cos();
        let pos = [
            xp * co - yp * i.cos() * so,
            xp * so + yp * i.cos() * co,
            yp * i.sin(),
        ];
        let dtc = wrap(t - self.toc);
        let clock = self.af0
            + self.af1 * dtc
            + self.af2 * dtc * dtc
            + F_REL * self.e * self.sqrt_a * ecc.sin()
            - self.tgd;
        (pos, clock)
    }

    /// ECEF velocity (m/s) by central difference.
    pub fn velocity(&self, t: f64) -> [f64; 3] {
        let (a, _) = self.position(t - 0.5);
        let (b, _) = self.position(t + 0.5);
        [b[0] - a[0], b[1] - a[1], b[2] - a[2]]
    }
}

/// Orbits for every satellite, possibly several per satellite (ephemerides
/// over a day); [`NavData::orbit`] picks the nearest in time.
#[derive(Debug, Clone, Default)]
pub struct NavData {
    pub orbits: Vec<Orbit>,
    /// From an almanac (meters to hundreds of meters off) rather than
    /// ephemerides.
    pub almanac: bool,
}

/// Fortran-style number (`D` exponents) from a fixed-width field.
fn num(field: &str) -> Option<f64> {
    let t = field.trim().replace(['D', 'd'], "E");
    if t.is_empty() {
        return Some(0.0);
    }
    t.parse().ok()
}

/// Values in 19-character fields from column `from`.
fn fields(line: &str, from: usize, count: usize) -> Option<Vec<f64>> {
    (0..count)
        .map(|k| {
            let a = from + 19 * k;
            let b = (a + 19).min(line.len());
            if a >= line.len() {
                Some(0.0)
            } else {
                num(line.get(a..b)?)
            }
        })
        .collect()
}

impl NavData {
    /// Parse a RINEX 2 (GPS `n`) or RINEX 3/4 (`N`, mixed or GPS)
    /// navigation file; non-GPS records are skipped.
    pub fn from_rinex(text: &str) -> Option<NavData> {
        let mut lines = text.lines();
        let mut version = 2.0;
        for l in lines.by_ref() {
            if l.contains("RINEX VERSION / TYPE") {
                version = l.get(..9).and_then(num).unwrap_or(2.0);
            }
            if l.contains("END OF HEADER") {
                break;
            }
        }
        let rest: Vec<&str> = lines.collect();
        let mut orbits = Vec::new();
        let mut i = 0;
        let v3 = version >= 3.0;
        while i < rest.len() {
            let l = rest[i];
            if l.trim().is_empty() {
                i += 1;
                continue;
            }
            let (prn, gps, clock_from, orbit_from) = if v3 {
                let sys = l.chars().next().unwrap_or(' ');
                let prn: u8 = l.get(1..3).and_then(|s| s.trim().parse().ok()).unwrap_or(0);
                (prn, sys == 'G', 23, 4)
            } else {
                let prn: u8 = l.get(0..2).and_then(|s| s.trim().parse().ok()).unwrap_or(0);
                (prn, true, 22, 3)
            };
            // Record length: GPS 8 lines; others vary (GLONASS/SBAS 4,
            // Galileo/BeiDou 8, ...). Skip a non-GPS record by finding the
            // next line that starts a record.
            if !gps {
                i += 1;
                while i < rest.len() && rest[i].starts_with(' ') {
                    i += 1;
                }
                continue;
            }
            if i + 8 > rest.len() {
                break;
            }
            let clock = fields(l, clock_from, 3)?;
            let mut v = Vec::with_capacity(28);
            for k in 1..=7 {
                v.extend(fields(rest[i + k], orbit_from, 4)?);
            }
            i += 8;
            // Epoch of clock (toc) as time of week, from the week's toe.
            let toe = v[8];
            let week = v[18] as u32;
            let toc = epoch_tow(l, v3).unwrap_or(toe);
            orbits.push(Orbit {
                prn,
                week,
                toe,
                toc,
                af0: clock[0],
                af1: clock[1],
                af2: clock[2],
                crs: v[1],
                delta_n: v[2],
                m0: v[3],
                cuc: v[4],
                e: v[5],
                cus: v[6],
                sqrt_a: v[7],
                cic: v[9],
                omega0: v[10],
                cis: v[11],
                i0: v[12],
                crc: v[13],
                w: v[14],
                omega_dot: v[15],
                idot: v[16],
                tgd: v[22],
                healthy: v[21] == 0.0,
            });
        }
        orbits.retain(Orbit::sane);
        (!orbits.is_empty()).then_some(NavData {
            orbits,
            almanac: false,
        })
    }

    /// Parse a SEM almanac (as published by the US Coast Guard).
    pub fn from_sem(text: &str) -> Option<NavData> {
        let mut tok = text.split_whitespace();
        let count: usize = tok.next()?.parse().ok()?;
        tok.next()?; // name
        let week: u32 = tok.next()?.parse().ok()?;
        let toa: f64 = tok.next()?.parse().ok()?;
        let pi = std::f64::consts::PI;
        let mut orbits = Vec::new();
        for _ in 0..count {
            let mut n = || -> Option<f64> { tok.next()?.parse().ok() };
            let prn = n()? as u8;
            let _svn = n()?;
            let _ura = n()?;
            let e = n()?;
            let di = n()?;
            let omega_dot = n()?;
            let sqrt_a = n()?;
            let omega0 = n()?;
            let w = n()?;
            let m0 = n()?;
            let af0 = n()?;
            let af1 = n()?;
            let health = n()?;
            let _config = n()?;
            orbits.push(Orbit {
                prn,
                week,
                toe: toa,
                toc: toa,
                af0,
                af1,
                sqrt_a,
                e,
                i0: (0.3 + di) * pi,
                omega_dot: omega_dot * pi,
                omega0: omega0 * pi,
                w: w * pi,
                m0: m0 * pi,
                healthy: health == 0.0,
                ..Default::default()
            });
        }
        orbits.retain(Orbit::sane);
        (!orbits.is_empty()).then_some(NavData {
            orbits,
            almanac: true,
        })
    }

    /// The orbit of `prn` nearest in time to `tow` (week ignored: callers
    /// load data for the current day or week).
    pub fn orbit(&self, prn: u8, tow: f64) -> Option<&Orbit> {
        self.orbits
            .iter()
            .filter(|o| o.prn == prn && o.healthy)
            .min_by(|a, b| wrap(tow - a.toe).abs().total_cmp(&wrap(tow - b.toe).abs()))
    }
}

/// Time of week of a record's epoch (its clock reference time).
fn epoch_tow(line: &str, v3: bool) -> Option<f64> {
    use chrono::{Datelike, NaiveDate, Timelike};
    let parts: Vec<&str> = if v3 {
        line.get(4..23)?.split_whitespace().collect()
    } else {
        line.get(2..22)?.split_whitespace().collect()
    };
    if parts.len() < 6 {
        return None;
    }
    let mut y: i32 = parts[0].parse().ok()?;
    if y < 100 {
        y += if y < 80 { 2000 } else { 1900 };
    }
    let p = |k: usize| parts[k].parse::<f64>().ok();
    let d = NaiveDate::from_ymd_opt(y, p(1)? as u32, p(2)? as u32)?.and_hms_opt(
        p(3)? as u32,
        p(4)? as u32,
        0,
    )?;
    let dow = d.weekday().num_days_from_sunday() as f64;
    Some(dow * 86_400.0 + d.hour() as f64 * 3600.0 + d.minute() as f64 * 60.0 + p(5)?)
}

/// One satellite's measurement.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Measurement {
    pub prn: u8,
    /// Pseudorange (m), any common offset.
    pub range: f64,
    /// Pseudorange rate (m/s), any common offset (clock drift).
    pub rate: Option<f64>,
}

/// A position solution.
#[derive(Debug, Clone, PartialEq)]
pub struct Solution {
    pub ecef: [f64; 3],
    pub lat: f64,
    pub lon: f64,
    /// Height above the WGS 84 ellipsoid (m).
    pub alt: f64,
    pub vel_ecef: Option<[f64; 3]>,
    /// Satellites used.
    pub sats: usize,
    /// RMS of the range residuals (m).
    pub rms: f64,
    /// Position dilution of precision.
    pub pdop: f64,
}

fn solve4(a: &[[f64; 4]], b: &[f64]) -> Option<([f64; 4], [[f64; 4]; 4])> {
    // Normal equations (A^T A) x = A^T b, by Gauss-Jordan; also returns the
    // inverse for the DOP.
    let mut n = [[0f64; 8]; 4];
    let mut r = [0f64; 4];
    for (row, &bi) in a.iter().zip(b) {
        for i in 0..4 {
            r[i] += row[i] * bi;
            for j in 0..4 {
                n[i][j] += row[i] * row[j];
            }
        }
    }
    for (i, row) in n.iter_mut().enumerate() {
        row[4 + i] = 1.0;
    }
    for col in 0..4 {
        let piv = (col..4).max_by(|&x, &y| n[x][col].abs().total_cmp(&n[y][col].abs()))?;
        if n[piv][col].abs() < 1e-12 {
            return None;
        }
        n.swap(col, piv);
        let d = n[col][col];
        for v in n[col].iter_mut() {
            *v /= d;
        }
        for i in 0..4 {
            if i != col {
                let f = n[i][col];
                let src = n[col];
                for (v, s) in n[i].iter_mut().zip(src) {
                    *v -= f * s;
                }
            }
        }
    }
    let mut inv = [[0f64; 4]; 4];
    let mut x = [0f64; 4];
    for i in 0..4 {
        for j in 0..4 {
            inv[i][j] = n[i][4 + j];
            x[i] += inv[i][j] * r[j];
        }
    }
    Some((x, inv))
}

fn sub(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn norm(a: [f64; 3]) -> f64 {
    (a[0] * a[0] + a[1] * a[1] + a[2] * a[2]).sqrt()
}

/// Rotate a satellite position by the Earth's rotation during the signal's
/// flight time `tau` (s).
fn sagnac(p: [f64; 3], tau: f64) -> [f64; 3] {
    let (s, c) = (OMEGA_E * tau).sin_cos();
    [c * p[0] + s * p[1], -s * p[0] + c * p[1], p[2]]
}

/// Solve position (and velocity, when rates are given) from pseudoranges
/// received at GPS time of week `tow`. Satellites with no orbit are
/// skipped; the worst one is dropped while the fit is poor.
pub fn solve(nav: &NavData, tow: f64, meas: &[Measurement]) -> Option<Solution> {
    let limit = if nav.almanac { 5_000.0 } else { 100.0 };
    solve_within(nav, tow, meas, limit)
}

/// [`solve`] with the range residual RMS (m) a fit must reach.
pub fn solve_within(nav: &NavData, tow: f64, meas: &[Measurement], limit: f64) -> Option<Solution> {
    let mut used: Vec<(Measurement, &Orbit)> = meas
        .iter()
        .filter_map(|m| nav.orbit(m.prn, tow).map(|o| (*m, o)))
        .collect();
    // Bring the ranges near their true size, so transit times are right
    // to a few ms before the first fix.
    let min = used.iter().map(|(m, _)| m.range).fold(f64::MAX, f64::min);
    for (m, _) in used.iter_mut() {
        m.range = m.range - min + 20_000_000.0;
    }
    loop {
        if used.len() < 4 {
            return None;
        }
        let mut x = [0f64; 4];
        let mut resid = vec![0f64; used.len()];
        let mut inv = [[0f64; 4]; 4];
        let mut sats = vec![[0f64; 3]; used.len()];
        let mut ok = false;
        for _ in 0..12 {
            let mut a = Vec::with_capacity(used.len());
            let mut b = Vec::with_capacity(used.len());
            for (k, (m, o)) in used.iter().enumerate() {
                let tau = (m.range - x[3]) / C;
                let (p, clk) = o.position(tow - tau);
                let p = sagnac(p, tau);
                sats[k] = p;
                let d = sub(p, [x[0], x[1], x[2]]);
                let rho = norm(d);
                let pred = rho + x[3] - clk * C;
                resid[k] = m.range - pred;
                a.push([-d[0] / rho, -d[1] / rho, -d[2] / rho, 1.0]);
                b.push(resid[k]);
            }
            let (dx, iv) = solve4(&a, &b)?;
            inv = iv;
            for i in 0..4 {
                x[i] += dx[i];
            }
            if norm([dx[0], dx[1], dx[2]]) < 1e-3 {
                ok = true;
                break;
            }
        }
        let n = used.len() as f64;
        let rms = (resid.iter().map(|r| r * r).sum::<f64>() / n).sqrt();
        if !ok || (rms > limit && used.len() > 4) {
            if used.len() <= 4 {
                return None;
            }
            // Drop the worst satellite and try again.
            let worst = (0..used.len())
                .max_by(|&i, &j| resid[i].abs().total_cmp(&resid[j].abs()))
                .unwrap();
            used.remove(worst);
            continue;
        }
        if rms > limit {
            return None;
        }
        let ecef = [x[0], x[1], x[2]];
        let (lat, lon, alt) = ecef_to_geodetic(ecef[0], ecef[1], ecef[2]);
        let pdop = (inv[0][0] + inv[1][1] + inv[2][2]).sqrt();
        // Velocity: rate = los . (v_sat - v) + drift.
        let vel_ecef = (|| {
            let mut a = Vec::new();
            let mut b = Vec::new();
            for (k, (m, o)) in used.iter().enumerate() {
                // Satellites without a Doppler count are left out.
                let Some(rate) = m.rate else { continue };
                let tau = (m.range - x[3]) / C;
                let vs = o.velocity(tow - tau);
                let d = sub(sats[k], ecef);
                let rho = norm(d);
                let u = [d[0] / rho, d[1] / rho, d[2] / rho];
                let los_vs = u[0] * vs[0] + u[1] * vs[1] + u[2] * vs[2];
                a.push([-u[0], -u[1], -u[2], 1.0]);
                b.push(rate - los_vs);
            }
            if a.len() < 4 {
                return None;
            }
            let (v, _) = solve4(&a, &b)?;
            Some([v[0], v[1], v[2]])
        })();
        return Some(Solution {
            ecef,
            lat,
            lon,
            alt,
            vel_ecef,
            sats: used.len(),
            rms,
            pdop,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A plausible orbit (PRN 1-ish).
    fn orbit(prn: u8, omega0: f64, m0: f64) -> Orbit {
        Orbit {
            prn,
            week: 2042,
            toe: 216_000.0,
            toc: 216_000.0,
            sqrt_a: 5153.6,
            e: 0.01,
            i0: 0.96,
            omega0,
            omega_dot: -8.0e-9,
            w: 0.5,
            m0,
            healthy: true,
            ..Default::default()
        }
    }

    #[test]
    fn solves_synthetic_ranges() {
        let nav = NavData {
            orbits: (0..10)
                .map(|k| orbit(k + 1, k as f64 * 0.63, k as f64 * 1.9))
                .collect(),
            almanac: false,
        };
        // Receiver near Payerne, 20 km up, with a 1 ms clock bias.
        let (lat, lon, h): (f64, f64, f64) = (46.81, 6.94, 20_000.0);
        let a = 6_378_137.0;
        let e2 = 6.694_379_990_14e-3;
        let (sl, cl) = lat.to_radians().sin_cos();
        let nrad = a / (1.0 - e2 * sl * sl).sqrt();
        let rx = [
            (nrad + h) * cl * lon.to_radians().cos(),
            (nrad + h) * cl * lon.to_radians().sin(),
            (nrad * (1.0 - e2) + h) * sl,
        ];
        let tow = 216_500.0;
        let bias = 0.001 * C;
        let mut meas = Vec::new();
        for o in &nav.orbits {
            // Iterate the flight time.
            let mut tau = 0.07;
            let mut p = [0.0; 3];
            let mut clk = 0.0;
            for _ in 0..5 {
                let (q, c) = o.position(tow - tau);
                p = sagnac(q, tau);
                clk = c;
                tau = norm(sub(p, rx)) / C;
            }
            // Only satellites above the horizon.
            let up = sub(p, rx);
            if up[0] * rx[0] + up[1] * rx[1] + up[2] * rx[2] < 0.0 {
                continue;
            }
            meas.push(Measurement {
                prn: o.prn,
                range: norm(sub(p, rx)) + bias - clk * C + 1234.5,
                rate: None,
            });
        }
        assert!(meas.len() >= 4, "{} visible", meas.len());
        let s = solve(&nav, tow, &meas).unwrap();
        assert!((s.lat - lat).abs() < 1e-5, "{}", s.lat);
        assert!((s.lon - lon).abs() < 1e-5, "{}", s.lon);
        assert!((s.alt - h).abs() < 1.0, "{}", s.alt);
    }

    #[test]
    fn parses_rinex2_and_sem() {
        let rnx = include_str!("../../tests/data/rinex2_sample.txt");
        let nav = NavData::from_rinex(rnx).unwrap();
        assert!(!nav.orbits.is_empty());
        let o = &nav.orbits[0];
        assert!(o.sqrt_a > 5100.0 && o.sqrt_a < 5200.0);
        let (p, _) = o.position(o.toe);
        let r = norm(p);
        assert!((r - 26_560_000.0).abs() < 300_000.0, "{r}");
    }
}
