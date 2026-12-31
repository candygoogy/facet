//! The editor window's pure parts: zoom, the window's size, where the
//! picture sits on the canvas, the crop rectangle's handles, the editor's keys and when an
//! edit goes to the clipboard by itself. No Windows calls; `editor_window` uses them.

use std::path::Path;

use snip_draw::{Effect, KeyEdit};
use snip_geometry::{Handle, Point, PointF, Rect, RectF, Size, dip_to_px};

/// The smallest and largest manual zoom.
pub const MIN_ZOOM: f32 = 0.1;
/// See [`MIN_ZOOM`].
pub const MAX_ZOOM: f32 = 8.0;
/// One wheel notch or one Ctrl+plus multiplies the zoom by this (TODO(observe)).
pub const ZOOM_STEP: f32 = 1.1;
/// The zoom slider's right end ("Maximum zoom"); its left end, 0, is "Best fit" (`ZoomSliderMin_Tooltip`,
/// `ZoomSliderMax_Tooltip`). A drag sets whole positions.
pub use snip_render::ZOOM_SLIDER_END;

/// Where zoom `factor` sits on the zoom slider: 0 at `fit` (the best fit), up to
/// [`ZOOM_SLIDER_END`] at [`MAX_ZOOM`], on a ratio scale (each position the last times the
/// same factor), so the range of up to 80 times reads evenly. Below best fit it stays at 0.
pub fn zoom_slider_position(factor: f32, fit: f32) -> f32 {
    let lo = fit.clamp(MIN_ZOOM, MAX_ZOOM);
    let span = (MAX_ZOOM / lo).ln();
    if span <= f32::EPSILON {
        return ZOOM_SLIDER_END;
    }
    let t = (factor.max(lo) / lo).ln() / span;
    (t * ZOOM_SLIDER_END).clamp(0.0, ZOOM_SLIDER_END)
}

/// The zoom at slider position `pos`, the inverse of [`zoom_slider_position`]: `fit` at 0,
/// [`MAX_ZOOM`] at [`ZOOM_SLIDER_END`].
pub fn zoom_at_slider(pos: f32, fit: f32) -> f32 {
    let lo = fit.clamp(MIN_ZOOM, MAX_ZOOM);
    let t = pos / ZOOM_SLIDER_END;
    if t >= 1.0 {
        return MAX_ZOOM;
    }
    (lo * (MAX_ZOOM / lo).powf(t.max(0.0))).clamp(lo, MAX_ZOOM)
}

/// What one wheel notch reports (`WHEEL_DELTA`).
pub const WHEEL_DELTA: i32 = 120;

/// The title bar's height (Windows' own), the command row's, and the space round the
/// picture at fit zoom, in DIPs.
const TITLE_DIP: f32 = 32.0;
const ROW_DIP: f32 = 48.0;
/// Space round the picture at fit zoom, in DIPs.
pub const MARGIN_DIP: f32 = 48.0;
/// The window's size on open: at least this, at most [`MAX_SHARE`] of the work area
/// (TODO(observe)).
const MIN_WINDOW_DIP: (f32, f32) = (800.0, 500.0);
const MAX_SHARE: f32 = 0.8;
/// The crop rectangle's smallest side, in picture pixels ("Minimum crop size reached";
/// TODO(observe) Snipping Tool's size).
pub const MIN_CROP_PX: i32 = 8;

/// Below this zoom a picture shown whole counts as too small to read: a tall one then opens
/// fitted to its width ([`Zoom::fit_width`]).
const TALL_WHOLE: f32 = 0.25;

/// How far the picture is enlarged on screen: screen pixels per picture pixel.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Zoom {
    /// From [`MIN_ZOOM`] to [`MAX_ZOOM`]. An automatic fit beside a
    /// narrow editor panel can temporarily go lower for a wide picture.
    pub factor: f32,
}

impl Zoom {
    /// The zoom that shows all of `picture` inside `viewport`, never above 1.0 (a small
    /// picture is not enlarged) nor below [`MIN_ZOOM`].
    pub fn fit(picture: Size, viewport: Size) -> Zoom {
        if picture.w == 0 || picture.h == 0 || viewport.w == 0 || viewport.h == 0 {
            return Zoom { factor: 1.0 };
        }
        let across = viewport.w as f32 / picture.w as f32;
        let down = viewport.h as f32 / picture.h as f32;
        Zoom {
            factor: across.min(down).clamp(MIN_ZOOM, 1.0),
        }
    }

    /// The zoom a tall picture opens at instead of [`Zoom::fit`]: fitted to the width,
    /// never above 1.0, when showing it whole would put it under a quarter of its size
    /// while its width fits at twice that or more. This keeps the top legible instead of
    /// shrinking the whole picture to a narrow strip. `None` for every other picture.
    pub fn fit_width(picture: Size, viewport: Size) -> Option<Zoom> {
        if picture.w == 0 || picture.h == 0 || viewport.w == 0 || viewport.h == 0 {
            return None;
        }
        let across = (viewport.w as f32 / picture.w as f32).min(1.0);
        let down = viewport.h as f32 / picture.h as f32;
        (down < TALL_WHOLE && across >= 2.0 * down).then(|| Zoom {
            factor: across.clamp(MIN_ZOOM, 1.0),
        })
    }

