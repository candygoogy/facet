//! The countdown before a recording, "Dial": a 96 DIP disc in the middle
//! of the zone with the digit 3, 2, 1 and one accent ring in three arcs, one per second, that
//! drain in turn and never refill, so the count reads as time running out; under it, the
//! keycap hint "Esc to cancel". At 0 a red dot takes the digit's place for a moment and the
//! disc leaves as the record bar comes in. The screen around it is not dimmed.
//!
//! Motion (the shared motion table, nothing new): the disc fades in over 83 ms and grows from 0.96
//! over 367 ms on the bars' popup curve (it enters as a bar does, [`super::BAR`]); each arc
//! empties linearly over its second; a digit leaves in the 83 ms before its second ends
//! (10 DIPs up, accelerate, fading evenly) and the next rises 10 DIPs into place over 167 ms
//! (decelerate) while it fades in over 83 ms, so two digits never show together; the "1"
//! and the hint leave the same way before 0. At 0 the dot comes in over 83 ms (fading
//! evenly, growing from 0.6 on decelerate), then the disc leaves as everything that
//! moves does (fading evenly over 83 ms, shrinking to 0.96 on accelerate over [`super::CLOSE`]). A cancel leaves
//! the same way from how it looked. With Windows' "Animation effects" off nothing fades or
//! moves: the arcs go out one a second, the digits swap, and the disc is gone at 0 without
//! the dot.

use std::f32::consts::FRAC_PI_2;

use snip_geometry::design::{keycap, motion as table};
use snip_geometry::{Point, PointF, Rect, RectF, dip_to_px};

use super::motion::{CLOSE, MOVING_FADE, TOOLBAR_FADE, TOOLBAR_SLIDE, popup_slide};
use super::paint::{
    fade, keycap_width, label_style, paint_keycap, paint_label_panel, shadow_layers, theme,
};
use crate::easing::{accelerate, decelerate};
use crate::painter::{Backdrop, Painter, TextAlign, TextStyle};

/// How many seconds the countdown counts.
pub const COUNTDOWN_SECONDS: u8 = 3;
/// The disc's diameter, in DIPs.
pub const COUNTDOWN_DISC_DIP: f32 = 96.0;
/// The ring: its width, and its centre line's distance inside the disc's edge, in DIPs
/// (radius 40 in 48), clear of the edge.
const RING_DIP: f32 = 3.0;
const RING_INSET_DIP: f32 = 8.0;
/// Each second's arc, in degrees: 108 of the 120 it owns, 6 kept clear at each end (about
/// 5 DIPs of gap between two arcs once their round caps are on).
const ARC_DEG: f32 = 108.0;
const ARC_GAP_DEG: f32 = 6.0;
/// How many short lines draw a whole arc.
const ARC_STEPS: f32 = 22.0;
/// An arc with less left than this is not drawn (it would be a dot).
const ARC_MIN: f32 = 0.004;
/// The digit: Segoe UI Variable Display Semibold, 44 DIPs, raised from DirectWrite's
/// vertical centre (which centres the line box, descender included) to centre the
/// figure's height.
const DIGIT_FONT: &str = "Segoe UI Variable Display";
const DIGIT_DIP: f32 = 44.0;
const DIGIT_RAISE_DIP: f32 = 2.5;
/// How far a digit travels as it comes in and as it leaves, in DIPs.
const DIGIT_TRAVEL_DIP: f32 = 10.0;
/// The hint under the disc: the space between them, its height and its padding (left,
/// right), the space between the keycap and the words, in DIPs.
const HINT_KEY: &str = "Esc";
const HINT_TEXT: &str = "to cancel";
const HINT_GAP_DIP: f32 = 8.0;
const HINT_HEIGHT_DIP: f32 = 30.0;
const HINT_PAD_LEFT_DIP: f32 = 4.0;
const HINT_PAD_RIGHT_DIP: f32 = 9.0;
const HINT_SPACE_DIP: f32 = 6.0;
/// The dot at 0: the record bar's (SystemFillColorCritical, a halo of the same at 22 %) at
/// twice its size, in DIPs; it grows from 0.6 of it.
const DOT_DIP: f32 = 16.0;
const DOT_HALO_DIP: f32 = 5.0;
const DOT_HALO_ALPHA: f32 = 0.22;
const DOT_FROM: f32 = 0.6;
/// How far around the disc the countdown may paint (its shadow, the hint), in DIPs.
const REACH_DIP: f32 = 40.0;
/// The motion, in milliseconds, from the motion table and the bars' entrance, and the
/// disc's size at its start and end.
const SECOND_MS: u64 = 1_000;
const COUNT_MS: u64 = COUNTDOWN_SECONDS as u64 * SECOND_MS;
const FADE_IN_MS: f32 = TOOLBAR_FADE.as_millis() as f32;
const GROW_MS: f32 = TOOLBAR_SLIDE.as_millis() as f32;
/// A digit's rise into place.
const DIGIT_IN_MS: f32 = table::FAST_MS as f32;
/// A digit's fade in, its leaving (before its second ends), the dot's coming in.
const QUICK_MS: f32 = table::FASTER_MS as f32;
const LEAVE_MS: u64 = CLOSE.as_millis() as u64;
/// The disc's fade out while it shrinks.
const FADE_OUT_MS: u64 = MOVING_FADE.as_millis() as u64;
const SMALL: f32 = 0.96;

