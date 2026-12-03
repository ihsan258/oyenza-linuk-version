//! Where Oyenza Studio keeps its files on Linux (XDG base directories).
//!
//! - Settings + data: `$XDG_DATA_HOME/oyenza-studio` (`~/.local/share/oyenza-studio`)
//! - Cache:           `$XDG_CACHE_HOME/oyenza-studio` (`~/.cache/oyenza-studio`)
//! - Log:             `$XDG_STATE_HOME/oyenza-studio/oyenza.log` (`~/.local/state/...`)
//!
//! `PONI_HOME` overrides all three (used by `--render` and `--smoke` to stay
//! isolated).

use std::path::PathBuf;

fn home_override() -> Option<PathBuf> {
    std::env::var_os("PONI_HOME").map(PathBuf::from)
}

fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."))
}

fn xdg(var: &str, fallback: &str) -> PathBuf {
    std::env::var_os(var).map(PathBuf::from).filter(|p| p.is_absolute()).unwrap_or_else(|| home().join(fallback))
}

pub fn data_dir() -> PathBuf {
    home_override().unwrap_or_else(|| xdg("XDG_DATA_HOME", ".local/share").join("oyenza-studio"))
}

pub fn cache_dir() -> PathBuf {
    home_override().map(|h| h.join("cache")).unwrap_or_else(|| xdg("XDG_CACHE_HOME", ".cache").join("oyenza-studio"))
}

pub fn settings_path() -> PathBuf {
    data_dir().join("settings.json")
}

pub fn store_path() -> PathBuf {
    data_dir().join("data.json")
}

pub fn log_path() -> PathBuf {
    home_override().map(|h| h.join("poni.log")).unwrap_or_else(|| xdg("XDG_STATE_HOME", ".local/state").join("oyenza-studio").join("oyenza.log"))
}

/// Held while Oyenza Studio runs, so a second copy quits at start.
pub fn lock_path() -> PathBuf {
    cache_dir().join("poni.lock")
}

/// The user's folder for `kind` ("DOWNLOAD", "DOCUMENTS"): from
/// `~/.config/user-dirs.dirs` (what `xdg-user-dir` reads), else `~/<fallback>`.
fn user_dir(kind: &str, fallback: &str) -> PathBuf {
    let conf = xdg("XDG_CONFIG_HOME", ".config").join("user-dirs.dirs");
    let want = format!("XDG_{kind}_DIR=");
    if let Ok(text) = std::fs::read_to_string(conf) {
        for line in text.lines() {
            if let Some(v) = line.trim().strip_prefix(&want) {
                let v = v.trim().trim_matches('"').replace("$HOME", &home().to_string_lossy());
                if !v.is_empty() {
                    return PathBuf::from(v);
                }
            }
        }
    }
    home().join(fallback)
}

/// Where files from a phone land (Phone drop): `~/Downloads/Oyenza Studio`:
/// Shelf items link to the files in it.
pub fn phone_inbox_dir() -> PathBuf {
    if let Some(h) = home_override() {
        return h.join("phone-drop");
    }
    user_dir("DOWNLOAD", "Downloads").join("Oyenza Studio")
}

/// Where the Downloader saves videos and sound: the Downloads folder.
pub fn media_downloads_dir() -> PathBuf {
    if let Some(h) = home_override() {
        return h.join("downloads");
    }
    user_dir("DOWNLOAD", "Downloads")
}

/// A meeting's audio while it is recorded and handed over (Meeting notes),
/// deleted once its notes are saved.
pub fn notes_audio_dir() -> PathBuf {
    cache_dir().join("notes")
}

/// Where meeting notes are saved, as Markdown: `~/Documents/Oyenza Studio/Notes`.
pub fn notes_dir() -> PathBuf {
    if let Some(h) = home_override() {
        return h.join("notes-saved");
    }
    user_dir("DOCUMENTS", "Documents").join("Oyenza Studio").join("Notes")
}

pub fn lyrics_cache_dir() -> PathBuf {
    cache_dir().join("lyrics")
}

/// Add-on files, one folder per add-on (`services::addons`), only there
/// while the add-on is switched on.
pub fn addons_dir() -> PathBuf {
    cache_dir().join("addons")
}

/// The IELTS page's audio: Oyen's clips and the answer being recorded, each
/// deleted once used.
pub fn ielts_dir() -> PathBuf {
    cache_dir().join("ielts")
}

/// The Oyenza sign-in (this computer's key and the masked account), in a
/// file only this user can read (`services::secret`). Signing out removes it.
pub fn oyenza_link_path() -> PathBuf {
    data_dir().join("oyenza-link.bin")
}

/// A key signed out while Oyenza couldn't be reached, kept only to tell the
/// server once it can.
pub fn oyenza_revoke_path() -> PathBuf {
    data_dir().join("oyenza-revoke.bin")
}

/// A key typed into the AI tab for one service, or the inference.oyenza.com
/// key (`usage-<name>.bin`), in a file only this user can read.
pub fn usage_key_path(name: &str) -> PathBuf {
    data_dir().join(format!("usage-{name}.bin"))
}

/// The person's Apple Music token (owner-only file).
pub fn apple_music_token_path() -> PathBuf {
    cache_dir().join("apple-music-token.bin")
}

/// The Apple Music web player's (public) developer token, cached until it expires.
pub fn apple_music_web_token_path() -> PathBuf {
    cache_dir().join("apple-music-web.json")
}
