//! Decode "<ASN.1 type> <hex>" lines with the ATN PER decoder and print the
//! value as JSON (`null` when it does not decode completely). Used to compare
//! the decoder with other ASN.1 runtimes on the same input.

use std::io::BufRead;

fn main() {
    for line in std::io::stdin().lock().lines() {
        let line = line.expect("read stdin");
        let mut parts = line.split_whitespace();
        let (Some(name), hex) = (parts.next(), parts.next().unwrap_or("")) else {
            println!("null");
            continue;
        };
        let bytes: Vec<u8> = (0..hex.len() / 2)
            .filter_map(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).ok())
            .collect();
        let v = xng_mode_vdl2::asn1per::decode_complete(name, &bytes);
        println!("{}", v.unwrap_or(serde_json::Value::Null));
    }
}
