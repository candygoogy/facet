//! Click-through full-screen game recording HUD host: drives [`GameHudClock`] on a
//! premultiplied DirectComposition [`Layer`] (`WS_EX_TRANSPARENT | WS_EX_NOACTIVATE |
//! WDA_EXCLUDEFROMCAPTURE`, no Desktop Acrylic), painting only when the frame changes or
//! animates (0 Hz during holds and live recording) and hiding the window whenever the
//! clock produces no frame.

use std::time::Instant;

use snip_geometry::Rect;
use snip_render::{
    Backdrop, GameHudClock, GameHudFrame, GameHudMetrics, GameHudOutcome, Renderer,
    measure_game_hud, paint_game_hud_with,
};
use snip_win::WinError;
use windows::core::w;

use crate::layer::Layer;

/// The full-screen game recording HUD's click-through window host.
pub struct GameHud {
    layer: Layer,
    metrics: GameHudMetrics,
    clock: GameHudClock,
    shortcut_caps: Vec<String>,
    /// Shadow cache kept across frames so steady sizes are never re-blurred.
    backdrop: Backdrop,
    /// Last painted frame; `None` when cleared, hidden, or invalidated by theme change.
    painted: Option<GameHudFrame>,
    /// One more paint after the window transitions from hidden to shown (flip-model swap
    /// chain safeguard so the first visible frame is never blank).
    stale: bool,
}

impl GameHud {
    /// Creates a hidden game HUD layer pinned to the top-right corner of `monitor` at
    /// `scale_percent`, showing `shortcut_caps` on start.
    pub fn new(
        renderer: &Renderer,
        monitor: Rect,
        scale_percent: u32,
        shortcut_caps: Vec<String>,
        keep_dot: bool,
        animate: bool,
    ) -> Result<Self, WinError> {
        let metrics = measure_game_hud(monitor, scale_percent, &shortcut_caps);
        let layer = Layer::new(renderer, w!("Facet game recording"), metrics.window_rect)?;
        Ok(Self {
            layer,
            metrics,
            clock: GameHudClock::new(keep_dot, animate),
            shortcut_caps,
            backdrop: Backdrop::new(0.0),
            painted: None,
            stale: false,
        })
    }

    /// Starts the recording lifecycle at `now` (enters the Start pill).
    pub fn start(&mut self, now: Instant) {
        self.clock.start(now);
        self.painted = None;
    }

    /// Updates the paused indicator state at `now`.
    pub fn set_paused(&mut self, paused: bool, now: Instant) {
        self.clock.set_paused(paused, now);
    }

    /// Transitions into the end-of-recording outcome pill (or fade-out on discard) at `now`.
    pub fn finish(&mut self, outcome: GameHudOutcome, now: Instant) {
        self.clock.finish(outcome, now);
    }

    /// Windows can change animation effects independently of the theme colours.
    pub(crate) fn theme_changed(&mut self, animate: bool, colors_changed: bool, now: Instant) {
        self.clock.set_animate(animate, now);
        if colors_changed {
            self.painted = None;
            self.stale = true;
        }
    }

    /// Whether the HUD needs a frame at `now`: actively animating, showing a different
    /// frame than last painted, needing a post-show/theme repaint, or still shown while
    /// the clock wants it hidden.
    pub fn needs_frame(&self, now: Instant) -> bool {
        match self.clock.snapshot(&self.metrics, now) {
            None => self.layer.shown(),
            Some(f) => {
                self.stale || self.painted.as_ref() != Some(&f) || self.clock.needs_frame(now)
            }
        }
    }

    /// Next scheduled wake-up instant while the HUD is resting at 0 Hz (during a hold).
    pub fn next_due(&self, now: Instant) -> Option<Instant> {
        self.clock.next_due(now)
    }

    /// Whether the HUD lifecycle is finished and its window is hidden at `now`.
    pub fn is_gone(&self, now: Instant) -> bool {
        self.clock.is_gone(now) && !self.layer.shown()
    }

    /// Whether the underlying layer still works with `renderer`.
    pub fn usable_with(&self, renderer: &Renderer) -> bool {
        self.layer.usable_with(renderer)
    }

    /// Hides the HUD window immediately.
    pub fn hide(&mut self) {
        self.layer.hide();
        self.painted = None;
        self.stale = false;
    }

