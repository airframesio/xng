//! Hands the Wi-Fi and Bluetooth traffic `drone-link` sets aside to the
//! decoders that read frames.
//!
//! A drone that is an ordinary Wi-Fi access point, or is flown over
//! Bluetooth LE, has the same waveform as a router or a headset, so the link
//! detector recognises the traffic and stays quiet. What names such a drone
//! is in the frames: Remote ID, or the network or device name. Those live in
//! `rid-wifi` and `ble`, which each want one channel at their own rate.
//!
//! [`FrameHandoff`] watches the bursts the link detector measures. A burst
//! shaped like Wi-Fi on a Wi-Fi channel, or like a Bluetooth advertisement
//! on an advertising channel, starts a receiver for that channel, cut out of
//! the wide capture. A receiver that decodes nothing for a while is dropped
//! and its channel left alone for a minute, so a busy band costs a bounded
//! amount of CPU and a quiet one costs nothing.

use std::collections::HashMap;

use num_complex::Complex;
use xng_dsp::Ddc;
use xng_mode_dronelink::features::BurstFeatures;
use xng_mode_rid_bt::RidBtChannelDecoder;
use xng_mode_rid_wifi::RidWifiSdrDecoder;
use xng_types::{Message, Provenance};

/// Rate the Wi-Fi receivers run at (the OFDM receiver needs exactly this).
const WIFI_RATE: f64 = 20_000_000.0;
/// One-sided width kept around a Wi-Fi channel centre.
const WIFI_PASSBAND_HZ: f64 = 9_500_000.0;
/// Wi-Fi receivers running at once.
pub const MAX_WIFI: usize = 3;
/// A receiver that has decoded no good frame for this long is dropped.
const WIFI_IDLE_S: f64 = 5.0;
const BLE_IDLE_S: f64 = 10.0;
/// A dropped channel is not tried again for this long.
const HOLDOFF_S: f64 = 60.0;
/// The three Bluetooth LE advertising channels, Hz.
const BLE_ADV_HZ: [u64; 3] = [2_402_000_000, 2_426_000_000, 2_480_000_000];

struct WifiSlot {
    freq_hz: u64,
    ddc: Ddc,
    dec: RidWifiSdrDecoder,
    buf: Vec<Complex<f32>>,
    last_ok_s: f64,
}

struct BleSlot {
    freq_hz: u64,
    /// Bluetooth LE advertising receiver with the Remote ID decoder on top.
    dec: RidBtChannelDecoder,
    last_ok_s: f64,
}

/// Counters for the status line and tests.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HandoffStats {
    /// Receivers started.
    pub wifi_started: u32,
    pub ble_started: u32,
    /// Frames with a good check.
    pub wifi_frames_ok: u64,
    pub ble_frames_ok: u64,
    /// Drone messages produced.
    pub messages: u64,
}

pub struct FrameHandoff {
    rate: f64,
    center_hz: u64,
    wifi: Vec<WifiSlot>,
    ble: Vec<BleSlot>,
    /// Channel frequency → stream time before which it is not retried.
    holdoff: HashMap<u64, f64>,
    samples: u64,
    pub stats: HandoffStats,
}

/// `source` as it applies to one hand-off receiver: its own channel
/// frequency and the rate it decodes at.
fn slot_source(source: &Provenance, freq_hz: u64, rate: f64) -> Provenance {
    let mut p = source.clone();
    if let Some(c) = &mut p.channel {
        c.frequency_hz = freq_hz;
        c.sample_rate = rate;
    }
    p
}

/// The Wi-Fi channel centre (Hz) a burst at `freq_hz` belongs to, if any:
/// 2.4 GHz channels 1-14, 5 GHz channels on the 5 MHz raster.
fn wifi_channel_hz(freq_hz: f64) -> Option<u64> {
    let mhz = freq_hz / 1e6;
    let cand = if (2400.0..2500.0).contains(&mhz) {
        if mhz > 2478.0 {
            2484.0
        } else {
            2412.0 + 5.0 * ((mhz - 2412.0) / 5.0).round().clamp(0.0, 12.0)
        }
    } else if (5150.0..5900.0).contains(&mhz) {
        // 20 MHz channels: 36, 40, ... 144 on one raster, 149 ... 177 on
        // another 5 MHz up.
        let base = if mhz >= 5735.0 { 5745.0 } else { 5180.0 };
        base + 20.0 * ((mhz - base) / 20.0).round()
    } else {
        return None;
    };
    ((mhz - cand).abs() <= 3.0 && xng_wifi::channels::mhz_to_channel(cand as u32).is_some())
        .then_some(cand as u64 * 1_000_000)
}

