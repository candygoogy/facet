//! One UI Automation snapshot of a window: the bounds of its parts, for zones.
//!
//! Only `BoundingRectangle`, `ControlType` and `IsOffscreen` are read, in one cross-process
//! call (`ElementFromHandleBuildCache` with `TreeScope_Subtree`); never names or values.
//! Walking the cached tree preserves exact parent-child links so every part is clipped to
//! every ancestor's bounding rectangle.

use std::cell::Cell;
use std::time::{Duration, Instant};

use snip_geometry::{RawPart, Rect, Zone, clip_parts_to_ancestors};
use windows::Win32::Foundation::{E_ACCESSDENIED, HWND};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::UI::Accessibility::{
    AutomationElementMode_None, CUIAutomation8, IUIAutomation, IUIAutomation2,
    IUIAutomationCacheRequest, IUIAutomationElement, TreeScope_Subtree,
    UIA_BoundingRectanglePropertyId, UIA_ControlTypePropertyId, UIA_E_ELEMENTNOTAVAILABLE,
    UIA_E_TIMEOUT, UIA_GroupControlTypeId, UIA_IsOffscreenPropertyId, UIA_ToolBarControlTypeId,
    UIA_ToolTipControlTypeId,
};
use windows::core::Interface;

/// The longest a snapshot may take; a later one is dropped, and the window keeps its
/// child-window zones.
pub const DEADLINE: Duration = Duration::from_millis(150);

/// At most this many raw parts are kept from one snapshot.
pub const MAX_ELEMENTS: i32 = 4000;

// Allow skipped siblings without letting a mostly offscreen list run unbounded.
const MAX_VISITS: usize = 2 * MAX_ELEMENTS as usize;
const CLOCK_BATCH: usize = 64;

pub(crate) struct Snapshot<T> {
    pub parts: Vec<T>,
    /// A budget stopped the walk. A short prefix is no evidence of a cold provider.
    pub truncated: bool,
}

/// The smallest part offered, in pixels on each side.
pub const MIN_PART_PX: u32 = snip_geometry::MIN_ZONE_SIDE_PX;

