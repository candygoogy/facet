//! The editor window's command row, canvas, crop frame and right-click menu: layout and
//! pictures. Off-screen, on the software backend.

// Test helpers outside `#[test]` functions unwrap too.
#![allow(clippy::unwrap_used)]

use crate::common::{mica, on_grey, paint_offscreen, rect, window_accent};
use snip_draw::{Tool, default_style};
use snip_geometry::{Bitmap, Rect, Size};
use snip_render::{
    Backend, Bar, Behind, ColorFormat, ControlId, ControlState, FlyoutKind, Image, Motion, Painter,
    RecordAction, Renderer, TextMenuKind, TextTools, ToolbarKind, assert_picture, command_row,
    command_row_dividers, command_row_min_width, crop_toolbar, flyout, markup_toolbar, menu_keys,
    paint_canvas, paint_command_row, paint_crop, paint_flyout, paint_picture_edge,
};

fn editor_bar(scale: u32) -> Bar {
    markup_toolbar(
        ToolbarKind::Editor,
        scale,
        Tool::Pen,
        &default_style(),
        true,
        false,
        TextTools::Hidden,
        RecordAction::Hidden,
    )
}

fn control(bar: &Bar, id: ControlId) -> Rect {
    bar.controls.iter().find(|c| c.id == id).unwrap().rect
}

/// No two buttons overlap, and they keep their order left to right.
fn in_order(bar: &Bar) -> bool {
    bar.controls
        .windows(2)
        .all(|w| w[0].rect.right <= w[1].rect.left)
}

#[test]
fn command_row_spreads_left_centre_and_right() {
    // Undo and Redo at the left edge, the tools centred, Frame, Zoom, Save
    // as, Copy and More at the right edge; 8 DIPs from the window's edges.
    for scale in [100, 150, 200] {
        let px = |dip: i32| dip * scale / 100;
        let row = command_row(&editor_bar(scale as u32), px(1200));
        assert_eq!(row.rect, rect(0, 0, px(1200), px(48)));
        assert_eq!(control(&row, ControlId::Undo).left, px(8));
        assert_eq!(control(&row, ControlId::More).right, px(1192));
        let first = control(&row, ControlId::Select);
        let pick = control(&row, ControlId::ColorPick);
        assert!(((first.left + pick.right) / 2 - px(600)).abs() <= 1);
        for c in &row.controls {
            assert_eq!((c.rect.top, c.rect.bottom), (px(4), px(44)), "{:?}", c.id);
            assert_eq!(c.rect.width(), px(40) as u32);
        }
        assert_eq!(
            row.next_focus(Some(ControlId::Frame), false),
            ControlId::Zoom
        );
        assert!(in_order(&row), "{scale}%");
    }
}

#[test]
fn a_narrow_row_keeps_its_clusters_apart() {
    let bar = editor_bar(100);
    let min = command_row_min_width(&bar);
    assert!(min > 500 && min < 800, "{min}");
    for width in [min, min + 1, min + 37, 800] {
        let row = command_row(&bar, width);
        assert!(in_order(&row), "width {width}");
        assert!(row.controls.iter().all(|c| c.rect.right <= width - 8));
        // The tools never come closer to Redo or Spotlight than a divider's room.
        assert!(control(&row, ControlId::Select).left - control(&row, ControlId::Redo).right >= 9);
        assert!(
            control(&row, ControlId::Spotlight).left - control(&row, ControlId::ColorPick).right
                >= 9
        );
    }
}

#[test]
fn narrow_editor_keeps_all_commands_when_scan_text_or_crop_opens() {
    for (scale, hidden, minimum) in [(100, 752, 799), (150, 1137, 1209), (200, 1504, 1598)] {
        assert_eq!(command_row_min_width(&editor_bar(scale)), hidden);
        let toolbar = |text| {
            markup_toolbar(
                ToolbarKind::Editor,
                scale,
                Tool::Pen,
                &default_style(),
                true,
                true,
                text,
                RecordAction::Hidden,
            )
        };
        let normal = toolbar(TextTools::Off);
        assert_eq!(command_row_min_width(&normal), minimum);
        for bar in [normal, toolbar(TextTools::On), crop_toolbar(scale)] {
            for width in [hidden, minimum, minimum + 1, command_row_min_width(&bar)] {
                let row = command_row(&bar, width);
                assert!(in_order(&row));
                assert!(
                    row.controls
                        .iter()
                        .all(|c| c.rect.left >= 0 && c.rect.right <= width)
                );
                assert!(
                    bar.controls
                        .iter()
                        .map(|c| c.id)
                        .eq(row.controls.iter().map(|c| c.id))
                );
                for c in &row.controls {
                    if c.state != ControlState::Disabled {
                        assert_eq!(row.hit(crate::common::centre(c.rect)), Some(c.id));
                    }
                }
            }
        }
    }
}

