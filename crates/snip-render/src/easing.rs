//! Easing curves: Windows 11's Fluent motion, [`decelerate`] for what enters or opens,
//! [`accelerate`] for what leaves or closes, [`open`] and [`move_curve`] for settling
//! positional/size morphs and layout motion, and the curves measured on Snipping Tool's
//! overlay, [`snipping_dim`] and [`snipping_reveal`].

/// The cubic Bézier easing curve from (0, 0) to (1, 1) with control points (`x1`, `y1`) and
/// (`x2`, `y2`), as CSS's `cubic-bezier()`: the eased value at time `t`. `x1` and `x2` must
/// lie in 0..=1. `t` is clamped to 0..=1 (NaN counts as 0); 0 and 1 map exactly to 0 and 1.
pub fn cubic_bezier(x1: f32, y1: f32, x2: f32, y2: f32, t: f32) -> f32 {
    if t.is_nan() || t <= 0.0 {
        return 0.0;
    }
    if t >= 1.0 {
        return 1.0;
    }
    let x = Cubic::new(f64::from(x1), f64::from(x2));
    let y = Cubic::new(f64::from(y1), f64::from(y2));
    y.at(x.solve(f64::from(t))) as f32
}

/// Fluent's decelerate curve, `cubic-bezier(0, 0, 0, 1)`: fast at first, then settling
/// gently. For things entering or opening.
pub fn decelerate(t: f32) -> f32 {
    let [x1, y1, x2, y2] = snip_geometry::design::motion::DECELERATE;
    cubic_bezier(x1, y1, x2, y2, t)
}

/// The inverse of [`decelerate`]: the time at which it reaches `v`.
pub fn decelerate_inverse(v: f32) -> f32 {
    // A Bézier easing curve's inverse swaps the coordinates of its control points.
    let [x1, y1, x2, y2] = snip_geometry::design::motion::DECELERATE;
    cubic_bezier(y1, x1, y2, x2, v)
}

/// Fluent's accelerate curve, `cubic-bezier(0.7, 0, 1, 0.5)`: slow at first, then
/// leaving quickly. For things leaving or closing.
pub fn accelerate(t: f32) -> f32 {
    let [x1, y1, x2, y2] = snip_geometry::design::motion::ACCELERATE;
    cubic_bezier(x1, y1, x2, y2, t)
}

/// Gentle start, soft landing (`cubic-bezier(0.2, 0, 0.1, 1)`): for folds and pages.
pub fn open(t: f32) -> f32 {
    let [x1, y1, x2, y2] = snip_geometry::design::motion::OPEN;
    cubic_bezier(x1, y1, x2, y2, t)
}

/// The inverse of [`open`]: the time at which it reaches `v`.
pub fn open_inverse(v: f32) -> f32 {
    let [x1, y1, x2, y2] = snip_geometry::design::motion::OPEN;
    cubic_bezier(y1, x1, y2, x2, v)
}

/// What glides in place (the table's `GLIDE`, Windows 11's point-to-point curve
/// `cubic-bezier(0.55, 0.55, 0, 1)`): a bar changing shape, a segment's thumb.
pub fn glide(t: f32) -> f32 {
    let [x1, y1, x2, y2] = snip_geometry::design::motion::GLIDE;
    cubic_bezier(x1, y1, x2, y2, t)
}

/// The inverse of [`glide`]: the time at which it reaches `v`.
pub fn glide_inverse(v: f32) -> f32 {
    let [x1, y1, x2, y2] = snip_geometry::design::motion::GLIDE;
    cubic_bezier(y1, x1, y2, x2, v)
}

/// Even ease in and out (`cubic-bezier(0.33, 0, 0.67, 1)`): for heights or positions closing
/// or moving with layout.
pub fn move_curve(t: f32) -> f32 {
    let [x1, y1, x2, y2] = snip_geometry::design::motion::MOVE;
    cubic_bezier(x1, y1, x2, y2, t)
}

/// Snipping Tool's dim fading in or out, `cubic-bezier(0.42, 0.53, 0.01, 0.93)`: fitted to
/// its overlay at 240 Hz on 2026-11-22 (90 % of the change by half the time).
pub fn snipping_dim(t: f32) -> f32 {
    cubic_bezier(0.42, 0.53, 0.01, 0.93, t)
}

/// Snipping Tool's mode menu revealed from its top, `cubic-bezier(0, 0.48, 0, 0.86)`: the
/// share of the menu shown, fitted in the same run (90 % at 55 % of the time).
pub fn snipping_reveal(t: f32) -> f32 {
    let [x1, y1, x2, y2] = snip_geometry::design::motion::LIST_REVEAL;
    cubic_bezier(x1, y1, x2, y2, t)
}

