//! The clipboard (GTK): read the text on it, or put text on it. Main thread only.

use gtk::prelude::*;

pub fn read_text() -> Option<String> {
    let cb = gtk::Clipboard::get(&gtk::gdk::SELECTION_CLIPBOARD);
    cb.wait_for_text().map(|s| s.to_string())
}

pub fn set_text(text: &str) {
    let cb = gtk::Clipboard::get(&gtk::gdk::SELECTION_CLIPBOARD);
    cb.set_text(text);
    // So the text stays after the app quits, if a clipboard manager runs.
    cb.store();
}
