//! The island's window on Linux: a borderless, always-on-top GTK window with
//! an ARGB visual (so the desktop shows through where the island isn't),
//! sized once for the largest island and placed at the top centre of a screen,
//! or where the island was dragged along the top edge. Its drawing area draws
//! the island and forwards input; GDK's frame clock paces frames to the
//! screen's refresh, only while something moves.
//!
//! Where the island isn't, the window lets clicks through (an empty input
//! shape). So the island still sees the pointer coming, a small thread
//! listens for raw pointer motion (XInput2) and wakes the app only while the
//! pointer is near the window: nothing runs at rest.
//!
//! Everything here runs on the GTK main thread. The window and its widgets
//! live in a thread-local so the app can redraw without holding itself.

use crate::notch::Notch;
use gtk::gdk;
use gtk::glib;
use gtk::prelude::*;
use poni_core::geom::Rect;
use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};

/// The panel takes the keyboard only while a text field asks for it; any
/// other click leaves the keyboard with the app the person is typing in.
static WANT_KEY: AtomicBool = AtomicBool::new(false);
/// The window's frame (x, y, w, h) in root coordinates, for the pointer thread.
static FRAME: [AtomicI32; 4] = [AtomicI32::new(0), AtomicI32::new(0), AtomicI32::new(0), AtomicI32::new(0)];
/// The pointer thread has queued a wake that hasn't run yet.
static WAKE_QUEUED: AtomicBool = AtomicBool::new(false);

thread_local! {
    /// A notch the smoke test gives the screen, so its pictures show the island
    /// the way a MacBook shows it (Linux screens have none).
    static FAKE_NOTCH: Cell<Option<Notch>> = const { Cell::new(None) };
    /// The paths a drag out of the island carries.
    static DRAG_PATHS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    /// The last button press or drag in the area: a drag out starts from it.
    static LAST_EVENT: RefCell<Option<gdk::Event>> = const { RefCell::new(None) };
    /// The X window that had the keyboard before the island took it.
    static PREV_ACTIVE: Cell<u32> = const { Cell::new(0) };
    /// The time (X server ms) of the last click: the desktop's focus rules
    /// want the time of the input that asks for the keyboard.
    static LAST_TIME: Cell<u32> = const { Cell::new(0) };
}

/// What the island knows about the screen it sits on.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScreenInfo {
    /// The screen's frame in global coordinates (logical pixels, y down).
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    pub scale: f32,
    /// The camera notch, when the screen has one (none on Linux).
    pub notch: Option<Notch>,
    /// The screen's centre, from its left edge.
    pub cx: f64,
}

/// The primary monitor (the one with the panel), else the first.
pub fn pick_screen() -> Option<ScreenInfo> {
    let display = gdk::Display::default()?;
    let m = display.primary_monitor().or_else(|| display.monitor(0))?;
    let g = m.geometry();
    let notch = FAKE_NOTCH.get();
    Some(ScreenInfo { x: g.x() as f64, y: g.y() as f64, w: g.width() as f64, h: g.height() as f64, scale: m.scale_factor().max(1) as f32, notch, cx: g.width() as f64 / 2.0 })
}

/// Pretend the screen has a notch (the smoke test), or stop pretending.
pub fn fake_notch(n: Option<Notch>) {
    FAKE_NOTCH.set(n);
}

/// The smoke test is pretending a notch.
pub fn faking_notch() -> bool {
    FAKE_NOTCH.get().is_some()
}

/// Input the view forwards to the app.
#[derive(Clone, Debug)]
pub enum ViewInput {
    Down { x: f32, y: f32, double: bool },
    Up { x: f32, y: f32 },
    RightUp { x: f32, y: f32 },
    Wheel { notches: f32 },
    /// `code` is the Mac's key code (the app's key table is shared); `text`
    /// what the key types; `command` Ctrl.
    Key { code: u16, text: String, command: bool },
}

pub struct IslandWindow {
    pub window: gtk::Window,
    pub area: gtk::DrawingArea,
    tick: Option<gtk::TickCallbackId>,
    pub ignoring: bool,
    shown: bool,
    /// Last press (time ms, x, y), for double-clicks.
    last_press: (u32, f32, f32),
    /// The panel's frame in root coordinates (x, y, w, h).
    pub frame: (i32, i32, i32, i32),
    /// Where the resting island is (view DIPs). While the window lets clicks
    /// through, this part still takes input: a window with no input at all
    /// is invisible to a file being dragged toward it.
    rest: Option<Rect>,
}