/// One piece of a [`CubicCurve`]: from `begin` seconds into the curve, the value
/// `constant + linear·τ + quadratic·τ² + cubic·τ³`, with `τ` the seconds since `begin`, as
/// DirectComposition's `IDCompositionAnimation::AddCubic` takes it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CubicPiece {
    /// Where the piece starts, in seconds from the curve's start.
    pub begin: f64,
    /// The value at `begin`.
    pub constant: f32,
    /// The coefficient of `τ`.
    pub linear: f32,
    /// The coefficient of `τ²`.
    pub quadratic: f32,
    /// The coefficient of `τ³`.
    pub cubic: f32,
}

impl CubicPiece {
    fn at(&self, tau: f64) -> f64 {
        let (d, c, b, a) = (
            f64::from(self.constant),
            f64::from(self.linear),
            f64::from(self.quadratic),
            f64::from(self.cubic),
        );
        ((a * tau + b) * tau + c) * tau + d
    }
}

/// A value changing over `duration` seconds along cubic pieces in time, then held at `end`:
/// what a DirectComposition animation can play by itself (`AddCubic` for each piece, then
/// `End(duration, end)`).
#[derive(Debug, Clone, PartialEq)]
pub struct CubicCurve {
    /// In increasing order of `begin`, the first at 0.
    pub pieces: Vec<CubicPiece>,
    /// How long the curve runs, in seconds.
    pub duration: f64,
    /// The value it ends at and holds.
    pub end: f32,
}

impl CubicCurve {
    /// The value `seconds` into the curve: the first piece's start before it, `end` after it.
    pub fn at(&self, seconds: f64) -> f32 {
        if seconds >= self.duration {
            return self.end;
        }
        let t = seconds.max(0.0);
        match self.pieces.iter().rev().find(|p| p.begin <= t) {
            Some(p) => p.at(t - p.begin) as f32,
            None => self.pieces.first().map_or(self.end, |p| p.constant),
        }
    }

    /// The curve of `factor · value`.
    pub fn scaled(&self, factor: f32) -> CubicCurve {
        CubicCurve {
            pieces: self
                .pieces
                .iter()
                .map(|p| CubicPiece {
                    begin: p.begin,
                    constant: factor * p.constant,
                    linear: factor * p.linear,
                    quadratic: factor * p.quadratic,
                    cubic: factor * p.cubic,
                })
                .collect(),
            duration: self.duration,
            end: factor * self.end,
        }
    }

    /// The curve of `1 - value`: from 1 to 0 where this one goes from 0 to 1.
    pub fn complement(&self) -> CubicCurve {
        CubicCurve {
            pieces: self
                .pieces
                .iter()
                .map(|p| CubicPiece {
                    begin: p.begin,
                    constant: 1.0 - p.constant,
                    linear: -p.linear,
                    quadratic: -p.quadratic,
                    cubic: -p.cubic,
                })
                .collect(),
            duration: self.duration,
            end: 1.0 - self.end,
        }
    }

    /// Maps a unit curve (`0 -> 1`) onto `from -> to`: `from + (to - from) · value`.
    pub fn lerp(&self, from: f32, to: f32) -> CubicCurve {
        let delta = to - from;
        CubicCurve {
            pieces: self
                .pieces
                .iter()
                .map(|p| CubicPiece {
                    begin: p.begin,
                    constant: from + delta * p.constant,
                    linear: delta * p.linear,
                    quadratic: delta * p.quadratic,
                    cubic: delta * p.cubic,
                })
                .collect(),
            duration: self.duration,
            end: if (self.end - 1.0).abs() == 0.0 {
                to
            } else {
                from + delta * self.end
            },
        }
    }
}

/// How many cubic pieces [`snipping_dim_curve`] uses: its largest error is then about
/// 0.0002 (tested), far under one step of an 8-bit pixel.
const DIM_PIECES: usize = 10;

/// [`snipping_dim`] played over `seconds`, as cubic pieces in time for the compositor to
/// animate. A Bézier easing curve is cubic in its own parameter, not in time; each piece is
/// the cubic through the curve's exact values and slopes at both of its ends (Hermite).
pub fn snipping_dim_curve(seconds: f64) -> CubicCurve {
    bezier_curve([0.42, 0.53, 0.01, 0.93], seconds, DIM_PIECES)
}

