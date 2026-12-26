//! What solid lines hide: the ink of pen strokes, straight lines and arrows, as it is painted,
//! over the words and codes read in a picture.

use snip_geometry::{PointF, RectF};

use crate::arrow::arrow_head;
use crate::document::Document;
use crate::hit::{around, bounds};
use crate::object::{INK_CHUNK, Object, Shape, ShapeKind};

/// The ink of a drawing's opaque lines in one part of the picture.
#[derive(Debug)]
pub struct Ink {
    marks: Vec<Mark>,
    /// The area of each [`RUN`] marks, so that a word far from them passes them at once.
    runs: Vec<RectF>,
}

/// Marks in a run.
const RUN: usize = 64;

/// One piece of ink.
#[derive(Debug, Clone, Copy)]
enum Mark {
    /// A line with round ends, `reach` (half its width) to each side.
    Line(PointF, PointF, f32),
    /// An arrow's head, and half the width of its line.
    Head([PointF; 3], f32),
}

impl Mark {
    fn area(&self) -> RectF {
        match *self {
            Mark::Line(a, b, reach) => around([a, b]).grow(reach),
            Mark::Head(corners, _) => around(corners),
        }
    }

    /// Whether any of it is in `r`. A round end beside a corner counts a little early.
    fn reaches(&self, r: &RectF) -> bool {
        let (corners, reach): (&[PointF], f32) = match self {
            Mark::Line(a, b, reach) => (&[*a, *b], *reach),
            Mark::Head(corners, _) => (corners, 0.0),
        };
        let rect = [(r.left, r.top), (r.right, r.top), (r.left, r.bottom)]
            .into_iter()
            .chain([(r.right, r.bottom)])
            .map(|(x, y)| PointF { x, y });
        // It is outside when there is a gap along the normal of one of its sides.
        let next = corners.iter().cycle().skip(1);
        touch(&self.area(), r)
            && corners.iter().zip(next).all(|(p, q)| {
                let (nx, ny) = (p.y - q.y, q.x - p.x);
                let along = |c: PointF| c.x * nx + c.y * ny;
                let wider = |(low, high): (f32, f32), at: f32| (low.min(at), high.max(at));
                let none = (f32::INFINITY, f32::NEG_INFINITY);
                let own = corners.iter().copied().map(along).fold(none, wider);
                let its = rect.clone().map(along).fold(none, wider);
                let gap = reach * nx.hypot(ny);
                (nx, ny) == (0.0, 0.0) || (own.0 - gap < its.1 && its.0 < own.1 + gap)
            })
    }

    /// From where to where it covers the upright line at `x`.
    fn at(&self, x: f32) -> Option<(f32, f32)> {
        match *self {
            Mark::Line(a, b, reach) => {
                let round = |c: PointF| {
                    let up = reach * reach - (x - c.x) * (x - c.x);
                    (up >= 0.0).then(|| (c.y - up.sqrt(), c.y + up.sqrt()))
                };
                let (dx, dy) = (b.x - a.x, b.y - a.y);
                let len = (dx * dx + dy * dy).sqrt();
                let sides = (len > 0.0)
                    .then(|| {
                        let (nx, ny) = (-dy / len * reach, dx / len * reach);
                        let off = |p: PointF, k: f32| PointF {
                            x: p.x + nx * k,
                            y: p.y + ny * k,
                        };
                        across(&[off(a, 1.0), off(b, 1.0), off(b, -1.0), off(a, -1.0)], x)
                    })
                    .flatten();
                [round(a), round(b), sides]
                    .into_iter()
                    .flatten()
                    .reduce(|p, q| (p.0.min(q.0), p.1.max(q.1)))
            }
            Mark::Head(corners, _) => across(&corners, x),
        }
    }
}

/// From where to where the convex shape with these corners covers the upright line at `x`.
fn across(corners: &[PointF], x: f32) -> Option<(f32, f32)> {
    let next = corners.iter().cycle().skip(1);
    corners
        .iter()
        .zip(next)
        .filter(|(p, q)| p.x.min(q.x) <= x && x <= p.x.max(q.x) && p.x != q.x)
        .map(|(p, q)| p.y + (q.y - p.y) * ((x - p.x) / (q.x - p.x)))
        .fold(None, |range: Option<(f32, f32)>, y| {
            Some(range.map_or((y, y), |(low, high)| (low.min(y), high.max(y))))
        })
}

