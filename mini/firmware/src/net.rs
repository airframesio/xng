//! The board on a network: its own while it is being set up, or one it joins.
//! Either way it serves the settings page and the interface in `mini/API.md`.

use crate::state::State;
use alloc::{format, string::String, vec, vec::Vec};
use core::cell::RefCell;
use core::net::Ipv4Addr;
use edge_dhcp::server::{Server, ServerOptions};
use embassy_executor::Spawner;
use embassy_net::tcp::TcpSocket;
use embassy_net::udp::{PacketMetadata, UdpSocket};
use embassy_net::{Config, DhcpConfig, IpAddress, Ipv4Address, Ipv4Cidr, Runner, Stack, StackResources, StaticConfigV4};
use embassy_time::{with_timeout, Duration, Instant, Timer};
use esp_println::println;
use esp_radio::wifi::ap::AccessPointConfig;
use esp_radio::wifi::sta::StationConfig;
use esp_radio::wifi::scan::{ScanConfig, ScanTypeConfig};
use esp_radio::wifi::{AuthenticationMethod, AuthenticationMethodConfig, Config as Wifi, ConnectionError, DisconnectReason};
use esp_radio::wifi::{Interface, WifiController};
use xng_mini_core::api::{Request, Via, LINES_PORT, PRODUCT};
use xng_mini_core::join::{networks, Found, Join, Security, Why};
use xng_mini_core::{auth::own_host, dns, http};

/// The board's address on its setup network.
pub const SETUP_IP: [u8; 4] = [192, 168, 4, 1];
const PAGE: &str = include_str!("../../web/index.html");
/// The page needs nothing from elsewhere, and nothing gets in.
const PAGE_POLICY: &str = "Content-Security-Policy: default-src 'none'; style-src 'unsafe-inline'; \
    script-src 'unsafe-inline'; connect-src 'self'; img-src data:; base-uri 'none'; form-action 'none'\r\n";
const MDNS: Ipv4Address = Ipv4Address::new(224, 0, 0, 251);
const MDNS_PORT: u16 = 5353;
type Controller = &'static RefCell<WifiController<'static>>;

fn password(text: &str) -> Result<AuthenticationMethodConfig, &'static str> {
    if text.is_empty() {
        return Ok(AuthenticationMethodConfig::Open);
    }
    text.try_into().map(AuthenticationMethodConfig::Wpa2Personal).map_err(|_| "the password does not fit")
}

/// Open the setup network. Its name is the board's, its password the device
/// password.
pub async fn open_setup(spawner: Spawner, state: &'static State, controller: Controller) -> Result<(), String> {
    // Before the network opens: a search would leave its channel.
    search(state, &mut controller.borrow_mut()).await;
    // Able to join another network as well from the start: a change of mode
    // would close this one.
    let config = Wifi::AccessPointStation(StationConfig::default(), setup_network(state)?);
    controller.borrow_mut().set_config(&config).map_err(|e| format!("{e:?}"))?;
    println!("# setup: join the Wi-Fi network {} and open http://192.168.4.1/", state.api.borrow().info.hostname());
    spawner.spawn(try_networks(spawner, controller, state).map_err(|_| "joining")?);

    let ip = Ipv4Address::from(SETUP_IP);
    let config = StaticConfigV4 { address: Ipv4Cidr::new(ip, 24), gateway: None, dns_servers: Default::default() };
    let stack = start(spawner, Interface::access_point(), Config::ipv4_static(config));
    spawner.spawn(dhcp(stack).map_err(|_| "DHCP")?);
    spawner.spawn(names(stack).map_err(|_| "DNS")?);
    serve(spawner, state, stack, Via::Setup)
}

fn setup_network(state: &State) -> Result<AccessPointConfig, String> {
    let api = state.api.borrow();
    let ssid = api.info.hostname().as_str().try_into().map_err(|_| "the name does not fit")?;
    Ok(AccessPointConfig::default().with_ssid(ssid).with_authentication(password(&api.settings().key)?))
}

fn home_network(state: &State) -> Result<StationConfig, String> {
    let api = state.api.borrow();
    let wifi = &api.settings().wifi;
    let ssid = wifi.ssid.as_str().try_into().map_err(|_| "the network's name does not fit")?;
    Ok(StationConfig::default().with_ssid(ssid).with_authentication(password(&wifi.password)?))
}

