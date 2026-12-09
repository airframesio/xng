//! Live capture from a Wi-Fi interface in monitor mode (Linux).
//!
//! A monitor-mode interface delivers every frame it hears with a radiotap
//! header through a plain `AF_PACKET` socket, so no libpcap is needed.
//! Putting the interface into monitor mode and changing channel go through
//! the `iw` tool, which speaks nl80211 for us:
//!
//! ```text
//! ip link set wlan1 down && iw dev wlan1 set type monitor && ip link set wlan1 up
//! ```
//!
//! On other operating systems [`MonitorCapture::open`] returns
//! `Unsupported`; pipe `tcpdump -I -w -` into the pcap reader instead.

use crate::WifiFrame;
use std::io;
use std::time::Duration;

/// A monitor-mode capture socket.
pub struct MonitorCapture {
    #[cfg(target_os = "linux")]
    fd: std::os::fd::OwnedFd,
    iface: String,
    buf: Vec<u8>,
}

/// ARPHRD_IEEE80211_RADIOTAP: the interface type of a monitor-mode device.
#[cfg(target_os = "linux")]
const ARPHRD_IEEE80211_RADIOTAP: u16 = 803;

impl MonitorCapture {
    /// Interface this capture is bound to.
    pub fn iface(&self) -> &str {
        &self.iface
    }

    /// Open `iface`, which must already be in monitor mode. Needs
    /// `CAP_NET_RAW` (root, or `setcap cap_net_raw+ep` on the binary).
    #[cfg(target_os = "linux")]
    pub fn open(iface: &str) -> io::Result<Self> {
        use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

        let ifindex = read_sys(iface, "ifindex")?
            .parse::<i32>()
            .map_err(|_| io::Error::new(io::ErrorKind::NotFound, format!("no interface {iface}")))?;
        let link_type = read_sys(iface, "type")?.parse::<u16>().unwrap_or(0);
        if link_type != ARPHRD_IEEE80211_RADIOTAP {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "{iface} is not in monitor mode (link type {link_type}, want \
                     {ARPHRD_IEEE80211_RADIOTAP}); run: ip link set {iface} down && \
                     iw dev {iface} set type monitor && ip link set {iface} up"
                ),
            ));
        }
        let proto = (libc::ETH_P_ALL as u16).to_be();
        // SAFETY: plain socket(2) call; the result is checked before use.
        let raw = unsafe { libc::socket(libc::AF_PACKET, libc::SOCK_RAW, proto as i32) };
        if raw < 0 {
            let e = io::Error::last_os_error();
            return Err(if e.kind() == io::ErrorKind::PermissionDenied {
                io::Error::new(
                    e.kind(),
                    "raw capture needs CAP_NET_RAW: run as root or \
                     `sudo setcap cap_net_raw,cap_net_admin+ep $(command -v xng)`",
                )
            } else {
                e
            });
        }
        // SAFETY: `raw` is a freshly created, valid descriptor we own.
        let fd = unsafe { OwnedFd::from_raw_fd(raw) };
        // SAFETY: sockaddr_ll is plain data; zeroed is a valid value.
        let mut addr: libc::sockaddr_ll = unsafe { std::mem::zeroed() };
        addr.sll_family = libc::AF_PACKET as u16;
        addr.sll_protocol = proto;
        addr.sll_ifindex = ifindex;
        // SAFETY: addr is a valid sockaddr_ll of the stated size.
        let rc = unsafe {
            libc::bind(
                fd.as_raw_fd(),
                &addr as *const libc::sockaddr_ll as *const libc::sockaddr,
                std::mem::size_of::<libc::sockaddr_ll>() as u32,
            )
        };
        if rc < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { fd, iface: iface.to_string(), buf: vec![0u8; 65536] })
    }

    #[cfg(not(target_os = "linux"))]
    pub fn open(iface: &str) -> io::Result<Self> {
        let _ = iface;
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "live monitor-mode capture is Linux only; pipe `tcpdump -I -i <iface> -w -` \
             into `xng wifi --pcap -` instead",
        ))
    }

    /// Wait up to `timeout` for the next frame. `Ok(None)` on timeout and
    /// for packets that are not parseable 802.11 frames.
    #[cfg(target_os = "linux")]
    pub fn next_frame(&mut self, timeout: Duration) -> io::Result<Option<WifiFrame>> {
        use std::os::fd::AsRawFd;
        let mut pfd = libc::pollfd { fd: self.fd.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        // SAFETY: pfd is a valid pollfd for the duration of the call.
        let rc = unsafe { libc::poll(&mut pfd, 1, timeout.as_millis().min(i32::MAX as u128) as i32) };
        if rc < 0 {
            let e = io::Error::last_os_error();
            return if e.kind() == io::ErrorKind::Interrupted { Ok(None) } else { Err(e) };
        }
        if rc == 0 {
            return Ok(None);
        }
        if pfd.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0
            && pfd.revents & libc::POLLIN == 0
        {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                format!("interface {} went away", self.iface),
            ));
        }
        // SAFETY: buf is a valid writable buffer of the stated length.
        let n = unsafe {
            libc::recv(self.fd.as_raw_fd(), self.buf.as_mut_ptr().cast(), self.buf.len(), 0)
        };
        if n < 0 {
            let e = io::Error::last_os_error();
            return match e.kind() {
                io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock => Ok(None),
                // ENETDOWN while the interface is retuned or bounced.
                _ if e.raw_os_error() == Some(libc::ENETDOWN) => Ok(None),
                _ => Err(e),
            };
        }
        Ok(crate::pcap::frame_from_packet(
            crate::pcap::LINKTYPE_RADIOTAP,
            chrono::Utc::now(),
            &self.buf[..n as usize],
        ))
    }

    #[cfg(not(target_os = "linux"))]
    pub fn next_frame(&mut self, _timeout: Duration) -> io::Result<Option<WifiFrame>> {
        let _ = &self.buf;
        Err(io::Error::new(io::ErrorKind::Unsupported, "live capture is Linux only"))
    }
}

