//! The Stats page's four numbers (CPU, memory, disk, uptime), from /proc and
//! the root file system. Sampled when the island opens, not continuously.

use crate::state::SysStats;
use std::sync::Mutex;

/// The CPU's cumulative (busy, total) jiffies at the last sample.
static LAST: Mutex<Option<(u64, u64)>> = Mutex::new(None);

pub fn cpu_times() -> Option<(u64, u64)> {
    let stat = std::fs::read_to_string("/proc/stat").ok()?;
    let line = stat.lines().next()?;
    let v: Vec<u64> = line.split_whitespace().skip(1).filter_map(|x| x.parse().ok()).collect();
    if v.len() < 4 {
        return None;
    }
    let idle = v[3] + v.get(4).copied().unwrap_or(0);
    let total: u64 = v.iter().take(8).sum();
    Some((total.saturating_sub(idle), total))
}

pub fn meminfo() -> Option<(u64, u64)> {
    let m = std::fs::read_to_string("/proc/meminfo").ok()?;
    let get = |k: &str| m.lines().find(|l| l.starts_with(k)).and_then(|l| l.split_whitespace().nth(1)).and_then(|v| v.parse::<u64>().ok()).map(|kb| kb * 1024);
    let total = get("MemTotal:")?;
    let avail = get("MemAvailable:").or_else(|| get("MemFree:"))?;
    Some((total.saturating_sub(avail), total))
}

/// (free, total) bytes of the file system holding `path`.
pub fn disk(path: &str) -> Option<(u64, u64)> {
    let c = std::ffi::CString::new(path).ok()?;
    let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(c.as_ptr(), &mut s) } != 0 {
        return None;
    }
    let bs = s.f_frsize as u64;
    Some((s.f_bavail as u64 * bs, s.f_blocks as u64 * bs))
}

pub fn uptime_s() -> u64 {
    std::fs::read_to_string("/proc/uptime").ok().and_then(|s| s.split_whitespace().next().and_then(|v| v.parse::<f64>().ok())).unwrap_or(0.0) as u64
}

pub fn sample() -> SysStats {
    let cpu = match (cpu_times(), LAST.lock().ok()) {
        (Some(now), Some(mut last)) => {
            let load = match *last {
                Some((b0, t0)) if now.1 > t0 => ((now.0.saturating_sub(b0)) as f64 / (now.1 - t0) as f64).clamp(0.0, 1.0) as f32,
                // The first look: a short pause gives a real reading.
                _ => {
                    drop(last.take());
                    std::thread::sleep(std::time::Duration::from_millis(120));
                    match cpu_times() {
                        Some(n2) if n2.1 > now.1 => ((n2.0.saturating_sub(now.0)) as f64 / (n2.1 - now.1) as f64).clamp(0.0, 1.0) as f32,
                        _ => 0.0,
                    }
                }
            };
            *last = cpu_times().or(Some(now));
            load
        }
        _ => 0.0,
    };
    let (mem_used, mem_total) = meminfo().unwrap_or((0, 0));
    let (disk_free, disk_total) = disk("/").unwrap_or((0, 0));
    SysStats { valid: mem_total > 0, cpu, mem_used, mem_total, disk_free, disk_total, uptime_s: uptime_s() }
}
