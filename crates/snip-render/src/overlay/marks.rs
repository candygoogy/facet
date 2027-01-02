//! Painted marks: outline, frame, snap marks and guides.

use super::*;

/// `r` moved in by `d` on every side, never turned inside out.
pub(super) fn inset(r: RectF, d: f32) -> RectF {
    let (mid_x, mid_y) = ((r.left + r.right) / 2.0, (r.top + r.bottom) / 2.0);
    RectF {
        left: (r.left + d).min(mid_x),
        top: (r.top + d).min(mid_y),
        right: (r.right - d).max(mid_x),
        bottom: (r.bottom - d).max(mid_y),
    }
}

/// The dashed white outline and its faint dark edge, in physical pixels.
pub(super) struct Marks {
    /// Width of the white line.
    pub(super) width: f32,
    /// Width of the dark edge on each side of it.
    pub(super) halo: f32,
    /// Its dashes and gaps, in units of `width`.
    pub(super) dashes: Dashes,
}

impl Marks {
    /// Width of the dark line under the white dashes: `halo` wider on each side.
    fn halo_width(&self) -> f32 {
        self.width + 2.0 * self.halo
    }

    /// The outline centred on `line` as `look` says: solid, dashed, or between.
    pub(super) fn outline(&self, p: &mut Painter<'_>, line: RectF, look: Outline) {
        self.outline_halo(p, line, look.opacity);
        self.outline_white(p, line, look);
    }

    /// The dark edge of [`Marks::outline`], at `opacity`.
    ///
    /// Filled as four bands that do not overlap (what a stroke of the rectangle paints, on
    /// whole pixels): rectangles cost less than a stroke, and bands outside the clip
    /// nothing.
    pub(super) fn outline_halo(&self, p: &mut Painter<'_>, line: RectF, opacity: f32) {
        let half = self.halo_width() / 2.0;
        p.fill_around(line.grow(half), line.grow(-half), faded(HALO, opacity));
    }

    /// The white line of [`Marks::outline`]. Its dashes and gaps always add up to the
    /// selection's, so a gap that grows from nothing opens the line into its dashes; they
    /// step clockwise.
    fn outline_white(&self, p: &mut Painter<'_>, line: RectF, look: Outline) {
        if look.gap <= 0.0 {
            let half = self.width / 2.0;
            p.fill_around(
                line.grow(half),
                line.grow(-half),
                faded(WHITE, look.opacity),
            );
            return;
        }
        let d = self.dashes;
        let period = d.dash + d.gap;
        let gap = d.gap * look.gap.min(1.0);
        let dashes = Dashes {
            dash: period - gap,
            gap,
            offset: d.offset - period * look.step,
        };
        p.stroke_rect_dashed_faded(line, self.width, dashes, WHITE, look.opacity);
    }

    /// The outline through `points`.
    pub(super) fn path(&self, p: &mut Painter<'_>, points: &[PointF], closed: bool) {
        p.polyline(points, self.halo_width(), HALO, closed);
        p.polyline_dashed(points, self.width, self.dashes, WHITE, closed);
    }

    /// A stretch of an open outline ([`drawing_runs`]), `before` pixels of line after its
    /// start: painted as [`Marks::path`] paints it as part of the whole line, the dash
    /// pattern going on from where the line before it left off.
    pub(super) fn path_stretch(&self, p: &mut Painter<'_>, line: &[PointF], before: f64) {
        p.polyline(line, self.halo_width(), HALO, false);
        let period = f64::from(self.dashes.dash + self.dashes.gap);
        let into =
            (f64::from(self.dashes.offset) + before / f64::from(self.width)).rem_euclid(period);
        let dashes = Dashes {
            offset: into as f32,
            ..self.dashes
        };
        p.polyline_dashed(line, self.width, dashes, WHITE, false);
    }

    /// How far the outline of a freeform shape paints from its centre line, in pixels:
    /// the dark edge's round ends and joins, or the white line's mitres (up to 10 half
    /// widths from the corner, past which they are bevelled), with a pixel of room.
    pub(super) fn path_reach(&self) -> f32 {
        (self.halo_width() / 2.0).max(DASHED_MITER_LIMIT * self.width / 2.0) + 1.0
    }
}

