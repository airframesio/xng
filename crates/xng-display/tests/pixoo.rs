use xng_display::{frames, model, pixoo, Canvas, Card, Error, Frame, Rgb, TimedFrame};

fn json(message: &[u8]) -> serde_json::Value {
    serde_json::from_slice(message).unwrap()
}

#[test]
fn a_card_is_one_picture_of_the_whole_screen() {
    let m = model("pixoo-64").unwrap();
    let card = Card { value: "UAL1234 AND MORE TEXT THAN FITS".into(), ..Card::default() };
    let messages = m.protocol.show(&frames(&card, m.width, m.height)).unwrap();
    assert_eq!(messages.len(), 2);
    assert_eq!(json(&messages[0]), serde_json::json!({"Command": "Draw/ResetHttpGifId"}));
}

#[test]
fn pixels_go_row_by_row_from_the_top_left() {
    let mut frame = Frame::new(64, 64);
    frame.fill(1, 0, 1, 1, Rgb(1, 2, 3));
    frame.fill(63, 63, 1, 1, Rgb(255, 255, 255));
    let one = TimedFrame { frame, ms: 70 };
    let messages = pixoo::show(&[one.clone(), one]).unwrap();
    let last = json(&messages[2]);
    let data = last["PicData"].as_str().unwrap();
    assert_eq!((last["PicNum"].as_u64(), last["PicOffset"].as_u64(), last["PicSpeed"].as_u64()), (Some(2), Some(1), Some(70)));
    assert_eq!(data.len(), 64 * 64 * 4);
    assert!(data.starts_with("AAAAAQIDAAAA") && data.ends_with("AAAA////"));
}

#[test]
fn what_does_not_fit_is_refused() {
    let small = TimedFrame { frame: Frame::new(16, 16), ms: 1 };
    assert_eq!(pixoo::show(std::slice::from_ref(&small)), Err(Error::Size));
    assert_eq!(pixoo::show(&[]), Err(Error::Empty));
    assert_eq!(pixoo::show(&vec![small; 61]), Err(Error::TooLong));
}