/// In setup mode: see if the board can join what it was just given, and which
/// address it gets there.
#[embassy_executor::task]
#[allow(clippy::await_holding_refcell_ref)]
async fn try_networks(spawner: Spawner, controller: Controller, state: &'static State) {
    let mut stack = None;
    let mut number = 0;
    loop {
        Timer::after(Duration::from_millis(200)).await;
        if state.settings_number.get() == number {
            continue;
        }
        number = state.settings_number.get();
        let outdated = || state.settings_number.get() != number;
        // The answer to the request goes out before the channel changes.
        Timer::after(Duration::from_millis(500)).await;
        let mut held = controller.borrow_mut();
        let _ = with_timeout(Duration::from_secs(5), held.disconnect_async()).await;
        if !state.api.borrow().settings().wifi.join {
            continue;
        }
        let config = home_network(state).and_then(|home| Ok(Wifi::AccessPointStation(home, setup_network(state)?)));
        let ready = config.and_then(|c| held.set_config(&c).map_err(|e| format!("{e:?}")));
        let mut outcome = Err(Why::Other);
        match ready {
            Err(e) => println!("# cannot try the Wi-Fi network: {}", e),
            // Once can be bad luck: a weak signal looks like a wrong password.
            Ok(()) => {
                for _ in 0..2 {
                    outcome = connect(&mut held).await.map_err(|(why, text)| {
                        println!("# could not join the Wi-Fi network: {}", text);
                        why
                    });
                    if outcome.is_ok() || outdated() {
                        break;
                    }
                }
            }
        }
        if outcome.is_ok() {
            let stack = *stack.get_or_insert_with(|| start(spawner, Interface::station(), Config::dhcpv4(dhcp_config(state))));
            let since = Instant::now();
            outcome = loop {
                if let Some(c) = stack.config_v4() {
                    state.address.set(Some(c.address.address().octets()));
                    break Ok(());
                }
                if since.elapsed() > ADDRESS || outdated() {
                    break Err(Why::NoAddress);
                }
                Timer::after(Duration::from_millis(200)).await;
            };
        }
        if outdated() {
            // The settings changed meanwhile, perhaps to join none.
            state.address.set(None);
        } else {
            state.join.set(outcome.map_or_else(Join::Failed, |()| Join::Joined));
        }
    }
}

async fn connect(controller: &mut WifiController<'static>) -> Result<(), (Why, String)> {
    match with_timeout(Duration::from_secs(20), controller.connect_async()).await {
        Ok(Ok(_)) => Ok(()),
        // Not all of it: that has the network's name, and logs get passed on.
        Ok(Err(ConnectionError::Failed(info))) => Err((why(info.reason), format!("{:?}", info.reason))),
        Ok(Err(e)) => Err((Why::Other, format!("{e:?}"))),
        Err(_) => Err((Why::Other, "no answer".into())),
    }
}

fn dhcp_config(state: &State) -> DhcpConfig {
    let mut dhcp = DhcpConfig::default();
    dhcp.hostname = state.api.borrow().info.hostname().as_str().try_into().ok();
    dhcp
}

/// Join the network in the settings, and stay on it.
pub fn join(spawner: Spawner, state: &'static State, controller: Controller) -> Result<(), String> {
    controller.borrow_mut().set_config(&Wifi::Station(home_network(state)?)).map_err(|e| format!("{e:?}"))?;
    let stack = start(spawner, Interface::station(), Config::dhcpv4(dhcp_config(state)));
    state.join.set(Join::Joining);
    spawner.spawn(stay_joined(controller, state).map_err(|_| "joining")?);
    spawner.spawn(announce(stack, state).map_err(|_| "announcing")?);
    if state.api.borrow().settings().wifi.stream {
        for _ in 0..STREAMS {
            spawner.spawn(stream(stack, state).map_err(|_| "line stream")?);
        }
    }
    serve(spawner, state, stack, Via::Network)
}

/// Look for networks when somebody asks, while the board has none to join.
#[embassy_executor::task]
#[allow(clippy::await_holding_refcell_ref)]
pub async fn search_on_request(controller: Controller, state: &'static State) {
    loop {
        if state.scan.get() {
            search(state, &mut controller.borrow_mut()).await;
        }
        Timer::after(Duration::from_millis(200)).await;
    }
}

