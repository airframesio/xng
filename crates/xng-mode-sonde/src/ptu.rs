//! RS41 sensor physics: raw PTU counts plus the calibration table to
//! temperature, relative humidity and pressure, and the derived values
//! built on them (dew point, frost point, pressure from altitude).
//!
//! Each PTU channel reports three 24-bit counts: the sensor, then the low
//! and high reference. `(sensor - low) / (high - low)` places the sensor
//! between two known references (resistors for temperature, capacitors for
//! humidity), which the calibration coefficients then turn into physical
//! units. The method follows ra-firmware `src/rs41/rs41metrology.c`
//! (BSD-3-Clause, (c) einergehtnochrein), re-written here; see
//! PROVENANCE.md.

use crate::calib::{
    CalibrationTable, HumidityCoefficients, PressureCoefficients, TempCoefficients,
};

/// One PTU channel: sensor, low reference and high reference counts.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Channel {
    pub sensor: u32,
    pub low: u32,
    pub high: u32,
}

impl Channel {
    pub fn from_raw(raw: &[u32; 12], channel: usize) -> Self {
        Channel {
            sensor: raw[3 * channel],
            low: raw[3 * channel + 1],
            high: raw[3 * channel + 2],
        }
    }

    /// Position of the sensor between the references (0 = low, 1 = high),
    /// or `None` when the references are equal (no sensor fitted).
    pub fn ratio(&self) -> Option<f64> {
        let span = self.high as f64 - self.low as f64;
        (span != 0.0).then(|| (self.sensor as f64 - self.low as f64) / span)
    }
}

/// Channel order in the PTU sub-block.
pub const CH_TEMPERATURE: usize = 0;
pub const CH_HUMIDITY: usize = 1;
pub const CH_HUMIDITY_TEMPERATURE: usize = 2;
pub const CH_PRESSURE: usize = 3;

fn poly(c: &[f32], x: f64) -> f64 {
    c.iter().rev().fold(0.0, |acc, &k| acc * x + k as f64)
}

/// Uncorrected sensor temperature, degrees C.
fn raw_temperature(ch: Channel, c: &TempCoefficients) -> Option<f64> {
    let r = ch.ratio()?;
    let ohm = c.ref_ohm[0] as f64 + (c.ref_ohm[1] as f64 - c.ref_ohm[0] as f64) * r;
    let x = ohm * c.scale as f64;
    let t = poly(&c.taylor, x);
    t.is_finite().then_some(t)
}

/// Temperature with the correction polynomial applied.
fn corrected(t: f64, c: &TempCoefficients) -> f64 {
    t + poly(&c.poly, t)
}

/// Air temperature from the main sensor, degrees C.
pub fn air_temperature(ch: Channel, c: &TempCoefficients) -> Option<f64> {
    let t = corrected(raw_temperature(ch, c)?, c);
    (-120.0..=70.0).contains(&t).then_some(t)
}

/// Temperature of the humidity element (uncorrected, as the humidity
/// conversion uses it), degrees C.
pub fn humidity_sensor_temperature(ch: Channel, c: &TempCoefficients) -> Option<f64> {
    let t = raw_temperature(ch, c)?;
    (-120.0..=90.0).contains(&t).then_some(t)
}

/// Saturation vapor pressure over water, hPa (Hyland and Wexler, with the
/// temperature pre-correction the RS41 conversion uses).
pub fn saturation_vapor_pressure(t_c: f64) -> f64 {
    let t = t_c + 273.15;
    let t = -0.493_135_8 + (1.0 + 4.609_429_6e-3) * t - 1.374_645_4e-5 * t * t
        + 1.274_321_4e-8 * t * t * t;
    let ln_p = -5800.2206 / t + 1.391_499_3 + 6.545_967_3 * t.ln() - 4.864_023_9e-2 * t
        + 4.176_476_8e-5 * t * t
        - 1.445_209_3e-8 * t * t * t;
    ln_p.exp() / 100.0
}