/// [`open`] (`cubic-bezier(0.2, 0, 0.1, 1)`) played over `seconds`, as cubic pieces in time
/// for the compositor to animate.
pub fn open_curve(seconds: f64) -> CubicCurve {
    let [x1, y1, x2, y2] = snip_geometry::design::motion::OPEN;
    bezier_curve(
        [f64::from(x1), f64::from(y1), f64::from(x2), f64::from(y2)],
        seconds,
        DIM_PIECES,
    )
}

/// [`glide`] played over `seconds`, as cubic pieces in time for the compositor to animate.
pub(crate) fn glide_curve(seconds: f64) -> CubicCurve {
    bezier_curve(
        snip_geometry::design::motion::GLIDE.map(f64::from),
        seconds,
        DIM_PIECES,
    )
}

/// [`accelerate`] (`cubic-bezier(0.7, 0, 1, 0.5)`, things leaving) played over `seconds`,
/// as cubic pieces in time for the compositor to animate.
pub fn accelerate_curve(seconds: f64) -> CubicCurve {
    let [x1, y1, x2, y2] = snip_geometry::design::motion::ACCELERATE;
    bezier_curve(
        [f64::from(x1), f64::from(y1), f64::from(x2), f64::from(y2)],
        seconds,
        DIM_PIECES,
    )
}

/// From 0 to 1 evenly over `seconds`, for the compositor: how an opacity leaves (the rule
/// of `controls/motion.rs`: evenly, so it does not hang near full and then drop).
pub(crate) fn linear_curve(seconds: f64) -> CubicCurve {
    let seconds = seconds.max(1e-3);
    CubicCurve {
        pieces: vec![CubicPiece {
            begin: 0.0,
            constant: 0.0,
            linear: (1.0 / seconds) as f32,
            quadratic: 0.0,
            cubic: 0.0,
        }],
        duration: seconds,
        end: 1.0,
    }
}

/// The easing curve `cubic-bezier(p)` over `seconds` as `pieces` Hermite pieces. The pieces
/// split the Bézier's own parameter evenly, so they are short in time where the curve turns
/// fast. `p`'s x coordinates must lie in 0..=1 and not both be 0 (the slope at the ends must
/// be finite).
fn bezier_curve(p: [f64; 4], seconds: f64, pieces: usize) -> CubicCurve {
    let (x, y) = (Cubic::new(p[0], p[2]), Cubic::new(p[1], p[3]));
    let seconds = seconds.max(1e-6);
    let n = pieces.max(1);
    // At parameter `s`: the time (normalised), the value, and the slope per unit of
    // normalised time.
    let knot = |i: usize| {
        let s = i as f64 / n as f64;
        let dx = x.slope(s);
        let slope = if dx.abs() < 1e-12 {
            0.0
        } else {
            y.slope(s) / dx
        };
        (x.at(s), y.at(s), slope)
    };
    let pieces = (0..n)
        .map(|i| {
            let (t0, v0, m0) = knot(i);
            let (t1, v1, m1) = knot(i + 1);
            let h = t1 - t0;
            let span = h * seconds;
            let (m0, m1) = (m0 * h, m1 * h);
            // In the piece's own parameter u in 0..=1, then in seconds (u = τ / span).
            let c2 = -3.0 * v0 - 2.0 * m0 + 3.0 * v1 - m1;
            let c3 = 2.0 * v0 + m0 - 2.0 * v1 + m1;
            CubicPiece {
                begin: t0 * seconds,
                constant: v0 as f32,
                linear: (m0 / span) as f32,
                quadratic: (c2 / (span * span)) as f32,
                cubic: (c3 / (span * span * span)) as f32,
            }
        })
        .collect();
    CubicCurve {
        pieces,
        duration: seconds,
        end: 1.0,
    }
}

/// One coordinate of the curve, `3(1-s)²s·p1 + 3(1-s)s²·p2 + s³`, as `((a·s + b)·s + c)·s`.
struct Cubic {
    a: f64,
    b: f64,
    c: f64,
}

impl Cubic {
    fn new(p1: f64, p2: f64) -> Cubic {
        let c = 3.0 * p1;
        let b = 3.0 * (p2 - p1) - c;
        Cubic {
            a: 1.0 - c - b,
            b,
            c,
        }
    }

    fn at(&self, s: f64) -> f64 {
        ((self.a * s + self.b) * s + self.c) * s
    }

    fn slope(&self, s: f64) -> f64 {
        (3.0 * self.a * s + 2.0 * self.b) * s + self.c
    }

