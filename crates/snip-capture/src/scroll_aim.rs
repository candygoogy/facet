//! Where a wheel turn for a picked area is aimed. A turn goes to what lies under its place,
//! and another pane of the same window can lie there: beside an area that is cut off, over
//! it, or inside it. So a place counts only when it lies in what shows of the area, in no
//! other listed box ([`places`]), and when the live page says that the area is what lies
//! there ([`aim`]).
//!
//! The page is asked through its own window handle (`accHitTest`), not through the screen
//! (`ElementFromPoint`): Facet's windows over it make no difference, and nothing but the
//! picked window is ever asked.

use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

use snip_geometry::{Point, Rect, dip_to_px};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{
    COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize, IDispatch,
};
use windows::Win32::System::Variant::{VARIANT, VT_DISPATCH, VT_I4};
use windows::Win32::UI::Accessibility::{AccessibleObjectFromWindow, IAccessible};
use windows::Win32::UI::WindowsAndMessaging::OBJID_CLIENT;
use windows::core::Interface;

use crate::scroll_areas::{visible, window_in, worth_scrolling};
use crate::scroll_report::{Found, ScrollOwner};

/// How far from the area's side edges a place is taken: the middle of a scroll bar, where
/// there is one. Boxes in a page seldom reach that far.
const EDGE_DIP: f32 = 8.0;
/// A browser answers the first question from its list of bounds, which knows nothing of what
/// lies on top, and asks the page meanwhile. An answer counts once it is this old and has
/// been given twice in a row.
const SURE_AFTER: Duration = Duration::from_millis(120);
const ASK_GAP: Duration = Duration::from_millis(30);
/// The longest one place may take, and the longest all may: no answer is no place.
const PLACE_DEADLINE: Duration = Duration::from_millis(400);
const DEADLINE: Duration = Duration::from_millis(1500);
/// The most elements looked at from a place up to the window.
const MAX_UP: usize = 256;

/// Why there is no place to aim at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoAim {
    /// Other boxes lie over or in the area wherever it shows.
    Taken,
    /// Another box lies over a part of what would be captured.
    Covered,
    /// The page says that something else lies at every place.
    Elsewhere,
    /// The page gave no answer in time.
    Silent,
}

/// What the page says of one place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Holds {
    /// The picked area is the innermost box there.
    Picked,
    /// A box that lies in the picked area is.
    Within,
    /// Something else is.
    Other,
    /// The window answers no such question.
    Unknown,
}

/// The first place, best first, where the live page holds the picked area `owner` inside
/// `within` (what is captured of it), leaving out `but` (a place that has moved nothing).
///
/// Asks on a thread of its own: these calls have no time limit, and one that never returns
/// must not hold the run.
pub fn aim(
    owner: &ScrollOwner,
    within: Rect,
    but: Option<Point>,
    scale_percent: u32,
) -> Result<Point, NoAim> {
    let mut at = places(&owner.boxes, owner.at, within, scale_percent);
    at.retain(|p| Some(*p) != but);
    let (window, boxes, picked) = (owner.window, owner.boxes.clone(), owner.at);
    let over = overlaps(&boxes, picked, within);
    if at.is_empty() {
        let taken = over.is_empty();
        return Err(if taken { NoAim::Taken } else { NoAim::Covered });
    }
    let (tx, rx) = channel();
    std::thread::Builder::new()
        .name("snip-scroll-aim".into())
        .spawn(move || {
            // SAFETY: COM for this new thread, left again below when it was entered.
            let entered = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
            let ask = |point| settled(window, point, &boxes, picked);
            let _ = tx.send(first_of(&at, &over, ask));
            if entered {
                // SAFETY: pairs with the successful CoInitializeEx above; `settled` dropped
                // every COM object it made.
                unsafe { CoUninitialize() };
            }
        })
        .map_err(|_| NoAim::Silent)?;
    rx.recv_timeout(DEADLINE + PLACE_DEADLINE)
        .unwrap_or(Err(NoAim::Silent))
}

