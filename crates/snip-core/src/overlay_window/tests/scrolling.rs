//! Scrolling: the mode menu's fourth row, the pick, and the result the overlay ends with.

use super::*;

/// With Scrolling on, the release of a drawn rectangle ends the overlay at once with the
/// rectangle to scroll, also with Quick markup on (which would otherwise show its toolbar),
/// and without a fade: the windows must be gone before the page's first frame is taken.
#[test]
fn a_part_picked_with_scrolling_on_ends_the_overlay_with_its_rectangle() {
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 800, 900), true);
    show_grey(&mut overlay, &layout, Mode::Rectangle, true);
    overlay
        .state
        .borrow_mut()
        .activate(ControlId::ModeScrolling);
    {
        let state = overlay.state.borrow();
        let s = state.session.as_ref().unwrap();
        assert!(s.bar.scrolling());
        assert_eq!(s.selection.mode(), Mode::Rectangle);
    }
    answer(&overlay, Ok(vec![area(1, rect(10, 80, 600, 850))]));
    overlay.state.borrow_mut().on_down(at(30, 100));
    overlay.state.borrow_mut().on_move(at(130, 140), true);
    overlay.state.borrow_mut().on_up(at(229, 189));
    assert!(!overlay.is_fading());
    let (result, _) = overlay.take_result().expect("a result");
    assert!(
        matches!(result, OverlayResult::Scroll(r) if r.zone.left==30 && r.zone.right==230 && r.zone.height()==240 && r.area.owner==1),
        "{result:?}"
    );
}

/// Picking Rectangle again ends Scrolling: the same drag is a plain capture.
#[test]
fn picking_another_mode_ends_scrolling() {
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 640, 360), false);
    show_grey(&mut overlay, &layout, Mode::Rectangle, false);
    overlay
        .state
        .borrow_mut()
        .activate(ControlId::ModeScrolling);
    overlay
        .state
        .borrow_mut()
        .activate(ControlId::ModeRectangle);
    assert!(
        !overlay
            .state
            .borrow()
            .session
            .as_ref()
            .unwrap()
            .bar
            .scrolling()
    );
    overlay.state.borrow_mut().on_down(at(30, 100));
    overlay.state.borrow_mut().on_move(at(130, 140), true);
    overlay.state.borrow_mut().on_up(at(229, 189));
    let (result, _) = overlay.take_result().expect("a result");
    assert!(
        matches!(result, OverlayResult::Copy(Region::Rect(r), None) if r == rect(30, 100, 230, 190)),
        "{result:?}"
    );
    // A plain capture's mode is what the next one starts with.
    assert_eq!(overlay.last_choices(), Some((Mode::Rectangle, false)));
}

/// A mode picked on the Screenshot side replaces the old one.
#[test]
fn picking_scrolling_remembers_it_across_captures() {
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 800, 700), false);
    show_grey(&mut overlay, &layout, Mode::Window, false);
    overlay
        .state
        .borrow_mut()
        .activate(ControlId::ModeScrolling);
    answer(&overlay, Ok(vec![area(1, rect(10, 80, 700, 600))]));
    overlay.state.borrow_mut().on_down(at(30, 100));
    overlay.state.borrow_mut().on_up(at(30, 100));
    let (result, _) = overlay.take_result().expect("a result");
    assert!(matches!(result, OverlayResult::Scroll(_)), "{result:?}");
    assert_eq!(overlay.last_choices(), Some((Mode::Rectangle, false)));
    assert_eq!(overlay.take_scroll_changes(), Some((true, None)));
    overlay.set_scrolling(true, 0);
    show_grey(&mut overlay, &layout, Mode::Rectangle, false);
    assert!(
        overlay
            .state
            .borrow()
            .session
            .as_ref()
            .unwrap()
            .bar
            .scrolling()
    );
}

use snip_capture::scroll_areas::{NoArea, ScrollArea};

