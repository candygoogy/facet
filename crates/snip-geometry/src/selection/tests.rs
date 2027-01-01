use super::*;
use crate::fixtures::{point as p, rect as r};
use crate::{Monitor, MonitorId};

const HANDLE: i32 = 8;

fn monitor(id: u32, bounds: Rect) -> Monitor {
    Monitor {
        id: MonitorId(id),
        bounds,
        scale_percent: 100,
        hdr: false,
    }
}

fn one_monitor() -> Layout {
    Layout::new(vec![monitor(1, r(0, 0, 3840, 2160))]).unwrap()
}

fn two_monitors() -> Layout {
    Layout::new(vec![
        monitor(1, r(0, 0, 3840, 2160)),
        monitor(2, r(3840, 0, 5760, 1080)),
    ])
    .unwrap()
}

fn windows() -> Vec<WindowInfo> {
    vec![
        WindowInfo {
            id: 1,
            bounds: r(0, 0, 500, 500),
            title: "A".into(),
        },
        WindowInfo {
            id: 2,
            bounds: r(0, 0, 3840, 2160),
            title: "B".into(),
        },
    ]
}

fn rect_mode() -> Selection {
    Selection::new(Mode::Rectangle, one_monitor(), vec![], HANDLE)
}

fn freeform_mode() -> Selection {
    Selection::new(Mode::Freeform, one_monitor(), vec![], HANDLE)
}

fn dragging(mut s: Selection, from: Point, to: Point) -> Selection {
    s.on_pointer(Pointer::Down(from));
    s.on_pointer(Pointer::Move(to));
    s
}

fn selected_rect(s: &Selection) -> Option<Rect> {
    match s.region() {
        Some(Region::Rect(r)) => Some(*r),
        _ => None,
    }
}

/// Rectangle mode with 100,100..401,301 selected.
fn with_selection() -> Selection {
    let mut s = dragging(rect_mode(), p(100, 100), p(400, 300));
    s.on_pointer(Pointer::Up(p(400, 300)));
    assert_eq!(selected_rect(&s), Some(r(100, 100, 401, 301)));
    s
}

#[test]
fn a_press_restarts_only_outside_the_selection_and_its_handles() {
    let s = with_selection();
    assert!(s.press_restarts(p(700, 500)));
    // Inside, and on a handle just outside the edge: no.
    assert!(!s.press_restarts(p(200, 200)));
    assert!(!s.press_restarts(p(100 - HANDLE, 200)));
    // Nothing selected yet: a press makes the first selection, it does not restart.
    assert!(!rect_mode().press_restarts(p(700, 500)));
}

#[test]
fn drag_selects_rectangle() {
    let mut s = rect_mode();
    assert_eq!(s.on_pointer(Pointer::Down(p(100, 100))), Outcome::Redraw);
    assert_eq!(s.on_pointer(Pointer::Move(p(400, 300))), Outcome::Redraw);
    assert_eq!(s.dragging_rect(), Some(r(100, 100, 401, 301)));
    assert_eq!(
        s.on_pointer(Pointer::Up(p(400, 300))),
        Outcome::Selected(Region::Rect(r(100, 100, 401, 301)))
    );
    assert_eq!(selected_rect(&s), Some(r(100, 100, 401, 301)));
    assert_eq!(s.dragging_rect(), None);
    // Enter confirms only a keyboard selection. The completed drag stays as it is.
    assert_eq!(s.on_key(SelKey::Confirm), Outcome::None);
    assert_eq!(selected_rect(&s), Some(r(100, 100, 401, 301)));
}

#[test]
fn a_click_a_tiny_drag_or_a_thin_drag_selects_nothing() {
    // A click, under the minimum both ways, under it one way.
    for up in [p(100, 100), p(101, 101), p(102, 102), p(400, 101)] {
        let mut s = rect_mode();
        s.on_pointer(Pointer::Down(p(100, 100)));
        assert!(s.follows_pointer());
        let revision = s.revision();
        assert_eq!(s.on_pointer(Pointer::Up(up)), Outcome::None, "{up:?}");
        assert_ne!(s.revision(), revision, "{up:?}");
        assert!(s.region().is_none());
        assert!(!s.follows_pointer());
        // The overlay stays usable: a real drag still works afterwards.
        s.on_pointer(Pointer::Down(p(10, 10)));
        assert!(matches!(
            s.on_pointer(Pointer::Up(p(20, 20))),
            Outcome::Selected(_)
        ));
    }
}

