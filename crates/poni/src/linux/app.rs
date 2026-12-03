//! The Linux app: owns the island window, state and renderer; routes GTK
//! input, timers and page commands.
//!
//! The island behaves as on Windows (`../app.rs`): it lifts under the pointer,
//! opens once the pointer rests on it, closes a moment after it leaves,
//! morphs between states on the same springs, and runs the same pages. This
//! file is the GTK plumbing around that. GTK calls in from the main thread
//! only (view input, the frame clock, timers, the menu, the pointer
//! watcher); every entry point takes the app from a thread-local and never
//! holds it while GTK could call back in.

use crate::activities::{self, Mode};
use crate::clock;
use crate::commands::{Command, MediaCmd, OyenzaCmd, PhoneCmd, Sound, UsageCmd};
use crate::events::{AppEvent, EventSink, OyenzaEvent};
use crate::gfx::{scale_about, union_rect, Canvas, Gfx, Matrix3x2};
use crate::glass;
use crate::icons::Icon;
use crate::island::{Geom, Island, HIT_MARGIN, SHOULDER};
use crate::menubar::{Login, MenuBar, MenuCmd};
use crate::notch::{self, Fit, Notch};
use crate::oyen;
use crate::pages::{self, PageKind};
use crate::paths;
use crate::pill;
use crate::services;
use crate::settings_host;
use crate::settings_window::{self, Section};
use crate::events::{AppleMusicStatus, LyricsResult};
use crate::state::{
    AppState, HudKind, InlineAction, Locate, LyricsState, LyricsStatus, Notice, NoticeAction, OyenzaLink, PhoneAsk, PhoneDrop, PhoneTransfer, PrayerState,
    VolumeState,
};
use crate::ui::{wid, CursorKind, Hit, Input, KeyInput, MouseButton, Ui};
use crate::window::{self, ScreenInfo, ViewInput};
use gtk::cairo;
use gtk::glib;
use gtk::prelude::*;
use poni_core::addons::{Status as AddonStatus, DOWNLOADER, HEALTH, JAPANESE_READINGS, PRAYER_TIMES, SYSTEM};
use poni_core::frametime::MotionStats;
use poni_core::phonedrop::{Event as PhoneEvent, QrMatrix};
use poni_core::geom::{palette, Color, Point, Rect};
use poni_core::look::{Look, Material};
use poni_core::oyenza;
use poni_core::prayer::{Due, PlaceList, Prayer, PrayerMoment};
use poni_core::settings::{IdleStyle, PrayerSound, Settings, Theme};
use poni_core::spot;
use poni_core::sysmon::{CoreKind, Module};
use poni_core::store::{load_json, parse_json, save_json_atomic, LoadOutcome, Store};
use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver};

/// Steps for copying the Apple Music token (README).
const APPLE_MUSIC_HELP_URL: &str = "https://github.com/lucacadalora/oyenza-studio#apple-music-lyrics";

/// The grow springs overshoot by about 3 %; the window leaves 5 %.
const OVERSHOOT: f32 = 1.05;
/// How long outgoing content takes to fade (seconds).
const OUTGOING_FADE: f64 = 0.14;
/// Page switch cross-fade duration (seconds).
const PAGE_SWITCH: f64 = 0.26;
/// Pointer travel (DIPs) that restarts the hover dwell: the island opens
/// only once the pointer rests on it, not when it brushes past.
const DWELL_SLOP: f32 = 4.0;
/// Collapsed pill growth (w, h, radius) while the pointer is on it.
const HOVER_LIFT: (f32, f32, f32) = (12.0, 4.0, 2.0);
/// How long the inline notice pill shows its check mark (seconds).
const INLINE_DONE_S: f64 = 0.6;
/// Incoming content starts at this scale and this many DIPs up, and
/// settles down from the bezel as it fades in.
const CONTENT_SCALE_FROM: f32 = 0.94;
const CONTENT_DROP: f32 = 6.0;
/// Smallest scale the outgoing content shrinks to as the outline narrows.
const GHOST_MIN_SCALE: f32 = 0.6;
/// Phone drop closes itself after this long without a request from a phone.
const PHONE_IDLE_S: f64 = 600.0;
/// The hidden resting island's height, and how much taller the floating
/// one is when it has faded all the way in.
const HIDDEN_SLIVER: f32 = 5.0;
const HIDDEN_FADE: f32 = 24.0;
/// Record pressed: how long the Record page says "Opening the recorder"
/// without word from it (a cold start of the recorder takes a few seconds).
/// The recorder's `show` in that time is the launch Record caused: the
/// island takes it without opening, so it doesn't sit over the recorder's
/// window or area picker.
const REC_OPENING_S: f64 = 15.0;
/// How long the Record page shows why a recording didn't start.
const REC_ERROR_S: f64 = 8.0;
/// While a recording is under way, how often the island asks macOS whether
/// the recorder is still running (at most; only on frames that come anyway).
const REC_ALIVE_S: f64 = 2.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Timer {
    Hover,
    Collapse,
    Wake,
    Save,
    Minute,
    Smoke,
    Stats,
    /// The next read of the update file (`crate::updates`).
    Update,
}
const TIMERS: [Timer; 8] = [Timer::Hover, Timer::Collapse, Timer::Wake, Timer::Save, Timer::Minute, Timer::Smoke, Timer::Stats, Timer::Update];

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
    /// Recorder messages that came while the app was busy (re-entered): the
    /// next `drain_events` hands them over.
    static REC_MISSED: RefCell<Vec<poni_core::recorder::Message>> = const { RefCell::new(Vec::new()) };
}

/// Work that must run without the app borrowed (AppKit may call back in).
enum Deferred {
    TakeKeyboard,
    ReleaseKeyboard,
    Show,
    /// Open the menu bar item's menu (the smoke test's picture of it).
    OpenMenu,
    /// Bring the Settings window (and the app) to the front.
    ShowSettings,
    /// Close the Settings window (its own close tells the app).
    CloseSettings,
}

/// The Settings window's content and its renderer, while it is open.
struct SettingsUi {
    view: settings_window::View,
    gfx: Gfx,
    /// How long its frames took to draw (ms): the last one and the slowest
    /// (the smoke test reports them).
    draw_ms: f32,
    draw_max_ms: f32,
    /// The display link's frame: the refresh it will be shown on (mono
    /// seconds), for the draw it asked for.
    frame_t: Option<f64>,
}

/// Run `f` with the app if it isn't already borrowed (re-entrancy safe), then
/// run the AppKit calls it queued.
fn enter<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
    let r = APP.with(|c| match c.try_borrow_mut() {
        Ok(mut g) => g.as_mut().map(f),
        Err(_) => None,
    });
    let pending = APP.with(|c| c.try_borrow_mut().ok().and_then(|mut g| g.as_mut().map(|a| std::mem::take(&mut a.pending)))).unwrap_or_default();
    for d in pending {
        match d {
            Deferred::TakeKeyboard => window::take_keyboard(),
            Deferred::ReleaseKeyboard => window::release_keyboard(),
            Deferred::Show => window::show(),
            Deferred::OpenMenu => crate::menubar::open_menu(),
            Deferred::ShowSettings => settings_host::show(),
            Deferred::CloseSettings => settings_host::close(),
        }
    }
    r
}

// ---------------------------------------------------------------- entry points (called by AppKit glue)

pub fn main_entry() -> i32 {
    let args: Vec<String> = std::env::args().collect();
    let arg_after = |flag: &str| args.iter().position(|a| a == flag).map(|i| args.get(i + 1).cloned().unwrap_or_else(|| "poni-out".into()));
    if args.iter().any(|a| a == "--version" || a == "-V") {
        println!("Oyenza Studio {}", env!("CARGO_PKG_VERSION"));
        return 0;
    }
    // Outfit for fontconfig before anything draws a word.
    crate::gfx::install_fonts();
    if let Some(dir) = arg_after("--render") {
        return crate::render::run(&dir, &args);
    }
    let smoke_dir: Option<PathBuf> = None;
    crate::plog::init(paths::log_path());
    pinfo!("Oyenza Studio {} starting on Linux (args: {:?})", env!("CARGO_PKG_VERSION"), &args[1..]);
    std::panic::set_hook(Box::new(|info| {
        perror!("panic: {info}");
    }));
    // The island needs X11: the window's place, its click-through and the
    // pointer watcher are X11's. (On a Wayland session, XWayland serves them.)
    if std::env::var_os("GDK_BACKEND").is_none() {
        std::env::set_var("GDK_BACKEND", "x11");
    }
    // The window class the desktop groups and matches the launcher by.
    glib::set_prgname(Some("oyenza-studio"));
    glib::set_application_name("Oyenza Studio");
    if gtk::init().is_err() {
        eprintln!("Oyenza Studio needs a graphical session (no display found)");
        return 2;
    }
    let _lock = match single_instance() {
        Ok(lock) => lock,
        Err(()) => {
            pinfo!("another instance is running; exiting");
            return 0;
        }
    };
    window::create();
    let app = App::new(smoke_dir);
    APP.with(|c| *c.borrow_mut() = Some(app));
    enter(|a| a.start());
    install_monitors();
    pinfo!("started; running");
    gtk::main();
    0
}

/// Hold a lock file for as long as Poni runs. `Err` = another copy holds it.
fn single_instance() -> Result<Option<std::fs::File>, ()> {
    use std::os::fd::AsRawFd;
    extern "C" {
        fn flock(fd: i32, op: i32) -> i32;
    }
    const LOCK_EX: i32 = 2;
    const LOCK_NB: i32 = 4;
    let path = paths::lock_path();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let Ok(f) = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(&path) else {
        return Ok(None);
    };
    if unsafe { flock(f.as_raw_fd(), LOCK_EX | LOCK_NB) } != 0 {
        return Err(());
    }
    Ok(Some(f))
}

/// Pointer moved anywhere on screen (global and local mouse monitors).
pub fn pointer_moved() {
    if let Some((x, y)) = window::pointer() {
        enter(|a| a.on_pointer(Point::new(x, y)));
    }
}

fn install_monitors() {
    // The pointer is watched by `window.rs` (raw motion near the island);
    // here only the screens changing (a monitor plugged in, a resolution).
    if let Some(screen) = gtk::gdk::Screen::default() {
        screen.connect_monitors_changed(|_| {
            glib::idle_add_local_once(|| {
                enter(|a| a.refresh_screen());
            });
        });
        screen.connect_size_changed(|_| {
            glib::idle_add_local_once(|| {
                enter(|a| a.refresh_screen());
            });
        });
    }
}

pub fn view_input(input: ViewInput) {
    let menu = enter(|a| a.on_view_input(input)).unwrap_or(false);
    if menu {
        crate::menubar::open_menu();
    }
}

/// The menu closed: where the pointer is now says whether the island stays open.
pub fn menu_closed() {
    enter(|a| a.menu_closed());
    pointer_moved();
}

pub fn on_frame_tick(timestamp: f64, target: f64) {
    let dirty = enter(|a| a.begin_frame(timestamp, target)).flatten();
    match dirty {
        // GTK paints after the tick, not inside `redraw`: the frame ends when
        // the drawing has run (`end_frame_drawn`), which is when its result is known.
        Some(d) => window::redraw(d),
        None => {
            enter(|a| a.end_frame());
        }
    }
}

/// The island's drawing ran: finish the frame it was for (what it drew says
/// whether another frame is needed, and whether a text field wants the keyboard).
pub fn end_frame_drawn() {
    enter(|a| a.end_frame());
}

pub fn draw_into(ctx: &cairo::Context, dirty: Rect) {
    enter(|a| a.draw(ctx, dirty));
}

/// An event raised on the main thread (drag and drop): apply it now.
pub fn post(ev: AppEvent) {
    enter(|a| a.on_event(ev));
}

/// A Shelf item was dragged far enough to leave the island: start the
/// system drag from the press in progress.
pub fn start_pending_drag() {
    let paths = enter(|a| {
        let p = a.pending_drag.take();
        if p.is_some() {
            a.input.down = false;
            a.input.pressed_id = None;
        }
        p
    })
    .flatten();
    if let Some(paths) = paths {
        if !window::begin_drag(&paths) {
            pwarn!("drag out: no press to start from");
        }
    }
}

pub fn on_resign_key() {
    enter(|a| a.on_resign_key());
}

pub fn on_menu(cmd: MenuCmd) {
    enter(|a| a.on_menu(cmd));
}

/// The Settings window's view draws.
pub fn draw_settings(ctx: &cairo::Context) {
    enter(|a| a.draw_settings(ctx));
}

/// Input in the Settings window. True for a press where nothing takes it:
/// the window then moves with the drag.
pub fn settings_input(input: settings_host::Input) -> bool {
    enter(|a| a.settings_input(input)).unwrap_or(false)
}

/// The Settings window's display link ticked.
pub fn settings_step(timestamp: f64, target: f64) {
    enter(|a| a.settings_step(timestamp, target));
}

/// The Settings window closed (its button, ⌘W).
pub fn settings_closed() {
    enter(|a| a.settings_closed());
    settings_host::release();
}

pub fn drain_events() {
    enter(|a| {
        while let Ok(ev) = a.rx.try_recv() {
            a.on_event(ev);
        }
        for m in REC_MISSED.with(|q| std::mem::take(&mut *q.borrow_mut())) {
            a.on_recorder_message(m);
        }
        a.request_frame();
    });
}

/// A message from Oyenza Studio Recorder through the island's message port
/// (`services::recorder::listen`), read while the recorder waits for the
/// reply: true tells it the island shows the recording (or its Record page),
/// so it keeps its own bar and controls hidden; false, that it should show
/// them.
pub fn recorder_message(m: poni_core::recorder::Message) -> bool {
    match enter(|a| a.on_recorder_message(m.clone())) {
        Some(taken) => taken,
        None => {
            REC_MISSED.with(|q| q.borrow_mut().push(m));
            crate::events::queue_drain();
            false
        }
    }
}

// ---------------------------------------------------------------- the app

/// What the last drawn frame asked for.
#[derive(Clone, Copy, Debug, Default)]
struct Drawn {
    repaint: bool,
    anim: bool,
    focus: Option<bool>,
    live: bool,
}

/// What the smoke run measures of the drawing at rest: frames, the time in
/// `draw`, and the part spent on the island's body (for a floating one, its
/// shadow and hairline too).
#[derive(Clone, Copy, Debug, Default)]
struct DrawCost {
    frames: u32,
    draw: f64,
    body: f64,
}

pub struct App {
    gfx: Gfx,
    pub st: AppState,
    island: Island,
    mode: Mode,
    input: Input,
    hits: Vec<Hit>,
    hovering: bool,
    expanded: bool,
    text_focus: bool,
    cursor: CursorKind,
    screen: ScreenInfo,
    /// The island's room (DIPs): the window's size, unless the island was
    /// dragged along the top edge around a notch (`place_window`).
    surface: (f32, f32),
    /// The window's left edge (DIPs from the screen's left edge) and width.
    win: (f32, f32),
    /// The island's centre in the window this frame (where it hangs from):
    /// the notch (or the middle), or the spot it was dragged to.
    cx: f32,
    /// The notch's centre in the window (the middle of the screen without one).
    notch_cx: f32,
    /// The spot along the top edge (`Settings::island_x`, in DIPs from the
    /// screen's left edge) the window was last placed for.
    laid_spot: Option<f32>,
    /// A press on the closed island, which a sideways move turns into a drag.
    grab: Option<Grab>,
    #[allow(dead_code)]
    sink: EventSink,
    rx: Receiver<AppEvent>,
    menubar: Option<MenuBar>,
    pending: Vec<Deferred>,
    /// The Settings window's content and renderer, while it is open.
    settings_ui: Option<SettingsUi>,
    /// Animation time of the last frame (the refresh it was shown on).
    last_frame_t: f64,
    /// The canvas drawn last frame (the next frame redraws it too).
    prev_canvas: Option<Rect>,
    drawn: Drawn,
    /// Content of the previous mode, fading out while the outline morphs.
    outgoing: Option<(Mode, f64, Geom)>,
    /// A page switch in progress: (from page, start time, slide direction).
    page_anim: Option<(PageKind, f64, f32)>,
    /// Where the hover (dwell) timer was last armed; None when it isn't.
    hover_arm: Option<Point>,
    /// The current press started as a double-click (its click is ignored).
    dbl_press: bool,
    wheel_acc: f32,
    wheel_t: f64,
    page_switch_t: f64,
    /// Deadlines (mono seconds) of the app's timers, and the one NSTimer
    /// set for the earliest.
    timers: [Option<f64>; 8],
    ns_timer: Option<(f64, glib::SourceId)>,
    saved_settings: Settings,
    settings_writable: bool,
    store_writable: bool,
    first_run: bool,
    /// The Today page's stats are being sampled (once a second).
    stats_on: bool,
    /// The System page's sampler thread: from the start while its history is
    /// kept (`Settings::system_history_on`: System on, its history kept),
    /// else from the first time the page opens.
    sysmon: Option<services::sysmon::SysMon>,
    /// The System page is open (its readings come each second).
    sysmon_on: bool,
    /// Nobody can see the screen: (the displays sleep, the Mac is locked).
    away: (bool, bool),
    /// The app in front is full screen on the island's screen (`services::fullscreen`).
    front_full_screen: bool,
    /// A full-screen app is in front and Hide is picked: the island is closed
    /// and draws nothing until it's back (`apply_fullscreen`).
    fullscreen_hidden: bool,
    /// Oyenza sign-in's worker: from the start when this Mac is signed in (or
    /// a sign-out still has to reach the server), else from the first sign-in.
    oyenza: Option<services::oyenza::OyenzaService>,
    /// The Oyenza page is on screen: its day list stays live (`services::oyenza`).
    oyenza_watch: bool,
    /// The Today page is on screen: the worker asks for the day (`services::oyenza`).
    today_watch: bool,
    /// The Health page is on screen (it asks for the phone's steps as it opens).
    health_shown: bool,
    /// The IELTS or Add-ons page is on screen (it asks whether the account
    /// has Studio Pro as it opens).
    pro_shown: bool,
    /// Files are being dragged over the island.
    drag_hover: bool,
    /// The right-click menu is open over the open island: the pointer on
    /// the menu is off the island, so the menu holds it open until it closes.
    menu_open: bool,
    /// A Script page reading held the island open at the last tick.
    script_held: bool,
    /// The Script page was on screen at the last tick.
    script_shown: bool,
    /// Shelf items waiting to be dragged out (started by the next drag event).
    pending_drag: Option<Vec<String>>,
    /// Phone drop's web server while the Shelf's phone panel is open, and the
    /// shelf files it offers.
    phone: Option<services::phonedrop::PhoneDrop>,
    phone_offer: Vec<String>,
    /// What Music and Spotify play, and the lyrics worker.
    media: Option<services::media::MediaService>,
    lyrics: Option<services::lyrics::LyricsService>,
    /// The add-ons' downloader: only while an add-on is switched on.
    addons: Option<services::addons::AddonService>,
    /// The Downloader add-on's runner: started at the first download.
    downloader: Option<services::downloader::DownloaderService>,
    /// The IELTS coach's calls, microphone and voice, each only while needed.
    ielts: services::ielts::Kit,
    /// The IELTS coach paused the music playing as its session began.
    ielts_music: bool,
    /// The IELTS page was on screen at the last tick.
    ielts_shown: bool,
    /// The IELTS page held the island open at the last tick.
    ielts_held: bool,
    /// The Notes page's meeting while it is recorded (only then).
    notes_rec: Option<services::notes::Recording>,
    /// The meeting's audio once stopped, kept until its notes are saved (or
    /// it is thrown away), for Try again.
    notes_take: Option<services::notes::Take>,
    /// When the meeting being taken down began (local time, for its notes).
    notes_started: poni_core::datetime::LocalDateTime,
    /// The Stocks page's prices: started the first time the page opens.
    stocks: Option<services::stocks::StocksService>,
    /// The Stocks page was on screen at the last look (`set_stocks_watch`).
    stocks_open: bool,
    /// The AI tab's worker: started the first time the tab opens or its
    /// notices are on (`set_usage_watch`).
    usage: Option<services::usage::UsageService>,
    /// What it was last told.
    usage_watch: services::usage::Watch,
    /// New versions (`crate::updates`); None in the smoke test.
    updater: Option<crate::updates::Updater>,
    /// Prayer times' adzan, while it plays.
    adzan: services::adzan::AdzanPlayer,
    /// Caffeine's reminder before last call: its minute and the day it showed.
    last_call: crate::last_call::Reminder,
    motion: Option<MotionStats>,
    motion_name: &'static str,
    motions_logged: u32,
    frames_drawn: u64,
    smoke: Option<Smoke>,
    /// The smoke run (`--smoke`): stays true while a step runs (`smoke` is
    /// taken out then), so the AI tab's worker never starts in it.
    smoke_run: bool,
    /// The smoke run: drawing cost at rest, a timer set aside while the
    /// music pill is measured, and where the ear step points.
    cost: DrawCost,
    smoke_timer: Option<poni_core::pomodoro::Pomodoro>,
    smoke_point: Option<Point>,
    /// The headphones step: device list changes heard before it, and how
    /// adding and removing its test device went.
    smoke_devices: Option<(u32, Result<(), i32>)>,
    /// The smoke run's full-screen window (a second copy of the app).
    smoke_full_screen: Option<std::process::Child>,
    /// The Oyenza step's POST through the Mac's HTTP client: (arrived and answered, what happened).
    smoke_post: Option<(bool, String)>,
    /// The IELTS coach's voice steps: the line playing and how it went.
    smoke_voice: Option<SmokeVoice>,
    /// Its microphone steps: what `Mic::start` gave, then what `stop` gave
    /// (whether that's right, and what happened).
    smoke_mic: Option<Result<services::mic::Mic, services::mic::MicError>>,
    smoke_mic_stop: Option<(bool, String)>,
    /// Meeting notes' recording step: the recording (or why none), then
    /// what stopping it gave.
    smoke_notes: Option<Result<(services::notes::Recording, bool, bool), poni_core::notes::CaptureIssue>>,
    smoke_notes_stop: Option<(bool, String)>,
    /// The Caffeine steps: the drinks in the log before the one they add.
    smoke_drinks: Option<usize>,
    /// The island floated on the last frame (Pill letting go of the notch).
    was_floating: bool,
    /// The port Oyenza Studio Recorder writes to (`services::recorder`).
    rec_port: Option<services::recorder::Port>,
    /// When the island next asks whether the recorder still runs (mono seconds).
    rec_alive_at: f64,
}

