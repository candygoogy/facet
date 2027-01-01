//! Capture-local milestones only. Keep the longest settled dark interval even
//! if a press or Escape clears the final hover state.
use super::{Overlay, OverlayResult};
use snip_capture::ZoneReport;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

#[derive(Default)]
pub(super) struct ZoneLog {
    pub attempt: u64,
    pub trigger: Option<Instant>,
    pub moved: Option<Instant>,
    pub eligible: Option<Instant>,
    pub hit: Option<Instant>,
    pub lit: Option<Instant>,
    pub submitted: Option<Instant>,
    pub wake_failed: Arc<AtomicBool>,
    pub list: Option<ZoneReport>,
    pub window: Option<snip_capture::WindowProgress>,
    pub outcome: Option<&'static str>,
    pub blocked: Option<&'static str>,
    /// Intervals between submitted highlight positions, excluding idle time.
    pub flight_steps: u32,
    pub flight_gap: Option<Duration>,
    last_flight: Option<Instant>,
    dark: Option<(Instant, &'static str)>,
    longest: Option<(Duration, &'static str)>,
}

impl Overlay {
    pub(crate) fn zone_attempt(
        &self,
        attempt: u64,
        trigger: Instant,
        window: Option<snip_capture::WindowProgress>,
    ) {
        self.state.borrow_mut().zone_log_next = Some(ZoneLog {
            attempt,
            trigger: Some(trigger),
            window,
            ..Default::default()
        });
    }
}

impl super::Session {
    /// Window mode bypasses Rectangle's zone source and can change on a
    /// background popup reply without another pointer message.
    pub(super) fn note_window_hover(&mut self) {
        if self.selection.mode() == snip_geometry::Mode::Window {
            let now = Instant::now();
            let hit = self.selection.hover_rect().is_some();
            if hit {
                self.zone_log.hit.get_or_insert(now);
            }
            self.zone_log.blocked = (!hit).then_some("no_hit");
            self.zone_log.observe(now, true, hit);
        }
    }
}

impl ZoneLog {
    pub(crate) fn offset(&self, t: Option<Instant>) -> Option<u64> {
        Some(t?.saturating_duration_since(self.trigger?).as_millis() as u64)
    }

    pub(crate) fn flight_sample(&mut self, now: Instant, moving: bool) {
        if let Some(previous) = self.last_flight {
            let gap = now.saturating_duration_since(previous);
            self.flight_gap = Some(self.flight_gap.unwrap_or_default().max(gap));
            self.flight_steps += 1;
        }
        self.last_flight = moving.then_some(now);
    }

    pub(crate) fn stop_dark(&mut self, now: Instant) {
        if let Some((start, why)) = self.dark.take() {
            let elapsed = now.saturating_duration_since(start);
            if self.longest.is_none_or(|(old, _)| elapsed > old) {
                self.longest = Some((elapsed, why));
            }
        }
    }

    pub(crate) fn observe(&mut self, now: Instant, eligible: bool, lit: bool) {
        if lit {
            self.lit.get_or_insert(now);
        }
        if eligible {
            self.eligible.get_or_insert(now);
        }
        let reason = self.blocked.unwrap_or("clipped");
        if !eligible || lit || self.dark.is_some_and(|(_, r)| r != reason) {
            self.stop_dark(now);
        }
        if eligible && !lit {
            self.dark.get_or_insert((now, reason));
        }
    }

    pub fn reason(&self) -> &'static str {
        if self.submitted.is_some() {
            "submitted"
        } else if self.lit.is_some() {
            "no_submission"
        } else if self.eligible.is_none() {
            if self.moved.is_none() {
                "no_move"
            } else {
                match self.blocked {
                    Some(why @ ("mute" | "inactive" | "controls" | "ctrl" | "game")) => why,
                    _ => "pace",
                }
            }
        } else {
            self.longest.map_or("no_hit", |(_, why)| why)
        }
    }

    pub(crate) fn dark_ms(&self) -> Option<u64> {
        self.longest.map(|(d, _)| d.as_millis() as u64)
    }
    pub(crate) fn dark_reason(&self) -> Option<&'static str> {
        self.longest.map(|(_, r)| r)
    }
    pub(crate) fn wake_failed(&self) -> bool {
        self.wake_failed.load(Ordering::Relaxed)
    }

    pub fn finish(&mut self, now: Instant, result: Option<&OverlayResult>) {
        self.stop_dark(now);
        self.outcome.get_or_insert(match result {
            Some(OverlayResult::Copy(..)) => "copy",
            Some(OverlayResult::CopyPngFile(..)) => "png file",
            Some(OverlayResult::SaveAs(..)) => "save",
            Some(OverlayResult::Pin(..)) => "pin",
            Some(OverlayResult::Record(..)) => "record",
            Some(OverlayResult::TextCopied { .. }) => "text",
            Some(OverlayResult::ColorCopied { .. }) => "colour",
            Some(OverlayResult::Cancelled) => "cancel",
            None => "close",
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn highlight_pacing_includes_landing_and_excludes_rest() {
        let mut log = ZoneLog::default();
        let start = Instant::now();
        for (ms, moving) in [
            (0, true),
            (4, true),
            (13, false),
            (1000, true),
            (1004, false),
        ] {
            log.flight_sample(start + Duration::from_millis(ms), moving);
        }
        assert_eq!(log.flight_steps, 3);
        assert_eq!(log.flight_gap, Some(Duration::from_millis(9)));
    }

    #[test]
    fn zero_lights_and_escape_retain_the_longest_eligible_wait() {
        let t = Instant::now();
        let mut log = ZoneLog {
            trigger: Some(t),
            ..Default::default()
        };
        assert_eq!(log.reason(), "no_move");
        log.moved = Some(t);
        log.observe(t, false, false);
        assert_eq!(log.reason(), "pace");
        log.blocked = Some("list_pending");
        log.observe(t, true, false);
        log.blocked = Some("no_hit");
        log.observe(t + Duration::from_millis(90), true, false);
        log.outcome = Some("esc");
        log.finish(
            t + Duration::from_millis(100),
            Some(&OverlayResult::Cancelled),
        );
        assert_eq!(log.outcome, Some("esc"));
        assert_eq!(log.dark_ms(), Some(90));
        assert_eq!(log.reason(), "list_pending");
        log.observe(t, true, true);
        assert_eq!(log.reason(), "no_submission");
        log.submitted = Some(t);
        assert_eq!(log.reason(), "submitted");
    }
}
