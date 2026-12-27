//! The scroll report of one part. Use UI Automation's Scroll pattern when available.
//! Otherwise [`PartTracker`] measures signed displacement from visible identities.
//!
//! Only `BoundingRectangle`, `ControlType`, `IsOffscreen`, `RuntimeId` and the Scroll pattern's
//! vertical values are read, in one cross-process call per report (`BuildUpdatedCache` with
//! `TreeScope_Subtree`); never names or values. Make the reader on a worker thread in COM's
//! multithreaded apartment and use it only there: a provider can take its full time limit.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use snip_geometry::Rect;
use snip_stitch::{Guide, Part};
use windows::Win32::Foundation::{E_ACCESSDENIED, HWND, POINT, RECT};
use windows::Win32::Graphics::Gdi::ClientToScreen;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, SAFEARRAY};
use windows::Win32::System::Variant::{VARIANT, VT_ARRAY, VT_I4, VariantClear};
use windows::Win32::UI::Accessibility::{
    AutomationElementMode_Full, AutomationElementMode_None, CUIAutomation8, IUIAutomation,
    IUIAutomation2, IUIAutomationCacheRequest, IUIAutomationElement, IUIAutomationScrollPattern,
    ScrollAmount_NoAmount, TreeScope_Subtree, UIA_BoundingRectanglePropertyId,
    UIA_ControlTypePropertyId, UIA_DataGridControlTypeId, UIA_DocumentControlTypeId,
    UIA_E_ELEMENTNOTAVAILABLE, UIA_E_TIMEOUT, UIA_ImageControlTypeId,
    UIA_IsControlElementPropertyId, UIA_IsOffscreenPropertyId, UIA_ListControlTypeId,
    UIA_ProcessIdPropertyId, UIA_RuntimeIdPropertyId, UIA_ScrollPatternId,
    UIA_ScrollVerticalScrollPercentPropertyId, UIA_ScrollVerticalViewSizePropertyId,
    UIA_ScrollVerticallyScrollablePropertyId, UIA_TableControlTypeId, UIA_TreeControlTypeId,
};
use windows::Win32::UI::WindowsAndMessaging::{GetClientRect, GetWindowThreadProcessId};
use windows::core::Interface;

use crate::scroll_areas::{
    LIST_DEADLINE, NoArea, ScrollArea, UNKNOWN_VIEW, browser_window, cut_to_root, cut_to_window,
    is_there, visible, window_in,
};

#[cfg(test)]
mod hidden;

/// The longest one report may take. A slower provider is not offered for scrolling.
pub const READ_DEADLINE: Duration = Duration::from_millis(250);

/// At most this many parts are kept from one report; a longer list is marked truncated.
pub const MAX_REPORT_PARTS: usize = 3000;

/// At most this many boxes are kept from one listing: a page has tens of them.
const MAX_BOXES: usize = 2000;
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
    /// `VerticalScrollPercent`, 0 to 100, or -1 without a range.
    pub percent: f64,
    /// `VerticalViewSize`: above 0 and below 100, or -1 without a range.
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

/// One observation on a page with no range. Never use an unknown observation
/// as a zero move or as evidence that the bottom was reached.
#[derive(Clone, Copy, Debug)]
pub struct MeasuredPosition {
    /// Physical pixels down from the first reading. Negative above it.
    pub position: Option<i64>,
    /// Midpoint of the read. The provider may have sampled anywhere in the interval.
    pub at: Instant,
    /// Width of that interval, including the cached walk.
    pub took: Duration,
    /// Number of persistent parts supporting the move, out of `matched`.
    /// The initial origin has no matches yet.
    pub agreeing: usize,
    /// Persistent, comparable identities, including fixed frame elements.
    pub matched: usize,
}

impl MeasuredPosition {
    /// Suggested next start on a separate reader thread. At most 30 Hz, with
    /// three times the read cost left free between successive queries.
    pub fn next_read(&self) -> Instant {
        self.at + (self.took * 4).max(Duration::from_millis(34)) - self.took / 2
    }
}

/// One per capture, on the reader's worker. Keep the last certain view through
/// a jump or a torn report so scrolling back can regain overlap.
#[derive(Default)]
pub struct PartTracker {
    last: Option<ScrollReport>,
    position: i64,
    /// Index in the last report and the row's first known content coordinate.
    anchors: HashMap<u64, (usize, i64)>,
}