/// How an outline looks while it changes ([`SelectionMotion`]).
#[derive(Debug, Clone, Copy)]
pub(super) struct Outline {
    /// Its gaps as a share of the selection's: 0.0 a solid line, 1.0 the dashes.
    pub(super) gap: f32,
    /// How far its dashes have stepped clockwise, as a share of one dash and gap.
    pub(super) step: f32,
    pub(super) opacity: f32,
}

impl Outline {
    /// The selection's dashes, at rest.
    pub(super) const DASHED: Outline = Outline {
        gap: 1.0,
        step: 0.0,
        opacity: 1.0,
    };
}

/// How a selected rectangle's marks look while they come in or go.
#[derive(Debug, Clone, Copy)]
pub(super) struct FrameLook {
    /// The outline; `None`: the handles alone (their outline went on as the line).
    pub(super) outline: Option<Outline>,
    /// How far the corner brackets have grown out of the corners and the side handles
    /// come in, 0.0 to 1.0.
    pub(super) grow: f32,
    /// The handles' opacity.
    pub(super) handles: f32,
}

impl FrameLook {
    /// In full, at rest.
    pub(super) const SETTLED: FrameLook = FrameLook {
        outline: Some(Outline::DASHED),
        grow: 1.0,
        handles: 1.0,
    };

    /// As `m` has it.
    pub(super) fn of(m: &SelectionMotion) -> FrameLook {
        let (grow, handles) = m.handles.unwrap_or((1.0, 1.0));
        FrameLook {
            outline: Some(Outline {
                gap: m.gap.unwrap_or(1.0),
                step: m.step.unwrap_or(0.0),
                opacity: 1.0,
            }),
            grow,
            handles,
        }
    }
}

/// `bgra` at `opacity` of its alpha.
pub(super) fn faded(bgra: [u8; 4], opacity: f32) -> [u8; 4] {
    if opacity >= 1.0 {
        return bgra;
    }
    let [b, g, r, a] = bgra;
    [b, g, r, (f32::from(a) * opacity.max(0.0)).round() as u8]
}

/// The stretches of an open line through the centres of `points` that can paint pixels of
/// `area`, for a frame painted by parts: each a range of `points` with the line's length
/// before its first point. A segment counts when it passes within `reach` of `area`; each
/// stretch takes one segment more at either end, so that its joins near `area` are painted
/// as on the whole line and its own ends (cut where the whole line goes on) paint nothing
/// in `area`. Stretches that would meet are one.
///
/// Every segment is looked at, which costs little next to stroking them all: a shape that
/// comes back across its new end is painted there too.
pub(super) fn drawing_runs(
    points: &[Point],
    area: Rect,
    reach: f32,
) -> Vec<(std::ops::Range<usize>, f64)> {
    let Some(last) = points.len().checked_sub(2) else {
        return Vec::new();
    };
    let near = RectF {
        left: area.left as f32 - reach,
        top: area.top as f32 - reach,
        right: area.right as f32 + reach,
        bottom: area.bottom as f32 + reach,
    };
    // Segments by index (segment j joins points j and j + 1), both ends included.
    let mut stretches: Vec<(usize, usize)> = Vec::new();
    for (j, pair) in points.windows(2).enumerate() {
        let (a, b) = (centre(pair[0]), centre(pair[1]));
        let touches = a.x.max(b.x) >= near.left
            && a.x.min(b.x) <= near.right
            && a.y.max(b.y) >= near.top
            && a.y.min(b.y) <= near.bottom;
        if !touches {
            continue;
        }
        let (from, to) = (j.saturating_sub(1), (j + 1).min(last));
        match stretches.last_mut() {
            Some(s) if from <= s.1 + 1 => s.1 = s.1.max(to),
            _ => stretches.push((from, to)),
        }
    }
    let length = |j: usize| {
        let (a, b) = (points[j], points[j + 1]);
        f64::from(b.x - a.x).hypot(f64::from(b.y - a.y))
    };
    let (mut before, mut at) = (0.0, 0);
    stretches
        .into_iter()
        .map(|(from, to)| {
            while at < from {
                before += length(at);
                at += 1;
            }
            (from..to + 2, before)
        })
        .collect()
}

