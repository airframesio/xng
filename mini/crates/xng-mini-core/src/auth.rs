//! Who may change a board over a network: whoever knows its device password.
//! The password itself never crosses the network; each change is signed with
//! it. See `mini/API.md`.

use crate::Hex;
use alloc::{format, string::{String, ToString}, vec::Vec};
use hmac::{Hmac, Mac};
use sha2::Sha256;

/// How long a nonce is good for.
pub const NONCE_MS: u64 = 60_000;

/// Nonces given out and not used yet, with the time. The oldest makes room.
#[derive(Default)]
pub struct Nonces([Option<([u8; 16], u64)>; 8]);

impl Nonces {
    pub fn issue(&mut self, random: [u8; 16], now_ms: u64) -> String {
        let slot = self.0.iter_mut().min_by_key(|s| s.map_or(0, |(_, t)| t + 1)).expect("not empty");
        *slot = Some((random, now_ms));
        Hex(&random).to_string()
    }

    /// Whether `authorization` signs this request with `key` and a fresh
    /// nonce. Each nonce works once.
    pub fn signed(&mut self, key: &str, method: &str, path: &str, authorization: &str, body: &[u8], now_ms: u64) -> bool {
        let mut parts = authorization.split(' ');
        let (Some("Airframes"), Some(nonce), Some(signature), None) = (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return false;
        };
        let slot = self.0.iter_mut().find(|s| s.is_some_and(|(n, _)| Hex(&n).to_string() == nonce));
        let Some((_, made)) = slot.and_then(Option::take) else { return false };
        if now_ms.saturating_sub(made) > NONCE_MS || key.is_empty() {
            return false;
        }
        let Some(signature) = unhex(signature) else { return false };
        // `verify_slice` takes the same time wherever they differ.
        signer(key, method, path, nonce, body).verify_slice(&signature).is_ok()
    }
}

/// The `Authorization` header that signs a request.
pub fn authorization(key: &str, method: &str, path: &str, nonce: &str, body: &[u8]) -> String {
    let signature = signer(key, method, path, nonce, body).finalize().into_bytes();
    format!("Airframes {nonce} {}", Hex(&signature))
}

/// The header that shows an answer to a signed request to be the board's own:
/// only who knows the device password can make it. `authorization` is the
/// request's, already found right.
pub fn proof(key: &str, authorization: &str, status: u16, body: &str) -> String {
    let request = authorization.rsplit(' ').next().unwrap_or("");
    let mut mac = Hmac::<Sha256>::new_from_slice(key.as_bytes()).expect("any length");
    mac.update(format!("answer\n{request}\n{status}\n{body}").as_bytes());
    format!("X-Airframes-Signature: {}\r\n", Hex(&mac.finalize().into_bytes()))
}

fn signer(key: &str, method: &str, path: &str, nonce: &str, body: &[u8]) -> Hmac<Sha256> {
    let mut mac = Hmac::<Sha256>::new_from_slice(key.as_bytes()).expect("any length");
    for part in [method, path, nonce] {
        mac.update(part.as_bytes());
        mac.update(b"\n");
    }
    mac.update(body);
    mac
}

pub(crate) fn unhex(s: &str) -> Option<Vec<u8>> {
    if !s.is_ascii() || s.len() % 2 != 0 {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok()).collect()
}

/// A device password: 60 random bits as `XXXX-XXXX-XXXX`, without letters
/// that look like digits. In capitals, because a board's small screen has no
/// others.
pub fn new_key(random: [u8; 12]) -> String {
    let mut key = String::new();
    for (i, b) in random.iter().enumerate() {
        if i > 0 && i % 4 == 0 {
            key.push('-');
        }
        key.push(b"0123456789ABCDEFGHJKMNPQRSTVWXYZ"[(b & 31) as usize] as char);
    }
    key
}

/// Whether a browser asked for this board by its own address. Another name
/// means a web page elsewhere is trying to reach it through the browser.
pub fn own_host(host: &str, ip: [u8; 4], name: &str) -> bool {
    let [a, b, c, d] = ip;
    host == format!("{a}.{b}.{c}.{d}") || host.strip_suffix(".local").is_some_and(|h| h.eq_ignore_ascii_case(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The example in API.md, for whoever writes the other end.
    #[test]
    fn the_documented_signature() {
        let header = authorization("ABCD-EFGH-JKMN", "PUT", "/api/v1/config", "000102030405060708090a0b0c0d0e0f", br#"{"name":"Roof"}"#);
        let signature = header.rsplit(' ').next().unwrap();
        let proof = proof("ABCD-EFGH-JKMN", &header, 200, r#"{"name":"Roof"}"#);
        let proof = proof.trim_end().rsplit(' ').next().unwrap();
        for hex in [signature, proof] {
            assert!(include_str!("../../../API.md").contains(hex), "{hex}");
        }
    }

    #[test]
    fn a_password_is_easy_to_type() {
        assert_eq!(new_key([0, 1, 9, 10, 31, 32, 255, 17, 18, 20, 26, 27]), "019A-Z0ZH-JMTV");
    }

    #[test]
    fn other_sites_cannot_pose_as_the_board() {
        let ip = [192, 168, 4, 1];
        assert!(own_host("192.168.4.1", ip, "airframes-8ad404") && own_host("Airframes-8AD404.local", ip, "airframes-8ad404"));
        assert!(!own_host("evil.example", ip, "airframes-8ad404") && !own_host("", ip, "airframes-8ad404"));
    }
}
