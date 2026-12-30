//! The lens while selecting: a 160 DIP square centred on the
//! pixel it magnifies (the moving corner, or the pointer before the press), so the eye
//! never leaves it. Inside, the frozen picture around that pixel, nearest neighbour, as the
//! screen shows it: the outside of a rectangle selection dimmed and its edge a white line;
//! the pixel outlined black and white; "x, y" in a size-pill label under it.
//!
//! The colour picker's magnifier beside the pointer ([`super::magnifier`]) is another
//! control and stays as it is.
//!
//! Layout ([`lens`]) and motion ([`LensMotion`]) are pure; [`LensView::paint`] paints.

use std::fmt::Write as _;
use std::time::{Duration, Instant};

use snip_geometry::design::motion as table;
use snip_geometry::{Point, Rect, RectF, dip_to_px};

use super::motion::{LENS, Presence, progress};
use super::paint::{LABEL_SHADOW_PX, label_rect, paint_passing_label, shadow_layers, theme};
use crate::easing::decelerate;
use crate::overlay::dim_alpha;
use crate::painter::{Backdrop, Painter};
use crate::renderer::Image;

/// The lens's side, in DIPs.
pub const LENS_SIDE_DIP: f32 = 160.0;
/// Its corner radius (OverlayCornerRadius, the flyouts'), in DIPs.
const RADIUS_DIP: f32 = 8.0;
/// The gap between the lens and its "x, y" label, in DIPs.
const LABEL_GAP_DIP: f32 = 8.0;
/// How far its shadow (the flyouts': 8 down, blurred by 8) reaches past it, with room, in
/// DIPs.
const REACH_DIP: f32 = 32.0;
/// The pixel grid shows once a pixel is this wide, in DIPs: at ×10 only (and on the way
/// there).
const GRID_FROM_DIP: f32 = 8.0;
/// Under this many device pixels a magnified pixel gets no outline: early in the growth
/// it would hide the pixel itself.
const OUTLINE_FROM_PX: f32 = 3.0;

/// How long the lens takes to zoom to another level (Ctrl+wheel), on [`decelerate`].
pub const LENS_ZOOM: Duration = Duration::from_millis(table::FAST_MS);

/// How much the lens magnifies: one pixel of the picture is this many DIPs across.
/// Ctrl+wheel steps through them; [`LensZoom::X6`] is the default.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum LensZoom {
    /// A pixel is 4 DIPs.
    X4,
    /// A pixel is 6 DIPs.
    #[default]
    X6,
    /// A pixel is 10 DIPs, with a pixel grid.
    X10,
}

impl LensZoom {
    /// One pixel's side in DIPs.
    pub fn dip(self) -> f32 {
        match self {
            LensZoom::X4 => 4.0,
            LensZoom::X6 => 6.0,
            LensZoom::X10 => 10.0,
        }
    }

    /// One pixel's side in device pixels at `scale_percent`: a whole number, so every
    /// pixel of the picture is as wide as the next.
    pub fn cell_px(self, scale_percent: u32) -> f32 {
        dip_to_px(self.dip(), scale_percent).max(1) as f32
    }

    /// The next level in (`true`, the wheel turned up) or out; the same at either end.
    pub fn step(self, closer: bool) -> LensZoom {
        match (self, closer) {
            (LensZoom::X4, true) | (LensZoom::X10, false) => LensZoom::X6,
            (LensZoom::X6 | LensZoom::X10, true) => LensZoom::X10,
            (LensZoom::X4 | LensZoom::X6, false) => LensZoom::X4,
        }
    }
}

