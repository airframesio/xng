//! The management interface of `mini/API.md`, on `std::net` so it runs
//! anywhere, and over a serial console.

use crate::device::Device;
use crate::modes::MODES;
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::net::{IpAddr, Shutdown, TcpListener, TcpStream};
use std::sync::Arc;
use std::time::{Duration, Instant};
use xng_mini_core::api::Via;
use xng_mini_core::{auth, http};

pub struct Request<'a> {
    /// These boards have no setup network.
    pub via: Via,
    pub method: &'a str,
    pub path: &'a str,
    pub query: &'a str,
    pub authorization: &'a str,
    pub body: &'a [u8],
}

pub struct Response {
    pub status: u16,
    pub body: String,
    /// Restart once the answer is out.
    pub restart: bool,
    /// A header for the answer to a signed request, or empty.
    pub proof: String,
}

fn ok(v: Value) -> Response {
    Response { status: 200, body: v.to_string(), restart: false, proof: String::new() }
}

fn fail(status: u16, error: impl Into<String>) -> Response {
    Response { status, body: json!({ "error": error.into() }).to_string(), restart: false, proof: String::new() }
}

pub fn handle(d: &Device, r: &Request) -> Response {
    let target = if r.query.is_empty() { r.path.to_string() } else { format!("{}?{}", r.path, r.query) };
    let signed = !r.authorization.is_empty() && d.signed(r.method, &target, r.authorization, r.body);
    let mut response = decide(d, r, signed);
    if signed {
        response.proof = auth::proof(d.key(), r.authorization, response.status, &response.body);
    }
    response
}

fn decide(d: &Device, r: &Request, signed: bool) -> Response {
    let path = r.path.trim_end_matches('/');
    let param = |k: &str| r.query.split('&').filter_map(|p| p.split_once('=')).find(|(n, _)| *n == k).and_then(|(_, v)| v.parse::<u64>().ok());
    match (r.method, path) {
        ("GET", "") => return ok(json!({ "product": "Airframes Decoder", "name": d.name(), "api": "/api/v1/system/info" })),
        ("GET", "/api/v1/system/info") => return ok(d.info()),
        ("GET", "/api/v1/status") => return ok(d.status()),
        ("GET", "/api/v1/config") => return ok(json!(d.config())),
        ("GET", "/api/v1/modes") => {
            let one = |m: &crate::modes::ModeInfo| {
                json!({
                    "id": m.id, "label": m.label, "group": m.group, "channels": m.channels,
                    "max_channels": m.max_channels, "needs": m.needs, "feeds_airframes": m.feeds(),
                })
            };
            return ok(MODES.iter().map(one).collect());
        }
        ("GET", "/api/v1/messages") => {
            let body = d.messages(param("since").unwrap_or(0), param("limit").unwrap_or(50).min(200) as usize);
            return Response { status: 200, body, restart: false, proof: String::new() };
        }
        ("GET", "/api/v1/nonce") => return ok(json!({ "nonce": d.nonce() })),
        ("GET", "/api/v1/key") if r.via == Via::Usb => return ok(json!({ "key": d.key() })),
        ("GET", "/api/v1/key") => return fail(403, "The device password is given out over USB only."),
        ("PUT", "/api/v1/config") | ("POST", "/api/v1/system/reboot" | "/api/v1/system/reset") => {}
        _ => return fail(404, "Nothing here."),
    }
    if r.via == Via::Network && !signed {
        return fail(401, "Changes need the device password.");
    }
    match path {
        "/api/v1/config" => match serde_json::from_slice(r.body) {
            Err(_) => fail(400, "Send JSON."),
            Ok(v) => match d.change(&v) {
                Ok(c) => ok(json!(c)),
                Err(e) => fail(422, e),
            },
        },
        "/api/v1/system/reboot" => Response { restart: true, ..ok(json!({ "ok": true })) },
        _ if r.via == Via::Network => fail(403, "Reset the board over USB."),
        _ => match d.reset() {
            Ok(()) => Response { restart: true, ..ok(json!({ "ok": true })) },
            Err(e) => fail(500, e),
        },
    }
}

