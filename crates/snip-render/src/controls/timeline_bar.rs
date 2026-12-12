//! The clip window's timeline:
//! a slider along the clip, its played part in the accent, the playhead a WinUI thumb; in
//! trim mode a strip of frames with two handles, the kept part framed in the accent and
//! the rest under the overlay's dim.
//!
//! Layout and hit-testing are pure and in physical pixels; [`paint_timeline_bar`] paints.
//! The track and the thumb are the flyouts' slider ([`super::Slider`]'s look): one design
//! for every slider.

use snip_geometry::{Point, PointF, Rect, RectF, dip_to_px};

use super::ControlId;
use super::ControlState;
use super::paint::{SliderParts, fade, focus_ring_around, paint_label_panel, paint_slider, theme};
use crate::painter::{Painter, TextAlign, TextStyle, UI_FONT};
use crate::renderer::Image;

/// The track's thickness at rest and under the pointer, in DIPs.
const TRACK_DIP: f32 = 4.0;
const TRACK_HOVER_DIP: f32 = 6.0;
/// The thumb's size, and the radius of its accent centre at rest, under the pointer and
/// pressed, in DIPs (WinUI's slider thumb: 12, 14 and 10 across).
const THUMB_DIP: f32 = 20.0;
const THUMB_CENTRE_DIP: (f32, f32, f32) = (6.0, 7.0, 5.0);
/// The trim strip's corners, the space between its frames, in DIPs.
const STRIP_RADIUS_DIP: f32 = 6.0;
const CELL_GAP_DIP: f32 = 2.0;
/// A trim handle's width, the accent lines above and below the kept part, in DIPs.
const HANDLE_DIP: f32 = 14.0;
const KEEP_LINE_DIP: f32 = 2.0;
/// A handle's grip: two lines this wide and high, this far apart (left edges), in DIPs.
const GRIP_DIP: (f32, f32, f32) = (2.0, 18.0, 4.0);
/// The overlay's dim over the frames outside the kept part (60 % black).
const SHADE: [u8; 4] = [0x00, 0x00, 0x00, 0x99];
/// The playhead in trim mode: its line's width and how far it reaches past the strip, its
/// knob's diameter, in DIPs; white with a thin dark edge.
const PLAYHEAD_DIP: (f32, f32, f32) = (2.0, 6.0, 10.0);
const PLAYHEAD: [u8; 4] = [0xff, 0xff, 0xff, 0xff];
const PLAYHEAD_EDGE: [u8; 4] = [0x00, 0x00, 0x00, 0x59];
/// The readouts above the handles: space between them and the strip, between their two
/// parts, and their side padding, in DIPs.
const READOUT_GAP_DIP: f32 = 6.0;
const READOUT_SPLIT_DIP: f32 = 6.0;
const READOUT_PAD_DIP: f32 = 8.0;
const READOUT_TEXT_DIP: f32 = 12.0;
/// The readout's height ([`paint_label_panel`]'s), in DIPs.
const READOUT_HEIGHT_DIP: f32 = 24.0;

/// Where the timeline's parts are, in physical pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimelineBar {
    /// The track: frame 0 at its left edge, the last frame at its right edge; a click or a
    /// drag anywhere in it seeks. In trim mode, the strip of frames.
    pub track: Rect,
    /// The playhead's centre: the thumb, or in trim mode the white line.
    pub playhead_x: i32,
    /// In trim mode, the kept part's left and right edges (its first and last frames'
    /// places). The handles stand [`HANDLE_DIP`] outside them.
    pub trim: Option<(i32, i32)>,
}

/// The timeline in `area` for a clip of `frames` frames, the playhead on frame `position`
/// and, in trim mode, the kept frames `trim` (first and last, inclusive). The track is the
/// whole of `area`: the caller leaves room round it for the thumb, the handles and the
/// readouts.
pub fn timeline_bar(
    area: Rect,
    frames: u64,
    position: u64,
    trim: Option<(u64, u64)>,
) -> TimelineBar {
    let x_of = |frame: u64| x_of(area, frame, frames);
    TimelineBar {
        track: area,
        playhead_x: x_of(position),
        trim: trim.map(|(first, last)| (x_of(first.min(last)), x_of(first.max(last)))),
    }
}

