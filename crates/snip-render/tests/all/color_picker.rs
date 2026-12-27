//! The colour picker: the capture bar's More tools drop-down, the
//! picker's own bar (the editor shows the same one) and the magnifier. Layout is pure; the
//! pictures are painted off-screen on the software backend.

// Test helpers outside `#[test]` functions unwrap too.
#![allow(clippy::unwrap_used)]

use crate::common::{centre, ids, inside, monitor, on_grey, rect};
use snip_geometry::{Bitmap, Mode, Point, Rect, Size};
use snip_render::{
    Backdrop, Backend, Bar, BarResponse, ColorFormat, ControlId, ControlState, MAGNIFIER_CELLS,
    Magnifier, Renderer, ToolKeys, assert_picture, capture_bar, cells_around, color_picker_bar,
    format_hex, format_rgb, magnifier, paint_bar, paint_magnifier, tooltip_for,
};

fn button(bar: &Bar, id: ControlId) -> Rect {
    bar.controls.iter().find(|c| c.id == id).unwrap().rect
}

// ---------- values ----------

#[test]
fn hex_and_rgb_text() {
    assert_eq!(format_hex([48, 59, 255, 255]), "#FF3B30");
    assert_eq!(format_rgb([48, 59, 255, 255]), "rgb(255, 59, 48)");
    assert_eq!(format_hex([0, 0, 0, 255]), "#000000");
    assert_eq!(format_rgb([255, 255, 255, 255]), "rgb(255, 255, 255)");
    assert_eq!(ColorFormat::Hex.text([0x66, 0x5d, 0xdc, 255]), "#DC5D66");
    assert_eq!(
        ColorFormat::Rgb.text([0x66, 0x5d, 0xdc, 255]),
        "rgb(220, 93, 102)"
    );
    // Written in place for the bar's live value, the same text.
    let mut buf = [0; 24];
    let white = [255, 255, 255, 255];
    assert_eq!(
        ColorFormat::Rgb.write(white, &mut buf),
        "rgb(255, 255, 255)"
    );
    assert_eq!(
        ColorFormat::Hex.write([0x66, 0x5d, 0xdc, 255], &mut buf),
        "#DC5D66"
    );
}

// ---------- the magnifier ----------

#[test]
fn magnifier_sits_below_right_of_the_pointer() {
    let bounds = rect(0, 0, 1920, 1080);
    let m: Magnifier = magnifier(Point { x: 700, y: 200 }, bounds, 100);
    assert_eq!((m.cells, m.zoom), (11, 12));
    // 24 DIPs right of and below the pointer; 11 cells of 12, then the value's row of 32.
    assert_eq!(m.rect, rect(724, 224, 724 + 132, 224 + 132 + 32));
    assert_eq!(m.value, rect(724, 224 + 132, 724 + 132, 224 + 164));
    let big = magnifier(Point { x: 700, y: 200 }, bounds, 150);
    assert_eq!((big.cells, big.zoom), (11, 18));
    assert_eq!((big.rect.left, big.rect.top), (736, 236));
}

#[test]
fn magnifier_flips_at_the_bottom_right() {
    let bounds = rect(-1920, 0, 0, 1080);
    for at in [
        Point { x: -1, y: 1079 },
        Point { x: -60, y: 1000 },
        Point { x: -1, y: 10 },
        Point { x: -1900, y: 1079 },
    ] {
        let m = magnifier(at, bounds, 100);
        assert!(inside(m.rect, bounds), "{at:?}: {:?}", m.rect);
        assert!(!m.rect.contains(at), "{at:?}: {:?} covers it", m.rect);
    }
    // At the bottom right corner: up and to the left, 24 DIPs away.
    let m = magnifier(Point { x: -1, y: 1079 }, bounds, 100);
    assert_eq!((m.rect.right, m.rect.bottom), (-1 - 24, 1079 - 24));
}

#[test]
fn cells_come_from_around_the_pointer() {
    // A 40 x 30 desktop picture whose top-left is at -10, 5, each pixel its own x and y.
    let origin = Point { x: -10, y: 5 };
    let mut desktop = Bitmap::new(Size { w: 40, h: 30 });
    for y in 0..30u32 {
        for x in 0..40u32 {
            let i = ((y * 40 + x) * 4) as usize;
            desktop.bgra[i..i + 4].copy_from_slice(&[x as u8, y as u8, 7, 255]);
        }
    }
    let cells = cells_around(&desktop, origin, Point { x: 0, y: 10 });
    assert_eq!(cells.size, Size { w: 11, h: 11 });
    // The centre cell is the pixel under the pointer: desktop 0, 10 is picture 10, 5.
    assert_eq!(cells.pixel(5, 5), Some([10, 5, 7, 255]));
    assert_eq!(cells.pixel(0, 0), Some([5, 0, 7, 255]));
    // Off the picture: transparent.
    let edge = cells_around(&desktop, origin, Point { x: -10, y: 5 });
    assert_eq!(edge.pixel(5, 5), Some([0, 0, 7, 255]));
    assert_eq!(edge.pixel(4, 5), Some([0, 0, 0, 0]));
    assert_eq!(edge.pixel(5, 4), Some([0, 0, 0, 0]));
    assert_eq!(MAGNIFIER_CELLS, 11);
}

