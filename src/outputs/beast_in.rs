//! Beast TCP client: read a remote feed (dump1090/readsb, port 30005) and
//! decode it into messages.

use std::time::{Duration, Instant};
use tokio::io::AsyncReadExt;
use tokio::net::TcpStream;
use xng_mode_adsb::{to_message, AdsbDecoder};
use xng_types::{AppInfo, Message, Provenance, StationIdentity};

pub(crate) struct Feed {
    decoder: AdsbDecoder,
    source: Provenance,
    /// Bytes of an unfinished frame.
    buf: Vec<u8>,
    /// Frames of any type parsed on this connection, decodable or not.
    frames: u64,
}

impl Feed {
    pub(crate) fn new(station: &str) -> Feed {
        Feed {
            // The sample rate only matters for IQ input, which is never fed here.
            decoder: AdsbDecoder::new(2_000_000.0).expect("2 MS/s is a supported rate"),
            source: Provenance {
                station: StationIdentity::new(station),
                app: AppInfo::xng(),
                sdr: None,
                channel: None,
            },
            buf: Vec::new(),
            frames: 0,
        }
    }

    /// Drop partial bytes (new connection), keeping the decoder state.
    pub(crate) fn reset(&mut self) {
        self.buf.clear();
        self.frames = 0;
    }

    pub(crate) fn push(&mut self, chunk: &[u8], now_secs: f64) -> Vec<Message> {
        self.buf.extend_from_slice(chunk);
        let mut out = Vec::new();
        let mut at = 0;
        'frames: loop {
            let Some(skip) = self.buf[at..].iter().position(|&b| b == 0x1a) else {
                at = self.buf.len();
                break;
            };
            at += skip;
            let Some(&kind) = self.buf.get(at + 1) else { break };
            let len = match kind {
                b'1' => 2,
                b'2' => 7,
                b'3' => 14,
                0x1a => {
                    at += 2; // an escaped byte, not a frame start
                    continue;
                }
                _ => {
                    at += 1;
                    continue;
                }
            };
            // 6 timestamp bytes (unused), 1 signal byte, payload.
            let mut body = [0u8; 21];
            let mut end = at + 2;
            for slot in &mut body[..7 + len] {
                let Some(&b) = self.buf.get(end) else { break 'frames };
                if b == 0x1a {
                    match self.buf.get(end + 1) {
                        Some(0x1a) => end += 1,
                        Some(_) => {
                            at = end; // lone 0x1a: a new frame cut this one off
                            continue 'frames;
                        }
                        None => break 'frames,
                    }
                }
                *slot = b;
                end += 1;
            }
            at = end;
            self.frames += 1;
            let sig = body[6];
            let level = if sig == 0 { -50.0 } else { 20.0 * (f32::from(sig) / 255.0).log10() };
            // Mode A/C has a length `process_frame` rejects.
            for frame in self.decoder.process_frame(&body[7..7 + len], now_secs, level) {
                let mut msg = to_message(&frame, 1_090_000_000, self.source.clone());
                // Beast carries no noise floor, and its timestamp is not ours.
                msg.signal.noise_db = None;
                msg.signal.snr_db = None;
                msg.signal.rx_ticks_12mhz = None;
                out.push(msg);
            }
        }
        self.buf.drain(..at);
        out
    }
}

/// `HOST:PORT` for `--beast-in`, checked without resolving the name.
pub fn check_addr(addr: &str) -> Result<String, String> {
    let ok = addr.rsplit_once(':').is_some_and(|(host, port)| {
        let host_ok = if host.starts_with('[') {
            addr.parse::<std::net::SocketAddrV6>().is_ok()
        } else {
            !host.is_empty() && !host.contains(':')
        };
        host_ok && port.parse::<u16>().is_ok_and(|p| p != 0)
    });
    ok.then(|| addr.to_owned()).ok_or_else(|| format!("expected HOST:PORT, got {addr:?}"))
}

/// Whether a connection that has sent `bytes` over `age` without one frame
/// is talking some other protocol (SBS, raw AVR).
fn not_beast(bytes: usize, age: Duration) -> bool {
    bytes >= 64 * 1024 || age >= Duration::from_secs(30)
}

