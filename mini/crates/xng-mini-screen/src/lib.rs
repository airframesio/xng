//! What xng-mini shows on a board's own screen. No chip code, so it is tested
//! on the host: [`Drones`] and [`Status`] make the card, and [`Strip`] draws
//! it a few rows at a time, since a whole picture does not fit in memory.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

mod logo;

use alloc::{format, string::String, vec::Vec};
use xng_display::{Canvas, Card, Icon, Rgb};
use xng_mini_core::RemoteId;
use xng_odid::OdidMessage;

/// A drone counts as present for this long after its last frame.
pub const PRESENT_MS: u64 = 60_000;
/// Most drones kept; the one heard longest ago makes room.
const MAX_DRONES: usize = 32;

struct Drone {
    sender: [u8; 6],
    id: String,
    rssi_dbm: i32,
    heard_ms: u64,
}

/// The drones heard lately, by transmitter, the latest last.
#[derive(Default)]
pub struct Drones(Vec<Drone>);

impl Drones {
    pub fn heard(&mut self, rid: &RemoteId, rssi_dbm: i32, now_ms: u64) {
        // Not every frame carries the ID: keep the one from before.
        let known = self.0.iter().position(|d| d.sender == rid.sender).map(|i| self.0.remove(i).id);
        let id = xng_odid::parse_messages(&rid.messages).ok().and_then(|all| {
            all.into_iter().find_map(|m| match m {
                OdidMessage::BasicId(b) if !b.id.is_empty() => Some(b.id),
                _ => None,
            })
        });
        if self.0.len() == MAX_DRONES {
            self.0.remove(0);
        }
        let id = id.or(known).unwrap_or_default();
        self.0.push(Drone { sender: rid.sender, id, rssi_dbm, heard_ms: now_ms });
    }

    fn forget_old(&mut self, now_ms: u64) {
        self.0.retain(|d| now_ms.saturating_sub(d.heard_ms) < PRESENT_MS);
    }
}

/// The rest of what the card tells.
#[derive(Default)]
pub struct Status {
    /// Wi-Fi frames of any kind in the last second: shows that it receives.
    /// `None` when Wi-Fi is not listened to.
    pub wifi_per_second: Option<u32>,
    /// What the SX1262 listens for, and packets since the start; `None`
    /// without a working one.
    pub packets: Option<(&'static str, u32)>,
    /// The board's address on a joined network.
    pub address: Option<[u8; 4]>,
}

/// The card to show now.
pub fn card(drones: &mut Drones, status: &Status, now_ms: u64) -> Card {
    drones.forget_old(now_ms);
    let count = drones.0.len();
    let value = format!("{count} drone{}", if count == 1 { "" } else { "s" });
    match drones.0.last() {
        Some(d) => Card {
            icon: Icon::Drone,
            value,
            title: if d.id.is_empty() { "no ID yet".into() } else { d.id.clone() },
            detail: format!("latest {} dBm", d.rssi_dbm),
            color: Rgb::AMBER,
        },
        None => {
            let wifi = status.wifi_per_second.map(|n| format!("Wi-Fi {n}/s"));
            let packets = status.packets.map(|(what, n)| format!("{what} {n}"));
            let heard: Vec<String> = [wifi, packets].into_iter().flatten().collect();
            Card {
                icon: Icon::Signal,
                value,
                title: match status.address {
                    Some([a, b, c, d]) => format!("http://{a}.{b}.{c}.{d}"),
                    None => "Airwaves OS Mini".into(),
                },
                detail: heard.join("  "),
                color: Rgb::GREEN,
            }
        }
    }
}

/// What the screen shows.
#[derive(Clone, PartialEq)]
pub enum Picture {
    /// For a few seconds after the start.
    Logo,
    Card(Card),
    /// During setup: a card with a QR code beside it, when there is one.
    Setup(Card, Option<Qr>),
}

impl From<Card> for Picture {
    fn from(card: Card) -> Self {
        Self::Card(card)
    }
}

/// The dark modules of a QR code, row by row.
#[derive(Clone, PartialEq)]
pub struct Qr {
    size: i32,
    dark: Vec<bool>,
}

impl Qr {
    /// `None` when the text is too long for a screen this small.
    fn new(text: &str) -> Option<Self> {
        use qrcodegen_no_heap::{QrCode, QrCodeEcc, Version};
        const MOST: Version = Version::new(4);
        let (mut a, mut b) = ([0; MOST.buffer_len()], [0; MOST.buffer_len()]);
        let code = QrCode::encode_text(text, &mut a, &mut b, QrCodeEcc::Low, Version::MIN, MOST, None, true).ok()?;
        let size = code.size();
        let dark = (0..size).flat_map(|y| (0..size).map(move |x| (x, y))).map(|(x, y)| code.get_module(x, y)).collect();
        Some(Self { size, dark })
    }