/// The first of the places `at` that `ask` says the picked area holds. `over`: the middles of
/// where other boxes overlap what is captured, and none of them may lie on top there. A window
/// that answers no questions is believed where nothing overlaps.
fn first_of(at: &[Point], over: &[Point], ask: impl Fn(Point) -> Holds) -> Result<Point, NoAim> {
    let began = Instant::now();
    if over
        .iter()
        .any(|p| !matches!(ask(*p), Holds::Picked | Holds::Within))
    {
        return Err(NoAim::Covered);
    }
    for point in at {
        if matches!(ask(*point), Holds::Picked | Holds::Unknown) {
            return Ok(*point);
        }
        if began.elapsed() >= DEADLINE {
            break;
        }
    }
    Err(NoAim::Elsewhere)
}

/// What lies at `point` once the page has had time to say so.
fn settled(window: isize, point: Point, boxes: &[Found], picked: usize) -> Holds {
    let began = Instant::now();
    let mut last = None;
    loop {
        let now = holder(window, point, boxes, picked);
        if now == Holds::Unknown {
            return now;
        }
        if last == Some(now) && began.elapsed() >= SURE_AFTER {
            return now;
        }
        if began.elapsed() >= PLACE_DEADLINE {
            return Holds::Other;
        }
        last = Some(now);
        std::thread::sleep(ASK_GAP);
    }
}

/// What the page says now lies at `point`: the first listed box from the innermost element
/// there upwards. Boxes are told by their bounds, which both reports give alike; two boxes
/// with the same bounds cannot be told apart, and then only the inner one of a pair that lies
/// in each other counts, which is where a turn goes.
fn holder(window: isize, point: Point, boxes: &[Found], picked: usize) -> Holds {
    let hwnd = window_in(HWND(window as *mut _), point);
    let mut object = std::ptr::null_mut();
    // SAFETY: a plain call with a live out pointer; the reference it gives is taken over.
    let mut at = unsafe {
        let got = AccessibleObjectFromWindow(
            hwnd,
            OBJID_CLIENT.0 as u32,
            &IAccessible::IID,
            &raw mut object,
        );
        if got.is_err() || object.is_null() {
            return Holds::Unknown;
        }
        IAccessible::from_raw(object)
    };
    // Some programs answer with a child at a time, a browser with the innermost at once.
    let mut any = false;
    for _ in 0..MAX_UP {
        // SAFETY: a COM call on the thread that made the object.
        let Ok(hit) = (unsafe { at.accHitTest(point.x, point.y) }) else {
            break;
        };
        // SAFETY: the type says which field of the union is set.
        let kind = unsafe { hit.Anonymous.Anonymous.vt };
        any |= kind == VT_DISPATCH || kind == VT_I4;
        // SAFETY: as above; the reference is counted for `inner`, and `hit` keeps its own.
        let inner: Option<IDispatch> = (kind == VT_DISPATCH)
            .then(|| unsafe { (*hit.Anonymous.Anonymous.Anonymous.pdispVal).clone() })
            .flatten();
        match inner.and_then(|d| d.cast::<IAccessible>().ok()) {
            Some(inner) if inner != at => at = inner,
            _ => break,
        }
    }
    if !any {
        return Holds::Unknown;
    }
    let me = VARIANT::from(0i32);
    for _ in 0..MAX_UP {
        let (mut x, mut y, mut w, mut h) = (0, 0, 0, 0);
        // SAFETY: a COM call with live out pointers on the thread that made the object.
        let placed = unsafe { at.accLocation(&mut x, &mut y, &mut w, &mut h, &me) };
        if placed.is_ok() {
            let rect = Rect {
                left: x,
                top: y,
                right: x + w,
                bottom: y + h,
            };
            if let Some(holds) = is_box(rect, boxes, picked) {
                return holds;
            }
        }
        // SAFETY: as above.
        let up = unsafe { at.accParent() };
        match up.and_then(|d| d.cast::<IAccessible>()) {
            Ok(up) => at = up,
            Err(_) => break,
        }
    }
    Holds::Other
}