/// A known 11 x 11 source: the edge of a blue bar on a white card, a grid line across.
fn bar_edge() -> Bitmap {
    let mut b = Bitmap::new(Size { w: 11, h: 11 });
    for y in 0..11u32 {
        for x in 0..11u32 {
            let [r, g, bl] = if y == 1 && x > 5 {
                [230, 234, 242]
            } else if x <= 5 {
                [61, 123, 255]
            } else if x == 6 {
                [158, 189, 255]
            } else {
                [255, 255, 255]
            };
            let i = ((y * 11 + x) * 4) as usize;
            b.bgra[i..i + 4].copy_from_slice(&[bl, g, r, 255]);
        }
    }
    b
}

fn magnified(r: &Renderer, dark: bool, scale: u32) -> Bitmap {
    let px = |dip: i32| dip * scale as i32 / 100;
    let bounds = rect(0, 0, px(220), px(240));
    let m = magnifier(
        Point {
            x: px(16),
            y: px(16),
        },
        bounds,
        scale,
    );
    on_grey(r, bounds.size(), dark, |p| {
        paint_magnifier(p, &m, &bar_edge(), dark, &Backdrop::new(0.0));
    })
}

/// The 100 % references are checked against the selection magnifier below.
#[test]
fn magnifier_picture() {
    let r = Renderer::new(Backend::Software).unwrap();
    assert_picture("magnifier-dark-150", &magnified(&r, true, 150));
}

// ---------- More tools ----------

fn full_bar() -> Bar {
    capture_bar(
        &monitor(rect(0, 0, 1920, 1080), 100),
        Mode::Rectangle,
        true,
        false,
        false,
        false,
    )
}

#[test]
fn more_tools_lists_the_colour_picker() {
    use ControlId::*;
    let mut bar = full_bar();
    // More tools sits before Close.
    assert_eq!(ids(&bar), [ModeMenu, QuickMarkup, MoreTools, Close]);
    let more = button(&bar, MoreTools);
    assert_eq!(
        bar.click(centre(more)),
        BarResponse::Handled,
        "the drop-down opens its menu"
    );
    assert!(bar.menu_open());
    assert_eq!(bar.menu.button, MoreTools);
    let items: Vec<ControlId> = bar.menu.items.iter().map(|c| c.id).collect();
    assert_eq!(items, [ToolColorPicker]);
    assert_eq!(bar.menu.items[0].tooltip, "Colour picker");
    // Under its button, inside the monitor.
    assert!(bar.menu.rect.top >= bar.rect.bottom);
    assert!(bar.menu.rect.left <= more.left && bar.menu.rect.right >= more.right);
    let item = centre(bar.menu.items[0].rect);
    assert_eq!(bar.click(item), BarResponse::Activated(ToolColorPicker));
    assert!(!bar.menu_open());
    // The mode menu is still the mode drop-down's, the mode unchanged.
    assert_eq!(bar.mode, Mode::Rectangle);
    bar.click(centre(button(&bar, ModeMenu)));
    assert!(bar.menu_open());
    assert_eq!(bar.menu.button, ModeMenu);
    assert_eq!(
        bar.menu.items.len(),
        if cfg!(feature = "scrolling") { 5 } else { 4 }
    );
}

#[test]
fn more_tools_opens_from_the_keyboard_and_closes_with_esc() {
    use snip_render::MenuKey;
    let mut bar = full_bar();
    assert_eq!(
        bar.key(Some(ControlId::MoreTools), MenuKey::Enter),
        BarResponse::Handled
    );
    assert_eq!(bar.menu.button, ControlId::MoreTools);
    assert_eq!(bar.menu.highlight, Some(ControlId::ToolColorPicker));
    assert_eq!(
        bar.key(Some(ControlId::MoreTools), MenuKey::Escape),
        BarResponse::Handled
    );
    assert!(!bar.menu_open());
    assert_eq!(bar.menu.button, ControlId::ModeMenu, "the mode menu again");
}