/// Whether `o` is a line in an opaque colour: a pen stroke, a straight line or an arrow.
pub fn solid_line(o: &Object) -> bool {
    match o {
        Object::Stroke(s) => s.color.a == 255 && !s.highlighter,
        Object::Shape(s) => s.outline.a == 255 && !s.carries_angle(),
        _ => false,
    }
}

impl Ink {
    /// The ink of `doc` that reaches into `area`: pen strokes, straight lines and arrows in an
    /// opaque colour. The highlighter hides nothing.
    pub fn over(doc: &Document, area: RectF) -> Ink {
        let mut marks = Vec::new();
        for (_, o) in doc.objects() {
            if !solid_line(o) || !touch(&bounds(o), &area) {
                continue;
            }
            let mut add = |mark: Mark| {
                if touch(&mark.area(), &area) {
                    marks.push(mark);
                }
            };
            match o {
                Object::Stroke(s) => stroke(&s.points, s.width / 2.0, &area, &mut add),
                Object::Shape(s) => shape(s, &mut add),
                _ => {}
            }
        }
        let run = |marks: &[Mark]| marks.iter().map(Mark::area).reduce(|a, b| a.union(&b));
        let runs = marks.chunks(RUN).filter_map(run).collect();
        Ink { marks, runs }
    }

    /// Whether the word in the box `word` counts as covered, its letters `h` tall: a tilted
    /// one's box is taller. A line at least a third as thick as they are tall does it
    /// where it reaches their middle, whatever part of the word it is on: what it leaves
    /// readable depends on the letters. Thinner ones do it together, once they fill more than
    /// half of a letter's middle; one through the word or under it leaves it readable.
    pub fn hides_word(&self, word: RectF, h: f32) -> bool {
        let w = word.right - word.left;
        if !(w > 0.0 && h > 0.0) {
            return false;
        }
        // A stroke over the word before it may end on its first pixels.
        let side = (h / 6.0).min(w / 4.0);
        let middle = RectF {
            left: word.left + side,
            top: word.top + h / 4.0,
            right: word.right - side,
            bottom: word.bottom - h / 4.0,
        };
        let thick = |m: &Mark| {
            let (Mark::Line(_, _, reach) | Mark::Head(_, reach)) = *m;
            reach * 2.0 >= h / 3.0
        };
        if self.any(&middle, |_| true) {
            return self.any(&middle, thick) || self.fills(middle, h);
        }
        false
    }

    /// Whether the ink fills more than half of some part of `middle` as wide as a letter,
    /// three quarters of its height `h`. The middle of level letters is half as tall as they
    /// are.
    fn fills(&self, middle: RectF, h: f32) -> bool {
        const LETTER: usize = 24;
        let w = middle.right - middle.left;
        let columns = ((w / (0.75 * h) * LETTER as f32) as usize).clamp(1, 4096);
        let letter = ((0.75 * h * columns as f32 / w).round() as usize).clamp(1, columns);
        let enough = 0.55 * letter as f32 * h / 2.0;
        let ink = self.inked(middle, columns);
        ink.windows(letter)
            .any(|part| part.iter().sum::<f32>() > enough)
    }

    /// Whether the QR code that fills `code` counts as covered: any solid line on it does it.
    /// What a code stands depends on where it is hit and what is in it, so one that is only
    /// touched may still be read by others.
    pub fn hides_code(&self, code: RectF) -> bool {
        self.any(&code, |_| true)
    }

    /// Whether a mark that `counts` has ink in `area`.
    fn any(&self, area: &RectF, counts: impl Fn(&Mark) -> bool) -> bool {
        self.runs
            .iter()
            .zip(self.marks.chunks(RUN))
            .any(|(run, marks)| {
                touch(run, area) && marks.iter().any(|m| counts(m) && m.reaches(area))
            })
    }

