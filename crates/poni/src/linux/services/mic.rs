//! Recording a spoken answer for the IELTS coach: PulseAudio/PipeWire's
//! `parecord` (or ALSA's `arecord`) writes a 16 kHz mono 16-bit WAV, the
//! format the server takes (32 KB a second). A child process: nothing runs
//! when nothing records.

use crate::events::EventSink;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MicError {
    /// The system says no (a sandbox, a policy).
    Denied,
    /// No microphone: none built in, none plugged in, or no recorder installed.
    NoDevice,
    Failed(String),
}

impl std::fmt::Display for MicError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            MicError::Denied => f.write_str("the system doesn't allow the microphone"),
            MicError::NoDevice => f.write_str("no microphone"),
            MicError::Failed(s) => f.write_str(s),
        }
    }
}

pub struct Mic {
    child: Child,
    path: PathBuf,
    started: std::time::Instant,
}

impl Mic {
    pub fn start(out: &Path, _sink: &EventSink) -> Result<Mic, MicError> {
        if let Some(dir) = out.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let attempts: [(&str, Vec<String>); 2] = [
            ("parecord", vec!["--rate=16000".into(), "--channels=1".into(), "--format=s16le".into(), "--file-format=wav".into(), out.to_string_lossy().into_owned()]),
            ("arecord", vec!["-q".into(), "-f".into(), "S16_LE".into(), "-r".into(), "16000".into(), "-c".into(), "1".into(), "-t".into(), "wav".into(), out.to_string_lossy().into_owned()]),
        ];
        for (prog, args) in attempts {
            if let Ok(child) = Command::new(prog).args(&args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn() {
                return Ok(Mic { child, path: out.to_path_buf(), started: std::time::Instant::now() });
            }
        }
        Err(MicError::NoDevice)
    }

    /// 0..1 peak of the last ~50 ms, for the level meter: not read from the
    /// recorder here, so the meter stays flat.
    pub fn level(&self) -> f32 {
        0.0
    }

    /// The file and its length in seconds.
    pub fn stop(mut self) -> Result<(PathBuf, f32), MicError> {
        // SIGINT lets the recorder finish the WAV header; kill() would leave it open.
        let _ = Command::new("kill").args(["-INT", &self.child.id().to_string()]).status();
        let _ = self.child.wait();
        let secs = self.started.elapsed().as_secs_f32();
        if std::fs::metadata(&self.path).map(|m| m.len() > 44).unwrap_or(false) {
            Ok((self.path.clone(), secs))
        } else {
            Err(MicError::Failed("nothing was recorded".into()))
        }
    }
}
