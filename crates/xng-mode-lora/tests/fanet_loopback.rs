//! FANET (sync 0xF1, SF7) through the channel decoder an ADS-L channel runs.
use num_complex::Complex;
use xng_mode_lora::coding::CodingParams;
use xng_mode_lora::fanet;
use xng_mode_lora::modulate::{modulate, TxParams};
use xng_types::Mode;

fn frames_at(carrier_hz: f64, bw_hz: f64) -> Vec<xng_mode_lora::MeshFrame> {
    let payload = fanet::encode_tracking(0x07, 0x4321, 47.0, 8.0, 1, 2300, 40.0, 1.5, 90.0);
    let tx = TxParams {
        coding: CodingParams {
            sf: 7,
            cr: 1,
            ldro: false,
        },
        bw_hz,
        preamble: 12,
        sync_word: fanet::SYNC_WORD,
    };
    let mut x = vec![Complex::new(0.0f32, 0.0); 3000];
    x.extend(modulate(&payload, &tx, 2, 1500.0, 0.0));
    x.extend(vec![Complex::new(0.0f32, 0.0); 8 << 7 << 2]);
    let mut d = xng_mode_lora::fanet_decoder(bw_hz * 2.0, 0.0, carrier_hz)
        .expect("FANET channel")
        .expect("decoder");
    let mut out = Vec::new();
    for c in x.chunks(4096) {
        out.extend(d.process(c));
    }
    out
}

#[test]
fn eu_and_us_channels_decode() {
    for (carrier, bw) in [
        (fanet::EU_FREQ_HZ, fanet::EU_BW_HZ),
        (fanet::US_FREQ_HZ, fanet::US_BW_HZ),
    ] {
        let f = frames_at(carrier, bw);
        assert_eq!(f.len(), 1, "carrier {carrier}");
        assert_eq!(f[0].mode, Mode::AdsL);
        assert_eq!(f[0].kind, "tracking");
        assert_eq!(f[0].details["address"], "07:4321");
        assert_eq!(f[0].details["altitude_m"], 2300.0);
    }
}

#[test]
fn other_frequencies_have_no_fanet() {
    assert!(xng_mode_lora::fanet_decoder(500e3, 0.0, 869.525e6).is_none());
}
