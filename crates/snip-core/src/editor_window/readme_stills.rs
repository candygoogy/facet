//! The README's and the guide's stills of Spotlight and Frame, painted by the editor
//! itself off-screen on the software backend. The page and the wallpaper are drawn here:
//! no capture, no desktop, nothing from the user's PC. The capture screen's stills
//! (`overlay_window::tests::readme_stills`) show the same page.

use super::*;
use crate::overlay_window::Parts;
use snip_geometry::frame::wallpaper::{Position as Fit, Wallpaper};
use snip_geometry::{Zone, ZoneKind, ZoneTree};
use snip_render::{FrameItem, SpotItem, TextAlign, TextStyle, UI_FONT};
use snip_settings::frame::{Look, Style as FrameStyle};

/// The scale every still is drawn at, percent.
pub(crate) const SCALE: u32 = 200;
/// Windows' default accent in the light theme, `[b, g, r, a]`.
pub(crate) const ACCENT: [u8; 4] = [0xb8, 0x5f, 0x00, 0xff];
/// The page's size, in DIPs.
const PAGE: (f32, f32) = (412.0, 340.0);

/// Writes `b` as `docs\images\<name>.png` when `SNIP_README_STILLS=1`. The stills' tests are
/// `#[ignore]`d; regenerate them with
/// `SNIP_README_STILLS=1 cargo test -p snip-core --lib readme_stills -- --ignored`
/// and look at each before committing.
pub(crate) fn write_still(name: &str, b: &Bitmap) {
    if std::env::var_os("SNIP_README_STILLS").is_none_or(|v| v != "1") {
        return;
    }
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../docs/images")
        .join(format!("{name}.png"));
    snip_render::write_picture(&path, b).unwrap();
}

/// `[left, top, right, bottom]` in DIPs as pixels.
fn dips([l, t, r, b]: [f32; 4]) -> RectF {
    let k = SCALE as f32 / 100.0;
    RectF {
        left: l * k,
        top: t * k,
        right: r * k,
        bottom: b * k,
    }
}

fn px(r: [f32; 4]) -> Rect {
    let r = dips(r);
    Rect {
        left: r.left as i32,
        top: r.top as i32,
        right: r.right as i32,
        bottom: r.bottom as i32,
    }
}

const fn rgb(v: u32) -> [u8; 4] {
    [v as u8, (v >> 8) as u8, (v >> 16) as u8, 0xff]
}

/// Where the page's parts are, in DIPs.
const ARTICLE: [f32; 4] = [14.0, 52.0, 270.0, 328.0];
const PHOTO: [f32; 4] = [24.0, 62.0, 260.0, 182.0];
const PLAN: [f32; 4] = [24.0, 284.0, 136.0, 318.0];
const WEEK: [f32; 4] = [280.0, 52.0, 398.0, 240.0];
const ROWS: [[f32; 4]; 3] = [
    [288.0, 86.0, 390.0, 132.0],
    [288.0, 136.0, 390.0, 182.0],
    [288.0, 186.0, 390.0, 232.0],
];

fn text(p: &mut Painter<'_>, s: &str, at: [f32; 4], size: f32, weight: u16, ink: u32) {
    let style = TextStyle {
        family: UI_FONT,
        size: size * SCALE as f32 / 100.0,
        weight,
        align: TextAlign::Start,
    };
    p.text(s, dips(at), &style, rgb(ink));
}

/// A rectangle filled from the colour `a` at its top to `b` at its bottom.
fn fade(p: &mut Painter<'_>, r: RectF, a: u32, b: u32) {
    let (a, b) = (rgb(a), rgb(b));
    let rows = (r.bottom - r.top) as usize;
    for y in 0..rows {
        let t = y as f32 / rows as f32;
        let top = r.top + y as f32;
        let c = std::array::from_fn(|i| {
            (f32::from(a[i]) + (f32::from(b[i]) - f32::from(a[i])) * t).round() as u8
        });
        p.fill_rect(
            RectF {
                top,
                bottom: top + 1.0,
                ..r
            },
            c,
        );
    }
}

