//! The maths of a pinned picture (pin to screen): its zoom steps, the wheel's continuous
//! zoom and opacity, zooming around the pointer, and keeping a part of it on screen. Pure:
//! no Windows calls.
//!
//! A pin shows one picture pixel per screen pixel at 100 %: its view (the whole picture at
//! its zoom, [`pin_size`]) is the picture's size times its zoom, in physical pixels. Its
//! window is that view while the view fits on its monitor; past that, only the view's part
//! on the monitor ([`pin_windows`]).

use crate::{Point, Rect, Size};

/// The zoom factor one wheel notch multiplies or divides by: the editor's step.
pub const PIN_ZOOM_STEP: f32 = 1.1;
/// The smallest zoom, 10 %, for a picture large enough ([`pin_min_zoom`]).
pub const PIN_MIN_ZOOM: f32 = 0.1;
/// The shortest a pin's short side gets by zooming out, in DIPs: small enough to tuck away,
/// large enough to grab, read and close ([`pin_min_zoom`]).
pub const PIN_MIN_SIDE_DIP: f32 = 48.0;
/// The largest zoom, 800 %.
pub const PIN_MAX_ZOOM: f32 = 8.0;
/// Opacity changes by this many percent a wheel notch (Shift+wheel, the thumb wheel).
pub const PIN_OPACITY_STEP: u8 = 10;
/// One notch of a mouse wheel, in wheel units (Windows' `WHEEL_DELTA`).
pub const PIN_WHEEL_NOTCH: i32 = 120;
/// How many wheel units gather at 100 % before the zoom leaves it (half a notch): the stop
/// at the picture's own size, felt as a small detent.
pub const PIN_DETENT_UNITS: i32 = 60;
/// The faintest a pin gets, in percent: never invisible, so never lost.
pub const PIN_MIN_OPACITY: u8 = 20;
/// How much of a pin a drag keeps on the desktop, in DIPs, so it can be grabbed back.
pub const PIN_GRAB_DIP: i32 = 24;
/// After a display change, a pin with less than this much on a monitor (in DIPs, each
/// side) is moved onto the nearest monitor.
pub const PIN_MIN_VISIBLE_DIP: i32 = 48;

/// The smallest zoom of a pin of `picture` on a monitor at `scale_percent`: its short side
/// stays at least [`PIN_MIN_SIDE_DIP`], never under [`PIN_MIN_ZOOM`]; a picture already
/// shorter than that at 100 % does not zoom out at all.
pub fn pin_min_zoom(picture: Size, scale_percent: u32) -> f32 {
    let short = picture.w.min(picture.h).max(1) as f32;
    let least = crate::dip_to_px(PIN_MIN_SIDE_DIP, scale_percent) as f32;
    if short <= least {
        1.0
    } else {
        (least / short).max(PIN_MIN_ZOOM)
    }
}

/// The largest zoom of a pin of `picture` on a monitor of `screen` (its bounds' size): the
/// whole picture still fits on it each way, never over [`PIN_MAX_ZOOM`] and never under
/// 100 %, so a picture already larger than its monitor does not zoom in (it still zooms out).
pub fn pin_max_zoom(picture: Size, screen: Size) -> f32 {
    let room = |screen: u32, picture: u32| screen as f32 / picture.max(1) as f32;
    room(screen.w, picture.w)
        .min(room(screen.h, picture.h))
        .clamp(1.0, PIN_MAX_ZOOM)
}

/// The top of the zoom's range from `zoom` with `max` its pin's largest ([`pin_max_zoom`]):
/// a zoom already over it (its pin moved to a smaller monitor) holds there on a turn in
/// rather than shrink, and zooms out as usual.
fn zoom_top(zoom: f32, max: f32) -> f32 {
    max.max(zoom).min(PIN_MAX_ZOOM)
}