/// A press on the closed island: let go where it was, it opens the island;
/// moved sideways first, it drags the island along the top edge.
#[derive(Clone, Copy, Debug)]
struct Grab {
    /// Where the pointer was pressed, DIPs from the screen's left edge.
    from: f32,
    /// The island's centre then, DIPs from the screen's left edge.
    centre: f32,
    /// The pointer went past `spot::DRAG_SLOP`: a drag, not a click.
    moved: bool,
}

impl App {
    fn new(smoke_dir: Option<PathBuf>) -> App {
        let (raw_settings, s_out): (Settings, _) = load_json(&paths::settings_path());
        if let Some(m) = s_out.message() {
            pwarn!("settings: {m}");
        }
        let settings = raw_settings.clone().sanitized();
        if s_out == LoadOutcome::Missing || (settings != raw_settings && s_out.writable()) {
            if let Err(e) = save_json_atomic(&paths::settings_path(), &settings) {
                pwarn!("saving settings failed: {e}");
            }
        }
        let (store, d_out): (Store, _) = load_json(&paths::store_path());
        if let Some(m) = d_out.message() {
            pwarn!("data: {m}");
        }
        let (tx, rx) = mpsc::channel();
        let sink = EventSink::new(tx);
        let screen = window::pick_screen().unwrap_or(ScreenInfo { x: 0.0, y: 0.0, w: 1440.0, h: 900.0, scale: 2.0, notch: None, cx: 720.0 });
        pinfo!("screen {}x{} pt at {}x, notch {:?}", screen.w, screen.h, screen.scale, screen.notch);
        let gfx = Gfx::new(screen.scale);
        let mut st = AppState::new(settings, store);
        // The Downloader (Studio Pro): the Mac has it too.
        st.downloader_offered = true;
        st.now = clock::mono();
        st.local = clock::local_now();
        st.unix = clock::unix_now();
        st.accent = theme_accent(st.settings.theme);
        let saved_settings = st.settings.clone();
        let smoke = smoke_dir.map(Smoke::new);
        App {
            gfx,
            st,
            island: Island::new(Geom::new(118.0, 30.0, 14.0)),
            mode: Mode::Idle,
            input: Input::default(),
            hits: Vec::new(),
            hovering: false,
            expanded: false,
            text_focus: false,
            cursor: CursorKind::Arrow,
            screen,
            surface: (0.0, 0.0),
            win: (0.0, 0.0),
            cx: 0.0,
            notch_cx: 0.0,
            laid_spot: None,
            grab: None,
            sink,
            rx,
            menubar: None,
            pending: Vec::new(),
            settings_ui: None,
            last_frame_t: 0.0,
            prev_canvas: None,
            drawn: Drawn::default(),
            outgoing: None,
            page_anim: None,
            hover_arm: None,
            dbl_press: false,
            wheel_acc: 0.0,
            wheel_t: 0.0,
            page_switch_t: 0.0,
            timers: [None; 8],
            ns_timer: None,
            saved_settings,
            settings_writable: s_out.writable(),
            store_writable: d_out.writable(),
            first_run: s_out == LoadOutcome::Missing,
            stats_on: false,
            sysmon: None,
            sysmon_on: false,
            away: (false, false),
            front_full_screen: false,
            fullscreen_hidden: false,
            oyenza: None,
            oyenza_watch: false,
            today_watch: false,
            health_shown: false,
            pro_shown: false,
            drag_hover: false,
            menu_open: false,
            script_held: false,
            script_shown: false,
            pending_drag: None,
            phone: None,
            phone_offer: Vec::new(),
            media: None,
            lyrics: None,
            addons: None,
            downloader: None,
            ielts: Default::default(),
            ielts_music: false,
            ielts_shown: false,
            ielts_held: false,
            notes_rec: None,
            notes_take: None,
            notes_started: Default::default(),
            stocks: None,
            stocks_open: false,
            usage: None,
            usage_watch: services::usage::Watch::default(),
            updater: None,
            adzan: Default::default(),
            last_call: Default::default(),
            motion: None,
            motion_name: "morph",
            motions_logged: 0,
            frames_drawn: 0,
            smoke_run: smoke.is_some(),
            smoke,
            cost: DrawCost::default(),
            smoke_timer: None,
            smoke_point: None,
            smoke_devices: None,
            smoke_full_screen: None,
            smoke_post: None,
            smoke_voice: None,
            smoke_mic: None,
            smoke_mic_stop: None,
            smoke_notes: None,
            smoke_notes_stop: None,
            smoke_drinks: None,
            was_floating: false,
            rec_port: None,
            rec_alive_at: 0.0,
        }
    }

    fn start(&mut self) {
        self.layout_surface();
        // Floating from the start: before the first frame the gap is taken at once.
        self.island.set_floating(self.gap_target(&self.mode));
        let g = self.geom_for(&self.mode);
        self.island.snap(g);
        if self.smoke.is_none() {
            self.updater = Some(crate::updates::Updater::start(paths::data_dir().join("update.json"), &mut self.st, crate::updates::unix_now()));
        }
        let line = crate::updates::menu_line(&self.st, self.updater.is_some());
        self.menubar = Some(MenuBar::add(&self.menu_settings(), self.st.pinned, services::login::status(), &self.st.oyenza.link, line));
        self.st.power = services::power::query();
        services::power::watch(self.sink.clone());
        services::audio::start(self.sink.clone());
        self.media = Some(services::media::MediaService::start(self.sink.clone()));
        self.lyrics = match services::lyrics::LyricsService::start(self.sink.clone()) {
            Ok(l) => Some(l),
            Err(e) => {
                pwarn!("lyrics: unavailable ({e})");
                None
            }
        };
        self.sync_addons();
        // A meeting the app closed on, waiting to be written up.
        if self.st.notes_on() && self.smoke.is_none() {
            self.notes_restore();
        }
        self.schedule_update();
        self.fetch_setup();
        // Oyenza Studio Recorder installed: the Record tab can show (one
        // Launch Services question); its port is open either way, for the
        // recorder installed later.
        if self.smoke.is_none() {
            self.st.recorder = services::recorder::installed();
        }
        self.rec_port = services::recorder::listen();
        // (No recorder app on Linux: no port to open, nothing to warn about.)
        // Shelf tiles for what was left on the Shelf.
        for p in self.st.store.shelf.paths() {
            self.st.cmds.push(Command::LoadThumb(p));
        }
        self.schedule_minute_timer();
        services::sysmon::watch_away(self.sink.clone());
        services::fullscreen::watch(self.sink.clone());
        // Signed in to Oyenza (or a sign-out still to tell it): the worker says
        // who, then asks at its pace. Never signed in: nothing starts.
        if paths::oyenza_link_path().exists() || paths::oyenza_revoke_path().exists() {
            self.start_oyenza();
        }
        if self.st.settings.system_history_on() {
            self.start_sysmon();
        }
        if self.first_run && self.smoke.is_none() {
            let place = if self.screen.notch.is_some() { "Point at the notch to open it" } else { "Point at the island to open it" };
            self.st.notify(Icon::CheckCircle, self.st.accent, "Oyenza Studio is on", place, 6.0, None);
        }
        if self.smoke.is_none() {
            if let Some(dir) = services::trash_app_from_before_rename() {
                self.st.notify(Icon::Trash, self.st.accent, "Oyen Poni is now Oyenza Studio", format!("The old copy in {dir} is in the Trash"), 8.0, None);
            }
        }
        if self.smoke.is_some() {
            self.set_timer(Timer::Smoke, 600);
        }
        self.pending.push(Deferred::Show);
        self.request_frame();
    }

    /// Save and leave (Quit, or the smoke test finishing).
    fn quit(&mut self, code: i32) {
        self.save_now();
        self.save_settings();
        // Downloads under way end with the app (std::process::exit runs no
        // destructors): yt-dlp's groups get their SIGTERM now.
        self.downloader = None;
        pinfo!("Oyenza Studio exiting with code {code}");
        std::process::exit(code);
    }

    pub fn request_frame(&mut self) {
        // Hidden for a full-screen app: nothing to draw, but what a frame
        // ticks (a timer's end, a notice's time, commands) still runs, from
        // the wake timer (`hidden_tick`).
        if self.fullscreen_hidden {
            self.set_timer(Timer::Wake, 1);
            return;
        }
        window::set_frames(true);
    }

    /// What a frame does besides drawing, while a full-screen app hides the island.
    fn hidden_tick(&mut self) {
        self.refresh_time();
        self.tick();
        self.run_commands();
        if self.settings_ui.as_ref().is_some_and(|s| s.view.dirty) {
            settings_host::redraw();
        }
        if !self.st.cmds.is_empty() {
            self.set_timer(Timer::Wake, 1);
        }
        self.schedule_wake();
    }

    // ------------------------------------------------------------ timers

    fn set_timer(&mut self, t: Timer, ms: u32) {
        self.timers[t as usize] = Some(clock::mono() + ms as f64 / 1000.0);
        self.sync_timer();
    }

    fn kill_timer(&mut self, t: Timer) {
        self.timers[t as usize] = None;
    }

    /// Keep one GLib timeout armed for the earliest deadline.
    fn sync_timer(&mut self) {
        let Some(next) = self.timers.iter().flatten().copied().reduce(f64::min) else { return };
        if let Some((at, _)) = &self.ns_timer {
            if (*at - next).abs() < 0.0005 {
                return;
            }
        }
        if let Some((_, old)) = self.ns_timer.take() {
            old.remove();
        }
        let delay = std::time::Duration::from_secs_f64((next - clock::mono()).max(0.001));
        let id = glib::timeout_add_local_once(delay, || {
            enter(|a| a.on_timers());
        });
        self.ns_timer = Some((next, id));
    }

    fn on_timers(&mut self) {
        // The one-shot has run: its source is gone (not to be removed again).
        if let Some((_, id)) = self.ns_timer.take() {
            std::mem::forget(id);
        }
        let now = clock::mono();
        for t in TIMERS {
            if self.timers[t as usize].is_some_and(|at| at <= now + 0.001) {
                self.timers[t as usize] = None;
                self.on_timer(t);
            }
        }
        self.sync_timer();
        if self.fullscreen_hidden {
            self.hidden_tick();
        } else {
            self.request_frame();
        }
    }

    fn on_timer(&mut self, t: Timer) {
        match t {
            Timer::Hover => {
                if !self.hovering || self.expanded {
                    self.hover_arm = None;
                } else if self.mode == Mode::Notice && self.st.notice.as_ref().is_some_and(|n| n.inline.is_some()) {
                    // A notice with an inline pill stays put under a resting
                    // pointer so the pill can be clicked.
                } else if self.input.mouse.and_then(|p| self.hit_at(p)).is_some_and(|h| h.id == wid(activities::PRAYER_OK_ID)) {
                    // So does the prayer countdown under a pointer resting on
                    // its OK (resting on the rest of it still opens).
                } else if self.input.mouse.and_then(|p| self.hit_at(p)).is_some_and(|h| h.id == wid(pill::diorama::BALL_ID)) {
                    // And Diorama's resting pill under a pointer resting on its
                    // glass ball, which is there to be slid.
                } else {
                    self.expand();
                }
            }
            Timer::Collapse => {
                if !self.hovering && !self.st.pinned && !self.text_focus && !self.drag_hover && !self.menu_open && self.input.pressed_id.is_none() && !self.phone_holds() {
                    self.collapse();
                }
            }
            Timer::Wake => {}
            Timer::Save => self.save_now(),
            Timer::Minute => {
                self.schedule_minute_timer();
                self.close_idle_phone();
                // A prayer's time comes on a whole minute, frames or not
                // (the displays may sleep).
                self.refresh_time();
                self.prayer_tick();
            }
            Timer::Smoke => self.smoke_step(),
            Timer::Update => self.update_due(),
            Timer::Stats => {
                if self.stats_on {
                    self.st.stats = services::sysstats::sample();
                    self.set_timer(Timer::Stats, 1000);
                }
            }
        }
    }

    fn schedule_minute_timer(&mut self) {
        let t = clock::local_now();
        let ms = (60 - t.second as u32).max(1) * 1000 + 20;
        self.set_timer(Timer::Minute, ms);
    }

    /// Wake up for the next visible change (HUD expiry, countdown second, …).
    fn schedule_wake(&mut self) {
        let now = self.st.now;
        let hidden = self.fullscreen_hidden;
        let mut next: Option<f64> = None;
        let mut consider = |t: f64| {
            if t > now {
                next = Some(next.map_or(t, |n: f64| n.min(t)));
            }
        };
        if let Some(h) = &self.st.hud {
            consider(h.until);
        }
        if let Some(n) = &self.st.notice {
            consider(n.until);
        }
        // While a full-screen app hides the island only the phase end matters.
        if let Some(b) = self.st.pomodoro.next_second_boundary(now).filter(|_| !hidden) {
            consider(now + b + 0.005);
        }
        // A recording's time, on the closed island and its page: a frame for
        // each new second while it records (none while paused), resting while
        // the island is hidden or nobody can see the screen.
        let watched_rec = !hidden && !self.away.0 && !self.away.1 && self.st.record_on();
        if let Some(b) = self.st.rec_next_second().filter(|_| watched_rec) {
            consider(now + b + 0.005);
        }
        if let poni_core::pomodoro::RunState::Running { ends_at } = self.st.pomodoro.run {
            consider(ends_at + 0.005);
        }
        if let Some(t) = activities::next_wake(&self.mode, &self.st) {
            consider(t);
        }
        // Caffeine's reminder comes on its minute, the island asleep or not
        // (one wake a day at most).
        if let Some(t) = self.last_call.wake(&self.st) {
            consider(t);
        }
        if let Mode::Expanded(p) = self.mode {
            // A page's own changes rest while nobody can see the screen (the
            // Prayer page's countdown ticks every second).
            let away = self.away.0 || self.away.1;
            if let Some(t) = pages::next_wake(p, &self.st).filter(|_| !away) {
                consider(t + 0.005);
            }
        }
        if let Some(t) = next {
            let ms = (((t - now) * 1000.0).ceil() as u32).clamp(10, 3_600_000);
            self.set_timer(Timer::Wake, ms);
        }
    }

    // ------------------------------------------------------------ settings and data

    fn save_settings(&mut self) {
        if self.st.settings == self.saved_settings {
            return;
        }
        if !self.settings_writable {
            pwarn!("settings.json couldn't be read at start; not overwriting it");
            return;
        }
        match save_json_atomic(&paths::settings_path(), &self.st.settings) {
            Ok(()) => self.saved_settings = self.st.settings.clone(),
            Err(e) => pwarn!("saving settings failed: {e}"),
        }
    }

    fn save_now(&mut self) {
        if !self.store_writable {
            pwarn!("data.json couldn't be read at start; not overwriting it");
            return;
        }
        if let Err(e) = save_json_atomic(&paths::store_path(), &self.st.store) {
            pwarn!("saving data failed: {e}");
        }
    }

    /// Apply side effects of a settings change (from the menu, a reload or a page).
    fn settings_changed(&mut self, before: &Settings) {
        // The Settings window shows the change.
        if let Some(s) = self.settings_ui.as_mut() {
            s.view.dirty = true;
        }
        if before.theme != self.st.settings.theme {
            self.st.accent = theme_accent(self.st.settings.theme);
            // The menu ticks the theme and lists its idle looks (the status
            // bar is Pill's alone, not Diorama's). Around a notch only Pill's
            // island moves along the top edge (Move island to the centre).
            self.refresh_menu();
        }
        // The Pill theme's window keeps room for the gap above the island.
        if pill::on(before.theme) != pill::on(self.st.settings.theme) {
            self.layout_surface();
        }
        // Hide or Stay on top of full-screen apps (Settings or the menu bar).
        if before.hide_in_fullscreen != self.st.settings.hide_in_fullscreen {
            self.apply_fullscreen();
            self.refresh_menu();
        }
        if !before.lyrics && self.st.settings.lyrics {
            if let Some(m) = self.st.media.clone() {
                let stale = self.st.lyrics.track_key != m.track_key || self.st.lyrics.status == LyricsStatus::Idle;
                if stale && !m.title.is_empty() {
                    if let Some(l) = self.lyrics.as_ref() {
                        self.st.lyrics = LyricsState { track_key: m.track_key.clone(), status: LyricsStatus::Loading, ..Default::default() };
                        l.request(&m);
                    }
                }
            }
        }
        self.st.pomodoro.cfg = self.st.settings.pomodoro.clone();
        if before.expanded_width != self.st.settings.expanded_width {
            self.layout_surface();
        }
        // System's readings at rest: its history switch, while System is on.
        let history = self.st.settings.system_history_on();
        if before.system_history_on() != history {
            match &self.sysmon {
                Some(s) => s.background(history),
                None if history => self.start_sysmon(),
                None => {}
            }
            // Off while the page is closed: the kept minute goes, so the next opening starts fresh.
            if !history && !self.sysmon_on {
                self.st.system.clear();
            }
        }
        // Prayer times: off stops it at once; a new place, or following the location again.
        if before.addon_on(PRAYER_TIMES.id) && !self.st.settings.addon_on(PRAYER_TIMES.id) {
            self.prayer_off();
        }
        if before.prayer.place != self.st.settings.prayer.place {
            self.resolve_prayer_place();
        }
        if !before.prayer.follow_location && self.st.settings.prayer.follow_location && self.st.prayer_on() {
            self.locate();
        }
        // The Downloader: off stops its downloads before its tools are deleted.
        if before.addon_on(DOWNLOADER.id) && !self.st.settings.addon_on(DOWNLOADER.id) {
            self.downloads_off();
        }
        // IELTS off: a session ends, the microphone and voice stop, the files go.
        let ielts_id = poni_core::addons::IELTS.id;
        if before.addon_on(ielts_id) && !self.st.settings.addon_on(ielts_id) {
            self.ielts_off();
        }
        // Meeting notes off: a recording stops and its audio goes.
        let notes_id = poni_core::addons::MEETING_NOTES.id;
        if before.addon_on(notes_id) && !self.st.settings.addon_on(notes_id) {
            self.notes_off();
        }
        // An add-on switched on downloads its files; off deletes them.
        let mut addons_changed = false;
        for a in pages::addons::OFFERED {
            let on = self.st.settings.addon_on(a.id);
            if before.addon_on(a.id) != on {
                pinfo!("add-ons: {} switched {}", a.id, if on { "on" } else { "off" });
                self.st.addons.insert(a.id, if !on { AddonStatus::Off } else if a.downloads() { AddonStatus::Checking } else { AddonStatus::Ready });
                addons_changed |= a.downloads();
            }
        }
        if addons_changed {
            self.sync_addons();
        }
        // Health on or off: the Oyenza worker asks for the steps only while
        // it's on, and off forgets the ones it had.
        if before.addon_on(HEALTH.id) != self.st.settings.addon_on(HEALTH.id) {
            if !self.st.settings.addon_on(HEALTH.id) {
                self.st.health = None;
            }
            self.tell_oyenza_activity();
        }
        // The AI tab's heads-up notices: its worker reads every few minutes only while they're on.
        if before.usage.notices != self.st.settings.usage.notices {
            self.set_usage_watch();
        }
    }