/// The look of a selected rectangle `r` (its outer edge, target pixels) at `scale`
/// percent: the white dashed outline with its dark edge, the corner brackets and the side
/// handles. The editor's crop rectangle has it. While they come in or go, the brackets and
/// handles are grown by `grow` (0.0 to 1.0) as a selected rectangle's grow out of its
/// corners, and every mark is at `opacity`; both 1.0 at rest.
pub(crate) fn paint_selection_marks(
    p: &mut Painter<'_>,
    r: Rect,
    scale: u32,
    grow: f32,
    opacity: f32,
) {
    let px = |dip: f32| dip_to_px(dip, scale) as f32;
    let marks = selection_marks_style(scale, false);
    let line = selection_outline_line(r, marks.width, false);
    let look = FrameLook {
        outline: Some(Outline {
            opacity,
            ..Outline::DASHED
        }),
        grow,
        handles: opacity,
    };
    paint_frame(p, line, &marks, &px, look, None);
}

/// How far [`paint_selection_marks`] paints from the rectangle's edge, either way.
pub fn selection_marks_reach(scale: u32) -> i32 {
    marks_inner_reach(scale)
}

/// A selected rectangle: the outline centred on `line`, an L-shaped bracket at each corner
/// and a pill-shaped handle at the middle of each side that has room for one, as `look`
/// says while they come in or go. Every dark edge is painted before any white, so the
/// white parts join without a seam. When `snap` is `Some((outer_rect, guides, accent))`, the
/// snapped corner's bracket arm(s) along each landed axis are painted in `accent` faded by
/// `guides.fade`.
pub(super) fn paint_frame(
    p: &mut Painter<'_>,
    line: RectF,
    marks: &Marks,
    px: &impl Fn(f32) -> f32,
    look: FrameLook,
    snap: Option<(Rect, SnapGuides, [u8; 4])>,
) {
    let thick = px(BRACKET_DIP);
    let (w, h) = (line.right - line.left, line.bottom - line.top);
    // The brackets grow out of the corners: none until their arms have some length.
    let grown = px(BRACKET_ARM_DIP) * look.grow;
    let brackets_shown = grown >= 0.5;
    // The round end adds half the thickness to an arm.
    let arm = (grown - thick / 2.0).max(0.0);
    let (arm_x, arm_y) = (bracket_arm(w, arm, thick), bracket_arm(h, arm, thick));
    let brackets = corner_brackets(line, arm_x, arm_y);

    // The side handles come in from half their size.
    let size = 0.5 + 0.5 * look.grow;
    let (long, short) = (px(PILL_LENGTH_DIP) * size, px(PILL_DIP) * size);
    let room = 2.0 * px(BRACKET_ARM_DIP) + px(PILL_LENGTH_DIP) + 2.0 * px(PILL_ROOM_DIP);
    let (mid_x, mid_y) = (
        (line.left + line.right) / 2.0,
        (line.top + line.bottom) / 2.0,
    );
    let along_x = |y: f32| RectF {
        left: mid_x - long / 2.0,
        top: y - short / 2.0,
        right: mid_x + long / 2.0,
        bottom: y + short / 2.0,
    };
    let along_y = |x: f32| RectF {
        left: x - short / 2.0,
        top: mid_y - long / 2.0,
        right: x + short / 2.0,
        bottom: mid_y + long / 2.0,
    };
    let halo = marks.halo;
    let mut pills = [RectF::default(); 4];
    let mut pills_len = 0;
    let mut push_pill = |r: RectF| {
        if p.visible(r.grow(halo)) {
            pills[pills_len] = r;
            pills_len += 1;
        }
    };
    if w >= room {
        push_pill(along_x(line.top));
        push_pill(along_x(line.bottom));
    }
    if h >= room {
        push_pill(along_y(line.left));
        push_pill(along_y(line.right));
    }
    let pills = &pills[..pills_len];

    // Only what shows inside the clip (a thin band along an edge, while the selection is
    // resized) is drawn. Build one combined PathGeometry for all shown brackets and reuse it
    // for both the halo and white passes (1 geometry instead of up to 8 per frame); when
    // brackets meet on a small selection, stroking them in one geometry also prevents their
    // dark edges from double-darkening where they overlap.
    let reach = thick / 2.0 + halo;
    let apart = arm_x == arm && arm_y == arm;
    let mut shown = [&[][..]; 4];
    let mut shown_len = 0;
    if brackets_shown {
        for b in &brackets {
            if !apart || p.visible(crate::painter::points_bounds(b.as_slice()).grow(reach)) {
                shown[shown_len] = b.as_slice();
                shown_len += 1;
            }
        }
    }
    let brackets_geom = p.build_polylines(&shown[..shown_len], false);
    let (dark, white) = (faded(HALO, look.handles), faded(WHITE, look.handles));
    if let Some(o) = look.outline {
        marks.outline_halo(p, line, o.opacity);
    }
    if let Some(g) = &brackets_geom {
        p.stroke_path_round(g, thick + 2.0 * halo, dark);
    }
    for r in pills {
        p.fill_round_rect(r.grow(halo), short / 2.0 + halo, dark);
    }
    if let Some(o) = look.outline {
        marks.outline_white(p, line, o);
    }
    // Paint the luminous snapped edge under the corner brackets and side pills so the handles
    // sit cleanly on top. The feathered hairline tails sit strictly outside the rectangle and
    // are painted independently in `paint_overlay_in` so partial repaints cover them too.
    if let Some((outer_rect, guides, accent)) = snap {
        paint_snap_edges(p, outer_rect, true, guides, accent, px);
    }
    if let Some(g) = &brackets_geom {
        p.stroke_path_round(g, thick, white);
    }
    if let Some((_, guides, accent)) = snap
        && brackets_shown
    {
        let east = guides.corner.x >= guides.anchor.x;
        let south = guides.corner.y >= guides.anchor.y;
        let idx = match (east, south) {
            (false, false) => 0,
            (true, false) => 1,
            (true, true) => 2,
            (false, true) => 3,
        };
        let b = &brackets[idx];
        let snap_alpha = look.handles * (f32::from(guides.fade) / 255.0);
        let color = faded(accent, snap_alpha);
        if guides.x.is_some() {
            p.round_line(b[0], b[1], thick, color);
        }
        if guides.y.is_some() {
            p.round_line(b[1], b[2], thick, color);
        }
    }
    for r in pills {
        p.fill_round_rect(*r, short / 2.0, white);
    }
}