/// Make the list of networks. This asks for them, so the board transmits.
async fn search(state: &State, controller: &mut WifiController<'static>) {
    // Longer than access points wait between two beacons. With 30 to 100 ms, a
    // search once missed the strongest network.
    let long = esp_hal::time::Duration::from_millis(120);
    let config = ScanConfig::default().with_scan_type(ScanTypeConfig::Active { min: long, max: long });
    let mut found = None;
    // One pass still misses some.
    for _ in 0..2 {
        match with_timeout(Duration::from_secs(12), controller.scan_async(&config)).await {
            Ok(Ok(heard)) => found.get_or_insert_with(Vec::new).extend(heard.iter().map(|a| Found {
                ssid: a.ssid.as_str().into(),
                rssi_dbm: a.signal_strength,
                channel: a.channel,
                security: match a.auth_method {
                    Some(AuthenticationMethod::None) => Security::Open,
                    Some(
                        AuthenticationMethod::Wpa2Personal
                        | AuthenticationMethod::WpaWpa2Personal
                        | AuthenticationMethod::Wpa2Wpa3Personal,
                    ) => Security::Password,
                    // The driver does not do WPA3.
                    _ => Security::Unsupported,
                },
            })),
            Ok(Err(e)) => println!("# no search for networks: {:?}", e),
            Err(_) => println!("# the search for networks did not end"),
        }
    }
    // The old list stays only when no search worked.
    if let Some(found) = found {
        *state.networks.borrow_mut() = networks(found);
    }
    state.scanned.set(Some(Instant::now()));
    state.scan.set(false);
}

fn start(spawner: Spawner, interface: Interface, config: Config) -> Stack<'static> {
    let resources = alloc::boxed::Box::leak(alloc::boxed::Box::new(StackResources::<10>::new()));
    let rng = esp_hal::rng::Rng::new();
    let seed = (rng.random() as u64) << 32 | rng.random() as u64;
    let (stack, runner) = embassy_net::new(interface, config, resources, seed);
    spawner.spawn(run(runner).expect("two networks at most"));
    stack
}

fn serve(spawner: Spawner, state: &'static State, stack: Stack<'static>, via: Via) -> Result<(), String> {
    for _ in 0..CONNECTIONS {
        spawner.spawn(web(stack, state, via).map_err(|_| "web server")?);
    }
    Ok(())
}

#[embassy_executor::task(pool_size = 2)]
async fn run(mut runner: Runner<'static, Interface>) {
    runner.run().await
}

/// How long an access point may take to give out an address.
const ADDRESS: Duration = Duration::from_secs(30);

/// While this holds on to the controller, `wifi.rs` leaves the channel alone;
/// between attempts it goes on hopping.
#[embassy_executor::task]
#[allow(clippy::await_holding_refcell_ref)]
async fn stay_joined(controller: Controller, state: &'static State) {
    let mut pause = 5;
    let mut failures = 0;
    let mut told = None;
    loop {
        let mut held = controller.borrow_mut();
        if let Err((why, text)) = connect(&mut held).await {
            drop(held);
            failures += 1;
            // Once can be bad luck: a weak signal looks like a wrong password.
            if failures >= 2 {
                state.join.set(Join::Failed(why));
            }
            if told.as_ref() != Some(&text) {
                println!("# could not join the Wi-Fi network, trying again: {}", text);
                told = Some(text);
            }
        } else {
            println!("# joined the Wi-Fi network");
            (pause, failures, told) = (5, 0, None);
            let since = Instant::now();
            while held.is_connected() {
                state.join.set(match state.address.get() {
                    Some(_) => Join::Joined,
                    None if since.elapsed() > ADDRESS => Join::Failed(Why::NoAddress),
                    None => Join::Joining,
                });
                if state.scan.get() {
                    search(state, &mut held).await;
                }
                Timer::after(Duration::from_millis(200)).await;
            }
            drop(held);
            println!("# lost the Wi-Fi network");
            state.join.set(Join::Joining);
        }
        for _ in 0..pause * 5 {
            if state.scan.get() {
                search(state, &mut controller.borrow_mut()).await;
            }
            Timer::after(Duration::from_millis(200)).await;
        }
        pause = (pause * 2).min(60);
    }
}

fn why(reason: DisconnectReason) -> Why {
    use DisconnectReason::*;
    match reason {
        FourWayHandshakeTimeout | HandshakeTimeout | AuthenticationFailed | AuthenticationExpired | MicFailure => Why::Password,
        NoAccessPointFound => Why::NotFound,
        _ => Why::Other,
    }
}

/// Buffers for a UDP socket.
struct Udp {
    rx_meta: [PacketMetadata; 4],
    tx_meta: [PacketMetadata; 4],
    rx: Vec<u8>,
    tx: Vec<u8>,
}

impl Udp {
    fn new(size: usize) -> Self {
        Self { rx_meta: [PacketMetadata::EMPTY; 4], tx_meta: [PacketMetadata::EMPTY; 4], rx: vec![0; size], tx: vec![0; size] }
    }

