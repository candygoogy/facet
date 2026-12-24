//! The 3-2-1 countdown in the middle of the zone (the "Dial" design): the
//! record controls' disc ([`paint_countdown`]) in a [`Layer`], painted on each compositor
//! frame that shows something new (every frame while an arc drains; four times in all with
//! Windows' "Animation effects" off). At 0 it holds, empty, until the recording starts, then
//! shows the dot and leaves ([`countdown_zero`]). The screen around it is not dimmed, the
//! pointer goes through it, and it is never in the video.
//!
//! Narrator hears one sentence when the count starts, one at 0 and one on a cancel, through
//! the countdown's own window ([`announce`]); nothing is made or said when no screen reader
//! listens.

use std::time::{Duration, Instant};

use snip_geometry::{Point, Rect};
use snip_render::{
    Backdrop, CountdownFrame, RecMic, RecordBarState, Renderer, countdown_frame, countdown_leave,
    countdown_rect, countdown_zero, paint_countdown, record_bar_counting,
};
use snip_win::{WinError, announce};
use tracing::info;
use windows::core::w;

use crate::layer::Layer;

/// The countdown's window for `zone` on a monitor whose work area is `area`, at
/// `scale_percent`, and the disc's centre in it. The disc sits in the middle of the zone,
/// unless its window would cover the record bar (a zone too small for it, the bar just
/// below or above): then it moves past the zone's far side from the bar, clear of it, on
/// the side that keeps it inside `area` (the bar's own first).
pub fn countdown_place(zone: Rect, area: Rect, scale_percent: u32) -> (Rect, Point) {
    let mut centre = Point {
        x: ((i64::from(zone.left) + i64::from(zone.right)) / 2) as i32,
        y: ((i64::from(zone.top) + i64::from(zone.bottom)) / 2) as i32,
    };
    let mut window = countdown_rect(centre, scale_percent);
    let bar = record_bar_counting(zone, area, scale_percent, &COUNTING).rect;
    if window.intersect(&bar).is_some() {
        let half = centre.y - window.top;
        let above = bar.top - (window.bottom - centre.y);
        let below = bar.bottom + half;
        let bar_below = bar.top + bar.bottom > zone.top + zone.bottom;
        let (first, second) = if bar_below {
            (above, below)
        } else {
            (below, above)
        };
        let fits = |y: i32| y - half >= area.top && y + (window.bottom - centre.y) <= area.bottom;
        centre.y = if fits(first) || !fits(second) {
            first
        } else {
            second
        };
        window = countdown_rect(centre, scale_percent);
    }
    let local = Point {
        x: centre.x - window.left,
        y: centre.y - window.top,
    };
    (window, local)
}

/// The record bar as the countdown sees it: only its place counts, which its state leaves
/// alone.
const COUNTING: RecordBarState = RecordBarState {
    paused: false,
    elapsed_ms: 0,
    system_sound: false,
    mic: RecMic::Off,
};

/// What Narrator hears when the count starts, at 0, and on a cancel during the count.
const SAY_START: &str = "Recording starts in 3 seconds. Press Escape to cancel.";
const SAY_ZERO: &str = "Recording started";
const SAY_CANCEL: &str = "Recording cancelled";

/// Milliseconds from `since` to `now`.
fn ms(since: Instant, now: Instant) -> u64 {
    now.saturating_duration_since(since).as_millis() as u64
}

/// How the countdown looks at `now`: counting since `start` (holding at 0 until the
/// recording starts), past 0 since the recording started at `zero.0` from how it looked
/// then, or leaving since `leaving.0` likewise; `None` once gone.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Clock {
    start: Instant,
    zero: Option<(Instant, CountdownFrame)>,
    leaving: Option<(Instant, CountdownFrame)>,
    animate: bool,
}

impl Clock {
    fn at(&self, now: Instant) -> Option<CountdownFrame> {
        match (self.leaving, self.zero) {
            (Some((since, from)), _) => countdown_leave(&from, ms(since, now), self.animate),
            (None, Some((since, from))) => countdown_zero(&from, ms(since, now), self.animate),
            (None, None) => Some(countdown_frame(ms(self.start, now), self.animate)),
        }
    }

