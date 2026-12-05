//! Helpers more than one test module uses.

// Test helpers outside `#[test]` functions unwrap too.
#![allow(clippy::unwrap_used)]

use snip_geometry::{Bitmap, Monitor, MonitorId, Point, PointF, Rect};
use snip_render::{Bar, ControlId};

pub fn rect(left: i32, top: i32, right: i32, bottom: i32) -> Rect {
    Rect {
        left,
        top,
        right,
        bottom,
    }
}

pub fn p(x: f32, y: f32) -> PointF {
    PointF { x, y }
}

/// A monitor with id 1 and no HDR.
pub fn monitor(bounds: Rect, scale_percent: u32) -> Monitor {
    Monitor {
        id: MonitorId(1),
        bounds,
        scale_percent,
        hdr: false,
    }
}

pub fn centre(r: Rect) -> Point {
    Point {
        x: (r.left + r.right) / 2,
        y: (r.top + r.bottom) / 2,
    }
}

/// Whether `inner` lies wholly inside `outer`.
pub fn inside(inner: Rect, outer: Rect) -> bool {
    inner.left >= outer.left
        && inner.top >= outer.top
        && inner.right <= outer.right
        && inner.bottom <= outer.bottom
}

/// The bar's control ids, in order.
pub fn ids(bar: &Bar) -> Vec<ControlId> {
    bar.controls.iter().map(|c| c.id).collect()
}

/// WCAG's contrast ratio of two opaque colours, `[b, g, r, a]`.
pub fn contrast(a: [u8; 4], b: [u8; 4]) -> f32 {
    let lum = |c: [u8; 4]| {
        let lin = |v: u8| {
            let v = f32::from(v) / 255.0;
            if v <= 0.040_45 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * lin(c[2]) + 0.7152 * lin(c[1]) + 0.0722 * lin(c[0])
    };
    let (x, y) = (lum(a), lum(b));
    (x.max(y) + 0.05) / (x.min(y) + 0.05)
}

/// Where the copy glyph of the value `id` paints in `bar` at 150 %: the value's last 28
/// DIPs but 4.
pub fn copy_glyph_box(bar: &Bar, id: ControlId) -> Rect {
    let value = bar.controls.iter().find(|c| c.id == id).unwrap().rect;
    Rect {
        left: value.right - 42,
        right: value.right - 6,
        ..value
    }
}

/// The most a pixel of `glyph` in `picture` contrasts with the glyph box's corner, the
/// bar's surface beside it.
pub fn glyph_contrast(picture: &Bitmap, glyph: Rect) -> f32 {
    let surface = picture
        .pixel(glyph.left as u32 + 1, glyph.top as u32 + 4)
        .unwrap();
    (glyph.top..glyph.bottom)
        .flat_map(|y| (glyph.left..glyph.right).map(move |x| (x as u32, y as u32)))
        .filter_map(|(x, y)| picture.pixel(x, y))
        .map(|c| contrast(c, surface))
        .fold(0.0f32, f32::max)
}

/// The pixels where `a` and `b` differ, which must all lie in `inside`; how many.
pub fn changed_only_in(a: &Bitmap, b: &Bitmap, inside: Rect) -> usize {
    let mut changed = 0;
    for y in 0..a.size.h {
        for x in 0..a.size.w {
            if a.pixel(x, y) != b.pixel(x, y) {
                let p = Point {
                    x: x as i32,
                    y: y as i32,
                };
                assert!(inside.contains(p), "{p:?} changed outside {inside:?}");
                changed += 1;
            }
        }
    }
    changed
}
