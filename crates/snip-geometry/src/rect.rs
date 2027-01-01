//! Points, sizes and rectangles in physical pixels, and DIP scaling.

/// A point in physical pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Point {
    /// Horizontal position.
    pub x: i32,
    /// Vertical position.
    pub y: i32,
}

/// A point with fractional coordinates, for drawing.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct PointF {
    /// Horizontal position.
    pub x: f32,
    /// Vertical position.
    pub y: f32,
}

/// A width and height in physical pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Size {
    /// Width.
    pub w: u32,
    /// Height.
    pub h: u32,
}

/// A rectangle in physical pixels. `right` and `bottom` are exclusive.
///
/// A rectangle with `right <= left` or `bottom <= top` is empty.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Rect {
    /// First column inside.
    pub left: i32,
    /// First row inside.
    pub top: i32,
    /// First column past the right edge.
    pub right: i32,
    /// First row past the bottom edge.
    pub bottom: i32,
}

/// A rectangle with fractional coordinates, for drawing.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct RectF {
    /// Left edge.
    pub left: f32,
    /// Top edge.
    pub top: f32,
    /// Right edge.
    pub right: f32,
    /// Bottom edge.
    pub bottom: f32,
}

impl Rect {
    /// The smallest rectangle that includes both corner pixels, whatever their order.
    pub fn from_points(a: Point, b: Point) -> Rect {
        Rect {
            left: a.x.min(b.x),
            top: a.y.min(b.y),
            right: a.x.max(b.x).saturating_add(1),
            bottom: a.y.max(b.y).saturating_add(1),
        }
    }

    /// The one pixel at `p`.
    pub fn pixel(p: Point) -> Rect {
        Rect {
            left: p.x,
            top: p.y,
            right: p.x + 1,
            bottom: p.y + 1,
        }
    }

    /// The midpoint, rounded left and up: inside any rect that is not empty.
    pub fn centre(self) -> Point {
        Point {
            x: ((i64::from(self.left) + i64::from(self.right)) >> 1) as i32,
            y: ((i64::from(self.top) + i64::from(self.bottom)) >> 1) as i32,
        }
    }

    /// Width in pixels; 0 when empty.
    pub fn width(&self) -> u32 {
        span(self.left, self.right)
    }

    /// Height in pixels; 0 when empty.
    pub fn height(&self) -> u32 {
        span(self.top, self.bottom)
    }

    /// Width and height.
    pub fn size(&self) -> Size {
        Size {
            w: self.width(),
            h: self.height(),
        }
    }

    /// `self` grown by `by` on every side (shrunk for a negative `by`).
    #[inline]
    pub fn grow(&self, by: i32) -> Rect {
        Rect {
            left: self.left - by,
            top: self.top - by,
            right: self.right + by,
            bottom: self.bottom + by,
        }
    }

    /// True when the rectangle holds no pixel.
    pub fn is_empty(&self) -> bool {
        self.right <= self.left || self.bottom <= self.top
    }

    /// True when the pixel `p` is inside.
    pub fn contains(&self, p: Point) -> bool {
        p.x >= self.left && p.x < self.right && p.y >= self.top && p.y < self.bottom
    }

    /// The shared part of both rectangles, or `None` if they share no pixel.
    pub fn intersect(&self, o: &Rect) -> Option<Rect> {
        let r = Rect {
            left: self.left.max(o.left),
            top: self.top.max(o.top),
            right: self.right.min(o.right),
            bottom: self.bottom.min(o.bottom),
        };
        if r.is_empty() { None } else { Some(r) }
    }

    /// The parts outside `hole`, above and below across the full width, then left and
    /// right between them. Without overlap the first part is the whole rectangle.
    pub fn bands_around(self, hole: Option<Rect>) -> [Rect; 4] {
        let Some(h) = hole.and_then(|h| self.intersect(&h)) else {
            let empty = Rect {
                right: self.left,
                bottom: self.top,
                ..self
            };
            return [self, empty, empty, empty];
        };
        [
            Rect {
                bottom: h.top,
                ..self
            },
            Rect {
                top: h.bottom,
                ..self
            },
            Rect {
                top: h.top,
                bottom: h.bottom,
                right: h.left,
                ..self
            },
            Rect {
                top: h.top,
                bottom: h.bottom,
                left: h.right,
                ..self
            },
        ]
    }