/// Whether an element with the bounds `rect` is a listed box, and whether that is the picked
/// one. `None`: no box, look further up.
fn is_box(rect: Rect, boxes: &[Found], picked: usize) -> Option<Holds> {
    let same = |a: Rect| {
        a.left.abs_diff(rect.left) <= 1
            && a.top.abs_diff(rect.top) <= 1
            && a.right.abs_diff(rect.right) <= 1
            && a.bottom.abs_diff(rect.bottom) <= 1
    };
    let mut alike = (0..boxes.len()).filter(|&i| same(boxes[i].rect)).peekable();
    alike.peek()?;
    // The picked one, and any other with these bounds lies round it.
    let (mut found, mut clear, mut within) = (false, true, true);
    for i in alike {
        found |= i == picked;
        clear &= i == picked || inside(boxes, picked, i);
        within &= inside(boxes, i, picked);
    }
    Some(match (found && clear, within) {
        (true, _) => Holds::Picked,
        (_, true) => Holds::Within,
        _ => Holds::Other,
    })
}

/// Whether box `inner` lies in box `outer` in the tree.
pub(crate) fn inside(boxes: &[Found], inner: usize, outer: usize) -> bool {
    let mut up = boxes[inner].parent;
    while let Some(at) = up {
        if at == outer {
            return true;
        }
        up = boxes[at].parent;
    }
    false
}

/// The middles of where a box that neither lies in the picked one nor round it overlaps
/// `within`: one of the two hides the other there.
fn overlaps(boxes: &[Found], picked: usize, within: Rect) -> Vec<Point> {
    (0..boxes.len())
        .filter(|&i| i != picked && !inside(boxes, picked, i) && !inside(boxes, i, picked))
        .filter_map(|i| visible(boxes, i)?.intersect(&within))
        // Two panes side by side can share a rounded edge.
        .filter(|both| both.width() > 2 && both.height() > 2)
        .map(|both| Point {
            x: both.left + (both.width() / 2) as i32,
            y: both.top + (both.height() / 2) as i32,
        })
        .collect()
}