#[test]
fn more_tools_tooltip_and_video() {
    let bar = full_bar();
    let big = rect(-5000, -5000, 5000, 5000);
    assert_eq!(
        tooltip_for(&bar, ControlId::MoreTools, big).unwrap().text,
        "More tools"
    );
    // While video is selected the picker is not offered.
    let video = capture_bar(
        &monitor(rect(0, 0, 1920, 1080), 100),
        Mode::Rectangle,
        true,
        true,
        true,
        false,
    );
    assert!(!video.controls.iter().any(|c| c.id == ControlId::MoreTools));
}

#[test]
fn the_tools_show_the_keys_that_open_them_from_anywhere() {
    let keys = |keys: &[&str]| keys.iter().map(|k| (*k).to_owned()).collect::<Vec<_>>();
    let m = monitor(rect(0, 0, 1920, 1080), 100);
    let big = rect(-5000, -5000, 5000, 5000);
    let bar = |tools: ToolKeys| {
        capture_bar(&m, Mode::Rectangle, true, true, false, true)
            .with_tool_keys(&std::sync::Arc::new(tools), &m)
    };
    let tip = |bar: &Bar, id| tooltip_for(bar, id, big).unwrap().text;
    let menu = |bar: &Bar| {
        let menu = bar.menu_aside.as_ref().unwrap();
        (menu.rect.right - menu.rect.left, menu.items[0].tooltip)
    };
    let with = bar(ToolKeys {
        text_extractor: keys(&["Win", "Shift", "T"]),
        color_picker: keys(&["Win", "Shift", "C"]),
    });
    assert_eq!(
        tip(&with, ControlId::ToolTextExtractor),
        "Text extractor (Win + Shift + T)"
    );
    assert_eq!(tip(&with, ControlId::MoreTools), "More tools");
    assert_eq!(menu(&with), (292, "Colour picker"));
    // Without keys (switched off in the settings), as before.
    let without = bar(ToolKeys::default());
    assert_eq!(
        tip(&without, ControlId::ToolTextExtractor),
        "Text extractor"
    );
    assert_eq!(menu(&without), (200, "Colour picker"));
}

// ---------- the picker's bar ----------

const PICKED: [u8; 4] = [0x66, 0x5d, 0xdc, 0xff];

#[test]
fn colour_picker_bar_has_back_value_format_and_close() {
    use ControlId::*;
    let m = monitor(rect(0, 0, 1920, 1080), 100);
    let mut bar = color_picker_bar(&m, PICKED, snip_render::ColorFormat::Hex, false);
    assert_eq!(ids(&bar), [Back, HexValue, ColorFormat, CopyOnClick, Close]);
    assert_eq!(bar.rect.top, 16, "where the capture bar is");
    let big = rect(-5000, -5000, 5000, 5000);
    let tip = |bar: &Bar, id| tooltip_for(bar, id, big).unwrap().text;
    assert_eq!(tip(&bar, Back), "Back to main screen capture controls");
    assert_eq!(tip(&bar, ColorFormat), "Default colour format");
    // "Copy on click", snip's own toggle: checked when on.
    assert_eq!(tip(&bar, CopyOnClick), "Copy on click");
    let on = color_picker_bar(&m, PICKED, snip_render::ColorFormat::Hex, true);
    assert_eq!(
        on.controls
            .iter()
            .find(|c| c.id == CopyOnClick)
            .map(|c| c.state),
        Some(ControlState::Checked)
    );
    // The format drop-down: HEX and RGB, the current one checked.
    bar.click(centre(button(&bar, ColorFormat)));
    assert!(bar.menu_open());
    let items: Vec<(ControlId, &str, ControlState)> = bar
        .menu
        .items
        .iter()
        .map(|c| (c.id, c.tooltip, c.state))
        .collect();
    assert_eq!(
        items,
        [
            (FormatHex, "HEX", ControlState::Checked),
            (FormatRgb, "RGB", ControlState::Normal)
        ]
    );
    let rgb = centre(bar.menu.items[1].rect);
    assert_eq!(bar.click(rgb), BarResponse::Activated(FormatRgb));
    let rgb_bar = color_picker_bar(&m, PICKED, snip_render::ColorFormat::Rgb, false);
    assert_eq!(
        ids(&rgb_bar),
        [Back, RgbValue, ColorFormat, CopyOnClick, Close]
    );
    assert_eq!(
        rgb_bar.menu.items[1].state,
        ControlState::Checked,
        "RGB checked"
    );
    // Clicking the value activates it (the overlay copies it).
    let value = centre(button(&bar, HexValue));
    assert_eq!(bar.click(value), BarResponse::Activated(HexValue));
    // No colour yet: the value cannot be clicked.
    let none = color_picker_bar(&m, [0; 4], snip_render::ColorFormat::Hex, false);
    assert_eq!(
        none.controls
            .iter()
            .find(|c| c.id == HexValue)
            .unwrap()
            .state,
        ControlState::Disabled
    );
}