    /// The smallest rectangle holding both. An empty rectangle adds nothing.
    pub fn union(&self, o: &Rect) -> Rect {
        if self.is_empty() {
            return *o;
        }
        if o.is_empty() {
            return *self;
        }
        Rect {
            left: self.left.min(o.left),
            top: self.top.min(o.top),
            right: self.right.max(o.right),
            bottom: self.bottom.max(o.bottom),
        }
    }

    /// The same rectangle moved by `dx`, `dy`.
    pub fn translate(&self, dx: i32, dy: i32) -> Rect {
        Rect {
            left: self.left.saturating_add(dx),
            top: self.top.saturating_add(dy),
            right: self.right.saturating_add(dx),
            bottom: self.bottom.saturating_add(dy),
        }
    }

    /// Fits the rectangle inside `bounds`: first moves it, then shrinks whatever is still
    /// too big. With empty `bounds` the result is empty.
    pub fn clamp_to(&self, bounds: &Rect) -> Rect {
        let (left, right) = clamp_axis(
            i64::from(self.left),
            self.width(),
            bounds.left,
            bounds.right,
        );
        let (top, bottom) = clamp_axis(
            i64::from(self.top),
            self.height(),
            bounds.top,
            bounds.bottom,
        );
        Rect {
            left,
            top,
            right,
            bottom,
        }
    }
}

impl RectF {
    /// `self` grown by `by` on every side (shrunk for a negative `by`).
    #[inline]
    pub fn grow(&self, by: f32) -> RectF {
        RectF {
            left: self.left - by,
            top: self.top - by,
            right: self.right + by,
            bottom: self.bottom + by,
        }
    }

    /// Whether the two areas share more than an edge.
    #[inline]
    pub fn overlaps(&self, b: &RectF) -> bool {
        self.left < b.right && b.left < self.right && self.top < b.bottom && b.top < self.bottom
    }

    /// The smallest rectangle holding both. Unlike [`Rect::union`], an empty rectangle
    /// still counts: its edges take part like any other (a flat line's box has no height).
    #[inline]
    pub fn union(&self, o: &RectF) -> RectF {
        RectF {
            left: self.left.min(o.left),
            top: self.top.min(o.top),
            right: self.right.max(o.right),
            bottom: self.bottom.max(o.bottom),
        }
    }
}

impl RectF {
    /// The whole pixels it reaches into: its edges rounded outwards, whichever way round it
    /// was drawn. What hides the picture under a rectangle paints these, and what lies under
    /// them counts as hidden.
    pub fn whole_pixels(&self) -> Rect {
        Rect {
            left: self.left.min(self.right).floor() as i32,
            top: self.top.min(self.bottom).floor() as i32,
            right: self.left.max(self.right).ceil() as i32,
            bottom: self.top.max(self.bottom).ceil() as i32,
        }
    }
}

impl From<Rect> for RectF {
    /// The same edges as `f32` (exact up to 2^24).
    #[inline]
    fn from(r: Rect) -> RectF {
        RectF {
            left: r.left as f32,
            top: r.top as f32,
            right: r.right as f32,
            bottom: r.bottom as f32,
        }
    }
}

impl From<Size> for RectF {
    fn from(size: Size) -> RectF {
        RectF {
            left: 0.0,
            top: 0.0,
            right: size.w as f32,
            bottom: size.h as f32,
        }
    }
}

/// `end - start` if positive, else 0. Never overflows: the widest span is `u32::MAX`.
fn span(start: i32, end: i32) -> u32 {
    if end > start { end.abs_diff(start) } else { 0 }
}

/// One axis of `Rect::clamp_to`: keeps the length if it fits, else takes the bounds' length.
pub(crate) fn clamp_axis(start: i64, len: u32, min: i32, max: i32) -> (i32, i32) {
    let len = i64::from(len).min(i64::from(span(min, max)));
    // The highest start that still fits, but never below `min` (only with empty bounds).
    let latest = (i64::from(max) - len).max(i64::from(min));
    let new_start = start.clamp(i64::from(min), latest);
    (saturate(new_start), saturate(new_start + len))
}

pub(crate) fn saturate(v: i64) -> i32 {
    i32::try_from(v).unwrap_or(if v < 0 { i32::MIN } else { i32::MAX })
}