/// Where frame `frame` of `frames` sits along `track`.
fn x_of(track: Rect, frame: u64, frames: u64) -> i32 {
    let span = i64::from(track.right - track.left).max(0);
    let last = frames.saturating_sub(1);
    if last == 0 {
        return track.left;
    }
    let f = frame.min(last);
    let along = (f as f64 * span as f64 / last as f64).round() as i64;
    track.left + i32::try_from(along).unwrap_or(0)
}

impl TimelineBar {
    /// The frame (of `frames`) at horizontal position `x`, the nearest one, clamped to
    /// `0..frames - 1`.
    pub fn frame_at(&self, x: i32, frames: u64) -> u64 {
        let span = i64::from(self.track.right - self.track.left);
        let last = frames.saturating_sub(1);
        if span <= 0 || last == 0 {
            return 0;
        }
        let along = i64::from(x - self.track.left).clamp(0, span);
        let f = (along as f64 * last as f64 / span as f64).round();
        (f as u64).min(last)
    }

    /// In trim mode, the start and end handles at `scale_percent`: [`HANDLE_DIP`] wide
    /// just outside the kept part, as high as the strip and its accent lines.
    pub fn handles(&self, scale_percent: u32) -> Option<(Rect, Rect)> {
        let (from, to) = self.trim?;
        let w = dip_to_px(HANDLE_DIP, scale_percent);
        let line = dip_to_px(KEEP_LINE_DIP, scale_percent);
        let (top, bottom) = (self.track.top - line, self.track.bottom + line);
        Some((
            Rect {
                left: from - w,
                top,
                right: from,
                bottom,
            },
            Rect {
                left: to,
                top,
                right: to + w,
                bottom,
            },
        ))
    }

    /// The trim handle under `p` at `scale_percent` ([`ControlId::TrimStart`] or
    /// [`ControlId::TrimEnd`]), if any.
    pub fn hit_handle(&self, p: Point, scale_percent: u32) -> Option<ControlId> {
        let (start, end) = self.handles(scale_percent)?;
        if start.contains(p) {
            Some(ControlId::TrimStart)
        } else if end.contains(p) {
            Some(ControlId::TrimEnd)
        } else {
            None
        }
    }
}

/// How to paint a timeline.
#[derive(Clone, Copy)]
pub struct TimelineView<'a> {
    /// Dark theme.
    pub dark: bool,
    /// The accent colour, `[b, g, r, a]`.
    pub accent: [u8; 4],
    /// The window's scale, in percent.
    pub scale_percent: u32,
    /// The pointer is over the timeline: the track thickens.
    pub hovered: bool,
    /// The thumb's look: `Hovered` and `Pressed` grow and shrink its centre.
    pub thumb: ControlState,
    /// The control with the keyboard focus, if any: a trim handle, or the thumb
    /// ([`ControlId::ClipTimeline`]).
    pub focus: Option<ControlId>,
    /// In trim mode, the frames the strip shows side by side.
    pub frames: &'a [&'a Image],
    /// How far the frames have faded in (they fade in as they arrive), 0.0 to 1.0.
    pub frames_opacity: f32,
    /// In trim mode, the readouts above the start and end handles: a time and a frame
    /// ("0:07.567", "frame 454").
    pub readouts: Option<[(&'a str, &'a str); 2]>,
}

/// A trim handle's look in `state`: `(accent_alpha, grip_alpha, grip_height_dip)`.
fn handle_look(state: ControlState) -> (f32, f32, f32) {
    match state {
        ControlState::Hovered => (0.9, 1.0, 20.0),
        ControlState::Pressed => (0.8, 0.65, 16.0),
        _ => (1.0, 0.8, GRIP_DIP.1),
    }
}

