//! List SDRplay RSPs through the native backend, and optionally capture a
//! second from the first one: `cargo run -p xng-sdr --features sdrplay
//! --example sdrplay_probe -- [rate_hz center_hz]`.
#[cfg(feature = "sdrplay")]
fn main() {
    use xng_sdr::IqSource;
    use xng_sdr::sdrplay::{self, SdrplayConfig, SdrplayIqSource};
    match sdrplay::api_version() {
        Ok(v) => println!("SDRplay API {v:.2}"),
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    }
    let devs = sdrplay::enumerate().expect("enumerate");
    println!("{} RSP(s)", devs.len());
    for d in &devs {
        println!("  {} serial {}", d.model.name(), d.serial);
    }
    let args: Vec<f64> = std::env::args().skip(1).filter_map(|a| a.parse().ok()).collect();
    if let [rate, center] = args[..] {
        let mut src = SdrplayIqSource::open(&SdrplayConfig::new(rate, center as u64)).expect("open");
        let mut buf = vec![num_complex::Complex::new(0.0f32, 0.0); 65536];
        let (mut n, mut power) = (0usize, 0.0f64);
        let started = std::time::Instant::now();
        while started.elapsed().as_secs_f64() < 1.0 {
            let got = src.read(&mut buf).expect("read");
            power += buf[..got].iter().map(|s| f64::from(s.norm_sqr())).sum::<f64>();
            n += got;
        }
        println!(
            "{n} samples in 1 s ({:.0} S/s), mean power {:.1} dBFS, {:?}",
            n as f64 / started.elapsed().as_secs_f64(),
            10.0 * (power / n.max(1) as f64).log10(),
            src.stream_health()
        );
    }
}

#[cfg(not(feature = "sdrplay"))]
fn main() {
    eprintln!("build with --features sdrplay");
}
