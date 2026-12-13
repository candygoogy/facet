//! One UI Automation snapshot of a window: the bounds of its parts, for zones.
//!
//! Only `BoundingRectangle`, `ControlType` and `IsOffscreen` are read, in one cross-process
//! call (`ElementFromHandleBuildCache` with `TreeScope_Subtree`); never names or values.
//! Walking the cached tree preserves exact parent-child links so every part is clipped to
//! every ancestor's bounding rectangle.

use std::time::{Duration, Instant};

use snip_geometry::{RawPart, Rect, Zone, clip_parts_to_ancestors};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::UI::Accessibility::{
    AutomationElementMode_None, CUIAutomation8, IUIAutomation, IUIAutomation2,
    IUIAutomationCacheRequest, IUIAutomationElement, TreeScope_Subtree,
    UIA_BoundingRectanglePropertyId, UIA_ControlTypePropertyId, UIA_GroupControlTypeId,
    UIA_IsOffscreenPropertyId, UIA_ToolBarControlTypeId, UIA_ToolTipControlTypeId,
};
use windows::core::Interface;

/// The longest a snapshot may take; a later one is dropped, and the window keeps its
/// child-window zones.
pub const DEADLINE: Duration = Duration::from_millis(150);

/// At most this many elements are read from one snapshot.
pub const MAX_ELEMENTS: i32 = 4000;

/// The smallest part offered, in pixels on each side.
pub const MIN_PART_PX: u32 = snip_geometry::MIN_ZONE_SIDE_PX;

/// A UI Automation client, made once on a thread in COM's multithreaded apartment and used
/// only there.
pub(crate) struct Client {
    uia: IUIAutomation,
    cache: IUIAutomationCacheRequest,
    group_cache: IUIAutomationCacheRequest,
}

impl Client {
    /// Makes the client, with its time-outs at [`DEADLINE`] where Windows offers them
    /// (`IUIAutomation2`, Windows 8 and later). Call it on a thread inside COM.
    pub(crate) fn new() -> windows::core::Result<Client> {
        let ms = DEADLINE.as_millis() as u32;
        // SAFETY: plain COM calls on this thread, which is in COM's multithreaded apartment.
        unsafe {
            let uia: IUIAutomation = CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)?;
            if let Ok(uia2) = uia.cast::<IUIAutomation2>() {
                let _ = uia2.SetConnectionTimeout(ms);
                let _ = uia2.SetTransactionTimeout(ms);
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
                uia,
                cache,
                group_cache,
            })
        }
    }

    /// The parts of top-level window `hwnd` clipped to every UIA ancestor's rect and to
    /// `clip` (the window's visible frame clipped to the screen), on screen and passing
    /// [`snip_geometry::zone_large_enough`], in pre-order (a later sibling is on top of an
    /// earlier one it overlaps). `None` when the application does not answer, or not within
    /// [`DEADLINE`].
    pub(crate) fn snapshot(
        &self,
        hwnd: HWND,
        clip: Rect,
        children: &[Zone],
        scale: u32,
        include_groups: bool,
    ) -> Option<Vec<Zone>> {
        let cache = if include_groups {
            &self.group_cache
        } else {
            &self.cache
        };
        let mut raw = self.raw_parts(hwnd, cache)?;
        correct_host_bounds(&mut raw, clip, children, scale);
        let mut parts = clip_parts_to_ancestors(clip, &raw);
        if include_groups {
            filter_web_groups(&mut parts, scale);
        }
        Some(parts)
    }

    /// The bounding rectangles of window `hwnd`'s parts as the application gives them (on
    /// screen, tooltips left out; the window's own element is not among them), unclipped,
    /// for [`crate::windows`] to find what a window with a clear margin shows. `None` as
    /// for [`Client::snapshot`].
    pub(crate) fn part_rects(&self, hwnd: HWND) -> Option<impl Iterator<Item = Rect>> {
        Some(
            self.raw_parts(hwnd, &self.cache)?
                .into_iter()
                .map(|p| p.rect),
        )
    }

    /// The parts of `hwnd` in pre-order with their parents, unclipped.
    fn raw_parts(&self, hwnd: HWND, cache: &IUIAutomationCacheRequest) -> Option<Vec<RawPart>> {
        let start = Instant::now();
        // SAFETY: plain COM call on the thread that made the client; the handle is only
        // passed on, and a closed window makes the call fail.
        let root = unsafe { self.uia.ElementFromHandleBuildCache(hwnd, cache) }.ok()?;
        if start.elapsed() > DEADLINE {
            return None;
        }
        Some(walk(&root))
    }
}

/// The parts under `root`'s cached subtree in pre-order with their parents, at most
/// [`MAX_ELEMENTS`]; offscreen parts and tooltips are left out with their subtrees.
fn walk(root: &IUIAutomationElement) -> Vec<RawPart> {
    let max_elements = usize::try_from(MAX_ELEMENTS).unwrap_or(0);
    let mut raw: Vec<RawPart> = Vec::new();
    let mut stack: Vec<(IUIAutomationElement, Option<usize>)> = Vec::new();
    push_cached_children(root, None, &mut stack);
    while let Some((elem, parent)) = stack.pop() {
        if raw.len() >= max_elements {
            break;
        }
        // Each cached read is a call of a few hundred nanoseconds: read what leaves a
        // part out first, and its rectangle only once it stays.
        // SAFETY: cached reads stay in this process on the same MTA thread.
        if unsafe { elem.CachedIsOffscreen() }.is_ok_and(|b| b.as_bool()) {
            continue;
        }
        // SAFETY: as above.
        let control = unsafe { elem.CachedControlType() };
        if control
            .as_ref()
            .is_ok_and(|c| *c == UIA_ToolTipControlTypeId)
        {
            continue;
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
        let idx = raw.len();
        raw.push(RawPart {
            rect,
            parent,
            control,
            skip: false,
        });
        if raw.len() < max_elements {
            push_cached_children(&elem, Some(idx), &mut stack);
        }
    }
    raw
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

/// Pushes `elem`'s cached children onto `stack` in reverse order so popping visits them in
/// UIA tree order (pre-order DFS, later siblings last).
fn push_cached_children(
    elem: &IUIAutomationElement,
    parent: Option<usize>,
    stack: &mut Vec<(IUIAutomationElement, Option<usize>)>,
) {
    // SAFETY: reads cached children from the in-process snapshot on the same MTA thread.
    let Ok(children) = (unsafe { elem.GetCachedChildren() }) else {
        return;
    };
    // SAFETY: a cached read of the array the call above returned, on the same thread.
    let Ok(len) = (unsafe { children.Length() }) else {
        return;
    };
    for i in (0..len).rev() {
        // SAFETY: `i` is in `0..len`.
        if let Ok(child) = unsafe { children.GetElement(i) } {
            stack.push((child, parent));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use snip_geometry::ZoneKind;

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
