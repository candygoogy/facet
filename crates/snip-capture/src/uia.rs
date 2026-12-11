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
    UIA_BoundingRectanglePropertyId, UIA_ControlTypePropertyId, UIA_IsOffscreenPropertyId,
    UIA_ToolTipControlTypeId,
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
            let view = uia.ControlViewCondition()?;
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
            Ok(Client { uia, cache })
        }
    }

    /// The parts of top-level window `hwnd` clipped to every UIA ancestor's rect and to
    /// `clip` (the window's visible frame clipped to the screen), on screen and passing
    /// [`snip_geometry::zone_large_enough`], in pre-order (a later sibling is on top of an
    /// earlier one it overlaps). `None` when the application does not answer, or not within
    /// [`DEADLINE`].
    pub(crate) fn snapshot(&self, hwnd: HWND, clip: Rect) -> Option<Vec<Zone>> {
        let raw = self.raw_parts(hwnd)?;
        Some(clip_parts_to_ancestors(clip, &raw))
    }

    /// The bounding rectangles of window `hwnd`'s parts as the application gives them (on
    /// screen, tooltips left out; the window's own element is not among them), unclipped,
    /// for [`crate::windows`] to find what a window with a clear margin shows. `None` as
    /// for [`Client::snapshot`].
    pub(crate) fn part_rects(&self, hwnd: HWND) -> Option<Vec<Rect>> {
        Some(self.raw_parts(hwnd)?.iter().map(|p| p.rect).collect())
    }

    /// The parts of `hwnd` in pre-order with their parents, unclipped.
    fn raw_parts(&self, hwnd: HWND) -> Option<Vec<RawPart>> {
        let start = Instant::now();
        // SAFETY: plain COM call on the thread that made the client; the handle is only
        // passed on, and a closed window makes the call fail.
        let root = unsafe { self.uia.ElementFromHandleBuildCache(hwnd, &self.cache) }.ok()?;
        if start.elapsed() > DEADLINE {
            return None;
        }
        let max_elements = usize::try_from(MAX_ELEMENTS).unwrap_or(0);
        let mut raw: Vec<RawPart> = Vec::new();
        let mut stack: Vec<(IUIAutomationElement, Option<usize>)> = Vec::new();
        push_cached_children(&root, None, &mut stack);
        while let Some((elem, parent)) = stack.pop() {
            if raw.len() >= max_elements {
                break;
            }
            // SAFETY: cached reads stay in this process on the same MTA thread.
            let (rect, offscreen, control) = unsafe {
                (
                    elem.CachedBoundingRectangle(),
                    elem.CachedIsOffscreen(),
                    elem.CachedControlType(),
                )
            };
            let is_offscreen = offscreen.is_ok_and(|b| b.as_bool());
            let is_tooltip = control
                .as_ref()
                .is_ok_and(|c| *c == UIA_ToolTipControlTypeId);
            if is_offscreen || is_tooltip {
                continue;
            }
            // Only the type, for the breadcrumb's word: 0 (a plain "Part") when unread.
            let control = control.map_or(0, |c| u16::try_from(c.0).unwrap_or(0));
            let rect = match rect {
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
        Some(raw)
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