    /// In a white square from the right edge, as high as the canvas.
    fn draw(&self, canvas: &mut impl Canvas) {
        let (width, side) = (canvas.size().0 as i32, canvas.size().1 as i32);
        // A code needs four modules of white around it; three do in practice.
        let module = side / (self.size + 6);
        let (left, top) = (width - side + (side - module * self.size) / 2, (side - module * self.size) / 2);
        canvas.fill(width - side, 0, side, side, Rgb::WHITE);
        for (i, _) in self.dark.iter().enumerate().filter(|(_, dark)| **dark) {
            let i = i as i32;
            canvas.fill(left + i % self.size * module, top + i / self.size * module, module, module, Rgb::BLACK);
        }
    }
}

impl Picture {
    /// During setup: the network to join and its password, and both as a
    /// code that a phone's camera reads.
    pub fn setup(network: &str, password: &str) -> Self {
        let card = Card {
            icon: Icon::Signal,
            value: password.into(),
            title: format!("Wi-Fi {network}"),
            detail: "or scan the code to join".into(),
            color: Rgb::AMBER,
        };
        // Neither holds a character that has to be escaped here.
        Self::Setup(card, Qr::new(&format!("WIFI:T:WPA;S:{network};P:{password};;")))
    }

    pub fn draw(&self, canvas: &mut impl Canvas) {
        match self {
            Self::Logo => logo::draw(canvas),
            Self::Card(card) | Self::Setup(card, None) => xng_display::draw(card, 0, canvas),
            Self::Setup(card, Some(qr)) => {
                xng_display::draw(card, 0, &mut Beside(canvas));
                qr.draw(canvas);
            }
        }
    }
}

/// A canvas without the square at its right.
struct Beside<'a, C>(&'a mut C);

impl<C: Canvas> Canvas for Beside<'_, C> {
    fn size(&self) -> (u16, u16) {
        let (width, height) = self.0.size();
        (width - height, height)
    }

    fn fill(&mut self, x: i32, y: i32, w: i32, h: i32, color: Rgb) {
        self.0.fill(x, y, w, h, color);
    }
}

/// Some rows of a portrait panel held on its side: a canvas as wide as the
/// panel is tall, which keeps only what falls on these rows, as the RGB565
/// bytes the panel takes (high byte first).
pub struct Strip<'a> {
    /// The panel's own width and height.
    pub panel: (u16, u16),
    /// First panel row in `bytes`.
    pub row: u16,
    /// Whole rows of `panel.0 * 2` bytes.
    pub bytes: &'a mut [u8],
}