fn area(owner: u64, mut rect: Rect) -> ScrollArea {
    // This fixture represents a listing at 100%, already without its scroll bar.
    rect.right -= 17;
    ScrollArea {
        window: 7,
        pid: 1,
        owner,
        rect,
        percent: 100.,
        view: 10.,
        depth: 0,
    }
}

fn answer(overlay: &Overlay, areas: Result<Vec<ScrollArea>, NoArea>) {
    let mut state = overlay.state.borrow_mut();
    let bounds = state.layout.virtual_bounds();
    state
        .session
        .as_mut()
        .unwrap()
        .scroll
        .as_mut()
        .unwrap()
        .answer(bounds, areas);
    state.poll_scroll(Instant::now());
}

#[test]
fn scrolling_empty_then_late_answer_lights_the_innermost_under_a_resting_pointer() {
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 1200, 1000), false);
    overlay.set_rectangle_zones(RectangleZones::Off);
    show_grey(&mut overlay, &layout, Mode::Rectangle, true);
    let at = at(300, 300);
    overlay
        .state
        .borrow_mut()
        .activate(ControlId::ModeScrolling);
    overlay.state.borrow_mut().on_move(at, false);
    answer(&overlay, Ok(vec![]));
    let lit = || {
        overlay
            .state
            .borrow()
            .session
            .as_ref()
            .unwrap()
            .selection
            .hover_rect()
    };
    assert_eq!(lit(), None);
    let outer = area(1, rect(100, 100, 1150, 990));
    let inner = ScrollArea {
        depth: 1,
        ..area(2, rect(200, 150, 900, 950))
    };
    answer(&overlay, Ok(vec![outer, inner]));
    assert_eq!(lit(), Some(rect(200, 150, 883, 950)));
    overlay.state.borrow_mut().on_down(at);
    overlay.state.borrow_mut().on_up(at);
    let (result, _) = overlay.take_result().unwrap();
    assert!(
        matches!(result,OverlayResult::Scroll(f) if f.area.owner==2 && f.zone==rect(200,150,883,950))
    );
}

#[test]
fn scrolling_early_click_waits_at_its_own_point_and_accepts_a_late_answer() {
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 1200, 1000), false);
    show_grey(&mut overlay, &layout, Mode::Rectangle, true);
    overlay
        .state
        .borrow_mut()
        .activate(ControlId::ModeScrolling);
    overlay.state.borrow_mut().on_down(at(250, 300));
    overlay.state.borrow_mut().on_up(at(250, 300));
    assert!(overlay.is_open());
    overlay.state.borrow_mut().on_move(at(900, 600), false);
    answer(
        &overlay,
        Ok(vec![
            area(1, rect(150, 100, 600, 960)),
            area(2, rect(700, 100, 1100, 960)),
        ]),
    );
    assert!(matches!(overlay.take_result(),Some((OverlayResult::Scroll(f),_)) if f.area.owner==1));
}

#[test]
fn scrolling_failure_expires_the_pick_but_not_the_hover() {
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 1200, 1000), false);
    show_grey(&mut overlay, &layout, Mode::Rectangle, false);
    overlay
        .state
        .borrow_mut()
        .activate(ControlId::ModeScrolling);
    answer(&overlay, Err(NoArea::TimedOut));
    overlay.state.borrow_mut().on_down(at(300, 300));
    overlay.state.borrow_mut().on_up(at(300, 300));
    overlay
        .state
        .borrow_mut()
        .poll_scroll(Instant::now() + Duration::from_secs(2));
    assert!(
        overlay
            .state
            .borrow()
            .session
            .as_ref()
            .unwrap()
            .hint
            .is_some()
    );
    answer(&overlay, Ok(vec![area(1, rect(100, 100, 900, 900))]));
    let state = overlay.state.borrow();
    assert_eq!(
        state.session.as_ref().unwrap().selection.hover_rect(),
        Some(rect(100, 100, 883, 900))
    );
}

