//! The scroll report of one part, for the scrolling capture: UI Automation's Scroll pattern
//! (position and view size) and the bounds of the parts the part shows, with stable identities.
//!
//! Only `BoundingRectangle`, `ControlType`, `IsOffscreen`, `RuntimeId` and the Scroll pattern's
//! vertical values are read, in one cross-process call per report (`BuildUpdatedCache` with
//! `TreeScope_Subtree`); never names or values. Make the reader on a worker thread in COM's
//! multithreaded apartment and use it only there: a provider can take its full time limit.

use std::time::{Duration, Instant};

use snip_geometry::{Point, Rect};
use snip_stitch::{Guide, Part};
use windows::Win32::Foundation::{E_ACCESSDENIED, HWND, POINT, RECT};
use windows::Win32::Graphics::Gdi::ClientToScreen;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, SAFEARRAY};
use windows::Win32::System::Variant::{VARIANT, VT_ARRAY, VT_I4, VariantClear};
use windows::Win32::UI::Accessibility::{
    AutomationElementMode_None, CUIAutomation8, IUIAutomation, IUIAutomation2,
    IUIAutomationCacheRequest, IUIAutomationElement, IUIAutomationScrollPattern,
    ScrollAmount_NoAmount, TreeScope_Subtree, UIA_BoundingRectanglePropertyId,
    UIA_ControlTypePropertyId, UIA_E_ELEMENTNOTAVAILABLE, UIA_E_TIMEOUT, UIA_ImageControlTypeId,
    UIA_IsOffscreenPropertyId, UIA_RuntimeIdPropertyId, UIA_ScrollPatternId,
    UIA_ScrollVerticalScrollPercentPropertyId, UIA_ScrollVerticalViewSizePropertyId,
    UIA_ScrollVerticallyScrollablePropertyId,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetClientRect, GetWindowThreadProcessId, WindowFromPoint,
};
use windows::core::Interface;

/// The longest one report may take. A slower provider is not offered for scrolling.
pub const READ_DEADLINE: Duration = Duration::from_millis(250);

/// At most this many parts are kept from one report; a longer list is marked truncated.
pub const MAX_REPORT_PARTS: usize = 3000;

/// How far up from the point under the pointer a scrollable part is looked for.
const MAX_ANCESTORS: usize = 64;
// Offscreen subtrees are skipped whole, but each skipped element still costs a visit.
const MAX_VISITS: usize = 4 * MAX_REPORT_PARTS;
const CLOCK_BATCH: usize = 64;
/// `UIA_ScrollPatternNoScroll`: leave that axis where it is.
const NO_SCROLL: f64 = -1.0;

/// Why a report could not be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReportError {
    /// The part or its window is gone, or Windows refused access (an elevated window).
    Gone,
    /// The part no longer scrolls vertically, or gave no position.
    NotScrollable,
    /// The provider did not answer within [`READ_DEADLINE`].
    TimedOut,
    /// Another UI Automation failure.
    Unavailable,
}

/// One part inside the scrolled area, in physical screen pixels, unclipped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReportPart {
    /// Hash of the element's runtime identity: stable while the element lives.
    pub id: u64,
    /// Bounds on screen.
    pub rect: Rect,
    /// An image: its pixels may change when it loads, so it is replaced only whole.
    pub media: bool,
    /// UI Automation control type (`UIA_*ControlTypeId`), 0 when unread.
    pub control: i32,
}

/// One reading of the scrolled part.
#[derive(Debug, Clone, PartialEq)]
pub struct ScrollReport {
    /// Identity of the scrolled part itself.
    pub owner: u64,
    /// The scrolled part's bounds on screen, physical pixels.
    pub rect: Rect,
    /// `VerticalScrollPercent`, 0 to 100.
    pub percent: f64,
    /// `VerticalViewSize`: the visible share of the content in percent, above 0 and below 100.
    pub view: f64,
    /// The parts that intersect [`Self::rect`], in tree order.
    pub parts: Vec<ReportPart>,
    /// A budget cut the part list short: the report is incomplete.
    pub truncated: bool,
}