    /// `wheel_notches` steps of [`ZOOM_STEP`] in (positive) or out, kept within
    /// [`MIN_ZOOM`]..=[`MAX_ZOOM`], around the window point `around`: with the picture's
    /// top-left at `pan` before, returns the zoom and where the top-left goes so the picture
    /// point under `around` stays under it.
    pub fn step(&self, wheel_notches: i32, around: PointF, pan: PointF) -> (Zoom, PointF) {
        // Clamped before multiplying: a thousand notches must not overflow to infinity.
        let n = wheel_notches.clamp(-200, 200);
        self.set(self.factor * ZOOM_STEP.powi(n), around, pan)
    }

    /// The zoom set to `factor` (clamped) around `around`, as [`Zoom::step`] does.
    pub fn set(&self, factor: f32, around: PointF, pan: PointF) -> (Zoom, PointF) {
        let factor = factor.clamp(MIN_ZOOM, MAX_ZOOM);
        let q = PointF {
            x: (around.x - pan.x) / self.factor,
            y: (around.y - pan.y) / self.factor,
        };
        (
            Zoom { factor },
            PointF {
                x: around.x - q.x * factor,
                y: around.y - q.y * factor,
            },
        )
    }
}

/// Whole wheel notches from a wheel message's `delta`, with what is left of a
/// high-resolution wheel's partial notches kept in `rest` for the next message.
pub fn notches(rest: &mut i32, delta: i32) -> i32 {
    let total = *rest + delta;
    let n = total / WHEEL_DELTA;
    *rest = total - n * WHEEL_DELTA;
    n
}

/// The editor window's size on open, title bar included, for a picture of `picture` pixels
/// on a monitor whose work area is `work` at `scale` percent: the picture at 100 % with
/// [`MARGIN_DIP`] round it under the title bar and the command row, but at least
/// 800 × 500 DIPs and at most 80 % of the work area (and never more than all of it).
pub fn window_size(picture: Size, work: Rect, scale: u32) -> Size {
    let px = |dip: f32| dip_to_px(dip, scale);
    let (work_w, work_h) = (work.right - work.left, work.bottom - work.top);
    let margin = 2 * px(MARGIN_DIP);
    let want_w = picture.w as i32 + margin;
    let want_h = picture.h as i32 + margin + px(ROW_DIP) + px(TITLE_DIP);
    let max_w = (work_w as f32 * MAX_SHARE) as i32;
    let max_h = (work_h as f32 * MAX_SHARE) as i32;
    let w = want_w.min(max_w).max(px(MIN_WINDOW_DIP.0)).min(work_w);
    let h = want_h.min(max_h).max(px(MIN_WINDOW_DIP.1)).min(work_h);
    Size {
        w: w.max(1) as u32,
        h: h.max(1) as u32,
    }
}

/// The window's rectangle of `size` centred in `work`.
pub fn centred(size: Size, work: Rect) -> Rect {
    let (w, h) = (size.w as i32, size.h as i32);
    let left = work.left + (work.right - work.left - w) / 2;
    let top = work.top + (work.bottom - work.top - h) / 2;
    Rect {
        left,
        top,
        right: left + w,
        bottom: top + h,
    }
}

/// The client area's canvas (below the command row of `row_height` pixels) in a client
/// area of `client`.
pub fn canvas_area(client: Size, row_height: i32) -> Rect {
    Rect {
        left: 0,
        top: row_height.min(client.h as i32),
        right: client.w as i32,
        bottom: client.h as i32,
    }
}

/// The part of `area` a picture is fitted into: `area` less [`MARGIN_DIP`] on each side.
pub fn fit_viewport(area: Rect, scale: u32) -> Size {
    let m = dip_to_px(MARGIN_DIP, scale);
    Size {
        w: (area.right - area.left - 2 * m).max(1) as u32,
        h: (area.bottom - area.top - 2 * m).max(1) as u32,
    }
}

/// Where the picture's top-left may be on screen: a picture `shown` pixels across (its
/// size times the zoom) smaller than `area` along an axis is centred on it (on a whole
/// pixel); a larger one keeps `area` covered, `pan` moved as little as needed.
pub fn clamp_pan(pan: PointF, shown: (f32, f32), area: Rect) -> PointF {
    let axis = |at: f32, size: f32, low: i32, high: i32| {
        let room = (high - low) as f32;
        if size <= room {
            low as f32 + ((room - size) / 2.0).floor()
        } else {
            at.clamp(high as f32 - size, low as f32)
        }
    };
    PointF {
        x: axis(pan.x, shown.0, area.left, area.right),
        y: axis(pan.y, shown.1, area.top, area.bottom),
    }
}