    /// Paints and presents one frame at `now` in theme `dark`, or hides the layer when the
    /// clock yields no frame.
    pub fn frame(&mut self, now: Instant, dark: bool) -> Result<(), WinError> {
        let Some(f) = self.clock.snapshot(&self.metrics, now) else {
            self.layer.hide();
            self.painted = None;
            self.stale = false;
            return Ok(());
        };
        if !self.stale && self.painted.as_ref() == Some(&f) {
            return Ok(());
        }
        let was_shown = self.layer.shown();
        self.stale = false;
        self.painted = None;
        let (metrics, caps, backdrop) = (&self.metrics, &self.shortcut_caps, &self.backdrop);
        self.layer
            .paint(|p| paint_game_hud_with(p, metrics, &f, caps, dark, backdrop))?;
        self.painted = Some(f);
        self.layer.set_opacity(1.0);
        self.layer.show();
        if !was_shown {
            // Repaint once more after transitioning hidden -> shown: a flip-model swap
            // chain may not display a frame presented while its window was hidden.
            self.stale = true;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use snip_render::{Backend, GameHudPhase};

    use super::*;

    fn test_monitor() -> Rect {
        Rect {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        }
    }

    fn test_caps() -> Vec<String> {
        vec!["Win".into(), "Shift".into(), "R".into()]
    }

    #[test]
    fn indicator_mode_lifecycle_collapses_holds_at_zero_hz_and_finishes_cleanly() {
        let Ok(renderer) = Renderer::new(Backend::Software) else {
            panic!("no software renderer");
        };
        let Ok(mut hud) = GameHud::new(&renderer, test_monitor(), 100, test_caps(), true, true)
        else {
            panic!("no game hud");
        };
        hud.layer.show_window = |_| {};
        let t0 = Instant::now();
        hud.start(t0);

        // First paint shows the layer and arms the flip-model post-show `stale` repaint.
        assert!(hud.needs_frame(t0));
        assert!(hud.frame(t0, true).is_ok());
        assert!(hud.layer.shown());
        assert!(hud.stale, "post-show repaint must be armed");

        // Follow-up frame clears `stale`.
        let t1 = t0 + Duration::from_millis(16);
        assert!(hud.frame(t1, true).is_ok());
        assert!(!hud.stale);

        // Enter (250 ms) settles into StartHold at 0 Hz with a scheduled `next_due`.
        let t_hold = t0 + Duration::from_millis(300);
        assert_eq!(hud.clock.phase(t_hold), GameHudPhase::StartHold);
        assert!(hud.needs_frame(t_hold));
        assert!(hud.frame(t_hold, true).is_ok());
        assert!(!hud.needs_frame(t_hold), "StartHold must rest at 0 Hz");
        assert!(hud.next_due(t_hold).is_some());

        // Collapse (1750..2000 ms) animates, then settles into Live corner badge at 0 Hz.
        let t_collapse = t0 + Duration::from_millis(1850);
        assert_eq!(hud.clock.phase(t_collapse), GameHudPhase::Collapse);
        assert!(hud.needs_frame(t_collapse));
        assert!(hud.frame(t_collapse, true).is_ok());

        let t_live = t0 + Duration::from_millis(2100);
        assert_eq!(hud.clock.phase(t_live), GameHudPhase::Live);
        assert!(hud.needs_frame(t_live));
        assert!(hud.frame(t_live, true).is_ok());
        assert!(hud.layer.shown());
        assert!(!hud.needs_frame(t_live), "Live badge must rest at 0 Hz");
        assert!(hud.next_due(t_live).is_none());

        // Finish(Saved): morphs -> holds at 0 Hz -> fades -> hides & `is_gone`.
        let t_finish = t0 + Duration::from_millis(3000);
        hud.finish(GameHudOutcome::Saved, t_finish);
        assert_eq!(hud.clock.phase(t_finish), GameHudPhase::FinishMorph);
        assert!(hud.needs_frame(t_finish));
        assert!(hud.frame(t_finish, true).is_ok());

        let t_fhold = t_finish + Duration::from_millis(300);
        assert_eq!(hud.clock.phase(t_fhold), GameHudPhase::FinishHold);
        assert!(hud.frame(t_fhold, true).is_ok());
        assert!(!hud.needs_frame(t_fhold), "FinishHold must rest at 0 Hz");
        assert!(hud.next_due(t_fhold).is_some());

        let t_leave = t_finish + Duration::from_millis(1800);
        assert_eq!(hud.clock.phase(t_leave), GameHudPhase::Leave);
        assert!(hud.needs_frame(t_leave));
        assert!(hud.frame(t_leave, true).is_ok());
        assert!(hud.layer.shown());
        assert!(!hud.is_gone(t_leave));

        let t_gone = t_finish + Duration::from_millis(2100);
        assert!(hud.needs_frame(t_gone), "one final frame hides the layer");
        assert!(hud.frame(t_gone, true).is_ok());
        assert!(!hud.layer.shown());
        assert!(!hud.needs_frame(t_gone));
        assert!(hud.is_gone(t_gone));
    }

    #[test]
    fn effects_off_settles_the_game_hud_without_replaying_motion() {
        let renderer = Renderer::new(Backend::Software).unwrap();
        let mut hud =
            GameHud::new(&renderer, test_monitor(), 100, test_caps(), true, true).unwrap();
        let start = Instant::now();
        hud.start(start);
        let now = start + Duration::from_millis(1850);
        assert_eq!(hud.clock.phase(now), GameHudPhase::Collapse);
        hud.theme_changed(false, false, now);
        assert_eq!(hud.clock.phase(now), GameHudPhase::Live);
        hud.set_paused(true, now);
        assert!(!hud.clock.needs_frame(now));
        hud.theme_changed(true, false, now);
        assert_eq!(hud.clock.phase(now), GameHudPhase::Live);

        hud.finish(GameHudOutcome::Saved, now);
        assert_eq!(hud.clock.phase(now), GameHudPhase::FinishMorph);
        hud.theme_changed(false, false, now);
        assert_eq!(hud.clock.phase(now), GameHudPhase::FinishHold);
        let end = hud.next_due(now).unwrap();
        hud.theme_changed(true, false, now);
        assert_eq!(hud.next_due(now), Some(end));
    }

    #[test]
    fn toast_mode_hides_during_live_and_reshows_on_finish() {
        let Ok(renderer) = Renderer::new(Backend::Software) else {
            panic!("no software renderer");
        };
        let Ok(mut hud) = GameHud::new(&renderer, test_monitor(), 100, test_caps(), false, true)
        else {
            panic!("no game hud");
        };
        hud.layer.show_window = |_| {};
        let t0 = Instant::now();
        hud.start(t0);

        // Start pill shows and holds at 0 Hz.
        assert!(hud.frame(t0, false).is_ok());
        assert!(hud.layer.shown());
        let t_hold = t0 + Duration::from_millis(300);
        assert_eq!(hud.clock.phase(t_hold), GameHudPhase::StartHold);
        assert!(hud.frame(t_hold, false).is_ok());
        assert!(!hud.needs_frame(t_hold));

        // Fades out during StartLeave, then hides completely during HiddenLive.
        let t_start_leave = t0 + Duration::from_millis(1800);
        assert_eq!(hud.clock.phase(t_start_leave), GameHudPhase::StartLeave);
        assert!(hud.needs_frame(t_start_leave));
        assert!(hud.frame(t_start_leave, false).is_ok());
        assert!(hud.layer.shown());

        let t_hidden = t0 + Duration::from_millis(2000);
        assert_eq!(hud.clock.phase(t_hidden), GameHudPhase::HiddenLive);
        assert!(hud.needs_frame(t_hidden), "hiding frame must run");
        assert!(hud.frame(t_hidden, false).is_ok());
        assert!(
            !hud.layer.shown(),
            "layer must be hidden in Toast live mode"
        );
        assert!(!hud.needs_frame(t_hidden));
        assert!(!hud.is_gone(t_hidden));

        // Finish(Copied) re-shows the layer, arms `stale`, fades out, and hides.
        let t_finish = t0 + Duration::from_millis(4000);
        hud.finish(GameHudOutcome::Copied, t_finish);
        assert_eq!(hud.clock.phase(t_finish), GameHudPhase::FinishEnter);
        assert!(hud.needs_frame(t_finish));
        assert!(hud.frame(t_finish, false).is_ok());
        assert!(hud.layer.shown(), "layer must re-show on finish");
        assert!(hud.stale, "re-showing must arm post-show repaint");

        let t_leave = t_finish + Duration::from_millis(1800);
        assert_eq!(hud.clock.phase(t_leave), GameHudPhase::Leave);
        assert!(hud.frame(t_leave, false).is_ok());
        assert!(hud.layer.shown());

        let t_gone = t_finish + Duration::from_millis(2100);
        assert!(hud.needs_frame(t_gone));
        assert!(hud.frame(t_gone, false).is_ok());
        assert!(!hud.layer.shown());
        assert!(!hud.needs_frame(t_gone));
        assert!(hud.is_gone(t_gone));
    }
}