/// The zoom `notches` wheel notches from `zoom` (positive: in), each [`PIN_ZOOM_STEP`],
/// within `min`..=`max` (from [`pin_min_zoom`] and [`pin_max_zoom`]; a zoom over `max`
/// holds). Passing 100 % stops there once, so the picture's own size is always one notch away.
pub fn pin_zoom_step(zoom: f32, notches: i32, min: f32, max: f32) -> f32 {
    if notches == 0 {
        return zoom;
    }
    let hi = zoom_top(zoom, max).max(min);
    let next = (zoom * PIN_ZOOM_STEP.powi(notches)).clamp(min, hi);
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
    let axis = |start: i32, len: u32, new_len: u32, at: i32| -> (i32, i32) {
        let len = f64::from(len.max(1));
        let u = (f64::from(at) - f64::from(start)) / len;
        let raw_start = (f64::from(at) - u * f64::from(new_len)).round();
        let start = raw_start.clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i64;
        let new_len = i64::from(new_len);
        let start = start
            .min(i64::from(i32::MAX) - new_len)
            .max(i64::from(i32::MIN));
        (start as i32, (start + new_len) as i32)
    };
    let (left, right) = axis(rect.left, rect.width(), size.w, anchor.x);
    let (top, bottom) = axis(rect.top, rect.height(), size.h, anchor.y);
    Rect {
        left,
        top,
        right,
        bottom,
    }
}

/// A pin's windows for its view, `view` (the whole picture at its zoom, placed on the
/// virtual desktop), shown on `screen` (the bounds of the monitor it is used on: the
/// pointer's), its chrome reaching `margin` past the view each side: the pin's window and
/// its chrome's.
///
/// While the view fits on `screen` each way they are the view and the view `margin` larger
/// each side, wherever the view is (across monitors too). A view larger than `screen` either
/// way ([`pin_clipped`]) shows on `screen` only: both windows are their parts on it, so they
/// stop growing with the zoom, and once the view covers the screen a zoom step or a drag
/// moves no window at all: the picture moves inside the pin's window instead (its offset,
/// the view's top-left corner less the window's). A view off `screen` altogether keeps the
/// first rule.
pub fn pin_windows(view: Rect, screen: Rect, margin: i32) -> (Rect, Rect) {
    let around = Rect {
        left: view.left.saturating_sub(margin),
        top: view.top.saturating_sub(margin),
        right: view.right.saturating_add(margin),
        bottom: view.bottom.saturating_add(margin),
    };
    if pin_clipped(view, screen)
        && let (Some(window), Some(chrome)) = (view.intersect(&screen), around.intersect(&screen))
    {
        return (window, chrome);
    }
    (view, around)
}

/// Whether a pin's view `view` is larger than `screen` either way, so it shows only its part
/// on `screen` ([`pin_windows`]).
pub fn pin_clipped(view: Rect, screen: Rect) -> bool {
    view.width() > screen.width() || view.height() > screen.height()
}

/// The zoom after the wheel moved `units` wheel units (positive: in) from `zoom`, with
/// `held` units gathered at 100 % so far: the new zoom and the units held now. Every unit
/// counts ([`PIN_ZOOM_STEP`] per [`PIN_WHEEL_NOTCH`], so a smooth wheel or a touchpad zooms
/// continuously and a notch is exactly one step), within `min`..=`max` (from
/// [`pin_min_zoom`] and [`pin_max_zoom`]; a zoom over `max` holds). Passing 100 % stops
/// there; leaving it takes [`PIN_DETENT_UNITS`] the same way.
pub fn pin_zoom_wheel(zoom: f32, units: i32, held: i32, min: f32, max: f32) -> (f32, i32) {
    if units == 0 {
        return (zoom, held);
    }
    let mut units = units;
    if zoom == 1.0 {
        // A turn the other way starts the detent again.
        let held = if held.signum() == units.signum() {
            held.saturating_add(units)
        } else {
            units
        };
        if held.unsigned_abs() < PIN_DETENT_UNITS.unsigned_abs() {
            return (1.0, held);
        }
        units = held;
    }
    let factor = if units % PIN_WHEEL_NOTCH == 0 {
        PIN_ZOOM_STEP.powi(units / PIN_WHEEL_NOTCH)
    } else {
        PIN_ZOOM_STEP.powf(units as f32 / PIN_WHEEL_NOTCH as f32)
    };
    let hi = zoom_top(zoom, max).max(min);
    let next = (zoom * factor).clamp(min, hi);
    let crosses = (zoom < 1.0 && next > 1.0) || (zoom > 1.0 && next < 1.0);
    if crosses || (next - 1.0).abs() < 0.004 {
        (1.0, 0)
    } else {
        (next, 0)
    }
}