    fn socket<'a>(&'a mut self, stack: Stack<'a>, port: u16) -> UdpSocket<'a> {
        let mut socket = UdpSocket::new(stack, &mut self.rx_meta, &mut self.rx, &mut self.tx_meta, &mut self.tx);
        socket.bind(port).expect("the port is free");
        socket
    }
}

/// Addresses for those who join the setup network.
#[embassy_executor::task]
async fn dhcp(stack: Stack<'static>) {
    let mut buffers = Udp::new(1536);
    let socket = buffers.socket(stack, 67);
    let ip = Ipv4Addr::from(SETUP_IP);
    let mut server = Server::<_, 8>::new(|| Instant::now().as_secs(), ip);
    let dns = [ip];
    let mut gateway = [ip];
    let mut options = ServerOptions::new(ip, Some(&mut gateway));
    options.dns = &dns;
    let (mut request, mut reply) = (vec![0; 1024], vec![0; 1024]);
    loop {
        let Ok((n, _)) = socket.recv_from(&mut request).await else { continue };
        let Ok(packet) = edge_dhcp::Packet::decode(&request[..n]) else { continue };
        let mut opt_buf = edge_dhcp::Options::buf();
        if let Some(answer) = server.handle_request(&mut opt_buf, &options, &packet) {
            if let Ok(bytes) = answer.encode(&mut reply) {
                let _ = socket.send_to(bytes, (Ipv4Address::BROADCAST, 68)).await;
            }
        }
    }
}

/// During setup every name leads here, so phones open the page by themselves.
#[embassy_executor::task]
async fn names(stack: Stack<'static>) {
    let mut buffers = Udp::new(1024);
    let socket = buffers.socket(stack, 53);
    let mut query = [0; 512];
    loop {
        let Ok((n, from)) = socket.recv_from(&mut query).await else { continue };
        if let Some(answer) = dns::captive(&query[..n], SETUP_IP) {
            let _ = socket.send_to(&answer, from).await;
        }
    }
}

/// Keep `State::address` right and answer to the board's name (multicast DNS).
#[embassy_executor::task]
async fn announce(stack: Stack<'static>, state: &'static State) {
    let mut buffers = Udp::new(2048);
    let mut socket = buffers.socket(stack, MDNS_PORT);
    socket.set_hop_limit(Some(255));
    if let Err(e) = stack.join_multicast_group(MDNS) {
        println!("# no multicast: {:?}", e);
    }
    let mut query = vec![0; 1500];
    let mut said = (None, String::new());
    loop {
        let ip = stack.config_v4().map(|c| c.address.address().octets());
        let name = state.api.borrow().name();
        if state.address.get() != ip {
            state.address.set(ip);
            if let Some([a, b, c, d]) = ip {
                println!("# address http://{}.{}.{}.{}/", a, b, c, d);
            }
        }
        if let (Some(ip), true) = (ip, said != (ip, name.clone())) {
            let hello = with_announcement(state, ip, |a| a.hello());
            for _ in 0..2 {
                let _ = socket.send_to(&hello, (MDNS, MDNS_PORT)).await;
                Timer::after(Duration::from_secs(1)).await;
            }
        }
        said = (ip, name);
        let Ok(Ok((n, from))) = with_timeout(Duration::from_secs(1), socket.recv_from(&mut query)).await else { continue };
        let Some(ip) = ip else { continue };
        let one_shot = from.endpoint.port != MDNS_PORT;
        if let Some(answer) = with_announcement(state, ip, |a| a.answer(&query[..n], one_shot)) {
            let _ = match one_shot {
                true => socket.send_to(&answer, from.endpoint).await,
                false => socket.send_to(&answer, (MDNS, MDNS_PORT)).await,
            };
        }
    }
}

fn with_announcement<T>(state: &State, ip: [u8; 4], f: impl FnOnce(&dns::Announcement) -> T) -> T {
    let api = state.api.borrow();
    let (name, host) = (api.name(), api.info.hostname());
    let (product, id, board) = (format!("product={PRODUCT}"), format!("id={}", api.info.id), format!("board={}", api.info.board));
    f(&dns::Announcement { instance: &name, host: &host, ip, port: 80, txt: &[&product, &id, &board] })
}

const CONNECTIONS: usize = 3;