#[test]
fn dividers_split_groups_inside_clusters_only() {
    // A spread row keeps the three clusters apart without extra dividers.
    let row = command_row(&editor_bar(100), 1200);
    let lines = command_row_dividers(&row);
    assert_eq!(lines.len(), 4, "{lines:?}");
    let between = |a: ControlId, b: ControlId| {
        let (a, b) = (control(&row, a), control(&row, b));
        lines.iter().any(|l| l.left >= a.right && l.right <= b.left)
    };
    assert!(between(ControlId::Blur, ControlId::Crop));
    assert!(between(ControlId::Crop, ControlId::ColorPick));
    assert!(between(ControlId::Frame, ControlId::Zoom));
    assert!(between(ControlId::Zoom, ControlId::SaveAs));
    for l in &lines {
        assert_eq!(l.width(), 1);
        assert_eq!((l.top, l.bottom), (12, 36));
    }
}

#[test]
fn crop_row_puts_apply_and_cancel_at_the_right() {
    let row = command_row(&crop_toolbar(100), 1000);
    assert_eq!(control(&row, ControlId::CropCancel).right, 992);
    assert!(control(&row, ControlId::CropApply).right <= control(&row, ControlId::CropCancel).left);
    assert!(in_order(&row));
}

#[test]
fn right_click_menu_items_follow_what_can_be_done() {
    use ControlId::*;
    let bounds = rect(0, 0, 1000, 800);
    let anchor = rect(300, 200, 301, 201);
    let style = default_style();
    let ids = |kind| {
        let f = flyout(kind, anchor, bounds, 100, &style);
        f.controls
            .iter()
            .map(|c| (c.id, c.state))
            .collect::<Vec<_>>()
    };
    let full = ids(FlyoutKind::Context {
        delete: true,
        undo: true,
        redo: false,
    });
    assert_eq!(
        full,
        [
            (MenuCopy, ControlState::Normal),
            (MenuCopyPngFile, ControlState::Normal),
            (MenuSaveAs, ControlState::Normal),
            (MenuDelete, ControlState::Normal),
            (MenuUndo, ControlState::Normal),
            (MenuRedo, ControlState::Disabled),
        ]
    );
    let without = ids(FlyoutKind::Context {
        delete: false,
        undo: false,
        redo: true,
    });
    assert_eq!(
        without.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
        [MenuCopy, MenuCopyPngFile, MenuSaveAs, MenuUndo, MenuRedo]
    );
    // It opens with its top-left corner at the pointer, and turns back at the edges.
    let f = flyout(
        FlyoutKind::Context {
            delete: false,
            undo: true,
            redo: true,
        },
        anchor,
        bounds,
        100,
        &style,
    );
    assert_eq!((f.rect.left, f.rect.top), (300, 200));
    let corner = rect(990, 790, 991, 791);
    let f = flyout(
        FlyoutKind::Context {
            delete: false,
            undo: true,
            redo: true,
        },
        corner,
        bounds,
        100,
        &style,
    );
    assert_eq!((f.rect.right, f.rect.bottom), (990, 790));
    assert_eq!(
        f.controls
            .iter()
            .find(|c| c.id == MenuCopy)
            .unwrap()
            .tooltip,
        "Copy"
    );
}

/// Only the picture menu needs the full command width for a three-key shortcut.
#[test]
fn menus_show_their_keys() {
    let style = default_style();
    let (anchor, bounds) = (rect(300, 200, 301, 201), rect(0, 0, 1000, 800));
    let keys = |kind| {
        let f = flyout(kind, anchor, bounds, 100, &style);
        let keys: Vec<_> = f.controls.iter().map(|c| (c.id, menu_keys(c.id))).collect();
        (f.rect.right - f.rect.left, keys)
    };
    let context = FlyoutKind::Context {
        delete: true,
        undo: true,
        redo: true,
    };
    let none: &[&str] = &[];
    assert_eq!(
        keys(context),
        (
            292,
            vec![
                (ControlId::MenuCopy, &["Ctrl", "C"][..]),
                (ControlId::MenuCopyPngFile, &["Ctrl", "Shift", "C"][..]),
                (ControlId::MenuSaveAs, &["Ctrl", "S"][..]),
                (ControlId::MenuDelete, none),
                (ControlId::MenuUndo, &["Ctrl", "Z"][..]),
                (ControlId::MenuRedo, &["Ctrl", "Y"][..]),
            ]
        )
    );
    // Ctrl+S is Save as, so "Save" has no key; Pin to screen is Ctrl+T.
    assert_eq!(
        keys(FlyoutKind::More {
            save: true,
            pin: true
        }),
        (
            240,
            vec![
                (ControlId::MoreSave, none),
                (ControlId::MorePin, &["Ctrl", "T"][..]),
                (ControlId::MoreFolder, none),
                (ControlId::MoreSettings, none),
            ]
        )
    );
    let (width, text) = keys(FlyoutKind::TextMenu(TextMenuKind::Word));
    assert_eq!(width, 216);
    assert_eq!(text[0].1, ["Ctrl", "C"]);
    assert_eq!(text[1].1, ["Ctrl", "A"]);
}

