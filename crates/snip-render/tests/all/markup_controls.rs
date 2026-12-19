//! The markup toolbar, its flyouts, the slider and tooltips: layout and pictures.
//! Off-screen, on the software backend.

// Test helpers outside `#[test]` functions unwrap too.
#![allow(clippy::unwrap_used)]

use crate::common::{default_accent, ids, inside, rect, write_readme_still};
use snip_draw::{BlurToolLook, PALETTE, ShapeKind, Tool, default_style};
use snip_geometry::{Mode, Monitor, MonitorId, Point, Rect, Size};
use snip_render::{
    Backend, Bar, ControlId, ControlState, FlyoutKind, Motion, RecordAction, Renderer,
    START_OVER_HINT, TextTools, ToolbarKind, assert_picture, capture_bar, crop_toolbar, flyout,
    flyout_offset, hint_beside, hint_text_width, markup_toolbar, paint_bar, paint_flyout,
    paint_tooltip, tooltip_above, tooltip_for,
};

use snip_render::{Backdrop, Behind, paint_flyout_with, paint_tooltip_with};

fn state(bar: &Bar, id: ControlId) -> ControlState {
    bar.controls.iter().find(|c| c.id == id).unwrap().state
}

fn toolbar(kind: ToolbarKind, tool: Tool, undo: bool, redo: bool) -> Bar {
    markup_toolbar(
        kind,
        100,
        tool,
        &default_style(),
        undo,
        redo,
        TextTools::Hidden,
        RecordAction::Hidden,
    )
}

#[test]
fn overlay_toolbar_order() {
    use ControlId::*;
    let bar = toolbar(ToolbarKind::Overlay, Tool::Select, true, true);
    assert_eq!(
        ids(&bar),
        [
            Select,
            Pen,
            Highlighter,
            Eraser,
            Shapes,
            AddText,
            Blur,
            Undo,
            Redo,
            Pin,
            Copy,
            Save,
            Discard
        ]
    );
    assert_eq!((bar.rect.left, bar.rect.top), (0, 0));
}

#[test]
fn editor_toolbar_order() {
    use ControlId::*;
    let bar = toolbar(ToolbarKind::Editor, Tool::Select, true, true);
    assert_eq!(
        ids(&bar),
        [
            Undo,
            Redo,
            Select,
            Pen,
            Highlighter,
            Eraser,
            Shapes,
            AddText,
            Blur,
            Crop,
            ColorPick,
            Zoom,
            SaveAs,
            Copy,
            More
        ]
    );
}

#[test]
fn text_button_fits_both_bars_with_and_without_ocr() {
    use ControlId::*;
    use snip_render::{command_row, command_row_min_width};

    for scale in [100, 125, 150, 175, 200, 250, 300] {
        for kind in [ToolbarKind::Overlay, ToolbarKind::Editor] {
            for ocr in [TextTools::Hidden, TextTools::Off, TextTools::On] {
                let bar = markup_toolbar(
                    kind,
                    scale,
                    Tool::Text,
                    &default_style(),
                    true,
                    true,
                    ocr,
                    RecordAction::Available,
                );
                let bar = match kind {
                    ToolbarKind::Editor => command_row(&bar, command_row_min_width(&bar)),
                    ToolbarKind::Overlay => bar,
                };
                assert!(bar.controls.iter().all(|c| inside(c.rect, bar.rect)));
                assert!(
                    bar.controls
                        .windows(2)
                        .all(|w| w[0].rect.right < w[1].rect.left)
                );
                let button = anchor_of(&bar, AddText);
                assert_eq!(bar.hit(crate::common::centre(button)), Some(AddText));
                assert_eq!(button.width(), anchor_of(&bar, Pen).width());
                assert_eq!(
                    button.left - anchor_of(&bar, Shapes).right,
                    anchor_of(&bar, Blur).left - button.right
                );
            }
        }
    }
}

#[test]
fn crop_toolbar_disables_the_tools() {
    let bar = crop_toolbar(100);
    assert_eq!(state(&bar, ControlId::AddText), ControlState::Disabled);
    for c in &bar.controls {
        match c.id {
            ControlId::CropApply | ControlId::CropCancel => {
                assert_eq!(c.state, ControlState::Normal)
            }
            _ => assert_eq!(c.state, ControlState::Disabled, "{:?}", c.id),
        }
    }
    let n = bar.controls.len();
    assert_eq!(
        ids(&bar)[n - 2..],
        [ControlId::CropApply, ControlId::CropCancel]
    );
}

#[test]
fn undo_disabled_when_nothing_to_undo() {
    let bar = toolbar(ToolbarKind::Overlay, Tool::Pen, false, true);
    assert_eq!(state(&bar, ControlId::Undo), ControlState::Disabled);
    assert_eq!(state(&bar, ControlId::Redo), ControlState::Normal);
}

