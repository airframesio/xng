//! M10 / M20 temperature, humidity and pressure.
//!
//! Main temperature (both): a Shibaura PB5-41E bead thermistor read by a
//! 12-bit ADC through one of three voltage dividers (series 12.1k, 36.5k,
//! 475k; parallel none, 330k, 2M). R comes from the divider, T from a
//! Steinhart-Hart fit of the thermistor's published R/T table (fitted here,
//! within 0.006 C from -50 to 40 C).
//!
//! M10 humidity: a U.P.S.I. capacitive sensor in a 555 oscillator; the frame
//! carries the count for 1000 edges and the count of the 55 % reference.
//! The sensor's transfer function is C/C55 = 0.8955 + 0.002 RH at 20 C. The
//! reading is at the humidity sensor's own temperature (an SMD NTC, R25 2.2k,
//! B 3650, under 22.1k), so it is moved to the air temperature through the
//! saturation vapor pressure ratio.
//!
//! M20 humidity, sensor temperature and pressure: formulas from DF9DQ's
//! ra-firmware (`src/modem/m20payload.c`, BSD-3-Clause), rewritten here;
//! pressure (LPS22HB) in 1/16 hPa, with a low byte at 0x16 on firmware 7+.
//! Frame offsets are those of xng's frame (byte 0 = length), one more than
//! ra-firmware's packet offsets.

/// Steinhart-Hart coefficients for the main thermistor (1/T = sum c_i ln(R)^i).
const MAIN_SH: [f64; 4] = [
    1.071_705_04e-3,
    2.417_235_14e-4,
    2.223_896_36e-6,
    6.670_476_61e-8,
];
const SERIES: [f64; 3] = [12.1e3, 36.5e3, 475.0e3];
const PARALLEL: [f64; 3] = [f64::INFINITY, 330.0e3, 2.0e6];

fn le16(b: &[u8]) -> u16 {
    u16::from_le_bytes([b[0], b[1]])
}

fn le24(b: &[u8]) -> u32 {
    u32::from_le_bytes([b[0], b[1], b[2], 0])
}

/// Main sensor temperature from its ADC reading and divider range.
pub fn main_temperature(adc: u16, range: u8) -> Option<f64> {
    let r = range as usize;
    if r >= 3 || adc == 0 || adc >= 4095 {
        return None;
    }
    let x = (4095.0 - adc as f64) / adc as f64;
    let ohms = SERIES[r] / (x - SERIES[r] / PARALLEL[r]);
    if ohms.is_nan() || ohms <= 0.0 {
        return None;
    }
    let l = ohms.ln();
    let inv = MAIN_SH[0] + MAIN_SH[1] * l + MAIN_SH[2] * l * l + MAIN_SH[3] * l * l * l;
    let t = 1.0 / inv - 273.15;
    (-120.0..=60.0).contains(&t).then_some(t)
}

/// Saturation vapor pressure over water (Magnus form), hPa.
fn es(t: f64) -> f64 {
    6.1094 * (17.625 * t / (t + 243.04)).exp()
}

/// Beta-model NTC under a series resistor to Vcc (12-bit ADC).
fn ntc_beta(adc: u16, series: f64, r25: f64, beta: f64) -> Option<f64> {
    if adc == 0 || adc >= 4095 {
        return None;
    }
    let x = (4095.0 - adc as f64) / adc as f64;
    let r = series / x;
    let t = 1.0 / (1.0 / 298.15 + (r / r25).ln() / beta) - 273.15;
    (-120.0..=80.0).contains(&t).then_some(t)
}

/// What an M10 / M20 frame says about the air.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Ptu {
    pub temp_c: Option<f64>,
    pub humidity_pct: Option<f64>,
    pub pressure_hpa: Option<f64>,
    /// Temperature of the humidity sensor.
    pub humidity_sensor_temp_c: Option<f64>,
    /// Humidity at the sensor's own temperature, before the move to air.
    pub raw_humidity_pct: Option<f64>,
    pub battery_v: Option<f64>,
}