#[test]
fn colour_picker_pictures() {
    let r = Renderer::new(Backend::Software).unwrap();
    let size = Size { w: 400, h: 180 };
    let m = monitor(rect(0, 0, 400, 180), 100);
    let mut more = capture_bar(&m, Mode::Rectangle, true, false, false, false);
    more.click(centre(button(&more, ControlId::MoreTools)));
    more.hover(Some(centre(more.menu.items[0].rect)));
    let mut picker = color_picker_bar(&m, PICKED, ColorFormat::Hex, false);
    picker.hover(Some(centre(button(&picker, ControlId::HexValue))));
    // The RGB value with its Copy glyph needs a wider screen than the others.
    let wide = Size { w: 460, h: 180 };
    let mut rgb = color_picker_bar(
        &monitor(rect(0, 0, 460, 180), 100),
        PICKED,
        ColorFormat::Rgb,
        false,
    );
    rgb.click(centre(button(&rgb, ControlId::ColorFormat)));
    // Before a pick: the colour under the pointer, live (secondary ink, Copy disabled).
    let mut live = color_picker_bar(&m, [0; 4], ColorFormat::Hex, false);
    live.ink = vec![(ControlId::HexValue, PICKED)];
    // With the picker's key: its caps end the row.
    let keys = std::sync::Arc::new(ToolKeys {
        color_picker: ["Win", "Shift", "C"].map(String::from).to_vec(),
        ..ToolKeys::default()
    });
    let mut keyed =
        capture_bar(&m, Mode::Rectangle, false, true, false, false).with_tool_keys(&keys, &m);
    keyed.click(centre(button(&keyed, ControlId::MoreTools)));
    for (dark, theme) in [(true, "dark"), (false, "light")] {
        for (name, bar, area) in [
            ("more-tools", &more, size),
            ("more-tools-keys", &keyed, size),
            ("colour-picker-bar", &picker, size),
            ("colour-picker-format", &rgb, wide),
            ("colour-picker-live", &live, size),
        ] {
            let picture = on_grey(&r, area, dark, |p| {
                paint_bar(p, bar, dark, [0xd4, 0x78, 0x00, 0xff], None);
            });
            assert_picture(&format!("{name}-{theme}"), &picture);
        }
    }
}

// ---------- the magnifier while selecting ----------

/// A 64 x 48 picture whose 11 x 11 pixels around `SEL_AT` (picture origin `SEL_ORIGIN`)
/// are [`bar_edge`], the rest mid grey.
const SEL_ORIGIN: Point = Point { x: 1000, y: 600 };
const SEL_AT: Point = Point { x: 1030, y: 620 };

fn selection_picture() -> Bitmap {
    let edge = bar_edge();
    let mut b = Bitmap::new(Size { w: 64, h: 48 });
    for y in 0..48i32 {
        for x in 0..64i32 {
            let (cx, cy) = (
                x - (SEL_AT.x - SEL_ORIGIN.x) + 5,
                y - (SEL_AT.y - SEL_ORIGIN.y) + 5,
            );
            let c = if (0..11).contains(&cx) && (0..11).contains(&cy) {
                edge.pixel(cx as u32, cy as u32).unwrap()
            } else {
                [0x80, 0x80, 0x80, 0xff]
            };
            let i = ((y * 64 + x) * 4) as usize;
            b.bgra[i..i + 4].copy_from_slice(&c);
        }
    }
    b
}

