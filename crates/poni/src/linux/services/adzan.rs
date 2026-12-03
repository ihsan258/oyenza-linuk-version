//! Plays Prayer times' adzan recording (`services::addons` downloads it) to
//! its end, in a child process (`player.rs`).

use super::player::Playing;
use crate::events::{AppEvent, EventSink};
use std::path::Path;

#[derive(Default)]
pub struct AdzanPlayer {
    playing: Option<Playing>,
}

impl AdzanPlayer {
    /// Start the recording at `path`. An error means nothing plays (the
    /// caller plays the tone instead).
    pub fn play(&mut self, path: &Path, sink: &EventSink) -> Result<(), String> {
        self.stop();
        self.playing = Some(Playing::start(path, sink, || AppEvent::AdzanEnded)?);
        Ok(())
    }

    /// Stop it now (Stop in the notice, the add-on switched off), or forget a
    /// sound that finished.
    pub fn stop(&mut self) {
        if let Some(p) = self.playing.take() {
            p.stop();
        }
    }

    pub fn is_playing(&self) -> bool {
        self.playing.as_ref().is_some_and(|p| p.is_playing())
    }
}
