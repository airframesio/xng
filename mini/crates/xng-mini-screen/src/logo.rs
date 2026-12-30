//! The Airwaves OS logo and name, drawn by `logo/make.py`.

use xng_display::{Canvas, Rgb};

/// Side of the logo, which is stored as RGB565, high byte first.
const SIDE: i32 = 148;
const LOGO: &[u8; (SIDE * SIDE * 2) as usize] = include_bytes!("../logo/logo.rgb565");
/// The name, in shades of grey of 4 bits, the left pixel in the high ones.
const NAME: (i32, i32) = (368, 64);
const LETTERS: &[u8; (NAME.0 * NAME.1 / 2) as usize] = include_bytes!("../logo/name.grey4");
const GAP: i32 = 36;

/// In the middle: the logo with the name beside it, or the logo alone where
/// both do not fit, smaller on a small screen.
pub fn draw(canvas: &mut impl Canvas) {
    let (width, height) = (canvas.size().0 as i32, canvas.size().1 as i32);
    let both = SIDE + GAP + NAME.0;
    let named = width >= both && height >= SIDE;
    let side = SIDE.min(width).min(height);
    let left = (width - if named { both } else { side }) / 2;
    picture(canvas, left, (height - side) / 2, side, side, |x, y| {
        let i = (y * SIDE / side * SIDE + x * SIDE / side) as usize * 2;
        let p = u16::from_be_bytes([LOGO[i], LOGO[i + 1]]);
        let (r, g, b) = ((p >> 11) as u8, (p >> 5 & 63) as u8, (p & 31) as u8);
        Rgb(r << 3 | r >> 2, g << 2 | g >> 4, b << 3 | b >> 2)
    });
    if named {
        picture(canvas, left + SIDE + GAP, (height - NAME.1) / 2, NAME.0, NAME.1, |x, y| {
            let two = LETTERS[((y * NAME.0 + x) / 2) as usize];
            let grey = if x % 2 == 0 { two >> 4 } else { two & 15 } * 17;
            Rgb(grey, grey, grey)
        });
    }
}

/// One fill for each run of a color; black is there already.
fn picture(canvas: &mut impl Canvas, left: i32, top: i32, w: i32, h: i32, pixel: impl Fn(i32, i32) -> Rgb) {
    for y in 0..h {
        let mut start = 0;
        while start < w {
            let color = pixel(start, y);
            let end = (start + 1..w).find(|x| pixel(*x, y) != color).unwrap_or(w);
            if color != Rgb::BLACK {
                canvas.fill(left + start, top + y, end - start, 1, color);
            }
            start = end;
        }
    }
}
