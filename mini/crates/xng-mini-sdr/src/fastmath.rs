//! Single-precision sine, cosine and arctangent for small chips.
//!
//! The C library's are correct to the last bit and pay for it: past 200
//! radians, where a free-running phase soon is, it works out the remainder in
//! multi-word arithmetic. Up to half of a decoder's time went there. These are
//! good to about 3e-7, far below the noise in 8-bit samples.
//!
//! A board links them in place of the C ones with `-Wl,--wrap=sinf` and so on.

use core::f32::consts::{FRAC_2_PI, FRAC_PI_2, PI};

/// Beyond this a single-precision phase has too few bits left for the quick
/// way.
const FAR: f32 = 50_000.0;

/// `a + b * c` in one rounding. The chip has the instruction; elsewhere this is
/// a slow library call, which only tests make.
#[inline(always)]
fn fma(a: f32, b: f32, c: f32) -> f32 {
    b.mul_add(c, a)
}

/// The quarter turn `x` is in, and what is left, within an eighth of a turn.
#[inline(always)]
fn reduce(x: f32) -> (i32, f32) {
    // Conversion to integer rounds to nearest after the half is added.
    let k = (x * FRAC_2_PI + if x < 0.0 { -0.5 } else { 0.5 }) as i32;
    let n = k as f32;
    // A quarter turn in three parts, so the difference keeps its bits.
    #[allow(clippy::excessive_precision)]
    let r = fma(fma(fma(x, n, -1.570_796_37), n, 4.371_139_00e-8), n, 1.715_124_5e-15);
    (k, r)
}

#[inline(always)]
fn sin_near(r: f32) -> f32 {
    let z = r * r;
    fma(r, r * z, fma(-1.666_665_5e-1, z, fma(8.332_161e-3, z, -1.951_529_6e-4)))
}

#[inline(always)]
fn cos_near(r: f32) -> f32 {
    let z = r * r;
    fma(fma(1.0, z, -0.5), z * z, fma(4.166_664_6e-2, z, fma(-1.388_731_6e-3, z, 2.443_315_7e-5)))
}

/// None when `x` is too large, infinite or not a number.
#[inline(always)]
pub fn sin(x: f32) -> Option<f32> {
    if !(x.abs() < FAR) {
        return None;
    }
    let (k, r) = reduce(x);
    let v = if k & 1 == 0 { sin_near(r) } else { cos_near(r) };
    Some(if k & 2 == 0 { v } else { -v })
}

/// None when `x` is too large, infinite or not a number.
#[inline(always)]
pub fn cos(x: f32) -> Option<f32> {
    if !(x.abs() < FAR) {
        return None;
    }
    let (k, r) = reduce(x);
    let v = if k & 1 == 0 { cos_near(r) } else { sin_near(r) };
    Some(if (k + 1) & 2 == 0 { v } else { -v })
}

/// None for infinities and for what is not a number.
#[inline(always)]
pub fn atan2(y: f32, x: f32) -> Option<f32> {
    let (ax, ay) = (x.abs(), y.abs());
    let (lo, hi) = if ay > ax { (ax, ay) } else { (ay, ax) };
    if !(hi < f32::INFINITY) || !(lo < f32::INFINITY) {
        return None;
    }
    // A signed zero still tells left from right.
    let q = if hi == 0.0 { 0.0 } else { lo / hi };
    let z = q * q;
    let p = ATAN.iter().rev().fold(0.0, |s, &c| fma(c, z, s));
    let mut a = fma(q, q * z, p);
    if ay > ax {
        a = FRAC_PI_2 - a;
    }
    if x.is_sign_negative() {
        a = PI - a;
    }
    Some(a.copysign(y))
}

/// `(atan(q) / q - 1) / q^2` for q in 0..1, as a polynomial in `q^2`.
const ATAN: [f32; 8] = [-3.333_332_5e-1, 1.999_881e-1, -1.425_903_7e-1, 1.087_740_7e-1, -8.042_294e-2, 4.938_491_8e-2, -2.036_445_8e-2, 3.962_156e-3];

#[cfg(target_os = "espidf")]
mod export {
    unsafe extern "C" {
        fn __real_sinf(x: f32) -> f32;
        fn __real_cosf(x: f32) -> f32;
        fn __real_atan2f(y: f32, x: f32) -> f32;
    }
    #[unsafe(no_mangle)]
    extern "C" fn __wrap_sinf(x: f32) -> f32 {
        super::sin(x).unwrap_or_else(|| unsafe { __real_sinf(x) })
    }
    #[unsafe(no_mangle)]
    extern "C" fn __wrap_cosf(x: f32) -> f32 {
        super::cos(x).unwrap_or_else(|| unsafe { __real_cosf(x) })
    }
    #[unsafe(no_mangle)]
    extern "C" fn __wrap_atan2f(y: f32, x: f32) -> f32 {
        super::atan2(y, x).unwrap_or_else(|| unsafe { __real_atan2f(y, x) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sine_and_cosine_are_close_over_the_whole_range() {
        let mut worst = 0f64;
        for i in -2_000_000..=2_000_000i32 {
            for x in [i as f32 * 0.0248, i as f32 * 1.1e-5] {
                worst = worst.max((sin(x).unwrap() as f64 - (x as f64).sin()).abs());
                worst = worst.max((cos(x).unwrap() as f64 - (x as f64).cos()).abs());
            }
        }
        assert!(worst < 3e-7, "{worst:e}");
        assert!(sin(1e6).is_none() && cos(f32::NAN).is_none() && sin(f32::INFINITY).is_none());
    }

    #[test]
    fn arctangent_is_close_in_every_direction() {
        let mut worst = 0f64;
        for i in 0..2_000_000 {
            let a = (i as f64 / 1e6 - 1.0) * std::f64::consts::PI;
            let (y, x) = ((a.sin() * 3.7) as f32, (a.cos() * 3.7) as f32);
            worst = worst.max((atan2(y, x).unwrap() as f64 - (y as f64).atan2(x as f64)).abs());
        }
        assert!(worst < 5e-7, "{worst:e}");
        for (y, x) in [(0.0, 0.0), (-0.0, 0.0), (0.0, -0.0), (-0.0, -0.0), (0.0, -1.0), (-1.0, 0.0), (1e-30, 1e30)] {
            assert!((atan2(y, x).unwrap() - f32::atan2(y, x)).abs() < 1e-6, "{y} {x}");
        }
        assert!(atan2(f32::NAN, 1.0).is_none() && atan2(1.0, f32::INFINITY).is_none());
    }
}
