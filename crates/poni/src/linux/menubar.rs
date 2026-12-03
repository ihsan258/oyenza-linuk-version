//! The tray icon (Oyen's mark) and its menu, also shown on a right-click of
//! the island. The menu's items are the Mac app's (`menu_items`); here they
//! become a GTK menu, and the icon a GTK status icon (Cinnamon's system tray
//! shows it; on desktops without a tray the island's right-click still opens
//! the menu).

use crate::state::OyenzaLink;
use crate::updates::UpdateLine;
use poni_core::settings::{IdleStyle, Settings, Theme};
use gtk::prelude::*;
use std::cell::RefCell;

pub use crate::services::login::Status as Login;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuCmd {
    /// "Advanced settings…": the Settings window.
    ShowSettings,
    TogglePinned,
    /// "Move island to the centre": back from where it was dragged along the top edge.
    CentreIsland,
    SetTheme(Theme),
    SetIdleStyle(IdleStyle),
    ToggleSounds,
    /// true: hide in full-screen apps; false: stay on top of them.
    SetHideFullscreen(bool),
    ToggleLogin,
    ToggleLyrics,
    TogglePronunciation,
    AppleMusicToken,
    AppleMusicHelp,
    AppleMusicForget,
    OyenzaSignIn,
    OyenzaCancel,
    ToggleOyenzaAmounts,
    OyenzaOpen,
    OyenzaDisconnect,
    OpenSettings,
    ReloadSettings,
    OpenDataFolder,
    About,
    RecordScreen,
    /// "Update to Oyenza Studio 0.2.5…" (`crate::updates`).
    Update,
    /// "Check for updates…": read the update file now (`crate::updates`).
    CheckForUpdates,
    Quit,
}

