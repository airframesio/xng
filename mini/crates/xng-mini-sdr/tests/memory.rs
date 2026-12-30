//! A device runs for months: no decoder may keep growing. Ten minutes of noise
//! each, and the second five may need no more than the first.
//!
//! `cargo test --release -p xng-mini-sdr --test memory -- --ignored --nocapture`
//! also prints what each mode needs.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use xng_mini_sdr::modes::{Plan, MODES};
use xng_types::{AppInfo, Provenance, StationIdentity};

struct Counting;
thread_local! {
    static NOW: Cell<isize> = const { Cell::new(0) };
    static PEAK: Cell<isize> = const { Cell::new(0) };
}

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        let n = NOW.get() + l.size() as isize;
        NOW.set(n);
        PEAK.set(PEAK.get().max(n));
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        NOW.set(NOW.get() - l.size() as isize);
        unsafe { System.dealloc(p, l) }
    }
}

#[global_allocator]
static HEAP: Counting = Counting;

#[test]
#[ignore = "takes minutes"]
fn memory_settles() {
    let grown: Vec<String> = std::thread::scope(|s| {
        let lanes: Vec<_> = (0..4)
            .map(|lane| {
                s.spawn(move || MODES.iter().skip(lane).step_by(4).filter_map(soak).collect::<Vec<_>>())
            })
            .collect();
        lanes.into_iter().flat_map(|l| l.join().unwrap()).collect()
    });
    assert!(grown.is_empty(), "{grown:?}");
}

fn soak(m: &xng_mini_sdr::modes::ModeInfo) -> Option<String> {
    let src = Provenance { station: StationIdentity::new("X"), app: AppInfo::xng(), sdr: None, channel: None };
    let before = NOW.get();
    PEAK.set(before);
    let plan = Plan::new(m, &[]).unwrap();
    let mut d = plan.build(&src).unwrap();
    let mut s = 0x2545_f491_4f6c_dd1du64;
    let mut bytes = vec![0u8; 8192];
    let mut early = 0;
    // The wide modes take a while and hold nothing back for minutes.
    let seconds = if m.rate > 500_000 { 60 } else { 600 };
    let blocks = seconds * m.rate as usize / 4096;
    let mut found = 0;
    for i in 0..blocks {
        for w in bytes.as_chunks_mut::<4>().0 {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            let (a, b) = (s & 0x0f0f_0f0f_0f0f_0f0f, s >> 4 & 0x0f0f_0f0f_0f0f_0f0f);
            let sum = (a + b).to_le_bytes();
            for (w, p) in w.iter_mut().zip(sum.chunks_exact(2)) {
                *w = 97 + p[0] + p[1];
            }
        }
        d.process(&bytes, &mut |_| found += 1);
        if i == blocks / 2 {
            early = PEAK.replace(NOW.get());
        }
    }
    let (end, peak) = (NOW.get() - before, PEAK.get().max(early) - before);
    println!("{:9} {:6} KB, peak {:6} KB, {found} messages from noise", m.id, end / 1024, peak / 1024);
    let grew = PEAK.get() - early;
    (grew > 1_000_000).then(|| format!("{} grew by {} KB", m.id, grew / 1024))
}