/// The picture of `visible` pixels shown on screen at `zoom`, its top-left at `pan`.
pub fn shown_rect(pan: PointF, zoom: Zoom, visible: Size) -> RectF {
    RectF {
        left: pan.x,
        top: pan.y,
        right: pan.x + visible.w as f32 * zoom.factor,
        bottom: pan.y + visible.h as f32 * zoom.factor,
    }
}

/// The pixels a shown rectangle covers, rounded outwards.
pub fn outer_px(r: RectF) -> Rect {
    Rect {
        left: r.left.floor() as i32,
        top: r.top.floor() as i32,
        right: r.right.ceil() as i32,
        bottom: r.bottom.ceil() as i32,
    }
}

/// The handle of the crop rectangle shown at `crop` (screen pixels) under `p`: a corner or
/// side within `reach` pixels of its edge, else the inside, else nothing.
pub fn crop_handle_at(crop: Rect, p: Point, reach: i32) -> Option<Handle> {
    let near = |v: i32, edge: i32| (v - edge).abs() <= reach;
    let within_x = p.x >= crop.left - reach && p.x <= crop.right + reach;
    let within_y = p.y >= crop.top - reach && p.y <= crop.bottom + reach;
    if !within_x || !within_y {
        return None;
    }
    // Where both edges are near (a narrow rectangle), the nearer one.
    let pick = |v: i32, low: i32, high: i32| -> Option<bool> {
        match (near(v, low), near(v, high)) {
            (true, true) => Some((v - low).abs() <= (high - v).abs()),
            (true, false) => Some(true),
            (false, true) => Some(false),
            (false, false) => None,
        }
    };
    let h = match (
        pick(p.x, crop.left, crop.right),
        pick(p.y, crop.top, crop.bottom),
    ) {
        (Some(true), Some(true)) => Handle::NW,
        (Some(false), Some(true)) => Handle::NE,
        (Some(true), Some(false)) => Handle::SW,
        (Some(false), Some(false)) => Handle::SE,
        (Some(true), None) => Handle::W,
        (Some(false), None) => Handle::E,
        (None, Some(true)) => Handle::N,
        (None, Some(false)) => Handle::S,
        (None, None) if crop.contains(p) => Handle::Body,
        (None, None) => return None,
    };
    Some(h)
}

/// The crop rectangle `original` (picture pixels) dragged by `handle` by `dx`, `dy` picture
/// pixels: the inside moves it within `bounds`; an edge or corner moves that edge, within
/// `bounds` and leaving at least [`MIN_CROP_PX`] each way, or the whole side if smaller.
pub fn drag_crop(original: Rect, handle: Handle, dx: i32, dy: i32, bounds: Rect) -> Rect {
    let o = original;
    if handle == Handle::Body {
        let (w, h) = (o.right - o.left, o.bottom - o.top);
        let left = (o.left + dx).min(bounds.right - w).max(bounds.left);
        let top = (o.top + dy).min(bounds.bottom - h).max(bounds.top);
        return Rect {
            left,
            top,
            right: left + w,
            bottom: top + h,
        };
    }
    let (left, right, top, bottom) = match handle {
        Handle::N => (false, false, true, false),
        Handle::S => (false, false, false, true),
        Handle::W => (true, false, false, false),
        Handle::E => (false, true, false, false),
        Handle::NW => (true, false, true, false),
        Handle::NE => (false, true, true, false),
        Handle::SW => (true, false, false, true),
        Handle::SE | Handle::Body => (false, true, false, true),
    };
    let mut r = o;
    if left {
        r.left = (o.left + dx).min(o.right - MIN_CROP_PX).max(bounds.left);
    }
    if right {
        r.right = (o.right + dx).max(o.left + MIN_CROP_PX).min(bounds.right);
    }
    if top {
        r.top = (o.top + dy).min(o.bottom - MIN_CROP_PX).max(bounds.top);
    }
    if bottom {
        r.bottom = (o.bottom + dy).max(o.top + MIN_CROP_PX).min(bounds.bottom);
    }
    r
}

/// A key the editor handles.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditorKey {
    /// Ctrl+C: the flattened picture to the clipboard.
    Copy,
    /// Ctrl+S: Save as.
    SaveAs,
    /// Ctrl+T: "Pin to screen", the picture as it is now.
    Pin,
    /// Ctrl+Z.
    Undo,
    /// Ctrl+Y.
    Redo,
    /// Ctrl+U: the blur tool.
    Blur,
    /// Ctrl+W: the Select tool ("Select (Ctrl + W)").
    Select,
    /// Ctrl+A: in Scan text mode, every word.
    SelectAll,
    /// Ctrl+0: fit to the window.
    Fit,
    /// Ctrl+plus.
    ZoomIn,
    /// Ctrl+minus.
    ZoomOut,
    /// Delete: the selected shape.
    Delete,
    /// Esc: the flyout, the stroke under way, the crop.
    Escape,
    /// Enter: applies the crop.
    Enter,
}