/// A made-up lake between hills, in `r`.
fn lake(p: &mut Painter<'_>, r: RectF) {
    let (w, h) = (r.right - r.left, r.bottom - r.top);
    let shore = r.top + 0.66 * h;
    fade(p, RectF { bottom: shore, ..r }, 0x8ec5e8, 0xfbe3c0);
    let sun = PointF {
        x: r.left + 0.7 * w,
        y: r.top + 0.33 * h,
    };
    p.fill_ellipse(sun, 0.05 * w, 0.05 * w, rgb(0xfff4d6));
    // Three ranges of hills, each a sum of two waves, the nearest darkest.
    for (base, tall, waves, shift, ink) in [
        (0.52, 0.16, 1.6, 0.4, 0x8fb0b8),
        (0.58, 0.13, 2.3, 2.1, 0x5f8f8a),
        (0.65, 0.09, 3.1, 4.0, 0x35685f),
    ] {
        let mut hill = vec![PointF {
            x: r.left,
            y: shore,
        }];
        for i in 0..=120 {
            let u = i as f32 / 120.0;
            let wave = (u * waves * std::f32::consts::TAU + shift).sin()
                + 0.35 * (u * waves * 2.7 * std::f32::consts::TAU + shift).sin();
            hill.push(PointF {
                x: r.left + u * w,
                y: (r.top + (base - tall * wave * 0.6) * h).min(shore),
            });
        }
        hill.push(PointF {
            x: r.right,
            y: shore,
        });
        p.fill_polygon(&hill, rgb(ink));
    }
    fade(p, RectF { top: shore, ..r }, 0x79aebd, 0x2f6f86);
    for (i, y) in [0.71, 0.77, 0.84, 0.92].into_iter().enumerate() {
        let half = (0.03 + 0.018 * i as f32) * w;
        let y = r.top + y * h;
        p.round_line(
            PointF { x: sun.x - half, y },
            PointF { x: sun.x + half, y },
            0.012 * h,
            [0xd6, 0xf4, 0xff, 0x90],
        );
    }
}

/// The made-up page, painted from the top-left corner.
pub(crate) fn paint_page(p: &mut Painter<'_>) {
    let k = SCALE as f32 / 100.0;
    let (title, body, green, white) = (0x1d2b26, 0x44524c, 0x1f4d3f, 0xffffff);
    p.fill_rect(dips([0.0, 0.0, PAGE.0, PAGE.1]), rgb(0xf1f4f1));
    p.fill_rect(dips([0.0, 0.0, PAGE.0, 40.0]), rgb(white));
    for card in [ARTICLE, WEEK] {
        p.fill_round_rect(dips(card), 8.0 * k, rgb(white));
    }
    p.clip_round_rect(dips(PHOTO), 6.0 * k, |p| lake(p, dips(PHOTO)));
    p.fill_round_rect(dips(PLAN), 6.0 * k, rgb(0x24705a));
    // What it says, where it starts, how tall its line is, its size, weight and colour.
    for (words, x, y, line, size, weight, ink) in [
        ("Fern Valley Walks", 14.0, 0.0, 40.0, 15.0, 600, green),
        ("Trails", 282.0, 0.0, 40.0, 13.0, 400, body),
        ("Map", 330.0, 0.0, 40.0, 13.0, 400, body),
        ("Huts", 368.0, 0.0, 40.0, 13.0, 400, body),
        ("Mirror Lake loop", 24.0, 188.0, 28.0, 19.0, 600, title),
        (
            "An easy path around the water, with",
            24.0,
            216.0,
            19.0,
            13.0,
            400,
            body,
        ),
        (
            "benches on the sunny side.",
            24.0,
            235.0,
            19.0,
            13.0,
            400,
            body,
        ),
        ("6 km, about 2 hours", 24.0, 257.0, 20.0, 13.0, 600, green),
        ("Plan this walk", 36.0, 284.0, 33.0, 13.0, 600, white),
        ("This week", 290.0, 56.0, 28.0, 15.0, 600, title),
    ] {
        text(p, words, [x, y, PAGE.0, y + line], size, weight, ink);
    }
    let walks = [
        ("Sunrise walk", "Saturday, 6:30"),
        ("Bird count", "Sunday, 9:00"),
        ("Map reading", "Friday, 18:00"),
    ];
    for (row, (name, when)) in ROWS.into_iter().zip(walks) {
        let [l, t, r, _] = row;
        p.fill_round_rect(dips(row), 6.0 * k, rgb(0xeef4f0));
        text(p, name, [l + 9.0, t + 4.0, r, t + 23.0], 13.0, 600, title);
        text(
            p,
            when,
            [l + 9.0, t + 23.0, r, t + 41.0],
            12.0,
            400,
            0x55635d,
        );
    }
}

