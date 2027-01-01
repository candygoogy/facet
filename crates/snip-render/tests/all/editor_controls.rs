//! The editor window's command row, canvas, crop frame and right-click menu: layout and
//! pictures. Off-screen, on the software backend.

// Test helpers outside `#[test]` functions unwrap too.

use crate::common::{control_rect, mica, on_grey, paint_offscreen, rect, window_accent};
use snip_draw::{Tool, default_style};
use snip_geometry::{Bitmap, Rect, Size};
use snip_render::{
    Backend, Bar, Behind, ColorFormat, ControlId, ControlState, CropLook, FlyoutKind, Image,
    Motion, Painter, RecordAction, Renderer, TextMenuKind, TextTools, ToolbarKind, assert_picture,
    command_row, command_row_min_width, crop_toolbar, flyout, markup_toolbar, menu_keys,
    paint_canvas_faded, paint_command_row, paint_crop_with, paint_flyout, paint_picture_edge_faded,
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
        assert_eq!(control_rect(&row, ControlId::Undo).left, px(8));
        assert_eq!(control_rect(&row, ControlId::More).right, px(1192));
        let first = control_rect(&row, ControlId::Select);
        let pick = control_rect(&row, ControlId::ColorPick);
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
fn crop_row_puts_apply_and_cancel_at_the_right() {
    let row = command_row(&crop_toolbar(100), 1000);
    assert_eq!(control_rect(&row, ControlId::CropCancel).right, 992);
    assert!(
        control_rect(&row, ControlId::CropApply).right
            <= control_rect(&row, ControlId::CropCancel).left
    );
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
                paint_canvas_faded(p, canvas, picture, 1.0, dark, 100);
                p.bitmap(&image, rect(0, 0, 300, 150), picture.into());
                paint_picture_edge_faded(p, picture, 1.0, 100);
                if crop {
                    paint_crop_with(p, picture, rect(260, 129, 460, 229), 100, CropLook::IN);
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
            let fly = flyout(
                kind,
                control_rect(&row, owner),
                bounds,
                100,
                &default_style(),
            );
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
/// The window is as wide as `canvas` and ends at its bottom edge.
fn editor_canvas_in(
    p: &mut snip_render::Painter<'_>,
    image: &snip_render::Image,
    dark: bool,
    mark: Option<Rect>,
    canvas: Rect,
) {
    let picture = rect(315, 96, 765, 321);
    p.clear(mica(dark));
    paint_canvas_faded(p, canvas, picture, 1.0, dark, 150);
    p.bitmap(
        image,
        rect(0, 0, 300, 150),
        snip_geometry::RectF::from(picture),
    );
    paint_picture_edge_faded(p, picture, 1.0, 150);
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

/// The editor's client area at 150 % for the colour picker's pictures.
const EDITOR_PICK_150: Size = Size { w: 1080, h: 540 };

// ---------- Where flyouts open in small windows ----------

/// Each flyout the command row's buttons open, with the button it hangs from.
fn row_flyouts(row: &Bar) -> Vec<(FlyoutKind, Rect)> {
    let at = |id| control_rect(row, id);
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