/// A lens placed on a monitor, in physical pixels of the virtual desktop.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Lens {
    /// The pixel it magnifies.
    pub at: Point,
    /// What its label reads ("x, y", [`position_text`]).
    pub readout: Point,
    /// The lens: [`LENS_SIDE_DIP`] square, centred on `at`'s pixel, kept inside the monitor.
    pub frame: Rect,
    /// How many device pixels one pixel of the picture covers (1.0: not magnified).
    pub magnification: f32,
    /// Where `at`'s magnified pixel lies: over `at` itself, wherever the frame is.
    pub pixel: RectF,
    /// The picture's pixels the frame shows (some partly), and where they are drawn.
    pub source: Rect,
    /// Where [`Lens::source`] is drawn, magnified; it covers the frame.
    pub dest: RectF,
    /// The "x, y" label: under the frame, or above it with no room below.
    pub label: RectF,
    /// The monitor's scale, in percent.
    pub scale_percent: u32,
    /// Pre-formatted `"x, y"` text in a fixed ASCII buffer so `lens()` and `paint_lens()`
    /// never heap-allocate or format `readout` twice per frame.
    label_buf: [u8; 32],
    label_len: u8,
}

/// Formats `at` as `"x, y"` into a stack buffer with zero heap allocation.
fn format_position_buf(at: Point) -> ([u8; 32], u8) {
    struct Buf {
        bytes: [u8; 32],
        len: usize,
    }
    impl std::fmt::Write for Buf {
        fn write_str(&mut self, s: &str) -> std::fmt::Result {
            let room = self.bytes.len() - self.len;
            let n = s.len().min(room);
            self.bytes[self.len..self.len + n].copy_from_slice(&s.as_bytes()[..n]);
            self.len += n;
            Ok(())
        }
    }
    let mut buf = Buf {
        bytes: [0u8; 32],
        len: 0,
    };
    let _ = write!(buf, "{}, {}", at.x, at.y);
    (buf.bytes, buf.len as u8)
}

impl Lens {
    /// The formatted `"x, y"` readout text.
    fn label_text(&self) -> &str {
        std::str::from_utf8(&self.label_buf[..usize::from(self.label_len)]).unwrap_or_default()
    }
    /// Where it paints: the frame, its shadow and its label.
    pub fn area(&self) -> Rect {
        let reach = dip_to_px(REACH_DIP, self.scale_percent);
        let f = self.frame;
        let frame = Rect {
            left: f.left - reach,
            top: f.top - reach,
            right: f.right + reach,
            bottom: f.bottom + reach,
        };
        let l = self.label;
        let shadow = LABEL_SHADOW_PX + 1;
        let label = Rect {
            left: l.left.floor() as i32 - shadow,
            top: l.top.floor() as i32 - shadow,
            right: l.right.ceil() as i32 + shadow,
            bottom: l.bottom.ceil() as i32 + shadow,
        };
        frame.union(&label)
    }

    /// Where the edge `x` between two columns of the picture (virtual-desktop pixels) lies
    /// in the lens.
    pub fn x(&self, x: i32) -> f32 {
        self.pixel.left + (x - self.at.x) as f32 * self.magnification
    }

    /// Where the edge `y` between two rows of the picture lies in the lens.
    pub fn y(&self, y: i32) -> f32 {
        self.pixel.top + (y - self.at.y) as f32 * self.magnification
    }

    /// `r` (virtual-desktop pixels) as the lens shows it.
    pub fn map(&self, r: Rect) -> RectF {
        RectF {
            left: self.x(r.left),
            top: self.y(r.top),
            right: self.x(r.right),
            bottom: self.y(r.bottom),
        }
    }
}