/// M10 (Trimble or GTop) frame, length byte first.
pub fn m10(f: &[u8]) -> Ptu {
    if f.len() < 0x5B {
        return Ptu::default();
    }
    let adc = le16(&f[0x3F..]).wrapping_sub(0xA000);
    let temp = main_temperature(adc, f[0x3E]);
    let sensor_t = ntc_beta(le16(&f[0x59..]), 22.1e3, 2.2e3, 3650.0);
    let c55 = le24(&f[0x32..]) as f64;
    let crh = le24(&f[0x35..]) as f64;
    let raw = (c55 > 0.0 && crh > 0.0).then(|| (crh / c55 - 0.8955) / 0.002);
    let humidity = match (raw, temp, sensor_t) {
        // Without both temperatures only raw_humidity_pct is known.
        (Some(rh), Some(t), Some(ts)) => Some(rh * es(ts) / es(t)),
        _ => None,
    }
    .filter(|rh| (-20.0..=120.0).contains(rh))
    .map(|rh| rh.clamp(0.0, 100.0));
    let bat = le16(&f[0x45..]) as f64 * 2.5 / 1023.0 * 2.709;
    Ptu {
        temp_c: temp,
        humidity_pct: humidity,
        pressure_hpa: None,
        humidity_sensor_temp_c: sensor_t,
        raw_humidity_pct: raw,
        battery_v: (bat > 0.5).then_some(bat),
    }
}

/// M20 frame, length byte first.
pub fn m20(f: &[u8]) -> Ptu {
    if f.len() < 0x31 {
        return Ptu::default();
    }
    let raw_t = le16(&f[0x04..]);
    let temp = main_temperature(raw_t & 0x0FFF, ((raw_t >> 12) & 3) as u8);
    // Humidity sensor NTC under 22.1k (ra-firmware coefficients).
    let tu = {
        let y = le16(&f[0x06..]) as f64;
        (y > 0.0 && y < 4095.0)
            .then(|| {
                let l = (22_100.0 * y / (4095.0 - y)).ln();
                1.0 / (8.454_309_6e-8 * l * l * l + 2.411_57e-4 * l + 1.459_224_3e-3) - 273.15
            })
            .filter(|t| (-120.0..=80.0).contains(t))
    };
    let hum = le16(&f[0x02..]) as f64;
    let cal = 6.4e8 / (le16(&f[0x2F..]) as f64 + 80_000.0);
    let humidity = tu.and_then(|tu| {
        if !(hum > 0.0 && hum < 48_000.0) {
            return None;
        }
        let x = 4.16e9 / ((hum + 80_000.0) * cal * (1.0 - 5.8e-4 * (tu - 25.0)));
        let rh = 10.087 * x * x * x - 211.62 * x * x + 1388.2 * x - 2797.0;
        (-20.0..=120.0).contains(&rh).then(|| rh.clamp(0.0, 100.0))
    });
    let fw = f.get(0x43).copied().filter(|&v| v <= 0x20).unwrap_or(0);
    let p_low = if fw >= 7 { f[0x16] as u32 } else { 0 };
    let p = ((le16(&f[0x24..]) as u32) << 8 | p_low) as f64 / 4096.0;
    let pressure = (p > 0.0 && p < 1200.0).then_some(p);
    let bat = f[0x26] as f64 * 3.3 / 255.0;
    Ptu {
        temp_c: temp,
        humidity_pct: humidity,
        pressure_hpa: pressure,
        humidity_sensor_temp_c: tu,
        raw_humidity_pct: None,
        battery_v: (bat > 0.5).then_some(bat),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thermistor_fit_matches_the_datasheet_table() {
        // (T, R) points from the PB5-41E table.
        for (t, r) in [
            (-50.0, 204.0e3),
            (0.0, 15.0e3),
            (25.0, 5.37e3),
            (40.0, 3.1e3),
        ] {
            // Range 0 has no parallel resistor: R = 12.1k / x, x = 4095/adc - 1.
            let adc: f64 = 4095.0 / (12.1e3 / r + 1.0);
            let got = main_temperature(adc.round() as u16, 0).unwrap();
            assert!((got - t).abs() < 0.6, "{t}: {got}");
        }
    }
}
