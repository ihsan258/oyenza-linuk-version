# Oyenza Studio for Linux (Linux Mint Cinnamon, X11)

A living notch (Dynamic Island) at the top of your screen. Native: Rust + GTK 3,
drawn with cairo and pango. No Electron, no web view. Idle CPU is 0%.

## Install

```bash
sudo apt install ./oyenza-studio_0.2.30_amd64.deb
oyenza-studio &            # or find "Oyenza Studio" in the menu
```

Right-click the island (or use the tray icon) for the menu: **Start at login**,
Advanced settings, Quit. Remove with `sudo apt remove oyenza-studio`.

## What works on Linux

- Music: any MPRIS player (Spotify, browsers, VLC, Rhythmbox…) with album art,
  synced lyrics (LRCLIB), play/pause/next/previous and seek.
- Timer / Focus, Tasks, Today (calendar), Shelf (drag files in and out),
  Phone drop, Prayer times with the adzan, Stats/System, Caffeine, Health.
- Volume and battery notices, Oyen, all themes (Classic, Oyen, Glass, Pill, Diorama).
- Hides itself while an app is full screen (Settings → In full-screen apps).

## Differences from Windows and macOS

- Glass is a smoked translucent body (X11 has no system blur).
- No self-updater: new versions are new packages.
- Not available on Linux yet: Meeting notes recording, the Recorder app,
  the Mac keychain reads in the AI tab.
- Needs an X11 session (Cinnamon default; on Wayland it runs through XWayland).

How the port works, what was changed and what is untested: `docs/LINUX_PORT.md` in the source.

## Build from source

```bash
sudo apt install build-essential pkg-config libgtk-3-dev libdbus-1-dev
cargo build --release -p poni
packaging/linux/build-deb.sh --no-build
```