impl PartTracker {
    /// Read only the picked subtree. The caller can keep sampling while no
    /// wheel message is in flight. Never call this on a frame or UI thread.
    pub fn measure(
        &mut self,
        reader: &ScrollReader,
        owner: &ScrollOwner,
        deadline: Instant,
    ) -> Result<MeasuredPosition, ReportError> {
        if !matches!(owner.source, Source::Parts(_)) {
            return Err(ReportError::NotScrollable);
        }
        let start = Instant::now();
        if start >= deadline {
            return Err(ReportError::TimedOut);
        }
        let report = reader.read(owner, deadline)?;
        let took = start.elapsed();
        Ok(MeasuredPosition {
            at: start + took / 2,
            took,
            ..self.observe(report)
        })
    }

    /// Geometry for the last accepted reading. No extent or absolute position.
    pub fn report(&self) -> Option<&ScrollReport> {
        self.last.as_ref()
    }

    fn observe(&mut self, report: ScrollReport) -> MeasuredPosition {
        let mut sample = MeasuredPosition {
            position: None,
            at: Instant::now(),
            took: Duration::ZERO,
            agreeing: 0,
            matched: 0,
        };
        if report.truncated || report.parts.len() < MIN_ROWS {
            return sample;
        }
        let mut anchors = HashMap::with_capacity(report.parts.len());
        for (i, p) in report.parts.iter().enumerate() {
            if anchors.insert(p.id, (i, i64::from(p.rect.top))).is_some() {
                return sample;
            }
        }
        if let Some(last) = &self.last {
            if last.owner != report.owner || last.rect != report.rect {
                return sample;
            }
            let mut moves = Vec::new();
            let mut still = Vec::new();
            for p in &report.parts {
                let Some(&(index, origin)) = self.anchors.get(&p.id) else {
                    continue;
                };
                let before = &last.parts[index];
                let (a, b) = (before.rect, p.rect);
                if before.control != p.control
                    || a.left != b.left
                    || a.right != b.right
                    || a.height().abs_diff(b.height()) > 1
                {
                    continue;
                }
                sample.matched += 1;
                if a.top == b.top {
                    still.push(b.top);
                } else {
                    // Sum no rounded deltas: a 20/21 split followed by its
                    // inverse must put every surviving row back at the origin.
                    moves.push((origin - i64::from(b.top), b.top, p.id, origin));
                }
            }
            // With little overlap, a fixed frame is all that may be left in common.
            if sample.matched * 2 < last.parts.len().min(report.parts.len()) {
                return sample;
            }
            let position = if moves.is_empty() {
                if sample.matched * 4 < last.parts.len().max(report.parts.len()) * 3
                    || !separate_rows(still)
                {
                    return sample;
                }
                sample.agreeing = sample.matched;
                self.position
            } else {
                // Rounding can split the vote over adjacent integer distances.
                // Reject a second moving group, even when it loses the vote.
                moves.sort_unstable();
                if moves.len() * 3 < sample.matched * 2
                    || moves[0].0.abs_diff(moves[moves.len() - 1].0) > 1
                    || !separate_rows(moves.iter().map(|m| m.1))
                {
                    return sample;
                }
                sample.agreeing = moves.len();
                moves[moves.len() / 2].0
            };
            for (_, top) in anchors.values_mut() {
                *top += position;
            }
            if position == self.position {
                // A pause does not change subpixel rounding evidence.
                for (id, (_, top)) in &mut anchors {
                    if let Some(&(index, origin)) = self.anchors.get(id)
                        && i64::from(last.parts[index].rect.top) + position == *top
                    {
                        *top = origin;
                    }
                }
            }
            for (_, _, id, origin) in moves {
                if let Some((_, top)) = anchors.get_mut(&id) {
                    *top = origin;
                }
            }
            self.position = position;
        } else if !separate_rows(report.parts.iter().map(|part| part.rect.top)) {
            return sample;
        }
        self.anchors = anchors;
        self.last = Some(report);
        sample.position = Some(self.position);
        sample
    }
}