/// Geometry and starting opacity of a feathered 1-DIP hairline tail.
#[derive(Clone, Copy, Default)]
struct SnapTail {
    rect: RectF,
    start: PointF,
    end: PointF,
    alpha: f32,
}

/// Computes the feathered 1-DIP hairline tails extending past both ends of each snapped side of `r`
/// (58 DIP at the active corner, 30 DIP subtle anchor tail at the opposite end).
fn snap_tail_specs(
    r: Rect,
    guides: SnapGuides,
    px: &impl Fn(f32) -> f32,
) -> ([SnapTail; 4], usize) {
    let lw = px(SNAP_TAIL_WIDTH_DIP).max(1.0);
    let active_len = px(SNAP_TAIL_ACTIVE_DIP).max(1.0);
    let anchor_len = px(SNAP_TAIL_ANCHOR_DIP).max(1.0);
    let east = guides.corner.x >= guides.anchor.x;
    let south = guides.corner.y >= guides.anchor.y;
    let ex = if east {
        r.right as f32 - lw
    } else {
        r.left as f32
    };
    let ey = if south {
        r.bottom as f32 - lw
    } else {
        r.top as f32
    };
    let mut out = [SnapTail::default(); 4];
    let mut len = 0;
    let mut push = |tail: SnapTail| {
        out[len] = tail;
        len += 1;
    };
    for (vertical, forward, low, high, edge) in [
        (true, south, r.top, r.bottom, ex),
        (false, east, r.left, r.right, ey),
    ] {
        if (vertical && guides.x.is_none()) || (!vertical && guides.y.is_none()) {
            continue;
        }
        for (positive, length, alpha) in [(forward, active_len, 0.92), (!forward, anchor_len, 0.45)]
        {
            let start = (if positive { high } else { low }) as f32;
            let end = if positive {
                start + length
            } else {
                start - length
            };
            let (lo, hi) = if positive { (start, end) } else { (end, start) };
            let mid = edge + lw / 2.0;
            push(if vertical {
                SnapTail {
                    rect: RectF {
                        left: edge,
                        top: lo,
                        right: edge + lw,
                        bottom: hi,
                    },
                    start: PointF { x: mid, y: start },
                    end: PointF { x: mid, y: end },
                    alpha,
                }
            } else {
                SnapTail {
                    rect: RectF {
                        left: lo,
                        top: edge,
                        right: hi,
                        bottom: edge + lw,
                    },
                    start: PointF { x: start, y: mid },
                    end: PointF { x: end, y: mid },
                    alpha,
                }
            });
        }
    }
    (out, len)
}

