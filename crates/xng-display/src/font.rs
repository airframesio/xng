//! A 3x5 pixel font: capital letters, digits and the punctuation that turns
//! up in flight numbers, positions and units. Drawn for xng.

use crate::{Canvas, Rgb};

/// Glyph height in font pixels.
pub const HEIGHT: i32 = 5;
/// Glyph width plus the gap after it.
const ADVANCE: i32 = 4;

/// Five rows of three bits, top row first, leftmost pixel in the high bit.
fn glyph(c: char) -> [u8; 5] {
    match c.to_ascii_uppercase() {
        '0' => [0b111, 0b101, 0b101, 0b101, 0b111],
        '1' => [0b010, 0b110, 0b010, 0b010, 0b111],
        '2' => [0b111, 0b001, 0b111, 0b100, 0b111],
        '3' => [0b111, 0b001, 0b011, 0b001, 0b111],
        '4' => [0b101, 0b101, 0b111, 0b001, 0b001],
        '5' => [0b111, 0b100, 0b111, 0b001, 0b111],
        '6' => [0b111, 0b100, 0b111, 0b101, 0b111],
        '7' => [0b111, 0b001, 0b010, 0b010, 0b010],
        '8' => [0b111, 0b101, 0b111, 0b101, 0b111],
        '9' => [0b111, 0b101, 0b111, 0b001, 0b111],
        'A' => [0b010, 0b101, 0b111, 0b101, 0b101],
        'B' => [0b110, 0b101, 0b110, 0b101, 0b110],
        'C' => [0b011, 0b100, 0b100, 0b100, 0b011],
        'D' => [0b110, 0b101, 0b101, 0b101, 0b110],
        'E' => [0b111, 0b100, 0b110, 0b100, 0b111],
        'F' => [0b111, 0b100, 0b110, 0b100, 0b100],
        'G' => [0b011, 0b100, 0b101, 0b101, 0b011],
        'H' => [0b101, 0b101, 0b111, 0b101, 0b101],
        'I' => [0b111, 0b010, 0b010, 0b010, 0b111],
        'J' => [0b001, 0b001, 0b001, 0b101, 0b010],
        'K' => [0b101, 0b101, 0b110, 0b101, 0b101],
        'L' => [0b100, 0b100, 0b100, 0b100, 0b111],
        'M' => [0b101, 0b111, 0b111, 0b101, 0b101],
        'N' => [0b110, 0b101, 0b101, 0b101, 0b101],
        'O' => [0b010, 0b101, 0b101, 0b101, 0b010],
        'P' => [0b110, 0b101, 0b110, 0b100, 0b100],
        'Q' => [0b010, 0b101, 0b101, 0b111, 0b011],
        'R' => [0b110, 0b101, 0b110, 0b101, 0b101],
        'S' => [0b011, 0b100, 0b010, 0b001, 0b110],
        'T' => [0b111, 0b010, 0b010, 0b010, 0b010],
        'U' => [0b101, 0b101, 0b101, 0b101, 0b111],
        'V' => [0b101, 0b101, 0b101, 0b101, 0b010],
        'W' => [0b101, 0b101, 0b111, 0b111, 0b101],
        'X' => [0b101, 0b101, 0b010, 0b101, 0b101],
        'Y' => [0b101, 0b101, 0b010, 0b010, 0b010],
        'Z' => [0b111, 0b001, 0b010, 0b100, 0b111],
        ' ' => [0; 5],
        '.' => [0, 0, 0, 0, 0b010],
        ',' => [0, 0, 0, 0b010, 0b100],
        ':' => [0, 0b010, 0, 0b010, 0],
        '-' => [0, 0, 0b111, 0, 0],
        '_' => [0, 0, 0, 0, 0b111],
        '+' => [0, 0b010, 0b111, 0b010, 0],
        '/' => [0b001, 0b001, 0b010, 0b100, 0b100],
        '!' => [0b010, 0b010, 0b010, 0, 0b010],
        '%' => [0b101, 0b001, 0b010, 0b100, 0b101],
        '#' => [0b101, 0b111, 0b101, 0b111, 0b101],
        '(' => [0b001, 0b010, 0b010, 0b010, 0b001],
        ')' => [0b100, 0b010, 0b010, 0b010, 0b100],
        '<' => [0b001, 0b010, 0b100, 0b010, 0b001],
        '>' => [0b100, 0b010, 0b001, 0b010, 0b100],
        '=' => [0, 0b111, 0, 0b111, 0],
        '\'' => [0b010, 0b010, 0, 0, 0],
        '°' => [0b111, 0b101, 0b111, 0, 0],
        // '?' itself, and anything the font does not have.
        _ => [0b111, 0b001, 0b010, 0, 0b010],
    }
}

/// Width of `text` in font pixels.
pub fn width(text: &str) -> i32 {
    (text.chars().count() as i32 * ADVANCE - 1).max(0)
}

/// How many characters fit in `width` font pixels.
pub fn fits(width: i32) -> usize {
    ((width + 1) / ADVANCE).max(0) as usize
}

/// Draw `text` with its top left corner at `x`, `y`, each font pixel
/// `scale` pixels wide and high.
pub fn draw(canvas: &mut impl Canvas, text: &str, x: i32, y: i32, scale: i32, color: Rgb) {
    let screen = canvas.size().0 as i32;
    for (i, c) in text.chars().enumerate() {
        let left = x + i as i32 * ADVANCE * scale;
        if left + 3 * scale <= 0 {
            continue;
        }
        if left >= screen {
            break;
        }
        bitmap(canvas, &glyph(c), 3, left, y, scale, color);
    }
}

/// Draw rows of `width` bits, joining neighbouring pixels into one fill.
pub fn bitmap(canvas: &mut impl Canvas, rows: &[u8], width: i32, x: i32, y: i32, scale: i32, color: Rgb) {
    for (r, bits) in rows.iter().enumerate() {
        let on = |c: i32| c < width && bits >> (width - 1 - c) & 1 == 1;
        let mut c = 0;
        while c < width {
            let start = c;
            while on(c) {
                c += 1;
            }
            if c > start {
                canvas.fill(x + start * scale, y + r as i32 * scale, (c - start) * scale, scale, color);
            }
            c += 1;
        }
    }
}