#[test]
fn scrolling_hint_is_shown_three_times_from_memory_and_always_from_the_menu() {
    for count in 0..=3 {
        let (mut overlay, layout) = hidden_overlay(rect(0, 0, 900, 600), false);
        overlay.set_scrolling(true, count);
        show_grey(&mut overlay, &layout, Mode::Rectangle, false);
        let mut state = overlay.state.borrow_mut();
        assert_eq!(state.session.as_ref().unwrap().hint.is_some(), count < 3);
        assert_eq!(
            state.picker_state.scroll_hint_changed,
            (count < 3).then_some(count + 1)
        );
        state.activate(ControlId::ModeScrolling);
        assert!(state.session.as_ref().unwrap().hint.is_some());
    }
}

#[test]
fn scrolling_chosen_in_the_menu_explains_the_pick() {
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 800, 600), false);
    show_grey(&mut overlay, &layout, Mode::Rectangle, true);
    let mut state = overlay.state.borrow_mut();
    state.activate(ControlId::ModeScrolling);
    assert!(state.session.as_ref().unwrap().hint.is_some());
}

#[test]
fn scrolling_without_an_answer_does_not_capture_a_drawn_box() {
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 800, 600), false);
    show_grey(&mut overlay, &layout, Mode::Rectangle, false);
    let mut state = overlay.state.borrow_mut();
    state.activate(ControlId::ModeScrolling);
    state.on_down(at(30, 100));
    state.on_up(at(229, 189));
    let s = state.session.as_ref().expect("wait for the area");
    assert!(s.selection.region().is_none() && s.hint.is_some());
}

#[test]
fn scrolling_is_remembered_even_when_the_overlay_is_cancelled() {
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 800, 600), false);
    show_grey(&mut overlay, &layout, Mode::Window, true);
    let mut state = overlay.state.borrow_mut();
    state.activate(ControlId::ModeScrolling);
    state.cancel_by(Cancel::Selection);
    assert_eq!(state.last_choices, Some((Mode::Rectangle, true)));
}

#[test]
fn scrolling_is_suspended_on_record_and_returns_with_photo() {
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 800, 600), false);
    overlay.set_unified_overlay(false);
    overlay.set_video(true, false);
    show_grey(&mut overlay, &layout, Mode::Rectangle, false);
    let mut state = overlay.state.borrow_mut();
    state.activate(ControlId::ModeScrolling);
    state.activate(ControlId::Video);
    assert!(state.session.as_ref().unwrap().is_recording());
    assert!(!state.session.as_ref().unwrap().bar.scrolling());
    state.activate(ControlId::Photo);
    assert!(state.session.as_ref().unwrap().bar.scrolling());
}

#[test]
fn scrolling_click_keeps_the_lit_owner_even_if_a_fresh_list_arrives() {
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 1200, 1000), false);
    overlay.set_scrolling(true, 3);
    show_grey(&mut overlay, &layout, Mode::Rectangle, true);
    let point = at(150, 300);
    overlay.state.borrow_mut().on_move(point, false);
    answer(
        &overlay,
        Ok(vec![
            area(1, rect(100, 100, 1100, 950)),
            ScrollArea {
                depth: 1,
                ..area(2, rect(300, 180, 900, 920))
            },
        ]),
    );
    overlay.state.borrow_mut().on_down(point);
    answer(&overlay, Ok(vec![area(3, rect(110, 150, 500, 930))]));
    overlay.state.borrow_mut().on_up(point);
    assert!(matches!(overlay.take_result(),Some((OverlayResult::Scroll(f),_)) if f.area.owner==1));
}

