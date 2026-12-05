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

    /// Closes the shape with a straight line from the last point back to the first.
    /// `None` for fewer than 3 distinct points, or bounds smaller than `MIN_DRAG_PX` in
    /// either direction.
    // TODO(F7 observe): Freeform: what closes the shape (here: releasing the button).
    pub fn close(self) -> Option<ClosedPath> {
        let mut distinct = self.points.clone();
        distinct.sort_unstable_by_key(|p| (p.x, p.y));
        distinct.dedup();
        if distinct.len() < 3 {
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
        let x = f64::from(p.x) + 0.5;
        let right_of_p = self.crossings(p.y).into_iter().filter(|&c| c > x).count();
        right_of_p % 2 == 1
    }

    /// A bitmap the size of `bounds`: opaque white (alpha 255) inside, all zero outside.
    pub fn mask(&self) -> Bitmap {
        let b = self.bounds;
        let mut mask = Bitmap::new(b.size());
        let row_len = b.width() as usize * 4;
        for (row, y) in (b.top..b.bottom).enumerate() {
            let mut crossings = self.crossings(y);
            crossings.sort_unstable_by(f64::total_cmp);
            // The same test as `contains`: inside when an odd number of crossings lies
            // right of the pixel, counted here as all crossings minus those not right of it.
            let mut not_right = 0;
            let start = row * row_len;
            let Some(pixels) = mask.bgra.get_mut(start..start + row_len) else {
                break;
            };
            for (px, x) in pixels
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(b.left..b.right)
            {
                let x = f64::from(x) + 0.5;
                while crossings.get(not_right).is_some_and(|&c| c <= x) {
                    not_right += 1;
                }
                if (crossings.len() - not_right) % 2 == 1 {
                    px.fill(255);
                }
            }
        }
        mask
    }

    /// Where the edges cross the horizontal line through the centres of row `y`. The line
    /// sits half a pixel below the corners on that row, so it never passes through a corner
    /// and flat edges never count.
    fn crossings(&self, y: i32) -> Vec<f64> {
        let line = f64::from(y) + 0.5;
        let next = self.points.iter().cycle().skip(1);
        self.points
            .iter()
            .zip(next)
            .filter_map(|(a, b)| {
                let (ay, by) = (f64::from(a.y), f64::from(b.y));
                if (ay < line) == (by < line) {
                    return None;
                }
                let (ax, bx) = (f64::from(a.x), f64::from(b.x));
                Some(ax + (line - ay) * (bx - ax) / (by - ay))
            })
            .collect()
    }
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