/// A flyout's clear margin narrowed away after the selection opened: the pointer in the
/// margin finds the window under it; over the flyout's panel, the panel's bounds.
#[test]
fn windows_narrowed_later_are_hovered_by_what_they_show() {
    let wins = vec![
        WindowInfo {
            id: 7,
            bounds: r(100, 100, 600, 600),
            title: "Flyout".into(),
        },
        WindowInfo {
            id: 2,
            bounds: r(0, 0, 3840, 2160),
            title: "B".into(),
        },
    ];
    let mut s = Selection::new(Mode::Window, one_monitor(), wins, HANDLE);
    s.on_pointer(Pointer::Move(p(150, 150)));
    assert_eq!(s.hover_window().map(|w| w.id), Some(7));
    let revision = s.revision();
    assert!(s.narrow_windows(&[(7, r(200, 200, 500, 500))]));
    assert!(s.revision() > revision);
    assert_eq!(s.hover_window().map(|w| w.id), Some(2), "in the margin");
    s.on_pointer(Pointer::Move(p(300, 300)));
    assert_eq!(
        s.hover_window().map(|w| w.bounds),
        Some(r(200, 200, 500, 500))
    );
    assert!(
        !s.narrow_windows(&[(7, r(200, 200, 500, 500))]),
        "nothing new"
    );
}

#[test]
fn window_partly_off_screen_is_cut_to_the_desktop() {
    let wins = vec![WindowInfo {
        id: 9,
        bounds: r(-100, -50, 300, 200),
        title: "C".into(),
    }];
    let mut s = Selection::new(Mode::Window, one_monitor(), wins, HANDLE);
    s.on_pointer(Pointer::Down(p(10, 10)));
    assert_eq!(
        s.on_pointer(Pointer::Up(p(10, 10))),
        Outcome::Selected(Region::Rect(r(0, 0, 300, 200)))
    );
}

#[test]
fn full_screen_selects_when_the_pointer_becomes_known() {
    for (mode, at, expected) in [
        (Mode::Rectangle, p(4000, 10), r(3840, 0, 5760, 1080)),
        (Mode::FullScreen, p(10, 10), r(0, 0, 3840, 2160)),
    ] {
        let mut s = Selection::new(mode, two_monitors(), vec![], HANDLE);
        assert!(s.region().is_none(), "{mode:?}");
        let moved = s.on_pointer(Pointer::Move(at));
        let out = if mode == Mode::FullScreen {
            moved
        } else {
            s.set_mode(Mode::FullScreen)
        };
        assert_eq!(out, Outcome::Selected(Region::Rect(expected)), "{mode:?}");
    }
}

#[test]
fn escape_cancels() {
    let phases: [fn() -> Selection; 4] = [
        rect_mode,
        || dragging(rect_mode(), p(100, 100), p(200, 200)),
        with_selection,
        || dragging(with_selection(), p(200, 200), p(210, 200)),
    ];
    for phase in phases {
        let mut s = phase();
        assert_eq!(s.on_key(SelKey::Escape), Outcome::Cancelled);
    }
}

