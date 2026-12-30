//! The commands of Divoom's Wi-Fi displays, such as the Pixoo 64.
//!
//! Each message is a JSON object to `POST` to `http://<address>/post`; the
//! display answers `{"error_code": 0, ...}`, labelled as HTML. `GET /get`
//! answers `Hello World divoom!`, which tells one from other devices. There
//! is no password, and nothing goes through Divoom's servers.
//!
//! A picture is raw RGB, row by row, in base64. The display keeps pictures
//! under a number that has to be new each time and must not grow for long,
//! so numbering starts over before every picture.

use crate::{Canvas, Error, TimedFrame};
use alloc::{format, string::String, vec::Vec};

/// Width and height of the Pixoo 64.
const SIDE: u16 = 64;
/// Most pictures in one animation.
const MAX_FRAMES: usize = 60;

/// Asks which channel is on; the answer has a `SelectIndex` for [`channel`].
pub const GET_CHANNEL: &str = r#"{"Command":"Channel/GetIndex"}"#;

/// Go to one of the display's own channels: 0 clock faces, 1 cloud, 2
/// visualizer, 3 custom, 4 black.
pub fn channel(index: u8) -> Vec<u8> {
    format!(r#"{{"Command":"Channel/SetIndex","SelectIndex":{index}}}"#).into_bytes()
}

/// Set the brightness, 0 to 100.
pub fn brightness(percent: u8) -> Vec<u8> {
    format!(r#"{{"Command":"Channel/SetBrightness","Brightness":{}}}"#, percent.min(100)).into_bytes()
}

/// Put up one picture, or play several in a loop.
pub fn show(frames: &[TimedFrame]) -> Result<Vec<Vec<u8>>, Error> {
    if frames.is_empty() {
        return Err(Error::Empty);
    }
    if frames.len() > MAX_FRAMES {
        return Err(Error::TooLong);
    }
    let mut out = Vec::with_capacity(frames.len() + 1);
    out.push(br#"{"Command":"Draw/ResetHttpGifId"}"#.to_vec());
    for (i, f) in frames.iter().enumerate() {
        if f.frame.size() != (SIDE, SIDE) {
            return Err(Error::Size);
        }
        let mut message = format!(
            r#"{{"Command":"Draw/SendHttpGif","PicNum":{},"PicWidth":{SIDE},"PicOffset":{i},"PicID":1,"PicSpeed":{},"PicData":""#,
            frames.len(),
            f.ms.max(1),
        );
        base64(f.frame.pixels().iter().flat_map(|p| [p.0, p.1, p.2]), &mut message);
        message.push_str("\"}");
        out.push(message.into_bytes());
    }
    Ok(out)
}

fn base64(mut bytes: impl Iterator<Item = u8>, out: &mut String) {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    while let Some(a) = bytes.next() {
        let (b, c) = (bytes.next(), bytes.next());
        let n = u32::from(a) << 16 | u32::from(b.unwrap_or(0)) << 8 | u32::from(c.unwrap_or(0));
        for (i, there) in [true, true, b.is_some(), c.is_some()].into_iter().enumerate() {
            let c = ALPHABET[(n >> (18 - 6 * i)) as usize & 63];
            out.push(if there { c as char } else { '=' });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::base64;
    use alloc::string::String;

    #[test]
    fn base64_as_in_rfc_4648() {
        for (bytes, text) in [("", ""), ("f", "Zg=="), ("fo", "Zm8="), ("foo", "Zm9v"), ("foobar", "Zm9vYmFy")] {
            let mut out = String::new();
            base64(bytes.bytes(), &mut out);
            assert_eq!(out, text);
        }
        let mut out = String::new();
        base64([0xfb, 0xff, 0xfe].into_iter(), &mut out);
        assert_eq!(out, "+//+");
    }
}
