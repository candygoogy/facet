//! The selection's line, handles and snap look on the selection layer.

use super::*;

/// The zone line's template at one scale: [`paint_highlight`] round `window` in a surface
/// `size` pixels square. Its line, halo and shadow reach `out` pixels outside the window and
/// `inner` inside it, and are the same all along each edge between its corners' `inner`
/// pixels: the zone line's pieces ([`line_pieces`]) cut the corners out of it as they are
/// and stretch one row or column of each edge to any length, so a line round any window is
/// these pixels, never painted again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LineTemplate {
    /// How far the line's pixels reach outside its window.
    pub out: i32,
    /// How far they reach inside it.
    pub inner: i32,
    /// The window it is painted round, in the surface's pixels.
    pub window: Rect,
    /// The surface's side.
    pub size: i32,
}

impl LineTemplate {
    fn from_reaches(out: i32, inner: i32) -> LineTemplate {
        // Each edge keeps this many pixels the same between its corners.
        const RUN: i32 = 8;
        let side = 2 * inner + 2 * RUN;
        LineTemplate {
            out,
            inner,
            window: Rect {
                left: out,
                top: out,
                right: out + side,
                bottom: out + side,
            },
            size: 2 * out + side,
        }
    }
}

/// [`LineTemplate`] at `scale_percent`.
pub fn line_template(scale_percent: u32) -> LineTemplate {
    let out = marks_reach(scale_percent).max(dip_to_px(CUTOUT_SHADOW_REACH_DIP, scale_percent)) + 2;
    let inner = marks_inner_reach(scale_percent) + 2;
    LineTemplate::from_reaches(out, inner)
}

/// One piece of the zone line ([`line_pieces`]): the part `clip` of the template (its
/// pixels), shown at `x × scale.0 + offset.0`, `y × scale.1 + offset.1` (whole pixels).
/// A corner is moved alone; an edge is one row or column stretched along its length.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LinePiece {
    /// The template's pixels it shows; empty: none.
    pub clip: Rect,
    /// Its stretch across and down (1: none).
    pub scale: (i32, i32),
    /// Where its pixels go, after the stretch.
    pub offset: (i32, i32),
}

impl LinePiece {
    pub(crate) fn empty() -> Self {
        Self::translated(Rect::default(), (0, 0))
    }

    fn translated(clip: Rect, offset: (i32, i32)) -> Self {
        Self {
            clip,
            scale: (1, 1),
            offset,
        }
    }