#[test]
fn keyboard_selection_starts_centred_then_moves_resizes_and_confirms() {
    // Rectangle mode only, and only with nothing selected or dragged.
    let mut window = Selection::new(Mode::Window, two_monitors(), windows(), HANDLE);
    assert_eq!(window.start_keyboard(), Outcome::None);
    let mut s = Selection::new(Mode::Rectangle, two_monitors(), vec![], HANDLE);
    s.on_pointer(Pointer::Move(p(4000, 100)));
    let before = s.revision();
    // Enter: half the pointer's monitor (1920 x 1080), centred on it.
    assert_eq!(s.start_keyboard(), Outcome::Redraw);
    assert!(s.revision() > before);
    assert_eq!(s.keyboard_rect(), Some(r(4320, 270, 5280, 810)));
    assert_eq!(s.dragging_rect(), s.keyboard_rect());
    assert!(s.region().is_none() && !s.follows_pointer());
    // Arrows move it; Shift+arrows move its bottom-right corner.
    assert_eq!(s.keyboard_step(-1, 0, false), Outcome::Redraw);
    assert_eq!(s.keyboard_step(0, 10, true), Outcome::Redraw);
    assert_eq!(s.keyboard_rect(), Some(r(4319, 270, 5279, 820)));
    // Moving stops at the desktop's edge, the size kept; resizing at the minimum size.
    s.keyboard_step(10_000, 0, false);
    assert_eq!(s.keyboard_rect(), Some(r(4800, 270, 5760, 820)));
    assert_eq!(s.keyboard_step(10, 0, false), Outcome::None);
    s.keyboard_step(-10_000, -10_000, true);
    assert_eq!(s.keyboard_rect(), Some(r(4800, 270, 4804, 274)));
    // The mouse moving changes nothing; Esc leaves keyboard selection, the overlay stays.
    assert_eq!(s.on_pointer(Pointer::Move(p(10, 10))), Outcome::None);
    assert_eq!(s.on_key(SelKey::Escape), Outcome::Redraw);
    assert_eq!(s.keyboard_rect(), None);
    assert_eq!(s.dragging_rect(), None);
    // Enter again starts over; a second Enter selects the rectangle.
    s.start_keyboard();
    assert_eq!(s.keyboard_rect(), Some(r(960, 540, 2880, 1620)));
    assert_eq!(s.start_keyboard(), Outcome::None);
    assert_eq!(
        s.on_key(SelKey::Confirm),
        Outcome::Selected(Region::Rect(r(960, 540, 2880, 1620)))
    );
    assert_eq!(s.keyboard_rect(), None);
    assert_eq!(s.start_keyboard(), Outcome::None);
    // Selected, it stands: the arrows move and resize it the same way, and it stays
    // selected.
    assert_eq!(s.arrow_rect(), Some(r(960, 540, 2880, 1620)));
    assert_eq!(s.keyboard_step(1, 0, false), Outcome::Redraw);
    assert_eq!(s.keyboard_step(0, -10, true), Outcome::Redraw);
    assert_eq!(s.region(), Some(&Region::Rect(r(961, 540, 2881, 1610))));
    assert_eq!(s.keyboard_rect(), None);
    // Not while a handle is dragged, nor in another mode than Rectangle.
    s.on_pointer(Pointer::Down(p(2881, 1000)));
    assert_eq!(s.arrow_rect(), None);
    assert_eq!(s.keyboard_step(1, 0, false), Outcome::None);
    let mut window = Selection::new(Mode::Window, two_monitors(), windows(), HANDLE);
    window.on_pointer(Pointer::Down(p(50, 50)));
    window.on_pointer(Pointer::Up(p(50, 50)));
    assert!(window.region().is_some());
    assert_eq!(window.keyboard_step(1, 0, false), Outcome::None);
    // A press during keyboard selection starts a drag from scratch, as with none.
    let mut s = rect_mode();
    s.start_keyboard();
    assert_eq!(s.on_pointer(Pointer::Down(p(10, 10))), Outcome::Redraw);
    assert_eq!(s.keyboard_rect(), None);
    assert_eq!(s.dragging_rect(), Some(r(10, 10, 11, 11)));
}

#[test]
fn handles_are_found_on_edges_and_corners() {
    let s = with_selection();
    assert_eq!(s.handle_at(p(401, 200)), Some(Handle::E));
    assert_eq!(s.handle_at(p(100, 200)), Some(Handle::W));
    assert_eq!(s.handle_at(p(250, 98)), Some(Handle::N));
    assert_eq!(s.handle_at(p(250, 305)), Some(Handle::S));
    assert_eq!(s.handle_at(p(97, 97)), Some(Handle::NW));
    assert_eq!(s.handle_at(p(404, 304)), Some(Handle::SE));
    assert_eq!(s.handle_at(p(250, 200)), Some(Handle::Body));
    assert_eq!(s.handle_at(p(600, 600)), None);
    assert_eq!(rect_mode().handle_at(p(100, 100)), None);
}

