//! Property tests for magnetic edge snapping (`snip_geometry::magnetic`).

use std::time::{Duration, Instant};

use proptest::prelude::*;
use snip_geometry::{
    Point, Rect, SAMPLE_LEN_DIP, SLOW_SPEED_DIP_PER_S, SNAP_REACH_DIP, SnapAxes, SnapGate,
    SnapResult, StartSnapResult, dip_to_px, luma_bgra, snap_edges_on, snap_start_point,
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
    /// Snapped coordinates from `snap_edges_on` and `snap_start_point` never exceed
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

        let edges = snap_edges_on(
            SnapAxes::BOTH,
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
    }
}