#[cfg(target_os = "linux")]
fn read_sys(iface: &str, attr: &str) -> io::Result<String> {
    if iface.is_empty() || iface.contains('/') || iface.contains("..") {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "bad interface name"));
    }
    std::fs::read_to_string(format!("/sys/class/net/{iface}/{attr}"))
        .map(|s| s.trim().to_string())
        .map_err(|e| {
            if e.kind() == io::ErrorKind::NotFound {
                io::Error::new(e.kind(), format!("no network interface named {iface}"))
            } else {
                e
            }
        })
}

/// Tune a monitor-mode interface to `channel` by running `iw`.
pub fn set_channel(iface: &str, channel: u16) -> io::Result<()> {
    let out = std::process::Command::new("iw")
        .args(["dev", iface, "set", "channel", &channel.to_string()])
        .output()
        .map_err(|e| {
            if e.kind() == io::ErrorKind::NotFound {
                io::Error::new(e.kind(), "channel hopping needs the `iw` tool (apt install iw)")
            } else {
                e
            }
        })?;
    if out.status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "iw dev {iface} set channel {channel}: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )))
    }
}

/// Steps through a channel list, dwelling on each. Channels the adapter
/// refuses (regulatory domain, single-band radio) are dropped from the
/// plan after the first failure so a 2.4 GHz-only adapter keeps hopping.
pub struct ChannelHopper {
    iface: String,
    plan: Vec<u16>,
    idx: usize,
    dwell: Duration,
    next: std::time::Instant,
    current: Option<u16>,
}

impl ChannelHopper {
    pub fn new(iface: &str, plan: &[u16], dwell: Duration) -> Self {
        Self {
            iface: iface.to_string(),
            plan: plan.to_vec(),
            idx: 0,
            dwell,
            next: std::time::Instant::now(),
            current: None,
        }
    }

    /// Channel the interface was last tuned to.
    pub fn current(&self) -> Option<u16> {
        self.current
    }

    /// Channels still in the plan.
    pub fn plan(&self) -> &[u16] {
        &self.plan
    }

    /// Hop when the dwell time has elapsed. Returns the new channel when a
    /// hop happened; an error only when no channel in the plan can be set.
    pub fn tick(&mut self) -> io::Result<Option<u16>> {
        self.tick_with(set_channel)
    }

    fn tick_with(
        &mut self,
        mut tune: impl FnMut(&str, u16) -> io::Result<()>,
    ) -> io::Result<Option<u16>> {
        if std::time::Instant::now() < self.next {
            return Ok(None);
        }
        let mut last_err = None;
        while !self.plan.is_empty() {
            self.idx %= self.plan.len();
            let ch = self.plan[self.idx];
            match tune(&self.iface, ch) {
                Ok(()) => {
                    self.idx += 1;
                    self.current = Some(ch);
                    self.next = std::time::Instant::now() + self.dwell;
                    return Ok(Some(ch));
                }
                Err(e) => {
                    if e.kind() == io::ErrorKind::NotFound {
                        return Err(e); // no `iw` at all
                    }
                    self.plan.retain(|c| *c != ch);
                    last_err = Some(e);
                }
            }
        }
        Err(last_err.unwrap_or_else(|| io::Error::other("empty channel plan")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hopper_cycles_and_drops_refused_channels() {
        let mut h = ChannelHopper::new("wlanX", &[6, 149, 6, 11], Duration::ZERO);
        let mut seen = Vec::new();
        for _ in 0..5 {
            let ch = h
                .tick_with(|_, ch| if ch == 149 { Err(io::Error::other("no 5 GHz")) } else { Ok(()) })
                .unwrap();
            seen.push(ch.unwrap());
        }
        assert_eq!(seen, vec![6, 6, 11, 6, 6]);
        assert_eq!(h.plan(), &[6, 6, 11]);
        assert_eq!(h.current(), Some(6));
    }

    #[test]
    fn hopper_errors_when_nothing_tunes() {
        let mut h = ChannelHopper::new("wlanX", &[1, 6], Duration::ZERO);
        assert!(h.tick_with(|_, _| Err(io::Error::other("nope"))).is_err());
    }

    #[test]
    fn hopper_waits_for_dwell() {
        let mut h = ChannelHopper::new("wlanX", &[1, 6], Duration::from_secs(3600));
        assert_eq!(h.tick_with(|_, _| Ok(())).unwrap(), Some(1));
        assert_eq!(h.tick_with(|_, _| Ok(())).unwrap(), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn open_rejects_missing_and_non_monitor_interfaces() {
        assert!(MonitorCapture::open("xng-no-such-if0").is_err());
        assert!(MonitorCapture::open("../etc").is_err());
        // Loopback exists everywhere and is never a monitor interface.
        let e = MonitorCapture::open("lo").err().expect("lo is not monitor mode");
        assert_eq!(e.kind(), io::ErrorKind::InvalidInput);
    }
}
