//! The Win+Shift prefix's warm-up of the first frame ([`crate::prefix_warm`] says when).

use std::time::Instant;

use snip_geometry::Mode;
use snip_render::{capture_bar, warm_marks};

use super::{Overlay, State, SystemLook};

impl Overlay {
    /// Paints, off-screen and unseen, the marks layer's first frame of a capture on the
    /// monitor under the pointer (its capture bar as the last capture left it), so the
    /// capture the prefix leads to finds what an idle spell let go made again and the
    /// graphics card awake ([`snip_render::warm_marks`]). Nothing happens while the
    /// overlay is open or fading out. The ms it took, or why it did nothing.
    pub fn prefix_warm(&mut self) -> Result<f64, &'static str> {
        self.state.borrow_mut().prefix_warm()
    }
}

impl State {
    /// [`Overlay::prefix_warm`].
    fn prefix_warm(&mut self) -> Result<f64, &'static str> {
        let started = Instant::now();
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
            .iter()
            .find(|w| w.monitor.id == monitor.id)
            .ok_or("no window for the monitor")?;
        // The look the show reads, queried here if a broadcast let it go.
        let look = *self.system_look.get_or_insert_with(SystemLook::query);
        let (mode, quick_markup) = self.last_choices.unwrap_or((Mode::Rectangle, false));
        let bar = capture_bar(
            &monitor,
            mode,
            quick_markup,
            self.video_available && !self.unified_overlay,
            false,
            self.text.enabled(),
        );
        let transparency = look.transparency_effects && !look.energy_saver;
        warm_marks(
            &self.renderer,
            &bar,
            look.dark,
            look.accent,
            transparency,
            &window.backdrop,
        )
        .map_err(|_| "painting failed")?;
        Ok(snip_capture::ms(started.elapsed()))
    }
}
