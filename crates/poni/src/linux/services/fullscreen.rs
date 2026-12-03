//! Is an app full screen on the island's screen? EWMH says: the active
//! window has `_NET_WM_STATE_FULLSCREEN`. The X server tells when the active
//! window or its state changes, so nothing polls.

use crate::events::{AppEvent, EventSink};
use std::sync::Mutex;
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{AtomEnum, ChangeWindowAttributesAux, ConnectionExt, EventMask};
use x11rb::protocol::Event;

static SINK: Mutex<Option<EventSink>> = Mutex::new(None);

struct Atoms {
    active: u32,
    state: u32,
    full: u32,
}

fn atoms(conn: &impl Connection) -> Option<Atoms> {
    let a = |n: &[u8]| conn.intern_atom(false, n).ok()?.reply().ok().map(|r| r.atom);
    Some(Atoms { active: a(b"_NET_ACTIVE_WINDOW")?, state: a(b"_NET_WM_STATE")?, full: a(b"_NET_WM_STATE_FULLSCREEN")? })
}

fn active_window(conn: &impl Connection, root: u32, at: &Atoms) -> u32 {
    conn.get_property(false, root, at.active, AtomEnum::WINDOW, 0, 1).ok().and_then(|c| c.reply().ok()).and_then(|r| r.value32().and_then(|mut i| i.next())).unwrap_or(0)
}

/// The active window is full screen, and on the island's screen.
fn front_full_screen(conn: &impl Connection, root: u32, at: &Atoms) -> bool {
    let win = active_window(conn, root, at);
    if win == 0 {
        return false;
    }
    let full = conn
        .get_property(false, win, at.state, AtomEnum::ATOM, 0, 64)
        .ok()
        .and_then(|c| c.reply().ok())
        .and_then(|r| r.value32().map(|mut i| i.any(|a| a == at.full)))
        .unwrap_or(false);
    if !full {
        return false;
    }
    // On the island's screen: the window's centre lies within it.
    let Some(screen) = crate::window::screen_rect_top_left() else { return true };
    let geo = conn.get_geometry(win).ok().and_then(|c| c.reply().ok());
    let pos = conn.translate_coordinates(win, root, 0, 0).ok().and_then(|c| c.reply().ok());
    match (geo, pos) {
        (Some(g), Some(p)) => {
            let (cx, cy) = (p.dst_x as f64 + g.width as f64 / 2.0, p.dst_y as f64 + g.height as f64 / 2.0);
            cx >= screen.0 && cx < screen.0 + screen.2 && cy >= screen.1 && cy < screen.1 + screen.3
        }
        _ => true,
    }
}

/// Look now and say what's found (the setting changed, so the island may need to come back).
pub fn check() {
    let Some(sink) = SINK.lock().ok().and_then(|g| g.clone()) else { return };
    let Ok((conn, n)) = x11rb::connect(None) else { return };
    let root = conn.setup().roots[n].root;
    let Some(at) = atoms(&conn) else { return };
    sink.send(AppEvent::Fullscreen(front_full_screen(&conn, root, &at)));
}

/// Say when a full-screen app takes the screen or gives it back.
pub fn watch(sink: EventSink) {
    if let Ok(mut s) = SINK.lock() {
        *s = Some(sink.clone());
    }
    std::thread::Builder::new()
        .name("oyenza-fullscreen".into())
        .spawn(move || {
            let Ok((conn, n)) = x11rb::connect(None) else { return };
            let root = conn.setup().roots[n].root;
            let Some(at) = atoms(&conn) else { return };
            let _ = conn.change_window_attributes(root, &ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE));
            let mut watched = 0u32;
            let watch_window = |conn: &x11rb::rust_connection::RustConnection, w: u32, prev: &mut u32| {
                if w != 0 && w != *prev {
                    let _ = conn.change_window_attributes(w, &ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE));
                    *prev = w;
                }
            };
            let first = active_window(&conn, root, &at);
            watch_window(&conn, first, &mut watched);
            let _ = conn.flush();
            let mut last = front_full_screen(&conn, root, &at);
            if last {
                sink.send(AppEvent::Fullscreen(true));
            }
            while let Ok(ev) = conn.wait_for_event() {
                let Event::PropertyNotify(p) = ev else { continue };
                if p.atom == at.active && p.window == root {
                    let w = active_window(&conn, root, &at);
                    watch_window(&conn, w, &mut watched);
                } else if !(p.atom == at.state) {
                    continue;
                }
                let now = front_full_screen(&conn, root, &at);
                if now != last {
                    last = now;
                    sink.send(AppEvent::Fullscreen(now));
                }
            }
        })
        .ok();
}