impl ScrollReport {
    /// The scroll range in physical pixels: how far the content moves from top to bottom.
    ///
    /// The provider's view size is the visible height over the content height. Both heights
    /// are in the same unit, so the physical height of [`Self::rect`] converts it without
    /// the display scale (Chromium: clipped DIP height over that plus the range).
    pub fn extent(&self) -> Option<f64> {
        if !(self.view > 0.0 && self.view < 100.0) || self.rect.is_empty() {
            return None;
        }
        let extent = f64::from(self.rect.height()) * (100.0 / self.view - 1.0);
        extent.is_finite().then_some(extent)
    }

    /// The position in physical pixels from the top of the content.
    pub fn position(&self) -> Option<f64> {
        let extent = self.extent()?;
        (0.0..=100.0)
            .contains(&self.percent)
            // For some page heights 100 percent comes out a last digit past the end.
            .then(|| (extent * self.percent / 100.0).min(extent))
    }

    /// The percent that brings this physical position to the top of the view.
    pub fn percent_for(&self, position: f64) -> Option<f64> {
        let extent = self.extent()?;
        Some((position / extent * 100.0).clamp(0.0, 100.0))
    }

    /// The bottom of the content is showing.
    pub fn at_end(&self) -> bool {
        self.position()
            .zip(self.extent())
            .is_some_and(|(p, e)| e - p < 0.5)
    }

    /// The stitcher's guide for frames cropped to `crop` (physical screen pixels): parts
    /// relative to the crop's top left, those outside it left out.
    ///
    /// Ignore tall wrappers spanning several columns. Keep a narrow, viewport-sized
    /// panel when rounding or a one-row crop puts an edge just outside the image.
    /// Without its bounds only individual labels survive, leaving icons between
    /// them to be copied again on every move.
    pub fn guide(&self, crop: Rect) -> Option<Guide> {
        let extent = self.extent()?;
        let position = self.position()?;
        let parts = self
            .parts
            .iter()
            .filter_map(|p| {
                let visible = p.rect.intersect(&crop)?;
                let bounds = if p.rect.height() <= crop.height() {
                    p.rect
                } else if !p.media
                    && p.rect.width() < crop.width() / 2
                    && p.rect.top.abs_diff(crop.top) <= 1
                    && p.rect.bottom.abs_diff(crop.bottom) <= 1
                {
                    visible
                } else {
                    return None;
                };
                Some(Part {
                    id: p.id,
                    x: (p.rect.left - crop.left)..(p.rect.right - crop.left),
                    y: (bounds.top - crop.top)..(bounds.bottom - crop.top),
                    media: p.media,
                })
            })
            .collect();
        Some(Guide {
            position,
            extent,
            parts,
        })
    }

    /// Same part, same size, same range and the same parts at the same places: nothing moved
    /// between the two readings.
    pub fn same_as(&self, other: &ScrollReport) -> bool {
        self.owner == other.owner
            && self.rect == other.rect
            && self.percent.to_bits() == other.percent.to_bits()
            && self.view.to_bits() == other.view.to_bits()
            && self.parts == other.parts
            && !self.truncated
            && !other.truncated
    }
}

/// A scrolled part found under a point. Holds a live reference to the element.
pub struct ScrollOwner {
    element: IUIAutomationElement,
    scroll: IUIAutomationScrollPattern,
    /// Identity of the part, as in [`ScrollReport::owner`].
    pub id: u64,
    /// Process that shows the part.
    pub pid: u32,
    /// Client area, on screen, of that process's window under the picked point at start.
    /// The part's bounds are cut to the window's live client area (falling back to this):
    /// above 100% Edge reports one more row at the bottom than the page draws, and that row
    /// is its window edge, which never scrolls.
    pub clip: Option<Rect>,
    /// Window handle for live client-area queries so growing or moving the window is never
    /// masked by the startup `clip`.
    hwnd: Option<isize>,
}

/// A UI Automation client for scroll reports. Made once on a worker thread inside COM's
/// multithreaded apartment and used only there.
pub struct ScrollReader {
    uia: IUIAutomation,
    cache: IUIAutomationCacheRequest,
}

impl ScrollReader {
    /// Makes the client with its time-outs at [`READ_DEADLINE`] where Windows offers them.
    pub fn new() -> windows::core::Result<ScrollReader> {
        Self::with_filter(true)
    }

    /// The original cache, for paired measurements in the hidden desktop gate.
    #[cfg(feature = "test-support")]
    pub fn unfiltered() -> windows::core::Result<ScrollReader> {
        Self::with_filter(false)
    }