/// Paints the feathered 1-DIP hairline tails extending past both ends of each snapped side
/// of `r`.
pub(super) fn paint_snap_tails(
    p: &mut Painter<'_>,
    r: Rect,
    guides: SnapGuides,
    accent: [u8; 4],
    px: &impl Fn(f32) -> f32,
) {
    let ink = SnapInk::new(accent, guides.fade, guides.pulse);
    let (tails, len) = snap_tail_specs(r, guides, px);
    for tail in &tails[..len] {
        let stops = [
            (0.0, ink.accent_at(tail.alpha)),
            (0.35, ink.accent_at(tail.alpha * 0.55)),
            (1.0, ink.accent_at(0.0)),
        ];
        p.fill_rect_gradient(tail.rect, tail.start, tail.end, &stops);
    }
}

/// Paints the luminous snapped edges of `r` with a soft multi-pass outer accent bloom
/// (boosting on the 120 ms lock pulse), subtle dark contrast backing, crisp solid accent
/// core, brief white specular flare on lock, and a pinpoint corner-lock dot when both axes
/// snap during a fresh drag (`!handles`).
pub(super) fn paint_snap_edges(
    p: &mut Painter<'_>,
    r: Rect,
    handles: bool,
    guides: SnapGuides,
    accent: [u8; 4],
    px: &impl Fn(f32) -> f32,
) {
    let ink = SnapInk::new(accent, guides.fade, guides.pulse);
    let pulse = ink.pulse;

    // Solid luminous snapped sides with soft outer accent bloom and subtle contrast backing.
    let outline_w = px(OUTLINE_DIP).max(1.0);
    let line = inset(RectF::from(r), outline_w / 2.0);
    let east = guides.corner.x >= guides.anchor.x;
    let south = guides.corner.y >= guides.anchor.y;
    let cx = if east { line.right } else { line.left };
    let cy = if south { line.bottom } else { line.top };

    if guides.x.is_some() {
        ink.edge(
            p,
            PointF { x: cx, y: line.top },
            PointF {
                x: cx,
                y: line.bottom,
            },
            outline_w,
            px,
        );
    }
    if guides.y.is_some() {
        ink.edge(
            p,
            PointF {
                x: line.left,
                y: cy,
            },
            PointF {
                x: line.right,
                y: cy,
            },
            outline_w,
            px,
        );
    }

    // Pinpoint luminous corner-lock dot when both X and Y lock during a fresh drag.
    if !handles && guides.x.is_some() && guides.y.is_some() {
        let dot_r = px(SNAP_DOT_DIP).max(2.0);
        let halo_r = dot_r + px(2.5 + 2.0 * pulse);
        let center = PointF { x: cx, y: cy };
        p.fill_ellipse(center, halo_r, halo_r, ink.accent_at(0.38 + 0.28 * pulse));
        p.fill_ellipse(center, dot_r, dot_r, [0xff, 0xff, 0xff, ink.alpha(1.0)]);
    }
}

/// Solid arm length of the pre-drag L-corner viewfinder bracket, in DIPs (sized clearly
/// outside Windows' native crosshair so the locked corner is unmistakable).
const SNAP_CORNER_BRACKET_DIP: f32 = 28.0;
/// Feathered extension length past the L-corner bracket (or half-length of a single-axis
/// edge alignment guide), in DIPs.
const SNAP_POINT_ARM_DIP: f32 = 36.0;

