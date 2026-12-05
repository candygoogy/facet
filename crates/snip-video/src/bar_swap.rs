//! How the record bar changes width without resizing a window that shows.
//!
//! Windows does not apply a window's new rectangle and its new content on the same frame:
//! a bar resized while it showed could show its old content in its new rectangle for a
//! frame, Stop poking past its right edge. So the bar has two windows. When its width
//! changes, the hidden one (the spare) is laid out at the new rectangle, its right edge
//! where the shown one's is, shown transparent directly under it and painted
//! ([`Step::Prepare`]); on the next frame it turns opaque ([`Step::Reveal`]); on the one
//! after, the old window turns click-through, hands the keyboard focus on
//! ([`Step::Hand`]) and fades out on top of the new one over [`FAST_MS`] on
//! [`decelerate`] ([`Step::Fade`]), then hides ([`Step::Hide`]) and is the next spare.
//! Their right parts, Stop included, are the same pixels, so only the front slot changes
//! under the fade. With Windows' "Animation effects" off the old window hides at once on
//! the hand-over. At the Start the first window shows the Start bar, still, and the same
//! one change turns it into the record bar at the time's width.
//!
//! This is the order of those steps alone; [`crate::control_bar`] does them.

use std::time::Instant;

use snip_geometry::design::motion::FAST_MS;
use snip_render::decelerate;

/// One thing to do to the bar's windows, by their index (0 or 1).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Step {
    /// Lay window `new` out at the new rectangle, transparent, show it directly under
    /// window `under`, then paint it whole. From now on `new` is the front: the one
    /// painted, whose layout the bar's input is read in.
    Prepare {
        /// The spare, now the front.
        new: usize,
        /// The window that showed until now.
        under: usize,
    },
    /// The new window takes the bar's opacity, under the old one: its first present while
    /// shown is on screen by now.
    Reveal(usize),
    /// The old window lets the pointer through to the new one under it, and the keyboard
    /// focus (and what Narrator was told) moves to the new one.
    Hand {
        /// The old window.
        old: usize,
    },
    /// The old window's opacity, 1 to 0.
    Fade {
        /// The old window.
        old: usize,
        /// Its opacity.
        opacity: f32,
    },
    /// The old window hides; it is the spare.
    Hide {
        /// The old window.
        old: usize,
    },
}

/// Where a change of windows is.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Phase {
    /// One window shows.
    Still,
    /// The new window shows transparent under the old.
    Prepared,
    /// The new window is opaque under the old.
    Revealed,
    /// The old window fades out on top since this moment.
    Fading(Instant),
}

/// The bar's two windows' roles: which is the front, and how far a change has got.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Swap {
    front: usize,
    phase: Phase,
}

impl Default for Swap {
    fn default() -> Swap {
        Swap::new()
    }
}

impl Swap {
    /// Window 0 shows; window 1 is the spare.
    pub fn new() -> Swap {
        Swap {
            front: 0,
            phase: Phase::Still,
        }
    }

    /// The front window: the one painted, the one that ends up showing.
    pub fn front(&self) -> usize {
        self.front
    }

    /// The other window: the spare while still, the one going away during a change.
    pub fn other(&self) -> usize {
        1 - self.front
    }

    /// Whether no change runs: a new one can begin.
    pub fn still(&self) -> bool {
        self.phase == Phase::Still
    }

    /// A new rectangle is wanted: the spare becomes the front, to be prepared. `None`
    /// while a change runs: the next one waits for it to end.
    pub fn begin(&mut self) -> Option<Step> {
        if !self.still() {
            return None;
        }
        let under = self.front;
        self.front = 1 - under;
        self.phase = Phase::Prepared;
        Some(Step::Prepare {
            new: self.front,
            under,
        })
    }

    /// The steps of the frame at `now`, after the one that prepared or revealed: the
    /// fade's opacity follows `now`; with `animate` false (Windows' "Animation effects"
    /// off) the old window hides at the hand-over.
    pub fn frame(&mut self, now: Instant, animate: bool) -> Vec<Step> {
        let old = self.other();
        match self.phase {
            Phase::Still => Vec::new(),
            Phase::Prepared => {
                self.phase = Phase::Revealed;
                vec![Step::Reveal(self.front)]
            }
            Phase::Revealed if animate => {
                self.phase = Phase::Fading(now);
                vec![Step::Hand { old }, Step::Fade { old, opacity: 1.0 }]
            }
            Phase::Revealed => {
                self.phase = Phase::Still;
                vec![Step::Hand { old }, Step::Hide { old }]
            }
            Phase::Fading(start) => {
                let ms = now.saturating_duration_since(start).as_secs_f32() * 1000.0;
                let t = ms / FAST_MS as f32;
                if t >= 1.0 || !animate {
                    self.phase = Phase::Still;
                    vec![Step::Hide { old }]
                } else {
                    vec![Step::Fade {
                        old,
                        opacity: 1.0 - decelerate(t),
                    }]
                }
            }
        }
    }