pub enum MenuItem {
    Item { label: String, cmd: MenuCmd, checked: bool, key: &'static str },
    Sub { label: String, items: Vec<MenuItem> },
    /// A line to read, not to pick (greyed out).
    Info { label: String },
    Separator,
}

fn item(label: &str, cmd: MenuCmd, checked: bool) -> MenuItem {
    MenuItem::Item { label: label.to_string(), cmd, checked, key: "" }
}

/// Move island to the centre shows while `s.island_x` is set (the app
/// passes it only where the island moves). `update`: a later version the
/// update file offers, or Check for updates… (`crate::updates::menu_line`).
pub fn menu_items(s: &Settings, pinned: bool, login: Login, recorder: bool, oyenza: &OyenzaLink, update: UpdateLine) -> Vec<MenuItem> {
    let theme = |label: &str, t: Theme| item(label, MenuCmd::SetTheme(t), s.theme == t);
    let fullscreen = |label: &str, hide: bool| item(label, MenuCmd::SetHideFullscreen(hide), s.hide_in_fullscreen == hide);
    // The theme's own idle looks (the status bar is Pill's), the one it
    // draws ticked: outside Pill a picked status bar shows as the clock.
    let shown = crate::pill::status::shown(s.theme, s.idle_style);
    let style = |st: IdleStyle| {
        let label = match st {
            IdleStyle::Clock => "Clock",
            // In the Oyen theme the eyes are Oyen's own.
            IdleStyle::Eyes if s.theme == Theme::Oyen => "Oyen",
            IdleStyle::Eyes => "Eyes",
            IdleStyle::Minimal => "Minimal",
            IdleStyle::Hidden => "Hidden until hover",
            IdleStyle::Status => "Status bar",
        };
        item(label, MenuCmd::SetIdleStyle(st), shown == st)
    };
    let mut items = vec![
        MenuItem::Item { label: "Advanced settings…".into(), cmd: MenuCmd::ShowSettings, checked: false, key: "," },
        MenuItem::Separator,
        item("Keep island open", MenuCmd::TogglePinned, pinned),
        MenuItem::Sub {
            label: "Theme".into(),
            items: vec![theme("Classic", Theme::Classic), theme("Oyen", Theme::Oyen), theme("Glass", Theme::Glass), theme("Pill", Theme::Pill), theme("Diorama", Theme::Diorama)],
        },
        MenuItem::Sub { label: "Idle look".into(), items: crate::pill::status::looks(s.theme).iter().map(|l| style(*l)).collect() },
        item("Synced lyrics", MenuCmd::ToggleLyrics, s.lyrics),
        item("Lyrics pronunciation (romaji, pinyin, Korean)", MenuCmd::TogglePronunciation, s.lyrics_pronunciation),
        apple_music_menu(),
        oyenza_menu(s, oyenza),
        item("Sounds", MenuCmd::ToggleSounds, s.sounds),
        MenuItem::Sub { label: "In full-screen apps".into(), items: vec![fullscreen("Hide", true), fullscreen("Stay on top", false)] },
        match login {
            Login::NeedsApproval => item("Start at login (allow in System Settings)", MenuCmd::ToggleLogin, false),
            Login::On => item("Start at login", MenuCmd::ToggleLogin, true),
            _ => item("Start at login", MenuCmd::ToggleLogin, false),
        },
        MenuItem::Separator,
        item("Open settings file", MenuCmd::OpenSettings, false),
        item("Reload settings", MenuCmd::ReloadSettings, false),
        item("Open data folder", MenuCmd::OpenDataFolder, false),
        item(&crate::version::about_label(), MenuCmd::About, false),
        MenuItem::Separator,
        MenuItem::Item { label: "Quit Oyenza Studio".into(), cmd: MenuCmd::Quit, checked: false, key: "q" },
    ];
    // Only while the island sits off the middle, under Keep island open.
    if s.island_x.is_some() {
        let at = items.iter().position(|i| matches!(i, MenuItem::Item { cmd: MenuCmd::TogglePinned, .. })).map_or(items.len(), |i| i + 1);
        items.insert(at, item("Move island to the centre", MenuCmd::CentreIsland, false));
    }
    // Only once the separate recorder app is installed: until then the
    // island doesn't mention recording at all.
    if recorder {
        items.splice(0..0, [item("Record this screen", MenuCmd::RecordScreen, false), MenuItem::Separator]);
    }
    match update {
        // A new version first, until it is installed.
        UpdateLine::Offer(v) => {
            items.splice(0..0, [item(&format!("Update to Oyenza Studio {v}…"), MenuCmd::Update, false), MenuItem::Separator]);
        }
        // Otherwise a look on request, under About (as in most Mac apps).
        UpdateLine::Check => {
            let at = items.iter().position(|i| matches!(i, MenuItem::Item { cmd: MenuCmd::About, .. })).map_or(items.len(), |i| i + 1);
            items.insert(at, item("Check for updates…", MenuCmd::CheckForUpdates, false));
        }
        UpdateLine::None => {}
    }
    items
}

/// Oyenza, optional: sign in with a code from oyenza.app, then what the
/// island may show, and signing out (as in the Windows tray).
fn oyenza_menu(s: &Settings, link: &OyenzaLink) -> MenuItem {
    let items = match link {
        OyenzaLink::Off => vec![item("Sign in to Oyenza…", MenuCmd::OyenzaSignIn, false)],
        OyenzaLink::Connecting { .. } => vec![item("Cancel sign-in", MenuCmd::OyenzaCancel, false)],
        OyenzaLink::Connected { account } => vec![
            MenuItem::Info { label: format!("Connected as {account}") },
            item("Show amounts on the island", MenuCmd::ToggleOyenzaAmounts, s.oyenza_show_amounts),
            item("Open oyenza.app", MenuCmd::OyenzaOpen, false),
            MenuItem::Separator,
            item("Disconnect", MenuCmd::OyenzaDisconnect, false),
        ],
    };
    MenuItem::Sub { label: "Oyenza".into(), items }
}

/// Opt-in lyrics from Apple Music with the person's own token.
fn apple_music_menu() -> MenuItem {
    let on = crate::paths::apple_music_token_path().exists();
    let mut items = vec![item("Use token from clipboard", MenuCmd::AppleMusicToken, false), item("How to get the token", MenuCmd::AppleMusicHelp, false)];
    if on {
        items.push(MenuItem::Separator);
        items.push(item("Remove token", MenuCmd::AppleMusicForget, false));
    }
    MenuItem::Sub { label: if on { "Apple Music lyrics: on".into() } else { "Apple Music lyrics".into() }, items }
}

thread_local! {
    static CMDS: RefCell<Vec<MenuCmd>> = const { RefCell::new(Vec::new()) };
    static ICON: RefCell<Option<StatusIcon>> = const { RefCell::new(None) };
    static MENU: RefCell<Option<gtk::Menu>> = const { RefCell::new(None) };
}

/// Open the menu, as a click on the tray icon would (the smoke test's picture
/// of it; also the island's right-click).
pub fn open_menu() {
    let menu = MENU.with(|m| m.borrow().clone());
    if let Some(menu) = menu {
        menu.popup_at_pointer(None);
    }
}

/// Open the menu from a click on the tray icon: GTK's documented way, which
/// puts it beside the icon (and which Cinnamon's XApp status-icon bridge
/// understands). `button` and `time` are the click's.
pub fn open_menu_at_icon(button: u32, time: u32) {
    let menu = MENU.with(|m| m.borrow().clone());
    let icon = ICON.with(|i| i.borrow().as_ref().map(|i| i.0));
    match (menu, icon) {
        (Some(menu), Some(icon)) => unsafe {
            use gtk::glib::translate::ToGlibPtr;
            gtk::ffi::gtk_menu_popup(menu.to_glib_none().0, std::ptr::null_mut(), std::ptr::null_mut(), Some(std::mem::transmute::<unsafe extern "C" fn(*mut gtk::ffi::GtkMenu, *mut i32, *mut i32, *mut i32, *mut gtk::ffi::GtkStatusIcon), unsafe extern "C" fn(*mut gtk::ffi::GtkMenu, *mut i32, *mut i32, *mut i32, *mut std::ffi::c_void)>(gtk::ffi::gtk_status_icon_position_menu)), icon as *mut _, button, time);
        },
        _ => open_menu(),
    }
}

pub struct MenuBar {
    icon: StatusIcon,
    pub menu: gtk::Menu,
}

impl MenuBar {
    pub fn add(s: &Settings, pinned: bool, login: Login, oyenza: &OyenzaLink, update: UpdateLine) -> MenuBar {
        let icon = match mark_pixbuf() {
            Some(p) => StatusIcon::from_pixbuf(&p),
            None => StatusIcon::from_icon_name("audio-x-generic"),
        };
        icon.set_title("Oyenza Studio");
        icon.set_tooltip_text(Some(&format!("Oyenza Studio {}", crate::version::VERSION)));
        icon.set_visible(true);
        let menu = build(&menu_items(s, pinned, login, crate::services::recorder::installed(), oyenza, update));
        icon.on_click();
        ICON.with(|i| *i.borrow_mut() = Some(icon.clone()));
        MENU.with(|m| *m.borrow_mut() = Some(menu.clone()));
        MenuBar { icon, menu }
    }

