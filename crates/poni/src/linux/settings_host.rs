//! The Settings window on Linux: an ordinary GTK window (the desktop draws its
//! title bar) that shows the Settings content (`settings_window::View`). The
//! island's Settings page (its Advanced settings row) and the tray menu's
//! Advanced settings… open it, and its close button closes it. The window is
//! made when it opens and let go when it closes, so nothing of it stays at rest.
//!
//! Everything here runs on the GTK main thread. The window lives in a
//! thread-local; its drawing area draws and forwards input through the app
//! (`crate::app::draw_settings`, `settings_input`). While something in it
//! glides (a switch, a highlight, the content after a wheel), the frame clock
//! ticks at the screen's own rate; at rest it is stopped.

use gtk::gdk;
use gtk::glib;
use gtk::prelude::*;
use std::cell::RefCell;

/// The window's content size (points).
pub const WIDTH: f64 = crate::settings_window::CARD_W as f64;
pub const HEIGHT: f64 = 600.0;
/// No chrome of our own on top: the desktop's title bar sits above the content.
pub const TITLEBAR: f32 = 0.0;

/// Input the view forwards to the app (points in the view, y down).
#[derive(Clone, Copy, Debug)]
pub enum Input {
    Down { x: f32, y: f32 },
    Up { x: f32, y: f32 },
    Move { x: f32, y: f32 },
    Leave,
    /// A mouse wheel, in notches: the content glides.
    Wheel { x: f32, y: f32, notches: f32 },
    /// A trackpad (or a smooth wheel), in points: the content follows.
    Scroll { x: f32, y: f32, points: f32 },
}

struct Host {
    window: gtk::Window,
    area: gtk::DrawingArea,
    tick: Option<gtk::TickCallbackId>,
}

thread_local! {
    static HOST: RefCell<Option<Host>> = const { RefCell::new(None) };
}

/// The window is open.
pub fn is_open() -> bool {
    HOST.with(|h| h.borrow().is_some())
}

/// Make the window (not shown yet: `show`), centred on the screen. Returns
/// its backing scale.
pub fn create() -> f32 {
    if is_open() {
        return scale();
    }
    let window = gtk::Window::new(gtk::WindowType::Toplevel);
    window.set_title("Oyenza Studio Advanced Settings");
    window.set_resizable(false);
    window.set_position(gtk::WindowPosition::Center);
    window.set_icon_name(Some("oyenza-studio"));
    let area = gtk::DrawingArea::new();
    area.set_size_request(WIDTH as i32, HEIGHT as i32);
    area.add_events(
        gdk::EventMask::POINTER_MOTION_MASK
            | gdk::EventMask::BUTTON_PRESS_MASK
            | gdk::EventMask::BUTTON_RELEASE_MASK
            | gdk::EventMask::LEAVE_NOTIFY_MASK
            | gdk::EventMask::SCROLL_MASK
            | gdk::EventMask::SMOOTH_SCROLL_MASK,
    );
    area.connect_draw(|_, cr| {
        crate::app::draw_settings(cr);
        glib::Propagation::Proceed
    });
    area.connect_button_press_event(|_, ev| {
        if ev.button() == 1 {
            let (x, y) = ev.position();
            crate::app::settings_input(Input::Down { x: x as f32, y: y as f32 });
        }
        glib::Propagation::Stop
    });
    area.connect_button_release_event(|_, ev| {
        if ev.button() == 1 {
            let (x, y) = ev.position();
            crate::app::settings_input(Input::Up { x: x as f32, y: y as f32 });
        }
        glib::Propagation::Stop
    });
    area.connect_motion_notify_event(|_, ev| {
        let (x, y) = ev.position();
        crate::app::settings_input(Input::Move { x: x as f32, y: y as f32 });
        glib::Propagation::Proceed
    });
    area.connect_leave_notify_event(|_, _| {
        crate::app::settings_input(Input::Leave);
        glib::Propagation::Proceed
    });
    area.connect_scroll_event(|_, ev| {
        let (x, y) = ev.position();
        let notches = match ev.direction() {
            gdk::ScrollDirection::Up => 1.0,
            gdk::ScrollDirection::Down => -1.0,
            gdk::ScrollDirection::Smooth => -(ev.delta().1 as f32),
            _ => 0.0,
        };
        if notches != 0.0 {
            crate::app::settings_input(Input::Wheel { x: x as f32, y: y as f32, notches });
        }
        glib::Propagation::Stop
    });
    window.connect_delete_event(|_, _| {
        // Let the app drop its content, then the window goes with it.
        glib::idle_add_local_once(crate::app::settings_closed);
        glib::Propagation::Proceed
    });
    window.add(&area);
    let s = window.scale_factor().max(1) as f32;
    HOST.with(|h| *h.borrow_mut() = Some(Host { window, area, tick: None }));
    s
}

