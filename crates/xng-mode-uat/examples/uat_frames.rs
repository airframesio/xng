//! Decode dump978 raw frame lines (`-<hex>;` / `+<hex>;`, corrected payloads
//! without parity) and print each as JSON, or with `--nexrad` print the
//! radar blocks in the line format of dump978's legacy `extract_nexrad`:
//! `NEXRAD <Regional|CONUS> HH:MM <scale> <north'> <west'> <height'> <width'> <bins>`
//! (arcminutes, west edge 0..360° east).
//!
//! Usage: uat_frames FRAMES.txt [--nexrad]

use xng_mode_uat::{UatDownlink, UatUplink};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let text = std::fs::read_to_string(
        args.first()
            .expect("usage: uat_frames FRAMES.txt [--nexrad]"),
    )
    .expect("read frames");
    let nexrad = args.iter().any(|a| a == "--nexrad");
    for line in text.lines() {
        let Some(sign) = line.chars().next() else {
            continue;
        };
        let hex = line[1..].split(';').next().unwrap_or("");
        let Some(bytes) = (0..hex.len() / 2)
            .map(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).ok())
            .collect::<Option<Vec<u8>>>()
        else {
            continue;
        };
        match sign {
            '-' if !nexrad => {
                if let Ok(d) = UatDownlink::decode(&bytes) {
                    println!("{}", d.to_json());
                }
            }
            '+' => {
                let Ok(u) = UatUplink::decode(&bytes) else {
                    continue;
                };
                if !nexrad {
                    println!("{}", u.to_json());
                    continue;
                }
                for p in u.info_frames.iter().filter_map(|f| f.fisb.as_ref()) {
                    let Some(n) = &p.nexrad else { continue };
                    for b in &n.blocks {
                        let west = if b.west < 0.0 { b.west + 360.0 } else { b.west };
                        let fill = n.fill.to_string().repeat(128);
                        println!(
                            "NEXRAD {} {:02}:{:02} {} {:.0} {:.0} {:.0} {:.0} {}",
                            if n.coverage == "conus" {
                                "CONUS"
                            } else {
                                "Regional"
                            },
                            p.time.hours,
                            p.time.minutes,
                            n.scale,
                            b.north * 60.0,
                            west * 60.0,
                            b.height * 60.0,
                            b.width * 60.0,
                            b.bins.as_deref().unwrap_or(&fill)
                        );
                    }
                }
            }
            _ => {}
        }
    }
}
