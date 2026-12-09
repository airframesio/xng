//! Prints Bluetooth Classic test packets as bit strings, one per line:
//! `name lap uap clk6 type bits`. `bench/bluetooth/check_libbtbb.py` feeds
//! them to libbtbb to confirm that an independent implementation reads
//! xng's encoding the same way.

use xng_mode_bluetooth::classic::{encode_packet, id_packet, Fhs, Header, Payload, GIAC_LAP};

fn show(name: &str, lap: u32, uap: u8, clk6: u8, ptype: u8, bits: &[u8]) {
    let s: String = bits.iter().map(|&b| if b != 0 { '1' } else { '0' }).collect();
    println!("{name} {lap:06x} {uap:02x} {clk6:02x} {ptype} {s}");
}

fn main() {
    show("id_giac", GIAC_LAP, 0, 0, 255, &id_packet(GIAC_LAP));
    show("id_lap", 0x5F2A1C, 0, 0, 255, &id_packet(0x5F2A1C));
    let h = |t: u8, lt: u8| Header { lt_addr: lt, packet_type: t, flow: true, arqn: false, seqn: true };
    for (i, (lap, uap, clk6)) in [(0x5F2A1Cu32, 0x4Eu8, 0x2Bu8), (0xC0FFEE, 0xA7, 0x00), (0x000001, 0x00, 0x3F)]
        .into_iter()
        .enumerate()
    {
        show(&format!("null_{i}"), lap, uap, clk6, 0, &encode_packet(lap, uap, clk6, h(0, 1), &Payload::None));
        show(&format!("poll_{i}"), lap, uap, clk6, 1, &encode_packet(lap, uap, clk6, h(1, 2), &Payload::None));
        let data: Vec<u8> = (0..17u8).map(|x| x.wrapping_mul(37).wrapping_add(i as u8)).collect();
        show(
            &format!("dm1_{i}"),
            lap,
            uap,
            clk6,
            3,
            &encode_packet(lap, uap, clk6, h(3, 3), &Payload::Acl { llid: 2, data: data.clone() }),
        );
        let mut d27 = data.clone();
        d27.extend([9u8; 10]);
        show(
            &format!("dh1_{i}"),
            lap,
            uap,
            clk6,
            4,
            &encode_packet(lap, uap, clk6, h(4, 4), &Payload::Acl { llid: 1, data: d27 }),
        );
        let fhs = Fhs {
            lap: 0x60_1F2A ^ i as u32,
            uap: 0x60,
            nap: 0x0C9A,
            eir: false,
            sr: 1,
            class_of_device: 0x5A_020C,
            lt_addr: 1,
            clk27_2: 0x123_4567,
            page_scan_mode: 0,
        };
        show(&format!("fhs_{i}"), lap, uap, clk6, 2, &encode_packet(lap, uap, clk6, h(2, 0), &Payload::Fhs(fhs)));
    }
}