/// The lens magnifying the pixel `at` by `magnification` (device pixels per pixel of the
/// picture: [`LensZoom::cell_px`] once settled, [`LensLook::magnification`] while it
/// moves) on a monitor of `bounds` at `scale_percent`, its label reading `readout`.
///
/// The frame is centred on `at` and kept inside `bounds`; the picture is magnified about
/// `at` itself, so its pixel stays where it is on the screen even when the frame is
/// pushed off centre at an edge (it never flips). The magnified pixel starts on a whole
/// device pixel; with an odd [`Lens::magnification`] it is centred on `at` exactly.
pub fn lens(
    at: Point,
    readout: Point,
    bounds: Rect,
    scale_percent: u32,
    magnification: f32,
) -> Lens {
    let px = |dip: f32| dip_to_px(dip, scale_percent);
    let m = magnification.max(1.0);
    let side = px(LENS_SIDE_DIP).max(1);
    let place = |at: i32, low: i32, high: i32| (at - side / 2).min(high - side).max(low);
    let (left, top) = (
        place(at.x, bounds.left, bounds.right),
        place(at.y, bounds.top, bounds.bottom),
    );
    let frame = Rect {
        left,
        top,
        right: left + side,
        bottom: top + side,
    };
    // The magnified pixel, centred on `at`'s centre, from a whole device pixel.
    let start = |at: i32| (at as f32 + 0.5 - m / 2.0).floor();
    let pixel = RectF {
        left: start(at.x),
        top: start(at.y),
        right: start(at.x) + m,
        bottom: start(at.y) + m,
    };
    // The pixels covering the frame, then where they are drawn.
    let first = |edge: i32, cell: f32, at: i32| at + ((edge as f32 - cell) / m).floor() as i32;
    let last = |edge: i32, cell: f32, at: i32| at + ((edge as f32 - cell) / m).ceil() as i32;
    let source = Rect {
        left: first(frame.left, pixel.left, at.x),
        top: first(frame.top, pixel.top, at.y),
        right: last(frame.right, pixel.left, at.x),
        bottom: last(frame.bottom, pixel.top, at.y),
    };
    let (label_buf, label_len) = format_position_buf(readout);
    let mut lens = Lens {
        at,
        readout,
        frame,
        magnification: m,
        pixel,
        source,
        dest: RectF::default(),
        label: RectF::default(),
        scale_percent,
        label_buf,
        label_len,
    };
    lens.dest = lens.map(source);
    // The label, centred under the frame; above it where it would leave the monitor.
    let gap = px(LABEL_GAP_DIP) as f32;
    let (frame_top, frame_bottom) = (frame.top as f32, frame.bottom as f32);
    let bottom = bounds.bottom as f32;
    let sized = label_rect(lens.label_text(), 0.0, |_| 0.0, scale_percent);
    let (w, h) = (sized.right - sized.left, sized.bottom - sized.top);
    let centre = (frame.left + frame.right) as f32 / 2.0;
    let x = (centre - w / 2.0)
        .round()
        .min(bounds.right as f32 - w)
        .max(bounds.left as f32);
    let y = if frame_bottom + gap + h <= bottom {
        frame_bottom + gap
    } else {
        frame_top - gap - h
    };
    lens.label = RectF {
        left: x,
        top: y,
        right: x + w,
        bottom: y + h,
    };
    lens
}

/// A lens as the overlay shows it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LensView {
    /// Where it is and how much it magnifies.
    pub lens: Lens,
    /// The rectangle selection the overlay shows (virtual-desktop pixels), its outside
    /// dimmed and its edge outlined in the lens as on the screen; `None` for none (before
    /// the press) or for a freeform shape: no dim and no edge.
    pub selection: Option<Rect>,
    /// The overlay's dim outside the selection (0.0 to 1.0, as [`crate::OverlayView`]'s).
    pub dim: f32,
    /// Its opacity while it appears or goes, 0.0 to 1.0 ([`LensLook::opacity`]).
    pub opacity: f32,
}

impl LensView {
    /// Feeds what decides its pixels to `h`.
    pub fn hash_into(&self, h: &mut impl std::hash::Hasher) {
        use std::hash::Hash;
        let l = &self.lens;
        (l.at, l.readout, l.frame, l.scale_percent, self.selection).hash(h);
        let r = l.label;
        for f in [l.magnification, r.left, r.top, self.dim, self.opacity] {
            f.to_bits().hash(h);
        }
    }