#[test]
fn a_drag_counts_once_past_the_minimum_size() {
    // A click, or a drag below the minimum, does not count (the capture bar stays).
    let mut s = rect_mode();
    assert!(!s.drag_counts());
    s.on_pointer(Pointer::Down(p(100, 100)));
    assert!(!s.drag_counts());
    s.on_pointer(Pointer::Move(p(100 + MIN_DRAG_PX - 1, 140)));
    assert!(!s.drag_counts());
    s.on_pointer(Pointer::Move(p(100 + MIN_DRAG_PX, 100 + MIN_DRAG_PX)));
    assert!(s.drag_counts());
    // Released: selected, no drag.
    s.on_pointer(Pointer::Up(p(300, 300)));
    assert!(!s.drag_counts());
    // A resize counts once the handle moved the minimum.
    s.on_pointer(Pointer::Down(p(300, 200)));
    assert!(!s.drag_counts());
    s.on_pointer(Pointer::Move(p(301, 200)));
    assert!(!s.drag_counts());
    s.on_pointer(Pointer::Move(p(300 + MIN_DRAG_PX, 200)));
    assert!(s.drag_counts());
    s.on_pointer(Pointer::Up(p(300 + MIN_DRAG_PX, 200)));
    // A press outside counts only once it starts the new selection.
    s.on_pointer(Pointer::Down(p(1000, 1000)));
    assert!(!s.drag_counts());
    s.on_pointer(Pointer::Move(p(1001, 1001)));
    assert!(!s.drag_counts());
    s.on_pointer(Pointer::Move(p(1100, 1100)));
    assert!(s.drag_counts());
    // Freeform: once the shape's bounds pass the minimum both ways.
    let mut f = freeform_mode();
    f.on_pointer(Pointer::Down(p(100, 100)));
    f.on_pointer(Pointer::Move(p(101, 101)));
    assert!(!f.drag_counts());
    f.on_pointer(Pointer::Move(p(140, 101)));
    assert!(!f.drag_counts());
    f.on_pointer(Pointer::Move(p(140, 140)));
    assert!(f.drag_counts());
}

#[test]
fn resize_stops_at_a_minimum_size() {
    let mut s = with_selection();
    s.on_pointer(Pointer::Down(p(401, 200)));
    s.on_pointer(Pointer::Move(p(0, 200)));
    let rect = selected_rect(&s).unwrap();
    assert_eq!(rect.left, 100);
    assert!(rect.width() > MIN_DRAG_PX as u32);
}

#[test]
fn body_drag_moves_and_clamps() {
    let mut s = with_selection();
    s.on_pointer(Pointer::Down(p(250, 200)));
    s.on_pointer(Pointer::Move(p(-250, 200)));
    s.on_pointer(Pointer::Up(p(-250, 200)));
    let rect = selected_rect(&s).unwrap();
    assert_eq!(rect.left, 0);
    assert_eq!((rect.width(), rect.height()), (301, 201));
    assert_eq!((rect.top, rect.bottom), (100, 301));
}

#[test]
fn set_mode_drops_the_selection() {
    let mut s = with_selection();
    assert_eq!(s.set_mode(Mode::Window), Outcome::Redraw);
    assert!(s.region().is_none());
    assert_eq!(s.mode(), Mode::Window);
}

#[test]
fn freeform_drag_yields_path_region() {
    let mut s = freeform_mode();
    assert_eq!(s.on_pointer(Pointer::Down(p(100, 100))), Outcome::Redraw);
    // Around a 200 x 200 square, 5 moves per side.
    let corners = [
        p(100, 100),
        p(300, 100),
        p(300, 300),
        p(100, 300),
        p(100, 100),
    ];
    for side in corners.windows(2) {
        for step in 1..=5 {
            let x = side[0].x + (side[1].x - side[0].x) * step / 5;
            let y = side[0].y + (side[1].y - side[0].y) * step / 5;
            assert_eq!(s.on_pointer(Pointer::Move(p(x, y))), Outcome::Redraw);
        }
    }
    assert!(s.drawing_points().is_some_and(|pts| pts.len() > 3));
    let path = match s.on_pointer(Pointer::Up(p(100, 100))) {
        Outcome::Selected(Region::Path(path)) => path,
        other => panic!("expected a path, got {other:?}"),
    };
    assert_eq!(path.bounds(), r(100, 100, 301, 301));
    assert!(path.contains(p(200, 200)));
    assert!(matches!(s.region(), Some(Region::Path(_))));
    assert!(s.drawing_points().is_none());
    // A path has no handles.
    assert_eq!(s.handle_at(p(200, 200)), None);
}