    fn with_filter(visible_only: bool) -> windows::core::Result<ScrollReader> {
        let ms = READ_DEADLINE.as_millis() as u32;
        // SAFETY: plain COM calls on this thread, which is in COM's multithreaded apartment.
        unsafe {
            let uia: IUIAutomation = CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)?;
            if let Ok(uia2) = uia.cast::<IUIAutomation2>() {
                let _ = uia2.SetConnectionTimeout(ms);
                let _ = uia2.SetTransactionTimeout(ms);
            }
            let cache = uia.CreateCacheRequest()?;
            for id in [
                UIA_BoundingRectanglePropertyId,
                UIA_ControlTypePropertyId,
                UIA_IsOffscreenPropertyId,
                UIA_RuntimeIdPropertyId,
                UIA_ScrollVerticalScrollPercentPropertyId,
                UIA_ScrollVerticalViewSizePropertyId,
                UIA_ScrollVerticallyScrollablePropertyId,
            ] {
                cache.AddProperty(id)?;
            }
            cache.SetTreeScope(TreeScope_Subtree)?;
            // Filter before caching every cell in a long table. Control view
            // also drops visible containers and canvases, so do not use it.
            let view = if visible_only {
                uia.CreatePropertyCondition(UIA_IsOffscreenPropertyId, &false.into())?
            } else {
                uia.RawViewCondition()?
            };
            cache.SetTreeFilter(&view)?;
            cache.SetAutomationElementMode(AutomationElementMode_None)?;
            Ok(ScrollReader { uia, cache })
        }
    }

    /// The innermost part under `point` (physical screen pixels) that scrolls vertically: the
    /// one the wheel would move. `None` when nothing there offers the Scroll pattern.
    ///
    /// Uses the raw UIA tree so scroll boxes that cannot take focus (`overflow-y: auto` without
    /// `tabindex=0`, where Chromium sets `IsControlElement = false`) are found both when
    /// walking up from a child element and when `ElementFromPoint` skips the non-control box
    /// and lands on its ancestor `Document`.
    pub fn owner_at(&self, point: Point) -> Option<ScrollOwner> {
        const MAX_DESCENDANTS: usize = 256;
        // SAFETY: plain COM calls on the thread that made the client.
        unsafe {
            let start = self
                .uia
                .ElementFromPoint(POINT {
                    x: point.x,
                    y: point.y,
                })
                .ok()?;
            let walker = self.uia.RawViewWalker().ok()?;
            // 1. Walk up through the raw tree (finds non-control scrollable ancestors too).
            let mut cur = Ok(start.clone());
            for _ in 0..MAX_ANCESTORS {
                let Ok(e) = cur else { break };
                if let Some(owner) = self.scrollable_owner(e.clone(), point) {
                    return Some(owner);
                }
                cur = walker.GetParentElement(&e);
            }
            // 2. If `ElementFromPoint` skipped a non-control scroll box and landed on its
            // ancestor (e.g. `Document`), walk down the raw tree into children covering
            // `point` to find the innermost vertically scrollable box.
            let mut deepest: Option<ScrollOwner> = None;
            let mut stack = vec![start];
            let mut visits = 0usize;
            while let Some(parent) = stack.pop() {
                if visits >= MAX_DESCENDANTS {
                    break;
                }
                let Ok(mut child) = walker.GetFirstChildElement(&parent) else {
                    continue;
                };
                while visits < MAX_DESCENDANTS {
                    visits += 1;
                    let offscreen = child.CurrentIsOffscreen().is_ok_and(|b| b.as_bool());
                    let contains = !offscreen
                        && child.CurrentBoundingRectangle().is_ok_and(|r| {
                            point.x >= r.left
                                && point.x < r.right
                                && point.y >= r.top
                                && point.y < r.bottom
                        });
                    if contains {
                        if let Some(owner) = self.scrollable_owner(child.clone(), point) {
                            deepest = Some(owner);
                        }
                        stack.push(child.clone());
                    }
                    match walker.GetNextSiblingElement(&child) {
                        Ok(next) => child = next,
                        Err(_) => break,
                    }
                }
            }
            deepest
        }
    }

    /// Returns `Some(ScrollOwner)` if `e` exposes a vertically scrollable `ScrollPattern`.
    ///
    /// # Safety
    /// Call on the thread that made the client.
    unsafe fn scrollable_owner(
        &self,
        e: IUIAutomationElement,
        point: Point,
    ) -> Option<ScrollOwner> {
        // SAFETY: plain COM calls on the thread that made the client.
        unsafe {
            let scroll = e
                .GetCurrentPatternAs::<IUIAutomationScrollPattern>(UIA_ScrollPatternId)
                .ok()?;
            if !scroll
                .CurrentVerticallyScrollable()
                .is_ok_and(|b| b.as_bool())
            {
                return None;
            }
            let id = e.GetRuntimeId().ok().map(runtime_hash)?;
            let pid = e.CurrentProcessId().ok()? as u32;
            let (hwnd, clip) = window_client_at(point, pid);
            Some(ScrollOwner {
                element: e,
                scroll,
                id,
                pid,
                clip,
                hwnd,
            })
        }
    }

    /// One report of `owner`, cut off at `deadline` (and at most [`READ_DEADLINE`] from now).
    pub fn read(
        &self,
        owner: &ScrollOwner,
        deadline: Instant,
    ) -> Result<ScrollReport, ReportError> {
        let deadline = deadline.min(Instant::now() + READ_DEADLINE);
        // SAFETY: plain COM call on the thread that made the client; a closed window fails.
        let root = unsafe { owner.element.BuildUpdatedCache(&self.cache) }.map_err(|e| {
            let code = e.code();
            if code == E_ACCESSDENIED || code.0 as u32 == UIA_E_ELEMENTNOTAVAILABLE {
                ReportError::Gone
            } else if code.0 as u32 == UIA_E_TIMEOUT || Instant::now() >= deadline {
                ReportError::TimedOut
            } else {
                ReportError::Unavailable
            }
        })?;
        // SAFETY: cached reads stay in this process, on the same thread.
        let (rect, scrollable, percent, view) = unsafe {
            (
                root.CachedBoundingRectangle()
                    .map_err(|_| ReportError::Unavailable)?,
                cached_f64(&root, UIA_ScrollVerticallyScrollablePropertyId, true),
                cached_f64(&root, UIA_ScrollVerticalScrollPercentPropertyId, false),
                cached_f64(&root, UIA_ScrollVerticalViewSizePropertyId, false),
            )
        };
        let (Some(1.0), Some(percent), Some(view)) = (scrollable, percent, view) else {
            return Err(ReportError::NotScrollable);
        };
        let rect = Rect {
            left: rect.left,
            top: rect.top,
            right: rect.right,
            bottom: rect.bottom,
        };
        let live_clip = owner
            .hwnd
            .and_then(|h| client_rect_of(HWND(h as *mut _), owner.pid))
            .or(owner.clip);
        let rect = live_clip.and_then(|c| rect.intersect(&c)).unwrap_or(rect);
        let (parts, truncated) = walk(&root, rect, deadline)?;
        if Instant::now() >= deadline {
            return Err(ReportError::TimedOut);
        }
        Ok(ScrollReport {
            owner: owner.id,
            rect,
            percent,
            view,
            parts,
            truncated,
        })
    }

    /// Asks the part to scroll to `percent` (0 to 100) vertically, leaving it where it is
    /// sideways. Moves no pointer and takes no focus; the provider moves its content itself.
    ///
    /// The sideways axis is given its own position back, not "no scroll" (-1): Chromium
    /// takes -1 as 0 and throws a page that is scrolled sideways back to its left edge
    /// (seen with Edge 159, r1222).
    pub fn scroll_to(&self, owner: &ScrollOwner, percent: f64) -> Result<(), ReportError> {
        // SAFETY: plain COM calls on the thread that made the client.
        unsafe {
            let sideways = sideways_for(owner.scroll.CurrentHorizontalScrollPercent().ok());
            owner
                .scroll
                .SetScrollPercent(sideways, percent.clamp(0.0, 100.0))
        }
        .map_err(|_| ReportError::Unavailable)
    }

    /// Asks the part to scroll by "no amount" (`ScrollAmount_NoAmount` on both axes). UI
    /// Automation handles it as any request to scroll, so how long the call takes tells how
    /// long a real one would: Edge 159 on a desktop that is not shown held it the same two
    /// seconds as `SetScrollPercent` (r1222). A page at rest stays where it is. It is not
    /// without effect, though: Chromium answers it by setting the page to the position its
    /// accessibility data last knew, so a move that is under way when the call arrives is
    /// cut short or goes back a little, and the call brings the part's window to the front
    /// (the third look, r1222). Only for a part that nothing else moves.
    pub fn scroll_nothing(&self, owner: &ScrollOwner) -> Result<(), ReportError> {
        // SAFETY: plain COM call on the thread that made the client.
        unsafe {
            owner
                .scroll
                .Scroll(ScrollAmount_NoAmount, ScrollAmount_NoAmount)
        }
        .map_err(|_| ReportError::Unavailable)
    }
}

