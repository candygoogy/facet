//! The guide's stills of the wheel stepping between a picture on a page and the column
//! around it, painted off-screen over the made-up page of
//! [`crate::editor_window::readme_stills`]. See [`write_readme_still`] to regenerate.

use super::super::zones::breadcrumb;
use super::*;
use crate::editor_window::readme_stills::{ACCENT, SCALE, on_photo, page_parts, paint_page};
use snip_geometry::{Bitmap, ZoneLevel, ZoneScale};
use snip_render::{
    Backend, MarkupView, Motion, OverlayView, capture_bar, dim_for_theme, hint_at_zone,
    hint_runs_width, paint_highlight, paint_overlay, paint_overlay_hint, write_readme_still,
};

/// The monitor and the page's corner on it, in pixels.
const SCREEN: Size = Size { w: 2560, h: 1600 };
const PAGE_AT: Point = Point { x: 400, y: 400 };

fn cut(b: &Bitmap, r: Rect) -> Bitmap {
    let mut out = Bitmap::new(r.size());
    let row = r.width() as usize * 4;
    for y in 0..r.height() as usize {
        let from = ((r.top as usize + y) * b.size.w as usize + r.left as usize) * 4;
        out.bgra[y * row..][..row].copy_from_slice(&b.bgra[from..][..row]);
    }
    out
}

/// `docs\images\wheel-picture.png` and `wheel-column.png`: the same pointer place, lit as
/// the wheel's steps light it, with the breadcrumb the wheel shows.
#[test]
#[ignore = "media: writes PNGs to docs/images. Run `SNIP_README_STILLS=1 cargo test -p snip-core --lib overlay_window::tests::readme_stills::readme_stills_wheel -- --ignored --exact`"]
fn readme_stills_wheel() {
    let monitor = Monitor {
        id: MonitorId(1),
        bounds: rect(0, 0, SCREEN.w as i32, SCREEN.h as i32),
        scale_percent: SCALE,
        hdr: false,
    };
    let page = rect(PAGE_AT.x, PAGE_AT.y, PAGE_AT.x + 824, PAGE_AT.y + 680);
    let tree = page_parts(page, PAGE_AT);
    let r = Renderer::new(Backend::Software).unwrap();
    let mut t = r.offscreen(SCREEN).unwrap();
    let mut p = t.begin().unwrap();
    p.clear([0xc8, 0xb4, 0xa0, 0xff]);
    p.translate(PAGE_AT.x as f32, PAGE_AT.y as f32, paint_page);
    p.finish().unwrap();
    let frozen = r.image(&t.read_back().unwrap()).unwrap();

    let at = on_photo();
    let mut chain = tree.chain(Point {
        x: PAGE_AT.x + at.x,
        y: PAGE_AT.y + at.y,
    });
    let mut level = ZoneLevel::default();
    let first = level.build(&mut chain, ZoneScale::new(SCALE)).unwrap();
    let column = level.wheel(&chain, 1).unwrap();
    let picture = level.wheel(&chain, -1).unwrap();
    assert_eq!(first, picture);
    assert_eq!((picture.name(), column.name()), ("Image", "Section"));

    for (name, zone) in [("wheel-picture", picture), ("wheel-column", column)] {
        let layout = Layout::new(vec![monitor.clone()]).unwrap();
        let mut selection = Selection::new(Mode::Rectangle, layout, Vec::new(), 8);
        assert!(selection.set_zone(Some(zone.rect)));
        let picked = chain.iter().position(|z| *z == zone).unwrap();
        let size = (zone.rect.width() as i32, zone.rect.height() as i32);
        let (words, crumb) = breadcrumb(&chain, picked, "", size);
        let wide = hint_runs_width(&r, &words, crumb, SCALE).unwrap();
        let hint = hint_at_zone(words, wide, Some(crumb), zone.rect, monitor.bounds, SCALE);
        let dim = dim_for_theme(false);
        let view = OverlayView {
            selection: &selection,
            bar: &capture_bar(&monitor, Mode::Rectangle, true, true, false, true),
            strip: None,
            focus: None,
            monitor: monitor.bounds,
            dim,
            size_label: None,
            dark: false,
            accent: ACCENT,
            motion: &Motion::SETTLED,
            backdrop: &snip_render::Backdrop::new(dim),
            transparency: true,
            exiting: false,
            markup: MarkupView::default(),
        };
        let mut p = t.begin().unwrap();
        paint_overlay(&mut p, &frozen, &view);
        paint_overlay_hint(&mut p, &frozen, &view, &hint);
        // The compositor's zone line, which lies between the dim and the breadcrumb.
        paint_highlight(&mut p, zone.rect, SCALE, dim, false);
        let label = RectF::from(hint.rect);
        p.clip_round_rect(label, 4.0 * SCALE as f32 / 100.0, |p| {
            paint_overlay_hint(p, &frozen, &view, &hint);
        });
        p.finish().unwrap();
        write_readme_still(name, &cut(&t.read_back().unwrap(), page));
    }
}
