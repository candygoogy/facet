//! Rectangle mode's zones, with a stand-in for the workers that has one window's tree
//! ready: a window, a pane in it and in the pane a part worth a screenshot (an image, named
//! `button` from before the default level skipped leaf controls).

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use snip_capture::Wake;
use snip_geometry::{Zone, ZoneKind, ZoneTree};
use snip_render::MarksSet;
use snip_settings::{RectangleZones, ZonesLight};

use super::super::zones::{
    CLICK_SLOP_DIP, CRUMB_SHOWS, FIRST_TUNE, LATE_PARTS, STEP_UP_HOLD, WARM_REST, ZONES_HINT,
    ZONES_HINT_REST, ZONES_HINT_TIMES, breadcrumb, click_slop_px,
};
use super::*;

#[derive(Default)]
struct FakeZones {
    windows_requested: Rc<Cell<bool>>,
    list_pending: bool,
    windows: Vec<WindowInfo>,
    trees: HashMap<u64, ZoneTree>,
    /// The shell's desktop windows among `windows`.
    desktop: Vec<u64>,
    desktop_checks: Option<Rc<RefCell<Vec<u64>>>>,
    /// A tree a worker delivers at the next poll.
    later: Option<(u64, ZoneTree)>,
    refining_child: bool,
    /// The reply is queued already. Otherwise it comes with the worker wake.
    queued_at_rest: bool,
    /// A window of `windows` whose bounds that poll changes in place: the list keeps its
    /// address and length.
    moves: Option<(usize, Rect)>,
    /// The windows asked for ahead, in order.
    ahead: Rc<RefCell<Vec<u64>>>,
    /// How many times the window list was asked for at a key press.
    lists_ahead: Rc<Cell<u32>>,
    /// The windows whose zones were asked for at the pointer, in order.
    requests: Rc<RefCell<Vec<u64>>>,
    /// The windows whose picture was handed over for panes, in order.
    panels: Rc<RefCell<Vec<u64>>>,
    /// A shell band window's box whose card is still being looked for: found at the poll
    /// that applies `moves`.
    card: Option<Rect>,
}

impl ZoneProvider for FakeZones {
    fn begin_session(&mut self, _wake: Wake) {}
    fn end_session(&mut self) {}
    fn windows_ahead(&mut self) {
        self.lists_ahead.set(self.lists_ahead.get() + 1);
    }
    fn request_windows(&mut self) {
        self.windows_requested.set(true);
    }
    fn windows(&self) -> Option<&[WindowInfo]> {
        (!self.list_pending).then_some(&self.windows)
    }
    fn is_desktop(&self, id: u64) -> bool {
        if let Some(checks) = &self.desktop_checks {
            checks.borrow_mut().push(id);
        }
        self.desktop.contains(&id)
    }
    fn request_at(&mut self, id: u64, _window: Rect, _p: Point) -> Option<Rect> {
        self.requests.borrow_mut().push(id);
        None
    }
    fn prefetch(&mut self, id: u64, _window: Rect) {
        self.ahead.borrow_mut().push(id);
    }
    fn poll(&mut self) -> bool {
        if std::mem::take(&mut self.list_pending) {
            return true;
        }
        let moved = self.moves.take().map(|(i, bounds)| {
            self.windows[i].bounds = bounds;
            self.card = None;
        });
        let tree = self
            .later
            .take()
            .map(|(id, tree)| self.trees.insert(id, tree));
        moved.is_some() || tree.is_some()
    }
    fn get(&self, id: u64) -> Option<&ZoneTree> {
        self.trees.get(&id)
    }
    fn refining_child(&self, id: u64) -> bool {
        self.refining_child && id == 77
    }
    fn poll_ready_parts(&mut self, id: u64, current: ZoneKind, _p: Point) -> bool {
        id == 77
            && self.queued_at_rest
            && (current == ZoneKind::Child
                || self.later.as_ref().is_some_and(|(window, tree)| {
                    *window == id && tree.len() > tree.child_count() + 1
                }))
            && self.poll()
    }
    fn needs_panels(&self, id: u64) -> bool {
        self.get(id).is_some_and(|tree| tree.len() == 1)
    }
    fn request_panels(&mut self, id: u64, bounds: Rect, grid: &Arc<LumaGrid>, above: &[Rect]) {
        assert_eq!(bounds.size(), grid.size);
        assert!(above.is_empty());
        self.panels.borrow_mut().push(id);
        self.later = Some((id, app_tree(true)));
    }
    fn card_pending_at(&self, p: Point) -> bool {
        self.card.is_some_and(|b| b.contains(p))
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
    let (overlay, layout) = zone_fixture();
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
    let (overlay, layout) = zone_fixture();
    zones_shown(overlay, layout, quick_markup, setting, magnetic, light)
}

fn zones_shown(
    overlay: Overlay,
    layout: Layout,
    quick_markup: bool,
    setting: RectangleZones,
    magnetic: bool,
    light: ZonesLight,
) -> Overlay {
    let source = app_zones(app_tree(true), None);
    zones_shown_with(
        overlay,
        layout,
        quick_markup,
        setting,
        magnetic,
        light,
        source,
    )
}

fn zone_fixture() -> (Overlay, Layout) {
    hidden_overlay(rect(0, 0, 1280, 720), false)
}

fn zone_window(id: u64, bounds: Rect) -> WindowInfo {
    WindowInfo {
        id,
        bounds,
        title: String::new(),
    }
}

/// Parts with neither Quick Markup nor magnetic snapping.
fn show_parts(overlay: Overlay, layout: Layout, light: ZonesLight, source: FakeZones) -> Overlay {
    zones_shown_with(
        overlay,
        layout,
        false,
        RectangleZones::Parts,
        false,
        light,
        source,
    )
}

/// [`zones_shown`] with `source`'s zones.
fn zones_shown_with(
    mut overlay: Overlay,
    layout: Layout,
    quick_markup: bool,
    setting: RectangleZones,
    magnetic: bool,
    light: ZonesLight,
    source: FakeZones,
) -> Overlay {
    overlay.set_magnetic_edges(magnetic);
    overlay.set_rectangle_zones(setting);
    show_zone_session(&mut overlay, &layout, quick_markup, light, source);
    overlay
}

fn show_zone_session(
    overlay: &mut Overlay,
    layout: &Layout,
    quick_markup: bool,
    light: ZonesLight,
    source: FakeZones,
) {
    overlay.set_zones_light(light);
    overlay.set_zone_source(Box::new(source));
    let frozen = grey_frozen(overlay, layout);
    overlay
        .show_with_lazy_windows(frozen, Mode::Rectangle, quick_markup, Activation::Focused)
        .unwrap();
    settle_frames(overlay);
}

fn zone(rect: Rect, kind: ZoneKind, control: u16) -> Zone {
    Zone {
        rect,
        kind,
        depth: 0,
        raw_depth: 0,
        control,
    }
}

/// The app's tree: the window, the pane, and the button when `button`.
fn app_tree(button: bool) -> ZoneTree {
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
                title: "App".into(),
                ..zone_window(77, window())
            },
            WindowInfo {
                title: "Program Manager".into(),
                ..zone_window(DESKTOP, rect(0, 0, 1280, 720))
            },
        ],
        trees: HashMap::from([(77, tree)]),
        desktop: vec![DESKTOP],
        later: later.map(|t| (77, t)),
        ..Default::default()
    }
}

#[test]
fn standalone_picker_and_extractor_skip_the_zone_window_list() {
    for picker in [true, false] {
        let (mut overlay, layout) = zone_fixture();
        overlay.set_text(true, TextSink::new(|_| {}));
        overlay.set_rectangle_zones(RectangleZones::Parts);
        let source = app_zones(app_tree(true), None);
        let requested = Rc::clone(&source.windows_requested);
        overlay.set_zone_source(Box::new(source));
        let frozen = grey_frozen(&mut overlay, &layout);
        if picker {
            overlay.show_picker(frozen, Activation::Focused).unwrap();
        } else {
            let options = ExtractorOptions {
                auto_copy: false,
                remove_line_breaks: true,
            };
            overlay
                .show_extractor(frozen, options, Activation::Focused)
                .unwrap();
        }
        settle_frames(&mut overlay);
        assert!(!requested.get());
    }
}

#[test]
fn a_tool_opened_before_zone_preparation_can_still_return_to_zones() {
    for picker in [true, false] {
        let (mut overlay, layout) = zone_fixture();
        overlay.set_text(true, TextSink::new(|_| {}));
        overlay.set_rectangle_zones(RectangleZones::Parts);
        show_grey(&mut overlay, &layout, Mode::Rectangle, true);
        let source = app_zones(app_tree(true), None);
        let requested = Rc::clone(&source.windows_requested);
        overlay.set_zone_source(Box::new(source));
        let mut state = overlay.state.borrow_mut();
        if picker {
            state.open_picker();
        } else {
            state.open_extractor();
        }
        let s = state.session.as_ref().unwrap();
        assert!(s.is_picker() || s.is_extractor());
        state.begin_zones();
        assert!(requested.get());
    }
}

/// What the highlight lights.
fn lit(overlay: &Overlay) -> Option<Rect> {
    let state = overlay.state.borrow();
    state.session.as_ref().unwrap().selection.hover_rect()
}

