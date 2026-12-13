//! Packets printed in the Siemens Airlink base communications manual
//! (COM-00-21-02): one code line indication, one control and one
//! acknowledgement, as hex dumps of real traffic.

use xng_mode_atcs::decode_app;
use xng_mode_atcs::spec200::decode_datagram;

fn hex(s: &str) -> Vec<u8> {
    s.split_whitespace()
        .map(|b| u8::from_str_radix(b, 16).unwrap())
        .collect()
}

#[test]
fn indication_version_4() {
    let d = decode_datagram(&hex(
        "68 00 68 00 E0 76 2A AA 2A 14 A1 A2 00 68 02 02 12 8B 04 01 00 08 B4",
    ))
    .unwrap();
    assert_eq!(d.kind, "data");
    assert!(d.destination.is_none());
    let source = d.source.as_ref().unwrap();
    assert_eq!(source.digits, "76200020140102");
    assert_eq!(source.dotted(), "7.620.002.014.01.02");
    let a = decode_app(&d.user_data).unwrap();
    assert_eq!(a.message_number, 52);
    assert_eq!(a.label.to_string(), "9.2.11");
    assert_eq!(a.version, Some(4));
    let c = a.code_line.unwrap();
    assert_eq!(c.kind, "indication");
    assert_eq!(c.bytes, vec![0xB4]);
    assert_eq!(c.bit_count, 8);
    assert_eq!(c.bits_set, vec![2, 4, 5, 7]);
    assert_eq!(c.address, None);
}

#[test]
fn control_with_code_line_address() {
    let d = decode_datagram(&hex(
        "64 00 02 00 AE 76 2A AA 2A A1 A1 A2 26 2A A2 5A A2 00 \
         0E 02 02 12 01 03 01 02 08 00 04",
    ))
    .unwrap();
    assert_eq!(d.destination.as_ref().unwrap().digits, "76200020010102");
    assert_eq!(d.source.as_ref().unwrap().digits, "2620025002");
    let a = decode_app(&d.user_data).unwrap();
    assert_eq!((a.message_number, a.version), (7, Some(3)));
    assert_eq!(a.label.name(), Some("code line control"));
    let c = a.code_line.unwrap();
    assert_eq!(c.kind, "control");
    assert_eq!(c.address, Some(1));
    assert_eq!(c.bytes, vec![0x00, 0x04]);
    assert_eq!(c.bit_count, 16);
    assert_eq!(c.bits_set, vec![10]);
}

#[test]
fn acknowledgement() {
    let d = decode_datagram(&hex("38 6A 0E 76 2A AA 2A 14 A1 A2")).unwrap();
    assert_eq!(d.kind, "ack");
    assert_eq!(d.recv_seq, 53);
    assert!(d.source.is_none());
    assert_eq!(d.destination.unwrap().digits, "76200020140102");
}

/// From the trace example in the Siemens Office Communications Gateway
/// manual (COM-00-19-01, 2023): an indication from wayside 114016 as
/// logged by the gateway, without the gateway's own wrapper octets.
#[test]
fn gateway_log_indication() {
    let d = decode_datagram(&hex(
        "28 48 76 FE EA 26 2A A1 51 14 76 2A 11 4A 16 A2 A2 00 \
         0C 02 02 12 8B 03 00 09 08 01 00 00 02 00 08 00 00 00",
    ))
    .unwrap();
    assert_eq!(
        (d.channel_group, d.send_seq, d.recv_seq),
        (8, Some(59), 127)
    );
    assert_eq!(d.destination.as_ref().unwrap().dotted(), "2.620.01.5114");
    assert_eq!(d.source.as_ref().unwrap().dotted(), "7.620.114.016.02.02");
    let a = decode_app(&d.user_data).unwrap();
    assert_eq!((a.message_number, a.version), (6, Some(3)));
    let c = a.code_line.unwrap();
    assert_eq!(c.kind, "indication");
    assert_eq!((c.address, c.bit_count), (Some(0), 72));
    assert_eq!(c.bits_set, vec![0, 25, 43]);
}

#[test]
fn siemens_labels() {
    use xng_mode_atcs::Label;
    assert_eq!(
        Label::from_octets(0x04, 0xE0).name(),
        Some("Siemens cluster controller local status reply")
    );
    assert_eq!(Label::from_octets(0x04, 0xEE).to_string(), "2.3.46");
    assert_eq!(Label::from_octets(0x04, 0xF6).to_string(), "2.3.54");
    assert_eq!(Label::from_octets(0xD7, 0x02).to_string(), "107.4.2");
}

/// Frames printed on the Rail Watch Monitor page (rxatcs -d output):
/// address type, pad count, block count and header CRC as xng reads them.
/// The page's example datagrams do not pass their own CRC (two lines carry
/// the same CRC over different octets), so only the header is checked.
#[test]
fn rail_watch_frame_header() {
    use xng_mode_atcs::radio::crc16_x25;
    let f = hex("05 2c 03 79 47 38 76 0e 78 aa 97 8a a6 a2 a2 1e 58");
    assert_eq!(crc16_x25(&f[..3]), u16::from_le_bytes([f[3], f[4]]));
    assert_eq!(f[2] as usize * 60 - f[1] as usize, f.len() * 8);
    let d = decode_datagram(&f[5..15]).unwrap();
    assert_eq!((d.kind, d.recv_seq), ("ack", 59));
    assert_eq!(d.destination.unwrap().digits.len(), 14);
}