/// The countdown at one moment ([`countdown_frame`], [`countdown_zero`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CountdownFrame {
    /// The digit shown: 3, 2, 1; 0 for none (from 0 on).
    pub number: u8,
    /// The digit's opacity, 0.0 to 1.0.
    pub digit: f32,
    /// How far the digit sits below its place, in DIPs: above 0 while it rises in, below
    /// while it drifts up and out.
    pub digit_dip: f32,
    /// What is left of the count, 3.0 (every arc full) to 0.0: the arc of each second left
    /// is full, the one running partly so.
    pub left: f32,
    /// The hint's opacity, 0.0 to 1.0.
    pub hint: f32,
    /// The dot at 0: its opacity, 0.0 to 1.0.
    pub dot: f32,
    /// The dot's size, 1.0 at rest.
    pub dot_scale: f32,
    /// The disc's opacity, 0.0 to 1.0.
    pub opacity: f32,
    /// The disc's size, 1.0 at rest.
    pub scale: f32,
}

/// The countdown at 0, before the recording starts: an empty dial with no digit and no hint
/// (it holds so while the recorder is late).
const AT_ZERO: CountdownFrame = CountdownFrame {
    number: 0,
    digit: 0.0,
    digit_dip: 0.0,
    left: 0.0,
    hint: 0.0,
    dot: 0.0,
    dot_scale: DOT_FROM,
    opacity: 1.0,
    scale: 1.0,
};

/// The countdown `elapsed_ms` after it began. From 3 s on it holds at 0 (an empty dial, no
/// digit) until the recording starts ([`countdown_zero`]). With Windows' "Animation
/// effects" off (`animate` false) nothing fades, moves or grows, and the arcs go out one a
/// second.
pub fn countdown_frame(elapsed_ms: u64, animate: bool) -> CountdownFrame {
    let t = elapsed_ms as f32;
    let (opacity, scale) = if animate {
        (
            (t / FADE_IN_MS).min(1.0),
            SMALL + (1.0 - SMALL) * popup_slide((t / GROW_MS).min(1.0)),
        )
    } else {
        (1.0, 1.0)
    };
    if elapsed_ms >= COUNT_MS {
        return CountdownFrame {
            opacity,
            scale,
            ..AT_ZERO
        };
    }
    let second = elapsed_ms / SECOND_MS;
    let within = (elapsed_ms % SECOND_MS) as f32;
    let number = COUNTDOWN_SECONDS.saturating_sub(second as u8);
    let mut frame = CountdownFrame {
        number,
        digit: 1.0,
        digit_dip: 0.0,
        left: f32::from(number),
        hint: 1.0,
        dot: 0.0,
        dot_scale: DOT_FROM,
        opacity,
        scale,
    };
    if !animate {
        return frame;
    }
    frame.left = f32::from(number) - within / SECOND_MS as f32;
    // The first digit comes with the disc; the others rise in on their second.
    if second > 0 && within < DIGIT_IN_MS {
        frame.digit_dip = DIGIT_TRAVEL_DIP * (1.0 - decelerate(within / DIGIT_IN_MS));
        frame.digit = (within / QUICK_MS).min(1.0);
    }
    // Each leaves before its second ends, the "1" (and the hint with it) before 0.
    let out = SECOND_MS as f32 - QUICK_MS;
    if within >= out {
        let u = ((within - out) / QUICK_MS).min(1.0);
        frame.digit_dip = -DIGIT_TRAVEL_DIP * accelerate(u);
        frame.digit = 1.0 - u;
        if number == 1 {
            frame.hint = 1.0 - u;
        }
    }
    frame
}