    /// Hand the add-on switches to the downloader, starting it when one is
    /// on. It checks the files of the ones on (downloading what's missing),
    /// deletes those of one switched off, and sleeps in between; with none
    /// on, it isn't started (see `AppEvent::Addon` for its end). A Studio Pro
    /// add-on's files (the Downloader's tools) wait for Pro (`pro_changed`).
    fn sync_addons(&mut self) {
        let on: Vec<&'static str> = pages::addons::OFFERED.iter().filter(|a| a.downloads() && self.st.settings.addon_on(a.id)).map(|a| a.id).collect();
        let pro = self.st.studio_pro() == Some(true);
        match &self.addons {
            Some(svc) => {
                for a in pages::addons::OFFERED {
                    svc.set(a.id, on.contains(&a.id));
                }
                svc.set_pro(pro);
            }
            None if !on.is_empty() => match services::addons::AddonService::start(self.sink.clone(), on) {
                Ok(svc) => {
                    svc.set_pro(pro);
                    self.addons = Some(svc);
                }
                Err(e) => pwarn!("add-ons: unavailable ({e})"),
            },
            None => {}
        }
    }

    // ------------------------------------------------------------ the Settings window

    /// Advanced settings (the Settings page's last row, the menu's
    /// Advanced settings…): the island closes and the window opens, so the
    /// open island never sits over it.
    fn show_settings(&mut self) {
        self.collapse();
        self.open_settings(None);
    }

    /// Open the Settings window on `section` (General when it opens), or
    /// bring it forward, on that section when one is given.
    fn open_settings(&mut self, section: Option<Section>) {
        match self.settings_ui.as_mut() {
            Some(s) => {
                if let Some(sec) = section {
                    s.view.show_section(sec);
                    settings_host::redraw();
                }
            }
            None => {
                let scale = settings_host::create();
                self.settings_ui = Some(SettingsUi { view: settings_window::View::new(section.unwrap_or(Section::General)), gfx: Gfx::new(scale), draw_ms: 0.0, draw_max_ms: 0.0, frame_t: None });
                // Start at login's switch reads it.
                self.st.ui.autostart = Some(services::login::status() == Login::On);
                pinfo!("settings window: open");
            }
        }
        // Add-ons lists IELTS and Meeting notes by the account's Pro, as its tab does.
        if self.settings_ui.as_ref().is_some_and(|s| s.view.section == Section::Addons) {
            self.oyenza(OyenzaCmd::CheckPro);
        }
        self.pending.push(Deferred::ShowSettings);
    }

    /// Draw the Settings window (its view's drawRect), light or dark as the
    /// window shows. The commands its clicks pushed run with the next frame.
    fn draw_settings(&mut self, ctx: &cairo::Context) {
        let Some(ui) = self.settings_ui.as_mut() else { return };
        let light = settings_host::is_light();
        ui.gfx.set_scale(settings_host::scale());
        ui.gfx.set_look(poni_core::look::glass(light));
        self.st.now = self.st.now.max(ui.frame_t.take().unwrap_or_else(clock::mono));
        let now = self.st.now;
        let frame = settings_window::Frame {
            card: Rect::new(0.0, 0.0, settings_host::WIDTH as f32, settings_host::HEIGHT as f32),
            own_chrome: false,
            top: settings_host::TITLEBAR,
            still: settings_host::reduce_motion() || !settings_host::has_frames(),
        };
        let before = ui.view.section;
        let started = std::time::Instant::now();
        let out = {
            let mut canvas = ui.gfx.canvas(ctx);
            ui.view.draw(&mut canvas, &mut self.st, now, frame, light)
        };
        ui.draw_ms = started.elapsed().as_secs_f32() * 1000.0;
        ui.draw_max_ms = ui.draw_max_ms.max(ui.draw_ms);
        let after = ui.view.section;
        // A switch sliding, a highlight gliding: frames at the screen's rate until it arrives.
        if out.moving {
            settings_host::set_frames(true);
        }
        if out.close {
            self.pending.push(Deferred::CloseSettings);
        }
        if out.again {
            settings_host::redraw();
        }
        if after != before && after == Section::Addons {
            self.oyenza(OyenzaCmd::CheckPro);
        }
        if !self.st.cmds.is_empty() {
            self.request_frame();
        }
    }

    /// The display link's tick: draw the next frame while something glides,
    /// and stop the frames once it has arrived.
    fn settings_step(&mut self, timestamp: f64, target: f64) {
        match self.settings_ui.as_mut().filter(|s| s.view.moving) {
            Some(s) => {
                // Stamp the frame with the refresh it will be shown on, as the
                // island's are, so every step is a whole refresh.
                let period = (target - timestamp).clamp(1.0 / 240.0, 1.0 / 24.0);
                s.frame_t = Some(clock::mono() + period);
                match s.view.next_clip() {
                    // Only what moves: a switch's knob, a highlight's way.
                    Some(r) => settings_host::redraw_in(r),
                    None => settings_host::redraw(),
                }
            }
            None => settings_host::set_frames(false),
        }
    }

    /// Input in the Settings window. True for a press on an empty part:
    /// the window moves with the drag.
    fn settings_input(&mut self, input: settings_host::Input) -> bool {
        let Some(ui) = self.settings_ui.as_mut() else { return false };
        let v = &mut ui.view;
        let redraw = match input {
            settings_host::Input::Move { x, y } => v.hover(Point::new(x, y)),
            settings_host::Input::Leave => {
                v.leave();
                true
            }
            settings_host::Input::Down { x, y } => {
                let p = Point::new(x, y);
                if v.hit_at(p).is_none() {
                    return true;
                }
                v.press(p);
                true
            }
            settings_host::Input::Up { x, y } => {
                v.release(Point::new(x, y));
                true
            }
            settings_host::Input::Wheel { x, y, notches } => {
                v.wheel(Point::new(x, y), notches);
                true
            }
            settings_host::Input::Scroll { x, y, points } => {
                v.scroll_by(Point::new(x, y), points);
                true
            }
        };
        if redraw {
            settings_host::redraw();
        }
        false
    }

    /// The Settings window closed: its content and renderer go.
    fn settings_closed(&mut self) {
        if self.settings_ui.take().is_some() {
            pinfo!("settings window: closed");
        }
    }

    fn on_menu(&mut self, cmd: MenuCmd) {
        let before = self.st.settings.clone();
        let s = &mut self.st.settings;
        match cmd {
            MenuCmd::ShowSettings => self.show_settings(),
            MenuCmd::TogglePinned => {
                self.st.pinned = !self.st.pinned;
                if !self.st.pinned {
                    self.maybe_schedule_collapse();
                }
            }
            MenuCmd::CentreIsland => s.island_x = None,
            MenuCmd::SetTheme(t) => s.theme = t,
            MenuCmd::SetIdleStyle(style) => s.idle_style = style,
            MenuCmd::ToggleSounds => s.sounds = !s.sounds,
            MenuCmd::SetHideFullscreen(hide) => s.hide_in_fullscreen = hide,
            MenuCmd::ToggleLyrics => s.lyrics = !s.lyrics,
            MenuCmd::TogglePronunciation => s.lyrics_pronunciation = !s.lyrics_pronunciation,
            MenuCmd::AppleMusicToken => self.use_apple_music_token(),
            MenuCmd::AppleMusicHelp => services::open(APPLE_MUSIC_HELP_URL),
            MenuCmd::AppleMusicForget => self.forget_apple_music_token(),
            MenuCmd::OyenzaSignIn => self.oyenza(OyenzaCmd::SignIn),
            MenuCmd::OyenzaCancel => self.oyenza(OyenzaCmd::Cancel),
            MenuCmd::OyenzaDisconnect => self.oyenza(OyenzaCmd::Disconnect),
            MenuCmd::OyenzaOpen => services::open(oyenza::WEB),
            MenuCmd::ToggleOyenzaAmounts => s.oyenza_show_amounts = !s.oyenza_show_amounts,
            MenuCmd::ToggleLogin => self.toggle_login(),
            MenuCmd::OpenSettings => {
                if !paths::settings_path().exists() {
                    let _ = save_json_atomic(&paths::settings_path(), &self.st.settings);
                }
                services::open(&paths::settings_path().to_string_lossy());
            }
            MenuCmd::ReloadSettings => {
                // Never reset on a typo: keep the current settings and say what's wrong.
                let path = paths::settings_path();
                match std::fs::read_to_string(&path).map_err(|e| e.to_string()).and_then(|t| parse_json::<Settings>(&t)) {
                    Ok(s2) => {
                        let s2 = s2.sanitized();
                        self.st.settings = s2.clone();
                        self.saved_settings = s2;
                        self.settings_writable = true;
                        self.layout_surface();
                    }
                    Err(e) => {
                        pwarn!("settings.json not reloaded: {e}");
                        self.st.notify(Icon::Sliders, palette::ORANGE, "Settings not reloaded", "settings.json has an error; see poni.log", 5.0, None);
                    }
                }
            }
            MenuCmd::OpenDataFolder => services::open(&paths::data_dir().to_string_lossy()),
            MenuCmd::About => services::open(&crate::version::notes_url()),
            // "Update to x…": the island opens on the Update sheet.
            MenuCmd::Update => {
                self.st.open_update();
                self.expand();
            }
            MenuCmd::CheckForUpdates => self.check_for_updates(),
            MenuCmd::RecordScreen => services::recorder::record_screen(),
            MenuCmd::Quit => {
                self.quit(0);
                return;
            }
        }
        self.settings_changed(&before);
        self.save_settings();
        self.refresh_menu();
        self.request_frame();
    }

    fn refresh_menu(&mut self) {
        let login = services::login::status();
        let line = crate::updates::menu_line(&self.st, self.updater.is_some());
        let s = self.menu_settings();
        if let Some(m) = self.menubar.as_mut() {
            m.refresh(&s, self.st.pinned, login, &self.st.oyenza.link, line);
        }
    }

    /// The settings as the menu shows them: a spot along the top edge only
    /// where the island moves (Move island to the centre).
    fn menu_settings(&self) -> Settings {
        let mut s = self.st.settings.clone();
        if !self.movable() {
            s.island_x = None;
        }
        s
    }

    /// Start at login on or off. macOS may ask the person to allow it in
    /// System Settings > General > Login Items first.
    fn toggle_login(&mut self) {
        let result = match services::login::status() {
            Login::On => services::login::set_enabled(false),
            Login::NeedsApproval => {
                services::login::open_settings();
                Ok(())
            }
            _ => services::login::set_enabled(true),
        };
        match result {
            Err(e) => {
                pwarn!("start at login: {e}");
                self.st.notify(Icon::Sliders, palette::ORANGE, "Couldn't start at login", e, 6.0, None);
            }
            Ok(()) => {
                let now = services::login::status();
                pinfo!("start at login: {now:?}");
                if now == Login::NeedsApproval {
                    services::login::open_settings();
                    self.st.notify(Icon::Sliders, palette::ORANGE, "Allow Oyenza Studio to start at login", "Turn it on in Login Items", 8.0, None);
                }
            }
        }
    }

    /// Save the Apple Music token copied from the browser, and take it off
    /// the clipboard.
    fn use_apple_music_token(&mut self) {
        let text = services::clipboard::read_text().unwrap_or_default();
        let Some(token) = poni_core::applemusic::clean_user_token(&text) else {
            self.st.notify(Icon::Lyrics, palette::ORANGE, "No Apple Music token copied", "Copy media-user-token first", 6.0, None);
            return;
        };
        if let Err(e) = services::secret::save(&paths::apple_music_token_path(), &token) {
            pwarn!("apple music: cannot save the token ({e})");
            self.st.notify(Icon::Lyrics, palette::ORANGE, "Couldn't save the token", "Details in poni.log", 5.0, None);
            return;
        }
        pinfo!("apple music: token saved");
        services::clipboard::set_text("");
        if let Some(l) = self.lyrics.as_ref() {
            l.apple_token_changed();
        }
        self.refetch_lyrics();
        self.st.notify(Icon::Lyrics, palette::BLUE, "Checking the Apple Music token", "One moment", 4.0, None);
    }

    fn forget_apple_music_token(&mut self) {
        if let Err(e) = services::secret::delete(&paths::apple_music_token_path()) {
            pwarn!("apple music: cannot remove the token ({e})");
            self.st.notify(Icon::Lyrics, palette::ORANGE, "Couldn't remove the token", "Details in poni.log", 5.0, None);
            return;
        }
        pinfo!("apple music: token removed");
        if let Some(l) = self.lyrics.as_ref() {
            l.apple_token_changed();
        }
        self.refetch_lyrics();
        self.st.notify(Icon::Lyrics, palette::BLUE, "Apple Music lyrics off", "Lyrics from LRCLIB only", 4.0, None);
    }

    fn on_apple_music(&mut self, status: AppleMusicStatus) {
        let (color, title, subtitle) = match status {
            AppleMusicStatus::Accepted => (palette::GREEN, "Apple Music lyrics on", "LRCLIB fills in the rest"),
            AppleMusicStatus::Rejected => (palette::ORANGE, "Apple Music token not accepted", "Copy a fresh one from music.apple.com"),
            AppleMusicStatus::Unreachable => (palette::ORANGE, "Can't reach Apple Music", "Token saved; trying again later"),
            AppleMusicStatus::NoAccess => (palette::ORANGE, "No lyrics from Apple Music", "They need an Apple Music subscription"),
        };
        self.st.notify(Icon::Lyrics, color, title, subtitle, 6.0, None);
    }

    /// Look up the current track's lyrics again (the sources changed).
    fn refetch_lyrics(&mut self) {
        if !self.st.settings.lyrics {
            return;
        }
        let Some(m) = self.st.media.clone().filter(|m| !m.title.is_empty()) else { return };
        if let Some(l) = self.lyrics.as_ref() {
            self.st.lyrics = LyricsState { track_key: m.track_key.clone(), status: LyricsStatus::Loading, ..Default::default() };
            l.request(&m);
        }
    }

    fn set_stats(&mut self, on: bool) {
        if on == self.stats_on {
            return;
        }
        self.stats_on = on;
        if on {
            self.st.stats = services::sysstats::sample();
            self.set_timer(Timer::Stats, 1000);
        } else {
            self.kill_timer(Timer::Stats);
        }
    }

    /// The System page opened or closed. Open, its readings arrive each
    /// second; with the history kept the minute behind them arrives at once,
    /// else each opening starts a fresh minute.
    fn set_sysmon(&mut self, on: bool) {
        if on == self.sysmon_on {
            return;
        }
        self.sysmon_on = on;
        if on && self.sysmon.is_none() {
            self.start_sysmon();
        }
        if let Some(s) = &self.sysmon {
            s.open(on);
        }
        if !on && !self.st.settings.system_history_on() {
            self.st.system.clear();
        }
    }

    fn start_sysmon(&mut self) {
        match services::sysmon::SysMon::start(self.sink.clone(), self.st.settings.system_history_on()) {
            Ok(s) => {
                if self.away.0 || self.away.1 {
                    s.away(true);
                }
                self.sysmon = Some(s);
            }
            Err(e) => pwarn!("sysmon: couldn't start ({e})"),
        }
    }

    // ------------------------------------------------------------ new versions

    /// Arm the update file's timer for the next read, or stop it while a
    /// read runs.
    fn schedule_update(&mut self) {
        match self.updater.as_ref().and_then(|u| u.due_in(crate::updates::unix_now())) {
            Some(s) => self.set_timer(Timer::Update, s.saturating_mul(1000).clamp(1000, u32::MAX as u64) as u32),
            None => self.kill_timer(Timer::Update),
        }
    }

    /// The timer fired, or someone came back: read the update file if a read
    /// is due and someone is at the Mac, not in Low Power Mode. Otherwise it
    /// waits; waking, unlocking and power changes call this again.
    fn update_due(&mut self) {
        let now = crate::updates::unix_now();
        let away = self.away.0 || self.away.1 || self.st.power.saver;
        match self.updater.as_ref().and_then(|u| u.due_in(now)) {
            Some(0) if away => {}
            Some(0) => self.read_update_file(now),
            _ => self.schedule_update(),
        }
    }

    /// Check for updates… (the menu): read the update file now, even in Low
    /// Power Mode (someone asked); the answer goes on the island.
    fn check_for_updates(&mut self) {
        let now = crate::updates::unix_now();
        if self.updater.as_mut().is_some_and(|u| u.ask(now)) {
            self.read_update_file(now);
        }
        self.request_frame();
    }

    /// The add-on downloader's thread, started here when no add-on is on:
    /// the update file is read and the DMG downloads on it.
    fn start_addon_thread(&mut self) {
        if self.addons.is_none() {
            match services::addons::AddonService::start(self.sink.clone(), Vec::new()) {
                Ok(svc) => self.addons = Some(svc),
                Err(e) => pwarn!("add-ons: unavailable ({e})"),
            }
        }
    }

    /// Read the update file on the add-on downloader's thread; the answer
    /// comes back as `UpdateEvent::Checked`.
    fn read_update_file(&mut self, now: u64) {
        self.start_addon_thread();
        let started = self.addons.as_ref().map(|a| a.run(services::update::check_job(self.sink.clone()))).is_some();
        if let Some(u) = self.updater.as_mut() {
            u.begin();
            if !started {
                u.checked(&mut self.st, Err("the add-on thread isn't running".into()), now);
                self.schedule_update();
            }
        }
    }

    /// The offered version's DMG, once per release, on the add-on thread,
    /// which then takes its app out (after a look at the file, and at start
    /// for one already offered). Only where this copy can replace itself.
    fn fetch_setup(&mut self) {
        let Some((d, path)) = self.updater.as_mut().and_then(|u| u.want_setup(&mut self.st)) else { return };
        self.start_addon_thread();
        let job = services::update::download_job(self.sink.clone(), d, path);
        if self.addons.as_ref().map(|a| a.run(job)).is_none() && self.updater.as_mut().is_some_and(|u| u.fetched(&mut self.st, Err("the add-on thread isn't running".into()))) {
            self.expand();
        }
    }

    /// Install now (the Update sheet): put the new app in this copy's place,
    /// quit (saving, as on any quit) and let it open. Where that can't be
    /// done, the DMG: the one downloaded here if it is in (opened, to drag by
    /// hand), else the one on the release page.
    fn update_now(&mut self) {
        let ready = self.updater.as_ref().and_then(|u| u.ready_setup(&self.st));
        if let Some((app, d)) = ready {
            match services::update::install(&app, d.version().unwrap_or_default()) {
                Ok(()) => {
                    pinfo!("updates: installing {}", d.file_name());
                    self.quit(0);
                    return;
                }
                Err(e) => pwarn!("updates: couldn't install in place ({e}); opening the DMG"),
            }
            if let Some(dmg) = self.updater.as_ref().and_then(|u| u.downloaded(&self.st)) {
                services::open(&dmg.to_string_lossy());
                self.collapse();
                self.st.notify(Icon::Download, self.st.accent, "Install it by hand this time", "Drag Oyenza Studio to Applications in the window that opened", 10.0, None);
                return;
            }
        }
        if let Some(url) = self.updater.as_ref().and_then(|u| u.download_page(&self.st)) {
            pinfo!("updates: opening {url}");
            services::open(&url);
        }
    }

    /// The displays slept or woke, or the Mac locked or unlocked. While nobody
    /// can see the screen the System readings rest, and the minute they kept
    /// goes, so a minute from before never shows as the last one.
    fn set_away(&mut self, asleep: Option<bool>, locked: Option<bool>) {
        let was = self.away.0 || self.away.1;
        self.away = (asleep.unwrap_or(self.away.0), locked.unwrap_or(self.away.1));
        let now = self.away.0 || self.away.1;
        if now == was {
            return;
        }
        if let Some(s) = &self.sysmon {
            s.away(now);
        }
        if now {
            self.st.system.clear();
        } else {
            // Back: a read of the update file that came due meanwhile.
            self.update_due();
        }
        self.tell_oyenza_activity();
        self.set_stocks_watch();
        self.set_usage_watch();
        self.apply_fullscreen();
    }

    /// A full-screen app is in front on the island's screen and Hide is
    /// picked: as on Windows, the island leaves the screen and closes, the
    /// prayer sound stays quiet and nothing is drawn until it's back.
    fn apply_fullscreen(&mut self) {
        let away = self.away.0 || self.away.1;
        let hide = self.front_full_screen && !away && self.st.settings.hide_in_fullscreen;
        // Money and bill notices held back wait for the full-screen app to leave.
        if !hide && !self.front_full_screen && self.st.oyenza.held.is_some() {
            self.show_held_notice(clock::mono());
            self.request_frame();
        }
        if hide == self.fullscreen_hidden {
            return;
        }
        pinfo!("fullscreen app {}: island {}", if hide { "in front" } else { "gone" }, if hide { "hidden" } else { "shown" });
        if hide {
            self.collapse();
            self.leave();
            // At rest at once, so the island isn't still closing when it's back.
            self.mode = self.target_mode();
            self.outgoing = None;
            self.page_anim = None;
            self.island.set_floating(self.gap_target(&self.mode));
            let g = self.geom_for(&self.mode);
            self.island.snap(g);
            window::set_frames(false);
        }
        window::set_shown(!hide);
        self.fullscreen_hidden = hide;
        self.request_frame();
    }