#[test]
fn the_active_tool_is_checked_and_inks_show_their_colour() {
    use ControlId as C;
    for kind in [ToolbarKind::Overlay, ToolbarKind::Editor] {
        for (tool, checked, other) in [
            (Tool::Select, C::Select, C::Pen),
            (Tool::Pen, C::Pen, C::Select),
            (Tool::Text, C::AddText, C::Shapes),
            (Tool::Blur, C::Blur, C::Shapes),
            (Tool::Shape(ShapeKind::Arrow), C::Shapes, C::Pen),
        ] {
            let bar = toolbar(kind, tool, true, true);
            assert_eq!(
                state(&bar, checked),
                ControlState::Checked,
                "{kind:?} {tool:?}"
            );
            assert_eq!(
                state(&bar, other),
                ControlState::Normal,
                "{kind:?} {tool:?}"
            );
        }
    }
    let bar = toolbar(
        ToolbarKind::Overlay,
        Tool::Shape(ShapeKind::Arrow),
        true,
        true,
    );
    let s = default_style();
    let ink = |id| bar.ink.iter().find(|(i, _)| *i == id).map(|(_, c)| *c);
    assert_eq!(
        ink(ControlId::Pen),
        Some([s.pen.0.b, s.pen.0.g, s.pen.0.r, 255])
    );
    assert!(ink(ControlId::Highlighter).is_some());
}

fn anchor_of(bar: &Bar, id: ControlId) -> Rect {
    bar.controls.iter().find(|c| c.id == id).unwrap().rect
}

#[test]
fn flyout_stays_inside_its_bounds() {
    let bounds = rect(0, 0, 800, 600);
    let corner = rect(760, 560, 800, 600);
    for kind in [
        FlyoutKind::Pen,
        FlyoutKind::Shapes(ShapeKind::Oval),
        FlyoutKind::Eraser,
        FlyoutKind::FillColors,
    ] {
        let f = flyout(kind, corner, bounds, 100, &default_style());
        assert!(inside(f.rect, bounds), "{kind:?} {:?}", f.rect);
        assert!(
            f.rect.bottom <= corner.top,
            "{kind:?} goes above when below is full"
        );
    }
}

#[test]
fn flyout_opens_below_its_button_when_there_is_room() {
    let bar = toolbar(ToolbarKind::Overlay, Tool::Pen, true, true);
    let pen = anchor_of(&bar, ControlId::Pen).translate(300, 100);
    let f = flyout(
        FlyoutKind::Pen,
        pen,
        rect(0, 0, 1600, 900),
        100,
        &default_style(),
    );
    assert!(f.rect.top >= pen.bottom);
    assert!(inside(f.slider.unwrap().track, f.rect));
    assert_eq!(f.swatches.len(), 30);
}

#[test]
fn pen_flyout_marks_the_current_colour() {
    let style = default_style();
    let f = flyout(
        FlyoutKind::Pen,
        rect(100, 100, 140, 140),
        rect(0, 0, 1000, 800),
        100,
        &style,
    );
    let red = PALETTE.iter().position(|n| n.name == "Red").unwrap() as u8;
    let checked: Vec<_> = f
        .controls
        .iter()
        .filter(|c| c.state == ControlState::Checked)
        .map(|c| c.id)
        .collect();
    assert_eq!(checked, [ControlId::Swatch(red)]);
}

#[test]
fn fill_colours_offer_transparent() {
    let f = flyout(
        FlyoutKind::FillColors,
        rect(100, 100, 140, 140),
        rect(0, 0, 1000, 800),
        100,
        &default_style(),
    );
    assert_eq!(f.swatches.len(), 31);
    assert!(
        f.swatches
            .iter()
            .any(|(id, _, _)| *id == ControlId::Swatch(30))
    );
    // The default fill is none: Transparent is the checked one.
    let checked = f
        .controls
        .iter()
        .find(|c| c.state == ControlState::Checked)
        .map(|c| c.id);
    assert_eq!(checked, Some(ControlId::Swatch(30)));
}

#[test]
fn slider_maps_ends_and_middle() {
    let f = flyout(
        FlyoutKind::Pen,
        rect(100, 100, 140, 140),
        rect(0, 0, 1000, 800),
        100,
        &default_style(),
    );
    let s = f.slider.unwrap();
    assert_eq!((s.min, s.max, s.value), (1.0, 12.0, 4.0));
    assert_eq!(s.value_at(s.track.left), s.min);
    assert_eq!(s.value_at(s.track.right), s.max);
    assert_eq!(s.value_at(s.track.left - 50), s.min);
    let mid = s.value_at((s.track.left + s.track.right) / 2);
    assert!((mid - 6.5).abs() <= 0.5, "{mid}");
}