/// Nothing of the zone line shows further from the zone it lies round than the line's own
/// reach, whatever its layer's scale does: the layer is clipped there by a parent no scale
/// moves, and the scale is on the layer only while a line closes in. (A line stretched to
/// twice its height, its sides running up to the top of the screen from a card that was
/// lit as it should be, 2026-12-17.)
#[test]
fn the_zone_line_shows_nothing_beyond_its_reach_round_the_lit_zone() {
    let mut overlay = overlay_with_zones(false, RectangleZones::Parts);
    overlay.state.borrow_mut().on_move(ON_BUTTON, false);
    assert_eq!(lit(&overlay), Some(button()));
    let placed = |o: &Overlay| o.state.borrow().windows[0].line.placed();
    assert!(run_until(&mut overlay, Duration::from_millis(300), |o| {
        placed(o) == Some(button())
    }));
    let state = overlay.state.borrow();
    let w = &state.windows[0];
    assert_eq!(
        w.stack.highlight_guard(),
        Some(super::super::line::line_guard(button(), 100))
    );
    assert!(!w.stack.highlight_closing(), "scaled while it rests");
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

/// The pane's few pixels beside the button are no target of their own: crossing them
/// keeps the button lit instead of flashing the pane between neighbours.
#[test]
fn zone_hover_just_beside_a_part_keeps_the_part_lit() {
    let overlay = overlay_with_zones(false, RectangleZones::Parts);
    overlay.state.borrow_mut().on_move(at(325, 230), false);
    assert_eq!(lit(&overlay), Some(button()));
    overlay.state.borrow_mut().on_move(at(340, 230), false);
    assert_eq!(lit(&overlay), Some(pane()), "further away the pane lights");
}

/// A click on a lit zone takes it: copied at once without Quick markup; with it, a press
/// that slips within 4 DIP (diagonally, then along one axis) is still a click.
#[test]
fn zone_click_takes_the_lit_zone_and_a_press_slips_4_dip_and_still_clicks() {
    let mut overlay = overlay_with_zones(false, RectangleZones::Parts);
    click_at(&mut overlay, ON_BUTTON);
    assert_eq!(
        copied(&mut overlay),
        Some(Region::Rect(button())),
        "a plain click copies"
    );

    assert_eq!(
        [100, 125, 150, 200].map(click_slop_px),
        [4, 5, 6, 8],
        "4 DIP at each scale"
    );
    // At 100 %, 3 px on one axis was a drag before; it is a click now.
    drop(overlay);
    let overlay = overlay_with_zones(true, RectangleZones::Parts);
    let near = at(ON_BUTTON.x + MIN_DRAG_PX - 1, ON_BUTTON.y + MIN_DRAG_PX - 1);
    let slipped = at(ON_BUTTON.x + MIN_DRAG_PX, ON_BUTTON.y);
    overlay.state.borrow_mut().on_move(ON_BUTTON, false);
    overlay.state.borrow_mut().on_down(ON_BUTTON);
    overlay.state.borrow_mut().on_move(near, true);
    assert_eq!(
        lit(&overlay),
        Some(button()),
        "still lit, slipped diagonally"
    );
    overlay.state.borrow_mut().on_move(slipped, true);
    assert_eq!(
        lit(&overlay),
        Some(button()),
        "still lit, slipped on one axis"
    );
    overlay.state.borrow_mut().on_up(slipped);
    let (region, strip, _) = selection_and_strip(&overlay);
    assert_eq!(region, Some(Region::Rect(button())));
    assert_eq!(strip, Some(button()), "standing, with its toolbar");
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
fn the_watch_resumes_edge_snapping_after_a_lost_clean_message() {
    let overlay = overlay_with_zones(false, RectangleZones::Windows);
    let mut state = overlay.state.borrow_mut();
    let bounds = state.layout.virtual_bounds();
    let session = state.session.as_mut().unwrap();
    let frozen = session.frozen.as_mut().unwrap();
    frozen
        .clean_when_waited_for(0, snip_geometry::Bitmap::new(bounds.size()))
        .unwrap();
    frozen.expire_clean_for_test(0);
    state.watch();
    let session = state.session.as_mut().unwrap();
    let frozen = session.frozen.as_ref().unwrap();
    assert_eq!(frozen.notes()[0].clean(), CleanPicture::Pending);
    session.magnetic.start_pixels(frozen, bounds);
    assert!(matches!(
        session.magnetic.pixels,
        MagneticPixels::Waiting(_)
    ));

    state.watch();
    let session = state.session.as_mut().unwrap();
    let frozen = session.frozen.as_ref().unwrap();
    assert_eq!(frozen.notes()[0].clean(), CleanPicture::NotDelivered);
    session.magnetic.start_pixels(frozen, bounds);
    assert!(matches!(
        session.magnetic.pixels,
        MagneticPixels::Reading(_)
    ));
}

#[test]
fn deferred_windows_keep_zone_targets_after_the_monitors_until_the_next_tree() {
    let monitor = rect(0, 0, 1280, 720);
    let layout = single_monitor(monitor);
    let mut magnetic = MagneticState::for_windows(&[], &layout, true);
    magnetic.set_zone_rects([pane(), button()].into_iter());
    magnetic.set_window_rects(vec![window()], &layout);
    assert_eq!(magnetic.window_rects, [window(), monitor, pane(), button()]);
    magnetic.set_zone_rects([button()].into_iter());
    assert_eq!(magnetic.window_rects, [window(), monitor, button()]);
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

fn painted_button(quick_markup: bool) -> Overlay {
    painted_button_with(quick_markup, |_| {})
}

fn painted_button_with(quick_markup: bool, configure: impl FnOnce(&mut Overlay)) -> Overlay {
    let (mut overlay, layout) = zone_fixture();
    configure(&mut overlay);
    let mut overlay = zones_shown(
        overlay,
        layout,
        quick_markup,
        RectangleZones::Parts,
        false,
        ZonesLight::Always,
    );
    overlay.state.borrow_mut().on_move(ON_BUTTON, false);
    settle_frames(&mut overlay);
    assert_eq!(lit(&overlay), Some(button()));
    overlay
}

fn zone_ctrl(overlay: &Overlay, down: bool) {
    CTRL_HELD.set(down);
    let msg = if down { WM_KEYDOWN } else { WM_KEYUP };
    if down {
        crate::win_input::hold_keys_for_tests(&[VK_CONTROL.0]);
    } else {
        crate::win_input::hold_keys_for_tests(&[]);
    }
    zone_key_message(overlay, msg, VK_CONTROL.0, false);
}

fn zone_key_message(overlay: &Overlay, msg: u32, vk: u16, repeat: bool) {
    let mut state = overlay.state.borrow_mut();
    let hwnd = state.windows[0].hwnd;
    state.handle_message(
        hwnd,
        msg,
        WPARAM(vk.into()),
        LPARAM(isize::from(repeat) << 30),
    );
}

fn zone_shortcut(overlay: &Overlay, letter: u8) {
    zone_ctrl(overlay, true);
    zone_key_message(overlay, WM_KEYDOWN, letter.into(), false);
    zone_ctrl(overlay, false);
}

/// Ctrl+C, Ctrl+S and Ctrl+T act on a lit zone directly, without entering Quick markup;
/// a recording overlay ignores them.
#[test]
fn image_shortcuts_act_on_a_lit_zone() {
    // Ctrl+C copies the level the wheel painted.
    let mut overlay = painted_button(true);
    assert!(overlay.state.borrow_mut().on_wheel(120, false));
    settle_frames(&mut overlay);
    zone_shortcut(&overlay, b'C');
    assert_eq!(
        copied(&mut overlay),
        Some(Region::Rect(pane())),
        "Ctrl+C: the wheel's level"
    );

    drop(overlay);
    let mut overlay = painted_button(false);
    overlay.set_selection_magnifier(snip_settings::MagnifierMode::Off);
    zone_shortcut(&overlay, b'C');
    assert_eq!(
        copied(&mut overlay),
        Some(Region::Rect(button())),
        "Ctrl+C with markup and magnifier off"
    );

    drop(overlay);
    let mut overlay = painted_button(true);
    zone_shortcut(&overlay, b'S');
    assert!(
        matches!(overlay.take_result(),
            Some((OverlayResult::SaveAs(Region::Rect(r), None), _)) if r == button()),
        "Ctrl+S saves the lit zone"
    );

    drop(overlay);
    let mut overlay = painted_button(true);
    overlay.set_pins(false);
    zone_shortcut(&overlay, b'T');
    assert!(overlay.take_result().is_none(), "Ctrl+T with pins off");
    overlay.set_pins(true);
    settle_frames(&mut overlay);
    zone_shortcut(&overlay, b'T');
    assert!(
        matches!(overlay.take_result(),
            Some((OverlayResult::Pin(Region::Rect(r), None), _)) if r == button()),
        "Ctrl+T pins the lit zone"
    );

    drop(overlay);
    let mut overlay = painted_button_with(false, |o| o.set_unified_overlay(true));
    zone_shortcut(&overlay, b'C');
    assert_eq!(
        copied(&mut overlay),
        Some(Region::Rect(button())),
        "combined snip: no standing selection needed"
    );

    drop(overlay);
    let mut overlay = painted_button_with(false, |o| o.set_video(true, true));
    for letter in *b"CST" {
        assert_eq!(
            lit(&overlay),
            Some(button()),
            "record, Ctrl+{}",
            letter as char
        );
        zone_shortcut(&overlay, letter);
        assert!(
            overlay.is_open() && overlay.take_result().is_none(),
            "record ignores Ctrl+{}",
            letter as char
        );
    }
}

#[test]
fn a_zone_must_have_been_painted_before_ctrl_goes_down() {
    let mut overlay = settled_overlay(true);
    overlay.state.borrow_mut().on_move(ON_BUTTON, false);
    zone_shortcut(&overlay, b'C');
    // Let the dwell compute its hit without submitting the frame yet.
    assert!(
        overlay
            .state
            .borrow_mut()
            .settle_zone(Instant::now() + Duration::from_secs(1))
    );
    assert_eq!(lit(&overlay), Some(button()));
    zone_shortcut(&overlay, b'C');
    settle_frames(&mut overlay);
    assert!(overlay.is_open() && overlay.take_result().is_none());
    key(&overlay, VK_SPACE.0, NO_MODS);
    assert_eq!(lit(&overlay), None);
    zone_shortcut(&overlay, b'C');
    assert!(overlay.is_open() && overlay.take_result().is_none());
}

#[test]
fn ctrl_ignores_an_unpainted_child_and_late_parts_even_after_lens_onset() {
    for before_ctrl in [true, false] {
        let (mut overlay, lit_at) = window_lit_while_gathering();
        settle_frames(&mut overlay);
        let delivery = lit_at + Duration::from_millis(120);
        if before_ctrl {
            // Compute the hit without the worker handler's immediate redraw.
            let mut state = overlay.state.borrow_mut();
            assert!(state.zone_source.as_mut().unwrap().poll());
            state.hover_zone_at(ON_BUTTON, delivery);
            drop(state);
            assert_eq!(lit(&overlay), Some(button()));
        }
        zone_ctrl(&overlay, true);
        if !before_ctrl {
            overlay.state.borrow_mut().take_zones_at(delivery);
        }
        overlay
            .state
            .borrow_mut()
            .on_loupe_timer(lit_at + Duration::from_secs(1));
        assert_eq!(lit(&overlay), Some(window()));
        key(&overlay, b'C'.into(), CTRL);
        zone_ctrl(&overlay, false);
        assert_eq!(copied(&mut overlay), Some(Region::Rect(window())));
    }
}

#[test]
fn ctrl_keeps_the_painted_child_past_the_step_up_deadline() {
    let t0 = Instant::now() + Duration::from_secs(1);
    let mut overlay = two_parts_lit(t0);
    for (ms, y) in [(168, 300), (176, 312), (184, 324), (192, 336)] {
        overlay
            .state
            .borrow_mut()
            .on_move_at(at(250, y), false, t0 + Duration::from_millis(ms));
    }
    let due = overlay.state.borrow().zones_hold_due().unwrap();
    overlay.state.borrow_mut().redraw();
    settle_frames(&mut overlay);
    zone_ctrl(&overlay, true);
    overlay.state.borrow_mut().on_lens_clock(due);
    key(&overlay, b'C'.into(), CTRL);
    zone_ctrl(&overlay, false);
    assert_eq!(copied(&mut overlay), Some(Region::Rect(left_part())));
}

#[test]
fn ctrl_drag_places_by_hand_even_before_the_first_move() {
    let mut overlay = painted_button(false);
    zone_ctrl(&overlay, true);
    overlay.state.borrow_mut().on_down(ON_BUTTON);
    assert_eq!(lit(&overlay), None);
    let end = at(500, 400);
    overlay.state.borrow_mut().on_move(end, true);
    overlay.state.borrow_mut().on_up(end);
    zone_ctrl(&overlay, false);
    assert_eq!(
        copied(&mut overlay),
        Some(Region::Rect(Rect::from_points(ON_BUTTON, end)))
    );
}

#[test]
fn a_repeat_or_another_shortcut_cannot_take_a_zone_in_the_same_ctrl_hold() {
    let mut overlay = painted_button(true);
    for (first, extra) in [
        (b'C', None),
        (b'E', None),
        (b'T', Some(VK_SHIFT)),
        (b'S', Some(VK_LWIN)),
        (b'C', Some(VK_MENU)),
    ] {
        zone_ctrl(&overlay, true);
        if let Some(modifier) = extra {
            crate::win_input::hold_keys_for_tests(&[VK_CONTROL.0, modifier.0]);
        }
        zone_key_message(
            &overlay,
            WM_KEYDOWN,
            first.into(),
            first == b'C' && extra.is_none(),
        );
        crate::win_input::hold_keys_for_tests(&[VK_CONTROL.0]);
        zone_key_message(&overlay, WM_KEYDOWN, VK_CONTROL.0, true);
        zone_key_message(&overlay, WM_KEYDOWN, b'C'.into(), false);
        zone_ctrl(&overlay, false);
        assert!(overlay.is_open() && overlay.take_result().is_none());
        settle_frames(&mut overlay);
    }
    overlay.state.borrow_mut().on_move(at(400, 400), false);
    settle_frames(&mut overlay);
    zone_shortcut(&overlay, b'C');
    assert_eq!(copied(&mut overlay), Some(Region::Rect(pane())));
}

#[test]
fn unfocused_ctrl_move_without_a_lens_still_places_by_hand() {
    let (mut overlay, _) = game_overlay(true, ZonesLight::Always);
    overlay.set_selection_magnifier(snip_settings::MagnifierMode::Off);
    overlay.state.borrow_mut().on_move(ON_BUTTON, false);
    settle_frames(&mut overlay);
    CTRL_HELD.set(true);
    overlay
        .state
        .borrow_mut()
        .on_move_with_ctrl(at(251, 230), false, Some(true));
    assert_eq!(lit(&overlay), None);
    CTRL_HELD.set(false);
    overlay
        .state
        .borrow_mut()
        .on_move_with_ctrl(ON_BUTTON, false, Some(false));
    assert_eq!(lit(&overlay), Some(button()));
}

#[test]
fn unfocused_ctrl_wheel_and_press_cancel_the_zone_before_any_key_is_routed() {
    for msg in [WM_LBUTTONDOWN, WM_OVERLAY_WHEEL, WM_OVERLAY_HWHEEL] {
        let (mut overlay, _) = game_overlay(true, ZonesLight::Always);
        overlay.state.borrow_mut().on_move(ON_BUTTON, false);
        settle_frames(&mut overlay);
        CTRL_HELD.set(true);
        if msg == WM_LBUTTONDOWN {
            overlay.state.borrow_mut().on_down(ON_BUTTON);
            overlay.state.borrow_mut().on_up(ON_BUTTON);
            assert_eq!(selection_and_strip(&overlay).0, None);
        } else {
            let mut state = overlay.state.borrow_mut();
            let hwnd = state.windows[0].hwnd;
            state.handle_message(hwnd, msg, WPARAM(120 << 16), LPARAM(0));
        }
        CTRL_HELD.set(false);
        assert_eq!(lit(&overlay), None);
    }
}

/// A Ctrl shortcut the hook forwards (no Ctrl-up ever follows) leaves the lit zone lit, with
/// the lens off as with it on: only Ctrl seen with the mouse places by hand.
#[test]
fn unfocused_ctrl_shortcut_without_a_lens_keeps_the_zone_lit() {
    let (mut overlay, _) = game_overlay(true, ZonesLight::Always);
    overlay.set_selection_magnifier(snip_settings::MagnifierMode::Off);
    overlay.state.borrow_mut().on_move(ON_BUTTON, false);
    settle_frames(&mut overlay);
    assert_eq!(lit(&overlay), Some(button()));
    overlay.on_hook_key(hooked_key(b'E'.into(), CTRL));
    assert_eq!(lit(&overlay), Some(button()));
}

#[test]
fn only_a_painted_game_opt_in_can_be_copied_by_the_hook() {
    let (mut overlay, _) = game_overlay(true, ZonesLight::Always);
    let copy = hooked_key(b'C'.into(), CTRL);
    overlay.state.borrow_mut().on_move(ON_GAME, false);
    overlay.on_hook_key(copy);
    assert!(overlay.is_open() && overlay.take_result().is_none());
    overlay.on_hook_key(hooked_key(VK_SPACE.0, NO_MODS));
    settle_frames(&mut overlay);
    overlay.on_hook_key(copy);
    assert_eq!(
        copied(&mut overlay),
        Some(Region::Rect(rect(900, 0, 1280, 720)))
    );
}

#[test]
fn zone_goes_while_ctrl_places_by_hand() {
    let mut overlay = painted_button(false);
    zone_ctrl(&overlay, true);
    overlay.state.borrow_mut().on_move(ON_BUTTON, false);
    assert_eq!(lit(&overlay), Some(button()));
    overlay.state.borrow_mut().on_move(at(251, 230), false);
    assert_eq!(lit(&overlay), None);
    key(&overlay, b'C'.into(), CTRL);
    assert!(overlay.take_result().is_none());
    zone_ctrl(&overlay, false);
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
        .crumb
        .map(|c| t.text[usize::from(c.picked.0)..usize::from(c.picked.1)].to_owned());
    Some((t.text.to_string(), bold))
}

fn breadcrumb_chain(controls: &[u16]) -> Vec<Zone> {
    let mut chain = vec![zone(window(), ZoneKind::Window, 0)];
    chain.extend(
        controls
            .iter()
            .map(|&id| zone(window(), ZoneKind::Part, id)),
    );
    chain
}

#[test]
fn zone_wheel_step_shows_the_chain_as_a_breadcrumb_with_the_picked_level_bold() {
    let overlay = overlay_with_zones(false, RectangleZones::Parts);
    overlay.state.borrow_mut().on_move(ON_BUTTON, false);
    assert!(overlay.state.borrow_mut().zone_wheel(120));
    assert_eq!(
        hint(&overlay),
        Some((
            "Window \u{203a} Panel \u{203a} Image 350 \u{d7} 350".to_owned(),
            Some("Panel".to_owned())
        ))
    );
    // A long chain keeps the window, the picked level with its neighbours and the
    // smallest; the rest is left out.
    // Pane, Group, List, List item, Text, Image.
    let chain = breadcrumb_chain(&[50_033, 50_026, 50_008, 50_007, 50_020, 50_006]);
    let (text, crumb) = breadcrumb(
        &chain,
        3,
        "Page - Personal - Microsoft\u{200b} Edge",
        (800, 500),
    );
    assert_eq!(
        text,
        "Microsoft Edge \u{203a} \u{2026} \u{203a} Section \u{203a} List \u{203a} Item \u{203a} \u{2026} \u{203a} Image 800 \u{d7} 500"
    );
    assert_eq!(
        &text[usize::from(crumb.picked.0)..usize::from(crumb.picked.1)],
        "List"
    );
}

/// Wrappers of the same kind in a row keep their plain name (a number would read as their
/// place on the page): the bold and the size beside it show the step. A document is a
/// page in a browser and content elsewhere.
#[test]
fn zone_breadcrumb_repeats_plain_names_and_says_page_only_in_a_browser() {
    // Document, Group, Group, Group, Image.
    let chain = breadcrumb_chain(&[50_030, 50_026, 50_026, 50_026, 50_006]);
    let (text, crumb) = breadcrumb(&chain, 4, "News - Google Chrome", (640, 360));
    assert_eq!(
        text,
        "Google Chrome \u{203a} \u{2026} \u{203a} Section \u{203a} Section \u{203a} Image 640 \u{d7} 360"
    );
    assert_eq!(
        &text[usize::from(crumb.picked.0)..usize::from(crumb.picked.1)],
        "Section"
    );
    let (text, _) = breadcrumb(&chain[..3], 1, "News - Google Chrome", (640, 360));
    assert_eq!(
        text,
        "Google Chrome \u{203a} Page \u{203a} Section 640 \u{d7} 360"
    );
    // The same word for a page a dialog covers.
    let mut under = chain[..3].to_vec();
    for z in under.iter_mut().filter(|z| z.control == 50_030) {
        z.kind = ZoneKind::Covered;
    }
    assert_eq!(
        breadcrumb(&under, 1, "Reply - Mail", (640, 360)).0,
        breadcrumb(&chain[..3], 1, "Reply - Mail", (640, 360)).0
    );
    let (text, _) = breadcrumb(&chain[..3], 1, "Reply - Mail", (640, 360));
    assert_eq!(
        text,
        "Mail \u{203a} Content \u{203a} Section 640 \u{d7} 360"
    );
}

/// The window level says which app it is when its title names one (the last part after a
/// separator, where apps put their own name), without invisible characters, kept short;
/// "Window" otherwise (a title of only a folder's or a mail box's name).
#[test]
fn zone_breadcrumb_names_the_window_by_its_app() {
    let chain = [zone(window(), ZoneKind::Window, 0)];
    let first = |title: &str| {
        let (text, crumb) = breadcrumb(&chain, 0, title, (1, 1));
        text[usize::from(crumb.picked.0)..usize::from(crumb.picked.1)].to_owned()
    };
    assert_eq!(first(""), "Window");
    assert_eq!(first("Downloads"), "Window");
    assert_eq!(first("Inbox (3)"), "Window");
    assert_eq!(first("x - \u{200b} "), "Window");
    assert_eq!(first("notes.txt - Notepad"), "Notepad");
    assert_eq!(first("Inbox \u{2014} Mail"), "Mail");
    assert_eq!(
        first("Page - Personal - Microsoft\u{200b} Edge"),
        "Microsoft Edge"
    );
    assert_eq!(first("Downloads - File Explorer"), "File Explorer");
    assert_eq!(
        first("doc - A very long app name with no end"),
        "A very long app na\u{2026}"
    );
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

fn corner_cover() -> FakeZones {
    let back = rect(0, 0, 1000, 800);
    let pane = rect(100, 300, 990, 700);
    let cover = rect(600, 0, 1000, 400);
    let tree = ZoneTree::new(
        back,
        [Zone {
            rect: pane,
            kind: ZoneKind::Child,
            depth: 1,
            raw_depth: 0,
            control: 0,
        }],
    );
    let mut source = app_zones(tree, None);
    source.windows[0].bounds = back;
    source.windows.insert(0, zone_window(99, cover));
    source
}

#[test]
fn popup_refinement_revealing_an_ancestor_does_not_clear_the_wheel_choice() {
    check_revealed_parent(
        &mut zone_fixture(),
        rect(160, 160, 360, 450),
        button(),
        230,
        600,
        false,
    );
}

#[test]
fn popup_refinement_keeps_a_parent_merged_into_the_revealed_ancestor() {
    // At 405 the window's bottom strip crosses both panes. At 600 all
    // strips nest already. Both paths must agree on collapsed levels.
    let mut fixture = zone_fixture();
    for bottom in [405, 600] {
        for inset in [0, 1] {
            check_revealed_parent(
                &mut fixture,
                rect(150 + inset, 150 + inset, 360, 500 - inset),
                rect(200, 260, 320, 460),
                430,
                bottom,
                true,
            );
        }
    }
}

fn check_revealed_parent(
    fixture: &mut (Overlay, Layout),
    inner: Rect,
    image: Rect,
    y: i32,
    bottom: i32,
    merged: bool,
) {
    let point = at(220, y);
    let next = at(221, y);
    let visible = |r: Rect, right| Rect { right, ..r };
    let child = |rect| Zone {
        rect,
        kind: ZoneKind::Child,
        depth: 0,
        raw_depth: 0,
        control: 0,
    };
    let tree = ZoneTree::new(
        window(),
        [
            child(pane()),
            child(inner),
            Zone {
                kind: ZoneKind::Part,
                control: 50_006,
                ..child(image)
            },
        ],
    );
    for light in [ZonesLight::Always, ZonesLight::Settled] {
        for (moved, step_down) in [(true, false), (false, false), (true, true), (false, true)] {
            let (overlay, _) = covered_app(
                fixture,
                light,
                tree.clone(),
                tree.clone(),
                rect(260, 100, 850, bottom),
                rect(270, 100, 850, bottom),
                point,
            );
            assert_eq!(lit(overlay), Some(visible(image, 260)));
            assert!(overlay.state.borrow_mut().zone_wheel(120));
            assert_eq!(lit(overlay), Some(visible(inner, 260)));
            // The outer pane now clears the one-third threshold. It can
            // shift the held pane to a new slot or absorb it altogether.
            overlay.state.borrow_mut().take_zones();
            let parent = visible(if merged { pane() } else { inner }, 270);
            assert_eq!(lit(overlay), Some(parent));
            if moved {
                overlay.state.borrow_mut().on_move(next, false);
                assert_eq!(
                    lit(overlay),
                    Some(parent),
                    "lost the held parent on a one-pixel move"
                );
            }
            let expected = if step_down {
                assert!(overlay.state.borrow_mut().zone_wheel(-120));
                visible(image, 270)
            } else {
                parent
            };
            check_zone_click(overlay, if moved { next } else { point }, expected);
        }
    }
}

#[test]
fn popup_refinement_keeps_the_wheel_parent_over_its_child() {
    let child = rect(100, 400, 990, 700);
    let parent = rect(0, 400, 1000, 800);
    let p = at(450, 450);
    for light in [ZonesLight::Always, ZonesLight::Settled] {
        for click in [false, true] {
            let (overlay, layout) = hidden_overlay(rect(0, 0, 1280, 900), false);
            overlay.state.borrow_mut().pointer_now = || None;
            let mut source = corner_cover();
            source.moves = Some((0, rect(610, 0, 1000, 400)));
            let overlay = zones_shown_with(
                overlay,
                layout,
                true,
                RectangleZones::Parts,
                false,
                light,
                source,
            );
            overlay.state.borrow_mut().on_move(p, false);
            overlay
                .state
                .borrow_mut()
                .on_loupe_timer(Instant::now() + Duration::from_millis(500));
            assert_eq!(lit(&overlay), Some(child));
            assert!(overlay.state.borrow_mut().zone_wheel(120));
            assert_eq!(lit(&overlay), Some(parent));
            overlay.state.borrow_mut().take_zones();
            assert_eq!(lit(&overlay), Some(parent), "narrowing cut off the pane");
            if click {
                check_zone_click(&overlay, p, parent);
            } else {
                overlay.state.borrow_mut().on_move(at(451, 450), false);
                assert_eq!(lit(&overlay), Some(parent));
                assert!(overlay.state.borrow_mut().zone_wheel(-120));
                assert_eq!(lit(&overlay), Some(child));
            }
        }
    }
}

#[test]
fn wheel_parent_contains_the_whole_pane_under_a_corner_cover() {
    let (overlay, layout) = hidden_overlay(rect(0, 0, 1280, 900), false);
    let mut source = corner_cover();
    let back = source.windows[1].bounds;
    // The second cover leaves less than a third of the middle pane
    // below it. Only the window can still contain the visible child.
    source.moves = Some((0, rect(600, 0, 1000, 550)));
    source.later = Some((
        77,
        ZoneTree::new(
            back,
            [rect(70, 20, 990, 750), rect(120, 480, 980, 740)].map(|rect| Zone {
                rect,
                kind: ZoneKind::Child,
                depth: 1,
                raw_depth: 0,
                control: 0,
            }),
        ),
    ));
    let overlay = zones_shown_with(
        overlay,
        layout,
        true,
        RectangleZones::Parts,
        false,
        ZonesLight::Always,
        source,
    );
    let child = rect(100, 400, 990, 700);
    let parent = rect(0, 400, 1000, 800);
    overlay.state.borrow_mut().on_move(at(450, 450), false);
    assert_eq!(lit(&overlay), Some(child));
    assert!(overlay.state.borrow_mut().zone_wheel(120));
    assert_eq!(lit(&overlay), Some(parent));
    overlay.state.borrow_mut().on_move(at(451, 450), false);
    assert_eq!(
        lit(&overlay),
        Some(parent),
        "the wheel holds the repaired level"
    );
    assert!(overlay.state.borrow_mut().zone_wheel(-120));
    assert_eq!(lit(&overlay), Some(child));
    overlay.state.borrow_mut().on_move(at(50, 450), false);
    assert_eq!(
        lit(&overlay),
        Some(rect(0, 0, 600, 800)),
        "single level still picks the largest piece"
    );
    overlay.state.borrow_mut().take_zones();
    overlay.state.borrow_mut().on_move(at(450, 600), false);
    assert_eq!(lit(&overlay), Some(rect(120, 550, 980, 740)));
    assert!(overlay.state.borrow_mut().zone_wheel(120));
    assert_eq!(lit(&overlay), Some(rect(0, 550, 1000, 800)));
}

fn covered_chat(front: Rect, chat: ZoneTree) -> Overlay {
    let (overlay, layout) = zone_fixture();
    let mut source = app_zones(chat, None);
    source.windows[0].title = "Chat".into();
    source.windows.insert(
        0,
        WindowInfo {
            title: "Front".into(),
            ..zone_window(99, front)
        },
    );
    source.trees.insert(99, ZoneTree::new(front, []));
    show_parts(overlay, layout, ZonesLight::Always, source)
}

#[test]
fn zone_part_under_covering_window_is_trimmed_to_uncovered_side() {
    let front = rect(500, 50, 1100, 650);
    let row = rect(150, 200, 850, 260);
    let back_tree = ZoneTree::new(
        window(),
        [Zone {
            rect: row,
            kind: ZoneKind::Part,
            depth: 1,
            raw_depth: 0,
            control: 50_007,
        }],
    );
    let overlay = covered_chat(front, back_tree);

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
fn cached_occlusion_picks_the_visible_piece_at_each_side_of_a_cover() {
    let (overlay, layout) = zone_fixture();
    let mut source = app_zones(app_tree(true), None);
    let cover = rect(245, 100, 265, 600);
    source.windows.insert(0, zone_window(99, cover));
    let overlay = show_parts(overlay, layout, ZonesLight::Always, source);
    for (x, expected) in [
        (220, rect(200, 200, 245, 310)),
        (280, rect(265, 200, 320, 310)),
        (250, cover),
        (220, rect(200, 200, 245, 310)),
    ] {
        overlay.state.borrow_mut().on_move(at(x, 230), false);
        assert_eq!(lit(&overlay), Some(expected));
    }
}

#[test]
fn a_move_within_the_same_window_reuses_its_desktop_check_until_delivery() {
    let (overlay, layout) = zone_fixture();
    let mut source = app_zones(app_tree(false), Some(app_tree(true)));
    let checks = Rc::default();
    source.desktop_checks = Some(Rc::clone(&checks));
    let overlay = show_parts(overlay, layout, ZonesLight::Always, source);
    let mut state = overlay.state.borrow_mut();
    state.on_move(ON_BUTTON, false);
    checks.borrow_mut().clear();
    state.on_move(at(270, 230), false);
    assert!(checks.borrow().is_empty());
    state.take_zones();
    assert_eq!(*checks.borrow(), [77]);
    assert_eq!(
        state.session.as_ref().unwrap().selection.zone(),
        Some(button())
    );
}

#[test]
fn window_round_trip_uses_the_frozen_list_and_later_popup_bounds() {
    let (overlay, layout) = zone_fixture();
    let mut source = app_zones(app_tree(true), None);
    let popup = rect(200, 200, 400, 500);
    let card = rect(210, 210, 390, 490);
    source.list_pending = true;
    source.windows.insert(0, zone_window(99, popup));
    source.windows.insert(
        0,
        zone_window(
            overlay.state.borrow().windows[0].hwnd.0 as usize as u64,
            window(),
        ),
    );
    source.moves = Some((1, card));
    let overlay = zones_shown_with(
        overlay,
        layout,
        true,
        RectangleZones::Windows,
        false,
        ZonesLight::Always,
        source,
    );
    let mut state = overlay.state.borrow_mut();
    state.snapshot_windows = Vec::new;
    state.on_move(ON_BUTTON, false);
    state.activate(ControlId::ModeWindow);
    let hover = |s: &State| {
        s.session
            .as_ref()
            .unwrap()
            .selection
            .hover_window()
            .map(|w| (w.id, w.bounds))
    };
    assert_eq!(hover(&state), None);
    state.take_zones();
    assert_eq!(hover(&state), Some((99, popup)));
    state.take_zones();
    assert_eq!(hover(&state), Some((99, card)));
    state.activate(ControlId::ModeRectangle);
    state.on_move(at(251, 230), false);
    assert_eq!(state.session.as_ref().unwrap().selection.zone(), Some(card));
    state.activate(ControlId::ModeWindow);
    assert_eq!(hover(&state), Some((99, card)));
}

#[test]
fn window_first_keeps_start_and_phone_separate_in_rectangle() {
    let (mut overlay, layout) = zone_fixture();
    let start = rect(150, 150, 600, 580);
    let phone = rect(610, 160, 880, 580);
    let pair = start.union(&phone);
    let source = app_zones(app_tree(true), None);
    let windows = source.windows.clone();
    overlay.set_zones_light(ZonesLight::Always);
    overlay.set_zone_source(Box::new(source));
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay.show(frozen, windows, Mode::Window, false).unwrap();
    settle_frames(&mut overlay);
    let (tx, rx) = std::sync::mpsc::channel();
    let mut state = overlay.state.borrow_mut();
    state.on_move(ON_BUTTON, false);
    state.session.as_mut().unwrap().hug = Some(rx);
    let tree = ZoneTree::new(
        pair,
        [start, phone].map(|rect| Zone {
            rect,
            kind: ZoneKind::Part,
            depth: 1,
            raw_depth: 0,
            control: 0,
        }),
    );
    tx.send(hug::PopupLook {
        narrowed: snip_capture::Hugged(vec![(77, pair)]),
        trees: vec![(77, tree)],
    })
    .unwrap();
    state.take_hug();
    assert_eq!(
        state.session.as_ref().unwrap().selection.hover_rect(),
        Some(pair)
    );
    state.activate(ControlId::ModeRectangle);
    for (p, expected) in [(at(251, 230), start), (at(750, 230), phone)] {
        state.on_move(p, false);
        assert_eq!(
            state.session.as_ref().unwrap().selection.zone(),
            Some(expected)
        );
    }
    state.activate(ControlId::ModeWindow);
    assert_eq!(
        state.session.as_ref().unwrap().selection.hover_rect(),
        Some(pair)
    );
}

/// A popup narrowed in place by the look at what it shows ([`State::take_hug`]) trims the
/// zones under it by what it shows from the next move on, not by the frame it had.
#[test]
fn a_cover_narrowed_by_the_hug_trims_zones_by_what_it_shows() {
    let (mut overlay, layout) = zone_fixture();
    let mut source = app_zones(app_tree(true), None);
    let popup = zone_window(99, rect(240, 100, 400, 600));
    source.windows.insert(0, popup);
    let windows = source.windows.clone();
    overlay.set_zones_light(ZonesLight::Always);
    {
        let mut state = overlay.state.borrow_mut();
        state.rectangle_zones = RectangleZones::Parts;
        state.zone_source = Some(Box::new(source));
    }
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show_with(frozen, windows, Mode::Rectangle, false, Activation::Focused)
        .unwrap();
    settle_frames(&mut overlay);
    overlay.state.borrow_mut().on_move(at(220, 230), false);
    assert_eq!(lit(&overlay), Some(rect(200, 200, 240, 310)));
    let (tx, rx) = std::sync::mpsc::channel();
    overlay.state.borrow_mut().session.as_mut().unwrap().hug = Some(rx);
    tx.send(snip_capture::Hugged(vec![(99, rect(300, 100, 400, 600))]).into())
        .unwrap();
    overlay.state.borrow_mut().take_hug();
    overlay.state.borrow_mut().on_move(at(225, 230), false);
    assert_eq!(lit(&overlay), Some(rect(200, 200, 300, 310)));
}

/// A delivery keeps the hovered window's cached occlusion only while the windows above it
/// stay the same: a cover that moved in a list of the same address and length (the same
/// list to the hit test) trims the zones where it went.
#[test]
fn a_delivery_with_a_cover_moved_in_place_trims_zones_where_it_went() {
    let mut fixture = zone_fixture();
    for light in [ZonesLight::Settled, ZonesLight::Always] {
        for wheel in [false, true] {
            check_cover_refinement(&mut fixture, light, wheel, None, false);
        }
    }
}

#[test]
fn a_delivery_with_a_cover_and_late_parts_respects_the_original_deadline() {
    let mut fixture = zone_fixture();
    for move_again in [false, true] {
        for delay in [120, 300] {
            check_cover_refinement(
                &mut fixture,
                ZonesLight::Settled,
                false,
                Some(delay),
                move_again,
            );
        }
    }
}

/// The widest visible area at the pointer can switch from the left of the
/// popup to the strip above it. Neither strip contains the other.
#[test]
fn a_delivery_with_a_cover_changing_the_winning_strip_keeps_the_level() {
    let mut fixture = zone_fixture();
    let p = at(220, 205);
    let top = rect(100, 100, 900, 210);
    let left = rect(100, 100, 270, 600);
    // A held parent can switch to the larger top strip only if the
    // selected child fits. The original button extends down to y=310.
    let short = ZoneTree::new(
        window(),
        [Zone {
            rect: rect(200, 150, 240, 210),
            kind: ZoneKind::Part,
            control: 50_006,
            depth: 1,
            raw_depth: 0,
        }],
    );
    let bare = ZoneTree::new(window(), []);
    for (light, initial, delay, expected) in [
        (ZonesLight::Settled, app_tree(true), 120, left),
        (ZonesLight::Always, app_tree(true), 120, left),
        (ZonesLight::Settled, short.clone(), 120, top),
        (ZonesLight::Always, short, 120, top),
        (ZonesLight::Settled, bare.clone(), 300, top),
        (ZonesLight::Settled, bare, 120, rect(200, 200, 270, 310)),
    ] {
        let wheel = initial.len() > 1;
        let (overlay, lit_at) = covered_app(
            &mut fixture,
            light,
            initial,
            app_tree(true),
            rect(240, 180, 400, 600),
            rect(270, 210, 370, 570),
            p,
        );
        if wheel {
            assert!(overlay.state.borrow_mut().zone_wheel(120));
        }
        assert_eq!(lit(overlay), Some(rect(100, 100, 240, 600)));
        overlay
            .state
            .borrow_mut()
            .take_zones_at(lit_at + Duration::from_millis(delay));
        assert_eq!(
            lit(overlay),
            Some(expected),
            "{light:?}, wheel {wheel}, delay {delay}"
        );
        check_zone_click(overlay, p, expected);
    }
}

/// The parts provider can add a UIA control to the same native pane while
/// the popup margin changes. Its clipped bounds and type both change.
#[test]
fn a_delivery_with_a_cover_keeps_a_native_pane_after_uia_merges_it() {
    let mut fixture = zone_fixture();
    let p = at(220, 230);
    let native = |rect| Zone {
        rect,
        kind: ZoneKind::Child,
        control: 0,
        depth: 0,
        raw_depth: 0,
    };
    for (light, wheel, moved, uia) in [
        (ZonesLight::Settled, false, false, pane()),
        (ZonesLight::Settled, false, true, pane()),
        (ZonesLight::Settled, true, true, pane()),
        (ZonesLight::Always, true, false, pane()),
        // The extra pixel stays hidden. The tree merges the two sources.
        (ZonesLight::Settled, false, true, rect(150, 150, 501, 500)),
        (ZonesLight::Settled, true, true, rect(150, 150, 501, 500)),
        (ZonesLight::Always, true, false, rect(150, 150, 501, 500)),
        // Two separate levels in the tree. Only the first pair collapses
        // after clipping. Neither should displace the native pane.
        (ZonesLight::Settled, true, false, rect(150, 150, 520, 500)),
        (ZonesLight::Settled, true, false, rect(130, 130, 520, 520)),
        // A shifted sibling wins the new walk. Neither cover touches the pane.
        (ZonesLight::Settled, false, false, rect(151, 150, 501, 500)),
        (ZonesLight::Settled, true, false, rect(151, 150, 501, 500)),
    ] {
        let offset = if uia.left == 151 { 250 } else { 0 };
        let children = [native(pane()), native(button())];
        let children = &children[..if wheel { 2 } else { 1 }];
        let controls = [
            Zone {
                kind: ZoneKind::Part,
                control: 50_033,
                ..native(uia)
            },
            Zone {
                kind: ZoneKind::Part,
                control: 50_006,
                ..native(button())
            },
        ];
        let (overlay, lit_at) = covered_app(
            &mut fixture,
            light,
            ZoneTree::new(window(), children.iter().copied()),
            ZoneTree::new(window(), children.iter().copied().chain(controls)),
            rect(300 + offset, 100, 540 + offset, 600),
            rect(330 + offset, 130, 510 + offset, 570),
            p,
        );
        if wheel {
            assert!(overlay.state.borrow_mut().zone_wheel(120));
        }
        assert_eq!(
            lit(overlay),
            Some(rect(150, 150, (300 + offset).min(500), 500))
        );
        overlay
            .state
            .borrow_mut()
            .take_zones_at(lit_at + Duration::from_millis(120));
        let expanded = rect(150, 150, (330 + offset).min(500), 500);
        assert_eq!(
            lit(overlay),
            Some(expanded),
            "{light:?}, wheel {wheel}, {uia:?}"
        );
        let at_click = if moved { at(221, 230) } else { p };
        if moved {
            overlay.state.borrow_mut().on_move(at_click, false);
        }
        let expected = if moved && !wheel { button() } else { expanded };
        assert_eq!(lit(overlay), Some(expected));
        check_zone_click(overlay, at_click, expected);
    }
}

fn check_cover_refinement(
    fixture: &mut (Overlay, Layout),
    light: ZonesLight,
    wheel: bool,
    late_ms: Option<u64>,
    move_again: bool,
) {
    let initial = if late_ms.is_some() {
        ZoneTree::new(window(), [])
    } else {
        app_tree(true)
    };
    let p = at(220, 230);
    let (overlay, lit_at) = covered_app(
        fixture,
        light,
        initial,
        app_tree(true),
        rect(240, 100, 400, 600),
        rect(300, 100, 400, 600),
        p,
    );
    let before = if late_ms.is_some() {
        rect(100, 100, 240, 600)
    } else {
        rect(200, 200, 240, 310)
    };
    assert_eq!(lit(overlay), Some(before));
    if wheel {
        assert!(overlay.state.borrow_mut().zone_wheel(120));
    }
    overlay
        .state
        .borrow_mut()
        .take_zones_at(lit_at + Duration::from_millis(late_ms.unwrap_or(120)));
    let button = rect(200, 200, 300, 310);
    let expected = if wheel || late_ms.is_some_and(|ms| Duration::from_millis(ms) > LATE_PARTS) {
        rect(100, 100, 300, 600)
    } else {
        button
    };
    assert_eq!(
        lit(overlay),
        Some(expected),
        "{light:?}, wheel {wheel}, late {late_ms:?}"
    );
    let (p, expected) = if move_again {
        let next = at(221, 230);
        overlay.state.borrow_mut().on_move(next, false);
        assert_eq!(lit(overlay), Some(button));
        (next, button)
    } else {
        (p, expected)
    };
    check_zone_click(overlay, p, expected);
}

/// Reopen the hidden windows with a fresh session and provider for each table row.
fn covered_app(
    fixture: &mut (Overlay, Layout),
    light: ZonesLight,
    initial: ZoneTree,
    later: ZoneTree,
    cover: Rect,
    refined: Rect,
    p: Point,
) -> (&Overlay, Instant) {
    let (overlay, layout) = fixture;
    overlay.state.borrow_mut().close();
    overlay.set_rectangle_zones(RectangleZones::Parts);
    let mut source = app_zones(initial, Some(later));
    source.windows.insert(0, zone_window(99, cover));
    source.moves = Some((0, refined));
    show_zone_session(overlay, layout, true, light, source);
    overlay.state.borrow_mut().on_move(p, false);
    let lit_at = Instant::now() + Duration::from_secs(1);
    overlay.state.borrow_mut().on_loupe_timer(lit_at);
    (overlay, lit_at)
}

fn check_zone_click(overlay: &Overlay, p: Point, expected: Rect) {
    overlay.state.borrow_mut().on_down(p);
    overlay.state.borrow_mut().on_up(p);
    assert_eq!(selection_and_strip(overlay).0, Some(Region::Rect(expected)));
}

/// A shell band window (a jump list over the app) is listed with its whole box, shadow
/// margin and all, until its card is found in the frozen picture: nothing lights in that
/// box before then, neither the box nor the window behind it, and the card lights under
/// the resting pointer as it comes in, with no move.
#[test]
fn a_shell_panel_lights_only_as_its_card() {
    let (overlay, layout) = zone_fixture();
    overlay.state.borrow_mut().pointer_now = || None;
    let mut source = app_zones(app_tree(true), None);
    let jump_list = rect(400, 150, 800, 650);
    let card = rect(420, 170, 780, 630);
    source.windows.insert(0, zone_window(55, jump_list));
    source.card = Some(jump_list);
    source.moves = Some((0, card));
    let overlay = show_parts(overlay, layout, ZonesLight::Settled, source);
    let zone = |o: &Overlay| o.state.borrow().session.as_ref().unwrap().selection.zone();
    let rest = Instant::now() + Duration::from_secs(1);
    // In the margin, over the app behind.
    overlay.state.borrow_mut().on_move(at(410, 400), false);
    overlay.state.borrow_mut().on_loupe_timer(rest);
    assert_eq!(zone(&overlay), None, "lit in the margin before the card");
    overlay.state.borrow_mut().on_move(at(600, 400), false);
    overlay
        .state
        .borrow_mut()
        .on_loupe_timer(rest + Duration::from_secs(1));
    assert_eq!(zone(&overlay), None, "lit before the card");
    overlay.state.borrow_mut().take_zones();
    assert_eq!(zone(&overlay), Some(card));
}

/// A delivery for any window leaves the hovered window's cached occlusion in place while
/// the windows above it stay the same, and the hover finds the same zones with it.
#[test]
fn a_delivery_keeps_the_occlusion_of_a_window_whose_covers_stayed() {
    let (overlay, layout) = zone_fixture();
    // A second image beside the button, in the pane.
    let image = rect(340, 200, 460, 310);
    let tree = || {
        ZoneTree::new(
            window(),
            [
                zone(pane(), ZoneKind::Child, 0),
                zone(button(), ZoneKind::Part, 50_006),
                zone(image, ZoneKind::Part, 50_006),
            ],
        )
    };
    let mut source = app_zones(tree(), Some(tree()));
    let cover = rect(245, 100, 265, 600);
    source.windows.insert(0, zone_window(99, cover));
    let overlay = show_parts(overlay, layout, ZonesLight::Always, source);
    overlay.state.borrow_mut().on_move(at(220, 230), false);
    overlay.state.borrow_mut().on_move(at(400, 230), false);
    assert_eq!(lit(&overlay), Some(image));
    let cached = |o: &Overlay| o.state.borrow().session.as_ref().unwrap().zones.cached();
    // The window, the pane and both images.
    assert_eq!(cached(&overlay), 4);
    overlay.state.borrow_mut().take_zones();
    assert_eq!(lit(&overlay), Some(image));
    assert_eq!(
        cached(&overlay),
        4,
        "the button's stays though the pointer left it"
    );
    overlay.state.borrow_mut().on_move(at(220, 230), false);
    assert_eq!(lit(&overlay), Some(rect(200, 200, 245, 310)));
}

/// The monitor clip is skipped only when the tree's own window lies on one monitor: a
/// provider's tree is not bound to the frame the window list gives.
#[test]
fn a_part_crossing_monitors_is_clipped_even_when_the_listed_frame_is_on_one() {
    let layout = Layout::new(vec![
        Monitor {
            id: MonitorId(1),
            bounds: rect(-1020, 0, 600, 720),
            scale_percent: 100,
            hdr: false,
        },
        Monitor {
            id: MonitorId(2),
            bounds: rect(600, 0, 1880, 720),
            scale_percent: 100,
            hdr: false,
        },
    ])
    .unwrap();
    let (overlay, layout) = hidden_overlay_on(layout, false);
    let part = Zone {
        rect: rect(500, 200, 700, 310),
        kind: ZoneKind::Part,
        depth: 0,
        raw_depth: 0,
        control: 50_006,
    };
    let mut source = app_zones(ZoneTree::new(window(), [part]), None);
    source.windows[0].bounds = rect(100, 100, 580, 600);
    let overlay = show_parts(overlay, layout, ZonesLight::Always, source);
    overlay.state.borrow_mut().on_move(at(550, 230), false);
    assert_eq!(lit(&overlay), Some(rect(500, 200, 600, 310)));
}

#[test]
fn a_part_crossing_monitors_is_clipped_again_on_each_side() {
    let layout = Layout::new(vec![
        Monitor {
            id: MonitorId(1),
            bounds: rect(-1020, 0, 260, 720),
            scale_percent: 100,
            hdr: false,
        },
        Monitor {
            id: MonitorId(2),
            bounds: rect(260, 0, 1540, 720),
            scale_percent: 150,
            hdr: false,
        },
    ])
    .unwrap();
    let (overlay, layout) = hidden_overlay_on(layout, false);
    let overlay = zones_shown(
        overlay,
        layout,
        false,
        RectangleZones::Parts,
        false,
        ZonesLight::Always,
    );
    for (x, expected) in [
        (259, rect(200, 200, 260, 310)),
        (260, rect(260, 200, 320, 310)),
        (259, rect(200, 200, 260, 310)),
    ] {
        overlay.state.borrow_mut().on_move(at(x, 230), false);
        assert_eq!(lit(&overlay), Some(expected));
    }
}

#[test]
fn zone_mostly_covered_part_is_dropped_but_the_window_level_stays() {
    // Covers x = 300..900 of the chat window, leaving only 200/800 (25% < 1/3) uncovered on the left.
    let front = rect(300, 50, 1100, 650);
    // Wide row: only 150/700 (21% < 1/3) uncovered -> dropped.
    let wide_row = rect(150, 200, 850, 260);
    // Small image entirely in the uncovered left strip -> kept.
    let small_btn = rect(120, 300, 280, 400);
    let back_tree = ZoneTree::new(
        window(),
        [
            Zone {
                rect: wide_row,
                kind: ZoneKind::Part,
                depth: 1,
                raw_depth: 0,
                control: 50_007,
            },
            Zone {
                rect: small_btn,
                kind: ZoneKind::Part,
                depth: 1,
                raw_depth: 0,
                control: 50_006,
            },
        ],
    );
    let overlay = covered_chat(front, back_tree);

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
fn zone_settled_lens_clock_is_set_for_the_dwell_itself() {
    const REST_DWELL: Duration = FIRST_TUNE.rest;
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
fn a_duplicate_or_delivery_that_beats_the_timer_lights_an_already_due_control() {
    for worker in [false, true] {
        let overlay = settled_overlay(false);
        let mut state = overlay.state.borrow_mut();
        if worker {
            state.zone_source = Some(Box::new(app_zones(
                ZoneTree::new(window(), []),
                Some(app_tree(true)),
            )));
        }
        state.on_move(ON_BUTTON, false);
        let due = state.zones_light_due().unwrap();
        if worker {
            state.take_zones_at(due + Duration::from_millis(2));
        } else {
            assert!(state.hover_zone_at(ON_BUTTON, due));
        }
        assert_eq!(
            state.session.as_ref().unwrap().selection.zone(),
            Some(button())
        );
        assert_eq!(state.zones_light_due(), None);
    }
}

#[test]
fn a_duplicate_with_no_control_ready_does_not_start_the_late_parts_clock() {
    let overlay = settled_overlay(false);
    let mut state = overlay.state.borrow_mut();
    state.zone_source = Some(Box::new(app_zones(
        ZoneTree::new(window(), []),
        Some(app_tree(true)),
    )));
    state.on_move(ON_BUTTON, false);
    let due = state.zones_light_due().unwrap();
    state.hover_zone_at(ON_BUTTON, due);
    assert_eq!(state.session.as_ref().unwrap().selection.zone(), None);
    let next = state.zones_light_due().unwrap();
    state.on_loupe_timer(next);
    assert_eq!(
        state.session.as_ref().unwrap().selection.zone(),
        Some(window())
    );
    state.take_zones_at(next + LATE_PARTS);
    assert_eq!(
        state.session.as_ref().unwrap().selection.zone(),
        Some(button())
    );
}

#[test]
fn the_first_light_on_a_small_icon_takes_the_button_through_to_release() {
    let group = zone(pane(), ZoneKind::Part, 50_026);
    let button = zone(rect(238, 218, 262, 242), ZoneKind::Part, 50_000);
    let icon = zone(rect(242, 222, 258, 238), ZoneKind::Part, 50_006);
    let overlay = settled_overlay(true);
    let mut state = overlay.state.borrow_mut();
    state.zone_source = Some(Box::new(app_zones(
        ZoneTree::new(window(), [group, button, icon]),
        None,
    )));
    state.on_move(ON_BUTTON, false);
    let due = state.zones_light_due().unwrap();
    state.on_loupe_timer(due);
    let lit = |state: &State| state.session.as_ref().unwrap().selection.zone();
    assert_eq!(lit(&state), Some(button.rect));
    state.on_move(at(251, 230), false);
    state.on_move(at(240, 230), false);
    assert_eq!(lit(&state), Some(button.rect));
    assert!(state.zone_wheel(-120));
    assert_eq!(lit(&state), Some(icon.rect));
    assert!(state.zone_wheel(120));
    assert_eq!(lit(&state), Some(button.rect));
    state.on_down(at(240, 230));
    state.on_up(at(240, 230));
    drop(state);
    assert_eq!(
        selection_and_strip(&overlay).0,
        Some(Region::Rect(button.rect))
    );
}

#[test]
fn a_first_light_in_the_gap_picks_the_list_but_following_still_bridges_to_the_row() {
    let list = zone(pane(), ZoneKind::Part, 50_008);
    let row = zone(button(), ZoneKind::Part, 50_007);
    let overlay = settled_overlay(true);
    let mut state = overlay.state.borrow_mut();
    state.zone_source = Some(Box::new(app_zones(
        ZoneTree::new(window(), [list, row]),
        None,
    )));
    let lit = |state: &State| state.session.as_ref().unwrap().selection.zone();
    let gap = at(250, 193);
    state.on_move(gap, false);
    assert_eq!(lit(&state), None);
    state.on_loupe_timer(Instant::now() + Duration::from_secs(1));
    assert_eq!(lit(&state), Some(list.rect));
    state.on_move(at(251, 193), false);
    assert_eq!(lit(&state), Some(list.rect));
    assert!(state.zone_wheel(-120));
    assert_eq!(lit(&state), Some(row.rect));
    assert!(state.zone_wheel(120));
    assert_eq!(lit(&state), Some(list.rect));
    state.on_move(ON_BUTTON, false);
    assert_eq!(lit(&state), Some(row.rect));
    state.on_move(gap, false);
    assert_eq!(lit(&state), Some(row.rect));
}

#[test]
fn wheel_steps_between_crossing_page_parts_and_a_click_takes_the_held_tab() {
    let page = zone(rect(110, 150, 880, 580), ZoneKind::Part, 50_030);
    let header = zone(rect(110, 150, 880, 260), ZoneKind::Part, 50_026);
    let tab = zone(rect(160, 192, 340, 252), ZoneKind::Part, 50_019);
    let post = zone(rect(200, 200, 364, 560), ZoneKind::Part, 50_026);
    let action = zone(rect(210, 210, 280, 250), ZoneKind::Part, 50_000);
    let link = zone(rect(290, 215, 350, 285), ZoneKind::Part, 50_005);
    let tree = ZoneTree::new(window(), [page, header, tab, post, action, link]);
    let overlay = settled_overlay(true);
    let mut state = overlay.state.borrow_mut();
    state.zone_source = Some(Box::new(app_zones(tree, None)));
    let lit = |state: &State| state.session.as_ref().unwrap().selection.zone();
    state.on_move(ON_BUTTON, false);
    state.on_loupe_timer(Instant::now() + Duration::from_secs(1));
    assert_eq!(lit(&state), Some(post.rect));
    for (delta, want) in [
        (-120, tab),
        (-120, action),
        (120, tab),
        (120, post),
        (-120, tab),
    ] {
        assert!(state.zone_wheel(delta));
        assert_eq!(lit(&state), Some(want.rect));
    }
    // Another link in the post now wins the ordinary walk.
    let next = at(310, 230);
    state.on_move(next, false);
    assert_eq!(lit(&state), Some(tab.rect));
    state.on_down(next);
    state.on_up(next);
    drop(state);
    assert_eq!(
        selection_and_strip(&overlay).0,
        Some(Region::Rect(tab.rect))
    );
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
fn zone_fallback_uses_shared_pixels_only_in_parts_mode_without_magnetic_edges() {
    for setting in [RectangleZones::Windows, RectangleZones::Parts] {
        let overlay = overlay_with_zones(false, setting);
        let mut state = overlay.state.borrow_mut();
        state.zone_source = Some(Box::new(app_zones(ZoneTree::new(window(), []), None)));
        state.on_move(ON_BUTTON, false);
        assert_eq!(
            state.session.as_ref().unwrap().selection.zone(),
            Some(window())
        );
        assert!(matches!(
            state.session.as_ref().unwrap().magnetic.pixels,
            MagneticPixels::Idle
        ));
        let size = state.layout.virtual_bounds().size();
        let grid = Arc::new(LumaGrid {
            size,
            luma: vec![35; (size.w * size.h) as usize],
        });
        state.session.as_mut().unwrap().magnetic.pixels = MagneticPixels::Ready(Arc::clone(&grid));
        state.poll_panels();
        state.take_zones();
        let expected = if setting == RectangleZones::Parts {
            button()
        } else {
            window()
        };
        assert_eq!(
            state.session.as_ref().unwrap().selection.zone(),
            Some(expected)
        );
    }
}

#[test]
fn zone_wheel_can_enter_late_parts_without_a_pointer_move() {
    let overlay = settled_overlay(false);
    let mut state = overlay.state.borrow_mut();
    state.zone_source = Some(Box::new(app_zones(
        ZoneTree::new(window(), []),
        Some(app_tree(true)),
    )));
    state.on_move(ON_BUTTON, false);
    let lit_at = Instant::now() + Duration::from_secs(1);
    state.on_loupe_timer(lit_at);
    // Past the late parts' moment: they change nothing under the resting pointer.
    state.take_zones_at(lit_at + LATE_PARTS + Duration::from_millis(50));
    assert_eq!(
        state.session.as_ref().unwrap().selection.zone(),
        Some(window())
    );
    assert!(state.zone_wheel(-120));
    assert_eq!(
        state.session.as_ref().unwrap().selection.zone(),
        Some(pane())
    );
    assert!(state.zone_wheel(-120));
    assert_eq!(
        state.session.as_ref().unwrap().selection.zone(),
        Some(button())
    );
}

#[test]
fn duplicate_moves_after_delivery_keep_the_lit_part_until_an_explicit_step() {
    let overlay = settled_overlay(false);
    let mut state = overlay.state.borrow_mut();
    let link = rect(225, 210, 300, 260);
    let finer = ZoneTree::new(
        window(),
        [
            zone(pane(), ZoneKind::Child, 0),
            zone(button(), ZoneKind::Part, 50_006),
            zone(link, ZoneKind::Part, 50_005),
        ],
    );
    state.zone_source = Some(Box::new(app_zones(app_tree(true), Some(finer))));
    state.on_move(ON_BUTTON, false);
    let lit_at = Instant::now() + Duration::from_secs(1);
    state.on_loupe_timer(lit_at);
    assert_eq!(
        state.session.as_ref().unwrap().selection.zone(),
        Some(button())
    );
    state.take_zones_at(lit_at + Duration::from_millis(10));
    for _ in 0..3 {
        state.on_move(ON_BUTTON, false);
        assert_eq!(
            state.session.as_ref().unwrap().selection.zone(),
            Some(button())
        );
    }
    assert!(state.zone_wheel(-120));
    assert_eq!(state.session.as_ref().unwrap().selection.zone(), Some(link));
}

#[test]
fn duplicate_moves_after_delivery_respect_even_a_partial_or_clamped_wheel_step() {
    for delta in [60, 120, -60, -120] {
        let (overlay, lit_at) = window_lit_while_gathering();
        let mut state = overlay.state.borrow_mut();
        assert!(state.zone_wheel(delta));
        state.take_zones_at(lit_at + Duration::from_millis(10));
        state.on_move(ON_BUTTON, false);
        assert_eq!(
            state.session.as_ref().unwrap().selection.zone(),
            Some(window())
        );
        assert!(state.zone_wheel(if delta == -60 { -60 } else { -120 }));
        assert_eq!(
            state.session.as_ref().unwrap().selection.zone(),
            Some(pane())
        );
    }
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
    // The part comes in under the resting pointer at once: nothing changes, as a part (the
    // pane) never swaps for another at rest (only the window level may, once:
    // `late_parts_light_the_part_under_a_resting_pointer_once`); the next move picks with
    // it.
    overlay.state.borrow_mut().take_zones();
    assert_eq!(lit(&overlay), Some(pane()), "nothing changes at rest");
    overlay.state.borrow_mut().on_move(at(252, 230), false);
    assert_eq!(lit(&overlay), Some(button()));
}

/// [`settled_overlay`] as it ships, with Windows' animations on.
fn follow_overlay(quick_markup: bool) -> Overlay {
    let overlay = settled_overlay(quick_markup);
    overlay
        .state
        .borrow_mut()
        .session
        .as_mut()
        .unwrap()
        .animations = true;
    overlay
}

/// The first light of a capture: a crawl on the button from `t0` (1 px a report, 20
/// reports), lit after the dwell. It ends at `t0` + 152 ms, at x = 269.
#[track_caller]
fn first_light(overlay: &Overlay, t0: Instant) {
    let crawl = glide(overlay, t0, 0, at(250, 230), 1, 20);
    assert_eq!(crawl.first(), Some(&None));
    assert_eq!(crawl.last(), Some(&Some(button())));
}

/// Whether the hover is warm.
fn warm(overlay: &Overlay) -> bool {
    let state = overlay.state.borrow();
    state.session.as_ref().unwrap().zones.warm()
}

#[test]
fn zone_follow_lights_after_a_short_dwell_then_follows_at_any_speed_for_the_whole_capture() {
    let overlay = follow_overlay(false);
    let t0 = Instant::now();
    // The first light: a crawl on the button (125 DIP/s) lights at the 7th report (48 ms),
    // 40 ms after the pace first reads slow at the second; the lens's measure takes 110.
    let crawl = glide(&overlay, t0, 0, at(250, 230), 1, 20);
    assert_eq!(crawl.iter().position(Option::is_some), Some(6), "{crawl:?}");
    assert!(warm(&overlay));
    // Away at 5000 DIP/s (40 px a report), over the pane and on over the window: both
    // hold the button, and a step up is held back while the pointer travels
    // ([`STEP_UP_HOLD`]), so the button stays lit. (Each report past the button and the
    // pane is more than 12 DIP from them, where a gap would still pick them.)
    let away = glide(&overlay, t0, 160, at(300, 230), 40, 8);
    assert_eq!(away, [Some(button()); 8]);
    // Still travelling when the hold ends, 80 ms after the first report off the button
    // (168 ms): the window under the pointer lights in that move.
    assert_eq!(
        glide(&overlay, t0, 248, at(620, 230), 40, 1),
        [Some(window())]
    );
    assert!(warm(&overlay));
    assert_eq!(overlay.state.borrow().zones_light_due(), None);
    assert_eq!(overlay.state.borrow().zones_hold_due(), None);
    // Onto bare desktop: nothing lit there; back on the window 1.7 s later, still warm: it
    // lights in that move, no dwell.
    assert_eq!(glide(&overlay, t0, 300, at(1000, 650), 0, 1), [None]);
    assert!(warm(&overlay));
    assert_eq!(
        glide(&overlay, t0, 2000, at(850, 230), 0, 1),
        [Some(window())]
    );
    assert!(warm(&overlay));
}

/// Two parts side by side in a wide pane, 80 px apart: `left_part` and `right_part`.
fn left_part() -> Rect {
    rect(200, 200, 300, 310)
}

fn right_part() -> Rect {
    rect(380, 200, 480, 310)
}

fn wide_pane() -> Rect {
    rect(150, 150, 700, 500)
}

/// A following overlay over [`left_part`] and [`right_part`] in [`wide_pane`], warm, the
/// left part lit by a crawl that ends at `t0` + 152 ms at x = 269.
fn two_parts_lit(t0: Instant) -> Overlay {
    let tree = ZoneTree::new(
        window(),
        [
            zone(wide_pane(), ZoneKind::Child, 0),
            zone(left_part(), ZoneKind::Part, 50_006),
            zone(right_part(), ZoneKind::Part, 50_006),
        ],
    );
    let (overlay, layout) = zone_fixture();
    let overlay = show_parts(overlay, layout, ZonesLight::Settled, app_zones(tree, None));
    overlay
        .state
        .borrow_mut()
        .session
        .as_mut()
        .unwrap()
        .animations = true;
    let crawl = glide(&overlay, t0, 0, at(250, 230), 1, 20);
    assert_eq!(crawl.last(), Some(&Some(left_part())));
    assert!(warm(&overlay));
    overlay
}

/// A hover move at `p`, `ms` after `t0`: what is lit after it.
fn hover(overlay: &Overlay, t0: Instant, ms: u64, p: Point) -> Option<Rect> {
    overlay
        .state
        .borrow_mut()
        .hover_zone_at(p, t0 + Duration::from_millis(ms));
    lit(overlay)
}

#[test]
fn a_fast_sweep_between_two_parts_never_lights_their_parent() {
    let t0 = Instant::now();
    let overlay = two_parts_lit(t0);
    // 5000 DIP/s across the 80 px between them: one report lands in the gap, more than
    // 12 DIP from either part, where the pane is what is under the pointer.
    let sweep = glide(&overlay, t0, 160, at(290, 230), 40, 4);
    assert_eq!(
        sweep,
        [
            Some(left_part()),
            Some(left_part()),
            Some(right_part()),
            Some(right_part())
        ],
        "the pane flashed between the parts"
    );
    // Sideways and down are never held: the right part lit in the move that reached it,
    // and so does the left one on the way back, and nothing is left for the clock.
    assert_eq!(hover(&overlay, t0, 200, at(250, 230)), Some(left_part()));
    assert_eq!(overlay.state.borrow().zones_hold_due(), None);
}

#[test]
fn a_slow_move_out_of_a_part_lights_its_parent_in_that_move() {
    let t0 = Instant::now();
    let overlay = two_parts_lit(t0);
    // 250 DIP/s (2 px a report) out of the left part: it stays lit up to 12 DIP past its
    // edge (x = 311), and the pane lights in the first move beyond, with no hold.
    let crawl = glide(&overlay, t0, 160, at(290, 230), 2, 16);
    let want: Vec<Option<Rect>> = (0..16)
        .map(|i| {
            Some(if 290 + 2 * i <= 311 {
                left_part()
            } else {
                wide_pane()
            })
        })
        .collect();
    assert_eq!(crawl, want);
    assert_eq!(overlay.state.borrow().zones_hold_due(), None);
}

#[test]
fn a_fast_exit_that_stays_in_the_parent_lights_it_when_the_hold_ends() {
    let t0 = Instant::now();
    let overlay = two_parts_lit(t0);
    let hold = u64::try_from(STEP_UP_HOLD.as_millis()).unwrap();
    // Down out of the left part at 1500 DIP/s (12 px a report) and on through the pane.
    // The second report is still within 12 DIP of the part; the third (184 ms) is the
    // step up, held from then.
    let down = |i: u64| at(250, 300 + 12 * i32::try_from(i).unwrap());
    for i in 0..2 {
        assert_eq!(hover(&overlay, t0, 168 + 8 * i, down(i)), Some(left_part()));
    }
    let from = 184;
    let mut i = 2;
    while 168 + 8 * i < from + hold {
        assert_eq!(
            hover(&overlay, t0, 168 + 8 * i, down(i)),
            Some(left_part()),
            "held at {} ms",
            168 + 8 * i - from
        );
        i += 1;
    }
    assert_eq!(
        overlay.state.borrow().zones_hold_due(),
        Some(t0 + Duration::from_millis(from + hold))
    );
    // The first move at the hold's end lights the pane.
    assert_eq!(hover(&overlay, t0, 168 + 8 * i, down(i)), Some(wide_pane()));
    assert_eq!(overlay.state.borrow().zones_hold_due(), None);

    // The same exit, then the pointer stops in the pane: the clock lights it.
    let overlay = two_parts_lit(t0);
    for i in 0..4 {
        assert_eq!(hover(&overlay, t0, 168 + 8 * i, down(i)), Some(left_part()));
    }
    let due = t0 + Duration::from_millis(from + hold);
    assert_eq!(overlay.state.borrow().zones_hold_due(), Some(due));
    overlay.state.borrow_mut().on_lens_clock(due);
    assert_eq!(lit(&overlay), Some(wide_pane()));
    assert_eq!(overlay.state.borrow().zones_hold_due(), None);
}

#[test]
fn zone_follow_still_ends_on_space_and_at_a_press() {
    let overlay = follow_overlay(false);
    let t0 = Instant::now();
    first_light(&overlay, t0);
    // Space: muted and cold; a fast sweep lights nothing.
    overlay
        .state
        .borrow_mut()
        .session
        .as_mut()
        .unwrap()
        .last_pointer = Some(at(269, 230));
    overlay.state.borrow_mut().on_key(VK_SPACE.0, NO_MODS);
    assert_eq!(lit(&overlay), None);
    assert!(!warm(&overlay), "cold on Space");
    let muted = glide(&overlay, t0, 160, at(290, 230), 40, 5);
    assert!(muted.iter().all(Option::is_none), "{muted:?}");
    // A press: cold, whatever it becomes.
    let overlay = follow_overlay(false);
    first_light(&overlay, t0);
    overlay.state.borrow_mut().on_down(at(269, 230));
    assert!(!warm(&overlay), "cold at a press");
}

#[test]
fn hover_and_pointer_prefetch_precede_other_windows() {
    let (overlay, layout) = zone_fixture();
    overlay.state.borrow_mut().pointer_now = || Some(ON_BUTTON);
    let mut source = app_zones(app_tree(true), None);
    // Keep a single ordered record of requests and prefetches.
    let jobs = Rc::clone(&source.requests);
    source.ahead = Rc::clone(&jobs);
    for i in 0..7 {
        let x = 920 + 50 * i;
        source.windows.insert(
            i as usize,
            zone_window(80 + i as u64, rect(x, 100, x + 45, 600)),
        );
    }
    let _overlay = show_parts(overlay, layout, ZonesLight::Settled, source);
    // The real source coalesces the second 77 with the pending hover.
    assert_eq!(*jobs.borrow(), [77, 77, 80, 81, 82, 83, 84, 85, 86]);
}

#[test]
fn zone_parts_are_asked_for_ahead_once_front_to_back_for_windows_worth_it() {
    let mut source = app_zones(app_tree(true), Some(app_tree(true)));
    // Wholly under the app, too small, and one beside it.
    source
        .windows
        .insert(1, zone_window(78, rect(200, 200, 400, 400)));
    source
        .windows
        .insert(2, zone_window(79, rect(950, 100, 989, 139)));
    source
        .windows
        .insert(3, zone_window(80, rect(950, 150, 1250, 500)));
    // Inside the already covered window, then partly exposed beside the app.
    source
        .windows
        .insert(4, zone_window(81, rect(220, 220, 350, 350)));
    source
        .windows
        .insert(5, zone_window(82, rect(850, 200, 980, 340)));
    let checks = Rc::default();
    source.desktop_checks = Some(Rc::clone(&checks));
    let ahead = Rc::clone(&source.ahead);
    let (overlay, layout) = zone_fixture();
    let overlay = show_parts(overlay, layout, ZonesLight::Settled, source);
    assert_eq!(
        *ahead.borrow(),
        [77, 80, 82],
        "the desktop is no zone either"
    );
    assert_eq!(*checks.borrow(), [77, 80, 82, DESKTOP]);
    // A worker's delivery asks for nothing more: once a session.
    overlay.state.borrow_mut().take_zones();
    assert_eq!(*ahead.borrow(), [77, 80, 82]);
}

#[test]
fn the_window_list_is_asked_for_at_the_key_press_and_never_while_the_overlay_is_open() {
    let (mut overlay, layout) = zone_fixture();
    // No source yet: nothing to ask.
    overlay.zone_windows_ahead();
    let source = app_zones(app_tree(true), None);
    let asked = Rc::clone(&source.lists_ahead);
    {
        let mut state = overlay.state.borrow_mut();
        state.rectangle_zones = RectangleZones::Parts;
        state.zone_source = Some(Box::new(source));
    }
    // The key press, before the freeze and the show.
    overlay.zone_windows_ahead();
    assert_eq!(asked.get(), 1);
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show_with_lazy_windows(frozen, Mode::Rectangle, false, Activation::Focused)
        .unwrap();
    settle_frames(&mut overlay);
    // Open: the session's list stands.
    overlay.zone_windows_ahead();
    assert_eq!(asked.get(), 1);
}

#[test]
fn the_taskbar_at_100_percent_is_asked_for_ahead() {
    // The taskbar is 48 px tall at 100 % and 60 px at 125 %. A 39 px sliver stays out.
    let mut source = app_zones(app_tree(true), None);
    source
        .windows
        .insert(1, zone_window(90, rect(0, 672, 1280, 720)));
    source
        .windows
        .insert(2, zone_window(91, rect(950, 100, 989, 400)));
    let ahead = Rc::clone(&source.ahead);
    let (overlay, layout) = zone_fixture();
    let _overlay = show_parts(overlay, layout, ZonesLight::Settled, source);
    assert_eq!(*ahead.borrow(), [77, 90]);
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
        (
            "settled, zigzag (warm: follow)",
            ZonesLight::Settled,
            &zigzag,
        ),
    ];
    let reps = 25;
    let mut medians = [const { Vec::new() }; 5];
    let overlays: Vec<Overlay> = runs
        .iter()
        .map(|(_, light, _)| overlay_lit(false, RectangleZones::Parts, false, *light))
        .collect();
    let t0 = Instant::now();
    // The last one warm: its first light, by a crawl, before the clock starts.
    glide(&overlays[4], t0, 0, at(250, 230), 1, 20);
    assert!(lit(&overlays[4]).is_some());
    let mut tick = 200u64;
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

/// What the window's zone line shows: the window or zone it goes to and the opacity it goes
/// to. Its pieces are where it is, and the marks layer's last frame shows no marks while
/// nothing is selected or dragged: the zone line has one drawer.
fn line(overlay: &Overlay) -> Option<(Rect, f32)> {
    let state = overlay.state.borrow();
    let w = &state.windows[0];
    if let Some(s) = state.session.as_ref()
        && s.selection.region().is_none()
        && s.selection.dragging_rect().is_none()
    {
        assert!(
            w.marks.presented.as_ref().is_none_or(|f| !f.shows_marks()),
            "the marks draw a line"
        );
    }
    let v = w.line.shown()?;
    let origin = w.monitor.bounds;
    assert_eq!(
        w.line.placed(),
        Some(v.rect.translate(-origin.left, -origin.top)),
        "the pieces are where the line is"
    );
    Some((v.target, v.opacity.to))
}

/// [`zones_animated`], the button lit and its entrance over.
fn button_lit() -> Overlay {
    let mut overlay = zones_animated();
    overlay.state.borrow_mut().on_move(ON_BUTTON, false);
    settle_frames(&mut overlay);
    let shown = overlay.state.borrow().windows[0].line.shown();
    let Some(v) = shown else {
        panic!("no line");
    };
    assert_eq!((v.target, v.entrance.is_some()), (button(), true));
    // Its entrance over: in full.
    let came_in = v.opacity.since;
    run_until(&mut overlay, Duration::from_secs(1), |_| {
        Instant::now() >= came_in + snip_render::MARKS_FADE
    });
    overlay
}

/// How the zone line's opacity was last set.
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
    let mut overlay = button_lit();
    click_at(&mut overlay, ON_BUTTON);
    let fading = run_until(&mut overlay, Duration::from_secs(1), |o| {
        o.state.borrow().windows[0].fade.is_some()
    });
    assert!(fading, "the exit's fade runs");
    // The dim fades over the exit's 350 ms; the zone line, and the marks, go as marks go.
    leaves_as_a_line(highlight_set(&overlay));
    leaves_as_a_line(overlay.state.borrow().windows[0].stack.marks_set());
    assert_eq!(copied(&mut overlay), Some(Region::Rect(button())));
}

#[test]
fn zone_space_takes_the_line_away_with_the_light_on_the_compositor() {
    let mut overlay = button_lit();
    overlay.state.borrow_mut().on_key(VK_SPACE.0, NO_MODS);
    turn(&mut overlay);
    // The line fades out where it is on the compositor, from the moment the light's cover
    // starts fading in over it.
    assert_eq!(line(&overlay), Some((button(), 0.0)));
    leaves_as_a_line(highlight_set(&overlay));
    {
        let state = overlay.state.borrow();
        let v = state.windows[0].line.shown().unwrap();
        let s = state.session.as_ref().unwrap();
        let light = s
            .marks_motion
            .motion(v.opacity.since)
            .light_fade
            .expect("the light goes");
        assert_eq!(
            (v.rect, light.rect, light.since),
            (button(), button(), v.opacity.since)
        );
    }
    settles_on(&mut overlay, "muted", None);
    assert_eq!(highlight_set(&overlay), MarksSet::Held(0.0));
}

/// A window that forgets what its layers show (a theme's change, the pointer-free picture)
/// paints its zone line again where it is, and the line goes as it always does when the
/// pointer leaves before the next frame, never left on screen.
#[test]
fn zone_line_forgotten_by_a_repaint_still_leaves_when_the_pointer_does() {
    let mut overlay = button_lit();
    overlay.state.borrow_mut().windows[0].forget_marks();
    assert!(overlay.state.borrow().windows[0].line.repaints());
    overlay.state.borrow_mut().on_move(at(1000, 650), false);
    turn(&mut overlay);
    assert_eq!(lit(&overlay), None);
    assert_eq!(line(&overlay), Some((button(), 0.0)));
    assert!(!overlay.state.borrow().windows[0].line.repaints());
    leaves_as_a_line(highlight_set(&overlay));
    settles_on(&mut overlay, "left", None);
}

/// Once every fade of `step` is over, the line shows `want` in full, or nothing.
#[track_caller]
fn settles_on(overlay: &mut Overlay, step: &str, want: Option<Rect>) {
    settle_frames(overlay);
    let over = Instant::now() + snip_render::MARKS_FADE + Duration::from_millis(30);
    run_until(overlay, Duration::from_secs(1), |_| Instant::now() >= over);
    settle_frames(overlay);
    assert_eq!(line(overlay), want.map(|r| (r, 1.0)), "{step}");
}

/// Each edge of `r` lies between those of `a` and `b`: on its way from one to the other
/// (sampled a refresh ahead, it has set off already).
#[track_caller]
fn assert_between(r: Rect, a: Rect, b: Rect, step: &str) {
    let within = |v: i32, x: i32, y: i32| v >= x.min(y) && v <= x.max(y);
    assert!(
        within(r.left, a.left, b.left)
            && within(r.top, a.top, b.top)
            && within(r.right, a.right, b.right)
            && within(r.bottom, a.bottom, b.bottom),
        "{step}: {r:?} not between {a:?} and {b:?}"
    );
}

/// A warm hop out of the button onto its pane: the line stays on the button while the
/// pointer travels (a step up is held back), and flies to the pane, from where it is, in
/// the move that lands there.
#[test]
fn zone_warm_hop_flies_the_one_line_to_where_the_pointer_lands() {
    let mut overlay = zones_animated();
    overlay.set_zones_light(ZonesLight::Settled);
    let t0 = Instant::now();
    let hover = |overlay: &mut Overlay, x: i32, ms: u64| {
        {
            let mut state = overlay.state.borrow_mut();
            if state.hover_zone_at(at(x, 230), t0 + Duration::from_millis(ms)) {
                state.redraw();
            }
        }
        turn(overlay);
        line(overlay)
    };
    let flies = |overlay: &Overlay, step: &str| {
        let v = overlay.state.borrow().windows[0].line.shown().unwrap();
        assert_eq!(v.entrance, None, "{step}");
        assert_between(v.rect, button(), pane(), step);
    };
    // The first light, after the dwell: the button's line comes in.
    for i in 0..20 {
        hover(&mut overlay, 250 + i, 8 * u64::try_from(i).unwrap());
    }
    settles_on(&mut overlay, "first light", Some(button()));
    // Away fast (40 px a report) over the pane: the button's line stays.
    for i in 0..5 {
        let l = hover(
            &mut overlay,
            300 + 40 * i,
            160 + 8 * u64::try_from(i).unwrap(),
        );
        assert_eq!(l, Some((button(), 1.0)), "away {i}");
    }
    // Landing (2 px a report): once the pace reads slow, before the hold is over (248 ms),
    // the pane lights in that move and the line flies there; then it stays.
    let mut landed = None;
    for i in 0..6 {
        let l = hover(
            &mut overlay,
            452 + 2 * i,
            200 + 8 * u64::try_from(i).unwrap(),
        );
        if landed.is_none() && l == Some((pane(), 1.0)) {
            landed = Some(i);
            flies(&overlay, "flies as it lands");
        }
        let want = if landed.is_some() { pane() } else { button() };
        assert_eq!(l, Some((want, 1.0)), "land {i}");
    }
    assert!(landed.is_some(), "the pane lit while landing");
    settles_on(&mut overlay, "landed", Some(pane()));
}

/// A zone lit while the last one's line still fades: that line turns back and flies there.
#[test]
fn zone_line_leaving_flies_on_to_a_zone_lit_meanwhile() {
    let mut overlay = button_lit();
    let step = |overlay: &mut Overlay, p: Point| {
        overlay.state.borrow_mut().on_move(p, false);
        turn(overlay);
    };
    step(&mut overlay, at(1000, 650));
    assert_eq!(line(&overlay), Some((button(), 0.0)));
    step(&mut overlay, at(400, 400));
    let v = overlay.state.borrow().windows[0].line.shown().unwrap();
    // Still fading (83 ms from the move): as it is whenever this machine is not stalled.
    if v.entrance.is_none() {
        assert_eq!((v.target, v.opacity.to), (pane(), 1.0));
        assert!(v.opacity.from > 0.0, "from the opacity it got to");
        assert_between(v.rect, button(), pane(), "from where it was");
    }
    settles_on(&mut overlay, "flown on", Some(pane()));
}

/// Every hand-off the zone line went through when two layers drew it (the log of 2026-12-12:
/// settle, leave, taken back mid-entrance, fly-on, warm flight, Space and
/// Space again, the exit), on the screen's layers: at every step one line or none, on the
/// window's zone line alone (the marks show nothing of it), and once a fade is over nothing
/// left where a line was. After the exit and the hide, nothing shows and no pixels are kept.
#[test]
fn zone_line_has_one_drawer_through_every_hand_off() {
    let mut overlay = zones_animated();
    let pane_at = at(400, 400);
    let nowhere = at(1000, 650);
    let step = |overlay: &mut Overlay, f: &dyn Fn(&mut State)| {
        f(&mut overlay.state.borrow_mut());
        turn(overlay);
        line(overlay)
    };
    // Settle: the button comes in.
    assert_eq!(
        step(&mut overlay, &|s| s.on_move(ON_BUTTON, false)),
        Some((button(), 1.0))
    );
    // Taken back mid-entrance: the same line flies to the pane.
    assert_eq!(
        step(&mut overlay, &|s| s.on_move(pane_at, false)),
        Some((pane(), 1.0))
    );
    settles_on(&mut overlay, "pane", Some(pane()));
    // Leave, then the button lit again mid-fade: it flies on, turning back.
    assert_eq!(
        step(&mut overlay, &|s| s.on_move(nowhere, false)),
        Some((pane(), 0.0))
    );
    let back = step(&mut overlay, &|s| s.on_move(ON_BUTTON, false));
    assert_eq!(back, Some((button(), 1.0)));
    settles_on(&mut overlay, "back", Some(button()));
    // Space mutes: it leaves where it is; Space again mid-leave: back where it was.
    let muted = step(&mut overlay, &|s| {
        s.on_key(VK_SPACE.0, NO_MODS);
    });
    assert_eq!(muted, Some((button(), 0.0)));
    let unmuted = step(&mut overlay, &|s| {
        s.on_key(VK_SPACE.0, NO_MODS);
    });
    assert_eq!(unmuted, Some((button(), 1.0)));
    settles_on(&mut overlay, "unmuted", Some(button()));
    // Gone, then the pane from nothing: one line, round the pane.
    step(&mut overlay, &|s| s.on_move(nowhere, false));
    settles_on(&mut overlay, "nothing lit", None);
    assert_eq!(
        step(&mut overlay, &|s| s.on_move(pane_at, false)),
        Some((pane(), 1.0))
    );
    settles_on(&mut overlay, "pane again", Some(pane()));
    // The exit: the line leaves as marks that go, and nothing is left after.
    click_at(&mut overlay, pane_at);
    let over = run_until(&mut overlay, Duration::from_secs(2), |o| {
        let s = o.state.borrow();
        s.session.is_none() && s.exit.is_none()
    });
    assert!(over, "the exit ended");
    let state = overlay.state.borrow();
    let w = &state.windows[0];
    assert_eq!(w.line.shown(), None, "no line after the exit");
    assert_eq!(w.line.placed(), None, "no pixels kept");
    assert_eq!(w.stack.highlight_set(), MarksSet::Held(0.0));
}

#[test]
fn off_screen_window_steps_cleanly_by_wheel_and_never_self_holds() {
    let off = rect(-200, 100, 900, 600);
    let visible = rect(0, 100, 900, 600);
    let inner_pane = rect(0, 150, 500, 500);
    let btn = button();
    let tree = ZoneTree::new(
        off,
        [
            zone(inner_pane, ZoneKind::Child, 0),
            zone(btn, ZoneKind::Part, 50_006),
        ],
    );
    let mut source = app_zones(tree, None);
    source.windows[0].bounds = off;
    let (overlay, layout) = zone_fixture();
    let overlay = show_parts(overlay, layout, ZonesLight::Always, source);
    overlay.state.borrow_mut().on_move(ON_BUTTON, false);
    assert_eq!(lit(&overlay), Some(btn));
    assert!(overlay.state.borrow_mut().zone_wheel(120));
    assert_eq!(lit(&overlay), Some(inner_pane));
    assert!(overlay.state.borrow_mut().zone_wheel(120));
    assert_eq!(lit(&overlay), Some(visible));
    // Wheel down from the clipped window must step to inner_pane, not skip to button.
    assert!(overlay.state.borrow_mut().zone_wheel(-120));
    assert_eq!(
        lit(&overlay),
        Some(inner_pane),
        "wheel down from an off-screen window must reach its child pane"
    );

    // Warm follow fast move on the off-screen window must never trigger a self step-up hold.
    let mut source2 = app_zones(ZoneTree::new(off, []), None);
    source2.windows[0].bounds = off;
    let (overlay2, layout2) = zone_fixture();
    let overlay2 = show_parts(overlay2, layout2, ZonesLight::Settled, source2);
    let t0 = Instant::now();
    let crawl = glide(&overlay2, t0, 0, at(100, 230), 1, 20);
    assert_eq!(crawl.last(), Some(&Some(visible)));
    assert!(warm(&overlay2));
    let fast = glide(&overlay2, t0, 160, at(140, 230), 40, 6);
    assert_eq!(fast, [Some(visible); 6]);
    assert_eq!(
        overlay2.state.borrow().zones_hold_due(),
        None,
        "an off-screen window must not arm a step-up hold against its own clipped rect"
    );
}

#[test]
fn zone_wheel_level_resets_after_bare_desktop_selection_or_mute() {
    // 1. Leaving onto bare desktop must release a wheel-held parent level.
    let overlay = overlay_with_zones(false, RectangleZones::Parts);
    overlay.state.borrow_mut().on_move(ON_BUTTON, false);
    assert!(overlay.state.borrow_mut().zone_wheel(120));
    assert_eq!(lit(&overlay), Some(pane()));
    overlay.state.borrow_mut().on_move(at(1000, 650), false);
    assert_eq!(lit(&overlay), None);
    overlay.state.borrow_mut().on_move(ON_BUTTON, false);
    assert_eq!(
        lit(&overlay),
        Some(button()),
        "returning from bare desktop must pick the default level, not the old wheel-held pane"
    );

    // 2. Settled mode: selecting a zone (Quick markup) then starting over with right-click
    // must not stay stuck on the wheel-held level from before the selection.
    let overlay = settled_overlay(true);
    let t0 = Instant::now();
    first_light(&overlay, t0);
    assert!(overlay.state.borrow_mut().zone_wheel(120));
    assert_eq!(lit(&overlay), Some(pane()));
    overlay.state.borrow_mut().on_down(ON_BUTTON);
    overlay.state.borrow_mut().on_up(ON_BUTTON);
    overlay.state.borrow_mut().on_right_down(ON_BUTTON);
    let after = glide(&overlay, t0, 300, at(250, 230), 1, 20);
    assert_eq!(
        after.last(),
        Some(&Some(button())),
        "after a selection and right-click start-over, default level must return"
    );

    // 3. Settled mode: muting and unmuting with Space must release a wheel-held level.
    let overlay = settled_overlay(false);
    let t0 = Instant::now();
    first_light(&overlay, t0);
    overlay
        .state
        .borrow_mut()
        .session
        .as_mut()
        .unwrap()
        .last_pointer = Some(ON_BUTTON);
    assert!(overlay.state.borrow_mut().zone_wheel(120));
    assert_eq!(lit(&overlay), Some(pane()));
    overlay.state.borrow_mut().on_key(VK_SPACE.0, NO_MODS);
    assert_eq!(lit(&overlay), None);
    overlay.state.borrow_mut().on_key(VK_SPACE.0, NO_MODS);
    assert_eq!(
        lit(&overlay),
        Some(button()),
        "unmuting with Space must not stay stuck on the old wheel-held pane"
    );
}

#[test]
fn zone_wheel_during_a_step_up_hold_steps_to_the_parent_and_never_grows_on_scroll_down() {
    let t0 = Instant::now();
    // 1. Scroll up 1 notch during the 80 ms hold must land on the parent pane, not skip to window.
    let overlay = two_parts_lit(t0);
    // Move fast into wide_pane (gap > 12 DIP from left_part): starts the step-up hold.
    let _ = glide(&overlay, t0, 160, at(290, 230), 40, 2);
    assert_eq!(lit(&overlay), Some(left_part()));
    assert!(overlay.state.borrow().zones_hold_due().is_some());
    assert!(overlay.state.borrow_mut().zone_wheel(120));
    assert_eq!(
        lit(&overlay),
        Some(wide_pane()),
        "one notch up from a held child must land on its parent pane"
    );
    assert_eq!(overlay.state.borrow().zones_hold_due(), None);

    // 2. Scroll down during the 80 ms hold must never grow from left_part to wide_pane.
    let overlay2 = two_parts_lit(t0);
    let _ = glide(&overlay2, t0, 160, at(290, 230), 40, 2);
    assert_eq!(lit(&overlay2), Some(left_part()));
    let due = overlay2.state.borrow().zones_hold_due().unwrap();
    assert!(overlay2.state.borrow_mut().zone_wheel(-120));
    assert_eq!(
        lit(&overlay2),
        Some(left_part()),
        "scrolling down during a step-up hold must not grow to the parent"
    );
    assert_eq!(overlay2.state.borrow().zones_hold_due(), Some(due));
    assert!(overlay2.state.borrow_mut().zone_wheel(120));
    assert_eq!(lit(&overlay2), Some(wide_pane()));
    assert_eq!(overlay2.state.borrow().zones_hold_due(), None);

    for downs in [1, 2] {
        let overlay = two_parts_lit(t0);
        let _ = glide(&overlay, t0, 160, at(290, 230), 40, 2);
        let due = overlay.state.borrow().zones_hold_due().unwrap();
        for _ in 0..downs {
            assert!(overlay.state.borrow_mut().zone_wheel(-120));
            assert_eq!(lit(&overlay), Some(left_part()));
            assert_eq!(overlay.state.borrow().zones_hold_due(), Some(due));
        }
        overlay
            .state
            .borrow_mut()
            .on_loupe_timer(due + Duration::from_millis(1));
        assert_eq!(lit(&overlay), Some(wide_pane()));
        assert_eq!(overlay.state.borrow().zones_hold_due(), None);
    }
}

#[test]
fn opening_the_mode_menu_by_keyboard_clears_the_lit_zone_and_blocks_the_wheel() {
    let overlay = overlay_with_zones(false, RectangleZones::Parts);
    overlay.state.borrow_mut().on_move(ON_BUTTON, false);
    assert_eq!(lit(&overlay), Some(button()));
    // Alt+A opens the mode drop-down while the pointer sits on the button.
    let alt = Mods {
        ctrl: false,
        shift: false,
        alt: true,
    };
    assert!(overlay.state.borrow_mut().on_key(u16::from(b'A'), alt));
    assert!(
        overlay
            .state
            .borrow()
            .session
            .as_ref()
            .unwrap()
            .bar
            .menu_open()
    );
    assert_eq!(
        lit(&overlay),
        None,
        "opening the mode menu by keyboard must clear the lit zone"
    );
    assert!(
        !overlay.state.borrow_mut().zone_wheel(120),
        "wheel must not step zones while the mode menu is open"
    );
    // Esc closes the menu and brings the zone back where the pointer rests.
    assert!(overlay.state.borrow_mut().on_key(VK_ESCAPE.0, NO_MODS));
    assert!(
        !overlay
            .state
            .borrow()
            .session
            .as_ref()
            .unwrap()
            .bar
            .menu_open()
    );
    assert_eq!(lit(&overlay), Some(button()));
}

#[test]
fn keyboard_selection_disables_zone_hover_and_switching_to_rectangle_prefetches() {
    // 1. Keyboard selection owns Rectangle mode: zones_on becomes false.
    let mut overlay = painted_button(true);
    assert!(overlay.state.borrow_mut().on_key(VK_RETURN.0, NO_MODS));
    assert!(key(&overlay, VK_DOWN.0, SHIFT));
    assert_eq!(
        overlay
            .state
            .borrow()
            .session
            .as_ref()
            .unwrap()
            .selection
            .keyboard_rect(),
        Some(rect(320, 180, 960, 541))
    );
    assert!(
        !overlay
            .state
            .borrow()
            .zones_on(overlay.state.borrow().session.as_ref().unwrap()),
        "keyboard selection must disable zone hover"
    );
    zone_shortcut(&overlay, b'C');
    assert!(key(&overlay, VK_ESCAPE.0, NO_MODS));
    assert!(overlay.is_open() && overlay.take_result().is_none());

    // 2. Opening in Window mode and switching to Rectangle mode prefetches window parts.
    let (mut overlay, layout) = zone_fixture();
    let source = app_zones(app_tree(true), None);
    let ahead = Rc::clone(&source.ahead);
    let windows = source.windows.clone();
    {
        let mut state = overlay.state.borrow_mut();
        state.rectangle_zones = RectangleZones::Parts;
        state.zone_source = Some(Box::new(source));
    }
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show_with(frozen, windows, Mode::Window, false, Activation::Focused)
        .unwrap();
    settle_frames(&mut overlay);
    assert!(
        ahead.borrow().is_empty(),
        "Window mode does not prefetch parts"
    );
    overlay
        .state
        .borrow_mut()
        .activate(snip_render::ControlId::ModeRectangle);
    assert_eq!(
        *ahead.borrow(),
        [77],
        "switching to Rectangle mode must prefetch window parts"
    );
}

#[test]
fn space_unmute_after_moving_while_muted_lights_where_the_pointer_rested() {
    // Muted before first move (or while travelling fast), then moved onto button and rested:
    // pressing Space to unmute must light the button immediately, not stay dead.
    let overlay = settled_overlay_at(false, || Some(at(100, 100)));
    overlay.state.borrow_mut().pointer_now = || None;
    // The first Space lights the window under the pointer, the second mutes.
    overlay.state.borrow_mut().on_key(VK_SPACE.0, NO_MODS);
    overlay.state.borrow_mut().on_key(VK_SPACE.0, NO_MODS);
    assert!(
        !overlay
            .state
            .borrow()
            .session
            .as_ref()
            .unwrap()
            .zones
            .warm()
    );
    // Move to the button while muted, long enough ago to count as rested.
    {
        let mut state = overlay.state.borrow_mut();
        let past = Instant::now() - FIRST_TUNE.rest - Duration::from_millis(20);
        state.session.as_mut().unwrap().last_pointer = Some(ON_BUTTON);
        state.hover_zone_at(ON_BUTTON, past);
    }
    assert_eq!(lit(&overlay), None, "still muted");
    overlay.state.borrow_mut().on_key(VK_SPACE.0, NO_MODS);
    assert_eq!(
        lit(&overlay),
        Some(button()),
        "unmuting with Space after resting on a target must light it at once"
    );
}

#[test]
fn magnetic_replacement_with_equal_count_rebuilds_once() {
    let first = app_tree(false);
    let moved = rect(160, 150, 500, 500);
    let second = ZoneTree::new(
        window(),
        [Zone {
            rect: moved,
            ..first.zones().nth(1).unwrap()
        }],
    );
    let mut hover = ZoneHover::default();
    for (tree, edge) in [(&first, pane()), (&second, moved)] {
        assert_eq!(
            hover.new_targets(77, tree).unwrap().collect::<Vec<_>>(),
            [edge]
        );
        assert!(hover.new_targets(77, tree).is_none());
    }
}

#[test]
fn magnetic_snap_targets_update_when_parts_arrive_under_a_resting_pointer() {
    let (overlay, layout) = zone_fixture();
    let source = app_zones(ZoneTree::new(window(), []), Some(app_tree(true)));
    let overlay = zones_shown_with(
        overlay,
        layout,
        true,
        RectangleZones::Parts,
        true,
        ZonesLight::Settled,
        source,
    );
    // Hover over the window before its parts arrive, then rest until it lights.
    let press = at(203, 203);
    overlay.state.borrow_mut().on_move(press, false);
    overlay
        .state
        .borrow_mut()
        .on_loupe_timer(Instant::now() + Duration::from_secs(1));
    assert_eq!(lit(&overlay), Some(window()));
    // Parts arrive while the pointer stays completely still.
    overlay.state.borrow_mut().take_zones();
    assert!(
        overlay
            .state
            .borrow()
            .session
            .as_ref()
            .unwrap()
            .magnetic
            .window_rects
            .contains(&button()),
        "late parts arriving under a resting pointer must join magnetic snap targets"
    );
}

#[test]
fn magnetic_edges_never_break_a_lit_or_unseen_zone_click() {
    // 1. Unseen zone click (Settled + Quick markup + Magnetic edges): pressing 5 px from the
    // button's corner snaps the drag anchor to (200, 200), which is past the 4 DIP click slop
    // from the release point (205, 205). A stationary click must still take the button, not a
    // 5x5 rectangle.
    let overlay = overlay_lit(true, RectangleZones::Parts, true, ZonesLight::Settled);
    let corner_near = at(205, 205);
    overlay.state.borrow_mut().on_move(corner_near, false);
    assert_eq!(lit(&overlay), None, "not settled yet");
    overlay.state.borrow_mut().on_down(corner_near);
    overlay.state.borrow_mut().on_up(corner_near);
    let (region, _, _) = selection_and_strip(&overlay);
    assert_eq!(
        region,
        Some(Region::Rect(button())),
        "a stationary click near a snapped corner must take the unseen zone, not a 5x5 box"
    );

    // 2. Lit zone click with Magnetic edges that slips 3 px (within 4 DIP slop) toward a
    // button edge: release-time magnetic snap must not pull the release past click slop.
    let overlay2 = overlay_with(true, RectangleZones::Parts, true);
    let press = at(208, 208);
    let slip = at(205, 205);
    overlay2.state.borrow_mut().on_move(press, false);
    assert_eq!(lit(&overlay2), Some(button()));
    overlay2.state.borrow_mut().on_down(press);
    overlay2.state.borrow_mut().on_move(slip, true);
    assert_eq!(lit(&overlay2), Some(button()), "still within click slop");
    overlay2.state.borrow_mut().on_up(slip);
    let (region2, _, _) = selection_and_strip(&overlay2);
    assert_eq!(
        region2,
        Some(Region::Rect(button())),
        "release-time magnetic snap must not turn a lit-zone click into a tiny drag"
    );
}

#[test]
fn hover_latch_stays_off_in_rectangle_mode_when_zones_are_off_muted_or_cold() {
    use crate::pointer_watch::PointerWatch;
    let watch = || {
        let t0 = Instant::now();
        let mut w = PointerWatch::new(at(0, 100), t0);
        w.message(at(1000, 100), t0 + Duration::from_millis(10));
        w
    };
    // 1. Zones Off: hover_latches must be false in Rectangle mode.
    let mut off = overlay_with_zones(false, RectangleZones::Off);
    off.state.borrow_mut().paint().unwrap();
    end_fades(&mut off);
    off.state.borrow_mut().hover_watch = Some(watch());
    assert!(
        !off.state.borrow().hover_latches(),
        "Rectangle mode with zones off must not late-latch frames"
    );

    // 2. Settled and cold (nothing lit yet, travelling): hover_latches must be false.
    let mut cold = settled_overlay(false);
    cold.state.borrow_mut().paint().unwrap();
    end_fades(&mut cold);
    cold.state.borrow_mut().hover_watch = Some(watch());
    assert!(
        !cold.state.borrow().hover_latches(),
        "cold Settled Rectangle mode cannot light while sweeping and must not late-latch"
    );

    // 3. Once warm (following) and painted, hover_latches turns on; Space mute turns it off.
    let t0 = Instant::now();
    first_light(&cold, t0);
    cold.state.borrow_mut().paint().unwrap();
    cold.state.borrow_mut().hover_watch = Some(watch());
    assert!(
        cold.state.borrow().hover_latches(),
        "warm following Rectangle mode may late-latch ahead of a crossing"
    );
    cold.state.borrow_mut().on_key(VK_SPACE.0, NO_MODS);
    cold.state.borrow_mut().paint().unwrap();
    cold.state.borrow_mut().hover_watch = Some(watch());
    assert!(
        !cold.state.borrow().hover_latches(),
        "muted zones must not late-latch"
    );
}

/// The full-screen game's window in the game tests: the whole monitor, behind the app.
const GAME: u64 = 55;

fn game_bounds() -> Rect {
    rect(0, 0, 1280, 720)
}

/// Over the game, outside the app on top of it.
const ON_GAME: Point = Point { x: 1000, y: 650 };

/// An overlay opened without the focus over a full-screen game ([`GAME`], covering the
/// monitor, its tree only its own frame so far), with the app (window 77) on top of it, as
/// Core opens it over a game; zones lighting as `light`. Also the windows whose zones were
/// asked for at the pointer, ahead, and for panes.
fn game_overlay(quick_markup: bool, light: ZonesLight) -> (Overlay, [Rc<RefCell<Vec<u64>>>; 3]) {
    let (mut overlay, layout) = zone_fixture();
    let mut source = app_zones(app_tree(true), None);
    source.windows.insert(
        1,
        WindowInfo {
            id: GAME,
            bounds: game_bounds(),
            title: "Game".into(),
        },
    );
    source.trees.insert(GAME, ZoneTree::new(game_bounds(), []));
    let seen = [
        Rc::clone(&source.requests),
        Rc::clone(&source.ahead),
        Rc::clone(&source.panels),
    ];
    overlay.set_zones_light(light);
    overlay.set_zone_game(Some(GAME));
    {
        let mut state = overlay.state.borrow_mut();
        state.foreground = || GAME as isize;
        state.full_screen_check = || Some(GAME as isize);
        state.rectangle_zones = RectangleZones::Parts;
        state.zone_source = Some(Box::new(source));
    }
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show_with_lazy_windows(frozen, Mode::Rectangle, quick_markup, Activation::Unfocused)
        .unwrap();
    settle_frames(&mut overlay);
    (overlay, seen)
}

/// Hands the frozen picture's grid to the zones as magnetic edges would, and polls for
/// panes where the pointer is.
fn poll_panels_now(overlay: &Overlay) {
    let mut state = overlay.state.borrow_mut();
    let size = state.layout.virtual_bounds().size();
    let grid = Arc::new(LumaGrid {
        size,
        luma: vec![35; (size.w * size.h) as usize],
    });
    state.session.as_mut().unwrap().magnetic.pixels = MagneticPixels::Ready(grid);
    state.poll_panels();
}

#[test]
fn a_full_screen_game_window_never_lights_and_its_zones_are_never_asked_for() {
    for light in [ZonesLight::Always, ZonesLight::Settled] {
        let (overlay, [requests, ahead, panels]) = game_overlay(false, light);
        let rest = |o: &Overlay| {
            o.state
                .borrow_mut()
                .on_loupe_timer(Instant::now() + Duration::from_secs(1));
        };
        overlay.state.borrow_mut().on_move(at(990, 640), false);
        overlay.state.borrow_mut().on_move(ON_GAME, false);
        rest(&overlay);
        assert_eq!(
            lit(&overlay),
            None,
            "{light:?}: the dim stays over the game"
        );
        poll_panels_now(&overlay);
        // The app on top of the game keeps its zones, and the game stays dark after it.
        overlay.state.borrow_mut().on_move(ON_BUTTON, false);
        rest(&overlay);
        assert_eq!(lit(&overlay), Some(button()), "{light:?}");
        overlay.state.borrow_mut().on_move(ON_GAME, false);
        rest(&overlay);
        assert_eq!(lit(&overlay), None, "{light:?}");
        poll_panels_now(&overlay);
        assert!(!overlay.state.borrow_mut().zone_wheel(120), "{light:?}");
        assert!(
            !requests.borrow().contains(&GAME),
            "{:?}",
            requests.borrow()
        );
        assert_eq!(*ahead.borrow(), [77], "{light:?}: only the app ahead");
        assert!(
            panels.borrow().is_empty(),
            "{light:?}: {:?}",
            panels.borrow()
        );
    }
}

#[test]
fn a_press_over_the_game_window_draws_from_its_first_pixel() {
    let (overlay, _) = game_overlay(true, ZonesLight::Always);
    // Over a lit zone, a slip under its 4 DIP click slop is a click; over the game it
    // is the rectangle drawn, as with zones off.
    let end = at(ON_GAME.x + MIN_DRAG_PX, ON_GAME.y + MIN_DRAG_PX);
    overlay.state.borrow_mut().on_move(ON_GAME, false);
    overlay.state.borrow_mut().on_down(ON_GAME);
    overlay.state.borrow_mut().on_move(end, true);
    assert_eq!(lit(&overlay), None);
    overlay.state.borrow_mut().on_up(end);
    let (region, _, _) = selection_and_strip(&overlay);
    assert_eq!(region, Some(Region::Rect(Rect::from_points(ON_GAME, end))));
}

#[test]
fn space_lets_the_game_window_light_as_its_window_alone() {
    let (mut overlay, [requests, _, panels]) = game_overlay(false, ZonesLight::Always);
    overlay.state.borrow_mut().on_move(ON_GAME, false);
    assert_eq!(lit(&overlay), None);
    // The game's window where the app on top leaves it, as any covered window lights.
    let uncovered = rect(900, 0, 1280, 720);
    overlay.state.borrow_mut().on_key(VK_SPACE.0, NO_MODS);
    assert_eq!(
        lit(&overlay),
        Some(uncovered),
        "the game's window, lit at once"
    );
    poll_panels_now(&overlay);
    assert!(
        !requests.borrow().contains(&GAME),
        "{:?}",
        requests.borrow()
    );
    assert!(panels.borrow().is_empty(), "{:?}", panels.borrow());
    // The app keeps its parts.
    overlay.state.borrow_mut().on_move(ON_BUTTON, false);
    assert_eq!(lit(&overlay), Some(button()));
    // Space again mutes as anywhere.
    overlay.state.borrow_mut().on_key(VK_SPACE.0, NO_MODS);
    assert_eq!(lit(&overlay), None, "muted");
    overlay.state.borrow_mut().on_key(VK_SPACE.0, NO_MODS);
    // A click on the game takes its window.
    click_at(&mut overlay, ON_GAME);
    assert_eq!(copied(&mut overlay), Some(Region::Rect(uncovered)));
}

#[test]
fn a_game_s_snap_backs_never_reach_the_paces_and_a_breakout_starts_them_afresh() {
    use super::super::loupe::Pace;
    thread_local! {
        static SNAP_FG: Cell<isize> = const { Cell::new(0) };
        static SNAP_REQ: RefCell<Option<snip_win::ForegroundRequest>> = const { RefCell::new(None) };
    }
    let (overlay, _) = game_overlay(false, ZonesLight::Settled);
    SNAP_FG.set(GAME as isize);
    SNAP_REQ.with(|r| *r.borrow_mut() = None);
    {
        let mut state = overlay.state.borrow_mut();
        state.foreground = || SNAP_FG.get();
        state.session.as_mut().unwrap().shown_over = GAME as isize;
        state.take_foreground_on_helper = |req| {
            SNAP_REQ.with(|r| *r.borrow_mut() = Some(req));
            true
        };
    }
    let t0 = Instant::now();
    let ms = |n: u64| t0 + Duration::from_millis(n);
    let mv = |p: Point, t: Instant, down: bool| overlay.state.borrow_mut().on_move_at(p, down, t);
    let zones_pace = |o: &Overlay, check: &dyn Fn(&Pace)| {
        let state = o.state.borrow();
        check(state.session.as_ref().unwrap().zones.pace());
    };
    // A game pins the pointer at A and snaps it back each frame; the hand moves it away.
    let a = at(1000, 400);
    mv(a, ms(0), false);
    mv(at(1025, 400), ms(8), false);
    mv(a, ms(16), false);
    mv(at(1030, 402), ms(24), false);
    mv(at(1001, 401), ms(32), false);
    let mut want = Pace::default();
    want.set_tune(FIRST_TUNE);
    for (p, t) in [(a, 0), (at(1025, 400), 8), (at(1030, 402), 24)] {
        want.sample(p, 100, ms(t));
    }
    zones_pace(&overlay, &|pace| {
        assert_eq!(*pace, want, "as without the snap-backs")
    });
    // The third return breaks out: the overlay takes the focus through the helper and the
    // pace starts afresh, the breakout's own return left out too.
    mv(at(1026, 400), ms(40), false);
    mv(a, ms(48), false);
    let req = SNAP_REQ
        .with(|r| r.borrow_mut().take())
        .expect("breakout must queue promotion on the helper");
    SNAP_FG.set(req.hwnd);
    overlay
        .state
        .borrow_mut()
        .on_foreground_done(req.wparam, true);
    assert_eq!(
        overlay.state.borrow().session.as_ref().unwrap().activation,
        Activation::Focused
    );
    let mut fresh = Pace::default();
    fresh.set_tune(FIRST_TUNE);
    zones_pace(&overlay, &|pace| assert_eq!(*pace, fresh));
    mv(at(1010, 410), ms(56), false);
    fresh.sample(at(1010, 410), 100, ms(56));
    zones_pace(&overlay, &|pace| assert_eq!(*pace, fresh, "a fresh anchor"));

    // The lens's pace during a press leaves them out the same way.
    let (overlay, _) = game_overlay(false, ZonesLight::Settled);
    let mv = |p: Point, t: Instant, down: bool| overlay.state.borrow_mut().on_move_at(p, down, t);
    mv(a, ms(0), false);
    overlay.state.borrow_mut().on_down(a);
    mv(at(1025, 400), ms(8), true);
    mv(a, ms(16), true);
    mv(at(1030, 402), ms(24), true);
    mv(at(1001, 401), ms(32), true);
    let state = overlay.state.borrow();
    assert_eq!(
        state.session.as_ref().unwrap().loupe_pace.points(),
        [a, at(1025, 400), at(1030, 402)]
    );
}

#[test]
fn a_wheel_notch_before_the_first_light_lights_the_zone_and_steps_from_it() {
    // Still settling on the button: the notch up lights it and steps to the pane at once.
    let overlay = settled_overlay(false);
    overlay.state.borrow_mut().on_move(ON_BUTTON, false);
    assert_eq!(lit(&overlay), None, "not settled yet");
    assert!(overlay.state.borrow_mut().zone_wheel(120));
    assert_eq!(lit(&overlay), Some(pane()));
    assert!(warm(&overlay), "the hover follows from here");
    assert!(overlay.state.borrow_mut().zone_wheel(-120));
    assert_eq!(lit(&overlay), Some(button()));
    // No move since the open: the zone where the pointer opened, half a notch at a time.
    let overlay = settled_overlay_at(false, || Some(ON_BUTTON));
    assert!(overlay.state.borrow_mut().zone_wheel(60));
    assert_eq!(lit(&overlay), None, "half a notch lights nothing");
    assert!(overlay.state.borrow_mut().zone_wheel(60));
    assert_eq!(lit(&overlay), Some(pane()));
    // Muted, or with the mode menu open: the wheel is not the zones'. (The first Space
    // lights, the second mutes.)
    let overlay = settled_overlay_at(false, || Some(ON_BUTTON));
    overlay.state.borrow_mut().on_key(VK_SPACE.0, NO_MODS);
    overlay.state.borrow_mut().on_key(VK_SPACE.0, NO_MODS);
    assert!(!overlay.state.borrow_mut().zone_wheel(120));
    assert_eq!(lit(&overlay), None, "muted");
    let overlay = settled_overlay_at(false, || Some(ON_BUTTON));
    let alt = Mods {
        ctrl: false,
        shift: false,
        alt: true,
    };
    assert!(overlay.state.borrow_mut().on_key(u16::from(b'A'), alt));
    assert!(!overlay.state.borrow_mut().zone_wheel(120));
    assert_eq!(lit(&overlay), None, "menu open");
    // Over a full-screen game's window nothing lights by the wheel either.
    let (overlay, _) = game_overlay(false, ZonesLight::Settled);
    overlay.state.borrow_mut().on_move(ON_GAME, false);
    assert!(!overlay.state.borrow_mut().zone_wheel(120));
    assert_eq!(lit(&overlay), None, "over the game");
}

/// A settled overlay whose window lit while its parts were on their way: the pointer rests
/// on the button and the window level lit at the instant returned; the parts come at the
/// next delivery.
fn window_lit_while_gathering() -> (Overlay, Instant) {
    let overlay = settled_overlay(false);
    overlay.state.borrow_mut().zone_source = Some(Box::new(app_zones(
        ZoneTree::new(window(), []),
        Some(app_tree(true)),
    )));
    overlay.state.borrow_mut().on_move(ON_BUTTON, false);
    let lit_at = Instant::now() + Duration::from_secs(1);
    overlay.state.borrow_mut().on_loupe_timer(lit_at);
    assert_eq!(lit(&overlay), Some(window()));
    (overlay, lit_at)
}

#[test]
fn warm_crossing_rechecks_fast_parts_at_rest_unless_the_wheel_took_over() {
    for (delivery_ms, wheel, late_clock) in [
        (20, false, false),
        (50, false, false),
        (20, true, false),
        (20, false, true),
    ] {
        let overlay = settled_overlay(false);
        let start = Instant::now();
        first_light(&overlay, start);
        let end = start + Duration::from_millis(160);
        let target = rect(930, 100, 1250, 600);
        let part = rect(950, 200, 1100, 310);
        let p = at(1000, 230);
        let mut source = app_zones(app_tree(true), None);
        source.windows.insert(0, zone_window(88, target));
        source.later = Some((
            88,
            ZoneTree::new(
                target,
                [Zone {
                    rect: part,
                    kind: ZoneKind::Part,
                    control: 50_000,
                    depth: 1,
                    raw_depth: 0,
                }],
            ),
        ));
        {
            let mut state = overlay.state.borrow_mut();
            state.zone_source = Some(Box::new(source));
            state.session.as_mut().unwrap().last_pointer = Some(p);
            state.hover_zone_at(p, end);
            assert_eq!(state.zones_light_due(), None);
        }
        assert_eq!(lit(&overlay), Some(target));
        overlay
            .state
            .borrow_mut()
            .take_zones_at(end + Duration::from_millis(delivery_ms));
        if delivery_ms == 20 {
            assert_eq!(lit(&overlay), Some(target));
            assert_eq!(
                overlay.state.borrow().zones_light_due(),
                Some(end + WARM_REST)
            );
            if wheel {
                assert!(overlay.state.borrow_mut().zone_wheel(120));
                assert_eq!(overlay.state.borrow().zones_light_due(), None);
            }
            let elapsed = if late_clock {
                LATE_PARTS + Duration::from_millis(1)
            } else {
                WARM_REST
            };
            overlay.state.borrow_mut().on_loupe_timer(end + elapsed);
        }
        assert_eq!(
            lit(&overlay),
            Some(if wheel || late_clock { target } else { part })
        );
        assert_eq!(overlay.state.borrow().zones_light_due(), None);
    }
}

#[test]
fn duplicate_moves_during_a_warm_crossing_do_not_flash_a_native_pane() {
    let target = rect(930, 100, 1250, 600);
    let pane = zone(rect(940, 140, 1230, 500), ZoneKind::Child, 0);
    let button = zone(rect(960, 200, 1120, 320), ZoneKind::Part, 50_000);
    let source = |tree, later, refining_child| FakeZones {
        windows: vec![zone_window(77, target)],
        trees: HashMap::from([(77, tree)]),
        later: Some((77, later)),
        refining_child,
        ..Default::default()
    };
    for (reply, want) in [
        (ZoneTree::new(target, [pane, button]), button.rect),
        (ZoneTree::new(target, []), pane.rect),
    ] {
        let overlay = settled_overlay(false);
        let start = Instant::now();
        first_light(&overlay, start);
        let mut state = overlay.state.borrow_mut();
        let p = at(1000, 230);
        let time = |ms: u64| start + Duration::from_millis(160 + ms);
        state.zone_source = Some(Box::new(source(
            ZoneTree::new(target, []),
            ZoneTree::new(target, [pane]),
            true,
        )));
        state.session.as_mut().unwrap().last_pointer = Some(p);
        for ms in [0, 8, 16] {
            state.hover_zone_at(p, time(ms));
        }
        state.take_zones_at(time(20));
        for ms in [24, 32, 40] {
            state.hover_zone_at(p, time(ms));
            assert_eq!(
                state.session.as_ref().unwrap().selection.zone(),
                Some(target)
            );
        }
        state.zone_source = Some(Box::new(source(
            ZoneTree::new(target, [pane]),
            reply,
            false,
        )));
        state.take_zones_at(time(45));
        state.on_loupe_timer(time(100));
        assert_eq!(state.session.as_ref().unwrap().selection.zone(), Some(want));
        assert_eq!(state.zones_light_due(), None);
    }
}

#[test]
fn the_first_timer_uses_a_queued_control_before_lighting_a_bare_window() {
    let overlay = settled_overlay(false);
    let mut source = app_zones(ZoneTree::new(window(), []), Some(app_tree(true)));
    source.queued_at_rest = true;
    let mut state = overlay.state.borrow_mut();
    state.zone_source = Some(Box::new(source));
    state.on_move(ON_BUTTON, false);
    let due = state.zones_light_due().unwrap();
    let lit = |state: &State| state.session.as_ref().unwrap().selection.zone();
    assert_eq!(lit(&state), None);
    state.on_loupe_timer(due);
    assert_eq!(lit(&state), Some(button()));
    state.take_zones_at(due + Duration::from_millis(1));
    assert_eq!(lit(&state), Some(button()));
    assert_eq!(state.zones_light_due(), None);
}

#[test]
fn the_first_timer_can_beat_the_wake_for_a_completed_control() {
    for (reply, want) in [
        (app_tree(true), button()),
        (ZoneTree::new(window(), []), pane()),
        (
            ZoneTree::new(
                window(),
                [zone(rect(120, 130, 400, 300), ZoneKind::Part, 50_000)],
            ),
            pane(),
        ),
    ] {
        let overlay = settled_overlay(false);
        let mut source = app_zones(app_tree(false), Some(reply));
        source.queued_at_rest = true;
        let mut state = overlay.state.borrow_mut();
        state.zone_source = Some(Box::new(source));
        state.on_move(ON_BUTTON, false);
        let due = state.zones_light_due().unwrap();
        assert_eq!(state.session.as_ref().unwrap().selection.zone(), None);
        state.on_loupe_timer(due);
        assert_eq!(state.session.as_ref().unwrap().selection.zone(), Some(want));
        state.take_zones_at(due + Duration::from_millis(1));
        assert_eq!(state.session.as_ref().unwrap().selection.zone(), Some(want));
    }
}

#[test]
fn a_late_native_pane_gives_an_active_read_one_chance_to_finish() {
    for (reply, picked) in [
        (Some(app_tree(true)), button()),
        (Some(ZoneTree::new(window(), [])), pane()),
        (None, pane()),
    ] {
        let (overlay, lit_at) = window_lit_while_gathering();
        let mut state = overlay.state.borrow_mut();
        let mut source = app_zones(ZoneTree::new(window(), []), Some(app_tree(false)));
        source.refining_child = true;
        state.zone_source = Some(Box::new(source));
        let arrived = lit_at + Duration::from_millis(10);
        state.take_zones_at(arrived);
        state.on_move(ON_BUTTON, false);
        assert_eq!(
            state.session.as_ref().unwrap().selection.zone(),
            Some(window())
        );
        let due = state.zones_light_due().unwrap();
        assert!(due > arrived && due < lit_at + LATE_PARTS);
        if let Some(tree) = reply {
            state.zone_source = Some(Box::new(app_zones(app_tree(false), Some(tree))));
            state.take_zones_at(arrived + Duration::from_millis(12));
        }
        state.on_loupe_timer(due);
        assert_eq!(
            state.session.as_ref().unwrap().selection.zone(),
            Some(picked)
        );
        assert_eq!(state.zones_light_due(), None);
    }
}

#[test]
fn the_wheel_takes_the_late_pane_before_its_timer_or_the_next_delivery() {
    let (overlay, lit_at) = window_lit_while_gathering();
    let mut state = overlay.state.borrow_mut();
    let mut source = app_zones(ZoneTree::new(window(), []), Some(app_tree(false)));
    source.refining_child = true;
    state.zone_source = Some(Box::new(source));
    state.take_zones_at(lit_at + Duration::from_millis(10));
    assert!(state.zone_wheel(-120));
    assert_eq!(state.zones_light_due(), None);
    state.zone_source = Some(Box::new(app_zones(app_tree(false), Some(app_tree(true)))));
    state.take_zones_at(lit_at + Duration::from_millis(20));
    state.on_move(ON_BUTTON, false);
    assert_eq!(
        state.session.as_ref().unwrap().selection.zone(),
        Some(pane())
    );
    assert!(state.zone_wheel(-120));
    assert_eq!(
        state.session.as_ref().unwrap().selection.zone(),
        Some(button())
    );
}

/// Parts that come late light the part under a resting pointer once; not after 250 ms, and
/// not after a wheel step.
#[test]
fn late_parts_light_the_part_under_a_resting_pointer_once() {
    let (overlay, lit_at) = window_lit_while_gathering();
    overlay
        .state
        .borrow_mut()
        .take_zones_at(lit_at + Duration::from_millis(120));
    assert_eq!(lit(&overlay), Some(button()), "window to part, once");
    // Once: the wheel to the pane, and parts coming again change nothing.
    assert!(overlay.state.borrow_mut().zone_wheel(120));
    assert_eq!(lit(&overlay), Some(pane()));
    overlay.state.borrow_mut().zone_source =
        Some(Box::new(app_zones(app_tree(false), Some(app_tree(true)))));
    overlay
        .state
        .borrow_mut()
        .take_zones_at(lit_at + Duration::from_millis(150));
    assert_eq!(
        lit(&overlay),
        Some(pane()),
        "parts coming again change nothing"
    );

    drop(overlay);
    let (overlay, lit_at) = window_lit_while_gathering();
    overlay
        .state
        .borrow_mut()
        .take_zones_at(lit_at + LATE_PARTS + Duration::from_millis(1));
    assert_eq!(lit(&overlay), Some(window()), "after 250 ms: nothing moves");

    drop(overlay);
    let (overlay, lit_at) = window_lit_while_gathering();
    assert!(overlay.state.borrow_mut().zone_wheel(120));
    assert_eq!(lit(&overlay), Some(window()), "the largest already");
    overlay
        .state
        .borrow_mut()
        .take_zones_at(lit_at + Duration::from_millis(120));
    assert_eq!(lit(&overlay), Some(window()), "the wheel picked it");
}

#[test]
fn an_unfocused_overlay_takes_the_wheel_until_it_has_the_focus_or_closes() {
    let wants = |o: &Overlay| o.state.borrow().wants_wheel_sink();
    let (mut overlay, _) = game_overlay(false, ZonesLight::Always);
    assert!(wants(&overlay), "open without the focus over the game");
    overlay.promote_to_focused_for_tests();
    assert!(!wants(&overlay), "the focus brings the wheel by itself");
    let (overlay, _) = game_overlay(false, ZonesLight::Always);
    overlay.state.borrow_mut().close();
    assert!(!wants(&overlay), "closed");
    assert!(
        !wants(&overlay_with_zones(false, RectangleZones::Parts)),
        "focused"
    );
}

#[test]
fn the_wheel_taken_from_the_game_steps_the_zones_as_the_overlay_s_own() {
    let (overlay, _) = game_overlay(false, ZonesLight::Always);
    let hwnd = overlay.state.borrow().windows[0].hwnd;
    let fed = |msg: u32, delta: i16| {
        overlay.state.borrow_mut().handle_message(
            hwnd,
            msg,
            WPARAM((usize::from(delta as u16)) << 16),
            LPARAM(0),
        )
    };
    overlay.state.borrow_mut().on_move(ON_BUTTON, false);
    assert_eq!(fed(WM_OVERLAY_WHEEL, 120), Some(LRESULT(0)));
    assert_eq!(lit(&overlay), Some(pane()), "one level larger");
    assert_eq!(fed(WM_OVERLAY_WHEEL, -120), Some(LRESULT(0)));
    assert_eq!(lit(&overlay), Some(button()));
    // Swallowed for the overlay even where it means nothing: over the game, sideways.
    assert_eq!(fed(WM_OVERLAY_HWHEEL, 120), Some(LRESULT(0)));
    assert_eq!(lit(&overlay), Some(button()));
    overlay.state.borrow_mut().on_move(ON_GAME, false);
    assert_eq!(fed(WM_OVERLAY_WHEEL, 120), Some(LRESULT(0)));
    assert_eq!(lit(&overlay), None);
}

/// Space with nothing lit is a zone's intent, as the wheel's first notch: it lights the
/// zone under the resting pointer, even before the first move of the capture. Space over a
/// lit zone then mutes them. (A new capture lit nothing before a move, so Space there
/// muted zones that only looked off, and a second press was needed.)
#[test]
fn space_with_nothing_lit_lights_the_zone_under_the_pointer_then_mutes() {
    let overlay = settled_overlay_at(false, || Some(ON_BUTTON));
    assert_eq!(lit(&overlay), None, "nothing lit before a move");
    overlay.state.borrow_mut().on_key(VK_SPACE.0, NO_MODS);
    assert_eq!(lit(&overlay), Some(button()), "one press lights");
    overlay.state.borrow_mut().on_key(VK_SPACE.0, NO_MODS);
    assert_eq!(lit(&overlay), None, "the next press mutes");
    overlay.state.borrow_mut().on_key(VK_SPACE.0, NO_MODS);
    assert_eq!(lit(&overlay), Some(button()), "and the next brings it back");
}

fn hint_expiry(overlay: &Overlay) -> Instant {
    overlay
        .state
        .borrow()
        .session
        .as_ref()
        .and_then(|s| s.hint.as_ref().map(|(_, until)| *until))
        .unwrap()
}

#[test]
fn wheel_past_chain_end_and_early_lens_clock_do_not_trigger_redundant_paints() {
    let overlay = overlay_with_zones(false, RectangleZones::Parts);
    overlay.state.borrow_mut().on_move(ON_BUTTON, false);
    assert_eq!(lit(&overlay), Some(button()));

    // Step to pane, then window (top of the chain).
    assert!(overlay.state.borrow_mut().zone_wheel(120));
    assert_eq!(lit(&overlay), Some(pane()));
    assert!(overlay.state.borrow_mut().zone_wheel(120));
    assert_eq!(lit(&overlay), Some(window()));
    let at_top = paints(&overlay);
    let hint_paints_at_top = overlay.state.borrow().windows[0].hint.paints();
    let expiry_before = hint_expiry(&overlay);

    // Scrolling further up at the top of the chain keeps the same breadcrumb and extends
    // its timer without repainting either marks or the hint layer.
    assert!(overlay.state.borrow_mut().zone_wheel(120));
    assert_eq!(lit(&overlay), Some(window()));
    assert_eq!(
        paints(&overlay),
        at_top,
        "no marks repaint past top of chain"
    );
    assert_eq!(
        overlay.state.borrow().windows[0].hint.paints(),
        hint_paints_at_top,
        "no hint repaint past top of chain"
    );
    let expiry_after = hint_expiry(&overlay);
    assert!(expiry_after >= expiry_before);

    // Both notches count when the wheel reverses at the top.
    assert!(overlay.state.borrow_mut().zone_wheel(-240));
    assert_eq!(lit(&overlay), Some(button()));

    // An early lens clock firing during pointer travel (nothing settled) skips redraw.
    let settled = settled_overlay(false);
    let t0 = Instant::now();
    let _ = glide(&settled, t0, 0, at(160, 230), 4, 10);
    let before_clock = paints(&settled);
    settled
        .state
        .borrow_mut()
        .on_lens_clock(t0 + FIRST_TUNE.rest);
    assert_eq!(lit(&settled), None);
    assert_eq!(
        paints(&settled),
        before_clock,
        "early lens clock with no state change must not repaint"
    );
}

/// With Rectangle zones off nothing can show the line: the entrance's warm-up makes none.
#[test]
fn zone_line_is_not_prewarmed_with_rectangle_zones_off() {
    let (overlay, layout) = hidden_overlay(rect(0, 0, 1280, 720), true);
    let mut overlay = zones_shown(
        overlay,
        layout,
        false,
        RectangleZones::Off,
        false,
        ZonesLight::Always,
    );
    let unveiled = run_until(&mut overlay, Duration::from_secs(1), |o| {
        o.state.borrow().windows[0].stack.marks_set() == MarksSet::Held(1.0)
    });
    assert!(unveiled, "the marks came");
    assert!(!overlay.state.borrow().windows[0].line.prepared());
}

#[test]
fn zone_line_is_prewarmed_in_prepare_bars_kept_across_hide_and_released_on_trim_idle() {
    let mut overlay = zones_animated();
    {
        let s = overlay.state.borrow();
        let w = &s.windows[0];
        assert!(
            w.line.prepared(),
            "prepare_bars must pre-paint the zone line template before the first light"
        );
        assert_eq!(w.line.placed(), None, "pre-warmed line must stay hidden");
        assert_eq!(w.stack.highlight_set(), MarksSet::Held(0.0));
    }

    // Light a zone, then close and hide the overlay: the template stays warm across captures.
    overlay.state.borrow_mut().on_move(ON_BUTTON, false);
    turn(&mut overlay);
    assert_eq!(lit(&overlay), Some(button()));
    overlay.state.borrow_mut().cancel_by(Cancel::CloseButton);
    overlay.end_exit();
    {
        let s = overlay.state.borrow();
        let w = &s.windows[0];
        assert_eq!(w.line.shown(), None);
        assert_eq!(w.line.placed(), None);
        assert_eq!(w.stack.highlight_set(), MarksSet::Held(0.0));
        assert!(
            w.line.prepared(),
            "small zone line template stays warm across captures until trim_idle"
        );
    }

    // Idle trim releases the virtual surface memory.
    overlay.trim_idle();
    assert!(
        !overlay.state.borrow().windows[0].line.prepared(),
        "trim_idle must release the zone line template"
    );
}

#[test]
fn breadcrumb_wheel_steps_and_fades_never_paint_marks_layer() {
    let mut overlay = button_lit();
    let marks_before = paints(&overlay);
    let hint_before = overlay.state.borrow().windows[0].hint.paints();

    // Step up twice: each wheel step paints only the small DirectComposition hint surface,
    // never the 4K marks swap chain, and starts the native DComp fade-in.
    assert!(overlay.state.borrow_mut().zone_wheel(120));
    assert_eq!(lit(&overlay), Some(pane()));
    assert_eq!(
        paints(&overlay),
        marks_before,
        "wheel step 1 must not paint the marks swap chain"
    );
    {
        let s = overlay.state.borrow();
        let w = &s.windows[0];
        assert!(w.hint.shown());
        assert_eq!(w.hint.paints(), hint_before + 1);
        assert!(matches!(
            w.stack.hint_set(),
            MarksSet::Fading { to, .. } if (to - 1.0).abs() < 1e-6
        ));
    }

    assert!(overlay.state.borrow_mut().zone_wheel(120));
    assert_eq!(lit(&overlay), Some(window()));
    assert_eq!(
        paints(&overlay),
        marks_before,
        "wheel step 2 must not paint the marks swap chain"
    );
    assert_eq!(
        overlay.state.borrow().windows[0].hint.paints(),
        hint_before + 2
    );

    // Let the zone flight settle, then expire the breadcrumb: DComp fades it out with zero
    // marks paints, zero hint surface repaints, and no UI-thread animation frames needed.
    settles_on(&mut overlay, "at window", Some(window()));
    let marks_settled = paints(&overlay);
    let hint_settled = overlay.state.borrow().windows[0].hint.paints();
    let expiry = hint_expiry(&overlay);
    overlay.state.borrow_mut().expire_hint(expiry);
    assert_eq!(
        paints(&overlay),
        marks_settled,
        "breadcrumb fade-out must not paint marks"
    );
    {
        let s = overlay.state.borrow();
        let w = &s.windows[0];
        assert_eq!(
            w.hint.paints(),
            hint_settled,
            "breadcrumb fade-out must reuse the already-painted hint surface"
        );
        assert!(matches!(
            w.stack.hint_set(),
            MarksSet::Fading { to, .. } if to == 0.0
        ));
        assert!(
            !s.animating(),
            "DComp hint fade-out must not keep the 240 Hz UI frame loop awake"
        );
    }
}

fn bar_scale(overlay: &Overlay) -> u32 {
    overlay
        .state
        .borrow()
        .session
        .as_ref()
        .unwrap()
        .bar
        .scale_percent
}

/// The active hint's virtual-desktop panel rectangle, if any.
fn hint_rect(overlay: &Overlay) -> Option<Rect> {
    overlay
        .state
        .borrow()
        .session
        .as_ref()
        .and_then(|s| s.hint.as_ref().map(|(t, _)| t.rect))
}

#[test]
fn breadcrumb_glides_with_zone_line_and_lands_at_size_label_position_without_repainting() {
    let mut overlay = button_lit();
    let scale = bar_scale(&overlay);
    let marks_before = paints(&overlay);
    let hint_before = overlay.state.borrow().windows[0].hint.paints();

    assert!(overlay.state.borrow_mut().zone_wheel(120));
    assert_eq!(lit(&overlay), Some(pane()));
    assert_eq!(
        overlay.state.borrow().windows[0].hint.paints(),
        hint_before + 1,
        "wheel step paints the new breadcrumb text once"
    );

    // Step through the spring flight: on every frame the breadcrumb stays anchored to the
    // zone line's current top-left corner, with zero marks paints and zero breadcrumb repaints.
    let mut seen_rects = Vec::new();
    let mut saw_in_flight = false;
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let marks_now = paints(&overlay);
        let (line_rect, tip_rect, layer_panel, hint_paints_now, running) = {
            let s = overlay.state.borrow();
            let w = &s.windows[0];
            let line_rect = w.line.shown().map(|v| v.rect).unwrap();
            let tip_rect = s.session.as_ref().unwrap().hint.as_ref().unwrap().0.rect;
            (
                line_rect,
                tip_rect,
                w.hint.panel(),
                w.hint.paints(),
                s.animating(),
            )
        };
        assert_eq!(
            layer_panel,
            Some(tip_rect),
            "DirectComposition hint visual must be placed at the breadcrumb rect on every frame"
        );
        let label = snip_render::size_label_at("100 x 100", line_rect, 0, scale);
        assert_eq!(
            tip_rect.left, label.left as i32,
            "breadcrumb left must follow zone line left ({line_rect:?})"
        );
        assert_eq!(
            tip_rect.bottom, label.bottom as i32,
            "breadcrumb bottom must follow size-label gap above zone line ({line_rect:?})"
        );
        assert_eq!(marks_now, marks_before, "glide must not paint marks");
        assert_eq!(
            hint_paints_now,
            hint_before + 1,
            "glide must move the hint visual without repainting its surface"
        );
        if line_rect != pane() {
            saw_in_flight = true;
        }
        if seen_rects.last() != Some(&tip_rect) {
            seen_rects.push(tip_rect);
        }
        if !running && line_rect == pane() {
            break;
        }
        assert!(Instant::now() < deadline, "zone flight did not settle");
        std::thread::sleep(Duration::from_millis(4));
        overlay.state.borrow_mut().on_frame(None);
    }
    assert!(
        saw_in_flight && seen_rects.len() >= 2,
        "expected intermediate glide frames, saw {seen_rects:?}"
    );
    let landed = hint_rect(&overlay).unwrap();
    let pane_label = snip_render::size_label_at("350 x 350", pane(), 0, scale);
    assert_eq!(landed.left, pane_label.left as i32);
    assert_eq!(landed.bottom, pane_label.bottom as i32);

    // Step up again to `window`: one new breadcrumb paint, then zero repaints through landing.
    assert!(overlay.state.borrow_mut().zone_wheel(120));
    assert_eq!(lit(&overlay), Some(window()));
    settles_on(&mut overlay, "at window", Some(window()));
    assert_eq!(
        paints(&overlay),
        marks_before,
        "step 2 must not paint marks"
    );
    assert_eq!(
        overlay.state.borrow().windows[0].hint.paints(),
        hint_before + 2,
        "step 2 must paint the breadcrumb once and never during its glide"
    );
    let at_window = hint_rect(&overlay).unwrap();
    let window_label = snip_render::size_label_at("800 x 500", window(), 0, scale);
    assert_eq!(at_window.left, window_label.left as i32);
    assert_eq!(at_window.bottom, window_label.bottom as i32);
}

#[test]
fn breadcrumb_flips_inside_at_top_edge_clamps_right_edge_and_stays_inside_full_monitor() {
    let screen = rect(0, 0, 1280, 720);
    let full = screen;
    let top_panel = rect(300, 10, 1280, 420);
    let right_part = rect(1200, 200, 1280, 360);
    let tree = ZoneTree::new(
        full,
        [
            Zone {
                rect: top_panel,
                kind: ZoneKind::Part,
                depth: 1,
                raw_depth: 0,
                control: 50_033,
            },
            Zone {
                rect: right_part,
                kind: ZoneKind::Part,
                depth: 2,
                raw_depth: 0,
                control: 50_006,
            },
        ],
    );
    let source = FakeZones {
        windows: vec![
            WindowInfo {
                title: "EdgeApp".into(),
                ..zone_window(2, full)
            },
            WindowInfo {
                title: "Program Manager".into(),
                ..zone_window(DESKTOP, full)
            },
        ],
        trees: HashMap::from([(2, tree)]),
        desktop: vec![DESKTOP],
        ..Default::default()
    };
    let (overlay, layout) = hidden_overlay(screen, false);
    let overlay = show_parts(overlay, layout, ZonesLight::Always, source);
    let scale = bar_scale(&overlay);

    // Hover right_part, wheel up -> top_panel (no room above -> flips inside), wheel up -> full
    // monitor (sits inside top-left corner), wheel down x2 -> right_part (clamped to right edge).
    overlay.state.borrow_mut().on_move(at(1240, 260), false);
    assert_eq!(lit(&overlay), Some(right_part));

    assert!(overlay.state.borrow_mut().zone_wheel(120));
    assert_eq!(lit(&overlay), Some(top_panel));
    let at_top = hint_rect(&overlay).unwrap();
    let top_label = snip_render::size_label_at("980 x 410", top_panel, screen.top, scale);
    assert_eq!(
        at_top.left, top_label.left as i32,
        "top-edge breadcrumb aligns with zone left"
    );
    assert_eq!(
        at_top.top, top_label.top as i32,
        "top-edge breadcrumb flips inside at the exact size-label gap"
    );
    assert!(at_top.top > top_panel.top && at_top.top >= screen.top);

    assert!(overlay.state.borrow_mut().zone_wheel(120));
    assert_eq!(lit(&overlay), Some(full));
    let at_full = hint_rect(&overlay).unwrap();
    let full_label = snip_render::size_label_at("1280 x 720", full, screen.top, scale);
    assert_eq!(at_full.left, full_label.left as i32);
    assert_eq!(at_full.top, full_label.top as i32);
    assert!(at_full.left >= screen.left && at_full.right <= screen.right);
    assert!(at_full.top >= screen.top && at_full.bottom <= screen.bottom);

    assert!(overlay.state.borrow_mut().zone_wheel(-240));
    assert_eq!(lit(&overlay), Some(right_part));
    let at_right = hint_rect(&overlay).unwrap();
    let right_label = snip_render::size_label_at("80 x 160", right_part, screen.top, scale);
    assert_eq!(
        at_right.right, screen.right,
        "right-edge breadcrumb clamps horizontally to the monitor's right edge"
    );
    assert_eq!(
        at_right.bottom, right_label.bottom as i32,
        "right-edge breadcrumb still sits above the corner at the size-label gap"
    );
}

#[test]
fn breadcrumb_jumps_with_zone_line_when_animations_off_while_other_hints_stay_beside_pointer() {
    let mut overlay = overlay_with_zones(false, RectangleZones::Parts);
    overlay.set_zones_hint_shown(0);
    let scale = bar_scale(&overlay);
    overlay.state.borrow_mut().on_move(ON_BUTTON, false);

    // Non-crumb hint ("Scroll to pick a larger or smaller part") stays beside the pointer.
    let rest = u64::try_from(ZONES_HINT_REST.as_millis()).unwrap();
    overlay
        .state
        .borrow_mut()
        .on_loupe_timer(Instant::now() + Duration::from_millis(rest + 100));
    let scroll_hint = hint_rect(&overlay).unwrap();
    assert!(
        scroll_hint.left >= ON_BUTTON.x && scroll_hint.top > ON_BUTTON.y,
        "scroll hint must stay beside pointer {ON_BUTTON:?}, got {scroll_hint:?}"
    );

    // Wheel step with animations off: breadcrumb jumps immediately to `pane`'s top-left corner.
    assert!(overlay.state.borrow_mut().zone_wheel(120));
    assert_eq!(lit(&overlay), Some(pane()));
    let at_pane = hint_rect(&overlay).unwrap();
    let pane_label = snip_render::size_label_at("350 x 350", pane(), 0, scale);
    assert_eq!(at_pane.left, pane_label.left as i32);
    assert_eq!(at_pane.bottom, pane_label.bottom as i32);

    assert!(overlay.state.borrow_mut().zone_wheel(120));
    assert_eq!(lit(&overlay), Some(window()));
    let at_window = hint_rect(&overlay).unwrap();
    let window_label = snip_render::size_label_at("800 x 500", window(), 0, scale);
    assert_eq!(at_window.left, window_label.left as i32);
    assert_eq!(at_window.bottom, window_label.bottom as i32);
}

#[test]
fn hover_to_another_zone_fades_the_breadcrumb_where_it_was() {
    let overlay = button_lit();
    assert!(overlay.state.borrow_mut().zone_wheel(120));
    assert_eq!(lit(&overlay), Some(pane()));
    let shown = hint_rect(&overlay).expect("the wheel step shows its breadcrumb");

    // Off the pane, onto the window around it: another zone lights by hover.
    overlay.state.borrow_mut().on_move(at(700, 400), false);
    assert_eq!(lit(&overlay), Some(window()));
    let s = overlay.state.borrow();
    let s = s.session.as_ref().unwrap();
    assert!(
        s.hint.is_none(),
        "the breadcrumb named the pane, not the window"
    );
    let leaving = s.hint_leaving.as_ref().expect("it fades out");
    assert!(leaving.crumb.is_some());
    assert_eq!(leaving.rect, shown, "it fades where it was");
}
