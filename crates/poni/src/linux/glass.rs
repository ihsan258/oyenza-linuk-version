//! The Glass theme on Linux. X11 has no system blur a window can ask for, so
//! the glass is a smoked, see-through body: the island's own dark glass tint
//! over whatever is behind it (the window is ARGB, so the desktop shows
//! through; a compositor, as in Cinnamon, is assumed). The content on it
//! draws in the dark Glass look, as on the other systems, so white text stays
//! readable over any wallpaper.

use crate::gfx::{notch_segments, Canvas};
use crate::notch::Notch;
use poni_core::geom::{Color, Rect};

/// The glass: a dark ground, mostly opaque.
const GLASS: Color = Color::rgba(0.110, 0.110, 0.118, 0.80);

/// Height of the black brow: none here (no camera notch on Linux screens).
pub fn brow(_notch: Option<Notch>) -> f32 {
    0.0
}

/// Where a glass view would go: nowhere, the body paints the glass itself.
pub fn shape(_body: Rect, _radius: f32, _notch: Option<Notch>, _hidden: bool) -> Option<(Rect, f32)> {
    None
}

/// The island's body in the Glass theme, under its content. Hidden, the
/// island is simply black.
pub fn draw_body(c: &mut Canvas, body: Rect, radius: f32, shoulder: f32, _notch: Option<Notch>, hidden: bool, _stand_in: bool) {
    c.unthemed(|c| {
        if hidden {
            c.path(&notch_segments(body, radius, shoulder), Some(Color::black(1.0)), None);
        } else {
            c.path(&notch_segments(body, radius, shoulder), Some(GLASS), None);
        }
    });
}

/// Nothing sits under the island's window to show.
pub fn show(_shape: Option<(Rect, f32)>) {}

/// Which glass this system draws (for the log).
pub fn kind() -> Option<&'static str> {
    Some("smoked glass (translucent body)")
}

/// Is a glass view showing under the island right now?
pub fn shown() -> bool {
    false
}