    /// Where it shows, in the pixels `rect` was in.
    pub fn shown(&self) -> Rect {
        let c = self.clip;
        Rect {
            left: c.left * self.scale.0 + self.offset.0,
            top: c.top * self.scale.1 + self.offset.1,
            right: c.right * self.scale.0 + self.offset.0,
            bottom: c.bottom * self.scale.1 + self.offset.1,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct PieceSpan {
    start: i32,
    end: i32,
    scale: i32,
    offset: i32,
}

fn piece_spans(
    (lo, hi): (i32, i32),
    (start, end): (i32, i32),
    out: i32,
    exact: bool,
    cap: i32,
    sample: Option<i32>,
) -> [Option<PieceSpan>; 3] {
    let len = end.max(start).abs_diff(start) as i32;
    // Opposite corners meet halfway on small windows. Only a sampled edge fills the gap.
    let first = cap.min(len / 2);
    let last = cap.min(len - first);
    let stretch = len - first - last;
    let fixed = |start, end, offset| {
        (start < end).then_some(PieceSpan {
            start,
            end,
            scale: 1,
            offset,
        })
    };
    if exact && len == hi - lo {
        return [fixed(lo - out, hi + out, start - lo), None, None];
    }
    [
        fixed(lo - out, lo + first, start - lo),
        sample.filter(|_| stretch > 0).map(|sample| PieceSpan {
            start: sample,
            end: sample + 1,
            scale: stretch,
            offset: start + first - sample * stretch,
        }),
        fixed(hi - last, hi + out, end - hi),
    ]
}

fn piece(x: Option<PieceSpan>, y: Option<PieceSpan>) -> LinePiece {
    match (x, y) {
        (Some(x), Some(y)) => LinePiece {
            clip: Rect {
                left: x.start,
                top: y.start,
                right: x.end,
                bottom: y.end,
            },
            scale: (x.scale, y.scale),
            offset: (x.offset, y.offset),
        },
        _ => LinePiece::empty(),
    }
}

fn frame_pieces(
    [left, x, right]: [Option<PieceSpan>; 3],
    [top, y, bottom]: [Option<PieceSpan>; 3],
) -> [LinePiece; 8] {
    [
        piece(left, top),
        piece(right, top),
        piece(left, bottom),
        piece(right, bottom),
        piece(x, top),
        piece(x, bottom),
        piece(left, y),
        piece(right, y),
    ]
}

/// The zone line round `rect` (any pixels) as eight pieces of template `t`: the four
/// corners, then the top, bottom, left and right edges. They do not overlap, and together
/// they show what [`paint_highlight`] paints round `rect` (but for a window narrower than two
/// corners, whose corners meet halfway). No piece is painted: placing a line is moving
/// pieces.
pub fn line_pieces(t: &LineTemplate, rect: Rect) -> [LinePiece; 8] {
    // Stretch a middle row or column unless the template already matches a tiny axis.
    let axis = |lo, hi, start, end| {
        piece_spans(
            (lo, hi),
            (start, end),
            t.out,
            hi - lo < 2 * t.inner,
            t.inner,
            Some((lo + hi) / 2),
        )
    };
    let w = t.window;
    frame_pieces(
        axis(w.left, w.right, rect.left, rect.right),
        axis(w.top, w.bottom, rect.top, rect.bottom),
    )
}

/// Active magnetic snap highlight carried by [`SelectionLineView`] when resizing a standing
/// rectangle against a magnetic edge (`!guides.is_point() && guides.fade > 0`), so the
/// luminous snapped edge composites strictly beneath the single white handle pass and the
/// accent corner bracket composites above it in the same commit as the dim bands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SelectionSnapView {
    /// Active magnetic snap guides (virtual-desktop pixels).
    pub guides: SnapGuides,
    /// Theme accent colour (BGRA).
    pub accent: [u8; 4],
}

/// What the compositor's selection line ([`crate::SelectionLine`]) shows for a rectangle
/// selection on one frame, in virtual-desktop pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SelectionLineView {
    /// The selection rectangle (virtual-desktop pixels).
    pub rect: Rect,
    /// Corner brackets and side handles are shown (`true`: selected rectangle; `false`:
    /// dragging).
    pub handles: bool,
    /// The Text extractor's 1-pixel dashed outline just outside `rect` (`true`) or the
    /// normal 2-DIP outline just inside `rect` (`false`).
    pub thin: bool,
    /// Outer 14-DIP cutout lift shadow is shown (`false` during recording hand-off fade).
    pub shadow: bool,
    /// Outline's dash gaps as a share of the selection's gap (`0.0`: solid; `1.0`: dashed).
    pub gap: f32,
    /// Outline's clockwise dash step as a share of one dash and gap (`0.0`: at rest).
    pub step: f32,
    /// Outline opacity (`0.0` to `1.0`).
    pub outline_opacity: f32,
    /// Corner-bracket and side-handle grow progress (`0.0` to `1.0`) when `handles`.
    pub handle_grow: f32,
    /// Corner-bracket and side-handle opacity (`0.0` to `1.0`) when `handles`.
    pub handle_opacity: f32,
    /// Active magnetic snap highlight for a standing selection (`handles == true`).
    pub snap: Option<SelectionSnapView>,
}

/// What the compositor's selection line shows for `selection`, `motion`, `extractor`,
/// `snap_guides`, `accent` and `exiting` (virtual-desktop pixels); `None` when no rectangle
/// selection's marks are shown. During an unheld exit (`exiting` with no
/// `exiting_marks_fade`), callers keep the line frozen where it was and fade the layer on
/// the compositor.
pub fn selection_line_of(
    selection: &Selection,
    motion: &Motion,
    extractor: Option<&ExtractorView<'_>>,
    snap_guides: Option<SnapGuides>,
    accent: [u8; 4],
    exiting: bool,
) -> Option<SelectionLineView> {
    let thin = extractor.is_some();
    let moving = marks_motion(motion.marks, thin);
    let shape = Shape::of(selection).lit_marks(&moving);
    if exiting {
        let fade = motion.exiting_marks_fade.filter(|&f| f > 0.0)?;
        let Shape::Rect(rect, handles) = shape else {
            return None;
        };
        return Some(SelectionLineView {
            rect,
            handles,
            thin: false,
            shadow: false,
            gap: 1.0,
            step: 0.0,
            outline_opacity: fade,
            handle_grow: if handles { 0.35 + 0.65 * fade } else { 0.0 },
            handle_opacity: if handles { fade } else { 0.0 },
            snap: None,
        });
    }
    if extractor.is_some_and(|e| !e.marks || e.lines.is_some()) {
        return None;
    }
    let Shape::Rect(rect, handles) = shape else {
        return None;
    };
    let (gap, step, handle_grow, handle_opacity) = if handles {
        let (grow, opacity) = moving.handles.unwrap_or((1.0, 1.0));
        (
            moving.gap.unwrap_or(1.0),
            moving.step.unwrap_or(0.0),
            grow,
            opacity,
        )
    } else {
        (1.0, 0.0, 0.0, 0.0)
    };
    let snap = if handles {
        snap_guides
            .filter(|g| !g.is_point() && g.fade > 0 && (g.x.is_some() || g.y.is_some()))
            .map(|guides| SelectionSnapView { guides, accent })
    } else {
        None
    };
    Some(SelectionLineView {
        rect,
        handles,
        thin,
        shadow: true,
        gap,
        step,
        outline_opacity: 1.0,
        handle_grow,
        handle_opacity,
        snap,
    })
}

/// The [`Marks`] parameters for `scale_percent` and `thin` (Text extractor's 1-pixel line).
pub(super) fn selection_marks_style(scale_percent: u32, thin: bool) -> Marks {
    let px = |dip: f32| dip_to_px(dip, scale_percent) as f32;
    if thin {
        Marks {
            width: 1.0,
            halo: 1.0,
            dashes: Dashes {
                dash: px(THIN_DASH_DIP).max(1.0),
                gap: px(THIN_GAP_DIP).max(1.0),
                offset: 0.0,
            },
        }
    } else {
        Marks {
            width: px(OUTLINE_DIP).max(1.0),
            halo: px(HALO_DIP).max(1.0),
            dashes: OUTLINE_DASHES,
        }
    }
}

/// The centre line of a rectangle selection's outline: inset by half the white width for a
/// normal selection, or expanded by half a pixel outside `rect` for the Text extractor.
pub(super) fn selection_outline_line(rect: Rect, width: f32, thin: bool) -> RectF {
    if thin {
        RectF::from(rect).grow(width / 2.0)
    } else {
        inset(RectF::from(rect), width / 2.0)
    }
}

/// [`LineTemplate`] for the selection line's base layer (cutout shadow and outline dark
/// halo) at `scale_percent` and `thin`, clamping any axis narrower than the outline width
/// (`!thin && side < width`) inside the same surface allocation so opposite halos match
/// `paint_overlay` pixel-for-pixel.
pub fn selection_base_template_for(
    scale_percent: u32,
    thin: bool,
    rect_size: Size,
) -> LineTemplate {
    let mut t = selection_base_template(scale_percent, thin);
    if thin {
        return t;
    }
    let min_side = selection_marks_style(scale_percent, false).width as i32;
    let w = rect_size.w as i32;
    let h = rect_size.h as i32;
    if w > 0 && w < min_side {
        t.window.right = t.window.left + w;
    }
    if h > 0 && h < min_side {
        t.window.bottom = t.window.top + h;
    }
    t
}

/// [`LineTemplate`] for the selection line's base layer (cutout shadow and outline dark
/// halo) at `scale_percent` and `thin`.
pub fn selection_base_template(scale_percent: u32, thin: bool) -> LineTemplate {
    let marks = selection_marks_style(scale_percent, thin);
    let out = marks_reach(scale_percent).max(dip_to_px(CUTOUT_SHADOW_REACH_DIP, scale_percent)) + 2;
    let inner = if thin {
        (marks.halo as i32).max(1) + 2
    } else {
        ((marks.width + marks.halo) as i32).max(1) + 2
    };
    LineTemplate::from_reaches(out, inner)
}

/// Paints the selection line's uniform base layer (cutout lift shadow and solid outline
/// dark halo) round `window` into the template surface of [`selection_base_template`].
#[allow(
    clippy::too_many_arguments,
    reason = "selection base look parameters match overlay painting"
)]
pub fn paint_selection_base(
    p: &mut Painter<'_>,
    window: Rect,
    scale_percent: u32,
    dim: f32,
    dark: bool,
    thin: bool,
    shadow: bool,
    outline_opacity: f32,
) {
    let marks = selection_marks_style(scale_percent, thin);
    if shadow {
        paint_cutout_shadow(p, window, scale_percent, dim, dark);
    }
    if outline_opacity > 0.0 {
        let line = selection_outline_line(window, marks.width, thin);
        marks.outline_halo(p, line, outline_opacity);
    }
}

