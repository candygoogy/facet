//! Helpers more than one test module uses.

// Test helpers outside `#[test]` functions unwrap too.
#![allow(clippy::unwrap_used)]

use snip_geometry::{Bitmap, Monitor, MonitorId, Point, PointF, Rect, Size};
use snip_render::{Backend, Bar, Control, ControlId, Painter, Renderer};

/// Backends to test: hardware and software, skipping software when hardware already fell
/// back to it (such as a GPU-less CI runner) so identical work is not run twice.
pub fn backends() -> Vec<Backend> {
    let hw = Renderer::new(Backend::Hardware)
        .map(|r| r.backend())
        .unwrap_or(Backend::Software);
    if hw == Backend::Software {
        vec![Backend::Hardware]
    } else {
        vec![Backend::Hardware, Backend::Software]
    }
}

pub fn solid_bitmap(size: Size, bgra: [u8; 4]) -> Bitmap {
    let mut b = Bitmap::new(size);
    b.bgra.as_chunks_mut::<4>().0.fill(bgra);
    b
}

/// Paint once on a fresh target. Tests of incremental painting manage their own targets.
#[track_caller]
pub fn paint_offscreen(r: &Renderer, size: Size, paint: impl FnOnce(&mut Painter<'_>)) -> Bitmap {
    let mut target = r.offscreen(size).unwrap();
    let mut p = target.begin().unwrap();
    paint(&mut p);
    p.finish().unwrap();
    target.read_back().unwrap()
}

/// The grey background behind a control in the light and dark reference pictures.
pub fn on_grey(
    r: &Renderer,
    size: Size,
    dark: bool,
    paint: impl FnOnce(&mut Painter<'_>),
) -> Bitmap {
    paint_offscreen(r, size, |p| {
        p.clear(if dark {
            [0x40, 0x40, 0x40, 0xff]
        } else {
            [0xc0, 0xc0, 0xc0, 0xff]
        });
        paint(p);
    })
}

/// Accent used by the clip and editor reference pictures. Their light blue uses 0x5c.
pub fn window_accent(dark: bool) -> [u8; 4] {
    if dark {
        [0xff, 0xc2, 0x4c, 0xff]
    } else {
        [0xb8, 0x5c, 0x00, 0xff]
    }
}

/// The window's Mica, as a flat colour.
pub fn mica(dark: bool) -> [u8; 4] {
    if dark {
        [0x20, 0x20, 0x20, 0xff]
    } else {
        [0xf3, 0xf3, 0xf3, 0xff]
    }
}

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

#[track_caller]
pub fn row_control(bar: &Bar, id: ControlId) -> &Control {
    bar.controls.iter().find(|c| c.id == id).unwrap()
}

#[track_caller]
pub fn control_rect(bar: &Bar, id: ControlId) -> Rect {
    row_control(bar, id).rect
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
    let value = control_rect(bar, id);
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

/// Windows' default blue as the app paints it: AccentLight2 in the dark theme, AccentDark1
/// in the light one.
pub fn default_accent(dark: bool) -> [u8; 4] {
    if dark {
        [0xff, 0xc2, 0x4c, 0xff]
    } else {
        [0xb8, 0x5f, 0x00, 0xff]
    }
}

/// Writes `b` as the README still `docs\images\<name>.png` when `SNIP_README_STILLS=1`;
/// returns whether it did. The stills' tests are `#[ignore]`d; regenerate all of them with
/// `SNIP_README_STILLS=1 cargo test -p snip-render --test all readme_stills -- --ignored`
/// and look at each before committing.
pub fn write_readme_still(name: &str, b: &Bitmap) -> bool {
    if std::env::var_os("SNIP_README_STILLS").is_none_or(|v| v != "1") {
        return false;
    }
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../docs/images")
        .join(format!("{name}.png"));
    snip_render::write_picture(&path, b).unwrap();
    true
}