    pub fn on_event(&mut self, ev: AppEvent) {
        let now = clock::mono();
        self.st.now = now;
        let media_before = matches!(ev, AppEvent::Media(_) | AppEvent::MediaTimeline { .. }).then(|| self.media_snapshot());
        // What the Settings window shows that a service reports.
        let shown = matches!(ev, AppEvent::Update(_) | AppEvent::Oyenza(_) | AppEvent::Addon { .. } | AppEvent::Usage(_) | AppEvent::Located(_));
        if let Some(s) = self.settings_ui.as_mut().filter(|_| shown) {
            s.view.dirty = true;
        }
        // A download's bytes coming in while nobody can see the island (locked,
        // displays asleep) wait for the next frame something else asks for:
        // the pill catches up then, as nothing else of it moves on its own.
        let unseen = matches!(ev, AppEvent::Download { line: poni_core::ytdlp::Line::Progress { .. }, .. }) && (self.away.0 || self.away.1);
        match ev {
            AppEvent::Media(session) => {
                let prev_key = self.st.media.as_ref().map(|m| m.track_key.clone());
                match session {
                    Some(mut s) => {
                        // Keep already-decoded art if the track didn't change.
                        if s.art.is_none() {
                            if let Some(prev) = &self.st.media {
                                if prev.track_key == s.track_key {
                                    s.art = prev.art.clone();
                                    s.art_color = prev.art_color;
                                }
                            }
                        }
                        let changed = prev_key.as_deref() != Some(s.track_key.as_str());
                        if changed {
                            self.st.lyrics = LyricsState { track_key: s.track_key.clone(), status: LyricsStatus::Idle, ..Default::default() };
                            if self.st.settings.lyrics && !s.title.is_empty() {
                                if let Some(l) = self.lyrics.as_ref() {
                                    self.st.lyrics.status = LyricsStatus::Loading;
                                    l.request(&s);
                                }
                            }
                        }
                        self.st.media = Some(s);
                    }
                    None => {
                        self.st.media = None;
                        self.st.lyrics = LyricsState::default();
                    }
                }
            }
            AppEvent::MediaTimeline { track_key, timeline } => {
                if let Some(m) = self.st.media.as_mut() {
                    if m.track_key == track_key {
                        m.timeline = timeline;
                    }
                }
            }
            AppEvent::MediaArt { track_key, art } => {
                if let Some(m) = self.st.media.as_mut() {
                    if m.track_key == track_key {
                        m.art_color = art.as_ref().map(|a| a.accent_color());
                        m.art = art;
                    }
                }
            }
            AppEvent::Lyrics { track_key, result } => {
                if self.st.lyrics.track_key == track_key {
                    match result {
                        LyricsResult::Found { lyrics, source, ruby, wants_ja_readings } => {
                            self.st.lyrics.status = LyricsStatus::Found;
                            self.st.lyrics.lyrics = Some(lyrics);
                            self.st.lyrics.source = source;
                            self.st.lyrics.ruby = ruby;
                            self.st.lyrics.wants_ja_readings = wants_ja_readings;
                            // The first Japanese song whose kanji went unread
                            // switches Japanese readings on, as on Windows
                            // (app.rs): switched off by hand, they stay off.
                            if poni_core::addons::ja_switches_on(&self.st.settings, wants_ja_readings) {
                                pinfo!("lyrics: a Japanese song's kanji went unread; switching Japanese readings on");
                                self.st.settings.set_addon(JAPANESE_READINGS.id, true);
                                self.st.cmds.push(Command::SaveSettings);
                            }
                        }
                        LyricsResult::Instrumental => self.st.lyrics.status = LyricsStatus::Instrumental,
                        LyricsResult::NotFound => self.st.lyrics.status = LyricsStatus::NotFound,
                        LyricsResult::Error(e) => self.st.lyrics.status = LyricsStatus::Error(e),
                    }
                }
            }
            AppEvent::AppleMusic(status) => self.on_apple_music(status),
            AppEvent::Volume { level, muted, switched } => {
                // The first report only sets the level; changes show the pop-up.
                let first = !self.st.volume.known;
                self.st.volume = VolumeState { level, muted, known: true };
                // A new output device's level isn't news while the headphone
                // pop-up says why the device changed.
                let headphones = switched && matches!(self.st.hud.as_ref().map(|h| &h.kind), Some(HudKind::Bluetooth { .. }));
                if !first && !headphones && self.st.settings.hud_volume {
                    self.st.show_hud(HudKind::Volume { level, muted }, 1.6);
                }
            }
            AppEvent::Power(p) => {
                let old = self.st.power;
                self.st.power = p;
                self.tell_oyenza_activity();
                self.set_usage_watch();
                if old.saver && !p.saver {
                    self.update_due();
                }
                if self.st.settings.hud_power && p.has_battery {
                    if p.on_ac != old.on_ac {
                        self.st.show_hud(HudKind::Charging { percent: p.percent, plugged: p.on_ac }, 2.2);
                    } else if !p.on_ac && ((old.percent > 20 && p.percent <= 20) || (old.percent > 10 && p.percent <= 10)) {
                        self.st.show_hud(HudKind::LowBattery { percent: p.percent }, 4.0);
                    }
                }
            }
            AppEvent::ShelfAdd(paths) if self.expanded && self.st.page == PageKind::Script && pages::script::take_drop(&mut self.st, &paths) => {
                // A text file dropped on the Script page becomes the script.
                self.drag_hover = false;
                self.st.drag_hover = false;
            }
            AppEvent::ShelfAdd(paths) => {
                let n = self.st.store.shelf.add_paths(&paths, self.st.unix);
                for p in &paths {
                    self.st.cmds.push(Command::LoadThumb(p.clone()));
                }
                self.st.save();
                self.st.page = PageKind::Shelf;
                self.drag_hover = false;
                self.st.drag_hover = false;
                self.expand();
                pinfo!("shelf: {n} new item(s)");
            }
            AppEvent::DragHover(on) => {
                self.drag_hover = on;
                self.st.drag_hover = on;
                if on {
                    // The Script page takes a text file; everything else goes to the Shelf.
                    if !(self.expanded && self.st.page == PageKind::Script) {
                        self.st.page = PageKind::Shelf;
                    }
                    self.expand();
                } else {
                    self.maybe_schedule_collapse();
                }
            }
            AppEvent::ShelfThumb { path, image } => {
                self.st.shelf_thumbs.insert(path, image);
            }
            AppEvent::Stats(s) => self.st.stats = s,
            AppEvent::System(m) => {
                // A reading still on its way when the page closed is dropped.
                if self.sysmon_on {
                    self.st.system = *m;
                }
            }
            AppEvent::AppIcon { path, image } => {
                let px = pages::system::icon_px(self.gfx.scale());
                self.st.app_icons.insert(path, image.map(|i| pages::system::shrink_icon(&i, px)));
            }
            AppEvent::ScreensAsleep(on) => self.set_away(Some(on), None),
            AppEvent::Locked(on) => self.set_away(None, Some(on)),
            AppEvent::Phone(e) => self.on_phone(e),
            AppEvent::Addon { id, status } => self.on_addon(id, status),
            AppEvent::Download { id, line } => self.download_line(id, line),
            AppEvent::DownloadEnded { id, ok } => self.download_ended(id, ok),
            AppEvent::Ielts(reply) => self.ielts_reply(*reply),
            AppEvent::VoiceEnded => {
                if let Some(v) = self.smoke_voice.as_mut() {
                    v.ended.get_or_insert(now);
                }
                self.ielts_voice_ended();
            }
            AppEvent::MicFailed(why) => self.ielts_mic_failed(why),
            AppEvent::Notes(reply) => self.notes_reply(*reply),
            AppEvent::NotesStopped(issue) => self.notes_stopped(issue),
            AppEvent::Update(services::update::UpdateEvent::Checked(r)) => {
                let open = self.updater.as_mut().is_some_and(|u| u.checked(&mut self.st, r, crate::updates::unix_now()));
                self.schedule_update();
                self.fetch_setup();
                self.refresh_menu();
                // Check for updates… found a new version: the Update sheet.
                if open {
                    self.expand();
                }
                // A frame, so a new version's notice goes up now, not with the next redraw.
                self.request_frame();
            }
            AppEvent::Update(services::update::UpdateEvent::Downloaded(r)) => {
                // Check for updates… was waiting for it: the Update sheet.
                if self.updater.as_mut().is_some_and(|u| u.fetched(&mut self.st, r)) {
                    self.expand();
                }
                self.request_frame();
            }
            AppEvent::Located(found) => self.on_located(found),
            AppEvent::Cities { file, got } => pages::prayer::cities_came(&mut self.st, file, got),
            AppEvent::Stocks(ev) => self.st.stocks.apply(ev, self.st.unix),
            AppEvent::Usage(ev) => self.on_usage(ev),
            AppEvent::AdzanEnded => self.adzan_ended(),
            AppEvent::Log(s) => pinfo!("{s}"),
            AppEvent::Bluetooth { name, connected, battery, audio } => {
                if self.st.settings.hud_bluetooth {
                    self.st.show_hud(HudKind::Bluetooth { name, connected, battery, audio }, 2.6);
                }
            }
            AppEvent::Fullscreen(on) => {
                self.front_full_screen = on;
                self.apply_fullscreen();
            }
            AppEvent::Oyenza(ev) => self.on_oyenza(ev),
        }
        if let Some(before) = media_before {
            self.after_media_change(before, now);
        }
        if !unseen {
            self.request_frame();
        }
    }

    /// Where an add-on's files stand, from the downloader.
    fn on_addon(&mut self, id: &'static str, status: AddonStatus) {
        // A late report from before a switch-off doesn't bring it back.
        if self.st.settings.addon_on(id) || status == AddonStatus::Off {
            self.st.addons.insert(id, status);
        }
        if id == PRAYER_TIMES.id {
            if status == AddonStatus::Ready && self.st.settings.addon_on(id) && self.st.prayer.places.is_none() {
                self.prayer_ready();
            } else if status == AddonStatus::Off {
                self.prayer_off();
            }
        }
        // Japanese readings arrived for the song that asked for them: read it
        // again (its lyrics come from the cache).
        if id == JAPANESE_READINGS.id && status == AddonStatus::Ready && self.st.lyrics.wants_ja_readings {
            if let (Some(l), Some(m)) = (self.lyrics.as_ref(), self.st.media.as_ref()) {
                if m.track_key == self.st.lyrics.track_key {
                    pinfo!("lyrics: Japanese readings are on this Mac; reading the song again");
                    l.request(m);
                }
            }
        }
        // Switched off and its files deleted: with no add-on on, the
        // downloader's thread ends (it starts again with the next switch-on).
        let ours = pages::addons::OFFERED.iter().any(|a| a.id == id);
        // The update file is read on the same thread: it stays while this copy looks for new versions.
        let in_use = self.updater.is_some();
        if ours && status == AddonStatus::Off && !in_use && !pages::addons::OFFERED.iter().any(|a| a.downloads() && self.st.settings.addon_on(a.id)) {
            self.addons = None;
        }
    }

    // ------------------------------------------------------------ prayer times
    //
    // As in the Windows app (`../app.rs`); only asking where the computer is
    // and playing the adzan are the Mac's own (`services::location`, `adzan`).

    /// Prayer times' files are in place: read its places, settle the place,
    /// and ask where the Mac is when following the location.
    fn prayer_ready(&mut self) {
        let path = services::addons::file_path(&PRAYER_TIMES, "places.json");
        match std::fs::read_to_string(&path).map_err(|e| e.to_string()).and_then(|t| PlaceList::parse(&t)) {
            Ok(list) => {
                pinfo!("prayer: {} places", list.places.len());
                self.st.prayer.places = Some(std::sync::Arc::new(list));
            }
            Err(e) => {
                pwarn!("prayer: can't read the places ({e})");
                return;
            }
        }
        self.resolve_prayer_place();
        if self.st.settings.prayer.follow_location {
            self.locate();
        }
    }

    /// Prayer times switched off: nothing plays, nothing is kept.
    fn prayer_off(&mut self) {
        self.adzan.stop();
        services::location::forget();
        self.st.prayer = PrayerState::default();
    }

    /// The place the times are for: the chosen one, or until there is one,
    /// the one the Mac's time zone suggests. A place from the world list is
    /// kept as it is once settled; at start it comes from the lines settings
    /// keep of it (nothing online).
    fn resolve_prayer_place(&mut self) {
        let Some(list) = self.st.prayer.places.clone() else { return };
        let chosen = match self.st.settings.prayer.place.as_deref() {
            Some(id) if self.st.prayer.place.as_ref().is_some_and(|p| p.id == id) => self.st.prayer.place.clone(),
            Some(id) => poni_core::prayer::find(&list, self.st.settings.prayer.world_place.as_deref(), id),
            None => None,
        };
        let suggested = chosen.is_none();
        let place = chosen.or_else(|| poni_core::prayer::suggested_place_id(self.utc_offset_min()).and_then(|id| list.find(id)).cloned());
        let changed = place.as_ref().map(|p| &p.id) != self.st.prayer.place.as_ref().map(|p| &p.id);
        self.st.prayer.place = place;
        self.st.prayer.suggested = suggested;
        if changed {
            pinfo!("prayer: times for {}", self.st.prayer.place.as_ref().map_or("no place", |p| p.id.as_str()));
            // A new place: prayer times that passed there don't ring now.
            self.st.prayer.handled_until = Some(self.st.prayer_now());
        }
    }

    /// The Mac's UTC offset in minutes, from its clock.
    fn utc_offset_min(&self) -> i32 {
        let l = &self.st.local;
        let local = poni_core::datetime::days_from_civil(l.year, l.month, l.day) * 86_400 + l.hour as i64 * 3600 + l.minute as i64 * 60 + l.second as i64;
        (((local - self.st.unix) as f64 / 900.0).round() * 15.0) as i32
    }

    /// Ask macOS where the Mac is (the answer: `AppEvent::Located`).
    fn locate(&mut self) {
        if self.st.prayer.locate == Locate::Asking {
            return;
        }
        self.st.prayer.locate = Locate::Asking;
        self.st.prayer.located_at = Some(self.st.unix);
        services::location::locate(self.sink.clone());
    }

    /// The nearest listed place becomes the place, while following the
    /// location (`pages::prayer::located`). The point is never saved.
    fn on_located(&mut self, found: services::location::Located) {
        use services::location::Located;
        match found {
            Located::Denied => self.st.prayer.locate = Locate::Denied,
            Located::Unknown => self.st.prayer.locate = Locate::Unknown,
            // Kemenag's places, or the world's cities around it (looked up online).
            Located::At(lat, lng) => pages::prayer::located(&mut self.st, lat, lng),
        }
    }

    /// Each frame and each minute: the prayer times that just came, and
    /// asking where the Mac is again every 3 hours while following it.
    fn prayer_tick(&mut self) {
        if !self.st.prayer_on() {
            return;
        }
        if self.st.settings.prayer.follow_location && self.st.prayer.located_at.is_none_or(|t| self.st.unix - t >= 3 * 3600) {
            self.locate();
        }
        let Some(site) = self.st.prayer_site() else { return };
        let now = self.st.prayer_now();
        let Some(from) = self.st.prayer.handled_until else {
            self.st.prayer.handled_until = Some(now);
            return;
        };
        if now <= from {
            return;
        }
        self.st.prayer.handled_until = Some(now);
        for m in poni_core::prayer::prayers_between(&site, from, now) {
            match poni_core::prayer::due(m.at, now) {
                Due::Ring => self.prayer_moment(m, true),
                Due::Quiet => self.prayer_moment(m, false),
                Due::Skip => {}
            }
        }
    }

    /// A prayer's time came: the island says so and plays the chosen sound.
    /// Quiet when it's late (after a sleep) or a full-screen app hides the island.
    fn prayer_moment(&mut self, m: PrayerMoment, ring: bool) {
        let Some(site) = self.st.prayer_site() else { return };
        let place = self.st.prayer.place.as_ref().map_or(String::new(), |p| p.label.clone());
        let ring = ring && !self.fullscreen_hidden;
        let sound = if ring { self.st.settings.prayer.sound } else { PrayerSound::Silent };
        let mut adzan = false;
        // The tone plays at once, not as a command: commands run with the
        // next frame, and frames rest while the displays sleep.
        match sound {
            // The recording isn't Subuh's adzan (no "ash-shalatu khairum minan naum"): Subuh gets the tone.
            PrayerSound::Adzan if m.prayer != Prayer::Subuh => {
                adzan = self.play_adzan();
                if !adzan {
                    services::play(true);
                }
            }
            PrayerSound::Adzan | PrayerSound::Tone => services::play(true),
            PrayerSound::Silent => {}
        }
        let title = pages::prayer::moment_title(m.prayer);
        let subtitle = format!("{} \u{b7} {place}", site.hhmm(m.at));
        let secs = if adzan { 200.0 } else { 60.0 };
        self.st.notify(Icon::Moon, self.st.accent, title, subtitle, secs, Some(NoticeAction::OpenPage(PageKind::Prayer)));
        if adzan {
            self.st.set_notice_inline(InlineAction::StopAdzan);
        }
        pinfo!("prayer: {} at {}{}", m.prayer.name(), site.hhmm(m.at), if ring { "" } else { ", quietly" });
    }

    /// Start the adzan; music that plays pauses (and stays paused).
    fn play_adzan(&mut self) -> bool {
        let path = services::addons::file_path(&PRAYER_TIMES, "adzan.m4a");
        match self.adzan.play(&path, &self.sink) {
            Ok(()) => {
                self.st.prayer.adzan = true;
                if self.st.settings.prayer.pause_music && self.st.media.as_ref().is_some_and(|m| m.is_playing()) {
                    self.st.media_cmd(MediaCmd::PlayPause);
                }
                true
            }
            Err(e) => {
                pwarn!("prayer: the adzan didn't play ({e}); the tone instead");
                false
            }
        }
    }

    /// OK on the countdown before a prayer: the closed island goes back to
    /// what it would show (the song and its sung line) until the prayer's
    /// time. Its moment still comes then: `prayer_tick` doesn't look at the
    /// countdown.
    fn prayer_countdown_ok(&mut self) {
        self.refresh_time();
        if let (Some(m), Some(site)) = (self.st.prayer_countdown_ok(), self.st.prayer_site()) {
            pinfo!("prayer: countdown put away until {} at {}", m.prayer.name(), site.hhmm(m.at));
        }
    }

    fn adzan_ended(&mut self) {
        self.adzan.stop();
        self.st.prayer.adzan = false;
        // The notice leaves soon after the adzan.
        let soon = self.st.now + 4.0;
        if let Some(n) = self.st.notice.as_mut().filter(|n| n.inline == Some(InlineAction::StopAdzan)) {
            n.until = n.until.min(soon);
        }
    }

    /// (player, track, playing) of the current media session.
    fn media_snapshot(&self) -> Option<(String, String, bool)> {
        self.st.media.as_ref().map(|m| (m.app_id.clone(), m.track_key.clone(), m.is_playing()))
    }

    /// Track the pause grace period and the title peek after a media update.
    fn after_media_change(&mut self, before: Option<(String, String, bool)>, now: f64) {
        let Some(m) = self.st.media.as_ref() else {
            self.st.media_paused_at = None;
            return;
        };
        let playing = m.is_playing();
        let same_player = before.as_ref().is_some_and(|b| b.0 == m.app_id);
        let new_track = before.as_ref().is_none_or(|b| b.1 != m.track_key);
        if playing {
            self.st.media_paused_at = None;
        } else if !same_player {
            self.st.media_paused_at = None;
        } else if before.as_ref().is_some_and(|b| b.2) {
            // Playing -> paused: the pill lingers for a while.
            self.st.media_paused_at = Some(now);
        }
        // A new track starting while collapsed: show its title for a moment.
        // Not on a notched screen, where the title would land under the camera.
        if playing && new_track && !self.expanded && self.screen.notch.is_none() {
            self.st.ui.peek_until = now + 3.0;
        }
    }