fn separate_rows(tops: impl IntoIterator<Item = i32>) -> bool {
    let mut rows = Vec::with_capacity(MIN_ROWS);
    for top in tops {
        if !rows.contains(&top) {
            rows.push(top);
            if rows.len() == MIN_ROWS {
                return true;
            }
        }
    }
    false
}

/// The scrolled part, with a live reference to its element.
pub struct ScrollOwner {
    element: IUIAutomationElement,
    source: Source,
    /// Identity of the part, as in [`ScrollReport::owner`].
    pub id: u64,
    /// Process that shows the part.
    pub pid: u32,
    /// Client area of the window under the part's middle at start (the top-level
    /// window for measured lists, whose rows can be child windows themselves).
    /// The part's bounds are cut to the window's live client area (falling back to this):
    /// above 100% Edge reports one more row at the bottom than the page draws, and that row
    /// is its window edge, which never scrolls.
    pub clip: Option<Rect>,
    /// Window handle for live client-area queries so growing or moving the window is never
    /// masked by the startup `clip`.
    hwnd: Option<isize>,
    /// The top-level window it was found in.
    pub(crate) window: isize,
    /// Every box of that window as it was listed when the part was found, and which of them
    /// is this one: what may lie beside it, over it or round it.
    pub(crate) boxes: Vec<Found>,
    pub(crate) at: usize,
}

enum Source {
    Reported(IUIAutomationScrollPattern),
    Parts(IUIAutomationCacheRequest),
}

impl ScrollOwner {
    fn pattern(&self) -> Result<&IUIAutomationScrollPattern, ReportError> {
        match &self.source {
            Source::Reported(pattern) => Ok(pattern),
            Source::Parts(_) => Err(ReportError::NotScrollable),
        }
    }

    /// What showed of the part when it was found: cut to the window, to the screen and to
    /// every box it lies in. `None` when nothing did.
    pub fn shows(&self) -> Option<Rect> {
        visible(&self.boxes, self.at)
    }
}

/// One reported scroll box or a container with enough rows to measure a shift.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Found {
    pub measured: bool,
    pub id: u64,
    pub pid: u32,
    /// As the program gives it.
    pub rect: Rect,
    /// What of it lies in the window and on the screen.
    pub shows: Option<Rect>,
    pub percent: f64,
    pub view: f64,
    /// A whole page (a Document), not a box in one.
    pub page: bool,
    /// The box it lies in, a place in the same list.
    pub parent: Option<usize>,
}