/// The integer pixel dash specification for the compositor's dashed white outline
/// ([`selection_dash_spec`], [`selection_dash_pieces`], [`paint_dash_strip`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SelectionDashSpec {
    /// White line thickness in physical pixels (`>= 1`).
    pub width: u32,
    /// Lit dash run length in physical pixels (`>= 1`).
    pub dash: u32,
    /// Transparent gap length in physical pixels (`0`: solid white line).
    pub gap: u32,
    /// Pattern period (`dash + gap`, `>= 1`).
    pub period: u32,
    /// Clockwise pattern offset in physical pixels (`0..period`).
    pub skip: i32,
    /// `true` when the white outline sits outside `rect` (Text extractor), `false` inside.
    pub outside: bool,
    /// Premultiplied white alpha byte (`0..=255`).
    pub alpha: u8,
}

/// Computes the exact pixel [`SelectionDashSpec`] matching [`Marks::outline_white`] and
/// [`Painter::stroke_rect_dashed_faded`].
pub fn selection_dash_spec(
    scale_percent: u32,
    thin: bool,
    gap: f32,
    step: f32,
    opacity: f32,
) -> SelectionDashSpec {
    let marks = selection_marks_style(scale_percent, thin);
    let width_f = marks.width;
    let width = width_f.round().max(1.0) as u32;
    let alpha = (255.0 * opacity.clamp(0.0, 1.0)).round() as u8;
    let d = marks.dashes;
    let px = |v: f32| (v * width_f).round().max(0.0) as u32;
    if gap <= 0.0 {
        let period = (px(d.dash).max(1) + px(d.gap)).max(1);
        return SelectionDashSpec {
            width,
            dash: period,
            gap: 0,
            period,
            skip: 0,
            outside: thin,
            alpha,
        };
    }
    let period_units = d.dash + d.gap;
    let gap_units = d.gap * gap.min(1.0);
    let dash_units = period_units - gap_units;
    let offset = d.offset - period_units * step;
    let dash = px(dash_units).max(1);
    let gap_px = px(gap_units);
    let period = dash + gap_px;
    let skip = (offset * width_f).rem_euclid(period as f32).round() as i32 % period as i32;
    SelectionDashSpec {
        width,
        dash,
        gap: gap_px,
        period,
        skip,
        outside: thin,
        alpha,
    }
}

/// Builds the premultiplied-BGRA horizontal (`length × spec.width`) or vertical
/// (`spec.width × length`) dash strip bitmap for [`SelectionDashSpec`].
pub fn paint_dash_strip(horizontal: bool, spec: &SelectionDashSpec, length: u32) -> Bitmap {
    let length = length.max(1);
    let w_px = spec.width.max(1);
    let size = if horizontal {
        Size { w: length, h: w_px }
    } else {
        Size { w: w_px, h: length }
    };
    let mut bmp = Bitmap::new(size);
    if spec.alpha == 0 {
        return bmp;
    }
    let lit = [spec.alpha; 4];
    let period = spec.period.max(1);
    if horizontal {
        let row_bytes = (length as usize) * 4;
        for x in 0..length {
            if x % period < spec.dash {
                let off = (x as usize) * 4;
                bmp.bgra[off..off + 4].copy_from_slice(&lit);
            }
        }
        for y in 1..w_px as usize {
            let dst = y * row_bytes;
            bmp.bgra.copy_within(0..row_bytes, dst);
        }
    } else {
        for y in 0..length {
            if y % period < spec.dash {
                let row = (y * w_px) as usize * 4;
                for x in 0..w_px as usize {
                    let off = row + x * 4;
                    bmp.bgra[off..off + 4].copy_from_slice(&lit);
                }
            }
        }
    }
    bmp
}

