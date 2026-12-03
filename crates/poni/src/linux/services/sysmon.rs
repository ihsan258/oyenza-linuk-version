//! The System page's readings on Linux, from /proc and /sys: CPU (total and
//! per core), memory, drives, network, battery. One worker thread reads once a
//! second while the page is open (or while the last minute is being kept) and
//! rests, blocked on a condition variable, when nobody is there to see it:
//! the session is locked or the screen is off.

use crate::events::{AppEvent, EventSink};
use poni_core::sysmon::{self, BatteryReading, CoreKind, CoreLoad, CpuReading, Drive, DiskActivity, MemoryReading, Monitor, NetReading, Reading, Rest};
use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// Cost of the two kinds of reading so far (count, time): for the smoke run.
pub fn cost() -> [(u64, Duration); 2] {
    [(0, Duration::ZERO); 2]
}

#[derive(Default)]
struct Want {
    open: bool,
    background: bool,
    away: bool,
    stop: bool,
}

pub struct SysMon {
    want: Arc<(Mutex<Want>, Condvar)>,
}

impl SysMon {
    pub fn start(sink: EventSink, background: bool) -> std::io::Result<Self> {
        let want = Arc::new((Mutex::new(Want { background, ..Want::default() }), Condvar::new()));
        let w2 = want.clone();
        std::thread::Builder::new().name("oyenza-sysmon".into()).spawn(move || worker(w2, sink))?;
        Ok(SysMon { want })
    }

    fn set(&self, f: impl FnOnce(&mut Want)) {
        let (m, c) = &*self.want;
        if let Ok(mut w) = m.lock() {
            f(&mut w);
        }
        c.notify_all();
    }

    /// The System page is open (true) or closed.
    pub fn open(&self, on: bool) {
        self.set(|w| w.open = on);
    }

    /// Keep the last minute while the page is closed (the setting).
    pub fn background(&self, on: bool) {
        self.set(|w| w.background = on);
    }

    /// Nobody is at the computer (locked, screen off).
    pub fn away(&self, on: bool) {
        self.set(|w| w.away = on);
    }
}

impl Drop for SysMon {
    fn drop(&mut self) {
        self.set(|w| w.stop = true);
    }
}

fn worker(want: Arc<(Mutex<Want>, Condvar)>, sink: EventSink) {
    let mut monitor = Monitor::default();
    let mut prev = Prev::default();
    let mut reading = false;
    loop {
        let (go, stop) = {
            let (m, c) = &*want;
            let mut w = m.lock().unwrap_or_else(|p| p.into_inner());
            loop {
                if w.stop {
                    break;
                }
                let go = sysmon::reads(w.open, false, w.background, Rest { away: w.away, saver: crate::services::power::query().saver });
                if go {
                    break;
                }
                if reading {
                    break;
                }
                w = c.wait(w).unwrap_or_else(|p| p.into_inner());
            }
            let go = sysmon::reads(w.open, false, w.background, Rest { away: w.away, saver: false });
            (go, w.stop)
        };
        if stop {
            return;
        }
        if !go {
            // Stopped reading: the minute goes, and the next one starts fresh.
            reading = false;
            monitor.clear();
            prev = Prev::default();
            sink.send(AppEvent::System(Box::new(Monitor::default())));
            continue;
        }
        reading = true;
        let r = read(&mut prev);
        monitor.push(r);
        sink.send(AppEvent::System(Box::new(monitor.clone())));
        // A second between readings, cut short when something changes.
        let (m, c) = &*want;
        let w = m.lock().unwrap_or_else(|p| p.into_inner());
        let _ = c.wait_timeout(w, Duration::from_secs(1));
    }
}

// ---------------------------------------------------------------- readings

#[derive(Default)]
struct Prev {
    cpu: Vec<(u64, u64, u64, u64)>, // user, kernel, idle, total per cpu ("cpu" first)
    net: Option<(Instant, u64, u64)>,
    disk: Option<(Instant, u64, u64)>,
}