#[test]
fn freeform_click_selects_nothing() {
    let mut s = freeform_mode();
    s.on_pointer(Pointer::Down(p(100, 100)));
    assert_eq!(s.on_pointer(Pointer::Up(p(100, 100))), Outcome::None);
    assert!(s.region().is_none());
    assert!(s.drawing_points().is_none());
}

#[test]
fn a_move_that_changes_nothing_asks_for_no_redraw() {
    let mut s = rect_mode();
    s.on_pointer(Pointer::Down(p(100, 100)));
    assert_eq!(s.on_pointer(Pointer::Move(p(200, 200))), Outcome::Redraw);
    let revision = s.revision();
    assert_eq!(s.on_pointer(Pointer::Move(p(200, 200))), Outcome::None);
    // Past the desktop's edge the point is clamped: still where it was.
    s.on_pointer(Pointer::Move(p(5000, 200)));
    let revision_at_edge = s.revision();
    assert_ne!(revision_at_edge, revision);
    assert_eq!(s.on_pointer(Pointer::Move(p(6000, 200))), Outcome::None);
    assert_eq!(s.revision(), revision_at_edge);
    assert!(matches!(
        s.on_pointer(Pointer::Up(p(300, 300))),
        Outcome::Selected(_)
    ));
    assert_ne!(s.revision(), revision_at_edge);

    // Resizing against the smallest size: the region stays, so no redraw, but the
    // release still counts.
    s.on_pointer(Pointer::Down(p(300, 300)));
    assert_eq!(s.on_pointer(Pointer::Move(p(50, 50))), Outcome::Redraw);
    let revision = s.revision();
    assert_eq!(s.on_pointer(Pointer::Move(p(40, 40))), Outcome::None);
    assert_eq!(s.revision(), revision);
    assert_eq!(s.on_pointer(Pointer::Up(p(40, 40))), Outcome::Redraw);
}

/// Freeform mode with a 200 x 200 square at 100,100 selected.
fn with_freeform_selection() -> Selection {
    let mut s = freeform_mode();
    s.on_pointer(Pointer::Down(p(100, 100)));
    for q in [p(300, 100), p(300, 300), p(100, 300)] {
        s.on_pointer(Pointer::Move(q));
    }
    assert!(matches!(
        s.on_pointer(Pointer::Up(p(100, 300))),
        Outcome::Selected(Region::Path(_))
    ));
    s
}

#[test]
fn only_a_real_drag_replaces_or_clears_the_selection() {
    let old = r(100, 100, 401, 301);
    let new = r(1000, 800, 1201, 901);
    let down = p(1000, 800);
    let end = p(1200, 900);
    for (row, moves, up, expected) in [
        ("click", vec![], down, Some(old)),
        (
            "thin",
            vec![p(1002, 802), p(1300, 801)],
            p(1300, 801),
            Some(old),
        ),
        ("quick", vec![], end, Some(new)),
        ("shrunk", vec![end], p(1001, 801), None),
    ] {
        let mut s = with_selection();
        let revision = s.revision();
        assert_eq!(s.on_pointer(Pointer::Down(down)), Outcome::None, "{row}");
        for m in moves {
            let out = s.on_pointer(Pointer::Move(m));
            if expected == Some(old) {
                assert_eq!(out, Outcome::None, "{row} {m:?}");
            }
        }
        let out = s.on_pointer(Pointer::Up(up));
        assert_eq!(selected_rect(&s), expected, "{row}");
        if expected == Some(new) {
            assert_eq!(out, Outcome::Selected(Region::Rect(new)), "{row}");
            s.on_pointer(Pointer::Down(p(700, 500)));
            assert_eq!(
                s.on_pointer(Pointer::Up(p(702, 600))),
                Outcome::None,
                "{row}"
            );
            assert_eq!(selected_rect(&s), Some(new), "{row}");
        } else {
            assert_eq!(out, Outcome::None, "{row}");
            assert!(!s.follows_pointer(), "{row}");
        }
        if expected == Some(old) {
            assert_eq!(s.revision(), revision, "{row}");
            s.on_pointer(Pointer::Down(p(401, 200)));
            s.on_pointer(Pointer::Up(p(451, 200)));
            assert_eq!(selected_rect(&s), Some(r(100, 100, 451, 301)), "{row}");
        } else if expected.is_none() {
            assert!(s.region().is_none(), "{row}");
        }
    }
}

