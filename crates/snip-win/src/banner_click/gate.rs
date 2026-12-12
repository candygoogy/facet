//! What the banner-click hook does with one mouse event: the pure part of
//! [`super::BannerClick`], kept apart so it can be tested without a hook.

use snip_geometry::{Point, Rect};

/// The mouse events the gate tells apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MouseEv {
    /// The pointer moved.
    Move,
    /// The main button went down.
    LeftDown,
    /// The main button came up.
    LeftUp,
    /// Anything else: the other buttons, the wheels.
    Other,
}

/// What the hook does with the event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Verdict {
    /// Hand it on untouched.
    Pass,
    /// Hand it on (the pointer must move), and tell the overlay the fed press moved: the
    /// pointer is over the banner, so the overlay gets no move message of its own.
    PassFeedMove,
    /// Swallow it and give the overlay the press: it landed on the banner.
    SwallowFeedDown,
    /// Swallow it and give the overlay the release of the press it was given, wherever the
    /// release lands, so Windows never sees a release without its press.
    SwallowFeedUp,
}

/// The banner's rectangle and whether a press taken from it is under way.
#[derive(Debug, Default)]
pub(crate) struct Gate {
    banner: Option<Rect>,
    fed: bool,
}

impl Gate {
    /// A gate for a banner at `rect`.
    pub(crate) fn new(rect: Rect) -> Self {
        Gate {
            banner: Some(rect),
            fed: false,
        }
    }

    /// The banner is now at `rect`, or has left the screen (`None`).
    pub(crate) fn set_banner(&mut self, rect: Option<Rect>) {
        self.banner = rect.filter(|r| !r.is_empty());
    }

    /// The banner's rectangle, while it is on screen.
    pub(crate) fn banner(&self) -> Option<Rect> {
        self.banner
    }

    /// A press taken from the banner is under way.
    pub(crate) fn fed(&self) -> bool {
        self.fed
    }

    /// Whether a main-button press at `p` would be taken: the hook checks the banner is
    /// still there before it asks [`Gate::on`].
    pub(crate) fn takes(&self, p: Point) -> bool {
        !self.fed && self.banner.is_some_and(|r| r.contains(p))
    }

    /// Whether the mouse hook is still needed: a banner on screen, or a fed press whose
    /// release must still be taken.
    pub(crate) fn wants_hook(&self) -> bool {
        self.banner.is_some() || self.fed
    }

    /// The overlay could not be given the press just decided: it goes on to Windows after
    /// all, and its release with it.
    pub(crate) fn feed_failed(&mut self) {
        self.fed = false;
    }

    /// The verdict for `ev` with the pointer at `p`.
    pub(crate) fn on(&mut self, ev: MouseEv, p: Point) -> Verdict {
        match ev {
            MouseEv::LeftDown if self.takes(p) => {
                self.fed = true;
                Verdict::SwallowFeedDown
            }
            MouseEv::LeftUp if self.fed => {
                self.fed = false;
                Verdict::SwallowFeedUp
            }
            MouseEv::Move if self.fed && self.banner.is_some_and(|r| r.contains(p)) => {
                Verdict::PassFeedMove
            }
            _ => Verdict::Pass,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BANNER: Rect = Rect {
        left: 100,
        top: 100,
        right: 500,
        bottom: 300,
    };
    const IN: Point = Point { x: 200, y: 200 };
    const OUT: Point = Point { x: 50, y: 50 };

    #[test]
    fn a_press_on_the_banner_goes_to_the_overlay_until_its_release_wherever_that_lands() {
        let mut g = Gate::new(BANNER);
        // Elsewhere, and the other buttons even on the banner, nothing is touched.
        assert_eq!(g.on(MouseEv::Move, IN), Verdict::Pass);
        assert_eq!(g.on(MouseEv::LeftDown, OUT), Verdict::Pass);
        assert_eq!(g.on(MouseEv::LeftUp, OUT), Verdict::Pass);
        assert_eq!(g.on(MouseEv::Other, IN), Verdict::Pass);
        // On the banner: taken, and its moves over the banner fed (the overlay hears its
        // own moves elsewhere).
        assert_eq!(g.on(MouseEv::LeftDown, IN), Verdict::SwallowFeedDown);
        assert_eq!(g.on(MouseEv::Move, IN), Verdict::PassFeedMove);
        assert_eq!(g.on(MouseEv::Move, OUT), Verdict::Pass);
        assert_eq!(g.on(MouseEv::Move, IN), Verdict::PassFeedMove);
        // The banner leaves mid-drag: the release is still taken, then the hook can go.
        g.set_banner(None);
        assert!(g.wants_hook());
        assert_eq!(g.on(MouseEv::Move, IN), Verdict::Pass);
        assert_eq!(g.on(MouseEv::LeftUp, OUT), Verdict::SwallowFeedUp);
        assert!(!g.wants_hook());
        assert_eq!(g.on(MouseEv::LeftDown, IN), Verdict::Pass);
        // A press the overlay could not be given goes on to Windows, and so does its release.
        g.set_banner(Some(BANNER));
        assert_eq!(g.on(MouseEv::LeftDown, IN), Verdict::SwallowFeedDown);
        g.feed_failed();
        assert_eq!(g.on(MouseEv::LeftUp, IN), Verdict::Pass);
    }
}
