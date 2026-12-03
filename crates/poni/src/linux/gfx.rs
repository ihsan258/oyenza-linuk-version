//! Rendering on Linux: cairo for shapes and pictures, pango for words, drawn
//! into the island window's drawing area (or into an offscreen bitmap for
//! `--render` and the tray icon).
//!
//! The drawing API ([`Canvas`]) is the Mac renderer's (`../mac/gfx.rs`), call
//! for call, so pages, activities and Oyen draw unchanged. Coordinates are
//! DIPs: the context's base transform puts (0, 0) at the top left with y
//! growing down, and GTK/cairo do the HiDPI scaling.
//!
//! Differences that are on purpose:
//! * Text uses Outfit (embedded, installed for fontconfig at start) when the
//!   look asks for it, else the desktop's UI font (Noto Sans on Linux Mint);
//!   letters either lacks (CJK, emoji) come from fontconfig's fallback.
//! * [`Canvas::layered`] is a cairo group: it still fades as one picture.

use crate::icons::{self, Icon};
use gtk::cairo::{self, Extend, Filter, Format, ImageSurface, LinearGradient, RadialGradient};
use gtk::pango;
use poni_core::geom::{Color, Point, Rect};
use poni_core::look::{self, Look};
use poni_core::svgpath::Seg;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

// ---------------------------------------------------------------- images

/// Decoded image: premultiplied BGRA, top-down rows, `width * 4` stride
/// (the same bytes the Windows app uses, and what Core Graphics calls
/// premultiplied-first, 32-bit little-endian).
pub struct ImageData {
    pub id: u64,
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

impl std::fmt::Debug for ImageData {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ImageData#{}({}x{})", self.id, self.width, self.height)
    }
}

pub type Image = Arc<ImageData>;

static NEXT_IMAGE_ID: AtomicU64 = AtomicU64::new(1);

impl ImageData {
    pub fn new(width: u32, height: u32, pixels: Vec<u8>) -> Image {
        debug_assert_eq!(pixels.len(), (width * height * 4) as usize);
        Arc::new(ImageData { id: NEXT_IMAGE_ID.fetch_add(1, Ordering::Relaxed), width, height, pixels })
    }

    /// A saturated, reasonably bright colour from the image (for accents),
    /// falling back to the plain average for greyscale art.
    pub fn accent_color(&self) -> Color {
        let (mut best, mut best_score) = (None, 0.0f32);
        let (mut sr, mut sg, mut sb, mut n) = (0.0f32, 0.0f32, 0.0f32, 0.0f32);
        let px = (self.width * self.height) as usize;
        let step = (px / 2048).max(1);
        let mut i = 0;
        while i < px {
            let o = i * 4;
            let a = self.pixels[o + 3] as f32 / 255.0;
            if a > 0.5 {
                let b = self.pixels[o] as f32 / 255.0 / a;
                let g = self.pixels[o + 1] as f32 / 255.0 / a;
                let r = self.pixels[o + 2] as f32 / 255.0 / a;
                sr += r;
                sg += g;
                sb += b;
                n += 1.0;
                let max = r.max(g).max(b);
                let min = r.min(g).min(b);
                let sat = if max > 0.0 { (max - min) / max } else { 0.0 };
                let score = sat * max * max;
                if score > best_score {
                    best_score = score;
                    best = Some(Color::rgba(r.min(1.0), g.min(1.0), b.min(1.0), 1.0));
                }
            }
            i += step;
        }
        match best {
            Some(c) if best_score > 0.2 => c.for_island_accent(),
            _ if n > 0.0 => Color::rgba(sr / n, sg / n, sb / n, 1.0).for_island_accent(),
            _ => Color::hex(0x0A84FF),
        }
    }
}

// ---------------------------------------------------------------- text styles

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Weight {
    Regular,
    Medium,
    Semibold,
    Bold,
}

