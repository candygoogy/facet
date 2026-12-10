//! Rectangle mode's zones, with a stand-in for the workers that has one window's tree
//! ready: a window, a pane in it and a button in the pane.

use std::collections::HashMap;

use snip_capture::Wake;
use snip_geometry::{Zone, ZoneKind, ZoneTree};
use snip_settings::RectangleZones;

use super::*;

struct FakeZones {
    windows: Vec<WindowInfo>,
    trees: HashMap<u64, ZoneTree>,
}

impl ZoneProvider for FakeZones {
    fn begin_session(&mut self, _wake: Wake) {}
    fn end_session(&mut self) {}
    fn request_windows(&mut self) {}
    fn windows(&self) -> Option<&[WindowInfo]> {
        Some(&self.windows)
    }
    fn request(&mut self, _id: u64, _window: Rect, _parts: bool) {}
    fn poll(&mut self) -> bool {
        false
    }
    fn get(&self, id: u64) -> Option<&ZoneTree> {
        self.trees.get(&id)
    }
}

fn window() -> Rect {
    rect(100, 100, 900, 600)
}

fn pane() -> Rect {
    rect(150, 150, 500, 500)
}

fn button() -> Rect {
    rect(200, 200, 300, 260)
}

/// A point on the button.
const ON_BUTTON: Point = Point { x: 250, y: 230 };

/// A hidden overlay in Rectangle mode, opened as Core opens it (no window list), with the
/// stand-in's zones and the setting as `setting`.
fn overlay_with_zones(quick_markup: bool, setting: RectangleZones) -> Overlay {
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 1280, 720), false);
    let zone = |rect, kind| Zone {
        rect,
        kind,
        depth: 0,
    };
    let tree = ZoneTree::new(
        window(),
        [
            zone(pane(), ZoneKind::Child),
            zone(button(), ZoneKind::Part),
        ],
    );
    {
        let mut state = overlay.state.borrow_mut();
        state.rectangle_zones = setting;
        state.zone_source = Some(Box::new(FakeZones {
            windows: vec![WindowInfo {
                id: 77,
                bounds: window(),
                title: "App".into(),
            }],
            trees: HashMap::from([(77, tree)]),
        }));
    }
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show_with_lazy_windows(frozen, Mode::Rectangle, quick_markup, Activation::Focused)
        .unwrap();
    settle_frames(&mut overlay);
    overlay
}

/// What the highlight lights.
fn lit(overlay: &Overlay) -> Option<Rect> {
    let state = overlay.state.borrow();
    state.session.as_ref().unwrap().selection.hover_rect()
}

#[test]
fn zone_hover_lights_the_smallest_zone_under_the_pointer() {
    let overlay = overlay_with_zones(false, RectangleZones::Parts);
    overlay.state.borrow_mut().on_move(ON_BUTTON, false);
    assert_eq!(lit(&overlay), Some(button()));
    overlay.state.borrow_mut().on_move(at(400, 400), false);
    assert_eq!(lit(&overlay), Some(pane()));
    overlay.state.borrow_mut().on_move(at(1000, 650), false);
    assert_eq!(lit(&overlay), None, "no window there");
}

#[test]
fn zone_click_takes_the_lit_zone() {
    let mut overlay = overlay_with_zones(false, RectangleZones::Parts);
    click_at(&mut overlay, ON_BUTTON);
    assert_eq!(copied(&mut overlay), Some(Region::Rect(button())));
}

#[test]
fn zone_press_that_moves_less_than_the_drag_threshold_is_a_click() {
    let overlay = overlay_with_zones(true, RectangleZones::Parts);
    let near = at(ON_BUTTON.x + MIN_DRAG_PX - 1, ON_BUTTON.y + MIN_DRAG_PX - 1);
    overlay.state.borrow_mut().on_move(ON_BUTTON, false);
    overlay.state.borrow_mut().on_down(ON_BUTTON);
    overlay.state.borrow_mut().on_move(near, true);
    assert_eq!(lit(&overlay), Some(button()), "still lit while a click");
    overlay.state.borrow_mut().on_up(near);
    let (region, strip, _) = selection_and_strip(&overlay);
    assert_eq!(region, Some(Region::Rect(button())));
    assert_eq!(strip, Some(button()), "standing, with its toolbar");
}

#[test]
fn zone_drag_past_the_threshold_draws_a_rectangle_from_the_press() {
    let overlay = overlay_with_zones(true, RectangleZones::Parts);
    let end = at(400, 400);
    overlay.state.borrow_mut().on_move(ON_BUTTON, false);
    overlay.state.borrow_mut().on_down(ON_BUTTON);
    overlay
        .state
        .borrow_mut()
        .on_move(at(ON_BUTTON.x + MIN_DRAG_PX, ON_BUTTON.y), true);
    assert_eq!(lit(&overlay), None, "the zone goes once it is a drag");
    overlay.state.borrow_mut().on_move(end, true);
    overlay.state.borrow_mut().on_up(end);
    let (region, _, _) = selection_and_strip(&overlay);
    assert_eq!(
        region,
        Some(Region::Rect(Rect::from_points(ON_BUTTON, end)))
    );
}

#[test]
fn zone_wheel_steps_one_level_larger_and_back() {
    let overlay = overlay_with_zones(false, RectangleZones::Parts);
    overlay.state.borrow_mut().on_move(ON_BUTTON, false);
    assert!(overlay.state.borrow_mut().zone_wheel(120));
    assert_eq!(lit(&overlay), Some(pane()));
    assert!(overlay.state.borrow_mut().zone_wheel(120));
    assert_eq!(lit(&overlay), Some(window()));
    assert!(overlay.state.borrow_mut().zone_wheel(120));
    assert_eq!(lit(&overlay), Some(window()), "the window is the largest");
    assert!(overlay.state.borrow_mut().zone_wheel(-240));
    assert_eq!(lit(&overlay), Some(button()));
}

#[test]
fn zones_off_light_nothing_and_a_click_takes_nothing() {
    let mut overlay = overlay_with_zones(false, RectangleZones::Off);
    overlay.state.borrow_mut().on_move(ON_BUTTON, false);
    assert_eq!(lit(&overlay), None);
    click_at(&mut overlay, ON_BUTTON);
    assert!(overlay.take_result().is_none());
}

#[test]
fn zone_goes_while_ctrl_places_by_hand() {
    let overlay = overlay_with_zones(false, RectangleZones::Parts);
    overlay.state.borrow_mut().on_move(ON_BUTTON, false);
    assert_eq!(lit(&overlay), Some(button()));
    CTRL_HELD.set(true);
    overlay.state.borrow_mut().on_ctrl(true);
    assert_eq!(lit(&overlay), None);
    CTRL_HELD.set(false);
    overlay.state.borrow_mut().on_ctrl(false);
    assert_eq!(lit(&overlay), Some(button()));
}
