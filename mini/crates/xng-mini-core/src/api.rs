//! The management interface, the same over USB serial and Wi-Fi. It follows
//! the one Airframes' app uses for its other decoder boards. The contract is
//! `mini/API.md`; a change there and here goes together.

use crate::auth::Nonces;
use crate::{modes::Radio, Radios, Settings};
use alloc::{format, string::String, vec::Vec};
use serde_json::{json, Value};

/// How an app recognizes the board, on the network and in its answers.
pub const PRODUCT: &str = "Airframes Decoder";
/// Where the received lines are offered on a joined network.
pub const LINES_PORT: u16 = 4164;

/// Where a request came from, which decides what it may do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Via {
    /// Whoever holds the cable holds the board.
    Usb,
    /// The board's own setup network, which only its password opens.
    Setup,
    /// A joined network: anyone on it. Requests must be signed.
    Network,
}

/// What the board does after a restart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Start {
    /// As the settings say.
    Normal,
    /// Open the setup network.
    Setup,
}

/// Its ID and name for people. With a settings page it is an Airwaves OS Mini,
/// without one an xng-mini.
pub const fn product(radios: Radios) -> (&'static str, &'static str) {
    if radios.wifi {
        ("airwaves-os-mini", "Airwaves OS Mini")
    } else {
        ("xng-mini", "xng-mini")
    }
}

/// What the board is.
pub struct Info {
    pub version: &'static str,
    pub board: &'static str,
    /// The chip's address, as 12 hex digits.
    pub id: String,
    pub radios: Radios,
    /// What it is doing: `listen`, `setup` or `network`.
    pub mode: &'static str,
}

impl Info {
    /// The board's name on a network, and its setup network's.
    pub fn hostname(&self) -> String {
        format!("airframes-{}", self.id.get(6..).unwrap_or(&self.id))
    }
}

/// What the interface needs from the board.
pub trait Board {
    /// Counters, as a JSON object.
    fn status(&self) -> Value;
    /// Why this radio is not receiving, if it should and does not.
    fn trouble(&self, radio: Radio) -> Option<String>;
    /// The latest lines sent to xng, the oldest first.
    fn lines(&self) -> Value;
    /// Wi-Fi networks near the board, as [`crate::join::list`] makes it.
    /// Looks for them again where it can.
    fn networks(&mut self) -> Value;
    fn now_ms(&self) -> u64;
    fn random(&mut self, out: &mut [u8]);
    /// Keep the settings. False: they could not be written.
    fn save(&mut self, settings: &Settings) -> bool;
}

pub struct Request<'a> {
    pub via: Via,
    pub method: &'a str,
    pub path: &'a str,
    /// `Airframes <nonce> <signature>`, or empty.
    pub authorization: &'a str,
    pub body: &'a [u8],
}

#[derive(Debug, PartialEq)]
pub struct Reply {
    pub status: u16,
    pub body: Value,
    /// Restart once the reply is out.
    pub restart: Option<Start>,
}

fn reply(status: u16, body: Value) -> Reply {
    Reply { status, body, restart: None }
}

fn error(status: u16, message: impl Into<String>) -> Reply {
    reply(status, json!({ "error": message.into() }))
}

pub struct Api {
    pub info: Info,
    settings: Settings,
    /// The Wi-Fi settings differ from those the board started with. The rest
    /// takes effect at once.
    restart_needed: bool,
    nonces: Nonces,
}

impl Api {
    pub fn new(info: Info, settings: Settings) -> Self {
        Self { info, settings, restart_needed: false, nonces: Nonces::default() }
    }

    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    /// What people call the board.
    pub fn name(&self) -> String {
        if !self.settings.name.is_empty() {
            return self.settings.name.clone();
        }
        format!("{} {}", self.info.board, self.info.id.get(8..).unwrap_or(&self.info.id).to_uppercase())
    }

    /// One line from USB: `METHOD /path` and perhaps a JSON body. The answer
    /// is one line too, `@ <status> <json>`. `None`: not a request.
    pub fn handle_line(&mut self, line: &str, board: &mut impl Board) -> Option<(String, Option<Start>)> {
        let mut parts = line.trim().splitn(3, ' ');
        let (method, path) = (parts.next()?, parts.next()?);
        if !path.starts_with('/') {
            return None;
        }
        let body = parts.next().unwrap_or("").as_bytes();
        let r = self.handle(&Request { via: Via::Usb, method, path, authorization: "", body }, board);
        Some((format!("@ {} {}", r.status, r.body), r.restart))
    }