/// Compare the selector's picture-backed cells with the picker's cells from memory.
#[test]
fn selection_magnifier_is_the_pickers_with_x_y() {
    use snip_render::{Cells, MagnifierView, Readout};
    let r = Renderer::new(Backend::Software).unwrap();
    let picture = r.image(&selection_picture()).unwrap();
    let bounds = rect(0, 0, 220, 240);
    let m = magnifier(Point { x: 16, y: 16 }, bounds, 100);
    let grid = m.grid();
    let view = MagnifierView {
        magnifier: m,
        cells: Cells::Picture(SEL_AT),
        readout: Readout::Position(Point { x: 1284, y: 702 }),
        opacity: 1.0,
    };
    for (dark, theme) in [(true, "dark"), (false, "light")] {
        let selecting = on_grey(&r, bounds.size(), dark, |p| {
            view.paint(p, Some((&picture, SEL_ORIGIN)), dark, &Backdrop::new(0.0));
        });
        let picking = magnified(&r, dark, 100);
        assert_picture(&format!("magnifier-{theme}"), &picking);
        // The same cells, grid and centre outline as the picker's, pixel for pixel: the
        // picture's pixels around the pointer, read by the card, are the picker's 11 x 11.
        for y in grid.top..grid.bottom {
            for x in grid.left..grid.right {
                assert_eq!(
                    selecting.pixel(x as u32, y as u32),
                    picking.pixel(x as u32, y as u32),
                    "{theme}: cell pixel {x}, {y}"
                );
            }
        }
        assert_ne!(
            selecting, picking,
            "{theme}: the row reads x, y, not the colour"
        );
        assert_picture(&format!("selection-magnifier-{theme}"), &selecting);
    }
    assert_eq!(
        snip_render::position_text(Point { x: 1284, y: 702 }),
        "1284, 702"
    );
}

#[test]
fn selection_magnifier_glides_when_it_flips() {
    use snip_render::{MAGNIFIER_FLIP, MagnifierGlide};
    use std::time::{Duration, Instant};
    let bounds = rect(0, 0, 1920, 1080);
    let t0 = Instant::now();
    let mut g = MagnifierGlide::new(true);
    // Away from the edges: where `magnifier` puts it, following the pointer exactly.
    let a = Point { x: 1700, y: 500 };
    assert_eq!(g.place(a, bounds, 100, t0), magnifier(a, bounds, 100));
    let b = Point { x: 1710, y: 520 };
    assert_eq!(g.place(b, bounds, 100, t0), magnifier(b, bounds, 100));
    assert!(!g.running(t0));
    // Near the right edge it flips to the left: it starts on the side it was on (kept on
    // the monitor), glides, and is on the new side after the flip's time.
    let c = Point { x: 1800, y: 520 };
    let target = magnifier(c, bounds, 100);
    assert!(target.rect.right <= c.x, "flipped left of the pointer");
    let start = g.place(c, bounds, 100, t0);
    assert!(g.running(t0));
    assert!(
        start.rect.left > target.rect.left,
        "still on its way: {start:?}"
    );
    assert_eq!(start.rect.top, target.rect.top);
    let half = g.place(c, bounds, 100, t0 + MAGNIFIER_FLIP / 2);
    assert!(half.rect.left > target.rect.left && half.rect.left < start.rect.left);
    let done = g.place(
        c,
        bounds,
        100,
        t0 + MAGNIFIER_FLIP + Duration::from_millis(1),
    );
    assert_eq!(done, target);
    assert!(!g.running(t0 + MAGNIFIER_FLIP + Duration::from_millis(1)));
    // With Windows' "Animation effects" off it jumps.
    let mut still = MagnifierGlide::new(false);
    still.place(b, bounds, 100, t0);
    assert_eq!(still.place(c, bounds, 100, t0), target);
    assert!(!still.running(t0));
}

/// Fixing the colour blends the value's text and Copy's glyph from the live inks into the
/// fixed ones, with the button's own look, instead of switching at once.
#[test]
fn a_fixed_colour_blends_from_the_live_inks() {
    let m = monitor(rect(0, 0, 400, 180), 100);
    let fixed = color_picker_bar(&m, PICKED, ColorFormat::Hex, false);
    let mut live = color_picker_bar(&m, [0; 4], ColorFormat::Hex, false);
    live.ink = vec![(ControlId::HexValue, PICKED)];
    let r = Renderer::new(Backend::Software).unwrap();
    let paint = |bar: &Bar, t: Option<f32>| {
        let motion = snip_render::Motion {
            blends: t
                .map(|t| snip_render::Blend {
                    id: ControlId::HexValue,
                    from: ControlState::Disabled,
                    t,
                })
                .into_iter()
                .collect(),
            ..snip_render::Motion::SETTLED
        };
        on_grey(&r, m.bounds.size(), true, |p| {
            snip_render::paint_bar_with(
                p,
                bar,
                true,
                [0xd4, 0x78, 0x00, 0xff],
                None,
                &motion,
                &Backdrop::new(0.0),
                None,
            );
        })
    };
    let value = button(&fixed, ControlId::HexValue);
    let region = |b: &Bitmap| b.crop(value).unwrap();
    let fixed_picture = paint(&fixed, None);
    assert_eq!(
        region(&paint(&fixed, Some(0.0))),
        region(&paint(&live, None))
    );
    assert_ne!(region(&paint(&fixed, Some(0.5))), region(&fixed_picture));
    assert_eq!(paint(&fixed, Some(1.0)), fixed_picture);
}
