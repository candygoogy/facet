//! One UI Automation snapshot of a window: the bounds of its parts, for zones.
//!
//! Only `BoundingRectangle`, `ControlType` and `IsOffscreen` are read, in one cross-process
//! call (`ElementFromHandleBuildCache` with `TreeScope_Subtree`); never names or values. The
//! group view of browsers also reads `IsControlElement`, to tell a plain layout wrapper
//! from other Groups.
//! Walking the cached tree preserves exact parent-child links so every part is clipped to
//! every ancestor's bounding rectangle.

use std::cell::Cell;
use std::time::{Duration, Instant};

use snip_geometry::{
    LAYOUT_GROUP, NEAR_RECT_PX, RawPart, Rect, Zone, ZoneScale, clip_parts_to_ancestors, is_group,
};
use windows::Win32::Foundation::{E_ACCESSDENIED, HWND};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::UI::Accessibility::{
    AutomationElementMode_None, CUIAutomation8, IUIAutomation, IUIAutomation2,
    IUIAutomationCacheRequest, IUIAutomationElement, TreeScope_Subtree,
    UIA_BoundingRectanglePropertyId, UIA_ControlTypePropertyId, UIA_E_ELEMENTNOTAVAILABLE,
    UIA_E_TIMEOUT, UIA_GroupControlTypeId, UIA_IsControlElementPropertyId,
    UIA_IsOffscreenPropertyId, UIA_ToolBarControlTypeId, UIA_ToolTipControlTypeId,
};
use windows::core::Interface;

/// The longest a snapshot may take; a later one is dropped, and the window keeps its
/// child-window zones.
pub(crate) const DEADLINE: Duration = Duration::from_millis(150);

/// At most this many raw parts are kept from one snapshot.
pub(crate) const MAX_ELEMENTS: i32 = 4000;

// Allow skipped siblings without letting a mostly offscreen list run unbounded.
pub(crate) const MAX_VISITS: usize = 2 * MAX_ELEMENTS as usize;
/// The clock is read at the first step of the walk after this many more visits.
const CLOCK_BATCH: usize = 64;

pub(crate) struct Snapshot<T> {
    pub parts: Vec<T>,
    /// A budget stopped the walk. A short prefix is no evidence of a cold provider.
    pub truncated: bool,
}

/// Which parts a snapshot needs. A browser upgrade already has the page.
pub(crate) enum View {
    Controls,
    /// The control view plus Groups and ToolBars (the taskbar's app strip).
    Groups,
    /// [`View::Groups`] plus the property that tells a layout `div` from a Group in a web
    /// page: Chromium windows and their pages only.
    Pages,
    Browser(Rect),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReadError {
    Inaccessible,
    Unavailable,
    TimedOut,
}

/// Cached UI Automation timeout value (in ms) confirmed applied to both
/// connection and transaction timeouts. `None` forces the next call to
/// re-apply both setters (for example after a partial or failed update).
struct TimeoutCache(Cell<Option<u32>>);

impl TimeoutCache {
    fn new() -> Self {
        Self(Cell::new(None))
    }

    fn apply<E>(
        &self,
        ms: u32,
        mut set_connection: impl FnMut(u32) -> Result<(), E>,
        mut set_transaction: impl FnMut(u32) -> Result<(), E>,
    ) {
        if self.0.get() == Some(ms) {
            return;
        }
        let conn_ok = set_connection(ms).is_ok();
        let trans_ok = set_transaction(ms).is_ok();
        self.0.set((conn_ok && trans_ok).then_some(ms));
    }
}

/// A UI Automation client, made once on a thread in COM's multithreaded apartment and used
/// only there.
pub(crate) struct Client {
    pub(crate) reads: Option<std::sync::Arc<crate::zone_progress::Reads>>,
    uia: IUIAutomation,
    uia2: Option<IUIAutomation2>,
    timeout_ms: TimeoutCache,
    cache: IUIAutomationCacheRequest,
    group_cache: IUIAutomationCacheRequest,
    page_cache: IUIAutomationCacheRequest,
}

/// Remaining budget until `deadline` as a non-zero UIA timeout in milliseconds,
/// capped at [`DEADLINE`]. `None` once `now` reaches or passes `deadline`.
fn remaining_timeout_ms(now: Instant, deadline: Instant) -> Option<u32> {
    let remaining = deadline.checked_duration_since(now)?;
    if remaining.is_zero() {
        return None;
    }
    let max_ms = DEADLINE.as_millis() as u32;
    // Round up so a fresh `now + DEADLINE` stays at `DEADLINE` (no redundant COM timeout call).
    let ms = remaining
        .as_nanos()
        .saturating_add(999_999)
        .div_euclid(1_000_000)
        .min(u128::from(max_ms)) as u32;
    Some(ms.max(1))
}

impl Client {
    /// Makes the client, with its time-outs at [`DEADLINE`] where Windows offers them
    /// (`IUIAutomation2`, Windows 8 and later). Call it on a thread inside COM.
    pub(crate) fn new() -> windows::core::Result<Client> {
        let ms = DEADLINE.as_millis() as u32;
        // SAFETY: plain COM calls on this thread, which is in COM's multithreaded apartment.
        unsafe {
            let uia: IUIAutomation = CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)?;
            let uia2 = uia.cast::<IUIAutomation2>().ok();
            let timeout_ms = TimeoutCache::new();
            if let Some(uia2) = &uia2 {
                timeout_ms.apply(
                    ms,
                    |ms| uia2.SetConnectionTimeout(ms),
                    |ms| uia2.SetTransactionTimeout(ms),
                );
            }
            // Concurrent first calls in one process can return E_FAIL and
            // leave a worker without UIA for its lifetime. Only serialize
            // this initialization call, never a window snapshot.
            let view = {
                static INIT: std::sync::Mutex<()> = std::sync::Mutex::new(());
                let _guard = INIT.lock().unwrap_or_else(|e| e.into_inner());
                uia.ControlViewCondition()?
            };
            let cache = uia.CreateCacheRequest()?;
            cache.AddProperty(UIA_BoundingRectanglePropertyId)?;
            cache.AddProperty(UIA_ControlTypePropertyId)?;
            cache.AddProperty(UIA_IsOffscreenPropertyId)?;
            // Fetch the whole control-view subtree in one cross-process call so
            // `GetCachedChildren` walks parent-child edges locally.
            cache.SetTreeScope(TreeScope_Subtree)?;
            cache.SetTreeFilter(&view)?;
            // Cached values only: no live references back into the application.
            cache.SetAutomationElementMode(AutomationElementMode_None)?;
            // Chromium's cards and the taskbar's app strip can be non-control
            // Groups. Include those without fetching the entire raw view. Edge's
            // hidden favourites bar is a non-control ToolBar: fetched, it hides
            // the stale bounds of its contents (see `clip_parts_to_ancestors`).
            let group_cache = cache.Clone()?;
            // A page's plain `div`s are Groups outside the control view (`web_group`). A
            // cache request fetches its properties for every element it caches, so only
            // Chromium reads ask for it.
            let page_cache = cache.Clone()?;
            page_cache.AddProperty(UIA_IsControlElementPropertyId)?;
            let group = uia.CreatePropertyCondition(
                UIA_ControlTypePropertyId,
                &UIA_GroupControlTypeId.0.into(),
            )?;
            let toolbar = uia.CreatePropertyCondition(
                UIA_ControlTypePropertyId,
                &UIA_ToolBarControlTypeId.0.into(),
            )?;
            let extra = uia.CreateOrCondition(&group, &toolbar)?;
            let group_view = uia.CreateOrCondition(&view, &extra)?;
            group_cache.SetTreeFilter(&group_view)?;
            page_cache.SetTreeFilter(&group_view)?;
            Ok(Client {
                reads: None,
                uia,
                uia2,
                timeout_ms,
                cache,
                group_cache,
                page_cache,
            })
        }
    }

