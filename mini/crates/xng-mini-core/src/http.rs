//! Just enough HTTP/1.1 for the settings page and the interface behind it:
//! small bodies, no chunks.

use alloc::{format, string::String};

/// Longest request taken, head and body: a block of new firmware fits.
pub const MAX_REQUEST: usize = crate::update::BLOCK + 1024;

#[derive(Debug, PartialEq, Eq)]
pub struct Request<'a> {
    pub method: &'a str,
    pub path: &'a str,
    /// Behind the question mark.
    pub query: &'a str,
    /// Without the port.
    pub host: &'a str,
    pub authorization: &'a str,
    /// It has the header `X-Airframes: 1`, which no web page elsewhere can
    /// send here.
    pub trusted: bool,
    pub body: &'a [u8],
}

#[derive(Debug, PartialEq, Eq)]
pub struct Bad;

/// The request in what has arrived so far; `None` until it is whole.
pub fn parse(received: &[u8]) -> Result<Option<Request<'_>>, Bad> {
    let Some(end) = received.windows(4).position(|w| w == b"\r\n\r\n") else {
        return if received.len() >= MAX_REQUEST { Err(Bad) } else { Ok(None) };
    };
    let head = core::str::from_utf8(&received[..end]).map_err(|_| Bad)?;
    let mut lines = head.split("\r\n");
    let mut first = lines.next().ok_or(Bad)?.split(' ');
    let (Some(method), Some(target), Some(version), None) = (first.next(), first.next(), first.next(), first.next()) else {
        return Err(Bad);
    };
    if !version.starts_with("HTTP/1.") || !target.starts_with('/') {
        return Err(Bad);
    }
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let mut r = Request { method, path, query, host: "", authorization: "", trusted: false, body: &[] };
    let mut length = None;
    for line in lines {
        let (name, value) = line.split_once(':').ok_or(Bad)?;
        let value = value.trim();
        if name.eq_ignore_ascii_case("host") {
            r.host = match value.rsplit_once(':') {
                // Not the end of an IPv6 address.
                Some((h, port)) if !port.ends_with(']') => h,
                _ => value,
            };
        } else if name.eq_ignore_ascii_case("authorization") {
            r.authorization = value;
        } else if name.eq_ignore_ascii_case("x-airframes") {
            r.trusted = value == "1";
        } else if name.eq_ignore_ascii_case("content-length") {
            let n: usize = value.parse().map_err(|_| Bad)?;
            if length.is_some_and(|l| l != n) {
                return Err(Bad);
            }
            length = Some(n);
        } else if name.eq_ignore_ascii_case("transfer-encoding") {
            return Err(Bad);
        }
    }
    let start = end + 4;
    let whole = start.checked_add(length.unwrap_or(0)).filter(|n| *n <= MAX_REQUEST).ok_or(Bad)?;
    match received.get(start..whole) {
        Some(body) => Ok(Some(Request { body, ..r })),
        None => Ok(None),
    }
}

/// The head of a response. Nothing may keep, frame or script it from
/// elsewhere.
pub fn head(status: u16, content_type: &str, extra: &str, length: usize) -> String {
    let reason = match status {
        200 => "OK",
        302 => "Found",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        409 => "Conflict",
        422 => "Unprocessable Content",
        405 => "Method Not Allowed",
        _ => "Internal Server Error",
    };
    format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: no-store\r\n\
         X-Content-Type-Options: nosniff\r\nX-Frame-Options: DENY\r\nReferrer-Policy: no-referrer\r\n{extra}Connection: close\r\n\r\n",
        length
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waits_for_the_whole_request() {
        let r = b"PUT /api/v1/config?x HTTP/1.1\r\nHost: airframes-8ad404.local:80\r\nx-airframes: 1\r\nAuthorization: Airframes a b\r\nContent-Length: 2\r\n\r\n{}";
        for n in 0..r.len() {
            assert_eq!(parse(&r[..n]), Ok(None), "{n}");
        }
        let want = Request {
            method: "PUT",
            path: "/api/v1/config",
            query: "x",
            host: "airframes-8ad404.local",
            authorization: "Airframes a b",
            trusted: true,
            body: b"{}",
        };
        assert_eq!(parse(r), Ok(Some(want)));
    }

    #[test]
    fn refuses_nonsense() {
        for r in [
            "GET\r\n\r\n",
            "GET http://x/ HTTP/1.1\r\n\r\n",
            "GET / HTTP/2\r\n\r\n",
            "GET / HTTP/1.1\r\nnonsense\r\n\r\n",
            "POST / HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n",
            "POST / HTTP/1.1\r\nContent-Length: 99999\r\n\r\n",
            "POST / HTTP/1.1\r\nContent-Length: 18446744073709551615\r\n\r\n",
            "POST / HTTP/1.1\r\nContent-Length: 1\r\nContent-Length: 2\r\n\r\nab",
        ] {
            assert_eq!(parse(r.as_bytes()), Err(Bad), "{r}");
        }
        assert_eq!(parse(&[b'a'; MAX_REQUEST]), Err(Bad));
        assert_eq!(parse(&[0xFF, b'\r', b'\n', b'\r', b'\n']), Err(Bad));
    }
}