fn read(prev: &mut Prev) -> Reading {
    let mut r = Reading { cpu: Some(read_cpu(prev)), memory: read_memory(), drives: read_drives(), network: read_net(prev), battery: read_battery(), ..Reading::default() };
    r.disk = read_disk(prev);
    r
}

fn read_cpu(prev: &mut Prev) -> CpuReading {
    let stat = std::fs::read_to_string("/proc/stat").unwrap_or_default();
    let mut now = Vec::new();
    for line in stat.lines().filter(|l| l.starts_with("cpu")) {
        let v: Vec<u64> = line.split_whitespace().skip(1).filter_map(|x| x.parse().ok()).collect();
        if v.len() < 4 {
            continue;
        }
        let user = v[0] + v[1];
        let kernel = v[2] + v.get(5).copied().unwrap_or(0) + v.get(6).copied().unwrap_or(0);
        let idle = v[3] + v.get(4).copied().unwrap_or(0);
        let total = user + kernel + idle + v.get(7).copied().unwrap_or(0);
        now.push((user, kernel, idle, total));
    }
    let share = |a: (u64, u64, u64, u64), b: (u64, u64, u64, u64)| {
        let t = b.3.saturating_sub(a.3) as f64;
        if t <= 0.0 {
            return (0.0, 0.0, 0.0);
        }
        let u = (b.0.saturating_sub(a.0)) as f64 / t;
        let k = (b.1.saturating_sub(a.1)) as f64 / t;
        (((u + k).min(1.0)) as f32, u as f32, k as f32)
    };
    let mut out = CpuReading { logical: now.len().saturating_sub(1) as u32, uptime_s: crate::services::sysstats::uptime_s(), ..CpuReading::default() };
    if prev.cpu.len() == now.len() && !now.is_empty() {
        let (l, u, k) = share(prev.cpu[0], now[0]);
        out.load = l;
        out.user = u;
        out.kernel = k;
        out.cores = (1..now.len()).map(|i| CoreLoad { load: share(prev.cpu[i], now[i]).0, kind: CoreKind::default() }).collect();
    }
    prev.cpu = now;
    let (mut mhz_sum, mut n) = (0.0f64, 0u32);
    for l in std::fs::read_to_string("/proc/cpuinfo").unwrap_or_default().lines().filter(|l| l.starts_with("cpu MHz")) {
        if let Some(v) = l.split(':').nth(1).and_then(|v| v.trim().parse::<f64>().ok()) {
            mhz_sum += v;
            n += 1;
        }
    }
    if n > 0 {
        out.mhz = Some((mhz_sum / n as f64) as u32);
    }
    out.base_mhz = std::fs::read_to_string("/sys/devices/system/cpu/cpu0/cpufreq/cpuinfo_max_freq").ok().and_then(|s| s.trim().parse::<u32>().ok()).map(|k| k / 1000);
    out.temp_c = cpu_temp();
    out
}

fn cpu_temp() -> Option<f32> {
    let mut best: Option<f32> = None;
    for e in std::fs::read_dir("/sys/class/thermal").ok()?.flatten() {
        let p = e.path();
        let ty = std::fs::read_to_string(p.join("type")).unwrap_or_default();
        if ty.contains("x86_pkg_temp") || ty.contains("cpu") || ty.contains("k10temp") || ty.contains("acpitz") {
            if let Some(t) = std::fs::read_to_string(p.join("temp")).ok().and_then(|s| s.trim().parse::<f32>().ok()) {
                let c = t / 1000.0;
                if (1.0..130.0).contains(&c) && best.is_none_or(|b| ty.contains("x86_pkg_temp") || c > b) {
                    best = Some(c);
                }
            }
        }
    }
    best
}