#[test]
fn slider_keyboard_step_clamps() {
    let f = flyout(
        FlyoutKind::Highlighter,
        rect(100, 100, 140, 140),
        rect(0, 0, 1000, 800),
        100,
        &default_style(),
    );
    let mut s = f.slider.unwrap();
    assert_eq!((s.min, s.max), (8.0, 40.0));
    assert_eq!(s.step(1), 17.0);
    s.value = s.max;
    assert_eq!(s.step(1), s.max);
    s.value = s.min;
    assert_eq!(s.step(-3), s.min);
}

#[test]
fn click_during_flyout_opening_hits_the_final_layout() {
    // Opening only changes painting: the layout hit-tested is the final one from the start.
    let f = flyout(
        FlyoutKind::Pen,
        rect(100, 100, 140, 140),
        rect(0, 0, 1000, 800),
        100,
        &default_style(),
    );
    let (id, _, r) = f.swatches[7];
    let centre = Point {
        x: (r.left + r.right) / 2,
        y: (r.top + r.bottom) / 2,
    };
    assert_eq!(f.hit(centre), Some(id));
    let t = f.slider.unwrap().track;
    assert_eq!(
        f.hit(Point {
            x: (t.left + t.right) / 2,
            y: (t.top + t.bottom) / 2
        }),
        Some(ControlId::Thickness)
    );
}

#[test]
fn shapes_flyout_marks_the_current_shape() {
    let f = flyout(
        FlyoutKind::Shapes(ShapeKind::Oval),
        rect(100, 100, 140, 140),
        rect(0, 0, 1000, 800),
        100,
        &default_style(),
    );
    let ids: Vec<_> = f.controls.iter().map(|c| c.id).collect();
    for id in [
        ControlId::ShapeRectangle,
        ControlId::ShapeOval,
        ControlId::ShapeLine,
        ControlId::ShapeArrow,
        ControlId::OutlineColor,
        ControlId::FillColor,
    ] {
        assert!(ids.contains(&id), "{id:?}");
    }
    assert!(f.slider.is_some());
}

#[test]
fn blur_flyout_marks_the_current_look_and_sets_the_intensity() {
    let mut style = default_style();
    style.blur.look = BlurToolLook::Pixelate;
    style.blur.pixel_strength = 3;
    style.blur.blur_strength = 8;
    let f = flyout(
        FlyoutKind::Blur,
        rect(100, 100, 140, 140),
        rect(0, 0, 1000, 800),
        100,
        &style,
    );
    let look = |id| f.controls.iter().find(|c| c.id == id).unwrap().state;
    assert_eq!(look(ControlId::BlurLookPixelate), ControlState::Checked);
    assert_eq!(look(ControlId::BlurLookBlur), ControlState::Normal);
    let s = f.slider.unwrap();
    assert_eq!((s.min, s.max, s.value), (1.0, 10.0, 3.0));
    assert_eq!(s.value_at(s.track.right + 50), 10.0);
    let t = s.thumb;
    assert_eq!(
        f.hit(Point {
            x: (t.left + t.right) / 2,
            y: (t.top + t.bottom) / 2
        }),
        Some(ControlId::BlurStrength)
    );
    assert!(f.rect.top >= 140);
    // Blur shows its own strength.
    style.blur.look = BlurToolLook::Blur;
    let f = flyout(
        FlyoutKind::Blur,
        rect(100, 100, 140, 140),
        rect(0, 0, 1000, 800),
        100,
        &style,
    );
    assert_eq!(f.slider.unwrap().value, 8.0);
}

#[test]
fn black_box_flyout_has_three_looks_and_no_slider() {
    let mut style = default_style();
    style.blur.look = BlurToolLook::BlackBox;
    let f = flyout(
        FlyoutKind::Blur,
        rect(100, 100, 140, 140),
        rect(0, 0, 1000, 800),
        100,
        &style,
    );
    let looks: Vec<(ControlId, ControlState)> =
        f.controls.iter().map(|c| (c.id, c.state)).collect();
    assert_eq!(
        looks,
        [
            (ControlId::BlurLookBlur, ControlState::Normal),
            (ControlId::BlurLookPixelate, ControlState::Normal),
            (ControlId::BlurLookBlackBox, ControlState::Checked),
        ]
    );
    assert!(f.slider.is_none());
}

#[test]
fn tooltip_stays_inside_the_bounds() {
    let bar = toolbar(ToolbarKind::Overlay, Tool::Pen, true, true);
    let bounds = rect(0, 0, bar.rect.right, bar.rect.bottom + 4);
    let t = tooltip_for(&bar, ControlId::Discard, bounds).unwrap();
    assert!(inside(t.rect, bounds), "{:?}", t.rect);
    let t = tooltip_for(&bar, ControlId::Undo, rect(0, 0, 2000, 2000)).unwrap();
    let undo = anchor_of(&bar, ControlId::Undo);
    assert_eq!(t.rect.top, undo.bottom + 6);
}