    /// Whether the look moves at `now`: it differs one step of the clock (a millisecond)
    /// on. Still only while it holds at 0, and between the seconds with Windows' "Animation
    /// effects" off (the loop wakes for each second by itself).
    fn moving(&self, now: Instant) -> bool {
        self.at(now) != self.at(now + Duration::from_millis(1))
    }
}

/// How a countdown on `clock` (`None`: not begun) that shows (`shown`) looks when cancelled
/// at `now`: what it leaves from. `None` when it goes at once (not shown, gone already, or
/// Windows' "Animation effects" off).
fn leave_from(clock: Option<Clock>, shown: bool, now: Instant) -> Option<CountdownFrame> {
    let clock = clock.filter(|c| shown && c.animate)?;
    clock.at(now)
}

/// Paints the countdown off-screen as it looks in its first frames and at each digit, at
/// `scale_percent` in theme `dark` with `accent`. Direct2D makes what the disc's shadow,
/// its fade and its glyphs need the first time they are drawn (about 12 ms of a cold
/// helper's first countdown frame, measured 2026-12-11); made here while the helper waits
/// for its job, the countdown's first frame does not wait for it. Nothing is shown.
pub fn warm(
    renderer: &Renderer,
    scale_percent: u32,
    dark: bool,
    accent: [u8; 4],
) -> Result<(), WinError> {
    let (window, centre) = countdown_place(Rect::default(), Rect::default(), scale_percent);
    let mut target = renderer.offscreen(window.size())?;
    let backdrop = Backdrop::new(0.0);
    // The first frame (fading in, scaled) and the three digits at rest with the hint.
    for at in [8, 400, 1_400, 2_400] {
        let f = countdown_frame(at, true);
        let mut p = target.begin()?;
        p.clear([0, 0, 0, 0]);
        paint_countdown(&mut p, centre, scale_percent, &f, dark, accent, &backdrop);
        p.finish()?;
    }
    Ok(())
}

/// The countdown's window.
pub struct Countdown {
    layer: Layer,
    centre: Point,
    scale_percent: u32,
    /// Its time line; `None` before [`Countdown::start`].
    clock: Option<Clock>,
    animate: bool,
    /// The disc's shadow, kept between frames.
    backdrop: Backdrop,
    /// Hidden while the recorded window is minimised.
    away: bool,
    over: bool,
    /// What the window shows now; `None` when it must be painted again.
    painted: Option<CountdownFrame>,
    /// One more paint once the window is shown (a flip-model swap chain may show nothing
    /// presented while its window was hidden).
    stale: bool,
    /// What was painted, for the log.
    trace: Trace,
}

/// What a countdown painted, for the log: one line for each digit's first frame, the dot's
/// and the leave's, and a summary when it hides, so a screen run tells whether each part
/// reached the window.
#[derive(Debug, Default)]
struct Trace {
    frames: u32,
    /// The digit, dot and leave last logged.
    last: Option<(u8, bool, bool)>,
    previous: Option<Instant>,
    longest_gap_ms: u64,
    /// When the longest gap ended, in ms since the countdown started: lines it up with the
    /// prepare's own lines (`recording prepared`) in the same log.
    longest_gap_at_ms: u64,
}

impl Trace {
    fn painted(&mut self, f: &CountdownFrame, since_start: u64, now: Instant) {
        self.frames += 1;
        if let Some(p) = self.previous {
            let gap = ms(p, now);
            if gap > self.longest_gap_ms {
                self.longest_gap_ms = gap;
                self.longest_gap_at_ms = since_start;
            }
        }
        self.previous = Some(now);
        let part = (f.number, f.dot > 0.0, f.opacity < 1.0 && f.dot > 0.0);
        if self.last != Some(part) {
            self.last = Some(part);
            info!(
                number = f.number,
                dot = part.1,
                leaving = part.2,
                ms = since_start,
                frames = self.frames,
                "countdown: painted"
            );
        }
    }

    fn gone(&self) {
        info!(
            frames = self.frames,
            longest_gap_ms = self.longest_gap_ms,
            longest_gap_at_ms = self.longest_gap_at_ms,
            "countdown: gone"
        );
    }
}