/// What a vertical move passes for the sideways axis: the part's own sideways percent
/// (`read`, 0 to 100) so that it stays put; "no scroll" when the part does not scroll
/// sideways (it then reports -1) or did not say.
fn sideways_for(read: Option<f64>) -> f64 {
    read.filter(|h| (0.0..=100.0).contains(h))
        .unwrap_or(NO_SCROLL)
}

/// The handle and client area, on screen, of the window under `point` when `pid` owns it.
fn window_client_at(point: Point, pid: u32) -> (Option<isize>, Option<Rect>) {
    // SAFETY: plain window query; a window that closes in between makes it fail.
    let hwnd: HWND = unsafe {
        WindowFromPoint(POINT {
            x: point.x,
            y: point.y,
        })
    };
    if hwnd.is_invalid() {
        return (None, None);
    }
    let clip = client_rect_of(hwnd, pid);
    (clip.map(|_| hwnd.0 as isize), clip)
}

/// The live client area, on screen, of `hwnd` when `pid` still owns it.
fn client_rect_of(hwnd: HWND, pid: u32) -> Option<Rect> {
    // SAFETY: plain window queries; a window that closes in between makes them fail.
    unsafe {
        if hwnd.is_invalid() {
            return None;
        }
        let mut owner_pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&raw mut owner_pid));
        if owner_pid != pid {
            return None;
        }
        let mut r = RECT::default();
        GetClientRect(hwnd, &raw mut r).ok()?;
        let mut origin = POINT { x: 0, y: 0 };
        if !ClientToScreen(hwnd, &raw mut origin).as_bool() {
            return None;
        }
        let rect = Rect {
            left: origin.x,
            top: origin.y,
            right: origin.x + r.right,
            bottom: origin.y + r.bottom,
        };
        (rect.width() > 0 && rect.height() > 0).then_some(rect)
    }
}