/// A bar button's tooltip is WinUI's ToolTip around its measured text: 9 DIP of padding
/// and a 1-DIP border each side, 32 DIP high (6 + 16 + 8 and the border); a time over the
/// timeline keeps one width whatever its digits.
#[test]
fn a_tooltip_hugs_its_measured_text() {
    let bar = toolbar(ToolbarKind::Overlay, Tool::Pen, true, true);
    let big = rect(-5000, -5000, 5000, 5000);
    let t = tooltip_for(&bar, ControlId::Undo, big).unwrap();
    let r = Renderer::new(Backend::Software).unwrap();
    let text = hint_text_width(&r, &t.text, 100).unwrap().ceil() as i32;
    assert_eq!(t.rect.right - t.rect.left, text + 20, "{:?}", t.text);
    assert_eq!(t.rect.bottom - t.rect.top, 32);

    let width = |s: &'static str| {
        let t = tooltip_above(s, 500, (300, 320), 100, big);
        t.rect.right - t.rect.left
    };
    assert_eq!(width("0:11.11"), width("0:18.40"));
}

#[test]
fn tooltip_texts_match_the_reference() {
    let m = Monitor {
        id: MonitorId(1),
        bounds: rect(0, 0, 1600, 900),
        scale_percent: 100,
        hdr: false,
    };
    let cap = capture_bar(&m, Mode::Rectangle, true, false, false, false);
    let big = rect(-5000, -5000, 5000, 5000);
    let text = |bar: &Bar, id| tooltip_for(bar, id, big).unwrap().text;
    assert_eq!(text(&cap, ControlId::ModeMenu), "Screenshot area");
    assert_eq!(
        text(&cap, ControlId::QuickMarkup),
        "Quick mark-up (Ctrl + E)"
    );
    assert_eq!(text(&cap, ControlId::Close), "Close (Esc)");
    let bar = toolbar(ToolbarKind::Overlay, Tool::Pen, true, true);
    assert_eq!(text(&bar, ControlId::Undo), "Undo (Ctrl + Z)");
    assert_eq!(text(&bar, ControlId::Redo), "Redo (Ctrl + Y)");
    assert_eq!(text(&bar, ControlId::Copy), "Copy (Ctrl + C)");
    assert_eq!(text(&bar, ControlId::Shapes), "Shapes");
    assert_eq!(text(&bar, ControlId::AddText), "Add text");
    assert_eq!(text(&bar, ControlId::Blur), "Blur (Ctrl + U)");
    assert_eq!(text(&bar, ControlId::Select), "Select (Ctrl + W)");
}

/// Both bars with Select chosen, on a mid-grey.
fn select_button_picture(dark: bool) -> snip_geometry::Bitmap {
    let r = Renderer::new(Backend::Software).unwrap();
    let size = Size { w: 720, h: 120 };
    let mut t = r.offscreen(size).unwrap();
    let accent = [0xd4, 0x78, 0x00, 0xff];
    let over = toolbar(ToolbarKind::Overlay, Tool::Select, true, false).translate(8, 8);
    let ed = toolbar(ToolbarKind::Editor, Tool::Select, false, true).translate(8, 64);
    let mut p = t.begin().unwrap();
    p.clear(if dark {
        [0x40, 0x40, 0x40, 0xff]
    } else {
        [0xc0, 0xc0, 0xc0, 0xff]
    });
    paint_bar(&mut p, &over, dark, accent, None);
    paint_bar(&mut p, &ed, dark, accent, None);
    p.finish().unwrap();
    t.read_back().unwrap()
}

#[test]
fn select_button_picture_dark_and_light() {
    assert_picture("select-button-dark", &select_button_picture(true));
    assert_picture("select-button-light", &select_button_picture(false));
}