/// Blends a trim handle's look from `blend` into `state`.
fn blend_handle_look(state: ControlState, blend: Option<(ControlState, f32)>) -> (f32, f32, f32) {
    let to = handle_look(state);
    let Some((from_state, t)) = blend else {
        return to;
    };
    let t = t.clamp(0.0, 1.0);
    let from = handle_look(from_state);
    (
        from.0 + (to.0 - from.0) * t,
        from.1 + (to.1 - from.1) * t,
        from.2 + (to.2 - from.2) * t,
    )
}

/// Paints timeline `t` as `view` says.
pub fn paint_timeline_bar(p: &mut Painter<'_>, t: &TimelineBar, view: &TimelineView<'_>) {
    let track_dip = if view.hovered {
        TRACK_HOVER_DIP
    } else {
        TRACK_DIP
    };
    let thumb_dip = match view.thumb {
        ControlState::Hovered => THUMB_CENTRE_DIP.1,
        ControlState::Pressed => THUMB_CENTRE_DIP.2,
        _ => THUMB_CENTRE_DIP.0,
    };
    t.paint_smooth(
        p,
        view,
        track_dip,
        thumb_dip,
        [(ControlState::Normal, None); 2],
    );
}

impl TimelineBar {
    /// Paints the timeline with eased track thickness (`track_dip`), thumb inner radius
    /// (`thumb_inner_dip`), and trim handle hover/press blends (`[start, end]`).
    pub fn paint_smooth(
        &self,
        p: &mut Painter<'_>,
        view: &TimelineView<'_>,
        track_dip: f32,
        thumb_inner_dip: f32,
        handles: [(ControlState, Option<(ControlState, f32)>); 2],
    ) {
        match self.trim {
            None => paint_track(p, self, view, track_dip, thumb_inner_dip),
            Some(kept) => paint_strip(p, self, kept, view, handles),
        }
    }
}

fn paint_track(
    p: &mut Painter<'_>,
    t: &TimelineBar,
    view: &TimelineView<'_>,
    track_dip: f32,
    thumb_inner_dip: f32,
) {
    let scale = view.scale_percent;
    let px = |dip: f32| dip_to_px(dip, scale) as f32;
    let area = RectF::from(t.track);
    let settled_track =
        (track_dip - TRACK_DIP).abs() < 1e-4 || (track_dip - TRACK_HOVER_DIP).abs() < 1e-4;
    let thick = if settled_track {
        px(track_dip)
    } else {
        track_dip * scale as f32 / 100.0
    };
    let mid = ((area.top + area.bottom) / 2.0).round();
    let top = if settled_track {
        (mid - thick / 2.0).round()
    } else {
        mid - thick / 2.0
    };
    let track = RectF {
        top,
        bottom: top + thick,
        ..area
    };
    let x = t.playhead_x as f32;
    let settled_thumb = [THUMB_CENTRE_DIP.0, THUMB_CENTRE_DIP.1, THUMB_CENTRE_DIP.2]
        .iter()
        .any(|&d| (thumb_inner_dip - d).abs() < 1e-4);
    let inner = if settled_thumb {
        px(thumb_inner_dip)
    } else {
        thumb_inner_dip * scale as f32 / 100.0
    };
    let parts = SliderParts {
        track,
        x,
        centre: PointF { x, y: mid },
        outer: px(THUMB_DIP) / 2.0,
        inner,
    };
    paint_slider(p, &parts, view.accent, view.dark, scale);
    if view.focus == Some(ControlId::ClipTimeline) {
        let r = parts.outer;
        let thumb = RectF {
            left: x - r,
            top: mid - r,
            right: x + r,
            bottom: mid + r,
        };
        focus_ring_around(p, thumb, r, scale, view.dark);
    }
}

/// The part `src` of an image `size` that fills a `w` by `h` box without stretching: its
/// middle, cut on the long side.
fn cover(size: (u32, u32), w: f32, h: f32) -> Rect {
    let (sw, sh) = (size.0 as f32, size.1 as f32);
    if sw <= 0.0 || sh <= 0.0 || w <= 0.0 || h <= 0.0 {
        return Rect::default();
    }
    let (cw, ch) = if sw / sh > w / h {
        (sh * w / h, sh)
    } else {
        (sw, sw * h / w)
    };
    let left = ((sw - cw) / 2.0).round() as i32;
    let top = ((sh - ch) / 2.0).round() as i32;
    Rect {
        left,
        top,
        right: left + cw.round() as i32,
        bottom: top + ch.round() as i32,
    }
}

