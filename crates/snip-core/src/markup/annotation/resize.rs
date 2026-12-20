//! A side changes wrapping or available space. Shift with a corner scales the lettering.
//! All deltas are relative to the initial frame, even after reflow or rotation.
use super::{PointF, Rect, TextBox, caption_size};
use snip_draw::rotate_about;

#[derive(Debug, Clone, Copy)]
pub(super) enum Edge {
    Width { right: bool },
    Height { bottom: bool },
    Corner { right: bool, bottom: bool },
}

#[derive(Debug, Clone)]
pub(super) struct Resize {
    original: TextBox,
    pub(super) edge: Edge,
    start: PointF,
    content_height: f32,
    max_height: f32,
    max_width: f32,
    scale: f32,
}

impl Resize {
    pub(super) fn new(t: &TextBox, edge: Edge, start: PointF, clip: Rect, scale: f32) -> Self {
        // A vertical drag never changes line breaks. Measure at most once.
        let content_height = if matches!(edge, Edge::Height { .. }) && t.min_height > 0. {
            caption_size(t, clip.width() as f32).1
        } else {
            t.rect.bottom - t.rect.top
        };
        // Keep the dragged grip reachable after an overshoot at the crop edge.
        let max_width = match edge {
            Edge::Width { right } | Edge::Corner { right, .. } => {
                size_limit(t, Edge::Width { right }, clip, scale, 0.)
            }
            Edge::Height { .. } => clip.width() as f32,
        };
        let max_height = match edge {
            Edge::Height { .. } => size_limit(t, edge, clip, scale, 0.),
            _ => clip.height() as f32,
        };
        Self {
            scale,
            max_width,
            max_height,
            original: t.clone(),
            edge,
            start,
            content_height,
        }
    }

    /// Return the unrotated origin and size, keeping the opposite grip fixed.
    pub(super) fn update(
        &self,
        label: &mut TextBox,
        at: PointF,
        clip: Rect,
        proportional: bool,
    ) -> Option<(PointF, f32, f32)> {
        let t = &self.original;
        let r = t.rect;
        let (w, h) = (r.right - r.left, r.bottom - r.top);
        let delta = rotate_about(
            PointF {
                x: at.x - self.start.x,
                y: at.y - self.start.y,
            },
            PointF::default(),
            -t.angle,
        );
        let limit = clip.width() as f32;
        let (sx, sy) = match self.edge {
            Edge::Width { right } => (sign(right), 0.),
            Edge::Height { bottom } => (0., sign(bottom)),
            Edge::Corner { right, bottom } => (sign(right), sign(bottom)),
        };
        let (dx, dy) = (delta.x * sx, delta.y * sy);
        if dx == 0. && dy == 0. {
            if label == t {
                return None;
            }
            label.clone_from(t);
            return Some((
                PointF {
                    x: r.left,
                    y: r.top,
                },
                w,
                h,
            ));
        }
        let (width, height) = match self.edge {
            Edge::Height { .. } => {
                let height = (h + dy).min(self.max_height).max(self.content_height);
                let minimum = if height > self.content_height {
                    height
                } else {
                    0.
                };
                if label.min_height == minimum {
                    return None;
                }
                label.min_height = minimum;
                (w, height)
            }
            Edge::Width { .. } | Edge::Corner { .. } => {
                let corner = matches!(self.edge, Edge::Corner { .. });
                let width = if corner && proportional {
                    let factor = (1. + (dx * w + dy * h) / (w * w + h * h)).clamp(0.05, 16.);
                    label.clone_from(t);
                    label.format(0..t.text.len(), |s| {
                        s.size = (f32::from(s.size) * factor).round().clamp(8., 256.) as u16;
                    });
                    label.min_height = (t.min_height * factor).min(clip.height() as f32);
                    w * factor
                } else {
                    if corner {
                        // Shift may have changed mid-drag. Restore the original
                        // runs before fitting the text into the new rectangle.
                        label.style = t.style;
                        label.changes.clone_from(&t.changes);
                    }
                    w + dx
                };
                label.wrap = Some(
                    width
                        .min(self.max_width)
                        .clamp(label.em().min(limit), limit),
                );
                let (width, natural) = caption_size(label, limit);
                if corner && !proportional {
                    // On a diagonal, widening changes the room left for
                    // height. Use the new width before limiting the second axis.
                    let available = size_limit(t, self.edge, clip, self.scale, width - w);
                    let wanted = (h + dy).min(available).min(self.max_height);
                    label.min_height = if wanted > natural { wanted } else { 0. };
                }
                (width, natural.max(label.min_height))
            }
        };
        let shift = rotate_about(
            PointF {
                x: sx * (width - w) / 2.,
                y: sy * (height - h) / 2.,
            },
            PointF::default(),
            t.angle,
        );
        let centre = t.frame().centre();
        let anchor = PointF {
            x: centre.x + shift.x - width / 2.,
            y: centre.y + shift.y - height / 2.,
        };
        Some((anchor, width, height))
    }
}

// Extend the moving side along its local normal until it meets the first
// picture edge. The frame padding and half the grip stay inside the picture.
fn size_limit(t: &TextBox, edge: Edge, clip: Rect, scale: f32, width_delta: f32) -> f32 {
    let [tl, tr, br, bl] = t.edit_frame(scale).corners();
    let (sin, cos) = t.angle.sin_cos();
    let (a, b, dx, dy, size) = match edge {
        Edge::Width { right } => {
            let (a, b) = if right { (tr, br) } else { (tl, bl) };
            (
                a,
                b,
                cos * sign(right),
                sin * sign(right),
                t.rect.right - t.rect.left,
            )
        }
        Edge::Height { bottom } | Edge::Corner { bottom, .. } => {
            let (mut a, mut b) = if bottom { (bl, br) } else { (tl, tr) };
            if let Edge::Corner { right, .. } = edge {
                let q = if right { &mut b } else { &mut a };
                q.x += cos * width_delta * sign(right);
                q.y += sin * width_delta * sign(right);
            }
            (
                a,
                b,
                -sin * sign(bottom),
                cos * sign(bottom),
                t.rect.bottom - t.rect.top,
            )
        }
    };
    let room = |start: f32, end: f32, low: i32, high: i32, direction: f32| {
        let inset = 5. * scale;
        if direction.abs() < f32::EPSILON {
            f32::INFINITY
        } else if direction > 0. {
            (high as f32 - inset - start.max(end)) / direction
        } else {
            (low as f32 + inset - start.min(end)) / direction
        }
    };
    let x = room(a.x, b.x, clip.left, clip.right, dx);
    let y = room(a.y, b.y, clip.top, clip.bottom, dy);
    size + x.min(y).max(0.)
}

fn sign(positive: bool) -> f32 {
    if positive { 1. } else { -1. }
}
