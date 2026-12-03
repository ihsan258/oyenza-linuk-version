//! What plays on this computer, for the island: any MPRIS player. Spotify,
//! the browsers (YouTube, YouTube Music, Spotify on the web), VLC, Rhythmbox,
//! Lollypop, mpv with mpris, podcasts apps... every one of them announces
//! itself on the session bus as `org.mpris.MediaPlayer2.*` and tells when
//! its track, its state or its position jumps.
//!
//! A worker thread listens for those announcements (blocked in the bus's
//! own wait, so nothing runs when nothing plays or changes), reads the
//! players that spoke, picks the one to show (the one playing, the newest
//! first) and reports `AppEvent::Media`, `MediaTimeline` and `MediaArt` like
//! the Windows and Mac media services. The position isn't polled: the
//! timeline is a snapshot the app extrapolates, resent when something
//! moves it (a pause, a seek, a new track).
//!
//! Buttons (play/pause, next, previous, seek) call the player over the bus
//! from a short-lived thread, then read again so the island follows at once.

use crate::commands::MediaCmd;
use crate::events::{AppEvent, EventSink};
use crate::state::MediaSession;
use mpris::{PlaybackStatus, Player, PlayerFinder};
use poni_core::timeline::Timeline;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Album art is decoded to this many pixels square.
const ART_PX: u32 = 240;

struct Last {
    /// The track the island shows (key), and the player it came from.
    key: Option<String>,
    bus: Option<String>,
    timeline: Option<Timeline>,
}

struct Shared {
    sink: EventSink,
    last: Mutex<Last>,
}

pub struct MediaService {
    shared: Arc<Shared>,
}

impl MediaService {
    pub fn start(sink: EventSink) -> MediaService {
        let shared = Arc::new(Shared { sink, last: Mutex::new(Last { key: None, bus: None, timeline: None }) });
        let s2 = shared.clone();
        if let Err(e) = std::thread::Builder::new().name("oyenza-media".into()).spawn(move || listen(s2)) {
            pwarn!("media: could not start its thread ({e})");
        }
        MediaService { shared }
    }

    pub fn command(&self, c: MediaCmd) {
        let shared = self.shared.clone();
        std::thread::spawn(move || {
            let Ok(finder) = PlayerFinder::new() else { return };
            let bus = shared.last.lock().ok().and_then(|l| l.bus.clone());
            let Some(p) = pick(&finder, bus.as_deref()).map(|(p, _)| p) else { return };
            let r = match c {
                MediaCmd::PlayPause => p.play_pause(),
                MediaCmd::Next => p.next(),
                MediaCmd::Prev => p.previous(),
                MediaCmd::Seek(s) => match p.get_metadata().ok().and_then(|m| m.track_id()) {
                    Some(id) => p.set_position(id, &Duration::from_secs_f64(s.max(0.0))),
                    None => Ok(()),
                },
                MediaCmd::Prepare => return,
            };
            if let Err(e) = r {
                pwarn!("media: {:?} failed ({e})", c);
            }
            // The player's own announcement follows; read now too, so the island is first.
            std::thread::sleep(Duration::from_millis(120));
            refresh(&shared, &finder);
        });
    }
}

/// The player to show: the newest one playing, else the one we showed, else
/// any with a track. Returns it with whether it is playing.
fn pick(finder: &PlayerFinder, prefer: Option<&str>) -> Option<(Player, bool)> {
    let players = finder.find_all().ok()?;
    let mut best: Option<(Player, bool, u8)> = None;
    for p in players {
        let playing = matches!(p.get_playback_status(), Ok(PlaybackStatus::Playing));
        let has_track = p.get_metadata().ok().is_some_and(|m| m.title().is_some_and(|t| !t.is_empty()));
        let rank = if playing {
            3
        } else if has_track && Some(p.bus_name()) == prefer {
            2
        } else if has_track {
            1
        } else {
            0
        };
        if rank > 0 && best.as_ref().is_none_or(|b| rank > b.2) {
            best = Some((p, playing, rank));
        }
    }
    best.map(|(p, playing, _)| (p, playing))
}