/// The overlay toolbar with the pen flyout open, the editor toolbar with the shapes flyout,
/// and a tooltip, on a mid-grey, in one theme at one scale.
fn controls_picture(dark: bool, scale: u32) -> snip_geometry::Bitmap {
    let r = Renderer::new(Backend::Software).unwrap();
    let px = |dip: i32| dip * scale as i32 / 100;
    let size = Size {
        w: px(720) as u32,
        h: px(420) as u32,
    };
    let mut t = r.offscreen(size).unwrap();
    let accent = [0xd4, 0x78, 0x00, 0xff];
    let style = default_style();
    let bounds = rect(0, 0, size.w as i32, size.h as i32);
    let over = markup_toolbar(
        ToolbarKind::Overlay,
        scale,
        Tool::Pen,
        &style,
        true,
        false,
        TextTools::Hidden,
        RecordAction::Hidden,
    )
    .translate(px(8), px(8));
    let ed = markup_toolbar(
        ToolbarKind::Editor,
        scale,
        Tool::Shape(ShapeKind::Oval),
        &style,
        true,
        true,
        TextTools::Hidden,
        RecordAction::Hidden,
    )
    .translate(px(8), px(80));
    let pen = flyout(
        FlyoutKind::Pen,
        anchor_of(&over, ControlId::Pen),
        bounds,
        scale,
        &style,
    );
    let shapes = flyout(
        FlyoutKind::Shapes(ShapeKind::Oval),
        anchor_of(&ed, ControlId::Shapes),
        bounds,
        scale,
        &style,
    );
    let tip = tooltip_for(&ed, ControlId::Undo, bounds).unwrap();
    let mut p = t.begin().unwrap();
    p.clear(if dark {
        [0x40, 0x40, 0x40, 0xff]
    } else {
        [0xc0, 0xc0, 0xc0, 0xff]
    });
    paint_bar(&mut p, &over, dark, accent, None);
    paint_bar(&mut p, &ed, dark, accent, Some(ControlId::Redo));
    paint_flyout(&mut p, &pen, dark, accent, None, &Motion::SETTLED);
    paint_flyout(&mut p, &shapes, dark, accent, None, &Motion::SETTLED);
    paint_tooltip(&mut p, &tip, dark, scale, 1.0);
    p.finish().unwrap();
    t.read_back().unwrap()
}

#[test]
fn toolbar_and_flyout_pictures() {
    for (dark, theme) in [(true, "dark"), (false, "light")] {
        for scale in [100, 150] {
            assert_picture(
                &format!("markup-{theme}-{scale}"),
                &controls_picture(dark, scale),
            );
        }
    }
}

/// The overlay toolbar with Blur active and its flyout open, on a mid-grey.
fn blur_flyout_picture(dark: bool, look: BlurToolLook) -> snip_geometry::Bitmap {
    let r = Renderer::new(Backend::Software).unwrap();
    let size = Size { w: 600, h: 260 };
    let mut t = r.offscreen(size).unwrap();
    let accent = [0xd4, 0x78, 0x00, 0xff];
    let mut style = default_style();
    style.blur.look = look;
    let bounds = rect(0, 0, size.w as i32, size.h as i32);
    let bar = markup_toolbar(
        ToolbarKind::Overlay,
        100,
        Tool::Blur,
        &style,
        true,
        false,
        TextTools::Hidden,
        RecordAction::Hidden,
    )
    .translate(8, 8);
    let f = flyout(
        FlyoutKind::Blur,
        anchor_of(&bar, ControlId::Blur),
        bounds,
        100,
        &style,
    );
    let mut p = t.begin().unwrap();
    p.clear(if dark {
        [0x40, 0x40, 0x40, 0xff]
    } else {
        [0xc0, 0xc0, 0xc0, 0xff]
    });
    paint_bar(&mut p, &bar, dark, accent, None);
    paint_flyout(&mut p, &f, dark, accent, None, &Motion::SETTLED);
    p.finish().unwrap();
    t.read_back().unwrap()
}

#[test]
fn blur_flyout_pictures() {
    assert_picture(
        "flyout-blur-dark",
        &blur_flyout_picture(true, BlurToolLook::Blur),
    );
    assert_picture(
        "flyout-blur-light",
        &blur_flyout_picture(false, BlurToolLook::Blur),
    );
    // With Pixelate the slider sets the block size, "Pixel size".
    assert_picture(
        "flyout-pixelate-dark",
        &blur_flyout_picture(true, BlurToolLook::Pixelate),
    );
    assert_picture(
        "flyout-pixelate-light",
        &blur_flyout_picture(false, BlurToolLook::Pixelate),
    );
    // Black box has no strength, so no slider.
    assert_picture(
        "flyout-blackbox-dark",
        &blur_flyout_picture(true, BlurToolLook::BlackBox),
    );
    assert_picture(
        "flyout-blackbox-light",
        &blur_flyout_picture(false, BlurToolLook::BlackBox),
    );
}