/// The countdown `since_ms` after the recording started (at 0, or later when the recorder
/// was late), from `from` (how it looked then, [`countdown_frame`]): the dot comes in over
/// 83 ms, then the disc leaves, fading evenly over 83 ms as it shrinks to 0.96. `None` once
/// gone, and at once with Windows' "Animation effects" off.
pub fn countdown_zero(
    from: &CountdownFrame,
    since_ms: u64,
    animate: bool,
) -> Option<CountdownFrame> {
    if !animate {
        return None;
    }
    let t = since_ms as f32;
    let k = (t / QUICK_MS).min(1.0);
    let frame = CountdownFrame {
        dot: k,
        dot_scale: DOT_FROM + (1.0 - DOT_FROM) * decelerate(k),
        opacity: from.opacity,
        scale: from.scale,
        ..AT_ZERO
    };
    match since_ms.checked_sub(table::FASTER_MS) {
        Some(out) => countdown_leave(&frame, out, animate),
        None => Some(frame),
    }
}

/// The countdown leaving `out_ms` after it began to from `from` (a Stop or a Discard during
/// it, or after the dot at 0): the disc fades out evenly over 83 ms as it shrinks to 0.96
/// (accelerate, over 167 ms), from how it looked, what it showed held. `None` once gone,
/// that is once faded out, and at once
/// with Windows' "Animation effects" off (`animate` false).
pub fn countdown_leave(
    from: &CountdownFrame,
    out_ms: u64,
    animate: bool,
) -> Option<CountdownFrame> {
    if !animate || out_ms >= FADE_OUT_MS {
        return None;
    }
    let t = out_ms as f32 / LEAVE_MS as f32;
    let k = accelerate(t);
    Some(CountdownFrame {
        opacity: from.opacity * (1.0 - out_ms as f32 / FADE_OUT_MS as f32),
        scale: from.scale + (SMALL - from.scale) * k,
        ..*from
    })
}

/// What [`paint_countdown`] may paint around `centre` at `scale_percent`: the disc, its
/// shadow and the hint under it. The window holding it covers at least this.
pub fn countdown_rect(centre: Point, scale_percent: u32) -> Rect {
    let r = dip_to_px(COUNTDOWN_DISC_DIP / 2.0 + REACH_DIP, scale_percent);
    Rect {
        left: centre.x - r,
        top: centre.y - r,
        right: centre.x + r,
        bottom: centre.y + r,
    }
}

