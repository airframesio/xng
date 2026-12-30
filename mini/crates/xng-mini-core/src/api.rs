//! The management interface, the same over USB serial, Wi-Fi and Bluetooth. It follows
//! the one Airframes' app uses for its other decoder boards. The contract is
//! `mini/API.md`; a change there and here goes together.

use crate::auth::{unhex, Nonces};
use crate::update::{Problem, Update, BLOCK};
use crate::{modes::Radio, Radios, Settings};
use alloc::{format, string::{String, ToString}, vec::Vec};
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
    /// Anyone nearby. Everything that says more than which board it is must
    /// be signed.
    Bluetooth,
}

impl Via {
    /// Others could listen in or pretend, so changes need a signature and
    /// secrets stay out.
    fn open(self) -> bool {
        matches!(self, Self::Network | Self::Bluetooth)
    }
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
    /// Its firmware image in `mini/images.json`.
    pub image: &'static str,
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
    /// Write a block of new firmware beside the running one.
    fn write_firmware(&mut self, offset: u32, block: &[u8]) -> bool;
    /// Start the new firmware at the next start.
    fn use_firmware(&mut self) -> bool;
    /// The running firmware is new and has yet to show that it works.
    fn on_trial(&self) -> bool;
    /// The last new firmware did not work, and this is the one from before.
    fn rolled_back(&self) -> bool;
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
    /// A header for the answer to a signed request, or empty.
    pub proof: String,
}

fn reply(status: u16, body: Value) -> Reply {
    Reply { status, body, restart: None, proof: String::new() }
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
    update: Option<Update>,
    /// The new firmware is in place and starts in a moment.
    updated: bool,
}

impl Api {
    pub fn new(info: Info, settings: Settings) -> Self {
        Self { info, settings, restart_needed: false, nonces: Nonces::default(), update: None, updated: false }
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
        // A reset takes the password away.
        let key = self.settings.key.clone();
        let signed = !r.authorization.is_empty() && self.nonces.signed(&key, r.method, r.path, r.authorization, r.body, board.now_ms());
        let mut reply = self.decide(r, signed, board);
        if signed {
            reply.proof = crate::auth::proof(&key, r.authorization, reply.status, &reply.body.to_string());
        }
        reply
    }

