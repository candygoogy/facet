//! Scan text's reading indicator: the Text extractor's turning glow round the picture
//! shown while a scan still runs [`SCAN_GLOW_DELAY`] after it started (a quick scan never
//! shows it). It fades out over the words found ([`snip_render::GLOW_FADE`]); with Windows'
//! "Animation effects" off it stands still and goes at once.

use std::time::Instant;

use snip_geometry::Rect;
use snip_render::{
    ExtractorGlow, Painter, SCAN_GLOW_DELAY, glow_reach_px, paint_extractor_glow, scan_glow,
};
use windows::Win32::UI::WindowsAndMessaging::{KillTimer, SetTimer};

use super::{State, grow};
use crate::editor::outer_px;

/// The glow's timer: the scan has run for [`SCAN_GLOW_DELAY`].
pub(super) const SCAN_GLOW_TIMER: usize = 0x534E_5347;

impl State {
    /// A scan started: its glow shows if it still runs after [`SCAN_GLOW_DELAY`].
    pub(super) fn start_scan_glow(&mut self) {
        self.scan_glow = Some((self.frame_now(), None));
        // SAFETY: our window and timer; a failure only leaves the glow to the next frame.
        let _ = unsafe {
            SetTimer(
                Some(self.hwnd),
                SCAN_GLOW_TIMER,
                SCAN_GLOW_DELAY.as_millis() as u32,
                None,
            )
        };
    }

    /// The scan ended (its words came, or it was dropped): a glow showing fades out, one
    /// not shown yet never shows.
    pub(super) fn end_scan_glow(&mut self) {
        // SAFETY: our window and timer; fails harmlessly when none is set.
        let _ = unsafe { KillTimer(Some(self.hwnd), SCAN_GLOW_TIMER) };
        let now = self.frame_now();
        let Some((started, None)) = self.scan_glow else {
            return;
        };
        if self.glow_at(now).is_none() {
            self.scan_glow = None;
            return;
        }
        self.push_glow_area();
        self.scan_glow = self.animations.then_some((started, Some(now)));
    }

    /// [`SCAN_GLOW_TIMER`]: the scan still runs, its glow shows from now.
    pub(super) fn scan_glow_due(&mut self) {
        // SAFETY: our window and timer.
        let _ = unsafe { KillTimer(Some(self.hwnd), SCAN_GLOW_TIMER) };
        if self.scan_glow.is_some_and(|(_, fading)| fading.is_none()) {
            self.push_glow_area();
        }
    }

    /// The glow at `now`, once it shows and until it has faded.
    pub(super) fn glow_at(&self, now: Instant) -> Option<ExtractorGlow> {
        let (started, fading) = self.scan_glow?;
        scan_glow(started, fading, now, self.animations)
    }

    /// The rectangle the glow lies round: the picture shown, kept inside the canvas by the
    /// glow's reach so it shows whole on a picture that fills it.
    fn glow_rect(&self) -> Option<Rect> {
        let reach = glow_reach_px(self.scale);
        let c = self.canvas();
        let inner = Rect {
            left: c.left + reach,
            top: c.top + reach,
            right: c.right - reach,
            bottom: c.bottom - reach,
        };
        outer_px(self.shown()).intersect(&inner)
    }

    fn push_glow_area(&mut self) {
        if let Some(r) = self.glow_rect() {
            self.parts.push(grow(r, glow_reach_px(self.scale)));
        }
    }

    /// After a frame at `now`: the glow's area again at the display's next frame while it
    /// turns or fades; once faded, it goes.
    pub(super) fn scan_glow_frame(&mut self, now: Instant) {
        let Some((_, fading)) = self.scan_glow else {
            return;
        };
        if self.glow_at(now).is_some() {
            if self.animations {
                self.push_glow_area();
                self.deferred = true;
            }
        } else if fading.is_some() {
            self.scan_glow = None;
            self.push_glow_area();
            self.deferred = true;
        }
    }

    /// Paints the glow as it shows at `now`, inside the canvas.
    pub(super) fn paint_scan_glow(&self, p: &mut Painter<'_>, now: Instant) {
        if let (Some(g), Some(r)) = (self.glow_at(now), self.glow_rect()) {
            paint_extractor_glow(p, r, &g, self.scale);
        }
    }
}