#[test]
fn scrolling_enter_picks_the_lit_area_and_escape_discards_a_pending_click() {
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 1200, 1000), false);
    overlay.set_scrolling(true, 3);
    show_grey(&mut overlay, &layout, Mode::Rectangle, false);
    overlay.state.borrow_mut().on_move(at(350, 300), false);
    answer(&overlay, Ok(vec![area(1, rect(100, 100, 900, 900))]));
    overlay.state.borrow_mut().on_key(VK_RETURN.0, NO_MODS);
    assert!(matches!(overlay.take_result(),Some((OverlayResult::Scroll(f),_)) if f.area.owner==1));
    overlay.set_scrolling(true, 3);
    show_grey(&mut overlay, &layout, Mode::Rectangle, false);
    overlay.state.borrow_mut().on_down(at(350, 300));
    overlay.state.borrow_mut().on_up(at(350, 300));
    overlay.state.borrow_mut().on_key(VK_ESCAPE.0, NO_MODS);
    overlay.state.borrow_mut().poll_scroll(Instant::now());
    assert!(matches!(
        overlay.take_result(),
        Some((OverlayResult::Cancelled, _))
    ));
}

#[test]
fn scrolling_outside_a_known_area_shows_the_reason_without_closing() {
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 1200, 1000), false);
    overlay.set_scrolling(true, 3);
    show_grey(&mut overlay, &layout, Mode::Rectangle, false);
    answer(&overlay, Ok(vec![area(1, rect(100, 100, 700, 900))]));
    let mut state = overlay.state.borrow_mut();
    let point = at(900, 400);
    state.on_move(point, false);
    state.on_down(point);
    state.on_up(point);
    let s = state.session.as_ref().unwrap();
    assert!(s.selection.hover_rect().is_none());
    assert!(s.hint.as_ref().unwrap().0.text.contains("scroll this part"));
}

#[test]
fn scrolling_crossing_monitors_uses_the_scale_at_the_pick_and_one_owner() {
    let layout = Layout::new(vec![
        Monitor {
            id: MonitorId(1),
            bounds: rect(0, 0, 1200, 1000),
            scale_percent: 100,
            hdr: false,
        },
        Monitor {
            id: MonitorId(2),
            bounds: rect(-1200, 0, 0, 1100),
            scale_percent: 200,
            hdr: false,
        },
    ])
    .unwrap();
    let (mut overlay, layout) = hidden_overlay_on(layout, false);
    overlay.set_scrolling(true, 3);
    show_grey(&mut overlay, &layout, Mode::Rectangle, false);
    answer(&overlay, Ok(vec![area(1, rect(-1000, 100, 800, 990))]));
    let mut state = overlay.state.borrow_mut();
    let point = at(-250, 500);
    state.on_move(point, false);
    assert_eq!(
        state.session.as_ref().unwrap().selection.hover_rect(),
        Some(rect(-1000, 100, 0, 990))
    );
    state.on_move(at(250, 500), false);
    assert_eq!(
        state.session.as_ref().unwrap().selection.hover_rect(),
        Some(rect(0, 100, 783, 990))
    );
    state.on_down(point);
    state.on_up(point);
    drop(state);
    assert!(
        matches!(overlay.take_result(),Some((OverlayResult::Scroll(f),_)) if f.scale==200 && f.zone==rect(-1000,100,0,990))
    );
}

fn scrolling_overlay() -> Overlay {
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 1200, 1000), false);
    overlay.set_scrolling(true, 3);
    show_grey(&mut overlay, &layout, Mode::Rectangle, true);
    overlay
}

#[test]
fn pick_review_stale_refusal() {
    let mut o = scrolling_overlay();
    answer(&o, Ok(vec![area(1, rect(120, 130, 940, 920))]));
    click_at(&mut o, at(960, 500));
    let mut st = o.state.borrow_mut();
    st.on_move(at(920, 500), false);
    let s = st.session.as_ref().unwrap();
    assert!(s.selection.zone().is_some());
    assert!(
        s.hint.is_none(),
        "over lit area still says {:?}",
        s.hint.as_ref().map(|(h, _)| &h.text)
    );
}

