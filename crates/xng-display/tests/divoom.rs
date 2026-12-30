//! The messages for a Timebox-Evo against those of an independent encoder
//! (see divoom-vectors.txt).

use xng_display::{divoom, Canvas, Error, Frame, Rgb, TimedFrame};

fn vector(name: &str) -> String {
    include_str!("divoom-vectors.txt")
        .lines()
        .find_map(|l| l.strip_prefix(name)?.strip_prefix(' '))
        .unwrap_or_else(|| panic!("no vector {name}"))
        .to_owned()
}

fn hex(messages: &[Vec<u8>]) -> String {
    messages.iter().flatten().map(|b| format!("{b:02x}")).collect()
}

fn paint(color: impl Fn(usize, usize) -> Rgb) -> Frame {
    let mut f = Frame::new(16, 16);
    for y in 0..16 {
        for x in 0..16 {
            f.fill(x as i32, y as i32, 1, 1, color(x, y));
        }
    }
    f
}

#[test]
fn stills_match_the_reference_at_every_palette_size() {
    for n in [1, 2, 3, 4, 5, 16, 17, 200, 256] {
        let frame = paint(|x, y| {
            let i = if n > 16 { y * 16 + x } else { x * 7 + y * 3 } % n;
            Rgb(i as u8, 255 - i as u8, (i * 37) as u8)
        });
        let got = divoom::show(&[TimedFrame { frame, ms: 0 }]).unwrap();
        assert_eq!(hex(&got), vector(&format!("still_{n}")), "{n} colours");
    }
}

#[test]
fn an_animation_matches_the_reference() {
    let frames: Vec<_> = (0..12)
        .map(|k| TimedFrame {
            frame: paint(|x, y| if (x + k) % 5 == y % 5 { Rgb(255, 170, 0) } else { Rgb::BLACK }),
            ms: 70,
        })
        .collect();
    let got = divoom::show(&frames).unwrap();
    assert!(got.len() > 1, "long enough to need several messages");
    assert_eq!(hex(&got), vector("animation_12"));
}

#[test]
fn settings_match_the_reference() {
    assert_eq!(hex(&[divoom::brightness(40)]), vector("brightness_40"));
    assert_eq!(hex(&[divoom::clock()]), vector("clock"));
    assert_eq!(divoom::brightness(200), divoom::brightness(100));
}

#[test]
fn what_cannot_be_sent_is_an_error() {
    assert_eq!(divoom::show(&[]), Err(Error::Empty));
    let small = TimedFrame { frame: Frame::new(8, 8), ms: 0 };
    assert_eq!(divoom::show(&[small]), Err(Error::Size));
    let busy = TimedFrame { frame: paint(|x, y| Rgb(x as u8, y as u8, 0)), ms: 70 };
    assert_eq!(divoom::show(&vec![busy; 60]), Err(Error::TooLong));
}