    /// Rebuild the menu (ticks follow the settings).
    pub fn refresh(&mut self, s: &Settings, pinned: bool, login: Login, oyenza: &OyenzaLink, update: UpdateLine) {
        self.menu = build(&menu_items(s, pinned, login, crate::services::recorder::installed(), oyenza, update));
        MENU.with(|m| *m.borrow_mut() = Some(self.menu.clone()));
        let _ = &self.icon;
    }
}

fn build(items: &[MenuItem]) -> gtk::Menu {
    let mut cmds = Vec::new();
    let menu = build_into(items, &mut cmds);
    menu.connect_hide(|_| {
        // After the pick (if any) has run: where the pointer is says whether the island stays open.
        gtk::glib::timeout_add_local_once(std::time::Duration::from_millis(200), crate::app::menu_closed);
    });
    CMDS.with(|c| *c.borrow_mut() = cmds);
    menu.show_all();
    menu
}

fn build_into(items: &[MenuItem], cmds: &mut Vec<MenuCmd>) -> gtk::Menu {
    let menu = gtk::Menu::new();
    for it in items {
        match it {
            MenuItem::Item { label, cmd, checked, .. } => {
                // A ticked item shows its tick; the others are plain lines.
                let mi: gtk::MenuItem = if *checked {
                    let c = gtk::CheckMenuItem::with_label(label);
                    c.set_active(true);
                    c.set_draw_as_radio(false);
                    c.upcast()
                } else {
                    gtk::MenuItem::with_label(label)
                };
                let index = cmds.len();
                cmds.push(*cmd);
                mi.connect_activate(move |_| {
                    let cmd = CMDS.with(|c| c.borrow().get(index).copied());
                    if let Some(cmd) = cmd {
                        // Out of the menu's own signal, so the app isn't borrowed inside it.
                        gtk::glib::idle_add_local_once(move || crate::app::on_menu(cmd));
                    }
                });
                menu.append(&mi);
            }
            MenuItem::Sub { label, items } => {
                let mi = gtk::MenuItem::with_label(label);
                mi.set_submenu(Some(&build_into(items, cmds)));
                menu.append(&mi);
            }
            MenuItem::Info { label } => {
                let mi = gtk::MenuItem::with_label(label);
                mi.set_sensitive(false);
                menu.append(&mi);
            }
            MenuItem::Separator => menu.append(&gtk::SeparatorMenuItem::new()),
        }
    }
    menu
}

/// Oyen's mark as a white one-colour icon (the panel behind it is dark in
/// Cinnamon's default themes). Drawn from the mark's own outlines with the
/// small cut's eyes, the size the logo uses at 32 px and below.
fn mark_pixbuf() -> Option<gtk::gdk_pixbuf::Pixbuf> {
    use gtk::cairo;
    const PX: usize = 24;
    let bmp = crate::gfx::Bitmap::new(PX, PX, 1.0)?;
    let cr = bmp.ctx();
    let parse = |d: &str| poni_core::svgpath::parse(d).ok();
    let (head, fold, eyes) = (parse(poni_core::oyen::mark::HEAD)?, parse(poni_core::oyen::mark::FOLD)?, parse(poni_core::oyen::mark::EYES_SMALL)?);
    // The mark is 104 units wide, centred on y -11.04 in its own units.
    let s = 22.0 / 104.0;
    cr.translate(PX as f64 / 2.0, PX as f64 / 2.0 + 11.04 * s);
    cr.scale(s, s);
    cr.set_source_rgba(1.0, 1.0, 1.0, 1.0);
    for p in [&head, &fold] {
        cr.new_path();
        crate::gfx::append_path(cr, p);
        let _ = cr.fill();
    }
    cr.set_operator(cairo::Operator::Clear);
    cr.set_fill_rule(cairo::FillRule::EvenOdd);
    cr.new_path();
    crate::gfx::append_path(cr, &eyes);
    let _ = cr.fill();
    gtk::gdk::pixbuf_get_from_surface(bmp.surface(), 0, 0, PX as i32, PX as i32)
}

/// The tray icon. gtk-rs doesn't wrap GtkStatusIcon (deprecated upstream),
/// but GTK 3 still has it, and Cinnamon's system tray shows it (as XEmbed or
/// through its StatusNotifier bridge): a few calls through gtk-sys.
#[derive(Clone)]
pub struct StatusIcon(*mut gtk::ffi::GtkStatusIcon);

impl StatusIcon {
    pub fn from_pixbuf(p: &gtk::gdk_pixbuf::Pixbuf) -> StatusIcon {
        use gtk::glib::translate::ToGlibPtr;
        StatusIcon(unsafe { gtk::ffi::gtk_status_icon_new_from_pixbuf(p.to_glib_none().0) })
    }