/// One line from the serial console, `METHOD /path` and perhaps a JSON body.
/// The answer is one line that starts with `@`; `None`: not a request.
pub fn handle_line(d: &Device, line: &str) -> Option<Response> {
    let mut parts = line.trim().splitn(3, ' ');
    let (method, target) = (parts.next()?, parts.next().filter(|t| t.starts_with('/'))?);
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let body = parts.next().unwrap_or("").as_bytes();
    let r = handle(d, &Request { via: Via::Usb, method, path, query, authorization: "", body });
    Some(Response { body: format!("@ {} {}", r.status, r.body), ..r })
}

/// Answers requests that arrive byte by byte on a serial console, for the
/// life of the device. `read` returns 0 when nothing is there.
pub fn serve_console(d: &Device, mut read: impl FnMut(&mut [u8]) -> usize) {
    let (mut line, mut buf) = (Vec::new(), [0u8; 64]);
    loop {
        let n = read(&mut buf);
        if n == 0 {
            std::thread::sleep(Duration::from_millis(20));
        }
        for &b in &buf[..n] {
            if b != b'\n' && b != b'\r' {
                // One byte too many is kept, to know that it was too long.
                if line.len() <= http::MAX_REQUEST {
                    line.push(b);
                }
                continue;
            }
            let whole = std::mem::take(&mut line);
            let text = std::str::from_utf8(&whole).ok().filter(|_| whole.len() <= http::MAX_REQUEST);
            if let Some(r) = text.and_then(|t| handle_line(d, t)) {
                println!("{}", r.body);
                restart_after(d, &r);
            }
        }
    }
}

fn restart_after(d: &Device, r: &Response) {
    if r.restart {
        std::thread::sleep(Duration::from_millis(300));
        d.platform.restart();
    }
}

fn serve_one(d: &Device, mut s: TcpStream) -> std::io::Result<()> {
    let limit = Some(Duration::from_secs(10));
    s.set_read_timeout(limit)?;
    s.set_write_timeout(limit)?;
    // Bounded: `parse` refuses what is longer than it takes.
    let (mut received, mut buf) = (Vec::new(), [0; 1024]);
    let mut refused = false;
    let response = loop {
        match http::parse(&received) {
            Ok(None) => match s.read(&mut buf)? {
                0 => return Ok(()),
                n => received.extend_from_slice(&buf[..n]),
            },
            Err(_) => {
                refused = true;
                break fail(400, "That request makes no sense.");
            }
            Ok(Some(r)) => break answer(d, s.local_addr()?.ip(), &r),
        }
    };
    s.write_all(http::head(response.status, "application/json", &response.proof, response.body.len()).as_bytes())?;
    s.write_all(response.body.as_bytes())?;
    s.flush()?;
    if refused {
        // Closing with some of the request unread resets the connection, and
        // the answer can be lost with it: take the rest first, within reason.
        s.shutdown(Shutdown::Write)?;
        s.set_read_timeout(Some(Duration::from_millis(500)))?;
        let end = Instant::now() + Duration::from_secs(2);
        while Instant::now() < end && s.read(&mut buf).is_ok_and(|n| n > 0) {}
    }
    restart_after(d, &response);
    Ok(())
}

fn answer(d: &Device, ip: IpAddr, r: &http::Request) -> Response {
    let own = match ip.to_canonical() {
        IpAddr::V4(ip) => auth::own_host(r.host, ip.octets(), &d.hostname()),
        IpAddr::V6(ip) => r.host.trim_matches(['[', ']']).parse() == Ok(ip) || auth::own_host(r.host, [0; 4], &d.hostname()),
    };
    if !own {
        return fail(403, "Use the board's own address.");
    }
    if r.method != "GET" && !r.trusted {
        return fail(403, "The header X-Airframes: 1 is missing.");
    }
    let http::Request { method, path, query, authorization, body, .. } = *r;
    handle(d, &Request { via: Via::Network, method, path, query, authorization, body })
}

/// Serves for the life of the device, one request at a time.
pub fn serve(d: Arc<Device>, l: TcpListener) {
    for s in l.incoming() {
        match s {
            Ok(s) => {
                if let Err(e) = serve_one(&d, s) {
                    log::debug!("http: {e}");
                }
            }
            Err(e) => {
                log::warn!("http: {e}");
                std::thread::sleep(Duration::from_millis(200));
            }
        }
    }
}
