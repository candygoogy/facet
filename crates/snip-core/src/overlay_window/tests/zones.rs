//! Rectangle mode's zones, with a stand-in for the workers that has one window's tree
//! ready: a window, a pane in it and in the pane a part worth a screenshot (an image, named
//! `button` from before the default level skipped leaf controls).

use std::collections::HashMap;

use snip_capture::Wake;
use snip_geometry::{Zone, ZoneKind, ZoneTree};
use snip_render::MarksSet;
use snip_settings::{RectangleZones, ZonesLight};

use super::super::zones::{
    CLICK_SLOP_DIP, CRUMB_SHOWS, ZONES_HINT, ZONES_HINT_REST, ZONES_HINT_TIMES, breadcrumb,
    click_slop_px,
};
use super::*;

struct FakeZones {
    windows: Vec<WindowInfo>,
    trees: HashMap<u64, ZoneTree>,
    /// The shell's desktop windows among `windows`.
    desktop: Vec<u64>,
    /// A tree a worker delivers at the next poll.
    later: Option<(u64, ZoneTree)>,
}

impl ZoneProvider for FakeZones {
    fn begin_session(&mut self, _wake: Wake) {}
    fn end_session(&mut self) {}
    fn request_windows(&mut self) {}
    fn windows(&self) -> Option<&[WindowInfo]> {
        Some(&self.windows)
    }
    fn is_desktop(&self, id: u64) -> bool {
        self.desktop.contains(&id)
    }
    fn request(&mut self, _id: u64, _window: Rect, _parts: bool) {}
    fn poll(&mut self) -> bool {
        self.later
            .take()
            .map(|(id, tree)| self.trees.insert(id, tree))
            .is_some()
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
    rect(200, 200, 320, 310)
}

/// A point on the button.
const ON_BUTTON: Point = Point { x: 250, y: 230 };

/// The shell's desktop window (Program Manager), behind the app, over the whole screen.
const DESKTOP: u64 = 1;

/// A hidden overlay in Rectangle mode, opened as Core opens it (no window list), with the
/// stand-in's zones and the setting as `setting`; zones light under every move
/// ([`ZonesLight::Always`]).
fn overlay_with_zones(quick_markup: bool, setting: RectangleZones) -> Overlay {
    overlay_with(quick_markup, setting, false)
}

/// [`overlay_with_zones`], with magnetic edges on when `magnetic` is set.
fn overlay_with(quick_markup: bool, setting: RectangleZones, magnetic: bool) -> Overlay {
    overlay_lit(quick_markup, setting, magnetic, ZonesLight::Always)
}

/// [`overlay_with_zones`] with parts, zones lighting once the pointer settles (the
/// default), opened with the pointer nowhere known.
fn settled_overlay(quick_markup: bool) -> Overlay {
    settled_overlay_at(quick_markup, || None)
}

/// [`settled_overlay`], opened with the pointer where `pointer` says.
fn settled_overlay_at(quick_markup: bool, pointer: fn() -> Option<Point>) -> Overlay {
    let (overlay, layout) = hidden_overlay(rect(0, 0, 1280, 720), false);
    overlay.state.borrow_mut().pointer_now = pointer;
    zones_shown(
        overlay,
        layout,
        quick_markup,
        RectangleZones::Parts,
        false,
        ZonesLight::Settled,
    )
}

fn overlay_lit(
    quick_markup: bool,
    setting: RectangleZones,
    magnetic: bool,
    light: ZonesLight,
) -> Overlay {
    let (overlay, layout) = hidden_overlay(rect(0, 0, 1280, 720), false);
    zones_shown(overlay, layout, quick_markup, setting, magnetic, light)
}

fn zones_shown(
    mut overlay: Overlay,
    layout: Layout,
    quick_markup: bool,
    setting: RectangleZones,
    magnetic: bool,
    light: ZonesLight,
) -> Overlay {
    overlay.set_magnetic_edges(magnetic);
    overlay.set_zones_light(light);
    {
        let mut state = overlay.state.borrow_mut();
        state.rectangle_zones = setting;
        state.zone_source = Some(Box::new(app_zones(app_tree(true), None)));
    }
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show_with_lazy_windows(frozen, Mode::Rectangle, quick_markup, Activation::Focused)
        .unwrap();
    settle_frames(&mut overlay);
    overlay
}

/// The app's tree: the window, the pane, and the button when `button`.
fn app_tree(button: bool) -> ZoneTree {
    let zone = |rect, kind, control| Zone {
        rect,
        kind,
        depth: 0,
        control,
    };
    let pane = zone(pane(), ZoneKind::Child, 0);
    // UIA_ImageControlTypeId: not a leaf control, large enough to be the default.
    let part = zone(self::button(), ZoneKind::Part, 50_006);
    if button {
        ZoneTree::new(window(), [pane, part])
    } else {
        ZoneTree::new(window(), [pane])
    }
}

/// The stand-in's zones: the app (window 77) with `tree`, over the shell's desktop, and
/// `later` delivered at the next poll.
fn app_zones(tree: ZoneTree, later: Option<ZoneTree>) -> FakeZones {
    FakeZones {
        windows: vec![
            WindowInfo {
                id: 77,
                bounds: window(),
                title: "App".into(),
            },
            WindowInfo {
                id: DESKTOP,
                bounds: rect(0, 0, 1280, 720),
                title: "Program Manager".into(),
            },
        ],
        trees: HashMap::from([(77, tree)]),
        desktop: vec![DESKTOP],
        later: later.map(|t| (77, t)),
    }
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
fn zone_press_slips_4_dip_and_still_clicks() {
    assert_eq!(
        [100, 125, 150, 200].map(click_slop_px),
        [4, 5, 6, 8],
        "4 DIP at each scale"
    );
    // At 100 %, 3 px on one axis was a drag before; it is a click now.
    let overlay = overlay_with_zones(true, RectangleZones::Parts);
    let slipped = at(ON_BUTTON.x + MIN_DRAG_PX, ON_BUTTON.y);
    overlay.state.borrow_mut().on_move(ON_BUTTON, false);
    overlay.state.borrow_mut().on_down(ON_BUTTON);
    overlay.state.borrow_mut().on_move(slipped, true);
    assert_eq!(lit(&overlay), Some(button()), "still lit while a click");
    overlay.state.borrow_mut().on_up(slipped);
    let (region, _, _) = selection_and_strip(&overlay);
    assert_eq!(region, Some(Region::Rect(button())));
}

#[test]
fn zone_drag_past_the_threshold_draws_a_rectangle_from_the_press() {
    let overlay = overlay_with_zones(true, RectangleZones::Parts);
    let end = at(400, 400);
    let slop = i32::try_from(CLICK_SLOP_DIP).unwrap();
    overlay.state.borrow_mut().on_move(ON_BUTTON, false);
    overlay.state.borrow_mut().on_down(ON_BUTTON);
    overlay
        .state
        .borrow_mut()
        .on_move(at(ON_BUTTON.x + slop, ON_BUTTON.y), true);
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
fn zone_drag_from_a_lit_zone_snaps_its_start_corner_as_without_one() {
    let overlay = overlay_with(true, RectangleZones::Parts, true);
    // On the button, 3 px in from its top-left corner: the zone is lit, the corner's
    // viewfinder is not.
    let press = at(203, 203);
    let end = at(420, 420);
    overlay.state.borrow_mut().on_move(press, false);
    assert_eq!(lit(&overlay), Some(button()));
    overlay.state.borrow_mut().on_down(press);
    overlay.state.borrow_mut().on_move(end, true);
    assert_eq!(lit(&overlay), None, "the zone goes once it is a drag");
    overlay.state.borrow_mut().on_up(end);
    let (region, _, _) = selection_and_strip(&overlay);
    let corner = region.map(|r| {
        let b = region_bounds(&r);
        at(b.left, b.top)
    });
    assert_eq!(
        corner,
        Some(at(200, 200)),
        "the start corner snaps to the button's as a press with no zone lit would"
    );
}

#[test]
fn zone_release_past_the_threshold_with_no_move_between_is_a_drag() {
    let overlay = overlay_with_zones(true, RectangleZones::Parts);
    let end = at(400, 400);
    overlay.state.borrow_mut().on_move(ON_BUTTON, false);
    overlay.state.borrow_mut().on_down(ON_BUTTON);
    overlay.state.borrow_mut().on_up(end);
    let (region, _, _) = selection_and_strip(&overlay);
    assert_eq!(
        region,
        Some(Region::Rect(Rect::from_points(ON_BUTTON, end))),
        "a rectangle, not the zone"
    );
}

#[test]
fn zone_bare_desktop_lights_nothing_and_a_click_takes_nothing() {
    let mut overlay = overlay_with_zones(false, RectangleZones::Parts);
    let bare = at(1000, 650);
    overlay.state.borrow_mut().on_move(bare, false);
    assert_eq!(lit(&overlay), None, "the shell's desktop is never a zone");
    click_at(&mut overlay, bare);
    assert!(overlay.take_result().is_none());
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
fn zone_windows_only_lights_the_top_level_window_alone() {
    let overlay = overlay_with_zones(false, RectangleZones::Windows);
    overlay.state.borrow_mut().on_move(ON_BUTTON, false);
    assert_eq!(lit(&overlay), Some(window()), "not the pane or the part");
    assert!(overlay.state.borrow_mut().zone_wheel(-120));
    assert_eq!(lit(&overlay), Some(window()), "no smaller level by wheel");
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

#[test]
fn zone_space_mutes_zones_for_the_capture_and_space_again_brings_them_back() {
    let overlay = overlay_with_zones(false, RectangleZones::Parts);
    overlay.state.borrow_mut().on_move(ON_BUTTON, false);
    assert_eq!(lit(&overlay), Some(button()));
    overlay.state.borrow_mut().on_key(VK_SPACE.0, NO_MODS);
    assert_eq!(lit(&overlay), None, "muted");
    overlay.state.borrow_mut().on_move(at(400, 400), false);
    assert_eq!(lit(&overlay), None, "still muted on a move");
    overlay.state.borrow_mut().on_key(VK_SPACE.0, NO_MODS);
    assert_eq!(lit(&overlay), Some(pane()), "back where the pointer is");
}

/// The hint beside the pointer: its text and its semibold run's text.
fn hint(overlay: &Overlay) -> Option<(String, Option<String>)> {
    let state = overlay.state.borrow();
    let (t, _) = state.session.as_ref().unwrap().hint.as_ref()?;
    let bold = t
        .bold
        .map(|(a, b)| t.text[usize::from(a)..usize::from(b)].to_owned());
    Some((t.text.to_string(), bold))
}

#[test]
fn zone_wheel_step_shows_the_chain_as_a_breadcrumb_with_the_picked_level_bold() {
    let overlay = overlay_with_zones(false, RectangleZones::Parts);
    overlay.state.borrow_mut().on_move(ON_BUTTON, false);
    assert!(overlay.state.borrow_mut().zone_wheel(120));
    assert_eq!(
        hint(&overlay),
        Some((
            "Window \u{203a} Pane \u{203a} Image".to_owned(),
            Some("Pane".to_owned())
        ))
    );
    // A long chain keeps the window, the picked level with its neighbours and the
    // smallest; the rest is left out.
    let level = |control| Zone {
        rect: window(),
        kind: ZoneKind::Part,
        depth: 0,
        control,
    };
    let mut chain = vec![Zone {
        kind: ZoneKind::Window,
        ..level(0)
    }];
    // Pane, Group, List, List item, Text, Image.
    chain.extend([50_033, 50_026, 50_008, 50_007, 50_020, 50_006].map(level));
    let (text, (a, b)) = breadcrumb(&chain, 3);
    assert_eq!(
        text,
        "Window \u{203a} \u{2026} \u{203a} Group \u{203a} List \u{203a} List item \u{203a} \u{2026} \u{203a} Image"
    );
    assert_eq!(&text[usize::from(a)..usize::from(b)], "List");
}

#[test]
fn zone_breadcrumb_goes_1_2_s_after_the_last_step_and_where_no_zone_is_lit() {
    let overlay = overlay_with_zones(false, RectangleZones::Parts);
    overlay.state.borrow_mut().on_move(ON_BUTTON, false);
    assert!(overlay.state.borrow_mut().zone_wheel(120));
    let shown = Instant::now();
    overlay
        .state
        .borrow_mut()
        .expire_hint(shown + CRUMB_SHOWS - Duration::from_millis(200));
    assert!(hint(&overlay).is_some(), "still there before its time");
    overlay.state.borrow_mut().expire_hint(shown + CRUMB_SHOWS);
    assert_eq!(hint(&overlay), None, "gone 1.2 s after the step");
    // Another step brings it back; leaving the window (nothing lit) takes it away.
    assert!(overlay.state.borrow_mut().zone_wheel(-120));
    assert!(hint(&overlay).is_some());
    overlay.state.borrow_mut().on_move(at(1000, 650), false);
    assert_eq!(hint(&overlay), None);
}

#[test]
fn zone_scroll_hint_shows_on_a_rest_three_times_and_never_after_a_wheel_step() {
    let timer_after = |o: &Overlay, ms: u64| {
        o.state
            .borrow_mut()
            .on_loupe_timer(Instant::now() + Duration::from_millis(ms));
    };
    let rest = u64::try_from(ZONES_HINT_REST.as_millis()).unwrap();
    for shown in 0..ZONES_HINT_TIMES {
        let mut overlay = overlay_with_zones(false, RectangleZones::Parts);
        overlay.set_zones_hint_shown(shown);
        overlay.state.borrow_mut().on_move(ON_BUTTON, false);
        timer_after(&overlay, rest - 200);
        assert_eq!(hint(&overlay), None, "not before the rest");
        timer_after(&overlay, rest + 100);
        assert_eq!(hint(&overlay), Some((ZONES_HINT.to_owned(), None)));
        assert_eq!(overlay.take_zones_hint_change(), Some(shown + 1));
        // Once per capture.
        overlay.state.borrow_mut().hide_hint();
        overlay.state.borrow_mut().on_move(at(400, 400), false);
        timer_after(&overlay, rest + 100);
        assert_eq!(hint(&overlay), None);
    }
    // Shown three times: never again.
    let mut done = overlay_with_zones(false, RectangleZones::Parts);
    done.set_zones_hint_shown(ZONES_HINT_TIMES);
    done.state.borrow_mut().on_move(ON_BUTTON, false);
    timer_after(&done, rest + 100);
    assert_eq!(hint(&done), None);
    // A wheel step ends it for good: the count becomes 3 at once.
    let mut fresh = overlay_with_zones(false, RectangleZones::Parts);
    fresh.set_zones_hint_shown(0);
    fresh.state.borrow_mut().on_move(ON_BUTTON, false);
    assert!(fresh.state.borrow_mut().zone_wheel(120));
    assert_eq!(fresh.take_zones_hint_change(), Some(ZONES_HINT_TIMES));
}

#[test]
fn zone_part_under_covering_window_is_trimmed_to_uncovered_side() {
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 1280, 720), false);
    overlay.set_zones_light(ZonesLight::Always);
    let back = rect(100, 100, 900, 600);
    let front = rect(500, 50, 1100, 650);
    let row = rect(150, 200, 850, 260);
    let back_tree = ZoneTree::new(
        back,
        [Zone {
            rect: row,
            kind: ZoneKind::Part,
            depth: 1,
            control: 50_007,
        }],
    );
    let front_tree = ZoneTree::new(front, []);
    {
        let mut state = overlay.state.borrow_mut();
        state.rectangle_zones = RectangleZones::Parts;
        state.zone_source = Some(Box::new(FakeZones {
            windows: vec![
                WindowInfo {
                    id: 99,
                    bounds: front,
                    title: "Front".into(),
                },
                WindowInfo {
                    id: 77,
                    bounds: back,
                    title: "Chat".into(),
                },
                WindowInfo {
                    id: DESKTOP,
                    bounds: rect(0, 0, 1280, 720),
                    title: "Program Manager".into(),
                },
            ],
            trees: HashMap::from([(99, front_tree), (77, back_tree)]),
            desktop: vec![DESKTOP],
            later: None,
        }));
    }
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show_with_lazy_windows(frozen, Mode::Rectangle, false, Activation::Focused)
        .unwrap();
    settle_frames(&mut overlay);

    // Over the uncovered left side of the message row: trimmed cleanly at the front window's edge.
    overlay.state.borrow_mut().on_move(at(250, 230), false);
    assert_eq!(lit(&overlay), Some(rect(150, 200, 500, 260)));
    // Wheel up steps to the trimmed back window (half visible, never crossing the front window).
    assert!(overlay.state.borrow_mut().zone_wheel(120));
    assert_eq!(lit(&overlay), Some(rect(100, 100, 500, 600)));
    // Moving onto the front window lights the front window itself.
    overlay.state.borrow_mut().on_move(at(600, 230), false);
    assert_eq!(lit(&overlay), Some(front));
}

#[test]
fn zone_mostly_covered_part_is_dropped_but_the_window_level_stays() {
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 1280, 720), false);
    overlay.set_zones_light(ZonesLight::Always);
    let back = rect(100, 100, 900, 600);
    // Covers x = 300..900 of `back`, leaving only 200/800 (25% < 1/3) uncovered on the left.
    let front = rect(300, 50, 1100, 650);
    // Wide row: only 150/700 (21% < 1/3) uncovered -> dropped.
    let wide_row = rect(150, 200, 850, 260);
    // Small image entirely in the uncovered left strip -> kept.
    let small_btn = rect(120, 300, 280, 400);
    let back_tree = ZoneTree::new(
        back,
        [
            Zone {
                rect: wide_row,
                kind: ZoneKind::Part,
                depth: 1,
                control: 50_007,
            },
            Zone {
                rect: small_btn,
                kind: ZoneKind::Part,
                depth: 1,
                control: 50_006,
            },
        ],
    );
    let front_tree = ZoneTree::new(front, []);
    {
        let mut state = overlay.state.borrow_mut();
        state.rectangle_zones = RectangleZones::Parts;
        state.zone_source = Some(Box::new(FakeZones {
            windows: vec![
                WindowInfo {
                    id: 99,
                    bounds: front,
                    title: "Front".into(),
                },
                WindowInfo {
                    id: 77,
                    bounds: back,
                    title: "Chat".into(),
                },
                WindowInfo {
                    id: DESKTOP,
                    bounds: rect(0, 0, 1280, 720),
                    title: "Program Manager".into(),
                },
            ],
            trees: HashMap::from([(99, front_tree), (77, back_tree)]),
            desktop: vec![DESKTOP],
            later: None,
        }));
    }
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show_with_lazy_windows(frozen, Mode::Rectangle, false, Activation::Focused)
        .unwrap();
    settle_frames(&mut overlay);

    // Over the mostly-covered row: the row goes, and the window's level, though only a
    // quarter of it shows, stays as its uncovered strip.
    let strip = rect(100, 100, 300, 600);
    overlay.state.borrow_mut().on_move(at(200, 230), false);
    assert_eq!(lit(&overlay), Some(strip));
    // Over the fully-uncovered button: kept, and wheel up steps to the window's strip.
    overlay.state.borrow_mut().on_move(at(170, 330), false);
    assert_eq!(lit(&overlay), Some(small_btn));
    assert!(overlay.state.borrow_mut().zone_wheel(120));
    assert_eq!(lit(&overlay), Some(strip));
}

/// Hover moves along a row from `from`, one every 8 ms (a 125 Hz mouse) from `t0` + `start`
/// ms, `step` px apart: what lights after each.
fn glide(
    overlay: &Overlay,
    t0: Instant,
    start: u64,
    from: Point,
    step: i32,
    moves: i32,
) -> Vec<Option<Rect>> {
    (0..moves)
        .map(|i| {
            let ms = start + 8 * u64::try_from(i).unwrap();
            let p = at(from.x + step * i, from.y);
            overlay
                .state
                .borrow_mut()
                .hover_zone_at(p, t0 + Duration::from_millis(ms));
            lit(overlay)
        })
        .collect()
}

#[test]
fn zone_settled_lights_nothing_while_travelling_and_lights_once_the_pointer_settles() {
    let overlay = settled_overlay(false);
    let t0 = Instant::now();
    // 4 px a report at 100 % is 500 DIP/s: travelling across the pane and the button.
    let travel = glide(&overlay, t0, 0, at(160, 230), 4, 25);
    assert!(travel.iter().all(Option::is_none), "{travel:?}");
    // 1 px a report (125 DIP/s) on the button: lit once slow (from the fourth slow
    // report, 32 ms of them) for the dwell (110 ms).
    let slow = glide(&overlay, t0, 200, at(250, 230), 1, 20);
    let first = slow.iter().position(Option::is_some);
    assert_eq!(first, Some(18), "{slow:?}");
    assert_eq!(slow.last(), Some(&Some(button())));
    // Away fast (40 px a report): the zone goes as the pointer leaves it, and nothing
    // else lights on the way.
    let away = glide(&overlay, t0, 360, at(290, 230), 40, 8);
    assert_eq!(away[0], Some(button()), "kept while the pointer is in it");
    assert!(away[1..].iter().all(Option::is_none), "{away:?}");
    // A rest lights where the pointer stopped (in the window, past the pane), by the
    // lens's timer alone.
    let last = t0 + Duration::from_millis(360 + 8 * 7);
    overlay
        .state
        .borrow_mut()
        .on_loupe_timer(last + Duration::from_millis(140));
    assert_eq!(lit(&overlay), Some(window()));
}

#[test]
fn zone_settled_lens_clock_is_set_for_the_dwell_itself() {
    use super::super::loupe::REST_DWELL;
    let armed = |o: &Overlay| {
        o.state
            .borrow()
            .lens_clock
            .as_ref()
            .and_then(crate::late_latch::LatchTimer::armed)
    };
    let overlay = settled_overlay(false);
    overlay.state.borrow_mut().lens_clock = crate::late_latch::LatchTimer::new();
    let t0 = Instant::now();
    // Travel: the clock is set once, for the first move's rest dwell; the moves after it
    // only move the deadline, set nothing.
    let travel = glide(&overlay, t0, 0, at(160, 230), 4, 25);
    assert!(travel.iter().all(Option::is_none), "{travel:?}");
    assert_eq!(armed(&overlay), Some(t0 + REST_DWELL));
    // It fires early: set again for the last move's dwell to the instant, not a tick on.
    let last = t0 + Duration::from_millis(8 * 24);
    overlay.state.borrow_mut().on_lens_clock(t0 + REST_DWELL);
    assert_eq!(lit(&overlay), None);
    assert_eq!(armed(&overlay), Some(last + REST_DWELL));
    // At that instant the zone under the resting pointer lights.
    overlay.state.borrow_mut().on_lens_clock(last + REST_DWELL);
    assert_eq!(lit(&overlay), Some(button()));
}

#[test]
fn zone_settled_click_before_the_light_takes_the_zone_only_where_the_selection_stands() {
    // Quick markup: a click on an unlit button takes it; a drag from there draws.
    let overlay = settled_overlay(true);
    overlay.state.borrow_mut().on_move(ON_BUTTON, false);
    assert_eq!(lit(&overlay), None, "not settled yet");
    overlay.state.borrow_mut().on_down(ON_BUTTON);
    overlay.state.borrow_mut().on_up(ON_BUTTON);
    let (region, strip, _) = selection_and_strip(&overlay);
    assert_eq!(region, Some(Region::Rect(button())));
    assert_eq!(strip, Some(button()), "standing, with its toolbar");
    let overlay = settled_overlay(true);
    let end = at(400, 400);
    overlay.state.borrow_mut().on_move(ON_BUTTON, false);
    overlay.state.borrow_mut().on_down(ON_BUTTON);
    overlay.state.borrow_mut().on_move(end, true);
    assert_eq!(lit(&overlay), None, "a drag never shows the zone");
    overlay.state.borrow_mut().on_up(end);
    let (region, _, _) = selection_and_strip(&overlay);
    assert_eq!(
        region,
        Some(Region::Rect(Rect::from_points(ON_BUTTON, end)))
    );
    // Without Quick markup the click would capture at once what never showed: a plain
    // click, which takes nothing.
    let mut plain = settled_overlay(false);
    plain.state.borrow_mut().on_move(ON_BUTTON, false);
    click_at(&mut plain, ON_BUTTON);
    assert!(plain.take_result().is_none());
}

#[test]
fn zone_settled_changes_nothing_under_a_resting_pointer() {
    let after = |o: &Overlay, ms: u64| {
        o.state
            .borrow_mut()
            .on_loupe_timer(Instant::now() + Duration::from_millis(ms));
    };
    // Opened with the pointer on the button: nothing lights until it moves, a move message
    // where it opened included.
    let overlay = settled_overlay_at(false, || Some(ON_BUTTON));
    // From here on the moves' own positions count, not a read of the pointer.
    overlay.state.borrow_mut().pointer_now = || None;
    after(&overlay, 1000);
    assert_eq!(lit(&overlay), None, "nothing at the open");
    overlay.state.borrow_mut().on_move(ON_BUTTON, false);
    after(&overlay, 1000);
    assert_eq!(lit(&overlay), None, "no move yet");
    // The button's part still on its way: the pane lights once the pointer rests.
    overlay.state.borrow_mut().zone_source =
        Some(Box::new(app_zones(app_tree(false), Some(app_tree(true)))));
    overlay.state.borrow_mut().on_move(at(251, 230), false);
    after(&overlay, 1000);
    assert_eq!(lit(&overlay), Some(pane()));
    // The part comes in under the resting pointer: nothing changes; the next move picks
    // with it.
    overlay.state.borrow_mut().take_zones();
    assert_eq!(lit(&overlay), Some(pane()), "nothing changes at rest");
    overlay.state.borrow_mut().on_move(at(252, 230), false);
    assert_eq!(lit(&overlay), Some(button()));
}

/// The cost of one hover move over zones, as the move handler pays it (the clock read
/// included): a zigzag across the window, the pane and the button, many rounds, the median
/// printed, and a crawl over the pane's and the button's edge at 125 DIP/s; each with zones
/// lighting under every move and settled (the zigzag travels, the crawl lights once
/// settled). Moves are
/// 8 ms apart on the pace's clock. A release build only: `cargo nextest run --release -p
/// snip-core -E 'test(zones_bench_hover_per_move)' --run-ignored only --no-capture`.
#[test]
#[ignore = "micro-bench: run in release with --run-ignored only"]
fn zones_bench_hover_per_move() {
    let zigzag: Vec<Point> = (0..400)
        .map(|i| {
            let t = i % 200;
            at(110 + t * 4, 110 + (t * 7) % 480)
        })
        .collect();
    let crawl: Vec<Point> = (0..400)
        .map(|i| {
            let t = i % 200;
            at(160 + if t < 100 { t } else { 200 - t }, 230)
        })
        .collect();
    let runs = [
        ("always, zigzag", ZonesLight::Always, &zigzag),
        ("settled, zigzag (travelling)", ZonesLight::Settled, &zigzag),
        ("always, crawl", ZonesLight::Always, &crawl),
        ("settled, crawl (slow, lit)", ZonesLight::Settled, &crawl),
    ];
    let reps = 25;
    let mut medians = [Vec::new(), Vec::new(), Vec::new(), Vec::new()];
    let overlays: Vec<Overlay> = runs
        .iter()
        .map(|(_, light, _)| overlay_lit(false, RectangleZones::Parts, false, *light))
        .collect();
    let t0 = Instant::now();
    let mut tick = 0u64;
    // Interleaved rounds, so a busy moment of the PC falls on all of them alike.
    for _ in 0..41 {
        for (k, (_, _, path)) in runs.iter().enumerate() {
            let mut state = overlays[k].state.borrow_mut();
            let start = Instant::now();
            for _ in 0..reps {
                for &p in path.iter() {
                    tick += 8;
                    std::hint::black_box(Instant::now());
                    let now = t0 + Duration::from_millis(tick);
                    std::hint::black_box(state.hover_zone_at(std::hint::black_box(p), now));
                }
            }
            medians[k].push(start.elapsed().as_nanos() as f64 / (reps * path.len()) as f64);
        }
    }
    for (k, (name, _, _)) in runs.iter().enumerate() {
        let m = &mut medians[k];
        m.sort_by(f64::total_cmp);
        eprintln!(
            "zones hover, {name}: median {:.1} ns/move (p10 {:.1}, p90 {:.1})",
            m[20], m[4], m[36]
        );
    }
}

/// [`overlay_with_zones`] with parts and Windows' animations on, the marks unveiled and the
/// entrance's fades over, nothing lit.
fn zones_animated() -> Overlay {
    let (overlay, layout) = hidden_overlay(rect(0, 0, 1280, 720), true);
    let mut overlay = zones_shown(
        overlay,
        layout,
        false,
        RectangleZones::Parts,
        false,
        ZonesLight::Always,
    );
    // The marks unveiled and the entrance over.
    let unveiled = run_until(&mut overlay, Duration::from_secs(1), |o| {
        o.state.borrow().windows[0].stack.marks_set() == MarksSet::Held(1.0)
    });
    assert!(unveiled, "the marks came");
    end_fades(&mut overlay);
    overlay
}

/// [`zones_animated`], the button lit with its line held on the compositor's highlight
/// layer and its entrance over.
fn button_lit_on_the_compositor() -> Overlay {
    let mut overlay = zones_animated();
    overlay.state.borrow_mut().on_move(ON_BUTTON, false);
    settle_frames(&mut overlay);
    let shown = overlay.state.borrow().windows[0].line.shown();
    let Some((at, came_in)) = shown else {
        panic!("not held on the compositor");
    };
    assert_eq!(at, button());
    // Its entrance over: in full.
    run_until(&mut overlay, Duration::from_secs(1), |_| {
        Instant::now() >= came_in + snip_render::MARKS_FADE
    });
    overlay
}

/// How the highlight layer's opacity was last set.
fn highlight_set(overlay: &Overlay) -> MarksSet {
    overlay.state.borrow().windows[0].stack.highlight_set()
}

/// A layer goes as marks that go ([`snip_render::MARKS_FADE`], linear), to nothing.
#[track_caller]
fn leaves_as_a_line(set: MarksSet) {
    let MarksSet::Fading { to, seconds } = set else {
        panic!("held, not fading: {set:?}");
    };
    assert_eq!(to, 0.0);
    assert!(
        seconds > 0.0 && seconds <= snip_render::MARKS_FADE.as_secs_f64() + 1e-6,
        "{seconds} s"
    );
}

#[test]
fn zone_line_leaves_as_a_line_at_the_exit_not_on_the_dim_s_long_tail() {
    let mut overlay = button_lit_on_the_compositor();
    click_at(&mut overlay, ON_BUTTON);
    let fading = run_until(&mut overlay, Duration::from_secs(1), |o| {
        o.state.borrow().windows[0].fade.is_some()
    });
    assert!(fading, "the exit's fade runs");
    // The dim fades over the exit's 350 ms; the line held on the compositor, and the marks,
    // go as marks go.
    leaves_as_a_line(highlight_set(&overlay));
    leaves_as_a_line(overlay.state.borrow().windows[0].stack.marks_set());
    assert_eq!(copied(&mut overlay), Some(Region::Rect(button())));
}

#[test]
fn zone_space_takes_the_line_away_with_the_light_on_the_compositor() {
    let mut overlay = button_lit_on_the_compositor();
    overlay.state.borrow_mut().on_key(VK_SPACE.0, NO_MODS);
    let gone = run_until(&mut overlay, Duration::from_secs(1), |o| {
        o.state.borrow().windows[0].line.shown().is_none()
    });
    assert!(gone, "the line's layer let go");
    // The line fades out where it is on the compositor, from the moment the light's cover
    // starts fading in over it; the marks paint no copy of the line.
    leaves_as_a_line(highlight_set(&overlay));
    let state = overlay.state.borrow();
    let s = state.session.as_ref().unwrap();
    let leave = s
        .marks_motion
        .compositor_leave()
        .expect("left on the compositor");
    let at_once = s.marks_motion.motion(leave.since);
    let light = at_once.light_fade.expect("the light goes");
    assert_eq!(
        (leave.rect, light.rect, light.since),
        (button(), button(), leave.since)
    );
    assert_eq!(at_once.ghost, None);
}

/// A window that forgets what its layers show (a theme's change, the pointer-free picture)
/// still knows its highlight layer shows a line: the line goes as it always does when the
/// pointer leaves before the next frame, never left on screen.
#[test]
fn zone_line_forgotten_by_a_repaint_still_leaves_when_the_pointer_does() {
    let mut overlay = button_lit_on_the_compositor();
    overlay.state.borrow_mut().windows[0].forget_marks();
    overlay.state.borrow_mut().on_move(at(1000, 650), false);
    settle_frames(&mut overlay);
    assert_eq!(lit(&overlay), None);
    assert_eq!(overlay.state.borrow().windows[0].line.shown(), None);
    leaves_as_a_line(highlight_set(&overlay));
}

/// The zone lines one window shows, by layer: those shown (coming in or held) and those
/// still leaving.
#[derive(Debug, Default)]
struct Lines {
    shown: Vec<(&'static str, Rect)>,
    leaving: Vec<(&'static str, Rect)>,
}

fn lines(overlay: &Overlay) -> Lines {
    let state = overlay.state.borrow();
    let w = &state.windows[0];
    let now = Instant::now();
    let mut l = Lines::default();
    match w.line.state() {
        super::super::line::LayerLine::Shown { rect, .. } => l.shown.push(("highlight", rect)),
        super::super::line::LayerLine::Leaving { rect, .. } if w.line.on_screen(now).is_some() => {
            l.leaving.push(("highlight", rect));
        }
        _ => {}
    }
    let (line, ghost) = w.marks_lines;
    if let Some(r) = line {
        l.shown.push(("marks", r));
    }
    if let Some(g) = ghost {
        l.leaving.push((
            "marks",
            rect(
                g.left.floor() as i32,
                g.top.floor() as i32,
                g.right.ceil() as i32,
                g.bottom.ceil() as i32,
            ),
        ));
    }
    // The layer holds one line's pixels at most: the one it shows or lets leave.
    let held = w
        .line
        .on_screen(now)
        .or_else(|| w.line.shown().map(|(r, _)| r));
    if let Some(p) = w.line.painted() {
        assert!(
            held.is_none_or(|h| h == p),
            "the layer holds {p:?}'s pixels while it shows {held:?}"
        );
    }
    l
}

/// At most one line shown across both layers, at `step`.
#[track_caller]
fn one_line_at_most(overlay: &Overlay, step: &str) -> Lines {
    let l = lines(overlay);
    assert!(l.shown.len() <= 1, "{step}: two lines shown: {l:?}");
    l
}

/// Once every fade of `step` is over: no line leaving, and the one shown is `want`.
#[track_caller]
fn settles_on(overlay: &mut Overlay, step: &str, want: Option<(&str, Rect)>) {
    settle_frames(overlay);
    let over = Instant::now() + snip_render::MARKS_FADE + Duration::from_millis(30);
    run_until(overlay, Duration::from_secs(1), |_| Instant::now() >= over);
    settle_frames(overlay);
    let l = one_line_at_most(overlay, step);
    assert!(l.leaving.is_empty(), "{step}: a line left behind: {l:?}");
    assert_eq!(l.shown.first().copied(), want, "{step}");
}

#[test]
fn zone_line_is_never_shown_twice_nor_left_behind() {
    let mut overlay = zones_animated();
    let pane_at = at(400, 400);
    let nowhere = at(1000, 650);
    let step = |overlay: &mut Overlay, f: &dyn Fn(&mut State)| {
        f(&mut overlay.state.borrow_mut());
        turn(overlay);
    };
    // Hover A: the button comes in on the compositor.
    step(&mut overlay, &|s| s.on_move(ON_BUTTON, false));
    let l = one_line_at_most(&overlay, "hover A");
    assert_eq!(l.shown, [("highlight", button())]);
    // B mid-fade: the marks take the line back and fly it to the pane.
    step(&mut overlay, &|s| s.on_move(pane_at, false));
    let l = one_line_at_most(&overlay, "quick hover B");
    assert_eq!(l.shown, [("marks", pane())]);
    settles_on(&mut overlay, "B", Some(("marks", pane())));
    // The light disarmed (the pointer leaves), then armed again mid-fade on the button.
    step(&mut overlay, &|s| s.on_move(nowhere, false));
    let l = one_line_at_most(&overlay, "disarm");
    assert!(l.shown.is_empty(), "disarm: {l:?}");
    step(&mut overlay, &|s| s.on_move(ON_BUTTON, false));
    one_line_at_most(&overlay, "arm");
    // Space mid-entrance: it leaves where it is; Space again mid-leave: back on the marks.
    step(&mut overlay, &|s| {
        s.on_key(VK_SPACE.0, NO_MODS);
    });
    let l = one_line_at_most(&overlay, "mute");
    assert!(l.shown.is_empty(), "mute: {l:?}");
    step(&mut overlay, &|s| {
        s.on_key(VK_SPACE.0, NO_MODS);
    });
    one_line_at_most(&overlay, "unmute");
    settles_on(&mut overlay, "unmute", Some(("marks", button())));
    // C from nothing: the pane on the compositor, over a layer that held the button.
    step(&mut overlay, &|s| s.on_move(nowhere, false));
    settles_on(&mut overlay, "nothing lit", None);
    step(&mut overlay, &|s| s.on_move(pane_at, false));
    let l = one_line_at_most(&overlay, "hover C");
    assert_eq!(l.shown, [("highlight", pane())]);
    assert_eq!(
        overlay.state.borrow().windows[0].line.painted(),
        Some(pane()),
        "the button's pixels cleared"
    );
    settles_on(&mut overlay, "C", Some(("highlight", pane())));
    // The exit: one line at most while it fades, none after.
    click_at(&mut overlay, pane_at);
    one_line_at_most(&overlay, "exit");
    let over = run_until(&mut overlay, Duration::from_secs(2), |o| {
        let s = o.state.borrow();
        s.session.is_none() && s.exit.is_none()
    });
    assert!(over, "the exit ended");
    let state = overlay.state.borrow();
    let w = &state.windows[0];
    assert_eq!(
        w.line.on_screen(Instant::now()),
        None,
        "no line after the exit"
    );
    assert_eq!(w.line.painted(), None, "no pixels kept");
}