/// Paints an unmistakable, silky-smooth pre-drag magnetic target at `guides.pos_qpx` (or
/// `guides.corner`):
/// - When both axes snap (corner lock): a crisp glowing L-corner viewfinder bracket hugging
///   the element's interior quadrant (`guides.dir`), closing smoothly inward as `fade: 0 -> 1`,
///   with feathered alignment extensions, pinpoint corner-lock dot, and a subtle tether line
///   linking the native hardware crosshair (`guides.tether`) to the locked corner.
/// - When one axis snaps (edge lock): a crisp feathered alignment guide along the locked edge
///   with a pinpoint lock dot and optional subtle tether.
pub(super) fn paint_snap_point(
    p: &mut Painter<'_>,
    guides: SnapGuides,
    accent: [u8; 4],
    px: &impl Fn(f32) -> f32,
) {
    let ink = SnapInk::new(accent, guides.fade, guides.pulse);
    let (fade, pulse) = (ink.fade, ink.pulse);

    let (cx, cy) = match guides.pos_qpx {
        Some([qx, qy]) => (qx as f32 * 0.25 + 0.5, qy as f32 * 0.25 + 0.5),
        None => (guides.corner.x as f32 + 0.5, guides.corner.y as f32 + 0.5),
    };

    // Subtle hairline magnetic tether from the live hardware crosshair to the locked point
    // when they are > 2.5 DIP apart, making it visually obvious where clicking will anchor.
    if let Some(raw) = guides.tether {
        let rx = raw.x as f32 + 0.5;
        let ry = raw.y as f32 + 0.5;
        let dx = rx - cx;
        let dy = ry - cy;
        let dist = (dx * dx + dy * dy).sqrt();
        if dist >= px(2.5).max(2.5) {
            let tether_w = px(1.0).max(1.0);
            p.line(
                PointF { x: cx, y: cy },
                PointF { x: rx, y: ry },
                tether_w + px(1.0).max(1.0),
                [0, 0, 0, ink.alpha(0.16)],
            );
            p.line(
                PointF { x: cx, y: cy },
                PointF { x: rx, y: ry },
                tether_w,
                ink.accent_at(0.55),
            );
        }
    }

    let paint_feather = |p: &mut Painter<'_>,
                         (x, y): (f32, f32),
                         (ex, ey): (f32, f32),
                         vertical: bool,
                         lw: f32,
                         peak: f32| {
        let start = PointF { x, y };
        let end = PointF { x: ex, y: ey };
        let band = |w: f32| {
            if vertical {
                RectF {
                    left: start.x - w / 2.0,
                    right: start.x + w / 2.0,
                    top: start.y.min(end.y),
                    bottom: start.y.max(end.y),
                }
            } else {
                RectF {
                    left: start.x.min(end.x),
                    right: start.x.max(end.x),
                    top: start.y - w / 2.0,
                    bottom: start.y + w / 2.0,
                }
            }
        };
        let bloom_w = lw + px(2.4 + 1.4 * pulse);
        let bloom_peak = (0.20 + 0.14 * pulse) * peak;
        let bloom_stops = [
            (0.0, ink.accent_at(bloom_peak)),
            (0.4, ink.accent_at(bloom_peak * 0.35)),
            (1.0, ink.accent_at(0.0)),
        ];
        p.fill_rect_gradient(band(bloom_w), start, end, &bloom_stops);
        let core_stops = [
            (0.0, ink.accent_at(peak)),
            (0.45, ink.accent_at(peak * 0.45)),
            (1.0, ink.accent_at(0.0)),
        ];
        p.fill_rect_gradient(band(lw), start, end, &core_stops);
    };

    let paint_solid_arm = |p: &mut Painter<'_>, a: PointF, z: PointF, w: f32| {
        p.line(
            a,
            z,
            w + px(4.5 + 2.5 * pulse),
            ink.accent_at(0.12 + 0.10 * pulse),
        );
        p.line(
            a,
            z,
            w + px(2.2 + 1.2 * pulse),
            ink.accent_at(0.28 + 0.14 * pulse),
        );
        p.line(a, z, w + px(1.0).max(1.0), [0, 0, 0, ink.alpha(0.32)]);
        p.line(a, z, w, ink.accent_at(1.0));
        if pulse > 0.02 {
            p.line(
                a,
                z,
                px(1.0).max(1.0),
                [0xff, 0xff, 0xff, ink.alpha(0.55 * pulse)],
            );
        }
    };

    let both = guides.x.is_some() && guides.y.is_some();
    if both {
        // Autofocus-style L-corner viewfinder closing smoothly onto the exact corner pixel.
        let [dx, dy] = guides.dir;
        let bracket = px(SNAP_CORNER_BRACKET_DIP).max(12.0) * (0.65 + 0.35 * fade);
        let tail = px(SNAP_POINT_ARM_DIP).max(18.0) * (0.5 + 0.5 * fade);
        let settle = (1.0 - fade) * px(3.5);
        let bx = cx - f32::from(dx) * settle;
        let by = cy - f32::from(dy) * settle;
        let arm_w = px(2.0).max(2.0);
        let tail_w = px(1.25).max(1.25);

        if dx != 0 && dy != 0 {
            let hx = bx + f32::from(dx) * bracket;
            let vy = by + f32::from(dy) * bracket;
            // Feathered alignment extensions along both snapped edges.
            paint_feather(
                p,
                (hx, by),
                (hx + f32::from(dx) * tail, by),
                false,
                tail_w,
                0.78,
            );
            paint_feather(
                p,
                (bx, vy),
                (bx, vy + f32::from(dy) * tail),
                true,
                tail_w,
                0.78,
            );
            // Subtle short back-ticks so the intersection reads crisply from outside the card too.
            paint_feather(
                p,
                (bx, by),
                (bx - f32::from(dx) * (tail * 0.4), by),
                false,
                tail_w,
                0.42,
            );
            paint_feather(
                p,
                (bx, by),
                (bx, by - f32::from(dy) * (tail * 0.4)),
                true,
                tail_w,
                0.42,
            );
            // Crisp solid glowing L-bracket hugging the corner.
            paint_solid_arm(p, PointF { x: bx, y: by }, PointF { x: hx, y: by }, arm_w);
            paint_solid_arm(p, PointF { x: bx, y: by }, PointF { x: bx, y: vy }, arm_w);
        } else {
            // Symmetric intersection (+ divider cross): glowing centered viewfinder ticks.
            let half_arm = bracket * 0.75;
            paint_feather(
                p,
                (cx - half_arm, cy),
                (cx - half_arm - tail * 0.7, cy),
                false,
                tail_w,
                0.72,
            );
            paint_feather(
                p,
                (cx + half_arm, cy),
                (cx + half_arm + tail * 0.7, cy),
                false,
                tail_w,
                0.72,
            );
            paint_feather(
                p,
                (cx, cy - half_arm),
                (cx, cy - half_arm - tail * 0.7),
                true,
                tail_w,
                0.72,
            );
            paint_feather(
                p,
                (cx, cy + half_arm),
                (cx, cy + half_arm + tail * 0.7),
                true,
                tail_w,
                0.72,
            );
            paint_solid_arm(
                p,
                PointF {
                    x: cx - half_arm,
                    y: cy,
                },
                PointF {
                    x: cx + half_arm,
                    y: cy,
                },
                arm_w,
            );
            paint_solid_arm(
                p,
                PointF {
                    x: cx,
                    y: cy - half_arm,
                },
                PointF {
                    x: cx,
                    y: cy + half_arm,
                },
                arm_w,
            );
        }

        // Pinpoint luminous corner-lock dot right on the exact locked corner pixel.
        let dot_r = px(SNAP_DOT_DIP).max(2.25) * (0.6 + 0.4 * fade);
        let halo_r = dot_r + px(2.8 + 2.2 * pulse) * fade;
        let center = PointF { x: cx, y: cy };
        p.fill_ellipse(center, halo_r, halo_r, ink.accent_at(0.36 + 0.28 * pulse));
        p.fill_ellipse(
            center,
            dot_r + px(0.75).max(0.75),
            dot_r + px(0.75).max(0.75),
            [0, 0, 0, ink.alpha(0.35)],
        );
        p.fill_ellipse(center, dot_r, dot_r, [0xff, 0xff, 0xff, ink.alpha(1.0)]);
    } else {
        // Single-axis edge lock: feathered luminous alignment rail + crisp lock pip.
        let arm = px(SNAP_POINT_ARM_DIP).max(18.0) * (0.55 + 0.45 * fade);
        let lw = px(1.5).max(1.5);
        if guides.x.is_some() {
            paint_feather(p, (cx, cy), (cx, cy - arm), true, lw, 0.88);
            paint_feather(p, (cx, cy), (cx, cy + arm), true, lw, 0.88);
        }
        if guides.y.is_some() {
            paint_feather(p, (cx, cy), (cx - arm, cy), false, lw, 0.88);
            paint_feather(p, (cx, cy), (cx + arm, cy), false, lw, 0.88);
        }
        let pip_r = px(SNAP_DOT_DIP * 0.78).max(1.75) * (0.6 + 0.4 * fade);
        let halo_r = pip_r + px(2.0 + 1.5 * pulse) * fade;
        let center = PointF { x: cx, y: cy };
        p.fill_ellipse(center, halo_r, halo_r, ink.accent_at(0.30 + 0.24 * pulse));
        p.fill_ellipse(center, pip_r, pip_r, [0xff, 0xff, 0xff, ink.alpha(1.0)]);
    }
}

