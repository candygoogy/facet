//! The accent border around the recorded zone: 2 DIPs
//! just outside the zone, inside the monitor's edge where the zone reaches it (a full-screen
//! recording), at half its opacity while not recording: during the countdown and while
//! paused (half means not recording). It fades in with the
//! countdown's "3", goes to full at 0 as a resume does, and fades out after Stop over
//! 167 ms. A [`Layer`]: click-through and never in the video. The change between half and
//! full plays on the compositor ([`Layer::fade_content`]): the recording process paints
//! and presents nothing for it.

use std::time::Instant;

use snip_geometry::Rect;
use snip_render::{
    BORDER_FADE_MS, BORDER_REACH_PX, Renderer, border_opacity, border_rect, paint_border,
};
use snip_win::WinError;
use windows::core::w;

use crate::layer::{Layer, fade_due};
use snip_render::Presence;
pub(crate) use snip_render::TIP as BORDER;

/// Where the border's window goes and where the border is inside it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BorderPlace {
    /// The window, physical pixels on the virtual desktop.
    pub window: Rect,
    /// The border's rectangle (for `paint_border`) in window coordinates.
    pub ring: Rect,
}

/// The border's place for `zone` on the monitor `monitor` at `scale_percent`: just outside
/// the zone ([`border_rect`]), each side pulled inside the monitor where it would leave it,
/// so it stays visible; the window reaches [`BORDER_REACH_PX`] past it for the hairline.
pub fn border_place(zone: Rect, monitor: Rect, scale_percent: u32) -> BorderPlace {
    let r = border_rect(zone, scale_percent);
    let reach = BORDER_REACH_PX;
    let ring = Rect {
        left: r.left.max(monitor.left + reach),
        top: r.top.max(monitor.top + reach),
        right: r.right.min(monitor.right - reach),
        bottom: r.bottom.min(monitor.bottom - reach),
    };
    let window = Rect {
        left: ring.left - reach,
        top: ring.top - reach,
        right: ring.right + reach,
        bottom: ring.bottom + reach,
    };
    BorderPlace {
        window,
        ring: ring.translate(-window.left, -window.top),
    }
}

/// The border's window.
pub struct Border {
    layer: Layer,
    place: BorderPlace,
    scale_percent: u32,
    fade: Presence,
    paused: bool,
    /// Whether the compositor was last given half (`true`) or full; `None`: neither yet.
    played: Option<bool>,
    /// Whether the next change between half and full blends (a pause or a resume) rather
    /// than going at once (the countdown's start).
    blend: bool,
    animate: bool,
    /// Out while the recorded window is minimised: it fades out and back in as it does
    /// at the start and the end.
    here: Presence,
    stale: bool,
    /// Pending window move/resize from [`Border::follow`], applied once per vblank frame.
    moved: bool,
}

impl Border {
    /// The border of `zone` on `monitor`, hidden until [`Border::show`].
    pub fn new(
        renderer: &Renderer,
        zone: Rect,
        monitor: Rect,
        scale_percent: u32,
        animate: bool,
    ) -> Result<Border, WinError> {
        let place = border_place(zone, monitor, scale_percent);
        let layer = Layer::new(renderer, w!("Facet recording border"), place.window)?;
        Ok(Border {
            layer,
            place,
            scale_percent,
            fade: Presence::new(BORDER, animate),
            paused: false,
            played: None,
            blend: false,
            animate,
            here: Presence::shown_at_once(BORDER, animate),
            stale: true,
            moved: false,
        })
    }

    /// Whether it still works with `renderer`.
    pub fn usable_with(&self, renderer: &Renderer) -> bool {
        self.layer.usable_with(renderer)
    }

    /// It fades in from `now`.
    pub fn show(&mut self, now: Instant) {
        self.fade.set(true, now);
    }

    /// It fades out from `now`.
    pub fn leave(&mut self, now: Instant) {
        self.fade.set(false, now);
    }

    /// Counting down: at half opacity from the start, with no blend, until
    /// [`Border::set_paused`] (false) at 0 blends it to full.
    pub fn set_counting(&mut self) {
        self.paused = true;
        self.blend = false;
    }

    /// Paused or recording: half or full opacity, blended from the next frame.
    pub fn set_paused(&mut self, paused: bool) {
        if paused != self.paused {
            self.paused = paused;
            self.blend = true;
        }
    }