/// Paints the countdown `frame` centred on `centre` (the zone's middle) at `scale_percent`,
/// theme `dark`, the ring in `accent` (`[b, g, r, a]`): the disc with the bars' panel
/// (their opaque tint, inner edge and shadow, the shadow kept in `backdrop` between
/// frames), the arcs, the digit or the dot, and the hint.
pub fn paint_countdown(
    p: &mut Painter<'_>,
    centre: Point,
    scale_percent: u32,
    frame: &CountdownFrame,
    dark: bool,
    accent: [u8; 4],
    backdrop: &Backdrop,
) {
    if frame.opacity <= 0.0 {
        return;
    }
    let (cx, cy) = (centre.x as f32, centre.y as f32);
    let paint = |p: &mut Painter<'_>| {
        let s = frame.scale;
        if (s - 1.0).abs() < 1e-4 {
            disc(p, centre, scale_percent, frame, dark, accent, backdrop);
        } else {
            p.scaled(s, cx * (1.0 - s), cy * (1.0 - s), |p| {
                disc(p, centre, scale_percent, frame, dark, accent, backdrop);
            });
        }
    };
    if frame.opacity >= 1.0 {
        paint(p);
    } else {
        p.opacity(frame.opacity, paint);
    }
}

/// The countdown at rest size and full opacity: [`paint_countdown`] scales and fades it.
fn disc(
    p: &mut Painter<'_>,
    centre: Point,
    scale: u32,
    frame: &CountdownFrame,
    dark: bool,
    accent: [u8; 4],
    backdrop: &Backdrop,
) {
    let t = theme(dark);
    let px = |dip: f32| dip_to_px(dip, scale) as f32;
    let (cx, cy) = (centre.x as f32, centre.y as f32);
    let half = (px(COUNTDOWN_DISC_DIP) / 2.0).round();
    let r = RectF {
        left: cx - half,
        top: cy - half,
        right: cx + half,
        bottom: cy + half,
    };
    p.soft_shadow(backdrop, r, half, &shadow_layers(t.shadow, scale), 1.0);
    let c = PointF { x: cx, y: cy };
    p.fill_ellipse(c, half, half, t.solid);
    let w = px(1.0).max(1.0);
    p.stroke_ellipse(c, half - w / 2.0, half - w / 2.0, w, t.stroke);

    // The arcs: each second's, clockwise from the top, the accent for what is left of it
    // and the track after it. The track is the divider's colour laid on the opaque disc, so
    // where the short lines' caps overlap does not show.
    let ring = Ring {
        c,
        r: half - px(RING_INSET_DIP),
        width: px(RING_DIP),
    };
    let track = over(t.divider_strong, t.solid);
    for i in 0..COUNTDOWN_SECONDS {
        let from = (f32::from(i) * (ARC_DEG + 2.0 * ARC_GAP_DEG) + ARC_GAP_DEG).to_radians();
        let span = ARC_DEG.to_radians();
        let share = (frame.left - f32::from(i)).clamp(0.0, 1.0);
        let share = if share < ARC_MIN { 0.0 } else { share };
        let split = from + span * share;
        if share < 1.0 {
            ring.arc(p, split, from + span, 1.0 - share, track);
        }
        if share > 0.0 {
            ring.arc(p, from, split, share, accent);
        }
    }

    // The digit, or the dot at 0.
    if frame.number > 0 && frame.digit > 0.0 {
        let style = TextStyle {
            family: DIGIT_FONT,
            size: px(DIGIT_DIP),
            weight: 600,
            align: TextAlign::Center,
        };
        let dy = (px(DIGIT_TRAVEL_DIP) * frame.digit_dip / DIGIT_TRAVEL_DIP).round();
        let raise = px(DIGIT_RAISE_DIP);
        let digit_box = RectF {
            top: r.top - raise + dy,
            bottom: r.bottom - raise + dy,
            ..r
        };
        let mut buf = [0u8; 4];
        let number = digit(frame.number).encode_utf8(&mut buf);
        p.text(
            number,
            digit_box,
            &style,
            fade(t.icon, frame.digit.min(1.0)),
        );
    }
    if frame.dot > 0.0 {
        let k = frame.dot.min(1.0);
        let s = frame.dot_scale;
        let halo = px(DOT_DIP / 2.0 + DOT_HALO_DIP) * s;
        p.fill_ellipse(c, halo, halo, fade(t.critical, k * DOT_HALO_ALPHA));
        let dot = px(DOT_DIP / 2.0) * s;
        p.fill_ellipse(c, dot, dot, fade(t.critical, k));
    }

    // The hint, centred under the disc: the label's panel holding the Esc keycap and the
    // words.
    if frame.hint > 0.0 {
        let hint = |p: &mut Painter<'_>| hint(p, cx, r.bottom + px(HINT_GAP_DIP), dark, scale);
        if frame.hint >= 1.0 {
            hint(p);
        } else {
            p.opacity(frame.hint, hint);
        }
    }
}

