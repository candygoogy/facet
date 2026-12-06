//! Freeform selection: a shape drawn with the pointer.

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
            points: self.points,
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
    points: Vec<Point>,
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
        for &b in &self.points {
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
        let b = self.bounds;
        let mut mask = Bitmap::new(b.size());
        let row_len = b.width() as usize * 4;
        let mut crossings = Vec::new();
        for (row, y) in (b.top..b.bottom).enumerate() {
            self.fill_crossings(y, &mut crossings);
            if crossings.is_empty() {
                continue;
            }
            crossings.sort_unstable_by(f64::total_cmp);
            let start = row * row_len;
            let Some(pixels) = mask.bgra.get_mut(start..start + row_len) else {
                break;
            };
            // The same test as `contains`: pixel `x` is inside when an odd number of crossings
            // lies strictly right of `x + 0.5`. Walk sorted crossings in spans instead of
            // testing every pixel individually.
            let n = crossings.len();
            let mut i = 0;
            if n % 2 == 1 {
                // Defensive fallback if an odd crossing count ever occurs (impossible for a
                // finite closed polygon with non-vertex scanline `y + 0.5`).
                let hi = first_gt(crossings[0], b.left, b.right);
                if hi > b.left {
                    pixels[..(hi - b.left) as usize * 4].fill(255);
                }
                i = 1;
            }
            while i + 1 < n {
                let lo = first_gt(crossings[i], b.left, b.right);
                let hi = first_gt(crossings[i + 1], b.left, b.right);
                if lo < hi {
                    let from = (lo - b.left) as usize * 4;
                    let to = (hi - b.left) as usize * 4;
                    pixels[from..to].fill(255);
                }
                i += 2;
            }
        }
        mask
    }

    /// Where the edges cross the horizontal line through the centres of row `y`. The line
    /// sits half a pixel below the corners on that row, so it never passes through a corner
    /// and flat edges never count.
    fn fill_crossings(&self, y: i32, out: &mut Vec<f64>) {
        out.clear();
        let Some(&last) = self.points.last() else {
            return;
        };
        let line = f64::from(y) + 0.5;
        let mut a = last;
        for &b in &self.points {
            // `a.y` and `b.y` are integers, so `a.y < y + 0.5` iff `a.y <= y`.
            if (a.y <= y) != (b.y <= y) {
                let (ax, ay) = (f64::from(a.x), f64::from(a.y));
                let (bx, by) = (f64::from(b.x), f64::from(b.y));
                out.push(ax + (line - ay) * (bx - ax) / (by - ay));
            }
            a = b;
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
