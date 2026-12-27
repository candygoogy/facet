//! The parts of a window that a scrolling capture can take: its vertically scrolling areas,
//! listed by window handle. Nothing is looked up under a point (`ElementFromPoint`), so the
//! list is the same while Facet's overlay covers the window.
//!
//! One cross-process search in the raw view finds every box that reports a vertical scroll
//! range ([`crate::scroll_report`] has the reader). Two things about Chromium shape it
//! (Edge 159, r1222):
//!
//! - A scroll box without `tabindex` is no control element: the control view leaves out
//!   Discord's channel, member and server lists. But a search of the raw view alone never
//!   makes the browser build its page: it finds nothing, however often it is asked. Reading
//!   `IsControlElement` does. So the search asks for that too.
//! - Every clipped box reports a range, scroll box or not: a one-line name three pixels
//!   taller than its row, a hidden label of 2 x 2 px, a wrapper with `overflow: hidden`.
//!   Nothing UI Automation offers tells a clipped box from a scroll box, so only size and
//!   range decide ([`worth_scrolling`]). A clipped box as large as a real one passes, also one
//!   that lists fill; the session then finds that the wheel does not move it. What fills a box
//!   says nothing: a real part can be filled by a list as well.
//!
//! Nothing in the report says what lies on top either: where two areas overlap and neither
//! lies in the other, none is given ([`innermost`]).
//!
//! A browser builds a page's report only after it was first asked, and in steps: an empty
//! list is no last word, and neither is a short one. Ask again ([`ASK_AGAIN`]).
//!
//! A native window with no reported ranges may instead offer a whole list, tree or
//! document. Its position can only be measured after Start, from its moving parts.

use std::time::{Duration, Instant};

use snip_geometry::{Point, Rect, dip_to_px};
use windows::Win32::Foundation::{HWND, LPARAM, POINT};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    CWP_SKIPDISABLED, CWP_SKIPINVISIBLE, ChildWindowFromPointEx, EnumChildWindows, GetClassNameW,
    GetWindowThreadProcessId, IsIconic, IsWindow, SPI_GETWHEELSCROLLLINES,
    SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW,
};
use windows::core::BOOL;

use crate::scroll_aim::inside;
use crate::scroll_bar::Bars;
use crate::scroll_report::{Found, ScrollReader, client_rect_of};
use crate::windows::virtual_screen_bounds;

/// How long the window's program may take over one call. A whole listing can take longer: up
/// to three seconds for the first one of a browser that had just started (r1222).
pub const LIST_DEADLINE: Duration = Duration::from_secs(1);
/// How long to wait before the same window is asked again while the overlay shows it.
pub const ASK_AGAIN: Duration = Duration::from_millis(250);

/// The smallest width worth scrolling, physical pixels.
pub const MIN_WIDTH: u32 = 64;
/// The least there must be to scroll: about two lines of text. A name that is taller than
/// its row by a few pixels has less, and so has a wrapper with a rounding error.
const MIN_RANGE_DIP: f32 = 32.0;
/// How far one line of the user's wheel setting moves a page: Chromium's 100 DIP for the
/// three lines Windows starts with (measured in Edge at 4 lines: 133 px at 100%, 200 at
/// 150%, 267 at 200%).
const LINE_DIP: f64 = 100.0 / 3.0;

/// One area with a reported range or enough parts to measure a vertical move.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScrollArea {
    /// The top-level window that shows it.
    pub window: isize,
    /// The process the area belongs to (not always the window's own).
    pub pid: u32,
    /// Hash of its runtime identity, as in [`crate::scroll_report::ScrollReport::owner`]:
    /// the same area as long as it lives, wherever it moves.
    pub owner: u64,
    /// What shows of it, without its scroll bar where one shows ([`crate::scroll_bar`]),
    /// physical pixels on the virtual screen.
    pub rect: Rect,
    /// `VerticalScrollPercent`, 0 to 100, or -1 when measured.
    pub percent: f64,
    /// `VerticalViewSize`: above 0 and below 100, or -1 when measured.
    pub view: f64,
    /// How many of the listed areas it lies in.
    pub depth: u16,
}

