use snip_geometry::Size;
use windows::core::Interface;

use super::*;
use crate::renderer::{Backend, Renderer};

const STYLE: TextStyle = TextStyle {
    family: UI_FONT,
    size: 12.0,
    weight: 400,
    align: TextAlign::Center,
};

#[test]
fn a_text_layout_is_made_once_and_kept_while_used() {
    let r = Renderer::new(Backend::Software).unwrap();
    let mut t = r.offscreen(Size { w: 8, h: 8 }).unwrap();
    let mut p = t.begin().unwrap();
    let raw = |p: &mut Painter<'_>, s: &str, w: f32| {
        p.layout_of(s, &STYLE, None, (w, 20.0), (false, false))
            .unwrap()
            .as_raw()
    };
    let copy = raw(&mut p, "Copy", 40.0);
    assert_eq!(raw(&mut p, "Copy", 40.0), copy);
    // Another box, another layout.
    assert_ne!(raw(&mut p, "Copy", 41.0), copy);
    // Many passing texts (a size label while dragging) push out the oldest, not one
    // used meanwhile.
    for i in 0..2 * LAYOUTS {
        raw(&mut p, &format!("{i} x {i}"), 40.0);
        if i % 8 == 0 {
            assert_eq!(raw(&mut p, "Copy", 40.0), copy);
        }
    }
    assert_eq!(raw(&mut p, "Copy", 40.0), copy);
    assert!(p.target.res.formats.shared.borrow().layouts.len() <= LAYOUTS);
    p.finish().unwrap();
}

/// Tabular figures make every digit as wide as "0" (Segoe UI Variable's "1" is
/// narrower by default), so "111%" and "100%" lay out equally wide.
#[test]
fn tabular_digits_are_all_as_wide_as_zero() {
    let r = Renderer::new(Backend::Software).unwrap();
    let mut t = r.offscreen(Size { w: 8, h: 8 }).unwrap();
    let mut p = t.begin().unwrap();
    let mut width = |s: &str, tabular: bool| {
        let layout = p
            .layout_of(s, &STYLE, None, (400.0, 40.0), (false, tabular))
            .unwrap();
        let mut m = windows::Win32::Graphics::DirectWrite::DWRITE_TEXT_METRICS::default();
        // SAFETY: `m` is a live local the call fills in.
        unsafe { layout.GetMetrics(&mut m) }.unwrap();
        m.widthIncludingTrailingWhitespace
    };
    assert!(width("111%", false) < width("100%", false));
    assert_eq!(width("111%", true), width("100%", true));
    p.finish().unwrap();
}
