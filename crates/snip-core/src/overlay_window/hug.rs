//! Window mode's look at what frameless popups show (the taskbar's overflow of hidden icons
//! and other Windows 11 XAML flyouts span a clear margin around their panel), off the open's
//! path: the overlay shows with each such window's own bounds, a thread asks UI Automation
//! what it shows ([`snip_capture::Hug`], up to 150 ms per window from other processes), and
//! the window is narrowed in the selection when the answer comes ([`WM_OVERLAY_HUGGED`]).
//! Shell band windows (the Search panel, Start, a jump list) are narrowed in the same
//! answer to the cards they show in the frozen picture, which the overlay reads back and
//! hands to the thread ([`State::poll_cards`]).

use std::sync::{Arc, mpsc};

use snip_capture::{Hug, Hugged, LumaGrid};
use snip_geometry::{Outcome, Zone, ZoneKind, ZoneScale, ZoneTree};
use tracing::{debug, warn};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

use super::{Overlay, State};

/// Posted to the first window by the look's thread once it has its answer
/// ([`State::take_hug`]).
pub(super) const WM_OVERLAY_HUGGED: u32 = WM_APP + 0x49;

pub(super) struct PopupLook {
    pub narrowed: Hugged,
    pub trees: Vec<(u64, ZoneTree)>,
}

impl From<Hugged> for PopupLook {
    fn from(narrowed: Hugged) -> Self {
        Self {
            narrowed,
            trees: Vec::new(),
        }
    }
}

impl Overlay {
    /// Starts the look `hug` for the session just shown, on a thread of its own; the
    /// windows it narrows are narrowed in the selection when it ends. Nothing without a
    /// session.
    pub(crate) fn hug_later(&mut self, hug: Hug) {
        let mut state = self.state.borrow_mut();
        let hwnd = state.windows.first().map(|w| w.hwnd.0 as isize);
        let test_mode = state.test_mode;
        let bounds = state.layout.virtual_bounds();
        let (Some(s), Some(hwnd)) = (state.session.as_mut(), hwnd) else {
            return;
        };
        let progress = s.zone_log.window.clone().unwrap_or_default();
        let failed = s.zone_log.wake_failed.clone();
        let (tx, rx) = mpsc::channel();
        let cards = hug.wants_picture().then(|| hug.clone());
        let wants = cards.is_some();
        let (picture_tx, picture_rx) = mpsc::channel::<Arc<LumaGrid>>();
        let spawned = std::thread::Builder::new()
            .name("snip-hug".into())
            .spawn(move || {
                let mut look = PopupLook::from(progress.narrow(hug));
                // No picture (a failed read, the session over): panels keep their boxes.
                if let Some(cards) = cards
                    && let Ok(grid) = picture_rx.recv()
                {
                    // A card found in the picture stands over UI Automation's look (the
                    // Search panel of ShellHost.exe has both) where it fits it.
                    for (id, parts) in
                        progress.read_cards(&mut look.narrowed, &cards, &grid, bounds)
                    {
                        let Some(&(_, window)) = look.narrowed.0.iter().find(|(w, _)| *w == id)
                        else {
                            continue;
                        };
                        let scale = ZoneScale::new(snip_win::scale_percent_of(window));
                        let zones = parts.into_iter().map(|rect| Zone {
                            rect,
                            kind: ZoneKind::Part,
                            depth: 1,
                            raw_depth: 0,
                            from: i32::MIN,
                            control: 0,
                        });
                        look.trees
                            .push((id, ZoneTree::at_scale(window, zones, scale)));
                    }
                }
                let _ = tx.send(look);
                if test_mode {
                    return;
                }
                // SAFETY: posting to a window of this process is allowed from any thread; to
                // a window destroyed since, the call fails harmlessly.
                if unsafe {
                    PostMessageW(
                        Some(HWND(hwnd as *mut core::ffi::c_void)),
                        WM_OVERLAY_HUGGED,
                        WPARAM(0),
                        LPARAM(0),
                    )
                }
                .is_err()
                {
                    failed.store(true, std::sync::atomic::Ordering::Relaxed);
                }
            });
        match spawned {
            Ok(_) => {
                s.hug = Some(rx);
                if wants {
                    s.zone_wake(hwnd, test_mode);
                    s.card_picture = Some(picture_tx);
                    // Read back from a timer, off the open's path.
                    super::zones::poll_later(HWND(hwnd as *mut core::ffi::c_void));
                }
            }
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
        let Some(PopupLook {
            narrowed: Hugged(narrowed),
            trees,
        }) = s.hug.as_ref().and_then(|rx| rx.try_recv().ok())
        else {
            return;
        };
        s.hug = None;
        s.card_trees = trees;
        debug!(
            narrowed = narrowed.len(),
            "overlay: popups narrowed to what they show"
        );
        let hover_changed = s.selection.narrow_windows(&narrowed);
        if hover_changed {
            s.note_window_hover();
        }
        self.zones_windows_narrowed();
        if hover_changed {
            self.apply(Outcome::Redraw);
        }
    }
}