impl Countdown {
    /// The countdown for `zone` on a monitor whose work area is `area`, hidden until
    /// [`Countdown::start`].
    pub fn new(
        renderer: &Renderer,
        zone: Rect,
        area: Rect,
        scale_percent: u32,
        animate: bool,
    ) -> Result<Countdown, WinError> {
        let (window, centre) = countdown_place(zone, area, scale_percent);
        let layer = Layer::new(renderer, w!("Facet countdown"), window)?;
        Ok(Countdown {
            layer,
            centre,
            scale_percent,
            clock: None,
            animate,
            backdrop: Backdrop::new(0.0),
            away: false,
            over: false,
            painted: None,
            stale: false,
            trace: Trace::default(),
        })
    }

    /// Whether it still works with `renderer`.
    pub fn usable_with(&self, renderer: &Renderer) -> bool {
        self.layer.usable_with(renderer)
    }

    /// The count begins at `now`.
    pub fn start(&mut self, now: Instant) {
        self.clock = Some(Clock {
            start: now,
            zero: None,
            leaving: None,
            animate: self.animate,
        });
    }

    /// The recording started at `now` (at 0, or later when the recorder was late): the dot
    /// shows and the disc leaves ([`countdown_zero`]); gone at once with Windows'
    /// "Animation effects" off.
    pub fn zero(&mut self, now: Instant) {
        let Some(clock) = self.clock.as_mut() else {
            return;
        };
        if self.over || clock.zero.is_some() || clock.leaving.is_some() {
            return;
        }
        let Some(from) = clock.at(now) else {
            return;
        };
        clock.zero = Some((now, from));
        self.say(SAY_ZERO);
    }

    /// Ends it at `now` (a Stop or a Discard during the count, or the recording stopped while
    /// the disc still leaves): the disc leaves as it does after 0, from how it looks
    /// ([`countdown_leave`]); gone at once when not shown or with Windows' "Animation
    /// effects" off.
    pub fn cancel(&mut self, now: Instant) {
        let Some(clock) = self.clock else {
            return;
        };
        if self.over || clock.leaving.is_some() {
            return;
        }
        if clock.zero.is_none() {
            self.say(SAY_CANCEL);
        }
        let shown = self.layer.shown() && !self.away;
        match leave_from(Some(clock), shown, now) {
            Some(from) => {
                self.clock = Some(Clock {
                    leaving: Some((now, from)),
                    ..clock
                });
            }
            None => {
                self.over = true;
                self.layer.hide();
                self.trace.gone();
            }
        }
    }

    /// Has Narrator say `text` about the countdown's window, while it shows.
    fn say(&self, text: &str) {
        if self.layer.shown() {
            announce::announce(self.layer.hwnd(), text, announce::Urgency::Assertive);
        }
    }

    /// Hidden while the recorded window is minimised.
    pub fn set_away(&mut self, away: bool) {
        self.away = away;
    }

    /// The zone moved (the recorded window did), onto a monitor whose work area is `area`.
    pub fn follow(&mut self, zone: Rect, area: Rect, scale_percent: u32) {
        let (window, centre) = countdown_place(zone, area, scale_percent);
        if (centre, scale_percent) != (self.centre, self.scale_percent) {
            self.painted = None;
        }
        self.centre = centre;
        self.scale_percent = scale_percent;
        let _ = self.layer.place(window);
    }

    /// Windows' "Animation effects" turned `on` or off, for what is still to come and what
    /// moves now ([`Clock::at`]).
    pub fn set_animate(&mut self, on: bool) {
        self.animate = on;
        if let Some(c) = &mut self.clock {
            c.animate = on;
        }
    }

    /// Windows' theme or accent changed: the next frame paints it again.
    pub fn repaint(&mut self) {
        self.painted = None;
    }

    /// Whether it is under way: begun, and the disc not gone yet.
    pub fn running(&self) -> bool {
        self.clock.is_some() && !self.over
    }

    /// Whether it needs the display's frames from `now`: a new look, the look moving (the
    /// arc draining, a digit coming or going; asked right after a frame, the look has not
    /// changed yet within the same millisecond, and the loop would sleep until its next
    /// due time), or the window to hide (minimised away, or gone).
    pub fn needs_frame(&self, now: Instant) -> bool {
        let Some(clock) = self.clock.filter(|_| !self.over) else {
            return false;
        };
        if self.away {
            return self.layer.shown();
        }
        self.stale || self.painted.is_none() || clock.at(now) != self.painted || clock.moving(now)
    }

