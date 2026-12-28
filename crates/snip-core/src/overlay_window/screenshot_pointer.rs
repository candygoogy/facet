//! The screenshot side shows the pointer that was there at the freeze. Other
//! tools in the same session see the original pixels.

use super::{Mode, Point, Selection, Session, State, WinError, failed};

/// A window may be behind another window that also covers the hotspot. Use the
/// front-to-back list from the freeze, never the live windows under the overlay.
fn visible(snip: bool, selection: &Selection, at: Point) -> bool {
    if !snip || selection.mode() != Mode::Window {
        return snip;
    }
    let chosen = if selection.region().is_some() {
        selection.picked_window()
    } else {
        selection.hover_window()
    };
    chosen.is_none_or(|window| {
        selection
            .windows()
            .iter()
            .find(|w| w.bounds.contains(at))
            .is_some_and(|under| under.id == window.id)
    })
}

impl Session {
    /// Update the texture before drawing or committing a result. A speculative
    /// small read from the other view cannot be reused.
    pub(super) fn sync_screenshot_pointer(&mut self) -> bool {
        let Some(at) = self.screenshot_pointer else {
            return false;
        };
        let show = visible(self.is_snip(), &self.selection, at);
        if self.frozen.as_mut().is_some_and(|f| f.show_pointer(show)) {
            self.drag_read = None;
            return true;
        }
        false
    }
}

impl State {
    /// As for a new clean picture, invalidate cached frames and magnified pixels
    /// only on a change of view. Returning to Snip restores the same frozen shape.
    pub(super) fn refresh_screenshot_pointer(&mut self) -> Result<(), WinError> {
        let Some(s) = &mut self.session else {
            return Ok(());
        };
        if !s.sync_screenshot_pointer() {
            return Ok(());
        }
        let Some(frozen) = &s.frozen else {
            return Ok(());
        };
        for w in &mut self.windows {
            let texture = frozen
                .texture(w.monitor.id)
                .ok_or(failed("overlay: no frozen picture for a monitor"))?;
            w.image = Some(self.renderer.texture_image(texture)?);
            w.backdrop.clear();
            w.forget_frames();
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use snip_geometry::{Layout, Monitor, MonitorId, Pointer, Rect, WindowInfo};

    #[test]
    fn only_a_screenshot_of_the_window_under_the_frozen_pointer_includes_it() {
        let bounds = Rect {
            left: 0,
            top: 0,
            right: 800,
            bottom: 600,
        };
        let layout = Layout::new(vec![Monitor {
            id: MonitorId(1),
            bounds,
            scale_percent: 100,
            hdr: false,
        }])
        .unwrap();
        let windows = vec![
            WindowInfo {
                id: 8,
                bounds: Rect {
                    right: 300,
                    ..bounds
                },
                title: String::new(),
            },
            WindowInfo {
                id: 9,
                bounds,
                title: String::new(),
            },
        ];
        let mut selection = Selection::new(Mode::Window, layout, windows, 8);
        let front = Point { x: 100, y: 80 };
        let back = Point { x: 400, y: 80 };
        selection.on_pointer(Pointer::Move(front));
        assert!(visible(true, &selection, front));
        assert!(!visible(true, &selection, back));
        selection.on_pointer(Pointer::Up(back));
        assert!(!visible(true, &selection, front));
        assert!(visible(true, &selection, back));
        assert!(!visible(false, &selection, back));
        selection.set_mode(Mode::Rectangle);
        assert!(visible(true, &selection, front));
        assert!(!visible(false, &selection, front));
    }
}
