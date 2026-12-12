//! Remote ID straight from SDR IQ: the LE 1M receiver of `xng-mode-bluetooth`
//! in front of this crate's Remote ID layer. One decoder listens on one
//! Bluetooth channel, normally a primary advertising channel (2402, 2426 or
//! 2480 MHz), which is where Bluetooth 4 legacy Remote ID is sent.

use crate::adv::{Advertisement, Origin, Phy};
use crate::decoder::RidBtDecoder;
use crate::ll::parse_adv_pdu;
use crate::receiver::ReceiverStats;
use chrono::Utc;
use num_complex::Complex;
use xng_mode_bluetooth::ble::{self, AdvReport};
use xng_mode_bluetooth::BleChannelDecoder;
use xng_types::{Message, Provenance};

pub use xng_mode_bluetooth::{channel_rate_for, CHANNEL_PASSBAND_HZ};

fn phy(p: ble::Phy) -> Phy {
    match p {
        ble::Phy::Le1M => Phy::Le1M,
        ble::Phy::Le2M => Phy::Le2M,
        ble::Phy::LeCodedS2 => Phy::CodedS2,
        ble::Phy::LeCodedS8 => Phy::CodedS8,
    }
}

/// View a link-layer advertising report as an [`Advertisement`]. `time` is
/// the receive time in Unix seconds. Returns `None` for PDUs that carry no
/// advertising data (scan and connect requests).
pub fn advertisement_from_report(report: &AdvReport, time: Option<f64>) -> Option<Advertisement> {
    let base = |sender, legacy, adi, adv_data| Advertisement {
        time,
        sender,
        sender_random: report.tx_add,
        legacy,
        phy: phy(report.phy),
        channel: Some(report.channel),
        rssi_dbm: report.rssi_db,
        crc_ok: report.crc_ok,
        adi,
        origin: Origin::LinkLayer,
        adv_data,
    };
    if report.pdu_type.carries_adv_data() && report.adv_addr.is_some() {
        return Some(base(report.adv_addr, true, None, report.adv_data.clone()));
    }
    // Extended advertising PDUs come through with only the raw PDU.
    let p = parse_adv_pdu(&report.pdu)?;
    (!p.legacy).then(|| base(p.adv_a, false, p.adi, p.adv_data))
}

/// Remote ID receiver for one Bluetooth channel of an SDR capture.
pub struct RidBtChannelDecoder {
    ble: BleChannelDecoder,
    rid: RidBtDecoder,
}

impl RidBtChannelDecoder {
    /// * `input_rate`: capture rate, at least 2 MS/s.
    /// * `freq_offset_hz`: channel centre relative to the capture centre.
    /// * `channel_freq_hz`: the channel's carrier, one of the 40 BLE channels.
    pub fn new(input_rate: f64, freq_offset_hz: f64, channel_freq_hz: u64) -> Result<Self, String> {
        Ok(Self {
            ble: BleChannelDecoder::new(input_rate, freq_offset_hz, channel_freq_hz)?,
            rid: RidBtDecoder::new(),
        })
    }

    pub fn channel_rate(&self) -> f64 {
        self.ble.channel_rate()
    }

    pub fn level_dbfs(&self) -> f32 {
        self.ble.level_dbfs()
    }

    /// Advertising packets seen on the channel (any content, any CRC).
    pub fn packets_seen(&self) -> u64 {
        self.ble.frames_seen
    }

    pub fn stats(&self) -> ReceiverStats {
        self.rid.stats()
    }

    /// Feed capture IQ; returns the drone messages decoded from it.
    pub fn process(&mut self, iq: &[Complex<f32>], source: &Provenance) -> Vec<Message> {
        self.process_frames(iq, source).1
    }

    /// Decode what is pending at the end of a recording.
    pub fn flush(&mut self, source: &Provenance) -> Vec<Message> {
        self.flush_frames(source).1
    }

    /// As [`process`](Self::process), also returning every advertising
    /// packet that passed its CRC, for callers that look at more than
    /// Remote ID (the drone-link hand-off names drones by device name).
    pub fn process_frames(
        &mut self,
        iq: &[Complex<f32>],
        source: &Provenance,
    ) -> (Vec<xng_mode_bluetooth::BleFrame>, Vec<Message>) {
        let frames = self.ble.process(iq);
        let msgs = self.collect(&frames, source);
        (frames, msgs)
    }

    /// As [`flush`](Self::flush), also returning the packets.
    pub fn flush_frames(&mut self, source: &Provenance) -> (Vec<xng_mode_bluetooth::BleFrame>, Vec<Message>) {
        let frames = self.ble.flush();
        let msgs = self.collect(&frames, source);
        (frames, msgs)
    }

    /// The link-layer receiver underneath.
    pub fn ble_mut(&mut self) -> &mut BleChannelDecoder {
        &mut self.ble
    }

    fn collect(
        &mut self,
        frames: &[xng_mode_bluetooth::BleFrame],
        source: &Provenance,
    ) -> Vec<Message> {
        let now = Utc::now();
        // A sample clock, so that frames keep their spacing however the
        // capture is chunked (the counter and duplicate logic use it).
        let rate = self.ble.channel_rate();
        frames
            .iter()
            .filter_map(|f| {
                let t = f.sample_index as f64 / rate;
                let adv = advertisement_from_report(&f.report, Some(t))?;
                let frame = self.rid.receiver_push(&adv)?;
                let mut msg = self.rid.decode(&frame_at(frame, None), now, source)?;
                msg.signal.snr_db = f.snr_db;
                msg.signal.freq_skew_hz = Some(f.freq_offset_hz);
                msg.decode.fec_corrected = (f.repaired_bits > 0).then_some(f.repaired_bits as u32);
                Some(msg)
            })
            .collect()
    }
}

/// The sample clock is not wall time: hand the decoder a frame without one so
/// the message is stamped with the current time.
fn frame_at(
    mut frame: crate::receiver::RidBtFrame,
    time: Option<f64>,
) -> crate::receiver::RidBtFrame {
    frame.time = time;
    frame
}
