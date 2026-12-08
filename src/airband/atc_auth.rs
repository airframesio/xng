//! Airframes ATC feeder sign-in (`xng atc login`) and token refresh.
//!
//! Sign-in uses the api-server's OAuth-style endpoints with client id
//! `airframes-feeder` and scope `atc:feed`: the device flow (approve on any
//! browser) or email + password. Only the rotating refresh token is stored,
//! with the feeder id, in `~/.config/xng/atc.json` (mode 0600). Access tokens
//! live an hour and are minted from the refresh token before each connect.
//!
//! A sign-in lasts until the user signs out or the server rejects the
//! refresh token (`invalid_grant`). Nothing else (server errors, an API that
//! cannot read the request, no network) ends it: refreshes are retried and
//! feeds keep going. Refreshes hold a lock on the file, so outputs and
//! processes sharing a sign-in never rotate the same token twice.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const CLIENT_ID: &str = "airframes-feeder";
pub const SCOPE: &str = "atc:feed";
pub const DEFAULT_API: &str = "https://api.airframes.io";
const DEVICE_GRANT: &str = "urn:ietf:params:oauth:grant-type:device_code";
/// What `atc.json` holds.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Credentials {
    /// api-server base URL the tokens belong to.
    pub api: Option<String>,
    pub refresh_token: Option<String>,
    pub username: Option<String>,
    pub user_id: Option<String>,
    /// Stable feeder identity (UUID); one per installation.
    pub feeder_id: Option<String>,
}

/// A usable access token.
#[derive(Clone, Debug)]
pub struct AccessToken {
    pub token: String,
    /// Unix seconds; `None` when unknown (fixed tokens).
    pub expires_at: Option<u64>,
}

impl AccessToken {
    /// Seconds until expiry (saturating), or `None` for fixed tokens.
    pub fn remaining_s(&self) -> Option<u64> {
        self.expires_at.map(|e| e.saturating_sub(now_s()))
    }
}

fn now_s() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// `$XDG_CONFIG_HOME/xng` (or `~/.config/xng`; `%APPDATA%\xng` on Windows).
pub fn config_dir() -> PathBuf {
    if let Some(d) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(d).join("xng");
    }
    #[cfg(windows)]
    if let Some(d) = std::env::var_os("APPDATA") {
        return PathBuf::from(d).join("xng");
    }
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
    home.join(".config").join("xng")
}

pub fn default_path() -> PathBuf {
    config_dir().join("atc.json")
}

pub fn load(path: &Path) -> anyhow::Result<Credentials> {
    match std::fs::read(path) {
        Ok(b) => Ok(serde_json::from_slice(&b).map_err(|e| anyhow::anyhow!("{}: {e}", path.display()))?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Credentials::default()),
        Err(e) => Err(anyhow::anyhow!("{}: {e}", path.display())),
    }
}

/// Write the credentials file, readable by the owner only.
pub fn save(path: &Path, c: &Credentials) -> anyhow::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    // A staging file of our own (exclusive, private from the start), so
    // concurrent saves never share one; then an atomic rename.
    let tmp = path.with_extension(format!("json.{}.tmp", uuid::Uuid::new_v4().simple()));
    {
        let mut o = std::fs::OpenOptions::new();
        o.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            o.mode(0o600);
        }
        let mut f = o.open(&tmp)?;
        // Flushed to disk before the rename: a power cut must not leave an
        // empty file in place of a rotated refresh token.
        if let Err(e) = std::io::Write::write_all(&mut f, &serde_json::to_vec_pretty(c)?).and_then(|_| f.sync_all()) {
            let _ = std::fs::remove_file(&tmp);
            return Err(e.into());
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
    }
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.into());
    }
    Ok(())
}