/// A 300x150 picture of grey stripes at 100 %, with and without a crop.
#[test]
fn editor_pictures() {
    let r = Renderer::new(Backend::Software).unwrap();
    let image = r.image(&stripes()).unwrap();
    let size = Size { w: 720, h: 320 };
    let canvas = rect(0, 48, 720, 320);
    let picture = rect(210, 109, 510, 259);
    for (name, bar, crop) in [
        ("editor", editor_bar(100), false),
        ("editor-crop", crop_toolbar(100), true),
    ] {
        let row = command_row(&bar, 720);
        for (dark, theme) in [(true, "dark"), (false, "light")] {
            let shown = paint_offscreen(&r, size, |p| {
                p.clear(mica(dark));
                paint_canvas(p, canvas, picture, dark, 100);
                p.bitmap(&image, rect(0, 0, 300, 150), picture.into());
                paint_picture_edge(p, picture, dark, 100);
                if crop {
                    paint_crop(p, picture, rect(260, 129, 460, 229), 100);
                }
                paint_command_row(p, &row, dark, window_accent(dark), None, &Motion::SETTLED);
            });
            assert_picture(&format!("{name}-{theme}"), &shown);
        }
    }
}

#[test]
fn short_narrow_panels() {
    use snip_render::{FramePanel, SpotPanel, command_row_min_height};
    let renderer = Renderer::new(Backend::Software).unwrap();
    let row = command_row(&editor_bar(100), 806);
    let height = command_row_min_height(&row);
    let frame = |look| {
        FlyoutKind::Frame(FramePanel {
            on: true,
            look,
            swatch: 5,
            custom: [255; 3],
            blur: 100,
            shape: [100, 32, 100, 1],
            ..Default::default()
        })
    };
    let spot = FlyoutKind::Spotlight(SpotPanel {
        label: "Column header",
        size: Size { w: 65536, h: 65536 },
        count: 3,
        parts: false,
        steps: [true; 2],
        dim: 90,
        blur: 100,
    });
    let size = Size {
        w: 1024,
        h: height as u32,
    };
    let shown = paint_offscreen(&renderer, size, |p| {
        p.clear(mica(false));
        for (i, kind) in [frame(2), frame(3), frame(4), spot].into_iter().enumerate() {
            let right = (i as i32 + 1) * 256;
            let bounds = rect(right - 806, 0, right, height);
            let owner = if kind == spot {
                ControlId::Spotlight
            } else {
                ControlId::Frame
            };
            let fly = flyout(kind, control(&row, owner), bounds, 100, &default_style());
            paint_flyout(p, &fly, false, window_accent(false), None, &Motion::SETTLED);
        }
    });
    assert_picture("editor-narrow-short", &shown);
}

#[test]
fn right_click_menu_pictures() {
    let r = Renderer::new(Backend::Software).unwrap();
    let bounds = rect(0, 0, 332, 266);
    let mut f = flyout(
        FlyoutKind::Context {
            delete: true,
            undo: true,
            redo: false,
        },
        rect(20, 16, 21, 17),
        bounds,
        100,
        &default_style(),
    );
    f.controls
        .iter_mut()
        .find(|c| c.id == ControlId::MenuSaveAs)
        .unwrap()
        .state = ControlState::Hovered;
    for (dark, theme) in [(true, "dark"), (false, "light")] {
        let menu = on_grey(&r, bounds.size(), dark, |p| {
            paint_flyout(
                p,
                &f,
                dark,
                [0xff, 0xc2, 0x4c, 0xff],
                None,
                &Motion::SETTLED,
            );
        });
        assert_picture(&format!("editor-menu-{theme}"), &menu);
    }
}

/// The editor's client area at 150 % (1080 by 480 pixels): its canvas under the 72-pixel
/// command row.
const EDITOR_150: Size = Size { w: 1080, h: 480 };
const CANVAS_150: Rect = Rect {
    left: 0,
    top: 72,
    right: 1080,
    bottom: 480,
};

/// Grey stripes 20 pixels wide, 300 by 150: the editor's picture.
fn stripes() -> Bitmap {
    let mut stripes = Bitmap::new(Size { w: 300, h: 150 });
    for (i, px) in stripes.bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let v = if (i % 300) / 20 % 2 == 0 { 0xe0 } else { 0x60 };
        *px = [v, v, v, 0xff];
    }
    stripes
}

