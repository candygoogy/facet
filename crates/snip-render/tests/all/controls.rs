//! Control set and capture bar: layout and input (pure), and pictures on the software
//! backend.

// Test helpers outside `#[test]` functions unwrap too.
#![allow(clippy::unwrap_used)]

use crate::common::{centre, monitor, rect};
use proptest::prelude::*;
use snip_geometry::{Bitmap, Mode, Point, Rect, Size};
use snip_render::{
    Backend, Bar, BarResponse, Control, ControlId, ControlState, MenuKey, Renderer, assert_picture,
    capture_bar, paint_bar, place_toolbar, selection_strip,
};

fn bar_at(scale: u32, mode: Mode, video_selected: bool) -> Bar {
    capture_bar(
        &monitor(rect(0, 0, 3840, 2160), scale),
        mode,
        true,
        true,
        video_selected,
        false,
    )
}

/// The button or menu item `id`.
fn control(bar: &Bar, id: ControlId) -> &Control {
    bar.controls
        .iter()
        .chain(&bar.menu.items)
        .find(|c| c.id == id)
        .unwrap()
}

fn centre_of(bar: &Bar, id: ControlId) -> Point {
    centre(control(bar, id).rect)
}

#[test]
fn bar_is_centred_and_scaled() {
    let bar = bar_at(150, Mode::Rectangle, false);
    assert_eq!(bar.rect.top, 24);
    assert_eq!(bar.rect.height(), 72);
    assert_eq!((bar.rect.left + bar.rect.right) / 2, 1920);
    for c in &bar.controls {
        let dropdown = matches!(c.id, ControlId::ModeMenu | ControlId::MoreTools);
        let width = if dropdown { 84 } else { 60 };
        // The Snip and Record buttons sit 2 DIPs inside their track.
        let height = if matches!(c.id, ControlId::Photo | ControlId::Video) {
            54
        } else {
            60
        };
        assert_eq!(
            (c.rect.width(), c.rect.height()),
            (width, height),
            "{:?}",
            c.id
        );
    }
    // Padding 4, the drop-down 56, a divider 1 with 5 on each side, the track 2 + 40 + 2 +
    // 40 + 2, a divider, Quick markup 40, a divider, More tools 56, a
    // divider, Close 40, padding 4: 330 DIPs.
    assert_eq!(bar_at(100, Mode::Rectangle, false).rect.width(), 330);
    let stage_1 = capture_bar(
        &monitor(rect(0, 0, 1920, 1080), 100),
        Mode::Rectangle,
        false,
        false,
        false,
        false,
    );
    assert_eq!(stage_1.rect.width(), 233);
    assert_eq!(stage_1.menu.rect.left, stage_1.rect.left);
    assert_eq!(stage_1.menu.rect.width(), 200);
    assert_eq!(stage_1.menu.rect.height(), 4 + 4 * 36 + 3 * 2 + 4);
    let ids: Vec<ControlId> = bar.controls.iter().map(|c| c.id).collect();
    use ControlId::*;
    assert_eq!(ids, [ModeMenu, Photo, Video, QuickMarkup, MoreTools, Close]);
}

#[test]
fn bar_follows_the_monitor() {
    let m = monitor(rect(-1920, 100, 0, 1180), 100);
    let bar = capture_bar(&m, Mode::Rectangle, true, true, false, false);
    assert_eq!(bar.rect.top, 116);
    // Equal margins, to the pixel when the bar's width is odd.
    let (left_margin, right_margin) = (bar.rect.left + 1920, -bar.rect.right);
    assert!(
        (left_margin - right_margin).abs() <= 1,
        "{left_margin} {right_margin}"
    );
}