    fn set_timeout_ms(&self, ms: u32) {
        if let Some(uia2) = &self.uia2 {
            self.timeout_ms.apply(
                ms,
                // SAFETY: plain COM call on the MTA thread that created `uia2`.
                |ms| unsafe { uia2.SetConnectionTimeout(ms) },
                // SAFETY: plain COM call on the MTA thread that created `uia2`.
                |ms| unsafe { uia2.SetTransactionTimeout(ms) },
            );
        }
    }

    /// The parts of top-level window `hwnd` clipped to every UIA ancestor's rect and to
    /// `clip` (the window's visible frame clipped to the screen), on screen and passing
    /// [`snip_geometry::zone_large_enough`], in pre-order (a later sibling is on top of an
    /// earlier one it overlaps). A timeout can be retried on demand.
    pub(crate) fn snapshot(
        &self,
        hwnd: HWND,
        clip: Rect,
        children: &[Zone],
        scale: u32,
        view: View,
        deadline: Instant,
    ) -> Result<Snapshot<Zone>, ReadError> {
        let include_groups = !matches!(view, View::Controls);
        let cache = match view {
            View::Controls => &self.cache,
            View::Groups => &self.group_cache,
            View::Pages | View::Browser(_) => &self.page_cache,
        };
        let page = match view {
            View::Browser(bounds) => Some(bounds),
            _ => None,
        };
        let mut raw = self.raw_parts_until(hwnd, cache, page, deadline)?;
        Ok(Snapshot {
            parts: parts_from_raw(&mut raw.parts, clip, children, scale, include_groups),
            truncated: raw.truncated,
        })
    }

    /// The bounding rectangles of window `hwnd`'s parts as the application gives them (on
    /// screen, tooltips left out; the window's own element is not among them), unclipped,
    /// for [`crate::windows`] to find what a window with a clear margin shows.
    /// Don't narrow a window to an incomplete prefix.
    pub(crate) fn part_rects(&self, hwnd: HWND) -> Option<impl Iterator<Item = Rect>> {
        let raw = self
            .raw_parts_until(hwnd, &self.cache, None, Instant::now() + DEADLINE)
            .ok()?;
        (!raw.truncated).then(|| raw.parts.into_iter().map(|p| p.rect))
    }

    /// The parts of `hwnd` in pre-order with their parents, unclipped, bounded by `deadline`.
    fn raw_parts_until(
        &self,
        hwnd: HWND,
        cache: &IUIAutomationCacheRequest,
        page: Option<Rect>,
        deadline: Instant,
    ) -> Result<Snapshot<RawPart>, ReadError> {
        use std::sync::atomic::Ordering::Relaxed;
        let start = Instant::now();
        let stats = self.reads.as_deref();
        if let Some(r) = stats {
            r.started.fetch_add(1, Relaxed);
        }
        let result = (|| {
            let Some(ms) = remaining_timeout_ms(start, deadline) else {
                if let Some(r) = stats {
                    r.expired.fetch_add(1, Relaxed);
                }
                return Err(ReadError::TimedOut);
            };
            self.set_timeout_ms(ms);
            if let Some(r) = stats {
                r.configured
                    .store(self.timeout_ms.0.get() == Some(ms), Relaxed);
            }
            // SAFETY: plain COM call on the thread that made the client; the handle is only
            // passed on, and a closed window makes the call fail.
            let root =
                unsafe { self.uia.ElementFromHandleBuildCache(hwnd, cache) }.map_err(|e| {
                    let code = e.code();
                    if let Some(r) = stats {
                        let _ = r.hr.compare_exchange(0, code.0, Relaxed, Relaxed);
                        if code.0 as u32 == UIA_E_TIMEOUT {
                            r.timeout.fetch_add(1, Relaxed);
                        } else {
                            r.failed.fetch_add(1, Relaxed);
                        }
                    }
                    if code == E_ACCESSDENIED || code.0 as u32 == UIA_E_ELEMENTNOTAVAILABLE {
                        ReadError::Inaccessible
                    } else if code.0 as u32 == UIA_E_TIMEOUT || Instant::now() >= deadline {
                        ReadError::TimedOut
                    } else {
                        ReadError::Unavailable
                    }
                })?;
            let groups = std::ptr::eq(cache, &self.page_cache);
            walk(
                &root,
                page,
                cached_children,
                |e, check_offscreen_group| cached_part(e, groups, check_offscreen_group),
                on_screen,
                || Instant::now() >= deadline,
            )
        })();
        if let Some(r) = stats {
            let end = Instant::now();
            if start < deadline && end >= deadline {
                r.late.fetch_add(1, Relaxed);
            }
            if let Ok(snapshot) = &result {
                if snapshot.truncated {
                    r.capped.fetch_add(1, Relaxed);
                }
                r.empty.store(snapshot.parts.is_empty(), Relaxed);
            }
            r.max_ms
                .fetch_max(end.duration_since(start).as_millis() as u64, Relaxed);
            r.finished.fetch_add(1, Relaxed);
        }
        result
    }
}

/// Outcome of reading one cached UIA element in a single `CachedIsOffscreen` query.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReadPart {
    /// On-screen non-tooltip element with its control type and clamped bounds.
    Visible(u16, Rect),
    /// Offscreen Group returned only when `check_offscreen_group` was requested.
    OffscreenGroup,
    /// The element and its subtree cannot contribute zones.
    Skip,
}