/// Paints what the editor shows under its panels at 150 %, as its window paints it for
/// their acrylic: Mica (a flat colour here), the canvas and the picture high in it, so the
/// toast lies over it; `mark` (if any) a red square drawn on it, as an edit.
fn editor_canvas_150(
    p: &mut snip_render::Painter<'_>,
    image: &snip_render::Image,
    dark: bool,
    mark: Option<Rect>,
) {
    editor_canvas_in(p, image, dark, mark, CANVAS_150);
}

/// [`editor_canvas_150`] with the canvas `canvas` (its window as wide, as low).
fn editor_canvas_in(
    p: &mut snip_render::Painter<'_>,
    image: &snip_render::Image,
    dark: bool,
    mark: Option<Rect>,
    canvas: Rect,
) {
    let picture = rect(315, 96, 765, 321);
    p.clear(if dark {
        [0x20, 0x20, 0x20, 0xff]
    } else {
        [0xf3, 0xf3, 0xf3, 0xff]
    });
    paint_canvas(p, canvas, picture, dark, 150);
    p.bitmap(
        image,
        rect(0, 0, 300, 150),
        snip_geometry::RectF::from(picture),
    );
    paint_picture_edge(p, picture, dark, 150);
    if let Some(m) = mark {
        p.fill_rect(snip_geometry::RectF::from(m), [0x30, 0x30, 0xe0, 0xff]);
    }
}

/// The editor's toast saying `says`, `ms` after it appeared, under its command row at
/// 150 %.
fn editor_toast_at(
    r: &Renderer,
    ms: u64,
    says: &'static str,
) -> Option<snip_render::BarToast<'static>> {
    let anchor = snip_render::ToastAnchor {
        bar: rect(0, 0, 1080, 72),
        side: snip_render::ToastSide::Below,
    };
    let message = snip_render::ToastMessage {
        kind: snip_render::ToastKind::Done,
        text: says,
    };
    let text = snip_render::measure_toast_text(r, says, 150).unwrap();
    let since = std::time::Duration::from_millis(ms);
    snip_render::bar_toast(anchor, message, text, CANVAS_150, 150, since, None, true)
}

/// The picture under the editor's acrylic is fixed throughout a toast or picker sequence.
fn under_panels(r: &Renderer, image: &Image, dark: bool, canvas: Rect) -> Image {
    let mut scene = r
        .offscreen(rect(0, 0, canvas.right, canvas.bottom).size())
        .unwrap();
    let mut p = scene.begin().unwrap();
    editor_canvas_in(&mut p, image, dark, None, canvas);
    p.finish().unwrap();
    scene.as_image()
}

fn behind(image: &Image) -> Behind<'_> {
    Behind {
        image,
        origin: snip_geometry::Point { x: 0, y: 0 },
    }
}

/// The toast's acrylic is made where it rests, once: its entrance's frames only move it;
/// a new picture of what is under it (an edit there) makes it again.
#[test]
fn the_editor_s_toast_blurs_the_canvas_under_it_once_while_it_moves() {
    let r = Renderer::new(Backend::Software).unwrap();
    let image = r.image(&stripes()).unwrap();
    let scene = |mark: Option<Rect>| {
        let mut s = r.offscreen(EDITOR_150).unwrap();
        let mut p = s.begin().unwrap();
        editor_canvas_150(&mut p, &image, true, mark);
        p.finish().unwrap();
        s
    };
    let backdrop = snip_render::Backdrop::new(0.0);
    let mut t = r.offscreen(EDITOR_150).unwrap();
    let frame = |t: &mut snip_render::Target, under: &snip_render::Image, ms: u64| {
        let toast = editor_toast_at(&r, ms, "File saved").unwrap();
        let behind = snip_render::Behind {
            image: under,
            origin: snip_geometry::Point { x: 0, y: 0 },
        };
        let mut p = t.begin().unwrap();
        snip_render::paint_bar_toast(&mut p, &toast, true, &backdrop, Some(behind));
        p.finish().unwrap();
        toast
    };
    let first = scene(None);
    let under = first.as_image();
    for ms in [0, 25, 75, 150, 250, 1000, 1800] {
        frame(&mut t, &under, ms);
    }
    assert_eq!(backdrop.made(), 1, "one blurred backdrop for every frame");
    assert_eq!(backdrop.shadows_made(), 1);
    // An edit under it: the window paints what is under it again; one more backdrop.
    let toast = editor_toast_at(&r, 1000, "File saved").unwrap();
    let mark = rect(
        toast.rest.left + 10,
        toast.rest.top,
        toast.rest.left + 40,
        toast.rest.top + 20,
    );
    let edited = scene(Some(mark));
    let before = t.read_back().unwrap();
    frame(&mut t, &edited.as_image(), 1000);
    assert_eq!(backdrop.made(), 2);
    assert!(
        t.read_back().unwrap() != before,
        "the edit shows through the acrylic"
    );
}