#[test]
fn hit_returns_the_button_or_menu_item_under_the_point() {
    let mut bar = bar_at(150, Mode::Rectangle, false);
    assert_eq!(
        bar.hit(centre_of(&bar, ControlId::ModeMenu)),
        Some(ControlId::ModeMenu)
    );
    let photo = control(&bar, ControlId::Photo).rect;
    let gap = Point {
        x: photo.left - 1,
        y: centre(photo).y,
    };
    assert_eq!(bar.hit(gap), None);
    assert_eq!(bar.hit(Point { x: 0, y: 0 }), None);
    let second = centre(bar.menu.items[1].rect);
    assert_eq!(bar.hit(second), None, "the menu is closed");
    bar.click(centre_of(&bar, ControlId::ModeMenu));
    assert_eq!(bar.hit(second), Some(ControlId::ModeWindow));
    assert_eq!(
        bar.hit(centre(photo)),
        None,
        "only the menu while it is open"
    );
}

#[test]
fn states_follow_the_arguments() {
    let bar = bar_at(100, Mode::Window, false);
    let state = |id| control(&bar, id).state;
    assert_eq!(state(ControlId::ModeWindow), ControlState::Checked);
    assert_eq!(state(ControlId::ModeRectangle), ControlState::Normal);
    assert_eq!(
        control(&bar, ControlId::ModeMenu).icon,
        control(&bar, ControlId::ModeWindow).icon
    );
    assert_eq!(state(ControlId::Photo), ControlState::Checked);
    assert_eq!(state(ControlId::QuickMarkup), ControlState::Checked);
    // Recording has no freeform mode and no Quick markup: Quick markup leaves
    // the bar.
    let mut bar = bar_at(100, Mode::Window, true);
    let state = |bar: &Bar, id| control(bar, id).state;
    assert_eq!(state(&bar, ControlId::Video), ControlState::Checked);
    assert_eq!(state(&bar, ControlId::ModeFreeform), ControlState::Disabled);
    assert!(!bar.controls.iter().any(|c| c.id == ControlId::QuickMarkup));
    bar.click(centre_of(&bar, ControlId::ModeMenu));
    let freeform = centre_of(&bar, ControlId::ModeFreeform);
    assert_eq!(bar.hit(freeform), None);
    assert_eq!(bar.click(freeform), BarResponse::Handled);
    assert!(bar.menu_open(), "a disabled item keeps the menu open");
}

#[test]
fn video_controls_absent_when_unavailable() {
    let m = monitor(rect(0, 0, 1920, 1080), 100);
    let bar = capture_bar(&m, Mode::Rectangle, true, false, false, false);
    let ids: Vec<ControlId> = bar.controls.iter().map(|c| c.id).collect();
    assert_eq!(
        ids,
        [
            ControlId::ModeMenu,
            ControlId::QuickMarkup,
            ControlId::MoreTools,
            ControlId::Close
        ]
    );
}

#[test]
fn tab_order_wraps() {
    let bar = bar_at(100, Mode::Rectangle, false);
    assert_eq!(
        bar.next_focus(Some(ControlId::Close), false),
        ControlId::ModeMenu
    );
    assert_eq!(
        bar.next_focus(Some(ControlId::ModeMenu), true),
        ControlId::Close
    );
    assert_eq!(bar.next_focus(None, false), ControlId::ModeMenu);
    assert_eq!(
        bar.next_focus(Some(ControlId::ModeMenu), false),
        ControlId::Photo,
        "the drop-down is one stop"
    );
    // Disabled controls are skipped.
    let bar = bar_at(100, Mode::Rectangle, true);
    assert_eq!(
        bar.next_focus(Some(ControlId::Video), false),
        ControlId::Close
    );
}

