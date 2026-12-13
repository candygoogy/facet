//! Window mode's look at what frameless popups show (the taskbar's overflow of hidden icons
//! and other Windows 11 XAML flyouts span a clear margin around their panel), off the open's
//! path: the overlay shows with each such window's own bounds, a thread asks UI Automation
//! what it shows ([`snip_capture::Hug`], up to 150 ms per window from other processes), and
//! the window is narrowed in the selection when the answer comes ([`WM_OVERLAY_HUGGED`]).

use std::sync::mpsc;

use snip_capture::{Hug, Hugged};
use snip_geometry::Outcome;
use tracing::{debug, warn};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

use super::{Overlay, State};

/// Posted to the first window by the look's thread once it has its answer
/// ([`State::take_hug`]).
pub(super) const WM_OVERLAY_HUGGED: u32 = WM_APP + 0x49;

impl Overlay {
    /// Starts the look `hug` for the session just shown, on a thread of its own; the
    /// windows it narrows are narrowed in the selection when it ends. Nothing without a
    /// session.
    pub(crate) fn hug_later(&mut self, hug: Hug) {
        let mut state = self.state.borrow_mut();
        let hwnd = state.windows.first().map(|w| w.hwnd.0 as isize);
        let test_mode = state.test_mode;
        let (Some(s), Some(hwnd)) = (state.session.as_mut(), hwnd) else {
            return;
        };
        let (tx, rx) = mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("snip-hug".into())
            .spawn(move || {
                let _ = tx.send(hug.run());
                if test_mode {
                    return;
                }
                // SAFETY: posting to a window of this process is allowed from any thread; to
                // a window destroyed since, the call fails harmlessly.
                let _ = unsafe {
                    PostMessageW(
                        Some(HWND(hwnd as *mut core::ffi::c_void)),
                        WM_OVERLAY_HUGGED,
                        WPARAM(0),
                        LPARAM(0),
                    )
                };
            });
        match spawned {
            Ok(_) => s.hug = Some(rx),
            Err(e) => warn!("overlay: the look at what popups show cannot start: {e}"),
        }
    }
}

impl State {
    /// The look started by [`Overlay::hug_later`] has ended ([`WM_OVERLAY_HUGGED`]): the
    /// windows it narrowed are narrowed in the session's selection, and the window under
    /// the pointer is drawn again if that changed it. An answer for a session that has
    /// ended is dropped with its channel.
    pub(super) fn take_hug(&mut self) {
        let Some(s) = &mut self.session else { return };
        let Some(Hugged(narrowed)) = s.hug.as_ref().and_then(|rx| rx.try_recv().ok()) else {
            return;
        };
        s.hug = None;
        debug!(
            narrowed = narrowed.len(),
            "overlay: popups narrowed to what they show"
        );
        let hover_changed = s.selection.narrow_windows(&narrowed);
        self.zones_windows_narrowed();
        if hover_changed {
            self.apply(Outcome::Redraw);
        }
    }
}