    pub fn handle(&mut self, r: &Request, board: &mut impl Board) -> Reply {
        let Some(path) = r.path.strip_prefix("/api/v1/") else { return error(404, "Nothing here.") };
        let radios = self.info.radios;
        // Reading is open, as on Airframes' other devices. Changes are not:
        // the board knows a Wi-Fi password and sits where people cannot see it.
        match (r.method, path) {
            ("GET", "system/info") => return reply(200, self.describe(board)),
            ("GET", "status") => return reply(200, self.status(board)),
            ("GET", "config") => return reply(200, self.settings.view(radios)),
            ("GET", "modes") => return reply(200, modes(radios)),
            ("GET", "lines") => return reply(200, board.lines()),
            ("GET", "nonce") => return reply(200, self.nonce(board)),
            // Not for everyone on a network: the names tell where the board is.
            ("GET", "wifi/networks") if radios.wifi && r.via != Via::Network => return reply(200, board.networks()),
            ("GET", "wifi/networks") if radios.wifi => return error(403, "The networks are listed over USB or in setup mode only."),
            // In setup mode they joined with it.
            ("GET", "key") if r.via != Via::Network => return reply(200, json!({ "key": self.settings.key })),
            ("GET", "key") => return error(403, "The device password is given out over USB or in setup mode only."),
            ("PUT", "config") | ("POST", "system/reboot" | "system/reset") => {}
            _ => return error(404, "Nothing here."),
        }
        let signed = |nonces: &mut Nonces| {
            nonces.signed(&self.settings.key, r.method, r.path, r.authorization, r.body, board.now_ms())
        };
        if r.via == Via::Network && !signed(&mut self.nonces) {
            return error(401, "Changes need the device password.");
        }
        match path {
            "config" => self.change(r, board),
            "system/reboot" => self.reboot(r),
            _ if r.via == Via::Network => error(403, "Reset the board over USB or in setup mode."),
            _ => {
                // The board makes itself a new password when it starts.
                self.store(Settings::default(), board, Some(Start::Normal))
            }
        }
    }

    fn describe(&self, board: &impl Board) -> Value {
        let i = &self.info;
        let has = |r| i.radios.have(r);
        json!({
            "product": PRODUCT,
            "device_id": i.id,
            "device_name": self.name(),
            "hostname": i.hostname(),
            "edition": product(i.radios).0,
            "product_name": product(i.radios).1,
            "board": i.board,
            "firmware": i.version,
            "uptime_seconds": board.now_ms() / 1000,
            "output": "lines",
            "auth": "signature",
            "mode": i.mode,
            "radios": {
                "wifi": has(Radio::Wifi),
                "wifi_5ghz": i.radios.wifi_5ghz,
                "bluetooth": has(Radio::Bluetooth),
                "sx1262": has(Radio::Sx1262),
            },
        })
    }

    fn status(&self, board: &impl Board) -> Value {
        let mut v = board.status();
        v["restart_needed"] = self.restart_needed.into();
        for (key, radio) in [("wifi", Radio::Wifi), ("bluetooth", Radio::Bluetooth), ("sx1262", Radio::Sx1262)] {
            if self.info.radios.have(radio) {
                let job = self.settings.task(self.info.radios, radio);
                let error = board.trouble(radio).filter(|_| job.is_some());
                let state = match (&job, &error) {
                    (None, _) => "off",
                    (_, Some(_)) => "error",
                    _ if radio != Radio::Sx1262 && self.info.mode == "setup" => "paused",
                    _ => "listening",
                };
                v["radios"][key] = json!({ "state": state, "mode": job.map(|t| t.mode.id), "error": error });
            }
        }
        v
    }

    fn change(&mut self, r: &Request, board: &mut impl Board) -> Reply {
        let Ok(patch) = serde_json::from_slice::<Value>(r.body) else { return error(400, "Send JSON.") };
        match self.settings.patched(&patch, self.info.radios) {
            Err(e) => error(422, e),
            // The request is signed but not encrypted.
            Ok(new) if r.via == Via::Network && !new.wifi.same_access(&self.settings.wifi) => {
                error(403, "Change the Wi-Fi network over USB or in setup mode.")
            }
            Ok(new) => self.store(new, board, None),
        }
    }