#[test]
fn pick_review_late_result_after_timeout() {
    let mut o = scrolling_overlay();
    click_at(&mut o, at(400, 500));
    let mut st = o.state.borrow_mut();
    let bounds = st.layout.virtual_bounds();
    st.session
        .as_mut()
        .unwrap()
        .scroll
        .as_mut()
        .unwrap()
        .answer(bounds, Ok(vec![area(1, rect(120, 130, 940, 920))]));
    st.poll_scroll(Instant::now() + Duration::from_secs(3));
    assert!(st.session.is_some(), "3s-old click unexpectedly committed");
}

#[test]
fn pick_review_enter_escape_waiting() {
    let mut o = scrolling_overlay();
    click_at(&mut o, at(400, 500));
    o.state.borrow_mut().on_key(VK_RETURN.0, NO_MODS);
    assert!(
        o.state
            .borrow()
            .session
            .as_ref()
            .unwrap()
            .selection
            .keyboard_rect()
            .is_some()
    );
    o.state.borrow_mut().on_key(VK_ESCAPE.0, NO_MODS);
    answer(&o, Ok(vec![area(1, rect(120, 130, 940, 920))]));
    assert!(
        !matches!(o.take_result(), Some((OverlayResult::Scroll(_), _))),
        "old click opened frame after Escape"
    );
}

#[test]
fn pick_review_changed_owner_during_press() {
    let mut o = scrolling_overlay();
    answer(&o, Ok(vec![area(1, rect(120, 130, 940, 920))]));
    let p = at(500, 500);
    o.state.borrow_mut().on_move(p, false);
    o.state.borrow_mut().on_down(p);
    answer(&o, Ok(vec![area(2, rect(200, 150, 700, 780))]));
    o.state.borrow_mut().on_up(p);
    assert!(matches!(o.take_result(),Some((OverlayResult::Scroll(f),_)) if f.area.owner==1));
}

#[test]
fn pick_review_leaving_via_record() {
    let (mut o, l) = hidden_overlay(rect(0, 0, 1200, 1000), false);
    o.set_unified_overlay(false);
    o.set_video(true, false);
    show_grey(&mut o, &l, Mode::Rectangle, true);
    let mut st = o.state.borrow_mut();
    st.activate(ControlId::ModeScrolling);
    st.activate(ControlId::Video);
    assert!(st.session.as_ref().unwrap().is_recording());
    st.cancel_by(Cancel::Selection);
    drop(st);
    assert_eq!(o.take_scroll_changes(), Some((true, None)));
}

#[test]
fn pick_review_no_area_words() {
    let mut o = scrolling_overlay();
    answer(&o, Err(NoArea::NothingScrolls));
    click_at(&mut o, at(400, 500));
    let mut st = o.state.borrow_mut();
    st.poll_scroll(Instant::now() + Duration::from_secs(2));
    let s = st.session.as_ref().unwrap();
    let line = &s.hint.as_ref().unwrap().0.text;
    assert!(
        !line.contains("yet"),
        "definitive NothingScrolls said {line}"
    );
}

#[test]
fn pick_review_drag_enter_held() {
    let o = scrolling_overlay();
    answer(&o, Ok(vec![area(1, rect(120, 130, 940, 920))]));
    let mut st = o.state.borrow_mut();
    let p = at(500, 500);
    st.on_move(p, false);
    st.on_down(p);
    st.on_key(VK_RETURN.0, NO_MODS);
    assert!(
        st.session.is_some(),
        "frame opened while selection button still down"
    );
}

#[test]
fn pick_review_keyboard_menu_owns_overlay() {
    let mut o = scrolling_overlay();
    click_at(&mut o, at(400, 500));
    let alt = Mods {
        ctrl: false,
        shift: false,
        alt: true,
    };
    assert!(o.state.borrow_mut().on_key(u16::from(b'A'), alt));
    assert!(o.state.borrow().session.as_ref().unwrap().bar.menu_open());
    answer(&o, Ok(vec![area(1, rect(120, 130, 940, 920))]));
    assert!(o.is_open(), "late result dismissed the mode menu");
}

