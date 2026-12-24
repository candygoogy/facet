//! A copy confirmed in place: when a bar
//! already shows what was copied (the colour picker's value, a QR chip's text), its copy
//! button swaps Copy's glyph for a check for [`COPIED_SHOWS`], its tooltip "Copied",
//! instead of a toast. The window keeps a [`CopiedCheck`] and marks its controls with it
//! ([`Control::copied`]); the glyphs cross-fade ([`CopyFades`]): the one leaving over
//! [`COPIED_OUT`] on [`accelerate`], then the one coming over [`COPIED_IN`] on
//! [`decelerate`]. Nothing moves or changes size.

use std::time::{Duration, Instant};

use snip_geometry::RectF;

use super::paint::{fade, glyph};
use super::toast::ToastKind;
use super::{Chip, Control, ControlId};
use crate::easing::{accelerate, decelerate};
use crate::painter::{Painter, TextStyle};

/// The check: Segoe Fluent Icons' Accept, the check mark drawn as large as Copy's glyph
/// (CheckMark, E73E, is a check box's, a third smaller).
pub const COPIED_GLYPH: char = '\u{E8FB}';
/// The copy button's tooltip while it shows the check.
pub const COPIED_TIP: &str = "Copied";
/// How long the check shows after a copy: a done toast's hold.
pub const COPIED_SHOWS: Duration = ToastKind::Done.hold();
/// How long the glyph leaving takes to fade out (WinUI's ControlFasterAnimationDuration).
pub const COPIED_OUT: Duration = Duration::from_millis(snip_geometry::design::motion::FASTER_MS);
/// How long the glyph coming takes to fade in once the other has gone (the toast's
/// fade-in): the swap is over in WinUI's ControlNormalAnimationDuration, 250 ms.
pub const COPIED_IN: Duration = Duration::from_millis(snip_geometry::design::motion::FAST_MS);

/// Whether `id` is a copy button that confirms a copy in place.
pub fn confirms_copy(id: ControlId) -> bool {
    matches!(
        id,
        ControlId::HexValue | ControlId::RgbValue | ControlId::QrCopy(_)
    )
}

/// Which copy button of a window shows the check, from its copy on. One at a time: a new
/// copy moves it (or starts it again on the same button).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CopiedCheck {
    shown: Option<(ControlId, Instant)>,
}

impl CopiedCheck {
    /// Button `id` copied at `now`: its check shows for [`COPIED_SHOWS`] from now.
    pub fn copied(&mut self, id: ControlId, now: Instant) {
        self.shown = Some((id, now));
    }

    /// The check goes at once (the picker left, its value changed).
    pub fn clear(&mut self) {
        self.shown = None;
    }

    /// The button showing the check, if any.
    pub fn id(&self) -> Option<ControlId> {
        self.shown.map(|(id, _)| id)
    }

    /// When the check showing goes back to Copy's glyph.
    pub fn ends(&self) -> Option<Instant> {
        self.shown.map(|(_, at)| at + COPIED_SHOWS)
    }

    /// Ends the check once its time is over at `now`; true when it ended now.
    pub fn expire(&mut self, now: Instant) -> bool {
        let over = self.ends().is_some_and(|end| now >= end);
        if over {
            self.shown = None;
        }
        over
    }

    /// Marks each copy button of `controls`, all those the window shows at `now`:
    /// [`Control::copied`] on the one showing the check, off on the others. The check ends
    /// once its time is over, or once its button is not among them (the picker left, its
    /// value shown in another format, the chips gone).
    pub fn mark<'c>(&mut self, controls: impl IntoIterator<Item = &'c mut Control>, now: Instant) {
        self.expire(now);
        let mut shown = false;
        for c in controls.into_iter().filter(|c| confirms_copy(c.id)) {
            c.copied = self.id() == Some(c.id);
            shown |= c.copied;
        }
        if !shown {
            self.shown = None;
        }
    }

    /// The check started `by` earlier, as if that much time had passed (tests).
    pub fn age_by(&mut self, by: Duration) {
        if let Some((_, at)) = &mut self.shown {
            *at = at.checked_sub(by).unwrap_or(*at);
        }
    }
}