#[test]
fn a_drag_outside_the_selection_replaces_it() {
    let mut s = with_selection();
    let revision = s.revision();
    // The press changes nothing yet: the old selection stays on the screen.
    assert_eq!(s.on_pointer(Pointer::Down(p(1000, 800))), Outcome::None);
    assert!(s.follows_pointer());
    assert_eq!(selected_rect(&s), Some(r(100, 100, 401, 301)));
    assert_eq!(s.dragging_rect(), None);
    assert_eq!(s.revision(), revision);
    // Not far enough on one axis: still the old one.
    assert_eq!(s.on_pointer(Pointer::Move(p(1100, 802))), Outcome::None);
    assert_eq!(selected_rect(&s), Some(r(100, 100, 401, 301)));
    // Far enough: the old one goes, only the new one shows.
    assert_eq!(s.on_pointer(Pointer::Move(p(1200, 900))), Outcome::Redraw);
    assert_ne!(s.revision(), revision);
    assert!(s.region().is_none());
    assert_eq!(s.dragging_rect(), Some(r(1000, 800, 1201, 901)));
    assert!(s.follows_pointer());
    assert_eq!(
        s.on_pointer(Pointer::Up(p(1200, 900))),
        Outcome::Selected(Region::Rect(r(1000, 800, 1201, 901)))
    );
    assert_eq!(selected_rect(&s), Some(r(1000, 800, 1201, 901)));
    assert!(!s.follows_pointer());
}

#[test]
fn window_mode_ignores_a_press_outside_the_pick() {
    let mut s = Selection::new(Mode::Window, one_monitor(), windows(), HANDLE);
    s.on_pointer(Pointer::Down(p(10, 10)));
    assert_eq!(
        s.on_pointer(Pointer::Up(p(10, 10))),
        Outcome::Selected(Region::Rect(r(0, 0, 500, 500)))
    );
    assert_eq!(selected_rect(&s), Some(r(0, 0, 500, 500)));
    s.on_pointer(Pointer::Down(p(1000, 1000)));
    assert!(!s.follows_pointer());
    s.on_pointer(Pointer::Move(p(1500, 1500)));
    s.on_pointer(Pointer::Up(p(1500, 1500)));
    assert_eq!(selected_rect(&s), Some(r(0, 0, 500, 500)));
}

#[test]
fn a_freeform_drag_outside_the_shape_draws_a_new_one() {
    let mut s = with_freeform_selection();
    let old = s.region().cloned();
    let revision = s.revision();
    assert_eq!(s.on_pointer(Pointer::Down(p(1000, 1000))), Outcome::None);
    assert!(s.follows_pointer());
    assert_eq!(s.on_pointer(Pointer::Move(p(1100, 1001))), Outcome::None);
    assert_eq!(s.region(), old.as_ref());
    assert_eq!(s.freeform_bounds(), Some(r(100, 100, 301, 301)));
    assert_eq!(s.revision(), revision);
    // A third point that spans both axes: the new shape counts and replaces the old.
    assert_eq!(s.on_pointer(Pointer::Move(p(1100, 1100))), Outcome::Redraw);
    assert!(s.region().is_none());
    assert_eq!(s.drawing_points().map(<[Point]>::len), Some(3));
    assert_eq!(s.freeform_bounds(), Some(r(1000, 1000, 1101, 1101)));
    s.on_pointer(Pointer::Move(p(1000, 1100)));
    let Outcome::Selected(Region::Path(path)) = s.on_pointer(Pointer::Up(p(1000, 1100))) else {
        panic!("expected a new shape");
    };
    assert_eq!(path.bounds(), r(1000, 1000, 1101, 1101));
}