    /// Paints it; `picture` is the frozen picture the overlay paints over and where its
    /// top-left pixel lies (virtual-desktop pixels). Nothing is read back: the graphics
    /// card copies the magnified pixels as it paints.
    pub fn paint(
        &self,
        p: &mut Painter<'_>,
        picture: Option<(&Image, Point)>,
        dark: bool,
        backdrop: &Backdrop,
    ) {
        let paint = |p: &mut Painter<'_>| paint_lens(p, self, picture, dark, backdrop);
        if self.opacity >= 1.0 {
            paint(p);
        } else if self.opacity > 0.0 {
            let area = RectF::from(self.lens.area());
            p.opacity_within(area, self.opacity, paint);
        }
    }
}

/// The lens's soft shadow, the flyouts', kept in `backdrop` (one picture per size and
/// theme).
fn paint_shadow(p: &mut Painter<'_>, frame: Rect, scale: u32, dark: bool, backdrop: &Backdrop) {
    let radius = dip_to_px(RADIUS_DIP, scale) as f32;
    let layers = shadow_layers(theme(dark).shadow, scale);
    p.soft_shadow(backdrop, RectF::from(frame), radius, &layers, 1.0);
}

/// Makes the lens's shadow at `scale_percent` in the `dark` or light theme and keeps it in
/// `backdrop`, so the first frame that shows a lens makes none. Call it with the painter
/// clipped to nothing.
pub(crate) fn prepare_lens(
    p: &mut Painter<'_>,
    scale_percent: u32,
    dark: bool,
    backdrop: &Backdrop,
) {
    let side = dip_to_px(LENS_SIDE_DIP, scale_percent).max(1);
    let frame = Rect {
        left: 0,
        top: 0,
        right: side,
        bottom: side,
    };
    paint_shadow(p, frame, scale_percent, dark, backdrop);
}

fn paint_lens(
    p: &mut Painter<'_>,
    view: &LensView,
    picture: Option<(&Image, Point)>,
    dark: bool,
    backdrop: &Backdrop,
) {
    let (lens, t) = (&view.lens, theme(dark));
    let scale = lens.scale_percent;
    let px = |dip: f32| dip_to_px(dip, scale) as f32;
    let r = RectF::from(lens.frame);
    let radius = px(RADIUS_DIP);
    let line = px(1.0).max(1.0);
    let m = lens.magnification;
    paint_shadow(p, lens.frame, scale, dark, backdrop);
    p.clip_round_rect(r, radius, |p| {
        p.fill_rect(r, t.solid);
        if let Some((image, origin)) = picture {
            picture_part(p, lens, image, origin);
        }
        if let Some(sel) = view.selection {
            // As on the screen: the outside dimmed, the edge a line just outside the last
            // pixel in.
            let hole = lens.map(sel);
            p.fill_around(r, hole, crate::backdrop::dim_bgra(dim_alpha(view.dim)));
            p.stroke_rect(hole.grow(line / 2.0), line, [0xff, 0xff, 0xff, 0xff]);
        }
        if m >= px(GRID_FROM_DIP) {
            // The colour picker's grid: a faint dark line at each pixel's right and bottom.
            let grid_line = [0, 0, 0, 0x24];
            let d = lens.dest;
            let (columns, rows) = (lens.source.width(), lens.source.height());
            for i in 1..=columns {
                let x = d.left + i as f32 * m;
                let band = RectF {
                    left: x - line,
                    right: x,
                    ..r
                };
                p.fill_rect(band, grid_line);
            }
            for i in 1..=rows {
                let y = d.top + i as f32 * m;
                let band = RectF {
                    top: y - line,
                    bottom: y,
                    ..r
                };
                p.fill_rect(band, grid_line);
            }
        }
        if m >= OUTLINE_FROM_PX {
            // The pixel: black just outside it, white just inside, so it shows on any
            // colour and its own colour still shows.
            let c = lens.pixel;
            p.stroke_rect(c.grow(line / 2.0), line, [0, 0, 0, 0xff]);
            p.stroke_rect(c.grow(-line / 2.0), line, [0xff, 0xff, 0xff, 0xff]);
        }
    });
    p.stroke_round_rect(r.grow(-line / 2.0), radius - line / 2.0, line, t.stroke);
    paint_passing_label(p, lens.label_text(), lens.label, dark, scale);
}

