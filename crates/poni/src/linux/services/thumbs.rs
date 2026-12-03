//! Pictures for the Shelf's tiles and the System page's app icons: a
//! photo's own thumbnail (gdk-pixbuf, off the main thread), else the file
//! type's icon from the desktop's icon theme (GTK, on the main thread).
//! Results are premultiplied BGRA squares, as the renderer wants them.

use crate::events::{AppEvent, EventSink};
use crate::gfx::{Bitmap, Image, ImageData};
use gtk::gdk_pixbuf::{InterpType, Pixbuf, PixbufLoader};
use gtk::prelude::*;
use gtk::{gio, glib};

/// The icon takes this much of the tile (the rest is air round it).
const ICON_FRACTION: f32 = 0.72;
const PICTURES: [&str; 8] = ["png", "jpg", "jpeg", "gif", "tif", "tiff", "bmp", "webp"];

fn is_picture(path: &str) -> bool {
    let ext = std::path::Path::new(path).extension().and_then(|e| e.to_str()).map(|e| e.to_ascii_lowercase());
    ext.is_some_and(|e| PICTURES.contains(&e.as_str()))
}

/// A shelf item's tile, filled in later through `AppEvent::ShelfThumb`.
pub fn load_async(path: String, px: u32, sink: EventSink) {
    if is_picture(&path) {
        std::thread::spawn(move || match picture(&path, px) {
            Some(img) => sink.send(AppEvent::ShelfThumb { path, image: Some(img) }),
            None => main_icon(path, px, sink),
        });
    } else {
        main_icon(path, px, sink);
    }
}

fn main_icon(path: String, px: u32, sink: EventSink) {
    glib::MainContext::default().invoke(move || {
        let image = icon(&path, px);
        sink.send(AppEvent::ShelfThumb { path, image });
    });
}

/// An app's icon (the System page), filled in later through `AppEvent::AppIcon`.
pub fn app_icon_async(path: String, px: u32, sink: EventSink) {
    glib::MainContext::default().invoke(move || {
        let image = icon(&path, px);
        sink.send(AppEvent::AppIcon { path, image });
    });
}

pub fn app_icon(path: &str, px: u32) -> Option<Image> {
    icon(path, px)
}

/// A tile for `path` now (the smoke run's): its thumbnail, else its icon.
pub fn make(path: &str, px: u32) -> Option<Image> {
    if is_picture(path) {
        if let Some(img) = picture(path, px) {
            return Some(img);
        }
    }
    icon(path, px)
}

fn picture(path: &str, px: u32) -> Option<Image> {
    // Decoded at about three times the tile, so a big photo isn't held whole.
    let max = (px * 3).min(1024) as i32;
    let pb = Pixbuf::from_file_at_scale(path, max, max, true).ok()?;
    let pb = pb.apply_embedded_orientation().unwrap_or(pb);
    cover(&pb, px)
}

/// An image the app got as bytes (a cover, a logo), as a tile.
pub fn decode(bytes: &[u8], px: u32) -> Option<Image> {
    let loader = PixbufLoader::new();
    loader.write(bytes).ok()?;
    loader.close().ok()?;
    let pb = loader.pixbuf()?;
    cover(&pb, px)
}

/// The icon the desktop's theme has for what is at `path`.
fn icon(path: &str, px: u32) -> Option<Image> {
    // The render run (`--render`) may have no display, so no GTK to ask.
    if !gtk::is_initialized() {
        return None;
    }
    let side = ((px as f32 * ICON_FRACTION).round()).max(16.0);
    let theme = gtk::IconTheme::default()?;
    let pb = if std::path::Path::new(path).is_dir() {
        theme.load_icon("folder", side as i32, gtk::IconLookupFlags::FORCE_SIZE).ok().flatten()
    } else if path.ends_with(".desktop") {
        None
    } else {
        let (ct, _) = gio::content_type_guess(Some(path), &[]);
        let gicon = gio::content_type_get_icon(&ct);
        theme.lookup_by_gicon(&gicon, side as i32, gtk::IconLookupFlags::FORCE_SIZE).and_then(|i| i.load_icon().ok())
    }
    .or_else(|| theme.load_icon("text-x-generic", side as i32, gtk::IconLookupFlags::FORCE_SIZE).ok().flatten())?;
    let off = (px as f32 - side) / 2.0;
    paint(px, &pb, off, off, side, side)
}

/// `pb` scaled to cover a `px` square, centred.
fn cover(pb: &Pixbuf, px: u32) -> Option<Image> {
    let (w, h) = (pb.width() as f32, pb.height() as f32);
    if w < 1.0 || h < 1.0 {
        return None;
    }
    let s = (px as f32 / w).max(px as f32 / h);
    let (dw, dh) = (w * s, h * s);
    paint(px, pb, (px as f32 - dw) / 2.0, (px as f32 - dh) / 2.0, dw, dh)
}

fn paint(px: u32, pb: &Pixbuf, x: f32, y: f32, w: f32, h: f32) -> Option<Image> {
    let bmp = Bitmap::new(px as usize, px as usize, 1.0)?;
    let cr = bmp.ctx();
    let scaled = pb.scale_simple(w.round().max(1.0) as i32, h.round().max(1.0) as i32, InterpType::Bilinear)?;
    cr.set_source_pixbuf(&scaled, x as f64, y as f64);
    let _ = cr.paint();
    Some(ImageData::new(px, px, bmp.pixels()))
}