/// The four dashed white outline pieces (`[top, right, bottom, left]`) for `rect` (window
/// pixels) on a monitor of `monitor_size`: `top` and `bottom` index into the horizontal
/// strip of length `monitor_size.w + spec.period`, `right` and `left` into the vertical
/// strip of length `monitor_size.h + spec.period`. Every piece has scale `(1, 1)` and
/// matches [`Painter::stroke_rect_dashed_faded`] pixel for pixel.
pub fn selection_dash_pieces(
    spec: &SelectionDashSpec,
    rect: Rect,
    monitor_size: Size,
) -> [LinePiece; 4] {
    let empty = LinePiece::empty();
    if rect.is_empty() || spec.alpha == 0 || monitor_size.w == 0 || monitor_size.h == 0 {
        return [empty; 4];
    }
    let w_px = spec.width as i32;
    let o = if spec.outside {
        grow_px(rect, w_px)
    } else {
        rect
    };
    let mon = Rect {
        left: 0,
        top: 0,
        right: i32::try_from(monitor_size.w).unwrap_or(i32::MAX),
        bottom: i32::try_from(monitor_size.h).unwrap_or(i32::MAX),
    };
    let period = spec.period.max(1) as i32;
    let dash = spec.dash as i32;
    let skip = spec.skip;

    let strip = |band: Rect, horizontal: bool, phase: i32| {
        let Some(v) = band.intersect(&mon) else {
            return empty;
        };
        // The clipped start keeps the phase it had before crossing the monitor edge.
        let (left, top) = if horizontal {
            ((v.left - phase).rem_euclid(period), 0)
        } else {
            (0, (v.top - phase).rem_euclid(period))
        };
        let clip = Rect {
            left,
            top,
            right: left + (v.right - v.left),
            bottom: top + (v.bottom - v.top),
        };
        LinePiece::translated(clip, (v.left - left, v.top - top))
    };
    let top = Rect {
        bottom: (o.top + w_px).min(o.bottom),
        ..o
    };
    let right = Rect {
        left: (o.right - w_px).max(o.left),
        ..o
    };
    let bottom = Rect {
        top: (o.bottom - w_px).max(o.top),
        ..o
    };
    let left = Rect {
        right: (o.left + w_px).min(o.right),
        ..o
    };
    [
        strip(top, true, o.left - skip),
        strip(right, false, o.top - skip),
        strip(bottom, true, o.right - dash + skip),
        strip(left, false, o.bottom - dash + skip),
    ]
}

/// Layout of the small template surface holding the selection's corner brackets and side
/// pills (halo and white passes) for one `(scale_percent, thin, grow)`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HandlesTemplate {
    /// Surface dimensions in physical pixels.
    pub size: Size,
    /// Padding outside the template rectangle in each corner box.
    pub out: i32,
    /// How far a corner bracket's halo reaches inward from the rectangle's edge.
    pub corner_in: i32,
    /// Side length of the square halo and white corner boxes (`white` starts at `x = corner_box`).
    pub corner_box: i32,
    /// Template rectangle in the halo corner box (`[0..corner_box, 0..corner_box]`).
    pub window: Rect,
    /// Whether corner brackets have non-zero length (`grown >= 0.5`).
    pub brackets_shown: bool,
    /// Outline centre-line inset from the rectangle's outer edge (`-0.5` for `thin`).
    inset_f: f32,
    /// Outline stroke width in physical pixels.
    outline_width: f32,
    /// Whether this template uses the Text extractor's thin outline placement.
    thin: bool,
    /// True when `window` width was clamped to an exact tiny rectangle width (`< min_corner_span`).
    exact_x: bool,
    /// True when `window` height was clamped to an exact tiny rectangle height (`< min_corner_span`).
    exact_y: bool,
    /// Corner bracket stroke thickness in pixels.
    thick: f32,
    /// Corner bracket arm length (minus half thickness) when apart.
    arm: f32,
    /// Minimum side length for side pills to show.
    room: f32,
    /// Straight horizontal/vertical bracket arm reach inward from the rectangle's edge,
    /// for bridging tiny rectangles where corners meet.
    straight_in: i32,
    /// Horizontal pill cell dimensions and row origin `y` (`[halo_even, halo_odd, white_even, white_odd]`).
    h_pill: (i32, i32, i32),
    /// Vertical pill cell dimensions and row origin `y` (`[halo_even, halo_odd, white_even, white_odd]`).
    v_pill: (i32, i32, i32),
    /// Pill length and thickness in pixels.
    pill_long: f32,
    pill_short: f32,
    /// Dark halo width in pixels.
    halo: f32,
}