#[test]
fn a_freeform_click_outside_or_a_drag_inside_the_shape_keeps_it() {
    let mut s = with_freeform_selection();
    let old = s.region().cloned();
    let revision = s.revision();
    for at in [p(1000, 1000), p(200, 200)] {
        s.on_pointer(Pointer::Down(at));
        s.on_pointer(Pointer::Move(p(at.x + 1, at.y + 1)));
        assert_eq!(
            s.on_pointer(Pointer::Up(p(at.x + 1, at.y + 1))),
            Outcome::None
        );
    }
    // Inside the shape a drag does not start a new one either.
    s.on_pointer(Pointer::Down(p(200, 200)));
    assert!(!s.follows_pointer());
    s.on_pointer(Pointer::Move(p(250, 260)));
    s.on_pointer(Pointer::Up(p(250, 260)));
    assert_eq!(s.region(), old.as_ref());
    assert_eq!(s.revision(), revision);
}

#[test]
fn right_click_clears_the_selection_and_any_drag() {
    let phases: [fn() -> Selection; 7] = [
        // Selected.
        with_selection,
        // Dragging a first rectangle.
        || dragging(rect_mode(), p(100, 100), p(200, 200)),
        // Resizing.
        || dragging(with_selection(), p(401, 200), p(450, 200)),
        // Pressed outside the selection, not far enough yet.
        || {
            let mut s = with_selection();
            s.on_pointer(Pointer::Down(p(1000, 800)));
            s
        },
        // Dragging a new rectangle in place of the selection.
        || dragging(with_selection(), p(1000, 800), p(1200, 900)),
        // Drawing a freeform shape.
        || dragging(freeform_mode(), p(100, 100), p(200, 150)),
        // A freeform shape selected.
        with_freeform_selection,
    ];
    for (i, phase) in phases.into_iter().enumerate() {
        let mut s = phase();
        let mode = s.mode();
        let revision = s.revision();
        assert_eq!(s.clear(), Outcome::Redraw, "phase {i}");
        assert_ne!(s.revision(), revision, "phase {i}");
        assert!(s.region().is_none(), "phase {i}");
        assert_eq!(s.dragging_rect(), None, "phase {i}");
        assert!(s.drawing_points().is_none(), "phase {i}");
        assert_eq!(s.freeform_bounds(), None, "phase {i}");
        assert!(!s.follows_pointer(), "phase {i}");
        assert_eq!(s.mode(), mode, "phase {i}");
        // The rest of the drag does nothing; a new one selects as after opening.
        s.on_pointer(Pointer::Move(p(2000, 1500)));
        assert_eq!(
            s.on_pointer(Pointer::Up(p(2000, 1500))),
            Outcome::None,
            "phase {i}"
        );
        assert!(s.region().is_none(), "phase {i}");
        s.on_pointer(Pointer::Down(p(10, 10)));
        for q in [p(60, 10), p(10, 60)] {
            s.on_pointer(Pointer::Move(q));
        }
        assert!(
            matches!(s.on_pointer(Pointer::Up(p(60, 60))), Outcome::Selected(_)),
            "phase {i}"
        );
    }
}

#[test]
fn right_click_with_nothing_to_clear_does_nothing() {
    let mut idle = rect_mode();
    idle.on_pointer(Pointer::Move(p(100, 100)));
    let revision = idle.revision();
    assert_eq!(idle.clear(), Outcome::None);
    assert_eq!(idle.revision(), revision);
    // After a click that selected nothing.
    idle.on_pointer(Pointer::Down(p(100, 100)));
    idle.on_pointer(Pointer::Up(p(100, 100)));
    let revision = idle.revision();
    assert_eq!(idle.clear(), Outcome::None);
    assert_eq!(idle.revision(), revision);
    // Window and Full screen modes keep what they picked.
    let mut window = Selection::new(Mode::Window, one_monitor(), windows(), HANDLE);
    window.on_pointer(Pointer::Down(p(10, 10)));
    window.on_pointer(Pointer::Up(p(10, 10)));
    assert_eq!(window.clear(), Outcome::None);
    assert_eq!(selected_rect(&window), Some(r(0, 0, 500, 500)));
    let mut full = Selection::new(Mode::FullScreen, one_monitor(), vec![], HANDLE);
    full.on_pointer(Pointer::Move(p(10, 10)));
    assert_eq!(full.clear(), Outcome::None);
    assert_eq!(selected_rect(&full), Some(r(0, 0, 3840, 2160)));
}