impl FrameHandoff {
    /// `rate` = capture rate, `center_hz` = capture centre.
    pub fn new(rate: f64, center_hz: u64) -> Self {
        Self {
            rate,
            center_hz,
            wifi: Vec::new(),
            ble: Vec::new(),
            holdoff: HashMap::new(),
            samples: 0,
            stats: HandoffStats::default(),
        }
    }

    fn now_s(&self) -> f64 {
        self.samples as f64 / self.rate
    }

    /// Whether a channel `half_width_hz` either side of `freq_hz` is inside
    /// the usable part of the capture.
    fn fits(&self, freq_hz: u64, half_width_hz: f64) -> bool {
        let off = freq_hz as f64 - self.center_hz as f64;
        off.abs() + half_width_hz <= self.rate * 0.49
    }

    fn held(&self, freq_hz: u64) -> bool {
        self.holdoff.get(&freq_hz).is_some_and(|&until| self.now_s() < until)
    }

    /// Start receivers for what `bursts` show on air.
    fn note(&mut self, bursts: &[BurstFeatures]) {
        let now = self.now_s();
        for b in bursts {
            let freq = self.center_hz as f64 + b.center_offset_hz;
            // 802.11: DSSS is about 11-17 MHz at 98% power, OFDM 16-18 MHz.
            if (10e6..24e6).contains(&b.bandwidth_hz) && self.rate + 1.0 >= WIFI_RATE {
                let Some(ch) = wifi_channel_hz(freq) else { continue };
                if self.wifi.len() >= MAX_WIFI
                    || self.wifi.iter().any(|s| s.freq_hz == ch)
                    || self.held(ch)
                    || !self.fits(ch, WIFI_PASSBAND_HZ)
                {
                    continue;
                }
                let off = ch as f64 - self.center_hz as f64;
                let (Ok(ddc), Ok(dec)) =
                    (Ddc::new(self.rate, WIFI_RATE, off, WIFI_PASSBAND_HZ), RidWifiSdrDecoder::new(WIFI_RATE))
                else {
                    self.holdoff.insert(ch, f64::INFINITY);
                    continue;
                };
                tracing::debug!("drone-link: Wi-Fi burst near {:.0} MHz, starting a beacon receiver", ch as f64 / 1e6);
                self.wifi.push(WifiSlot { freq_hz: ch, ddc, dec, buf: Vec::new(), last_ok_s: now });
                self.stats.wifi_started += 1;
            } else if (0.3e6..2.5e6).contains(&b.bandwidth_hz) && (80e-6..2.5e-3).contains(&b.duration_s) {
                let Some(&ch) = BLE_ADV_HZ.iter().find(|&&c| (freq - c as f64).abs() <= 600e3) else { continue };
                if self.ble.iter().any(|s| s.freq_hz == ch)
                    || self.held(ch)
                    || !self.fits(ch, xng_mode_bluetooth::CHANNEL_PASSBAND_HZ)
                {
                    continue;
                }
                let off = ch as f64 - self.center_hz as f64;
                let Ok(dec) = RidBtChannelDecoder::new(self.rate, off, ch) else {
                    self.holdoff.insert(ch, f64::INFINITY);
                    continue;
                };
                tracing::debug!("drone-link: Bluetooth burst on {:.0} MHz, starting an advertising receiver", ch as f64 / 1e6);
                self.ble.push(BleSlot { freq_hz: ch, dec, last_ok_s: now });
                self.stats.ble_started += 1;
            }
        }
    }