/// A copy button's glyphs while they cross-fade.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CopyFade {
    /// The button.
    pub id: ControlId,
    /// The opacity of Copy's glyph, 0.0 to 1.0.
    pub copy: f32,
    /// The opacity of the check, 0.0 to 1.0.
    pub check: f32,
}

/// One copy button as last seen.
#[derive(Debug, Clone, Copy)]
struct Seen {
    id: ControlId,
    copied: bool,
    /// When it last turned, while it may still fade.
    since: Option<Instant>,
}

/// The whole swap: out, then in.
const SWAP: Duration = COPIED_OUT.saturating_add(COPIED_IN);

/// The copy buttons' cross-fades. Tell it about the controls before painting
/// ([`CopyFades::update`]), then paint [`CopyFades::fades`].
#[derive(Debug, Clone)]
pub struct CopyFades {
    enabled: bool,
    seen: Vec<Seen>,
}

impl CopyFades {
    /// `enabled` is Windows' "Animation effects" setting: without it the glyphs swap at once.
    pub fn new(enabled: bool) -> CopyFades {
        CopyFades {
            enabled,
            seen: Vec::new(),
        }
    }

    /// Windows' "Animation effects" turned `on` or off: turned off, each glyph is the one
    /// it goes to at once.
    pub fn set_enabled(&mut self, on: bool) {
        self.enabled = on;
        if !on {
            for s in &mut self.seen {
                s.since = None;
            }
        }
    }

    /// Starts the fade of each copy button of `controls` that turned since the last update
    /// (one seen for the first time shows as it is); forgets those no longer there.
    pub fn update<'c>(&mut self, controls: impl IntoIterator<Item = &'c Control>, now: Instant) {
        let mut seen = Vec::with_capacity(self.seen.len());
        for c in controls.into_iter().filter(|c| confirms_copy(c.id)) {
            let since = match self.seen.iter().find(|s| s.id == c.id) {
                Some(s) if s.copied == c.copied => s.since,
                Some(_) if self.enabled => Some(now),
                _ => None,
            };
            seen.push(Seen {
                id: c.id,
                copied: c.copied,
                since,
            });
        }
        self.seen = seen;
    }

    /// The chips' copy buttons, for [`CopyFades::update`].
    pub fn update_chips(&mut self, chips: &[Chip], now: Instant) {
        self.update(chips.iter().map(|c| &c.copy), now);
    }

    /// The fades at `now`.
    pub fn fades(&self, now: Instant) -> Vec<CopyFade> {
        self.seen
            .iter()
            .filter_map(|s| {
                let t = now.saturating_duration_since(s.since?);
                if t >= SWAP {
                    return None;
                }
                let out = 1.0 - accelerate(t.as_secs_f32() / COPIED_OUT.as_secs_f32());
                let came = decelerate(
                    t.saturating_sub(COPIED_OUT).as_secs_f32() / COPIED_IN.as_secs_f32(),
                );
                let (copy, check) = if s.copied { (out, came) } else { (came, out) };
                Some(CopyFade {
                    id: s.id,
                    copy,
                    check,
                })
            })
            .collect()
    }

    /// Whether a fade still runs at `now`.
    pub fn running(&self, now: Instant) -> bool {
        self.seen.iter().any(|s| {
            s.since
                .is_some_and(|t| now.saturating_duration_since(t) < SWAP)
        })
    }
}