/// The places to try, best first: at the area's side edges at the height of the middle of
/// `within`, then its middle, then a grid over it. Only what shows of the area counts, and
/// only outside every other box that has something to scroll (those the area lies in aside).
fn places(boxes: &[Found], picked: usize, within: Rect, scale_percent: u32) -> Vec<Point> {
    let Some(shows) = visible(boxes, picked) else {
        return Vec::new();
    };
    // The full width of the area, where its scroll bar is, but the rows that are captured.
    let Some(rows) = shows.intersect(&Rect {
        left: shows.left,
        right: shows.right,
        ..within
    }) else {
        return Vec::new();
    };
    let others: Vec<Rect> = (0..boxes.len())
        .filter(|&i| i != picked && !inside(boxes, picked, i))
        .filter_map(|i| Some((boxes[i], visible(boxes, i)?)))
        .filter(|(one, shows)| {
            one.rect.width() > 8
                && (one.measured || worth_scrolling(shows.height(), one.view, scale_percent))
        })
        .map(|(_, shows)| shows)
        .collect();
    let edge = (dip_to_px(EDGE_DIP, scale_percent)).min((shows.width() / 2) as i32);
    let across = |share: i32| rows.left + rows.width() as i32 * share / 8;
    let down = |share: i32| rows.top + rows.height() as i32 * share / 8;
    let mut points = Vec::new();
    for y in [4, 2, 6, 1, 7] {
        for x in [
            rows.right - edge,
            rows.left + edge,
            across(4),
            across(2),
            across(6),
        ] {
            let point = Point { x, y: down(y) };
            if rows.contains(point) && !others.iter().any(|r| r.contains(point)) {
                points.push(point);
            }
        }
    }
    points
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(left: i32, top: i32, width: i32, height: i32) -> Rect {
        Rect {
            left,
            top,
            right: left + width,
            bottom: top + height,
        }
    }

    fn a_box(id: u64, at: Rect, parent: Option<usize>) -> Found {
        Found {
            measured: false,
            id,
            pid: 7,
            rect: at,
            shows: Some(at),
            percent: 0.0,
            view: 20.0,
            page: false,
            parent,
        }
    }

    /// An area of 800 px of which 380 show, with another pane beside it (the judge's `next`):
    /// its own right edge lies in that pane. Every place lies in what shows.
    #[test]
    fn a_cut_off_area_is_aimed_at_where_it_shows() {
        let boxes = [
            a_box(1, rect(0, 0, 380, 560), None),
            a_box(2, rect(0, 0, 800, 320), Some(0)),
            a_box(3, rect(420, 0, 450, 500), None),
        ];
        let at = places(&boxes, 1, rect(0, 0, 380, 320), 100);
        assert_eq!(at.first(), Some(&Point { x: 372, y: 160 }));
        assert!(at.iter().all(|p| p.x < 380 && p.y < 320), "{at:?}");
    }

    /// A list that floats at the right of the picked area (the judge's `point`), and one that
    /// lies over it: no place is in either, and an area that is covered whole has none.
    #[test]
    fn no_place_lies_in_another_box() {
        let area = rect(0, 0, 800, 560);
        let list = rect(440, 0, 360, 350);
        for parent in [Some(0), None] {
            let boxes = [a_box(1, area, None), a_box(2, list, parent)];
            let at = places(&boxes, 0, rect(0, 0, 800, 350), 100);
            assert_eq!(at.first(), Some(&Point { x: 8, y: 175 }));
            assert!(at.iter().all(|p| !list.contains(*p)), "{at:?}");
        }
        let boxes = [a_box(1, area, None), a_box(2, area, None)];
        assert_eq!(places(&boxes, 0, area, 100), []);
    }

    /// A pane that overlaps the picked one (the judge's `stack`): the page says which lies on
    /// top, and the covered one is not taken, although it shows elsewhere. A window that does
    /// not say is not believed either, but it is where nothing overlaps.
    #[test]
    fn a_pane_under_another_one_is_not_taken() {
        let whole = rect(30, 30, 800, 560);
        let small = rect(30, 30, 360, 350);
        let boxes = [a_box(1, whole, None), a_box(2, small, None)];
        let at = places(&boxes, 0, whole, 100);
        let over = overlaps(&boxes, 0, whole);
        assert_eq!(over, [Point { x: 210, y: 205 }]);
        let first = |ask: fn(bool) -> Holds| first_of(&at, &over, |p| ask(small.contains(p)));
        let under = first(|over| if over { Holds::Other } else { Holds::Picked });
        assert_eq!(under, Err(NoAim::Covered));
        assert_eq!(first(|_| Holds::Unknown), Err(NoAim::Covered));
        assert_eq!(first(|_| Holds::Picked), Ok(at[0]));
        assert_eq!(first_of(&at, &[], |_| Holds::Unknown), Ok(at[0]));
        assert_eq!(first_of(&at, &[], |_| Holds::Other), Err(NoAim::Elsewhere));
        // A list in the picked area is no cover.
        let nested = [boxes[0], a_box(2, small, Some(0))];
        assert!(overlaps(&nested, 0, whole).is_empty());
    }

    /// Boxes are told by their bounds. Of two with the same bounds the inner one is where a
    /// turn goes; two that do not lie in each other cannot be told apart.
    #[test]
    fn a_box_is_the_picked_one_only_when_nothing_else_could_be_meant() {
        let at = rect(0, 0, 800, 560);
        let nested = [a_box(1, at, None), a_box(2, at, Some(0))];
        assert_eq!(is_box(at, &nested, 1), Some(Holds::Picked));
        assert_eq!(is_box(at, &nested, 0), Some(Holds::Other));
        let list = [nested[0], a_box(2, rect(0, 0, 360, 350), Some(0))];
        assert_eq!(is_box(list[1].rect, &list, 0), Some(Holds::Within));
        let beside = [a_box(1, at, None), a_box(2, at, None)];
        assert_eq!(is_box(at, &beside, 1), Some(Holds::Other));
        assert_eq!(is_box(rect(0, 0, 800, 500), &beside, 1), None);
    }
}