    /// Whether the disc is gone.
    pub fn over(&self) -> bool {
        self.over
    }

    /// One frame at `now`, theme `dark`, the ring in `accent`. True when this frame was the
    /// first one shown (for the cold start's log line).
    pub fn frame(&mut self, now: Instant, dark: bool, accent: [u8; 4]) -> Result<bool, WinError> {
        let Some(clock) = self.clock else {
            return Ok(false);
        };
        if self.over {
            return Ok(false);
        }
        let Some(f) = clock.at(now) else {
            self.over = true;
            self.stale = false;
            self.layer.hide();
            self.trace.gone();
            return Ok(false);
        };
        if self.away {
            self.layer.hide();
            self.painted = None;
            self.stale = false;
            return Ok(false);
        }
        if !self.stale && self.painted == Some(f) {
            return Ok(false);
        }
        let (centre, scale, backdrop) = (self.centre, self.scale_percent, &self.backdrop);
        self.stale = false;
        self.painted = None;
        if !self
            .layer
            .paint_if_ready(|p| paint_countdown(p, centre, scale, &f, dark, accent, backdrop))?
        {
            return Ok(false);
        }
        self.painted = Some(f);
        self.trace.painted(&f, ms(clock.start, now), now);
        let first = !self.layer.shown();
        self.layer.set_opacity(1.0);
        self.layer.show();
        if first {
            // Once more at the next frame now that it shows, as the border and record bar
            // do: a flip-model swap chain may show nothing presented while its window was
            // hidden, leaving "3" blank for a full second when animation effects are off.
            self.stale = true;
        }
        if first && clock.zero.is_none() && clock.leaving.is_none() {
            self.say(SAY_START);
        }
        Ok(first)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 1920 x 1080 monitor's work area, the taskbar at the bottom.
    const SCREEN: Rect = Rect {
        left: 0,
        top: 0,
        right: 1920,
        bottom: 1032,
    };

    fn clock(start: Instant) -> Clock {
        Clock {
            start,
            zero: None,
            leaving: None,
            animate: true,
        }
    }

    #[test]
    fn a_cancelled_countdown_leaves_from_how_it_looked() {
        let start = Instant::now();
        let cancelled = start + Duration::from_millis(1_500);
        let from = leave_from(Some(clock(start)), true, cancelled);
        assert_eq!(from, Some(countdown_frame(1_500, true)));
        let leaving = Clock {
            leaving: from.map(|f| (cancelled, f)),
            ..clock(start)
        };
        let at = |ms: u64| leaving.at(cancelled + Duration::from_millis(ms));
        // It fades out evenly over 83 ms as it shrinks, slowly first (accelerate), its digit
        // held; faded out, it is gone.
        assert_eq!(at(0).map(|f| f.opacity), Some(1.0));
        let half = at(41).unwrap();
        assert!((half.opacity - 0.5).abs() < 0.01, "{half:?}");
        assert!(half.scale < 1.0 && half.scale > 0.992, "{half:?}");
        assert_eq!(half.number, 2);
        assert!(at(82).is_some());
        assert_eq!(at(83), None);
        // Gone at once when it does not show, or with Windows' "Animation effects" off.
        assert_eq!(leave_from(Some(clock(start)), false, cancelled), None);
        let still = Clock {
            animate: false,
            ..clock(start)
        };
        assert_eq!(leave_from(Some(still), true, cancelled), None);
        assert_eq!(leave_from(None, true, cancelled), None);
    }

    #[test]
    fn a_late_recorder_holds_the_dial_at_zero_then_the_dot_shows() {
        let start = Instant::now();
        let after = |ms: u64| start + Duration::from_millis(ms);
        let c = clock(start);
        // Past 0 with no recording yet: the empty dial stays, unchanged from frame to frame.
        let held = c.at(after(3_400)).unwrap();
        assert_eq!((held.number, held.dot, held.opacity), (0, 0.0, 1.0));
        assert_eq!(c.at(after(3_900)), Some(held));
        // The recording starts at 4 s: the dot from then, gone 166 ms later.
        let zero = Clock {
            zero: Some((after(4_000), held)),
            ..c
        };
        assert_eq!(zero.at(after(4_083)).map(|f| f.dot), Some(1.0));
        assert!(zero.at(after(4_165)).is_some());
        assert_eq!(zero.at(after(4_166)), None);
    }

    /// The window as the helper's loop drives it, frame by frame at 60 Hz with the states
    /// as they came on a real PC (the count from its start, the recorder ready at
    /// 414 ms, the recording from 3 001 ms): every digit is painted in full, then the empty
    /// ring, the dot, and the disc leaving until the window hides. Nothing shows.
    #[test]
    fn every_digit_and_the_ending_are_painted_frame_by_frame() {
        let Ok(renderer) = Renderer::new(snip_render::Backend::Software) else {
            panic!("no software renderer");
        };
        let zone = Rect {
            left: 100,
            top: 200,
            right: 740,
            bottom: 560,
        };
        let Ok(mut c) = Countdown::new(&renderer, zone, SCREEN, 100, true) else {
            panic!("no countdown");
        };
        c.layer.show_window = |_| {};
        let t0 = Instant::now();
        c.start(t0);
        let mut painted = Vec::new();
        let mut gone_at = None;
        for frame in 0..300u64 {
            let ms = frame * 1_000 / 60;
            let now = t0 + Duration::from_millis(ms);
            if ms >= 3_001 {
                c.zero(now);
            }
            if c.needs_frame(now) {
                assert!(c.frame(now, true, [215, 120, 0, 255]).is_ok());
                painted.extend(c.painted);
            }
            if c.over() {
                gone_at = Some(ms);
                break;
            }
        }
        for n in [3, 2, 1] {
            assert!(
                painted.iter().any(|f| f.number == n && f.digit >= 1.0),
                "{n} never painted in full"
            );
        }
        assert!(
            painted
                .iter()
                .any(|f| f.number == 0 && f.left == 0.0 && f.dot == 0.0 && f.opacity == 1.0),
            "the empty ring"
        );
        assert!(painted.iter().any(|f| f.dot >= 1.0), "the dot");
        assert!(
            painted.iter().any(|f| f.dot >= 1.0 && f.opacity < 1.0),
            "the disc leaving"
        );
        assert!(
            gone_at.is_some_and(|ms| (3_167..3_217).contains(&ms)),
            "{gone_at:?}"
        );
        assert!(!c.layer.shown());
    }

    /// The count as the helper's loop schedules it ([`crate::helper::loop_wait_ms`]): right
    /// after a frame, in the same millisecond, the loop asks whether another is needed; if
    /// so it waits for the frame clock (60 Hz here), otherwise until its next due time, the
    /// count's next second (the only time the count gives it). On a real PC
    /// (2026-12-04) the loop slept from second to second: the "2" and the "1" were painted
    /// once each, as they came in, nearly transparent.
    #[test]
    fn the_loop_keeps_framing_the_count_between_its_seconds() {
        let Ok(renderer) = Renderer::new(snip_render::Backend::Software) else {
            panic!("no software renderer");
        };
        let zone = Rect {
            left: 100,
            top: 200,
            right: 740,
            bottom: 560,
        };
        let Ok(mut c) = Countdown::new(&renderer, zone, SCREEN, 100, true) else {
            panic!("no countdown");
        };
        c.layer.show_window = |_| {};
        let t0 = Instant::now();
        c.start(t0);
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let mut painted = Vec::new();
        let mut ms = 0;
        while ms < 3_000 {
            if c.needs_frame(at(ms)) {
                assert!(c.frame(at(ms), true, [215, 120, 0, 255]).is_ok());
                painted.extend(c.painted.map(|f| (ms, f)));
            }
            let animating = c.needs_frame(at(ms));
            let next_second = (ms / 1_000 + 1) * 1_000;
            let wait = crate::helper::loop_wait_ms(animating, || {
                (Some(Duration::from_millis(next_second - ms)), false)
            });
            ms += if animating {
                u64::from(wait).min(16)
            } else {
                u64::from(wait)
            };
        }
        for n in [3, 2, 1] {
            assert!(
                painted.iter().any(|(_, f)| f.number == n && f.digit >= 1.0),
                "{n} never painted in full: painted at {:?}",
                painted.iter().map(|(ms, _)| ms).collect::<Vec<_>>()
            );
        }
        let longest_gap = painted
            .windows(2)
            .map(|w| w[1].0 - w[0].0)
            .max()
            .unwrap_or(u64::MAX);
        assert!(
            longest_gap <= 16,
            "a gap of {longest_gap} ms between frames"
        );
    }

    /// The frame that first shows the countdown asks for one more paint at the next frame
    /// (as the border and record bar do), so "3" is not blank for a full second when
    /// animation effects are off; after that, a still countdown paints no more until the
    /// next second. Nothing shows: the window stays hidden.
    #[test]
    fn the_frame_that_shows_the_countdown_asks_for_a_paint_after_it() {
        let Ok(renderer) = Renderer::new(snip_render::Backend::Software) else {
            panic!("no software renderer");
        };
        let zone = Rect {
            left: 100,
            top: 200,
            right: 740,
            bottom: 560,
        };
        let Ok(mut c) = Countdown::new(&renderer, zone, SCREEN, 100, false) else {
            panic!("no countdown");
        };
        c.layer.show_window = |_| {};
        let t0 = Instant::now();
        c.start(t0);
        assert!(c.frame(t0, true, [215, 120, 0, 255]).is_ok());
        assert!(c.layer.shown());
        assert!(c.stale, "one more paint once it shows");
        assert!(c.needs_frame(t0));
        assert!(c.frame(t0, true, [215, 120, 0, 255]).is_ok());
        assert!(!c.stale);
        assert!(!c.needs_frame(t0));
    }

    #[test]
    fn the_disc_is_centred_on_the_zone() {
        let zone = Rect {
            left: 100,
            top: 100,
            right: 1380,
            bottom: 820,
        };
        let (window, centre) = countdown_place(zone, SCREEN, 100);
        assert_eq!(
            Point {
                x: window.left + centre.x,
                y: window.top + centre.y
            },
            Point { x: 740, y: 460 }
        );
        // The disc (96 DIPs) and its reach fit in the window on every side.
        assert!(centre.x >= 48 && centre.y >= 48);
        assert_eq!(window.right - window.left, 2 * centre.x);
    }

    /// A zone smaller than the disc, the record bar just below it (198 x 56, as in the
    /// user's video of 2026-12-15): the disc moves above, clear of the bar; with no room
    /// above (the zone at the top of the screen), it goes below the bar instead.
    #[test]
    fn the_disc_never_covers_the_record_bar_of_a_small_zone() {
        let bar = |zone: Rect, scale| record_bar_counting(zone, SCREEN, scale, &COUNTING).rect;
        for scale in [100, 150, 200] {
            let zone = Rect {
                left: 900,
                top: 600,
                right: 1098,
                bottom: 656,
            };
            let (window, _) = countdown_place(zone, SCREEN, scale);
            assert!(window.intersect(&bar(zone, scale)).is_none(), "{scale}%");
            assert!(
                window.bottom <= bar(zone, scale).top,
                "{scale}%: above the bar"
            );
            let top = Rect {
                top: 0,
                bottom: 56,
                ..zone
            };
            let (window, _) = countdown_place(top, SCREEN, scale);
            assert!(window.intersect(&bar(top, scale)).is_none(), "{scale}%");
            assert!(window.top >= SCREEN.top, "{scale}%: on the screen");
        }
    }

    /// "Animation effects" turned off while a cancelled countdown leaves: it is gone at the
    /// next frame.
    #[test]
    fn effects_off_ends_a_leaving_countdown_at_the_next_frame() {
        let renderer = Renderer::new(snip_render::Backend::Software).unwrap();
        let mut c = Countdown::new(&renderer, SCREEN, SCREEN, 100, true).unwrap();
        c.layer.show_window = |_| {};
        let t0 = Instant::now();
        let at = |ms| t0 + Duration::from_millis(ms);
        let accent = [215, 120, 0, 255];
        c.start(t0);
        c.frame(at(500), true, accent).unwrap();
        c.cancel(at(510));
        c.frame(at(520), true, accent).unwrap();
        assert!(c.running(), "it leaves over 83 ms");
        c.set_animate(false);
        assert!(c.needs_frame(at(524)));
        c.frame(at(524), true, accent).unwrap();
        assert!(c.over() && !c.layer.shown());
    }
}
