//! Battery and power source. Read from /sys/class/power_supply; changes
//! arrive as UPower's D-Bus signals, so nothing polls (a laptop without
//! UPower is checked once a minute).

use crate::events::{AppEvent, EventSink};
use crate::state::PowerState;
use std::time::Duration;

fn read(dir: &std::path::Path, file: &str) -> Option<String> {
    std::fs::read_to_string(dir.join(file)).ok().map(|s| s.trim().to_string())
}

pub fn query() -> PowerState {
    let mut st = PowerState::default();
    let mut ac_seen = false;
    let Ok(rd) = std::fs::read_dir("/sys/class/power_supply") else { return st };
    for e in rd.flatten() {
        let dir = e.path();
        match read(&dir, "type").as_deref() {
            Some("Battery") if read(&dir, "scope").as_deref() != Some("Device") => {
                let (Some(cap), status) = (read(&dir, "capacity").and_then(|c| c.parse::<u32>().ok()), read(&dir, "status")) else { continue };
                if !st.has_battery {
                    st.has_battery = true;
                    st.percent = cap.min(100) as u8;
                    st.charging = status.as_deref() == Some("Charging");
                    if matches!(status.as_deref(), Some("Full") | Some("Not charging")) {
                        st.on_ac = true;
                    }
                }
            }
            Some("Mains") | Some("USB") => {
                ac_seen = true;
                if read(&dir, "online").as_deref() == Some("1") {
                    st.on_ac = true;
                }
            }
            _ => {}
        }
    }
    if st.charging {
        st.on_ac = true;
    }
    if !st.has_battery {
        st.on_ac = true;
    }
    let _ = ac_seen;
    st.saver = std::fs::read_to_string("/sys/firmware/acpi/platform_profile").map(|s| s.trim() == "low-power").unwrap_or(false);
    st
}

/// Say when power changes (plugged in, unplugged, charge level).
pub fn watch(sink: EventSink) {
    std::thread::Builder::new()
        .name("oyenza-power".into())
        .spawn(move || {
            let mut last = query();
            sink.send(AppEvent::Power(last));
            let conn = dbus::blocking::Connection::new_system().ok();
            let Some(conn) = conn else {
                // No system bus: look once a minute.
                loop {
                    std::thread::sleep(Duration::from_secs(60));
                    let now = query();
                    if now != last {
                        last = now;
                        sink.send(AppEvent::Power(now));
                    }
                }
            };
            let rule = dbus::message::MatchRule::new_signal("org.freedesktop.DBus.Properties", "PropertiesChanged").with_sender("org.freedesktop.UPower");
            let sink2 = sink.clone();
            let _ = conn.add_match(rule, move |_: (), _, _| true);
            let mut last2 = last;
            // Every UPower property change wakes the loop once; the answer is
            // only sent when it differs.
            loop {
                if conn.process(Duration::from_secs(3600)).is_err() {
                    break;
                }
                let now = query();
                if now != last2 {
                    last2 = now;
                    sink2.send(AppEvent::Power(now));
                }
            }
        })
        .ok();
}