/// Relative humidity over water, percent, at the air temperature.
///
/// `pressure_hpa` corrects the capacitance for low pressure; without a
/// pressure sensor pass the pressure estimated from altitude. With none at
/// all, 30 hPa is assumed (the correction is small).
pub fn relative_humidity(
    ch: Channel,
    c: &HumidityCoefficients,
    t_sensor_c: f64,
    tu: &TempCoefficients,
    t_air_c: f64,
    pressure_hpa: Option<f64>,
) -> Option<f64> {
    let r = ch.ratio()?;
    // Temperature for the humidity polynomial, normalized.
    let t_rh = corrected(t_sensor_c, tu);
    let tp = (t_rh - 20.0) / 180.0;

    let cap = c.ref_pf[0] as f64 + (c.ref_pf[1] as f64 - c.ref_pf[0] as f64) * r;
    let mut cp = (cap / c.calib[0] as f64 - 1.0) * c.calib[1] as f64;

    // Pressure correction.
    let p = pressure_hpa.filter(|p| *p > 0.0).unwrap_or(30.0) / 1000.0;
    let mut sum = 0.0;
    let mut cp_pow = 1.0;
    for i in 0..3 {
        let bt = poly(&c.matrix_bt[4 * i..4 * i + 4], tp);
        let x = c.vector_bp[i] as f64;
        sum += bt * (x * p / (1.0 + x * p) - x * cp_pow / (1.0 + x));
        cp_pow *= cp;
    }
    cp -= sum;

    // Capacitance and temperature to humidity at the sensor temperature.
    let mut rh = 0.0;
    let mut cp_pow = 1.0;
    for row in &c.matrix {
        rh += cp_pow * poly(row, tp);
        cp_pow *= cp;
    }

    // The element runs a little warmer than the air: move the humidity to
    // the air temperature.
    let rh = rh * saturation_vapor_pressure(t_sensor_c) / saturation_vapor_pressure(t_air_c);
    rh.is_finite().then(|| rh.clamp(0.0, 100.0))
}

/// Pressure from the RS41-SGP sensor, hPa. `sensor_temp_c` is the pressure
/// module temperature carried in the PTU sub-block.
pub fn sensor_pressure(ch: Channel, c: &PressureCoefficients, sensor_temp_c: f64) -> Option<f64> {
    let r = ch.ratio()?;
    if ch.sensor == 0 || r == 0.0 {
        return None;
    }
    let m = &c.matrix;
    let t = sensor_temp_c;
    let w = [
        poly(&[m[0], m[7], m[11], m[15]], t),
        poly(&[m[1], m[8], m[12], m[16]], t),
        poly(&[m[2], m[9], m[13], m[17]], t),
        poly(&[m[3], m[10], m[14]], t),
        m[4] as f64,
        m[5] as f64,
    ];
    let x = m[6] as f64 / r;
    let mut p = 0.0;
    for &k in w.iter().rev() {
        p = p * x + k;
    }
    (p.is_finite() && (0.001..=1200.0).contains(&p)).then_some(p)
}

/// Pressure at a geometric altitude in the ICAO standard atmosphere, hPa.
/// Used for the humidity correction (and reported as computed pressure)
/// on sondes without a pressure sensor.
pub fn standard_pressure(alt_m: f64) -> Option<f64> {
    if !(-500.0..=80_000.0).contains(&alt_m) {
        return None;
    }
    // Geometric to geopotential height.
    const R_EARTH: f64 = 6_356_766.0;
    let h = R_EARTH * alt_m / (R_EARTH + alt_m);
    const G0: f64 = 9.806_65;
    const R: f64 = 287.052_87;
    // (base geopotential m, base temperature K, lapse K/m, base pressure Pa)
    const LAYERS: [(f64, f64, f64, f64); 7] = [
        (0.0, 288.15, -0.0065, 101_325.0),
        (11_000.0, 216.65, 0.0, 22_632.06),
        (20_000.0, 216.65, 0.001, 5_474.889),
        (32_000.0, 228.65, 0.0028, 868.0187),
        (47_000.0, 270.65, 0.0, 110.9063),
        (51_000.0, 270.65, -0.0028, 66.938_87),
        (71_000.0, 214.65, -0.002, 3.956_42),
    ];
    let &(hb, tb, lapse, pb) = LAYERS.iter().rev().find(|l| h >= l.0).unwrap_or(&LAYERS[0]);
    let p = if lapse == 0.0 {
        pb * (-G0 * (h - hb) / (R * tb)).exp()
    } else {
        pb * (tb / (tb + lapse * (h - hb))).powf(G0 / (R * lapse))
    };
    Some(p / 100.0)
}

/// Dew point over water, degrees C (Magnus form, Alduchov and Eskridge
/// coefficients).
pub fn dew_point(t_c: f64, rh_pct: f64) -> Option<f64> {
    if rh_pct <= 0.0 {
        return None;
    }
    let g = (rh_pct / 100.0).ln() + 17.625 * t_c / (243.04 + t_c);
    let d = 243.04 * g / (17.625 - g);
    d.is_finite().then_some(d)
}

