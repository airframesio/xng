use alloc::{vec, vec::Vec};

/// Red, green, blue.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Rgb(pub u8, pub u8, pub u8);

impl Rgb {
    pub const BLACK: Rgb = Rgb(0, 0, 0);
    pub const WHITE: Rgb = Rgb(255, 255, 255);
    pub const GREY: Rgb = Rgb(130, 140, 150);
    pub const RED: Rgb = Rgb(255, 40, 30);
    pub const AMBER: Rgb = Rgb(255, 170, 0);
    pub const GREEN: Rgb = Rgb(60, 220, 90);
    pub const BLUE: Rgb = Rgb(60, 160, 255);
    pub const VIOLET: Rgb = Rgb(190, 110, 255);
}

/// Something to draw on. Everything is drawn as filled rectangles, so a
/// panel driver can pass them straight to its controller and needs no
/// memory for a whole picture.
pub trait Canvas {
    /// Width and height in pixels.
    fn size(&self) -> (u16, u16);
    /// Fill a rectangle. Parts outside the canvas are to be ignored.
    fn fill(&mut self, x: i32, y: i32, w: i32, h: i32, color: Rgb);
}

/// A whole picture in memory, row by row from the top left.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    width: u16,
    height: u16,
    pixels: Vec<Rgb>,
}

impl Frame {
    /// A black picture.
    pub fn new(width: u16, height: u16) -> Self {
        Self { width, height, pixels: vec![Rgb::BLACK; width as usize * height as usize] }
    }

    pub fn pixels(&self) -> &[Rgb] {
        &self.pixels
    }

    /// The pixel at `x`, `y`; black outside the picture.
    pub fn get(&self, x: u16, y: u16) -> Rgb {
        if x >= self.width || y >= self.height {
            return Rgb::BLACK;
        }
        self.pixels[y as usize * self.width as usize + x as usize]
    }
}

impl Canvas for Frame {
    fn size(&self) -> (u16, u16) {
        (self.width, self.height)
    }

    fn fill(&mut self, x: i32, y: i32, w: i32, h: i32, color: Rgb) {
        let (width, height) = (self.width as i32, self.height as i32);
        let (x0, x1) = (x.clamp(0, width), x.saturating_add(w).clamp(0, width));
        let (y0, y1) = (y.clamp(0, height), y.saturating_add(h).clamp(0, height));
        if x0 >= x1 {
            return;
        }
        for y in y0..y1 {
            let row = (y * width) as usize;
            self.pixels[row + x0 as usize..row + x1 as usize].fill(color);
        }
    }
}

/// A picture and how long it stays, for animations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimedFrame {
    pub frame: Frame,
    pub ms: u16,
}
