//! MQTT output: publish each normalized message as JSON to
//! `<prefix>/<mode>` (e.g. `xng/vdl2`). URL form:
//! `mqtt://[user:pass@]host[:port]` (default port 1883).

use rumqttc::{AsyncClient, Event, MqttOptions, Outgoing, QoS};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{broadcast, Notify};
use xng_types::Message;

/// Parse `mqtt://[user:pass@]host[:port]` into options.
fn parse_url(url: &str, client_id: &str) -> anyhow::Result<MqttOptions> {
    let rest = url
        .strip_prefix("mqtt://")
        .ok_or_else(|| anyhow::anyhow!("--mqtt URL must start with mqtt://"))?;
    let (auth, hostport) = match rest.rsplit_once('@') {
        Some((a, h)) => (Some(a), h),
        None => (None, rest),
    };
    let (host, port) = match hostport.rsplit_once(':') {
        Some((h, p)) => (h, p.parse::<u16>()?),
        None => (hostport, 1883),
    };
    let mut opts = MqttOptions::new(client_id, host, port);
    opts.set_keep_alive(Duration::from_secs(30));
    if let Some(auth) = auth {
        let (user, pass) = auth
            .split_once(':')
            .ok_or_else(|| anyhow::anyhow!("--mqtt credentials must be user:pass"))?;
        opts.set_credentials(user, pass);
    }
    Ok(opts)
}

/// Once the bus has closed, how long the broker may take nothing before the
/// rest is dropped. Longer than the reconnect backoff, so a connection that
/// fails at once gets another try.
const STALL: Duration = Duration::from_secs(if cfg!(test) { 2 } else { 10 });

/// Return once `progress` has not been signalled for `limit`.
async fn stalled(progress: &Notify, limit: Duration) {
    while tokio::time::timeout(limit, progress.notified()).await.is_ok() {}
}