/// The left edges of the two readouts `(centre, width)`: centred over their handles, kept
/// inside `span` and `gap` apart (pushed apart evenly, then held at the span's ends).
fn readout_lefts(r: [(f32, f32); 2], span: (f32, f32), gap: f32) -> [f32; 2] {
    let [(c0, w0), (c1, w1)] = r;
    let hold = |left: f32, w: f32| left.min(span.1 - w).max(span.0);
    let (mut a, mut b) = (hold(c0 - w0 / 2.0, w0), hold(c1 - w1 / 2.0, w1));
    let overlap = a + w0 + gap - b;
    if overlap > 0.0 {
        a = hold(a - overlap / 2.0, w0);
        b = hold(b + overlap / 2.0, w1).max(a + w0 + gap);
        if b + w1 > span.1 {
            b = span.1 - w1;
            a = (b - gap - w0).max(span.0);
        }
    }
    [a, b]
}

fn paint_strip(
    p: &mut Painter<'_>,
    t: &TimelineBar,
    kept: (i32, i32),
    view: &TimelineView<'_>,
    handle_looks: [(ControlState, Option<(ControlState, f32)>); 2],
) {
    let th = theme(view.dark);
    let scale = view.scale_percent;
    let px = |dip: f32| dip_to_px(dip, scale) as f32;
    let strip = RectF::from(t.track);
    let radius = px(STRIP_RADIUS_DIP);
    let (k0, k1) = (kept.0 as f32, kept.1 as f32);

    // The frames on black, the parts outside the kept range dimmed.
    p.clip_round_rect(strip, radius, |p| {
        p.fill_rect(strip, [0x00, 0x00, 0x00, 0xff]);
        let n = view.frames.len();
        let cells = |p: &mut Painter<'_>| {
            let gap = px(CELL_GAP_DIP);
            let w = (strip.right - strip.left - gap * (n as f32 - 1.0)) / n as f32;
            for (i, image) in view.frames.iter().enumerate() {
                let left = (strip.left + i as f32 * (w + gap)).round();
                let right = (strip.left + i as f32 * (w + gap) + w).round();
                let cell = RectF {
                    left,
                    right,
                    ..strip
                };
                let size = image.size();
                let src = cover((size.w, size.h), right - left, strip.bottom - strip.top);
                p.bitmap(image, src, cell);
            }
        };
        if n > 0 && view.frames_opacity >= 1.0 {
            cells(p);
        } else if n > 0 && view.frames_opacity > 0.0 {
            p.opacity_within(strip, view.frames_opacity, cells);
        }
        if k0 > strip.left {
            p.fill_rect(RectF { right: k0, ..strip }, SHADE);
        }
        if k1 < strip.right {
            p.fill_rect(RectF { left: k1, ..strip }, SHADE);
        }
    });

    // The kept part framed in the accent, the handles outside it.
    let line = px(KEEP_LINE_DIP);
    for (top, bottom) in [
        (strip.top - line, strip.top),
        (strip.bottom, strip.bottom + line),
    ] {
        p.fill_rect(
            RectF {
                left: k0,
                top,
                right: k1,
                bottom,
            },
            view.accent,
        );
    }
    if let Some((start, end)) = t.handles(scale) {
        // TextOnAccentFillColorPrimary, as the switch's knob.
        let on_accent = if let Some(c) = crate::contrast::current() {
            c.highlight_text
        } else if view.dark {
            [0x00, 0x00, 0x00, 0xff]
        } else {
            [0xff, 0xff, 0xff, 0xff]
        };
        for ((id, r, outer_left), (h_state, h_blend)) in [
            (ControlId::TrimStart, start, true),
            (ControlId::TrimEnd, end, false),
        ]
        .into_iter()
        .zip(handle_looks)
        {
            let r = RectF::from(r);
            let (accent_a, grip_a, grip_h_dip) = blend_handle_look(h_state, h_blend);
            let mid = ((r.left + r.right) / 2.0).round();
            let inner = if outer_left {
                RectF { left: mid, ..r }
            } else {
                RectF { right: mid, ..r }
            };
            // Outer corners rounded as the strip's, inner ones square against the kept
            // part. When faded (hover/press), composite as one shape so the two halves do
            // not double-blend along their seam.
            let paint_body = |p: &mut Painter<'_>| {
                p.fill_round_rect(r, radius, view.accent);
                p.fill_rect(inner, view.accent);
            };
            if accent_a >= 1.0 {
                paint_body(p);
            } else {
                p.opacity_within(r, accent_a, paint_body);
            }
            let settled_gh = (grip_h_dip - GRIP_DIP.1).abs() < 1e-4;
            let gh = if settled_gh {
                px(grip_h_dip)
            } else {
                grip_h_dip * scale as f32 / 100.0
            };
            let (gw, step) = (px(GRIP_DIP.0), px(GRIP_DIP.2));
            let gy = if settled_gh {
                ((r.top + r.bottom) / 2.0 - gh / 2.0).round()
            } else {
                (r.top + r.bottom) / 2.0 - gh / 2.0
            };
            let first = (mid - (step + gw) / 2.0).round();
            for gx in [first, first + step] {
                p.fill_round_rect(
                    RectF {
                        left: gx,
                        top: gy,
                        right: gx + gw,
                        bottom: gy + gh,
                    },
                    gw / 2.0,
                    fade(on_accent, grip_a),
                );
            }
            if view.focus == Some(id) {
                focus_ring_around(p, r, radius, scale, view.dark);
            }
        }
    }

    // The playhead: a white line past the strip's edges with a knob on top.
    let (lw, reach, knob) = (px(PLAYHEAD_DIP.0), px(PLAYHEAD_DIP.1), px(PLAYHEAD_DIP.2));
    let edge = px(1.0).max(1.0);
    let x = t.playhead_x as f32;
    let left = (x - lw / 2.0).round();
    let bar = RectF {
        left,
        top: strip.top - reach,
        right: left + lw,
        bottom: strip.bottom + reach,
    };
    let knob_centre = PointF {
        x: left + lw / 2.0,
        y: bar.top,
    };
    p.fill_round_rect(bar.grow(edge), lw / 2.0 + edge, PLAYHEAD_EDGE);
    p.fill_ellipse(
        knob_centre,
        knob / 2.0 + edge,
        knob / 2.0 + edge,
        PLAYHEAD_EDGE,
    );
    p.fill_round_rect(bar, lw / 2.0, PLAYHEAD);
    p.fill_ellipse(knob_centre, knob / 2.0, knob / 2.0, PLAYHEAD);

    // The readouts above the handles.
    if let Some(readouts) = view.readouts {
        let strong = TextStyle {
            family: UI_FONT,
            size: px(READOUT_TEXT_DIP),
            weight: 600,
            align: TextAlign::Start,
        };
        let small = TextStyle {
            weight: 400,
            ..strong
        };
        let height = px(READOUT_HEIGHT_DIP);
        let bottom = strip.top - line - px(READOUT_GAP_DIP);
        let pad = px(READOUT_PAD_DIP);
        let measured = readouts.map(|(time, frame)| {
            let tw = p.passing_width(time, &strong).ceil();
            let fw = p.passing_width(frame, &small).ceil();
            (tw, tw + px(READOUT_SPLIT_DIP) + fw + 2.0 * pad)
        });
        // Over their handles' inner edges, kept over the strip and its handles, and apart.
        let handle = px(HANDLE_DIP);
        let span = (strip.left - handle, strip.right + handle);
        let lefts = readout_lefts(
            [(k0, measured[0].1), (k1, measured[1].1)],
            span,
            px(READOUT_SPLIT_DIP),
        );
        for (((time, frame), (tw, width)), left) in readouts.into_iter().zip(measured).zip(lefts) {
            let left = left.round();
            let r = RectF {
                left,
                top: (bottom - height).round(),
                right: left + width,
                bottom: bottom.round(),
            };
            paint_label_panel(p, r, view.dark, scale);
            let text_r = RectF {
                left: r.left + pad,
                ..r
            };
            p.text_passing(time, text_r, &strong, th.icon);
            let frame_r = RectF {
                left: r.left + pad + tw + px(READOUT_SPLIT_DIP),
                ..r
            };
            p.text_passing(frame, frame_r, &small, th.icon_secondary);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn area() -> Rect {
        Rect {
            left: 40,
            top: 100,
            right: 640,
            bottom: 124,
        }
    }

    #[test]
    fn timeline_maps_ends() {
        let t = timeline_bar(area(), 600, 0, None);
        assert_eq!(t.frame_at(t.track.left, 600), 0);
        assert_eq!(t.frame_at(t.track.right, 600), 599);
        assert_eq!(t.frame_at(t.track.left - 50, 600), 0);
        assert_eq!(t.frame_at(t.track.right + 50, 600), 599);
    }

    #[test]
    fn playhead_follows_position() {
        let t = timeline_bar(area(), 600, 300, None);
        let middle = (t.track.left + t.track.right) / 2;
        assert!(
            (t.playhead_x - middle).abs() <= 1,
            "{} vs {middle}",
            t.playhead_x
        );
    }

    #[test]
    fn trim_handle_look_blends_between_states() {
        let rest = handle_look(ControlState::Normal);
        let hovered = handle_look(ControlState::Hovered);
        let pressed = handle_look(ControlState::Pressed);
        assert_eq!(rest, (1.0, 0.8, 18.0));
        assert!(hovered.0 < rest.0 && hovered.1 > rest.1 && hovered.2 > rest.2);
        assert!(pressed.0 < hovered.0 && pressed.1 < rest.1 && pressed.2 < rest.2);
        assert_eq!(blend_handle_look(ControlState::Hovered, None), hovered);
        assert_eq!(
            blend_handle_look(ControlState::Hovered, Some((ControlState::Normal, 0.0))),
            rest
        );
        assert_eq!(
            blend_handle_look(ControlState::Hovered, Some((ControlState::Normal, 1.0))),
            hovered
        );
        let mid = blend_handle_look(ControlState::Hovered, Some((ControlState::Normal, 0.5)));
        assert!((mid.0 - 0.95).abs() < 1e-5, "{mid:?}");
        assert!((mid.1 - 0.9).abs() < 1e-5, "{mid:?}");
        assert!((mid.2 - 19.0).abs() < 1e-5, "{mid:?}");
    }
}

#[cfg(test)]
mod readout_tests {
    use super::readout_lefts;

    /// The readouts sit centred over their handles, inside the strip's span, never on top
    /// of each other.
    #[test]
    fn readouts_stay_inside_and_apart() {
        let span = (26.0, 654.0);
        // Far apart: centred.
        assert_eq!(
            readout_lefts([(150.0, 100.0), (500.0, 110.0)], span, 6.0),
            [100.0, 445.0]
        );
        // At the strip's start: held at its left end.
        assert_eq!(
            readout_lefts([(40.0, 100.0), (500.0, 110.0)], span, 6.0),
            [26.0, 445.0]
        );
        // Close together: pushed apart evenly.
        let [a, b] = readout_lefts([(300.0, 100.0), (320.0, 100.0)], span, 6.0);
        assert!((a + 100.0 + 6.0 - b).abs() < 0.01, "{a} {b}");
        assert!(((a + b + 100.0) / 2.0 - 310.0).abs() < 0.01, "{a} {b}");
        // Close together at the right end: held there, the start one before it.
        let [a, b] = readout_lefts([(640.0, 100.0), (650.0, 100.0)], span, 6.0);
        assert_eq!(b, 554.0);
        assert_eq!(a, 448.0);
        // Close together at the left end.
        let [a, b] = readout_lefts([(40.0, 100.0), (45.0, 100.0)], span, 6.0);
        assert_eq!((a, b), (26.0, 132.0));
    }
}