/// Computes the [`HandlesTemplate`] layout for `scale_percent`, `thin`, `grow` (`0.0..=1.0`)
/// and a target rectangle `rect_size`. For normal selections (`w` and `h` wide enough that
/// opposite bracket strokes and halos never meet across the midpoint), this returns the fixed
/// reusable template; for tiny axes, `window` clamps to that exact axis inside the same
/// surface dimensions so opposite brackets merge identically to [`paint_frame`].
pub fn handles_template_for(
    scale_percent: u32,
    thin: bool,
    grow: f32,
    rect_size: Size,
) -> HandlesTemplate {
    let px = |dip: f32| dip_to_px(dip, scale_percent) as f32;
    let marks = selection_marks_style(scale_percent, thin);
    let thick = px(BRACKET_DIP);
    let halo = marks.halo;
    let inset_f = if thin { -0.5 } else { marks.width / 2.0 };
    let grow = grow.clamp(0.0, 1.0);
    let max_arm = (px(BRACKET_ARM_DIP) - thick / 2.0).max(0.0);
    let grown = px(BRACKET_ARM_DIP) * grow;
    let brackets_shown = grown >= 0.5;
    let arm = (grown - thick / 2.0).max(0.0);
    let max_pill_long = px(PILL_LENGTH_DIP);
    let max_pill_short = px(PILL_DIP);
    let pill_scale = 0.5 + 0.5 * grow;
    let pill_long = max_pill_long * pill_scale;
    let pill_short = max_pill_short * pill_scale;
    let room = 2.0 * px(BRACKET_ARM_DIP) + px(PILL_LENGTH_DIP) + 2.0 * px(PILL_ROOM_DIP);
    let out = ((thick.max(max_pill_short) / 2.0 + halo - inset_f).ceil() as i32).max(0) + 2;
    let reach_in = |a: f32| {
        ((inset_f + a + thick / 2.0 + halo).ceil() as i32)
            .max((inset_f + a + thick).ceil() as i32)
            .max(1)
            + 2
    };
    // Box dimensions use full `grow = 1.0` so handle-grow / recording-retract animations
    // reuse one virtual surface without reallocating it per frame.
    let box_in = reach_in(max_arm);
    let corner_in = reach_in(arm).min(box_in);
    let corner_side = 2 * box_in + 8;
    let corner_box = 2 * out + corner_side;
    // Opposite bracket arms/halos can share midpoint pixels whenever a side is narrower than
    // twice the inward reach of one side's bracket + halo.
    let min_corner_span = 2 * ((inset_f + thick / 2.0 + halo).ceil() as i32).max(1) + 2;
    let exact_x = rect_size.w > 0 && (rect_size.w as i32) < min_corner_span;
    let exact_y = rect_size.h > 0 && (rect_size.h as i32) < min_corner_span;
    let win_w = if exact_x {
        rect_size.w as i32
    } else {
        corner_side
    };
    let win_h = if exact_y {
        rect_size.h as i32
    } else {
        corner_side
    };
    let window = Rect {
        left: out,
        top: out,
        right: out + win_w,
        bottom: out + win_h,
    };
    let straight_start = (inset_f + thick / 2.0 + halo).ceil() as i32;
    let straight_end = (inset_f + arm).floor() as i32;
    let straight_in = if straight_end > straight_start {
        straight_end
    } else {
        0
    };
    let h_pill_w = (max_pill_long + 2.0 * halo).ceil() as i32 + 4;
    let h_pill_h = (max_pill_short + 2.0 * halo).ceil() as i32 + 4;
    let v_pill_w = h_pill_h;
    let v_pill_h = h_pill_w;
    let h_y = corner_box;
    let v_y = h_y + h_pill_h;
    let total_w = (2 * corner_box).max(4 * h_pill_w).max(4 * v_pill_w).max(1) as u32;
    let total_h = (v_y + v_pill_h).max(1) as u32;
    HandlesTemplate {
        size: Size {
            w: total_w,
            h: total_h,
        },
        out,
        corner_in,
        corner_box,
        window,
        brackets_shown,
        inset_f,
        outline_width: marks.width,
        thin,
        exact_x,
        exact_y,
        thick,
        arm,
        room,
        straight_in,
        h_pill: (h_pill_w, h_pill_h, h_y),
        v_pill: (v_pill_w, v_pill_h, v_y),
        pill_long,
        pill_short,
        halo,
    }
}

// On a small selection the brackets meet (also when only a sliver of outline would be
// left between them); their arms then overlap by the round end, so no notch shows.
pub(super) fn bracket_arm(side: f32, arm: f32, thick: f32) -> f32 {
    if side / 2.0 - arm < thick {
        (side / 2.0 + thick / 2.0).min(side)
    } else {
        arm
    }
}

pub(super) fn corner_brackets(line: RectF, arm_x: f32, arm_y: f32) -> [[PointF; 3]; 4] {
    [
        (line.left, line.top, 1.0, 1.0),
        (line.right, line.top, -1.0, 1.0),
        (line.right, line.bottom, -1.0, -1.0),
        (line.left, line.bottom, 1.0, -1.0),
    ]
    .map(|(x, y, sx, sy)| {
        [
            PointF {
                x,
                y: y + sy * arm_y,
            },
            PointF { x, y },
            PointF {
                x: x + sx * arm_x,
                y,
            },
        ]
    })
}

/// Paints the corner brackets and side pills (halo and white passes) into the template
/// surface laid out by `t` at `opacity` (`0.0` to `1.0`).
pub fn paint_selection_handles(p: &mut Painter<'_>, t: &HandlesTemplate, opacity: f32) {
    if opacity <= 0.0 {
        return;
    }
    let dark = faded(HALO, opacity);
    let white = faded(WHITE, opacity);
    let arm = t.arm;
    let thick = t.thick;
    let halo = t.halo;
    if t.brackets_shown {
        for (dx, width, color) in [(0, thick + 2.0 * halo, dark), (t.corner_box, thick, white)] {
            let tw = t.window.translate(dx, 0);
            let line = selection_outline_line(tw, t.outline_width, t.thin);
            let brackets = corner_brackets(
                line,
                bracket_arm(line.right - line.left, arm, thick),
                bracket_arm(line.bottom - line.top, arm, thick),
            );
            let slices: [&[PointF]; 4] = [&brackets[0], &brackets[1], &brackets[2], &brackets[3]];
            if let Some(geom) = p.build_polylines(&slices, false) {
                p.stroke_path_round(&geom, width, color);
            }
        }
    }
    let edge_phase = t.inset_f.rem_euclid(1.0);
    for (horizontal, (w, h, y)) in [(true, t.h_pill), (false, t.v_pill)] {
        for slot in 0..4i32 {
            let odd = if slot % 2 != 0 { 0.5 } else { 0.0 };
            let (dx, dy, width, height) = if horizontal {
                (odd, edge_phase, t.pill_long, t.pill_short)
            } else {
                (edge_phase, odd, t.pill_short, t.pill_long)
            };
            let cx = (slot * w + w / 2) as f32 + dx;
            let cy = (y + h / 2) as f32 + dy;
            let r = RectF {
                left: cx - width / 2.0,
                top: cy - height / 2.0,
                right: cx + width / 2.0,
                bottom: cy + height / 2.0,
            };
            if slot >= 2 {
                p.fill_round_rect(r, t.pill_short / 2.0, white);
            } else {
                p.fill_round_rect(r.grow(halo), t.pill_short / 2.0 + halo, dark);
            }
        }
    }
}

