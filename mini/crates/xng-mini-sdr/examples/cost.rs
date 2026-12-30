//! CPU cost of each mode: decodes noise and prints how long it took. Run it
//! under `valgrind --tool=callgrind` for instruction counts (see README).
use xng_mini_sdr::modes::{mode, Plan, MODES};
use xng_types::{AppInfo, Provenance, StationIdentity};

fn main() {
    let mut args = std::env::args().skip(1);
    let id = args.next().unwrap_or_else(|| "all".into());
    let secs: f64 = args.next().and_then(|s| s.parse().ok()).unwrap_or(2.0);
    let src = Provenance { station: StationIdentity::new("X"), app: AppInfo::xng(), sdr: None, channel: None };
    for m in MODES.iter().filter(|m| id == "all" || Some(m.id) == mode(&id).map(|x| x.id)) {
        let plan = Plan::new(m, &[]).unwrap();
        let mut d = plan.build(&src).unwrap_or_else(|e| panic!("{}: {e}", m.id));
        let mut s = 0x2545_f491_4f6c_dd1du64;
        let mut nx = || {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            // Sum of four bytes: near enough to Gaussian for a gate to see noise.
            let b = s.to_le_bytes();
            (b[0] as f32 + b[1] as f32 + b[2] as f32 + b[3] as f32 - 510.0) / 5100.0
        };
        let block: Vec<u8> = (0..8_192).map(|_| (127.5 + nx() * 127.5) as u8).collect();
        let n = (secs * m.rate as f64) as usize / (block.len() / 2);
        let t = std::time::Instant::now();
        let mut found = 0;
        for _ in 0..n {
            d.process(&block, &mut |_| found += 1);
        }
        let took = t.elapsed().as_secs_f64();
        println!("{:8} {:>9} S/s {} ch  {:6.1} ms per s of signal  ({found} messages from noise)", m.id, m.rate, plan.channels.len(), took * 1e3 / (n * block.len() / 2) as f64 * m.rate as f64);
    }
}