/// Area covered by [`paint_snap_point`].
pub(super) fn snap_point_area(guides: SnapGuides, scale: u32) -> Option<Rect> {
    if (guides.x.is_none() && guides.y.is_none()) || guides.fade == 0 {
        return None;
    }
    let (cx, cy) = match guides.pos_qpx {
        Some([qx, qy]) => (qx.div_euclid(4), qy.div_euclid(4)),
        None => (guides.corner.x, guides.corner.y),
    };
    let pad = dip_to_px(
        SNAP_CORNER_BRACKET_DIP + SNAP_POINT_ARM_DIP + SNAP_BLOOM_REACH_DIP + 4.0,
        scale,
    )
    .max(36)
        + 6;
    let mut area = Rect {
        left: cx.saturating_sub(pad),
        top: cy.saturating_sub(pad),
        right: cx.saturating_add(pad),
        bottom: cy.saturating_add(pad),
    };
    if let Some(raw) = guides.tether {
        let tpad = dip_to_px(4.0, scale).max(4);
        area = area.union(&Rect {
            left: raw.x.saturating_sub(tpad),
            top: raw.y.saturating_sub(tpad),
            right: raw.x.saturating_add(tpad),
            bottom: raw.y.saturating_add(tpad),
        });
    }
    Some(area)
}