/// The parts under `root`'s cached subtree in pre-order with their parents, at most
/// [`MAX_ELEMENTS`]; offscreen parts and tooltips are left out with their subtrees.
///
/// An offscreen Group (`ReadPart::OffscreenGroup`) one of whose first [`PEEK`] children is
/// `on_screen` stays as a wrapper without bounds: Chromium calls a `body` one viewport tall
/// offscreen once the page scrolls past it, while the content that overflows it is in view.
/// Any other type keeps what offscreen means for it: a hidden toolbar's buttons can still
/// report the bounds they had. Only the children of `root`, a Document or such a wrapper get
/// that look, each child looked at spends a visit, and one walk looks at [`PEEKS`] of them
/// at most: a long list's rows above the view must not spend the budget before the walk
/// reaches the screen. The clock is read at the first step after each [`CLOCK_BATCH`]
/// visits, so a look in between puts it off by at most [`PEEK`].
pub(crate) fn walk<T, I: ExactSizeIterator<Item = Option<T>>>(
    root: &T,
    page: Option<Rect>,
    children: impl Fn(&T) -> Option<I>,
    read: impl Fn(&T, bool) -> ReadPart,
    on_screen: impl Fn(&T) -> bool,
    mut expired: impl FnMut() -> bool,
) -> Result<Snapshot<RawPart>, ReadError> {
    if expired() {
        return Err(ReadError::TimedOut);
    }
    let mut raw = Vec::new();
    let mut stack = Vec::new();
    if let Some(cursor) = children(root) {
        stack.push((cursor, None, true));
    }
    let mut visits = 0usize;
    let mut peeks = PEEKS;
    let mut next_check = CLOCK_BATCH;
    while let Some((cursor, parent, peek)) = stack.last_mut() {
        if cursor.len() == 0 {
            stack.pop();
            continue;
        }
        if raw.len() >= MAX_ELEMENTS as usize || visits >= MAX_VISITS {
            break;
        }
        if visits >= next_check {
            if expired() {
                return Err(ReadError::TimedOut);
            }
            next_check = (visits / CLOCK_BATCH + 1) * CLOCK_BATCH;
        }
        visits += 1;
        // Failed GetElement calls and rejected elements both spend a visit.
        let Some(elem) = cursor.next().flatten() else {
            continue;
        };
        let (parent, peek) = (*parent, *peek);
        let mut wrapper = false;
        let can_peek = peek && peeks > 0;
        let (control, rect) = match read(&elem, can_peek) {
            ReadPart::Visible(control, rect) => (control, rect),
            ReadPart::OffscreenGroup if can_peek => {
                let limit = PEEK.min(peeks).min(MAX_VISITS - visits);
                let mut looked = 0;
                wrapper = children(&elem).is_some_and(|kids| {
                    kids.take(limit).any(|kid| {
                        looked += 1;
                        kid.is_some_and(|k| on_screen(&k))
                    })
                });
                visits += looked;
                peeks -= looked;
                if !wrapper {
                    continue;
                }
                (0, Rect::default())
            }
            ReadPart::OffscreenGroup | ReadPart::Skip => continue,
        };
        let idx = raw.len();
        raw.push(RawPart {
            rect,
            parent,
            control,
            skip: false,
        });
        // BrowserPage keeps only controls disjoint from the delivered page.
        // Clipping confines all descendants to this rectangle, except that
        // correct_host_bounds can still enlarge a root pane. Don't spend the
        // element budget on a second copy of the page before reaching the tabs.
        let inside_page = page.is_some_and(|p| {
            (parent.is_some() || control != 50_033) && rect.intersect(&p) == Some(rect)
        });
        if !inside_page && let Some(cursor) = children(&elem) {
            stack.push((cursor, Some(idx), wrapper || control == 50_030));
        }
    }
    if expired() {
        return Err(ReadError::TimedOut);
    }
    Ok(Snapshot {
        parts: raw,
        truncated: !stack.is_empty(),
    })
}

/// How many children of an offscreen Group [`walk`] looks at for one on screen.
pub(crate) const PEEK: usize = 16;

/// How many such children one walk looks at in all. The page's own wrappers come first and
/// are few: over the 100 recorded pages a walk never looks at more than 35. This leaves
/// room for more than three times that, and costs a long list of offscreen Groups at most
/// 128 of the walk's [`MAX_VISITS`].
pub(crate) const PEEKS: usize = 128;

/// Whether `elem` is on screen with bounds.
fn on_screen(elem: &IUIAutomationElement) -> bool {
    // SAFETY: cached reads stay in this process on the same MTA thread.
    unsafe { elem.CachedIsOffscreen() }.is_ok_and(|b| !b.as_bool())
        // SAFETY: as above.
        && unsafe { elem.CachedBoundingRectangle() }
            .is_ok_and(|r| r.left < r.right && r.top < r.bottom)
}

fn cached_part(elem: &IUIAutomationElement, groups: bool, check_offscreen_group: bool) -> ReadPart {
    // Each cached read is a call of a few hundred nanoseconds: read what leaves a
    // part out first, and its rectangle only once it stays. When `elem` is offscreen
    // on a page walk with peek budget left, check its control type directly without
    // repeating `CachedIsOffscreen`.
    // SAFETY: cached reads stay in this process on the same MTA thread.
    if unsafe { elem.CachedIsOffscreen() }.is_ok_and(|b| b.as_bool()) {
        if groups
            && check_offscreen_group
            // SAFETY: as above.
            && unsafe { elem.CachedControlType() }.is_ok_and(|c| c == UIA_GroupControlTypeId)
        {
            return ReadPart::OffscreenGroup;
        }
        return ReadPart::Skip;
    }
    // SAFETY: as above.
    let control = unsafe { elem.CachedControlType() };
    if control
        .as_ref()
        .is_ok_and(|c| *c == UIA_ToolTipControlTypeId)
    {
        return ReadPart::Skip;
    }
    // Only the type, for the breadcrumb's word: 0 (a plain "Part") when unread.
    let control = match control {
        Ok(c) if groups && c == UIA_GroupControlTypeId => web_group(elem),
        c => c.map_or(0, |c| u16::try_from(c.0).unwrap_or(0)),
    };
    // Bounds within ±2²⁸ pixels: a provider gives anything for an element scrolled far
    // out, and the rules add edges and tolerances.
    const FAR: i32 = 1 << 28;
    // SAFETY: as above.
    let rect = match unsafe { elem.CachedBoundingRectangle() } {
        Ok(r) => Rect {
            left: r.left.clamp(-FAR, FAR),
            top: r.top.clamp(-FAR, FAR),
            right: r.right.clamp(-FAR, FAR),
            bottom: r.bottom.clamp(-FAR, FAR),
        },
        Err(_) => Rect::default(),
    };
    if groups {
        web_part(control, rect)
    } else {
        ReadPart::Visible(control, rect)
    }
}

/// A nonempty box below the worker floor clips everything inside it away. Drop it
/// before it spends a part slot or makes an empty sibling look like a list item.
/// A wrapper without bounds passes its children through, and a root pane may still
/// be enlarged by `correct_host_bounds`.
pub(crate) fn web_part(control: u16, rect: Rect) -> ReadPart {
    if control != 50_033 && !rect.is_empty() && !snip_geometry::zone_large_enough(&rect) {
        ReadPart::Skip
    } else {
        ReadPart::Visible(control, rect)
    }
}