/// Converts a length in DIPs to physical pixels at `scale_percent` (100 = 96 DPI),
/// rounding half away from zero.
pub fn dip_to_px(dip: f32, scale_percent: u32) -> i32 {
    debug_assert!(scale_percent > 0, "display scale_percent must be positive");
    // f64 keeps 3.0 * 150 / 100 at exactly 4.5, so it rounds to 5. `as` saturates; NaN gives 0.
    (f64::from(dip) * f64::from(scale_percent) / 100.0).round() as i32
}

/// Adds `r` to `parts`, a short list of rectangles to repaint: inside one already, nothing;
/// past `cap` of them, the two whose union adds the least area become their union. A few
/// rectangles cover two places far apart (a shape moved far) with far fewer pixels than
/// their union.
pub fn add_part(parts: &mut Vec<Rect>, r: Rect, cap: usize) {
    if r.is_empty() || parts.iter().any(|p| p.intersect(&r) == Some(r)) {
        return;
    }
    parts.retain(|p| r.intersect(p) != Some(*p));
    parts.push(r);
    let area = |a: &Rect| u128::from(a.width()) * u128::from(a.height());
    while parts.len() > cap.max(1) {
        let mut best = (u128::MAX, 0, 1);
        for i in 0..parts.len() {
            for j in i + 1..parts.len() {
                let joined = area(&parts[i].union(&parts[j]));
                let cost = joined.saturating_sub(area(&parts[i]) + area(&parts[j]));
                if cost < best.0 {
                    best = (cost, i, j);
                }
            }
        }
        let (_, i, j) = best;
        let joined = parts[i].union(&parts[j]);
        parts.swap_remove(j);
        parts[i] = joined;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures::rect;

    #[test]
    fn from_points_normalises() {
        let r = Rect::from_points(Point { x: 10, y: 20 }, Point { x: 4, y: 8 });
        assert_eq!((r.left, r.top, r.right, r.bottom), (4, 8, 11, 21));
        assert_eq!((r.width(), r.height()), (7, 13));
    }

    /// Left of or above the main monitor too, where rounding towards zero could leave it.
    #[test]
    fn the_centre_rounds_alike_on_every_monitor() {
        assert_eq!(rect(-1, -1, 0, 0).centre(), Point { x: -1, y: -1 });
        assert_eq!(
            rect(-401, 1000, 400, 1400).centre(),
            Point { x: -1, y: 1200 }
        );
        assert_eq!(
            rect(-800, 100, -769, 160).centre(),
            Point { x: -785, y: 130 }
        );
        assert_eq!(rect(100, 100, 105, 104).centre(), Point { x: 102, y: 102 });
    }

    #[test]
    fn clamp_moves_then_shrinks() {
        let b = rect(0, 0, 100, 100);
        assert_eq!(rect(90, 90, 120, 120).clamp_to(&b), rect(70, 70, 100, 100));
        assert_eq!(rect(-50, 0, 150, 10).clamp_to(&b), rect(0, 0, 100, 10));
    }

    fn rf(left: f32, top: f32, right: f32, bottom: f32) -> RectF {
        RectF {
            left,
            top,
            right,
            bottom,
        }
    }

    #[test]
    fn rectf_grow_and_shrink() {
        let r = rf(10.0, 20.0, 30.0, 40.0);
        assert_eq!(r.grow(2.5), rf(7.5, 17.5, 32.5, 42.5));
        assert_eq!(r.grow(-5.0), rf(15.0, 25.0, 25.0, 35.0));
    }

    #[test]
    fn rectf_union_counts_an_empty_rect() {
        let a = rf(10.0, 10.0, 20.0, 20.0);
        assert_eq!(a.union(&rf(0.0, 5.0, 15.0, 12.0)), rf(0.0, 5.0, 20.0, 20.0));
        // A flat (empty) box still stretches the union to reach it.
        let flat = rf(30.0, 15.0, 40.0, 15.0);
        assert_eq!(a.union(&flat), rf(10.0, 10.0, 40.0, 20.0));
        assert_eq!(flat.union(&a), a.union(&flat));
    }

    #[test]
    fn dip_scaling() {
        assert_eq!(dip_to_px(10.0, 150), 15);
        assert_eq!(dip_to_px(1.0, 125), 1);
        assert_eq!(dip_to_px(3.0, 150), 5);
    }
}