    fn store(&mut self, new: Settings, board: &mut impl Board, restart: Option<Start>) -> Reply {
        if new != self.settings {
            if !board.save(&new) {
                return error(500, "The settings could not be stored.");
            }
            self.restart_needed |= new.wifi != self.settings.wifi;
            self.settings = new;
        }
        Reply { restart, ..reply(200, self.settings.view(self.info.radios)) }
    }

    fn reboot(&self, r: &Request) -> Reply {
        let body = if r.body.is_empty() { Ok(Value::Null) } else { serde_json::from_slice::<Value>(r.body) };
        let Ok(body) = body else { return error(400, "Send JSON.") };
        let start = match body.get("mode").map(Value::as_str) {
            None => Start::Normal,
            Some(Some("setup")) if self.info.radios.wifi => Start::Setup,
            _ => return error(422, "The only mode to ask for is setup, on a board with Wi-Fi."),
        };
        Reply { restart: Some(start), ..reply(200, json!({ "ok": true })) }
    }

    fn nonce(&mut self, board: &mut impl Board) -> Value {
        let mut random = [0; 16];
        board.random(&mut random);
        json!({ "nonce": self.nonces.issue(random, board.now_ms()) })
    }
}

fn modes(radios: Radios) -> Value {
    use crate::modes::{Channel, Choice, Mode};
    let hz = |c: &Channel| c.config.frequency_hz();
    let list = |c: &[Channel]| c.iter().map(|c| json!({ "hz": hz(c), "label": c.label })).collect::<Vec<_>>();
    let one = |m: &'static Mode| {
        let channels = m.task().channels();
        let mut v = json!({
            "id": m.id,
            "label": m.label,
            "group": m.group,
            "channels": channels.first().map(hz).into_iter().collect::<Vec<_>>(),
            "max_channels": channels.len().min(1),
            "needs": null,
            "feeds_airframes": false,
            "radio": match m.radio { Radio::Wifi => "wifi", Radio::Bluetooth => "bluetooth", Radio::Sx1262 => "sx1262" },
            "choices": list(channels),
        });
        if let Some(o) = m.option {
            let choice = |c: &Choice| {
                let mut v = json!({ "value": c.value, "label": c.label });
                if !c.channels.is_empty() {
                    v["channels"] = list(c.channels).into();
                }
                v
            };
            let mine = o.choices.iter().filter(|c| radios.wifi_5ghz || !c.needs_5ghz());
            v["options"] = json!([{ "id": o.id, "label": o.label, "default": o.choices[0].value, "choices": mine.map(choice).collect::<Vec<_>>() }]);
        }
        v
    };
    radios.modes().map(one).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Fake {
        now: u64,
        random: u8,
        saved: Option<Settings>,
        broken: bool,
    }

    impl Board for Fake {
        fn status(&self) -> Value {
            json!({})
        }
        fn trouble(&self, radio: Radio) -> Option<String> {
            (radio == Radio::Sx1262).then(|| "no answer".into())
        }
        fn lines(&self) -> Value {
            json!([])
        }
        fn networks(&mut self) -> Value {
            crate::join::list(false, &[])
        }
        fn now_ms(&self) -> u64 {
            self.now
        }
        fn random(&mut self, out: &mut [u8]) {
            self.random += 1;
            out.fill(self.random);
        }
        fn save(&mut self, s: &Settings) -> bool {
            self.saved = Some(s.clone());
            !self.broken
        }
    }

    const PASSWORD: &str = "correct horse battery";

    fn api() -> Api {
        let info = Info {
            version: "0.1.0",
            board: "Test",
            id: "e4b0638ad404".into(),
            radios: Radios { wifi: true, wifi_5ghz: false, bluetooth: true, sx1262: true },
            mode: "listen",
        };
        let mut s = Settings { key: "ABCD-EFGH-JKMN".into(), ..Settings::default() };
        s.wifi.ssid = "home".into();
        s.wifi.password = PASSWORD.into();
        Api::new(info, s)
    }

    fn ask(a: &mut Api, f: &mut Fake, via: Via, method: &str, path: &str, authorization: &str, body: &str) -> Reply {
        a.handle(&Request { via, method, path, authorization, body: body.as_bytes() }, f)
    }

    fn sign(a: &mut Api, f: &mut Fake, key: &str, method: &str, path: &str, body: &str) -> String {
        let n = ask(a, f, Via::Network, "GET", "/api/v1/nonce", "", "").body["nonce"].as_str().unwrap().to_string();
        crate::auth::authorization(key, method, path, &n, body.as_bytes())
    }

    #[test]
    fn nearby_networks_are_not_for_everyone() {
        let (mut a, mut f) = (api(), Fake::default());
        for (via, status) in [(Via::Usb, 200), (Via::Setup, 200), (Via::Network, 403)] {
            assert_eq!(ask(&mut a, &mut f, via, "GET", "/api/v1/wifi/networks", "", "").status, status);
        }
    }

    #[test]
    fn a_network_needs_a_fresh_signature() {
        let (mut a, mut f) = (api(), Fake::default());
        let key = "ABCD-EFGH-JKMN";
        let (path, body) = ("/api/v1/config", r#"{"name":"Roof"}"#);
        let n = Via::Network;
        assert_eq!(ask(&mut a, &mut f, n, "GET", "/api/v1/system/info", "", "").status, 200);
        for (m, p) in [("PUT", path), ("POST", "/api/v1/system/reboot"), ("POST", "/api/v1/system/reset")] {
            let r = ask(&mut a, &mut f, n, m, p, "", body);
            assert_eq!((r.status, r.restart), (401, None), "{m} {p}");
        }
        let good = sign(&mut a, &mut f, key, "PUT", path, body);
        assert_eq!(ask(&mut a, &mut f, n, "PUT", path, &good, body).status, 200);
        // Not twice, not for another body, method, path or key, not late.
        assert_eq!(ask(&mut a, &mut f, n, "PUT", path, &good, body).status, 401);
        for (k, m, p, b) in [(key, "PUT", path, "{}"), (key, "POST", path, body), (key, "PUT", "/api/v1/x", body), ("other", "PUT", path, body)] {
            let s = sign(&mut a, &mut f, k, m, p, b);
            assert_eq!(ask(&mut a, &mut f, n, "PUT", path, &s, body).status, 401);
        }
        let late = sign(&mut a, &mut f, key, "PUT", path, body);
        f.now += crate::auth::NONCE_MS + 1;
        assert_eq!(ask(&mut a, &mut f, n, "PUT", path, &late, body).status, 401);
        // Even signed, a network cannot send the board elsewhere, wipe it or
        // read its password.
        for (m, p, b) in [("PUT", path, r#"{"wifi":{"ssid":"evil"}}"#), ("POST", "/api/v1/system/reset", ""), ("GET", "/api/v1/key", "")] {
            let s = sign(&mut a, &mut f, key, m, p, b);
            assert_eq!(ask(&mut a, &mut f, n, m, p, &s, b).status, 403, "{m} {p}");
        }
        let b = r#"{"wifi":{"join":false}}"#;
        let s = sign(&mut a, &mut f, key, "PUT", path, b);
        assert_eq!(ask(&mut a, &mut f, n, "PUT", path, &s, b).status, 200);
    }

    #[test]
    fn the_wifi_password_never_comes_out() {
        let (mut a, mut f) = (api(), Fake::default());
        for via in [Via::Usb, Via::Setup] {
            for m in ["GET", "PUT", "POST"] {
                for p in ["/api/v1/system/info", "/api/v1/modes", "/api/v1/status", "/api/v1/config", "/api/v1/key", "/api/v1/nope"] {
                    for b in ["", "{}", r#"{"wifi":{"password":1}}"#] {
                        assert!(!ask(&mut a, &mut f, via, m, p, "", b).body.to_string().contains(PASSWORD));
                    }
                }
            }
        }
    }

    #[test]
    fn usb_lines() {
        let (mut a, mut f) = (api(), Fake::default());
        assert_eq!(a.handle_line("hello", &mut f), None);
        assert_eq!(a.handle_line("", &mut f), None);
        let (line, _) = a.handle_line("GET /api/v1/key\r\n", &mut f).unwrap();
        assert_eq!(line, r#"@ 200 {"key":"ABCD-EFGH-JKMN"}"#);
        let (line, _) = a.handle_line(r#"PUT /api/v1/config {"name": "My roof"}"#, &mut f).unwrap();
        assert!(line.starts_with("@ 200 ") && line.contains("My roof"), "{line}");
        assert_eq!(f.saved.as_ref().unwrap().name, "My roof");
        assert_eq!(a.handle_line(r#"POST /api/v1/system/reboot {"mode":"setup"}"#, &mut f).unwrap().1, Some(Start::Setup));
        assert_eq!(a.handle_line("POST /api/v1/system/reboot", &mut f).unwrap().1, Some(Start::Normal));
        assert_eq!(a.handle_line(r#"POST /api/v1/system/reboot {"mode":"off"}"#, &mut f).unwrap().1, None);
        assert!(a.handle_line("DELETE /api/v1/config", &mut f).unwrap().0.starts_with("@ 404"));
        // Only the Wi-Fi settings wait for a restart.
        let waits = |a: &mut Api, f: &mut Fake| ask(a, f, Via::Usb, "GET", "/api/v1/status", "", "").body["restart_needed"] == true;
        a.handle_line(r#"PUT /api/v1/config {"jobs":[{"mode":"meshcore"}]}"#, &mut f);
        assert!(!waits(&mut a, &mut f));
        a.handle_line(r#"PUT /api/v1/config {"wifi":{"stream":true}}"#, &mut f);
        assert!(waits(&mut a, &mut f));
    }

    #[test]
    fn a_reset_forgets_everything() {
        let (mut a, mut f) = (api(), Fake::default());
        let r = ask(&mut a, &mut f, Via::Setup, "POST", "/api/v1/system/reset", "", "");
        assert_eq!((r.status, r.restart), (200, Some(Start::Normal)));
        let s = f.saved.unwrap();
        assert!(s == Settings::default());
    }

    /// What Airframes' app reads of any decoder board.
    #[test]
    fn speaks_the_apps_language() {
        let (mut a, mut f) = (api(), Fake::default());
        let i = ask(&mut a, &mut f, Via::Network, "GET", "/api/v1/system/info", "", "").body;
        assert_eq!((&i["product"], &i["hostname"], &i["device_name"]), (&json!("Airframes Decoder"), &json!("airframes-8ad404"), &json!("Test D404")));
        assert_eq!((&i["edition"], &i["product_name"]), (&json!("airwaves-os-mini"), &json!("Airwaves OS Mini")));
        assert_eq!(product(Radios { sx1262: true, ..Default::default() }).0, "xng-mini");
        let m = ask(&mut a, &mut f, Via::Network, "GET", "/api/v1/modes", "", "").body;
        let one = |id: &str| m.as_array().unwrap().iter().find(|m| m["id"] == id).unwrap();
        assert_eq!((&one("fanet")["channels"], one("fanet").get("options")), (&json!([868_200_000]), None));
        let o = &one("pocsag")["options"][0];
        assert_eq!((&o["id"], &o["default"], o["choices"].as_array().unwrap().len()), (&json!("speed"), &json!("1200"), 3));
        assert_eq!((&o["choices"][1]["channels"][0]["hz"], &one("pocsag")["max_channels"]), (&json!(439_987_500), &json!(1)));
        // This board has no 5 GHz.
        let wifi = &one("rid-wifi")["options"][0]["choices"];
        assert_eq!((wifi.as_array().unwrap().last().unwrap()), &json!({ "value": "11", "label": "11" }));
        let c = ask(&mut a, &mut f, Via::Network, "GET", "/api/v1/config", "", "").body;
        assert_eq!(c["jobs"][0], json!({ "mode": "rid-wifi", "channels": [], "options": { "channel": "hop" } }));
        a.handle_line(r#"PUT /api/v1/config {"jobs":[{"mode":"rid-bt"},{"mode":"fanet"}]}"#, &mut f);
        let s = ask(&mut a, &mut f, Via::Network, "GET", "/api/v1/status", "", "").body;
        assert_eq!(s["radios"]["wifi"], json!({ "state": "off", "mode": null, "error": null }));
        assert_eq!((&s["radios"]["bluetooth"]["state"], &s["radios"]["sx1262"]["error"]), (&json!("listening"), &json!("no answer")));
    }

    #[test]
    fn a_failed_write_changes_nothing() {
        let (mut a, mut f) = (api(), Fake { broken: true, ..Default::default() });
        assert_eq!(ask(&mut a, &mut f, Via::Usb, "PUT", "/api/v1/config", "", r#"{"name":"x"}"#).status, 500);
        assert_eq!(a.settings().name, "");
    }
}