/// What a snapshot makes of the raw parts it read: host bounds corrected, every part
/// clipped to its ancestors and `clip`, and with `include_groups` the web groups filtered.
pub(crate) fn parts_from_raw(
    raw: &mut [RawPart],
    clip: Rect,
    children: &[Zone],
    scale: u32,
    include_groups: bool,
) -> Vec<Zone> {
    correct_host_bounds(raw, clip, children, scale);
    let mut parts = clip_parts_to_ancestors(clip, raw, ZoneScale::new(scale));
    if include_groups {
        filter_web_groups(&mut parts, children, scale);
    }
    parts
}

/// Which Group `elem` is: [`LAYOUT_GROUP`] outside the control view, else a plain Group.
/// Only for the group view, which caches `IsControlElement`.
fn web_group(elem: &IUIAutomationElement) -> u16 {
    // SAFETY: cached reads stay in this process on the same MTA thread.
    if unsafe { elem.CachedIsControlElement() }.is_ok_and(|b| !b.as_bool()) {
        return LAYOUT_GROUP;
    }
    50_026
}

/// A short layout group can be a row of navigation links beside an icon.
/// Look for the icon (possibly linked) and its neighbour at the start
/// of the row, then check for more links across the same strip.
fn icon_row(parent: &Zone, group: &Zone, following: &[Zone], scale: ZoneScale) -> bool {
    if group.control != LAYOUT_GROUP
        || group.rect.width() <= group.rect.height()
        || !scale.worth_default(group)
        // Require the first child of a compact strip. A card or reply
        // with a body below its byline is too tall.
        || parent.depth >= group.depth
        || !matches!(parent.control, LAYOUT_GROUP | 50_026)
        || parent.rect.height() > 3 * group.rect.height()
    {
        return false;
    }
    let Some(first) = following.first() else {
        return false;
    };
    let mut icon = false;
    let mut neighbour = false;
    // At most two control branches, allowing a few wrappers around each.
    for (i, z) in following.iter().take(8).enumerate() {
        if z.depth <= group.depth {
            break;
        }
        if i > 0 && z.depth == first.depth {
            if !icon
                || neighbour
                || first.rect.bottom <= z.rect.top
                || z.rect.bottom <= first.rect.top
                // Rounding a shared fractional edge outwards can overlap the boxes.
                || first.rect.intersect(&z.rect).is_some_and(|r| r.width() > NEAR_RECT_PX)
            {
                break;
            }
            neighbour = true;
        }
        match z.control {
            // A glyph embedded in text does not make the line a toolbar.
            50_006 if !icon && z.rect.height() >= group.rect.height().div_ceil(2) => icon = true,
            50_005 if neighbour => {
                // An avatar, name, handle and date may all be links. Look
                // beyond the name for a menu of at least three more actions,
                // grouped below the icon's level and aligned with the row.
                let y = group.rect.top.midpoint(group.rect.bottom);
                return following[i + 1..]
                    .iter()
                    .take(16)
                    .take_while(|p| p.depth > parent.depth)
                    .filter(|p| {
                        p.depth > first.depth
                            && matches!(p.control, 50_000 | 50_005)
                            && p.rect.top <= y
                            && y < p.rect.bottom
                    })
                    .nth(2)
                    .is_some();
            }
            50_005 => {}
            c if is_group(c) => {}
            _ => break,
        }
    }
    false
}

/// Some web inputs report only a caret-width edit or drop-down. A
/// compact row containing just that input and its label gives the field
/// bounds a person can select. Only the outer wrapper is useful.
fn compact_field(previous: &Zone, group: &Zone, following: &[Zone], scale: ZoneScale) -> bool {
    if group.control != LAYOUT_GROUP
        || group.rect.width() <= group.rect.height()
        || !scale.worth_default(group)
        || (previous.depth < group.depth
            && is_group(previous.control)
            && !scale.group_kept(&previous.rect)
            && previous.rect.intersect(&group.rect) == Some(group.rect))
    {
        return false;
    }
    let y = group.rect.top.midpoint(group.rect.bottom);
    let mut label = false;
    let mut input = false;
    for (i, z) in following.iter().enumerate() {
        if z.depth <= group.depth {
            break;
        }
        // Bound each look-ahead even with many nested layout wrappers.
        if i >= 8 || z.rect.top > y || z.rect.bottom <= y {
            return false;
        }
        match z.control {
            LAYOUT_GROUP => {}
            50_020 if !label && scale.large_enough(&z.rect) => label = true,
            50_003 | 50_004
                if !input
                    && z.rect.width() < z.rect.height()
                    && !scale.large_enough(&z.rect)
                    && z.rect.height() >= group.rect.height().div_ceil(2) =>
            {
                input = true;
            }
            _ => return false,
        }
    }
    label && input
}

/// A div around a single line can span the whole card. Keep substantial
/// groups, compact icon rows and labelled inputs. Filter after clipping so the
/// wrapper still clips its contents and its buttons and labels stay reachable.
/// Outside a document, a layout wrapper or a list item is a plain Group again.
pub(crate) fn filter_web_groups(parts: &mut Vec<Zone>, children: &[Zone], scale: u32) {
    let scale = ZoneScale::new(scale);
    let mut document = None;
    let mut kept = 0;
    for i in 0..parts.len() {
        let mut z = parts[i];
        if document.is_some_and(|depth| z.depth <= depth) {
            document = None;
        }
        if z.control == 50_030 && document.is_none() {
            document = Some(z.depth);
        }
        if is_group(z.control) {
            if document.is_none() {
                z.control = 50_026;
            } else if !scale.group_kept(&z.rect) {
                // Inside a document there is always a preceding node. In
                // pre-order it is the parent only for the first child.
                let following = &parts[i + 1..];
                if compact_field(&parts[kept - 1], &z, following, scale) {
                    z = z.as_field_row();
                } else if !icon_row(&parts[i - 1], &z, following, scale) {
                    continue;
                }
                // A row must fit around or inside every overlapping part,
                // including native children.
                if parts[..kept]
                    .iter()
                    .chain(following)
                    .chain(children)
                    .any(|p| {
                        z.rect
                            .intersect(&p.rect)
                            .is_some_and(|r| r != z.rect && r != p.rect)
                    })
                {
                    continue;
                }
            }
        }
        parts[kept] = z;
        kept += 1;
    }
    parts.truncate(kept);
}

/// Some XAML hosts (Terminal, taskbar) give the root pane's origin in
/// pixels but its size in DIP. Only repair it when the physical frame or a
/// child HWND independently confirms both dimensions and the same origin.
pub(crate) fn correct_host_bounds(raw: &mut [RawPart], frame: Rect, children: &[Zone], scale: u32) {
    if scale <= 100 {
        return;
    }
    let matches = |logical: u32, physical: u32| {
        (u64::from(logical) * u64::from(scale)).abs_diff(u64::from(physical) * 100) <= 100
    };
    for part in raw {
        let r = part.rect;
        if part.parent.is_some() || part.control != 50_033 || r.is_empty() || part.skip {
            continue;
        }
        if let Some(host) = std::iter::once(frame)
            .chain(children.iter().map(|z| z.rect))
            .find(|h| {
                h.left == r.left
                    && h.top == r.top
                    && matches(r.width(), h.width())
                    && matches(r.height(), h.height())
            })
        {
            part.rect = host;
        }
    }
}