#[test]
fn pick_review_mixed_dpi_handoff() {
    use crate::scroll_pick::{Frame, WindowStamp};
    let monitor = Monitor {
        id: MonitorId(1),
        bounds: rect(0, 0, 1800, 1800),
        scale_percent: 200,
        hdr: false,
    };
    let outer = rect(-1900, 0, 1300, 1800);
    let r = rect(200, 100, 1200, 1680);
    let a = area(1, r);
    let f = Frame::new(
        a,
        WindowStamp {
            pid: 1,
            bounds: outer,
        },
        480,
        &monitor,
        None,
    )
    .unwrap();
    // The overlay hands Pick this physical rectangle, with no second
    // conversion at the destination monitor's higher scale.
    assert_eq!((f.zone, f.bounds), (a.rect, a.rect));
    assert_eq!(f.zone.right, r.right - 17);
    assert_eq!(
        crate::scroll_session::crop_for(r, f.zone, f.scale, || None),
        Some(f.zone)
    );
}

#[test]
fn pick_review_chosen_then_returned_hint_count() {
    let (mut o, l) = hidden_overlay(rect(0, 0, 1200, 1000), false);
    o.set_unified_overlay(false);
    o.set_video(true, false);
    show_grey(&mut o, &l, Mode::Rectangle, true);
    let mut st = o.state.borrow_mut();
    st.activate(ControlId::ModeScrolling);
    st.activate(ControlId::Video);
    st.activate(ControlId::Photo);
    assert_eq!(
        st.picker_state.scroll_hint_changed, None,
        "not opened from memory"
    );
}

#[test]
fn pick_review_wait_for_the_new_owner_to_paint() {
    let outer = rect(120, 130, 940, 920);
    for next in [rect(200, 150, 700, 780), outer] {
        let mut overlay = scrolling_overlay();
        let p = at(500, 500);
        overlay.state.borrow_mut().on_move(p, false);
        let first = area(1, outer);
        answer(&overlay, Ok(vec![first]));
        settle_frames(&mut overlay);
        {
            // Deliver the new listing between frames. The usual answer()
            // helper also redraws, which can submit it before the press.
            let mut state = overlay.state.borrow_mut();
            let bounds = state.layout.virtual_bounds();
            let s = state.session.as_mut().unwrap();
            assert_eq!(s.highlight_shown, Some(Some(first.rect)));
            s.scroll
                .as_mut()
                .unwrap()
                .answer(bounds, Ok(vec![area(2, next)]));
            let press = at(p.x + 1, p.y);
            state.on_down(press);
            state.on_up(press);
        }
        assert!(overlay.is_open(), "the new owner has not been painted yet");
        settle_frames(&mut overlay);
        {
            let state = overlay.state.borrow();
            let s = state.session.as_ref().unwrap();
            let expected = area(2, next).rect;
            assert_eq!(
                s.selection.hover_rect(),
                Some(expected),
                "new hover for {next:?}"
            );
            assert_eq!(
                s.highlight_shown,
                Some(Some(expected)),
                "submission for {next:?}"
            );
        }
        click_at(&mut overlay, p);
        let result = overlay.take_result();
        assert!(
            matches!(&result,Some((OverlayResult::Scroll(f),_)) if f.area.owner==2),
            "second press for {next:?} gave {:?}",
            result.as_ref().map(|(r, _)| r)
        );
    }
}

#[test]
fn pick_review_scrolling_ends_when_rectangle_chosen_before_record() {
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 1200, 1000), false);
    overlay.set_unified_overlay(false);
    overlay.set_video(true, false);
    overlay.set_scrolling(true, 3);
    show_grey(&mut overlay, &layout, Mode::Rectangle, true);
    let mut state = overlay.state.borrow_mut();
    state.activate(ControlId::ModeRectangle);
    state.activate(ControlId::Video);
    state.cancel_by(Cancel::Selection);
    drop(state);
    assert_eq!(overlay.take_scroll_changes(), Some((false, None)));
}