    fn refresh_screen(&mut self) {
        let Some(s) = window::pick_screen() else { return };
        if s != self.screen {
            pinfo!("screen {}x{} pt at {}x, notch {:?}", s.w, s.h, s.scale, s.notch);
            self.screen = s;
            self.gfx.set_scale(s.scale);
            self.layout_surface();
            // The same room on another screen still moves there, and a spot
            // along the top edge is a share of this screen's width.
            self.place_window();
            // Whether the island can move here (Move island to the centre).
            self.refresh_menu();
            // Whether a full-screen app is in front is a question per screen.
            services::fullscreen::check();
        }
        self.request_frame();
    }

    // ------------------------------------------------------------ geometry

    /// Size and place the window once for the largest island (the widest,
    /// tallest expanded page plus spring overshoot). The island is drawn
    /// centred in it, or at the spot it was dragged to, so a morph never
    /// moves or resizes the window.
    fn layout_surface(&mut self) {
        let tallest = PageKind::ALL.iter().map(|p| pages::content_height(*p, &self.st)).fold(0.0f32, f32::max);
        self.layout_surface_for(self.st.settings.expanded_width, pages::HEADER_H + tallest + pages::PAD);
    }

    fn layout_surface_for(&mut self, body_w: f32, body_h: f32) {
        let (side, top, bottom) = self.room();
        let mut w = (body_w * OVERSHOOT + 2.0 * side).ceil();
        if w as i64 % 2 != 0 {
            w += 1.0;
        }
        let h = ((body_h + self.strip()) * OVERSHOOT + top + bottom).ceil();
        if (w, h) != self.surface {
            self.surface = (w, h);
            self.place_window();
        }
    }

    /// Whether the island can be dragged along the top edge here: on a
    /// screen without a notch in every theme, and around a notch in Pill,
    /// whose island floats below the menu bar. The other themes' island
    /// belongs at the camera.
    fn movable(&self) -> bool {
        self.screen.notch.is_none() || pill::on(self.st.settings.theme)
    }

    /// The spot along the top edge the island was dragged to, DIPs from the
    /// screen's left edge: None in the middle (at the notch), and where it
    /// can't move.
    fn spot(&self) -> Option<f32> {
        self.st.settings.island_x.filter(|_| self.movable()).map(|f| f * self.screen.w as f32)
    }

    /// Put the window at the top of the screen: centred on the notch (or the
    /// middle), or around the spot the island was dragged to, as far as the
    /// screen allows. Around a notch it keeps the notch in it too: Pill
    /// docks there to rest, and slides between the two. While the island is
    /// dragged the window spans the screen, so a drag never moves it.
    fn place_window(&mut self) {
        let (w, h) = self.surface;
        let (sw, home) = (self.screen.w as f32, self.screen.cx as f32);
        self.laid_spot = self.spot();
        let at_home = ((home - w / 2.0).round(), w);
        let (left, width) = match self.laid_spot {
            _ if self.grab.is_some_and(|g| g.moved) => (0.0, sw),
            None => at_home,
            Some(at) => {
                let l = spot::window_left(0, sw as i32, w as i32, at.round() as i32) as f32;
                match self.screen.notch {
                    Some(_) => {
                        let (l, r) = (l.min(at_home.0), (l + w).max(at_home.0 + w));
                        (l, r - l)
                    }
                    None => (l, w),
                }
            }
        };
        self.win = (left, width);
        self.notch_cx = home - left;
        self.prev_canvas = None;
        window::place(&self.screen, left as f64, width as f64, h as f64);
        self.place_island();
    }

    /// The island's centre in the window this frame: at the notch (or the
    /// middle), or at the spot it was dragged to, moved in just enough to
    /// keep its outline (as wide as it is now) in the window: opening near
    /// the screen's edge, it grows away from the edge. Pill around a notch
    /// docks at the notch to rest and slides to the spot as it floats;
    /// Diorama's picture rests floating, so it stays at the spot.
    fn place_island(&mut self) {
        let Some(at) = self.laid_spot else {
            self.cx = self.notch_cx;
            return;
        };
        let at = at - self.win.0;
        let want = match self.screen.notch {
            Some(n) => self.notch_cx + (at - self.notch_cx) * notch::detach(self.island.top(), Some(n)),
            None => at,
        };
        self.cx = spot::fit_centre(want, self.win.1, self.island.current().w, self.room().0);
    }

    /// The spot along the top edge changed since the window was placed (a
    /// drag, Move island to the centre, Reload settings, another theme):
    /// place it there. Called every frame; a move only on that change.
    fn sync_spot(&mut self) {
        if self.spot() != self.laid_spot {
            self.place_window();
        }
    }

    /// The island no longer fits the window: grow it.
    fn ensure_room(&mut self) {
        let g = self.island.current();
        let t = self.island.target();
        let (bw, bh) = ((t.w * OVERSHOOT).max(g.w), (t.h * OVERSHOOT).max(g.h));
        let (side, top, bottom) = self.room();
        let need_w = bw + 2.0 * side;
        let need_h = bh + top + bottom;
        if need_w > self.surface.0 || need_h > self.surface.1 {
            let tallest = PageKind::ALL.iter().map(|p| pages::content_height(*p, &self.st)).fold(0.0f32, f32::max);
            let body_h = (pages::HEADER_H + tallest + pages::PAD).max((bh - self.strip()) / OVERSHOOT * 1.1);
            pinfo!("island outgrew the window; growing it to fit {bw:.0}x{bh:.0} DIP");
            self.layout_surface_for(self.st.settings.expanded_width.max(bw / OVERSHOOT * 1.1), body_h);
        }
    }

    /// Room the window keeps beside, above and below the island's body: the
    /// shoulders and hit margin, and in the Pill theme the floating outline's
    /// margin and the gap above it (below the menu bar on a notch).
    fn room(&self) -> (f32, f32, f32) {
        let side = SHOULDER + HIT_MARGIN;
        if !pill::on(self.st.settings.theme) {
            return (side, 0.0, HIT_MARGIN);
        }
        let top = self.screen.notch.map_or(0.0, |n| n.h) + pill::TOP_GAP;
        (side.max(pill::shape::MARGIN), top, HIT_MARGIN.max(pill::shape::MARGIN))
    }

    /// The strip the open island keeps behind a notch over its content
    /// (none in the Pill theme, which floats below the menu bar).
    fn strip(&self) -> f32 {
        match self.screen.notch {
            Some(n) if !pill::on(self.st.settings.theme) => n.h,
            _ => 0.0,
        }
    }

    /// Where the Pill theme's island floats in `m`: `TOP_GAP` below the top
    /// edge on a screen without a notch (as on Windows); around a notch below
    /// the menu bar for what hangs under it, `None` (attached) in the menu
    /// bar's line. `None` in the other themes. The island eases to it on its
    /// own spring (island.rs), so it lets go of the notch and comes back with
    /// the outline.
    fn gap_target(&self, m: &Mode) -> Option<f32> {
        if !pill::on(self.st.settings.theme) {
            return None;
        }
        match self.screen.notch {
            Some(n) => notch::pill_gap(m, &self.st, n),
            None => Some(pill::TOP_GAP),
        }
    }

    fn target_mode(&self) -> Mode {
        if self.expanded {
            return Mode::Expanded(self.st.page);
        }
        activities::collapsed_mode(&self.st)
    }

