//! Freeform selection: a shape drawn with the pointer.

use std::sync::Arc;

use crate::{Bitmap, MIN_DRAG_PX, Point, Rect};

/// A freeform shape while it is being drawn.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FreeformPath {
    points: Vec<Point>,
}

impl FreeformPath {
    /// An empty path.
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a point. A point equal to the previous one is dropped.
    pub fn push(&mut self, p: Point) {
        if self.points.last() != Some(&p) {
            self.points.push(p);
        }
    }

    /// The points so far, for painting the shape while it is drawn.
    pub(crate) fn points(&self) -> &[Point] {
        &self.points
    }

    /// True when at least three distinct points have been added.
    pub(crate) fn has_three_distinct(&self) -> bool {
        let mut p0: Option<Point> = None;
        let mut p1: Option<Point> = None;
        for &p in &self.points {
            match (p0, p1) {
                (None, _) => p0 = Some(p),
                (Some(a), None) if p != a => p1 = Some(p),
                (Some(a), Some(b)) if p != a && p != b => return true,
                _ => {}
            }
        }
        false
    }

    /// Closes the shape with a straight line from the last point back to the first.
    /// `None` for fewer than 3 distinct points, or bounds smaller than `MIN_DRAG_PX` in
    /// either direction.
    // TODO(F7 observe): Freeform: what closes the shape (here: releasing the button).
    pub fn close(self) -> Option<ClosedPath> {
        if !self.has_three_distinct() {
            return None;
        }
        let bounds = self
            .points
            .iter()
            .map(|&p| Rect::from_points(p, p))
            .fold(Rect::default(), |acc, r| acc.union(&r));
        let min = MIN_DRAG_PX.unsigned_abs();
        if bounds.width() < min || bounds.height() < min {
            return None;
        }
        Some(ClosedPath {
            points: Arc::new(self.points),
            bounds,
        })
    }
}

/// A closed freeform shape: at least 3 distinct points, the last joined back to the first.
///
/// The points are taken as the top-left corners of their pixels, and a pixel is inside when
/// its centre is inside that polygon, by the even-odd rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClosedPath {
    // Immutable after release, shared by the selection, its outcome and capture readback.
    points: Arc<Vec<Point>>,
    bounds: Rect,
}

impl ClosedPath {
    /// The corners of the shape, in drawing order.
    pub fn points(&self) -> &[Point] {
        &self.points
    }

    /// The smallest rectangle holding every point.
    pub fn bounds(&self) -> Rect {
        self.bounds
    }

    /// True when pixel `p` is inside the shape, by the even-odd rule.
    pub fn contains(&self, p: Point) -> bool {
        if !self.bounds.contains(p) {
            return false;
        }
        let Some(&last) = self.points.last() else {
            return false;
        };
        let x = f64::from(p.x) + 0.5;
        let line = f64::from(p.y) + 0.5;
        let mut inside = false;
        let mut a = last;
        for &b in self.points.iter() {
            // `a.y` and `b.y` are integers, so `a.y < p.y + 0.5` iff `a.y <= p.y`.
            if (a.y <= p.y) != (b.y <= p.y) {
                if a.x > p.x && b.x > p.x {
                    inside = !inside;
                } else if a.x > p.x || b.x > p.x {
                    let (ax, ay) = (f64::from(a.x), f64::from(a.y));
                    let (bx, by) = (f64::from(b.x), f64::from(b.y));
                    if ax + (line - ay) * (bx - ax) / (by - ay) > x {
                        inside = !inside;
                    }
                }
            }
            a = b;
        }
        inside
    }

    /// A bitmap the size of `bounds`: opaque white (alpha 255) inside, all zero outside.
    pub fn mask(&self) -> Bitmap {
        let mut mask = Bitmap::new(self.bounds.size());
        let row_len = self.bounds.width() as usize * 4;
        self.for_each_span(|row, from, to| {
            let start = row * row_len;
            if let Some(pixels) = mask.bgra.get_mut(start + from * 4..start + to * 4) {
                pixels.fill(255);
            }
        });
        mask
    }