fn read_memory() -> Option<MemoryReading> {
    let text = std::fs::read_to_string("/proc/meminfo").ok()?;
    let m: HashMap<&str, u64> = text.lines().filter_map(|l| {
        let (k, v) = l.split_once(':')?;
        Some((k, v.split_whitespace().next()?.parse::<u64>().ok()? * 1024))
    }).collect();
    let g = |k: &str| m.get(k).copied().unwrap_or(0);
    let total = g("MemTotal");
    let avail = if m.contains_key("MemAvailable") { g("MemAvailable") } else { g("MemFree") };
    Some(MemoryReading {
        total,
        used: total.saturating_sub(avail),
        committed: g("Committed_AS"),
        commit_limit: g("CommitLimit"),
        cached: g("Cached") + g("Buffers"),
        wired: g("Slab") + g("KernelStack") + g("PageTables"),
        compressed: 0,
        free: g("MemFree"),
        page_used: g("SwapTotal").saturating_sub(g("SwapFree")),
        page_total: g("SwapTotal"),
    })
}

fn read_drives() -> Vec<Drive> {
    const REAL: [&str; 9] = ["ext4", "ext3", "btrfs", "xfs", "vfat", "ntfs", "ntfs3", "exfat", "f2fs"];
    let mut out: Vec<Drive> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for line in std::fs::read_to_string("/proc/mounts").unwrap_or_default().lines() {
        let f: Vec<&str> = line.split_whitespace().collect();
        if f.len() < 3 || !REAL.contains(&f[2]) || !seen.insert(f[0].to_string()) {
            continue;
        }
        let root = f[1].replace("\\040", " ");
        if root.starts_with("/boot") || root.starts_with("/var/snap") {
            continue;
        }
        if let Some((free, total)) = crate::services::sysstats::disk(&root) {
            if total > 0 {
                let label = if root == "/" { "System".to_string() } else { root.rsplit('/').next().unwrap_or(&root).to_string() };
                out.push(Drive { root: root.clone(), label, total, free, system: root == "/" });
            }
        }
    }
    out
}

fn read_disk(prev: &mut Prev) -> Option<DiskActivity> {
    let (mut rd, mut wr) = (0u64, 0u64);
    for line in std::fs::read_to_string("/proc/diskstats").ok()?.lines() {
        let f: Vec<&str> = line.split_whitespace().collect();
        if f.len() < 10 {
            continue;
        }
        let name = f[2];
        let whole = (name.starts_with("sd") || name.starts_with("vd") || name.starts_with("hd")) && !name.chars().last().is_some_and(|c| c.is_ascii_digit())
            || (name.starts_with("nvme") && name.contains('n') && !name.contains('p'))
            || (name.starts_with("mmcblk") && !name.contains('p'));
        if !whole {
            continue;
        }
        rd += f[5].parse::<u64>().unwrap_or(0) * 512;
        wr += f[9].parse::<u64>().unwrap_or(0) * 512;
    }
    let now = Instant::now();
    let out = prev.disk.map(|(t, r0, w0)| {
        let dt = now.duration_since(t).as_secs_f64().max(0.001);
        DiskActivity { read_bps: rd.saturating_sub(r0) as f64 / dt, write_bps: wr.saturating_sub(w0) as f64 / dt, active: None }
    });
    prev.disk = Some((now, rd, wr));
    out
}

