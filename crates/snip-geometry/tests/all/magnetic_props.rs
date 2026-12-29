//! Property tests for magnetic edge snapping (`snip_geometry::magnetic`).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::time::{Duration, Instant};

use proptest::prelude::*;
use snip_geometry::{
    Point, Rect, SAMPLE_LEN_DIP, SLOW_SPEED_DIP_PER_S, SNAP_REACH_DIP, SnapGate, SnapResult,
    StartSnapResult, dip_to_px, luma_bgra, snap_corner, snap_edges, snap_start_point,
};

#[derive(Debug, Clone)]
struct LumaBox {
    rect: Rect,
    luma: u8,
}

/// Synthetic bitmap with a background luma and a few axis-aligned colored rectangles so the
/// snapping functions frequently encounter genuine strong and subtle contrast edges.
#[derive(Debug, Clone)]
struct LumaScene {
    w: i32,
    h: i32,
    bg: u8,
    boxes: Vec<LumaBox>,
}

impl LumaScene {
    fn sample(&self, x: i32, y: i32) -> Option<u8> {
        if !(0..self.w).contains(&x) || !(0..self.h).contains(&y) {
            return None;
        }
        let p = Point { x, y };
        for b in self.boxes.iter().rev() {
            if b.rect.contains(p) {
                return Some(b.luma);
            }
        }
        Some(self.bg)
    }
}

#[derive(Debug, Clone)]
struct SceneQuery {
    scene: LumaScene,
    anchor: Point,
    moving: Point,
    x_span: (i32, i32),
    y_span: (i32, i32),
    scale_percent: u32,
    windows: Vec<Rect>,
}

fn scene_and_query() -> impl Strategy<Value = SceneQuery> {
    (16i32..=72, 16i32..=72, any::<u8>()).prop_flat_map(|(w, h, bg)| {
        let box_rect = (0..w, 0..h, 1..=w, 1..=h).prop_map(move |(l, t, bw, bh)| Rect {
            left: l,
            top: t,
            right: (l + bw).min(w),
            bottom: (t + bh).min(h),
        });
        let luma_box =
            (box_rect.clone(), any::<u8>()).prop_map(|(rect, luma)| LumaBox { rect, luma });
        let pt = (0..w, 0..h).prop_map(|(x, y)| Point { x, y });
        let x_span = (0..h, 0..h);
        let y_span = (0..w, 0..w);
        let scale = prop_oneof![
            Just(100u32),
            Just(125),
            Just(150),
            Just(175),
            Just(200),
            Just(250),
            Just(300),
        ];
        (
            prop::collection::vec(luma_box, 0..=4),
            pt.clone(),
            pt,
            x_span,
            y_span,
            scale,
            prop::collection::vec(box_rect, 0..=3),
        )
            .prop_map(
                move |(boxes, anchor, moving, x_span, y_span, scale_percent, windows)| SceneQuery {
                    scene: LumaScene { w, h, bg, boxes },
                    anchor,
                    moving,
                    x_span,
                    y_span,
                    scale_percent,
                    windows,
                },
            )
    })
}

#[derive(Debug, Clone)]
enum GateOp {
    BeginDrag {
        x: i32,
        y: i32,
        dt_ms: u64,
    },
    Move {
        dx: i32,
        dy: i32,
        dt_ms: u64,
        scale: u32,
    },
    Nudge {
        dx: i32,
        dy: i32,
        dt_ms: u64,
    },
    EndDrag {
        dt_ms: u64,
    },
}

fn gate_op() -> impl Strategy<Value = GateOp> {
    let scale = prop_oneof![Just(100u32), Just(125), Just(150), Just(200), Just(300)];
    prop_oneof![
        1 => (-500..=500, -500..=500, 0u64..=40).prop_map(|(x, y, dt_ms)| GateOp::BeginDrag { x, y, dt_ms }),
        5 => (-120..=120, -120..=120, 0u64..=40, scale).prop_map(|(dx, dy, dt_ms, scale)| GateOp::Move { dx, dy, dt_ms, scale }),
        2 => (-5..=5, -5..=5, 0u64..=40).prop_map(|(dx, dy, dt_ms)| GateOp::Nudge { dx, dy, dt_ms }),
        1 => (0u64..=40).prop_map(|dt_ms| GateOp::EndDrag { dt_ms }),
    ]
}