/// The parts under `root` that intersect `clip`, in pre-order, skipping offscreen subtrees.
fn walk(
    root: &IUIAutomationElement,
    clip: Rect,
    deadline: Instant,
) -> Result<(Vec<ReportPart>, bool), ReportError> {
    let mut parts = Vec::new();
    let mut stack = vec![children(root)];
    let mut visits = 0usize;
    while let Some(top) = stack.last_mut() {
        let Some((array, next, len)) = top else {
            stack.pop();
            continue;
        };
        if *next >= *len {
            stack.pop();
            continue;
        }
        if parts.len() >= MAX_REPORT_PARTS || visits >= MAX_VISITS {
            return Ok((parts, true));
        }
        if visits.is_multiple_of(CLOCK_BATCH) && Instant::now() >= deadline {
            return Err(ReportError::TimedOut);
        }
        visits += 1;
        let i = *next;
        *next += 1;
        // SAFETY: `i` is below the array's length; cached reads on the same thread.
        let Ok(elem) = (unsafe { array.GetElement(i) }) else {
            continue;
        };
        // SAFETY: cached reads stay in this process, on the same thread.
        let offscreen = unsafe { elem.CachedIsOffscreen() }.is_ok_and(|b| b.as_bool());
        if offscreen {
            continue;
        }
        // SAFETY: as above.
        let (rect, control) = unsafe { (elem.CachedBoundingRectangle(), elem.CachedControlType()) };
        let rect = rect.map_or(Rect::default(), |r| Rect {
            left: r.left,
            top: r.top,
            right: r.right,
            bottom: r.bottom,
        });
        if !rect.is_empty() && rect.intersect(&clip).is_some() {
            // SAFETY: as above.
            if let Some(id) = unsafe { cached_runtime_id(&elem) } {
                let control = control.map_or(0, |c| c.0);
                parts.push(ReportPart {
                    id,
                    rect,
                    media: control == UIA_ImageControlTypeId.0,
                    control,
                });
            }
        }
        stack.push(children(&elem));
    }
    Ok((parts, false))
}