fn read_net(prev: &mut Prev) -> Option<NetReading> {
    let route = crate::services::phonedrop::route_ipv4();
    let ifs = crate::services::phonedrop::interface_ipv4s();
    let (adapter, ip) = ifs.iter().find(|(_, ip)| Some(*ip) == route).or(ifs.first()).cloned()?;
    let text = std::fs::read_to_string("/proc/net/dev").ok()?;
    let (mut rx, mut tx) = (0u64, 0u64);
    for l in text.lines() {
        let Some((name, rest)) = l.split_once(':') else { continue };
        if name.trim() == adapter {
            let v: Vec<u64> = rest.split_whitespace().filter_map(|x| x.parse().ok()).collect();
            if v.len() >= 9 {
                rx = v[0];
                tx = v[8];
            }
        }
    }
    let now = Instant::now();
    let (down, up) = match prev.net {
        Some((t, r0, t0)) => {
            let dt = now.duration_since(t).as_secs_f64().max(0.001);
            (rx.saturating_sub(r0) as f64 / dt, tx.saturating_sub(t0) as f64 / dt)
        }
        None => (0.0, 0.0),
    };
    prev.net = Some((now, rx, tx));
    let sys = |f: &str| std::fs::read_to_string(format!("/sys/class/net/{adapter}/{f}")).ok().map(|s| s.trim().to_string());
    Some(NetReading {
        online: true,
        adapter: adapter.clone(),
        ipv4: Some(ip.to_string()),
        mac: sys("address").unwrap_or_default(),
        link_bps: sys("speed").and_then(|s| s.parse::<i64>().ok()).filter(|v| *v > 0).map(|v| v as u64 * 1_000_000).unwrap_or(0),
        down_bps: down,
        up_bps: up,
        received: rx,
        sent: tx,
    })
}

fn read_battery() -> Option<BatteryReading> {
    let p = crate::services::power::query();
    if !p.has_battery {
        return None;
    }
    let dir = std::fs::read_dir("/sys/class/power_supply").ok()?.flatten().map(|e| e.path()).find(|d| std::fs::read_to_string(d.join("type")).is_ok_and(|t| t.trim() == "Battery"))?;
    let num = |f: &str| std::fs::read_to_string(dir.join(f)).ok().and_then(|s| s.trim().parse::<i64>().ok());
    let design = num("energy_full_design").or_else(|| num("charge_full_design")).map(|v| (v / 1000) as u32);
    let full = num("energy_full").or_else(|| num("charge_full")).map(|v| (v / 1000) as u32);
    let rate = num("power_now").map(|v| (v / 1000) as i32);
    let secs_left = match (num("energy_now"), num("power_now")) {
        (Some(e), Some(pw)) if pw > 0 && !p.charging => Some((e as f64 / pw as f64 * 3600.0) as u32),
        _ => None,
    };
    Some(BatteryReading { percent: p.percent, charging: p.charging, on_ac: p.on_ac, saver: p.saver, secs_left, design_mwh: design, full_mwh: full, cycles: num("cycle_count").map(|v| v as u32), rate_mw: rate })
}

/// What this computer is called by its maker (the System page's "model").
pub fn machine_model() -> Option<String> {
    let read = |f: &str| std::fs::read_to_string(format!("/sys/devices/virtual/dmi/id/{f}")).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty() && s != "To Be Filled By O.E.M.");
    match (read("sys_vendor"), read("product_name")) {
        (Some(v), Some(p)) => Some(format!("{v} {p}")),
        (None, Some(p)) => Some(p),
        _ => None,
    }
}

/// Say when nobody is at the computer: the session locks, the screen saver
/// starts (Cinnamon's, GNOME's or freedesktop's: whichever is on the bus).
pub fn watch_away(sink: EventSink) {
    std::thread::Builder::new()
        .name("oyenza-away".into())
        .spawn(move || {
            let Ok(conn) = dbus::blocking::Connection::new_session() else { return };
            for iface in ["org.cinnamon.ScreenSaver", "org.gnome.ScreenSaver", "org.freedesktop.ScreenSaver", "org.mate.ScreenSaver"] {
                let rule = dbus::message::MatchRule::new_signal(iface, "ActiveChanged");
                let s = sink.clone();
                let _ = conn.add_match(rule, move |(active,): (bool,), _, _| {
                    s.send(AppEvent::Locked(active));
                    true
                });
            }
            loop {
                if conn.process(Duration::from_secs(3600)).is_err() {
                    break;
                }
            }
        })
        .ok();
}