    /// Out (`true`) from `now` while the recorded window is minimised, else back: it fades.
    pub fn set_away(&mut self, away: bool, now: Instant) {
        if away == self.here.shown() {
            self.here.set(!away, now);
            self.stale = true;
        }
    }

    /// The zone moved or changed size (the recorded window did). Geometry is recorded here
    /// and applied once on the next vblank [`Border::frame`], coalescing high-rate
    /// `EVENT_OBJECT_LOCATIONCHANGE` bursts into a single move/resize + paint.
    pub fn follow(&mut self, zone: Rect, monitor: Rect, scale_percent: u32) {
        let place = border_place(zone, monitor, scale_percent);
        if place != self.place || scale_percent != self.scale_percent {
            let resized = place.window.size() != self.place.window.size()
                || scale_percent != self.scale_percent;
            self.place = place;
            self.scale_percent = scale_percent;
            self.moved = true;
            if resized {
                self.stale = true;
            }
        }
    }

    /// Windows' "Animation effects" turned `on` or off: turned off, its fades and its blend
    /// to half or full are at their end from the next frame; turned on, nothing replays.
    pub fn set_animate(&mut self, on: bool) {
        if on == self.animate {
            return;
        }
        self.animate = on;
        self.fade.set_enabled(on);
        self.here.set_enabled(on);
        if !on {
            self.played = None;
        }
    }

    /// Windows' accent changed: the next frame paints the border again, in the accent its
    /// owner passes.
    pub fn repaint(&mut self) {
        self.stale = true;
    }

    /// Whether it needs a frame at `now` (one more to land it once faded in, or hide it once
    /// faded out: [`fade_due`]).
    pub fn needs_frame(&self, now: Instant) -> bool {
        let (shown, whole) = (self.layer.shown(), self.layer.whole());
        self.stale
            || (self.moved && self.fade.shown() && self.here.shown())
            || fade_due(shown, whole, &[&self.fade, &self.here], now)
            || self.played != Some(self.paused)
    }

    /// Whether it has faded out.
    pub fn gone(&self, now: Instant) -> bool {
        !self.fade.shown() && !self.fade.running(now)
    }

