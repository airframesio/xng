//! NAN Remote ID through the SDR path's OFDM receiver.
//!
//! The NAN Service Discovery Frames of the public sample capture are
//! re-modulated as 6 Mbit/s OFDM by `xng-wifi-ofdm`'s own modulator and
//! fed to the SDR decoder as IQ. This checks the plumbing from IQ to a
//! `wifi_nan` drone message. It is a loopback: the sample transmitter
//! really sent these frames at 1 Mbit/s DSSS, and the OFDM receiver has
//! not been tried on a real OFDM signal.

use num_complex::Complex;
use xng_mode_rid_wifi::RidWifiSdrDecoder;
use xng_types::{AppInfo, MessageBody, Provenance, StationIdentity};
use xng_wifi::pcap::PcapReader;
use xng_wifi_ofdm::{coding::crc32, modulate, Rate, SAMPLE_RATE};

#[test]
fn nan_frames_modulated_as_ofdm_become_drone_messages() {
    let path = format!("{}/../xng-wifi/tests/data/odid_wifi_sample.pcap", env!("CARGO_MANIFEST_DIR"));
    let mut iq: Vec<Complex<f32>> = Vec::new();
    let mut sent = 0;
    for f in PcapReader::open(path).unwrap().frames() {
        let f = f.unwrap();
        if !f.mac().is_some_and(|m| m.subtype == xng_wifi::SUBTYPE_ACTION) {
            continue;
        }
        let mut psdu = f.data.clone();
        let c = crc32(&psdu);
        psdu.extend(c.to_le_bytes());
        iq.extend(std::iter::repeat(Complex::new(0.0, 0.0)).take(2000));
        iq.extend(modulate(&psdu, Rate::from_kbps(6000).unwrap(), 0x35).iter().map(|v| v * 0.1));
        sent += 1;
    }
    iq.extend(std::iter::repeat(Complex::new(0.0, 0.0)).take(4000));
    assert_eq!(sent, 21);

    let source = Provenance {
        station: StationIdentity::new("XX-TEST-NAN"),
        app: AppInfo::xng(),
        sdr: None,
        channel: None,
    };
    let mut sdr = RidWifiSdrDecoder::new(SAMPLE_RATE).unwrap();
    sdr.set_dedup(None);
    let mut msgs = Vec::new();
    for chunk in iq.chunks(65536) {
        msgs.extend(sdr.process(chunk, 2_437_000_000, &source).0);
    }
    assert_eq!(msgs.len(), 21);
    for m in &msgs {
        let MessageBody::Drone { details: d, .. } = &m.body else { panic!("not a drone message") };
        assert_eq!(d["transport"], "wifi_nan");
        assert_eq!(d["sender"], "84:cc:a8:60:43:24");
        assert_eq!(d["link"]["phy"], "ofdm");
        assert_eq!(d["link"]["rate_kbps"], 6000);
        assert_eq!(d["link"]["nan"]["cluster_id"], "50:6f:9a:01:01:79");
        // Sent as OFDM here, so the DSSS-rate anomaly must be gone.
        assert_eq!(d["link"]["nan"]["anomalies"], serde_json::json!(["cluster_id_not_f3411"]));
    }
}