#[embassy_executor::task(pool_size = CONNECTIONS)]
async fn web(stack: Stack<'static>, state: &'static State, via: Via) {
    // A whole request fits, so its sender never waits for room: word that there
    // is room again is sent only once, and may get lost.
    let (mut rx, mut tx) = (vec![0; http::MAX_REQUEST], vec![0; 2048]);
    let mut received = vec![0; http::MAX_REQUEST];
    loop {
        let mut socket = TcpSocket::new(stack, &mut rx, &mut tx);
        socket.set_timeout(Some(Duration::from_secs(10)));
        if socket.accept(80).await.is_err() {
            continue;
        }
        // Whoever dawdles makes room for the next.
        if with_timeout(Duration::from_secs(20), answer(&mut socket, &mut received, state, via)).await.is_ok() {
            socket.close();
            let _ = with_timeout(Duration::from_secs(2), socket.flush()).await;
        }
        socket.abort();
        let _ = with_timeout(Duration::from_secs(1), socket.flush()).await;
    }
}

async fn answer(socket: &mut TcpSocket<'_>, received: &mut [u8], state: &State, via: Via) {
    let mut n = 0;
    let request = loop {
        match socket.read(&mut received[n..]).await {
            Ok(got @ 1..) => n += got,
            _ => return,
        }
        // Parsed twice when it is whole, which keeps the borrows simple.
        match http::parse(&received[..n]) {
            Ok(None) if n < received.len() => {}
            Ok(None) | Err(_) => return send(socket, 400, JSON, "", b"{\"error\":\"Bad request.\"}").await,
            Ok(Some(_)) => break http::parse(&received[..n]),
        }
    };
    let Ok(Some(r)) = request else { return };
    // The address it came to, which is ours even before `announce` has seen it.
    let ip = match socket.local_endpoint().map(|e| e.addr) {
        Some(IpAddress::Ipv4(ip)) => ip.octets(),
        _ => SETUP_IP,
    };
    let host = state.api.borrow().info.hostname();
    if !own_host(r.host, ip, &host) {
        return match via {
            Via::Setup => send(socket, 302, "text/plain", "Location: http://192.168.4.1/\r\n", b"").await,
            _ => send(socket, 403, JSON, "", b"{\"error\":\"Use the board's own address.\"}").await,
        };
    }
    state.used.set(Instant::now());
    if r.method == "GET" && r.path == "/" {
        return send(socket, 200, "text/html; charset=utf-8", PAGE_POLICY, PAGE.as_bytes()).await;
    }
    if r.method != "GET" && !r.trusted {
        return send(socket, 403, JSON, "", b"{\"error\":\"The header X-Airframes: 1 is missing.\"}").await;
    }
    let reply = state.answer(&Request { via, method: r.method, path: r.path, authorization: r.authorization, body: r.body });
    let body = format!("{}", reply.body);
    send(socket, reply.status, JSON, &reply.proof, body.as_bytes()).await
}

const JSON: &str = "application/json";

async fn send(socket: &mut TcpSocket<'_>, status: u16, content_type: &str, extra: &str, body: &[u8]) {
    let head = http::head(status, content_type, extra, body.len());
    if write(socket, head.as_bytes()).await {
        write(socket, body).await;
    }
}

async fn write(socket: &mut TcpSocket<'_>, mut bytes: &[u8]) -> bool {
    while !bytes.is_empty() {
        match socket.write(bytes).await {
            Ok(n @ 1..) => bytes = &bytes[n..],
            _ => return false,
        }
    }
    true
}

const STREAMS: usize = 2;

/// The received lines, as on the serial port, for `xng extern --format mini`.
#[embassy_executor::task(pool_size = STREAMS)]
async fn stream(stack: Stack<'static>, state: &'static State) {
    let (mut rx, mut tx) = (vec![0; 128], vec![0; 2048]);
    loop {
        let mut socket = TcpSocket::new(stack, &mut rx, &mut tx);
        socket.set_timeout(Some(Duration::from_secs(30)));
        socket.set_keep_alive(Some(Duration::from_secs(10)));
        if socket.accept(LINES_PORT).await.is_err() {
            continue;
        }
        let mut seen = state.log.borrow().count;
        while socket.may_send() {
            let next = state.log.borrow().after(seen).map(|(n, l)| (n, format!("{l}\n")));
            match next {
                Some((n, line)) => {
                    seen = n;
                    if !write(&mut socket, line.as_bytes()).await {
                        break;
                    }
                }
                None => Timer::after(Duration::from_millis(50)).await,
            }
        }
        socket.abort();
        let _ = with_timeout(Duration::from_secs(1), socket.flush()).await;
    }
}