/// How copy button `c`'s glyph paints in `r` with `style`: `copy` in `ink`, or while
/// [`Control::copied`] the check in `check` (the theme's SystemFillColorSuccess), the two
/// cross-fading by its fade among `fades`.
#[allow(clippy::too_many_arguments, reason = "one glyph's full description")]
pub(crate) fn paint_copy_glyph(
    p: &mut Painter<'_>,
    c: &Control,
    copy: char,
    r: RectF,
    style: &TextStyle,
    ink: [u8; 4],
    check: [u8; 4],
    fades: &[CopyFade],
) {
    match fades.iter().find(|f| f.id == c.id) {
        Some(f) => {
            if f.copy > 0.0 {
                glyph(p, copy, r, style, fade(ink, f.copy));
            }
            if f.check > 0.0 {
                glyph(p, COPIED_GLYPH, r, style, fade(check, f.check));
            }
        }
        None if c.copied => glyph(p, COPIED_GLYPH, r, style, check),
        None => glyph(p, copy, r, style, ink),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::controls::ControlState;
    use crate::controls::capture_bar::new_control;

    fn value(copied: bool) -> Control {
        let mut c = new_control(ControlId::HexValue, ControlState::Normal);
        c.copied = copied;
        c
    }

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn the_check_shows_for_1_5_s_and_a_new_copy_starts_it_again() {
        let now = Instant::now();
        let mut check = CopiedCheck::default();
        check.copied(ControlId::HexValue, now);
        assert_eq!(check.ends(), Some(now + ms(1500)));
        assert!(!check.expire(now + ms(1499)));
        assert_eq!(check.id(), Some(ControlId::HexValue));
        // Copied again 1 s in: 1.5 s from then.
        check.copied(ControlId::HexValue, now + ms(1000));
        assert!(!check.expire(now + ms(2000)));
        assert!(check.expire(now + ms(2500)));
        assert_eq!(check.id(), None);
        assert!(!check.expire(now + ms(2600)), "ended once");
        // Only the copy button showing it is marked, until its time is over.
        check.copied(ControlId::QrCopy(1), now);
        let mut buttons = [
            new_control(ControlId::QrCopy(0), ControlState::Normal),
            new_control(ControlId::QrCopy(1), ControlState::Normal),
            new_control(ControlId::Close, ControlState::Normal),
        ];
        check.mark(&mut buttons, now);
        let marked: Vec<bool> = buttons.iter().map(|c| c.copied).collect();
        assert_eq!(marked, [false, true, false]);
        check.mark(&mut buttons, now + ms(1500));
        assert!(buttons.iter().all(|c| !c.copied));
        assert_eq!(check.id(), None);
        // A button no longer shown ends its check at once.
        check.copied(ControlId::HexValue, now);
        let mut rgb = [new_control(ControlId::RgbValue, ControlState::Normal)];
        check.mark(&mut rgb, now);
        assert!(!rgb[0].copied);
        assert_eq!(check.id(), None);
        // Cleared (the picker left): at once.
        check.copied(ControlId::QrCopy(0), now);
        check.clear();
        check.mark(&mut buttons, now);
        assert!(buttons.iter().all(|c| !c.copied));
    }

    #[test]
    fn copy_fades_out_then_the_check_fades_in() {
        let now = Instant::now();
        let mut f = CopyFades::new(true);
        f.update([&value(false)], now);
        assert!(f.fades(now).is_empty(), "seen first: as it is");
        f.update([&value(true)], now);
        let at = |f: &CopyFades, t: u64| f.fades(now + ms(t)).first().map(|f| (f.copy, f.check));
        assert_eq!(at(&f, 0), Some((1.0, 0.0)));
        // Copy's glyph leaves over 83 ms (accelerate: slow first), the check not yet in.
        let (copy, check) = at(&f, 41).unwrap();
        assert!(copy > 0.5 && check == 0.0, "{copy} {check}");
        // Then the check comes over 167 ms (decelerate: most of it early).
        let (copy, check) = at(&f, 83 + 42).unwrap();
        assert!(copy == 0.0 && check > 0.6 && check < 1.0, "{copy} {check}");
        assert!(f.running(now + ms(249)));
        assert_eq!(at(&f, 250), None);
        assert!(!f.running(now + ms(250)));
        // Back: the check leaves, Copy's glyph comes.
        let back = now + ms(1500);
        f.update([&value(false)], back);
        let first = f.fades(back)[0];
        assert_eq!((first.copy, first.check), (0.0, 1.0));
        // Unchanged: nothing new starts.
        f.update([&value(false)], back + ms(500));
        assert!(f.fades(back + ms(500)).is_empty());
    }

    #[test]
    fn without_animations_the_glyphs_swap_at_once() {
        let now = Instant::now();
        let mut f = CopyFades::new(false);
        f.update([&value(false)], now);
        f.update([&value(true)], now);
        assert!(f.fades(now).is_empty());
        assert!(!f.running(now));
    }

    #[test]
    fn only_copy_buttons_are_followed() {
        let now = Instant::now();
        let mut f = CopyFades::new(true);
        let mut other = new_control(ControlId::CopyOnClick, ControlState::Normal);
        f.update([&other], now);
        other.copied = true;
        f.update([&other], now);
        assert!(f.fades(now).is_empty());
    }
}
