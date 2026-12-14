//! The bars' tooltips.

use std::time::Duration;

use snip_geometry::{Layout, Point, Rect};
use snip_render::{ControlId, Tooltip, chip_tooltip, tooltip_for};

use windows::Win32::UI::WindowsAndMessaging::{KillTimer, SetTimer};

use super::misclick::bar_away;
use super::scan::{centre_of_rect, chip_at, shown_chips};
use super::{Session, State, TOOLTIP_TIMER, TipBar};

impl State {
    /// The control under `p` whose tooltip would show: a button of the capture bar (not
    /// while its menu is open) or of the toolbar.
    fn tip_target(s: &Session, p: Option<Point>) -> Option<(TipBar, ControlId)> {
        let p = p?;
        if !s.bar.menu_open()
            && !bar_away(s)
            && let Some(id) = s.bar.hit(p)
        {
            return Some((TipBar::Capture, id));
        }
        if s.is_picker() || s.markup.flyout.as_ref().is_some_and(|f| f.rect.contains(p)) {
            return None;
        }
        if s.markup.over_controls(p) {
            return s
                .markup
                .shown_toolbar()
                .and_then(|b| b.hit(p))
                .map(|id| (TipBar::Markup, id));
        }
        chip_at(s, p)
            .and_then(|(_, b)| b)
            .map(|id| (TipBar::Chip, id))
    }

    /// Follows the pointer, with no button held, for tooltips: on another control the
    /// tooltip shown goes and the hover time starts again; but while the pointer stays on
    /// the bar (or chip) a tooltip showed on, the new control's shows at once in its place,
    /// as WinUI's do. True when the tooltip shown changed.
    pub(super) fn track_tip(&mut self, p: Option<Point>) -> bool {
        let Some(s) = &mut self.session else {
            return false;
        };
        if s.tip
            .warm
            .is_some_and(|r| !p.is_some_and(|p| r.contains(p)))
        {
            s.tip.warm = None;
        }
        let over = State::tip_target(s, p);
        if over == s.tip.over {
            return false;
        }
        s.tip.over = over;
        s.tip.blocked = false;
        let hid = s.tip.shown.take().is_some();
        let now = match over {
            Some((which, id)) if s.tip.warm.is_some() => tip_of(s, &self.layout, which, id),
            _ => None,
        };
        let shows = now.is_some();
        if let Some((tip, area)) = now {
            s.tip.shown = Some(tip);
            s.tip.warm = Some(area);
        }
        let wait = over.filter(|_| !shows).map(|_| s.hover_time);
        self.arm_tip(wait);
        if shows {
            // One tooltip at a time: the hint beside the pointer goes at once.
            self.end_hint(false);
        }
        hid || shows
    }

    /// Starts the tooltip's timer for `wait`, or stops it.
    pub(super) fn arm_tip(&self, wait: Option<Duration>) {
        let Some(first) = self.windows.first() else {
            return;
        };
        match wait {
            Some(d) => {
                let ms = d.as_millis().clamp(1, 10_000) as u32;
                // SAFETY: our own window; no callback, so WM_TIMER is posted to it. Setting it
                // again replaces it.
                unsafe { SetTimer(Some(first.hwnd), TOOLTIP_TIMER, ms, None) };
                self.tip_timer_armed.set(true);
            }
            None => {
                if self.tip_timer_armed.replace(false) {
                    // SAFETY: our own window; killing a timer it does not have fails harmlessly.
                    let _ = unsafe { KillTimer(Some(first.hwnd), TOOLTIP_TIMER) };
                }
            }
        }
    }

    /// [`TOOLTIP_TIMER`]: the pointer has rested on a control for the hover time; its
    /// tooltip shows, kept inside the control's monitor.
    pub(super) fn show_tip(&mut self) {
        self.arm_tip(None);
        let Some(s) = &mut self.session else { return };
        if s.tip.blocked || s.press.is_some() {
            return;
        }
        let Some((which, id)) = s.tip.over else {
            return;
        };
        let (tip, area) = tip_of(s, &self.layout, which, id).unzip();
        if area.is_some() {
            s.tip.warm = area;
        }
        if tip != s.tip.shown {
            let shows = tip.is_some();
            s.tip.shown = tip;
            if shows {
                // One tooltip at a time: the hint beside the pointer goes at once, as WinUI's
                // tooltips replace each other.
                self.end_hint_from(false, super::Taker::Timer);
            }
            self.redraw_timer();
        }
    }

    /// A press or a key: the tooltip goes, and comes back only once the pointer has moved
    /// to another control.
    pub(super) fn hide_tip(&mut self) {
        let Some(s) = &mut self.session else { return };
        s.tip.blocked = true;
        s.tip.warm = None;
        let hid = s.tip.shown.take().is_some();
        self.arm_tip(None);
        if hid {
            self.redraw();
        }
    }
}

/// The tooltip of control `id` on `which` bar of session `s`, kept inside its monitor, and
/// the bar's (or chip's) area, where the next control's tooltip shows at once.
fn tip_of(s: &Session, layout: &Layout, which: TipBar, id: ControlId) -> Option<(Tooltip, Rect)> {
    match which {
        // A QR chip's Copy says what it copies.
        TipBar::Chip => shown_chips(s)
            .iter()
            .find(|c| c.copy.id == id)
            .and_then(|c| {
                let bounds = layout.nearest(centre_of_rect(c.rect)).bounds;
                chip_tooltip(c, id, bounds).map(|t| (t, c.rect))
            }),
        TipBar::Capture | TipBar::Markup => {
            let bar = match which {
                TipBar::Capture => Some(&s.bar),
                _ => s.markup.shown_toolbar(),
            }?;
            let bounds = layout.nearest(centre_of_rect(bar.rect)).bounds;
            tooltip_for(bar, id, bounds).map(|t| (t, bar.rect))
        }
    }
}
