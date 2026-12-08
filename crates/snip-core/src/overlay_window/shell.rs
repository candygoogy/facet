//! The overlay opened over a shell surface (Start, Search, the notification centre, quick
//! settings): the frozen picture holds it, but the live surface stays above the overlay (a
//! higher z-band) and Windows refuses the overlay the foreground while it is up, so the
//! user could not select inside it. Snipping Tool has the same limit; snip dismisses the
//! surface once the overlay shows, off the first frame's path, then takes the foreground.
//!
//! How (`SNIP_START_DISMISS`, for comparing them on a real Start menu):
//! - `esc` (the default): an Esc, sent only while the shell surface is the foreground window
//!   and Win, Ctrl and Alt are up (so it is no shortcut), tagged so snip's hook hands it on.
//!   Every one of those surfaces closes on Esc. Taking the foreground is tried meanwhile, as
//!   it costs nothing and would let the surface close by itself.
//! - `focus`: only taking the foreground again, so the surface closes as it does when
//!   another window is activated.
//! - `off`: nothing; the overlay takes its keys from the hook, as before.

use std::sync::OnceLock;
use std::time::Duration;

/// How a shell surface is dismissed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DismissMethod {
    Off,
    Focus,
    Esc,
}

impl DismissMethod {
    /// From `SNIP_START_DISMISS`'s value: `off`, `focus` or `esc`; anything else (or none)
    /// is the default, `esc`.
    pub(super) fn parse(value: Option<&str>) -> DismissMethod {
        match value.map(str::trim) {
            Some(v) if v.eq_ignore_ascii_case("off") => DismissMethod::Off,
            Some(v) if v.eq_ignore_ascii_case("focus") => DismissMethod::Focus,
            _ => DismissMethod::Esc,
        }
    }

    pub(super) fn from_env() -> DismissMethod {
        static METHOD: OnceLock<DismissMethod> = OnceLock::new();
        *METHOD.get_or_init(|| {
            DismissMethod::parse(std::env::var("SNIP_START_DISMISS").ok().as_deref())
        })
    }
}

/// How often the dismissal looks again, while it runs.
pub(super) const DISMISS_EVERY_MS: u32 = 10;
/// The longest it runs: after that the overlay stays as it is, its keys from the hook.
const DISMISS_FOR: Duration = Duration::from_secs(2);
/// How many times the foreground is taken while the surface is up, in the `esc` method.
const FOCUS_TRIES: u32 = 3;
/// How many Esc presses at most: a second one in case the first only cleared Search's
/// text or went back a page in Start.
const ESCAPES: u32 = 2;
/// How long after an Esc the surface is given to go before another is sent.
const ESCAPE_GAP: Duration = Duration::from_millis(400);

/// What the dismissal knows on one of its ticks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct DismissView {
    pub(super) method: DismissMethod,
    /// Since the dismissal started.
    pub(super) elapsed: Duration,
    /// Since the last Esc was sent, if one was.
    pub(super) since_escape: Option<Duration>,
    pub(super) escapes: u32,
    pub(super) focus_tries: u32,
    /// One of the overlay's windows is the foreground window.
    pub(super) ours: bool,
    /// The foreground window is a shell surface.
    pub(super) shell: bool,
    /// There is no foreground window (a switch under way).
    pub(super) none: bool,
    /// Win, Ctrl or Alt is down.
    pub(super) modifiers: bool,
}

/// What the dismissal does on that tick.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DismissStep {
    /// Nothing now; look again on the next tick.
    Wait,
    /// Take the foreground for the overlay.
    TakeForeground,
    /// Send the shell surface an Esc.
    SendEscape,
    /// The overlay is in front: its keys are its own again.
    Done,
    /// Out of time: the overlay stays as it is.
    GiveUp,
}

/// The dismissal's decision on one tick. Once the surface has gone (another window in
/// front) the overlay takes the foreground, whatever the method.
pub(super) fn dismiss_step(v: DismissView) -> DismissStep {
    if v.ours {
        return DismissStep::Done;
    }
    if v.elapsed >= DISMISS_FOR || v.method == DismissMethod::Off {
        return DismissStep::GiveUp;
    }
    if v.none {
        return DismissStep::Wait;
    }
    if !v.shell {
        return DismissStep::TakeForeground;
    }
    match v.method {
        DismissMethod::Off => DismissStep::GiveUp,
        DismissMethod::Focus => DismissStep::TakeForeground,
        DismissMethod::Esc if v.modifiers && v.focus_tries < FOCUS_TRIES => {
            DismissStep::TakeForeground
        }
        DismissMethod::Esc if v.modifiers => DismissStep::Wait,
        DismissMethod::Esc
            if v.escapes < ESCAPES && v.since_escape.is_none_or(|d| d >= ESCAPE_GAP) =>
        {
            DismissStep::SendEscape
        }
        DismissMethod::Esc => DismissStep::Wait,
    }
}