/// The feeder id in `path`, created (and saved) on first use.
pub fn feeder_id(path: &Path) -> anyhow::Result<String> {
    let c = load(path)?;
    if let Some(id) = c.feeder_id.as_ref().filter(|s| uuid::Uuid::parse_str(s).is_ok()) {
        return Ok(id.clone());
    }
    // Writing: under the sign-in lock, so a refresh saving meanwhile is not
    // overwritten with the spent refresh token.
    let _lock = lock_sign_in(path)?;
    let mut c = load(path)?;
    if let Some(id) = c.feeder_id.as_ref().filter(|s| uuid::Uuid::parse_str(s).is_ok()) {
        return Ok(id.clone());
    }
    let id = uuid::Uuid::new_v4().to_string();
    c.feeder_id = Some(id.clone());
    save(path, &c)?;
    Ok(id)
}

#[derive(Debug, Deserialize)]
struct TokenResponse {
    #[serde(alias = "accessToken", alias = "token")]
    access_token: Option<String>,
    #[serde(alias = "refreshToken")]
    refresh_token: Option<String>,
    #[serde(alias = "expiresIn")]
    expires_in: Option<u64>,
    user: Option<serde_json::Value>,
    error: Option<String>,
    error_description: Option<String>,
    message: Option<serde_json::Value>,
}

fn post(url: &str, body: serde_json::Value) -> anyhow::Result<(u16, serde_json::Value)> {
    let resp = ureq::post(url)
        .timeout(Duration::from_secs(20))
        .set("Content-Type", "application/json")
        .set("Accept", "application/json")
        .set("User-Agent", concat!("xng/", env!("CARGO_PKG_VERSION")))
        .send_string(&body.to_string());
    read_response(resp)
}

fn read_response(resp: Result<ureq::Response, ureq::Error>) -> anyhow::Result<(u16, serde_json::Value)> {
    let (status, text) = match resp {
        Ok(r) => (r.status(), r.into_string()?),
        Err(ureq::Error::Status(code, r)) => (code, r.into_string().unwrap_or_default()),
        Err(e) => return Err(e.into()),
    };
    let v = serde_json::from_str(&text).unwrap_or_else(|_| serde_json::json!({ "message": text }));
    Ok((status, v))
}

/// POST to `/auth/token`. Form-encoded, as RFC 6749 asks and as every
/// version of the server reads; an answer that looks like the server could
/// not read the body is tried once more as JSON.
fn post_token(url: &str, fields: &[(&str, &str)]) -> anyhow::Result<(u16, serde_json::Value)> {
    let resp = ureq::post(url)
        .timeout(Duration::from_secs(20))
        .set("Accept", "application/json")
        .set("User-Agent", concat!("xng/", env!("CARGO_PKG_VERSION")))
        .send_form(fields);
    let (status, v) = read_response(resp)?;
    if body_not_understood(status, &v) {
        let body: serde_json::Map<String, serde_json::Value> =
            fields.iter().map(|(k, v)| (k.to_string(), serde_json::Value::from(*v))).collect();
        return post(url, serde_json::Value::Object(body));
    }
    Ok((status, v))
}

/// The server did not see the fields we sent (wrong body parser).
fn body_not_understood(status: u16, v: &serde_json::Value) -> bool {
    status == 415
        || (status == 400
            && matches!(v.get("error").and_then(|e| e.as_str()), Some("unsupported_grant_type" | "invalid_request")))
}

fn api_error(status: u16, v: &serde_json::Value) -> anyhow::Error {
    let msg = v
        .get("error_description")
        .or_else(|| v.get("message"))
        .or_else(|| v.get("error"))
        .map(|m| m.as_str().map(str::to_string).unwrap_or_else(|| m.to_string()))
        .unwrap_or_default();
    anyhow::anyhow!("Airframes API returned {status}: {msg}")
}