/// A UI Automation client for scroll reports. Made once on a worker thread inside COM's
/// multithreaded apartment and used only there.
pub struct ScrollReader {
    uia: IUIAutomation,
    uia2: Option<IUIAutomation2>,
    cache: IUIAutomationCacheRequest,
    /// Only the boxes that say they scroll vertically, with their nesting: as values, and
    /// with live references.
    boxes: IUIAutomationCacheRequest,
    live_boxes: IUIAutomationCacheRequest,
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
            let uia2 = uia.cast::<IUIAutomation2>().ok();
            if let Some(uia2) = &uia2 {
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
            // The raw view, for scroll boxes that are no control elements. Asking what is a
            // control element at all (true or false) is what makes a browser build its page
            // (see `scroll_areas`).
            let boxes = uia.CreateCacheRequest()?;
            for id in [
                UIA_BoundingRectanglePropertyId,
                UIA_ControlTypePropertyId,
                UIA_ProcessIdPropertyId,
                UIA_RuntimeIdPropertyId,
                UIA_ScrollVerticalScrollPercentPropertyId,
                UIA_ScrollVerticalViewSizePropertyId,
            ] {
                boxes.AddProperty(id)?;
            }
            let control =
                |is: bool| uia.CreatePropertyCondition(UIA_IsControlElementPropertyId, &is.into());
            let wakes = uia.CreateOrCondition(&control(true)?, &control(false)?)?;
            let vertical = uia
                .CreatePropertyCondition(UIA_ScrollVerticallyScrollablePropertyId, &true.into())?;
            boxes.SetTreeScope(TreeScope_Subtree)?;
            boxes.SetTreeFilter(&uia.CreateAndCondition(&wakes, &vertical)?)?;
            let live_boxes = boxes.Clone()?;
            live_boxes.SetAutomationElementMode(AutomationElementMode_Full)?;
            boxes.SetAutomationElementMode(AutomationElementMode_None)?;
            Ok(ScrollReader {
                uia,
                uia2,
                cache,
                boxes,
                live_boxes,
            })
        }
    }

    /// Only try measuring when the whole window reported no range. Never mix the
    /// two sources: a measured child must not take over a reported area.
    pub(crate) fn boxes(&self, window: isize) -> Result<Vec<Found>, NoArea> {
        let mut boxes = self.boxes_with(window, &self.boxes)?;
        if boxes.is_empty() && !browser_window(window) {
            boxes = self.containers(window, false)?;
        }
        Ok(boxes.into_iter().map(|(found, _)| found).collect())
    }

    /// The very area that was listed: same window, same identity, still scrolling. The window
    /// is listed anew for it, so [`ScrollOwner::shows`] says what shows of it now.
    pub fn owner(&self, area: &ScrollArea) -> Result<ScrollOwner, NoArea> {
        let mut live = self.boxes_with(area.window, &self.live_boxes)?;
        if area.needs_measurement() {
            if !live.is_empty() || browser_window(area.window) {
                return Err(NoArea::Gone);
            }
            live = self.containers(area.window, true)?;
        }
        let (boxes, elements): (Vec<Found>, Vec<IUIAutomationElement>) = live.into_iter().unzip();
        let at = boxes
            .iter()
            .position(|found| (found.id, found.pid) == (area.owner, area.pid))
            .ok_or(NoArea::Gone)?;
        let (found, element) = (boxes[at], elements[at].clone());
        let source = if found.measured {
            Source::Parts(self.part_request().map_err(|_| NoArea::Unavailable)?)
        } else {
            Source::Reported(
                // SAFETY: plain COM call on the thread that made the client.
                unsafe {
                    element.GetCurrentPatternAs::<IUIAutomationScrollPattern>(UIA_ScrollPatternId)
                }
                .map_err(|_| NoArea::Gone)?,
            )
        };
        let shows = visible(&boxes, at).unwrap_or(area.rect);
        let middle = snip_geometry::Point {
            x: shows.left + (shows.width() / 2) as i32,
            y: shows.top + (shows.height() / 2) as i32,
        };
        let root = HWND(area.window as *mut _);
        let hwnd = if found.measured {
            root
        } else {
            window_in(root, middle)
        };
        let clip = client_rect_of(hwnd, found.pid);
        Ok(ScrollOwner {
            element,
            source,
            id: found.id,
            pid: found.pid,
            clip,
            hwnd: clip.map(|_| hwnd.0 as isize),
            window: area.window,
            boxes,
            at,
        })
    }

    /// Once the identity is known, only the visible picked subtree matters.
    fn part_request(&self) -> windows::core::Result<IUIAutomationCacheRequest> {
        // SAFETY: local COM calls on the reader's thread.
        unsafe {
            let request = self.uia.CreateCacheRequest()?;
            for id in [
                UIA_BoundingRectanglePropertyId,
                UIA_RuntimeIdPropertyId,
                UIA_ControlTypePropertyId,
                UIA_IsOffscreenPropertyId,
            ] {
                request.AddProperty(id)?;
            }
            request.SetTreeScope(TreeScope_Subtree)?;
            request.SetTreeFilter(
                &self
                    .uia
                    .CreatePropertyCondition(UIA_IsOffscreenPropertyId, &false.into())?,
            )?;
            request.SetAutomationElementMode(AutomationElementMode_None)?;
            Ok(request)
        }
    }

    fn listing(
        &self,
        window: isize,
        cache: &IUIAutomationCacheRequest,
    ) -> Result<IUIAutomationElement, NoArea> {
        if !is_there(window) {
            return Err(NoArea::Gone);
        }
        let wait = |d: Duration| {
            if let Some(uia2) = &self.uia2 {
                let ms = d.as_millis() as u32;
                // SAFETY: plain COM calls on the thread that made the client.
                unsafe {
                    let _ = uia2.SetConnectionTimeout(ms);
                    let _ = uia2.SetTransactionTimeout(ms);
                }
            }
        };
        let began = Instant::now();
        wait(LIST_DEADLINE);
        // SAFETY: plain COM call on the thread that made the client; the handle is only
        // passed on, and a closed window makes the call fail.
        let root = unsafe {
            self.uia
                .ElementFromHandleBuildCache(HWND(window as *mut _), cache)
        };
        wait(READ_DEADLINE);
        root.map_err(|e| {
            if e.code().0 as u32 == UIA_E_TIMEOUT || began.elapsed() >= LIST_DEADLINE {
                NoArea::TimedOut
            } else if e.code().0 as u32 == UIA_E_ELEMENTNOTAVAILABLE || !is_there(window) {
                NoArea::Gone
            } else {
                NoArea::Unavailable
            }
        })
    }

    fn boxes_with(
        &self,
        window: isize,
        cache: &IUIAutomationCacheRequest,
    ) -> Result<Vec<(Found, IUIAutomationElement)>, NoArea> {
        let root = self.listing(window, cache)?;
        let mut boxes = Vec::new();
        // The window itself never counts: it is what the search began with.
        let mut stack = vec![(children(&root), None)];
        while let Some((top, parent)) = stack.last_mut() {
            let parent = *parent;
            let Some((array, next, _)) = top.as_mut().filter(|(_, next, len)| next < len) else {
                stack.pop();
                continue;
            };
            if boxes.len() >= MAX_BOXES {
                break;
            }
            let at = *next;
            *next += 1;
            // SAFETY: `at` is below the array's length; cached reads on the same thread.
            let Ok(element) = (unsafe { array.GetElement(at) }) else {
                continue;
            };
            let within = children(&element);
            let found = cached_box(&element, window, parent, false);
            let parent = match found {
                Some(found) => {
                    boxes.push((found, element));
                    Some(boxes.len() - 1)
                }
                None => parent,
            };
            stack.push((within, parent));
        }
        Ok(boxes)
    }

    /// A single cached walk, including non-control wrappers. Only a container
    /// with distinct visible rows of its own can be picked. A document around
    /// two lists does not inherit their rows.
    fn containers(
        &self,
        window: isize,
        live: bool,
    ) -> Result<Vec<(Found, IUIAutomationElement)>, NoArea> {
        // SAFETY: the clone and the snapshot are local to the reader's thread.
        let request = unsafe {
            let request = self.cache.Clone().map_err(|_| NoArea::Unavailable)?;
            request
                .AddProperty(UIA_ProcessIdPropertyId)
                .map_err(|_| NoArea::Unavailable)?;
            if live {
                request
                    .SetAutomationElementMode(AutomationElementMode_Full)
                    .map_err(|_| NoArea::Unavailable)?;
            }
            request
        };
        let root = self.listing(window, &request)?;
        let mut boxes: Vec<(Found, IUIAutomationElement)> = Vec::new();
        let mut rows: Vec<Vec<i32>> = Vec::new();
        let mut stack = vec![(children(&root), None::<usize>)];
        let mut visits = 0;
        while let Some((top, parent)) = stack.last_mut() {
            let mut parent = *parent;
            let Some((array, next, _)) = top.as_mut().filter(|(_, next, len)| next < len) else {
                stack.pop();
                continue;
            };
            visits += 1;
            if visits > MAX_VISITS || boxes.len() >= MAX_BOXES {
                return Err(NoArea::Unavailable);
            }
            let i = *next;
            *next += 1;
            // SAFETY: in bounds, cached reads from the snapshot built above.
            let element = unsafe { array.GetElement(i) }.map_err(|_| NoArea::Unavailable)?;
            // SAFETY: as above. If a range appeared between listings let the picker retry.
            if unsafe { cached_f64(&element, UIA_ScrollVerticallyScrollablePropertyId, true) }
                == Some(1.0)
            {
                return Ok(Vec::new());
            }
            let within = children(&element);
            // SAFETY: only cached properties from the same snapshot.
            let control = unsafe { element.CachedControlType() }.ok();
            if within.is_some()
                && control.is_some_and(|c| {
                    [
                        UIA_ListControlTypeId,
                        UIA_TreeControlTypeId,
                        UIA_DocumentControlTypeId,
                        UIA_DataGridControlTypeId,
                        UIA_TableControlTypeId,
                    ]
                    .contains(&c)
                })
                && let Some(mut found) = cached_box(&element, window, parent, true)
            {
                if let Some(p) = parent {
                    found.shows = found.shows.and_then(|r| r.intersect(&boxes[p].0.shows?));
                }
                parent = Some(boxes.len());
                boxes.push((found, element));
                rows.push(Vec::new());
            } else if let Some(p) = parent
                && rows[p].len() < MIN_ROWS
                && let Some(clip) = boxes[p].0.shows
                && let Some(part) = cached_part(&element, clip)
                && !rows[p].contains(&part.rect.top)
            {
                rows[p].push(part.rect.top);
            }
            stack.push((within, parent));
        }
        // Removing a wrapper keeps both its clipping and the nearest retained ancestor.
        let mut indices = Vec::new();
        let mut kept = Vec::new();
        for ((mut found, element), rows) in boxes.into_iter().zip(rows) {
            found.parent = found.parent.and_then(|p| indices[p]);
            if rows.len() == MIN_ROWS {
                indices.push(Some(kept.len()));
                kept.push((found, element));
            } else {
                indices.push(found.parent);
            }
        }
        Ok(kept)
    }

    /// One report of `owner`, cut off at `deadline` (and at most [`READ_DEADLINE`] from now).
    pub fn read(
        &self,
        owner: &ScrollOwner,
        deadline: Instant,
    ) -> Result<ScrollReport, ReportError> {
        let deadline = deadline.min(Instant::now() + READ_DEADLINE);
        let cache = match &owner.source {
            Source::Parts(request) => request,
            Source::Reported(_) => &self.cache,
        };
        // SAFETY: plain COM call on the thread that made the client; a closed window fails.
        let root = unsafe { owner.element.BuildUpdatedCache(cache) }.map_err(|e| {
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
        let rect =
            unsafe { root.CachedBoundingRectangle() }.map_err(|_| ReportError::Unavailable)?;
        // SAFETY: only cached properties from the request used above.
        let (percent, view) = unsafe {
            match owner.source {
                Source::Parts(_) => {
                    if cached_runtime_id(&root) != Some(owner.id) {
                        return Err(ReportError::Gone);
                    }
                    (UNKNOWN_VIEW, UNKNOWN_VIEW)
                }
                Source::Reported(_) => {
                    let scrollable =
                        cached_f64(&root, UIA_ScrollVerticallyScrollablePropertyId, true);
                    let percent =
                        cached_f64(&root, UIA_ScrollVerticalScrollPercentPropertyId, false);
                    let view = cached_f64(&root, UIA_ScrollVerticalViewSizePropertyId, false);
                    let (Some(1.0), Some(percent), Some(view)) = (scrollable, percent, view) else {
                        return Err(ReportError::NotScrollable);
                    };
                    (percent, view)
                }
            }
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
        let scroll = owner.pattern()?;
        // SAFETY: plain COM calls on the thread that made the client.
        unsafe {
            let sideways = sideways_for(scroll.CurrentHorizontalScrollPercent().ok());
            scroll.SetScrollPercent(sideways, percent.clamp(0.0, 100.0))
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
        let scroll = owner.pattern()?;
        // SAFETY: plain COM call on the thread that made the client.
        unsafe { scroll.Scroll(ScrollAmount_NoAmount, ScrollAmount_NoAmount) }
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

/// One listed box from its cached values. `None` when they are incomplete.
fn cached_box(
    element: &IUIAutomationElement,
    window: isize,
    parent: Option<usize>,
    measured: bool,
) -> Option<Found> {
    // SAFETY: cached reads stay in this process, on the thread that built the cache.
    unsafe {
        let r = element.CachedBoundingRectangle().ok()?;
        let rect = Rect {
            left: r.left,
            top: r.top,
            right: r.right,
            bottom: r.bottom,
        };
        let pid = element.CachedProcessId().ok()? as u32;
        Some(Found {
            measured,
            id: cached_runtime_id(element)?,
            pid,
            rect,
            // A box that lies wholly outside the view comes with its edges swapped.
            shows: (rect.right > rect.left && rect.bottom > rect.top)
                .then(|| {
                    if measured {
                        cut_to_root(window, rect)
                    } else {
                        cut_to_window(window, pid, rect)
                    }
                })
                .flatten(),
            percent: if measured {
                UNKNOWN_VIEW
            } else {
                cached_f64(element, UIA_ScrollVerticalScrollPercentPropertyId, false)?
            },
            view: if measured {
                UNKNOWN_VIEW
            } else {
                cached_f64(element, UIA_ScrollVerticalViewSizePropertyId, false)?
            },
            page: element
                .CachedControlType()
                .is_ok_and(|t| t == UIA_DocumentControlTypeId),
            parent,
        })
    }
}

/// The live client area, on screen, of `hwnd` when `pid` still owns it.
pub(crate) fn client_rect_of(hwnd: HWND, pid: u32) -> Option<Rect> {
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

/// A point or a single row of controls cannot establish a vertical move.
const MIN_ROWS: usize = 3;

fn cached_part(elem: &IUIAutomationElement, clip: Rect) -> Option<ReportPart> {
    // SAFETY: cached properties on the thread that built the snapshot.
    unsafe {
        let r = elem.CachedBoundingRectangle().ok()?;
        let rect = Rect {
            left: r.left,
            top: r.top,
            right: r.right,
            bottom: r.bottom,
        };
        if rect.is_empty() || rect.intersect(&clip).is_none() {
            return None;
        }
        let control = elem.CachedControlType().map_or(0, |c| c.0);
        Some(ReportPart {
            id: cached_runtime_id(elem)?,
            rect,
            media: control == UIA_ImageControlTypeId.0,
            control,
        })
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
        if let Some(part) = cached_part(&elem, clip) {
            parts.push(part);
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

    fn list(y: i32) -> ScrollReport {
        let mut r = report(UNKNOWN_VIEW, UNKNOWN_VIEW);
        r.parts = (0..100)
            .map(|i| ReportPart {
                id: i as u64,
                rect: rect(160, i * 36 - y, 600, i * 36 + 32 - y),
                media: false,
                control: 50_020,
            })
            .filter(|p| p.rect.intersect(&r.rect).is_some())
            .collect();
        for i in 0..4 {
            r.parts.push(ReportPart {
                id: 200 + i as u64,
                rect: rect(100, 250 + i * 100, 150, 305 + i * 100),
                media: false,
                control: 50_020,
            });
        }
        r
    }

    #[test]
    fn parts_follow_free_motion_in_both_directions_in_any_tree_order() {
        for stride in [1, 2, 17, 100, 266, 267] {
            let mut track = PartTracker::default();
            for step in [0, 1, 2, 3, 2, 1, 0, -1, 0, 1] {
                let mut r = list(350 + stride * step);
                if step % 2 != 0 {
                    r.parts.reverse();
                }
                assert_eq!(track.observe(r).position, Some(i64::from(stride * step)));
            }
        }
    }

    #[test]
    fn competing_moves_and_recycled_rows_do_not_replace_the_last_good_view() {
        let mut track = PartTracker::default();
        assert_eq!(track.observe(list(0)).position, Some(0));
        let mut split = list(80);
        for p in &mut split.parts[..6] {
            p.rect = p.rect.translate(0, 40);
        }
        assert_eq!(track.observe(split).position, None);
        let mut duplicate = list(50);
        duplicate.parts[0].id = duplicate.parts[1].id;
        assert_eq!(track.observe(duplicate).position, None);
        let mut cut = list(10);
        cut.truncated = true;
        assert_eq!(track.observe(cut).position, None);
        // Only the four fixed parts survive a jump. Scrolling back restores overlap.
        assert_eq!(track.observe(list(1300)).position, None);
        assert_eq!(track.observe(list(150)).position, Some(150));
        assert_eq!(track.observe(list(150)).position, Some(150));
    }

    #[test]
    fn alternating_fractional_rows_return_to_the_same_origin() {
        let mut track = PartTracker::default();
        let mut first = list(0);
        first.parts.truncate(12);
        let mut half = first.clone();
        for (i, p) in half.parts.iter_mut().enumerate() {
            p.rect = p.rect.translate(0, -20 - (i % 2) as i32);
        }
        assert_eq!(track.observe(first.clone()).position, Some(0));
        for _ in 0..10 {
            assert!(matches!(
                track.observe(half.clone()).position,
                Some(20 | 21)
            ));
            assert_eq!(track.observe(first.clone()).position, Some(0));
        }
    }
}