type Cursor = Option<(
    windows::Win32::UI::Accessibility::IUIAutomationElementArray,
    i32,
    i32,
)>;

fn children(elem: &IUIAutomationElement) -> Cursor {
    // SAFETY: cached reads from the in-process snapshot on the same thread.
    unsafe {
        let array = elem.GetCachedChildren().ok()?;
        let len = array.Length().ok()?;
        Some((array, 0, len))
    }
}

/// A cached number or boolean property (booleans as 0 or 1).
///
/// # Safety
/// Call on the thread that built the cache.
unsafe fn cached_f64(
    elem: &IUIAutomationElement,
    id: windows::Win32::UI::Accessibility::UIA_PROPERTY_ID,
    boolean: bool,
) -> Option<f64> {
    // SAFETY: the caller's thread built the cache; the VARIANT is cleared below.
    unsafe {
        let mut v: VARIANT = elem.GetCachedPropertyValue(id).ok()?;
        let inner = &v.Anonymous.Anonymous;
        let out = if boolean {
            (inner.vt == windows::Win32::System::Variant::VT_BOOL).then(|| {
                if inner.Anonymous.boolVal.as_bool() {
                    1.0
                } else {
                    0.0
                }
            })
        } else {
            (inner.vt == windows::Win32::System::Variant::VT_R8).then(|| inner.Anonymous.dblVal)
        };
        let _ = VariantClear(&mut v);
        out.filter(|x: &f64| x.is_finite())
    }
}

/// The element's cached runtime identity, hashed.
///
/// # Safety
/// Call on the thread that built the cache.
unsafe fn cached_runtime_id(elem: &IUIAutomationElement) -> Option<u64> {
    // SAFETY: the caller's thread built the cache; the VARIANT owns the array and is cleared.
    unsafe {
        let mut v: VARIANT = elem.GetCachedPropertyValue(UIA_RuntimeIdPropertyId).ok()?;
        let inner = &v.Anonymous.Anonymous;
        let out = (inner.vt == windows::Win32::System::Variant::VARENUM(VT_ARRAY.0 | VT_I4.0))
            .then(|| ints(inner.Anonymous.parray))
            .flatten()
            .map(|ids| hash_ints(&ids));
        let _ = VariantClear(&mut v);
        out
    }
}

/// A runtime identity returned by `GetRuntimeId`, hashed; the array is freed.
fn runtime_hash(array: *mut SAFEARRAY) -> u64 {
    // SAFETY: `array` came from `GetRuntimeId`, which hands it to the caller to destroy.
    unsafe {
        let h = ints(array).map_or(0, |ids| hash_ints(&ids));
        if !array.is_null() {
            let _ = windows::Win32::System::Ole::SafeArrayDestroy(array);
        }
        h
    }
}

/// The values of a one-dimensional array of 32-bit integers.
///
/// # Safety
/// `array` is null or a valid `SAFEARRAY` of `VT_I4`.
unsafe fn ints(array: *const SAFEARRAY) -> Option<Vec<i32>> {
    // SAFETY: per the contract; the data pointer is read for the bound's element count.
    unsafe {
        let a = array.as_ref()?;
        if a.cDims != 1 || a.cbElements != 4 || a.pvData.is_null() {
            return None;
        }
        let n = a.rgsabound[0].cElements as usize;
        Some(std::slice::from_raw_parts(a.pvData as *const i32, n).to_vec())
    }
}