/// The page's parts as a browser would name them, in the window `window`, the page's
/// top-left corner at `at`.
pub(crate) fn page_parts(window: Rect, at: Point) -> ZoneTree {
    let part = |r, control| Zone {
        rect: px(r).translate(at.x, at.y),
        kind: ZoneKind::Part,
        depth: 1,
        raw_depth: 0,
        control,
    };
    let (button, image, item, group) = (50_000, 50_006, 50_007, 50_026);
    let mut parts = vec![
        part(ARTICLE, group),
        part(PHOTO, image),
        part(PLAN, button),
        part(WEEK, group),
    ];
    parts.extend(ROWS.map(|r| part(r, item)));
    ZoneTree::new(window, parts)
}

/// The middle of the page's picture, from the page's corner.
pub(crate) fn on_photo() -> Point {
    middle(PHOTO)
}

fn middle(r: [f32; 4]) -> Point {
    let r = px(r);
    Point {
        x: (r.left + r.right) / 2,
        y: (r.top + r.bottom) / 2,
    }
}

fn painted(r: &Renderer, size: Size, f: impl FnOnce(&mut Painter<'_>)) -> Bitmap {
    let mut t = r.offscreen(size).unwrap();
    let mut p = t.begin().unwrap();
    f(&mut p);
    p.finish().unwrap();
    t.read_back().unwrap()
}

/// A made-up wallpaper: dunes under an evening sky.
fn wallpaper(r: &Renderer, size: Size) -> Bitmap {
    painted(r, size, |p| {
        let (w, h) = (size.w as f32, size.h as f32);
        let sheet = RectF {
            left: 0.0,
            top: 0.0,
            right: w,
            bottom: h,
        };
        fade(p, sheet, 0x5b7fc4, 0xf6b79a);
        for (base, tall, waves, shift, ink) in [
            (0.50, 0.09, 0.8, 0.3, 0xe79a8c),
            (0.64, 0.10, 1.1, 2.4, 0xb8708c),
            (0.80, 0.09, 0.9, 4.4, 0x6c4f86),
        ] {
            let mut dune = vec![PointF { x: 0.0, y: h }];
            dune.extend((0..=160).map(|i| {
                let u = i as f32 / 160.0;
                PointF {
                    x: u * w,
                    y: (base - tall * (u * waves * std::f32::consts::TAU + shift).sin()) * h,
                }
            }));
            dune.push(PointF { x: w, y: h });
            p.fill_polygon(&dune, rgb(ink));
        }
    })
}

/// An editor in the light theme with the page as its screenshot, `w` × `h` DIPs.
fn editor(w: u32, h: u32) -> Editor {
    let renderer = Rc::new(Renderer::new(Backend::Software).unwrap());
    let whole = px([0.0, 0.0, PAGE.0, PAGE.1]);
    let page = painted(&renderer, whole.size(), paint_page);
    let options = EditorOptions {
        show: false,
        auto_copy: false,
        animations: Some(false),
        acrylic: Some(false),
        text: true,
        ..EditorOptions::default()
    };
    let e = Editor::finish_open(
        HWND::default(),
        renderer.clone(),
        (Arc::new(page), None),
        None,
        &options,
        Instant::now(),
        EditorForegroundHooks::default(),
    )
    .unwrap();
    let parts = page_parts(whole, Point::default());
    e.captured(Some(whole), Some(Parts::of(parts, SCALE)));
    {
        let mut s = e.state.borrow_mut();
        s.client = Size {
            w: w * SCALE / 100,
            h: h * SCALE / 100,
        };
        s.target = Some(renderer.offscreen(s.client).unwrap());
        s.dark = false;
        s.accent = ACCENT;
        s.markup.doc.set_capture_scale(SCALE);
        s.dpi_changing(SCALE);
        s.dpi_changed();
        s.fit();
    }
    e
}

/// Clicks the middle of the part `r` with Spotlight, adding it with `add`.
fn light(s: &mut State, r: [f32; 4], add: bool) {
    let at = middle(r);
    let at = s.view().point(PointF {
        x: at.x as f32,
        y: at.y as f32,
    });
    let at = Point {
        x: at.x as i32,
        y: at.y as i32,
    };
    assert!(s.spot_down(at, add));
    s.spot_up(at, add);
}

fn lights(e: &Editor) -> usize {
    let s = e.state.borrow();
    s.markup.doc.spotlight().map_or(0, |l| l.lights.len())
}

/// At 150%, the board's 809 by 615 window has a 1209 by 875 px client.
/// Give the synthetic page the same framed aspect ratio as the board.
#[test]
fn narrow_panel_pictures() {
    let e = editor(806, 583);
    {
        let mut s = e.state.borrow_mut();
        s.client = Size { w: 1209, h: 875 };
        s.target = Some(s.renderer.offscreen(s.client).unwrap());
        s.dpi_changing(150);
        s.dpi_changed();
        s.fit();
        s.frame_style.space = 76;
        s.click_toolbar(ControlId::Frame, false);
        s.finish_frame();
    }
    for (name, id) in [
        ("frame", ControlId::Frame),
        ("spotlight", ControlId::Spotlight),
    ] {
        {
            let mut s = e.state.borrow_mut();
            s.click_toolbar(id, false);
            s.markup.refresh_toolbar();
            s.place_frame_panel();
            assert_eq!(s.markup.flyout.as_ref().unwrap().rect.width(), 348);
        }
        for (theme, dark) in [("light", false), ("dark", true)] {
            {
                let mut s = e.state.borrow_mut();
                s.dark = dark;
                s.accent = if dark {
                    [0xff, 0xc2, 0x4c, 0xff]
                } else {
                    ACCENT
                };
            }
            snip_render::assert_picture(
                &format!("editor-narrow-{name}-{theme}"),
                &e.read_back().unwrap(),
            );
        }
    }
}

/// `docs\images\spotlight-frame.png`, for the README: one part lit and a frame around.
#[test]
#[ignore = "writes docs/images with SNIP_README_STILLS=1"]
fn readme_stills_spotlight_and_frame() {
    let e = editor(800, 540);
    {
        let mut s = e.state.borrow_mut();
        s.toggle_spot();
        light(&mut s, ROWS[0], false);
        s.leave_spot();
        s.frame_style = FrameStyle {
            look: Look::Gradient,
            gradient: 1,
            ..FrameStyle::default()
        };
        s.click_toolbar(ControlId::Frame, false);
        s.finish_frame();
        assert!(s.markup.doc.frame().is_some() && s.markup.flyout.is_none());
        assert_eq!(s.zoom.factor, 1.0);
    }
    assert_eq!(lights(&e), 1);
    write_still("spotlight-frame", &e.read_back().unwrap());
}

/// `docs\images\spotlight.png`, for the guide: two lights and Spotlight's panel.
#[test]
#[ignore = "writes docs/images with SNIP_README_STILLS=1"]
fn readme_stills_spotlight() {
    let e = editor(800, 490);
    {
        let mut s = e.state.borrow_mut();
        s.toggle_spot();
        s.place_frame_panel();
        assert_eq!(s.zoom.factor, 1.0);
        light(&mut s, PLAN, false);
        light(&mut s, ROWS[1], true);
        s.spot_value(SpotItem::Blur, 10);
        s.spot_move(None);
    }
    assert_eq!(lights(&e), 2);
    write_still("spotlight", &e.read_back().unwrap());
}

/// `docs\images\frame.png`, for the guide: a frame on a wallpaper and Frame's panel.
#[test]
#[ignore = "writes docs/images with SNIP_README_STILLS=1"]
fn readme_stills_frame() {
    let e = editor(800, 490);
    {
        let mut s = e.state.borrow_mut();
        let screen = Rect {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        let image = wallpaper(&s.renderer, screen.size());
        let image = Wallpaper::new(screen, screen, Fit::Fill, [0; 3], Some(image)).unwrap();
        let choices = FrameStyle {
            look: Look::Wallpaper,
            ..FrameStyle::default()
        };
        s.answer_wallpaper(choices, image);
        s.click_toolbar(ControlId::Frame, false);
        s.frame_item(FrameItem::Ratio(3), Point::default());
        s.place_frame_panel();
        s.finish_frame();
        assert!(matches!(
            s.markup.flyout.as_ref().map(|f| f.kind),
            Some(FlyoutKind::Frame(_))
        ));
    }
    write_still("frame", &e.read_back().unwrap());
}