    /// The parameter `s` in 0..=1 where this coordinate equals `v` (in 0..=1). The
    /// coordinate must rise over 0..=1, as `x` does when its control points lie in 0..=1.
    fn solve(&self, v: f64) -> f64 {
        const EPSILON: f64 = 1e-9;
        // Newton's method converges in a few steps where the slope is not flat.
        let mut s = v;
        for _ in 0..8 {
            let error = self.at(s) - v;
            if error.abs() < EPSILON {
                return s;
            }
            let slope = self.slope(s);
            if slope.abs() < 1e-6 {
                break;
            }
            s -= error / slope;
            if !(0.0..=1.0).contains(&s) {
                break;
            }
        }
        // Where it is flat (both curves here start or end flat), bisection always works.
        let (mut low, mut high) = (0.0, 1.0);
        s = v;
        for _ in 0..64 {
            let x = self.at(s);
            if (x - v).abs() < EPSILON {
                break;
            }
            if x < v {
                low = s;
            } else {
                high = s;
            }
            s = (low + high) / 2.0;
        }
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type Curve = fn(f32) -> f32;

    const CURVES: [(&str, Curve); 8] = [
        ("decelerate", decelerate),
        ("accelerate", accelerate),
        ("decelerate_inverse", decelerate_inverse),
        ("open", open),
        ("open_inverse", open_inverse),
        ("move_curve", move_curve),
        ("snipping_dim", snipping_dim),
        ("snipping_reveal", snipping_reveal),
    ];

    #[test]
    fn endpoints_are_exact() {
        for (name, curve) in CURVES {
            assert_eq!(curve(0.0), 0.0, "{name}");
            assert_eq!(curve(1.0), 1.0, "{name}");
            assert_eq!(curve(-0.5), 0.0, "{name}");
            assert_eq!(curve(1.5), 1.0, "{name}");
            assert_eq!(curve(f32::NAN), 0.0, "{name}");
        }
    }

    #[test]
    fn curves_rise_over_the_whole_range() {
        for (name, curve) in CURVES {
            let mut last = 0.0;
            for i in 0..=1000 {
                let v = curve(i as f32 / 1000.0);
                assert!((0.0..=1.0).contains(&v), "{name}({i}/1000) = {v}");
                assert!(v >= last, "{name} falls at {i}/1000: {last} then {v}");
                last = v;
            }
        }
    }

    #[test]
    fn known_values() {
        // Worked out separately by bisection in double precision.
        #[track_caller]
        fn close(actual: f32, expected: f32) {
            assert!((actual - expected).abs() < 1e-3, "{actual} vs {expected}");
        }
        close(decelerate(0.5), 0.889_882);
        close(decelerate(0.25), 0.690_551);
        close(accelerate(0.5), 0.108_569);
        close(accelerate(0.75), 0.298_392);
        close(snipping_dim(0.25), 0.566_636);
        close(snipping_dim(0.5), 0.896_167);
        close(snipping_reveal(0.25), 0.753_088);
        close(snipping_reveal(0.5), 0.883_941);
        // CSS's `ease`, cubic-bezier(0.25, 0.1, 0.25, 1), is 0.802 at half time.
        let ease = cubic_bezier(0.25, 0.1, 0.25, 1.0, 0.5);
        close(ease, 0.802_403);
    }

    #[test]
    fn measured_curves_reach_90_percent_where_snipping_tool_did() {
        // The dim: 171 of 341 ms; the menu's reveal: 112 of 204 ms.
        let dim = snipping_dim(171.0 / 341.0);
        assert!((dim - 0.9).abs() < 0.01, "{dim}");
        let reveal = snipping_reveal(112.0 / 204.0);
        assert!((reveal - 0.9).abs() < 0.01, "{reveal}");
    }

    #[test]
    fn the_compositor_curve_follows_the_measured_dim() {
        let seconds = 0.341;
        let curve = snipping_dim_curve(seconds);
        assert_eq!(curve.pieces.len(), DIM_PIECES);
        assert_eq!(curve.pieces[0].begin, 0.0);
        assert!(curve.pieces.windows(2).all(|w| w[0].begin < w[1].begin));
        let mut worst = 0.0f32;
        for i in 0..=2000 {
            let t = i as f64 / 2000.0;
            let error = (curve.at(t * seconds) - snipping_dim(t as f32)).abs();
            worst = worst.max(error);
        }
        // A twentieth of one 8-bit step of the 0.6 dim.
        assert!(worst < 5e-4, "{worst}");
        assert_eq!(curve.at(0.0), 0.0);
        assert_eq!(curve.at(seconds), 1.0);
        assert_eq!(curve.at(10.0), 1.0);
        // Each piece starts where the one before ends.
        for w in curve.pieces.windows(2) {
            let joined = w[0].at(w[1].begin - w[0].begin) as f32;
            assert!((joined - w[1].constant).abs() < 1e-5, "{joined} {:?}", w[1]);
        }
    }

    #[test]
    fn the_complement_runs_from_one_to_zero() {
        let curve = snipping_dim_curve(0.35);
        let back = curve.complement();
        assert_eq!(back.at(0.0), 1.0);
        assert_eq!(back.at(0.35), 0.0);
        for i in 0..=100 {
            let t = 0.35 * f64::from(i) / 100.0;
            assert!((back.at(t) - (1.0 - curve.at(t))).abs() < 1e-5);
        }
    }

    #[test]
    fn inverse_curves_recover_the_original_time() {
        for i in 0..=100 {
            let t = i as f32 / 100.0;
            let decel = decelerate_inverse(decelerate(t));
            let opened = open_inverse(open(t));
            assert!((decel - t).abs() < 2e-3, "decelerate: {t} -> {decel}");
            assert!((opened - t).abs() < 2e-3, "open: {t} -> {opened}");
        }
    }

    #[test]
    fn open_and_move_curves_match_their_anchors_and_rise_strictly() {
        assert!(
            (open(0.088) - 0.10).abs() < 0.015,
            "open(0.088) = {}",
            open(0.088)
        );
        assert!(
            (move_curve(0.5) - 0.50).abs() < 1e-3,
            "move_curve(0.5) = {}",
            move_curve(0.5)
        );
        for (name, curve) in [("open", open as Curve), ("move_curve", move_curve as Curve)] {
            let mut prev = curve(0.0);
            for i in 1..=100 {
                let v = curve(i as f32 / 100.0);
                assert!(
                    v > prev,
                    "{name} not strictly rising at {i}/100: {prev} -> {v}"
                );
                prev = v;
            }
        }
    }

    /// What the compositor plays for a glide is [`glide`], frame by frame at 60 and 240 Hz.
    #[test]
    fn the_glide_curve_matches_glide() {
        let seconds = 0.167;
        let curve = glide_curve(seconds);
        for hz in [60.0, 240.0] {
            for n in 0..=(seconds * hz) as u32 {
                let t = f64::from(n) / hz;
                let (v, want) = (curve.at(t), glide((t / seconds) as f32));
                assert!((v - want).abs() < 0.01, "{hz} Hz {n}: {v} against {want}");
            }
        }
        assert_eq!((curve.duration, curve.end), (seconds, 1.0));
    }

    #[test]
    fn open_curve_matches_open_and_lerps_both_ways() {
        let seconds = 0.167;
        let curve = open_curve(seconds);
        assert_eq!(curve.pieces.len(), DIM_PIECES);
        assert_eq!(curve.at(0.0), 0.0);
        assert_eq!(curve.at(seconds), 1.0);
        assert_eq!(curve.at(1.0), 1.0);
        let mut prev = 0.0_f32;
        let mut worst = 0.0_f32;
        for i in 0..=1000 {
            let t = i as f64 / 1000.0;
            let v = curve.at(t * seconds);
            assert!(v >= prev - 1e-6, "falls at {i}/1000: {prev} -> {v}");
            prev = v;
            worst = worst.max((v - open(t as f32)).abs());
        }
        assert!(worst < 5e-4, "worst error {worst}");

        let down = curve.lerp(1.0, 0.0);
        assert_eq!(down.at(0.0), 1.0);
        assert_eq!(down.at(seconds), 0.0);
        let mut prev_down = 1.0_f32;
        for i in 1..=100 {
            let v = down.at(seconds * f64::from(i) / 100.0);
            assert!(
                v <= prev_down + 1e-6,
                "rises at {i}/100: {prev_down} -> {v}"
            );
            prev_down = v;
        }

        let mid = curve.lerp(0.35, 1.0);
        assert!((mid.at(0.0) - 0.35).abs() < 1e-6);
        assert_eq!(mid.at(seconds), 1.0);
        let mut prev_mid = 0.35_f32;
        for i in 1..=100 {
            let v = mid.at(seconds * f64::from(i) / 100.0);
            assert!(v >= prev_mid - 1e-6, "falls at {i}/100: {prev_mid} -> {v}");
            prev_mid = v;
        }
    }
}