proptest! {
    /// Snapped coordinates from `snap_edges`, `snap_corner`, and `snap_start_point` never exceed
    /// the scaled `SNAP_REACH_DIP` distance from the input point and always remain inside the
    /// bitmap bounds when windows are also inside those bounds.
    #[test]
    fn snapped_coords_stay_within_reach_and_bitmap_bounds(
        q in scene_and_query(),
    ) {
        let SceneQuery {
            scene,
            anchor,
            moving,
            x_span,
            y_span,
            scale_percent,
            windows,
        } = q;
        let reach_px = dip_to_px(SNAP_REACH_DIP, scale_percent);
        let sample_len_px = dip_to_px(SAMPLE_LEN_DIP, scale_percent);
        let max_dist = reach_px.max(1).unsigned_abs();
        let sample = |x, y| scene.sample(x, y);

        let edges = snap_edges(
            anchor,
            moving,
            x_span,
            y_span,
            reach_px,
            sample_len_px,
            &windows,
            sample,
        );
        if let Some(sx) = edges.x {
            prop_assert!(sx.abs_diff(moving.x) <= max_dist, "x={sx} too far from {}", moving.x);
            prop_assert!((0..scene.w).contains(&sx), "x={sx} outside 0..{}", scene.w);
        }
        if let Some(sy) = edges.y {
            prop_assert!(sy.abs_diff(moving.y) <= max_dist, "y={sy} too far from {}", moving.y);
            prop_assert!((0..scene.h).contains(&sy), "y={sy} outside 0..{}", scene.h);
        }
        let applied = edges.apply(moving);
        prop_assert_eq!(applied.x, edges.x.unwrap_or(moving.x));
        prop_assert_eq!(applied.y, edges.y.unwrap_or(moving.y));

        // `snap_corner` must agree with `snap_edges` given the full anchor..moving spans.
        let corner = snap_corner(anchor, moving, reach_px, sample_len_px, &windows, sample);
        let full_edges = snap_edges(
            anchor,
            moving,
            (anchor.y.min(moving.y), anchor.y.max(moving.y)),
            (anchor.x.min(moving.x), anchor.x.max(moving.x)),
            reach_px,
            sample_len_px,
            &windows,
            sample,
        );
        prop_assert_eq!(corner, full_edges);

        // `snap_start_point` must also stay within reach, inside bitmap bounds, and emit valid dirs.
        let start = snap_start_point(moving, reach_px, sample_len_px, &windows, sample);
        if let Some(sx) = start.x {
            prop_assert!(sx.abs_diff(moving.x) <= max_dist, "start x={sx} too far from {}", moving.x);
            prop_assert!((0..scene.w).contains(&sx), "start x={sx} outside 0..{}", scene.w);
        }
        if let Some(sy) = start.y {
            prop_assert!(sy.abs_diff(moving.y) <= max_dist, "start y={sy} too far from {}", moving.y);
            prop_assert!((0..scene.h).contains(&sy), "start y={sy} outside 0..{}", scene.h);
        }
        prop_assert!((-1..=1).contains(&start.dir_x));
        prop_assert!((-1..=1).contains(&start.dir_y));
        let start_applied = start.apply(moving);
        prop_assert_eq!(start_applied.x, start.x.unwrap_or(moving.x));
        prop_assert_eq!(start_applied.y, start.y.unwrap_or(moving.y));
    }

    /// A uniform/flat-color bitmap with no window rectangles never produces a spurious snap.
    #[test]
    fn uniform_bitmap_never_spurious_snaps(
        luma in any::<u8>(),
        w in 1i32..=96,
        h in 1i32..=96,
        ax in -20i32..=120,
        ay in -20i32..=120,
        mx in -20i32..=120,
        my in -20i32..=120,
        reach_px in -4i32..=18,
        sample_len_px in -2i32..=40,
    ) {
        let anchor = Point { x: ax, y: ay };
        let moving = Point { x: mx, y: my };
        let sample = |x: i32, y: i32| ((0..w).contains(&x) && (0..h).contains(&y)).then_some(luma);

        prop_assert_eq!(
            snap_corner(anchor, moving, reach_px, sample_len_px, &[], sample),
            SnapResult::default()
        );
        prop_assert_eq!(
            snap_edges(
                anchor,
                moving,
                (ay.min(my), ay.max(my)),
                (ax.min(mx), ax.max(mx)),
                reach_px,
                sample_len_px,
                &[],
                sample,
            ),
            SnapResult::default()
        );
        prop_assert_eq!(
            snap_start_point(moving, reach_px, sample_len_px, &[], sample),
            StartSnapResult::default()
        );
    }

    /// `luma_bgra` is alpha-invariant, preserves grayscale exactly, stays within the convex hull
    /// of its RGB channels, is componentwise monotonic, and handles arbitrary BGRA byte slices and
    /// dimensions without panicking.
    #[test]
    fn luma_bgra_algebraic_and_slice_bounds(
        b1 in any::<u8>(),
        g1 in any::<u8>(),
        r1 in any::<u8>(),
        a1 in any::<u8>(),
        a2 in any::<u8>(),
        db in any::<u8>(),
        dg in any::<u8>(),
        dr in any::<u8>(),
        w in 0usize..=16,
        h in 0usize..=16,
        buf in prop::collection::vec(any::<u8>(), 0..=256),
    ) {
        let y = luma_bgra([b1, g1, r1, a1]);
        // Alpha channel does not affect perceptual luma.
        prop_assert_eq!(y, luma_bgra([b1, g1, r1, a2]));
        // Grayscale pixels map to themselves exactly.
        prop_assert_eq!(luma_bgra([b1, b1, b1, a1]), b1);
        // Weighted average lies inside [min(r,g,b), max(r,g,b)].
        let lo = b1.min(g1).min(r1);
        let hi = b1.max(g1).max(r1);
        prop_assert!(y >= lo && y <= hi);
        // Componentwise monotonicity.
        let y_hi = luma_bgra([
            b1.saturating_add(db),
            g1.saturating_add(dg),
            r1.saturating_add(dr),
            a2,
        ]);
        prop_assert!(y_hi >= y);

        // Sampling arbitrary BGRA slices and dimensions never panics and stays within [0, 255].
        let sample_slice = |x: i32, y: i32| -> Option<u8> {
            let ux = usize::try_from(x).ok()?;
            let uy = usize::try_from(y).ok()?;
            if ux >= w || uy >= h {
                return None;
            }
            let off = uy.checked_mul(w)?.checked_add(ux)?.checked_mul(4)?;
            let px: [u8; 4] = buf.get(off..off + 4)?.try_into().ok()?;
            Some(luma_bgra(px))
        };
        for row in 0..h.min(8) {
            for col in 0..w.min(8) {
                if let Some(val) = sample_slice(col as i32, row as i32) {
                    let _bounded: u8 = val;
                }
            }
        }
        // Also ensure passing a slice-backed sampler to `snap_corner` never panics.
        let _ = snap_corner(Point { x: 0, y: 0 }, Point { x: 4, y: 4 }, 6, 12, &[], sample_slice);
    }

    /// `SnapGate` enforces Ctrl bypass, nudge suppression, release override, and non-negative
    /// finite speed invariants across arbitrary sequences of pointer/nudge events.
    #[test]
    fn snap_gate_invariants_across_event_sequences(ops in prop::collection::vec(gate_op(), 1..=40)) {
        let mut gate = SnapGate::default();
        let mut now = Instant::now();
        let mut pos = Point { x: 0, y: 0 };

        for op in ops {
            match op {
                GateOp::BeginDrag { x, y, dt_ms } => {
                    now += Duration::from_millis(dt_ms);
                    pos = Point { x, y };
                    gate.begin_drag(pos, now);
                }
                GateOp::Move { dx, dy, dt_ms, scale } => {
                    now += Duration::from_millis(dt_ms);
                    pos = Point {
                        x: pos.x.saturating_add(dx),
                        y: pos.y.saturating_add(dy),
                    };
                    gate.record_move(pos, scale, now);
                }
                GateOp::Nudge { dx, dy, dt_ms } => {
                    now += Duration::from_millis(dt_ms);
                    pos = Point {
                        x: pos.x.saturating_add(dx),
                        y: pos.y.saturating_add(dy),
                    };
                    gate.on_nudge(pos);
                    prop_assert!(gate.nudge_suppressed());
                }
                GateOp::EndDrag { dt_ms } => {
                    now += Duration::from_millis(dt_ms);
                    gate.end_drag();
                    prop_assert!(!gate.nudge_suppressed());
                    prop_assert_eq!(gate.speed_dip_per_s(now), None);
                }
            }

            // Ctrl always disables snapping, both during drag and on release.
            prop_assert!(!gate.allows_snap(true, false, now));
            prop_assert!(!gate.allows_snap(true, true, now));

            if let Some(speed) = gate.speed_dip_per_s(now) {
                prop_assert!(speed.is_finite() && speed >= 0.0, "bad speed {speed}");
            }

            if gate.nudge_suppressed() {
                prop_assert!(!gate.allows_snap(false, false, now));
                prop_assert!(!gate.allows_snap(false, true, now));
            } else {
                prop_assert!(gate.allows_snap(false, true, now));
                let expected_drag = gate
                    .speed_dip_per_s(now)
                    .is_none_or(|speed| speed < SLOW_SPEED_DIP_PER_S);
                prop_assert_eq!(gate.allows_snap(false, false, now), expected_drag);
            }
        }
    }

    /// A non-empty window whose border is within `reach_px` of `moving` and overlaps the
    /// orthogonal span always snaps `snap_edges` onto one of its edges within reach.
    #[test]
    fn overlapping_window_edge_within_reach_always_snaps(
        left in -2000i32..=2000,
        top in -2000i32..=2000,
        w in 2i32..=1000,
        h in 2i32..=1000,
        reach in 1i32..=18,
        use_right in any::<bool>(),
        use_bottom in any::<bool>(),
        offset_x in -18i32..=18,
        offset_y in -18i32..=18,
    ) {
        let win = Rect {
            left,
            top,
            right: left + w,
            bottom: top + h,
        };
        let dx = offset_x.clamp(-reach, reach);
        let dy = offset_y.clamp(-reach, reach);
        let target_x = if use_right { win.right - 1 } else { win.left };
        let target_y = if use_bottom { win.bottom - 1 } else { win.top };
        let moving = Point {
            x: target_x + dx,
            y: target_y + dy,
        };
        let anchor = Point {
            x: win.left + w / 2,
            y: win.top + h / 2,
        };

        let res = snap_edges(
            anchor,
            moving,
            (win.top, win.bottom - 1),
            (win.left, win.right - 1),
            reach,
            28,
            &[win],
            |_, _| None,
        );
        let sx = res.x.expect("window X edge within reach must snap");
        let sy = res.y.expect("window Y edge within reach must snap");
        prop_assert!(sx == win.left || sx == win.right - 1);
        prop_assert!(sy == win.top || sy == win.bottom - 1);
        prop_assert!(sx.abs_diff(moving.x) <= reach.unsigned_abs());
        prop_assert!(sy.abs_diff(moving.y) <= reach.unsigned_abs());
    }
}

#[test]
fn snap_start_point_subtle_strip_does_not_wrap_near_i32_max() {
    let p = Point {
        x: 100,
        y: i32::MAX - 5,
    };
    let _ = snap_start_point(p, 6, 28, &[], |x, y| {
        assert!(
            x >= 0 && y > 0,
            "sampled wrapped coordinate ({x}, {y}) for query {p:?}"
        );
        None
    });
}