    /// How the island paints: the theme's look, or around a notch the one
    /// that meets its black (Oyen goes black there); Diorama's by day or at
    /// night, as its picture shows (it floats below a notch).
    fn look(&self) -> &'static Look {
        pill::look(&self.st, self.screen.notch.is_some())
    }

    /// The resting island is out of sight: hidden until hover, or inside the notch.
    fn island_hidden(&self) -> bool {
        self.mode == Mode::Idle
            && (self.st.settings.idle_style == IdleStyle::Hidden || self.screen.notch.is_some_and(|_| notch::fit(&self.mode, &self.st) == Fit::Inside))
    }

    /// Island geometry for `m` (around the notch when the screen has one).
    /// The resting pill lifts a little under the pointer: instant feedback
    /// while the hover dwell runs.
    fn geom_for(&self, m: &Mode) -> Geom {
        let base = activities::geom(m, &self.st);
        let g = match self.screen.notch {
            Some(n) => notch::geom(m, &self.st, n, base),
            None => base,
        };
        let liftable = match m {
            Mode::Idle => self.st.settings.idle_style != IdleStyle::Hidden,
            Mode::Activity(_) => true,
            _ => false,
        };
        if liftable && self.hovering && !self.expanded {
            if self.gap_target(m).is_some() {
                // Floating, it swells evenly about its middle and stays a capsule.
                pill::motion::hover_lift(g)
            } else {
                Geom::new(g.w + HOVER_LIFT.0, g.h + HOVER_LIFT.1, g.r + HOVER_LIFT.2)
            }
        } else {
            g
        }
    }

    fn hit_at(&self, p: Point) -> Option<Hit> {
        self.hits.iter().rev().find(|h| h.rect.contains(p)).copied()
    }

    /// Whether `p` is over the part of the window that takes the mouse: the
    /// whole canvas while expanded (a forgiving edge), only the island
    /// collapsed (floating, with the gap above it: a pointer thrown at the top
    /// edge still lands on it).
    fn hovering_inside(&self, p: Point) -> bool {
        // Floating below a notch, the menu bar beside the notch keeps its
        // clicks: in the menu bar's line the notch takes the mouse (and the
        // island under it with the gap between them), and for a pointer that
        // already hovers, the resting island's ears too.
        if let Some(n) = self.screen.notch.filter(|_| self.island.floating()) {
            if p.y < n.h {
                return (p.x - self.notch_cx).abs() <= self.menu_line_w(n) / 2.0;
            }
        }
        if !self.expanded {
            return self.island.hover_rect_at(self.cx).contains(p);
        }
        self.island.canvas_rect_at(self.cx).contains(p)
    }

    /// How much of the menu bar's line takes the mouse while the island
    /// floats below notch `n`: the notch itself, and while the pointer already
    /// hovers the island (or presses or drags on it) the ears the resting
    /// island has there, lifted. A card opened from an ear then stays open
    /// under the pointer that opened it, and a pointer coming from the menu
    /// bar still only meets the notch.
    fn menu_line_w(&self, n: Notch) -> f32 {
        if !(self.hovering || self.input.down || self.drag_hover) {
            return n.w;
        }
        let rest = activities::collapsed_mode(&self.st);
        if notch::floats(&rest, &self.st) {
            return n.w;
        }
        let g = notch::geom(&rest, &self.st, n, activities::geom(&rest, &self.st));
        (g.w + HOVER_LIFT.0).max(n.w)
    }

    // ------------------------------------------------------------ input

    fn on_pointer(&mut self, p: Point) {
        if self.grab.is_some() {
            self.input.mouse = Some(p);
            self.drag_island(p);
            return;
        }
        if pill::diorama::slide(p.x, clock::mono()) {
            // Diorama's glass ball in hand follows the pointer.
            self.input.mouse = Some(p);
            self.request_frame();
            return;
        }
        self.peek_at(p);
        // Where the resting island is: that part keeps taking input while
        // clicks pass through (a file dragged toward it needs a window).
        window::set_rest_rect(if self.expanded { self.island.canvas_rect_at(self.cx) } else { self.island.hover_rect_at(self.cx) });
        let inside = self.hovering_inside(p) || self.input.down;
        if !inside {
            if self.hovering {
                self.leave();
            }
            window::set_ignoring(true);
            return;
        }
        window::set_ignoring(false);
        self.input.mouse = Some(p);
        self.update_cursor(p);
        if !self.hovering {
            self.hovering = true;
            self.kill_timer(Timer::Collapse);
            if !self.expanded {
                self.arm_hover(p);
            }
        } else if let Some(p0) = self.hover_arm.filter(|_| !self.expanded) {
            // Dwell: moving on restarts the wait, so brushing past on the way
            // to the menu bar doesn't open the island.
            if (p.x - p0.x).hypot(p.y - p0.y) > DWELL_SLOP {
                self.arm_hover(p);
            }
        }
        self.request_frame();
    }

    /// The Eyes look around a notch follows the pointer anywhere on the
    /// screen (`notch::draw_peek`). The global monitor already brings every
    /// move here, so the eyes cost a redraw only when their side or where
    /// they look changes.
    fn peek_at(&mut self, p: Point) {
        // (Not in Diorama, which rests as its picture and has no eyes.)
        let Some(n) = self.screen.notch.filter(|_| self.st.settings.idle_style == IdleStyle::Eyes && !pill::diorama::shows(&self.st)) else { return };
        let now = clock::mono().max(self.st.now);
        let before = notch::peek_key(&self.st, n, now);
        self.st.ui.peek.point(Point::new(p.x - self.notch_cx, p.y), now, n.w / 2.0);
        if self.mode == Mode::Idle && !self.fullscreen_hidden && notch::peek_key(&self.st, n, now) != before {
            self.request_frame();
        }
    }

    fn leave(&mut self) {
        self.hovering = false;
        self.input.mouse = None;
        self.cancel_hover();
        self.maybe_schedule_collapse();
        if self.cursor != CursorKind::Arrow {
            self.cursor = CursorKind::Arrow;
            window::set_cursor(CursorKind::Arrow);
        }
        self.request_frame();
    }

    fn update_cursor(&mut self, p: Point) {
        let kind = self.hit_at(p).map(|h| h.cursor).unwrap_or(CursorKind::Arrow);
        if kind != self.cursor {
            self.cursor = kind;
            window::set_cursor(kind);
        }
    }

    /// Returns the menu to pop up when a right-click missed every widget.
    fn on_view_input(&mut self, input: ViewInput) -> bool {
        match input {
            ViewInput::Down { x, y, double } => {
                let p = Point::new(x, y);
                if !self.hovering_inside(p) {
                    // A click on the window's clear part: not ours.
                    window::set_ignoring(true);
                    return false;
                }
                self.dbl_press = double;
                self.input.mouse = Some(p);
                self.input.down = true;
                self.input.just_pressed = true;
                self.input.press_pos = Some(p);
                self.input.pressed_id = self.hit_at(p).map(|h| h.id);
                if !self.expanded {
                    let inline = self.st.notice.as_ref().and_then(|n| n.inline).filter(|_| self.input.pressed_id == Some(wid("notice.act")));
                    if let Some(a) = inline {
                        // The notice's inline pill acts in place without expanding.
                        self.input.pressed_id = None;
                        self.run_inline_action(a);
                    } else if self.input.pressed_id == Some(wid(activities::PRAYER_OK_ID)) {
                        // The prayer countdown's OK, the same way.
                        self.input.pressed_id = None;
                        self.prayer_countdown_ok();
                    } else if self.input.pressed_id == Some(wid(pill::diorama::BALL_ID)) {
                        // Diorama's glass ball: in hand until the button comes
                        // up, sliding with the pointer; the island neither
                        // opens nor moves.
                        self.input.pressed_id = None;
                        pill::diorama::grab(&self.st, p.x);
                        self.cancel_hover();
                    } else if self.movable() && (self.screen.notch.is_none() || self.island.floating()) {
                        // Opens when the button comes up (`open_from_press`),
                        // unless the pointer moves sideways first: then it
                        // drags the island along the top edge (`drag_island`).
                        self.grab = Some(Grab { from: self.win.0 + p.x, centre: self.win.0 + self.cx, moved: false });
                        // Held still on it, it doesn't open by itself either.
                        self.cancel_hover();
                    } else {
                        self.open_from_press();
                    }
                } else if self.text_focus && self.input.pressed_id != self.input.focused {
                    self.blur_text();
                }
                self.request_frame();
            }
            ViewInput::Up { x, y } => {
                // A drop puts the window back around the island: the point
                // came in the coordinates of the window as it was.
                let left = self.win.0;
                if pill::diorama::let_go(&self.st, clock::mono()) {
                    // The ball rolls on to its end; the island stays closed under the pointer.
                    self.input.pressed_id = None;
                    self.cancel_hover();
                }
                if let Some(g) = self.grab.take() {
                    // What the closed island showed under the press doesn't click.
                    self.input.pressed_id = None;
                    if g.moved {
                        self.dropped_island();
                    } else {
                        self.open_from_press();
                    }
                }
                let p = Point::new(x + left - self.win.0, y);
                self.input.mouse = Some(p);
                let hit = self.hit_at(p).map(|h| h.id);
                if let (Some(pid), Some(h)) = (self.input.pressed_id, hit) {
                    // The second press of a double-click doesn't click again.
                    if pid == h && !self.dbl_press {
                        self.input.clicked = Some((h, MouseButton::Left));
                    }
                }
                if self.input.down {
                    self.input.released = self.input.pressed_id.map(|id| (id, p));
                }
                self.dbl_press = false;
                self.input.down = false;
                self.input.pressed_id = None;
                self.pending_drag = None;
                if !self.hovering_inside(p) {
                    self.input.mouse = None;
                    self.leave();
                    window::set_ignoring(true);
                } else if !self.hovering {
                    self.maybe_schedule_collapse();
                }
                self.request_frame();
            }
            ViewInput::RightUp { x, y } => {
                let p = Point::new(x, y);
                match self.hit_at(p) {
                    Some(h) => self.input.clicked = Some((h.id, MouseButton::Right)),
                    None => {
                        self.menu_open = self.expanded && self.hovering;
                        return self.menubar.is_some();
                    }
                }
                self.request_frame();
            }
            ViewInput::Wheel { notches } => {
                self.input.wheel += notches;
                self.request_frame();
            }
            ViewInput::Key { code, text, command } => {
                if !self.text_focus {
                    return false;
                }
                let k = match code {
                    51 => Some(KeyInput::Backspace),
                    117 => Some(KeyInput::Delete),
                    36 | 76 => Some(KeyInput::Enter),
                    53 => Some(KeyInput::Escape),
                    123 => Some(KeyInput::Left),
                    124 => Some(KeyInput::Right),
                    126 => Some(KeyInput::Up),
                    125 => Some(KeyInput::Down),
                    115 => Some(KeyInput::Home),
                    119 => Some(KeyInput::End),
                    _ => None,
                };
                if let Some(k) = k {
                    self.input.keys.push(k);
                } else if command {
                    match text.as_str() {
                        "v" => {
                            if let Some(t) = services::clipboard::read_text() {
                                self.input.keys.extend(t.chars().filter(|c| !c.is_control()).map(KeyInput::Char));
                            }
                        }
                        "a" => self.input.keys.push(KeyInput::SelectAll),
                        _ => {}
                    }
                } else {
                    // Function keys arrive as private-use characters.
                    self.input.keys.extend(text.chars().filter(|c| !c.is_control() && !('\u{F700}'..='\u{F8FF}').contains(c)).map(KeyInput::Char));
                }
                self.request_frame();
            }
        }
        false
    }

    /// A click on the closed island (pressed and let go, or on a notch's
    /// island, pressed): a notice jumps to its page, and the island opens.
    fn open_from_press(&mut self) {
        // Clicking a notice jumps to its page (a new version's
        // may be waiting under a volume change or a game's readout).
        let shown = self.mode == Mode::Notice;
        if let Some(n) = self.st.notice.take_if(|_| shown) {
            match n.action {
                Some(NoticeAction::OpenPage(p)) => self.st.page = p,
                Some(NoticeAction::OpenUpdate) => self.st.open_update(),
                Some(NoticeAction::OpenApp(_)) => {}
                Some(NoticeAction::StartFocus) => {
                    self.st.page = PageKind::Focus;
                    if !self.st.pomodoro.is_active() {
                        self.st.pomodoro.start(self.st.now);
                    }
                }
                None => {}
            }
        }
        self.st.hud = None;
        self.expand();
    }

    /// The pointer moved while pressing the closed island: once it has gone
    /// `spot::DRAG_SLOP` sideways, the island follows it along the top edge,
    /// as far as it stays on the screen, and back to the middle when it
    /// comes within `spot::SNAP` of it.
    fn drag_island(&mut self, p: Point) {
        let Some(g) = self.grab else { return };
        let dx = self.win.0 + p.x - g.from;
        if !g.moved {
            if dx.abs() < spot::DRAG_SLOP {
                return;
            }
            pinfo!("island: dragged along the top edge");
            window::set_cursor_name("col-resize");
            self.cursor = CursorKind::Arrow;
        }
        self.grab = Some(Grab { moved: true, ..g });
        let sw = self.screen.w as f32;
        let centre = spot::fit_centre(g.centre + dx, sw, self.island.current().w, self.room().0);
        self.st.settings.island_x = spot::remember(centre, sw);
        if g.moved {
            self.sync_spot();
        } else {
            // The window spans the screen for the drag.
            self.place_window();
        }
        self.request_frame();
    }

    /// A drag along the top edge ended: the island stays there (saved), and
    /// doesn't open under the pointer that just let go of it.
    fn dropped_island(&mut self) {
        self.cancel_hover();
        match self.st.settings.island_x {
            Some(x) => pinfo!("island: moved to {:.0} % across the screen", x * 100.0),
            None => pinfo!("island: back in the middle"),
        }
        // The window fits around the spot again.
        self.place_window();
        window::set_cursor(CursorKind::Arrow);
        self.save_settings();
        // Move island to the centre shows in the menu now (or goes).
        self.refresh_menu();
    }

    fn on_resign_key(&mut self) {
        // The person clicked elsewhere: the text field let go of the keyboard.
        self.pending.push(Deferred::ReleaseKeyboard);
        if self.text_focus {
            self.text_focus = false;
            self.input.focused = None;
            self.maybe_schedule_collapse();
            self.request_frame();
        }
    }

    // ------------------------------------------------------------ island state

    fn expand(&mut self) {
        if !self.expanded {
            self.expanded = true;
            self.cancel_hover();
            // A recorder installed or removed since the last look.
            if self.smoke.is_none() {
                self.st.recorder = services::recorder::installed();
            }
            self.check_recorder_alive(true);
            // A recording under way opens on its page: Pause and Stop are there.
            if self.st.rec_live() && self.st.record_on() {
                self.st.page = PageKind::Record;
            } else if self.st.page == PageKind::Record && !self.st.record_on() {
                self.st.page = pages::first_tab(&self.st);
            } else if self.mode == Mode::Activity(activities::Activity::Download) {
                // The download pill opens on its page.
                self.st.page = PageKind::Downloads;
            }
        }
        self.request_frame();
    }

    /// Oyenza Studio Recorder's word on its recording, or "show yourself"
    /// (`recorder_message`). True when the island takes it: it shows the
    /// recording, or opened on its Record page.
    fn on_recorder_message(&mut self, m: poni_core::recorder::Message) -> bool {
        use poni_core::recorder::{Message, Phase};
        let now = clock::mono();
        self.st.now = now;
        // Only an installed recorder that reads the Record page's links
        // writes: the Record tab can show from now on (remembered).
        self.st.recorder = true;
        if !self.st.store.recorder_island {
            self.st.store.recorder_island = true;
            self.st.cmd(Command::SaveStore);
        }
        if !self.st.record_on() {
            return false;
        }
        let taken = match m {
            // Hidden for a full-screen app, the island can't be the recorder's face.
            Message::Show if self.fullscreen_hidden => false,
            // A Mac app can't tell a link launch from a plain one, so the
            // recorder Record started says show too: taken, the island as it is.
            Message::Show if self.st.rec.opening_until > now => true,
            Message::Show => {
                self.set_page(PageKind::Record);
                self.expand();
                true
            }
            Message::State { phase, elapsed_ms, error } => {
                let rec = &mut self.st.rec;
                rec.opening_until = 0.0;
                if phase == Phase::Idle {
                    rec.phase = None;
                    rec.error = error.map(|e| (e, now + REC_ERROR_S));
                } else {
                    rec.phase = Some(phase);
                    rec.elapsed_ms = elapsed_ms;
                    rec.at = now;
                    rec.error = None;
                }
                self.rec_alive_at = now + REC_ALIVE_S;
                true
            }
        };
        self.request_frame();
        taken
    }

    /// A recorder gone mid-recording (quit, crashed) leaves no recording
    /// behind on the island. Asked of macOS only while one is under way, at
    /// most every `REC_ALIVE_S` (`now`: as the island opens).
    fn check_recorder_alive(&mut self, now: bool) {
        if !self.st.rec_live() || self.smoke.is_some() || (!now && self.st.now < self.rec_alive_at) {
            return;
        }
        self.rec_alive_at = self.st.now + REC_ALIVE_S;
        if !services::recorder::running() {
            pinfo!("recorder: it quit mid-recording");
            self.st.rec = crate::state::RecView::default();
            self.request_frame();
        }
    }

    /// (Re)start the hover dwell from `p`.
    fn arm_hover(&mut self, p: Point) {
        self.hover_arm = Some(p);
        self.set_timer(Timer::Hover, self.st.settings.hover_delay_ms.max(1));
    }

    fn cancel_hover(&mut self) {
        self.hover_arm = None;
        self.kill_timer(Timer::Hover);
    }

    fn collapse(&mut self) {
        if self.expanded {
            self.expanded = false;
            if self.text_focus {
                self.blur_text();
            }
            self.set_stats(false);
            self.set_sysmon(false);
            // Oyen arrives in his tab again at the next opening.
            self.st.ui.oyen_tab = None;
            // Settings closes with the island: it opens again on the page it was opened from.
            if self.st.page == PageKind::Settings {
                self.st.page = self.st.ui.before_settings.take().filter(|p| pages::tabs(&self.st).contains(p)).unwrap_or_else(|| pages::first_tab(&self.st));
            }
            self.st.update.sheet = false;
            self.st.update.said = None;
            // A notice that arrived while expanded gets its full time now.
            let min_until = self.st.now + 4.0;
            if let Some(n) = self.st.notice.as_mut() {
                n.until = n.until.max(min_until);
            }
        }
        self.request_frame();
    }

    fn set_page(&mut self, p: PageKind) {
        if p != self.st.page {
            self.st.page = p;
            self.st.ui.addon_about = None;
            // Settings is never where the island opens next time.
            if p != PageKind::Settings {
                self.st.update.sheet = false;
                self.st.update.said = None;
                self.st.store.last_page = p.key().to_string();
                self.set_timer(Timer::Save, 800);
            } else {
                self.st.ui.autostart = Some(services::login::status() == Login::On);
            }
            if self.text_focus {
                self.blur_text();
            }
        }
    }

    fn maybe_schedule_collapse(&mut self) {
        if self.expanded && !self.hovering && !self.st.pinned && !self.text_focus && !self.drag_hover && !self.menu_open && !self.phone_holds() {
            self.set_timer(Timer::Collapse, self.st.settings.collapse_delay_ms.max(50));
        }
    }

    /// The right-click menu closed: off the island, the pointer closes it as
    /// leaving does (the next pointer reading keeps it open when it's back on).
    fn menu_closed(&mut self) {
        if std::mem::take(&mut self.menu_open) && !self.hovering {
            self.maybe_schedule_collapse();
        }
    }

    fn focus_text(&mut self) {
        if self.text_focus {
            return;
        }
        self.text_focus = true;
        self.pending.push(Deferred::TakeKeyboard);
    }

    fn blur_text(&mut self) {
        self.input.focused = None;
        if !self.text_focus {
            return;
        }
        self.text_focus = false;
        self.pending.push(Deferred::ReleaseKeyboard);
        self.maybe_schedule_collapse();
    }

    /// Run a notice's inline action in place (the island stays collapsed),
    /// then show a check mark in the pill briefly before the notice leaves.
    fn run_inline_action(&mut self, a: InlineAction) {
        self.refresh_time();
        if a == InlineAction::StopAdzan {
            self.adzan.stop();
            self.st.prayer.adzan = false;
        }
        if a == InlineAction::Hide {
            // Gone at once, the way a notice leaves when its time is up.
            if let Some(n) = self.st.notice.as_mut() {
                n.until = self.st.now;
            }
            // A new version's: it doesn't come back.
            if let Some(u) = self.updater.as_mut() {
                u.seen(&mut self.st);
            }
            return;
        }
        if a == InlineAction::WhatsNew && self.st.notice.as_ref().is_some_and(|n| n.icon != Icon::Check) {
            services::open(&crate::version::notes_url());
        }
        let st = &mut self.st;
        if st.notice.as_ref().is_none_or(|n| n.icon == Icon::Check) {
            return;
        }
        if a == InlineAction::ShowAmount {
            // The sum and sender take the subtitle's place for a few seconds.
            let until = st.now + poni_core::oyenza::SHOWN_S;
            if let Some(n) = st.notice.as_mut() {
                if let Some(text) = n.reveal.take() {
                    n.subtitle = text;
                    n.until = n.until.max(until);
                }
            }
            return;
        }
        match a {
            InlineAction::StartFocus => st.pomodoro.start(st.now),
            InlineAction::ShowAmount | InlineAction::StopAdzan | InlineAction::Hide | InlineAction::WhatsNew | InlineAction::Open => {}
        }
        let until = st.now + INLINE_DONE_S;
        if let Some(n) = st.notice.as_mut() {
            n.icon = Icon::Check;
            n.until = until;
        }
        pinfo!("notice: inline action {a:?} done");
    }

    fn run_commands(&mut self) {
        let cmds = std::mem::take(&mut self.st.cmds);
        for c in cmds {
            match c {
                Command::Media(m) => {
                    if let Some(s) = self.media.as_ref() {
                        s.command(m.clone());
                    }
                    // Optimistic UI for play/pause: the player's confirmation will match.
                    if m == crate::commands::MediaCmd::PlayPause {
                        if let Some(ms) = self.st.media.as_mut() {
                            let now = self.st.now;
                            let pos = ms.timeline.position_at(now);
                            ms.timeline.position_s = pos;
                            ms.timeline.sampled_at = now;
                            ms.timeline.playing = !ms.timeline.playing;
                            self.st.media_paused_at = (!ms.timeline.playing).then_some(now);
                        }
                    }
                }
                Command::OpenPath(p) => services::open(&p),
                Command::RevealPath(p) => services::reveal(&p),
                // Starts with the next drag event (AppKit needs one to start from).
                Command::DragOut(paths) => self.pending_drag = Some(paths),
                Command::LoadThumb(p) => {
                    if !self.st.shelf_thumbs.contains_key(&p) {
                        self.st.shelf_thumbs.insert(p.clone(), None);
                        let px = (crate::services::imaging::THUMB_DIP * self.gfx.scale()).round() as u32;
                        services::thumbs::load_async(p, px, self.sink.clone());
                    }
                }
                Command::FocusText => self.focus_text(),
                Command::BlurText => self.blur_text(),
                Command::RecordScreen => services::recorder::record_screen(),
                Command::Record => {
                    let rec = self.st.settings.record;
                    services::recorder::record(rec.target, rec.inputs());
                    self.st.rec.opening_until = self.st.now + REC_OPENING_S;
                    self.st.rec.error = None;
                    // A window or an area is picked on the recorder's overlay:
                    // the open island would sit over it.
                    if rec.target != poni_core::recorder::Target::Screen {
                        self.collapse();
                    }
                }
                Command::RecordPause => services::recorder::pause(),
                Command::RecordResume => services::recorder::resume(),
                Command::RecordStop => services::recorder::stop(),
                Command::ScriptPaste => {
                    let text = services::clipboard::read_text().map(|t| poni_core::script::clean(&t)).filter(|t| !t.is_empty());
                    match text {
                        Some(text) => pages::script::set_text(&mut self.st, text),
                        None => pages::script::note(&mut self.st, "Copy your script first"),
                    }
                }
                Command::SaveSettings => {
                    let before = self.saved_settings.clone();
                    self.settings_changed(&before);
                    self.save_settings();
                }
                Command::SaveStore => self.set_timer(Timer::Save, 800),
                Command::SetPage(p) => self.set_page(p),
                Command::OpenSystem(m) => {
                    self.st.ui.system_module = m;
                    self.set_page(PageKind::System);
                }
                // The System page's app icons, from Finder (on the main thread). The
                // first can take a tenth of a second (Finder's icons starting up in
                // Poni), so none starts while the island moves: the page asks again
                // with its next frame.
                Command::LoadAppIcon(p) => {
                    if !self.st.app_icons.contains_key(&p) && self.island.settled() {
                        self.st.app_icons.insert(p.clone(), None);
                        services::thumbs::app_icon_async(p, pages::system::icon_px(self.gfx.scale()), self.sink.clone());
                    }
                }
                // Show over games reads Windows' frame log; the Mac has no Games view.
                Command::CheckFps | Command::AllowFps => {}
                Command::SetPinned(b) => {
                    self.st.pinned = b;
                    if !b {
                        self.maybe_schedule_collapse();
                    }
                }
                Command::Collapse => self.collapse(),
                Command::Play(s) => services::play(s == Sound::Chime),
                Command::OpenUrl(u) => services::open(&u),
                Command::Update => self.update_now(),
                Command::CheckForUpdates => self.check_for_updates(),
                Command::InstallOnNextStart => {
                    if let Some(u) = self.updater.as_mut() {
                        u.install_on_next_start(&mut self.st);
                    }
                }
                Command::WantStats(b) => self.set_stats(b),
                Command::SetAutostart(on) => {
                    if (services::login::status() == Login::On) != on {
                        self.toggle_login();
                    }
                    self.st.ui.autostart = Some(services::login::status() == Login::On);
                    self.refresh_menu();
                }
                Command::Phone(c) => self.phone_cmd(c),
                // Paired phones come to the Mac in a later slice (its Shelf
                // shows no Pair a phone yet).
                Command::Pair(_) => {}
                Command::Oyenza(c) => self.oyenza(c),
                Command::GetCities(file) => services::cities::fetch(file, self.sink.clone()),
                Command::Download(c) => self.download_cmd(c),
                // Notifications is a Windows add-on: a Mac can't read other apps' notifications.
                Command::Notify(_) => {}
                Command::OpenSettings => self.show_settings(),
                Command::Usage(c) => self.usage_cmd(c),
                Command::Ielts(c) => self.ielts_cmd(c),
                Command::Notes(c) => self.notes_cmd(c),
            }
        }
        self.sync_phone_offer();
    }

    // ------------------------------------------------------------ AI usage

    /// The AI tab's worker reads while the tab is on screen, or every few
    /// minutes for the person who switched on its heads-up notices; both rest
    /// while nobody can see the screen, the notices also on Low Power Mode.
    /// Its thread starts the first time either wants it.
    fn set_usage_watch(&mut self) {
        let here = !(self.away.0 || self.away.1);
        let open = here && self.mode == Mode::Expanded(PageKind::Ai);
        // A keychain read may bring up macOS's prompt only while the tab is
        // on screen; what it read stays while the notices are switched on,
        // resting or not, so they go on once someone is back
        // (services::keychain). Told before the worker; nothing while it
        // stays the same.
        let notices = self.st.settings.usage.notices && self.st.ai_usage_on();
        services::keychain::set_watch(open, notices);
        // The smoke run shows made-up readings (and checks the keychain on
        // its own): nothing is read, even from inside a step.
        if self.smoke_run {
            return;
        }
        let w = services::usage::Watch {
            open,
            notices: here && notices && !self.st.power.saver,
            near_pct: self.st.settings.usage.near_pct,
            use_24h: self.st.settings.use_24h,
            hidden: services::usage::picked(&self.st.settings.usage.hidden),
            added: services::usage::picked(&self.st.settings.usage.added),
        };
        // Already told: nothing to do, every frame.
        if w == self.usage_watch {
            return;
        }
        self.usage_watch = w;
        if self.usage.is_none() && (w.open || w.notices) {
            self.start_usage();
        }
        if let Some(s) = &self.usage {
            s.set_watch(w);
        }
    }

    fn start_usage(&mut self) {
        match services::usage::UsageService::start(self.sink.clone()) {
            Ok(s) => self.usage = Some(s),
            Err(e) => pwarn!("service usage: unavailable ({e})"),
        }
    }

    /// Hide and Show change the AI tab's settings; the rest is its worker's
    /// (started by the first one if need be).
    fn usage_cmd(&mut self, c: UsageCmd) {
        match c {
            UsageCmd::Hide(id) | UsageCmd::Show(id) => {
                let u = &mut self.st.settings.usage;
                u.hidden.retain(|k| k != id.key());
                u.added.retain(|k| k != id.key());
                let list = if matches!(c, UsageCmd::Show(_)) { &mut u.added } else { &mut u.hidden };
                list.push(id.key().into());
                let before = self.saved_settings.clone();
                self.settings_changed(&before);
                self.save_settings();
            }
            c => {
                // The person asked: the keychain may ask macOS again, even after a no.
                if matches!(c, UsageCmd::Refresh) {
                    services::keychain::ask_again();
                }
                if self.usage.is_none() {
                    self.start_usage();
                }
                if let Some(s) = &self.usage {
                    s.command(c);
                }
            }
        }
    }

    /// What the AI tab's worker found goes into `st.usage`. Its heads-up
    /// notices wait their turn for the island (`tick` puts them up one at a
    /// time once it is free); the frame `on_event` asks for looks at once.
    fn on_usage(&mut self, ev: services::usage::UsageEvent) {
        match ev {
            services::usage::UsageEvent::Alerts(alerts) => self.st.hold_usage_alerts(alerts),
            ev => self.st.usage.apply(ev),
        }
    }

    // ------------------------------------------------------------ Oyenza

    /// How the Oyenza worker should pace itself: in use (unlocked, displays
    /// awake) and the power source.
    fn oyenza_activity(&self) -> services::oyenza::Activity {
        let p = self.st.power;
        services::oyenza::Activity {
            in_use: !self.away.0 && !self.away.1,
            on_ac: p.on_ac || !p.has_battery,
            saver: p.saver,
            watching: self.oyenza_watch,
            today: self.today_watch,
            health: self.st.health_on(),
        }
    }

    /// The Oyenza page came on screen or went: the worker keeps its list live only meanwhile.
    fn set_oyenza_watch(&mut self, on: bool) {
        if on != self.oyenza_watch {
            self.oyenza_watch = on;
            self.tell_oyenza_activity();
        }
    }

    /// The Stocks page asks oyenza.trade for prices only while it is on
    /// screen and someone is at the Mac (`pages::stocks::watch`); the worker
    /// starts the first time it opens.
    fn set_stocks_watch(&mut self) {
        let away = self.away.0 || self.away.1;
        let open = self.mode == Mode::Expanded(PageKind::Stocks) && !away;
        // Closed, and the worker already told so: nothing to do, every frame.
        if !open && !self.stocks_open {
            return;
        }
        self.stocks_open = open;
        let w = pages::stocks::watch(&self.st, open);
        if self.stocks.is_none() && w.open {
            match services::stocks::StocksService::start(self.sink.clone()) {
                Ok(s) => self.stocks = Some(s),
                Err(e) => pwarn!("service stocks: unavailable ({e})"),
            }
        }
        if let Some(s) = &self.stocks {
            s.set_watch(w);
        }
    }

    /// The Today page came on screen or went: the worker asks for the day only meanwhile.
    fn set_today_watch(&mut self, on: bool) {
        if on != self.today_watch {
            self.today_watch = on;
            self.tell_oyenza_activity();
        }
    }

    /// The Health page came on screen: the steps from the phone, now (unless
    /// just asked for). Never signed in: nothing starts.
    fn set_health_shown(&mut self, on: bool) {
        if on != self.health_shown {
            self.health_shown = on;
            if let (true, Some(o)) = (on, &self.oyenza) {
                o.send(OyenzaCmd::RefreshHealth);
            }
        }
    }

    /// The IELTS, Notes, Add-ons or AI page came on screen: whether the account has
    /// Studio Pro, now (unless just asked). Never signed in: nothing starts.
    fn set_pro_shown(&mut self, on: bool) {
        if on != self.pro_shown {
            self.pro_shown = on;
            if let (true, Some(o)) = (on, &self.oyenza) {
                o.send(OyenzaCmd::CheckPro);
            }
        }
    }

    fn tell_oyenza_activity(&self) {
        if let Some(o) = &self.oyenza {
            o.set_activity(self.oyenza_activity());
        }
    }

    fn start_oyenza(&mut self) {
        match services::oyenza::OyenzaService::start(self.sink.clone(), self.oyenza_activity()) {
            Ok(o) => self.oyenza = Some(o),
            Err(e) => pwarn!("oyenza: unavailable ({e})"),
        }
    }

    /// A sign-in, cancel, disconnect, note or undo for the worker (started by the first one).
    fn oyenza(&mut self, c: OyenzaCmd) {
        if self.oyenza.is_none() {
            self.start_oyenza();
        }
        if let Some(o) = &self.oyenza {
            o.send(c);
        }
    }

    fn on_oyenza(&mut self, ev: OyenzaEvent) {
        let now = self.st.now;
        let link_before = self.st.oyenza.link.clone();
        let pro_before = self.st.studio_pro() == Some(true);
        match ev {
            OyenzaEvent::Restored { account } => {
                self.st.oyenza.link = OyenzaLink::Connected { account };
                self.ask_pro();
            }
            OyenzaEvent::Connecting { code, url, expires_in_s } => {
                self.st.oyenza.link = OyenzaLink::Connecting { code, url, until: now + expires_in_s as f64 };
                // Keep the code on screen while the person goes to oyenza.app.
                if self.st.oyenza.pinned_before.is_none() {
                    self.st.oyenza.pinned_before = Some(self.st.pinned);
                }
                self.st.pinned = true;
                self.set_page(PageKind::Oyenza);
                self.expand();
            }
            OyenzaEvent::Connected { account } => {
                self.end_sign_in();
                self.st.notify(Icon::Check, palette::GREEN, "Connected to Oyenza", format!("as {account}"), 6.0, Some(NoticeAction::OpenPage(PageKind::Oyenza)));
                self.st.oyenza.link = OyenzaLink::Connected { account };
                self.ask_pro();
                // Signed in from the Today page: back to it, where the day comes in.
                if std::mem::take(&mut self.st.oyenza.from_today) {
                    self.st.page = PageKind::Today;
                    self.expand();
                }
            }
            OyenzaEvent::ConnectFailed(code) => {
                self.st.oyenza.from_today = false;
                self.end_sign_in();
                self.st.oyenza.link = OyenzaLink::Off;
                let (title, subtitle) = oyenza::connect_failure_text(&code);
                self.st.notify(Icon::Unlink, palette::ORANGE, title, subtitle, 6.0, None);
            }
            OyenzaEvent::ConnectCancelled => {
                self.st.oyenza.from_today = false;
                self.end_sign_in();
                self.st.oyenza.link = OyenzaLink::Off;
            }
            OyenzaEvent::Money { arrived } => {
                let o = &mut self.st.oyenza;
                o.updated_unix = Some(self.st.unix);
                let fresh = oyenza::unseen(&mut o.shown, &arrived);
                if let Some(n) = oyenza::money_notice(&fresh) {
                    let (icon, color) = match n.flow {
                        Some(oyenza::Flow::In) => (Icon::MoneyIn, palette::GREEN),
                        Some(oyenza::Flow::Out) => (Icon::MoneyOut, palette::BLUE),
                        _ => (Icon::Wallet, palette::BLUE),
                    };
                    self.oyenza_notice(icon, color, n.title, n.shown, Some(n.hidden));
                }
            }
            OyenzaEvent::Activity(a) => {
                let o = &mut self.st.oyenza;
                o.seen.note(&a.days, now);
                o.activity = Some(a);
                o.updated_unix = Some(self.st.unix);
            }
            OyenzaEvent::ActivityChecked => self.st.oyenza.updated_unix = Some(self.st.unix),
            OyenzaEvent::Bills { today, bills } => {
                let day = if today.is_empty() { self.st.day_key() } else { today };
                self.st.oyenza.bills = bills;
                self.st.oyenza.bills_today = day.clone();
                self.st.oyenza.updated_unix = Some(self.st.unix);
                self.remind_bills(&day);
            }
            OyenzaEvent::Day(day) => {
                let o = &mut self.st.oyenza;
                o.agenda = Some(day);
                o.agenda_unix = Some(self.st.unix);
                o.agenda_state = crate::state::AgendaState::Ready;
            }
            OyenzaEvent::DayUnavailable => {
                self.st.oyenza.agenda = None;
                self.st.oyenza.agenda_state = crate::state::AgendaState::Unavailable;
            }
            OyenzaEvent::DayFailed => self.st.oyenza.agenda_state = crate::state::AgendaState::Failed,
            OyenzaEvent::Pro(pro) => self.st.oyenza.pro = Some(pro),
            // Steps asked for before Health was switched off stay out.
            OyenzaEvent::Health(next) if self.st.health_on() => {
                if let Some(steps) = self.st.take_health(next) {
                    let notice = pages::health::goal_notice(steps, now + oyenza::NOTICE_S);
                    self.st.show_or_hold(notice, self.fullscreen_hidden);
                }
            }
            OyenzaEvent::Health(_) => {}
            OyenzaEvent::NoteSaved(saved) => {
                let o = &mut self.st.oyenza;
                o.saving = false;
                o.input.clear();
                o.error = None;
                o.saved = Some((saved, now + oyenza::UNDO_S));
            }
            OyenzaEvent::NoteFailed { text, code } => {
                let o = &mut self.st.oyenza;
                o.saving = false;
                if o.input.trim().is_empty() {
                    o.input = text;
                }
                o.error = Some(oyenza::note_error_text(&code).into());
            }
            OyenzaEvent::Undone => self.st.oyenza.flash = Some(("Taken back".into(), now + 3.0)),
            OyenzaEvent::UndoFailed(code) => {
                let line = if code == "too_late" { "Too late to undo here. Change it in oyenza.app" } else { "Couldn't undo. Change it in oyenza.app" };
                self.st.oyenza.flash = Some((line.into(), now + 5.0));
            }
            OyenzaEvent::Disconnected { by_server } => {
                self.end_sign_in();
                self.st.oyenza = crate::state::OyenzaState::default();
                self.st.health = None;
                // Signed out: an IELTS session ends, and the ladder was the account's.
                self.ielts_off();
                let (title, subtitle) =
                    if by_server { ("Oyenza disconnected", "Sign in again in Settings") } else { ("Disconnected from Oyenza", "Sign in again any time in Settings") };
                self.st.notify(Icon::Unlink, palette::TEXT_DIM, title, subtitle, 6.0, None);
            }
        }
        // The Oyenza tab came or went: the menu changes with it, and the
        // window makes room for its page (or no longer has to).
        if self.st.oyenza.link != link_before {
            self.refresh_menu();
            self.layout_surface();
        }
        if (self.st.studio_pro() == Some(true)) != pro_before {
            self.pro_changed();
        }
    }

    /// Signed in (at start, or just now) with the Downloader switched on:
    /// whether the account has Studio Pro, now, so its tab doesn't wait for
    /// the Add-ons page to open (`pages::addons::pro_wanted`).
    fn ask_pro(&self) {
        if let (true, Some(o)) = (pages::addons::pro_wanted(&self.st), &self.oyenza) {
            o.send(OyenzaCmd::CheckPro);
        }
    }

    /// Studio Pro came, or went (the server's word, or signing out): the
    /// Downloader's downloads stop as it goes, and its files come with it
    /// (`AddonService::set_pro`). Its tab follows by itself (`downloader_on`),
    /// and its page on screen leaves for Add-ons (`tick`).
    fn pro_changed(&mut self) {
        let pro = self.st.studio_pro() == Some(true);
        if !pro {
            self.downloads_off();
        }
        if let Some(a) = self.addons.as_ref() {
            a.set_pro(pro);
        }
    }

    /// The code is gone (signed in, refused, cancelled): the island stops
    /// staying open for it.
    fn end_sign_in(&mut self) {
        if let Some(p) = self.st.oyenza.pinned_before.take() {
            self.st.pinned = p;
            if !p {
                self.maybe_schedule_collapse();
            }
        }
    }

    /// A money or bill notice. Its sum waits for Show unless the menu's
    /// "Show amounts on the island" is on (`hidden` None: nothing to hide).
    /// While a full-screen app hides the island it waits, and shows when the
    /// island is back if it isn't old by then.
    fn oyenza_notice(&mut self, icon: Icon, color: Color, title: String, shown: String, hidden: Option<String>) {
        let now = self.st.now;
        let hide = hidden.is_some() && !self.st.settings.oyenza_show_amounts;
        let notice = Notice {
            icon,
            color,
            title,
            title_dim: String::new(),
            subtitle: if hide { hidden.unwrap_or_default() } else { shown.clone() },
            until: now + oyenza::NOTICE_S,
            action: Some(NoticeAction::OpenPage(PageKind::Oyenza)),
            inline: hide.then_some(InlineAction::ShowAmount),
            reveal: hide.then_some(shown),
        };
        if self.fullscreen_hidden {
            self.st.oyenza.held = Some((notice, now));
        } else {
            self.st.notice = Some(notice);
        }
    }

    fn show_held_notice(&mut self, now: f64) {
        if let Some((mut n, at)) = self.st.oyenza.held.take() {
            if now - at <= oyenza::HELD_MAX_S {
                n.until = now + oyenza::NOTICE_S;
                self.st.notice = Some(n);
            }
        }
    }

    /// One reminder per bill, the day before it (or on the day, if the Mac was
    /// off), from the morning on; the rest come with the next look.
    fn remind_bills(&mut self, today: &str) {
        let st = &mut self.st;
        oyenza::prune_noticed(&mut st.store.oyenza_noticed, today);
        if st.local.hour < oyenza::BILL_HOUR {
            return;
        }
        let Some(b) = oyenza::bills_to_remind(&st.oyenza.bills, today, &st.store.oyenza_noticed).first().map(|b| (*b).clone()) else { return };
        st.store.oyenza_noticed.push(oyenza::notice_key(&b));
        st.save();
        let (shown, hidden) = oyenza::bill_subtitles(&b);
        let icon = if b.is_card() { Icon::Card } else { Icon::Calendar };
        self.oyenza_notice(icon, palette::ORANGE, oyenza::bill_title(&b, today), shown, hidden);
    }

    // ------------------------------------------------------------ phone drop

    /// The QR code waits for a phone, or a phone waits for an answer (Shelf
    /// page only), or a reading is under way (Script page only).
    fn phone_holds(&self) -> bool {
        self.st.page_holds_island()
    }

    fn phone_cmd(&mut self, c: PhoneCmd) {
        match c {
            PhoneCmd::Open => self.open_phone(),
            PhoneCmd::Close => self.close_phone(),
            PhoneCmd::Answer { id, accept } => {
                if let Some(svc) = &self.phone {
                    svc.answer(id, accept);
                }
                let until = self.st.now + pages::shelf::PHONE_OUTCOME_S;
                if let Some(pd) = self.st.phone.as_mut() {
                    if let Some(a) = pd.ask.take_if(|a| a.id == id) {
                        if accept {
                            pd.transfer = Some(PhoneTransfer { id, from: a.from, file: 0, files: a.files.len(), done: 0, total: a.total });
                        } else {
                            pd.outcome = Some((format!("Declined {} from {}", files_label(a.files.len()), a.from), false, until));
                        }
                    }
                }
                self.maybe_schedule_collapse();
            }
        }
    }

    fn open_phone(&mut self) {
        if let Some(old) = self.phone.take() {
            old.stop();
        }
        let mut pd = PhoneDrop::default();
        let offer = self.st.store.shelf.paths();
        match services::phonedrop::PhoneDrop::start(self.sink.clone(), offer.iter().map(PathBuf::from).collect()) {
            Ok((svc, url)) => {
                pd.qr = QrMatrix::encode(&url);
                pd.url = url;
                self.phone_offer = offer;
                self.phone = Some(svc);
            }
            Err(e) => {
                pwarn!("phone drop: {e}");
                pd.error = Some(e);
            }
        }
        self.st.phone = Some(pd);
        self.st.page = PageKind::Shelf;
        self.expand();
    }

    fn close_phone(&mut self) {
        if let Some(svc) = self.phone.take() {
            svc.stop();
        }
        self.st.phone = None;
        self.phone_offer.clear();
        self.maybe_schedule_collapse();
        self.request_frame();
    }

    /// Minute tick: nobody has used the link for a while, so close it.
    fn close_idle_phone(&mut self) {
        let idle = self.phone.as_ref().is_some_and(|svc| !svc.busy() && svc.idle_secs() >= PHONE_IDLE_S);
        let quiet = self.st.phone.as_ref().is_some_and(|p| p.ask.is_none() && p.transfer.is_none());
        if idle && quiet {
            pinfo!("phone drop: closed after {:.0} minutes without a phone", PHONE_IDLE_S / 60.0);
            self.close_phone();
        }
    }

    /// Keep the files a phone can save in step with the Shelf.
    fn sync_phone_offer(&mut self) {
        let Some(svc) = &self.phone else { return };
        let paths = self.st.store.shelf.paths();
        if paths != self.phone_offer {
            svc.set_offer(paths.iter().map(PathBuf::from).collect());
            self.phone_offer = paths;
        }
    }

    fn on_phone(&mut self, e: PhoneEvent) {
        let now = self.st.now;
        let until = now + pages::shelf::PHONE_OUTCOME_S;
        let Some(pd) = self.st.phone.as_mut() else { return };
        match e {
            PhoneEvent::Visit { from } => {
                pd.visitor = Some(from);
                self.maybe_schedule_collapse();
            }
            PhoneEvent::Ask(a) => {
                pd.outcome = None;
                pd.visitor.get_or_insert_with(|| a.from.clone());
                let files: Vec<(String, u64)> = a.files.iter().map(|f| (f.name.clone(), f.size)).collect();
                pinfo!("phone drop: {} asks to send {}", a.from, files_label(files.len()));
                pd.ask = Some(PhoneAsk { id: a.id, from: a.from.clone(), total: a.total(), files });
                self.st.page = PageKind::Shelf;
                self.expand();
                self.st.chime();
            }
            PhoneEvent::AskEnded { id } => {
                if let Some(a) = pd.ask.take_if(|a| a.id == id) {
                    pd.outcome = Some((format!("{} stopped waiting", a.from), false, until));
                }
                self.maybe_schedule_collapse();
            }
            PhoneEvent::Progress { id, file, files, done, total } => match pd.transfer.as_mut() {
                Some(t) if t.id == id => {
                    t.file = file;
                    t.files = files;
                    t.done = done;
                    t.total = total;
                }
                _ => {
                    let from = pd.visitor.clone().unwrap_or_else(|| "Phone".into());
                    pd.transfer = Some(PhoneTransfer { id, from, file, files, done, total });
                }
            },
            PhoneEvent::Received { from, paths, .. } => {
                pd.transfer = None;
                let n = paths.len();
                let title = format!("{} from {from} {} on the Shelf", files_label(n), if n == 1 { "is" } else { "are" });
                pd.outcome = Some((title.clone(), true, until));
                let added: Vec<String> = paths.iter().map(|p| p.to_string_lossy().into_owned()).collect();
                self.st.store.shelf.add_paths(&added, self.st.unix);
                for p in added {
                    self.st.cmds.push(Command::LoadThumb(p));
                }
                self.st.save();
                pinfo!("phone drop: {} from {from}", files_label(n));
                if !self.expanded {
                    self.st.notify(Icon::Phone, palette::GREEN, title, "Open the Shelf to see them", 6.0, Some(NoticeAction::OpenPage(PageKind::Shelf)));
                }
                self.st.chime();
                self.maybe_schedule_collapse();
            }
            PhoneEvent::Failed { from, reason, detail, .. } => {
                pd.transfer = None;
                pd.outcome = Some((format!("Nothing kept from {from}. {reason}."), false, until));
                pwarn!("phone drop: transfer from {from} failed: {reason} {detail}");
                self.maybe_schedule_collapse();
            }
        }
    }

    // ------------------------------------------------------------ frames

    fn refresh_time(&mut self) {
        self.st.now = clock::mono();
        self.st.local = clock::local_now();
        self.st.unix = clock::unix_now();
    }

    fn tick(&mut self) {
        let now = self.st.now;
        if let Some(h) = &self.st.hud {
            if now >= h.until {
                self.st.hud = None;
            }
        }
        if let Some(n) = &self.st.notice {
            if !self.expanded && now >= n.until {
                self.st.notice = None;
            }
        }
        // A new version's notice (or "Updated to") waits for the island to be free.
        let free = !(self.away.0 || self.away.1) && !self.expanded && self.st.notice.is_none();
        if self.updater.as_mut().is_some_and(|u| u.announce(&mut self.st, free)) {
            self.request_frame();
        }
        // The AI tab's heads-up notices wait the same way, one at a time, and
        // while a full-screen app hides the island.
        if self.st.show_usage_notice(free && !self.fullscreen_hidden, self.expanded && self.st.page == PageKind::Ai) {
            self.request_frame();
        }
        if let Some(ended) = self.st.pomodoro.tick(now) {
            pages::focus::on_phase_ended(&mut self.st, ended);
        }
        // The Script page: a reading pauses while its page isn't on screen,
        // and the island may close once nothing holds it. Whether Record
        // shows is asked as the page comes on screen.
        let shown = self.expanded && self.st.page == PageKind::Script && !self.away.0 && !self.away.1;
        if shown && !self.script_shown {
            self.st.recorder = services::recorder::installed();
        }
        self.script_shown = shown;
        if !shown && self.st.script.playing() {
            self.st.script.pause(now);
        }
        let held = self.st.script_holds_island();
        if self.script_held && !held {
            self.maybe_schedule_collapse();
        }
        self.script_held = held;
        self.prayer_tick();
        // Caffeine's reminder before last call waits for the island the same
        // way, behind a prayer's notice, which doesn't wait.
        let here = !(self.away.0 || self.away.1) && !self.expanded && !self.fullscreen_hidden;
        if self.last_call.tick(&mut self.st, here) {
            self.request_frame();
        }
        self.ielts_tick();
        self.notes_tick();
        self.check_recorder_alive(false);
        // Prayer times, System, Health, Stocks, Screen recorder, AI usage, IELTS
        // or Downloader switched off: its tab is gone.
        let gone = match self.st.page {
            PageKind::Prayer => !self.st.prayer_on(),
            PageKind::System => !self.st.system_on(),
            PageKind::Health => !self.st.health_on(),
            PageKind::Stocks => !self.st.stocks_on(),
            PageKind::Caffeine => !self.st.caffeine_on(),
            PageKind::Record => !self.st.record_on(),
            PageKind::Ielts => !self.st.ielts_on(),
            PageKind::Downloads => !self.st.downloader_on(),
            PageKind::Notes => !self.st.notes_on(),
            PageKind::Ai => !self.st.ai_usage_on(),
            _ => false,
        };
        if gone {
            self.st.page = PageKind::Addons;
        }
    }

    /// Step the island to the frame the display shows next. Returns the part
    /// of the view to redraw.
    fn begin_frame(&mut self, timestamp: f64, target: f64) -> Option<Rect> {
        // Stamp the frame with the refresh it will be shown on, so every
        // animation step is a whole number of refresh periods.
        let period = (target - timestamp).clamp(1.0 / 240.0, 1.0 / 24.0);
        let mono = clock::mono();
        let anim_t = (mono + period).max(self.last_frame_t);
        let resumed = self.last_frame_t == 0.0 || anim_t - self.last_frame_t > 0.25;
        let mut dt = if resumed { period } else { anim_t - self.last_frame_t };
        self.last_frame_t = anim_t;
        self.refresh_time();
        self.st.now = self.st.now.max(anim_t);
        self.tick();
        let now = self.st.now;

        let target_mode = self.target_mode();
        let mut retarget = false;
        if target_mode != self.mode {
            let new_content = activities::content_key(&target_mode) != activities::content_key(&self.mode);
            if new_content {
                self.outgoing = Some((self.mode, now, self.island.target()));
            }
            if let (Mode::Expanded(a), Mode::Expanded(b)) = (self.mode, target_mode) {
                if a != b {
                    let dir = if b.tab_index() > a.tab_index() { 1.0 } else { -1.0 };
                    self.page_anim = Some((a, now, dir));
                }
            }
            self.motion_name = motion_name(&self.mode, &target_mode);
            let g = self.geom_for(&target_mode);
            self.island.set_target(g, now, new_content);
            self.mode = target_mode;
            retarget = true;
            if target_mode == Mode::Expanded(PageKind::Downloads) {
                self.downloads_page_shown();
            }
        } else {
            let g = self.geom_for(&self.mode);
            if g != self.island.target() {
                if self.island.settled() {
                    self.motion_name = "resize";
                }
                self.island.set_target(g, now, false);
                retarget = true;
            }
        }
        if retarget {
            dt = dt.min(period);
        }
        let dt = dt.clamp(0.0, 0.05) as f32;
        // Today's tiles need the readings only while they show (signed out it has the sign-in card, signed in the day).
        self.set_stats(self.mode == Mode::Expanded(PageKind::Today) && pages::today::shows_tiles(&self.st));
        self.set_sysmon(self.mode == Mode::Expanded(PageKind::System));
        self.set_oyenza_watch(self.mode == Mode::Expanded(PageKind::Oyenza));
        self.set_today_watch(self.mode == Mode::Expanded(PageKind::Today));
        self.set_health_shown(self.mode == Mode::Expanded(PageKind::Health));
        self.set_pro_shown(matches!(self.mode, Mode::Expanded(PageKind::Ielts | PageKind::Notes | PageKind::Addons | PageKind::Ai)));
        self.set_stocks_watch();
        self.set_usage_watch();
        // The Pill theme floats the island below the top edge (below the menu
        // bar for what hangs under a notch).
        self.island.set_floating(self.gap_target(&self.mode));
        self.island.step(dt, now);
        // Where the island was dragged along the top edge: the window for
        // that spot, and the island in it for this frame's outline.
        self.sync_spot();
        self.place_island();
        // The island let go of the notch or docked again under a pointer that
        // didn't move: take the mouse there, or let it through, for where the
        // island is now (the smoke run moves its own pointer).
        if self.island.floating() != self.was_floating {
            self.was_floating = self.island.floating();
            if self.smoke.is_none() {
                if let Some((x, y)) = window::pointer() {
                    self.on_pointer(Point::new(x, y));
                }
            }
        }
        self.ensure_room();
        self.note_motion(retarget, mono, period, dt as f64);
        // macOS's glass follows the island's outline, set before the repaint.
        let glass_at = (self.look().material == Material::Glass)
            .then(|| glass::shape(self.island.body_rect_at(self.cx), self.island.current().r, self.screen.notch, self.island_hidden()))
            .flatten();
        glass::show(glass_at);

        let canvas_r = self.island.canvas_rect_at(self.cx).inset(-2.0, -2.0);
        let full = Rect::new(0.0, 0.0, self.win.1, self.surface.1);
        // Floating at rest, only the content changes (the equalizer, a line,
        // the clock): redraw inside the body, and the shadow and hairline
        // around it stay as drawn. Whole DIPs and one more, so no pixel on its
        // edge is half redrawn. Anything else redraws the canvas.
        let still = self.island.floating() && self.island.settled() && self.outgoing.is_none() && self.page_anim.is_none() && self.prev_canvas == Some(canvas_r);
        let dirty = if still {
            let b = self.island.body_rect_at(self.cx).inset(-1.0, -1.0);
            let (x0, y0) = (b.x.floor(), b.y.floor());
            Rect::new(x0, y0, b.right().ceil() - x0, b.bottom().ceil() - y0)
        } else {
            union_rect(self.prev_canvas.unwrap_or(full), canvas_r)
        };
        self.prev_canvas = Some(canvas_r);
        Some(dirty)
    }

    /// Draw the island (called from the view's drawRect).
    fn draw(&mut self, ctx: &cairo::Context, dirty: Rect) {
        let started = self.smoke.is_some().then(std::time::Instant::now);
        // (The window clears the part it redraws before this runs.)
        let now = self.st.now;
        let body = self.island.body_rect_at(self.cx);
        let geom = self.island.current();
        let content_alpha = self.island.content_alpha();
        let morphing = !self.island.settled() || self.outgoing.is_some();
        let mode = self.mode;
        let notch = self.screen.notch;
        let transition = self.page_anim.and_then(|(from, t0, dir)| {
            let t = ((now - t0) / PAGE_SWITCH) as f32;
            (t < 1.0).then_some(pages::PageTransition { from, t, dir })
        });
        if transition.is_none() {
            self.page_anim = None;
        }
        // Pages lay out at their final size, centred on the morphing outline,
        // so the header and the page body don't slide with the edges.
        let lay = match mode {
            Mode::Expanded(_) => {
                let tgt = self.island.target();
                Rect::new(body.center().x - tgt.w / 2.0, body.y, tgt.w, tgt.h)
            }
            _ => body,
        };
        let shoulder = notch.map_or(SHOULDER, |n| notch::shoulder(n, geom.w));
        let hidden = self.island_hidden();
        let look = self.look();
        // The Pill theme's island away from the edge, and how far.
        let (floating, detach) = (self.island.floating(), notch::detach(self.island.top(), notch));
        // The smoke run's pretend notch (CI's Macs have none), painted where a
        // MacBook's camera hides the island, so its pictures show what one shows.
        let pretend_notch = notch.filter(|_| self.smoke.is_some() && window::faking_notch()).map(|n| Rect::new(self.notch_cx - n.w / 2.0, -12.0, n.w, n.h + 12.0));
        self.gfx.set_look(look);
        let mut hits = std::mem::take(&mut self.hits);
        hits.clear();
        let mut body_s = 0.0;
        let (repaint, anim, focus, live) = {
            let mut canvas = self.gfx.canvas(ctx);
            let body_started = started.map(|_| std::time::Instant::now());
            if look.material == Material::Glass {
                glass::draw_body(&mut canvas, body, geom.r, shoulder, notch, hidden, false);
            } else {
                let border = if hidden { None } else { Some(canvas.look().border) };
                if floating {
                    // Hidden until hover, the floating island fades out as it nears
                    // its sliver (one below the edge would show); the pointer test
                    // takes the mouse there, not pixels. Inside a notch it stays black.
                    let alpha = if hidden { ((geom.h - HIDDEN_SLIVER) / HIDDEN_FADE).clamp(0.0, 1.0) } else { 1.0 };
                    canvas.with_alpha(alpha, |c| notch::draw_pill_body(c, body, geom.r, shoulder, detach, palette::ISLAND, border));
                } else {
                    canvas.notch(body, geom.r, shoulder, palette::ISLAND, border);
                }
            }
            body_s = body_started.map_or(0.0, |t| t.elapsed().as_secs_f64());
            // Content scales about the top centre, where the island hangs
            // (floating, about the middle of the pill end of the morph).
            let pivot = if floating { pill::motion::pivot(body, self.island.target()) } else { Point::new(body.center().x, body.y) };
            if morphing {
                canvas.clip(body);
                if floating {
                    canvas.push_outline_mask(&notch::pill_outline(body, geom.r, shoulder, detach));
                } else {
                    canvas.push_shape_mask(body, geom.r, shoulder);
                }
            }
            // Outgoing content: at its own (old) size, shrinking with the
            // outline, fading out on a smoothstep. Ghost input: no clicks.
            if let Some((m, t0, g)) = self.outgoing {
                let t = ((now - t0) / OUTGOING_FADE) as f32;
                if t >= 1.0 {
                    self.outgoing = None;
                } else {
                    let old_body = Rect::new(body.center().x - g.w / 2.0, body.y, g.w, g.h);
                    let alpha = 1.0 - t * t * (3.0 - 2.0 * t);
                    let shrink = if floating { pill::motion::ghost_scale(geom, g, GHOST_MIN_SCALE) } else { (geom.w / g.w.max(1.0)).clamp(GHOST_MIN_SCALE, 1.0) };
                    let xf = scale_about(pivot, shrink);
                    let st = &mut self.st;
                    canvas.layered(old_body, alpha, xf, |c| {
                        let mut ghost_input = Input::default();
                        let mut ghost_hits = Vec::new();
                        draw_content(c, &mut ghost_input, &mut ghost_hits, st, m, old_body, old_body, None, now, notch);
                    });
                }
            }
            // Incoming content settles down from the bezel as it fades in.
            let out = if content_alpha < 1.0 {
                let grow = scale_about(pivot, CONTENT_SCALE_FROM + (1.0 - CONTENT_SCALE_FROM) * content_alpha);
                let drop_by = if floating { pill::motion::CONTENT_DROP } else { CONTENT_DROP };
                let xf = grow * Matrix3x2::translation(0.0, -drop_by * (1.0 - content_alpha));
                let (input, st) = (&mut self.input, &mut self.st);
                canvas.layered(union_rect(lay, body), content_alpha, xf, |c| draw_content(c, input, &mut hits, st, mode, lay, body, transition, now, notch))
            } else {
                draw_content(&mut canvas, &mut self.input, &mut hits, &mut self.st, mode, lay, body, transition, now, notch)
            };
            if morphing {
                canvas.pop_shape_mask();
                canvas.unclip();
            }
            if let Some(r) = pretend_notch {
                canvas.unthemed(|c| c.fill_rrect(r, 10.0, Color::black(1.0)));
            }
            out
        };
        self.hits = hits;
        self.frames_drawn += 1;
        if let Some(t) = started.filter(|_| !morphing) {
            self.cost.frames += 1;
            self.cost.draw += t.elapsed().as_secs_f64();
            self.cost.body += body_s;
        }

        // Unconsumed wheel over the header switches pages, one per whole notch.
        let wheel_left = self.input.wheel;
        if let Mode::Expanded(p) = self.mode {
            let top = body.y + self.strip();
            let over_header = self.input.mouse.is_some_and(|m| m.y < top + pages::HEADER_H);
            if wheel_left != 0.0 && over_header {
                if now - self.wheel_t > 0.25 || wheel_left.signum() != self.wheel_acc.signum() {
                    self.wheel_acc = 0.0;
                }
                self.wheel_t = now;
                self.wheel_acc += wheel_left;
                if self.wheel_acc.abs() >= 1.0 && now - self.page_switch_t > 0.3 {
                    let next = pages::step_tab(p, &self.st, self.wheel_acc < 0.0);
                    self.st.cmds.push(Command::SetPage(next));
                    self.wheel_acc = 0.0;
                    self.page_switch_t = now;
                }
            }
        }
        self.input.end_frame();
        self.drawn = Drawn { repaint, anim, focus, live };
    }

    fn end_frame(&mut self) {
        // Where the island is now: the part of the window that keeps taking
        // input while clicks pass through (ready before a drag starts).
        window::set_rest_rect(if self.expanded { self.island.canvas_rect_at(self.cx) } else { self.island.hover_rect_at(self.cx) });
        let d = std::mem::take(&mut self.drawn);
        match d.focus {
            Some(true) => self.focus_text(),
            Some(false) => self.blur_text(),
            None => {}
        }
        self.run_commands();
        if self.settings_ui.as_ref().is_some_and(|s| s.view.dirty) {
            settings_host::redraw();
        }
        let moving = !self.island.settled()
            || d.anim
            || d.repaint
            || !self.st.cmds.is_empty()
            || self.outgoing.is_some()
            || self.page_anim.is_some();
        let live = activities::is_live(&self.mode, &self.st) || d.live;
        window::set_frames(moving || live);
        self.schedule_wake();
    }

    /// Log how smoothly the first morphs ran (frames, hitches), as on Windows.
    fn note_motion(&mut self, retarget: bool, t: f64, period: f64, dt: f64) {
        let moving = !self.island.settled();
        if retarget || !moving {
            if let Some(mut m) = self.motion.take() {
                if !moving {
                    m.frame(t);
                }
                if m.frames >= 4 && self.motions_logged < 20 {
                    pinfo!("{} (cairo)", m.summary());
                    self.motions_logged += 1;
                }
            }
        }
        if moving {
            match self.motion.as_mut() {
                Some(m) => m.frame(t),
                None => self.motion = Some(MotionStats::begin(self.motion_name, t, period, dt)),
            }
        }
    }

    // ------------------------------------------------------------ smoke test (CI)

    /// `--smoke <dir>`: walk the real window through a few states. At each
    /// one, once the island rests, write `ready-<n>-<name>.txt` (the window's
    /// screen rectangle) and wait for CI's screenshot (`shot-<n>-<name>.done`).
    fn smoke_step(&mut self) {
    }

    fn smoke_apply(&mut self, name: &str) {
        let _ = name;
    }

    /// A step's own condition to wait for before its picture (data from a
    /// service arriving), on top of the island resting.
    fn smoke_ready(&self, name: &str, waited: f64) -> bool {
        let _ = (name, waited);
        true
    }

    /// Where Diorama's glass ball is on the resting pill, window DIPs: the
    /// house end by day, the tree end at night.
    fn smoke_ball(&self) -> Option<Point> {
        None
    }

    /// A press on the closed island, a move `dx` DIPs sideways and the
    /// release there, as the view's mouse events bring them: in window DIPs,
    /// each placed for the window as it is (it spans the screen once the
    /// drag starts, and goes back around the island at the drop).
    fn smoke_drag(&mut self, dx: f32) {
        let _ = dx;
    }

    /// Page `p` drawn alone offscreen as the window draws it (in this look,
    /// at the window's scale), on the island's ground: how many of its pixels
    /// stand clearly apart from that ground, as the Windows self-test counts
    /// content pixels. An empty page has none.
    fn smoke_page_pixels(&mut self, p: PageKind) -> usize {
        let _ = p;
        0
    }

    /// The Pill theme on the real window: where the island sits, and which
    /// points take the mouse. Without a notch it floats `TOP_GAP` below the
    /// top edge and the gap above it takes the mouse; around a notch it rests
    /// inside the notch (the eyes peek out beside it) and the music pill and
    /// the open card float below it, where the gap and the notch take the
    /// mouse and the menu bar beside the notch doesn't. Diorama's resting
    /// picture floats there too.
    fn pill_report(&self) -> (&'static str, bool, String) {
        ("", true, String::new())
    }

    /// What each new part of the app did on a real Mac (mutable: a page is
    /// drawn offscreen for some).
    fn smoke_check(&mut self, name: &str) -> Option<(&'static str, bool, String)> {
        let _ = name;
        None
    }

    /// The microphone's stop step: what `Mic::stop` gave, and whether that's
    /// right for what `start` gave.
    fn smoke_mic_stopped(&mut self) -> (bool, String) {
        (true, String::new())
    }

    /// Meeting notes' stop step: a recording that started stops into WAV
    /// parts of 16 kHz mono; one that couldn't start says why. Either is
    /// fine on a runner (no microphone, nobody to answer macOS's questions);
    /// what fails is a crash, a hang, or parts in the wrong format.
    fn smoke_notes_stopped(&mut self) -> (bool, String) {
        (true, String::new())
    }
}

