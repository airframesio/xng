//! RS92 raw GPS to a position, on a real frame.
//!
//! The frame is the worked example in rs1729/RS `rs92/rs92.txt` (serial
//! K4953934, GPS time Saturday 12:12:51). Its date is not given; the only
//! Saturday near the almanac below where all ten satellites fit is
//! 2015-10-03, two weeks before the almanac's reference time, and the fit
//! puts the sonde at 24 km south of Ireland (Valentia flies RS92s). The
//! almanac (USCG SEM, GPS week 843 mod 1024, toa 61440, the ten satellites
//! the frame uses) is moved back two weeks along each orbit here, so the
//! position is only good to a few kilometers.

use xng_mode_sonde::rs92::{self, gps};

const FRAME: &str = "2a2a2a2a2a106510e81820204b34393533393334006100083d3d07b342bb3e9809d3bc3f754c963bebfb690cca2b0fd9670f00670f8c0f11a458111e8810da410d30430ddc84673db01c852167ab07298b3cb05a536e0fffcf4faf7f4f3fff8fcfffffffff7fe5918aef20e8110175879900d0e0e900061f8c048aa393009edea1fe2557dc0019549f04b5160d00ae998b00e12a4200370b8608cacc1900b3e08905bd60040126da9303e1d4b4006d04a00573469700d6a98b00699f120195828f046ed7680503030000000000000000b27dff0202000200f0be2a40a7cd69b9ed0668ec12182e8560ea6dd0733612a1";

#[test]
fn example_frame_position() {
    let f: Vec<u8> = (0..FRAME.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&FRAME[i..i + 2], 16).unwrap())
        .collect();
    let mut nav = gps::NavData::from_sem(include_str!("data/sem_week0843_rs92.txt")).unwrap();
    let shift = -2.0 * 604_800.0;
    for o in nav.orbits.iter_mut() {
        let a = o.sqrt_a * o.sqrt_a;
        o.m0 += (3.986005e14 / (a * a * a)).sqrt() * shift;
        o.omega0 += o.omega_dot * shift;
    }
    let g = rs92::gps_raw(&f[0x48..0x48 + 122]).unwrap();
    assert_eq!(g.meas.len(), 11);
    let s = gps::solve(&nav, g.tow_ms as f64 / 1000.0, &g.meas).unwrap();
    assert_eq!(s.sats, 10, "PRN 10 has no almanac");
    assert!(s.rms < 3_000.0, "{}", s.rms);
    assert!((s.lat - 51.64).abs() < 0.1, "{}", s.lat);
    assert!((s.lon + 6.71).abs() < 0.1, "{}", s.lon);
    assert!((s.alt - 24_000.0).abs() < 4_000.0, "{}", s.alt);
    let v = s.vel_ecef.unwrap();
    let speed = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    assert!(speed < 60.0, "{speed}");
}

#[test]
fn doppler_is_signed_24_bit() {
    let f: Vec<u8> = (0..FRAME.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&FRAME[i..i + 2], 16).unwrap())
        .collect();
    let mut g = f[0x48..0x48 + 122].to_vec();
    let before = rs92::gps_raw(&g).unwrap();
    let prn = before.meas[0].prn;
    // Find that satellite's slot and set its Doppler to -1.
    let slot = (0..12)
        .find(|&i| {
            let mut h = g.clone();
            h[0x1A + 8 * i + 4..0x1A + 8 * i + 7].copy_from_slice(&[0xFF, 0xFF, 0xFF]);
            rs92::gps_raw(&h).unwrap().meas[0].rate != before.meas[0].rate
        })
        .unwrap();
    g[0x1A + 8 * slot + 4..0x1A + 8 * slot + 7].copy_from_slice(&[0xFF, 0xFF, 0xFF]);
    let after = rs92::gps_raw(&g).unwrap();
    assert_eq!(after.meas[0].prn, prn);
    let rate = after.meas[0].rate.unwrap();
    assert!(rate > 0.0 && rate < 1.0, "{rate}");
}