/// The handle pieces of [`selection_handle_pieces`]: eight halo pieces (four corners, then
/// top, bottom, left and right side pills or tiny-rect bridges) drawn below the dashed white
/// line, and eight matching white pieces drawn above it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SelectionHandlePieces {
    /// Four corner halos and four pill/bridge halos (below the dashed white outline).
    pub halo: [LinePiece; 8],
    /// Four corner whites and four pill/bridge whites (above the dashed white outline).
    pub white: [LinePiece; 8],
}

/// Computes the 8 halo and 8 white pieces of template `t` for `rect` (window pixels),
/// matching [`paint_frame`]'s corner brackets and side pills without overlapping pieces.
pub fn selection_handle_pieces(t: &HandlesTemplate, rect: Rect) -> SelectionHandlePieces {
    let empty = LinePiece::empty();
    if rect.is_empty() {
        return SelectionHandlePieces {
            halo: [empty; 8],
            white: [empty; 8],
        };
    }
    let line = selection_outline_line(rect, t.outline_width, t.thin);
    let line_w = (line.right - line.left).max(0.0);
    let line_h = (line.bottom - line.top).max(0.0);
    let (l, tp, r, b) = (rect.left, rect.top, rect.right, rect.bottom);
    let tw = t.window;
    let axis = |lo, hi, dest, exact, length: f32| {
        // Only bridge brackets that meet. A gap between separated arms stays empty.
        let bridge = length / 2.0 - t.arm < t.thick && t.straight_in > 0;
        let cap = if bridge { t.straight_in } else { t.corner_in };
        piece_spans(
            (lo, hi),
            dest,
            t.out,
            exact,
            cap,
            bridge.then_some(lo + cap - 1),
        )
    };
    let y = axis(tw.top, tw.bottom, (tp, b), t.exact_y, line_h);
    let pass = |white: bool| -> [LinePiece; 8] {
        let dx = if white { t.corner_box } else { 0 };
        let mut pieces = if t.brackets_shown {
            frame_pieces(
                axis(tw.left + dx, tw.right + dx, (l, r), t.exact_x, line_w),
                y,
            )
        } else {
            [empty; 8]
        };
        let pill = |horizontal: bool, edge: f32| {
            let ((width, height, top), sum) = if horizontal {
                (t.h_pill, l + r)
            } else {
                (t.v_pill, tp + b)
            };
            let slot = 2 * i32::from(white) + sum.rem_euclid(2);
            let left = slot * width;
            let mid = sum.div_euclid(2);
            let edge = edge.floor() as i32;
            let (x, y) = if horizontal { (mid, edge) } else { (edge, mid) };
            LinePiece::translated(
                Rect {
                    left,
                    top,
                    right: left + width,
                    bottom: top + height,
                },
                (x - (left + width / 2), y - (top + height / 2)),
            )
        };
        if line_w >= t.room {
            pieces[4] = pill(true, line.top);
            pieces[5] = pill(true, line.bottom);
        }
        if line_h >= t.room {
            pieces[6] = pill(false, line.left);
            pieces[7] = pill(false, line.right);
        }
        pieces
    };

    SelectionHandlePieces {
        halo: pass(false),
        white: pass(true),
    }
}

/// Layout of the small lazy virtual surface holding the magnetic snap edge 3-slice strips
/// (composited below white handles) and the active snapped corner's accent bracket arm(s)
/// (composited above white handles).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SelectionSnapTemplate {
    /// Surface dimensions in physical pixels (constant for a given `(scale, thin)` so pulse
    /// and slide updates never reallocate the virtual surface).
    pub size: Size,
    scale_percent: u32,
    thin: bool,
    outline_w: f32,
    edge_pad: i32,
    cap_in: i32,
    /// Vertical strip cell `[0..v_w, 0..v_len]` (`exact_y` clamps `v_len` to tiny heights).
    v_w: i32,
    v_len: i32,
    exact_y: bool,
    /// Horizontal strip cell `[0..h_len, h_y..h_y + h_h]` (`exact_x` clamps `h_len` to tiny widths).
    h_y: i32,
    h_h: i32,
    h_len: i32,
    exact_x: bool,
    /// Active snapped corner accent bracket cell.
    b_cell: Rect,
    b_pad: i32,
    thick: f32,
    brackets_shown: bool,
    arm_x: f32,
    arm_y: f32,
    east: bool,
    south: bool,
    has_x: bool,
    has_y: bool,
    /// Subpixel phase `[0, 1)` of the snapped corner vertex (`cx_f.fract()`, `cy_f.fract()`).
    cx_frac: f32,
    cy_frac: f32,
    accent: [u8; 4],
    fade: u8,
    pulse: u8,
    handle_opacity: f32,
}

impl SelectionSnapTemplate {
    /// Exact bit-equality look key so [`crate::SelectionLine`] repaints the snap template only
    /// when painted pixels actually change (never during steady slides along a snapped edge).
    pub(crate) fn look_key(&self) -> impl Eq + Copy {
        (
            (self.scale_percent, self.thin, self.v_len, self.h_len),
            (
                self.brackets_shown,
                self.arm_x.to_bits(),
                self.arm_y.to_bits(),
            ),
            (self.east, self.south, self.has_x, self.has_y),
            (self.cx_frac.to_bits(), self.cy_frac.to_bits()),
            (
                self.accent,
                self.fade,
                self.pulse,
                self.handle_opacity.to_bits(),
            ),
        )
    }
}