/// Paints the part of `image` (whose top-left pixel lies at `origin`) the lens shows,
/// magnified, nearest neighbour, in one scaled copy on the graphics card. Pixels off the
/// picture show the lens's fill.
fn picture_part(p: &mut Painter<'_>, lens: &Lens, image: &Image, origin: Point) {
    let size = image.size();
    let whole = Rect {
        left: origin.x,
        top: origin.y,
        right: origin.x + size.w as i32,
        bottom: origin.y + size.h as i32,
    };
    let Some(src) = lens.source.intersect(&whole) else {
        return;
    };
    let dest = lens.map(src);
    p.bitmap_nearest(image, src.translate(-origin.x, -origin.y), dest);
}

/// How the lens looks at one moment of its motion.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LensLook {
    /// The pixel it magnifies.
    pub at: Point,
    /// Its opacity, 0.0 to 1.0.
    pub opacity: f32,
    /// Device pixels per pixel of the picture, for [`lens`]: 1.0 as it begins to appear,
    /// [`LensZoom::cell_px`] once in.
    pub magnification: f32,
}

/// The lens's motion: it grows out of the pixels (magnification ×1 to its zoom, opacity 0
/// to 1, over [`table::FAST_MS`] on [`decelerate`]) and leaves the same way back (on
/// `accelerate`), a reversal midway carrying on from where it got to ([`LENS`]); a zoom
/// change moves from the magnification shown to the new one over [`LENS_ZOOM`]. It
/// follows its pixel exactly, with no easing. With Windows' "Animation effects" off every
/// change is at once.
#[derive(Debug, Clone, Copy)]
pub struct LensMotion {
    presence: Presence,
    enabled: bool,
    /// The pixel shown, kept while it leaves.
    at: Option<Point>,
    zoom: LensZoom,
    /// A zoom change under way: the zoom shown when it began (in DIPs per pixel, the
    /// magnification at that time's scale over it) and when.
    zoom_from: Option<(f32, Instant)>,
}

impl LensMotion {
    /// Not shown, at `zoom` (the one remembered for the session). `enabled` is Windows'
    /// "Animation effects" setting.
    pub const fn new(zoom: LensZoom, enabled: bool) -> LensMotion {
        LensMotion {
            presence: Presence::new(LENS, enabled),
            enabled,
            at: None,
            zoom,
            zoom_from: None,
        }
    }

    /// A live change of Animation effects finishes both the zoom and the entrance.
    pub fn set_enabled(&mut self, on: bool) {
        self.enabled = on;
        self.presence.set_enabled(on);
        if !on {
            self.zoom_from = None;
        }
    }

    /// At `now`, the lens shows on the pixel `at` (it appears, or follows it exactly), or
    /// goes (`None`: it leaves from the last pixel).
    pub fn show(&mut self, at: Option<Point>, now: Instant) {
        if let Some(at) = at {
            self.at = Some(at);
        }
        self.presence.set(at.is_some(), now);
    }

    /// Whether it shows (or is on its way in).
    pub fn shown(&self) -> bool {
        self.presence.shown()
    }

    /// Its zoom (the one it is on its way to).
    pub fn zoom(&self) -> LensZoom {
        self.zoom
    }

    /// The zoom becomes `zoom` at `now`, on a monitor at `scale_percent`: from the
    /// magnification shown then while the lens shows, at once while it does not.
    pub fn set_zoom(&mut self, zoom: LensZoom, scale_percent: u32, now: Instant) {
        if zoom == self.zoom {
            return;
        }
        let shown_dip = self.zoom_px(scale_percent, now) / scale(scale_percent);
        self.zoom = zoom;
        self.zoom_from = (self.enabled && self.presence.shown()).then_some((shown_dip, now));
    }

