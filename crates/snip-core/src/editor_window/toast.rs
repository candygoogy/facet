//! Toasts and tooltips.

use super::*;
use crate::record_flow::COPY_FAILED_TITLE;

/// A message's toast while it shows ([`State::show_toast`]).
pub(super) struct ShownToast {
    /// When it appeared.
    since: Instant,
    pub(super) kind: ToastKind,
    /// What it says ([`message_text`]).
    pub(super) text: Cow<'static, str>,
    /// Its text measured, and the scale it was measured at.
    measured: (ToastText, u32),
    /// The bottom of the picker's bar when it appeared: it goes below that.
    under: i32,
    /// When a flyout or a menu opened and took its place: it fades out from then.
    pub(super) dismissed: Option<Instant>,
}

impl State {
    /// Shows `text`, any message of the window, of `kind`, as the toast under the command
    /// row, replacing one showing: the overlay's toast beside its bars, the same look and
    /// motion ([`bar_toast`]).
    pub(super) fn show_toast(&mut self, kind: ToastKind, text: Cow<'static, str>) {
        let text = message_text(text);
        let measured = measure_toast_text(&self.renderer, &text, self.scale).unwrap_or_else(|e| {
            warn!("editor: cannot measure the toast's text: {e}");
            ToastText::line(text.chars().count() as f32 * self.px(7.5) as f32)
        });
        // The one showing goes where it is: its area repaints with the new one's.
        if let Some(t) = self.toast_shown() {
            self.parts.push(t.area());
        }
        self.toast = Some(ShownToast {
            since: self.frame_now(),
            kind,
            text,
            measured: (measured, self.scale),
            under: self.picker.as_ref().map_or(0, |p| p.bar.rect.bottom),
            dismissed: None,
        });
        // Reserve the note's resting place before reading its backdrop. Keep the
        // chips still when it fades away, until the next view change.
        if !self.text.qr().is_empty() {
            if self.toast_shown().is_some_and(|toast| {
                self.scan
                    .chips
                    .iter()
                    .any(|c| c.rect.intersect(&toast.rest).is_some())
            }) {
                self.scan.chips_for = None;
            }
            self.place_chips();
        }
        self.make_toast_scene();
        self.toast_frame();
        // Callers outside the window procedure skip `after_message()`; queue a frame so
        // the toast and any displaced QR chips paint even with animations off.
        self.schedule_pending = true;
        self.deferred = true;
    }

    /// A flyout or a menu opened: the toast showing gives way, the Windows way, fading out
    /// at once over Fluent's fast 167 ms without moving ([`bar_toast`]).
    pub(super) fn dismiss_toast(&mut self) {
        let now = self.frame_now();
        if let Some(t) = &mut self.toast
            && t.dismissed.is_none()
        {
            t.dismissed = Some(now);
            self.toast_frame();
        }
    }

    /// A text was copied: the message that an earlier copy failed goes.
    pub(super) fn text_copied(&mut self) {
        if self
            .toast
            .as_ref()
            .is_some_and(|t| t.text == COPY_FAILED_TITLE)
        {
            self.dismiss_toast();
        }
    }

    /// The area under the toast its acrylic reads: where it rests, grown by the blur's
    /// reach (three standard deviations), inside the window.
    pub(super) fn toast_scene_area(&self) -> Option<Rect> {
        self.sample_area(self.toast_shown()?.rest)
    }

    /// Paints what the window shows under the toast where it rests (the canvas, on Mica's
    /// base colour) off-screen, for its acrylic, then makes its blurred backdrop and its
    /// shadow ([`State::toast_backdrop`]) before its next frame, painting nothing: its
    /// frames then only move and fade pictures already made. Without acrylic, its shadow
    /// only.
    pub(super) fn make_toast_scene(&mut self) {
        self.toast_scene = None;
        if self.toast.is_none() {
            return;
        }
        let started = Instant::now();
        if self.acrylic
            && let Some(area) = self.toast_scene_area()
        {
            self.toast_scene = self.panel_scene(area, "toast");
        }
        #[cfg(test)]
        {
            self.toast_scenes += 1;
        }
        let Some(mut target) = self.target.take() else {
            return;
        };
        if let Some(t) = self.toast_shown().map(|t| t.at_rest()) {
            let nowhere = RectF::default();
            let behind = self.toast_scene.as_ref().map(FlyoutScene::behind);
            let prepared = target.begin().and_then(|mut p| {
                p.clip(nowhere, |p| {
                    paint_bar_toast(p, &t, self.dark, &self.toast_backdrop, behind)
                });
                p.finish()
            });
            if let Err(e) = prepared {
                warn!("editor: cannot prepare the toast: {e}");
            }
        }
        self.target = Some(target);
        // The processor's part: the graphics card runs the blur after.
        debug!(
            us = started.elapsed().as_micros() as u64,
            scale = self.scale,
            acrylic = self.toast_scene.is_some(),
            "editor: toast backdrop made"
        );
    }

