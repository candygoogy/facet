//! The bars' tooltips.

use std::time::Duration;

use snip_geometry::{Layout, Point, Rect};
use snip_render::{Tooltip, chip_tooltip, tooltip_for};

use windows::Win32::UI::WindowsAndMessaging::{KillTimer, SetTimer};

use super::misclick::bar_away;
use super::scan::{centre_of_rect, chip_at, shown_chips};
use super::{Session, State, TOOLTIP_TIMER, TipTarget};

impl State {
    /// Respect the same stacking order as clicks, including gaps in flyouts.
    fn tip_target(s: &Session, p: Option<Point>) -> Option<TipTarget> {
        let p = p?;
        if !s.bar.menu_open()
            && !bar_away(s)
            && let Some(id) = s.bar.hit(p)
        {
            return Some(TipTarget::Bar(id));
        }
        if s.is_picker() {
            return None;
        }
        if s.markup.over_controls(p) {
            return s.markup.control_tip_at(p);
        }
        if let Some((_, button)) = chip_at(s, p) {
            return button.map(TipTarget::Chip);
        }
        s.markup.grip_tip_at(p, crate::markup::centre(p))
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
            Some(target) if s.tip.warm.is_some() => tip_of(s, &self.layout, target),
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
        let Some(target) = s.tip.over else {
            return;
        };
        let (tip, area) = tip_of(s, &self.layout, target).unzip();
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

/// Keep the tip on the monitor of the hovered control.
fn tip_of(s: &Session, layout: &Layout, target: TipTarget) -> Option<(Tooltip, Rect)> {
    match target {
        TipTarget::Chip(id) => shown_chips(s)
            .iter()
            .find(|c| c.copy.id == id)
            .and_then(|c| {
                let bounds = layout.nearest(centre_of_rect(c.rect)).bounds;
                chip_tooltip(c, id, bounds).map(|t| (t, c.rect))
            }),
        TipTarget::Bar(id) => {
            let bounds = layout.nearest(centre_of_rect(s.bar.rect)).bounds;
            tooltip_for(&s.bar, id, bounds).map(|t| (t, s.bar.rect))
        }
        _ => {
            let at = match target {
                TipTarget::Grip(p, _) => p,
                TipTarget::Format(_) => centre_of_rect(s.markup.flyout.as_ref()?.rect),
                _ => centre_of_rect(s.markup.shown_toolbar()?.rect),
            };
            let monitor = layout.nearest(at);
            s.markup
                .markup_tip(target, monitor.scale_percent, monitor.bounds)
        }
    }
}
