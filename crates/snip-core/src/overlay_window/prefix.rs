//! The Win+Shift prefix's warm-up of the first frame ([`crate::prefix_warm`] says when), and
//! the raise of the hidden windows to the top of the Z order ahead of the show.

use std::time::Instant;

use windows::Win32::UI::WindowsAndMessaging::{
    GW_HWNDPREV, GetWindow, HWND_TOPMOST, IsWindow, IsWindowVisible, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOSIZE, SetWindowPos,
};

use snip_geometry::{Mode, Monitor};
use snip_render::{Bar, capture_bar, warm_marks};

use super::{Boost, GPU_PRIORITY, Overlay, State, SystemLook};

/// The untouched photo bar already laid out to paint the hidden marks layer.
/// The show still supplies the current tool shortcuts.
pub(super) struct PreparedBar {
    monitor: Monitor,
    quick_markup: bool,
    video_available: bool,
    text_available: bool,
    bar: Bar,
}

impl PreparedBar {
    fn new(
        monitor: Monitor,
        mode: Mode,
        quick_markup: bool,
        video_available: bool,
        text_available: bool,
    ) -> Self {
        let bar = capture_bar(
            &monitor,
            mode,
            quick_markup,
            video_available,
            false,
            text_available,
        );
        Self {
            monitor,
            quick_markup,
            video_available,
            text_available,
            bar,
        }
    }

    pub(super) fn for_show(
        self,
        monitor: &Monitor,
        mode: Mode,
        quick_markup: bool,
        video_available: bool,
        text_available: bool,
    ) -> Option<Bar> {
        (self.monitor == *monitor
            && self.bar.mode == mode
            && self.quick_markup == quick_markup
            && self.video_available == video_available
            && self.text_available == text_available)
            .then_some(self.bar)
    }
}

/// Flags of a Z-order move that neither shows, moves, sizes nor activates.
const Z_ONLY: windows::Win32::UI::WindowsAndMessaging::SET_WINDOW_POS_FLAGS =
    windows::Win32::UI::WindowsAndMessaging::SET_WINDOW_POS_FLAGS(
        SWP_NOMOVE.0 | SWP_NOSIZE.0 | SWP_NOACTIVATE.0,
    );

impl Overlay {
    /// At the capture key's prefix: the windows, hidden between captures, go to the top of
    /// the topmost windows now (unseen: they stay hidden), so the show's own placement finds
    /// them there and moves nothing in the Z order. Each window's place is kept for
    /// [`Overlay::undo_raise_ahead`]. Nothing while the overlay is open or fading out. How
    /// many windows it raised.
    pub fn raise_ahead(&mut self) -> usize {
        self.state.borrow_mut().raise_ahead()
    }

    /// No capture followed the prefix: the windows [`Overlay::raise_ahead`] raised and that
    /// are still hidden go back under the window that was above each (when it is still
    /// there). How many it put back.
    pub fn undo_raise_ahead(&mut self) -> usize {
        self.state.borrow_mut().undo_raise_ahead()
    }

    /// At the capture key's prefix: the priorities the overlay raises while it is open (the
    /// process's, the UI thread's with its MMCSS task, the device's GPU priority) are taken
    /// now, so the show that follows does not take them on its way to the first frame
    /// (screen session 13, 2026-12-11: shown in 3.64-3.82 ms against 3.81-3.87 at the show).
    /// Call it on the UI thread. Nothing while the overlay is open or fading out, or when
    /// they are taken already. Whether it took them.
    pub fn boost_ahead(&mut self) -> bool {
        let mut state = self.state.borrow_mut();
        if state.session.is_some() || state.exit.is_some() || state.boost_ahead.is_some() {
            return false;
        }
        state.boost_ahead = Some(state.boost());
        true
    }

    /// No capture followed the prefix: the priorities [`Overlay::boost_ahead`] took go back.
    /// Whether there were any.
    pub fn drop_boost_ahead(&mut self) -> bool {
        let mut state = self.state.borrow_mut();
        state.prepared_bar = None;
        let Some(boost) = state.boost_ahead.take() else {
            return false;
        };
        if let Some(before) = boost.gpu_priority_before {
            state.renderer.set_gpu_priority(before);
        }
        true
    }

    /// Queries and caches Windows' look (theme, accent, transparency, animations, hover time)
    /// if a settings broadcast invalidated the cache. Pure CPU/registry reads: no GPU, no
    /// Desktop Duplication, no window changes. Returns whether it queried.
    pub fn warm_system_look(&mut self) -> bool {
        let mut state = self.state.borrow_mut();
        if state.system_look.is_some() {
            return false;
        }
        state.system_look = Some(SystemLook::query());
        true
    }

    /// Paints the requested capture bar on the hidden marks layer under the pointer,
    /// without presenting. This wakes the graphics card and rebuilds the caches
    /// released at idle ([`snip_render::warm_marks`]). Nothing happens while the
    /// overlay is open or fading out. The ms it took, or why it did nothing.
    pub fn prefix_warm(&mut self, mode: Mode, quick_markup: bool) -> Result<f64, &'static str> {
        self.state.borrow_mut().prefix_warm(mode, quick_markup)
    }
}

impl State {
    /// Raises what the overlay raises while it is open ([`Boost`]): the overlay's frames
    /// should not wait behind a busy game.
    pub(super) fn boost(&self) -> Boost {
        let priority = snip_win::raise_priority();
        let gpu_priority_before = self.renderer.gpu_priority();
        let gpu_priority = gpu_priority_before.and_then(|_| {
            (1..=GPU_PRIORITY)
                .rev()
                .find(|p| self.renderer.set_gpu_priority(*p))
        });
        Boost {
            priority,
            gpu_priority_before,
            gpu_priority,
        }
    }