/// Which parts a snapshot needs. A browser upgrade already has the page.
pub(crate) enum View {
    Controls,
    Groups,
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
            let group = uia.CreatePropertyCondition(
                UIA_ControlTypePropertyId,
                &UIA_GroupControlTypeId.0.into(),
            )?;
            let toolbar = uia.CreatePropertyCondition(
                UIA_ControlTypePropertyId,
                &UIA_ToolBarControlTypeId.0.into(),
            )?;
            let extra = uia.CreateOrCondition(&group, &toolbar)?;
            group_cache.SetTreeFilter(&uia.CreateOrCondition(&view, &extra)?)?;
            Ok(Client {
                reads: None,
                uia,
                uia2,
                timeout_ms,
                cache,
                group_cache,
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
        let cache = if include_groups {
            &self.group_cache
        } else {
            &self.cache
        };
        let page = match view {
            View::Browser(bounds) => Some(bounds),
            _ => None,
        };
        let mut raw = self.raw_parts_until(hwnd, cache, page, deadline)?;
        correct_host_bounds(&mut raw.parts, clip, children, scale);
        let mut parts = clip_parts_to_ancestors(clip, &raw.parts);
        if include_groups {
            filter_web_groups(&mut parts, scale);
        }
        Ok(Snapshot {
            parts,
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
            walk(&root, page, cached_children, cached_part, || {
                Instant::now() >= deadline
            })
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

/// The parts under `root`'s cached subtree in pre-order with their parents, at most
/// [`MAX_ELEMENTS`]; offscreen parts and tooltips are left out with their subtrees.
fn walk<T, I: ExactSizeIterator<Item = Option<T>>>(
    root: &T,
    page: Option<Rect>,
    children: impl Fn(&T) -> Option<I>,
    read: impl Fn(&T) -> Option<(u16, Rect)>,
    mut expired: impl FnMut() -> bool,
) -> Result<Snapshot<RawPart>, ReadError> {
    if expired() {
        return Err(ReadError::TimedOut);
    }
    let mut raw = Vec::new();
    let mut stack = Vec::new();
    if let Some(cursor) = children(root) {
        stack.push((cursor, None));
    }
    let mut visits = 0usize;
    while let Some((cursor, parent)) = stack.last_mut() {
        if cursor.len() == 0 {
            stack.pop();
            continue;
        }
        if raw.len() >= MAX_ELEMENTS as usize || visits >= MAX_VISITS {
            break;
        }
        if visits != 0 && visits.is_multiple_of(CLOCK_BATCH) && expired() {
            return Err(ReadError::TimedOut);
        }
        visits += 1;
        // Failed GetElement calls and rejected elements both spend a visit.
        let Some(elem) = cursor.next().flatten() else {
            continue;
        };
        let parent = *parent;
        let Some((control, rect)) = read(&elem) else {
            continue;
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
            stack.push((cursor, Some(idx)));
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

fn cached_part(elem: &IUIAutomationElement) -> Option<(u16, Rect)> {
    // Each cached read is a call of a few hundred nanoseconds: read what leaves a
    // part out first, and its rectangle only once it stays.
    // SAFETY: cached reads stay in this process on the same MTA thread.
    if unsafe { elem.CachedIsOffscreen() }.is_ok_and(|b| b.as_bool()) {
        return None;
    }
    // SAFETY: as above.
    let control = unsafe { elem.CachedControlType() };
    if control
        .as_ref()
        .is_ok_and(|c| *c == UIA_ToolTipControlTypeId)
    {
        return None;
    }
    // Only the type, for the breadcrumb's word: 0 (a plain "Part") when unread.
    let control = control.map_or(0, |c| u16::try_from(c.0).unwrap_or(0));
    // SAFETY: as above.
    let rect = match unsafe { elem.CachedBoundingRectangle() } {
        Ok(r) => Rect {
            left: r.left,
            top: r.top,
            right: r.right,
            bottom: r.bottom,
        },
        Err(_) => Rect::default(),
    };
    Some((control, rect))
}

/// A div around a single line can span the whole card. Keep only substantial
/// groups (48 DIP each way) inside documents. Filter after clipping so the
/// wrapper still clips its contents and its buttons and labels stay reachable.
fn filter_web_groups(parts: &mut Vec<Zone>, scale: u32) {
    let min_side = (48 * scale).div_ceil(100);
    let mut document = None;
    parts.retain(|z| {
        if document.is_some_and(|depth| z.depth <= depth) {
            document = None;
        }
        if z.control == 50_030 && document.is_none() {
            document = Some(z.depth);
        }
        document.is_none() || z.control != 50_026 || z.rect.width().min(z.rect.height()) >= min_side
    });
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
    use snip_geometry::ZoneKind;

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
        let mut conn_calls = Vec::new();
        let mut trans_calls = Vec::new();

        // Initial apply sets both and caches 150 ms.
        cache.apply(
            150,
            |ms| -> Result<(), ()> {
                conn_calls.push(ms);
                Ok(())
            },
            |ms| -> Result<(), ()> {
                trans_calls.push(ms);
                Ok(())
            },
        );
        assert_eq!(conn_calls, [150]);
        assert_eq!(trans_calls, [150]);

        // Common path: cached 150 ms skips both COM setters.
        conn_calls.clear();
        trans_calls.clear();
        cache.apply(
            150,
            |ms| -> Result<(), ()> {
                conn_calls.push(ms);
                Ok(())
            },
            |ms| -> Result<(), ()> {
                trans_calls.push(ms);
                Ok(())
            },
        );
        assert!(conn_calls.is_empty());
        assert!(trans_calls.is_empty());

        // Shrink timeout to 10 ms for an embedded renderer: both succeed.
        cache.apply(
            10,
            |ms| -> Result<(), ()> {
                conn_calls.push(ms);
                Ok(())
            },
            |ms| -> Result<(), ()> {
                trans_calls.push(ms);
                Ok(())
            },
        );
        assert_eq!(conn_calls, [10]);
        assert_eq!(trans_calls, [10]);

        // Restore to 150 ms fails on SetTransactionTimeout: must NOT cache 150 ms.
        conn_calls.clear();
        trans_calls.clear();
        cache.apply(
            150,
            |ms| -> Result<(), ()> {
                conn_calls.push(ms);
                Ok(())
            },
            |ms| -> Result<(), ()> {
                trans_calls.push(ms);
                Err(())
            },
        );
        assert_eq!(conn_calls, [150]);
        assert_eq!(trans_calls, [150]);

        // Next 150 ms call must retry both setters instead of hitting a stale cache.
        conn_calls.clear();
        trans_calls.clear();
        cache.apply(
            150,
            |ms| -> Result<(), ()> {
                conn_calls.push(ms);
                Ok(())
            },
            |ms| -> Result<(), ()> {
                trans_calls.push(ms);
                Ok(())
            },
        );
        assert_eq!(conn_calls, [150]);
        assert_eq!(trans_calls, [150]);

        // Once both succeeded, subsequent 150 ms calls are cached again.
        conn_calls.clear();
        trans_calls.clear();
        cache.apply(
            150,
            |ms| -> Result<(), ()> {
                conn_calls.push(ms);
                Ok(())
            },
            |ms| -> Result<(), ()> {
                trans_calls.push(ms);
                Ok(())
            },
        );
        assert!(conn_calls.is_empty());
        assert!(trans_calls.is_empty());

        // Partial failure when shrinking (conn=10 ok, trans=10 err): cache must invalidate
        // so restoring back to 150 ms still resets conn back to 150.
        cache.apply(
            10,
            |ms| -> Result<(), ()> {
                conn_calls.push(ms);
                Ok(())
            },
            |ms| -> Result<(), ()> {
                trans_calls.push(ms);
                Err(())
            },
        );
        conn_calls.clear();
        trans_calls.clear();
        cache.apply(
            150,
            |ms| -> Result<(), ()> {
                conn_calls.push(ms);
                Ok(())
            },
            |ms| -> Result<(), ()> {
                trans_calls.push(ms);
                Ok(())
            },
        );
        assert_eq!(conn_calls, [150]);
        assert_eq!(trans_calls, [150]);

        // Failure on SetConnectionTimeout still attempts SetTransactionTimeout and invalidates.
        conn_calls.clear();
        trans_calls.clear();
        cache.apply(
            20,
            |ms| -> Result<(), ()> {
                conn_calls.push(ms);
                Err(())
            },
            |ms| -> Result<(), ()> {
                trans_calls.push(ms);
                Ok(())
            },
        );
        assert_eq!(conn_calls, [20]);
        assert_eq!(trans_calls, [20]);

        conn_calls.clear();
        trans_calls.clear();
        cache.apply(
            20,
            |ms| -> Result<(), ()> {
                conn_calls.push(ms);
                Ok(())
            },
            |ms| -> Result<(), ()> {
                trans_calls.push(ms);
                Ok(())
            },
        );
        assert_eq!(conn_calls, [20]);
        assert_eq!(trans_calls, [20]);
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
            let read = |&i: &i32| (visible || i % 100 == 0).then_some((i as u16, Rect::default()));
            let snapshot = walk(&0, None, children, read, || false).unwrap();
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
            let late = walk(&0, None, children, read, || {
                checks += 1;
                checks == 2
            });
            assert!(matches!(late, Err(ReadError::TimedOut)));
            assert_eq!(fetched.get(), CLOCK_BATCH);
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
                |_| Some((1, Rect::default())),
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
        let page = Rect {
            left: 0,
            top: 80,
            right: 1200,
            bottom: 900,
        };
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
        let read = |&id: &i32| {
            Some(match id {
                1 => (50_033, page),
                2 => (50_030, page),
                3 => (50_033, Rect::default()),
                4 => (50_018, strip),
                _ => (50_026, page),
            })
        };
        let full = walk(&0, None, children, read, || false).unwrap().parts;
        assert_eq!(full.len(), MAX_ELEMENTS as usize);
        assert_eq!(full.last().unwrap().control, 50_026);
        let browser = walk(&0, Some(page), children, read, || false).unwrap();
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
    fn web_cards_survive_without_label_wrappers_or_lost_buttons() {
        let part = |depth, control, width, height| Zone {
            rect: Rect {
                left: 0,
                top: 0,
                right: width,
                bottom: height,
            },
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
        filter_web_groups(&mut parts, 150);
        assert_eq!(parts, [document, card, button, toolbar]);
    }

    #[test]
    fn corrects_only_a_root_pane_with_a_matching_physical_surface() {
        let host = Rect {
            left: -1900,
            top: 317,
            right: -184,
            bottom: 1253,
        };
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
        let frame = Rect {
            left: -1910,
            top: 316,
            right: -174,
            bottom: 1263,
        };
        let mut raw = [pane, content];
        correct_host_bounds(&mut raw, frame, &[child], 150);
        assert_eq!(clip_parts_to_ancestors(frame, &raw)[1].rect, body);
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
}