/// ARIA roles the zone probe tells apart, by number (index + 1). The probe writes only the
/// number: 0 for no role, 255 for one outside this list.
#[cfg(test)]
pub(crate) const PROBE_ROLES: [&str; 24] = [
    "article",
    "group",
    "generic",
    "region",
    "main",
    "navigation",
    "banner",
    "complementary",
    "contentinfo",
    "feed",
    "figure",
    "link",
    "button",
    "img",
    "image",
    "video",
    "list",
    "listitem",
    "heading",
    "paragraph",
    "presentation",
    "none",
    "tablist",
    "tab",
];

/// One element of [`Client::probe_parts`]: numbers only, never a name or value.
#[cfg(test)]
pub(crate) struct ProbePart {
    pub parent: Option<usize>,
    pub control: u16,
    pub rect: Rect,
    pub offscreen: bool,
    pub is_control: bool,
    pub focusable: bool,
    pub landmark: i32,
    /// Index + 1 in [`PROBE_ROLES`], 0 for none, 255 for another role.
    pub role: u8,
}

#[cfg(test)]
impl Client {
    /// The whole cached subtree of `hwnd` with the group view the browser reads use, plus
    /// the property that tells a Group from a layout wrapper, for the zone probe. No cap
    /// on offscreen parts, a 2 s time-out.
    pub(crate) fn probe_parts(&self, hwnd: HWND) -> windows::core::Result<Vec<ProbePart>> {
        use windows::Win32::UI::Accessibility::{
            UIA_AriaRolePropertyId, UIA_IsKeyboardFocusablePropertyId, UIA_LandmarkTypePropertyId,
        };
        self.set_timeout_ms(2_000);
        // SAFETY: plain COM calls on the MTA thread that made the client; cached reads only.
        unsafe {
            let cache = self.page_cache.Clone()?;
            cache.AddProperty(UIA_IsKeyboardFocusablePropertyId)?;
            cache.AddProperty(UIA_AriaRolePropertyId)?;
            cache.AddProperty(UIA_LandmarkTypePropertyId)?;
            let root = self.uia.ElementFromHandleBuildCache(hwnd, &cache)?;
            let mut out = Vec::new();
            let mut stack = Vec::new();
            if let Some(c) = cached_children(&root) {
                stack.push((c, None));
            }
            while let Some((cursor, parent)) = stack.last_mut() {
                let Some(next) = cursor.next() else {
                    stack.pop();
                    continue;
                };
                let parent = *parent;
                let Some(elem) = next else { continue };
                if out.len() >= 50_000 {
                    break;
                }
                let control = elem
                    .CachedControlType()
                    .map_or(0, |c| u16::try_from(c.0).unwrap_or(0));
                let rect = elem
                    .CachedBoundingRectangle()
                    .map_or(Rect::default(), |r| Rect {
                        left: r.left,
                        top: r.top,
                        right: r.right,
                        bottom: r.bottom,
                    });
                let flag =
                    |b: windows::core::Result<windows::core::BOOL>| b.is_ok_and(|b| b.as_bool());
                let role = match elem.CachedAriaRole() {
                    Ok(s) if s.is_empty() => 0,
                    Ok(s) => {
                        let s = s.to_string().to_ascii_lowercase();
                        PROBE_ROLES
                            .iter()
                            .position(|r| *r == s)
                            .map_or(255, |i| i as u8 + 1)
                    }
                    Err(_) => 0,
                };
                let landmark = elem
                    .GetCachedPropertyValue(UIA_LandmarkTypePropertyId)
                    .ok()
                    .and_then(|v| i32::try_from(&v).ok())
                    .unwrap_or(0);
                let idx = out.len();
                out.push(ProbePart {
                    parent,
                    control,
                    rect,
                    offscreen: flag(elem.CachedIsOffscreen()),
                    is_control: flag(elem.CachedIsControlElement()),
                    focusable: flag(elem.CachedIsKeyboardFocusable()),
                    landmark,
                    role,
                });
                if let Some(c) = cached_children(&elem) {
                    stack.push((c, Some(idx)));
                }
            }
            Ok(out)
        }
    }

    /// How long one read of `hwnd` takes with the browser group view, without and with
    /// the control-element property, in `rounds` interleaved pairs, in microseconds, for
    /// the zone probe.
    pub(crate) fn probe_read_times(&self, hwnd: HWND, rounds: usize) -> (Vec<u128>, Vec<u128>) {
        self.set_timeout_ms(2_000);
        let with_control_view = &self.page_cache;
        let time = |cache: &IUIAutomationCacheRequest| {
            let start = Instant::now();
            // SAFETY: as above; the element is dropped at once.
            let ok = unsafe { self.uia.ElementFromHandleBuildCache(hwnd, cache) }.is_ok();
            ok.then(|| start.elapsed().as_micros())
        };
        let (mut base, mut view) = (Vec::new(), Vec::new());
        for i in 0..rounds {
            // Alternate which goes first so neither always reads a warm provider.
            let (a, b) = if i % 2 == 0 {
                (time(&self.group_cache), time(with_control_view))
            } else {
                let b = time(with_control_view);
                (time(&self.group_cache), b)
            };
            base.extend(a);
            view.extend(b);
        }
        (base, view)
    }
}