#[test]
fn the_start_over_hint_sits_beside_the_pointer_inside_the_bounds() {
    let bounds = rect(0, 0, 1280, 720);
    let h = hint_beside(START_OVER_HINT, 0.0, Point { x: 300, y: 200 }, bounds, 100);
    assert_eq!(h.text, "Right-click to start over");
    // Right of the pointer and below the arrow.
    assert!(h.rect.left > 300 && h.rect.top > 200, "{h:?}");
    // WinUI's ToolTip: 32 DIPs high, the text's width and 10 DIPs either side.
    let h = hint_beside(
        START_OVER_HINT,
        128.0,
        Point { x: 300, y: 200 },
        bounds,
        100,
    );
    assert_eq!((h.rect.width(), h.rect.height()), (148, 32), "{h:?}");
    // Near the bottom-right corner it turns to stay inside, off the pointer.
    let corner = Point { x: 1275, y: 715 };
    let h = hint_beside(START_OVER_HINT, 0.0, corner, bounds, 150);
    assert!(inside(h.rect, bounds), "{h:?}");
    assert!(h.rect.right < corner.x && h.rect.bottom < corner.y, "{h:?}");
}

#[test]
fn a_tooltip_repainted_with_the_window_s_backdrop_makes_its_shadow_once() {
    // A tooltip, the hint or the editor's notice painted again
    // (each fade frame, each part that touches it) draws the shadow kept in the window's
    // backdrop instead of blurring a new one.
    let r = Renderer::new(Backend::Software).unwrap();
    let mut t = r.offscreen(Size { w: 260, h: 60 }).unwrap();
    let h = hint_beside(
        START_OVER_HINT,
        0.0,
        Point { x: 4, y: 4 },
        rect(0, 0, 260, 60),
        100,
    );
    let backdrop = Backdrop::new(0.0);
    for _ in 0..2 {
        let mut p = t.begin().unwrap();
        paint_tooltip_with(&mut p, &h, true, 100, 1.0, &backdrop);
        p.finish().unwrap();
    }
    assert_eq!(backdrop.shadows_made(), 1);
}

#[test]
fn a_shadow_outlives_the_picture_it_was_painted_over() {
    // A shadow does not depend on the frozen picture: the overlay's next session draws the
    // one kept instead of blurring it again on its first frame, as the fade-in starts
    // (2026-11-29: the capture bar's shadow, ~4 ms of the first frame's work).
    let r = Renderer::new(Backend::Software).unwrap();
    let mut t = r.offscreen(Size { w: 260, h: 60 }).unwrap();
    let h = hint_beside(
        START_OVER_HINT,
        0.0,
        Point { x: 4, y: 4 },
        rect(0, 0, 260, 60),
        100,
    );
    let backdrop = Backdrop::new(0.0);
    for _ in 0..2 {
        let mut p = t.begin().unwrap();
        paint_tooltip_with(&mut p, &h, true, 100, 1.0, &backdrop);
        p.finish().unwrap();
        backdrop.clear();
    }
    assert_eq!(backdrop.shadows_made(), 1);
}

/// How many pixels of the bottom-right corner of `id`'s button (its last 12 DIPs both
/// ways, at 100 %) differ from the background in `picture`.
fn corner_marks(
    picture: &snip_geometry::Bitmap,
    bar: &Bar,
    id: ControlId,
    background: [u8; 4],
) -> usize {
    let r = bar.controls.iter().find(|c| c.id == id).unwrap().rect;
    let mut n = 0;
    for y in (r.bottom - 12)..r.bottom {
        for x in (r.right - 12)..r.right {
            if picture.pixel(x as u32, y as u32) != Some(background) {
                n += 1;
            }
        }
    }
    n
}

#[test]
fn buttons_with_a_flyout_show_a_chevron() {
    // A small down chevron at the bottom right of every tool
    // button that opens a flyout, on both bars; none on the others.
    let r = Renderer::new(Backend::Software).unwrap();
    let accent = [0xd4, 0x78, 0x00, 0xff];
    for kind in [ToolbarKind::Overlay, ToolbarKind::Editor] {
        for dark in [true, false] {
            // No tool checked, so no button has a fill.
            let bar = toolbar(kind, Tool::Crop, true, true).translate(8, 8);
            let bar = if kind == ToolbarKind::Editor {
                markup_toolbar(
                    kind,
                    100,
                    Tool::Select,
                    &default_style(),
                    true,
                    true,
                    TextTools::Hidden,
                    RecordAction::Hidden,
                )
                .translate(8, 8)
            } else {
                bar
            };
            let size = Size {
                w: (bar.rect.right + 8) as u32,
                h: (bar.rect.bottom + 8) as u32,
            };
            let mut t = r.offscreen(size).unwrap();
            let mut p = t.begin().unwrap();
            p.clear([0x40, 0x40, 0x40, 0xff]);
            paint_bar(&mut p, &bar, dark, accent, None);
            p.finish().unwrap();
            let picture = t.read_back().unwrap();
            // The panel's own colour at a spot of it no button covers.
            let background = picture
                .pixel(
                    (bar.rect.left + 2) as u32,
                    ((bar.rect.top + bar.rect.bottom) / 2) as u32,
                )
                .unwrap();
            for c in &bar.controls {
                if c.state == ControlState::Checked {
                    continue;
                }
                let marks = corner_marks(&picture, &bar, c.id, background);
                let with = matches!(
                    c.id,
                    ControlId::Pen
                        | ControlId::Highlighter
                        | ControlId::Eraser
                        | ControlId::Shapes
                        | ControlId::Blur
                );
                assert_eq!(
                    marks > 4,
                    with,
                    "{kind:?} dark {dark}: {:?} has {marks}",
                    c.id
                );
            }
        }
    }
}