/// The opacity, in percent, after the wheel moved `units` wheel units (positive: more
/// opaque) from `percent`, with `rest` units short of a percent kept from before: the new
/// opacity and the units kept now. Every unit counts, [`PIN_OPACITY_STEP`] percent a
/// [`PIN_WHEEL_NOTCH`], within [`PIN_MIN_OPACITY`]..=100; what a limit stops is dropped.
pub fn pin_opacity_wheel(percent: u8, units: i32, rest: i32) -> (u8, i32) {
    let per_percent = i64::from(PIN_WHEEL_NOTCH / i32::from(PIN_OPACITY_STEP));
    let total = i64::from(rest) + i64::from(units);
    let change = total / per_percent;
    let wanted = i64::from(percent) + change;
    let next = wanted.clamp(i64::from(PIN_MIN_OPACITY), 100);
    let rest = if next == wanted {
        (total - change * per_percent) as i32
    } else {
        0
    };
    (next as u8, rest)
}

/// Where a pin dragged to `rect` goes: moved, never resized, so at least `grab` pixels of
/// it each way stay inside `desktop` (the virtual desktop's bounds).
pub fn pin_clamp_drag(rect: Rect, desktop: Rect, grab: i32) -> Rect {
    if rect.is_empty() || desktop.is_empty() {
        return rect;
    }
    let axis = |start: i32, len: u32, min: i32, max: i32| -> (i32, i32) {
        let len = i64::from(len);
        let min = i64::from(min);
        let max = i64::from(max);
        let keep = i64::from(grab.max(0)).min(len);
        let lo = min - (len - keep);
        let hi = max - keep;
        let new_start = if lo > hi {
            min
        } else {
            i64::from(start).clamp(lo, hi)
        };
        let new_start = new_start.clamp(i64::from(i32::MIN), i64::from(i32::MAX) - len);
        (new_start as i32, (new_start + len) as i32)
    };
    let (left, right) = axis(rect.left, rect.width(), desktop.left, desktop.right);
    let (top, bottom) = axis(rect.top, rect.height(), desktop.top, desktop.bottom);
    Rect {
        left,
        top,
        right,
        bottom,
    }
}

/// After the monitors changed: where a pin at `rect` goes, given each monitor's bounds and
/// display scale in percent. `None` when it may stay: some monitor shows at least
/// [`PIN_MIN_VISIBLE_DIP`] of it each way (or all of it, when it is smaller). Otherwise it
/// moves, keeping its size, onto the nearest monitor, so its top-left part is visible.
pub fn pin_keep_on_screen(rect: Rect, monitors: &[(Rect, u32)]) -> Option<Rect> {
    if rect.is_empty() {
        return None;
    }
    let visible_enough = monitors.iter().any(|(bounds, scale)| {
        if bounds.is_empty() {
            return false;
        }
        let min = u32::try_from(crate::dip_to_px(PIN_MIN_VISIBLE_DIP as f32, *scale)).unwrap_or(0);
        rect.intersect(bounds).is_some_and(|part| {
            part.width() >= min.min(rect.width()).min(bounds.width())
                && part.height() >= min.min(rect.height()).min(bounds.height())
        })
    });
    if visible_enough {
        return None;
    }
    let corner = Point {
        x: rect.left,
        y: rect.top,
    };
    let (bounds, _) = monitors
        .iter()
        .filter(|(b, _)| !b.is_empty())
        .min_by_key(|(b, _)| distance_sq(*b, corner))?;
    let axis = |start: i32, len: u32, min: i32, max: i32| -> (i32, i32) {
        let len = i64::from(len);
        let min = i64::from(min);
        let max = i64::from(max);
        let pos = i64::from(start)
            .clamp(min, (max - 1).max(min))
            .min((max - len).max(min))
            .clamp(i64::from(i32::MIN), i64::from(i32::MAX) - len);
        (pos as i32, (pos + len) as i32)
    };
    let (left, right) = axis(rect.left, rect.width(), bounds.left, bounds.right);
    let (top, bottom) = axis(rect.top, rect.height(), bounds.top, bounds.bottom);
    Some(Rect {
        left,
        top,
        right,
        bottom,
    })
}