/// What making the toast's acrylic again costs at 150 % (an edit under it): painting what
/// is under it off-screen, blurring it and painting the toast once, minus that frame with
/// the acrylic kept, each read back so the graphics card has finished. On the graphics
/// card when there is one. A measurement for a person; run by hand with
/// `--features manual-benches --run-ignored only --no-capture`.
#[cfg(feature = "manual-benches")]
#[test]
#[ignore = "a measurement, printed"]
fn the_editor_s_toast_acrylic_costs_little_to_make_again() {
    let (r, backend) = match Renderer::new(Backend::Hardware) {
        Ok(r) => (r, "graphics card"),
        Err(_) => (Renderer::new(Backend::Software).unwrap(), "software"),
    };
    let image = r.image(&stripes()).unwrap();
    let toast = editor_toast_at(&r, 1000, "File saved").unwrap();
    // As the window does: where it rests, grown by the blur's reach (90 DIPs).
    let reach = snip_geometry::dip_to_px(90.0, 150);
    let area = Rect {
        left: (toast.rest.left - reach).max(0),
        top: (toast.rest.top - reach).max(0),
        right: (toast.rest.right + reach).min(1080),
        bottom: (toast.rest.bottom + reach).min(480),
    };
    let backdrop = snip_render::Backdrop::new(0.0);
    let mut t = r.offscreen(toast.area().size()).unwrap();
    let make_scene = || {
        let mut s = r.offscreen(area.size()).unwrap();
        let mut p = s.begin().unwrap();
        p.translate(-area.left as f32, -area.top as f32, |p| {
            editor_canvas_150(p, &image, true, None);
        });
        p.finish().unwrap();
        s
    };
    let mut frame = |under: &snip_render::Image| {
        let behind = snip_render::Behind {
            image: under,
            origin: snip_geometry::Point {
                x: area.left,
                y: area.top,
            },
        };
        let at = toast.area();
        let mut p = t.begin().unwrap();
        p.translate(-at.left as f32, -at.top as f32, |p| {
            snip_render::paint_bar_toast(p, &toast, true, &backdrop, Some(behind));
        });
        p.finish().unwrap();
        t.read_back().unwrap()
    };
    let mut kept = Vec::new();
    let mut made = Vec::new();
    frame(&make_scene().as_image());
    for _ in 0..30 {
        let started = std::time::Instant::now();
        let scene = make_scene();
        frame(&scene.as_image());
        made.push(started.elapsed());
        let started = std::time::Instant::now();
        frame(&scene.as_image());
        kept.push(started.elapsed());
    }
    kept.sort();
    made.sort();
    let (kept, made) = (kept[kept.len() / 2], made[made.len() / 2]);
    eprintln!(
        "toast acrylic at 150 % ({backend}), {}x{} pixels read: a frame with it kept {:?}, \
         made again {:?}, so making it costs {:?} (medians of 30)",
        area.width(),
        area.height(),
        kept,
        made,
        made.saturating_sub(kept)
    );
    assert_eq!(backdrop.made(), 31);
}

#[test]
fn the_editor_s_toast_comes_out_from_under_its_command_row() {
    let r = Renderer::new(Backend::Software).unwrap();
    let image = r.image(&stripes()).unwrap();
    let row = command_row(&editor_bar(150), 1080);
    for (dark, theme) in [(true, "dark"), (false, "light")] {
        let under = under_panels(&r, &image, dark, CANVAS_150);
        let at = |ms| {
            let toast = editor_toast_at(&r, ms, "File saved");
            let shown = paint_offscreen(&r, EDITOR_150, |p| {
                editor_canvas_150(p, &image, dark, None);
                if let Some(toast) = &toast {
                    let backdrop = snip_render::Backdrop::new(0.0);
                    p.clip(CANVAS_150.into(), |p| {
                        snip_render::paint_bar_toast(
                            p,
                            toast,
                            dark,
                            &backdrop,
                            Some(behind(&under)),
                        );
                    });
                }
                paint_command_row(p, &row, dark, window_accent(dark), None, &Motion::SETTLED);
            });
            (shown, toast)
        };
        let (saved, toast) = at(1000);
        let toast = toast.unwrap();
        // 8 DIPs under the row, centred in the window, 40 DIPs high.
        assert_eq!(toast.rest.top, 72 + 12);
        assert!((toast.rest.left + toast.rest.right - 1080).abs() <= 1);
        assert_eq!(toast.rest.height(), 60);
        // Unseen at its start, gone after its hold: the editor as it is.
        let (start, _) = at(0);
        let (end, gone) = at(2000);
        assert!(gone.is_none());
        assert!(start == end, "{theme}");
        assert!(saved != start, "{theme}");
        // While it comes out, the command row stays whole over it.
        let (early, t) = at(25);
        assert!(t.unwrap().now().top < 72 + 6);
        let command_area = rect(0, 0, 1080, 72);
        assert!(
            early.crop(command_area) == start.crop(command_area),
            "{theme}"
        );
        assert_picture(
            &format!("editor-saved-{theme}"),
            &saved.crop(rect(0, 0, 1080, 240)).unwrap(),
        );
        if let Some(dir) = std::env::var_os("SNIP_TOAST_PREVIEWS") {
            let dir = std::path::Path::new(&dir);
            let name = format!("editor-file-saved-{theme}.png");
            snip_render::write_picture(&dir.join(name), &saved).unwrap();
        }
    }
}

