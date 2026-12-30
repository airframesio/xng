//! Aero at 10.5 kbit/s on its own. xng's channel decoder tries this and both
//! low rates together until one works, which is more than a core can do. The
//! chain is the same as in there.

use crate::modes::Iq;
use xng_mode_aero::{oqpsk, su, AeroChannel, AeroEvent};
use xng_types::Mode;

pub struct AeroHr {
    demod: oqpsk::OqpskDemod,
    framer: oqpsk::HrFramer,
    bits: Vec<(f32, u8)>,
}

impl Default for AeroHr {
    fn default() -> Self {
        Self { demod: oqpsk::OqpskDemod::new(oqpsk::CHANNEL_RATE_HR), framer: oqpsk::HrFramer::new(), bits: Vec::new() }
    }
}

impl AeroHr {
    pub fn process(&mut self, iq: &[Iq]) -> Vec<AeroEvent> {
        self.bits.clear();
        self.demod.process(iq, &mut self.bits);
        let mut users = Vec::new();
        for &(soft, hard) in &self.bits {
            self.framer.push(soft, hard, &mut users);
        }
        let from_user = users.into_iter().map(|u| (su::parse_acars(&u.data), u, None));
        let from_signal = self.framer.su_events.drain(..).map(|a| {
            let user = su::AeroUserData {
                aes_id: a["aes_id"].as_str().unwrap_or("").to_owned(),
                ges_id: a["ges_id"].as_u64().unwrap_or(0) as u8,
                qno: 0,
                refno: 0,
                data: Vec::new(),
            };
            (None, user, Some(a))
        });
        let satellite = self.framer.resolver.details();
        from_user
            .chain(from_signal)
            .map(|(acars, user, su_event)| AeroEvent {
                user,
                acars,
                bit_rate: oqpsk::BIT_RATE,
                su_event,
                mode: Mode::AeroL,
                channel: AeroChannel::PChannel,
                frame_header: self.framer.last_header,
                satellite: satellite.clone(),
                fec_corrected: self.framer.last_fec_corrected,
                lock: None,
            })
            .collect()
    }

    pub fn level_dbfs(&self) -> f32 {
        self.demod.level_dbfs()
    }
}