    /// Of `area` cut into `columns`, how much of each one's middle has ink on it.
    fn inked(&self, area: RectF, columns: usize) -> Vec<f32> {
        let step = (area.right - area.left) / columns as f32;
        // Column, and from where to where.
        let mut parts: Vec<(usize, f32, f32)> = Vec::new();
        for (run, marks) in self.runs.iter().zip(self.marks.chunks(RUN)) {
            if !touch(run, &area) {
                continue;
            }
            for mark in marks {
                let m = mark.area();
                if !touch(&m, &area) {
                    continue;
                }
                // A negative number becomes 0.
                let from = ((m.left - area.left) / step) as usize;
                let to = (((m.right - area.left) / step) as usize + 1).min(columns);
                parts.extend((from..to).filter_map(|column| {
                    let (top, bottom) = mark.at(area.left + (column as f32 + 0.5) * step)?;
                    let (top, bottom) = (top.max(area.top), bottom.min(area.bottom));
                    (top < bottom).then_some((column, top, bottom))
                }));
            }
        }
        parts.sort_unstable_by(|a, b| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)));
        let mut inked = vec![0.0; columns];
        let mut last = (usize::MAX, 0.0);
        for (column, top, bottom) in parts {
            let top = if last.0 == column {
                top.max(last.1)
            } else {
                top
            };
            if top < bottom {
                inked[column] += bottom - top;
                last = (column, bottom);
            }
        }
        inked
    }
}

/// Whether the two areas share more than an edge.
fn touch(a: &RectF, b: &RectF) -> bool {
    a.left < b.right && b.left < a.right && a.top < b.bottom && b.top < a.bottom
}

/// The lines of a stroke `2 * reach` wide through `points`, as `snip-render` paints it: chunk
/// by chunk, each a curve from the middle of one segment to the middle of the next with the
/// point between as its control, its first and last half-segments straight.
fn stroke(points: &[PointF], reach: f32, area: &RectF, add: &mut impl FnMut(Mark)) {
    if let [only] = points {
        add(Mark::Line(*only, *only, reach));
    }
    let mut start = 0;
    while start + 1 < points.len() {
        let end = (start + INK_CHUNK).min(points.len() - 1);
        let chunk = &points[start..=end];
        start = end;
        if !touch(&around(chunk.iter().copied()).grow(reach), area) {
            continue;
        }
        let mut at = chunk[0];
        for w in chunk.windows(3) {
            let (from, to) = (middle(w[0], w[1]), middle(w[1], w[2]));
            if (at.x, at.y) != (from.x, from.y) {
                add(Mark::Line(at, from, reach));
            }
            curve(from, w[1], to, |a, b| add(Mark::Line(a, b, reach)));
            at = to;
        }
        add(Mark::Line(at, chunk[chunk.len() - 1], reach));
    }
}

fn middle(a: PointF, b: PointF) -> PointF {
    PointF {
        x: (a.x + b.x) / 2.0,
        y: (a.y + b.y) / 2.0,
    }
}

/// The quadratic Bézier from `a` to `c` with the control `b`, as lines within a tenth of a
/// pixel of it.
fn curve(a: PointF, b: PointF, c: PointF, mut add: impl FnMut(PointF, PointF)) {
    // Its second difference: `n` equal steps are off by a quarter of it over `n` squared.
    let (dx, dy) = (a.x - 2.0 * b.x + c.x, a.y - 2.0 * b.y + c.y);
    let off = (dx * dx + dy * dy).sqrt() / 4.0;
    let steps = (off / 0.1).sqrt().ceil().clamp(1.0, 64.0);
    let mut last = a;
    for i in 1..=steps as usize {
        let t = i as f32 / steps;
        let u = 1.0 - t;
        let next = PointF {
            x: u * u * a.x + 2.0 * u * t * b.x + t * t * c.x,
            y: u * u * a.y + 2.0 * u * t * b.y + t * t * c.y,
        };
        add(last, next);
        last = next;
    }
}

