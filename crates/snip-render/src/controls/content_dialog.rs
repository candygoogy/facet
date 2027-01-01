//! WinUI's ContentDialog, painted in a window's own swap chain: a title, a message and up
//! to three buttons side by side in a footer, centred over the window, which a smoke layer
//! darkens. The clip window's GIF "too long" question and the editor's unsaved-changes
//! question are two of them.
//!
//! Motion: the `DIALOG` category. While it opens (`flyout_reveal`) it fades in and shrinks
//! from 105 %, the smoke fading with it; while it closes it fades out evenly and grows back
//! on the slide's curve (`flyout_slide`).
//!
//! Layout is pure; painting takes a [`ClipLook`].

use snip_geometry::{Rect, RectF, dip_to_px};

use super::clip_bar::{ClipLook, clip_control, paint_panel, plain_bar};
use super::paint::{paint_focus_ring, theme};
use super::preview::paint_push_button_blended;
use super::{Bar, ControlId, ControlState};
use crate::painter::{Painter, TextAlign, TextStyle, UI_FONT};

/// What a dialog says, and its buttons.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DialogContent {
    /// Its title.
    pub title: &'static str,
    /// Its message, wrapped onto at most `lines` lines.
    pub message: &'static str,
    /// How many lines the message takes.
    pub lines: u8,
    /// Its buttons from left to right, with their labels (one to three). The first is the
    /// accent one, the dialog's default (Enter).
    pub buttons: &'static [(ControlId, &'static str)],
}

/// The dialog's width, padding, title and message, in DIPs (WinUI's ContentDialog).
const DIALOG_DIP: f32 = 400.0;
const PAD_DIP: f32 = 24.0;
const TITLE_DIP: (f32, f32) = (18.0, 24.0);
const TITLE_GAP_DIP: f32 = 10.0;
const MESSAGE_LINE_DIP: f32 = 20.0;
/// The buttons' height and the gap between them.
const BUTTON_HEIGHT_DIP: f32 = 32.0;
const BUTTON_GAP_DIP: f32 = 8.0;
const BUTTON_RADIUS_DIP: f32 = 4.0;
/// SmokeFillColorDefault: the window behind the dialog.
const SMOKE: [u8; 4] = [0x00, 0x00, 0x00, 0x4d];

/// The height of the dialog's text part and of its footer, in pixels.
fn parts(content: &DialogContent, scale: u32) -> (i32, i32) {
    let px = |dip: f32| dip_to_px(dip, scale);
    let body = px(PAD_DIP)
        + px(TITLE_DIP.1)
        + px(TITLE_GAP_DIP)
        + px(MESSAGE_LINE_DIP) * i32::from(content.lines)
        + px(PAD_DIP);
    let footer = 2 * px(PAD_DIP) + px(BUTTON_HEIGHT_DIP);
    (body, footer)
}

/// The dialog of `content` centred in the window's client area `window` at
/// `scale_percent`, its buttons sharing the footer's width.
pub fn content_dialog(window: Rect, scale_percent: u32, content: &DialogContent) -> Bar {
    let px = |dip: f32| dip_to_px(dip, scale_percent);
    let (body, footer) = parts(content, scale_percent);
    let (w, h) = (px(DIALOG_DIP), body + footer);
    let left = (window.left + window.right) / 2 - w / 2;
    let top = (window.top + window.bottom) / 2 - h / 2;
    let rect = Rect {
        left,
        top,
        right: left + w,
        bottom: top + h,
    };
    let pad = px(PAD_DIP);
    let gap = px(BUTTON_GAP_DIP);
    let n = content.buttons.len().max(1) as i32;
    let bw = (w - 2 * pad - gap * (n - 1)) / n;
    let btop = top + body + pad;
    let controls = content
        .buttons
        .iter()
        .zip(0..)
        .map(|(&(id, _), i)| {
            let l = left + pad + i * (bw + gap);
            let mut c = clip_control(id, ControlState::Normal);
            c.rect = Rect {
                left: l,
                top: btop,
                right: l + bw,
                bottom: btop + px(BUTTON_HEIGHT_DIP),
            };
            c
        })
        .collect();
    plain_bar(rect, controls, scale_percent)
}

