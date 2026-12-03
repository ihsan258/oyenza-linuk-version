//! Where the computer is, for Prayer times. A desktop has no location
//! service every distribution runs, and asking one without a person's say-so
//! would be wrong, so the answer is "unknown": Prayer times then asks for a
//! city from its list (the online city files, `services::cities`).

use crate::events::{AppEvent, EventSink};

/// What asking for the computer's location came to.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Located {
    /// Latitude and longitude, degrees.
    At(f64, f64),
    /// Location isn't allowed.
    Denied,
    /// Couldn't tell where the computer is.
    Unknown,
}

/// Ask once; the answer comes back as `AppEvent::Located`.
pub fn locate(sink: EventSink) {
    sink.send(AppEvent::Located(Located::Unknown));
}

/// Let go of an ask in progress (none here).
pub fn forget() {}
