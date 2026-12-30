//! Cards at the sizes of real screens.

use xng_display::{draw, frames, model, steps, Canvas, Card, Frame, Icon, Rgb};

fn card(value: &str) -> Card {
    Card { icon: Icon::Aircraft, value: value.into(), title: "Aircraft".into(), detail: "heard now".into(), color: Rgb::BLUE }
}

fn picture(f: &Frame) -> String {
    let (w, h) = f.size();
    (0..h)
        .map(|y| (0..w).map(|x| match f.get(x, y) { Rgb::BLACK => '.', Rgb::WHITE => '#', _ => 'o' }).collect::<String>() + "\n")
        .collect()
}

#[test]
fn a_short_value_is_one_picture_on_16x16() {
    let all = frames(&card("42"), 16, 16);
    assert_eq!(all.len(), 1);
    let want = "\
................
.......oo.......
.......oo.......
......oooo......
.....oooooo.....
....oooooooo....
.......oo.......
......oooo......
.....oo..oo.....
................
....#.#.###.....
....#.#...#.....
....###.###.....
......#.#.......
......#.###.....
................
";
    assert_eq!(picture(&all[0].frame), want);
}

#[test]
fn four_characters_fit_and_five_scroll() {
    assert_eq!(steps(&card("1234"), 16, 16), 1);
    let long = card("12345");
    let n = steps(&long, 16, 16);
    assert!(n > 1);
    let all = frames(&long, 16, 16);
    assert_eq!(all.len(), n as usize);
    let text = |f: &Frame| (10..15).any(|y| (0..16).any(|x| f.get(x, y) == Rgb::WHITE));
    // In from the right, all the way out on the left, never cut short.
    assert!((10..15).any(|y| all[0].frame.get(15, y) == Rgb::WHITE));
    assert!(text(&all[all.len() - 2].frame));
    assert!(!text(&all[all.len() - 1].frame));
}

#[test]
fn enlarged_text_leaves_completely_too() {
    // Two pixels per step, on odd and even widths.
    for w in 32..39 {
        for value in ["SPEEDBIRD", "SPEEDBIRD 1"] {
            let all = frames(&card(value), w, 31);
            let last = &all[all.len() - 1].frame;
            assert!(!last.pixels().contains(&Rgb::WHITE), "{value} on {w}");
        }
    }
}

#[test]
fn the_longest_card_fits_a_timebox_evo() {
    let m = model("Timebox-Evo").unwrap();
    // Longer than a card shows, with characters the font lacks.
    let c = card(&"W8é\u{7}".repeat(100));
    let messages = m.protocol.show(&frames(&c, m.width, m.height)).unwrap();
    assert!(messages.len() > 1);
}

/// A canvas that fails on drawing outside the screen, as some panel
/// controllers wrap around.
struct Strict(Frame);

impl Canvas for Strict {
    fn size(&self) -> (u16, u16) {
        self.0.size()
    }
    fn fill(&mut self, x: i32, y: i32, w: i32, h: i32, c: Rgb) {
        let (sw, sh) = self.0.size();
        assert!(x >= 0 && y >= 0 && x + w <= sw as i32 && y + h <= sh as i32, "{x},{y} {w}x{h} on {sw}x{sh}");
        self.0.fill(x, y, w, h, c);
    }
}

#[test]
fn large_screens_stay_inside_and_use_the_room() {
    // T-Display S3 Long both ways, common 2.8 inch panels, small OLEDs.
    for (w, h) in [(640, 180), (180, 640), (320, 240), (240, 320), (128, 64), (64, 64), (64, 32), (40, 32)] {
        for value in ["7", "1234", "SPEEDBIRD 123 HEAVY AND MORE THAN FITS"] {
            let mut s = Strict(Frame::new(w, h));
            assert_eq!(steps(&card(value), w, h), 1);
            draw(&card(value), 0, &mut s);
            assert!(s.0.pixels().contains(&Rgb::WHITE), "{value} on {w}x{h}");
            assert!(s.0.pixels().contains(&Rgb::BLUE));
            assert!(s.0.pixels().contains(&Rgb::GREY));
        }
    }
}

#[test]
fn odd_sizes_do_not_panic() {
    for w in 0..45 {
        for h in 0..45 {
            for value in ["", "1", "LONG VALUE"] {
                let _ = frames(&card(value), w, h);
            }
        }
    }
}

#[cfg(feature = "serde")]
#[test]
fn a_card_is_plain_json() {
    let c: Card = serde_json::from_str(r#"{"icon":"vessel","value":"12","color":[60,160,255]}"#).unwrap();
    assert_eq!((c.icon, c.value.as_str(), c.color), (Icon::Vessel, "12", Rgb::BLUE));
    assert_eq!(c.title, "");
}