/// Frost point (over ice), degrees C, for air below freezing.
pub fn frost_point(t_c: f64, rh_pct: f64) -> Option<f64> {
    if rh_pct <= 0.0 || t_c > 0.0 {
        return None;
    }
    // Vapor pressure from humidity over water, then invert the Magnus
    // formula over ice (22.587, 273.86).
    let e = rh_pct / 100.0 * 6.1094 * (17.625 * t_c / (t_c + 243.04)).exp();
    let g = (e / 6.1121).ln();
    let f = 273.86 * g / (22.587 - g);
    f.is_finite().then_some(f)
}

/// Everything calibrated from one PTU sub-block.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Weather {
    pub temp_c: Option<f64>,
    pub humidity_sensor_temp_c: Option<f64>,
    pub humidity_pct: Option<f64>,
    /// Measured pressure (RS41-SGP).
    pub pressure_sensor_hpa: Option<f64>,
    /// Pressure module temperature (RS41-SGP).
    pub pressure_sensor_temp_c: Option<f64>,
}

/// Calibrate one PTU reading. `alt_m` (GPS altitude) supplies the
/// pressure estimate for the humidity correction when the sonde has no
/// pressure sensor.
pub fn calibrate(
    raw: &[u32; 12],
    p_aux: i16,
    table: &CalibrationTable,
    alt_m: Option<f64>,
) -> Weather {
    let mut w = Weather::default();
    let t_coef = table.temperature();
    let tu_coef = table.humidity_temperature();
    w.temp_c = t_coef.and_then(|c| air_temperature(Channel::from_raw(raw, CH_TEMPERATURE), &c));
    w.humidity_sensor_temp_c = tu_coef.and_then(|c| {
        humidity_sensor_temperature(Channel::from_raw(raw, CH_HUMIDITY_TEMPERATURE), &c)
    });
    if let Some(pc) = table.pressure() {
        let st = p_aux as f64 / 100.0;
        w.pressure_sensor_temp_c = Some(st);
        w.pressure_sensor_hpa = sensor_pressure(Channel::from_raw(raw, CH_PRESSURE), &pc, st);
    }
    if let (Some(hc), Some(tu), Some(ts), Some(ta)) = (
        table.humidity(),
        tu_coef,
        w.humidity_sensor_temp_c,
        w.temp_c,
    ) {
        let p = w
            .pressure_sensor_hpa
            .or_else(|| alt_m.and_then(standard_pressure));
        w.humidity_pct =
            relative_humidity(Channel::from_raw(raw, CH_HUMIDITY), &hc, ts, &tu, ta, p);
    }
    w
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f64, b: f64, eps: f64) {
        assert!((a - b).abs() <= eps, "{a} not within {eps} of {b}");
    }

    #[test]
    fn standard_atmosphere_table_values() {
        // ICAO standard atmosphere (geometric altitude).
        close(standard_pressure(0.0).unwrap(), 1013.25, 0.01);
        close(standard_pressure(5_000.0).unwrap(), 540.48, 0.1);
        close(standard_pressure(11_000.0).unwrap(), 227.0, 0.2);
        close(standard_pressure(20_000.0).unwrap(), 55.29, 0.1);
        close(standard_pressure(30_000.0).unwrap(), 11.97, 0.05);
    }

    #[test]
    fn saturation_vapor_pressure_reference_points() {
        // About 6.11 hPa at 0 C and 23.4 hPa at 20 C over water.
        close(saturation_vapor_pressure(0.0), 6.11, 0.02);
        close(saturation_vapor_pressure(20.0), 23.39, 0.1);
        close(saturation_vapor_pressure(-40.0), 0.189, 0.005);
    }

    #[test]
    fn dew_and_frost_point() {
        close(dew_point(20.0, 50.0).unwrap(), 9.3, 0.1);
        close(dew_point(25.0, 100.0).unwrap(), 25.0, 1e-9);
        // Frost point sits above the dew point below freezing.
        let d = dew_point(-20.0, 80.0).unwrap();
        let f = frost_point(-20.0, 80.0).unwrap();
        assert!(f > d, "frost {f} dew {d}");
        assert!(frost_point(5.0, 50.0).is_none());
    }

    #[test]
    fn channel_ratio() {
        let c = Channel {
            sensor: 150,
            low: 100,
            high: 200,
        };
        close(c.ratio().unwrap(), 0.5, 1e-12);
        assert!(Channel {
            sensor: 1,
            low: 5,
            high: 5
        }
        .ratio()
        .is_none());
    }
}
