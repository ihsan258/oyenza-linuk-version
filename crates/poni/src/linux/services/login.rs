//! Start at login: an XDG autostart entry (`~/.config/autostart`), which
//! Cinnamon, GNOME, KDE and Xfce all run at the start of a session.

use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Off,
    On,
    /// Registered, but the person has to allow it somewhere (never on Linux).
    NeedsApproval,
    /// The system can't find this app's entry (never on Linux).
    NotFound,
    /// No autostart support here.
    Unavailable,
}

fn entry_path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).filter(|p| p.is_absolute()).or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    Some(base.join("autostart").join("oyenza-studio.desktop"))
}

pub fn status() -> Status {
    match raw_status() {
        -1 => Status::Unavailable,
        1 => Status::On,
        _ => Status::Off,
    }
}

pub fn raw_status() -> isize {
    match entry_path() {
        None => -1,
        Some(p) if p.exists() => 1,
        Some(_) => 0,
    }
}

pub fn set_enabled(on: bool) -> Result<(), String> {
    let path = entry_path().ok_or("no home folder")?;
    if !on {
        return match std::fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.to_string()),
            _ => Ok(()),
        };
    }
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    // The installed program, not a path inside a build folder that may go.
    let exec = if exe.starts_with("/usr/") { "oyenza-studio".to_string() } else { exe.to_string_lossy().into_owned() };
    let text = format!(
        "[Desktop Entry]\nType=Application\nName=Oyenza Studio\nComment=A living notch for your screen\nExec={exec}\nIcon=oyenza-studio\nTerminal=false\nX-GNOME-Autostart-enabled=true\nX-GNOME-Autostart-Delay=3\n"
    );
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    std::fs::write(&path, text).map_err(|e| e.to_string())
}

/// Where the person can change it: Cinnamon's Startup Applications.
pub fn open_settings() {
    let ok = std::process::Command::new("cinnamon-settings").arg("startup").spawn().is_ok();
    if !ok {
        crate::services::open("~/.config/autostart");
    }
}
