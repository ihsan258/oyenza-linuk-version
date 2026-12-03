//! The IELTS coach's voice: plays Oyen's clips (mp3/wav) through a
//! command-line player (`player.rs`).

use super::player::Playing;
use crate::events::{AppEvent, EventSink};
use std::path::Path;
use std::sync::atomic::Ordering;

#[derive(Default)]
pub struct VoicePlayer {
    playing: Option<Playing>,
}

impl VoicePlayer {
    /// Plays an mp3/wav file; sends AppEvent::VoiceEnded when it finishes or fails.
    pub fn play(&mut self, path: &Path, sink: &EventSink) -> Result<(), String> {
        self.stop();
        self.playing = Some(Playing::start(path, sink, || AppEvent::VoiceEnded)?);
        Ok(())
    }

    /// Stop now (skip, the page closing), or forget a line that finished.
    pub fn stop(&mut self) {
        if let Some(p) = self.playing.take() {
            p.stop();
        }
    }

    pub fn playing(&self) -> bool {
        self.playing.as_ref().is_some_and(|p| p.is_playing())
    }

    /// The line that just ended didn't play to its end (no sound device, a
    /// broken file).
    pub fn failed(&self) -> bool {
        self.playing.as_ref().is_some_and(|p| p.failed.load(Ordering::SeqCst))
    }
}
