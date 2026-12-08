//! Airframes ATC feeder sign-in (`xng atc login`) and token refresh.
//!
//! Sign-in uses the api-server's OAuth-style endpoints with client id
//! `airframes-feeder` and scope `atc:feed`: the device flow (approve on any
//! browser) or email + password. Only the rotating refresh token is stored,
//! with the feeder id, in `~/.config/xng/atc.json` (mode 0600). Access tokens
//! live an hour and are minted from the refresh token before each connect.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const CLIENT_ID: &str = "airframes-feeder";
pub const SCOPE: &str = "atc:feed";
pub const DEFAULT_API: &str = "https://api.airframes.io";
const DEVICE_GRANT: &str = "urn:ietf:params:oauth:grant-type:device_code";
/// Waits between retries of a refresh that failed on the network.
const REFRESH_RETRY_DELAYS: [u64; 3] = [2, 5, 15];

/// A transport failure (no HTTP response at all), as opposed to an answer.
fn is_network_error(e: &anyhow::Error) -> bool {
    matches!(e.downcast_ref::<ureq::Error>(), Some(ureq::Error::Transport(_)))
        || e.downcast_ref::<std::io::Error>().is_some()
}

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
        // Flushed to disk before the rename: a power cut (common on a Pi)
        // must leave either the old file or the new one, never an empty one.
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
    #[cfg(unix)]
    if let Some(dir) = path.parent() {
        // Make the rename itself durable.
        let _ = std::fs::File::open(if dir.as_os_str().is_empty() { Path::new(".") } else { dir })
            .and_then(|d| d.sync_all());
    }
    Ok(())
}