/// The sign-in is really over: the server said the refresh token is invalid,
/// expired or revoked (`invalid_grant`), or there is no saved sign-in. Every
/// other refresh failure is temporary and must never stop a feeder.
#[derive(Debug)]
pub struct SignedOut(pub String);
impl std::fmt::Display for SignedOut {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for SignedOut {}

/// True when `e` means the saved sign-in is gone (see [`SignedOut`]).
pub fn is_signed_out(e: &anyhow::Error) -> bool {
    e.downcast_ref::<SignedOut>().is_some()
}

/// What a refresh answer means.
#[derive(Debug, PartialEq, Eq)]
enum RefreshAnswer {
    Ok,
    /// The token was rotated moments ago (a lost answer, or another holder).
    Concurrent,
    /// `invalid_grant`: the token is dead.
    Rejected,
    /// Anything else: the server is down, overloaded, misconfigured or
    /// answering something we do not understand. Try again later.
    Temporary,
}

fn classify(status: u16, v: &serde_json::Value) -> RefreshAnswer {
    if (200..300).contains(&status) {
        return if v.get("access_token").or_else(|| v.get("accessToken")).is_some_and(|t| t.is_string()) {
            RefreshAnswer::Ok
        } else {
            RefreshAnswer::Temporary
        };
    }
    let error = v.get("error").and_then(|e| e.as_str());
    match (status, error) {
        (400, Some("invalid_grant")) if v.get("reason").and_then(|r| r.as_str()) == Some("concurrent") => {
            RefreshAnswer::Concurrent
        }
        (400 | 401, Some("invalid_grant")) => RefreshAnswer::Rejected,
        _ => RefreshAnswer::Temporary,
    }
}

/// Waits between refresh attempts that got no usable answer (network
/// errors, 5xx, 429, answers we cannot read).
const REFRESH_RETRY_DELAYS: [u64; 4] = [2, 5, 15, 30];

/// Access tokens minted in this process, by credentials file, with the
/// refresh token they left on disk. Several outputs (the ATC feed, the
/// Airframes QUIC feed) share one sign-in; they share its access token too
/// rather than each rotating the refresh token.
fn cache() -> &'static std::sync::Mutex<std::collections::HashMap<PathBuf, (String, AccessToken)>> {
    static C: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<PathBuf, (String, AccessToken)>>> =
        std::sync::OnceLock::new();
    C.get_or_init(Default::default)
}

/// A cached access token is handed out while it has this long left.
const CACHE_MIN_REMAINING_S: u64 = 20 * 60;

/// Exclusive lock on the sign-in (`atc.json.lock` next to it), held while the
/// refresh token is read, rotated and saved. Without it two refreshes (two
/// outputs, or two xng processes) could rotate the same token: the server
/// replaces one of the answers, the replaced token gets saved, and the next
/// refresh presents a revoked token, which ends the sign-in for good.
struct SignInLock {
    _file: std::fs::File,
    _thread: std::sync::MutexGuard<'static, ()>,
}

fn lock_sign_in(path: &Path) -> anyhow::Result<SignInLock> {
    // flock is per open file, so threads of one process need their own lock.
    static IN_PROCESS: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let thread = IN_PROCESS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let lock_path = path.with_extension("json.lock");
    let mut o = std::fs::OpenOptions::new();
    o.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    let file = o.open(&lock_path).map_err(|e| anyhow::anyhow!("{}: {e}", lock_path.display()))?;
    file.lock().map_err(|e| anyhow::anyhow!("{}: {e}", lock_path.display()))?;
    Ok(SignInLock { _file: file, _thread: thread })
}

/// Turn a token response into an access token, updating `creds`.
fn absorb(creds: &mut Credentials, t: TokenResponse) -> anyhow::Result<AccessToken> {
    let token = t.access_token.ok_or_else(|| anyhow::anyhow!("token response has no access_token"))?;
    if let Some(r) = t.refresh_token {
        creds.refresh_token = Some(r);
    }
    if let Some(u) = &t.user {
        if let Some(n) = u.get("username").and_then(|v| v.as_str()) {
            creds.username = Some(n.to_string());
        }
        if let Some(id) = u.get("id") {
            creds.user_id = Some(id.as_str().map(str::to_string).unwrap_or_else(|| id.to_string()));
        }
    }
    let expires_at = t.expires_in.map(|s| now_s() + s).or_else(|| jwt_exp(&token));
    Ok(AccessToken { token, expires_at })
}