#[test]
fn clicks_open_pick_and_close_the_menu() {
    let mut bar = bar_at(100, Mode::Rectangle, false);
    let dropdown = centre_of(&bar, ControlId::ModeMenu);
    let elsewhere = Point { x: 2000, y: 1000 };
    // The button opens and closes it.
    assert_eq!(bar.click(dropdown), BarResponse::Handled);
    assert!(bar.menu_open());
    assert_eq!(bar.click(dropdown), BarResponse::Handled);
    assert!(!bar.menu_open());
    // A click outside closes it and starts nothing.
    bar.click(dropdown);
    assert_eq!(bar.click(elsewhere), BarResponse::Handled);
    assert!(!bar.menu_open());
    // An item picks its mode and closes it.
    bar.click(dropdown);
    assert_eq!(
        bar.click(centre_of(&bar, ControlId::ModeWindow)),
        BarResponse::Activated(ControlId::ModeWindow)
    );
    assert!(!bar.menu_open());
    assert_eq!(bar.mode, Mode::Window);
    assert_eq!(
        control(&bar, ControlId::ModeWindow).state,
        ControlState::Checked
    );
    assert_eq!(
        control(&bar, ControlId::ModeRectangle).state,
        ControlState::Normal
    );
    assert_eq!(
        control(&bar, ControlId::ModeMenu).icon,
        control(&bar, ControlId::ModeWindow).icon
    );
    // While closed: other buttons are activated, the bar's background is used, the rest
    // goes to the overlay.
    assert_eq!(
        bar.click(centre_of(&bar, ControlId::Close)),
        BarResponse::Activated(ControlId::Close)
    );
    let background = Point {
        x: bar.rect.left + 1,
        y: bar.rect.top + 1,
    };
    assert_eq!(bar.click(background), BarResponse::Handled);
    assert_eq!(bar.click(elsewhere), BarResponse::Ignored);
}

#[test]
fn keys_open_move_pick_and_close_the_menu() {
    let mut bar = bar_at(100, Mode::Rectangle, true);
    let focus = Some(ControlId::ModeMenu);
    // Only on the focused drop-down; Esc is the overlay's while the menu is closed.
    assert_eq!(
        bar.key(Some(ControlId::Close), MenuKey::Enter),
        BarResponse::Ignored
    );
    assert_eq!(bar.key(focus, MenuKey::Escape), BarResponse::Ignored);
    for opens in [MenuKey::Enter, MenuKey::Space, MenuKey::AltDown] {
        assert_eq!(bar.key(focus, opens), BarResponse::Handled);
        assert!(bar.menu_open(), "{opens:?}");
        assert_eq!(bar.menu.highlight, Some(ControlId::ModeRectangle));
        assert_eq!(bar.key(focus, MenuKey::Escape), BarResponse::Handled);
        assert!(!bar.menu_open());
    }
    bar.key(focus, MenuKey::Enter);
    bar.key(focus, MenuKey::Down);
    bar.key(focus, MenuKey::Down);
    assert_eq!(bar.menu.highlight, Some(ControlId::ModeFullScreen));
    // Freeform is disabled while video is selected: Down wraps past it.
    bar.key(focus, MenuKey::Down);
    assert_eq!(bar.menu.highlight, Some(ControlId::ModeRectangle));
    bar.key(focus, MenuKey::Up);
    assert_eq!(bar.menu.highlight, Some(ControlId::ModeFullScreen));
    assert_eq!(
        bar.key(focus, MenuKey::Enter),
        BarResponse::Activated(ControlId::ModeFullScreen)
    );
    assert!(!bar.menu_open());
    assert_eq!(bar.mode, Mode::FullScreen);
}

#[test]
fn hover_marks_buttons_and_menu_items() {
    let mut bar = bar_at(100, Mode::Rectangle, false);
    bar.hover(Some(centre_of(&bar, ControlId::Video)));
    assert_eq!(control(&bar, ControlId::Video).state, ControlState::Hovered);
    // A checked button stays checked.
    bar.hover(Some(centre_of(&bar, ControlId::Photo)));
    assert_eq!(control(&bar, ControlId::Photo).state, ControlState::Checked);
    assert_eq!(control(&bar, ControlId::Video).state, ControlState::Normal);
    bar.click(centre_of(&bar, ControlId::ModeMenu));
    bar.hover(Some(centre_of(&bar, ControlId::ModeFreeform)));
    assert_eq!(bar.menu.highlight, Some(ControlId::ModeFreeform));
    bar.hover(None);
    assert_eq!(bar.menu.highlight, None);
}