    /// Ends a running change at once (the bar moves, leaves or hides): the new window
    /// shows and takes over, the old one hides.
    pub fn finish(&mut self) -> Vec<Step> {
        let (new, old) = (self.front, self.other());
        let steps = match self.phase {
            Phase::Still => Vec::new(),
            Phase::Prepared => vec![Step::Reveal(new), Step::Hand { old }, Step::Hide { old }],
            Phase::Revealed => vec![Step::Hand { old }, Step::Hide { old }],
            Phase::Fading(_) => vec![Step::Hide { old }],
        };
        self.phase = Phase::Still;
        steps
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    /// A change of width: the spare is prepared under the front and becomes the front; it
    /// is revealed on the next frame, then the old one is handed over (click-through, the
    /// focus moved) and fades out over 167 ms on decelerate, then hides. The next change
    /// uses the old window as its spare.
    #[test]
    fn the_spare_is_prepared_under_then_the_old_window_fades_and_the_roles_swap() {
        let t0 = Instant::now();
        let mut s = Swap::new();
        assert_eq!((s.front(), s.other()), (0, 1));
        assert_eq!(s.begin(), Some(Step::Prepare { new: 1, under: 0 }));
        assert_eq!(s.front(), 1, "the new window is painted from the start");
        assert_eq!(s.begin(), None, "a second change waits for this one");
        assert_eq!(s.frame(t0, true), [Step::Reveal(1)]);
        assert_eq!(
            s.frame(t0 + ms(4), true),
            [
                Step::Hand { old: 0 },
                Step::Fade {
                    old: 0,
                    opacity: 1.0
                }
            ]
        );
        let mut last = 1.0;
        for at in [10, 40, 83, 120, 160] {
            let steps = s.frame(t0 + ms(4 + at), true);
            let [Step::Fade { old: 0, opacity }] = steps[..] else {
                panic!("{steps:?} at {at} ms");
            };
            assert!(opacity < last && opacity > 0.0, "{opacity} at {at} ms");
            last = opacity;
        }
        // Decelerate: most of the fade is done by half its time.
        let steps = s.frame(t0 + ms(4 + 83), true);
        assert!(matches!(steps[..], [Step::Fade { opacity, .. }] if opacity < 0.2));
        assert!(!s.still());
        assert_eq!(s.frame(t0 + ms(4 + 167), true), [Step::Hide { old: 0 }]);
        assert!(s.still());
        assert_eq!(s.frame(t0 + ms(400), true), []);
        assert_eq!(s.begin(), Some(Step::Prepare { new: 0, under: 1 }));
    }

    /// With "Animation effects" off the change is a plain swap: prepared under, revealed,
    /// then the old window hides as it hands over.
    #[test]
    fn without_animations_the_old_window_hides_at_the_hand_over() {
        let t0 = Instant::now();
        let mut s = Swap::new();
        assert!(s.begin().is_some());
        assert_eq!(s.frame(t0, false), [Step::Reveal(1)]);
        assert_eq!(
            s.frame(t0, false),
            [Step::Hand { old: 0 }, Step::Hide { old: 0 }]
        );
        assert!(s.still() && s.front() == 1);
    }

    /// A change cut short (the bar moves, leaves or hides) ends with the new window shown
    /// and in charge, the old one hidden, whatever step it had reached.
    #[test]
    fn a_change_cut_short_leaves_the_new_window_in_charge() {
        let t0 = Instant::now();
        let mut s = Swap::new();
        assert_eq!(s.finish(), []);
        assert!(s.begin().is_some());
        assert_eq!(
            s.finish(),
            [
                Step::Reveal(1),
                Step::Hand { old: 0 },
                Step::Hide { old: 0 }
            ]
        );
        assert!(s.still() && s.front() == 1);
        assert!(s.begin().is_some());
        let _ = s.frame(t0, true);
        assert_eq!(s.finish(), [Step::Hand { old: 1 }, Step::Hide { old: 1 }]);
        assert!(s.begin().is_some());
        let _ = s.frame(t0, true);
        let _ = s.frame(t0, true);
        assert_eq!(s.finish(), [Step::Hide { old: 0 }]);
        assert!(s.still() && s.front() == 1);
    }
}