/// `exp` from a JWT's payload, without verifying it.
pub fn jwt_exp(token: &str) -> Option<u64> {
    use base64::Engine as _;
    let payload = token.split('.').nth(1)?;
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(payload.trim_end_matches('=')).ok()?;
    serde_json::from_slice::<serde_json::Value>(&bytes).ok()?.get("exp")?.as_u64()
}

/// An access token from the saved sign-in: the one this process minted last
/// if it still has a while to live, else a new one minted from the refresh
/// token (rotating it, and saving the new refresh token at once).
/// Blocking: call from `spawn_blocking`.
///
/// Fails with [`SignedOut`] only when there is no saved sign-in or the
/// server rejected the refresh token (`invalid_grant`). Network errors,
/// server errors and answers we do not understand are retried here for about
/// a minute and then returned as ordinary errors: the caller tries again
/// later and keeps the sign-in.
pub fn refresh(path: &Path) -> anyhow::Result<AccessToken> {
    refresh_with(path, &REFRESH_RETRY_DELAYS, post_token)
}

fn refresh_with(
    path: &Path,
    delays: &[u64],
    send: impl Fn(&str, &[(&str, &str)]) -> anyhow::Result<(u16, serde_json::Value)>,
) -> anyhow::Result<AccessToken> {
    let _lock = lock_sign_in(path)?;
    let mut c = load(path)?;
    let rt = c.refresh_token.clone().ok_or_else(|| {
        anyhow::Error::from(SignedOut("not signed in to the Airframes ATC network; run `xng atc login`".into()))
    })?;
    if let Some((cached_rt, at)) = cache().lock().unwrap_or_else(|e| e.into_inner()).get(path) {
        if *cached_rt == rt && at.remaining_s().is_some_and(|r| r > CACHE_MIN_REMAINING_S) {
            return Ok(at.clone());
        }
    }
    let api = c.api.clone().unwrap_or_else(|| DEFAULT_API.to_string());
    let url = format!("{}/auth/token", api.trim_end_matches('/'));
    let fields = [("grant_type", "refresh_token"), ("refresh_token", rt.as_str()), ("client_id", CLIENT_ID)];
    // A refresh whose answer is lost (timeout, dropped connection) has
    // usually rotated the token on the server already. Presenting the same
    // token again soon lets the server see the lost answer and hand out a
    // replacement, so failures are retried here within seconds.
    let mut attempt = 0;
    let (status, v) = loop {
        let failure = match send(&url, &fields) {
            Ok((status, v)) => match classify(status, &v) {
                RefreshAnswer::Temporary => api_error(status, &v),
                _ => break (status, v),
            },
            Err(e) => e,
        };
        let Some(&wait) = delays.get(attempt) else {
            return Err(failure.context("could not refresh the Airframes ATC sign-in; keeping it and trying again later"));
        };
        tracing::warn!("atc sign-in refresh failed ({failure:#}); retrying in {wait}s");
        std::thread::sleep(Duration::from_secs(wait));
        attempt += 1;
    };
    match classify(status, &v) {
        RefreshAnswer::Ok => {}
        // Another holder of this sign-in (outside this lock, e.g. a copy of
        // atc.json on another machine) rotated it moments ago. Not a dead
        // sign-in: the server hands out a replacement after its race window.
        RefreshAnswer::Concurrent => {
            return Err(anyhow::anyhow!(
                "{}; the sign-in was refreshed moments ago, trying again shortly",
                api_error(status, &v)
            ))
        }
        RefreshAnswer::Rejected => {
            return Err(SignedOut(format!(
                "{}; the saved sign-in was rejected, run `xng atc login` again",
                api_error(status, &v)
            ))
            .into())
        }
        RefreshAnswer::Temporary => unreachable!("retried above"),
    }
    let t: TokenResponse = serde_json::from_value(v)?;
    let at = absorb(&mut c, t)?;
    // Save the rotated refresh token at once: the old one is spent. Logout
    // and login take the same lock, so the file is still ours to write.
    save(path, &c)?;
    if let Some(new_rt) = c.refresh_token.clone() {
        cache().lock().unwrap_or_else(|e| e.into_inner()).insert(path.to_path_buf(), (new_rt, at.clone()));
    }
    Ok(at)
}