    pub fn from_icon_name(name: &str) -> StatusIcon {
        let c = std::ffi::CString::new(name).unwrap_or_default();
        StatusIcon(unsafe { gtk::ffi::gtk_status_icon_new_from_icon_name(c.as_ptr()) })
    }

    pub fn set_title(&self, t: &str) {
        let c = std::ffi::CString::new(t).unwrap_or_default();
        unsafe { gtk::ffi::gtk_status_icon_set_title(self.0, c.as_ptr()) }
    }

    pub fn set_tooltip_text(&self, t: Option<&str>) {
        let c = t.and_then(|t| std::ffi::CString::new(t).ok());
        unsafe { gtk::ffi::gtk_status_icon_set_tooltip_text(self.0, c.as_ref().map_or(std::ptr::null(), |c| c.as_ptr())) }
    }

    pub fn set_visible(&self, v: bool) {
        unsafe { gtk::ffi::gtk_status_icon_set_visible(self.0, v as i32) }
    }

    /// Open the menu when the icon is clicked (either button).
    pub fn on_click(&self) {
        use std::ffi::c_void;
        unsafe extern "C" fn activate(_: *mut gtk::ffi::GtkStatusIcon, _data: *mut c_void) {
            open_menu_at_icon(1, gtk::current_event_time());
        }
        unsafe extern "C" fn popup(_: *mut gtk::ffi::GtkStatusIcon, button: u32, time: u32, _data: *mut c_void) {
            open_menu_at_icon(button, time);
        }
        unsafe {
            gtk::glib::gobject_ffi::g_signal_connect_data(
                self.0 as *mut _,
                c"activate".as_ptr(),
                Some(std::mem::transmute::<unsafe extern "C" fn(*mut gtk::ffi::GtkStatusIcon, *mut c_void), unsafe extern "C" fn()>(activate)),
                std::ptr::null_mut(),
                None,
                0,
            );
            gtk::glib::gobject_ffi::g_signal_connect_data(
                self.0 as *mut _,
                c"popup-menu".as_ptr(),
                Some(std::mem::transmute::<unsafe extern "C" fn(*mut gtk::ffi::GtkStatusIcon, u32, u32, *mut c_void), unsafe extern "C" fn()>(popup)),
                std::ptr::null_mut(),
                None,
                0,
            );
        }
    }
}
