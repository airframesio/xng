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