/// Email + password sign-in. Blocking.
pub fn login_password(path: &Path, api: &str, email: &str, password: &str) -> anyhow::Result<Credentials> {
    let (status, v) = post(
        &format!("{}/auth/login", api.trim_end_matches('/')),
        serde_json::json!({ "email": email, "password": password, "client_id": CLIENT_ID }),
    )?;
    if status >= 400 {
        return Err(api_error(status, &v));
    }
    finish_login(path, api, serde_json::from_value(v)?)
}

/// What the user must do to approve a device sign-in.
#[derive(Debug, Clone, Deserialize)]
pub struct DeviceCode {
    pub device_code: String,
    pub user_code: String,
    pub verification_uri: String,
    #[serde(default)]
    pub verification_uri_complete: Option<String>,
    #[serde(default = "default_interval")]
    pub interval: u64,
    #[serde(default)]
    pub expires_in: Option<u64>,
}

fn default_interval() -> u64 {
    5
}

/// Start the device flow. Blocking.
pub fn device_start(api: &str) -> anyhow::Result<DeviceCode> {
    let (status, v) = post(
        &format!("{}/auth/device/code", api.trim_end_matches('/')),
        serde_json::json!({ "client_id": CLIENT_ID, "scope": SCOPE }),
    )?;
    if status >= 400 {
        return Err(api_error(status, &v));
    }
    Ok(serde_json::from_value(v)?)
}

/// Poll until the user approves (or the code expires). Blocking.
pub fn device_wait(path: &Path, api: &str, dc: &DeviceCode) -> anyhow::Result<Credentials> {
    let mut interval = dc.interval.max(1);
    let deadline = now_s() + dc.expires_in.unwrap_or(900);
    loop {
        // Never sleep past the code's expiry.
        std::thread::sleep(Duration::from_secs(interval.min(deadline.saturating_sub(now_s()))));
        anyhow::ensure!(now_s() < deadline, "the sign-in code expired; run `xng atc login` again");
        let (status, v) = post_token(
            &format!("{}/auth/token", api.trim_end_matches('/')),
            &[("grant_type", DEVICE_GRANT), ("device_code", dc.device_code.as_str()), ("client_id", CLIENT_ID)],
        )?;
        if status < 400 {
            return finish_login(path, api, serde_json::from_value(v)?);
        }
        match v.get("error").and_then(|e| e.as_str()) {
            Some("authorization_pending") => {}
            Some("slow_down") => interval += 5,
            Some("access_denied") => anyhow::bail!("the sign-in was declined"),
            Some("expired_token") => anyhow::bail!("the sign-in code expired; run `xng atc login` again"),
            _ => return Err(api_error(status, &v)),
        }
    }
}

fn finish_login(path: &Path, api: &str, t: TokenResponse) -> anyhow::Result<Credentials> {
    if let Some(e) = &t.error {
        anyhow::bail!("{e}: {}", t.error_description.clone().unwrap_or_default());
    }
    let _ = &t.message;
    let _lock = lock_sign_in(path)?;
    let mut c = load(path)?;
    c.api = (api != DEFAULT_API).then(|| api.to_string());
    let had_refresh = t.refresh_token.is_some();
    absorb(&mut c, t)?;
    anyhow::ensure!(
        had_refresh,
        "the Airframes API did not return a refresh token for the feeder client; nothing was saved"
    );
    if c.feeder_id.is_none() {
        c.feeder_id = Some(uuid::Uuid::new_v4().to_string());
    }
    save(path, &c)?;
    Ok(c)
}

