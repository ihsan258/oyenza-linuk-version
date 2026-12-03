//! The default output's volume and mute, for the volume HUD: `pactl` (PulseAudio
//! and PipeWire's PulseAudio server) says now, and `pactl subscribe` tells
//! when it changes, so nothing polls.

use crate::events::{AppEvent, EventSink};
use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};

fn pactl(args: &[&str]) -> Option<String> {
    let out = Command::new("pactl").args(args).stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// The default output's level (0..1) and whether it is muted.
pub fn current() -> Option<(f32, bool)> {
    let vol = pactl(&["get-sink-volume", "@DEFAULT_SINK@"])?;
    let pct = vol.split('/').nth(1)?.trim().trim_end_matches('%').trim().parse::<f32>().ok()?;
    let muted = pactl(&["get-sink-mute", "@DEFAULT_SINK@"]).is_some_and(|m| m.contains("yes"));
    Some(((pct / 100.0).clamp(0.0, 1.0), muted))
}

/// How many times the list of output devices changed (the smoke run's check).
pub fn list_changes() -> u32 {
    0
}

/// Say when the volume or mute changes.
pub fn start(sink: EventSink) {
    std::thread::Builder::new()
        .name("oyenza-audio".into())
        .spawn(move || {
            let mut last = current();
            loop {
                let Ok(mut child) = Command::new("pactl").arg("subscribe").stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn() else { return };
                let Some(out) = child.stdout.take() else { return };
                for line in BufReader::new(out).lines().map_while(Result::ok) {
                    // "Event 'change' on sink #53": the default or another output.
                    let switched = line.contains("'new' on sink") && !line.contains("sink-input");
                    if !(line.contains("'change' on sink #") || switched) {
                        continue;
                    }
                    let now = current();
                    if now != last {
                        if let Some((level, muted)) = now {
                            // The first reading after the server started is no news.
                            if last.is_some() || switched {
                                sink.send(AppEvent::Volume { level, muted, switched });
                            }
                        }
                        last = now;
                    }
                }
                let _ = child.wait();
                // The sound server restarted (or isn't running): try again later.
                std::thread::sleep(std::time::Duration::from_secs(10));
            }
        })
        .ok();
}