/// The hint "Esc to cancel" centred on `cx`, its top at `top`.
fn hint(p: &mut Painter<'_>, cx: f32, top: f32, dark: bool, scale: u32) {
    let t = theme(dark);
    let px = |dip: f32| dip_to_px(dip, scale) as f32;
    let k = keycap::SMALL;
    let style = label_style(scale);
    let key_w = keycap_width(p, HINT_KEY, &k, scale);
    let text_w = p.text_width(HINT_TEXT, &style).ceil();
    let w = px(HINT_PAD_LEFT_DIP) + key_w + px(HINT_SPACE_DIP) + text_w + px(HINT_PAD_RIGHT_DIP);
    let left = (cx - w / 2.0).round();
    let top = top.round();
    let panel = RectF {
        left,
        top,
        right: left + w,
        bottom: top + px(HINT_HEIGHT_DIP),
    };
    paint_label_panel(p, panel, dark, scale);
    let key_top = ((panel.top + panel.bottom - px(k.height)) / 2.0).round();
    let key_left = left + px(HINT_PAD_LEFT_DIP);
    let cap = RectF {
        left: key_left,
        top: key_top,
        right: key_left + key_w,
        bottom: key_top + px(k.height),
    };
    paint_keycap(p, HINT_KEY, cap, &k, dark, scale);
    let words_left = cap.right + px(HINT_SPACE_DIP);
    let words = RectF {
        left: words_left,
        right: words_left + text_w,
        ..panel
    };
    p.text(HINT_TEXT, words, &style, t.icon_secondary);
}

/// The circle the arcs lie on.
struct Ring {
    c: PointF,
    r: f32,
    width: f32,
}

impl Ring {
    /// The arc from angle `a` to `b` (radians, clockwise from the top), `share` of a whole
    /// second's arc long, as short round-capped lines: no path geometry or list made each
    /// frame (the colour is opaque, so where their caps overlap does not show).
    fn arc(&self, p: &mut Painter<'_>, a: f32, b: f32, share: f32, color: [u8; 4]) {
        let steps = ((ARC_STEPS * share).ceil() as usize).max(1);
        let at = |i: usize| {
            let q = a + (b - a) * i as f32 / steps as f32 - FRAC_PI_2;
            PointF {
                x: self.c.x + self.r * q.cos(),
                y: self.c.y + self.r * q.sin(),
            }
        };
        let mut from = at(0);
        for i in 1..=steps {
            let to = at(i);
            p.round_line(from, to, self.width, color);
            from = to;
        }
    }
}

/// `top` (`[b, g, r, a]`, straight alpha) laid over the opaque `under`: opaque.
fn over(top: [u8; 4], under: [u8; 4]) -> [u8; 4] {
    let a = f32::from(top[3]) / 255.0;
    let mix = |i: usize| (f32::from(top[i]) * a + f32::from(under[i]) * (1.0 - a)).round() as u8;
    [mix(0), mix(1), mix(2), 0xff]
}

/// The digit `n` (0 to 9) as a character.
fn digit(n: u8) -> char {
    char::from(b'0' + n.min(9))
}

#[cfg(test)]
mod tests {
    use std::f32::consts::TAU;

    use super::*;

    #[test]
    fn three_arcs_and_their_gaps_make_the_circle() {
        let whole = f32::from(COUNTDOWN_SECONDS) * (ARC_DEG + 2.0 * ARC_GAP_DEG);
        assert!((whole.to_radians() - TAU).abs() < 1e-5);
    }
}