/// How long, after the dismissal brought the overlay in front, a focus loss is taken for
/// the shell handing the foreground back to the program that had it before the surface
/// opened (it lands 60 to 100 ms after, measured on one PC): the overlay takes
/// the foreground back, or its keys come from the hook, instead of cancelling. A second
/// leaves ten times that margin for a slow or busy PC while being shorter than anyone
/// takes to look at the frozen picture and switch away on purpose; the user's first press
/// or key in the overlay ends it sooner, as any focus loss after that is theirs.
pub(super) const HANDOVER_GRACE: Duration = Duration::from_secs(1);

/// The shell's handover after a dismissal, while [`HANDOVER_GRACE`] runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Handover {
    /// The overlay's window that takes the foreground back.
    pub(super) target: isize,
    /// When the overlay came in front.
    pub(super) since: std::time::Instant,
}

impl Handover {
    /// Whether a focus loss at `now` still belongs to the handover.
    pub(super) fn on(self, now: std::time::Instant) -> bool {
        in_handover(now.saturating_duration_since(self.since))
    }
}

/// Whether a focus loss `since_in_front` after the overlay came in front, past a
/// dismissal, belongs to the shell's handover.
pub(super) fn in_handover(since_in_front: Duration) -> bool {
    since_in_front < HANDOVER_GRACE
}

/// Where the dismissal of a shell surface is, for one open overlay.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ShellCheck {
    /// Nothing to do: the overlay got the foreground, or opened without it on purpose.
    Idle,
    /// Shown without getting the foreground it asked for: the next tick looks whether a
    /// shell surface is in front. `target` is the window that takes the foreground.
    Pending {
        target: isize,
    },
    Running(ShellDismiss),
}

/// A dismissal under way.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ShellDismiss {
    pub(super) surface: snip_win::ShellSurface,
    pub(super) method: DismissMethod,
    pub(super) target: isize,
    pub(super) started: std::time::Instant,
    pub(super) escapes: u32,
    pub(super) last_escape: Option<std::time::Instant>,
    pub(super) focus_tries: u32,
    /// The last time the foreground was taken, and how it went.
    pub(super) last_try: Option<snip_win::ForegroundTry>,
    /// When the surface was first seen gone (another window, or none, in front).
    pub(super) gone: Option<std::time::Instant>,
}

/// How long after a shell surface is dismissed (or focus is taken directly from it)
/// client-area animations stay suppressed, giving `StartMenuExperienceHost.exe` time to
/// handle its async `WM_ACTIVATE(WA_INACTIVE)` or `VK_ESCAPE` before animations come back.
pub(super) const ANIMATION_SETTLE: Duration = Duration::from_millis(150);

/// Holds a client-area animation suppression guard across shell-surface dismissal and its
/// post-dismissal settle grace ([`ANIMATION_SETTLE`]).
#[derive(Debug)]
pub(super) struct ShellAnimHold<G = snip_win::ClientAreaAnimationGuard> {
    _guard: G,
    restore_at: Option<std::time::Instant>,
}

impl<G> ShellAnimHold<G> {
    /// Holds `guard` while a shell-surface dismissal is still running.
    pub(super) fn while_dismissing(guard: G) -> Self {
        Self {
            _guard: guard,
            restore_at: None,
        }
    }

    /// Starts the [`ANIMATION_SETTLE`] grace window from `now`.
    pub(super) fn settle_from(&mut self, now: std::time::Instant) {
        self.restore_at = Some(now + ANIMATION_SETTLE);
    }

    /// Whether the settle grace has elapsed and the guard may be dropped.
    pub(super) fn ready_to_release(&self, now: std::time::Instant) -> bool {
        self.restore_at.is_some_and(|at| now >= at)
    }

    /// Milliseconds remaining until the settle deadline, clamped to at least 1 ms for
    /// `SetTimer`, or `None` while still dismissing without a deadline.
    pub(super) fn remaining_ms(&self, now: std::time::Instant) -> Option<u32> {
        self.restore_at.map(|at| {
            u32::try_from(at.saturating_duration_since(now).as_millis())
                .unwrap_or(u32::MAX)
                .max(1)
        })
    }
}