#[test]
fn hover_tells_whether_anything_changed() {
    let mut bar = bar_at(100, Mode::Rectangle, false);
    let video = centre_of(&bar, ControlId::Video);
    let before = bar.clone();
    assert!(bar.hover(Some(video)));
    assert_ne!(bar, before);
    let still = bar.clone();
    assert!(!bar.hover(Some(Point {
        x: video.x + 1,
        ..video
    })));
    assert_eq!(bar, still);
    // Off the bar, the hover goes; then nothing more changes.
    assert!(bar.hover(None));
    assert!(!bar.hover(None));
    bar.click(centre_of(&bar, ControlId::ModeMenu));
    assert!(bar.hover(Some(centre_of(&bar, ControlId::ModeWindow))));
    assert!(!bar.hover(Some(centre_of(&bar, ControlId::ModeWindow))));
}

#[test]
fn strip_placed_again_moves_and_keeps_its_looks() {
    let m = monitor(rect(0, 0, 1920, 1080), 100);
    let mut old = selection_strip(&m, rect(100, 100, 500, 400));
    old.hover(Some(centre_of(&old, ControlId::Save)));
    if let Some(c) = old.controls.iter_mut().find(|c| c.id == ControlId::Discard) {
        c.state = ControlState::Disabled;
    }
    let moved = rect(700, 300, 1100, 600);
    let new = selection_strip(&m, moved).with_states_of(&old);
    // Placed for the new selection, exactly as a fresh strip would be.
    let fresh = selection_strip(&m, moved);
    assert_eq!(new.rect, fresh.rect);
    assert_ne!(new.rect, old.rect);
    for (a, b) in new.controls.iter().zip(&fresh.controls) {
        assert_eq!((a.id, a.rect), (b.id, b.rect));
    }
    // Hit-testing follows: the old place is empty, the new one answers.
    assert_eq!(new.hit(centre_of(&old, ControlId::Copy)), None);
    assert_eq!(
        new.hit(centre_of(&new, ControlId::Copy)),
        Some(ControlId::Copy)
    );
    // The looks are carried over by id.
    assert_eq!(control(&new, ControlId::Copy).state, ControlState::Normal);
    assert_eq!(control(&new, ControlId::Save).state, ControlState::Hovered);
    assert_eq!(
        control(&new, ControlId::Discard).state,
        ControlState::Disabled
    );
}

const MONITOR: Rect = Rect {
    left: 0,
    top: 0,
    right: 3840,
    bottom: 2160,
};
const TOOLBAR: Size = Size { w: 300, h: 48 };

#[test]
fn toolbar_goes_below_above_or_inside_its_selection() {
    let inside = 2160 - 8 - 48;
    for (selection, x, y, case) in [
        (rect(100, 100, 500, 400), 200, 408, "below, with room"),
        (
            rect(100, 1800, 500, 2160),
            200,
            1800 - 8 - 48,
            "above, at the bottom edge",
        ),
        // Inside at the bottom, centred on the selection, a gap
        // above its bottom; centred on the selection, not the monitor; kept inside it.
        (MONITOR, (3840 - 300) / 2, inside, "inside, full screen"),
        (rect(0, 0, 400, 2160), 50, inside, "inside, narrow"),
        (
            rect(0, 0, 100, 2160),
            0,
            inside,
            "inside, narrower than the toolbar",
        ),
        (rect(0, 100, 50, 400), 0, 408, "below, narrow at the left"),
    ] {
        let p = place_toolbar(selection, TOOLBAR, MONITOR, 8);
        assert_eq!(p, Point { x, y }, "{case}");
    }
}