/// Area covered by the snap guides (snapped side bloom, feathered tails, and snapped
/// corner bracket/dot).
pub(super) fn snap_guides_area(r: Rect, guides: SnapGuides, scale: u32) -> Option<Rect> {
    if (guides.x.is_none() && guides.y.is_none()) || guides.fade == 0 {
        return None;
    }
    let px = |dip: f32| dip_to_px(dip, scale) as f32;
    let bloom_pad = dip_to_px(SNAP_BLOOM_REACH_DIP + OUTLINE_DIP, scale).max(2) + 3;
    let mut area = Rect::default();
    let (tails, len) = snap_tail_specs(r, guides, &px);
    for tail in &tails[..len] {
        area = area.union(&grow_px(tail.rect.whole_pixels(), 2));
    }
    let east = guides.corner.x >= guides.anchor.x;
    let south = guides.corner.y >= guides.anchor.y;
    let cx = if east { r.right } else { r.left };
    let cy = if south { r.bottom } else { r.top };
    if guides.x.is_some() {
        area = area.union(&Rect {
            left: cx.saturating_sub(bloom_pad),
            top: r.top.saturating_sub(bloom_pad),
            right: cx.saturating_add(bloom_pad),
            bottom: r.bottom.saturating_add(bloom_pad),
        });
    }
    if guides.y.is_some() {
        area = area.union(&Rect {
            left: r.left.saturating_sub(bloom_pad),
            top: cy.saturating_sub(bloom_pad),
            right: r.right.saturating_add(bloom_pad),
            bottom: cy.saturating_add(bloom_pad),
        });
    }
    let arm = dip_to_px(BRACKET_ARM_DIP, scale) + marks_reach(scale);
    let corner = Rect {
        left: cx.saturating_sub(arm),
        top: cy.saturating_sub(arm),
        right: cx.saturating_add(arm),
        bottom: cy.saturating_add(arm),
    };
    area = area.union(&corner);
    (!area.is_empty()).then_some(area)
}