    /// Clears (to transparent black) every pixel of `bgra` outside the shape, where `bgra`
    /// holds the rows of `bounds`, 4 bytes a pixel, as the bitmap of [`ClosedPath::mask`]
    /// does: what clearing the pixels where that mask has alpha 0 gives, without making the
    /// mask or looking at each pixel. The runs outside the shape are zeroed whole; the
    /// pixels inside are not touched. Of a longer buffer only the pixels of `bounds` are
    /// looked at, of a shorter one those it has.
    pub fn clear_outside(&self, bgra: &mut [u8]) {
        let width = self.bounds.width() as usize;
        let whole = width
            .saturating_mul(self.bounds.height() as usize)
            .saturating_mul(4);
        let len = bgra.len().min(whole) / 4 * 4;
        // Everything before `done` is as it ends: the runs come in the order of the bytes.
        let mut done = 0;
        self.for_each_span(|row, from, to| {
            let start = ((row * width + from) * 4).min(len);
            let end = ((row * width + to) * 4).min(len);
            if let Some(outside) = bgra.get_mut(done..start) {
                outside.fill(0);
            }
            done = done.max(end);
        });
        if let Some(outside) = bgra.get_mut(done..len) {
            outside.fill(0);
        }
    }

    /// Calls `f(row, from, to)` for every run of pixels inside the shape: `row` counts from
    /// the top of `bounds`, and the run is the pixels `from..to` counted from its left edge.
    /// Rows come top to bottom and a row's runs left to right; no run is empty and no two
    /// overlap. They are the pixels [`ClosedPath::contains`] finds inside.
    ///
    /// The edges are sorted by their first row once, and each row looks only at those that
    /// cross it: the cost follows the outline's length, not the rows times the points.
    pub fn for_each_span(&self, mut f: impl FnMut(usize, usize, usize)) {
        let b = self.bounds;
        let Some(&last) = self.points.last() else {
            return;
        };
        // Each edge that is not flat, with the rows whose centre line it crosses
        // (`first..end`): the line of row `y` sits half a pixel below the corners on that
        // row, so it never passes through a corner, and `a.y <= y` differs from `b.y <= y`
        // just for the rows from the upper end's to the one above the lower end's.
        let mut edges: Vec<(i32, i32, Point, Point)> = Vec::with_capacity(self.points.len());
        let mut a = last;
        for &p in self.points.iter() {
            if a.y != p.y {
                edges.push((a.y.min(p.y), a.y.max(p.y), a, p));
            }
            a = p;
        }
        edges.sort_unstable_by_key(|e| e.0);
        let mut next = 0;
        // The edges that cross the row at hand: the row each ends above, and its ends.
        let mut active: Vec<(i32, Point, Point)> = Vec::new();
        let mut crossings: Vec<f64> = Vec::new();
        for (row, y) in (b.top..b.bottom).enumerate() {
            active.retain(|e| e.0 > y);
            while let Some(&(first, end, a, p)) = edges.get(next)
                && first <= y
            {
                next += 1;
                if end > y {
                    active.push((end, a, p));
                }
            }
            if active.is_empty() {
                continue;
            }
            // Where the edges cross the line through the centres of the row's pixels.
            let line = f64::from(y) + 0.5;
            crossings.clear();
            crossings.extend(active.iter().map(|&(_, a, p)| {
                let (ax, ay) = (f64::from(a.x), f64::from(a.y));
                let (bx, by) = (f64::from(p.x), f64::from(p.y));
                ax + (line - ay) * (bx - ax) / (by - ay)
            }));
            crossings.sort_unstable_by(f64::total_cmp);
            // The same test as `contains`: pixel `x` is inside when an odd number of crossings
            // lies strictly right of `x + 0.5`. Walk sorted crossings in spans instead of
            // testing every pixel individually.
            let mut run = |lo: i32, hi: i32| {
                if lo < hi {
                    f(row, (lo - b.left) as usize, (hi - b.left) as usize);
                }
            };
            let n = crossings.len();
            let mut i = 0;
            if n % 2 == 1 {
                // Defensive fallback if an odd crossing count ever occurs (impossible for a
                // finite closed polygon with non-vertex scanline `y + 0.5`).
                run(b.left, first_gt(crossings[0], b.left, b.right));
                i = 1;
            }
            while i + 1 < n {
                let lo = first_gt(crossings[i], b.left, b.right);
                let hi = first_gt(crossings[i + 1], b.left, b.right);
                run(lo, hi);
                i += 2;
            }
        }
    }
}

