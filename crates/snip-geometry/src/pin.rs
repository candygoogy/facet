//! The maths of a pinned picture (pin to screen): its zoom and opacity steps, zooming
//! around the pointer, and keeping a part of it on screen. Pure: no Windows calls.
//!
//! A pin shows one picture pixel per screen pixel at 100 %: its window is the picture's
//! size times its zoom, in physical pixels.

use crate::{Point, Rect, Size};

/// The zoom factor one wheel notch multiplies or divides by: the editor's step.
pub const PIN_ZOOM_STEP: f32 = 1.1;
/// The smallest zoom, 10 %.
pub const PIN_MIN_ZOOM: f32 = 0.1;
/// The largest zoom, 800 %.
pub const PIN_MAX_ZOOM: f32 = 8.0;
/// Opacity changes by this many percent a notch (Ctrl+wheel).
pub const PIN_OPACITY_STEP: u8 = 10;
/// The faintest a pin gets, in percent: never invisible, so never lost.
pub const PIN_MIN_OPACITY: u8 = 20;
/// How much of a pin a drag keeps on the desktop, in DIPs, so it can be grabbed back.
pub const PIN_GRAB_DIP: i32 = 24;
/// After a display change, a pin with less than this much on a monitor (in DIPs, each
/// side) is moved onto the nearest monitor.
pub const PIN_MIN_VISIBLE_DIP: i32 = 48;

/// The zoom `notches` wheel notches from `zoom` (positive: in), each [`PIN_ZOOM_STEP`],
/// within [`PIN_MIN_ZOOM`]..=[`PIN_MAX_ZOOM`]. Passing 100 % stops there once, so the
/// picture's own size is always one notch away.
pub fn pin_zoom_step(zoom: f32, notches: i32) -> f32 {
    if notches == 0 {
        return zoom;
    }
    let next = (zoom * PIN_ZOOM_STEP.powi(notches)).clamp(PIN_MIN_ZOOM, PIN_MAX_ZOOM);
    let crosses = (zoom < 1.0 && next > 1.0) || (zoom > 1.0 && next < 1.0);
    if crosses || (next - 1.0).abs() < 0.001 {
        1.0
    } else {
        next
    }
}

/// The window size of `picture` at `zoom`: at least 1x1 pixel.
pub fn pin_size(picture: Size, zoom: f32) -> Size {
    let scale = |v: u32| ((f64::from(v) * f64::from(zoom)).round() as u32).max(1);
    Size {
        w: scale(picture.w),
        h: scale(picture.h),
    }
}

/// The window rect of a pin of `picture` zoomed to `zoom` around `anchor` (the pointer,
/// on the virtual desktop), from its rect now, `rect`: the picture pixel under `anchor`
/// stays under it.
pub fn pin_zoom_around(rect: Rect, picture: Size, zoom: f32, anchor: Point) -> Rect {
    let size = pin_size(picture, zoom);
    let axis = |start: i32, len: u32, new_len: u32, at: i32| -> i32 {
        let len = f64::from(len.max(1));
        let u = (f64::from(at) - f64::from(start)) / len;
        (f64::from(at) - u * f64::from(new_len)).round() as i32
    };
    let left = axis(rect.left, rect.width(), size.w, anchor.x);
    let top = axis(rect.top, rect.height(), size.h, anchor.y);
    Rect {
        left,
        top,
        right: left + size.w as i32,
        bottom: top + size.h as i32,
    }
}

/// The opacity, in percent, `notches` Ctrl+wheel notches from `percent` (positive: more
/// opaque), on the [`PIN_OPACITY_STEP`] grid within [`PIN_MIN_OPACITY`]..=100.
pub fn pin_opacity_step(percent: u8, notches: i32) -> u8 {
    let step = i32::from(PIN_OPACITY_STEP);
    let snapped = (i32::from(percent) + step / 2) / step * step;
    let next = snapped + notches * step;
    next.clamp(i32::from(PIN_MIN_OPACITY), 100) as u8
}

/// Where a pin dragged to `rect` goes: moved, never resized, so at least `grab` pixels of
/// it each way stay inside `desktop` (the virtual desktop's bounds).
pub fn pin_clamp_drag(rect: Rect, desktop: Rect, grab: i32) -> Rect {
    let axis = |start: i32, len: i32, min: i32, max: i32| -> i32 {
        let keep = grab.min(len).max(0);
        let lo = min - (len - keep);
        let hi = max - keep;
        if lo > hi { min } else { start.clamp(lo, hi) }
    };
    let (w, h) = (rect.width() as i32, rect.height() as i32);
    let left = axis(rect.left, w, desktop.left, desktop.right);
    let top = axis(rect.top, h, desktop.top, desktop.bottom);
    rect.translate(left - rect.left, top - rect.top)
}

/// After the monitors changed: where a pin at `rect` goes, given each monitor's bounds and
/// display scale in percent. `None` when it may stay: some monitor shows at least
/// [`PIN_MIN_VISIBLE_DIP`] of it each way (or all of it, when it is smaller). Otherwise it
/// moves, keeping its size, onto the nearest monitor, so its top-left part is visible.
pub fn pin_keep_on_screen(rect: Rect, monitors: &[(Rect, u32)]) -> Option<Rect> {
    let visible_enough = monitors.iter().any(|(bounds, scale)| {
        let min = crate::dip_to_px(PIN_MIN_VISIBLE_DIP as f32, *scale);
        rect.intersect(bounds).is_some_and(|part| {
            part.width() as i32 >= min.min(rect.width() as i32)
                && part.height() as i32 >= min.min(rect.height() as i32)
        })
    });
    if visible_enough || monitors.is_empty() {
        return None;
    }
    let corner = Point {
        x: rect.left,
        y: rect.top,
    };
    let (bounds, _) = monitors
        .iter()
        .min_by_key(|(b, _)| distance_sq(*b, corner))?;
    let x = rect
        .left
        .clamp(bounds.left, (bounds.right - 1).max(bounds.left));
    let y = rect
        .top
        .clamp(bounds.top, (bounds.bottom - 1).max(bounds.top));
    // The top-left part on the monitor: as much of the pin as fits, from its corner.
    let x = x.min((bounds.right - rect.width() as i32).max(bounds.left));
    let y = y.min((bounds.bottom - rect.height() as i32).max(bounds.top));
    Some(rect.translate(x - rect.left, y - rect.top))
}