    /// Feed one capture block and the bursts the link detector found in it.
    /// Returns drone messages: Remote ID and maker sightings, from Wi-Fi
    /// beacons and from Bluetooth advertisements.
    pub fn process(&mut self, iq: &[Complex<f32>], bursts: &[BurstFeatures], source: &Provenance) -> Vec<Message> {
        self.note(bursts);
        self.samples += iq.len() as u64;
        let now = self.now_s();
        let mut out = Vec::new();
        for s in &mut self.wifi {
            s.buf.clear();
            s.ddc.process(iq, &mut s.buf);
            let src = slot_source(source, s.freq_hz, WIFI_RATE);
            let (msgs, _seen, ok) = s.dec.process(&s.buf, s.freq_hz, &src);
            if ok > 0 {
                s.last_ok_s = now;
                self.stats.wifi_frames_ok += ok;
            }
            out.extend(msgs);
        }
        for s in &mut self.ble {
            let src = slot_source(source, s.freq_hz, s.dec.channel_rate());
            let (frames, rid) = s.dec.process_frames(iq, &src);
            if !frames.is_empty() {
                s.last_ok_s = now;
                self.stats.ble_frames_ok += frames.len() as u64;
            }
            out.extend(rid);
            let ble = s.dec.ble_mut();
            let noise = ble.noise_dbfs();
            for f in &frames {
                out.extend(ble.drone_sighting(f, s.freq_hz, noise, src.clone()));
            }
        }
        self.stats.messages += out.len() as u64;
        self.expire();
        out
    }

    /// Drop the receivers that have gone quiet and hold their channels off.
    fn expire(&mut self) {
        let now = self.now_s();
        let holdoff = &mut self.holdoff;
        self.wifi.retain(|s| {
            let keep = now - s.last_ok_s < WIFI_IDLE_S;
            if !keep {
                holdoff.insert(s.freq_hz, now + HOLDOFF_S);
            }
            keep
        });
        self.ble.retain(|s| {
            let keep = now - s.last_ok_s < BLE_IDLE_S;
            if !keep {
                holdoff.insert(s.freq_hz, now + HOLDOFF_S);
            }
            keep
        });
    }

    /// Decode what is pending at the end of a recording.
    pub fn finish(&mut self, source: &Provenance) -> Vec<Message> {
        let mut out = Vec::new();
        for s in &mut self.ble {
            let src = slot_source(source, s.freq_hz, s.dec.channel_rate());
            let (frames, rid) = s.dec.flush_frames(&src);
            self.stats.ble_frames_ok += frames.len() as u64;
            out.extend(rid);
            let ble = s.dec.ble_mut();
            let noise = ble.noise_dbfs();
            for f in &frames {
                out.extend(ble.drone_sighting(f, s.freq_hz, noise, src.clone()));
            }
        }
        self.stats.messages += out.len() as u64;
        out
    }