impl ScrollArea {
    /// No percent or extent. Follow this area by the displacement of its parts.
    pub fn needs_measurement(&self) -> bool {
        self.view == UNKNOWN_VIEW
    }
}

/// Outside the provider's valid view sizes. Keep the existing area representation
/// and equality (including the picker's repeated-listing check).
pub(crate) const UNKNOWN_VIEW: f64 = -1.0;

/// Why there is no area.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoArea {
    /// The window answered and nothing in it scrolls vertically, as far as it says now.
    NothingScrolls,
    /// It did not answer in time.
    TimedOut,
    /// The window, or the area that was asked for, is not there any more.
    Gone,
    /// UI Automation failed otherwise, or refused (a window that runs as administrator).
    Unavailable,
}

/// One look at a window, with what the log says of it: counts and times, never what a part
/// is called.
#[derive(Debug, Clone, PartialEq)]
pub struct Look {
    /// The areas, in tree order, or why there are none.
    pub areas: Result<Vec<ScrollArea>, NoArea>,
    /// How long it took.
    pub took: Duration,
    /// Reported scroll boxes or, only in their absence, measurable containers.
    pub boxes: usize,
    /// Of those, left out because nothing of them shows.
    pub hidden: usize,
    /// Because they are lower or narrower than what Facet can scroll.
    pub small: usize,
    /// Because they have next to nothing to scroll.
    pub short: usize,
}

/// All vertically scrolling areas of the top-level window `window`, in tree order. Call it
/// on a worker thread: a busy program can take several times [`LIST_DEADLINE`].
pub fn scroll_areas(window: isize) -> Result<Vec<ScrollArea>, NoArea> {
    look(window, scale_of(window)).areas
}

/// [`scroll_areas`] with what the log says of it, at a display scale of `scale_percent`.
pub fn look(window: isize, scale_percent: u32) -> Look {
    let began = Instant::now();
    // SAFETY: COM for this thread, left again below when it was entered. A thread that is in
    // another apartment already stays there, which works as well.
    let entered = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
    let found = ScrollReader::new()
        .map_err(|_| NoArea::Unavailable)
        .and_then(|reader| reader.boxes(window));
    if entered {
        // SAFETY: pairs with the successful CoInitializeEx above; the reader is dropped.
        unsafe { CoUninitialize() };
    }
    let mut look = match found {
        Ok(found) => sort_out(
            window,
            &found,
            scale_percent,
            min_frame_height(scale_percent),
            &Bars::new(window, &found, scale_percent),
        ),
        Err(why) => Look {
            areas: Err(why),
            took: Duration::ZERO,
            boxes: 0,
            hidden: 0,
            small: 0,
            short: 0,
        },
    };
    look.took = began.elapsed();
    look
}

/// The innermost area that holds `point`. `None` also where two hold it that do not lie in
/// each other: one covers the other there, and nothing says which.
pub fn innermost(areas: &[ScrollArea], point: Point) -> Option<&ScrollArea> {
    let holds = || areas.iter().filter(|area| area.rect.contains(point));
    let inner = holds().max_by_key(|area| area.depth)?;
    // What an area lies in holds every point of it, so these are all that may hold this one.
    (holds().count() == usize::from(inner.depth) + 1).then_some(inner)
}

