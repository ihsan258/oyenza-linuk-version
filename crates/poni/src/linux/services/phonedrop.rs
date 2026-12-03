//! Phone drop on Linux: picks the computer's Wi-Fi or wired address, makes the
//! session secret and the inbox folder (`~/Downloads/Oyenza Studio`), and runs
//! `poni_core::phonedrop`'s web server while the Shelf's phone panel is open
//! (the same server the Windows app runs; only this glue differs).

use crate::events::{AppEvent, EventSink};
use poni_core::phonedrop::{token, Config, Server};
use std::ffi::CStr;
use std::io::Read;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

/// Tried first so the address stays the same from one session to the next;
/// any free port when it's taken.
const PORT: u16 = 53530;

pub struct PhoneDrop {
    server: Server,
}

impl PhoneDrop {
    /// Start serving and return the link for the QR code. `Err` holds a
    /// sentence for the island.
    pub fn start(sink: EventSink, offer: Vec<PathBuf>) -> Result<(PhoneDrop, String), String> {
        let ip = lan_ipv4().ok_or_else(|| "This computer isn't on a Wi-Fi or wired network.".to_string())?;
        let inbox = crate::paths::phone_inbox_dir();
        std::fs::create_dir_all(&inbox).map_err(|e| format!("Couldn't make the folder {} ({e}).", inbox.display()))?;
        let secret = random_token().ok_or_else(|| "couldn't make a secret link.".to_string())?;
        let sink = Mutex::new(sink);
        let send: Arc<dyn Fn(poni_core::phonedrop::Event) + Send + Sync> = Arc::new(move |e| {
            if let Ok(s) = sink.lock() {
                s.send(AppEvent::Phone(e));
            }
        });
        let cfg = Config::new(SocketAddr::new(IpAddr::V4(ip), PORT), secret, computer_name_or_default(), inbox.clone());
        let first = send.clone();
        let server = match Server::start(cfg.clone(), move |e| first(e)) {
            Ok(s) => s,
            Err(e) => {
                pinfo!("phone drop: port {PORT} unavailable ({e}), using another");
                let mut cfg = cfg;
                cfg.bind.set_port(0);
                let again = send.clone();
                Server::start(cfg, move |e| again(e)).map_err(|e| format!("Couldn't open a network port ({e})."))?
            }
        };
        server.set_offer(offer);
        // Never log the link: it carries the secret.
        pinfo!("phone drop: listening on {}, saving to {}", server.addr(), inbox.display());
        let url = server.url();
        Ok((PhoneDrop { server }, url))
    }

    pub fn answer(&self, id: u64, accept: bool) {
        self.server.answer(id, accept);
    }

    pub fn set_offer(&self, paths: Vec<PathBuf>) {
        self.server.set_offer(paths);
    }

    /// Seconds since a phone last asked for anything.
    pub fn idle_secs(&self) -> f64 {
        self.server.idle_secs()
    }

    /// A question is waiting or files are coming in.
    pub fn busy(&self) -> bool {
        self.server.busy()
    }

    pub fn stop(self) {
        self.server.stop();
        pinfo!("phone drop: stopped");
    }
}

/// 16 bytes from the system's random source as an upper-case base32 secret.
fn random_token() -> Option<String> {
    let mut b = [0u8; 16];
    std::fs::File::open("/dev/urandom").ok()?.read_exact(&mut b).ok()?;
    Some(token::base32(&b))
}

/// The computer's own name (what a phone shows as the sender's name).
pub(crate) fn computer_name() -> Option<String> {
    let name = std::fs::read_to_string("/etc/hostname").ok()?.trim().to_string();
    (!name.is_empty()).then_some(name)
}

fn computer_name_or_default() -> String {
    computer_name().unwrap_or_else(|| "your computer".into())
}

/// This computer's IPv4 address on the local network: the address of the
/// interface a connection to the outside would leave by, else the best
/// private one.
fn lan_ipv4() -> Option<Ipv4Addr> {
    let route = route_ipv4();
    let mut best: Option<(i32, Ipv4Addr)> = None;
    for (name, ip) in interface_ipv4s() {
        let score = rank(&name, Some(ip) == route, ip);
        if score > 0 && best.is_none_or(|(s, _)| score > s) {
            best = Some((score, ip));
        }
    }
    best.map(|(_, ip)| ip).or(route)
}

fn rank(name: &str, routed: bool, ip: Ipv4Addr) -> i32 {
    if ip.is_loopback() || ip.is_link_local() || ip.is_unspecified() || ip.is_broadcast() {
        return 0;
    }
    // Container bridges and virtual machines' networks aren't where a phone is.
    if ["docker", "br-", "veth", "virbr", "vmnet", "vboxnet", "lxc", "lxd"].iter().any(|p| name.starts_with(p)) {
        return 0;
    }
    let mut s = 1;
    if ip.is_private() {
        s += 8;
    }
    if routed {
        s += 4;
    }
    s += match name {
        n if n.starts_with("wl") => 2,
        n if n.starts_with("en") || n.starts_with("eth") => 1,
        n if ["tun", "tap", "wg", "ppp", "tailscale", "zt"].iter().any(|p| n.starts_with(p)) => -6,
        _ => 0,
    };
    let o = ip.octets();
    if o[0] == 100 && (64..128).contains(&o[1]) {
        s -= 6;
    }
    s.max(1)
}

pub(super) fn interface_ipv4s() -> Vec<(String, Ipv4Addr)> {
    let mut out = Vec::new();
    let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
    if unsafe { libc::getifaddrs(&mut head) } != 0 {
        return out;
    }
    let mut p = head;
    while !p.is_null() {
        let a = unsafe { &*p };
        let flags = a.ifa_flags as i32;
        let up = flags & (libc::IFF_UP | libc::IFF_RUNNING) == (libc::IFF_UP | libc::IFF_RUNNING) && flags & libc::IFF_LOOPBACK == 0;
        if up && !a.ifa_addr.is_null() && !a.ifa_name.is_null() {
            let sa = unsafe { &*a.ifa_addr };
            if sa.sa_family as i32 == libc::AF_INET {
                let sin = unsafe { &*(a.ifa_addr as *const libc::sockaddr_in) };
                let name = unsafe { CStr::from_ptr(a.ifa_name) }.to_string_lossy().into_owned();
                out.push((name, Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr))));
            }
        }
        p = a.ifa_next;
    }
    unsafe { libc::freeifaddrs(head) };
    out
}

/// The address a connection to the outside would leave from (no packet is sent).
pub(super) fn route_ipv4() -> Option<Ipv4Addr> {
    let s = UdpSocket::bind("0.0.0.0:0").ok()?;
    s.connect("192.0.2.1:9").ok()?;
    match s.local_addr().ok()?.ip() {
        IpAddr::V4(ip) if !ip.is_unspecified() && !ip.is_loopback() => Some(ip),
        _ => None,
    }
}
