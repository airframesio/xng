//! ACARS false-accept and yield harness for the full receive path.
//!
//! Each trial sends random messages (random tail, label, message number and
//! text) and checks every CRC-valid frame the decoder emits against what was
//! sent: one that matches none of them is a false accept.
//!
//! * `collide` — two aircraft: a second burst up to 10 dB weaker, starting
//!   anywhere inside the first, with a random carrier phase.
//! * `lowsnr` — one burst, noise sigma 0.29–0.52 per component against a 0.5
//!   carrier.
//!
//! ```bash
//! cargo run --release -p xng-mode-acars --example acars_fa -- collide 100000 2
//! TS_RETRY=0 cargo run --release -p xng-mode-acars --example acars_fa -- lowsnr 100000
//! ```
//!
//! Arguments: scenario, trial count (default 1000), seed (default 1).
//! `TS_RETRY=0` turns off the timing retry; `TS_SHOW=1` prints each false
//! accept.
use num_complex::Complex;
use xng_mode_acars::modulate::{burst_iq, frame_octets, FrameSpec};
use xng_mode_acars::AcarsChannelDecoder;

const FS: f64 = 24_000.0;

struct Rng(u64);
impl Rng {
    fn u64(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn f(&mut self) -> f32 {
        (self.u64() as f64 / u64::MAX as f64) as f32
    }
    fn sym(&mut self) -> f32 {
        self.f() * 2.0 - 1.0
    }
    fn pick(&mut self, s: &[u8]) -> char {
        s[(self.u64() % s.len() as u64) as usize] as char
    }
}

struct Msg {
    tail: String,
    label: String,
    msg_num: String,
    flight: String,
    text: String,
    block: char,
}

const ALNUM: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
const TEXT: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789 ,./-:+";
const LABELS: [&str; 8] = ["H1", "_d", "Q0", "5Z", "SA", "B6", "10", "80"];

fn rand_msg(r: &mut Rng) -> Msg {
    let tail = format!("N{}{}{}{}", r.pick(b"123456789"), r.pick(b"0123456789"), r.pick(b"0123456789"), r.pick(ALNUM));
    let label = LABELS[(r.u64() % 8) as usize].to_string();
    let msg_num = format!("{}{}{}{}", r.pick(b"MDS"), r.pick(b"0123456789"), r.pick(b"0123456789"), r.pick(b"ABCDEFGHIJ"));
    let flight = format!("{}{}{}{}{}{}", r.pick(b"AUDWS"), r.pick(b"AUDWS"), r.pick(b"0123456789"), r.pick(b"0123456789"), r.pick(b"0123456789"), r.pick(b"0123456789"));
    let len = 10 + (r.u64() % 180) as usize;
    let text: String = (0..len).map(|_| r.pick(TEXT)).collect();
    Msg { tail, label, msg_num, flight, text, block: r.pick(b"0123456789") }
}

fn spec(m: &Msg) -> FrameSpec<'_> {
    FrameSpec {
        mode: '2',
        tail: &m.tail,
        ack: None,
        label: &m.label,
        block_id: m.block,
        msg_num: Some(&m.msg_num),
        flight: Some(&m.flight),
        text: &m.text,
        etb: false,
    }
}

/// Good only if every transmitted octet came back, mode to BCS: a CRC-valid
/// frame that differs anywhere (block id, ack, terminator) is a false accept.
fn matches(f: &xng_mode_acars::frame::AcarsFrame, m: &Msg) -> bool {
    f.raw == frame_octets(&spec(m))
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let scen = a.get(1).cloned().unwrap_or("collide".into());
    let trials: u64 = a.get(2).and_then(|v| v.parse().ok()).unwrap_or(1000);
    let seed: u64 = a.get(3).and_then(|v| v.parse().ok()).unwrap_or(1);
    let retry = std::env::var("TS_RETRY").as_deref() != Ok("0");
    let (mut sent, mut good, mut false_acc, mut fa_fixed) = (0usize, 0usize, 0usize, Vec::new());
    for t in 0..trials {
        let mut r = Rng(0x9E37_79B9_7F4A_7C15u64.wrapping_mul(t + 1 + seed * 1_000_003) | 1);
        let m1 = rand_msg(&mut r);
        let m2 = rand_msg(&mut r);
        let mut msgs = vec![&m1];
        let lead = 4_800 + (r.u64() % 240) as usize;
        let mut iq;
        let k;
        if scen == "collide" {
            let f1 = (r.sym() * 400.0) as f64;
            let f2 = (r.sym() * 400.0) as f64;
            let b1 = burst_iq(&spec(&m1), FS, f1, 0.5);
            // Second aircraft 0..10 dB weaker, starting anywhere inside the first.
            let rel_db = r.f() * 10.0;
            let amp2 = 0.5 * 10f32.powf(-rel_db / 20.0);
            let b2 = burst_iq(&spec(&m2), FS, f2, amp2);
            let start2 = (r.f() * b1.len() as f32 * 0.9) as usize;
            let total = (start2 + b2.len()).max(b1.len());
            iq = vec![Complex::new(0.0f32, 0.0); lead + total + 4_800];
            for (i, s) in b1.iter().enumerate() {
                iq[lead + i] += *s;
            }
            // Random carrier phase for the second burst.
            let ph = Complex::from_polar(1.0f32, r.f() * std::f32::consts::TAU);
            for (i, s) in b2.iter().enumerate() {
                iq[lead + start2 + i] += *s * ph;
            }
            msgs.push(&m2);
            k = 0.08; // ~20 dB on the stronger burst
        } else {
            let b1 = burst_iq(&spec(&m1), FS, (r.sym() * 400.0) as f64, 0.5);
            iq = vec![Complex::new(0.0f32, 0.0); lead];
            iq.extend(b1);
            iq.extend(vec![Complex::new(0.0f32, 0.0); 4_800]);
            // sigma 0.29..0.52 per component against a 0.5 carrier.
            k = 0.5 + r.f() * 0.4;
        }
        for s in &mut iq {
            *s += Complex::new(r.sym(), r.sym()) * k;
        }
        let mut d = AcarsChannelDecoder::new(FS, 0.0).unwrap();
        d.hold_squelch_open(true);
        d.set_timing_retry(retry);
        sent += msgs.len();
        let mut got: Vec<_> = iq.chunks(1024).flat_map(|c| d.process(c)).collect();
        got.extend(d.finish());
        for f in got {
            if !f.crc_ok {
                continue;
            }
            if msgs.iter().any(|m| matches(&f, m)) {
                good += 1;
            } else {
                false_acc += 1;
                fa_fixed.push(f.fixed_bits);
                if std::env::var("TS_SHOW").is_ok() {
                    eprintln!("FA trial={t} fixed={} tail={:?} label={} text={:?}", f.fixed_bits, f.tail, f.label, &f.text[..f.text.len().min(40)]);
                }
            }
        }
    }
    fa_fixed.sort();
    println!("{scen} trials={trials} sent={sent} good={good} false={false_acc} fixed_bits_of_false={fa_fixed:?}");
}
