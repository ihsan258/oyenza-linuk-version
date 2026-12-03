//! Meeting notes' two sources (the microphone, and the computer's own sound).
//! Recording a meeting isn't built for Linux yet: opening a source says so,
//! and the Meeting notes page shows that sentence.

use super::mic::MicError;

/// One source of a meeting's recording, as the other apps' `Source`.
pub struct Source {
    pub what: &'static str,
    /// What `read` brought: 16 kHz mono.
    pub pcm: Vec<i16>,
    pub level: f32,
}

impl Source {
    pub fn mic() -> Source {
        Source { what: "notes: microphone", pcm: Vec::new(), level: 0.0 }
    }

    pub fn pc() -> Source {
        Source { what: "notes: the computer's sound", pcm: Vec::new(), level: 0.0 }
    }

    pub fn open(&mut self) -> Result<(), MicError> {
        Err(MicError::Failed("Meeting notes can't record on Linux yet".into()))
    }

    pub fn close(&mut self) {}

    pub fn read(&mut self) {
        self.pcm.clear();
        self.level = 0.0;
    }

    /// Never open: the page asks again each time it checks (and gets the same answer).
    pub fn moved(&self) -> bool {
        false
    }
}