/// Pieces produced by [`selection_snap_pieces`]: 6 edge pieces (3 vertical `[top, mid, bot]`
/// then 3 horizontal `[left, mid, right]`) placed below the white handles, and 1 accent
/// corner bracket piece placed above the white handles.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SelectionSnapPieces {
    /// Luminous snapped edge 3-slices (vertical 0..3, horizontal 3..6), below white handles.
    pub edges: [LinePiece; 6],
    /// Snapped corner accent bracket arm(s), above white handles.
    pub bracket: LinePiece,
}

/// Computes the [`SelectionSnapTemplate`] for `view` (must have `view.snap.is_some()` and
/// `view.handles`) at `scale_percent`.
pub fn selection_snap_template(
    scale_percent: u32,
    view: &SelectionLineView,
) -> Option<SelectionSnapTemplate> {
    let snap = view.snap?;
    if !view.handles || view.rect.is_empty() {
        return None;
    }
    let guides = snap.guides;
    if (guides.x.is_none() && guides.y.is_none()) || guides.fade == 0 || guides.is_point() {
        return None;
    }
    let px = |dip: f32| dip_to_px(dip, scale_percent) as f32;
    let marks = selection_marks_style(scale_percent, view.thin);
    let outline_w = px(OUTLINE_DIP).max(1.0);
    let outline_w_i = outline_w as i32;
    let edge_pad = ((outline_w + px(8.5)) / 2.0).ceil() as i32 + 2;
    let cap_in = (outline_w / 2.0).ceil() as i32 + 2;
    let max_strip_len = 2 * cap_in + 4;
    let v_w = 2 * edge_pad + outline_w_i;
    let h_h = v_w;
    let (rw, rh) = (view.rect.width() as i32, view.rect.height() as i32);
    let exact_x = rw < max_strip_len;
    let exact_y = rh < max_strip_len;
    let v_len = if exact_y { rh } else { max_strip_len };
    let h_len = if exact_x { rw } else { max_strip_len };

    let thick = px(BRACKET_DIP);
    let grown = px(BRACKET_ARM_DIP) * view.handle_grow.clamp(0.0, 1.0);
    let brackets_shown = grown >= 0.5 && view.handle_opacity > 0.0;
    let arm = (grown - thick / 2.0).max(0.0);
    let max_arm = (px(BRACKET_ARM_DIP) - thick / 2.0).max(0.0);
    let line = selection_outline_line(view.rect, marks.width, view.thin);
    let arm_x = bracket_arm((line.right - line.left).max(0.0), arm, thick);
    let arm_y = bracket_arm((line.bottom - line.top).max(0.0), arm, thick);
    let east = guides.corner.x >= guides.anchor.x;
    let south = guides.corner.y >= guides.anchor.y;
    let cx_f = if east { line.right } else { line.left };
    let cy_f = if south { line.bottom } else { line.top };
    let cx_frac = cx_f - cx_f.floor();
    let cy_frac = cy_f - cy_f.floor();

    let b_pad = (thick / 2.0).ceil() as i32 + 3;
    // Joined arms reach half a stroke past the midpoint at sides up to 2 * (arm + thick).
    let b_side = 2 * b_pad + (max_arm + 1.5 * thick).ceil() as i32 + 2;
    let h_y = max_strip_len + 2;
    let b_y = h_y + h_h + 2;
    let b_cell = Rect {
        left: 0,
        top: b_y,
        right: b_side,
        bottom: b_y + b_side,
    };
    let total_w = v_w.max(max_strip_len).max(b_side).max(1) as u32;
    let total_h = b_cell.bottom.max(1) as u32;

    Some(SelectionSnapTemplate {
        size: Size {
            w: total_w,
            h: total_h,
        },
        scale_percent,
        thin: view.thin,
        outline_w,
        edge_pad,
        cap_in,
        v_w,
        v_len,
        exact_y,
        h_y,
        h_h,
        h_len,
        exact_x,
        b_cell,
        b_pad,
        thick,
        brackets_shown,
        arm_x,
        arm_y,
        east,
        south,
        has_x: guides.x.is_some(),
        has_y: guides.y.is_some(),
        cx_frac,
        cy_frac,
        accent: snap.accent,
        fade: guides.fade,
        pulse: guides.pulse,
        handle_opacity: view.handle_opacity,
    })
}

pub(super) struct SnapInk {
    accent: [u8; 4],
    pub(super) fade: f32,
    pub(super) pulse: f32,
}

impl SnapInk {
    pub(super) fn new(accent: [u8; 4], fade: u8, pulse: u8) -> Self {
        Self {
            accent,
            fade: f32::from(fade) / 255.0,
            pulse: f32::from(pulse) / 255.0,
        }
    }

    pub(super) fn alpha(&self, a: f32) -> u8 {
        ((a * self.fade).clamp(0.0, 1.0) * 255.0).round() as u8
    }

    pub(super) fn accent_at(&self, a: f32) -> [u8; 4] {
        let [b, g, r, _] = self.accent;
        [b, g, r, self.alpha(a)]
    }