/// The IELTS coach's voice step: the player, its file, when the line
/// started, what `play` said and when `AppEvent::VoiceEnded` came.
struct SmokeVoice {
    player: services::voice::VoicePlayer,
    file: PathBuf,
    started: f64,
    played: Result<(), String>,
    ended: Option<f64>,
}



/// The keychain items tools/mac-smoke.sh adds for the AI tab's reader: their
/// service, and the passwords of the accounts "plain" and "accent" (an accent
/// and a line break, which `security` prints as hex). "absent" is never added.










/// Oyen's orange in his theme, the Mac's accent colour otherwise.
pub(crate) fn theme_accent(theme: Theme) -> Color {
    if oyen::on(theme) {
        oyen::ORANGE
    } else if theme == Theme::Diorama {
        // Its own, which its day and night looks paint as theirs.
        poni_core::look::DIORAMA_ACCENT
    } else {
        services::system_accent().unwrap_or(palette::BLUE)
    }
}


fn files_label(n: usize) -> String {
    format!("{n} {}", if n == 1 { "file" } else { "files" })
}

/// Name of a morph for the motion log.
fn motion_name(from: &Mode, to: &Mode) -> &'static str {
    match (from, to) {
        (Mode::Expanded(_), Mode::Expanded(_)) => "page",
        (_, Mode::Expanded(_)) => "expand",
        (Mode::Expanded(_), _) => "collapse",
        _ => "pill",
    }
}