#[test]
fn a_flyout_slides_in_from_the_toolbars_side() {
    // It fades in and slides 8 DIPs, from above when it opens
    // below the toolbar, from below when it opens above it; hit-testing uses where it ends.
    let style = default_style();
    let bounds = rect(0, 0, 800, 600);
    let bar = toolbar(ToolbarKind::Overlay, Tool::Pen, false, false).translate(100, 20);
    let below = flyout(
        FlyoutKind::Pen,
        anchor_of(&bar, ControlId::Pen),
        bounds,
        150,
        &style,
    );
    assert!(below.below);
    assert_eq!(flyout_offset(&below, 0.0), -12.0);
    assert_eq!(flyout_offset(&below, 1.0), 0.0);
    let low = toolbar(ToolbarKind::Overlay, Tool::Pen, false, false).translate(100, 550);
    let above = flyout(
        FlyoutKind::Pen,
        anchor_of(&low, ControlId::Pen),
        bounds,
        100,
        &style,
    );
    assert!(!above.below);
    assert_eq!(flyout_offset(&above, 0.0), 8.0);
    assert!(flyout_offset(&above, 0.5) > 0.0 && flyout_offset(&above, 0.5) < 8.0);
}

/// The pen flyout half way into its opening, on a mid-grey.
fn opening_picture(dark: bool) -> snip_geometry::Bitmap {
    let r = Renderer::new(Backend::Software).unwrap();
    let size = Size { w: 600, h: 380 };
    let mut t = r.offscreen(size).unwrap();
    let accent = [0xd4, 0x78, 0x00, 0xff];
    let style = default_style();
    let bounds = rect(0, 0, size.w as i32, size.h as i32);
    let bar = toolbar(ToolbarKind::Overlay, Tool::Pen, false, false).translate(8, 8);
    let f = flyout(
        FlyoutKind::Pen,
        anchor_of(&bar, ControlId::Pen),
        bounds,
        100,
        &style,
    );
    let half = Motion {
        flyout_reveal: Some(0.5),
        ..Motion::SETTLED
    };
    let mut p = t.begin().unwrap();
    p.clear(if dark {
        [0x40, 0x40, 0x40, 0xff]
    } else {
        [0xc0, 0xc0, 0xc0, 0xff]
    });
    paint_bar(&mut p, &bar, dark, accent, None);
    paint_flyout(&mut p, &f, dark, accent, None, &half);
    p.finish().unwrap();
    t.read_back().unwrap()
}

#[test]
fn a_flyout_half_open_is_faded_and_raised() {
    assert_picture("flyout-opening-dark", &opening_picture(true));
    assert_picture("flyout-opening-light", &opening_picture(false));
}

/// A picture of one colour, `[b, g, r, a]`.
fn plain(size: Size, bgra: [u8; 4]) -> snip_geometry::Bitmap {
    let mut b = snip_geometry::Bitmap::new(size);
    for px in b.bgra.as_chunks_mut::<4>().0 {
        *px = bgra;
    }
    b
}

/// The pen flyout painted acrylic over `under` (a picture of the whole target), with the
/// opening at `reveal`, into `backdrop`; the middle of its panel's empty top-right corner.
fn acrylic_flyout(
    r: &Renderer,
    image: &snip_render::Image,
    dark: bool,
    reveal: Option<f32>,
    backdrop: &Backdrop,
) -> [u8; 4] {
    let size = image.size();
    let bounds = rect(0, 0, size.w as i32, size.h as i32);
    let anchor = rect(40, 8, 80, 48);
    let f = flyout(FlyoutKind::Pen, anchor, bounds, 100, &default_style());
    let mut t = r.offscreen(size).unwrap();
    let mut p = t.begin().unwrap();
    p.clear([0, 0, 0, 0xff]);
    let motion = Motion {
        flyout_reveal: reveal,
        ..Motion::SETTLED
    };
    let behind = Behind {
        image,
        origin: Point { x: 0, y: 0 },
    };
    paint_flyout_with(
        &mut p,
        &f,
        dark,
        [0xd4, 0x78, 0x00, 0xff],
        None,
        &motion,
        backdrop,
        Some(behind),
    );
    p.finish().unwrap();
    let picture = t.read_back().unwrap();
    // Right of the "Colours" heading, above the swatches: only the panel shows there.
    let x = (f.rect.right - 30) as u32;
    let y = (f.rect.top + 20) as u32;
    picture.pixel(x, y).unwrap()
}