    /// Channels with a receiver running, Hz (Wi-Fi, Bluetooth).
    pub fn active(&self) -> (Vec<u64>, Vec<u64>) {
        (self.wifi.iter().map(|s| s.freq_hz).collect(), self.ble.iter().map(|s| s.freq_hz).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn burst(offset_hz: f64, bandwidth_hz: f64, duration_s: f64) -> BurstFeatures {
        BurstFeatures { center_offset_hz: offset_hz, bandwidth_hz, duration_s, ..Default::default() }
    }

    fn prov() -> Provenance {
        Provenance {
            station: xng_types::StationIdentity::new("TEST"),
            app: xng_types::AppInfo::xng(),
            sdr: None,
            channel: None,
        }
    }

    #[test]
    fn wifi_channels() {
        assert_eq!(wifi_channel_hz(2_437.4e6), Some(2_437_000_000));
        assert_eq!(wifi_channel_hz(2_411.0e6), Some(2_412_000_000));
        assert_eq!(wifi_channel_hz(2_484.5e6), Some(2_484_000_000));
        assert_eq!(wifi_channel_hz(5_680.9e6), Some(5_680_000_000));
        assert_eq!(wifi_channel_hz(5_746.0e6), Some(5_745_000_000));
        // Half way between two 5 GHz channels, and outside any band.
        assert_eq!(wifi_channel_hz(5_690.0e6), None);
        assert_eq!(wifi_channel_hz(915.0e6), None);
    }

    #[test]
    fn receivers_start_on_matching_bursts_only() {
        let mut h = FrameHandoff::new(120e6, 2_440_000_000);
        let quiet = vec![Complex::new(0.0f32, 0.0); 120_000];
        // A 1 MHz hopper away from the advertising channels, a 9 MHz video
        // downlink: neither is Wi-Fi or a Bluetooth advertisement.
        h.process(&quiet, &[burst(5e6, 1e6, 400e-6), burst(10e6, 9.5e6, 10e-3)], &prov());
        assert_eq!(h.active(), (vec![], vec![]));
        // Wi-Fi on channel 6 and a Bluetooth advertisement on 2402 MHz.
        h.process(&quiet, &[burst(-3.2e6, 16.6e6, 300e-6), burst(-38e6, 0.9e6, 300e-6)], &prov());
        assert_eq!(h.active(), (vec![2_437_000_000], vec![2_402_000_000]));
        // The same again starts nothing new.
        h.process(&quiet, &[burst(-3.0e6, 16.6e6, 300e-6)], &prov());
        assert_eq!((h.stats.wifi_started, h.stats.ble_started), (1, 1));
    }

    #[test]
    fn wifi_receivers_are_capped_and_idle_ones_dropped() {
        let mut h = FrameHandoff::new(120e6, 2_440_000_000);
        let quiet = vec![Complex::new(0.0f32, 0.0); 1200];
        let all: Vec<BurstFeatures> =
            [2412.0, 2422.0, 2432.0, 2442.0, 2452.0].iter().map(|m| burst((m - 2440.0) * 1e6, 17e6, 300e-6)).collect();
        h.process(&quiet, &all, &prov());
        assert_eq!(h.active().0.len(), MAX_WIFI);
        // Nothing decodes from silence: after the idle time they are gone
        // and the channels are left alone for a minute.
        h.samples += (6.0 * h.rate) as u64;
        h.expire();
        assert!(h.active().0.is_empty());
        h.process(&quiet, &all[..3], &prov());
        assert!(h.active().0.is_empty(), "held off after going idle");
        h.samples += (61.0 * h.rate) as u64;
        h.process(&quiet, &all[..3], &prov());
        assert_eq!(h.active().0.len(), 3, "tried again after the hold-off");
    }

    /// Remote ID over Bluetooth 4 comes through the hand-off: a synthetic
    /// Basic ID advertisement on 2402 MHz in a 4 MS/s capture.
    #[test]
    fn bluetooth_remote_id_comes_through() {
        use xng_mode_bluetooth::ble::{build_adv_pdu, demod::air_bits, PduType};
        use xng_types::MessageBody;
        // ASTM F3411 Basic ID: serial number, helicopter/multirotor.
        let mut msg = vec![0x02, 0x12];
        msg.extend_from_slice(b"XNGTEST0000000000001");
        msg.extend_from_slice(&[0, 0, 0]);
        let mut ad = vec![0x1E, 0x16, 0xFA, 0xFF, 0x0D, 0x01];
        ad.extend_from_slice(&msg);
        let pdu = build_adv_pdu(PduType::AdvNonconnInd, true, &[0xC0, 0xFF, 0xEE, 0x12, 0x34, 0x56], &ad);
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        let mut noise = |n: usize| -> Vec<Complex<f32>> {
            (0..n)
                .map(|_| {
                    seed ^= seed << 13;
                    seed ^= seed >> 7;
                    seed ^= seed << 17;
                    let a = ((seed >> 40) as f32 / (1u64 << 24) as f32) - 0.5;
                    Complex::new(a * 0.01, -a * 0.007)
                })
                .collect()
        };
        let mut iq = noise(16_000);
        iq.extend(xng_mode_bluetooth::gfsk::modulate(&air_bits(37, &pdu), 4, 0.5, 0.5));
        iq.extend(noise(16_000));
        let mut h = FrameHandoff::new(4e6, 2_402_000_000);
        let mut msgs = h.process(&iq, &[burst(0.0, 1.0e6, 376e-6)], &prov());
        msgs.extend(h.finish(&prov()));
        assert_eq!(h.active(), (vec![], vec![2_402_000_000]));
        assert_eq!(h.stats.ble_frames_ok, 1);
        let ids: Vec<String> = msgs
            .iter()
            .filter_map(|m| match &m.body {
                MessageBody::Drone { details, .. } => details["id"].as_str().map(String::from),
                _ => None,
            })
            .collect();
        assert_eq!(ids, vec!["XNGTEST0000000000001".to_string()]);
    }

    #[test]
    fn a_narrow_capture_starts_nothing() {
        // 10 MS/s cannot carry a Wi-Fi channel; 2402 MHz is outside it.
        let mut h = FrameHandoff::new(10e6, 2_440_000_000);
        let quiet = vec![Complex::new(0.0f32, 0.0); 1000];
        h.process(&quiet, &[burst(-3e6, 9.9e6, 300e-6), burst(-38e6, 0.9e6, 300e-6)], &prov());
        assert_eq!(h.active(), (vec![], vec![]));
    }

    /// Off-air recordings (airframesio/xng-corpus, `iq/drone-link`): every
    /// row's `sightings` (`protocol:manufacturer:model`) must come out of
    /// the link detector plus hand-off, and a row with none must give none.
    /// Skipped unless `XNG_CORPUS` is set and the recordings are on disk.
    #[test]
    fn corpus_recordings_are_named_through_the_handoff() {
        use std::io::Read;
        use xng_types::MessageBody;
        let Ok(root) = std::env::var("XNG_CORPUS") else {
            eprintln!("XNG_CORPUS not set: skipped");
            return;
        };
        let base = std::path::Path::new(&root).join("iq").join("drone-link");
        let Ok(manifest) = std::fs::read_to_string(base.join("manifest.jsonl")) else {
            eprintln!("no iq/drone-link/manifest.jsonl: skipped");
            return;
        };
        for line in manifest.lines().filter(|l| !l.trim().is_empty()) {
            let row: serde_json::Value = serde_json::from_str(line).unwrap();
            let file = row["file"].as_str().unwrap();
            let Some(want) = row["sightings"].as_array() else { continue };
            let mut want: Vec<String> = want.iter().filter_map(|v| v.as_str().map(String::from)).collect();
            want.sort();
            let Ok(mut f) = std::fs::File::open(base.join(file)) else {
                eprintln!("{file}: not on disk, skipped");
                continue;
            };
            // Only cs16 is read here (all the stored rows are). A row in
            // another format that expects sightings must not pass unread.
            if row["format"].as_str() != Some("cs16") {
                assert!(want.is_empty(), "{file}: expects {want:?} but this test reads cs16 only");
                continue;
            }
            let rate = row["rate"].as_f64().unwrap();
            let center = row["center"].as_f64().unwrap() as u64;
            let mut link = xng_mode_dronelink::DroneLinkDecoder::new(rate, center).unwrap();
            let mut hand = FrameHandoff::new(rate, center);
            let mut buf = vec![0u8; 4 << 18];
            let mut iq: Vec<Complex<f32>> = Vec::with_capacity(1 << 18);
            let mut msgs = Vec::new();
            loop {
                let n = f.read(&mut buf).unwrap();
                if n < 4 {
                    break;
                }
                iq.clear();
                iq.extend(buf[..n - n % 4].chunks_exact(4).map(|c| {
                    Complex::new(
                        i16::from_le_bytes([c[0], c[1]]) as f32 / 32768.0,
                        i16::from_le_bytes([c[2], c[3]]) as f32 / 32768.0,
                    )
                }));
                let mut bursts = Vec::new();
                link.process_with_bursts(&iq, Some(&mut bursts));
                msgs.extend(hand.process(&iq, &bursts, &prov()));
            }
            msgs.extend(hand.finish(&prov()));
            let mut got: Vec<String> = msgs
                .iter()
                .filter_map(|m| match &m.body {
                    MessageBody::Drone { protocol, details, .. } => Some(format!(
                        "{protocol}:{}:{}",
                        details["manufacturer"].as_str().unwrap_or("?"),
                        details["model"].as_str().unwrap_or("?")
                    )),
                    _ => None,
                })
                .collect();
            got.sort();
            got.dedup();
            eprintln!("{file}: {got:?} ({:?})", hand.stats);
            assert_eq!(got, want, "{file}");
        }
    }
}