/// A straight line, or an arrow: its line stops at the back of its head, and one shorter than
/// its head is only the head.
fn shape(s: &Shape, add: &mut impl FnMut(Mark)) {
    let reach = s.width / 2.0;
    if s.kind != ShapeKind::Arrow {
        add(Mark::Line(s.a, s.b, reach));
        return;
    }
    // One without a length paints nothing.
    if (s.a.x, s.a.y) == (s.b.x, s.b.y) {
        return;
    }
    let head = arrow_head(s.a, s.b, s.width);
    let back = middle(head[1], head[2]);
    if (back.x - s.a.x) * (s.b.x - s.a.x) + (back.y - s.a.y) * (s.b.y - s.a.y) > 0.0 {
        add(Mark::Line(s.a, back, reach));
    }
    add(Mark::Head(head, reach));
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::object::{Color, Stroke};

    const BLACK: Color = Color {
        r: 0,
        g: 0,
        b: 0,
        a: 255,
    };

    fn p(x: f32, y: f32) -> PointF {
        PointF { x, y }
    }

    fn r(left: f32, top: f32, right: f32, bottom: f32) -> RectF {
        RectF {
            left,
            top,
            right,
            bottom,
        }
    }

    fn pen(points: Vec<PointF>, width: f32) -> Object {
        Object::Stroke(Stroke {
            points: points.into(),
            color: BLACK,
            width,
            highlighter: false,
        })
    }

    fn arrow(a: PointF, b: PointF) -> Object {
        wide_arrow(a, b, 12.0)
    }

    fn wide_arrow(a: PointF, b: PointF, width: f32) -> Object {
        Object::Shape(Shape {
            kind: ShapeKind::Arrow,
            a,
            b,
            outline: BLACK,
            width,
            ..Shape::default()
        })
    }

    fn ink(objects: Vec<Object>, area: RectF) -> Ink {
        let mut doc = Document::new(snip_geometry::Size { w: 2000, h: 400 });
        for o in objects {
            doc.add(o);
        }
        Ink::over(&doc, area)
    }

    fn word_hidden(objects: Vec<Object>, word: RectF) -> bool {
        ink(objects, word).hides_word(word, word.bottom - word.top)
    }

    /// An arrow hides what its head covers, wider than its line, and nothing past its tip.
    #[test]
    fn an_arrow_hides_what_its_head_covers() {
        let across = || vec![arrow(p(20.0, 100.0), p(160.0, 100.0))];
        assert!(word_hidden(across(), r(114.0, 83.0, 124.0, 93.0)));
        assert!(!word_hidden(across(), r(161.0, 96.0, 165.0, 104.0)));
        let down = vec![arrow(p(100.0, 20.0), p(100.0, 160.0))];
        assert!(word_hidden(down, r(97.0, 124.0, 107.0, 134.0)));
        // Shorter than its head: only the head. No length: nothing.
        let short = || vec![arrow(p(100.0, 100.0), p(120.0, 100.0))];
        assert!(!word_hidden(short(), r(122.0, 95.0, 130.0, 105.0)));
        assert!(word_hidden(short(), r(80.0, 95.0, 90.0, 105.0)));
        let none = vec![arrow(p(100.0, 100.0), p(100.0, 100.0))];
        assert!(!word_hidden(none, r(97.0, 97.0, 103.0, 103.0)));
    }

    /// A stroke is painted as a curve that cuts its corners: that is what hides words.
    #[test]
    fn a_bend_hides_what_its_curve_covers() {
        let bend = || {
            let points = vec![p(20.0, 20.0), p(100.0, 100.0), p(180.0, 20.0)];
            vec![pen(points, 12.0)]
        };
        assert!(word_hidden(bend(), r(94.0, 75.0, 106.0, 85.0)));
        assert!(!word_hidden(bend(), r(96.0, 95.0, 104.0, 103.0)));
    }

    /// A line a third as thick as the letters hides a word wherever it crosses their middle;
    /// a thinner one, one under the word and one beside it do not.
    #[test]
    fn a_thick_line_hides_a_word_wherever_it_crosses_it() {
        let word = r(50.0, 90.0, 122.0, 108.0);
        for (width, hides) in [(4.0, false), (5.9, false), (6.0, true), (16.0, true)] {
            let hidden = |points| word_hidden(vec![pen(points, width)], word);
            for part in 0..=40 {
                let x = 52.0 + 1.7 * part as f32;
                assert_eq!(hidden(vec![p(x, 60.0), p(x, 140.0)]), hides, "{x} {width}");
                let slanted = vec![p(x - 10.0, 60.0), p(x + 10.0, 138.0)];
                assert_eq!(hidden(slanted), hides, "{x} {width}");
            }
            let out = width / 2.0;
            for y in [90.0 - out, 108.0 + out, 104.0 + out] {
                assert!(!hidden(vec![p(20.0, y), p(180.0, y)]), "{y} {width}");
            }
            // Nor does the end of one that covers the word beside it.
            assert!(!hidden(vec![p(0.0, 99.0), p(52.0 - out, 99.0)]));
        }
        // Thick enough for these letters along them too.
        for y in [95.0, 99.0, 103.0] {
            assert!(word_hidden(
                vec![pen(vec![p(20.0, y), p(180.0, y)], 6.0)],
                word
            ));
        }
    }

    /// Thin lines hide what they fill together: two over the two digits of a number, or a
    /// scribble, however its passes fall.
    #[test]
    fn thin_lines_hide_a_word_together() {
        let number = r(50.0, 83.0, 120.0, 118.0);
        for x in [60.0, 60.5, 61.0, 65.0, 66.0, 70.0] {
            let pass = |i| {
                let x = x + 9.0 * i as f32;
                pen(vec![p(x, 40.0), p(x, 160.0)], 8.0)
            };
            assert!(word_hidden((0..3).map(pass).collect(), number), "{x}");
            assert!(!word_hidden(vec![pass(0)], number), "{x}");
        }
        let scribble = (0..30).map(|i| p(50.0 + 2.5 * i as f32, [85.0, 116.0][i % 2]));
        assert!(word_hidden(vec![pen(scribble.collect(), 3.0)], number));
    }

    /// A tilted word's box is taller than its letters: the letters count, up to its corners.
    #[test]
    fn a_line_along_a_tilted_word_hides_it() {
        // 250 by 15, turned by 8 and by 30 degrees.
        for degrees in [8.0f32, -8.0, 30.0] {
            let (sin, cos) = degrees.to_radians().sin_cos();
            let at = |along: f32, off: f32| {
                p(
                    200.0 + along * cos - off * sin,
                    200.0 + along * sin + off * cos,
                )
            };
            let (w, h) = (125.0 * cos + 7.5 * sin.abs(), 125.0 * sin.abs() + 7.5 * cos);
            let word = r(200.0 - w, 200.0 - h, 200.0 + w, 200.0 + h);
            for (from, to) in [(-125.0, 0.0), (-124.0, -112.0), (112.0, 124.0)] {
                let line = vec![pen(vec![at(from, 0.0), at(to, 0.0)], 12.0)];
                let line = ink(line, word);
                assert!(line.hides_word(word, 15.0), "{degrees} {from}");
            }
            let thin = ink(vec![pen(vec![at(-125.0, 0.0), at(125.0, 0.0)], 2.0)], word);
            assert!(!thin.hides_word(word, 15.0), "{degrees}");
        }
    }

    /// Any line on a code hides it, whatever the size of the code and of the line; one round
    /// it, under it or beside it does not.
    #[test]
    fn a_line_on_a_code_hides_it() {
        for side in [44.0, 104.0, 208.0, 260.0, 312.0, 936.0] {
            let code = r(40.0, 40.0, 40.0 + side, 40.0 + side);
            let hidden = |o| ink(vec![o], code).hides_code(code);
            let line = |points, width| hidden(pen(points, width));
            let (from, to) = (30.0, 50.0 + side);
            for width in [1.0, 4.0, 12.0] {
                for part in [0.04, 0.06, 0.13, 0.5, 0.51, 0.96] {
                    let at = 40.0 + side * part;
                    assert!(line(vec![p(from, at), p(to, at)], width), "{side} {part}");
                    assert!(line(vec![p(at, from), p(at, to)], width), "{side} {part}");
                }
                assert!(line(vec![p(from, from), p(to, to)], width), "{side}");
                // A dot, and an arrow that ends on it.
                assert!(line(vec![p(40.0 + side / 2.0, 60.0)], width), "{side}");
                assert!(
                    hidden(wide_arrow(p(200.0, 0.0), p(60.0, 60.0), width)),
                    "{side}"
                );
                // A frame round it, a line under it, one past its corner.
                let out = 0.1 + width / 2.0;
                let (from, to) = (40.0 - out, 40.0 + side + out);
                let frame = [(from, from), (to, from), (to, to), (from, to), (from, from)];
                let frame = frame.iter().flat_map(|&(x, y)| [p(x, y); 3]).collect();
                assert!(!line(frame, width), "{side} {width}");
                assert!(!line(vec![p(from, to), p(to, to)], width), "{side}");
                let past = 20.0 - std::f32::consts::SQRT_2 * (width / 2.0 + 2.0);
                assert!(!line(vec![p(past, 60.0), p(60.0, past)], width), "{side}");
            }
        }
    }

    /// A long stroke hides the words it covers wherever its pieces are cut.
    #[test]
    fn a_long_stroke_hides_words_all_along() {
        let points = (0..1000).map(|i| p(i as f32 * 2.0, 100.0)).collect();
        let ink = ink(vec![pen(points, 18.0)], r(0.0, 0.0, 2000.0, 400.0));
        for x in (0..1980).step_by(10) {
            let x = x as f32;
            assert!(ink.hides_word(r(x, 91.0, x + 18.0, 109.0), 18.0), "{x}");
            assert!(!ink.hides_word(r(x, 120.0, x + 18.0, 138.0), 18.0), "{x}");
        }
    }
}
