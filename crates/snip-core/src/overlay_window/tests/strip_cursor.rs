//! The strip's placement and the pointer's shape.

use super::*;

/// A drag that changes the selection hides the strip, which stays hidden for the rest of
/// the drag; a press that changes nothing leaves it alone; the release, or a change made
/// without a drag, places it for the new bounds; dragged back to where it was, it shows
/// again as it was.
#[test]
fn the_strip_hides_during_a_drag_and_is_placed_on_release() {
    let moved = rect(150, 120, 550, 420);
    let resized = rect(100, 100, 800, 700);
    // (hidden, bounds, dragging)
    let cases = [
        ((false, Some(moved), true), StripStep::Hide),
        ((true, Some(moved), true), StripStep::Keep),
        ((true, Some(AT), true), StripStep::Keep),
        ((false, Some(AT), true), StripStep::Keep),
        ((false, Some(AT), false), StripStep::Keep),
        ((false, None, false), StripStep::Keep),
        ((true, Some(resized), false), StripStep::Place(resized)),
        ((false, Some(resized), false), StripStep::Place(resized)),
        ((true, Some(AT), false), StripStep::Show),
    ];
    for ((hidden, bounds, dragging), want) in cases {
        assert_eq!(
            strip_step(&strip(AT, hidden), bounds, dragging),
            want,
            "{:?}",
            (hidden, bounds, dragging)
        );
    }
}

#[test]
fn a_hidden_strip_is_neither_painted_nor_hit() {
    let mut m = Markup::new(rect(0, 0, 1920, 1080), default_style());
    let hidden = strip(AT, true);
    let r = hidden.bar.rect;
    let on = Point {
        x: (r.left + r.right) / 2,
        y: (r.top + r.bottom) / 2,
    };
    m.toolbar = Some(hidden);
    assert!(m.shown_toolbar().is_none());
    assert!(m.shown_toolbar_mut().is_none());
    assert!(!m.over_controls(on));
    m.toolbar = Some(strip(AT, false));
    assert!(m.shown_toolbar().is_some());
    assert!(m.shown_toolbar_mut().is_some());
    assert!(m.over_controls(on));
}

#[test]
fn pointer_is_the_arrow_except_on_the_selection() {
    assert_eq!(pointer_shape(false, None, false), Shape::Arrow);
    assert_eq!(pointer_shape(true, None, false), Shape::Arrow);
    // Where a press starts a selection: Windows' cross, but never on the controls.
    assert_eq!(pointer_shape(false, None, true), Shape::Cross);
    assert_eq!(pointer_shape(true, None, true), Shape::Arrow);
    // The controls win over a selection handle under them.
    for h in [Handle::N, Handle::SE, Handle::Body] {
        assert_eq!(pointer_shape(true, Some(h), true), Shape::Arrow, "{h:?}");
    }
    let cases = [
        (Handle::N, Shape::SizeNs),
        (Handle::S, Shape::SizeNs),
        (Handle::E, Shape::SizeWe),
        (Handle::W, Shape::SizeWe),
        (Handle::NE, Shape::SizeNesw),
        (Handle::SW, Shape::SizeNesw),
        (Handle::NW, Shape::SizeNwse),
        (Handle::SE, Shape::SizeNwse),
        (Handle::Body, Shape::SizeAll),
    ];
    for (h, shape) in cases {
        assert_eq!(pointer_shape(false, Some(h), true), shape, "{h:?}");
    }
}

#[test]
fn the_first_show_loads_only_the_cursor_shape_it_uses() {
    let shapes = [
        (Shape::Cross, IDC_CROSS),
        (Shape::Arrow, IDC_ARROW),
        (Shape::SizeAll, IDC_SIZEALL),
        (Shape::SizeWe, IDC_SIZEWE),
        (Shape::SizeNs, IDC_SIZENS),
        (Shape::SizeNesw, IDC_SIZENESW),
        (Shape::SizeNwse, IDC_SIZENWSE),
        (Shape::IBeam, IDC_IBEAM),
    ];
    let cache = Default::default();
    let mut loads = 0;
    for (i, (shape, expected)) in shapes.into_iter().enumerate() {
        // Use the resource numbers as fake handles, including one failed load.
        let value = if shape == Shape::IBeam {
            0
        } else {
            expected.0 as isize
        };
        for _ in 0..8 {
            let handle = cursor_handle(shape, &cache, |id| {
                loads += 1;
                if id == IDC_IBEAM { 0 } else { id.0 as isize }
            });
            assert_eq!(handle, value);
            assert_eq!(loads, i + 1);
        }
    }
}

#[test]
fn every_shape_is_a_system_cursor() {
    let shapes = [
        Shape::Arrow,
        Shape::Cross,
        Shape::SizeNs,
        Shape::SizeWe,
        Shape::SizeNesw,
        Shape::SizeNwse,
        Shape::SizeAll,
    ];
    let handles: Vec<isize> = shapes
        .iter()
        .map(|s| system_cursor(*s).unwrap().0 as isize)
        .collect();
    for (i, h) in handles.iter().enumerate() {
        assert_ne!(*h, 0, "{:?}", shapes[i]);
        // Shared cursors: the same handle each time, so the log can compare them.
        assert_eq!(system_cursor(shapes[i]).unwrap().0 as isize, *h);
        assert!(!handles[..i].contains(h), "{:?}", shapes[i]);
    }
}