/// First integer `x` in `left..=right` with `f64::from(x) + 0.5 >= c` (i.e. where crossing `c`
/// is no longer strictly right of `x + 0.5`), clamped to `left..=right`.
#[inline]
fn first_gt(c: f64, left: i32, right: i32) -> i32 {
    let min_x = f64::from(left) + 0.5;
    if c <= min_x {
        return left;
    }
    let max_x = f64::from(right - 1) + 0.5;
    if c > max_x {
        return right;
    }
    let mut x = (c - 0.5).ceil() as i32;
    x = x.clamp(left, right);
    while x > left && f64::from(x - 1) + 0.5 >= c {
        x -= 1;
    }
    while x < right && f64::from(x) + 0.5 < c {
        x += 1;
    }
    x
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(x: i32, y: i32) -> Point {
        Point { x, y }
    }

    fn path(points: &[Point]) -> Option<ClosedPath> {
        let mut f = FreeformPath::new();
        for &pt in points {
            f.push(pt);
        }
        f.close()
    }

    #[test]
    fn closed_path_clones_share_the_outline_after_release() {
        let original = path(&[p(-5, 0), p(10, 0), p(0, 10)]).unwrap();
        let readback = original.clone();
        assert!(std::ptr::eq(original.points(), readback.points()));
        drop(original);
        assert!(readback.contains(p(0, 1)));
    }

    #[test]
    fn triangle_contains_centroid_not_corner_outside() {
        let t = path(&[p(0, 0), p(100, 0), p(0, 100)]).unwrap();
        assert!(t.contains(p(20, 20)));
        assert!(!t.contains(p(90, 90)));
        assert!(!t.contains(p(-5, 20)));
        assert_eq!(
            t.bounds(),
            Rect {
                left: 0,
                top: 0,
                right: 101,
                bottom: 101
            }
        );
    }

    #[test]
    fn two_points_do_not_close() {
        assert!(path(&[p(0, 0), p(100, 100)]).is_none());
        // Repeats do not count as distinct points.
        assert!(path(&[p(0, 0), p(100, 100), p(0, 0), p(100, 100)]).is_none());
    }

    #[test]
    fn thin_shapes_do_not_close() {
        assert!(path(&[p(0, 0), p(100, 0), p(50, 1)]).is_none());
        assert!(path(&[p(0, 0), p(1, 100), p(0, 50)]).is_none());
    }

    #[test]
    fn consecutive_duplicates_are_dropped() {
        let t = path(&[p(0, 0), p(0, 0), p(10, 0), p(10, 0), p(10, 0), p(0, 10)]).unwrap();
        assert_eq!(t.points(), &[p(0, 0), p(10, 0), p(0, 10)]);
    }

    #[test]
    fn a_self_crossing_star_leaves_its_middle_out() {
        // The even-odd rule; `tests/freeform_props.rs` checks the mask against `contains`.
        let star = path(&[p(50, 0), p(79, 90), p(2, 35), p(98, 35), p(21, 90)]).unwrap();
        assert!(!star.contains(p(50, 50)), "even-odd: the centre is outside");
        assert!(star.contains(p(50, 15)), "a point of the star is inside");
    }
}