/// FNV-1a over the identity's integers.
fn hash_ints(ids: &[i32]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325_u64;
    for b in ids.iter().flat_map(|i| i.to_le_bytes()) {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(left: i32, top: i32, right: i32, bottom: i32) -> Rect {
        Rect {
            left,
            top,
            right,
            bottom,
        }
    }

    fn report(percent: f64, view: f64) -> ScrollReport {
        ScrollReport {
            owner: 1,
            rect: rect(100, 200, 1380, 1100),
            percent,
            view,
            parts: vec![
                ReportPart {
                    id: 7,
                    rect: rect(120, 150, 400, 260),
                    media: true,
                    control: UIA_ImageControlTypeId.0,
                },
                ReportPart {
                    id: 8,
                    rect: rect(120, 1200, 400, 1300),
                    media: false,
                    control: 50_020,
                },
                ReportPart {
                    id: 9,
                    rect: rect(100, 100, 1380, 5000),
                    media: false,
                    control: 50_026,
                },
            ],
            truncated: false,
        }
    }

    #[test]
    fn view_size_converts_with_the_physical_height_alone() {
        // 900 physical rows show a quarter of the content: the range is three viewports.
        let r = report(50.0, 25.0);
        assert_eq!(r.extent(), Some(2700.0));
        assert_eq!(r.position(), Some(1350.0));
        assert_eq!(r.percent_for(900.0), Some(900.0 / 2700.0 * 100.0));
        assert!(!r.at_end());
        assert!(report(100.0, 25.0).at_end());
        assert_eq!(report(50.0, 100.0).extent(), None);
        assert_eq!(report(50.0, 0.0).extent(), None);
        assert_eq!(report(101.0, 25.0).position(), None);
    }

    #[test]
    fn the_end_of_a_page_is_never_past_its_end() {
        for total in 901..3000 {
            let end = report(100.0, 900.0 / f64::from(total) * 100.0);
            assert!(
                end.position().unwrap() <= end.extent().unwrap(),
                "{total} rows"
            );
        }
    }

    #[test]
    fn guide_is_relative_to_the_crop_and_drops_parts_outside_it_or_taller_than_it() {
        let crop = rect(100, 200, 1360, 1100);
        let g = report(10.0, 25.0).guide(crop).expect("guide");
        assert_eq!(g.extent, 2700.0);
        assert_eq!(g.position, 270.0);
        assert_eq!(g.parts.len(), 1);
        let p = &g.parts[0];
        assert_eq!(
            (p.id, p.x.clone(), p.y.clone(), p.media),
            (7, 20..300, -50..60, true)
        );
    }

    #[test]
    fn one_pixel_of_rounding_keeps_a_side_panel_but_never_clips_media() {
        let crop = rect(100, 200, 1360, 1100);
        let mut r = report(10., 25.);
        for (top, bottom) in [(199, 1100), (200, 1101), (199, 1101)] {
            r.parts[1].rect = rect(120, top, 400, bottom);
            let g = r.guide(crop).expect("guide");
            assert_eq!(g.parts.len(), 2);
            assert_eq!(g.parts[1].y, 0..900);
        }
        r.parts[1].media = true;
        assert_eq!(r.guide(crop).expect("guide").parts.len(), 1);
        r.parts[1].media = false;
        r.parts[1].rect = rect(120, 198, 400, 1100);
        assert_eq!(r.guide(crop).expect("guide").parts.len(), 1);
    }

    #[test]
    fn same_as_needs_identical_complete_readings() {
        let a = report(10.0, 25.0);
        assert!(a.same_as(&a.clone()));
        let mut moved = a.clone();
        moved.parts[0].rect = moved.parts[0].rect.translate(0, -1);
        assert!(!a.same_as(&moved));
        let mut cut = a.clone();
        cut.truncated = true;
        assert!(!a.same_as(&cut));
    }

    /// A vertical move hands the sideways axis its own percent back; only a part that does
    /// not scroll sideways (-1), or gave nothing usable, gets "no scroll".
    #[test]
    fn a_vertical_move_keeps_the_sideways_position() {
        assert_eq!(sideways_for(Some(22.844)), 22.844);
        assert_eq!(sideways_for(Some(0.0)), 0.0);
        assert_eq!(sideways_for(Some(100.0)), 100.0);
        assert_eq!(sideways_for(Some(-1.0)), NO_SCROLL);
        assert_eq!(sideways_for(Some(f64::NAN)), NO_SCROLL);
        assert_eq!(sideways_for(None), NO_SCROLL);
    }

    #[test]
    fn runtime_ids_hash_by_value() {
        assert_eq!(hash_ints(&[42, 7, 9]), hash_ints(&[42, 7, 9]));
        assert_ne!(hash_ints(&[42, 7, 9]), hash_ints(&[42, 9, 7]));
    }
}