/// The squared distance from `p` to the nearest pixel of `r`.
fn distance_sq(r: Rect, p: Point) -> u128 {
    let gap = |v: i32, lo: i32, hi: i32| -> u128 {
        if v < lo {
            (i64::from(lo) - i64::from(v)) as u128
        } else if v >= hi {
            (i64::from(v) - i64::from(hi) + 1) as u128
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

    /// The least zoom of a picture large enough for [`PIN_MIN_ZOOM`].
    const M: f32 = PIN_MIN_ZOOM;
    /// The largest zoom of a picture small enough for [`PIN_MAX_ZOOM`].
    const X: f32 = PIN_MAX_ZOOM;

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
        assert!((pin_zoom_step(1.0, 1, M, X) - 1.1).abs() < 1e-6);
        assert!((pin_zoom_step(1.0, -1, M, X) - 1.0 / 1.1).abs() < 1e-3);
        // 0.95 * 1.1 passes 100 %: it stops there, then goes on.
        assert_eq!(pin_zoom_step(0.95, 1, M, X), 1.0);
        assert_eq!(pin_zoom_step(1.05, -1, M, X), 1.0);
        assert_eq!(pin_zoom_step(7.9, 3, M, X), PIN_MAX_ZOOM);
        assert_eq!(pin_zoom_step(0.11, -3, M, X), PIN_MIN_ZOOM);
        // Ten notches in and ten out come back to 100 %.
        let mut z = 1.0;
        for _ in 0..10 {
            z = pin_zoom_step(z, 1, M, X);
        }
        for _ in 0..10 {
            z = pin_zoom_step(z, -1, M, X);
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

    /// A smooth wheel or touchpad zooms in proportion to its movement, no notch needed; a
    /// notch is one step; 100 % holds half a notch.
    #[test]
    fn pin_wheel_zoom_counts_every_unit_and_holds_at_100() {
        // A notch from 100 %: one step.
        assert_eq!(pin_zoom_wheel(1.0, 120, 0, M, X), (1.1, 0));
        // Fine movement away from 100 %: a share of a step at once.
        let (z, held) = pin_zoom_wheel(1.5, 30, 0, M, X);
        assert!((z - 1.5 * 1.1f32.powf(0.25)).abs() < 1e-5, "{z}");
        assert_eq!(held, 0);
        // Four quarter notches make one notch.
        let mut z = 2.0;
        for _ in 0..4 {
            z = pin_zoom_wheel(z, 30, 0, M, X).0;
        }
        assert!((z - 2.2).abs() < 1e-4, "{z}");
        // At 100 % fine movement gathers until half a notch, then leaves with all of it.
        assert_eq!(pin_zoom_wheel(1.0, 40, 0, M, X), (1.0, 40));
        let (z, held) = pin_zoom_wheel(1.0, 40, 40, M, X);
        assert!((z - 1.1f32.powf(80.0 / 120.0)).abs() < 1e-5, "{z}");
        assert_eq!(held, 0);
        // A turn the other way starts the detent again.
        assert_eq!(pin_zoom_wheel(1.0, -40, 40, M, X), (1.0, -40));
        // Passing 100 % stops there; the range holds.
        assert_eq!(pin_zoom_wheel(0.99, 30, 0, M, X), (1.0, 0));
        assert_eq!(pin_zoom_wheel(7.9, 360, 0, M, X).0, PIN_MAX_ZOOM);
        assert_eq!(pin_zoom_wheel(0.11, -360, 0, M, X).0, PIN_MIN_ZOOM);
    }

    /// Zooming out stops where the short side is 48 DIP; a picture shorter than that at
    /// 100 % stays at 100 %.
    #[test]
    fn pin_zoom_out_stops_at_a_48_dip_short_side() {
        // 1000 x 480 at 100 %: 48 px is 10 %, the usual floor.
        assert_eq!(pin_min_zoom(Size { w: 1000, h: 480 }, 100), PIN_MIN_ZOOM);
        // 400 x 200: the floor is 48 / 200; at 150 %, 72 / 200.
        let min = pin_min_zoom(Size { w: 400, h: 200 }, 100);
        assert!((min - 0.24).abs() < 1e-6, "{min}");
        assert!((pin_min_zoom(Size { w: 400, h: 200 }, 150) - 0.36).abs() < 1e-6);
        assert_eq!(pin_size(Size { w: 400, h: 200 }, min).h, 48);
        // Zooming out far stops there, by notches or the wheel.
        assert_eq!(pin_zoom_step(0.3, -5, min, X), min);
        assert_eq!(pin_zoom_wheel(0.3, -600, 0, min, X).0, min);
        // A picture under 48 DIP: no zoom out, in it still goes.
        let tiny = pin_min_zoom(Size { w: 300, h: 40 }, 100);
        assert_eq!(tiny, 1.0);
        assert_eq!(pin_zoom_step(1.0, -1, tiny, X), 1.0);
        assert_eq!(pin_zoom_wheel(1.0, -240, 0, tiny, X).0, 1.0);
        assert!(pin_zoom_step(1.0, 1, tiny, X) > 1.0);
    }

    /// Zooming in stops once the whole picture fills its monitor one way; a picture already
    /// larger than its monitor stays at 100 % (it still zooms out); a zoom over the largest
    /// (its pin moved to a smaller monitor) holds on a turn in and zooms out as usual.
    #[test]
    fn pin_zoom_in_stops_where_the_picture_fills_its_monitor() {
        let screen = Size { w: 1920, h: 1080 };
        // 1200 x 500: the width fills first, at 160 %, and the picture fits there.
        let picture = Size { w: 1200, h: 500 };
        let max = pin_max_zoom(picture, screen);
        assert!((max - 1.6).abs() < 1e-6, "{max}");
        assert_eq!(pin_size(picture, max), Size { w: 1920, h: 800 });
        // 1190 x 700: the height fills first, and the rounded size still fits.
        let tall = Size { w: 1190, h: 700 };
        let fit = pin_size(tall, pin_max_zoom(tall, screen));
        assert_eq!(fit.h, 1080);
        assert!(fit.w <= 1920);
        assert_eq!(pin_zoom_step(1.5, 3, M, max), max);
        assert_eq!(pin_zoom_wheel(1.5, 600, 0, M, max), (max, 0));
        assert_eq!(pin_zoom_wheel(max, 120, 0, M, max), (max, 0));
        // A small picture: 800 % at most, as before.
        assert_eq!(pin_max_zoom(Size { w: 100, h: 50 }, screen), PIN_MAX_ZOOM);
        // Larger than its monitor at 100 %: no zoom in, past the detent or by a notch.
        let big = pin_max_zoom(Size { w: 2400, h: 900 }, screen);
        assert_eq!(big, 1.0);
        assert_eq!(pin_zoom_wheel(1.0, 40, 0, M, big), (1.0, 40));
        assert_eq!(pin_zoom_wheel(1.0, 40, 40, M, big), (1.0, 0));
        assert_eq!(pin_zoom_step(1.0, 1, M, big), 1.0);
        // It zooms out, and the detent at 100 % holds on the way back.
        assert!((pin_zoom_step(1.0, -1, M, big) - 1.0 / 1.1).abs() < 1e-3);
        assert_eq!(pin_zoom_wheel(1.0, -40, 0, M, big), (1.0, -40));
        assert_eq!(pin_zoom_wheel(0.95, 120, 0, M, big), (1.0, 0));
        // Over the largest: a turn in holds, a turn out zooms out from there.
        assert_eq!(pin_zoom_wheel(3.0, 120, 0, M, max), (3.0, 0));
        assert_eq!(pin_zoom_step(3.0, 1, M, max), 3.0);
        assert!((pin_zoom_wheel(3.0, -120, 0, M, max).0 - 3.0 / 1.1).abs() < 1e-5);
        assert!((pin_zoom_step(3.0, -1, M, max) - 3.0 / 1.1).abs() < 1e-5);
    }

    #[test]
    fn pin_wheel_opacity_counts_every_unit_within_its_floor() {
        assert_eq!(pin_opacity_wheel(100, -120, 0), (90, 0));
        // 12 units a percent; the rest is kept for the next message.
        assert_eq!(pin_opacity_wheel(80, -30, 0), (78, -6));
        assert_eq!(pin_opacity_wheel(78, -6, -6), (77, 0));
        // The limits hold and drop what they stop.
        assert_eq!(pin_opacity_wheel(100, 50, 0), (100, 0));
        assert_eq!(pin_opacity_wheel(25, -120, 0), (PIN_MIN_OPACITY, 0));
    }

    /// A view that fits on its monitor is its own window, its chrome round it, even across
    /// monitors; one larger than the monitor either way shows only its part there, and once
    /// it covers the monitor a zoom step changes neither window.
    #[test]
    fn a_pin_larger_than_its_monitor_stops_growing_its_windows() {
        let screen = rect(0, 0, 1920, 1080);
        // Fits, even half off the monitor: unchanged, as before.
        let small = rect(1800, 900, 400, 300);
        assert!(!pin_clipped(small, screen));
        assert_eq!(
            pin_windows(small, screen, 40),
            (small, rect(1760, 860, 480, 380))
        );
        // Wider than the monitor: only its part on it, the chrome's too.
        let wide = rect(-500, 200, 3000, 400);
        assert!(pin_clipped(wide, screen));
        assert_eq!(
            pin_windows(wide, screen, 40),
            (rect(0, 200, 1920, 400), rect(0, 160, 1920, 480))
        );
        // Covering it at 700 % and zoomed on to 800 % around the pointer: both windows are
        // the monitor's, still.
        let picture = Size { w: 1190, h: 700 };
        let anchor = Point { x: 1000, y: 500 };
        let at_7 = rect(-3000, -2000, 8330, 4900);
        let at_8 = pin_zoom_around(at_7, picture, 8.0, anchor);
        assert_ne!(at_7, at_8);
        assert_eq!(pin_windows(at_7, screen, 40), (screen, screen));
        assert_eq!(pin_windows(at_8, screen, 40), (screen, screen));
        // Zoomed back out until it fits: its own window again, at once.
        let back = pin_zoom_around(at_8, picture, 1.0, anchor);
        assert!(!pin_clipped(back, screen));
        assert_eq!(pin_windows(back, screen, 0).0, back);
        // Off its monitor altogether (never so in use): the first rule.
        let away = rect(5000, 0, 3000, 300);
        assert_eq!(pin_windows(away, screen, 0).0, away);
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

    #[test]
    fn pin_keep_on_screen_is_idempotent_on_small_high_dpi_screen_and_ignores_empty() {
        let tiny = rect(0, 0, 100, 100);
        let moved = pin_keep_on_screen(rect(500, 500, 200, 200), &[(tiny, 300)])
            .expect("offscreen pin must move");
        assert_eq!(moved, rect(0, 0, 200, 200));
        assert_eq!(
            pin_keep_on_screen(moved, &[(tiny, 300)]),
            None,
            "pin already covering the whole monitor must not keep moving"
        );
        // Empty pin returns None rather than moving forever.
        assert_eq!(
            pin_keep_on_screen(rect(500, 500, 0, 100), &[(tiny, 100)]),
            None
        );
        // Empty monitor in slice is ignored in favor of a real monitor.
        let empty_mon = Rect {
            left: 500,
            top: 500,
            right: 500,
            bottom: 500,
        };
        let valid_mon = rect(0, 0, 1920, 1080);
        let placed = pin_keep_on_screen(
            rect(490, 490, 100, 100),
            &[(empty_mon, 100), (valid_mon, 100)],
        );
        assert_eq!(placed, None);
        let moved_real = pin_keep_on_screen(
            rect(2500, 2500, 100, 100),
            &[(empty_mon, 100), (valid_mon, 100)],
        );
        assert_eq!(moved_real, Some(rect(1820, 980, 100, 100)));
    }

    #[test]
    fn pin_functions_handle_near_i32_limits_without_overflow() {
        let far_pin = Rect {
            left: i32::MIN,
            top: 0,
            right: i32::MIN + 200,
            bottom: 100,
        };
        let mon = rect(100, 0, 1920, 1080);
        assert_eq!(
            pin_keep_on_screen(far_pin, &[(mon, 100)]),
            Some(rect(100, 0, 200, 100))
        );

        let far_left = Rect {
            left: -1_500_000_000,
            top: 0,
            right: -1_499_999_700,
            bottom: 200,
        };
        let far_desk = Rect {
            left: 1_500_000_000,
            top: 0,
            right: 1_500_001_920,
            bottom: 1080,
        };
        let clamped = pin_clamp_drag(far_left, far_desk, 24);
        assert_eq!(clamped.size(), far_left.size());
        assert_eq!(clamped.intersect(&far_desk).unwrap().width(), 24);

        let edge_pin = Rect {
            left: i32::MAX - 200,
            top: 0,
            right: i32::MAX,
            bottom: 100,
        };
        let zoomed = pin_zoom_around(
            edge_pin,
            Size { w: 200, h: 100 },
            2.0,
            Point {
                x: i32::MAX - 200,
                y: 0,
            },
        );
        assert!(!zoomed.is_empty());

        let (w, c) = pin_windows(far_pin, mon, 40);
        assert!(!w.is_empty() && !c.is_empty());

        let (z, held) = pin_zoom_wheel(1.0, i32::MIN, 0, M, X);
        assert!(z.is_finite() && (M..=X).contains(&z));
        assert_eq!(held, 0);

        let (op, rest) = pin_opacity_wheel(80, i32::MAX, 10);
        assert_eq!((op, rest), (100, 0));
    }

    #[test]
    fn seeded_pin_geometry_invariants_across_mixed_negative_and_tiny_screens() {
        let seed: u64 = 0x91A0_7007_2026_1229;
        let mut state = seed;
        let mut next_u64 = || {
            state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = state;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^ (z >> 31)
        };
        let scales = [100u32, 125, 150, 175, 200, 225, 250, 300];
        let screens = [
            rect(-1080, -400, 1080, 1920), // rotated left of primary
            rect(0, -1080, 1920, 1080),    // above primary
            rect(0, 0, 3840, 2160),        // 4K primary
            rect(3840, 0, 80, 80),         // tiny monitor (< 48 DIP at high scale)
        ];

        for case in 0..300usize {
            let scale = scales[case % scales.len()];
            let pic = Size {
                w: ((next_u64() as u32) % 3000).max(1),
                h: ((next_u64() as u32) % 3000).max(1),
            };
            let mon = screens[next_u64() as usize % screens.len()];
            let min = pin_min_zoom(pic, scale);
            let max = pin_max_zoom(pic, mon.size());
            assert!(
                (PIN_MIN_ZOOM..=1.0).contains(&min),
                "seed={seed:#x} case={case}: min={min}"
            );
            assert!(
                (1.0..=PIN_MAX_ZOOM).contains(&max),
                "seed={seed:#x} case={case}: max={max}"
            );
            if pic.w <= mon.width() && pic.h <= mon.height() {
                let fitted = pin_size(pic, max);
                assert!(
                    fitted.w <= mon.width() && fitted.h <= mon.height(),
                    "seed={seed:#x} case={case}: fitted {fitted:?} > monitor {:?}",
                    mon.size()
                );
            }

            // Zoom steps and wheel stay finite and within bounds.
            let zoom = min + ((next_u64() % 1000) as f32 / 1000.0) * (max - min);
            let notches = (next_u64() as i32 % 41) - 20;
            let z_step = pin_zoom_step(zoom, notches, min, max);
            assert!(
                z_step.is_finite() && (min..=max.max(zoom)).contains(&z_step),
                "seed={seed:#x} case={case}: z_step={z_step}"
            );
            let units = (next_u64() as i32 % 1200) - 600;
            let held = (next_u64() as i32 % 120) - 60;
            let (z_wheel, _) = pin_zoom_wheel(zoom, units, held, min, max);
            assert!(
                z_wheel.is_finite() && (min..=max.max(zoom)).contains(&z_wheel),
                "seed={seed:#x} case={case}: z_wheel={z_wheel}"
            );

            // Opacity wheel stays within PIN_MIN_OPACITY..=100.
            let pct = PIN_MIN_OPACITY + (next_u64() as u8 % (101 - PIN_MIN_OPACITY));
            let (next_op, next_rest) = pin_opacity_wheel(pct, units, held);
            assert!(
                (PIN_MIN_OPACITY..=100).contains(&next_op),
                "seed={seed:#x} case={case}: next_op={next_op}"
            );
            assert!(
                next_rest.abs() < PIN_WHEEL_NOTCH / i32::from(PIN_OPACITY_STEP),
                "seed={seed:#x} case={case}: next_rest={next_rest}"
            );

            // pin_zoom_around keeps size and anchor stability within 1 px.
            let start_rect = rect(
                -4000 + (next_u64() as i32).rem_euclid(8000),
                -4000 + (next_u64() as i32).rem_euclid(8000),
                pic.w as i32,
                pic.h as i32,
            );
            let anchor = Point {
                x: start_rect.left + (next_u64() as i32).rem_euclid(pic.w as i32),
                y: start_rect.top + (next_u64() as i32).rem_euclid(pic.h as i32),
            };
            let zoomed = pin_zoom_around(start_rect, pic, z_step, anchor);
            assert_eq!(zoomed.size(), pin_size(pic, z_step));

            // pin_clamp_drag preserves size, keeps grab pixels on desktop, and is idempotent.
            let grab = crate::dip_to_px(PIN_GRAB_DIP as f32, scale);
            let clamped = pin_clamp_drag(start_rect, mon, grab);
            assert_eq!(
                clamped.size(),
                start_rect.size(),
                "seed={seed:#x} case={case}: clamp resized"
            );
            assert_eq!(
                pin_clamp_drag(clamped, mon, grab),
                clamped,
                "seed={seed:#x} case={case}: clamp not idempotent"
            );
            let vis = clamped
                .intersect(&mon)
                .expect("clamped pin must intersect non-empty desktop");
            let want_w = (grab.max(0) as u32)
                .min(start_rect.width())
                .min(mon.width());
            let want_h = (grab.max(0) as u32)
                .min(start_rect.height())
                .min(mon.height());
            assert!(
                vis.width() >= want_w && vis.height() >= want_h,
                "seed={seed:#x} case={case}: vis={vis:?} want=({want_w},{want_h})"
            );

            // pin_keep_on_screen preserves size and is idempotent across mixed scales & tiny screens.
            let mons: Vec<(Rect, u32)> = screens
                .iter()
                .enumerate()
                .map(|(i, &b)| (b, scales[(case + i) % scales.len()]))
                .collect();
            if let Some(moved) = pin_keep_on_screen(start_rect, &mons) {
                assert_eq!(
                    moved.size(),
                    start_rect.size(),
                    "seed={seed:#x} case={case}: keep_on_screen resized"
                );
                assert_eq!(
                    pin_keep_on_screen(moved, &mons),
                    None,
                    "seed={seed:#x} case={case}: keep_on_screen not idempotent for {moved:?}"
                );
            }
        }
    }
}