    /// The magnified pixel's side at full growth at `now`, in device pixels.
    fn zoom_px(&self, scale_percent: u32, now: Instant) -> f32 {
        let to = self.zoom.cell_px(scale_percent);
        let Some((from_dip, since)) = self.zoom_from else {
            return to;
        };
        let k = progress(
            now.saturating_duration_since(since),
            LENS_ZOOM,
            true,
            decelerate,
        );
        if k >= 1.0 {
            return to;
        }
        let from = from_dip * scale(scale_percent);
        from + (to - from) * k
    }

    /// How it looks at `now` on a monitor at `scale_percent`; `None` while it is gone.
    pub fn look(&self, scale_percent: u32, now: Instant) -> Option<LensLook> {
        let at = self.at?;
        let grown = match self.presence.at(now) {
            Some(a) => a.opacity,
            None if self.presence.shown() => 1.0,
            None => return None,
        };
        let zoom = self.zoom_px(scale_percent, now);
        Some(LensLook {
            at,
            opacity: grown,
            magnification: 1.0 + (zoom - 1.0) * grown,
        })
    }

    /// Whether it still moves at `now`: frames are needed until it settles.
    pub fn running(&self, now: Instant) -> bool {
        self.presence.running(now)
            || self
                .zoom_from
                .is_some_and(|(_, since)| now.saturating_duration_since(since) < LENS_ZOOM)
    }
}