/// Frames at the screen's own rate (on), or none (off: everything is still).
pub fn set_frames(on: bool) {
    HOST.with(|h| {
        let mut host = h.borrow_mut();
        let Some(host) = host.as_mut() else { return };
        if on && host.tick.is_none() {
            let last = std::cell::Cell::new(0i64);
            host.tick = Some(host.area.add_tick_callback(move |_, clock| {
                let t = clock.frame_time();
                let period = if last.get() > 0 { ((t - last.get()) as f64 / 1e6).clamp(1.0 / 240.0, 1.0 / 24.0) } else { 1.0 / 60.0 };
                last.set(t);
                let now = crate::clock::mono();
                crate::app::settings_step(now, now + period);
                glib::ControlFlow::Continue
            }));
        } else if !on {
            if let Some(id) = host.tick.take() {
                id.remove();
            }
        }
    });
}

/// The window can draw frames while things glide (it has a frame clock).
pub fn has_frames() -> bool {
    is_open()
}

/// The desktop asks for less motion (GTK's animations switch).
pub fn reduce_motion() -> bool {
    gtk::Settings::default().is_some_and(|s| !s.is_gtk_enable_animations())
}

/// Bring the window to the front.
pub fn show() {
    HOST.with(|h| {
        if let Some(host) = h.borrow().as_ref() {
            host.window.show_all();
            host.window.present();
        }
    });
}

/// Close it, as its close button does.
pub fn close() {
    let window = HOST.with(|h| h.borrow().as_ref().map(|host| host.window.clone()));
    if let Some(w) = window {
        w.close();
    }
}

/// Let go of the closed window.
pub fn release() {
    if let Some(mut host) = HOST.with(|h| h.borrow_mut().take()) {
        if let Some(id) = host.tick.take() {
            id.remove();
        }
        host.window.close();
        // Destroyed on the next turn of the loop: a handler may still be running.
        glib::idle_add_local_once(move || unsafe { host.window.destroy() });
    }
}

/// Draw `r` of the window again (DIPs), on the next frame.
pub fn redraw_in(r: poni_core::geom::Rect) {
    HOST.with(|h| {
        if let Some(host) = h.borrow().as_ref() {
            host.area.queue_draw_area(r.x.floor() as i32, r.y.floor() as i32, r.w.ceil() as i32 + 2, r.h.ceil() as i32 + 2);
        }
    });
}

/// Draw the window again (on the next frame).
pub fn redraw() {
    HOST.with(|h| {
        if let Some(host) = h.borrow().as_ref() {
            host.area.queue_draw();
        }
    });
}

/// The window's backing scale (2 on a HiDPI screen).
pub fn scale() -> f32 {
    HOST.with(|h| h.borrow().as_ref().map(|host| host.window.scale_factor().max(1) as f32)).unwrap_or(1.0)
}

/// Light or dark, as the desktop's theme: the window's own background says.
pub fn is_light() -> bool {
    HOST.with(|h| {
        let host = h.borrow();
        let Some(host) = host.as_ref() else { return false };
        match host.window.style_context().lookup_color("theme_bg_color") {
            Some(c) => 0.299 * c.red() + 0.587 * c.green() + 0.114 * c.blue() > 0.5,
            None => false,
        }
    })
}

/// The smoke test's light (or dark) window, whatever the theme is.
pub fn force_appearance(light: bool) {
    if let Some(s) = gtk::Settings::default() {
        s.set_gtk_application_prefer_dark_theme(!light);
    }
    redraw();
}

/// Where the window is (x, y, w, h; y down): the smoke test's picture of it.
pub fn frame_top_left() -> Option<(f64, f64, f64, f64)> {
    HOST.with(|h| {
        h.borrow().as_ref().map(|host| {
            let (x, y) = host.window.position();
            let (w, hh) = host.window.size();
            (x as f64, y as f64, w as f64, hh as f64)
        })
    })
}
