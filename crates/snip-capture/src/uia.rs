//! One UI Automation snapshot of a window: the bounds of its parts, for zones.
//!
//! Only `BoundingRectangle`, `ControlType` and `IsOffscreen` are read, in one cross-process
//! call (`FindAllBuildCache`); never names or values.

use std::time::{Duration, Instant};

use snip_geometry::{Rect, Zone, ZoneKind};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::UI::Accessibility::{
    AutomationElementMode_None, CUIAutomation8, IUIAutomation, IUIAutomation2,
    IUIAutomationCacheRequest, IUIAutomationCondition, TreeScope_Descendants,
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
pub const MIN_PART_PX: u32 = 6;

/// A UI Automation client, made once on a thread in COM's multithreaded apartment and used
/// only there.
pub(crate) struct Client {
    uia: IUIAutomation,
    cache: IUIAutomationCacheRequest,
    view: IUIAutomationCondition,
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
            let cache = uia.CreateCacheRequest()?;
            cache.AddProperty(UIA_BoundingRectanglePropertyId)?;
            cache.AddProperty(UIA_ControlTypePropertyId)?;
            cache.AddProperty(UIA_IsOffscreenPropertyId)?;
            // Cached values only: no live references back into the application.
            cache.SetAutomationElementMode(AutomationElementMode_None)?;
            let view = uia.ControlViewCondition()?;
            Ok(Client { uia, cache, view })
        }
    }

    /// The parts of top-level window `hwnd` whose visible frame is `window`: on screen, at
    /// least [`MIN_PART_PX`] on each side, clipped to the window, in tree order (a later
    /// part is on top of an earlier one it overlaps). `None` when the application does not
    /// answer, or not within [`DEADLINE`].
    pub(crate) fn snapshot(&self, hwnd: HWND, window: Rect) -> Option<Vec<Zone>> {
        let start = Instant::now();
        // SAFETY: plain COM calls on the thread that made the client; the handle is only
        // passed on, and a closed window makes the calls fail.
        let all = unsafe {
            let root = self.uia.ElementFromHandle(hwnd).ok()?;
            root.FindAllBuildCache(TreeScope_Descendants, &self.view, &self.cache)
                .ok()?
        };
        if start.elapsed() > DEADLINE {
            return None;
        }
        // SAFETY: reads of the array the call above returned, on the same thread.
        let len = unsafe { all.Length() }.ok()?.min(MAX_ELEMENTS);
        let mut parts = Vec::with_capacity(usize::try_from(len).unwrap_or(0));
        for i in 0..len {
            // SAFETY: `i` is below the array's length; cached reads stay in this process.
            let (rect, offscreen, control) = unsafe {
                let Ok(e) = all.GetElement(i) else {
                    continue;
                };
                (
                    e.CachedBoundingRectangle(),
                    e.CachedIsOffscreen(),
                    e.CachedControlType(),
                )
            };
            if offscreen.is_ok_and(|b| b.as_bool())
                || control
                    .as_ref()
                    .is_ok_and(|c| *c == UIA_ToolTipControlTypeId)
            {
                continue;
            }
            // Only the type, for the breadcrumb's word: 0 (a plain "Part") when unread.
            let control = control.map_or(0, |c| u16::try_from(c.0).unwrap_or(0));
            let Ok(r) = rect else {
                continue;
            };
            let Some(rect) = (Rect {
                left: r.left,
                top: r.top,
                right: r.right,
                bottom: r.bottom,
            })
            .intersect(&window) else {
                continue;
            };
            if rect.width() >= MIN_PART_PX && rect.height() >= MIN_PART_PX {
                parts.push(Zone {
                    rect,
                    kind: ZoneKind::Part,
                    depth: 2,
                    control,
                });
            }
        }
        Some(parts)
    }
}
