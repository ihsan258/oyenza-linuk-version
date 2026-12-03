//! The AI tab's reads from the system's password store. The Mac's Keychain
//! has no counterpart here: Claude Code and the other tools keep their keys
//! in files in the home folder, which `studio_usage` reads on its own. So a
//! keychain read answers "missing", and nothing ever asks the person.

use studio_usage::Got;
use std::sync::atomic::{AtomicU8, Ordering};

static TOLD: AtomicU8 = AtomicU8::new(0);

/// The AI tab tells which readings it wants (the page is open, notices are
/// on). Nothing is read from a keychain here, so there is nothing to watch.
pub fn set_watch(open: bool, notices_on: bool) {
    TOLD.store(0x80 | open as u8 | (notices_on as u8) << 1, Ordering::Relaxed);
}

pub fn watching() -> (bool, bool) {
    let t = TOLD.load(Ordering::Relaxed);
    (t & 1 != 0, t & 3 != 0)
}

pub fn ask_again() {}

/// How many times a keychain question was put to the person: never.
pub fn asked() -> u32 {
    0
}

pub fn read(_service: &str, _account: Option<&str>) -> Got {
    Got::Missing
}