    /// One frame at `now`, in the accent `accent` (`[b, g, r, a]`).
    pub fn frame(&mut self, now: Instant, accent: [u8; 4]) -> Result<(), WinError> {
        if self.played != Some(self.paused) {
            // Half or full, from where it is: the whole way (half to full) evenly
            // over 167 ms, a part of it in its share; at once at the countdown's start and
            // with "Animation effects" off.
            let to = border_opacity(self.paused);
            let from = self.layer.content_opacity(now);
            let ms = if self.animate && self.blend {
                (BORDER_FADE_MS as f32 * (to - from).abs() / 0.5).round() as u64
            } else {
                0
            };
            self.layer.fade_content(to, ms, now)?;
            self.played = Some(self.paused);
        }
        let opacity = |part: &Presence| match part.at(now) {
            Some(a) => Some(a.opacity),
            None => part.shown().then_some(1.0),
        };
        let Some((fade, here)) = opacity(&self.fade).zip(opacity(&self.here)) else {
            self.layer.hide();
            self.stale = false;
            return Ok(());
        };
        if self.moved {
            self.moved = false;
            self.layer.place(self.place.window)?;
        }
        if self.stale || !self.layer.shown() {
            // Painted at full; the compositor holds it at half while paused.
            self.stale = false;
            let (ring, scale) = (self.place.ring, self.scale_percent);
            if !self
                .layer
                .paint_if_ready(|p| paint_border(p, ring, scale, accent))?
            {
                self.stale = true;
                return Ok(());
            }
        }
        self.layer.set_opacity(fade * here);
        let first = !self.layer.shown();
        self.layer.show();
        if first {
            // Once more at the next frame now that it shows, as the record bar, the toast
            // and the card do: a flip-model swap chain may show nothing presented while its
            // window was hidden, and the border then stayed bare until a pause repainted it.
            self.stale = true;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MONITOR: Rect = Rect {
        left: 0,
        top: 0,
        right: 1920,
        bottom: 1080,
    };
    const SMALL: Rect = Rect {
        left: 100,
        top: 200,
        right: 260,
        bottom: 320,
    };

    const ZONE: Rect = Rect {
        left: 100,
        top: 200,
        right: 740,
        bottom: 560,
    };

    fn software() -> Renderer {
        let Ok(renderer) = Renderer::new(snip_render::Backend::Software) else {
            panic!("no software renderer");
        };
        renderer
    }

    /// A border around `zone` whose window never shows.
    fn hidden_border(renderer: &Renderer, zone: Rect, animate: bool) -> Border {
        let Ok(mut border) = Border::new(renderer, zone, MONITOR, 100, animate) else {
            panic!("no border");
        };
        border.layer.show_window = |_| {};
        border
    }

    /// The frame that first shows the border asks for one more paint at the next frame
    /// (as the record bar); a still border paints no more after it. Nothing
    /// shows: the window stays hidden.
    #[test]
    fn the_frame_that_shows_the_border_asks_for_a_paint_after_it() {
        let mut border = hidden_border(&software(), ZONE, false);
        let t0 = Instant::now();
        border.show(t0);
        assert!(border.frame(t0, [215, 120, 0, 255]).is_ok());
        assert!(border.layer.shown());
        assert!(border.stale, "one more paint once it shows");
        assert!(border.needs_frame(t0));
        assert!(border.frame(t0, [215, 120, 0, 255]).is_ok());
        assert!(!border.stale);
        assert!(!border.needs_frame(t0));
    }

    /// Half during the countdown at once; at 0 and at each pause and resume one frame hands
    /// the change to the compositor. Nothing is painted for it and no frame follows. Hidden window.
    #[test]
    fn a_pause_blends_the_border_on_the_compositor_without_painting() {
        use std::time::Duration;
        let mut border = hidden_border(&software(), ZONE, true);
        let accent = [215, 120, 0, 255];
        let t0 = Instant::now();
        border.set_counting();
        border.show(t0);
        let settle = |border: &mut Border, at: Instant| {
            while border.needs_frame(at) {
                assert!(border.frame(at, accent).is_ok());
            }
        };
        let t1 = t0 + Duration::from_millis(400);
        settle(&mut border, t1);
        assert_eq!(border.layer.content_opacity(t1), 0.5);
        for (paused, t) in [(false, t1), (true, t1 + Duration::from_secs(1))] {
            border.set_paused(paused);
            let paints = border.layer.paints;
            assert!(border.needs_frame(t));
            assert!(border.frame(t, accent).is_ok());
            assert_eq!(
                border.layer.paints, paints,
                "nothing painted for the change"
            );
            assert!(!border.needs_frame(t + Duration::from_millis(4)));
            for ms in [0, 20, 60, BORDER_FADE_MS / 2, 125, 250, 400] {
                let k = border.layer.content_opacity(t + Duration::from_millis(ms));
                let change = 0.5 * (ms as f32 / BORDER_FADE_MS as f32).min(1.0);
                let want = if paused { 1.0 - change } else { 0.5 + change };
                assert!(
                    (k - want).abs() < 0.02,
                    "{paused} at {ms} ms: {k} for {want}"
                );
            }
        }
    }

    #[test]
    fn the_border_sits_just_outside_a_zone() {
        let p = border_place(ZONE, MONITOR, 150);
        // 2 DIPs at 150 % are 3 px; the window reaches 1 px further.
        assert_eq!(
            p.window,
            Rect {
                left: 96,
                top: 196,
                right: 744,
                bottom: 564
            }
        );
        assert_eq!(
            p.ring,
            Rect {
                left: 1,
                top: 1,
                right: 647,
                bottom: 367
            }
        );
    }

    #[test]
    fn a_full_screen_border_runs_inside_the_monitor_edge() {
        let p = border_place(MONITOR, MONITOR, 100);
        assert_eq!(p.window, MONITOR);
        assert_eq!(
            p.ring,
            Rect {
                left: 1,
                top: 1,
                right: 1919,
                bottom: 1079
            }
        );
        // On a second monitor to the left, likewise.
        let left = Rect {
            left: -2560,
            top: 0,
            right: 0,
            bottom: 1440,
        };
        assert_eq!(border_place(left, left, 100).window, left);
    }

    /// The recorded window moved by 300 x 120 on the same monitor: its border and the
    /// Recording toolbar are where they were around it, moved by as much.
    #[test]
    fn a_moved_window_moves_its_border_and_bar_with_it() {
        use snip_render::{RecMic, RecordBarState, record_bar};
        let window = Rect {
            left: 100,
            top: 80,
            right: 900,
            bottom: 680,
        };
        let moved = window.translate(300, 120);
        let before = border_place(window, MONITOR, 150);
        let after = border_place(moved, MONITOR, 150);
        assert_eq!(after.window, before.window.translate(300, 120));
        assert_eq!(after.ring, before.ring);
        let state = RecordBarState {
            paused: false,
            elapsed_ms: 4_000,
            system_sound: true,
            mic: RecMic::Off,
        };
        let bar = record_bar(window, MONITOR, 150, &state).rect;
        assert_eq!(
            record_bar(moved, MONITOR, 150, &state).rect,
            bar.translate(300, 120)
        );
    }

    #[test]
    fn follow_coalesces_burst_moves_until_vblank_frame() {
        let mut border = hidden_border(&software(), ZONE, false);
        let t0 = Instant::now();
        border.show(t0);
        assert!(border.frame(t0, [215, 120, 0, 255]).is_ok());
        assert!(border.frame(t0, [215, 120, 0, 255]).is_ok());
        let before_rect = border.layer.rect();
        assert!(!border.needs_frame(t0));

        // Burst of 5 location/size changes: none should move/resize the Win32 layer eagerly.
        let mut last_zone = ZONE;
        for step in 1..=5 {
            last_zone = Rect {
                left: 100 + step * 24,
                top: 200 + step * 16,
                right: 740 + step * 40,
                bottom: 560 + step * 28,
            };
            border.follow(last_zone, MONITOR, 100);
            assert_eq!(
                border.layer.rect(),
                before_rect,
                "follow step {step} must coalesce instead of placing eagerly"
            );
            assert!(border.moved);
            assert!(border.needs_frame(t0));
        }

        // One vblank frame applies the latest geometry once and clears `moved`.
        assert!(border.frame(t0, [215, 120, 0, 255]).is_ok());
        assert!(!border.moved);
        assert_eq!(
            border.layer.rect(),
            border_place(last_zone, MONITOR, 100).window
        );
    }

    #[test]
    fn a_move_before_minimising_waits_for_restore_without_requesting_frames() {
        let mut border = hidden_border(&software(), ZONE, false);
        border.layer.present_immediate = true;
        let now = Instant::now();
        let accent = [215, 120, 0, 255];
        border.show(now);
        border.frame(now, accent).unwrap();
        let moved = ZONE.translate(80, 40);
        border.follow(moved, MONITOR, 100);
        border.set_away(true, now);
        border.frame(now, accent).unwrap();
        assert!(!border.layer.shown());
        assert!(!border.needs_frame(now));

        border.set_away(false, now);
        assert!(border.needs_frame(now));
        border.frame(now, accent).unwrap();
        assert_eq!(
            border.layer.rect(),
            border_place(moved, MONITOR, 100).window
        );
    }

    /// The border fades in to its full opacity: its frames do not stop a step short of it.
    #[test]
    fn the_border_comes_to_rest_whole() {
        let renderer = software();
        snip_render::assert_last_frame_is_settled(
            "the recording border",
            std::time::Duration::from_millis(500),
            &true,
            || {
                let mut border = hidden_border(&renderer, SMALL, true);
                let t0 = Instant::now();
                border.show(t0);
                (border, t0)
            },
            |border, now| {
                if !border.needs_frame(now) {
                    return None;
                }
                assert!(border.frame(now, [215, 120, 0, 255]).is_ok());
                Some(border.layer.whole())
            },
        );
    }

    /// "Animation effects" turned off while the border fades: the next frame lands it, in
    /// or out, and is the last.
    #[test]
    fn effects_off_lands_a_fading_border_at_the_next_frame() {
        let renderer = software();
        let accent = [215, 120, 0, 255];
        for leaves in [false, true] {
            let mut border = hidden_border(&renderer, SMALL, true);
            let t0 = Instant::now();
            let at = |ms| t0 + std::time::Duration::from_millis(ms);
            border.show(t0);
            for ms in [10, 20, 30] {
                assert!(border.frame(at(ms), accent).is_ok());
            }
            if leaves {
                border.leave(at(40));
            }
            assert!(!border.layer.whole());
            border.set_animate(false);
            assert!(border.needs_frame(at(50)), "leaves: {leaves}");
            assert!(border.frame(at(50), accent).is_ok());
            assert_eq!(border.layer.shown(), !leaves);
            assert!(leaves || border.layer.whole());
            assert!(!border.needs_frame(at(54)), "leaves: {leaves}");
        }
    }
}