/// The feeder id in `path`, created (and saved) on first use.
pub fn feeder_id(path: &Path) -> anyhow::Result<String> {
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
    let (status, text) = match resp {
        Ok(r) => (r.status(), r.into_string()?),
        Err(ureq::Error::Status(code, r)) => (code, r.into_string().unwrap_or_default()),
        Err(e) => return Err(e.into()),
    };
    let v = serde_json::from_str(&text).unwrap_or_else(|_| serde_json::json!({ "message": text }));
    Ok((status, v))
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

/// Mint an access token from the stored refresh token (rotating it).
/// Blocking: call from `spawn_blocking`.
pub fn refresh(path: &Path) -> anyhow::Result<AccessToken> {
    let mut c = load(path)?;
    let disk_rt = c
        .refresh_token
        .clone()
        .ok_or_else(|| anyhow::anyhow!("not signed in to the Airframes ATC network; run `xng atc login`"))?;
    // A rotation whose new token could not be written (disk full, read-only
    // card) is kept in memory: use it rather than the stale token on disk,
    // and try to save it again.
    // `on_disk` tracks what atc.json holds as far as this call knows.
    let mut on_disk = disk_rt.clone();
    let rt = match unsaved_newer(path, &disk_rt) {
        Some(newer) => {
            c.refresh_token = Some(newer.clone());
            match save(path, &c) {
                Ok(()) => {
                    forget_unsaved(path);
                    on_disk = newer.clone();
                }
                Err(e) => tracing::warn!("atc sign-in: still cannot save the refreshed sign-in to {}: {e:#}", path.display()),
            }
            newer
        }
        None => disk_rt.clone(),
    };
    let api = c.api.clone().unwrap_or_else(|| DEFAULT_API.to_string());
    // A refresh whose response is lost (timeout, dropped connection) has
    // usually already rotated the token on the server. Retrying the same
    // token soon is what lets the server recognise the lost response and
    // re-exchange it, so network errors are retried here within seconds
    // rather than on the feed's next reconnect a minute or more later.
    let url = format!("{}/auth/token", api.trim_end_matches('/'));
    let body = serde_json::json!({ "grant_type": "refresh_token", "refresh_token": rt, "client_id": CLIENT_ID });
    let mut attempt = 0;
    let (status, v) = loop {
        match post(&url, body.clone()) {
            Ok(r) => break r,
            Err(e) if attempt < REFRESH_RETRY_DELAYS.len() && is_network_error(&e) => {
                let wait = REFRESH_RETRY_DELAYS[attempt];
                tracing::warn!("atc sign-in refresh failed ({e:#}); retrying in {wait}s");
                std::thread::sleep(Duration::from_secs(wait));
                attempt += 1;
            }
            Err(e) => return Err(e),
        }
    };
    if status >= 400 {
        // The server saw this token used moments ago (our own lost response,
        // or another xng sharing the sign-in). Not a dead sign-in: use a newer
        // token another process saved, or try again after the server's 30 s
        // race window, when it re-exchanges the token.
        if status == 400 && v.get("reason").and_then(|r| r.as_str()) == Some("concurrent") {
            if let Ok(now) = load(path) {
                // Only when another process saved a token we have not tried.
                if now.refresh_token.as_deref().is_some_and(|cur| cur != on_disk && cur != rt) {
                    return refresh(path);
                }
            }
            return Err(anyhow::anyhow!(
                "{}; the sign-in was refreshed moments ago, trying again shortly",
                api_error(status, &v)
            ));
        }
        // Nothing here deletes or forgets the saved sign-in: a rejection may
        // be a server fault (api-server 0.123.9 answered every refresh with
        // 400 unsupported_grant_type), so the feed keeps retrying, slowly,
        // and picks up a new `xng atc login` without a restart.
        if status == 400 && v.get("error").and_then(|e| e.as_str()) == Some("invalid_grant") {
            return Err(anyhow::Error::from(SignInRejected(format!(
                "{}; the saved sign-in was revoked or has expired: run `xng atc login` again (retrying meanwhile)",
                api_error(status, &v)
            ))));
        }
        if status == 400 || status == 401 {
            return Err(anyhow::Error::from(SignInRejected(format!(
                "{}; the server refused the token refresh, retrying",
                api_error(status, &v)
            ))));
        }
        return Err(api_error(status, &v));
    }
    let t: TokenResponse = serde_json::from_value(v)?;
    let at = absorb(&mut c, t)?;
    let new_rt = c.refresh_token.clone().unwrap_or_default();
    // The request took a while: only save if the sign-in on disk is still
    // the one we refreshed, so a logout (or a newer sign-in) meanwhile is
    // not undone.
    let now = load(path)?;
    match now.refresh_token.as_deref() {
        Some(cur) if cur == on_disk || cur == rt => {
            if let Err(e) = save(path, &c) {
                // The server has already rotated the token: losing the new
                // one now would strand the sign-in. Keep it in memory, carry
                // on with the access token, and retry the save next time.
                tracing::error!("atc sign-in: cannot save the refreshed sign-in to {}: {e:#}", path.display());
                remember_unsaved(path, &on_disk, &new_rt);
            } else {
                forget_unsaved(path);
            }
        }
        None => anyhow::bail!("signed out of the Airframes ATC network meanwhile"),
        Some(_) => tracing::debug!("atc sign-in changed while refreshing; keeping the saved one"),
    }
    Ok(at)
}

/// The token refresh was refused (as opposed to failing on the network).
/// The feed retries these slowly instead of hammering the API; it never
/// stops for good, since the refusal can be a server fault and a fresh
/// `xng atc login` is picked up on the next attempt.
#[derive(Debug)]
pub struct SignInRejected(pub String);
impl std::fmt::Display for SignInRejected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for SignInRejected {}

/// Rotated refresh tokens that could not be saved, by credentials file:
/// (token still on disk, newer token from the server).
static UNSAVED: std::sync::Mutex<Vec<(PathBuf, String, String)>> = std::sync::Mutex::new(Vec::new());

fn unsaved_newer(path: &Path, disk_rt: &str) -> Option<String> {
    let u = UNSAVED.lock().unwrap_or_else(|e| e.into_inner());
    u.iter().find(|(p, old, _)| p == path && old == disk_rt).map(|(_, _, new)| new.clone())
}

fn remember_unsaved(path: &Path, disk_rt: &str, new_rt: &str) {
    let mut u = UNSAVED.lock().unwrap_or_else(|e| e.into_inner());
    u.retain(|(p, _, _)| p != path);
    u.push((path.to_path_buf(), disk_rt.to_string(), new_rt.to_string()));
}

fn forget_unsaved(path: &Path) {
    UNSAVED.lock().unwrap_or_else(|e| e.into_inner()).retain(|(p, _, _)| p != path);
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
        let (status, v) = post(
            &format!("{}/auth/token", api.trim_end_matches('/')),
            serde_json::json!({ "grant_type": DEVICE_GRANT, "device_code": dc.device_code, "client_id": CLIENT_ID }),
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
}