#[test]
fn in_app_acrylic_keeps_the_hue_behind_at_the_panel_s_lightness() {
    // WinUI's luminosity blend keeps the hue and saturation of
    // what is behind and takes the lightness of #2C2C2C (dark) or #FCFCFC (light); a plain
    // layer at 0.96 would leave it nearly grey.
    let r = Renderer::new(Backend::Software).unwrap();
    let size = Size { w: 400, h: 420 };
    for (behind, name) in [([0, 0, 255, 255], "red"), ([255, 0, 0, 255], "blue")] {
        let under = r.image(&plain(size, behind)).unwrap();
        let [b, g, red, _] = acrylic_flyout(&r, &under, true, None, &Backdrop::new(0.0));
        let lightness = (0.3 * f32::from(red) + 0.59 * f32::from(g) + 0.11 * f32::from(b)) / 255.0;
        assert!(lightness < 0.3, "{name}: too light, {red} {g} {b}");
        let (hue, other) = if name == "red" { (red, b) } else { (b, red) };
        assert!(
            hue > other + 25 && hue > g + 25,
            "{name}: lost its hue, {red} {g} {b}"
        );
        let [b, g, red, _] = acrylic_flyout(&r, &under, false, None, &Backdrop::new(0.0));
        let lightness = (0.3 * f32::from(red) + 0.59 * f32::from(g) + 0.11 * f32::from(b)) / 255.0;
        assert!(lightness > 0.7, "{name} light: too dark, {red} {g} {b}");
    }
}

#[test]
fn a_flyout_s_acrylic_is_made_once_while_it_opens() {
    // Its blurred backdrop is made for where it ends and kept: the opening's frames (and
    // the ones after) only lay it down.
    let r = Renderer::new(Backend::Software).unwrap();
    let under = r
        .image(&plain(Size { w: 400, h: 420 }, [0, 0x80, 0xff, 0xff]))
        .unwrap();
    let backdrop = Backdrop::new(0.0);
    for reveal in [Some(0.1), Some(0.4), Some(0.8), None, None] {
        acrylic_flyout(&r, &under, true, reveal, &backdrop);
    }
    assert_eq!(backdrop.made(), 1);
}

/// The overlay toolbar at 200 %, the pen chosen, with the keyboard focus on `focus`, on a
/// mid-grey.
fn focused_toolbar_picture(dark: bool, focus: Option<ControlId>) -> snip_geometry::Bitmap {
    toolbar_picture(dark, [0xd4, 0x78, 0x00, 0xff], focus)
}

/// [`focused_toolbar_picture`] with the accent `accent`.
fn toolbar_picture(dark: bool, accent: [u8; 4], focus: Option<ControlId>) -> snip_geometry::Bitmap {
    let r = Renderer::new(Backend::Software).unwrap();
    let size = Size { w: 1280, h: 128 };
    let mut t = r.offscreen(size).unwrap();
    let bar = markup_toolbar(
        ToolbarKind::Overlay,
        200,
        Tool::Pen,
        &default_style(),
        true,
        false,
        TextTools::Off,
        RecordAction::Hidden,
    )
    .translate(16, 16);
    let mut p = t.begin().unwrap();
    p.clear(if dark {
        [0x40, 0x40, 0x40, 0xff]
    } else {
        [0xc0, 0xc0, 0xc0, 0xff]
    });
    paint_bar(&mut p, &bar, dark, accent, focus);
    p.finish().unwrap();
    t.read_back().unwrap()
}

/// The README's stills `docs\images\markup-toolbar-{dark,light}.png`: the toolbar of
/// [`toolbar_focus_ring_pictures`] in the app's real accent, with no focus ring. How to
/// regenerate: see [`write_readme_still`].
#[test]
#[ignore = "writes docs/images with SNIP_README_STILLS=1"]
fn readme_stills_markup_toolbar() {
    for (dark, theme) in [(true, "dark"), (false, "light")] {
        let still = toolbar_picture(dark, default_accent(dark), None);
        write_readme_still(&format!("markup-toolbar-{theme}"), &still);
    }
}

/// A toolbar button with the keyboard focus (audit b13) shows the capture bar's double
/// focus ring.
#[test]
fn toolbar_focus_ring_pictures() {
    for (dark, theme) in [(true, "dark"), (false, "light")] {
        let focused = focused_toolbar_picture(dark, Some(ControlId::Highlighter));
        assert!(focused != focused_toolbar_picture(dark, None));
        assert_picture(&format!("toolbar-focus-{theme}"), &focused);
    }
}