/// Consume the bus until it closes, publishing each message.
pub async fn run(
    mut rx: broadcast::Receiver<Arc<Message>>,
    url: String,
    topic_prefix: String,
    station: String,
) -> anyhow::Result<()> {
    let opts = parse_url(&url, &format!("xng-{station}"))?;
    let (client, mut eventloop) = AsyncClient::new(opts, 64);
    // A second receiver notices the bus closing, which the publishing one
    // can't while it waits for room in the client's queue.
    let mut watch = rx.resubscribe();
    let progress = Notify::new();
    // The event loop must be polled for the client to make progress;
    // connection errors are retried with a small backoff. It runs in this
    // task, so stopping the task stops it too.
    let poll = async {
        loop {
            match eventloop.poll().await {
                Ok(Event::Outgoing(Outgoing::Disconnect)) => break,
                Ok(Event::Outgoing(Outgoing::Publish(_))) => progress.notify_one(),
                Ok(_) => {}
                Err(e) => {
                    tracing::warn!("mqtt: {e}; reconnecting");
                    tokio::time::sleep(Duration::from_secs(5)).await;
                }
            }
        }
    };
    tokio::pin!(poll);
    let publish = async {
        let mut queued = false;
        loop {
            match rx.recv().await {
                Ok(msg) => {
                    let topic = format!("{topic_prefix}/{}", msg.mode.as_str());
                    let payload = serde_json::to_vec(&*msg)?;
                    match client.publish(topic, QoS::AtMostOnce, false, payload).await {
                        Ok(()) => queued = true,
                        Err(e) => tracing::warn!("mqtt publish: {e}"),
                    }
                }
                Err(broadcast::error::RecvError::Lagged(n)) => {
                    tracing::warn!("mqtt output lagged, dropped {n} messages");
                }
                Err(broadcast::error::RecvError::Closed) => return anyhow::Ok(queued),
            }
        }
    };
    let send = async {
        let queued = tokio::select! {
            queued = publish => queued?,
            // Ends only on a disconnect, which is not asked for yet.
            _ = &mut poll => return Ok(()),
        };
        if queued {
            // The disconnect queues behind the publishes: once it is sent, so are they.
            let _ = tokio::join!(client.disconnect(), &mut poll);
        }
        anyhow::Ok(())
    };
    let give_up = async {
        while !matches!(watch.recv().await, Err(broadcast::error::RecvError::Closed)) {}
        stalled(&progress, STALL).await;
    };
    tokio::select! {
        sent = send => sent,
        _ = give_up => {
            tracing::warn!(
                "mqtt: the broker took nothing for {}s after the input ended; the rest is dropped",
                STALL.as_secs()
            );
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use xng_types::{AppInfo, DecodeQuality, MessageBody, Mode, Provenance, StationIdentity};

    fn message() -> Arc<Message> {
        Arc::new(Message {
            mode: Mode::Hfdl,
            timestamp: chrono::Utc::now(),
            frequency_hz: 10_000_000,
            signal: Default::default(),
            decode: DecodeQuality { crc_ok: true, fec_corrected: None, errors: None },
            body: MessageBody::Hfdl { kind: "test".into(), details: serde_json::json!({"n": "XX0001"}) },
            raw: None,
            source: Provenance { station: StationIdentity::new("T"), app: AppInfo::xng(), sdr: None, channel: None },
        })
    }

    /// Run the output over `count` messages that are all waiting when the
    /// bus closes.
    async fn run_backlog(count: usize, broker: String) {
        let (tx, rx) = broadcast::channel(1024);
        for _ in 0..count {
            tx.send(message()).unwrap();
        }
        drop(tx);
        let done = tokio::time::timeout(Duration::from_secs(10), run(rx, format!("mqtt://{broker}"), "xng".into(), "T".into()));
        done.await.expect("the output did not end").unwrap();
    }

    #[tokio::test]
    async fn the_stall_watch_waits_while_there_is_progress() {
        let progress = Notify::new();
        let limit = Duration::from_millis(200);
        let ticks = async {
            for _ in 0..6 {
                tokio::time::sleep(Duration::from_millis(50)).await;
                progress.notify_one();
            }
        };
        let start = std::time::Instant::now();
        tokio::join!(stalled(&progress, limit), ticks);
        // Six ticks, then one quiet limit.
        assert!(start.elapsed() >= Duration::from_millis(500), "{:?}", start.elapsed());
    }

    // Port 1 refuses; 200 messages overflow the client's queue of 64.
    #[tokio::test]
    async fn an_unreachable_broker_does_not_hold_up_the_end() {
        run_backlog(200, "127.0.0.1:1".into()).await;
    }

    #[tokio::test]
    async fn a_live_session_is_not_cut_off() {
        let (tx, rx) = broadcast::channel(1024);
        for _ in 0..200 {
            tx.send(message()).unwrap();
        }
        let output = run(rx, "mqtt://127.0.0.1:1".into(), "xng".into(), "T".into());
        let ended = tokio::time::timeout(STALL + Duration::from_secs(1), output).await;
        assert!(ended.is_err(), "the output ended while the bus was open");
        drop(tx);
    }

    #[tokio::test]
    async fn a_working_broker_gets_the_whole_backlog() {
        use std::io::{Read, Write};
        let broker = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = broker.local_addr().unwrap().to_string();
        let got = std::thread::spawn(move || {
            let (mut sock, _) = broker.accept().unwrap();
            let mut buf = [0u8; 4096];
            sock.read(&mut buf).unwrap(); // CONNECT
            std::thread::sleep(Duration::from_millis(500));
            sock.write_all(&[0x20, 0x02, 0x00, 0x00]).unwrap(); // CONNACK
            let mut all = Vec::new();
            sock.read_to_end(&mut all).unwrap();
            all.windows(6).filter(|w| w == b"XX0001").count()
        });
        run_backlog(500, addr).await;
        assert_eq!(got.join().unwrap(), 500);
    }

    #[test]
    fn url_forms() {
        let o = parse_url("mqtt://broker.local", "id").unwrap();
        assert_eq!(o.broker_address(), ("broker.local".to_string(), 1883));
        let o = parse_url("mqtt://broker.local:8883", "id").unwrap();
        assert_eq!(o.broker_address(), ("broker.local".to_string(), 8883));
        let o = parse_url("mqtt://u:p@broker.local:1884", "id").unwrap();
        assert_eq!(o.broker_address(), ("broker.local".to_string(), 1884));
        let login = o.credentials().expect("credentials set");
        assert_eq!(format!("{login:?}"), format!("{:?}", rumqttc::Login::new("u", "p")));
        assert!(parse_url("tcp://x", "id").is_err());
    }
}
