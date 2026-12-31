//! Windowless, synthetic Frame layout and pixel fixtures.
use super::*;
use crate::{
    Backend, RecordAction, Renderer, TextTools, ToolbarKind, command_row, markup_toolbar,
    paint_command_row,
};
use snip_draw::{Tool, default_style};
use snip_geometry::Size;

#[test]
fn narrow_panel_custom_colour_keeps_corners_and_shadow_apart() {
    use std::time::{Duration, Instant};
    let at = Instant::now();
    for height in [393, 394, 420, 437, 438] {
        let show = |swatch| {
            panel(
                100,
                806,
                height,
                FramePanel {
                    look: 2,
                    on: true,
                    swatch,
                    ..Default::default()
                },
            )
            .1
        };
        for (a, b) in [(0, 5), (5, 0)] {
            let mut looks = crate::FlyoutLooks::new(true);
            let f = show(b);
            looks.update(Some(&show(a)), at);
            looks.update(Some(&f), at);
            let mut motion = Motion::SETTLED;
            looks.add_to(&mut motion, at + Duration::from_millis(41));
            let shown = f.resizing_frame(&motion).unwrap();
            let row = |key| {
                shown
                    .controls
                    .iter()
                    .find(|c| c.id == ControlId::FrameItem(FrameItem::Slider(key)))
                    .unwrap()
                    .rect
            };
            assert!(
                row(FrameSlider::Corners)
                    .intersect(&row(FrameSlider::Shadow))
                    .is_none(),
                "{height} to {b}"
            );
        }
    }
}