/// Forget the sign-in (the feeder id is kept so feeds keep their identity).
pub fn logout(path: &Path) -> anyhow::Result<bool> {
    let _lock = lock_sign_in(path)?;
    cache().lock().unwrap_or_else(|e| e.into_inner()).remove(path);
    let mut c = load(path)?;
    let was = c.refresh_token.take().is_some();
    c.username = None;
    c.user_id = None;
    save(path, &c)?;
    Ok(was)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credentials_round_trip_private() {
        let dir = std::env::temp_dir().join(format!("xng-atc-{}", uuid::Uuid::new_v4()));
        let p = dir.join("atc.json");
        let id = feeder_id(&p).unwrap();
        assert_eq!(feeder_id(&p).unwrap(), id, "feeder id is stable");
        let mut c = load(&p).unwrap();
        c.refresh_token = Some("r1".into());
        save(&p, &c).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o600);
        }
        assert!(logout(&p).unwrap());
        let c = load(&p).unwrap();
        assert!(c.refresh_token.is_none());
        assert_eq!(c.feeder_id.as_deref(), Some(id.as_str()));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn reads_jwt_expiry() {
        use base64::Engine as _;
        let b = |s: &str| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(s);
        let t = format!("{}.{}.sig", b("{\"alg\":\"EdDSA\"}"), b("{\"sub\":\"1\",\"exp\":1800000000}"));
        assert_eq!(jwt_exp(&t), Some(1_800_000_000));
        assert_eq!(jwt_exp("dev:1"), None);
    }

    fn signed_in(rt: &str) -> (PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!("xng-atc-{}", uuid::Uuid::new_v4()));
        let p = dir.join("atc.json");
        let c = Credentials {
            api: Some("http://api.test".into()),
            refresh_token: Some(rt.into()),
            feeder_id: Some(uuid::Uuid::new_v4().to_string()),
            ..Default::default()
        };
        save(&p, &c).unwrap();
        (dir, p)
    }

    fn ok(rt: &str) -> anyhow::Result<(u16, serde_json::Value)> {
        Ok((200, serde_json::json!({"access_token": format!("at-{rt}"), "token_type": "Bearer", "expires_in": 3600, "refresh_token": rt})))
    }

    #[test]
    fn only_invalid_grant_is_a_sign_out() {
        let j = |v: serde_json::Value| v;
        assert_eq!(classify(200, &j(serde_json::json!({"access_token": "a"}))), RefreshAnswer::Ok);
        assert_eq!(classify(200, &j(serde_json::json!({"message": "<html>"}))), RefreshAnswer::Temporary);
        assert_eq!(classify(400, &j(serde_json::json!({"error": "invalid_grant"}))), RefreshAnswer::Rejected);
        assert_eq!(classify(401, &j(serde_json::json!({"error": "invalid_grant"}))), RefreshAnswer::Rejected);
        assert_eq!(
            classify(400, &j(serde_json::json!({"error": "invalid_grant", "reason": "concurrent"}))),
            RefreshAnswer::Concurrent
        );
        // The 0.123.9 outage: JSON bodies arrived empty.
        assert_eq!(classify(400, &j(serde_json::json!({"error": "unsupported_grant_type"}))), RefreshAnswer::Temporary);
        assert_eq!(classify(400, &j(serde_json::json!({"error": "invalid_request"}))), RefreshAnswer::Temporary);
        assert_eq!(classify(401, &j(serde_json::json!({"error": "invalid_client"}))), RefreshAnswer::Temporary);
        assert_eq!(classify(503, &j(serde_json::json!({"error": "unauthorized_client"}))), RefreshAnswer::Temporary);
        assert_eq!(classify(502, &j(serde_json::json!({"message": "Bad Gateway"}))), RefreshAnswer::Temporary);
        assert_eq!(classify(429, &j(serde_json::json!({}))), RefreshAnswer::Temporary);
        assert!(body_not_understood(400, &serde_json::json!({"error": "unsupported_grant_type"})));
        assert!(body_not_understood(415, &serde_json::json!({})));
        assert!(!body_not_understood(400, &serde_json::json!({"error": "invalid_grant"})));
    }

    #[test]
    fn refresh_saves_the_rotated_token_and_shares_the_access_token() {
        let (dir, p) = signed_in("r1");
        let calls = std::sync::atomic::AtomicUsize::new(0);
        let send = |url: &str, f: &[(&str, &str)]| {
            calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            assert_eq!(url, "http://api.test/auth/token");
            assert!(f.contains(&("grant_type", "refresh_token")) && f.contains(&("refresh_token", "r1")));
            ok("r2")
        };
        let at = refresh_with(&p, &[], send).unwrap();
        assert_eq!(at.token, "at-r2");
        assert_eq!(load(&p).unwrap().refresh_token.as_deref(), Some("r2"));
        // A second caller (another output) gets the same access token.
        let again = refresh_with(&p, &[], |_: &str, _: &[(&str, &str)]| panic!("no second rotation")).unwrap();
        assert_eq!(again.token, "at-r2");
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn temporary_failures_keep_the_sign_in() {
        let (dir, p) = signed_in("r1");
        for answer in [
            (400, serde_json::json!({"error": "unsupported_grant_type"})),
            (503, serde_json::json!({"error": "unauthorized_client"})),
            (502, serde_json::json!({"message": "<html>bad gateway</html>"})),
        ] {
            let e = refresh_with(&p, &[0, 0], |_: &str, _: &[(&str, &str)]| Ok(answer.clone())).unwrap_err();
            assert!(!is_signed_out(&e), "{e:#}");
            assert_eq!(load(&p).unwrap().refresh_token.as_deref(), Some("r1"));
        }
        let e = refresh_with(&p, &[0], |_: &str, _: &[(&str, &str)]| Err(anyhow::anyhow!("connection reset"))).unwrap_err();
        assert!(!is_signed_out(&e));
        // A failure that clears up within the retries is no failure at all.
        let n = std::sync::atomic::AtomicUsize::new(0);
        let at = refresh_with(&p, &[0, 0], |_: &str, _: &[(&str, &str)]| {
            if n.fetch_add(1, std::sync::atomic::Ordering::SeqCst) < 2 {
                Ok((500, serde_json::json!({"message": "Internal server error"})))
            } else {
                ok("r2")
            }
        })
        .unwrap();
        assert_eq!(at.token, "at-r2");
        assert_eq!(load(&p).unwrap().refresh_token.as_deref(), Some("r2"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn invalid_grant_is_signed_out_but_keeps_the_file() {
        let (dir, p) = signed_in("r1");
        let e = refresh_with(&p, &[0, 0], |_: &str, _: &[(&str, &str)]| {
            Ok((400, serde_json::json!({"error": "invalid_grant", "error_description": "Refresh token is invalid or revoked"})))
        })
        .unwrap_err();
        assert!(is_signed_out(&e));
        assert_eq!(load(&p).unwrap().refresh_token.as_deref(), Some("r1"));
        let e = refresh_with(&p, &[], |_: &str, _: &[(&str, &str)]| {
            Ok((400, serde_json::json!({"error": "invalid_grant", "reason": "concurrent"})))
        })
        .unwrap_err();
        assert!(!is_signed_out(&e));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Two outputs refreshing at once must never present a spent token
    /// (the server revokes the whole sign-in when one comes back later).
    #[test]
    fn concurrent_refreshes_never_reuse_a_token() {
        let (dir, p) = signed_in("r0");
        let issued = std::sync::Arc::new(std::sync::Mutex::new(0u32));
        let threads: Vec<_> = (0..8)
            .map(|_| {
                let (p, issued) = (p.clone(), issued.clone());
                std::thread::spawn(move || {
                    // Each thread clears the shared access token so it rotates.
                    cache().lock().unwrap().remove(&p);
                    refresh_with(&p, &[], |_: &str, f: &[(&str, &str)]| {
                        let mut n = issued.lock().unwrap();
                        let presented = f.iter().find(|(k, _)| *k == "refresh_token").unwrap().1;
                        assert_eq!(presented, format!("r{n}"), "a spent refresh token was presented");
                        std::thread::sleep(Duration::from_millis(5));
                        *n += 1;
                        ok(&format!("r{n}"))
                    })
                    .unwrap();
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        let n = *issued.lock().unwrap();
        assert_eq!(load(&p).unwrap().refresh_token, Some(format!("r{n}")));
        let _ = std::fs::remove_dir_all(dir);
    }
}