    /// [`Overlay::raise_ahead`].
    fn raise_ahead(&mut self) -> usize {
        self.raised_ahead.clear();
        if self.session.is_some() || self.exit.is_some() || self.test_mode {
            return 0;
        }
        for w in &self.windows {
            // SAFETY: plain queries of our window; none above gives an error.
            let (shown, above) = unsafe {
                (
                    IsWindowVisible(w.hwnd).as_bool(),
                    GetWindow(w.hwnd, GW_HWNDPREV).ok(),
                )
            };
            if shown {
                continue;
            }
            // SAFETY: our window, on this thread; plain values. It stays hidden.
            if unsafe { SetWindowPos(w.hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, Z_ONLY) }.is_ok() {
                self.raised_ahead.push((w.hwnd, above));
            }
        }
        self.raised_ahead.len()
    }

    /// [`Overlay::undo_raise_ahead`].
    fn undo_raise_ahead(&mut self) -> usize {
        let mut put_back = 0;
        for (hwnd, above) in std::mem::take(&mut self.raised_ahead) {
            // SAFETY: plain queries; a window gone since only gives false.
            let still = unsafe {
                IsWindow(Some(hwnd)).as_bool()
                    && !IsWindowVisible(hwnd).as_bool()
                    && above.is_some_and(|a| IsWindow(Some(a)).as_bool())
            };
            if !still || !self.windows.iter().any(|w| w.hwnd == hwnd) {
                continue;
            }
            // SAFETY: our window, on this thread; plain values. It stays hidden.
            if unsafe { SetWindowPos(hwnd, above, 0, 0, 0, 0, Z_ONLY) }.is_ok() {
                put_back += 1;
            }
        }
        put_back
    }

    /// [`Overlay::prefix_warm`].
    fn prefix_warm(&mut self, mode: Mode, quick_markup: bool) -> Result<f64, &'static str> {
        let started = Instant::now();
        self.prepared_bar = None;
        if self.session.is_some() || self.exit.is_some() {
            return Err("the overlay is in use");
        }
        // Windows on a device lost since are made again by the capture itself.
        if self.built_on != self.renderer.generation() || self.renderer.device_lost() {
            return Err("the windows are out of date");
        }
        let monitor = (self.pointer_now)()
            .and_then(|p| self.layout.monitor_at(p))
            .or_else(|| self.layout.monitors().first())
            .cloned()
            .ok_or("no monitor")?;
        let window = self
            .windows
            .iter_mut()
            .find(|w| w.monitor.id == monitor.id)
            .ok_or("no window for the monitor")?;
        // The look the show reads, queried here if a broadcast let it go.
        let look = *self.system_look.get_or_insert_with(SystemLook::query);
        let prepared = PreparedBar::new(
            monitor,
            mode,
            quick_markup,
            self.video_available && !self.unified_overlay,
            self.text.enabled(),
        );
        let transparency = look.transparency_effects && !look.energy_saver;
        warm_marks(
            &self.renderer,
            &mut window.marks.target,
            &prepared.bar,
            look.dark,
            look.accent,
            transparency,
            &window.backdrop,
        )
        .map_err(|_| "painting failed")?;
        self.prepared_bar = Some(prepared);
        Ok(snip_capture::ms(started.elapsed()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use snip_geometry::{MonitorId, Rect};
    use snip_render::ToolKeys;
    use std::sync::Arc;

    fn display() -> Monitor {
        Monitor {
            id: MonitorId(3),
            bounds: Rect {
                left: -1920,
                top: -50,
                right: 0,
                bottom: 1030,
            },
            scale_percent: 150,
            hdr: false,
        }
    }

    #[test]
    fn a_matching_show_keeps_the_prepared_controls_and_takes_the_current_shortcuts() {
        let monitor = display();
        let keys = Arc::new(ToolKeys {
            color_picker: vec!["Ctrl".into(), "C".into()],
            text_extractor: vec!["F4".into()],
        });
        for mode in [
            Mode::Rectangle,
            Mode::Window,
            Mode::FullScreen,
            Mode::Freeform,
        ] {
            for flags in 0..8 {
                let (quick, video, text) = (flags & 1 != 0, flags & 2 != 0, flags & 4 != 0);
                let prepared = PreparedBar::new(monitor.clone(), mode, quick, video, text);
                let controls = prepared.bar.controls.as_ptr();
                let bar = prepared
                    .for_show(&monitor, mode, quick, video, text)
                    .expect("the prefix already laid out this bar")
                    .with_tool_keys(&keys, &monitor);
                assert_eq!(bar.controls.as_ptr(), controls);
                assert_eq!(
                    bar,
                    capture_bar(&monitor, mode, quick, video, false, text)
                        .with_tool_keys(&keys, &monitor)
                );
            }
        }
    }

    #[test]
    fn a_changed_monitor_or_choice_requires_a_new_layout() {
        let prepare = || PreparedBar::new(display(), Mode::Window, true, true, true);
        let monitor = display();
        for changed in [
            Monitor {
                id: MonitorId(4),
                ..display()
            },
            Monitor {
                scale_percent: 100,
                ..display()
            },
            Monitor {
                hdr: true,
                ..display()
            },
            Monitor {
                bounds: Rect {
                    left: -1921,
                    ..monitor.bounds
                },
                ..display()
            },
        ] {
            assert!(
                prepare()
                    .for_show(&changed, Mode::Window, true, true, true)
                    .is_none()
            );
        }
        for (mode, quick, video, text) in [
            (Mode::Freeform, true, true, true),
            (Mode::Window, false, true, true),
            (Mode::Window, true, false, true),
            (Mode::Window, true, true, false),
        ] {
            assert!(
                prepare()
                    .for_show(&monitor, mode, quick, video, text)
                    .is_none()
            );
        }
    }
}
