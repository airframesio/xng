use xng_display::{logo, Rgb};

fn lit(size: (u16, u16)) -> Vec<String> {
    let f = &logo(size.0, size.1)[0].frame;
    (0..size.1).map(|y| (0..size.0).map(|x| if f.get(x, y) == Rgb::BLACK { '#' } else { '.' }).collect()).collect()
}

#[test]
fn the_logo_is_symmetric_and_has_its_aircraft_at_both_sizes() {
    for (side, nose, tail) in [(16, 5, 13), (64, 20, 50)] {
        let rows = lit((side, side));
        for r in &rows {
            assert_eq!(*r, r.chars().rev().collect::<String>());
        }
        // The aircraft is lit from nose to tail in the dark A.
        let mid = side as usize / 2;
        for r in &rows[nose..tail] {
            assert_eq!(&r[mid - 1..=mid], "..");
            assert!(r.contains('#'));
        }
        assert!(rows[0].starts_with('#'), "round corners");
    }
}

#[test]
fn the_logo_is_centred_on_any_screen() {
    let wide = lit((64, 32));
    assert!(wide.iter().all(|r| r.starts_with(&"#".repeat(16)) && r.ends_with(&"#".repeat(16))));
    assert!(wide.iter().any(|r| r.contains('.')));
    // Too small for it, but no panic.
    lit((5, 7));
}