/// Paints the dialog `bar` ([`content_dialog`]) of `content` over the window's client area
/// `window`, which it darkens, as `look.motion` has it opening or closing.
pub fn paint_content_dialog(
    p: &mut Painter<'_>,
    bar: &Bar,
    window: Rect,
    content: &DialogContent,
    look: &ClipLook<'_>,
) {
    // Its opacity, and how far its scale has settled ([`crate::DIALOG`]: WinUI's
    // ContentDialog, each on its own curve and span).
    let (t, grow) = look
        .motion
        .flyout_parts()
        .map_or((1.0, 1.0), |(o, s)| (o.clamp(0.0, 1.0), s.clamp(0.0, 1.0)));
    if t <= 0.0 {
        return;
    }
    let paint = |p: &mut Painter<'_>| {
        p.fill_rect(RectF::from(window), SMOKE);
        let s = 1.05 - 0.05 * grow;
        let r = RectF::from(bar.rect);
        let (cx, cy) = ((r.left + r.right) / 2.0, (r.top + r.bottom) / 2.0);
        if s == 1.0 {
            paint_dialog(p, bar, content, look);
        } else {
            p.scaled(s, cx - s * cx, cy - s * cy, |p| {
                paint_dialog(p, bar, content, look);
            });
        }
    };
    if t < 1.0 {
        p.opacity(t, paint);
    } else {
        paint(p);
    }
}

fn text(size: f32, weight: u16, scale: u32) -> TextStyle {
    TextStyle {
        family: UI_FONT,
        size: dip_to_px(size, scale) as f32,
        weight,
        align: TextAlign::Start,
    }
}

fn paint_dialog(p: &mut Painter<'_>, bar: &Bar, content: &DialogContent, look: &ClipLook<'_>) {
    let scale = bar.scale_percent;
    let t = theme(look.dark);
    let px = |dip: f32| dip_to_px(dip, scale) as f32;
    paint_panel(p, bar.rect, scale, look);
    let r = RectF::from(bar.rect);
    let (body, _) = parts(content, scale);
    let footer = RectF {
        top: r.top + body as f32,
        ..r
    };
    let radius = px(8.0);
    let w = px(1.0).max(1.0);
    p.clip_round_rect(r.grow(-w), radius - w, |p| {
        // A contrast theme's footer is the dialog's Window, under its WindowText line.
        if t.contrast.is_none() {
            p.fill_rect(footer, t.pressed);
        }
        p.fill_rect(
            RectF {
                bottom: footer.top + w,
                ..footer
            },
            t.divider,
        );
    });
    let pad = px(PAD_DIP);
    let title = RectF {
        left: r.left + pad,
        top: r.top + pad,
        right: r.right - pad,
        bottom: r.top + pad + px(TITLE_DIP.1),
    };
    p.text(
        content.title,
        title,
        &TextStyle {
            family: "Segoe UI Variable Display",
            ..text(TITLE_DIP.0, 600, scale)
        },
        t.icon,
    );
    let message = RectF {
        top: title.bottom + px(TITLE_GAP_DIP),
        bottom: title.bottom + px(TITLE_GAP_DIP) + px(MESSAGE_LINE_DIP) * f32::from(content.lines),
        ..title
    };
    p.text_lines(
        content.message,
        message,
        &text(14.0, 400, scale),
        t.icon_secondary,
        content.lines,
    );
    for (i, c) in bar.controls.iter().enumerate() {
        let label = content
            .buttons
            .iter()
            .find(|(id, _)| *id == c.id)
            .map_or("", |(_, l)| l);
        let r = RectF::from(c.rect);
        paint_push_button_blended(
            p,
            r,
            label,
            None,
            (i == 0).then_some(look.accent),
            c.state,
            look.motion.blend(c.id).map(|b| (b.from, b.t)),
            look.dark,
            scale,
        );
        if look.focus == Some(c.id) {
            paint_focus_ring(p, r, px(BUTTON_RADIUS_DIP), scale, look.dark);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const THREE: DialogContent = DialogContent {
        title: "Title",
        message: "Message",
        lines: 1,
        buttons: &[
            (ControlId::DialogPrimary, "Save"),
            (ControlId::DialogSecondary, "Don't save"),
            (ControlId::DialogClose, "Cancel"),
        ],
    };

    #[test]
    fn three_buttons_share_the_footer_evenly_inside_the_padding() {
        let window = Rect {
            left: 0,
            top: 0,
            right: 1000,
            bottom: 800,
        };
        let d = content_dialog(window, 100, &THREE);
        assert_eq!(d.rect.right - d.rect.left, 400);
        // Centred.
        assert_eq!(d.rect.left, 300);
        assert_eq!((d.rect.top + d.rect.bottom) / 2, 400);
        let ids: Vec<ControlId> = d.controls.iter().map(|c| c.id).collect();
        assert_eq!(
            ids,
            [
                ControlId::DialogPrimary,
                ControlId::DialogSecondary,
                ControlId::DialogClose
            ]
        );
        let (first, last) = (d.controls[0].rect, d.controls[2].rect);
        assert_eq!(first.left, d.rect.left + 24);
        assert_eq!(last.right, d.rect.right - 24);
        assert_eq!(first.right - first.left, 112);
        assert_eq!(d.controls[1].rect.left - first.right, 8);
        assert_eq!(first.bottom, d.rect.bottom - 24);
    }
}
