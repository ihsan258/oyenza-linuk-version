# Linux port (Linux Mint Cinnamon / X11)

Oyenza Studio began as a Windows (Win32) and macOS (AppKit) app. This port adds
a **Linux** backend, written so the shared code is reused as is.

> Upstream: https://github.com/lucacadalora/oyenza-studio (MIT, © 2026 Jatevo Labs).
> This port keeps that licence and notice. The product name, logo and Oyen
> artwork belong to their authors; a public fork should say it is unofficial.

## How it was done

The Mac app already separates *what the island does* from *the platform*:
`state`, `pages`, `pill`, `ui`, `activities`, `settings_window` are shared, and
`src/mac/` holds window, renderer, event loop glue and system services. Only
about 40 lines of the Mac `app.rs` touched AppKit. So Linux got a twin of
`src/mac/` in **`crates/poni/src/linux/`**:

| File | What it is on Linux |
|---|---|
| `gfx.rs` | The `Canvas` drawing API on **cairo + pango** (Mac: Core Graphics + Core Text). Outfit is installed for fontconfig at start. |
| `window.rs` | An **override-redirect GTK 3 popup** (the window manager does not place or frame it, so it sits at y=0 *over the panel*, like a hardware notch) with an ARGB visual, an X11 input shape for click-through (the island's own place always keeps input, otherwise a file dragged toward it finds no window), GDK frame clock for pacing, drag and drop in and out, and keyboard hand-over done by hand with `XSetInputFocus` (the previous window is re-activated afterwards). A small thread listens to XInput2 raw motion so the island sees the pointer coming at zero idle cost. |
| `app.rs` | The Mac `app.rs` with its AppKit calls replaced (GLib timeouts, GTK menu, cursors). `end_frame` runs *after* GTK paints (GTK paints after the tick; AppKit drew synchronously). The Mac smoke-test harness is stubbed out. |
| `settings_host.rs` | The Advanced Settings window as a normal GTK window. |
| `menubar.rs` | Tray icon (GtkStatusIcon via gtk-sys) and the menu; the island's right-click opens the same menu. |
| `glass.rs` | Glass theme as a smoked translucent body (X11 has no system blur). |
| `paths.rs`, `events.rs`, `clock.rs` | XDG folders, GLib event queue, time zone. |
| `services/` | `media` (any **MPRIS** player), `power` (sysfs + UPower), `audio` (`pactl subscribe`), `fullscreen` (EWMH via x11rb), `sysmon`/`sysstats` (/proc), `clipboard`, `thumbs` (gdk-pixbuf), `login` (XDG autostart), `phonedrop`, `http` (**curl**), `player` (adzan/voice through gst-play/mpv/ffplay/paplay). Mac-only services (keychain, recorder, meeting capture) answer "not available". |

`render.rs`, `notch.rs` and `dragdrop.rs` are the Mac files unchanged.

## Changes outside `linux/`

- `main.rs`: Linux module wiring; shared modules also compile on Linux.
- `Cargo.toml`: Linux-only dependencies (gtk, pango, pangocairo, x11rb, dbus, mpris, libc).
- Shared `cfg` branches gained a Linux arm: `state.rs` (notch peek), `pill/lyric.rs`,
  `services/{notes,usage,update}.rs`, `pages/today.rs`, `updates.rs`.
- `usage.rs`: the AI tab reads provider files the way the Mac side does, with XDG folders;
  `claude auth login` opens in the desktop's terminal.
- Self-update is off on Linux (`updates.rs`, `update.rs`): a new version is a new package.
- Wording: "Start at login" instead of "Start with Windows" (`settings_window.rs`, `pages/settings.rs`).
- `packaging/linux/`: `.desktop` file, icons, `build-deb.sh`, README.

## Build

```bash
sudo apt install build-essential pkg-config libgtk-3-dev libdbus-1-dev
cargo build --release -p poni
packaging/linux/build-deb.sh --no-build        # target/deb/oyenza-studio_<ver>_amd64.deb
```
Needs Rust 1.88+. The binary needs glibc 2.39 (Ubuntu 24.04 / Mint 22.x).
`cargo run -p poni -- --render out/` draws every scene to PNGs without a display.

## What was verified, and how

In Xvfb with a compositor, and with Muffin (Cinnamon's window manager): all pages,
hover open/close, the island drawn over a fake top panel (DOCK window with struts), typing a task, dragging a file into the Shelf and back out to another GTK app, right-click menu, the Settings window, hiding for a
full-screen window, MPRIS control with a fake player, synced lyrics with a stand-in
`curl`, install and removal of the `.deb`, and 0% idle CPU.

**Not verified on a real Cinnamon session:** ARGB transparency under Muffin's GPU
compositor, the tray icon (opens its menu with `gtk_menu_popup` + `gtk_status_icon_position_menu`; the island's right-click menu is the fallback), the real Cinnamon panel (only a fake DOCK panel was tried), adzan/chime sound,
real LRCLIB lookups, HiDPI and multi-monitor layouts.

## Not on Linux (yet)

Meeting notes recording, the Recorder app, Keychain reads, self-update, Wayland-native
windows (it runs through XWayland), system blur for Glass.
