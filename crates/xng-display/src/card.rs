use crate::{font, Canvas, Frame, Rgb, TimedFrame};
use alloc::{string::String, vec::Vec};

/// How long each step of a scrolling text stays, in milliseconds.
pub const SCROLL_MS: u16 = 70;

/// Longest text drawn; the rest is left out. Keeps a scrolling text short
/// enough to read, and to upload to a small display.
const MAX_CHARS: usize = 32;

/// The picture on a card.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize), serde(rename_all = "lowercase"))]
#[non_exhaustive]
pub enum Icon {
    /// Radio reception.
    #[default]
    Signal,
    Aircraft,
    Vessel,
    Drone,
    /// A text message.
    Message,
    /// Something that needs attention.
    Alert,
}

impl Icon {
    /// Eight rows of eight bits.
    const fn rows(self) -> [u8; 8] {
        match self {
            Icon::Signal => [0b00000011, 0b00000011, 0b00001011, 0b00001011, 0b00101011, 0b00101011, 0b10101011, 0b10101011],
            Icon::Aircraft => [0b00011000, 0b00011000, 0b00111100, 0b01111110, 0b11111111, 0b00011000, 0b00111100, 0b01100110],
            Icon::Vessel => [0b00010000, 0b00011000, 0b00011100, 0b00011110, 0b00010000, 0b11111111, 0b01111110, 0b00111100],
            Icon::Drone => [0b11100111, 0b01000010, 0b00100100, 0b00011000, 0b00011000, 0b00100100, 0b01000010, 0b11100111],
            Icon::Message => [0b00000000, 0b11111111, 0b11000011, 0b10100101, 0b10011001, 0b10000001, 0b11111111, 0b00000000],
            Icon::Alert => [0b00011000, 0b00011000, 0b00100100, 0b00100100, 0b01011010, 0b01000010, 0b10011001, 0b11111111],
        }
    }
}

/// One thing to show, whatever the screen: a small one shows the icon and
/// the value, a larger one the title and detail too.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize), serde(default))]
pub struct Card {
    pub icon: Icon,
    /// The main thing: a count, a flight number. Four characters fit a 16
    /// pixel wide screen without scrolling.
    pub value: String,
    /// What the value is.
    pub title: String,
    /// More about it.
    pub detail: String,
    /// Icon colour; the text is white.
    pub color: Rgb,
}

/// How a card is laid out on a screen.
enum Layout {
    /// Icon above the value, everything `unit` pixels per pixel.
    Small { unit: i32, icon: bool },
    /// Title beside the icon, large value, detail at the bottom.
    Large { unit: i32 },
}

fn layout(width: i32, height: i32) -> Layout {
    if width >= 40 && height >= 32 {
        Layout::Large { unit: (width / 40).min(height / 32) }
    } else {
        let icon = width >= 8 && height >= 15;
        Layout::Small { unit: if icon { (width / 16).min(height / 15).max(1) } else { (height / 7).max(1) }, icon }
    }
}

/// Text as it is drawn: no control characters, single spaces, not too long.
fn tidy(text: &str) -> String {
    let mut out = String::new();
    for word in text.split(|c: char| c.is_whitespace() || c.is_control()).filter(|w| !w.is_empty()) {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    cut(&out, MAX_CHARS)
}

fn cut(text: &str, chars: usize) -> String {
    text.chars().take(chars).collect::<String>().trim_end().into()
}

/// `text` and the scale to draw it at in `room` pixels: at most `largest`,
/// smaller when needed, and cut only when even that is too wide.
fn fit(text: &str, room: i32, largest: i32) -> (String, i32) {
    let text = tidy(text);
    let scale = (room / font::width(&text).max(1)).clamp(1, largest);
    (cut(&text, font::fits(room / scale)), scale)
}

/// How many pictures it takes to show `card` on a screen of this size: one,
/// or more when the value has to scroll.
pub fn steps(card: &Card, width: u16, height: u16) -> u16 {
    match layout(width as i32, height as i32) {
        Layout::Large { .. } => 1,
        Layout::Small { unit, .. } => {
            let text = font::width(&tidy(&card.value)) * unit;
            if text <= width as i32 {
                1
            } else {
                // In from the right edge until the last letter has left.
                ((width as i32 + text + unit - 1) / unit) as u16
            }
        }
    }
}

/// Draw step `step` (of [`steps`]) of `card`, the background included.
pub fn draw(card: &Card, step: u16, canvas: &mut impl Canvas) {
    let (w, h) = canvas.size();
    let (width, height) = (w as i32, h as i32);
    canvas.fill(0, 0, width, height, Rgb::BLACK);
    let value = tidy(&card.value);
    match layout(width, height) {
        Layout::Small { unit, icon } => {
            let text = font::width(&value) * unit;
            let x = if steps(card, w, h) == 1 { (width - text) / 2 } else { width - (step as i32 + 1) * unit };
            // Icon (8), a gap (1) and the text (5), centred as one block.
            let block = if icon { 14 } else { font::HEIGHT } * unit;
            let top = (height - block) / 2;
            if icon {
                font::bitmap(canvas, &card.icon.rows(), 8, (width - 8 * unit) / 2, top, unit, card.color);
            }
            font::draw(canvas, &value, x, top + block - font::HEIGHT * unit, unit, Rgb::WHITE);
        }
        Layout::Large { unit } => {
            let margin = 2 * unit;
            let inner = width - 2 * margin;
            font::bitmap(canvas, &card.icon.rows(), 8, margin, margin, unit, card.color);
            let title_x = margin + 10 * unit;
            let (title, scale) = fit(&card.title, width - margin - title_x, unit);
            font::draw(canvas, &title, title_x, margin + (8 * unit - font::HEIGHT * scale) / 2, scale, Rgb::GREY);

            let (detail, scale) = fit(&card.detail, inner, unit);
            let bottom = height - margin - font::HEIGHT * scale;
            font::draw(canvas, &detail, margin, bottom, scale, Rgb::GREY);

            // The value takes what is left, as large as fits.
            let top = margin + 10 * unit;
            let room = if detail.is_empty() { height - margin } else { bottom - 2 * unit } - top;
            let scale = (inner / font::width(&value).max(1)).min(room / font::HEIGHT).max(1);
            let value = cut(&value, font::fits(inner / scale));
            let x = margin + (inner - font::width(&value) * scale) / 2;
            font::draw(canvas, &value, x, top + (room - font::HEIGHT * scale) / 2, scale, Rgb::WHITE);
        }
    }
}

/// Every picture of `card` for a screen of this size.
pub fn frames(card: &Card, width: u16, height: u16) -> Vec<TimedFrame> {
    (0..steps(card, width, height))
        .map(|step| {
            let mut frame = Frame::new(width, height);
            draw(card, step, &mut frame);
            TimedFrame { frame, ms: SCROLL_MS }
        })
        .collect()
}