fn scale(scale_percent: u32) -> f32 {
    scale_percent.max(1) as f32 / 100.0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(left: i32, top: i32, right: i32, bottom: i32) -> Rect {
        Rect {
            left,
            top,
            right,
            bottom,
        }
    }

    const SCREEN: Rect = Rect {
        left: 0,
        top: 0,
        right: 1920,
        bottom: 1080,
    };

    /// `at`'s own pixel on the screen lies inside its magnified pixel in the lens.
    fn under_its_spot(l: &Lens) -> bool {
        let (x, y) = (l.at.x as f32, l.at.y as f32);
        let c = l.pixel;
        c.left <= x && x + 1.0 <= c.right && c.top <= y && y + 1.0 <= c.bottom
    }

    #[test]
    fn zoom_levels_are_whole_device_pixels() {
        let cells = |s| [LensZoom::X4, LensZoom::X6, LensZoom::X10].map(|z| z.cell_px(s));
        assert_eq!(cells(100), [4.0, 6.0, 10.0]);
        assert_eq!(cells(150), [6.0, 9.0, 15.0]);
        assert_eq!(cells(125), [5.0, 8.0, 13.0]);
        assert_eq!(LensZoom::default(), LensZoom::X6);
        assert_eq!(LensZoom::X6.step(true), LensZoom::X10);
        assert_eq!(LensZoom::X10.step(true), LensZoom::X10);
        assert_eq!(LensZoom::X6.step(false), LensZoom::X4);
        assert_eq!(LensZoom::X4.step(false), LensZoom::X4);
        assert_eq!(LensZoom::X4.step(true), LensZoom::X6);
        assert_eq!(LensZoom::X10.step(false), LensZoom::X6);
    }

    #[test]
    fn centred_on_the_pixel() {
        let at = Point { x: 1000, y: 500 };
        let l = lens(at, Point { x: 1000, y: 500 }, SCREEN, 100, 6.0);
        assert_eq!(l.frame, rect(920, 420, 1080, 580));
        // A 6-pixel cell is centred to half a pixel: it starts on a whole pixel.
        assert_eq!(l.pixel, RectF::from(rect(997, 497, 1003, 503)));
        assert!(under_its_spot(&l));
        // The pixels drawn cover the frame, the edge ones partly.
        assert!(l.dest.left <= 920.0 && l.dest.left > 914.0, "{:?}", l.dest);
        assert!(
            l.dest.right >= 1080.0 && l.dest.right < 1086.0,
            "{:?}",
            l.dest
        );
        assert!(
            l.dest.top <= 420.0 && l.dest.bottom >= 580.0,
            "{:?}",
            l.dest
        );
        assert_eq!(l.source.width() as f32 * 6.0, l.dest.right - l.dest.left);
        // "1000, 500" in a size pill 8 DIPs under the lens, centred.
        assert_eq!(l.label.top, 588.0);
        assert_eq!(l.label.bottom - l.label.top, 24.0);
        let mid = (l.label.left + l.label.right) / 2.0;
        assert!((mid - 1000.0).abs() <= 0.5, "{:?}", l.label);
        assert!(l.area().contains(Point { x: 1000, y: 611 }));
        // Unmagnified, it shows the screen under it as it is.
        let flat = lens(at, at, SCREEN, 100, 1.0);
        assert_eq!(flat.pixel, RectF::from(rect(1000, 500, 1001, 501)));
        assert_eq!(flat.source, flat.frame);
        assert_eq!(flat.dest, RectF::from(flat.frame));
    }

    #[test]
    fn at_each_edge_it_stays_inside_and_the_pixel_stays_put() {
        let side = 160;
        for at in [
            Point { x: 0, y: 500 },
            Point { x: 3, y: 500 },
            Point { x: 1919, y: 500 },
            Point { x: 1000, y: 0 },
            Point { x: 1000, y: 1079 },
            Point { x: 1, y: 1078 },
            Point { x: 1918, y: 2 },
        ] {
            let l = lens(at, at, SCREEN, 100, 6.0);
            let f = l.frame;
            assert_eq!((f.width(), f.height()), (side, side), "{at:?}");
            assert!(
                f.left >= 0 && f.top >= 0 && f.right <= 1920 && f.bottom <= 1080,
                "{at:?}: {f:?}"
            );
            assert!(under_its_spot(&l), "{at:?}: {:?}", l.pixel);
            assert!(l.dest.left <= f.left as f32 && l.dest.right >= f.right as f32);
            assert!(l.dest.top <= f.top as f32 && l.dest.bottom >= f.bottom as f32);
        }
        // Pushed in at the left edge: not centred, the pixel still over its spot.
        let l = lens(
            Point { x: 3, y: 500 },
            Point { x: 3, y: 500 },
            SCREEN,
            100,
            6.0,
        );
        assert_eq!(l.frame.left, 0);
        assert_eq!(l.pixel.left, 0.0);
        // On a monitor left of the main one.
        let left = rect(-1920, 0, 0, 1080);
        let at = Point { x: -1, y: 1079 };
        let l = lens(at, at, left, 100, 6.0);
        assert_eq!(l.frame, rect(-160, 920, 0, 1080));
        assert!(under_its_spot(&l));
    }

    #[test]
    fn label_goes_above_with_no_room_below() {
        let at = Point { x: 1000, y: 1000 };
        let l = lens(at, at, SCREEN, 100, 6.0);
        assert_eq!(l.frame.bottom, 1080);
        assert_eq!(l.label.bottom, l.frame.top as f32 - 8.0);
        // Room below but not for the label: above too.
        let at = Point { x: 1000, y: 970 };
        let l = lens(at, at, SCREEN, 100, 6.0);
        assert_eq!(l.frame.bottom, 1050);
        assert_eq!(l.label.bottom, 882.0);
        // Just room: below.
        let at = Point { x: 1000, y: 968 };
        let l = lens(at, at, SCREEN, 100, 6.0);
        assert_eq!(
            (l.frame.bottom, l.label.top, l.label.bottom),
            (1048, 1056.0, 1080.0)
        );
        assert!(l.area().contains(Point { x: 1000, y: 1079 }));
    }

    #[test]
    fn at_150_percent() {
        let at = Point { x: 1000, y: 500 };
        let l = lens(at, at, SCREEN, 150, LensZoom::X6.cell_px(150));
        assert_eq!(l.frame, rect(880, 380, 1120, 620));
        // A 9-pixel cell, centred on the pixel exactly.
        assert_eq!(l.pixel, RectF::from(rect(996, 496, 1005, 505)));
        assert_eq!(l.label.top, 620.0 + 12.0);
        assert_eq!(l.label.bottom - l.label.top, 36.0);
    }

    #[test]
    fn effects_change_settles_the_lens_without_replaying() {
        let start = Instant::now();
        let mut lens = LensMotion::new(LensZoom::X6, true);
        lens.show(Some(Point::default()), start);
        let now = start + Duration::from_millis(table::FASTER_MS) / 2;
        assert!(lens.running(now));
        lens.set_enabled(false);
        assert!(!lens.running(now));
        assert_eq!(lens.look(100, now).unwrap().opacity, 1.0);
        lens.set_enabled(true);
        assert!(!lens.running(now));
    }

    #[test]
    fn turning_back_midway_carries_on_from_where_it_got_to() {
        let (t0, at) = (Instant::now(), Point { x: 40, y: 30 });
        let mut m = LensMotion::new(LensZoom::X6, true);
        assert_eq!(m.look(100, t0), None);
        m.show(Some(at), t0);
        let first = m.look(100, t0).unwrap();
        assert_eq!((first.opacity, first.magnification), (0.0, 1.0));
        let mid = t0 + Duration::from_millis(60);
        let half = m.look(100, mid).unwrap();
        assert!(half.opacity > 0.3 && half.opacity < 1.0, "{half:?}");
        assert!(half.magnification > 1.0 && half.magnification < 6.0);
        // It follows its pixel at once.
        let moved = Point { x: 45, y: 31 };
        m.show(Some(moved), mid);
        let follow = m.look(100, mid).unwrap();
        assert_eq!(follow, LensLook { at: moved, ..half });
        // Going now: from where it is, no jump, then down and out.
        m.show(None, mid);
        assert_eq!(m.look(100, mid), Some(follow));
        let later = m.look(100, mid + Duration::from_millis(100));
        let later = later.unwrap();
        assert!(later.opacity < half.opacity && later.magnification < half.magnification);
        assert_eq!(later.at, moved);
        let gone = mid + Duration::from_millis(table::FAST_MS + 1);
        assert_eq!(m.look(100, gone), None);
        assert!(!m.running(gone));
    }

    #[test]
    fn zoom_changes_glide_and_without_effects_all_is_at_once() {
        let (t0, at) = (Instant::now(), Point { x: 40, y: 30 });
        let mut m = LensMotion::new(LensZoom::X6, true);
        m.show(Some(at), t0);
        let t1 = t0 + Duration::from_millis(table::FAST_MS + 1);
        assert_eq!(m.look(150, t1).map(|l| l.magnification), Some(9.0));
        m.set_zoom(LensZoom::X10, 150, t1);
        assert_eq!(m.look(150, t1).map(|l| l.magnification), Some(9.0));
        let z = m
            .look(150, t1 + LENS_ZOOM / 2)
            .map_or(0.0, |l| l.magnification);
        assert!(z > 9.0 && z < 15.0, "{z}");
        let t2 = t1 + LENS_ZOOM + Duration::from_millis(1);
        assert_eq!(m.look(150, t2).map(|l| l.magnification), Some(15.0));
        assert!(!m.running(t2));

        let mut off = LensMotion::new(LensZoom::X6, false);
        off.show(Some(at), t0);
        let look = off.look(100, t0).unwrap();
        assert_eq!((look.opacity, look.magnification), (1.0, 6.0));
        off.set_zoom(LensZoom::X4, 100, t0);
        assert_eq!(off.look(100, t0).map(|l| l.magnification), Some(4.0));
        off.show(None, t0);
        assert_eq!(off.look(100, t0), None);
        assert!(!off.running(t0));
    }
}