proptest! {
    #[test]
    fn toolbar_is_always_inside_the_monitor(
        (ml, mt, mw, mh) in (-4000i32..4000, -4000i32..4000, 200i32..4000, 200i32..4000),
        (fx, fy, fw, fh) in (0.0f64..1.0, 0.0f64..1.0, 0.0f64..1.0, 0.0f64..1.0),
        (tw, th) in (0.0f64..1.0, 0.0f64..1.0),
        gap in 0i32..32,
    ) {
        let m = rect(ml, mt, ml + mw, mt + mh);
        let scale = |f: f64, n: i32| (f * f64::from(n)) as i32;
        let left = ml + scale(fx, mw - 1);
        let top = mt + scale(fy, mh - 1);
        let sel = rect(
            left,
            top,
            left + 1 + scale(fw, ml + mw - left - 1),
            top + 1 + scale(fh, mt + mh - top - 1),
        );
        let size = Size { w: 1 + scale(tw, mw - 1) as u32, h: 1 + scale(th, mh - 1) as u32 };
        let p = place_toolbar(sel, size, m, gap);
        prop_assert!(p.x >= m.left && p.y >= m.top, "{p:?} {sel:?} {size:?}");
        prop_assert!(p.x + size.w as i32 <= m.right && p.y + size.h as i32 <= m.bottom, "{p:?} {sel:?} {size:?}");
    }
}

/// Paints `bar` on a dimmed backdrop of `size`.
fn bar_picture(bar: &Bar, size: Size, dark: bool, focus: Option<ControlId>) -> Bitmap {
    let r = Renderer::new(Backend::Software).unwrap();
    let mut t = r.offscreen(size).unwrap();
    let mut p = t.begin().unwrap();
    // A frozen screen under the 40 % dim, light or dark.
    p.clear(if dark {
        [0x1f, 0x1a, 0x16, 0xff]
    } else {
        [0x9a, 0x94, 0x90, 0xff]
    });
    paint_bar(&mut p, bar, dark, [0xd4, 0x78, 0x00, 0xff], focus);
    p.finish().unwrap();
    t.read_back().unwrap()
}

/// At 100 %, menu closed, every button state shown: the drop-down hovered, Photo checked,
/// Video pressed, Quick markup disabled; keyboard focus goes on Close.
fn closed_bar() -> Bar {
    let m = monitor(rect(0, 0, 400, 80), 100);
    let mut bar = capture_bar(&m, Mode::Rectangle, true, true, false, false);
    for c in &mut bar.controls {
        c.state = match c.id {
            ControlId::ModeMenu => ControlState::Hovered,
            ControlId::Video => ControlState::Pressed,
            ControlId::QuickMarkup => ControlState::Disabled,
            _ => c.state,
        };
    }
    bar
}

/// At 100 %, menu open while video is selected: Rectangle current, Window highlighted,
/// Freeform disabled.
fn open_menu() -> Bar {
    let m = monitor(rect(0, 0, 400, 240), 100);
    let mut bar = capture_bar(&m, Mode::Rectangle, true, true, true, false);
    bar.click(centre_of(&bar, ControlId::ModeMenu));
    bar.hover(Some(centre_of(&bar, ControlId::ModeWindow)));
    bar
}

#[test]
fn capture_bar_pictures() {
    let closed = closed_bar();
    let focus = Some(ControlId::Close);
    let size = Size { w: 400, h: 80 };
    assert_picture("capture-bar-dark", &bar_picture(&closed, size, true, focus));
    assert_picture(
        "capture-bar-light",
        &bar_picture(&closed, size, false, focus),
    );
    let open = open_menu();
    assert!(open.menu.rect.bottom <= 228, "{:?}", open.menu.rect);
    let size = Size { w: 400, h: 240 };
    assert_picture(
        "capture-bar-menu-dark",
        &bar_picture(&open, size, true, None),
    );
    assert_picture(
        "capture-bar-menu-light",
        &bar_picture(&open, size, false, None),
    );
}