/// The editor's client area at 150 % for the colour picker's pictures.
const EDITOR_PICK_150: Size = Size { w: 1080, h: 540 };

/// The editor's picker bar confirms a copy in place. Only the button changes.
#[test]
fn the_editor_picker_bar_confirms_a_copy_in_place() {
    let size = EDITOR_PICK_150;
    let client = rect(0, 0, size.w as i32, size.h as i32);
    let canvas = rect(0, 72, size.w as i32, size.h as i32);
    let r = Renderer::new(Backend::Software).unwrap();
    let image = r.image(&stripes()).unwrap();
    let bar = markup_toolbar(
        ToolbarKind::Editor,
        150,
        Tool::ColorPicker,
        &default_style(),
        true,
        false,
        TextTools::Hidden,
        RecordAction::Hidden,
    );
    let row = command_row(&bar, size.w as i32);
    let colour = [0x2c, 0xc8, 0x07, 0xff];
    for (dark, theme) in [(false, "light"), (true, "dark")] {
        let accent = window_accent(dark);
        let under = under_panels(&r, &image, dark, canvas);
        let paint = |copied: bool| {
            let mut picker =
                snip_render::editor_picker_bar(client, 150, colour, ColorFormat::Hex, true);
            let now = std::time::Instant::now();
            let mut check = snip_render::CopiedCheck::default();
            if copied {
                check.copied(ControlId::HexValue, now);
            }
            check.mark(&mut picker.controls, now);
            let bars = snip_render::Backdrop::new(0.0);
            let shown = paint_offscreen(&r, size, |p| {
                editor_canvas_in(p, &image, dark, None, canvas);
                paint_command_row(p, &row, dark, accent, None, &Motion::SETTLED);
                snip_render::paint_bar_with(
                    p,
                    &picker,
                    dark,
                    accent,
                    None,
                    &Motion::SETTLED,
                    &bars,
                    Some(behind(&under)),
                );
            });
            (shown, picker)
        };
        let (plain, bar) = paint(false);
        let (copied, _) = paint(true);
        let glyph = crate::common::copy_glyph_box(&bar, ControlId::HexValue);
        assert!(crate::common::changed_only_in(&plain, &copied, glyph) > 20);
        let c = crate::common::glyph_contrast(&copied, glyph);
        assert!(c >= 3.0, "{theme}: contrast {c}");
        let shown = copied.crop(rect(0, 0, 1080, 240)).unwrap();
        assert_picture(&format!("editor-picker-bar-copied-{theme}"), &shown);
        if let Some(dir) = std::env::var_os("SNIP_PICKER_PREVIEWS") {
            let dir = std::path::Path::new(&dir);
            let plain = plain.crop(rect(0, 0, 1080, 240)).unwrap();
            for (name, picture) in [("copy", &plain), ("check", &shown)] {
                let file = dir.join(format!("editor-{name}-{theme}.png"));
                snip_render::write_picture(&file, picture).unwrap();
            }
        }
    }
}

/// The editor's colour picker is the overlay's bar, placed under the command row: the same
/// controls, sizes, icons, tooltips and format menu, centred 8 DIPs under the row.
#[test]
fn the_editor_s_picker_bar_is_the_overlay_s_under_the_command_row() {
    for scale in [100, 150, 200] {
        let px = |dip: f32| snip_geometry::dip_to_px(dip, scale);
        let client = rect(0, 0, px(1000.0), px(600.0));
        let colour = [0x2c, 0xc8, 0x07, 0xff];
        for format in [ColorFormat::Hex, ColorFormat::Rgb] {
            let bar = snip_render::editor_picker_bar(client, scale, colour, format, true);
            let monitor = snip_geometry::Monitor {
                id: snip_geometry::MonitorId(0),
                bounds: client,
                scale_percent: scale,
                hdr: false,
            };
            let overlay = snip_render::color_picker_bar(&monitor, colour, format, true);
            let moved = overlay.translate(
                bar.rect.left - overlay.rect.left,
                bar.rect.top - overlay.rect.top,
            );
            assert_eq!(bar, moved, "{scale} % {format:?}");
            assert_eq!(bar.rect.top, px(48.0) + px(8.0));
            let centred = (bar.rect.left + bar.rect.right) / 2 - client.right / 2;
            assert!(centred.abs() <= 1, "{scale} %: {:?}", bar.rect);
        }
    }
}