#[test]
fn narrow_panels_keep_stacked_tracks_and_reachable_controls() {
    for scale in [100, 125, 150, 175, 200, 225, 250] {
        let px = |d| dip_to_px(d, scale);
        let w = px(806.);
        let min = crate::command_row_min_height(&row(scale, w));
        for h in min..=px(615.) {
            for look in 0..5 {
                let (_, f) = panel(
                    scale,
                    w,
                    h,
                    FramePanel {
                        on: true,
                        look,
                        swatch: 5,
                        custom: [255; 3],
                        ..Default::default()
                    },
                );
                assert_eq!(f.rect.width(), px(232.) as u32);
                assert!(f.rect.bottom <= h && f.rect.top >= px(48.));
                assert!(f.controls[3].rect.bottom <= f.controls[4].rect.top);
                for (i, c) in f.controls.iter().enumerate() {
                    let r = c.rect;
                    assert!(
                        f.controls[..i]
                            .iter()
                            .all(|other| r.intersect(&other.rect).is_none()),
                        "{scale} {h} {look} {c:?}"
                    );
                    assert_eq!(r.intersect(&f.rect), Some(r));
                    assert_eq!(
                        f.hit(Point {
                            x: (r.left + r.right) / 2,
                            y: (r.top + r.bottom) / 2
                        }),
                        Some(c.id)
                    );
                    if let Some(slider) = f.slider_for(c.id) {
                        assert!(
                            slider.thumb.top >= r.top + px(15.),
                            "{scale} {h} {look} {c:?}"
                        );
                        assert!(slider.thumb.bottom <= r.bottom);
                        assert_eq!(
                            f.hit(Point {
                                x: slider.track.left,
                                y: slider.track.top
                            }),
                            Some(c.id)
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn panel_edges_align_with_values_and_swatch_rings() {
    for scale in [100, 150, 200] {
        let px = |d| dip_to_px(d, scale);
        let (_, f) = panel(
            scale,
            px(960.),
            px(670.),
            FramePanel {
                on: true,
                look: 1,
                ..Default::default()
            },
        );
        let rect = |item| {
            f.controls
                .iter()
                .find(|c| c.id == ControlId::FrameItem(item))
                .unwrap()
                .rect
        };
        let edge = rect(FrameItem::Slider(FrameSlider::Space));
        assert_eq!(rect(FrameItem::Swatch(0)).left - px(4.), edge.left);
        assert_eq!(rect(FrameItem::Swatch(5)).right + px(4.), edge.right);
        assert_eq!(rect(FrameItem::Reset).right - px(8.), edge.right);
        assert_eq!(
            rect(FrameItem::Look(0)).left,
            rect(FrameItem::Ratio(0)).left
        );
        assert_eq!(
            rect(FrameItem::Look(4)).right,
            rect(FrameItem::Ratio(3)).right
        );
    }
}

#[test]
fn reversing_a_palette_change_keeps_its_shown_opacity() {
    use std::time::{Duration, Instant};
    let mut looks = crate::FlyoutLooks::new(true);
    let at = Instant::now();
    let later = at + Duration::from_millis(24);
    let show = |look| {
        panel(
            100,
            960,
            670,
            FramePanel {
                look,
                on: true,
                swatch: 5,
                ..Default::default()
            },
        )
        .1
    };
    looks.update(Some(&show(1)), at);
    looks.update(Some(&show(2)), at);
    let mut forward = Motion::SETTLED;
    looks.add_to(&mut forward, later);
    let mid = show(2).resizing_frame(&forward).unwrap();
    assert!(show(1).rect.height() < mid.rect.height() && mid.rect.height() < show(2).rect.height());
    looks.update(Some(&show(1)), later);
    let mut back = Motion::SETTLED;
    looks.add_to(&mut back, later);
    assert_eq!(show(1).resizing_frame(&back).unwrap().rect, mid.rect);
    assert_eq!(looks.paint_bounds(&show(1)), show(2).rect);
    assert!(
        (forward.frame_previous.unwrap().1 + back.frame_previous.unwrap().1 - 1.).abs() < 0.001
    );
    looks.set_enabled(false);
    assert!(!looks.running(later));
}

#[test]
fn reversing_palette_fade_has_no_colour_jump() {
    use std::time::{Duration, Instant};
    let renderer = Renderer::new(Backend::Software).unwrap();
    for scale in [100, 150, 200] {
        let px = |d| dip_to_px(d, scale);
        let (w, h) = (px(960.), px(670.));
        let show = |look| {
            panel(
                scale,
                w,
                h,
                FramePanel {
                    on: true,
                    look,
                    swatch: 1,
                    shape: [52, 12, 55, 0],
                    ..Default::default()
                },
            )
            .1
        };
        let a = show(1);
        let b = show(2);
        let mut looks = crate::FlyoutLooks::new(true);
        let t0 = Instant::now();
        let mid = t0 + Duration::from_millis(41);
        let draw = |fly: &Flyout, looks: &crate::FlyoutLooks, at: Instant| {
            let mut m = Motion::SETTLED;
            looks.add_to(&mut m, at);
            let mut target = renderer
                .offscreen(Size {
                    w: w as u32,
                    h: h as u32,
                })
                .unwrap();
            let mut p = target.begin().unwrap();
            p.clear([33, 33, 33, 255]);
            paint_flyout(&mut p, fly, true, [247, 209, 96, 255], None, &m);
            p.finish().unwrap();
            target.read_back().unwrap()
        };
        looks.update(Some(&a), t0);
        looks.update(Some(&b), t0);
        let fwd = draw(&b, &looks, mid);
        looks.update(Some(&a), mid);
        let back = draw(&a, &looks, mid);
        let mid2 = mid + Duration::from_millis(12);
        let back_later = draw(&a, &looks, mid2);
        looks.update(Some(&b), mid2);
        let fwd_again = draw(&b, &looks, mid2);
        for i in 0..5 {
            let rect = a
                .controls
                .iter()
                .find(|c| c.id == ControlId::FrameItem(FrameItem::Swatch(i)))
                .unwrap()
                .rect;
            let x = (rect.left + rect.right) as u32 / 2;
            let y = (rect.top + rect.bottom) as u32 / 2;
            for (phase, left, right) in [
                (
                    "first reversal",
                    fwd.pixel(x, y).unwrap(),
                    back.pixel(x, y).unwrap(),
                ),
                (
                    "second reversal",
                    back_later.pixel(x, y).unwrap(),
                    fwd_again.pixel(x, y).unwrap(),
                ),
            ] {
                let delta = left
                    .iter()
                    .zip(right)
                    .map(|(l, r)| l.abs_diff(r))
                    .max()
                    .unwrap();
                assert_eq!(
                    delta, 0,
                    "scale {scale} swatch {i} jumped at {phase}: {left:?} -> {right:?}"
                );
            }
        }
    }
}

fn row(scale: u32, width: i32) -> crate::Bar {
    let bar = markup_toolbar(
        ToolbarKind::Editor,
        scale,
        Tool::Select,
        &default_style(),
        true,
        false,
        TextTools::Off,
        RecordAction::Hidden,
    );
    command_row(&bar, width)
}

fn panel(scale: u32, width: i32, height: i32, model: FramePanel) -> (crate::Bar, Flyout) {
    let mut bar = row(scale, width);
    let anchor = bar
        .controls
        .iter()
        .find(|c| c.id == ControlId::Frame)
        .unwrap()
        .rect;
    if model.on {
        for c in &mut bar.controls {
            if c.id == ControlId::Frame {
                c.state = ControlState::Checked;
            }
        }
    }
    let fly = flyout(
        FlyoutKind::Frame(model),
        anchor,
        sized(width, height),
        scale,
        &default_style(),
    );
    (bar, fly)
}

#[test]
fn frame_button_and_tracks_fit_and_hit_at_every_scale() {
    let overlay = markup_toolbar(
        ToolbarKind::Overlay,
        100,
        Tool::Select,
        &default_style(),
        true,
        false,
        TextTools::Off,
        RecordAction::Hidden,
    );
    assert!(!overlay.controls.iter().any(|c| c.id == ControlId::Frame));
    for scale in [100, 125, 150, 175, 200] {
        let px = |d| dip_to_px(d, scale);
        for (w, h) in [(402., 350.), (780., 490.), (1160., 680.)] {
            for look in 0..5 {
                let model = FramePanel {
                    on: true,
                    look,
                    swatch: 5,
                    shape: [52, 12, 55, 0],
                    ..FramePanel::default()
                };
                let (bar, fly) = panel(scale, px(w), px(h), model);
                let main = bar
                    .controls
                    .iter()
                    .find(|c| c.id == ControlId::Frame)
                    .unwrap();
                assert!(crate::controls::paint::has_flyout(main.id));
                assert_eq!(main.state, ControlState::Checked);
                assert_eq!(bar.next_focus(Some(main.id), false), ControlId::Zoom);
                assert!(
                    fly.rect.left >= 0
                        && fly.rect.top >= 0
                        && fly.rect.right <= px(w)
                        && fly.rect.bottom <= px(h)
                );
                for (i, c) in fly.controls.iter().enumerate() {
                    let r = c.rect;
                    assert_eq!(r.intersect(&fly.rect), Some(r));
                    assert_eq!(
                        fly.hit(Point {
                            x: (r.left + r.right) / 2,
                            y: (r.top + r.bottom) / 2
                        }),
                        Some(c.id)
                    );
                    assert!(
                        fly.controls[..i]
                            .iter()
                            .all(|other| r.intersect(&other.rect).is_none())
                    );
                    if let Some(s) = fly.slider_for(c.id) {
                        assert_eq!(s.value_at(r.left), 0.);
                        assert_eq!(s.value_at(r.right), s.max);
                        assert_eq!(s.step(1), (s.value + 1.).min(s.max));
                    }
                }
            }
        }
    }
}

#[test]
fn off_disables_choices_and_a_reopened_panel_uses_its_own_values() {
    let (_, fly) = panel(100, 940, 530, FramePanel::default());
    assert_eq!(
        fly.controls
            .iter()
            .filter(|c| c.state != ControlState::Disabled)
            .count(),
        1
    );
    let mut looks = crate::FlyoutLooks::new(true);
    let now = std::time::Instant::now();
    looks.update(Some(&fly), now);
    let (_, next) = panel(
        100,
        940,
        530,
        FramePanel {
            on: true,
            look: 3,
            blur: 85,
            shape: [19, 5, 12, 3],
            ..FramePanel::default()
        },
    );
    looks.update(Some(&next), now);
    assert!(looks.running(now));
    looks.set_enabled(false);
    assert!(!looks.running(now));
    let blur = next
        .slider_for(ControlId::FrameItem(FrameItem::Slider(FrameSlider::Blur)))
        .unwrap();
    assert_eq!(blur.value, 85.);
}

/// Set FACET_FRAME_PROOF to a directory with synthetic board pixels to
/// reproduce the comparison. No window, desktop access or live wallpaper.
#[test]
fn offscreen_frame_board() {
    use crate::frame::{Picture, Prepared, preview};
    use snip_draw::{
        Document,
        frame::{Background, Frame},
    };
    use snip_geometry::{
        Bitmap,
        frame::{
            Ratio, Shape,
            wallpaper::{Position, Wallpaper},
        },
    };
    use std::{fs, path::PathBuf, sync::Arc};
    let Some(dir) = std::env::var_os("FACET_FRAME_PROOF").map(PathBuf::from) else {
        return;
    };
    let read = |name: &str, w, h| {
        let mut b = Bitmap::new(Size { w, h });
        let data = fs::read(dir.join(name)).unwrap();
        assert_eq!(b.bgra.len(), data.len());
        b.bgra = data;
        b
    };
    let source = read("source0.bgra", 480, 300);
    let paper = read("wall.bgra", 960, 600);
    let monitor = sized(960, 600);
    let wallpaper =
        Arc::new(Wallpaper::new(monitor, monitor, Position::Fill, [0; 3], Some(paper)).unwrap());
    let renderer = Renderer::new(Backend::Software).unwrap();
    let foreground = renderer.image(&source).unwrap();
    let crop = sized(480, 300);
    let doc = Document::new(source.size);
    let input = Picture::Finished(&source);
    let shape = Shape {
        space: 52,
        corners: 12,
        shadow: 55,
        ratio: Ratio::Auto,
    };
    let mut report = String::new();
    for (name, background, look, swatch) in [
        ("match0", Background::Match(0), 0, 0),
        ("gradient", Background::Gradient(2), 1, 2),
        ("colour", Background::Colour(COLOURS[3]), 2, 3),
        ("custom", Background::Colour([74, 127, 181]), 2, 5),
        (
            "wall35",
            Background::Wallpaper {
                image: wallpaper.clone(),
                blur: 35,
            },
            3,
            0,
        ),
        ("none", Background::None, 4, 0),
    ] {
        let frame = Frame { shape, background };
        let prep = Prepared::new(&frame, &doc, crop, input).unwrap();
        let sheet = prep.layout();
        let edge = preview::Edge::new(sheet, shape);
        let shadow = renderer.image(&edge.bitmap().unwrap()).unwrap();
        let hue = preview::hue(&doc, sheet, input);
        let art = preview::paper(&frame.background, sheet.size(), hue, sheet.size())
            .map(|b| renderer.image(&b).unwrap());
        fs::write(
            dir.join(format!("native-{name}.bgra")),
            prep.render().unwrap().bgra,
        )
        .unwrap();
        for (theme, dark) in [("dark", true), ("light", false), ("contrast", true)] {
            crate::contrast::set((theme == "contrast").then_some(crate::contrast::NIGHT_SKY));
            for scale in [100, 150, 200] {
                if name != "match0" && (scale != 100 || theme != "dark") {
                    continue;
                }
                let model = FramePanel {
                    on: true,
                    look,
                    swatch,
                    shape: [52, 12, 55, 0],
                    blur: 35,
                    custom: [74, 127, 181],
                    hue: hue.map(|h| (10. * h).round() as u16),
                };
                let px = |d| dip_to_px(d, scale);
                let u = scale as f32 / 100.;
                let (w, h) = (px(1000.), px(542.));
                let (bar, fly) = panel(scale, w, h, model);
                let mut target = renderer
                    .offscreen(Size {
                        w: w as u32,
                        h: h as u32,
                    })
                    .unwrap();
                let mut p = target.begin().unwrap();
                let accent = if dark {
                    [247, 209, 96, 255]
                } else {
                    [184, 103, 0, 255]
                };
                p.clear(if theme == "contrast" {
                    [0, 0, 0, 255]
                } else if dark {
                    [33, 33, 33, 255]
                } else {
                    [244, 244, 244, 255]
                });
                let sheet_px = sized(px(584.), px(404.)).translate(px(25.), px(90.));
                let dest = RectF::from(sheet_px);
                let pic = RectF::from(sized(px(480.), px(300.)).translate(px(77.), px(142.)));
                crate::paint_canvas(
                    &mut p,
                    Rect {
                        left: 0,
                        top: bar.rect.bottom,
                        right: w,
                        bottom: h,
                    },
                    sheet_px,
                    dark,
                    scale,
                );
                p.clip(dest, |p| {
                    if let Some(image) = &art {
                        p.bitmap_quick(
                            image,
                            sized(image.size().w as i32, image.size().h as i32),
                            dest,
                        );
                    } else if let Background::Colour([r, g, b]) = frame.background {
                        p.fill_rect(dest, [b, g, r, 255]);
                    } else {
                        preview::checker(p, dest, sheet_px, dark, px(9.));
                    }
                    edge.paint(p, &shadow, pic, u);
                    p.clip_round_rect(pic, 12. * u, |p| p.bitmap(&foreground, crop, pic));
                });
                paint_command_row(&mut p, &bar, dark, accent, None, &Motion::SETTLED);
                paint_flyout(&mut p, &fly, dark, accent, None, &Motion::SETTLED);
                p.finish().unwrap();
                let actual = target.read_back().unwrap();
                let id = format!("{name}-{theme}-{scale}");
                fs::write(dir.join(format!("{id}.bgra")), actual.bgra).unwrap();
                report.push_str(&format!(
                    "{id} {w} {h} {} {} {} {}\n",
                    fly.rect.left, fly.rect.top, fly.rect.right, fly.rect.bottom
                ));
            }
        }
    }
    crate::contrast::set(None);
    fs::write(dir.join("fixtures.txt"), report).unwrap();
}

#[test]
fn spotlight_only_in_the_editor_with_two_independent_tracks() {
    use crate::{SpotItem, SpotPanel};
    let overlay = markup_toolbar(
        ToolbarKind::Overlay,
        100,
        Tool::Select,
        &default_style(),
        true,
        false,
        TextTools::Off,
        RecordAction::Hidden,
    );
    assert!(
        !overlay
            .controls
            .iter()
            .any(|c| c.id == ControlId::Spotlight)
    );
    for scale in [100, 125, 150, 175, 200, 225, 250] {
        let px = |d| dip_to_px(d, scale);
        for (w, h) in [(402., 350.), (720., 490.), (806., 336.), (1160., 680.)] {
            let bar = row(scale, px(w));
            let i = bar
                .controls
                .iter()
                .position(|c| c.id == ControlId::Spotlight)
                .expect("Spotlight button");
            assert_eq!(bar.controls[i + 1].id, ControlId::Frame);
            let panel = SpotPanel {
                label: "Area",
                size: Size { w: 100, h: 50 },
                count: 1,
                parts: false,
                steps: [false; 2],
                dim: 60,
                blur: 0,
            };
            let fly = flyout(
                FlyoutKind::Spotlight(panel),
                bar.controls[i].rect,
                sized(px(w), px(h)),
                scale,
                &default_style(),
            );
            assert!(fly.rect.left >= 0 && fly.rect.right <= px(w) && fly.rect.bottom <= px(h));
            assert_eq!(
                fly.rect.width(),
                px(if w < 980. { 232. } else { 266. }) as u32
            );
            let clear = fly
                .controls
                .iter()
                .find(|c| c.id == ControlId::SpotItem(SpotItem::Clear))
                .unwrap();
            assert_eq!(clear.rect.right - px(8.), fly.rect.right - px(16.));
            for (key, value, lo, hi) in [
                (SpotItem::Dim, 60., 20., 90.),
                (SpotItem::Blur, 0., 0., 100.),
            ] {
                let id = ControlId::SpotItem(key);
                let slider = fly.slider_for(id).unwrap();
                assert_eq!((slider.value, slider.min, slider.max), (value, lo, hi));
                let r = fly.controls.iter().find(|c| c.id == id).unwrap().rect;
                if fly.narrow_panel() {
                    assert!(slider.thumb.top >= r.top + px(15.));
                    assert!(slider.thumb.bottom <= r.bottom);
                }
                assert_eq!(
                    fly.hit(Point {
                        x: (r.left + r.right) / 2,
                        y: (r.top + r.bottom) / 2
                    }),
                    Some(id)
                );
            }
        }
    }
}

/// Read only synthetic pixels from the approved board when requested.
/// Use the actual flyout, command row and picture painter at each scale.
#[test]
fn offscreen_spotlight_board() {
    use crate::{SpotItem, SpotPanel, SpotlightLayer};
    use snip_draw::Document;
    use snip_geometry::Bitmap;
    use std::{fs, path::PathBuf};
    let Some(dir) = std::env::var_os("FACET_SPOT_PROOF").map(PathBuf::from) else {
        return;
    };
    let mut source = Bitmap::new(Size { w: 640, h: 470 });
    source.bgra = fs::read(dir.join("source.bgra")).unwrap();
    assert_eq!(source.bgra.len(), 640 * 470 * 4);
    let doc = Document::new(source.size);
    let crop = sized(640, 470);
    let light = sized(71, 29).translate(291, 207);
    let renderer = Renderer::new(Backend::Software).unwrap();
    let image = renderer.image(&source).unwrap();
    let mut report = String::new();
    let model = SpotPanel {
        label: "Button",
        size: Size { w: 71, h: 29 },
        count: 1,
        parts: true,
        steps: [false, true],
        dim: 60,
        blur: 0,
    };
    for (theme, dark) in [("dark", true), ("light", false), ("contrast", true)] {
        crate::contrast::set((theme == "contrast").then_some(crate::contrast::NIGHT_SKY));
        for scale in [100, 150, 200] {
            let px = |d| dip_to_px(d, scale);
            let (w, h) = (px(1000.), px(542.));
            let mut bar = row(scale, w);
            for c in &mut bar.controls {
                if c.id == ControlId::Spotlight {
                    c.state = ControlState::Checked;
                } else if c.state == ControlState::Checked {
                    c.state = ControlState::Normal;
                }
            }
            let anchor = bar
                .controls
                .iter()
                .find(|c| c.id == ControlId::Spotlight)
                .unwrap()
                .rect;
            let fly = flyout(
                FlyoutKind::Spotlight(model),
                anchor,
                sized(w, h),
                scale,
                &default_style(),
            );
            assert!(fly.slider_for(ControlId::SpotItem(SpotItem::Dim)).is_some());
            let mut target = renderer
                .offscreen(Size {
                    w: w as u32,
                    h: h as u32,
                })
                .unwrap();
            let mut p = target.begin().unwrap();
            let accent = if dark {
                [247, 209, 96, 255]
            } else {
                [184, 103, 0, 255]
            };
            p.clear(if theme == "contrast" {
                [0, 0, 0, 255]
            } else if dark {
                [33, 33, 33, 255]
            } else {
                [244, 244, 244, 255]
            });

            let shown = sized(px(640.), px(470.)).translate(px(22.), px(62.));
            crate::paint_canvas(
                &mut p,
                Rect {
                    left: 0,
                    top: bar.rect.bottom,
                    right: w,
                    bottom: h,
                },
                shown,
                dark,
                scale,
            );
            let mut layer = SpotlightLayer::default();
            layer.prepare(&mut p, &image, &doc, crop, crop, 60, 0, None);
            layer.paint(
                &mut p,
                &image,
                crop,
                shown.into(),
                &[(light.into(), 1.)],
                1.,
            );
            paint_command_row(&mut p, &bar, dark, accent, None, &Motion::SETTLED);
            paint_flyout(&mut p, &fly, dark, accent, None, &Motion::SETTLED);
            p.finish().unwrap();
            let actual = target.read_back().unwrap();
            let id = format!("spot-{theme}-{scale}");
            fs::write(dir.join(format!("{id}.bgra")), actual.bgra).unwrap();
            report.push_str(&format!(
                "{id} {w} {h} {} {} {} {}\n",
                fly.rect.left, fly.rect.top, fly.rect.right, fly.rect.bottom
            ));
        }
    }
    crate::contrast::set(None);
    fs::write(dir.join("fixtures.txt"), report).unwrap();
}
