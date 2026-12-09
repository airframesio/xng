//! The process-wide analog video hub: the latest picture and signal report
//! of every tuned video carrier, for the dashboard's live view.
//!
//! The analog video decoder publishes pictures here instead of on the
//! message bus (a picture is megabytes, and only someone watching wants
//! it). Viewers subscribe for "new picture on <frequency>" notices and
//! fetch the picture as JPEG, which is encoded once per picture and only
//! when somebody asks for it.

use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;
use tokio::sync::broadcast;
use xng_mode_atv::{AtvEvent, VideoFrame};

/// JPEG quality of the live view.
const JPEG_QUALITY: u8 = 80;

struct Channel {
    locked: bool,
    report: Option<Value>,
    frame: Option<Arc<VideoFrame>>,
    /// The JPEG of `frame`, once somebody asked for it.
    jpeg: Option<(u64, Arc<Vec<u8>>)>,
    frames: u64,
    locks: u64,
    last_frame: Option<Instant>,
    last_change: Instant,
}

pub struct VideoHub {
    channels: Mutex<BTreeMap<u64, Channel>>,
    tx: broadcast::Sender<u64>,
}

pub fn hub() -> &'static VideoHub {
    static HUB: OnceLock<VideoHub> = OnceLock::new();
    HUB.get_or_init(|| VideoHub {
        channels: Mutex::new(BTreeMap::new()),
        tx: broadcast::channel(64).0,
    })
}

impl VideoHub {
    /// Forget every channel (a new set of sessions starts).
    pub fn reset(&self) {
        self.channels.lock().unwrap().clear();
    }

    /// Announce a tuned carrier, so the page lists it before it locks.
    pub fn register(&self, freq_hz: u64) {
        self.channels.lock().unwrap().entry(freq_hz).or_insert_with(|| Channel {
            locked: false,
            report: None,
            frame: None,
            jpeg: None,
            frames: 0,
            locks: 0,
            last_frame: None,
            last_change: Instant::now(),
        });
    }

    /// Take in what the decoder of `freq_hz` reported.
    pub fn publish(&self, freq_hz: u64, ev: &AtvEvent) {
        self.register(freq_hz);
        let mut map = self.channels.lock().unwrap();
        let Some(c) = map.get_mut(&freq_hz) else { return };
        match ev {
            AtvEvent::Frame(f) => {
                c.frame = Some(f.clone());
                c.frames += 1;
                c.last_frame = Some(Instant::now());
                drop(map);
                // Nobody watching is fine.
                let _ = self.tx.send(freq_hz);
            }
            AtvEvent::Lock(r) | AtvEvent::Status(r) => {
                if !c.locked {
                    c.locks += 1;
                    c.last_change = Instant::now();
                }
                c.locked = true;
                c.report = serde_json::to_value(r).ok();
            }
            AtvEvent::Lost(r) => {
                c.locked = false;
                c.last_change = Instant::now();
                c.report = serde_json::to_value(r).ok();
            }
        }
    }

    /// Notices of new pictures (the frequency they belong to).
    pub fn subscribe(&self) -> broadcast::Receiver<u64> {
        self.tx.subscribe()
    }

    /// The frequencies with a decoder, lowest first.
    pub fn frequencies(&self) -> Vec<u64> {
        self.channels.lock().unwrap().keys().copied().collect()
    }

    /// The latest picture of `freq_hz` as JPEG, with its sequence number.
    pub fn jpeg(&self, freq_hz: u64) -> Option<(u64, Arc<Vec<u8>>)> {
        let frame = {
            let map = self.channels.lock().unwrap();
            let c = map.get(&freq_hz)?;
            let frame = c.frame.clone()?;
            if let Some((seq, bytes)) = &c.jpeg {
                if *seq == frame.seq {
                    return Some((*seq, bytes.clone()));
                }
            }
            frame
        };
        // Encode outside the lock: the decoder thread publishes under it.
        let bytes = Arc::new(encode_jpeg(&frame)?);
        if let Some(c) = self.channels.lock().unwrap().get_mut(&freq_hz) {
            c.jpeg = Some((frame.seq, bytes.clone()));
        }
        Some((frame.seq, bytes))
    }

    /// Everything the page draws.
    pub fn state(&self) -> Value {
        let map = self.channels.lock().unwrap();
        let channels: Vec<Value> = map
            .iter()
            .map(|(freq, c)| {
                let name = xng_mode_atv::channels::nearest(*freq, 3_000_000);
                json!({
                    "freq_hz": freq,
                    "channel_label": name.map(|n| n.label()),
                    "locked": c.locked,
                    "report": c.report,
                    "frames": c.frames,
                    "locks": c.locks,
                    "frame_seq": c.frame.as_ref().map(|f| f.seq),
                    "width": c.frame.as_ref().map(|f| f.width),
                    "height": c.frame.as_ref().map(|f| f.height),
                    "frame_age_s": c.last_frame.map(|t| t.elapsed().as_secs_f64()),
                    "since_change_s": c.last_change.elapsed().as_secs_f64(),
                })
            })
            .collect();
        json!({ "channels": channels })
    }
}

/// Baseline JPEG of a picture.
pub fn encode_jpeg(frame: &VideoFrame) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(96 * 1024);
    let enc = jpeg_encoder::Encoder::new(&mut out, JPEG_QUALITY);
    enc.encode(&frame.rgb, frame.width as u16, frame.height as u16, jpeg_encoder::ColorType::Rgb)
        .ok()?;
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use xng_mode_atv::Standard;

    fn frame(seq: u64) -> Arc<VideoFrame> {
        let (width, height) = (64, 48);
        Arc::new(VideoFrame {
            seq,
            width,
            height,
            rgb: (0..width * height * 3).map(|i| (i % 251) as u8).collect(),
            color: true,
            standard: Standard::Pal,
            time_s: 0.0,
        })
    }

    #[test]
    fn pictures_become_jpeg_once() {
        let h = VideoHub {
            channels: Mutex::new(BTreeMap::new()),
            tx: broadcast::channel(8).0,
        };
        h.register(5_800_000_000);
        assert!(h.jpeg(5_800_000_000).is_none());
        let mut rx = h.subscribe();
        h.publish(5_800_000_000, &AtvEvent::Frame(frame(1)));
        assert_eq!(rx.try_recv().unwrap(), 5_800_000_000);
        let (seq, a) = h.jpeg(5_800_000_000).unwrap();
        assert_eq!(seq, 1);
        // JPEG start-of-image and end-of-image markers.
        assert_eq!(a[..2], [0xFF, 0xD8]);
        assert_eq!(a[a.len() - 2..], [0xFF, 0xD9]);
        let (_, b) = h.jpeg(5_800_000_000).unwrap();
        assert!(Arc::ptr_eq(&a, &b), "encoded once per picture");
        h.publish(5_800_000_000, &AtvEvent::Frame(frame(2)));
        assert_eq!(h.jpeg(5_800_000_000).unwrap().0, 2);
        let s = h.state();
        assert_eq!(s["channels"][0]["channel_label"], "F4");
        assert_eq!(s["channels"][0]["frames"], 2);
        assert_eq!(s["channels"][0]["locked"], false);
    }
}