    fn decide(&mut self, r: &Request, signed: bool, board: &mut impl Board) -> Reply {
        let Some(path) = r.path.strip_prefix("/api/v1/") else { return error(404, "Nothing here.") };
        let radios = self.info.radios;
        // It says less over Bluetooth: walls do not keep that in.
        let free = matches!((r.method, path), ("GET", "system/info" | "nonce"));
        if r.via == Via::Bluetooth && !free && !path.starts_with("update/") && !signed {
            return error(401, "This needs the device password.");
        }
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
            ("GET", "wifi/networks") if radios.wifi && !r.via.open() => return reply(200, board.networks()),
            ("GET", "wifi/networks") if radios.wifi => return error(403, "The networks are listed over USB or in setup mode only."),
            // In setup mode they joined with it.
            ("GET", "key") if !r.via.open() => return reply(200, json!({ "key": self.settings.key })),
            ("GET", "key") => return error(403, "The device password is given out over USB or in setup mode only."),
            ("PUT", _) if path.starts_with("update/") => return self.block(r, &path[7..], board),
            ("PUT", "config") | ("POST", "system/reboot" | "system/reset" | "update") => {}
            _ => return error(404, "Nothing here."),
        }
        if r.via == Via::Network && !signed {
            return error(401, "Changes need the device password.");
        }
        match path {
            "config" => self.change(r, board),
            "system/reboot" => self.reboot(r),
            "update" => self.begin_update(r, board),
            _ if r.via.open() => error(403, "Reset the board over USB or in setup mode."),
            _ => {
                // The board makes itself a new password when it starts.
                self.store(Settings::default(), board, Some(Start::Normal))
            }
        }
    }

    /// Updates are for boards out of a cable's reach; with one, flash.
    fn begin_update(&mut self, r: &Request, board: &mut impl Board) -> Reply {
        if r.via == Via::Usb {
            return error(400, "Over USB, flash the board instead.");
        }
        if self.updated || board.on_trial() {
            return error(409, "The last update is not finished. Try again in a few minutes.");
        }
        let Ok(v) = serde_json::from_slice::<Value>(r.body) else { return error(400, "Send JSON.") };
        if v["image"].as_str() != Some(self.info.image) {
            return error(409, format!("This board needs the image {}.", self.info.image));
        }
        let size = v["size"].as_u64().and_then(|n| n.try_into().ok());
        let sha256 = v["sha256"].as_str().and_then(unhex).and_then(|h| h.try_into().ok());
        let (Some(size), Some(sha256)) = (size, sha256) else {
            return error(422, "An update needs its size and sha256.");
        };
        let mut id = [0; 8];
        board.random(&mut id);
        // One that was under way ends: whoever began this one may do so.
        self.update = Update::new(id, size, sha256, board.now_ms());
        match &self.update {
            Some(u) => reply(200, json!({ "id": u.id, "block": BLOCK, "received": 0 })),
            None => error(422, "This does not fit the board's memory."),
        }
    }

    /// `at`: `<id>/<offset>`. Not signed: the signed beginning has the hash of
    /// it all, and the ID keeps others from getting in between.
    fn block(&mut self, r: &Request, at: &str, board: &mut impl Board) -> Reply {
        self.expire_update(board);
        let place = at.split_once('/').and_then(|(id, offset)| Some((id, offset.parse().ok()?)));
        let Some((update, offset)) = self.update.as_mut().zip(place).filter(|(u, (id, _))| u.id == *id).map(|(u, (_, o))| (u, o))
        else {
            return error(404, "There is no such update. Begin again.");
        };
        let now_ms = board.now_ms();
        let problem = match update.take(offset, r.body, self.info.image, now_ms, |o, b| board.write_firmware(o, b)) {
            Ok(false) => return reply(200, json!({ "received": update.received })),
            Err(Problem::Gap(received)) => {
                return reply(409, json!({ "error": "The blocks must come in order.", "received": received }));
            }
            Err(Problem::Length) => return error(422, format!("Send {BLOCK} bytes, and in the last block the rest.")),
            Ok(true) if board.use_firmware() => {
                let received = update.received;
                (self.update, self.updated) = (None, true);
                return Reply { restart: Some(Start::Normal), ..reply(200, json!({ "received": received, "restarting": true })) };
            }
            Err(Problem::Foreign) => error(422, format!("This is not firmware for this board. It needs the image {}.", self.info.image)),
            Err(Problem::Damaged) => error(422, "The update arrived damaged. Try again."),
            Ok(true) | Err(Problem::Flash) => error(500, "The update could not be stored."),
        };
        self.update = None;
        problem
    }

    /// New firmware is coming in: the radios can wait.
    pub fn updating(&mut self, board: &impl Board) -> bool {
        self.expire_update(board);
        self.updated || self.update.is_some()
    }

    /// The next start is into new firmware.
    pub fn updated(&self) -> bool {
        self.updated
    }

    fn expire_update(&mut self, board: &impl Board) {
        self.update = self.update.take().filter(|u| u.alive(board.now_ms()));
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
            "image": i.image,
            "screen": i.radios.screen,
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
        let update = self.update.as_ref().filter(|u| u.alive(board.now_ms()));
        let state = match update {
            Some(_) => "receiving",
            None if self.updated => "restarting",
            None if board.on_trial() => "trial",
            None => "idle",
        };
        v["update"] = json!({
            "state": state,
            "received": update.map(|u| u.received),
            "size": update.map(|u| u.size),
            "rolled_back": board.rolled_back(),
        });
        for (key, radio) in [("wifi", Radio::Wifi), ("bluetooth", Radio::Bluetooth), ("sx1262", Radio::Sx1262)] {
            if self.info.radios.have(radio) {
                let job = self.settings.task(self.info.radios, radio);
                let error = board.trouble(radio).filter(|_| job.is_some());
                let state = match (&job, &error) {
                    (None, _) => "off",
                    (_, Some(_)) => "error",
                    _ if radio != Radio::Sx1262 && (self.info.mode == "setup" || update.is_some()) => "paused",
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
            Ok(new) if r.via.open() && !new.wifi.same_access(&self.settings.wifi) => {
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
        flash: Vec<u8>,
        used: bool,
        trial: bool,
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
        fn write_firmware(&mut self, offset: u32, block: &[u8]) -> bool {
            self.flash.truncate(offset as usize);
            self.flash.extend(block);
            !self.broken
        }
        fn use_firmware(&mut self) -> bool {
            self.used = true;
            true
        }
        fn on_trial(&self) -> bool {
            self.trial
        }
        fn rolled_back(&self) -> bool {
            false
        }
    }

    const PASSWORD: &str = "correct horse battery";

    fn api() -> Api {
        let info = Info {
            version: "0.1.0",
            board: "Test",
            image: "test",
            id: "e4b0638ad404".into(),
            radios: Radios { wifi: true, wifi_5ghz: false, bluetooth: true, sx1262: true, screen: true },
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
        let r = ask(&mut a, &mut f, n, "PUT", path, &good, body);
        assert_eq!((r.status, &r.proof), (200, &crate::auth::proof(key, &good, 200, &r.body.to_string())));
        // Reading can be signed too, to be sure of the answer.
        let status = "/api/v1/status";
        let read = sign(&mut a, &mut f, key, "GET", status, "");
        assert!(!ask(&mut a, &mut f, n, "GET", status, &read, "").proof.is_empty());
        let r = ask(&mut a, &mut f, n, "GET", status, &read, "");
        assert_eq!((r.status, r.proof.as_str()), (200, ""), "a used nonce");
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
        assert_eq!((&o["id"], &o["default"], o["choices"].as_array().unwrap().len()), (&json!("speed"), &json!("1200"), 2));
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

    /// Begin an update with `data`; the path of its blocks.
    fn begin(a: &mut Api, f: &mut Fake, via: Via, data: &[u8]) -> String {
        use sha2::{Digest, Sha256};
        let body = json!({ "image": "test", "size": data.len(), "sha256": crate::Hex(&Sha256::digest(data)).to_string() }).to_string();
        let s = sign(a, f, "ABCD-EFGH-JKMN", "POST", "/api/v1/update", &body);
        let r = ask(a, f, via, "POST", "/api/v1/update", &s, &body);
        assert_eq!((r.status, &r.body["block"]), (200, &json!(4096)), "{}", r.body);
        format!("/api/v1/update/{}", r.body["id"].as_str().unwrap())
    }

    fn send(a: &mut Api, f: &mut Fake, path: &str, offset: usize, block: &[u8]) -> Reply {
        let path = format!("{path}/{offset}");
        a.handle(&Request { via: Via::Bluetooth, method: "PUT", path: &path, authorization: "", body: block }, f)
    }

    #[test]
    fn new_firmware_comes_in_over_the_air() {
        let data = crate::update::tests::firmware("test", 10_000);
        for via in [Via::Network, Via::Bluetooth] {
            let (mut a, mut f) = (api(), Fake::default());
            let state = |a: &mut Api, f: &mut Fake| ask(a, f, Via::Usb, "GET", "/api/v1/status", "", "").body["update"].clone();
            assert_eq!(state(&mut a, &mut f)["state"], "idle");
            let path = begin(&mut a, &mut f, via, &data);
            assert_eq!(send(&mut a, &mut f, "/api/v1/update/0", 0, &data[..4096]).status, 404);
            assert_eq!(send(&mut a, &mut f, &path, 0, &data[..4096]).body, json!({ "received": 4096 }));
            let gap = send(&mut a, &mut f, &path, 8192, &data[8192..]);
            assert_eq!((gap.status, &gap.body["received"]), (409, &json!(4096)));
            assert_eq!(state(&mut a, &mut f), json!({ "state": "receiving", "received": 4096, "size": 10_000, "rolled_back": false }));
            assert_eq!(send(&mut a, &mut f, &path, 4096, &data[4096..8192]).status, 200);
            assert!(!f.used);
            let last = send(&mut a, &mut f, &path, 8192, &data[8192..]);
            assert_eq!((last.status, last.restart, f.used), (200, Some(Start::Normal), true));
            assert_eq!(state(&mut a, &mut f)["state"], "restarting");
            assert_eq!(f.flash, data);
        }
    }

    #[test]
    fn firmware_that_must_not_get_in() {
        let (mut a, mut f) = (api(), Fake::default());
        let good = crate::update::tests::firmware("test", 5000);
        let hash = "00".repeat(32);
        let body = |image: &str, size: u32| json!({ "image": image, "size": size, "sha256": hash }).to_string();
        for via in [Via::Network, Via::Bluetooth] {
            assert_eq!(ask(&mut a, &mut f, via, "POST", "/api/v1/update", "", &body("test", 5000)).status, 401);
        }
        for (via, b, status) in [
            (Via::Usb, body("test", 5000), 400),
            (Via::Setup, body("other", 5000), 409),
            (Via::Setup, body("test", 4_000_000), 422),
            (Via::Setup, body("test", 0), 422),
            (Via::Setup, r#"{"image":"test","size":5000}"#.into(), 422),
            (Via::Setup, "x".into(), 400),
        ] {
            assert_eq!(ask(&mut a, &mut f, via, "POST", "/api/v1/update", "", &b).status, status, "{b}");
        }
        // Another board's, though announced as this one's.
        let foreign = crate::update::tests::firmware("other", 5000);
        let path = begin(&mut a, &mut f, Via::Network, &foreign);
        assert_eq!(send(&mut a, &mut f, &path, 0, &foreign[..4096]).status, 422);
        assert!(f.flash.is_empty());
        // Changed on the way.
        let path = begin(&mut a, &mut f, Via::Network, &good);
        assert_eq!(send(&mut a, &mut f, &path, 0, &good[..4096]).status, 200);
        assert_eq!(send(&mut a, &mut f, &path, 4096, &[0; 904]).status, 422);
        assert_eq!(send(&mut a, &mut f, &path, 4096, &good[4096..]).status, 404);
        // Given up on.
        let path = begin(&mut a, &mut f, Via::Network, &good);
        f.now += 60_000;
        assert_eq!(send(&mut a, &mut f, &path, 0, &good[..4096]).status, 404);
        assert!(!a.updating(&f) && !f.used);
        // The old version is still needed.
        f.trial = true;
        assert_eq!(ask(&mut a, &mut f, Via::Setup, "POST", "/api/v1/update", "", &body("test", 5000)).status, 409);
    }

    #[test]
    fn bluetooth_tells_strangers_little() {
        let (mut a, mut f) = (api(), Fake::default());
        let b = Via::Bluetooth;
        assert_eq!(ask(&mut a, &mut f, b, "GET", "/api/v1/system/info", "", "").status, 200);
        for path in ["status", "config", "lines", "modes", "key", "wifi/networks", "nope"].map(|p| format!("/api/v1/{p}")) {
            assert_eq!(ask(&mut a, &mut f, b, "GET", &path, "", "").status, 401, "{path}");
            let s = sign(&mut a, &mut f, "ABCD-EFGH-JKMN", "GET", &path, "");
            let status = ask(&mut a, &mut f, b, "GET", &path, &s, "").status;
            let want = if path.ends_with("key") || path.ends_with("networks") { 403 } else if path.ends_with("nope") { 404 } else { 200 };
            assert_eq!(status, want, "{path}");
        }
        for (path, body, want) in [("config", r#"{"name":"Roof"}"#, 200), ("config", r#"{"wifi":{"ssid":"evil"}}"#, 403)] {
            let path = format!("/api/v1/{path}");
            assert_eq!(ask(&mut a, &mut f, b, "PUT", &path, "", body).status, 401);
            let s = sign(&mut a, &mut f, "ABCD-EFGH-JKMN", "PUT", &path, body);
            assert_eq!(ask(&mut a, &mut f, b, "PUT", &path, &s, body).status, want);
        }
    }

    #[test]
    fn a_failed_write_changes_nothing() {
        let (mut a, mut f) = (api(), Fake { broken: true, ..Default::default() });
        assert_eq!(ask(&mut a, &mut f, Via::Usb, "PUT", "/api/v1/config", "", r#"{"name":"x"}"#).status, 500);
        assert_eq!(a.settings().name, "");
    }
}