/// The editor's key for the virtual key `vk`, pressed with Ctrl (`ctrl`) or not
/// (TODO(observe) Snipping Tool's zoom keys).
pub fn editor_key(vk: u16, ctrl: bool) -> Option<EditorKey> {
    let key = match (vk, ctrl) {
        // C, S, Z, Y, U, W, A.
        (0x43, true) => EditorKey::Copy,
        (0x53, true) => EditorKey::SaveAs,
        (0x54, true) => EditorKey::Pin,
        (0x5A, true) => EditorKey::Undo,
        (0x59, true) => EditorKey::Redo,
        (0x55, true) => EditorKey::Blur,
        (0x57, true) => EditorKey::Select,
        (0x41, true) => EditorKey::SelectAll,
        // 0 and VK_NUMPAD0; VK_OEM_PLUS and VK_ADD; VK_OEM_MINUS and VK_SUBTRACT.
        (0x30 | 0x60, true) => EditorKey::Fit,
        (0xBB | 0x6B, true) => EditorKey::ZoomIn,
        (0xBD | 0x6D, true) => EditorKey::ZoomOut,
        // VK_DELETE, VK_ESCAPE, VK_RETURN.
        (0x2E, _) => EditorKey::Delete,
        (0x1B, _) => EditorKey::Escape,
        (0x0D, _) => EditorKey::Enter,
        _ => return None,
    };
    Some(key)
}

/// The modifiers held with an arrow key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ArrowMods {
    /// Ctrl: the larger step.
    pub ctrl: bool,
    /// Shift: resize.
    pub shift: bool,
    /// Alt: turn.
    pub alt: bool,
}

/// How far one arrow press moves or resizes, in picture pixels, and with Ctrl. Snipping
/// Tool says "moved left 1 pixel" (`ShapeMove*Confirmation`); the larger step is the
/// overlay's keyboard selection's.
const ARROW_STEP: (i32, i32) = (1, 10);
/// How far Alt and one arrow press turn a shape, in degrees, and with Ctrl (Shift's snap
/// while dragging the handle). TODO(observe) Snipping Tool's "{0} degrees".
const TURN_STEP: (f32, f32) = (1.0, 15.0);

/// The direction of arrow key `vk` (`VK_LEFT`, `VK_UP`, `VK_RIGHT`, `VK_DOWN`).
fn arrow(vk: u16) -> Option<(i32, i32)> {
    match vk {
        0x25 => Some((-1, 0)),
        0x26 => Some((0, -1)),
        0x27 => Some((1, 0)),
        0x28 => Some((0, 1)),
        _ => None,
    }
}

/// What arrow key `vk` does to the selected shape: moves
/// it, with Alt turns it (right and down clockwise), with Shift makes it wider (right),
/// narrower (left), higher (down) or lower (up); Ctrl takes the larger step.
pub fn shape_key(vk: u16, mods: ArrowMods) -> Option<KeyEdit> {
    let (x, y) = arrow(vk)?;
    let step = if mods.ctrl {
        ARROW_STEP.1
    } else {
        ARROW_STEP.0
    } as f32;
    let (dx, dy) = (x as f32 * step, y as f32 * step);
    let edit = if mods.alt {
        let turn = if mods.ctrl { TURN_STEP.1 } else { TURN_STEP.0 };
        KeyEdit::Rotate {
            degrees: (x + y) as f32 * turn,
        }
    } else if mods.shift {
        KeyEdit::Resize { dw: dx, dh: dy }
    } else {
        KeyEdit::Move { dx, dy }
    };
    Some(edit)
}

/// What arrow key `vk` does to the crop area ("Crop Area. Use arrow keys to move the crop
/// area."): the handle it drags ([`drag_crop`]) and by how much, in picture pixels: the
/// whole area, or with Shift its bottom-right corner. Alt does nothing.
pub fn crop_key(vk: u16, mods: ArrowMods) -> Option<(Handle, i32, i32)> {
    let (x, y) = arrow(vk)?;
    if mods.alt {
        return None;
    }
    let step = if mods.ctrl {
        ARROW_STEP.1
    } else {
        ARROW_STEP.0
    };
    let handle = if mods.shift { Handle::SE } else { Handle::Body };
    Some((handle, x * step, y * step))
}

/// The window's title: "<file name> - Facet", or "Untitled - Facet" with no file.
pub fn window_title(file: Option<&Path>) -> String {
    let name = file
        .and_then(Path::file_name)
        .map(|n| n.to_string_lossy().into_owned());
    format!("{} - Facet", name.as_deref().unwrap_or("Untitled"))
}

