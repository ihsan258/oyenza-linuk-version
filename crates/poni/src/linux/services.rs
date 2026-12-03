//! Linux's side of what the island asks the system for: what plays (any
//! MPRIS player: Spotify, a browser's tab, VLC, Rhythmbox...), lyrics, the
//! add-ons, power, volume, system stats, the clipboard, Shelf tiles, Phone
//! drop, full-screen apps and start at login (one file each), plus a few
//! direct calls (opening and revealing files, sounds). Lyrics, add-ons, the
//! Downloader, Oyenza sign-in, Stocks and the AI tab are the Windows app's
//! workers, shared as is. Services with no Linux counterpart (the Mac's
//! Keychain, the Mac's recorder app, Meeting notes' capture) answer "not
//! available" and their pages say so.

// This file is loaded with #[path], so its modules sit in services/ by path.
#[path = "services/adzan.rs"]
pub mod adzan;
#[path = "services/agy.rs"]
pub mod agy;
#[path = "services/audio.rs"]
pub mod audio;
#[path = "services/capture.rs"]
pub mod capture;
#[path = "services/clipboard.rs"]
pub mod clipboard;
#[path = "services/fullscreen.rs"]
pub mod fullscreen;
#[path = "services/http.rs"]
pub mod http;
#[path = "services/keychain.rs"]
pub mod keychain;
#[path = "services/media.rs"]
pub mod media;
#[path = "services/mic.rs"]
pub mod mic;
#[path = "services/romanize.rs"]
pub mod romanize;
#[path = "services/secret.rs"]
pub mod secret;
#[path = "services/location.rs"]
pub mod location;
#[path = "services/login.rs"]
pub mod login;
#[path = "services/phonedrop.rs"]
pub mod phonedrop;
#[path = "services/player.rs"]
mod player;
#[path = "services/power.rs"]
pub mod power;
#[path = "services/recorder.rs"]
pub mod recorder;
#[path = "services/sysmon.rs"]
pub mod sysmon;
#[path = "services/sysstats.rs"]
pub mod sysstats;
#[path = "services/thumbs.rs"]
pub mod thumbs;
#[path = "services/voice.rs"]
pub mod voice;

// Lyrics (LRCLIB, and Apple Music's own with the person's token) are the
// Windows app's code, shared as is: only its HTTP client, token store and
// romaji readings above are the Mac's.
#[path = "../services/applemusic.rs"]
pub mod applemusic;
#[path = "../services/lyrics.rs"]
pub mod lyrics;
// So is the add-ons' downloader: the Mac offers every add-on with it.
#[path = "../services/addons.rs"]
pub mod addons;
// And the Downloader add-on's runner (a process group per download here).
#[path = "../services/downloader.rs"]
pub mod downloader;
// And the IELTS coach's calls (its microphone and voice are the Mac's: mic.rs, voice.rs).
#[path = "../services/ielts.rs"]
pub mod ielts;
// And Meeting notes' recording and handing over (its sources: capture.rs).
#[path = "../services/notes.rs"]
pub mod notes;
#[path = "../services/cities.rs"]
pub mod cities;
// And Oyenza sign-in: its key goes through secret.rs above.
#[path = "../services/oyenza.rs"]
pub mod oyenza;
// And the update file's reader, which runs on the add-ons' thread.
#[path = "../services/update.rs"]
pub mod update;
// And the Stocks page's prices from oyenza.trade.
#[path = "../services/stocks.rs"]
pub mod stocks;
// And the AI tab's worker (`studio_usage` does the reading).
#[path = "../services/usage.rs"]
pub mod usage;

use poni_core::geom::Color;
use std::process::{Command, Stdio};

pub mod imaging {
    //! What the Shelf page asks about its files.

    /// Size (DIPs) at which the Shelf draws a thumbnail tile.
    pub const THUMB_DIP: f32 = 52.0;

    #[allow(dead_code)]
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum PathKind {
        File,
        Folder,
        Missing,
    }

    /// What is at a shelf path right now (a file system lookup).
    pub fn path_kind(path: &str) -> Option<PathKind> {
        Some(match std::fs::metadata(path) {
            Ok(m) if m.is_dir() => PathKind::Folder,
            Ok(_) => PathKind::File,
            Err(_) => PathKind::Missing,
        })
    }
}

/// The accent colour of the desktop theme: Cinnamon has no single setting
/// every theme follows, so the island keeps its own.
pub fn system_accent() -> Option<Color> {
    None
}

/// Show a file selected in the file manager (Nemo, Nautilus...): through the
/// freedesktop FileManager1 service, else its folder opened.
pub fn reveal(path: &str) {
    let uri = format!("file://{}", path.replace(' ', "%20"));
    let ok = Command::new("dbus-send")
        .args(["--session", "--dest=org.freedesktop.FileManager1", "--type=method_call", "/org/freedesktop/FileManager1", "org.freedesktop.FileManager1.ShowItems"])
        .arg(format!("array:string:{uri}"))
        .arg("string:")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if !ok {
        if let Some(dir) = std::path::Path::new(path).parent() {
            open(&dir.to_string_lossy());
        }
    }
}

/// The macOS copy of this app before the rename has no Linux counterpart.
pub fn trash_app_from_before_rename() -> Option<String> {
    None
}

/// Open a URL (or a file path) with its default app.
pub fn open(target: &str) {
    if Command::new("xdg-open").arg(target).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().is_err() {
        pwarn!("could not open {target}: xdg-open is missing");
    }
}

/// The gentle chime (timer finished): the desktop's own sound theme through
/// libcanberra, else the freedesktop theme's file through PulseAudio/PipeWire.
pub fn play(chime: bool) {
    let (id, file) = if chime { ("complete", "complete.oga") } else { ("message", "message.oga") };
    let started = Command::new("canberra-gtk-play").args(["-i", id]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().is_ok();
    if !started {
        let path = format!("/usr/share/sounds/freedesktop/stereo/{file}");
        let _ = Command::new("paplay").arg(path).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
    }
}