impl Canvas for Strip<'_> {
    fn size(&self) -> (u16, u16) {
        (self.panel.1, self.panel.0)
    }

    fn fill(&mut self, x: i32, y: i32, w: i32, h: i32, color: Rgb) {
        // The canvas's left edge is the panel's last row, its top edge the
        // panel's left column.
        let (width, height) = (self.panel.0 as i32, self.panel.1 as i32);
        let stride = self.panel.0 as usize * 2;
        let (first, rows) = (self.row as i32, (self.bytes.len() / stride) as i32);
        let top = (height - x.saturating_add(w).clamp(0, height)).clamp(first, first + rows) - first;
        let end = (height - x.clamp(0, height)).clamp(first, first + rows) - first;
        let (left, right) = (y.clamp(0, width) as usize, y.saturating_add(h).clamp(0, width) as usize);
        if left >= right {
            return;
        }
        let rgb565 = (color.0 as u16 >> 3) << 11 | (color.1 as u16 >> 2) << 5 | color.2 as u16 >> 3;
        for row in top..end {
            let row = &mut self.bytes[row as usize * stride..][left * 2..right * 2];
            row.chunks_exact_mut(2).for_each(|p| p.copy_from_slice(&rgb565.to_be_bytes()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use xng_display::{draw, Frame};
    use xng_odid::Transport;

    const PANEL: (u16, u16) = (180, 640);

    fn rid(sender: u8, messages: Vec<u8>) -> RemoteId {
        RemoteId { transport: Transport::WifiBeacon, sender: [sender; 6], counter: 0, messages }
    }

    fn basic_id(id: &str) -> Vec<u8> {
        let mut m = vec![0x02, 0x12];
        m.extend(id.as_bytes());
        m.resize(25, 0);
        m
    }

    #[test]
    fn strips_make_the_same_picture_as_a_whole_frame() {
        let mut drones = Drones::default();
        drones.heard(&rid(1, basic_id("MFG1A0123456789")), -71, 0);
        let card = card(&mut drones, &Status::default(), 0);
        let mut whole = Frame::new(PANEL.1, PANEL.0);
        draw(&card, 0, &mut whole);
        const ROWS: u16 = 16;
        let mut panel = Vec::new();
        for row in (0..PANEL.1).step_by(ROWS as usize) {
            let mut bytes = vec![0xEE; PANEL.0 as usize * ROWS as usize * 2];
            draw(&card, 0, &mut Strip { panel: PANEL, row, bytes: &mut bytes });
            panel.extend(bytes);
        }
        for (i, p) in panel.chunks_exact(2).enumerate() {
            let (column, row) = ((i % 180) as u16, (i / 180) as u16);
            let Rgb(r, g, b) = whole.get(639 - row, column);
            let want = (r as u16 >> 3) << 11 | (g as u16 >> 2) << 5 | b as u16 >> 3;
            assert_eq!(u16::from_be_bytes([p[0], p[1]]), want, "row {row} column {column}");
        }
    }

    #[test]
    fn fills_outside_the_panel_are_ignored() {
        let mut bytes = [0; 180 * 2 * 4];
        let mut strip = Strip { panel: PANEL, row: 636, bytes: &mut bytes };
        for (x, y, w, h) in [(-9, 0, 9, 9), (640, 0, 9, 9), (0, -9, 9, 9), (0, 180, 9, 9), (0, 0, -5, 5), (0, 0, 5, -5)] {
            strip.fill(x, y, w, h, Rgb::WHITE);
        }
        assert!(strip.bytes.iter().all(|b| *b == 0));
        strip.fill(i32::MIN, i32::MIN, i32::MAX, i32::MAX, Rgb::WHITE);
        assert!(strip.bytes.iter().all(|b| *b == 0));
    }

    #[test]
    fn counts_drones_by_sender_and_forgets_them() {
        let mut d = Drones::default();
        let status = Status { wifi_per_second: Some(260), ..Default::default() };
        let c = card(&mut d, &status, 0);
        assert_eq!((c.value.as_str(), c.detail.as_str()), ("0 drones", "Wi-Fi 260/s"));
        d.heard(&rid(1, basic_id("AAA")), -80, 1_000);
        // A frame without the ID keeps it.
        d.heard(&rid(1, vec![0x32; 25]), -70, 2_000);
        let c = card(&mut d, &status, 2_000);
        assert_eq!((c.value.as_str(), c.title.as_str(), c.detail.as_str()), ("1 drone", "AAA", "latest -70 dBm"));
        d.heard(&rid(2, basic_id("BBB")), -60, 3_000);
        assert_eq!(card(&mut d, &status, 3_000).value, "2 drones");
        assert_eq!(card(&mut d, &status, 62_500).title, "BBB");
        assert_eq!(card(&mut d, &status, 63_000).icon, Icon::Signal);
        (0..100).for_each(|i| d.heard(&rid(i, Vec::new()), -60, 63_000));
        assert_eq!(card(&mut d, &status, 63_000).value, "32 drones");
    }

    /// The password is no use when it is cut short, nor the code when a
    /// module is off.
    #[test]
    fn setup_shows_the_password_and_a_code() {
        let p = Picture::setup("airframes-8ad404", "ABCD-EFGH-JKMN");
        let Picture::Setup(card, Some(qr)) = &p else { panic!("no code") };
        assert_eq!(xng_display::steps(card, PANEL.1 - PANEL.0, PANEL.0), 1);
        let mut whole = Frame::new(PANEL.1, PANEL.0);
        p.draw(&mut whole);
        assert_eq!(qr.size, 29);
        let (left, top) = (460 + 17, 17);
        for (i, dark) in qr.dark.iter().enumerate() {
            let (x, y) = (i as u16 % 29, i as u16 / 29);
            let want = if *dark { Rgb::BLACK } else { Rgb::WHITE };
            assert_eq!(whole.get(left + x * 5 + 2, top + y * 5 + 2), want);
        }
        save(&whole, "setup");
    }

    /// Look at the pictures: `PICTURES=/tmp cargo test -p xng-mini-screen`.
    fn save(picture: &Frame, name: &str) {
        let Ok(folder) = std::env::var("PICTURES") else { return };
        let (w, h) = picture.size();
        let mut ppm = format!("P6 {w} {h} 255\n").into_bytes();
        picture.pixels().iter().for_each(|Rgb(r, g, b)| ppm.extend([r, g, b]));
        std::fs::write(format!("{folder}/{name}.ppm"), ppm).unwrap();
    }

    #[test]
    fn the_name_stands_beside_the_logo_where_there_is_room() {
        for (w, h, name) in [(640, 180, true), (320, 240, false), (240, 320, false), (128, 64, false)] {
            let mut whole = Frame::new(w, h);
            Picture::Logo.draw(&mut whole);
            save(&whole, &format!("logo-{w}x{h}"));
            let drawn: Vec<u16> = (0..w).filter(|x| (0..h).any(|y| whole.get(*x, y) != Rgb::BLACK)).collect();
            let (left, right) = (drawn[0], w - 1 - drawn[drawn.len() - 1]);
            assert!(left.abs_diff(right) <= 2, "centered on {w}x{h}: {left} {right}");
            assert_eq!(drawn.len() as u16 > h, name, "{w}x{h}");
        }
    }
}