/// The squared distance from `p` to the nearest pixel of `r`.
fn distance_sq(r: Rect, p: Point) -> i64 {
    let gap = |v: i32, lo: i32, hi: i32| -> i64 {
        if v < lo {
            i64::from(lo) - i64::from(v)
        } else if v >= hi {
            i64::from(v) - i64::from(hi) + 1
        } else {
            0
        }
    };
    let (dx, dy) = (gap(p.x, r.left, r.right), gap(p.y, r.top, r.bottom));
    dx * dx + dy * dy
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(left: i32, top: i32, w: i32, h: i32) -> Rect {
        Rect {
            left,
            top,
            right: left + w,
            bottom: top + h,
        }
    }

    #[test]
    fn pin_zoom_steps_stop_once_at_100_and_stay_in_range() {
        assert!((pin_zoom_step(1.0, 1) - 1.1).abs() < 1e-6);
        assert!((pin_zoom_step(1.0, -1) - 1.0 / 1.1).abs() < 1e-3);
        // 0.95 * 1.1 passes 100 %: it stops there, then goes on.
        assert_eq!(pin_zoom_step(0.95, 1), 1.0);
        assert_eq!(pin_zoom_step(1.05, -1), 1.0);
        assert_eq!(pin_zoom_step(7.9, 3), PIN_MAX_ZOOM);
        assert_eq!(pin_zoom_step(0.11, -3), PIN_MIN_ZOOM);
        // Ten notches in and ten out come back to 100 %.
        let mut z = 1.0;
        for _ in 0..10 {
            z = pin_zoom_step(z, 1);
        }
        for _ in 0..10 {
            z = pin_zoom_step(z, -1);
        }
        assert!((z - 1.0).abs() < 1e-4, "{z}");
    }

    #[test]
    fn pin_zoom_keeps_the_pixel_under_the_pointer() {
        let picture = Size { w: 200, h: 100 };
        let r = rect(1000, 500, 200, 100);
        let anchor = Point { x: 1050, y: 525 };
        let z = pin_zoom_around(r, picture, 2.0, anchor);
        assert_eq!(z, rect(950, 475, 400, 200));
        // From the corner: the corner stays.
        let z = pin_zoom_around(r, picture, 0.5, Point { x: 1000, y: 500 });
        assert_eq!(z, rect(1000, 500, 100, 50));
        // Never smaller than a pixel.
        assert_eq!(pin_size(Size { w: 3, h: 3 }, 0.1), Size { w: 1, h: 1 });
    }

    #[test]
    fn pin_opacity_steps_on_the_grid_within_its_floor() {
        assert_eq!(pin_opacity_step(100, -1), 90);
        assert_eq!(pin_opacity_step(100, 1), 100);
        assert_eq!(pin_opacity_step(30, -3), PIN_MIN_OPACITY);
        assert_eq!(pin_opacity_step(20, 2), 40);
        assert_eq!(pin_opacity_step(47, 0), 50);
    }

    #[test]
    fn pin_drag_keeps_a_part_to_grab() {
        let desk = rect(0, 0, 1920, 1080);
        // Inside: unchanged.
        assert_eq!(
            pin_clamp_drag(rect(100, 100, 300, 200), desk, 24),
            rect(100, 100, 300, 200)
        );
        // Off the left and bottom: 24 px stay.
        assert_eq!(
            pin_clamp_drag(rect(-1000, 2000, 300, 200), desk, 24),
            rect(-276, 1056, 300, 200)
        );
        // Smaller than the grab: all of it stays.
        assert_eq!(
            pin_clamp_drag(rect(1950, -50, 10, 10), desk, 24),
            rect(1910, 0, 10, 10)
        );
    }

    #[test]
    fn pin_moves_to_the_nearest_monitor_when_its_own_goes() {
        let left = rect(0, 0, 1920, 1080);
        let right = rect(1920, 0, 2560, 1440);
        // Well inside the left monitor: stays.
        assert_eq!(
            pin_keep_on_screen(rect(100, 100, 400, 300), &[(left, 100)]),
            None
        );
        // It was on the right monitor, which went: onto the left one, same size.
        let moved = pin_keep_on_screen(rect(2500, 900, 400, 300), &[(left, 100)]);
        assert_eq!(moved, Some(rect(1520, 780, 400, 300)));
        // A sliver of 30 px at 150 % (48 DIP = 72 px) is not enough.
        let sliver = rect(1890, 200, 400, 300);
        assert_eq!(
            pin_keep_on_screen(sliver, &[(left, 150)]),
            Some(rect(1520, 200, 400, 300))
        );
        // Over both monitors, with plenty on one: stays.
        assert_eq!(
            pin_keep_on_screen(sliver, &[(left, 100), (right, 100)]),
            None
        );
        // Larger than the monitor: its top-left corner goes to the monitor's.
        assert_eq!(
            pin_keep_on_screen(rect(5000, 5000, 3000, 2000), &[(left, 100)]),
            Some(rect(0, 0, 3000, 2000))
        );
    }
}