thread_local! {
    static WINDOW: RefCell<Option<IslandWindow>> = const { RefCell::new(None) };
}

pub fn with_window<R>(f: impl FnOnce(&mut IslandWindow) -> R) -> Option<R> {
    WINDOW.with(|w| w.try_borrow_mut().ok().and_then(|mut g| g.as_mut().map(f)))
}

/// The Mac key code of a GDK key (the app's key table is the Mac's).
fn key_code(k: gdk::keys::Key) -> u16 {
    use gdk::keys::constants as c;
    match k {
        c::BackSpace => 51,
        c::Delete | c::KP_Delete => 117,
        c::Return => 36,
        c::KP_Enter => 76,
        c::Escape => 53,
        c::Left | c::KP_Left => 123,
        c::Right | c::KP_Right => 124,
        c::Up | c::KP_Up => 126,
        c::Down | c::KP_Down => 125,
        c::Home | c::KP_Home => 115,
        c::End | c::KP_End => 119,
        _ => 0xFFFF,
    }
}

/// Make the window and its drawing area (hidden until the first frame is drawn).
pub fn create() {
    // An override-redirect window (GTK's "popup"): the window manager neither
    // places nor frames it, so it can sit at the very top of the screen, over
    // the panel (a managed window is kept below the panel by the work area),
    // like a hardware notch. The keyboard is taken by hand when a text field
    // asks (`take_keyboard`).
    let window = gtk::Window::new(gtk::WindowType::Popup);
    window.set_title("Oyenza Studio");
    window.set_decorated(false);
    window.set_accept_focus(false);
    window.set_focus_on_map(false);
    window.set_resizable(true);
    window.set_app_paintable(true);
    window.set_default_size(400, 200);
    if let Some(screen) = gtk::prelude::WidgetExt::screen(&window) {
        if let Some(visual) = screen.rgba_visual() {
            window.set_visual(Some(&visual));
        } else {
            pwarn!("no ARGB visual: the island's corners will be square (no compositor?)");
        }
        let css = gtk::CssProvider::new();
        let _ = css.load_from_data(b"window, window.background { background: transparent; box-shadow: none; border: none; }");
        gtk::StyleContext::add_provider_for_screen(&screen, &css, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
    }

    let area = gtk::DrawingArea::new();
    area.set_app_paintable(true);
    area.set_can_focus(true);
    area.add_events(
        gdk::EventMask::POINTER_MOTION_MASK
            | gdk::EventMask::BUTTON_PRESS_MASK
            | gdk::EventMask::BUTTON_RELEASE_MASK
            | gdk::EventMask::BUTTON_MOTION_MASK
            | gdk::EventMask::SCROLL_MASK
            | gdk::EventMask::SMOOTH_SCROLL_MASK
            | gdk::EventMask::KEY_PRESS_MASK
            | gdk::EventMask::LEAVE_NOTIFY_MASK,
    );
    window.add(&area);

    area.connect_draw(|w, cr| {
        let a = w.allocation();
        let clip = cr.clip_extents().unwrap_or((0.0, 0.0, a.width() as f64, a.height() as f64));
        let dirty = Rect::new(clip.0 as f32, clip.1 as f32, (clip.2 - clip.0) as f32, (clip.3 - clip.1) as f32);
        // The window is see-through: clear what is being redrawn first.
        let _ = cr.save();
        cr.set_operator(gtk::cairo::Operator::Clear);
        cr.rectangle(clip.0, clip.1, clip.2 - clip.0, clip.3 - clip.1);
        let _ = cr.fill();
        let _ = cr.restore();
        crate::app::draw_into(cr, dirty);
        crate::app::end_frame_drawn();
        glib::Propagation::Proceed
    });

    area.connect_button_press_event(|_, ev| {
        LAST_TIME.set(ev.time());
        LAST_EVENT.with(|e| *e.borrow_mut() = Some((**ev).clone().into()));
        if ev.button() == 1 {
            let (x, y) = ev.position();
            let t = ev.time();
            let double = with_window(|w| {
                let (t0, x0, y0) = w.last_press;
                let d = t.wrapping_sub(t0) < 400 && (x as f32 - x0).abs() < 6.0 && (y as f32 - y0).abs() < 6.0;
                w.last_press = if d { (0, 0.0, 0.0) } else { (t, x as f32, y as f32) };
                d
            })
            .unwrap_or(false);
            crate::app::view_input(ViewInput::Down { x: x as f32, y: y as f32, double });
        }
        glib::Propagation::Stop
    });
    area.connect_button_release_event(|_, ev| {
        LAST_TIME.set(ev.time());
        let (x, y) = ev.position();
        match ev.button() {
            1 => crate::app::view_input(ViewInput::Up { x: x as f32, y: y as f32 }),
            3 => crate::app::view_input(ViewInput::RightUp { x: x as f32, y: y as f32 }),
            _ => {}
        }
        glib::Propagation::Stop
    });
    area.connect_motion_notify_event(|_, ev| {
        if ev.state().contains(gdk::ModifierType::BUTTON1_MASK) {
            LAST_EVENT.with(|e| *e.borrow_mut() = Some((**ev).clone().into()));
        }
        crate::app::pointer_moved();
        if ev.state().contains(gdk::ModifierType::BUTTON1_MASK) {
            // A Shelf item dragged far enough asked to leave the island.
            crate::app::start_pending_drag();
        }
        glib::Propagation::Proceed
    });
    area.connect_scroll_event(|_, ev| {
        let notches = match ev.direction() {
            gdk::ScrollDirection::Up => 1.0,
            gdk::ScrollDirection::Down => -1.0,
            gdk::ScrollDirection::Smooth => -(ev.delta().1 as f32),
            _ => 0.0,
        };
        if notches != 0.0 {
            crate::app::view_input(ViewInput::Wheel { notches });
        }
        glib::Propagation::Stop
    });
    area.connect_key_press_event(|_, ev| {
        let key = ev.keyval();
        let code = key_code(key);
        let command = ev.state().contains(gdk::ModifierType::CONTROL_MASK);
        let text = key.to_unicode().map(|c| c.to_string()).unwrap_or_default();
        crate::app::view_input(ViewInput::Key { code, text, command });
        glib::Propagation::Stop
    });
    window.connect_focus_out_event(|_, _| {
        crate::app::on_resign_key();
        glib::Propagation::Proceed
    });

    // Files dragged onto the island go to the Shelf.
    let uri_list = gtk::TargetEntry::new("text/uri-list", gtk::TargetFlags::OTHER_APP, 0);
    area.drag_dest_set(gtk::DestDefaults::empty(), &[uri_list.clone()], gdk::DragAction::COPY);
    area.connect_drag_motion(|_, ctx, _, _, time| {
        static FIRST: AtomicBool = AtomicBool::new(true);
        if FIRST.swap(false, Ordering::Relaxed) {
            pinfo!("drag: a drag is over the island");
        }
        if crate::dragdrop::is_dragging_out() {
            ctx.drag_status(gdk::DragAction::empty(), time);
            return false;
        }
        crate::app::post(crate::events::AppEvent::DragHover(true));
        crate::app::pointer_moved();
        ctx.drag_status(gdk::DragAction::COPY, time);
        true
    });
    area.connect_drag_leave(|_, _, _| {
        crate::app::post(crate::events::AppEvent::DragHover(false));
    });
    area.connect_drag_drop(|w, ctx, _, _, time| {
        pinfo!("drag: dropped on the island");
        let target = gdk::Atom::intern("text/uri-list");
        w.drag_get_data(ctx, &target, time);
        true
    });
    area.connect_drag_data_received(|_, ctx, _, _, sel, _, time| {
        let paths: Vec<String> = sel.uris().iter().filter_map(|u| glib::filename_from_uri(u).ok()).map(|(p, _)| p.to_string_lossy().into_owned()).collect();
        let any = !paths.is_empty();
        pinfo!("drag: received {} path(s)", paths.len());
        if any {
            crate::app::post(crate::events::AppEvent::ShelfAdd(paths));
        }
        ctx.drag_finish(any, false, time);
        crate::app::post(crate::events::AppEvent::DragHover(false));
    });
    // Shelf items dragged out of the island.
    area.connect_drag_data_get(|_, _, sel, _, _| {
        let uris: Vec<String> = DRAG_PATHS.with(|p| p.borrow().iter().map(|p| glib::filename_to_uri(p, None).map(|u| u.to_string()).unwrap_or_default()).collect());
        let refs: Vec<&str> = uris.iter().map(|s| s.as_str()).collect();
        sel.set_uris(&refs);
    });
    area.connect_drag_end(|_, _| {
        crate::dragdrop::set_dragging_out(false);
        crate::app::pointer_moved();
    });

    window.realize();
    let frame = (0, 0, 400, 200);
    WINDOW.with(|w| *w.borrow_mut() = Some(IslandWindow { window, area, tick: None, ignoring: true, shown: false, last_press: (0, 0.0, 0.0), frame, rest: None }));
    apply_shape(true);
    watch_pointer();
}

/// Place the window: `w`×`h` DIPs hanging from the top of `screen`, its left
/// edge `left` DIPs from the screen's (the app centres it on the middle of
/// the screen unless the island was dragged along the top edge).
pub fn place(screen: &ScreenInfo, left: f64, w: f64, h: f64) {
    with_window(|win| {
        let (x, y) = ((screen.x + left).round() as i32, screen.y.round() as i32);
        let (wi, hi) = (w.round() as i32, h.round() as i32);
        win.area.set_size_request(wi, hi);
        win.window.resize(wi, hi);
        win.window.move_(x, y);
        win.frame = (x, y, wi, hi);
        FRAME[0].store(x, Ordering::Relaxed);
        FRAME[1].store(y, Ordering::Relaxed);
        FRAME[2].store(wi, Ordering::Relaxed);
        FRAME[3].store(hi, Ordering::Relaxed);
    });
}

pub fn show() {
    with_window(|win| {
        win.window.show_all();
        win.shown = true;
    });
    apply_shape(with_window(|w| w.ignoring).unwrap_or(true));
}

/// Take the island off the screen (a full-screen app is in front and Hide
/// is picked) or put it back.
pub fn set_shown(shown: bool) {
    if shown {
        show();
    } else {
        with_window(|win| {
            win.window.hide();
            win.shown = false;
        });
    }
}

/// The island is on the screen (not taken off it for a full-screen app).
pub fn is_shown() -> bool {
    with_window(|win| win.shown && win.window.is_visible()).unwrap_or(false)
}

/// The screen the island sits on, in global coordinates (points, y down).
pub fn screen_rect_top_left() -> Option<(f64, f64, f64, f64)> {
    pick_screen().map(|s| (s.x, s.y, s.w, s.h))
}

/// Let clicks through to the apps below (true) or take them (false).
pub fn set_ignoring(ignore: bool) {
    let changed = with_window(|win| {
        let c = win.ignoring != ignore;
        win.ignoring = ignore;
        c
    })
    .unwrap_or(false);
    if changed {
        apply_shape(ignore);
    }
}

/// Tell the window where the resting island is (the app says as it moves).
pub fn set_rest_rect(r: Rect) {
    let changed = with_window(|win| {
        let c = win.rest != Some(r);
        win.rest = Some(r);
        c && win.ignoring
    })
    .unwrap_or(false);
    if changed {
        apply_shape(true);
    }
}

/// While clicks pass through, only the island's own place takes input (so a
/// file dragged toward it finds a window to drop on); the rest of the window is
/// clear. Not ignoring: the whole window takes input.
fn apply_shape(ignore: bool) {
    with_window(|win| {
        if let Some(gw) = win.window.window() {
            if ignore {
                let region = match win.rest {
                    Some(r) => gtk::cairo::Region::create_rectangle(&gtk::cairo::RectangleInt::new(r.x.floor() as i32, r.y.floor() as i32, r.w.ceil() as i32 + 1, r.h.ceil() as i32 + 1)),
                    None => gtk::cairo::Region::create(),
                };
                gw.input_shape_combine_region(&region, 0, 0);
            } else {
                gw.input_shape_combine_region(&gtk::cairo::Region::create_rectangle(&gtk::cairo::RectangleInt::new(0, 0, win.frame.2, win.frame.3)), 0, 0);
            }
        }
    });
}

/// The pointer's shape over the island.
pub fn set_cursor(kind: crate::ui::CursorKind) {
    use crate::ui::CursorKind;
    set_cursor_name(match kind {
        CursorKind::Arrow => "default",
        CursorKind::Hand => "pointer",
        CursorKind::Text => "text",
    });
}

/// A CSS cursor name ("default", "pointer", "text", "col-resize").
pub fn set_cursor_name(name: &str) {
    with_window(|win| {
        if let Some(gw) = win.area.window() {
            let cursor = gdk::Cursor::from_name(&gw.display(), name);
            gw.set_cursor(cursor.as_ref());
        }
    });
}

/// Keep frames coming (true) or rest (false).
pub fn set_frames(active: bool) {
    with_window(|win| {
        if active && win.tick.is_none() {
            let last = Cell::new(0i64);
            let id = win.area.add_tick_callback(move |_, clock| {
                let t = clock.frame_time();
                let period = if last.get() > 0 { ((t - last.get()) as f64 / 1e6).clamp(1.0 / 240.0, 1.0 / 24.0) } else { 1.0 / 60.0 };
                last.set(t);
                let now = crate::clock::mono();
                crate::app::on_frame_tick(now, now + period);
                glib::ControlFlow::Continue
            });
            win.tick = Some(id);
        } else if !active {
            if let Some(id) = win.tick.take() {
                id.remove();
            }
        }
    });
}

/// Redraw the part of the view that changed (DIPs), on the next frame.
pub fn redraw(dirty: Rect) {
    with_window(|win| {
        win.area.queue_draw_area(dirty.x.floor() as i32, dirty.y.floor() as i32, dirty.w.ceil() as i32 + 2, dirty.h.ceil() as i32 + 2);
    });
}

/// The pointer in the view's coordinates (DIPs, y down from the window's top).
pub fn pointer() -> Option<(f32, f32)> {
    let display = gdk::Display::default()?;
    let (_, x, y) = display.default_seat()?.pointer()?.position();
    let f = with_window(|win| win.frame)?;
    Some(((x - f.0) as f32, (y - f.1) as f32))
}

/// Take the keyboard (a text field got focus): the panel becomes focusable
/// for as long as the field has it.
pub fn take_keyboard() {
    pinfo!("keyboard: asked for (click time {})", LAST_TIME.get());
    WANT_KEY.store(true, Ordering::Relaxed);
    if PREV_ACTIVE.get() == 0 {
        PREV_ACTIVE.set(x11::active_window());
    }
    let time = match LAST_TIME.get() {
        0 => gtk::current_event_time(),
        t => t,
    };
    with_window(|win| {
        win.window.set_accept_focus(true);
        win.window.present_with_time(time);
        win.area.grab_focus();
    });
    // The desktop may decline (its rules about who may take the keyboard):
    // the click was on the island, so take it directly.
    glib::timeout_add_local_once(std::time::Duration::from_millis(150), move || {
        if !WANT_KEY.load(Ordering::Relaxed) {
            return;
        }
        let focused = with_window(|win| win.window.has_toplevel_focus()).unwrap_or(true);
        pinfo!("keyboard: toplevel focus after present = {focused}");
        if !focused {
            let xid = with_window(|win| win.window.window().map(|w| unsafe { gdk_x11_window_get_xid(glib::translate::ToGlibPtr::to_glib_none(&w).0) as u32 })).flatten();
            if let Some(xid) = xid {
                x11::focus(xid, time);
            }
        }
    });
}

extern "C" {
    fn gdk_x11_window_get_xid(window: *mut gtk::gdk::ffi::GdkWindow) -> std::os::raw::c_ulong;
}

/// Give the keyboard back to the app that had it.
pub fn release_keyboard() {
    pinfo!("keyboard: released");
    WANT_KEY.store(false, Ordering::Relaxed);
    with_window(|win| win.window.set_accept_focus(false));
    let prev = PREV_ACTIVE.replace(0);
    if prev != 0 {
        x11::activate(prev);
    }
}

/// The panel's rectangle in screen points (x, y, w, h; y down).
pub fn frame_top_left() -> Option<(f64, f64, f64, f64)> {
    with_window(|win| (win.frame.0 as f64, win.frame.1 as f64, win.frame.2 as f64, win.frame.3 as f64))
}

/// The top `h` DIPs of `screen` (the smoke run pictures where the island sits).
pub fn screen_top_left(screen: &ScreenInfo, h: f64) -> Option<(f64, f64, f64, f64)> {
    Some((screen.x, screen.y, screen.w, h))
}

/// Start dragging `paths` out of the island, from the press in progress.
/// Returns false when there is no press to start from.
pub fn begin_drag(paths: &[String]) -> bool {
    let Some(event) = LAST_EVENT.with(|e| e.borrow().clone()) else { return false };
    if paths.is_empty() {
        return false;
    }
    DRAG_PATHS.with(|p| *p.borrow_mut() = paths.to_vec());
    let targets = gtk::TargetList::new(&[gtk::TargetEntry::new("text/uri-list", gtk::TargetFlags::OTHER_APP, 0)]);
    let started = with_window(|win| win.area.drag_begin_with_coordinates(&targets, gdk::DragAction::COPY, 1, Some(&event), -1, -1).is_some()).unwrap_or(false);
    if started {
        crate::dragdrop::set_dragging_out(true);
    }
    started
}

// ---------------------------------------------------------------- X11 helpers

/// What the island needs from the X server beyond GTK: the active window (to
/// hand the keyboard back) and raw pointer motion (to see the pointer coming
/// while the window lets clicks through).
mod x11 {
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::{AtomEnum, ClientMessageEvent, ConnectionExt, EventMask};

    fn conn() -> Option<(x11rb::rust_connection::RustConnection, u32)> {
        let (c, n) = x11rb::connect(None).ok()?;
        let root = c.setup().roots[n].root;
        Some((c, root))
    }

    pub fn active_window() -> u32 {
        let Some((c, root)) = conn() else { return 0 };
        let atom = |n: &[u8]| c.intern_atom(false, n).ok().and_then(|r| r.reply().ok()).map(|r| r.atom);
        let Some(active) = atom(b"_NET_ACTIVE_WINDOW") else { return 0 };
        c.get_property(false, root, active, AtomEnum::WINDOW, 0, 1)
            .ok()
            .and_then(|r| r.reply().ok())
            .and_then(|r| r.value32().and_then(|mut i| i.next()))
            .unwrap_or(0)
    }

    /// Give the keyboard to `win` directly (X's own call), whatever the desktop's focus rules say.
    pub fn focus(win: u32, time: u32) {
        use x11rb::protocol::xproto::InputFocus;
        let Some((c, _)) = conn() else { return };
        let _ = c.set_input_focus(InputFocus::POINTER_ROOT, win, time);
        let _ = c.flush();
    }

    pub fn activate(win: u32) {
        let Some((c, root)) = conn() else { return };
        let Some(atom) = c.intern_atom(false, b"_NET_ACTIVE_WINDOW").ok().and_then(|r| r.reply().ok()).map(|r| r.atom) else { return };
        let ev = ClientMessageEvent::new(32, win, atom, [1, 0, 0, 0, 0]);
        let _ = c.send_event(false, root, EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY, ev);
        let _ = c.flush();
    }
}

/// Wake the app for a pointer move near the island (from the pointer thread).
fn wake_pointer() {
    if !WAKE_QUEUED.swap(true, Ordering::AcqRel) {
        glib::MainContext::default().invoke(|| {
            WAKE_QUEUED.store(false, Ordering::Release);
            crate::app::pointer_moved();
        });
    }
}

/// Listen for raw pointer motion on the root window (XInput2). The thread
/// sleeps in the X server's event queue; it wakes the app only while the
/// pointer is within reach of the window (and once more as it leaves).
fn watch_pointer() {
    std::thread::spawn(|| {
        use x11rb::connection::Connection;
        use x11rb::protocol::xinput::{self, ConnectionExt as _, XIEventMask};
        use x11rb::protocol::xproto::ConnectionExt as _;
        use x11rb::protocol::Event;
        let Ok((conn, n)) = x11rb::connect(None) else { return };
        let root = conn.setup().roots[n].root;
        if conn.xinput_xi_query_version(2, 0).ok().and_then(|c| c.reply().ok()).is_none() {
            pwarn!("XInput2 not available: the island can't see the pointer coming");
            return;
        }
        let mask = xinput::EventMask { deviceid: 1, mask: vec![XIEventMask::RAW_MOTION] };
        if conn.xinput_xi_select_events(root, &[mask]).is_err() {
            return;
        }
        let _ = conn.flush();
        let mut inside = false;
        loop {
            let Ok(ev) = conn.wait_for_event() else { break };
            if !matches!(ev, Event::XinputRawMotion(_)) {
                continue;
            }
            // Drain the burst: one look per batch of motion.
            while let Ok(Some(_)) = conn.poll_for_event() {}
            let Some((px, py)) = conn.query_pointer(root).ok().and_then(|c| c.reply().ok()).map(|r| (r.root_x as i32, r.root_y as i32)) else { continue };
            let (fx, fy, fw, fh) = (FRAME[0].load(Ordering::Relaxed), FRAME[1].load(Ordering::Relaxed), FRAME[2].load(Ordering::Relaxed), FRAME[3].load(Ordering::Relaxed));
            // A little beyond the window: the island lifts as the pointer nears.
            let near = px >= fx - 24 && px < fx + fw + 24 && py >= fy - 24 && py < fy + fh + 24;
            if near || inside {
                wake_pointer();
            }
            inside = near;
            // At most ~60 looks a second while the pointer is moving near it.
            if near {
                std::thread::sleep(std::time::Duration::from_millis(12));
            }
        }
    });
}