/// The lowest frame Facet can scroll at this display scale, physical pixels. Wheel messages
/// move a page by whole notches, and two views join only where both show the same rows: a
/// notch, and half as much again to join by.
pub fn min_frame_height(scale_percent: u32) -> u32 {
    let mut lines = 3u32;
    // SAFETY: writes one u32 into a live local; on failure it keeps Windows' default.
    let _ = unsafe {
        SystemParametersInfoW(
            SPI_GETWHEELSCROLLLINES,
            0,
            Some((&raw mut lines).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    min_height_at(lines, scale_percent)
}

/// [`min_frame_height`] for a wheel set to `lines` a notch.
fn min_height_at(lines: u32, scale_percent: u32) -> u32 {
    // "One screen at a time" (`WHEEL_PAGESCROLL`) and settings near it move every area by its
    // own height: no frame is high enough, and the run says so itself.
    let lines = if lines > 20 { 3 } else { lines.max(1) };
    let notch = f64::from(lines) * LINE_DIP * f64::from(scale_percent) / 100.0;
    ((notch * 1.5).round() as u32).max(MIN_WIDTH)
}

/// The window's display scale in percent.
fn scale_of(window: isize) -> u32 {
    // SAFETY: a plain query; 0 for a handle that is no window.
    let dpi = unsafe { GetDpiForWindow(HWND(window as *mut _)) };
    if dpi == 0 { 100 } else { (dpi * 100 + 48) / 96 }
}

/// The areas among the boxes that were found, without the scroll bars `bars` knows.
fn sort_out(
    window: isize,
    found: &[Found],
    scale_percent: u32,
    min_height: u32,
    bars: &Bars,
) -> Look {
    let (mut hidden, mut small, mut short) = (0, 0, 0);
    // What is kept, with its place in `found`.
    let mut kept: Vec<(usize, ScrollArea)> = Vec::new();
    for (at, one) in found.iter().enumerate() {
        let Some(rect) = visible(found, at) else {
            hidden += 1;
            continue;
        };
        if rect.width() < MIN_WIDTH || rect.height() < min_height {
            small += 1;
            continue;
        }
        let measured = one.measured;
        if !measured && !worth_scrolling(rect.height(), one.view, scale_percent) {
            short += 1;
            continue;
        }
        // Without a range there is no predicted thumb to match against the picture.
        let rect = if measured { rect } else { bars.off(at, rect) };
        if rect.width() < MIN_WIDTH {
            small += 1;
            continue;
        }
        kept.push((
            at,
            ScrollArea {
                window,
                pid: one.pid,
                owner: one.id,
                rect,
                percent: if measured {
                    UNKNOWN_VIEW
                } else {
                    one.percent.clamp(0.0, 100.0)
                },
                view: one.view,
                depth: 0,
            },
        ));
    }
    let depths: Vec<u16> = kept
        .iter()
        .map(|(at, _)| {
            kept.iter()
                .filter(|(outer, _)| inside(found, *at, *outer))
                .count() as u16
        })
        .collect();
    let areas: Vec<ScrollArea> = kept
        .into_iter()
        .zip(depths)
        .map(|((_, area), depth)| ScrollArea { depth, ..area })
        .collect();
    Look {
        areas: if areas.is_empty() {
            Err(NoArea::NothingScrolls)
        } else {
            Ok(areas)
        },
        took: Duration::ZERO,
        boxes: found.len(),
        hidden,
        small,
        short,
    }
}

/// What shows of box `at`: cut to every box it lies in. (The window's own edges are cut off
/// already, see [`ScrollReader::boxes`].)
pub(crate) fn visible(found: &[Found], at: usize) -> Option<Rect> {
    let mut rect = found[at].shows?;
    let mut up = found[at].parent;
    while let Some(outer) = up {
        rect = rect.intersect(&found[outer].shows?)?;
        up = found[outer].parent;
    }
    (!rect.is_empty()).then_some(rect)
}

/// Whether a box `height` pixels high that shows `view` percent of its content has something
/// to scroll that a user would call scrolling.
pub(crate) fn worth_scrolling(height: u32, view: f64, scale_percent: u32) -> bool {
    view > 0.0
        && view < 100.0
        && f64::from(height) * (100.0 / view - 1.0)
            >= f64::from(dip_to_px(MIN_RANGE_DIP, scale_percent))
}

/// Whether `window` is there and could show anything.
pub(crate) fn is_there(window: isize) -> bool {
    let hwnd = HWND(window as *mut _);
    // SAFETY: plain queries; false for a handle that is no window.
    unsafe { IsWindow(Some(hwnd)).as_bool() && !IsIconic(hwnd).as_bool() }
}

/// A browser can expose complete-looking lists before its ranges arrive. Leave the
/// whole window on the existing retry path, including embedded renderers.
pub(crate) fn browser_window(window: isize) -> bool {
    fn browser_class(hwnd: HWND) -> bool {
        let mut class = [0u16; 64];
        // SAFETY: the name goes into the supplied buffer. Fail closed on a lost window.
        let n = unsafe { GetClassNameW(hwnd, &mut class) };
        if n <= 0 {
            return true;
        }
        let class = &class[..n as usize];
        [
            "Chrome_WidgetWin_",
            "Chrome_RenderWidgetHostHWND",
            "MozillaWindowClass",
        ]
        .iter()
        .any(|name| {
            class
                .iter()
                .copied()
                .take(name.len())
                .eq(name.encode_utf16())
        })
    }
    unsafe extern "system" fn child(hwnd: HWND, found: LPARAM) -> BOOL {
        if browser_class(hwnd) {
            // SAFETY: EnumChildWindows calls synchronously with a pointer to our bool.
            unsafe { *(found.0 as *mut bool) = true };
            return false.into();
        }
        true.into()
    }
    let root = HWND(window as *mut _);
    if root.is_invalid() || browser_class(root) {
        return true;
    }
    let mut found = false;
    // SAFETY: the callback borrows found only during enumeration of this window.
    let _ = unsafe { EnumChildWindows(Some(root), Some(child), LPARAM(&raw mut found as isize)) };
    found
}

/// The window of `root`'s own tree that shows at `point` (screen pixels), whatever lies in
/// front of `root`: `root` itself or the innermost child window there. Where nothing covers
/// `root`, the one `WindowFromPoint` gives.
pub(crate) fn window_in(root: HWND, point: Point) -> HWND {
    let mut at = root;
    for _ in 0..64 {
        let mut p = POINT {
            x: point.x,
            y: point.y,
        };
        // SAFETY: plain window queries; a window that closes in between makes them fail.
        let child = unsafe {
            if !windows::Win32::Graphics::Gdi::ScreenToClient(at, &raw mut p).as_bool() {
                return at;
            }
            ChildWindowFromPointEx(at, p, CWP_SKIPINVISIBLE | CWP_SKIPDISABLED)
        };
        if child.is_invalid() || child == at {
            return at;
        }
        at = child;
    }
    at
}

/// A row itself can be a child window. Clipping a measured list to the child
/// under its middle would reduce it to one row.
pub(crate) fn cut_to_root(window: isize, rect: Rect) -> Option<Rect> {
    let root = HWND(window as *mut _);
    let mut owner = 0u32;
    // SAFETY: a plain query; 0 for a handle that is no window.
    unsafe { GetWindowThreadProcessId(root, Some(&raw mut owner)) };
    let client = client_rect_of(root, owner)?;
    let mut rect = rect.intersect(&client)?;
    if let Some(screen) = virtual_screen_bounds() {
        rect = rect.intersect(&screen)?;
    }
    Some(rect)
}

/// What of `rect` shows in `window` when nothing covers it: cut to the client area of the
/// child window it lies in, when `pid` owns that, and to the screen.
pub(crate) fn cut_to_window(window: isize, pid: u32, rect: Rect) -> Option<Rect> {
    let root = HWND(window as *mut _);
    let rect = cut_to_root(window, rect)?;
    let middle = Point {
        x: rect.left + (rect.width() / 2) as i32,
        y: rect.top + (rect.height() / 2) as i32,
    };
    match client_rect_of(window_in(root, middle), pid) {
        Some(child) => rect.intersect(&child),
        None => Some(rect),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The listing of a window that gives no picture, so no bar is known.
    fn listed(window: isize, found: &[Found], scale: u32, min_height: u32) -> Look {
        sort_out(
            window,
            found,
            scale,
            min_height,
            &Bars::new(0, found, scale),
        )
    }

    fn rect(left: i32, top: i32, width: i32, height: i32) -> Rect {
        Rect {
            left,
            top,
            right: left + width,
            bottom: top + height,
        }
    }

    /// A box that shows whole and scrolls `range` pixels.
    fn a_box(id: u64, rect: Rect, range: f64, parent: Option<usize>) -> Found {
        let height = f64::from(rect.height());
        Found {
            measured: false,
            id,
            pid: 7,
            rect,
            shows: Some(rect),
            percent: 0.0,
            view: height / (height + range) * 100.0,
            page: false,
            parent,
        }
    }

    fn page(id: u64, rect: Rect, range: f64) -> Found {
        Found {
            page: true,
            ..a_box(id, rect, range, None)
        }
    }

    fn owners(look: &Look) -> Vec<(u64, u16)> {
        look.areas.as_ref().map_or(Vec::new(), |a| {
            a.iter().map(|a| (a.owner, a.depth)).collect()
        })
    }

    /// X as it was measured (2026-12-26, 200%): the page scrolls, and so say four labels of
    /// 2 x 2 px. Only the page is an area.
    #[test]
    fn hidden_labels_are_no_areas() {
        let found = [
            page(1, rect(62, 268, 1848, 1776), 17_700.0),
            a_box(2, rect(64, 270, 2, 2), 76.0, Some(0)),
            a_box(3, rect(443, 597, 2, 2), 38.0, Some(0)),
        ];
        let look = listed(9, &found, 200, 400);
        assert_eq!(owners(&look), [(1, 0)]);
        assert_eq!((look.boxes, look.small), (3, 2));
        let area = look.areas.unwrap()[0];
        assert_eq!((area.window, area.pid), (9, 7));
        assert_eq!(area.rect, rect(62, 268, 1848, 1776));
    }

    #[test]
    fn measured_lists_keep_the_size_floor_and_never_get_a_progress_fraction() {
        let measured = |id, r| Found {
            measured: true,
            percent: UNKNOWN_VIEW,
            view: UNKNOWN_VIEW,
            ..a_box(id, r, 0.0, None)
        };
        let found = [
            measured(1, rect(0, 0, 63, 600)),
            measured(2, rect(64, 0, 400, 199)),
            measured(3, rect(470, 0, 500, 600)),
        ];
        let got = listed(7, &found, 100, 200);
        assert_eq!(owners(&got), [(3, 0)]);
        assert_eq!(got.small, 2);
        let area = got.areas.unwrap()[0];
        assert!(area.needs_measurement());
        assert_eq!((area.percent, area.view), (-1.0, -1.0));
        assert_eq!(area.rect, found[2].rect);
    }

    /// Discord's start page as it was measured: names of 84 px that are clipped by 6. None of
    /// them scrolls, and the answer is that nothing does.
    #[test]
    fn clipped_names_are_no_areas() {
        let found: Vec<Found> = (0..7)
            .map(|i| a_box(i, rect(224, 868 + 88 * i as i32, 564, 84), 6.0, None))
            .collect();
        let look = listed(9, &found, 200, 400);
        assert_eq!(look.areas, Err(NoArea::NothingScrolls));
        assert_eq!((look.boxes, look.small), (7, 7));
        // As high as a list, with six pixels to scroll: still not one.
        let look = listed(9, &[a_box(1, rect(0, 0, 564, 900), 6.0, None)], 200, 400);
        assert_eq!((look.areas, look.short), (Err(NoArea::NothingScrolls), 1));
    }

    /// What fills a box says nothing of it: a real part 560 px high round a list of 520 (the
    /// judge's `wrapper`) scrolls as well, and so does Discord's list of servers, 72 px wide at
    /// 100% and without a scroll bar (its `rail`). Both are listed.
    #[test]
    fn a_part_that_a_list_fills_and_a_narrow_list_are_areas() {
        let found = [
            a_box(1, rect(0, 40, 800, 560), 2400.0, None),
            a_box(2, rect(0, 115, 785, 520), 1880.0, Some(0)),
            a_box(3, rect(800, 40, 72, 560), 1840.0, None),
        ];
        let look = listed(9, &found, 100, 200);
        assert_eq!(owners(&look), [(1, 0), (2, 1), (3, 0)]);
        let areas = look.areas.unwrap();
        let at = |x, y| innermost(&areas, Point { x, y }).map(|a| a.owner);
        assert_eq!((at(400, 300), at(400, 60)), (Some(2), Some(1)));
        assert_eq!(at(836, 300), Some(3));
    }

    /// Two areas that overlap and do not lie in each other (the judge's `stack`): where both
    /// are, one hides the other and the tree does not say which. None is given there, and each
    /// where it is alone. An area under both is no answer either.
    #[test]
    fn where_two_areas_overlap_none_is_given() {
        let lists = |parent| {
            [
                a_box(1, rect(30, 30, 800, 560), 1840.0, parent),
                a_box(2, rect(30, 30, 360, 350), 2050.0, parent),
            ]
        };
        let areas = listed(9, &lists(None), 100, 200).areas.unwrap();
        assert_eq!(innermost(&areas, Point { x: 100, y: 100 }), None);
        let alone = innermost(&areas, Point { x: 600, y: 100 }).map(|a| a.owner);
        assert_eq!(alone, Some(1));
        let mut found = vec![page(9, rect(0, 0, 1000, 900), 900.0)];
        found.extend(lists(Some(0)));
        let areas = listed(9, &found, 100, 200).areas.unwrap();
        assert_eq!(innermost(&areas, Point { x: 100, y: 100 }), None);
    }

    /// The innermost area under the pointer, however small, and nothing where none is.
    #[test]
    fn the_innermost_area_holds_the_point() {
        let found = [
            page(1, rect(0, 0, 2000, 1800), 9000.0),
            a_box(2, rect(1200, 200, 600, 900), 900.0, Some(0)),
            a_box(3, rect(1250, 300, 400, 500), 900.0, Some(1)),
        ];
        let areas = listed(9, &found, 200, 400).areas.unwrap();
        let at = |x, y| innermost(&areas, Point { x, y }).map(|a| a.owner);
        assert_eq!(at(500, 500), Some(1));
        assert_eq!(at(1210, 250), Some(2));
        assert_eq!(at(1300, 400), Some(3));
        assert_eq!(at(3000, 500), None);
    }

    /// An area is what shows of it: cut to every box it lies in and to the window. One that
    /// lies wholly outside is none.
    #[test]
    fn an_area_is_cut_to_what_shows() {
        let outer = rect(0, 100, 900, 1000);
        let mut found = [
            a_box(1, outer, 9000.0, None),
            a_box(2, rect(300, 500, 900, 1200), 900.0, Some(0)),
            a_box(3, rect(300, 1200, 500, 600), 900.0, Some(0)),
            a_box(4, rect(-600, 0, 500, 600), 900.0, None),
        ];
        found[3].shows = None;
        let look = listed(9, &found, 100, 200);
        assert_eq!(owners(&look), [(1, 0), (2, 1)]);
        assert_eq!(look.hidden, 2);
        assert_eq!(look.areas.unwrap()[1].rect, rect(300, 500, 600, 600));
    }

    /// The lowest frame follows the user's wheel: measured in Edge at four lines, one notch
    /// moves 133 px at 100%, 200 at 150% and 267 at 200%.
    #[test]
    fn the_lowest_frame_is_a_notch_and_a_half() {
        assert_eq!(min_height_at(4, 100), 200);
        assert_eq!(min_height_at(4, 200), 400);
        assert_eq!(min_height_at(3, 100), 150);
        assert_eq!(
            min_height_at(1, 100),
            MIN_WIDTH,
            "never less than a small part"
        );
        // "One screen at a time" says nothing about pixels.
        assert_eq!(min_height_at(u32::MAX, 100), 150);
        assert_eq!(min_height_at(0, 100), min_height_at(1, 100));
    }

    /// A window that is not there has no areas, and says that it is gone.
    #[test]
    fn a_window_that_is_gone_says_so() {
        assert_eq!(scroll_areas(0), Err(NoArea::Gone));
    }
}