/// When an edit goes to the clipboard by itself ("Edits copy
/// themselves"): each change that ends an undo step, once the press that made it is over;
/// while one copy is still on its way, only the newest picture follows it. The window holds
/// the copy a moment after the last step (its `AUTO_COPY_HOLD`), so a run of pen strokes
/// copies once, and copies at once when the editor loses the activation or closes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AutoCopy {
    /// The document changed since the last copy.
    changed: bool,
    /// A copy was handed to the clipboard's thread and has not answered.
    in_flight: bool,
    /// Another copy is wanted once it answers.
    wanted: bool,
}

impl AutoCopy {
    /// What an input, a key or a click did to the document.
    pub fn note(&mut self, effect: Effect) {
        if effect == Effect::Changed {
            self.changed = true;
        }
    }

    /// Whether to flatten and copy now: with `enabled` (`auto_copy_edits`), the document
    /// changed and no press is under way (`pressed`: a stroke being drawn, a slider being
    /// dragged, whose step ends on release). When a copy is still on its way, none starts:
    /// one is wanted after it ([`AutoCopy::answered`]).
    pub fn settle(&mut self, enabled: bool, pressed: bool) -> bool {
        if !self.changed || pressed {
            return false;
        }
        self.changed = false;
        if !enabled {
            return false;
        }
        if self.in_flight {
            self.wanted = true;
            return false;
        }
        self.in_flight = true;
        true
    }

    /// An edit is waiting behind a copy already submitted to the clipboard.
    pub(crate) fn wanted(&self) -> bool {
        self.wanted
    }

    /// The clipboard answered the copy on its way: whether to flatten and copy the newest
    /// picture now.
    pub fn answered(&mut self) -> bool {
        self.in_flight = std::mem::take(&mut self.wanted);
        self.in_flight
    }

    /// The copy [`AutoCopy::settle`] or [`AutoCopy::answered`] let go never started (the
    /// picture could not be flattened): none is on its way, so the next step copies again.
    pub fn not_copied(&mut self) {
        self.in_flight = false;
        self.wanted = false;
    }

    /// The copy held back after a step starts now, with the newest picture: none is wanted
    /// after it for the steps made while it was held.
    pub fn held_copy_starts(&mut self) {
        self.wanted = false;
        self.in_flight = true;
    }