/// One array per active depth. Fetch each sibling only when DFS reaches it.
fn cached_children(
    elem: &IUIAutomationElement,
) -> Option<impl ExactSizeIterator<Item = Option<IUIAutomationElement>> + use<>> {
    // SAFETY: reads cached children from the in-process snapshot on the same MTA thread.
    let children = unsafe { elem.GetCachedChildren() }.ok()?;
    // SAFETY: a cached read of the array the call above returned, on the same thread.
    let len = unsafe { children.Length() }.ok()?;
    Some((0..len).map(move |i| {
        // SAFETY: `i` is in `0..len`.
        unsafe { children.GetElement(i) }.ok()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures::rect;
    use snip_geometry::{ITEM_GROUP, ZoneKind};

    #[test]
    fn remaining_timeout_ms_uses_remaining_budget_and_rejects_expired_deadline() {
        let t0 = Instant::now();
        let deadline = t0 + DEADLINE;
        assert_eq!(remaining_timeout_ms(t0, deadline), Some(150));
        assert_eq!(
            remaining_timeout_ms(t0 + Duration::from_micros(50), deadline),
            Some(150)
        );
        assert_eq!(
            remaining_timeout_ms(t0 + Duration::from_millis(140), deadline),
            Some(10)
        );
        assert_eq!(
            remaining_timeout_ms(
                t0 + Duration::from_millis(149) + Duration::from_micros(500),
                deadline
            ),
            Some(1)
        );
        assert_eq!(remaining_timeout_ms(deadline, deadline), None);
        assert_eq!(
            remaining_timeout_ms(deadline + Duration::from_millis(5), deadline),
            None
        );
        // Capped at DEADLINE even if caller passed a longer window.
        assert_eq!(
            remaining_timeout_ms(t0, t0 + Duration::from_secs(1)),
            Some(150)
        );
    }

    #[test]
    fn timeout_cache_updates_only_when_both_setters_succeed_and_retries_after_failure() {
        let cache = TimeoutCache::new();
        let apply = |ms, connection, transaction| {
            let mut conn_calls = Vec::new();
            let mut trans_calls = Vec::new();
            cache.apply(
                ms,
                |value| {
                    conn_calls.push(value);
                    connection
                },
                |value| {
                    trans_calls.push(value);
                    transaction
                },
            );
            assert_eq!(
                conn_calls, trans_calls,
                "both setters must run together at {ms} ms"
            );
            conn_calls
        };

        // The second call at the same timeout must skip both setters.
        assert_eq!(apply(150, Ok(()), Ok(())), [150]);
        assert!(apply(150, Ok(()), Ok(())).is_empty());
        assert_eq!(apply(10, Ok(()), Ok(())), [10]);

        // A failed transaction setter on restore forces a retry before caching again.
        assert_eq!(apply(150, Ok(()), Err(())), [150]);
        assert_eq!(apply(150, Ok(()), Ok(())), [150]);
        assert!(apply(150, Ok(()), Ok(())).is_empty());

        // A partial shrink invalidates the old value too, so both setters restore it.
        assert_eq!(apply(10, Ok(()), Err(())), [10]);
        assert_eq!(apply(150, Ok(()), Ok(())), [150]);

        // A failed connection setter must still try the transaction setter and retry both.
        assert_eq!(apply(20, Err(()), Ok(())), [20]);
        assert_eq!(apply(20, Ok(()), Ok(())), [20]);
    }

    #[test]
    fn wide_walk_bounds_fetches_even_when_most_siblings_are_offscreen() {
        for visible in [true, false] {
            let fetched = Cell::new(0);
            let children = |&id: &i32| {
                (id == 0).then(|| {
                    (1..20_001).map(|i| {
                        fetched.set(fetched.get() + 1);
                        Some(i)
                    })
                })
            };
            let read = |&i: &i32, _| {
                if visible || i % 100 == 0 {
                    ReadPart::Visible(i as u16, Rect::default())
                } else {
                    ReadPart::Skip
                }
            };
            let snapshot = walk(&0, None, children, read, |_| false, || false).unwrap();
            assert!(
                snapshot
                    .parts
                    .iter()
                    .enumerate()
                    .all(|(i, part)| usize::from(part.control)
                        == (i + 1) * if visible { 1 } else { 100 })
            );
            assert!(snapshot.truncated);
            assert_eq!(snapshot.parts.len(), if visible { 4000 } else { 80 });
            assert_eq!(fetched.get(), if visible { 4000 } else { 8000 });
            fetched.set(0);
            let mut checks = 0;
            let late = walk(
                &0,
                None,
                children,
                read,
                |_| false,
                || {
                    checks += 1;
                    checks == 2
                },
            );
            assert!(matches!(late, Err(ReadError::TimedOut)));
            assert_eq!(fetched.get(), CLOCK_BATCH);
        }
    }

    #[test]
    fn an_offscreen_body_with_content_on_screen_is_kept_as_structure() {
        // A page whose body is one viewport tall, scrolled: Chromium calls the body
        // offscreen while its content shows. The body stays as a wrapper without bounds,
        // its offscreen children go, and peeking spends visits.
        let kids = |&id: &i32| match id {
            0 => Some(vec![Some(1)].into_iter()),
            1 => Some(vec![Some(2), Some(3)].into_iter()),
            3 => Some(vec![Some(4)].into_iter()),
            _ => Some(Vec::new().into_iter()),
        };
        let offscreen = |id: i32| matches!(id, 1 | 2);
        let read = |&id: &i32, check_offscreen: bool| {
            if !offscreen(id) {
                ReadPart::Visible(50_026, rect(0, 0, 100, 100))
            } else if check_offscreen {
                ReadPart::OffscreenGroup
            } else {
                ReadPart::Skip
            }
        };
        let on_screen = |&id: &i32| !offscreen(id);
        let snapshot = walk(&0, None, kids, read, on_screen, || false).unwrap();
        let parts: Vec<_> = snapshot
            .parts
            .iter()
            .map(|p| (p.parent, p.control, p.rect.is_empty()))
            .collect();
        assert_eq!(
            parts,
            [
                (None, 0, true),
                (Some(0), 50_026, false),
                (Some(1), 50_026, false)
            ]
        );
        // Deeper down, under an ordinary Group, nothing is looked at.
        let deep = |&id: &i32| match id {
            0 => Some(vec![Some(5)].into_iter()),
            5 => Some(vec![Some(1)].into_iter()),
            _ => kids(&id),
        };
        let deep = walk(&0, None, deep, read, on_screen, || false).unwrap();
        assert_eq!(deep.parts.len(), 1);
        // Without the peek the whole page is gone.
        let no_peek = |&id: &i32, _| {
            if !offscreen(id) {
                ReadPart::Visible(50_026, rect(0, 0, 100, 100))
            } else {
                ReadPart::Skip
            }
        };
        let none = walk(&0, None, kids, no_peek, |_| false, || false).unwrap();
        assert!(none.parts.is_empty());
    }

    #[test]
    fn looks_into_offscreen_groups_spend_visits_and_stop_at_their_allowance() {
        // Every child of the root is an offscreen Group with `k` offscreen children: the
        // walk looks at PEEKS of those in all, then passes the rest over at a visit each.
        for k in [1, 15, 16, 40] {
            for groups in [1_000, 100_000] {
                let reads = Cell::new(0usize);
                let looked = Cell::new(0usize);
                let checks = Cell::new(0usize);
                let result = walk(
                    &0usize,
                    None,
                    |&i: &usize| Some((0..if i == 0 { groups } else { k }).map(|n| Some(n + 1))),
                    |_, check_offscreen| {
                        reads.set(reads.get() + 1);
                        if check_offscreen {
                            ReadPart::OffscreenGroup
                        } else {
                            ReadPart::Skip
                        }
                    },
                    |_| {
                        looked.set(looked.get() + 1);
                        false
                    },
                    || {
                        checks.set(checks.get() + 1);
                        false
                    },
                )
                .unwrap();
                let visits = reads.get() + looked.get();
                assert_eq!(looked.get(), PEEKS, "{groups} of {k}");
                assert_eq!(visits, (groups + PEEKS).min(MAX_VISITS), "{groups} of {k}");
                assert_eq!(result.truncated, groups + PEEKS > MAX_VISITS);
                // One look can put a check off, never leave one out.
                assert!(
                    checks.get() >= visits / (CLOCK_BATCH + PEEK),
                    "{groups} of {k}: {} checks for {visits} visits",
                    checks.get()
                );
            }
        }
    }

    #[test]
    fn exact_cap_is_complete_but_failed_fetches_still_spend_visits() {
        for (len, failed) in [(MAX_ELEMENTS, false), (100_000, true)] {
            let count = Cell::new(0);
            let result = walk(
                &0,
                None,
                |&id| {
                    (id == 0).then(|| {
                        (1..len + 1).map(|id| {
                            count.set(count.get() + 1);
                            (!failed).then_some(id)
                        })
                    })
                },
                |_, _| ReadPart::Visible(1, Rect::default()),
                |_| false,
                || false,
            )
            .unwrap();
            assert_eq!(result.truncated, failed);
            assert_eq!(
                count.get(),
                if failed {
                    MAX_VISITS
                } else {
                    MAX_ELEMENTS as usize
                }
            );
        }
    }

    #[test]
    fn a_delivered_page_cannot_exhaust_the_browser_walk_before_the_tabs() {
        // As in Edge, the tab strip follows the page in tree order. A pane
        // at the root may still have its bounds corrected, and a wrapper
        // with no bounds must still pass through to its children.
        let page = rect(0, 80, 1200, 900);
        let strip = Rect {
            top: 0,
            bottom: 40,
            ..page
        };
        let children = |&id: &i32| {
            let ids = match id {
                0 => 1..2,
                1 => 2..4,
                2 => 5..5 + MAX_ELEMENTS,
                3 => 4..5,
                _ => return None,
            };
            Some(ids.map(Some))
        };
        let read = |&id: &i32, _| {
            let (c, r) = match id {
                1 => (50_033, page),
                2 => (50_030, page),
                3 => (50_033, Rect::default()),
                4 => (50_018, strip),
                _ => (50_026, page),
            };
            ReadPart::Visible(c, r)
        };
        let full = walk(&0, None, children, read, |_| false, || false)
            .unwrap()
            .parts;
        assert_eq!(full.len(), MAX_ELEMENTS as usize);
        assert_eq!(full.last().unwrap().control, 50_026);
        let browser = walk(&0, Some(page), children, read, |_| false, || false).unwrap();
        assert!(!browser.truncated);
        let browser = browser.parts;
        assert_eq!(browser.len(), 4);
        assert_eq!(browser[3].rect, strip);
        assert_eq!(browser[3].parent, Some(2));
    }

    #[test]
    fn concurrent_workers_can_initialize_their_control_views() {
        let start = std::sync::Barrier::new(4);
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    snip_win::with_mta(|| {
                        start.wait();
                        Client::new().unwrap();
                    });
                });
            }
        });
    }

    #[test]
    fn only_grouped_actions_in_the_same_header_count_towards_a_menu() {
        let part = |depth, control, rect| Zone {
            depth,
            raw_depth: depth,
            control,
            rect,
            kind: ZoneKind::Part,
        };
        let doc = part(1, 50_030, rect(0, 0, 800, 600));
        let strip = part(2, 50_026, rect(0, 0, 800, 60));
        let title = part(3, LAYOUT_GROUP, rect(0, 20, 400, 40));
        let icon = part(4, 50_006, rect(0, 20, 20, 40));
        let name = part(4, 50_005, rect(30, 20, 180, 40));
        let list = part(3, 50_008, rect(420, 0, 800, 60));
        let actions = part(4, 50_026, list.rect);
        let button = part(5, 50_000, rect(440, 20, 540, 40));
        let link = part(5, 50_005, rect(550, 20, 640, 40));
        let last = part(5, 50_005, rect(660, 20, 740, 40));
        let menu = [
            doc, strip, title, icon, name, list, actions, button, link, last,
        ];
        let kept = |mut parts: Vec<Zone>, children: &[Zone]| {
            filter_web_groups(&mut parts, children, 100);
            parts.iter().any(|z| z.rect == title.rect)
        };
        assert!(kept(menu.to_vec(), &[]));
        for (index, replacement) in [
            (1, part(2, 50_026, rect(0, 0, 800, 160))),
            (1, part(2, ITEM_GROUP, strip.rect)),
            (2, part(3, 50_026, title.rect)),
            (3, part(4, 50_005, icon.rect)),
            (4, part(4, 50_020, name.rect)),
            (5, part(2, 50_008, list.rect)),
            (9, part(4, 50_005, last.rect)),
            (9, part(5, 50_020, last.rect)),
            (9, part(5, 50_005, rect(660, 42, 740, 60))),
            (9, part(5, 50_005, rect(660, 0, 740, 20))),
        ] {
            let mut parts = menu;
            parts[index] = replacement;
            assert!(!kept(parts.to_vec(), &[]), "{replacement:?}");
        }
        // Put all the actions inside the title so even a preceding sibling
        // would pass the link count if mistaken for its parent.
        let inside = [
            icon,
            name,
            part(4, 50_026, rect(190, 20, 400, 40)),
            part(5, 50_005, rect(200, 20, 250, 40)),
            part(5, 50_005, rect(260, 20, 310, 40)),
            part(5, 50_005, rect(320, 20, 380, 40)),
        ];
        let scale = ZoneScale::new(100);
        assert!(icon_row(&strip, &title, &inside, scale));
        let sibling = part(3, LAYOUT_GROUP, rect(20, 0, 120, 18));
        assert!(!icon_row(&sibling, &title, &inside, scale));
        let mut parts = menu.to_vec();
        parts.splice(9..9, [part(5, 50_020, rect(550, 20, 580, 40)); 12]);
        assert!(!kept(parts, &[]));
        let badge = Zone {
            kind: ZoneKind::Child,
            ..part(1, 0, rect(300, 30, 350, 50))
        };
        assert!(!kept(menu.to_vec(), &[badge]));
    }

    #[test]
    fn a_label_and_a_narrow_input_keep_one_compact_field_on_the_wheel() {
        let part = |depth, control, rect| Zone {
            depth,
            raw_depth: depth,
            control,
            rect,
            kind: ZoneKind::Part,
        };
        let page = part(1, 50_030, rect(0, 0, 800, 600));
        let form = part(2, LAYOUT_GROUP, rect(40, 100, 760, 580));
        let row = part(3, LAYOUT_GROUP, rect(40, 200, 760, 238));
        let label = part(4, 50_020, rect(50, 210, 135, 229));
        let caret = part(4, 50_003, rect(268, 207, 274, 231));
        let field = [page, form, row, label, caret];
        let keep = |mut parts: Vec<Zone>, children: &[Zone]| {
            filter_web_groups(&mut parts, children, 100);
            parts
        };
        let mut marked = field;
        marked[2] = row.as_field_row();
        assert_eq!(keep(field.to_vec(), &[]), marked);
        let mut edit = field;
        edit[4].control = 50_004;
        assert_eq!(keep(edit.to_vec(), &[])[2], row.as_field_row());

        // A nearby edit may win the original gap walk. A field hint
        // belongs only where the existing levels can nest around it.
        let edit = part(3, 50_004, rect(260, 154, 500, 192));
        let mut nearby = field.to_vec();
        nearby.insert(2, edit);
        let tree = snip_geometry::ZoneTree::new(page.rect, keep(nearby, &[]));
        let at = |x, y| {
            let mut chain = tree.chain(snip_geometry::Point { x, y });
            snip_geometry::ZoneLevel::default()
                .build(&mut chain, ZoneScale::new(100))
                .unwrap()
                .rect
        };
        assert_eq!(at(300, 201), edit.rect);
        assert_eq!(at(200, 201), row.rect);
        assert_eq!(at(55, 215), row.rect);
        assert_eq!(at(200, 242), form.rect);
        assert!(!tree.snap_targets().any(|r| r == row.rect));
        // A cover can leave the right side of the form and the bottom
        // of the field. Keep the form's existing visible piece.
        let mut cut = tree.chain(snip_geometry::Point { x: 200, y: 205 });
        for z in &mut cut {
            if z.rect == row.rect {
                z.rect.top += 2;
            } else {
                z.rect.left = 100;
            }
        }
        let pick = snip_geometry::ZoneLevel::default()
            .build(&mut cut, ZoneScale::new(100))
            .unwrap();
        assert_eq!(
            pick.rect,
            Rect {
                left: 100,
                ..form.rect
            }
        );
        let mut nested = field;
        nested[3].depth += 1;
        nested[4].depth += 1;
        let mut wrapped = nested.to_vec();
        wrapped.insert(3, part(4, LAYOUT_GROUP, rect(42, 201, 736, 237)));
        nested[2] = row.as_field_row();
        assert_eq!(keep(wrapped, &[]), nested);

        // A text line, a full-sized field or another action in the row
        // does not need an extra level. A crossing window takes priority.
        for other in [
            part(4, 50_020, caret.rect),
            part(4, 50_000, caret.rect),
            part(4, 50_003, rect(268, 207, 520, 231)),
            part(4, 50_003, rect(268, 200, 274, 212)),
            part(3, 50_003, caret.rect),
        ] {
            let mut parts = field;
            parts[4] = other;
            assert!(!keep(parts.to_vec(), &[]).iter().any(|z| z.rect == row.rect));
        }
        let flat = part(3, LAYOUT_GROUP, rect(40, 200, 760, 222));
        let stripe = [
            page,
            form,
            flat,
            part(4, 50_020, rect(50, 201, 140, 220)),
            part(4, 50_004, rect(270, 205, 530, 216)),
        ];
        assert!(
            !keep(stripe.to_vec(), &[])
                .iter()
                .any(|z| z.rect == flat.rect)
        );
        let mut actions = field.to_vec();
        actions.push(part(4, 50_005, rect(570, 207, 670, 232)));
        assert!(!keep(actions, &[]).iter().any(|z| z.rect == row.rect));
        let crossing = Zone {
            kind: ZoneKind::Child,
            ..part(1, 0, rect(330, 170, 390, 212))
        };
        assert!(
            !keep(field.to_vec(), &[crossing])
                .iter()
                .any(|z| z.rect == row.rect)
        );
    }

    #[test]
    fn web_cards_survive_without_label_wrappers_or_lost_buttons() {
        let part = |depth, control, width, height| Zone {
            rect: rect(0, 0, width, height),
            depth,
            raw_depth: 0,
            control,
            kind: ZoneKind::Part,
        };
        let document = part(2, 50_030, 1887, 1394);
        let card = part(3, 50_026, 427, 189);
        let label = part(4, 50_026, 379, 44);
        let button = part(5, 50_000, 131, 43);
        let toolbar = part(2, 50_026, 1600, 48);
        let mut parts = vec![document, card, label, button, toolbar];
        filter_web_groups(&mut parts, &[], 150);
        assert_eq!(parts, [document, card, button, toolbar]);
    }

    #[test]
    fn posts_and_layout_wrappers_stay_marked_only_inside_a_document() {
        let part = |depth, control, width, height| Zone {
            rect: rect(0, 0, width, height),
            depth,
            raw_depth: 0,
            control,
            kind: ZoneKind::Part,
        };
        let bar = part(1, LAYOUT_GROUP, 1600, 120);
        let document = part(1, 50_030, 1600, 900);
        let wrapper = part(2, LAYOUT_GROUP, 1600, 900);
        let post = part(3, ITEM_GROUP, 600, 300);
        let line = part(4, LAYOUT_GROUP, 500, 20);
        let after = part(1, ITEM_GROUP, 300, 300);
        let mut parts = vec![bar, document, wrapper, post, line, after];
        filter_web_groups(&mut parts, &[], 100);
        let plain = |z: Zone| Zone {
            control: 50_026,
            ..z
        };
        assert_eq!(parts, [plain(bar), document, wrapper, post, plain(after)]);
    }

    #[test]
    fn corrects_only_a_root_pane_with_a_matching_physical_surface() {
        let host = rect(-1900, 317, -184, 1253);
        let logical = Rect {
            right: -756,
            bottom: 941,
            ..host
        };
        let body = Rect { top: 377, ..host };
        let pane = RawPart {
            rect: logical,
            parent: None,
            control: 50_033,
            skip: false,
        };
        let content = RawPart {
            rect: body,
            parent: Some(0),
            control: 50_025,
            skip: false,
        };
        let child = Zone {
            rect: host,
            kind: ZoneKind::Child,
            depth: 1,
            raw_depth: 0,
            control: 0,
        };
        let frame = rect(-1910, 316, -174, 1263);
        let mut raw = [pane, content];
        correct_host_bounds(&mut raw, frame, &[child], 150);
        assert_eq!(
            clip_parts_to_ancestors(frame, &raw, ZoneScale::new(150))[1].rect,
            body
        );
        for (root, scale) in [
            (pane, 125),
            (
                RawPart {
                    control: 50_008,
                    ..pane
                },
                150,
            ),
            (
                RawPart {
                    parent: Some(0),
                    ..pane
                },
                150,
            ),
        ] {
            let mut raw = [root, content];
            correct_host_bounds(&mut raw, frame, &[child], scale);
            assert_eq!(raw[0].rect, logical);
        }
        let mut raw = [pane, content];
        correct_host_bounds(&mut raw, frame, &[], 150);
        assert_eq!(raw[0].rect, logical);
    }

    #[test]
    fn offscreen_elements_are_read_once_per_visit() {
        let reads = Cell::new(0usize);
        let result = walk(
            &0usize,
            None,
            |&id: &usize| {
                if id == 0 {
                    Some((1usize..201).map(Some))
                } else {
                    Some((0usize..0).map(Some))
                }
            },
            |_elem, check_offscreen| {
                reads.set(reads.get() + 1);
                if check_offscreen {
                    ReadPart::OffscreenGroup
                } else {
                    ReadPart::Skip
                }
            },
            |_| false,
            || false,
        )
        .unwrap();
        assert!(result.parts.is_empty());
        assert_eq!(reads.get(), 200);
    }
}