/// The island's current content: a page (expanded) or the collapsed
/// activity, fitted around the notch when there is one. Returns (repaint,
/// anim, focus, live) as requested by the drawing code.
#[allow(clippy::too_many_arguments)]
pub fn draw_content(
    c: &mut Canvas,
    input: &mut Input,
    hits: &mut Vec<Hit>,
    st: &mut AppState,
    mode: Mode,
    lay: Rect,
    body: Rect,
    transition: Option<pages::PageTransition>,
    now: f64,
    notch: Option<Notch>,
) -> (bool, bool, Option<bool>, bool) {
    let mut ui = Ui::new(c, input, hits, now);
    match notch {
        None => match mode {
            Mode::Expanded(page) => pages::draw_expanded(&mut ui, st, lay, page, transition),
            _ => activities::draw(&mut ui, st, &mode, body),
        },
        Some(n) => match mode {
            Mode::Expanded(page) => {
                let lay = notch::content_body(&mode, st, n, lay);
                pages::draw_expanded(&mut ui, st, lay, page, transition)
            }
            _ => match notch::fit(&mode, st) {
                Fit::Inside => {}
                Fit::Ears => {
                    if !notch::draw_ears(&mut ui, st, &mode, body, n) {
                        activities::draw(&mut ui, st, &mode, body);
                    }
                }
                Fit::Below => {
                    let b = notch::content_body(&mode, st, n, body);
                    activities::draw(&mut ui, st, &mode, b);
                }
            },
        },
    }
    (ui.repaint_requested(), ui.anim_requested(), ui.focus_request(), ui.live_requested())
}

// ---------------------------------------------------------------- smoke test bookkeeping

const SMOKE_STEPS: [&str; 90] = [
    "idle",
    "hover",
    "open-focus",
    "open-today",
    "system-on",
    "open-system",
    "system-gpu",
    "system-memory",
    "system-drives",
    "system-network",
    "system-power",
    "timer",
    "notice",
    "volume-hud",
    "charging-hud",
    "headphones",
    "shelf-drop",
    "music-notify",
    "music-check",
    "music-cost",
    "glass-open",
    "glass-collapsed",
    "pill-open",
    "pill-collapsed",
    "pill-hover",
    "pill-music-cost",
    "pill-drag",
    "pill-drag-open",
    "pill-drag-centre",
    "notch-oyen-open",
    "notch-oyen-collapsed",
    "notch-glass-open",
    "notch-pill-open",
    "notch-pill-music",
    "notch-pill-drag",
    "notch-pill-collapsed",
    "notch-pill-rest",
    "notch-pill-centre",
    "notch-pill-ear",
    "notch-eyes",
    "notch-diorama",
    "notch-diorama-slide",
    "notch-diorama-tap",
    "ja-notify",
    "ja-auto",
    "ja-get",
    "addons-tab",
    "ja-off",
    "prayer-get",
    "prayer-page",
    "prayer-ok",
    "prayer-adzan",
    "prayer-stop",
    "prayer-locate",
    "prayer-off",
    "caffeine-on",
    "caffeine-page",
    "caffeine-add",
    "caffeine-off",
    "fullscreen-hide",
    "fullscreen-stay",
    "fullscreen-back",
    "oyenza-post",
    "oyenza-code",
    "oyenza-page",
    "oyenza-money",
    "oyenza-off",
    "ai-page",
    "ai-keychain",
    "ai-locked",
    "ai-back",
    "ai-secret",
    "now-playing-start",
    "now-playing",
    "now-playing-browser-start",
    "now-playing-browser",
    "record-port",
    "record-check",
    "record-stop",
    "record-gone",
    "settings-window",
    "settings-window-light",
    "settings-window-closed",
    "ielts-voice",
    "ielts-voice-mp3",
    "ielts-mic",
    "ielts-mic-stop",
    "notes-capture",
    "notes-capture-stop",
    "menu",
];
/// The track CI announces as Spotify's own notification would.
const SMOKE_TRACK: &str = "Blinding Lights";
/// The made-up song with Japanese lyrics CI announces after it: title,
/// artist, album and length (tools/mac-smoke.sh sends the same).
const SMOKE_JA_TRACK: (&str, &str, &str, u32) = ("Paper Boats", "The Lanterns", "Harbor Lights", 201);
/// The track the MediaRemote adapter's test player reports in macOS's own
/// now playing (third_party/mediaremote-adapter/src/test/NowPlayingTest.m).
const SMOKE_SERVICE_TRACK: &str = "Is It Broken Yet?";
/// The title the browser's page gives its tab, as YouTube names a video
/// (tools/mac-browser-player.html).
const SMOKE_BROWSER_TRACK: &str = "Robbers";

#[derive(Clone, Copy, Debug)]
enum SmokePhase {
    Apply,
    Settle(f64),
    Wait(f64),
}

struct Smoke {
    dir: PathBuf,
    step: usize,
    phase: SmokePhase,
    checks: Vec<(String, bool, String)>,
    failed: bool,
    /// When the ear step moved the pointer on the floating card's ear.
    replayed: Option<f64>,
}

impl Smoke {
    fn new(dir: PathBuf) -> Smoke {
        let _ = std::fs::create_dir_all(&dir);
        Smoke { dir, step: 0, phase: SmokePhase::Apply, checks: Vec::new(), failed: false, replayed: None }
    }

    fn file(&self, kind: &str, name: &str, ext: &str) -> PathBuf {
        self.dir.join(format!("{kind}-{:02}-{name}.{ext}", self.step + 1))
    }

    fn note(&mut self, name: &str, ok: bool, detail: String) {
        pinfo!("smoke: {name}: {} ({detail})", if ok { "ok" } else { "FAILED" });
        self.failed |= !ok;
        self.checks.push((name.to_string(), ok, detail));
    }

    fn write_ready(&self, name: &str, r: Option<(f64, f64, f64, f64)>) {
        let line = match r {
            Some((x, y, w, h)) => format!("{x:.0},{y:.0},{w:.0},{h:.0}\n"),
            None => "0,0,0,0\n".into(),
        };
        let _ = std::fs::write(self.file("ready", name, "txt"), line);
    }

    fn shot_done(&self, name: &str) -> bool {
        self.file("shot", name, "done").exists()
    }

    fn finish(&mut self, frames: u64) {
        let ok = frames > 10;
        self.note("frames", ok, format!("{frames} frames drawn"));
        let mut out = String::from("{\n  \"checks\": [\n");
        for (i, (name, ok, detail)) in self.checks.iter().enumerate() {
            let comma = if i + 1 < self.checks.len() { "," } else { "" };
            out.push_str(&format!("    {{\"name\": {name:?}, \"ok\": {ok}, \"detail\": {detail:?}}}{comma}\n"));
        }
        out.push_str(&format!("  ],\n  \"ok\": {}\n}}\n", !self.failed));
        let _ = std::fs::write(self.dir.join("report.json"), out);
    }
}

// The Downloads page's commands and yt-dlp's reports.
#[path = "app_downloads.rs"]
mod downloads;

// The IELTS coach's page, worker, microphone and voice.
#[path = "app_ielts.rs"]
mod ielts;

// Meeting notes: the recording and the handing over.
#[path = "app_notes.rs"]
mod notes;