impl Weight {
    fn index(self) -> usize {
        match self {
            Weight::Regular => 0,
            Weight::Medium => 1,
            Weight::Semibold => 2,
            Weight::Bold => 3,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Align {
    Left,
    Center,
    Right,
}

/// The type scale. Use these instead of literal sizes; nothing below CAPTION.
pub mod ts {
    pub const CAPTION: f32 = 11.0;
    pub const FOOTNOTE: f32 = 12.0;
    pub const BODY: f32 = 13.0;
    pub const HEADLINE: f32 = 15.0;
    pub const VALUE: f32 = 18.0;
    pub const DISPLAY: f32 = 30.0;
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TextStyle {
    pub size: f32,
    pub weight: Weight,
    pub color: Color,
    pub align: Align,
    /// Fixed-width digits (timers, clocks) so numbers don't jiggle.
    pub tabular: bool,
    /// Wrap onto several lines instead of a single ellipsized line.
    pub wrap: bool,
    /// Vertically centre inside the rect (default) or top-align.
    pub vcenter: bool,
    /// Uniform line height as a multiple of the size (0 = font default).
    pub line: f32,
}

#[allow(dead_code)]
impl TextStyle {
    pub fn new(size: f32) -> Self {
        Self { size, weight: Weight::Regular, color: poni_core::geom::palette::TEXT, align: Align::Left, tabular: false, wrap: false, vcenter: true, line: 0.0 }
    }
    pub fn caption() -> Self {
        Self::new(ts::CAPTION)
    }
    pub fn footnote() -> Self {
        Self::new(ts::FOOTNOTE)
    }
    pub fn body() -> Self {
        Self::new(ts::BODY)
    }
    pub fn headline() -> Self {
        Self::new(ts::HEADLINE).weight(Weight::Semibold)
    }
    pub fn value() -> Self {
        Self::new(ts::VALUE).weight(Weight::Semibold)
    }
    pub fn display() -> Self {
        Self::new(ts::DISPLAY).weight(Weight::Semibold)
    }
    /// Uniform line spacing (e.g. 1.2) so wrapped lines read as one unit.
    pub fn line_spacing(mut self, mult: f32) -> Self {
        self.line = mult;
        self
    }
    pub fn weight(mut self, w: Weight) -> Self {
        self.weight = w;
        self
    }
    pub fn color(mut self, c: Color) -> Self {
        self.color = c;
        self
    }
    pub fn align(mut self, a: Align) -> Self {
        self.align = a;
        self
    }
    pub fn center(self) -> Self {
        self.align(Align::Center)
    }
    pub fn right(self) -> Self {
        self.align(Align::Right)
    }
    pub fn tabular(mut self) -> Self {
        self.tabular = true;
        self
    }
    pub fn wrap(mut self) -> Self {
        self.wrap = true;
        self
    }
    pub fn top(mut self) -> Self {
        self.vcenter = false;
        self
    }
}

// ---------------------------------------------------------------- transforms

/// A 2D affine transform in Direct2D's layout (row vectors: `a * b` applies
/// `a` first, then `b`), so the island code reads the same on both systems.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Matrix3x2 {
    pub m11: f32,
    pub m12: f32,
    pub m21: f32,
    pub m22: f32,
    pub m31: f32,
    pub m32: f32,
}

#[allow(dead_code)]
impl Matrix3x2 {
    pub const fn identity() -> Self {
        Self { m11: 1.0, m12: 0.0, m21: 0.0, m22: 1.0, m31: 0.0, m32: 0.0 }
    }

    pub const fn translation(x: f32, y: f32) -> Self {
        Self { m11: 1.0, m12: 0.0, m21: 0.0, m22: 1.0, m31: x, m32: y }
    }

    pub fn to_cairo(self) -> cairo::Matrix {
        cairo::Matrix::new(self.m11 as f64, self.m12 as f64, self.m21 as f64, self.m22 as f64, self.m31 as f64, self.m32 as f64)
    }

    pub fn from_cairo(m: cairo::Matrix) -> Self {
        Self { m11: m.xx() as f32, m12: m.yx() as f32, m21: m.xy() as f32, m22: m.yy() as f32, m31: m.x0() as f32, m32: m.y0() as f32 }
    }

    pub fn inverse(self) -> Self {
        let det = self.m11 * self.m22 - self.m12 * self.m21;
        if det.abs() < 1e-12 {
            return Self::identity();
        }
        let i = 1.0 / det;
        let m11 = self.m22 * i;
        let m12 = -self.m12 * i;
        let m21 = -self.m21 * i;
        let m22 = self.m11 * i;
        Self { m11, m12, m21, m22, m31: -(self.m31 * m11 + self.m32 * m21), m32: -(self.m31 * m12 + self.m32 * m22) }
    }
}

impl std::ops::Mul for Matrix3x2 {
    type Output = Matrix3x2;
    fn mul(self, b: Matrix3x2) -> Matrix3x2 {
        let a = self;
        Matrix3x2 {
            m11: a.m11 * b.m11 + a.m12 * b.m21,
            m12: a.m11 * b.m12 + a.m12 * b.m22,
            m21: a.m21 * b.m11 + a.m22 * b.m21,
            m22: a.m21 * b.m12 + a.m22 * b.m22,
            m31: a.m31 * b.m11 + a.m32 * b.m21 + b.m31,
            m32: a.m31 * b.m12 + a.m32 * b.m22 + b.m32,
        }
    }
}

/// Scale by `s` about `p`.
pub fn scale_about(p: Point, s: f32) -> Matrix3x2 {
    Matrix3x2 { m11: s, m12: 0.0, m21: 0.0, m22: s, m31: p.x * (1.0 - s), m32: p.y * (1.0 - s) }
}

pub fn union_rect(a: Rect, b: Rect) -> Rect {
    let (x0, y0) = (a.x.min(b.x), a.y.min(b.y));
    Rect::new(x0, y0, a.right().max(b.right()) - x0, a.bottom().max(b.bottom()) - y0)
}

// ---------------------------------------------------------------- fonts and text layout

/// Fonts shipped inside the app: Outfit (SIL Open Font License 1.1, see
/// `res/fonts/OFL.txt`), the Oyenza Studio website's typeface, in the island's
/// four weights.
const EMBEDDED_FONTS: [(&str, &[u8]); 4] = [
    ("Outfit-Regular.ttf", include_bytes!("../../res/fonts/Outfit-Regular.ttf")),
    ("Outfit-Medium.ttf", include_bytes!("../../res/fonts/Outfit-Medium.ttf")),
    ("Outfit-SemiBold.ttf", include_bytes!("../../res/fonts/Outfit-SemiBold.ttf")),
    ("Outfit-Bold.ttf", include_bytes!("../../res/fonts/Outfit-Bold.ttf")),
];

/// The desktop's own UI font first (Noto Sans on Linux Mint), then common ones.
const SYSTEM_FAMILIES: &str = "Noto Sans,Inter,Cantarell,Ubuntu,DejaVu Sans,Sans";

/// Make Outfit visible to fontconfig (and so to pango) without installing it:
/// the four files go to the cache folder and a small fonts.conf that includes
/// the system's own points fontconfig at them. Call before GTK starts.
pub fn install_fonts() {
    let base = crate::paths::cache_dir().join("fonts");
    if std::fs::create_dir_all(&base).is_err() {
        return;
    }
    for (name, data) in EMBEDDED_FONTS {
        let p = base.join(name);
        if std::fs::metadata(&p).map(|m| m.len() as usize).ok() != Some(data.len()) {
            let _ = std::fs::write(&p, data);
        }
    }
    let conf = format!(
        "<?xml version=\"1.0\"?>\n<!DOCTYPE fontconfig SYSTEM \"fonts.dtd\">\n<fontconfig>\n  <include ignore_missing=\"yes\">/etc/fonts/fonts.conf</include>\n  <dir>{}</dir>\n  <cachedir>{}</cachedir>\n</fontconfig>\n",
        base.display(),
        base.join("fc").display()
    );
    let conf_path = base.join("fonts.conf");
    if std::fs::read_to_string(&conf_path).ok().as_deref() != Some(conf.as_str()) {
        let _ = std::fs::write(&conf_path, conf);
    }
    if std::env::var_os("FONTCONFIG_FILE").is_none() {
        std::env::set_var("FONTCONFIG_FILE", &conf_path);
    }
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct FontKey {
    size: u32,
    weight: Weight,
    tabular: bool,
    embedded: bool,
}

/// Text layouts are cached by everything that shapes them (not colour).
#[derive(Clone, PartialEq, Eq, Hash)]
struct LayoutKey {
    text: String,
    font: FontKey,
    wrap: bool,
    line: u32,
    align: Align,
    w: u32,
}

struct TextLayout {
    layout: pango::Layout,
    /// Widest line (what `measure` reports) and the whole text's height.
    width: f32,
    height: f32,
    lines: usize,
    line_h: f32,
}

// ---------------------------------------------------------------- Gfx

pub struct Gfx {
    scale: f32,
    look: &'static Look,
    pango: pango::Context,
    layouts: HashMap<LayoutKey, (Rc<TextLayout>, u64)>,
    images: HashMap<u64, (ImageSurface, u64)>,
    icon_paths: HashMap<Icon, Rc<Vec<(Vec<Seg>, bool)>>>,
    frame_no: u64,
}

impl Gfx {
    pub fn new(scale: f32) -> Gfx {
        use pango::prelude::FontMapExt;
        let map = pangocairo::FontMap::default();
        let ctx = map.create_context();
        let mut opts = cairo::FontOptions::new().expect("cairo font options");
        // Text on transparent pixels: grey anti-aliasing, no hinting, so
        // glyphs keep their shape while the island scales and slides.
        opts.set_antialias(cairo::Antialias::Gray);
        opts.set_hint_style(cairo::HintStyle::None);
        opts.set_hint_metrics(cairo::HintMetrics::Off);
        pangocairo::functions::context_set_font_options(&ctx, Some(&opts));
        Gfx { scale: scale.max(1.0), look: &look::CLASSIC, pango: ctx, layouts: HashMap::new(), images: HashMap::new(), icon_paths: HashMap::new(), frame_no: 0 }
    }

    pub fn scale(&self) -> f32 {
        self.scale
    }

    pub fn set_scale(&mut self, s: f32) {
        self.scale = s.max(1.0);
    }

    /// How content paints from now on (the theme).
    pub fn set_look(&mut self, look: &'static Look) {
        self.look = look;
    }

    /// Start drawing on `cr`, whose transform already maps DIPs (top left,
    /// y down) to its pixels.
    pub fn canvas<'a>(&'a mut self, cr: &'a cairo::Context) -> Canvas<'a> {
        self.frame_no += 1;
        if self.frame_no % 120 == 0 {
            let keep = self.frame_no.saturating_sub(240);
            self.layouts.retain(|_, v| v.1 >= keep);
            self.images.retain(|_, v| v.1 >= keep);
        }
        cr.set_line_cap(cairo::LineCap::Round);
        cr.set_line_join(cairo::LineJoin::Round);
        cr.set_antialias(cairo::Antialias::Default);
        let base = Matrix3x2::from_cairo(cr.matrix());
        Canvas { g: self, cr, alpha: 1.0, base, stack: 0 }
    }

    fn font_desc(&self, size: f32, weight: Weight) -> pango::FontDescription {
        let mut d = pango::FontDescription::new();
        d.set_family(if self.look.font.is_some() { "Outfit" } else { SYSTEM_FAMILIES });
        d.set_weight(match weight {
            Weight::Regular => pango::Weight::Normal,
            Weight::Medium => pango::Weight::Medium,
            Weight::Semibold => pango::Weight::Semibold,
            Weight::Bold => pango::Weight::Bold,
        });
        d.set_absolute_size(size as f64 * pango::SCALE as f64);
        d
    }

    /// A text layout, reused across frames: at 120 fps shaping every string
    /// every frame would be most of the frame.
    fn layout(&mut self, s: &str, st: &TextStyle, w: f32) -> Rc<TextLayout> {
        let w = w.max(1.0);
        let fkey = FontKey { size: st.size.to_bits(), weight: st.weight, tabular: st.tabular, embedded: self.look.font.is_some() };
        let key = LayoutKey { text: s.to_string(), font: fkey, wrap: st.wrap, line: st.line.to_bits(), align: st.align, w: w.to_bits() };
        let frame = self.frame_no;
        if let Some((l, used)) = self.layouts.get_mut(&key) {
            *used = frame;
            return l.clone();
        }
        let desc = self.font_desc(st.size, st.weight);
        let layout = pango::Layout::new(&self.pango);
        layout.set_font_description(Some(&desc));
        layout.set_text(s);
        layout.set_width((w * pango::SCALE as f32) as i32);
        layout.set_alignment(match st.align {
            Align::Left => pango::Alignment::Left,
            Align::Center => pango::Alignment::Center,
            Align::Right => pango::Alignment::Right,
        });
        if st.wrap {
            layout.set_wrap(pango::WrapMode::WordChar);
            layout.set_ellipsize(pango::EllipsizeMode::None);
        } else {
            // One line, cut with an ellipsis where it doesn't fit.
            layout.set_ellipsize(pango::EllipsizeMode::End);
            layout.set_height(-1);
        }
        if st.tabular {
            let attrs = pango::AttrList::new();
            attrs.insert(pango::AttrFontFeatures::new("tnum=1"));
            layout.set_attributes(Some(&attrs));
        }
        // The font's own height of a line (what pango's spacing factor
        // multiplies), read off the layout as it is before any factor.
        let natural = {
            let n = layout.line_count().max(1) as f32;
            layout.size().1 as f32 / pango::SCALE as f32 / n
        };
        if st.line > 0.0 && natural > 0.0 {
            layout.set_line_spacing(st.line * st.size / natural);
        }
        let lines = (layout.line_count().max(1)) as usize;
        let (lw, lh) = layout.size();
        let (width, height) = (lw as f32 / pango::SCALE as f32, lh as f32 / pango::SCALE as f32);
        let line_h = if st.line > 0.0 { st.line * st.size } else { height / lines as f32 };
        let tl = Rc::new(TextLayout { layout, width: width.min(w), height, lines, line_h });
        self.layouts.insert(key, (tl.clone(), frame));
        tl
    }

    fn surface(&mut self, img: &Image) -> Option<ImageSurface> {
        let frame = self.frame_no;
        if let Some((s, used)) = self.images.get_mut(&img.id) {
            *used = frame;
            return Some(s.clone());
        }
        // Premultiplied BGRA, top-down: exactly cairo's ARGB32 on little-endian.
        let s = ImageSurface::create_for_data(img.pixels.clone(), Format::ARgb32, img.width as i32, img.height as i32, img.width as i32 * 4).ok()?;
        self.images.insert(img.id, (s.clone(), frame));
        Some(s)
    }

    fn icon_paths(&mut self, icon: Icon) -> Rc<Vec<(Vec<Seg>, bool)>> {
        if let Some(p) = self.icon_paths.get(&icon) {
            return p.clone();
        }
        let mut out = Vec::new();
        for part in icons::parts(icon) {
            match poni_core::svgpath::parse(part.d) {
                Ok(segs) => out.push((segs, part.fill)),
                Err(e) => pwarn!("icon {icon:?} path parse failed: {}", e.0),
            }
        }
        let rc = Rc::new(out);
        self.icon_paths.insert(icon, rc.clone());
        rc
    }
}

/// Add parsed SVG segments to `cr`'s current path. Arcs are flattened to
/// Béziers the same way the other renderers do it.
pub fn append_path(cr: &cairo::Context, segs: &[Seg]) {
    let mut open = false;
    let mut cur = (0.0f32, 0.0f32);
    let f = |v: f32| v as f64;
    for s in segs {
        match *s {
            Seg::MoveTo(x, y) => {
                cr.move_to(f(x), f(y));
                open = true;
                cur = (x, y);
            }
            Seg::LineTo(x, y) => {
                if !open {
                    cr.move_to(f(cur.0), f(cur.1));
                    open = true;
                }
                cr.line_to(f(x), f(y));
                cur = (x, y);
            }
            Seg::CubicTo(x1, y1, x2, y2, x, y) => {
                if !open {
                    cr.move_to(f(cur.0), f(cur.1));
                    open = true;
                }
                cr.curve_to(f(x1), f(y1), f(x2), f(y2), f(x), f(y));
                cur = (x, y);
            }
            Seg::QuadTo(x1, y1, x, y) => {
                if !open {
                    cr.move_to(f(cur.0), f(cur.1));
                    open = true;
                }
                // Quadratic to cubic.
                let (c1x, c1y) = (cur.0 + 2.0 / 3.0 * (x1 - cur.0), cur.1 + 2.0 / 3.0 * (y1 - cur.1));
                let (c2x, c2y) = (x + 2.0 / 3.0 * (x1 - x), y + 2.0 / 3.0 * (y1 - y));
                cr.curve_to(f(c1x), f(c1y), f(c2x), f(c2y), f(x), f(y));
                cur = (x, y);
            }
            Seg::ArcTo(rx, ry, rot, large, sweep, x, y) => {
                if !open {
                    cr.move_to(f(cur.0), f(cur.1));
                    open = true;
                }
                for c in poni_core::svgpath::arc_to_cubics(cur.0, cur.1, rx, ry, rot, large, sweep, x, y) {
                    cr.curve_to(f(c[0]), f(c[1]), f(c[2]), f(c[3]), f(c[4]), f(c[5]));
                }
                cur = (x, y);
            }
            Seg::Close => {
                if open {
                    cr.close_path();
                    open = false;
                }
            }
        }
    }
}

/// The island outline as path segments (flat top, concave shoulders, rounded
/// bottom), the same shape the Windows and Mac renderers draw.
pub fn notch_segments(body: Rect, radius: f32, shoulder: f32) -> Vec<Seg> {
    let s = shoulder.max(0.0);
    let r = radius.min(body.h).min(body.w / 2.0).max(0.0);
    let (x0, x1, y1) = (body.x, body.right(), body.bottom());
    let mut segs = vec![Seg::MoveTo(x0 - s, 0.0)];
    if s > 0.0 {
        segs.push(Seg::ArcTo(s, s, 0.0, false, true, x0, s.min(body.h)));
    }
    segs.push(Seg::LineTo(x0, (y1 - r).max(0.0)));
    segs.push(Seg::ArcTo(r, r, 0.0, false, false, x0 + r, y1));
    segs.push(Seg::LineTo(x1 - r, y1));
    segs.push(Seg::ArcTo(r, r, 0.0, false, false, x1, (y1 - r).max(0.0)));
    segs.push(Seg::LineTo(x1, s.min(body.h)));
    if s > 0.0 {
        segs.push(Seg::ArcTo(s, s, 0.0, false, true, x1 + s, 0.0));
    }
    segs.push(Seg::Close);
    segs
}

// ---------------------------------------------------------------- Canvas

/// Drawing API used by pages and activities. Coordinates are DIPs.
pub struct Canvas<'a> {
    g: &'a mut Gfx,
    cr: &'a cairo::Context,
    /// Global opacity multiplier applied to everything drawn.
    alpha: f32,
    /// The context's transform when the canvas began (DIPs to pixels).
    base: Matrix3x2,
    /// Clips and shape masks pushed and not yet popped (saved graphics states).
    stack: usize,
}

#[allow(dead_code)]
impl<'a> Canvas<'a> {
    /// Same answer as the other renderers: hit testing is the app's job,
    /// not the pixels'.
    pub fn on_gpu(&self) -> bool {
        true
    }

    pub fn alpha(&self) -> f32 {
        self.alpha
    }

    pub fn set_alpha(&mut self, a: f32) {
        self.alpha = a.clamp(0.0, 1.0);
    }

    /// Run `f` with opacity multiplied by `a`.
    pub fn with_alpha<R>(&mut self, a: f32, f: impl FnOnce(&mut Canvas<'a>) -> R) -> R {
        let prev = self.alpha;
        self.alpha = (prev * a).clamp(0.0, 1.0);
        let r = f(self);
        self.alpha = prev;
        r
    }

    /// Pango places glyphs where they are asked (no hinting), so there is
    /// nothing to switch. Returns the previous setting.
    pub fn set_text_snap(&mut self, _on: bool) -> bool {
        true
    }

    fn rgba(&self, c: Color) -> (f64, f64, f64, f64) {
        let c = c.mul_alpha(self.alpha);
        (c.r as f64, c.g as f64, c.b as f64, c.a.clamp(0.0, 1.0) as f64)
    }

    fn set_fill(&self, c: Color) {
        let k = self.rgba(self.g.look.paint(c));
        self.cr.set_source_rgba(k.0, k.1, k.2, k.3);
    }

    fn set_stroke(&self, c: Color, width: f32) {
        self.set_fill(c);
        self.cr.set_line_width(width as f64);
    }

    /// Text and icons take a coloured label's shade, not a fill's.
    fn set_text_fill(&self, c: Color) {
        let k = self.rgba(self.g.look.paint_text(c));
        self.cr.set_source_rgba(k.0, k.1, k.2, k.3);
    }

    /// The theme's look (how the canvas paints the colours it is given).
    pub fn look(&self) -> &'static Look {
        self.g.look
    }

    /// Run `f` painting colours exactly as given, outside the theme (Oyen's
    /// own face).
    pub fn unthemed<R>(&mut self, f: impl FnOnce(&mut Canvas<'a>) -> R) -> R {
        let prev = self.g.look;
        self.g.look = &look::CLASSIC;
        let r = f(self);
        self.g.look = prev;
        r
    }

    pub fn scale(&self) -> f32 {
        self.g.scale()
    }

    pub fn fill_rect(&mut self, r: Rect, c: Color) {
        self.set_fill(c);
        self.cr.rectangle(r.x as f64, r.y as f64, r.w.max(0.0) as f64, r.h.max(0.0) as f64);
        let _ = self.cr.fill();
    }

    fn add_rrect(&self, r: Rect, radius: f32) {
        let rad = radius.min(r.w / 2.0).min(r.h / 2.0).max(0.0) as f64;
        let (x, y, w, h) = (r.x as f64, r.y as f64, r.w as f64, r.h as f64);
        if rad <= 0.0 {
            self.cr.rectangle(x, y, w, h);
            return;
        }
        use std::f64::consts::PI;
        self.cr.new_sub_path();
        self.cr.arc(x + w - rad, y + rad, rad, -PI / 2.0, 0.0);
        self.cr.arc(x + w - rad, y + h - rad, rad, 0.0, PI / 2.0);
        self.cr.arc(x + rad, y + h - rad, rad, PI / 2.0, PI);
        self.cr.arc(x + rad, y + rad, rad, PI, 3.0 * PI / 2.0);
        self.cr.close_path();
    }

    pub fn fill_rrect(&mut self, r: Rect, radius: f32, c: Color) {
        if r.w <= 0.0 || r.h <= 0.0 {
            return;
        }
        self.set_fill(c);
        self.cr.new_path();
        self.add_rrect(r, radius);
        let _ = self.cr.fill();
    }

    pub fn stroke_rrect(&mut self, r: Rect, radius: f32, c: Color, width: f32) {
        let r = r.inset(width / 2.0, width / 2.0);
        if r.w <= 0.0 || r.h <= 0.0 {
            return;
        }
        self.set_stroke(c, width);
        self.cr.new_path();
        self.add_rrect(r, radius);
        let _ = self.cr.stroke();
    }

    pub fn fill_circle(&mut self, c: Point, radius: f32, color: Color) {
        self.set_fill(color);
        self.cr.new_path();
        self.cr.arc(c.x as f64, c.y as f64, radius.max(0.0) as f64, 0.0, std::f64::consts::TAU);
        let _ = self.cr.fill();
    }

    pub fn stroke_circle(&mut self, c: Point, radius: f32, color: Color, width: f32) {
        self.set_stroke(color, width);
        self.cr.new_path();
        self.cr.arc(c.x as f64, c.y as f64, radius.max(0.0) as f64, 0.0, std::f64::consts::TAU);
        let _ = self.cr.stroke();
    }

    pub fn line(&mut self, a: Point, b: Point, c: Color, width: f32) {
        self.set_stroke(c, width);
        self.cr.new_path();
        self.cr.move_to(a.x as f64, a.y as f64);
        self.cr.line_to(b.x as f64, b.y as f64);
        let _ = self.cr.stroke();
    }

    /// Arc clockwise from 12 o'clock: starts at `start` (0..1 of a turn) and
    /// spans `sweep` (0..1). Round caps.
    pub fn arc(&mut self, c: Point, radius: f32, start: f32, sweep: f32, color: Color, width: f32) {
        let sweep = sweep.clamp(0.0, 1.0);
        if sweep <= 0.0005 {
            return;
        }
        if sweep >= 0.9995 {
            self.stroke_circle(c, radius, color, width);
            return;
        }
        let ang = |f: f32| (f * std::f32::consts::TAU - std::f32::consts::FRAC_PI_2) as f64;
        self.set_stroke(color, width);
        self.cr.new_path();
        self.cr.arc(c.x as f64, c.y as f64, radius.max(0.0) as f64, ang(start), ang(start + sweep));
        let _ = self.cr.stroke();
    }

    /// Progress ring: full track circle plus a progress arc on top.
    pub fn ring(&mut self, c: Point, radius: f32, width: f32, progress: f32, track: Color, fill: Color) {
        self.stroke_circle(c, radius, track, width);
        self.arc(c, radius, 0.0, progress, fill, width);
    }

    /// Fill and/or stroke arbitrary path segments.
    pub fn path(&mut self, segs: &[Seg], fill: Option<Color>, stroke: Option<(Color, f32)>) {
        if let Some(f) = fill {
            self.set_fill(f);
            self.cr.new_path();
            append_path(self.cr, segs);
            let _ = self.cr.fill();
        }
        if let Some((c, w)) = stroke {
            self.set_stroke(c, w);
            self.cr.new_path();
            append_path(self.cr, segs);
            let _ = self.cr.stroke();
        }
    }

    /// A vertical gradient pattern through `stops` between `y0` and `y1`,
    /// the end colours carrying on beyond (as Direct2D's gradient brush does).
    fn vgradient(&self, y0: f32, y1: f32, stops: &[(f32, Color)]) -> LinearGradient {
        let g = LinearGradient::new(0.0, y0 as f64, 0.0, y1 as f64);
        g.set_extend(Extend::Pad);
        for &(t, c) in stops {
            let k = self.rgba(self.g.look.paint(c));
            g.add_color_stop_rgba(t as f64, k.0, k.1, k.2, k.3);
        }
        g
    }

    fn fill_path_gradient(&mut self, segs: &[Seg], g: &LinearGradient) {
        let _ = self.cr.save();
        self.cr.new_path();
        append_path(self.cr, segs);
        self.cr.clip();
        let _ = self.cr.set_source(g);
        let _ = self.cr.paint();
        let _ = self.cr.restore();
    }

    /// Fill a path with `c` fading from `alpha0` at height `y0` to `alpha1`
    /// at `y1` (a vertical gradient, as under Stats' charts).
    pub fn fill_path_fade(&mut self, segs: &[Seg], c: Color, y0: f32, y1: f32, alpha0: f32, alpha1: f32) {
        let g = self.vgradient(y0, y1, &[(0.0, c.mul_alpha(alpha0)), (1.0, c.mul_alpha(alpha1))]);
        self.fill_path_gradient(segs, &g);
    }

    /// Fill a path with a vertical gradient through `stops` (where between
    /// `y0` and `y1`, 0 to 1, and the colour there).
    pub fn fill_path_stops(&mut self, segs: &[Seg], y0: f32, y1: f32, stops: &[(f32, Color)]) {
        if stops.len() < 2 {
            return;
        }
        let g = self.vgradient(y0, y1, &stops[..stops.len().min(8)]);
        self.fill_path_gradient(segs, &g);
    }

    /// A soft shadow round the rounded rectangle `r` (corner `radius`): `c`
    /// at the opacity `ramp` gives by distance from the edge (DIPs, negative
    /// inside, in order), from its first stop inside the edge to its last
    /// outside it, where it should reach 0. The same gradient pieces as the
    /// other renderers (see `pill::shape::shadow_plan`), each clipped to its
    /// rectangle.
    pub fn rrect_shadow(&mut self, r: Rect, radius: f32, c: Color, ramp: &[(f32, f32)]) {
        let Some(plan) = crate::pill::shape::shadow_plan(r, radius, ramp, self.scale()) else { return };
        let paint = self.g.look.paint(c);
        let stops: Vec<(f64, (f64, f64, f64, f64))> = plan.stops.iter().take(16).map(|&(p, a)| (p as f64, self.rgba(paint.mul_alpha(a)))).collect();
        let reach = plan.reach as f64;
        for (square, o) in plan.corners.into_iter().flatten() {
            let g = RadialGradient::new(o.x as f64, o.y as f64, 0.0, o.x as f64, o.y as f64, reach);
            g.set_extend(Extend::Pad);
            for (p, k) in &stops {
                g.add_color_stop_rgba(*p, k.0, k.1, k.2, k.3);
            }
            let _ = self.cr.save();
            self.cr.rectangle(square.x as f64, square.y as f64, square.w as f64, square.h as f64);
            self.cr.clip();
            let _ = self.cr.set_source(&g);
            let _ = self.cr.paint();
            let _ = self.cr.restore();
        }
        for (strip, a, b) in plan.sides.into_iter().flatten() {
            let g = LinearGradient::new(a.x as f64, a.y as f64, b.x as f64, b.y as f64);
            g.set_extend(Extend::Pad);
            for (p, k) in &stops {
                g.add_color_stop_rgba(*p, k.0, k.1, k.2, k.3);
            }
            let _ = self.cr.save();
            self.cr.rectangle(strip.x as f64, strip.y as f64, strip.w as f64, strip.h as f64);
            self.cr.clip();
            let _ = self.cr.set_source(&g);
            let _ = self.cr.paint();
            let _ = self.cr.restore();
        }
        if let Some((m, a)) = plan.middle {
            let k = self.rgba(paint.mul_alpha(a));
            self.cr.set_source_rgba(k.0, k.1, k.2, k.3);
            self.cr.rectangle(m.x as f64, m.y as f64, m.w as f64, m.h as f64);
            let _ = self.cr.fill();
        }
    }

    /// The island silhouette: flat top flush with the screen edge, concave
    /// "shoulders" flaring into the top edge and rounded bottom corners.
    /// `body` is the main rectangle; shoulders extend `shoulder` DIPs outside it.
    pub fn notch(&mut self, body: Rect, radius: f32, shoulder: f32, fill: Color, border: Option<Color>) {
        self.path(&notch_segments(body, radius, shoulder), Some(fill), None);
        if let Some(b) = border {
            // Stroke only the sides and bottom: stroking the closing top segment
            // or the shoulders leaves a grey seam against the screen edge.
            let s = shoulder.max(0.0);
            let r = radius.min(body.h).min(body.w / 2.0).max(0.0);
            let (x0, x1, y1) = (body.x, body.right(), body.bottom());
            let top = s.min(body.h);
            let segs = [
                Seg::MoveTo(x0, top),
                Seg::LineTo(x0, (y1 - r).max(top)),
                Seg::ArcTo(r, r, 0.0, false, false, x0 + r, y1),
                Seg::LineTo(x1 - r, y1),
                Seg::ArcTo(r, r, 0.0, false, false, x1, (y1 - r).max(top)),
                Seg::LineTo(x1, top),
            ];
            self.path(&segs, None, Some((b, 1.0)));
        }
    }

    /// Restore the graphics state saved by a clip or mask, keeping the
    /// transform set since (clips here never undo a transform, as elsewhere).
    fn pop_state(&mut self) {
        if self.stack == 0 {
            return;
        }
        let m = self.cr.matrix();
        let _ = self.cr.restore();
        self.stack -= 1;
        self.cr.set_matrix(m);
    }

    /// Mask subsequent drawing to the island silhouette (anti-aliased) until
    /// [`Canvas::pop_shape_mask`].
    pub fn push_shape_mask(&mut self, body: Rect, radius: f32, shoulder: f32) {
        self.push_outline_mask(&notch_segments(body, radius, shoulder));
    }

    /// Mask subsequent drawing to the closed outline `segs` until
    /// [`Canvas::pop_shape_mask`] (the floating island's outline).
    pub fn push_outline_mask(&mut self, segs: &[Seg]) {
        let _ = self.cr.save();
        self.stack += 1;
        self.cr.new_path();
        append_path(self.cr, segs);
        self.cr.clip();
    }

    pub fn pop_shape_mask(&mut self) {
        self.pop_state();
    }

    /// Draw text in `r`. Single-line text is ellipsized; see [`TextStyle`].
    pub fn text(&mut self, s: &str, r: Rect, st: &TextStyle) {
        if s.is_empty() || r.w <= 0.0 || r.h <= 0.0 {
            return;
        }
        let lay = self.g.layout(s, st, r.w);
        self.set_text_fill(st.color);
        let total = lay.lines as f32 * lay.line_h;
        let y = if st.vcenter { r.y + (r.h - total) / 2.0 } else { r.y };
        self.cr.move_to(r.x as f64, y as f64);
        pangocairo::functions::update_layout(self.cr, &lay.layout);
        pangocairo::functions::show_layout(self.cr, &lay.layout);
    }

    /// Measure text: (width, height) in DIPs, laid out within `max_w`.
    pub fn measure(&mut self, s: &str, st: &TextStyle, max_w: f32) -> (f32, f32) {
        let mut st = *st;
        st.align = Align::Left;
        let lay = self.g.layout(s, &st, max_w.max(1.0));
        (lay.width.min(max_w.max(1.0)), lay.lines as f32 * lay.line_h)
    }

    /// Draw an image cover-fitted into `r` with rounded corners.
    pub fn image(&mut self, img: &Image, r: Rect, radius: f32) {
        self.image_as(img, r, radius, false);
    }

    /// Draw an image that was painted for exactly the pixels `r` covers
    /// (the Diorama theme's picture), each pixel as it is: pixel art must
    /// not be smoothed. `r` sits on whole pixels.
    pub fn image_exact(&mut self, img: &Image, r: Rect, radius: f32) {
        self.image_as(img, r, radius, true);
    }

    fn image_as(&mut self, img: &Image, r: Rect, radius: f32, exact: bool) {
        if img.width == 0 || img.height == 0 || r.w <= 0.0 || r.h <= 0.0 {
            return;
        }
        let Some(surf) = self.g.surface(img) else { return };
        let (iw, ih) = (img.width as f32, img.height as f32);
        let s = (r.w / iw).max(r.h / ih);
        let (dw, dh) = (iw * s, ih * s);
        let ox = r.x + (r.w - dw) / 2.0;
        let oy = r.y + (r.h - dh) / 2.0;
        let _ = self.cr.save();
        self.cr.new_path();
        self.add_rrect(r, radius);
        self.cr.clip();
        self.cr.translate(ox as f64, oy as f64);
        self.cr.scale(s as f64, s as f64);
        if self.cr.set_source_surface(&surf, 0.0, 0.0).is_ok() {
            self.cr.source().set_filter(if exact { Filter::Nearest } else { Filter::Good });
            let _ = self.cr.paint_with_alpha(self.alpha as f64);
        }
        let _ = self.cr.restore();
    }

    /// Let go of the renderer's copy of `img`. For a picture that is painted
    /// anew now and then (the Diorama theme's pill), so the copies of its
    /// earlier paintings don't wait in the cache for its next sweep.
    pub fn forget_image(&mut self, img: &Image) {
        self.g.images.remove(&img.id);
    }

    /// Draw a vector icon (24×24 design grid) scaled into `r`.
    pub fn icon(&mut self, icon: Icon, r: Rect, color: Color) {
        let paths = self.g.icon_paths(icon);
        if paths.is_empty() {
            return;
        }
        let s = r.w.min(r.h) / 24.0;
        let ox = r.x + (r.w - 24.0 * s) / 2.0;
        let oy = r.y + (r.h - 24.0 * s) / 2.0;
        let _ = self.cr.save();
        self.cr.translate(ox as f64, oy as f64);
        self.cr.scale(s as f64, s as f64);
        self.set_text_fill(color);
        self.cr.set_line_width(icons::STROKE as f64);
        for (segs, fill) in paths.iter() {
            self.cr.new_path();
            append_path(self.cr, segs);
            if *fill {
                let _ = self.cr.fill();
            } else {
                let _ = self.cr.stroke();
            }
        }
        let _ = self.cr.restore();
    }

    /// Clip subsequent drawing to `r` until [`Canvas::unclip`].
    pub fn clip(&mut self, r: Rect) {
        let _ = self.cr.save();
        self.stack += 1;
        self.cr.new_path();
        self.cr.rectangle(r.x as f64, r.y as f64, r.w.max(0.0) as f64, r.h.max(0.0) as f64);
        self.cr.clip();
    }

    pub fn unclip(&mut self) {
        self.pop_state();
    }

    fn set_transform(&mut self, rel: Matrix3x2) {
        self.cr.set_matrix((rel * self.base).to_cairo());
    }

    /// Translate subsequent drawing by (dx, dy) until [`Canvas::reset_transform`].
    pub fn translate(&mut self, dx: f32, dy: f32) {
        self.cr.translate(dx as f64, dy as f64);
    }

    pub fn reset_transform(&mut self) {
        self.set_transform(Matrix3x2::identity());
    }

    /// The current transform (pair with [`Canvas::restore_transform`]
    /// instead of `reset_transform`, which would also drop outer transforms).
    pub fn save_transform(&self) -> Matrix3x2 {
        Matrix3x2::from_cairo(self.cr.matrix()) * self.base.inverse()
    }

    pub fn restore_transform(&mut self, m: Matrix3x2) {
        self.set_transform(m);
    }

    /// Scale subsequent drawing by `s` about point `p` (on top of the current transform).
    pub fn scale_about(&mut self, p: Point, s: f32) {
        self.cr.transform(scale_about(p, s).to_cairo());
    }

    /// Draw `f` as one group covering `bounds`, composited at opacity `alpha`
    /// and moved by `xf` (on top of the current transform). Overlapping parts
    /// don't show through each other while it fades. `f` always runs, even
    /// when the group ends up invisible, so hit regions and animation state
    /// stay continuous.
    pub fn layered<R>(&mut self, _bounds: Rect, alpha: f32, xf: Matrix3x2, f: impl FnOnce(&mut Canvas<'a>) -> R) -> R {
        let a = (alpha * self.alpha).clamp(0.0, 1.0);
        let _ = self.cr.save();
        self.cr.transform(xf.to_cairo());
        let at_start = self.cr.matrix();
        self.cr.push_group();
        let outer_alpha = self.alpha;
        let depth = self.stack;
        self.alpha = 1.0;
        let r = f(self);
        while self.stack > depth {
            self.pop_state();
        }
        self.alpha = outer_alpha;
        self.cr.set_matrix(at_start);
        let _ = self.cr.pop_group_to_source();
        let _ = self.cr.paint_with_alpha(a as f64);
        let _ = self.cr.restore();
        r
    }
}

impl Drop for Canvas<'_> {
    fn drop(&mut self) {
        // A page that forgot an unclip mustn't leak a clip into the next frame.
        while self.stack > 0 {
            self.pop_state();
        }
    }
}

// ---------------------------------------------------------------- offscreen bitmaps

/// An offscreen premultiplied BGRA bitmap with a DIP canvas transform (top
/// left origin, y down), for `--render` and the tray icon.
pub struct Bitmap {
    surface: ImageSurface,
    cr: cairo::Context,
    pub w: usize,
    pub h: usize,
}

impl Bitmap {
    pub fn new(w: usize, h: usize, scale: f32) -> Option<Bitmap> {
        let surface = ImageSurface::create(Format::ARgb32, w as i32, h as i32).ok()?;
        let cr = cairo::Context::new(&surface).ok()?;
        cr.scale(scale as f64, scale as f64);
        Some(Bitmap { surface, cr, w, h })
    }

    pub fn ctx(&self) -> &cairo::Context {
        &self.cr
    }

    /// The pixels, top row first (premultiplied BGRA).
    pub fn pixels(&self) -> Vec<u8> {
        self.surface.flush();
        let stride = self.surface.stride() as usize;
        let (w, h) = (self.w, self.h);
        let p = unsafe { cairo::ffi::cairo_image_surface_get_data(self.surface.to_raw_none()) };
        if p.is_null() {
            return Vec::new();
        }
        let all = unsafe { std::slice::from_raw_parts(p as *const u8, stride * h) };
        let mut out = Vec::with_capacity(w * h * 4);
        for row in 0..h {
            out.extend_from_slice(&all[row * stride..row * stride + w * 4]);
        }
        out
    }

    pub fn surface(&self) -> &ImageSurface {
        &self.surface
    }
}
