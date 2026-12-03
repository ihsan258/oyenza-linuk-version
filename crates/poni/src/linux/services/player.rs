//! Plays one sound file through whichever command-line player the system has
//! (GStreamer's `gst-play-1.0`, `mpv`, `ffplay`, `paplay`, `cvlc`), in a child
//! process: nothing of it stays in memory afterwards, and nothing runs when
//! no sound plays. Used by the adzan and the IELTS coach's voice.

use crate::events::{AppEvent, EventSink};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// (program, arguments before the file).
const PLAYERS: [(&str, &[&str]); 5] = [
    ("gst-play-1.0", &["--quiet", "--no-interactive"]),
    ("mpv", &["--no-video", "--really-quiet", "--no-terminal"]),
    ("ffplay", &["-nodisp", "-autoexit", "-loglevel", "quiet"]),
    ("paplay", &[]),
    ("cvlc", &["--play-and-exit", "--quiet"]),
];

/// A sound that is playing. Dropping it leaves the sound playing; `stop` ends it.
pub struct Playing {
    child: Arc<Mutex<Child>>,
    /// The sound ran to its end, or the player couldn't play it.
    ended: Arc<AtomicBool>,
    /// The player exited with an error (no sound device, a broken file).
    pub failed: Arc<AtomicBool>,
}

impl Playing {
    /// Start `path`. `on_end` runs on a helper thread when the sound ends by
    /// itself (not when `stop` ends it).
    pub fn start(path: &Path, sink: &EventSink, end: fn() -> AppEvent) -> Result<Playing, String> {
        for (prog, args) in PLAYERS {
            let spawned = Command::new(prog).args(args).arg(path).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
            let Ok(child) = spawned else { continue };
            let child = Arc::new(Mutex::new(child));
            let ended = Arc::new(AtomicBool::new(false));
            let failed = Arc::new(AtomicBool::new(false));
            let (c2, e2, f2, sink) = (child.clone(), ended.clone(), failed.clone(), sink.clone());
            std::thread::spawn(move || {
                // Poll the child lightly while it plays (a sound lasts seconds to minutes).
                loop {
                    std::thread::sleep(std::time::Duration::from_millis(250));
                    let Ok(mut c) = c2.lock() else { break };
                    match c.try_wait() {
                        Ok(Some(status)) => {
                            let stopped = e2.swap(true, Ordering::SeqCst);
                            if !status.success() {
                                f2.store(true, Ordering::SeqCst);
                            }
                            if !stopped {
                                sink.send(end());
                            }
                            break;
                        }
                        Ok(None) => {}
                        Err(_) => break,
                    }
                }
            });
            return Ok(Playing { child, ended, failed });
        }
        Err("no sound player found (install gstreamer1.0-tools, mpv or ffmpeg)".into())
    }

    pub fn is_playing(&self) -> bool {
        !self.ended.load(Ordering::SeqCst)
    }

    pub fn stop(self) {
        self.ended.store(true, Ordering::SeqCst);
        if let Ok(mut c) = self.child.lock() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}