/// Read the players, and report what changed.
fn refresh(shared: &Arc<Shared>, finder: &PlayerFinder) {
    let prefer = shared.last.lock().ok().and_then(|l| l.bus.clone());
    let picked = pick(finder, prefer.as_deref());
    let Ok(mut last) = shared.last.lock() else { return };
    let Some((p, playing)) = picked else {
        if last.key.take().is_some() {
            last.bus = None;
            last.timeline = None;
            shared.sink.send(AppEvent::Media(None));
        }
        return;
    };
    let Ok(meta) = p.get_metadata() else { return };
    let title = meta.title().unwrap_or("").to_string();
    let artist = meta.artists().map(|a| a.join(", ")).unwrap_or_default();
    let album = meta.album_name().unwrap_or("").to_string();
    let duration = meta.length().map(|d| d.as_secs_f64()).unwrap_or(0.0);
    let position = p.get_position().map(|d| d.as_secs_f64()).unwrap_or(0.0);
    let rate = p.get_playback_rate().unwrap_or(1.0);
    let now = crate::clock::mono();
    let mut timeline = Timeline::new(position, duration, now, playing);
    timeline.rate = if rate > 0.0 { rate } else { 1.0 };
    let key = MediaSession::make_track_key(&title, &artist, &album);
    let bus = p.bus_name().to_string();
    if last.key.as_deref() != Some(key.as_str()) || last.bus.as_deref() != Some(bus.as_str()) {
        let session = MediaSession {
            app_id: p.identity().to_string(),
            app_name: p.identity().to_string(),
            title,
            artist,
            album,
            art: None,
            art_color: None,
            timeline,
            can_prev: p.can_go_previous().unwrap_or(true),
            can_next: p.can_go_next().unwrap_or(true),
            can_play_pause: p.can_play().unwrap_or(true) || p.can_pause().unwrap_or(true),
            can_seek: p.can_seek().unwrap_or(false),
            track_key: key.clone(),
        };
        shared.sink.send(AppEvent::Media(Some(session)));
        last.key = Some(key.clone());
        last.bus = Some(bus);
        last.timeline = Some(timeline);
        let art_url = meta.art_url().unwrap_or("").to_string();
        let sink = shared.sink.clone();
        std::thread::spawn(move || {
            let art = fetch_art(&art_url);
            sink.send(AppEvent::MediaArt { track_key: key, art });
        });
        return;
    }
    // The same track: say so when its clock jumped (pause, play, seek).
    let moved = match last.timeline {
        Some(t) => t.playing != timeline.playing || (t.position_at(now) - timeline.position_s).abs() > 1.5 || (t.duration_s - timeline.duration_s).abs() > 0.5,
        None => true,
    };
    if moved {
        last.timeline = Some(timeline);
        shared.sink.send(AppEvent::MediaTimeline { track_key: key, timeline });
    }
}

fn fetch_art(url: &str) -> Option<crate::gfx::Image> {
    if url.is_empty() {
        return None;
    }
    let bytes = if let Some(path) = url.strip_prefix("file://") {
        std::fs::read(percent_decode(path)).ok()?
    } else if url.starts_with("http") {
        super::http::get_bytes(url, "OyenzaStudio", Duration::from_secs(8)).ok()?
    } else {
        return None;
    };
    super::thumbs::decode(&bytes, ART_PX)
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() + 0 && b.len() >= i + 3 {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The listener: blocks in the bus's wait; wakes when a player speaks.
fn listen(shared: Arc<Shared>) {
    let Ok(finder) = PlayerFinder::new() else {
        pwarn!("media: no session bus, so no players can be followed");
        return;
    };
    let Ok(conn) = dbus::blocking::Connection::new_session() else { return };
    use dbus::message::MatchRule;
    let touched = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let rules = [
        MatchRule::new_signal("org.freedesktop.DBus.Properties", "PropertiesChanged").with_path("/org/mpris/MediaPlayer2"),
        MatchRule::new_signal("org.mpris.MediaPlayer2.Player", "Seeked").with_path("/org/mpris/MediaPlayer2"),
        MatchRule::new_signal("org.freedesktop.DBus", "NameOwnerChanged"),
    ];
    for (i, rule) in rules.into_iter().enumerate() {
        let t = touched.clone();
        let _ = conn.add_match(rule, move |_: (), _, msg| {
            // NameOwnerChanged is for every name on the bus: only players matter.
            let player_name = i != 2 || msg.read3::<String, String, String>().is_ok_and(|(n, _, _)| n.starts_with("org.mpris.MediaPlayer2."));
            if player_name {
                t.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            true
        });
    }
    refresh(&shared, &finder);
    loop {
        if conn.process(Duration::from_secs(3600)).is_err() {
            break;
        }
        if !touched.swap(false, std::sync::atomic::Ordering::Relaxed) {
            continue;
        }
        // A player's announcements come in bursts: let it finish.
        std::thread::sleep(Duration::from_millis(100));
        while conn.process(Duration::ZERO).unwrap_or(false) {}
        touched.store(false, std::sync::atomic::Ordering::Relaxed);
        refresh(&shared, &finder);
    }
}