// ---------- Where flyouts open in small windows ----------

/// Each flyout the command row's buttons open, with the button it hangs from.
fn row_flyouts(row: &Bar) -> Vec<(FlyoutKind, Rect)> {
    let at = |id| control(row, id);
    vec![
        (FlyoutKind::Pen, at(ControlId::Pen)),
        (FlyoutKind::Highlighter, at(ControlId::Highlighter)),
        (FlyoutKind::Eraser, at(ControlId::Eraser)),
        (
            FlyoutKind::Shapes(snip_draw::ShapeKind::Rectangle),
            at(ControlId::Shapes),
        ),
        (FlyoutKind::OutlineColors, at(ControlId::Shapes)),
        (FlyoutKind::FillColors, at(ControlId::Shapes)),
        (FlyoutKind::Blur, at(ControlId::Blur)),
        (FlyoutKind::Zoom, at(ControlId::Zoom)),
        (
            FlyoutKind::More {
                save: true,
                pin: true,
            },
            at(ControlId::More),
        ),
        (
            FlyoutKind::Redact {
                emails: true,
                phones: false,
            },
            at(ControlId::RedactOptions),
        ),
    ]
}

fn text_row(scale: u32, width: i32) -> Bar {
    let bar = markup_toolbar(
        ToolbarKind::Editor,
        scale,
        Tool::Pen,
        &default_style(),
        true,
        false,
        TextTools::On,
        RecordAction::Hidden,
    );
    command_row(&bar, width)
}

/// In a small editor window a flyout used to sit oddly. One rule
/// places them all: under the button, inside the window 8 DIPs from its edges, never over
/// the button, at every window size the editor allows (its lowest is
/// [`command_row_min_height`], its narrowest [`command_row_min_width`]), the last button's
/// menu lined up with the window's right margin. The colour picker's bar fits there too,
/// under the row, with its format menu or its toast under it.
#[test]
fn every_flyout_of_the_command_row_fits_small_windows_under_its_button() {
    for scale in [100, 150, 200] {
        let px = |dip: f32| snip_geometry::dip_to_px(dip, scale);
        let narrowest = command_row_min_width(&text_row(scale, 4000));
        let lowest = snip_render::command_row_min_height(&text_row(scale, 4000));
        // The tallest: the pen's flyout (280 DIPs) under its button (to 44 DIPs), and the
        // margin; the colour picker's bar and its toast need far less.
        if scale == 100 {
            assert_eq!(lowest, 44 + 4 + 280 + 8);
        }
        for (w, h) in [
            (narrowest, lowest),
            (narrowest + 37, lowest + 11),
            (px(1100.0), lowest),
            (px(1600.0), px(900.0)),
        ] {
            let row = text_row(scale, w);
            let window = rect(0, 0, w, h);
            let inner = rect(px(8.0), 0, w - px(8.0), h - px(8.0));
            for (kind, button) in row_flyouts(&row) {
                let f = flyout(kind, button, window, scale, &default_style());
                let case = format!("{kind:?} at {scale} % in {w} x {h}: {:?}", f.rect);
                assert!(crate::common::inside(f.rect, inner), "{case}");
                assert_eq!(f.rect.top, button.bottom + px(4.0), "{case}");
                assert!(f.below, "{case}");
                let centred = (f.rect.left + f.rect.right) / 2 - (button.left + button.right) / 2;
                // Centred on its button unless that would cross the margin.
                if f.rect.left > inner.left && f.rect.right < inner.right {
                    assert!(centred.abs() <= 1, "{case}");
                }
            }
            // The last button's menu ends at the window's right margin, under it.
            let more = control(&row, ControlId::More);
            let f = flyout(
                FlyoutKind::More {
                    save: true,
                    pin: true,
                },
                more,
                window,
                scale,
                &default_style(),
            );
            assert_eq!(f.rect.right, w - px(8.0));
            assert_eq!(more.right, w - px(8.0));
            // The colour picker's bar, the widest format's, 8 DIPs under the row; its menu
            // and its toast under it.
            let picker = snip_render::editor_picker_bar(
                window,
                scale,
                [0x2c, 0xc8, 0x07, 0xff],
                ColorFormat::Rgb,
                true,
            );
            let case = format!("picker at {scale} % in {w} x {h}: {:?}", picker.rect);
            assert!(crate::common::inside(picker.rect, inner), "{case}");
            assert!(crate::common::inside(picker.menu.rect, inner), "{case}");
            assert_eq!(picker.rect.top, px(48.0) + px(8.0), "{case}");
            let toast = picker.rect.bottom + px(8.0) + px(40.0);
            assert!(toast <= inner.bottom, "{case}");
        }
        // The narrowest window still holds the widest flyout (the blur's) with its margins.
        let blur = flyout(
            FlyoutKind::Blur,
            rect(0, 0, 40, 40),
            rect(-5000, 0, 5000, 5000),
            scale,
            &default_style(),
        );
        assert!(
            blur.rect.width() as i32 + 2 * px(8.0) <= narrowest,
            "{scale}"
        );
    }
}

