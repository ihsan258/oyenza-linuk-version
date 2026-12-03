//! Oyenza Studio Recorder is a Mac and Windows app: none on Linux, so the
//! Record page is not offered and nothing here does anything.

use poni_core::recorder;

pub fn installed() -> bool {
    false
}

pub fn record(_target: recorder::Target, _inputs: recorder::Inputs) {}

pub fn pause() {}

pub fn resume() {}

pub fn stop() {}

pub fn running() -> bool {
    false
}

pub struct Port;

pub fn listen() -> Option<Port> {
    None
}

pub fn record_screen() {}