    /// The toast now: 8 DIPs under the command row or the picker's bar, centred in the
    /// window, over the canvas.
    pub(super) fn toast_shown(&self) -> Option<BarToast<'_>> {
        let t = self.toast.as_ref()?;
        let canvas = self.canvas();
        let (text, at) = t.measured;
        let anchor = ToastAnchor {
            bar: Rect {
                left: canvas.left,
                top: 0,
                right: canvas.right,
                bottom: canvas.top.max(t.under * self.scale as i32 / at as i32),
            },
            side: ToastSide::Below,
        };
        let message = ToastMessage {
            kind: t.kind,
            text: &t.text,
        };
        let text = text
            .rescaled(at, self.scale)
            .fit(&t.text, canvas, self.scale);
        let since = self.frame_now().saturating_duration_since(t.since);
        let dismissed = t.dismissed.map(|d| d.saturating_duration_since(t.since));
        bar_toast(
            anchor,
            message,
            text,
            canvas,
            self.scale,
            since,
            dismissed,
            self.animations,
        )
    }

    /// After a frame, at its timer, or as it appears: a toast that comes in or fades out
    /// asks for the display's next frame (its area again), one that has gone for a last
    /// frame without it, one that holds for its timer.
    pub(super) fn toast_frame(&mut self) {
        let Some(t) = &self.toast else { return };
        let since = self.frame_now().saturating_duration_since(t.since);
        let hold = t.kind.hold_for(&t.text);
        let dismissed = t.dismissed.map(|d| d.saturating_duration_since(t.since));
        let Some(shown) = self.toast_shown() else {
            self.toast = None;
            self.toast_scene = None;
            // A crowded group can use the space the notice just vacated.
            if self.scan.chips_overflow {
                self.scan.chips_for = None;
                self.schedule_pending = true;
            }
            self.deferred = true;
            return;
        };
        if toast_moving(since, hold, dismissed, self.animations) {
            self.parts.push(shown.area());
            self.deferred = true;
            return;
        }
        let leaves = toast_leaves(hold, dismissed, self.animations);
        let next = if since < leaves {
            leaves - since
        } else {
            toast_gone(hold, dismissed, self.animations).saturating_sub(since)
        };
        let ms = u32::try_from(next.as_millis()).unwrap_or(u32::MAX).max(1);
        // SAFETY: our window and timer.
        unsafe { SetTimer(Some(self.hwnd), TOAST_TIMER, ms, None) };
    }

    pub(super) fn show_tooltip(&mut self) {
        self.tooltip_after = None;
        // SAFETY: our window and timer.
        let _ = unsafe { KillTimer(Some(self.hwnd), TOOLTIP_TIMER) };
        let Some(target) = self.resting else {
            return;
        };
        let bounds = self.client_rect();
        let shown = match target {
            // A QR chip's Copy says what it copies.
            TipTarget::Chip(id) => self
                .shown_chips()
                .iter()
                .find(|c| c.copy.id == id)
                .and_then(|c| chip_tooltip(c, id, bounds).map(|t| (t, c.rect))),
            TipTarget::Bar(id) => self
                .picker
                .as_ref()
                .and_then(|k| tooltip_for(&k.bar, id, bounds).map(|t| (t, k.bar.rect))),
            _ => self.markup.markup_tip(target, self.scale, bounds),
        };
        let (tooltip, area) = shown.unzip();
        self.tooltip = tooltip;
        if area.is_some() {
            self.tip_warm = area;
        }
    }

    pub(super) fn hide_tooltip(&mut self) {
        self.tooltip_after = None;
        self.tooltip = None;
        self.tip_warm = None;
        if self.resting.take().is_some() {
            // SAFETY: our window and timer.
            let _ = unsafe { KillTimer(Some(self.hwnd), TOOLTIP_TIMER) };
        }
    }
}