/// The shared rule where a flyout cannot keep its margins: one about as wide as the window
/// is centred in it; one wider starts at its left edge; one too tall for either side of its
/// button goes on the side with more room, moved in to lie inside; one that fits only above
/// opens above.
#[test]
fn a_flyout_wider_or_taller_than_its_room_still_starts_inside() {
    let style = default_style();
    let kind = FlyoutKind::Pen;
    let button = rect(100, 4, 140, 44);
    let free = flyout(kind, button, rect(-5000, 0, 5000, 5000), 100, &style).rect;
    let (w, h) = (free.width() as i32, free.height() as i32);
    let f = flyout(kind, button, rect(0, 0, w + 6, 600), 100, &style);
    assert_eq!(
        (f.rect.left, f.rect.right),
        (3, w + 3),
        "centred: no room for margins"
    );
    let f = flyout(kind, button, rect(0, 0, w - 50, 600), 100, &style);
    assert_eq!(f.rect.left, 0, "wider than the window: its start shows");
    // Too tall for under the button or over it: under (more room), moved up to fit.
    let f = flyout(kind, button, rect(0, 0, 600, h + 16), 100, &style);
    assert_eq!(f.rect.bottom, h + 8);
    assert!(f.rect.top >= 8);
    // Taller than the window itself: its top stays inside.
    let f = flyout(kind, button, rect(0, 0, 600, h - 44), 100, &style);
    assert_eq!(f.rect.top, 0);
    // A button low in the window: above it when it fits there with its margin.
    let low = rect(100, 520, 140, 560);
    let f = flyout(kind, low, rect(0, 0, 600, 600), 100, &style);
    assert_eq!(f.rect.bottom, low.top - 4);
    assert!(!f.below);
    // A menu at the pointer by the right and bottom edges turns there, and stays inside the
    // margin.
    let menu = FlyoutKind::Context {
        delete: true,
        undo: true,
        redo: true,
    };
    let f = flyout(
        menu,
        rect(595, 300, 596, 301),
        rect(0, 0, 600, 600),
        100,
        &style,
    );
    assert_eq!((f.rect.right, f.rect.top), (592, 300));
    let f = flyout(
        menu,
        rect(300, 598, 301, 599),
        rect(0, 0, 600, 600),
        100,
        &style,
    );
    assert_eq!((f.rect.left, f.rect.bottom), (300, 592));
}

fn toast_picture(r: &Renderer, draw: impl FnOnce(&mut Painter<'_>)) -> Bitmap {
    paint_offscreen(r, EDITOR_150, |p| {
        p.clear(mica(true));
        draw(p);
    })
}

/// The old words and their replacement cross-fade in one panel.
#[test]
fn a_bar_toast_replacing_another_cross_fades_its_content() {
    let r = Renderer::new(Backend::Software).unwrap();
    let old = editor_toast_at(&r, 1000, "Copied to clipboard").unwrap();
    let new = editor_toast_at(&r, 1000, "File saved").unwrap();
    let backdrop = snip_render::Backdrop::new(0.0);
    let alone = toast_picture(&r, |p| {
        snip_render::paint_bar_toast(p, &new, true, &backdrop, None)
    });
    let at = |k: f32| {
        toast_picture(&r, |p| {
            snip_render::paint_bar_toast_replacing(p, &old, &new, k, true, &backdrop)
        })
    };
    assert!(at(1.0) == alone, "over, only the newer toast shows");
    let start = at(0.0);
    assert!(start != alone, "at the start, the old words show");
    let mid = at(0.5);
    assert!(mid != start && mid != alone, "midway, both fade");
}

/// A toast fading in paints as the whole toast blended over the canvas at its opacity: its
/// fade's layer, made no larger than the toast and its shadow, loses none of it.
#[test]
fn a_fading_bar_toast_paints_as_the_whole_toast_at_its_opacity() {
    let r = Renderer::new(Backend::Software).unwrap();
    let toast = editor_toast_at(&r, 60, "Copied to clipboard").unwrap();
    assert!(toast.opacity > 0 && toast.opacity < 255 && toast.offset != 0);
    let backdrop = snip_render::Backdrop::new(0.0);
    let fading = toast_picture(&r, |p| {
        snip_render::paint_bar_toast(p, &toast, true, &backdrop, None)
    });
    let whole = toast_picture(&r, |p| {
        p.translate(0.0, toast.offset as f32, |p| {
            p.opacity(f32::from(toast.opacity) / 255.0, |p| {
                snip_render::paint_bar_toast(p, &toast.at_rest(), true, &backdrop, None);
            });
        });
    });
    assert!(fading == whole);
}