    pub(super) fn edge(
        &self,
        p: &mut Painter<'_>,
        a: PointF,
        z: PointF,
        outline_w: f32,
        px: &impl Fn(f32) -> f32,
    ) {
        let pulse = self.pulse;
        // Soft multi-pass outer bloom (no heavy blur allocation, crisp at 240 Hz).
        let bloom_layers = [
            (outline_w + px(5.5 + 3.0 * pulse), 0.10 + 0.10 * pulse),
            (outline_w + px(3.0 + 1.5 * pulse), 0.22 + 0.14 * pulse),
            (outline_w + px(1.2), 0.36 + 0.12 * pulse),
        ];
        for (w, a_val) in bloom_layers {
            p.line(a, z, w, self.accent_at(a_val));
        }
        // Subtle dark contrast backing so the edge stays crisp on pure white windows.
        p.line(
            a,
            z,
            outline_w + px(1.0).max(1.0),
            [0, 0, 0, self.alpha(0.22)],
        );
        // Crisp solid accent core (opaque at rest so dashes underneath never bleed through).
        p.line(a, z, outline_w, self.accent_at(1.0));
        // Brief white specular flare during the 120 ms lock pulse.
        if pulse > 0.02 {
            p.line(
                a,
                z,
                px(1.0).max(1.0),
                [0xff, 0xff, 0xff, self.alpha(0.55 * pulse)],
            );
        }
    }
}

/// Paints the luminous snapped edge 3-slice strips and the active snapped corner's accent
/// bracket arm(s) into the virtual surface laid out by `t`.
pub fn paint_selection_snap(p: &mut Painter<'_>, t: &SelectionSnapTemplate) {
    let px = |dip: f32| dip_to_px(dip, t.scale_percent) as f32;
    let ink = SnapInk::new(t.accent, t.fade, t.pulse);
    let outline_w = t.outline_w;
    for (vertical, show, len, top, width) in [
        (true, t.has_x, t.v_len, 0, t.v_w),
        (false, t.has_y, t.h_len, t.h_y, t.h_h),
    ] {
        if !show || len <= 0 {
            continue;
        }
        let clip = if vertical {
            Rect {
                left: 0,
                top: 0,
                right: width,
                bottom: len,
            }
        } else {
            Rect {
                left: 0,
                top,
                right: len,
                bottom: top + width,
            }
        };
        let middle = len as f32 / 2.0;
        let cross = (top + t.edge_pad) as f32 + outline_w / 2.0;
        let point = |along| {
            if vertical {
                PointF { x: cross, y: along }
            } else {
                PointF { x: along, y: cross }
            }
        };
        let a = point((outline_w / 2.0).min(middle));
        let z = point((len as f32 - outline_w / 2.0).max(middle));
        p.clip(clip.into(), |p| ink.edge(p, a, z, outline_w, &px));
    }

    if t.brackets_shown {
        let ax = if t.east {
            t.b_cell.right - t.b_pad
        } else {
            t.b_cell.left + t.b_pad
        };
        let ay = if t.south {
            t.b_cell.bottom - t.b_pad
        } else {
            t.b_cell.top + t.b_pad
        };
        let vx = ax as f32 + t.cx_frac;
        let vy = ay as f32 + t.cy_frac;
        let sx = if t.east { -1.0 } else { 1.0 };
        let sy = if t.south { -1.0 } else { 1.0 };
        let snap_alpha = t.handle_opacity * ink.fade;
        let color = faded(t.accent, snap_alpha);
        let corner = PointF { x: vx, y: vy };
        p.clip(RectF::from(t.b_cell), |p| {
            if t.has_x {
                p.round_line(
                    PointF {
                        x: vx,
                        y: vy + sy * t.arm_y,
                    },
                    corner,
                    t.thick,
                    color,
                );
            }
            if t.has_y {
                p.round_line(
                    corner,
                    PointF {
                        x: vx + sx * t.arm_x,
                        y: vy,
                    },
                    t.thick,
                    color,
                );
            }
        });
    }
}

/// Computes the 6 snapped edge pieces (below white handles) and 1 accent corner bracket piece
/// (above white handles) for `rect` (window pixels) from template `t`.
pub fn selection_snap_pieces(t: &SelectionSnapTemplate, rect: Rect) -> SelectionSnapPieces {
    let empty = LinePiece::empty();
    if rect.is_empty() {
        return SelectionSnapPieces {
            edges: [empty; 6],
            bracket: empty,
        };
    }
    let outline_w_i = t.outline_w as i32;
    let mut edges = [empty; 6];
    let slices = |len, dest, exact| piece_spans((0, len), dest, 0, exact, t.cap_in, Some(t.cap_in));
    let across = |start, width, edge| {
        Some(PieceSpan {
            start,
            end: start + width,
            scale: 1,
            offset: edge - (start + t.edge_pad),
        })
    };
    if t.has_x {
        let x = if t.east {
            rect.right - outline_w_i
        } else {
            rect.left
        };
        let column = across(0, t.v_w, x);
        let rows = slices(t.v_len, (rect.top, rect.bottom), t.exact_y);
        edges[..3].copy_from_slice(&rows.map(|row| piece(column, row)));
    }
    if t.has_y {
        let y = if t.south {
            rect.bottom - outline_w_i
        } else {
            rect.top
        };
        let row = across(t.h_y, t.h_h, y);
        let columns = slices(t.h_len, (rect.left, rect.right), t.exact_x);
        edges[3..].copy_from_slice(&columns.map(|column| piece(column, row)));
    }

    let bracket = if t.brackets_shown {
        let marks = selection_marks_style(t.scale_percent, t.thin);
        let line = selection_outline_line(rect, marks.width, t.thin);
        let cx_f = if t.east { line.right } else { line.left };
        let cy_f = if t.south { line.bottom } else { line.top };
        let cx_floor = cx_f.floor() as i32;
        let cy_floor = cy_f.floor() as i32;
        let ax = if t.east {
            t.b_cell.right - t.b_pad
        } else {
            t.b_cell.left + t.b_pad
        };
        let ay = if t.south {
            t.b_cell.bottom - t.b_pad
        } else {
            t.b_cell.top + t.b_pad
        };
        LinePiece::translated(t.b_cell, (cx_floor - ax, cy_floor - ay))
    } else {
        empty
    };

    SelectionSnapPieces { edges, bracket }
}