/// Feed `sink` from the Beast server at `addr`, reconnecting forever. A
/// connection that stays silent for `idle` is dropped.
pub(crate) async fn run(
    addr: String,
    station: String,
    idle: Duration,
    retry: Duration,
    mut sink: impl FnMut(Message) + Send,
) {
    let mut feed = Feed::new(&station);
    let clock = Instant::now();
    let mut chunk = [0u8; 4096];
    // Each warning is given once per outage, and only a frame ends one.
    let (mut warned_lost, mut warned_not_beast) = (false, false);
    loop {
        let connect = tokio::time::timeout(Duration::from_secs(10), TcpStream::connect(&addr));
        let why = match connect.await {
            Ok(Ok(mut sock)) => {
                let (mut live, mut bytes, mut first) = (false, 0, None);
                loop {
                    match tokio::time::timeout(idle, sock.read(&mut chunk)).await {
                        Ok(Ok(0)) => break "closed by peer".to_owned(),
                        Ok(Ok(n)) => {
                            let msgs = feed.push(&chunk[..n], clock.elapsed().as_secs_f64());
                            // An accept, or bytes from the wrong port, prove nothing.
                            if !live && feed.frames > 0 {
                                tracing::info!(%addr, "Beast input connected");
                                (live, warned_lost, warned_not_beast) = (true, false, false);
                            } else if !live {
                                bytes += n;
                                let age = first.get_or_insert_with(Instant::now).elapsed();
                                if !warned_not_beast && not_beast(bytes, age) {
                                    tracing::warn!("receiving data from {addr} but no Beast frames - is this a Beast output port?");
                                    warned_not_beast = true;
                                }
                            }
                            for msg in msgs {
                                sink(msg);
                            }
                        }
                        Ok(Err(e)) => break e.to_string(),
                        Err(_) => break format!("no data for {idle:?}"),
                    }
                }
            }
            Ok(Err(e)) => e.to_string(),
            Err(_) => "connect timed out".to_owned(),
        };
        if !warned_lost {
            tracing::warn!(%addr, "Beast input lost: {why}; retrying");
            warned_lost = true;
        }
        tokio::time::sleep(retry).await;
        feed.reset();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::outputs::beast::wrap_beast;
    use std::time::Duration;
    use tokio::io::AsyncWriteExt;
    use xng_types::MessageBody;

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
    }
    /// A 7- or 14-byte frame as `--beast` sends it.
    fn wire(sig: u8, payload: &[u8]) -> Vec<u8> {
        wrap_beast(payload, 0, sig).expect("7 or 14 bytes")
    }
    /// Mode A/C, which `wrap_beast` does not build.
    const MODE_AC: [u8; 11] = [0x1a, b'1', 0, 0, 0, 0, 0, 0, 9, 0x12, 0x34];
    fn pair(sig: u8) -> Vec<u8> {
        let mut v = wire(sig, &hex("8D40621D58C382D690C8AC2863A7"));
        v.extend(wire(sig, &hex("8D40621D58C386435CC412692AD6")));
        v
    }

    #[test]
    fn decodes_a_pair_split_across_reads() {
        let mut feed = Feed::new("T");
        let got: Vec<Message> = pair(255).iter().flat_map(|b| feed.push(&[*b], 1.0)).collect();
        assert_eq!(got.len(), 2);
        let MessageBody::ModeS { lat: Some(lat), .. } = &got[1].body else { panic!("no position") };
        assert!((lat - 52.266).abs() < 0.01, "{lat}");
        assert_eq!(got[1].signal.rssi_db, Some(0.0));
        assert_eq!((got[1].signal.noise_db, got[1].signal.snr_db), (None, None));
    }

    #[test]
    fn unescapes_0x1a_in_signal_and_payload() {
        let mut frame = hex("8D1A1A1A00000000000000000000");
        let parity = xng_dsp::checksum::mode_s_crc(&frame[..11]).to_be_bytes();
        frame[11..].copy_from_slice(&parity[1..]);
        let mut feed = Feed::new("T");
        let one = wire(0x1a, &frame);
        let mut got = feed.push(&one, 0.0);
        got.extend(feed.push(&one, 1.0));
        assert_eq!(got.len(), 2);
        let MessageBody::ModeS { icao, .. } = &got[0].body else { panic!("not Mode S") };
        assert_eq!(icao.as_deref(), Some("1A1A1A"));
        assert!((got[0].signal.rssi_db.unwrap() - 20.0 * (26.0f32 / 255.0).log10()).abs() < 0.01);
    }

    #[test]
    fn resyncs_after_garbage_without_buffering_it() {
        let mut feed = Feed::new("T");
        assert!(feed.push(&b"MSG,3,1,1,40621D,1\r\n".repeat(50_000), 0.0).is_empty());
        assert!(feed.buf.len() < 64, "{}", feed.buf.len());
        let mut s = MODE_AC.to_vec(); // ignored
        s.extend(&wire(9, &[0u8; 14])[..10]); // cut off by the next frame
        s.extend(pair(9));
        assert_eq!(feed.push(&s, 1.0).len(), 2);
    }

    #[test]
    fn counts_frames_of_every_type_and_nothing_else() {
        let mut feed = Feed::new("T");
        feed.push(&b"*8D40621D58C382D690C8AC2863A7;\n".repeat(10), 0.0);
        assert_eq!(feed.frames, 0);
        let mut s = MODE_AC.to_vec();
        s.extend(wire(9, &[0u8; 7]));
        s.extend(wire(9, &[0u8; 14]));
        feed.push(&s, 1.0);
        assert_eq!(feed.frames, 3);
        feed.reset();
        assert_eq!(feed.frames, 0);
    }

    #[test]
    fn not_beast_after_64_kib_or_30_s_of_data() {
        assert!(!not_beast(65_535, Duration::from_secs(29)));
        assert!(not_beast(65_536, Duration::ZERO));
        assert!(not_beast(1, Duration::from_secs(30)));
    }

    #[test]
    fn an_address_is_a_host_and_a_port() {
        for ok in ["pi.local:30005", "10.0.0.2:1", "[::1]:30005", "pi:65535"] {
            assert_eq!(check_addr(ok), Ok(ok.to_owned()));
        }
        for bad in [
            "", "pi.local", "30005", ":30005", "pi:", "pi:0", "pi:65536", "pi:3OOO5", "::1",
            "::1:30005", "[::1]", "[::1]:0", "[]:30005", "[pi]:30005", "tcp://pi:30005",
        ] {
            assert!(check_addr(bad).is_err(), "{bad}");
        }
    }

    #[tokio::test]
    async fn reconnects_after_silence_and_after_a_close() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let task = tokio::spawn(run(
            addr,
            "T".into(),
            Duration::from_millis(200),
            Duration::from_millis(20),
            move |m| {
                let _ = tx.send(m);
            },
        ));
        let accept = || async {
            tokio::time::timeout(Duration::from_secs(5), listener.accept()).await.unwrap().unwrap().0
        };
        let _silent = accept().await; // held open and mute: the idle timeout drops it
        let mut sock = accept().await;
        sock.write_all(&pair(9)).await.unwrap();
        for _ in 0..2 {
            tokio::time::timeout(Duration::from_secs(5), rx.recv()).await.unwrap().unwrap();
        }
        drop(sock);
        accept().await;
        task.abort();
    }

    #[derive(Clone, Default)]
    struct Log(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

    impl std::io::Write for Log {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl Log {
        fn count(&self, s: &str) -> usize {
            String::from_utf8_lossy(&self.0.lock().unwrap()).matches(s).count()
        }
        async fn wait(&self, s: &str, n: usize) {
            let seen = async {
                while self.count(s) < n {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            };
            tokio::time::timeout(Duration::from_secs(5), seen).await.expect(s);
        }
    }

    #[tokio::test]
    async fn only_a_beast_frame_counts_as_connected() {
        const NOT_BEAST: &str = "but no Beast frames - is this a Beast output port?";
        const CONNECTED: &str = "Beast input connected";
        const LOST: &str = "Beast input lost";
        let log = Log::default();
        let writer = log.clone();
        let _guard = tracing::subscriber::set_default(
            tracing_subscriber::fmt().with_ansi(false).with_writer(move || writer.clone()).finish(),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let idle = Duration::from_secs(5);
        let task = tokio::spawn(run(addr, "T".into(), idle, Duration::from_millis(20), |_| {}));
        let accept = || async {
            tokio::time::timeout(Duration::from_secs(5), listener.accept()).await.unwrap().unwrap().0
        };
        let sbs = b"MSG,3,1,1,40621D,1\r\n".repeat(4000);
        // Two connections to the wrong port are one outage.
        for _ in 0..2 {
            accept().await.write_all(&sbs).await.unwrap();
        }
        let mut sock = accept().await;
        assert_eq!((log.count(NOT_BEAST), log.count(CONNECTED), log.count(LOST)), (1, 0, 1));
        sock.write_all(&pair(9)).await.unwrap();
        log.wait(CONNECTED, 1).await;
        drop(sock);
        // The frame ended that outage, so the next one warns afresh.
        accept().await.write_all(&sbs).await.unwrap();
        accept().await;
        assert_eq!((log.count(NOT_BEAST), log.count(CONNECTED), log.count(LOST)), (2, 1, 2));
        task.abort();
    }
}