    /// The user copied by hand (Ctrl+C, Copy): that copy has the newest picture, so none
    /// is wanted after the one on its way.
    pub fn copied_by_hand(&mut self) {
        self.wanted = false;
        self.changed = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures::rect;

    fn size(w: u32, h: u32) -> Size {
        Size { w, h }
    }

    fn pt(x: f32, y: f32) -> PointF {
        PointF { x, y }
    }

    #[test]
    fn fit_never_enlarges() {
        assert_eq!(Zoom::fit(size(100, 50), size(1000, 1000)).factor, 1.0);
        assert_eq!(Zoom::fit(size(4000, 2000), size(1000, 1000)).factor, 0.25);
        assert_eq!(Zoom::fit(size(1000, 4000), size(1000, 1000)).factor, 0.25);
        // Never below the smallest zoom, and an empty picture or viewport is shown at 1.
        assert_eq!(
            Zoom::fit(size(100_000, 10), size(1000, 1000)).factor,
            MIN_ZOOM
        );
        assert_eq!(Zoom::fit(size(0, 0), size(1000, 1000)).factor, 1.0);
        // Tall pictures open fitted to their width.
        let width = |p, v| Zoom::fit_width(p, v).map(|z| z.factor);
        assert_eq!(width(size(1280, 14_236), size(1600, 900)), Some(1.0));
        assert_eq!(width(size(3200, 30_000), size(1600, 900)), Some(0.5));
        assert_eq!(width(size(4000, 2000), size(1000, 1000)), None);
        assert_eq!(width(size(1000, 4000), size(1000, 1000)), None);
        // As wide as it is tall on screen: shown whole, as before.
        assert_eq!(width(size(100_000, 100_000), size(1000, 1000)), None);
        assert_eq!(width(size(0, 0), size(1000, 1000)), None);
    }

    #[test]
    fn zoom_keeps_the_point_under_the_pointer() {
        let around = pt(412.0, 287.0);
        for (factor, pan) in [
            (1.0, pt(100.0, 80.0)),
            (0.37, pt(-900.0, 33.5)),
            (5.0, pt(7.0, -4000.0)),
        ] {
            let z = Zoom { factor };
            let under = |z: Zoom, pan: PointF| {
                pt((around.x - pan.x) / z.factor, (around.y - pan.y) / z.factor)
            };
            let before = under(z, pan);
            for n in [1, -1, 3, -5] {
                let (z2, pan2) = z.step(n, around, pan);
                assert!(
                    (z2.factor - (factor * ZOOM_STEP.powi(n)).clamp(MIN_ZOOM, MAX_ZOOM)).abs()
                        < 1e-5
                );
                let after = under(z2, pan2);
                assert!(
                    (after.x - before.x).abs() < 0.5 && (after.y - before.y).abs() < 0.5,
                    "{factor} {n}: {before:?} -> {after:?}"
                );
            }
        }
    }

    #[test]
    fn zoom_clamps() {
        let origin = pt(0.0, 0.0);
        let mut z = Zoom { factor: 1.0 };
        let mut pan = origin;
        for _ in 0..100 {
            (z, pan) = z.step(1, origin, pan);
        }
        assert_eq!(z.factor, MAX_ZOOM);
        for _ in 0..100 {
            (z, pan) = z.step(-1, origin, pan);
        }
        assert_eq!(z.factor, MIN_ZOOM);
        assert_eq!(
            Zoom { factor: 1.0 }.step(1000, origin, origin).0.factor,
            MAX_ZOOM
        );
    }

    /// The zoom slider runs from best fit (its left end) to [`MAX_ZOOM`] (its right end)
    /// on an even ratio scale: each position is the last times the same factor.
    #[test]
    fn the_zoom_slider_maps_best_fit_to_maximum_zoom_evenly() {
        for fit in [MIN_ZOOM, 0.25, 0.5, 1.0] {
            assert_eq!(zoom_slider_position(fit, fit), 0.0, "fit {fit}");
            assert_eq!(zoom_slider_position(MAX_ZOOM, fit), ZOOM_SLIDER_END);
            assert_eq!(zoom_at_slider(0.0, fit), fit);
            assert_eq!(zoom_at_slider(ZOOM_SLIDER_END, fit), MAX_ZOOM);
            // Past the ends, and below best fit, it stays at its ends.
            assert_eq!(zoom_slider_position(fit / 2.0, fit), 0.0);
            assert_eq!(zoom_at_slider(-5.0, fit), fit);
            assert_eq!(zoom_at_slider(ZOOM_SLIDER_END + 5.0, fit), MAX_ZOOM);
            let mut last = 0.0;
            for pos in 1..=ZOOM_SLIDER_END as i32 {
                let pos = pos as f32;
                let z = zoom_at_slider(pos, fit);
                assert!(z > last, "monotonic at {pos} (fit {fit})");
                if pos >= 2.0 {
                    // Even ratios: the same factor between neighbours.
                    let a = zoom_at_slider(pos - 1.0, fit) / zoom_at_slider(pos - 2.0, fit);
                    assert!((z / zoom_at_slider(pos - 1.0, fit) - a).abs() < 1e-3);
                }
                let back = zoom_slider_position(z, fit);
                assert!((back - pos).abs() < 1e-3, "{pos} -> {z} -> {back}");
                last = z;
            }
        }
    }

    #[test]
    fn wheel_notches_add_up_partial_deltas() {
        let mut rest = 0;
        assert_eq!(notches(&mut rest, 120), 1);
        assert_eq!(notches(&mut rest, 60), 0);
        assert_eq!(notches(&mut rest, 60), 1);
        assert_eq!(notches(&mut rest, -240), -2);
        assert_eq!(rest, 0);
        assert_eq!(notches(&mut rest, -100), 0);
        assert_eq!(notches(&mut rest, -20), -1);
    }

    #[test]
    fn window_size_fits_picture_within_limits() {
        let work = rect(0, 0, 1920, 1040);
        // A small picture: the minimum, 800 x 500 DIPs.
        assert_eq!(window_size(size(400, 300), work, 100), size(800, 500));
        assert_eq!(
            window_size(size(400, 300), rect(0, 0, 2880, 1560), 150),
            size(1200, 750)
        );
        // A huge picture: 80 % of the work area.
        assert_eq!(window_size(size(7680, 4320), work, 100), size(1536, 832));
        // In between: the picture at 100 % with 48 DIPs round it, under the title bar and
        // the command row.
        assert_eq!(
            window_size(size(1000, 600), work, 100),
            size(1096, 600 + 96 + 48 + 32)
        );
        // A tiny work area: never more than all of it.
        assert_eq!(
            window_size(size(400, 300), rect(0, 0, 700, 450), 100),
            size(700, 450)
        );
    }

    #[test]
    fn the_window_is_centred_in_the_work_area() {
        assert_eq!(
            centred(size(800, 500), rect(1920, 0, 3840, 1040)),
            rect(2480, 270, 3280, 770)
        );
    }

    #[test]
    fn a_small_picture_is_centred_on_whole_pixels() {
        let area = rect(0, 48, 1000, 748);
        let pan = clamp_pan(pt(-500.0, 9999.0), (301.0, 200.0), area);
        assert_eq!(pan, pt(349.0, 298.0));
    }

    #[test]
    fn a_large_picture_keeps_the_canvas_covered() {
        let area = rect(0, 48, 1000, 748);
        for (pan, picture, expected) in [
            (pt(-300.0, -100.0), (2000.0, 1500.0), pt(-300.0, -100.0)),
            (pt(50.0, 90.0), (2000.0, 1500.0), pt(0.0, 48.0)),
            (pt(-5000.0, -5000.0), (2000.0, 1500.0), pt(-1000.0, -752.0)),
            // One axis larger, the other smaller.
            (pt(-5000.0, 0.0), (2000.0, 100.0), pt(-1000.0, 348.0)),
        ] {
            assert_eq!(
                clamp_pan(pan, picture, area),
                expected,
                "{pan:?} on {picture:?}"
            );
        }
    }

    #[test]
    fn crop_handles_are_found_at_corners_sides_and_inside() {
        let crop = rect(100, 100, 300, 200);
        for (x, y, expected) in [
            (101, 102, Some(Handle::NW)),
            (299, 199, Some(Handle::SE)),
            (305, 95, Some(Handle::NE)),
            (92, 199, Some(Handle::SW)),
            (200, 96, Some(Handle::N)),
            (200, 203, Some(Handle::S)),
            (95, 150, Some(Handle::W)),
            (306, 150, Some(Handle::E)),
            (200, 150, Some(Handle::Body)),
            (200, 250, None),
            (50, 50, None),
        ] {
            assert_eq!(
                crop_handle_at(crop, Point { x, y }, 8),
                expected,
                "at ({x}, {y})"
            );
        }
    }

    #[test]
    fn crop_handles_cannot_enlarge_a_picture_smaller_than_the_minimum() {
        for side in 1..MIN_CROP_PX {
            let narrow = rect(0, 0, side, 80);
            let short = rect(0, 0, 80, side);
            assert_eq!(
                drag_crop(narrow, Handle::NW, 1, 5, narrow),
                rect(0, 5, side, 80)
            );
            assert_eq!(
                drag_crop(narrow, Handle::SE, -1, -5, narrow),
                rect(0, 0, side, 75)
            );
            assert_eq!(
                drag_crop(short, Handle::NW, 5, 1, short),
                rect(5, 0, 80, side)
            );
            assert_eq!(
                drag_crop(short, Handle::SE, -5, -1, short),
                rect(0, 0, 75, side)
            );
        }
    }

    #[test]
    fn crop_drags_stay_inside_the_picture_and_above_the_minimum() {
        let bounds = rect(0, 0, 400, 300);
        let r = rect(100, 100, 200, 200);
        for (handle, dx, dy, expected) in [
            (Handle::Body, 30, -20, rect(130, 80, 230, 180)),
            (Handle::Body, 900, -900, rect(300, 0, 400, 100)),
            (Handle::NW, -500, 20, rect(0, 120, 200, 200)),
            (Handle::SE, 50, 500, rect(100, 100, 250, 300)),
            // Stop at the minimum even when dragged past the other edge.
            (Handle::E, -300, 0, rect(100, 100, 100 + MIN_CROP_PX, 200)),
            (Handle::N, 0, 300, rect(100, 200 - MIN_CROP_PX, 200, 200)),
            (Handle::W, -40, 99, rect(60, 100, 200, 200)),
        ] {
            assert_eq!(
                drag_crop(r, handle, dx, dy, bounds),
                expected,
                "{handle:?} by ({dx}, {dy})"
            );
        }
    }

    #[test]
    fn keys_follow_the_reference_sheet() {
        let k = |c: char| u16::try_from(u32::from(c)).unwrap_or(0);
        assert_eq!(editor_key(k('C'), true), Some(EditorKey::Copy));
        assert_eq!(editor_key(k('S'), true), Some(EditorKey::SaveAs));
        assert_eq!(editor_key(k('T'), true), Some(EditorKey::Pin));
        assert_eq!(editor_key(k('Z'), true), Some(EditorKey::Undo));
        assert_eq!(editor_key(k('Y'), true), Some(EditorKey::Redo));
        assert_eq!(editor_key(k('U'), true), Some(EditorKey::Blur));
        assert_eq!(editor_key(k('W'), true), Some(EditorKey::Select));
        assert_eq!(editor_key(k('W'), false), None);
        assert_eq!(editor_key(k('0'), true), Some(EditorKey::Fit));
        assert_eq!(editor_key(0x60, true), Some(EditorKey::Fit)); // VK_NUMPAD0
        assert_eq!(editor_key(0xBB, true), Some(EditorKey::ZoomIn)); // VK_OEM_PLUS
        assert_eq!(editor_key(0x6B, true), Some(EditorKey::ZoomIn)); // VK_ADD
        assert_eq!(editor_key(0xBD, true), Some(EditorKey::ZoomOut)); // VK_OEM_MINUS
        assert_eq!(editor_key(0x6D, true), Some(EditorKey::ZoomOut)); // VK_SUBTRACT
        assert_eq!(editor_key(0x2E, false), Some(EditorKey::Delete));
        assert_eq!(editor_key(0x1B, false), Some(EditorKey::Escape));
        assert_eq!(editor_key(0x0D, false), Some(EditorKey::Enter));
        // Letters need Ctrl; Ctrl+other letters are not the editor's.
        assert_eq!(editor_key(k('C'), false), None);
        assert_eq!(editor_key(k('Q'), true), None);
    }

    /// The arrows move the selected shape or the crop area, Alt and the
    /// arrows turn the shape, Shift and the arrows resize it (and the crop area, from its
    /// bottom-right corner, as the overlay's keyboard selection); Ctrl makes each step
    /// larger (the same as for the overlay).
    #[test]
    fn arrows_move_turn_and_resize_shapes_and_the_crop_area() {
        let (left, up, right, down) = (0x25, 0x26, 0x27, 0x28);
        let none = ArrowMods::default();
        let ctrl = ArrowMods { ctrl: true, ..none };
        let shift = ArrowMods {
            shift: true,
            ..none
        };
        let alt = ArrowMods { alt: true, ..none };
        let mv = |dx: f32, dy: f32| Some(KeyEdit::Move { dx, dy });
        assert_eq!(shape_key(left, none), mv(-1.0, 0.0));
        assert_eq!(shape_key(down, none), mv(0.0, 1.0));
        assert_eq!(shape_key(up, ctrl), mv(0.0, -10.0));
        assert_eq!(
            shape_key(right, shift),
            Some(KeyEdit::Resize { dw: 1.0, dh: 0.0 })
        );
        assert_eq!(
            shape_key(
                up,
                ArrowMods {
                    ctrl: true,
                    ..shift
                }
            ),
            Some(KeyEdit::Resize { dw: 0.0, dh: -10.0 })
        );
        assert_eq!(
            shape_key(right, alt),
            Some(KeyEdit::Rotate { degrees: 1.0 })
        );
        assert_eq!(shape_key(up, alt), Some(KeyEdit::Rotate { degrees: -1.0 }));
        assert_eq!(
            shape_key(left, ArrowMods { ctrl: true, ..alt }),
            Some(KeyEdit::Rotate { degrees: -15.0 })
        );
        assert_eq!(shape_key(0x41, none), None);
        assert_eq!(crop_key(right, none), Some((Handle::Body, 1, 0)));
        assert_eq!(crop_key(up, ctrl), Some((Handle::Body, 0, -10)));
        assert_eq!(crop_key(down, shift), Some((Handle::SE, 0, 1)));
        assert_eq!(crop_key(left, alt), None);
        assert_eq!(crop_key(0x0D, none), None);
    }

    #[test]
    fn title_names_the_file_or_untitled() {
        assert_eq!(window_title(None), "Untitled - Facet");
        assert_eq!(
            window_title(Some(Path::new(
                r"D:\Pictures\Screenshot 2026-11-26 101500.png"
            ))),
            "Screenshot 2026-11-26 101500.png - Facet"
        );
    }

    #[test]
    fn auto_copy_follows_each_finished_step() {
        let mut a = AutoCopy::default();
        // Nothing changed: nothing to copy.
        assert!(!a.settle(true, false));
        // A stroke under way: its step ends on release.
        a.note(Effect::Redraw);
        a.note(Effect::Changed);
        assert!(!a.settle(true, true));
        assert!(a.settle(true, false));
        // Copied once.
        assert!(!a.settle(true, false));
    }

    #[test]
    fn auto_copy_waits_for_the_copy_on_its_way_and_takes_the_newest() {
        let mut a = AutoCopy::default();
        a.note(Effect::Changed);
        assert!(a.settle(true, false));
        // Two more steps while the first copy is on its way: one copy after it.
        a.note(Effect::Changed);
        assert!(!a.settle(true, false));
        a.note(Effect::Changed);
        assert!(!a.settle(true, false));
        assert!(a.answered());
        // That one answers with nothing new: none more.
        assert!(!a.answered());
        assert!(!a.settle(true, false));
    }

    #[test]
    fn auto_copy_off_copies_nothing() {
        let mut a = AutoCopy::default();
        a.note(Effect::Changed);
        assert!(!a.settle(false, false));
        assert!(!a.answered());
        // Turned on later, the next step is copied, not the old ones.
        a.note(Effect::Changed);
        assert!(a.settle(true, false));
    }

    #[test]
    fn auto_copy_goes_on_after_a_copy_that_never_started() {
        // The flatten failed: nothing went to the clipboard thread, so nothing will answer.
        let mut a = AutoCopy::default();
        a.note(Effect::Changed);
        assert!(a.settle(true, false));
        a.not_copied();
        a.note(Effect::Changed);
        assert!(a.settle(true, false), "the next step is copied");
        // The same after a wanted copy that never started.
        a.note(Effect::Changed);
        assert!(!a.settle(true, false));
        assert!(a.answered());
        a.not_copied();
        a.note(Effect::Changed);
        assert!(a.settle(true, false), "the next step is copied");
    }

    #[test]
    fn a_copy_by_hand_drops_the_wanted_copy() {
        let mut a = AutoCopy::default();
        a.note(Effect::Changed);
        assert!(a.settle(true, false));
        a.note(Effect::Changed);
        assert!(!a.settle(true, false));
        a.copied_by_hand();
        assert!(!a.answered());
    }
}
