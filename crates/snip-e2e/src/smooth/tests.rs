use super::*;

#[test]
fn a_late_stamp_with_every_refresh_filled_is_not_counted() {
    // Two late gaps after the start: frame 5's is stamp jitter alone (frame 4 was moved
    // a slot, no refresh missed), frame 9's left a refresh empty.
    let mut p = Pacing {
        late_after: 2,
        late_after_at: vec![5, 9],
        ..Pacing::default()
    };
    let grid = Grid {
        missed_at: vec![(9, 1)],
        jitter_at: vec![4],
        ..Grid::default()
    };
    assert!(grid.jitter_only(5) && !grid.jitter_only(9));
    assert_eq!(p.excuse_jitter(&grid), 1);
    assert_eq!(
        (p.late_after, p.excused, p.late_after_at.clone()),
        (1, 1, vec![9])
    );
    assert!(!p.passes());
}

#[test]
fn a_merged_present_counts_only_after_a_tick_that_could_show_the_highlight() {
    let f = |start: f64, done: f64, highlight: bool| FacetFrame {
        window: 0,
        start,
        done,
        highlight,
    };
    let r = 4.1667;
    let facet = [
        f(578.99, 579.00, false),
        f(580.30, 580.33, true),
        f(583.20, 583.21, false),
        f(587.31, 587.32, false),
    ];
    let late = [
        f(578.99, 579.00, false),
        f(583.40, 583.45, true),
        f(587.31, 587.32, false),
    ];
    let close = [f(580.30, 582.90, true), f(583.20, 583.21, false)];
    let first = &facet[1..];
    let near_tick = [
        f(3019.23, 3019.25, true),
        f(3019.28, 3019.28, false),
        f(3023.45, 3023.46, false),
        f(3027.57, 3027.57, false),
    ];
    for (label, crossing, span, frames, expected) in [
        (
            "merged",
            580.22,
            (579.85, 588.39, 2),
            &facet[..],
            Some(584.12),
        ),
        ("every present", 580.22, (579.85, 588.39, 1), &facet, None),
        ("late", 580.22, (579.85, 588.39, 2), &late, None),
        ("too close", 580.22, (579.85, 588.39, 2), &close, None),
        ("prior frames", 580.22, (500., 588.39, 2), &facet, None),
        (
            "first",
            580.22,
            (0., 588.39, 2),
            first,
            Some(588.39 - 0.9 * r),
        ),
        ("too many", 580.22, (0., 588.39, 3), first, None),
        (
            "near tick",
            3019.15,
            (0., 3028.85, 2),
            &near_tick,
            Some(3028.85 - 0.9 * r),
        ),
        ("too early", 3019.15, (0., 3026., 2), &near_tick, None),
        (
            "each refresh",
            3019.15,
            (3020.52, 3028.85, 2),
            &near_tick,
            Some(3024.685),
        ),
    ] {
        let at = crossing_shown_by_trace(crossing, span, frames, r);
        match expected {
            Some(want) => assert!(
                at.is_some_and(|t| (t - want).abs() < 0.01),
                "{label}: {at:?}"
            ),
            None => assert_eq!(at, None, "{label}"),
        }
    }
}

/// snip's trace column line, as snip-core's `frame_trace` writes it.
const TRACE_COLUMNS: &str = "window,frame,signal_qpc,guard_next_vblank_qpc,\
    guard_check_qpc,guard_waited,guard_until_qpc,paint_start_qpc,present_done_qpc,\
    commit_done_qpc,present_id,present_count,present_refresh_count,sync_refresh_count,\
    sync_qpc,comp_next_frame_qpc";
/// A 10 MHz clock and a 240 Hz display: ticks a refresh.
const TRACE_FREQ: i64 = 10_000_000;
const TRACE_PERIOD: i64 = 41_667;

/// How a synthetic trace goes ([`trace_text`]).
#[derive(Clone, Copy, Default)]
struct Drag {
    /// Refreshes between two presents: 1 with a move every refresh, 2 for a 125 Hz
    /// mouse on a 240 Hz display (0 counts as 1).
    every: u32,
    /// The frame whose present was shown a refresh later than its spacing allows.
    late: Option<u32>,
    /// The frame whose present is never reported shown.
    never: Option<u32>,
    /// The frame from which on the sampled refresh count is one too high (the count
    /// jumped by two in one refresh).
    jump: Option<u32>,
}

/// One session of drag frames on window 0 over 60 refreshes: frame `j` presented 1 ms
/// after refresh `every * j` (count 5000 + that) and shown at the next. Each frame's
/// sample, taken right after its present, names the last present shown by then.
fn trace_text(d: Drag, kind: impl Fn(u32) -> &'static str) -> String {
    let every = d.every.max(1);
    let shown = |m: u32| 5000 + every * m + 1 + u32::from(d.late == Some(m));
    let mut t = format!("{TRACE_COLUMNS},kind\n# session qpc_freq={TRACE_FREQ}\n");
    for j in 0..60 / every {
        let refresh = i64::from(every * j) * TRACE_PERIOD;
        let at = refresh + 10_000;
        let now = 5000 + every * j;
        let (pc, prc) = (0..j)
            .rev()
            .find(|&m| d.never != Some(m) && shown(m) <= now)
            .map_or((99, 5000), |m| (100 + m, shown(m)));
        let sync = now + u32::from(d.jump.is_some_and(|k| j >= k));
        t.push_str(&format!(
            "0,{j},{at},,,0,,{at},{},,{},{pc},{prc},{sync},{refresh},,{}\n",
            at + 200,
            100 + j,
            kind(j)
        ));
    }
    t
}

fn chains_of(text: &str) -> Vec<Vec<TracedFrame>> {
    frame_trace(text)
        .iter()
        .flat_map(|s| s.chains(|q| q as f64 * 1000.0 / TRACE_FREQ as f64))
        .collect()
}

fn trace_chains(d: Drag) -> Vec<Vec<TracedFrame>> {
    chains_of(&trace_text(d, |_| "select"))
}

/// A refresh of the synthetic traces, in ms.
fn trace_period() -> f64 {
    TRACE_PERIOD as f64 * 1000.0 / TRACE_FREQ as f64
}

#[test]
fn a_late_frame_in_a_stall_of_the_pc_is_not_counted_when_snip_kept_its_pace() {
    let p = trace_period();
    // Presents 1 ms after each refresh; `hole` leaves out the presents in that range.
    let chain = |hole: Option<(u32, u32)>| {
        let frames: Vec<TracedFrame> = (0..60u32)
            .filter(|j| hole.is_none_or(|(s, e)| *j < s || *j > e))
            .map(|j| {
                let at = f64::from(j) * p + 1.0;
                TracedFrame {
                    at,
                    present: Some((100 + j, at)),
                    shown: None,
                }
            })
            .collect();
        vec![frames]
    };
    // Frames 0..=20 at 1 ms past each refresh; frame 11 late by a refresh.
    let times: Vec<f64> = (0..=20u32)
        .map(|j| f64::from(j) * p + 1.5 + if j >= 11 { p } else { 0.0 })
        .collect();
    let moves: Vec<f64> = (0..90).map(f64::from).collect();
    let windows = [(0.0, 90.0)];
    let pacing = |stalls: &[(f64, f64)], chains: &[Vec<TracedFrame>]| {
        let mut pc = late_frames(&times, &[], &windows, &moves, p);
        assert_eq!(pc.late_after_at, vec![11]);
        let n = pc.excuse_input_stall(&times, &windows, &moves, stalls, chains, p);
        (n, pc.passes())
    };
    let stall = [(10.0 * p, 10.0 * p + 3.7)];
    // A stall in the gap, snip presenting every refresh: not counted.
    assert_eq!(pacing(&stall, &chain(None)), (1, true));
    // No stall: counted.
    assert_eq!(pacing(&[], &chain(None)), (0, false));
    // A stall, but snip's own presents left two refreshes out: counted.
    assert_eq!(pacing(&stall, &chain(Some((10, 11)))), (0, false));
    // A stall and no trace near the gap: counted.
    assert_eq!(pacing(&stall, &[]), (0, false));
}

#[test]
fn a_late_frame_in_a_pc_stall_without_a_trace_is_not_counted_up_to_the_stall_s_length() {
    let p = trace_period();
    // Frames every refresh, frame 11 a refresh late (a gap of two).
    let times: Vec<f64> = (0..=20u32)
        .map(|j| f64::from(j) * p + 1.5 + if j >= 11 { p } else { 0.0 })
        .collect();
    let judged = |stalls: &[(f64, f64)]| {
        let mut pc = late_frames(&times, &[], &[(0.0, 200.0)], &[], p);
        assert_eq!(pc.late_after_at, vec![11]);
        let n = pc.excuse_untraced_stall(&times, stalls, p);
        (n, pc.passes(), pc.stalled_untraced_at)
    };
    let gap_start = times[10];
    // A burst of two calls (2.9 and 3.0 ms) across the gap: not counted.
    let burst = [
        (gap_start + 0.4, gap_start + 3.3),
        (gap_start + 4.2, gap_start + 7.2),
    ];
    assert_eq!(judged(&burst), (1, true, vec![11]));
    // No stall: counted.
    assert_eq!(judged(&[]), (0, false, vec![]));
    // A stall long before the gap: counted.
    assert_eq!(judged(&[(1.0, 3.0)]), (0, false, vec![]));
    // A stall far shorter than the gap (0.5 ms plus a refresh < two refreshes): counted.
    let short = [(gap_start + 1.0, gap_start + 1.5)];
    assert_eq!(judged(&short), (0, false, vec![]));
}

#[test]
fn a_quiet_spell_snip_ended_as_the_pointer_left_a_window_is_not_counted() {
    let p = trace_period();
    // The recorder: frames every refresh to 40, then none until the exit's at 56 (a gap
    // of four refreshes), then every refresh again.
    let times: Vec<f64> = (0..=10u32)
        .map(|j| f64::from(j) * p)
        .chain((0..5u32).map(|j| 4.0 * p + 10.0 * p + f64::from(j) * p))
        .collect();
    let (a, b) = (times[10], times[11]);
    let close = b - p + 0.5;
    // snip's hover frames: each a refresh before the frame showing it; none in the quiet.
    let frames = |extra: Option<f64>, close_highlight: bool| {
        let mut at: Vec<f64> = times.iter().map(|t| t - p + 0.5).collect();
        at.extend(extra);
        at.sort_by(f64::total_cmp);
        let chain: Vec<HoverFrame> = at
            .into_iter()
            .map(|at| HoverFrame {
                at,
                highlight: close_highlight && (at - close).abs() < 1e-6,
                idle_at: Some(at),
            })
            .collect();
        vec![chain]
    };
    let judged = |hover: &[Vec<HoverFrame>], crossings: &[f64]| {
        let mut pc = late_frames(&times, &[], &[(0.0, 200.0)], &[], p);
        assert_eq!(pc.late_after_at, vec![11]);
        let n = pc.excuse_nothing_due(&times, crossings, hover, p);
        (n, pc.passes(), pc.idle_at)
    };
    // The pointer left 1.2 ms before snip's highlight change that ended the quiet: not counted.
    assert_eq!(
        judged(&frames(None, true), &[close - 1.2]),
        (1, true, vec![11])
    );
    // Same timing without a highlight change (a mid-flight tick): counted.
    assert_eq!(
        judged(&frames(None, false), &[close - 1.2]),
        (0, false, vec![])
    );
    // An earlier crossing in the quiet went unanswered (out of one window, then into the
    // next): counted, however close the later one is.
    assert_eq!(
        judged(&frames(None, true), &[close - 1.2, a + 1.0]),
        (0, false, vec![])
    );
    // A fade still had a moment to run when the gap began: counted.
    let mut fading = frames(None, true);
    fading[0][10].idle_at = Some(a + 0.5 * p);
    assert_eq!(judged(&fading, &[close - 1.2]), (0, false, vec![]));
    // It left 5 ms before: snip was slow to answer, counted.
    assert_eq!(
        judged(&frames(None, true), &[close - 5.0]),
        (0, false, vec![])
    );
    // snip submitted a frame in the quiet too (a frame was due and not shown): counted.
    let inside = frames(Some(a + 2.0 * p), true);
    assert_eq!(judged(&inside, &[close - 1.2]), (0, false, vec![]));
    // No trace near the gap: counted.
    assert_eq!(judged(&[], &[close - 1.2]), (0, false, vec![]));
}

#[test]
fn mid_flight_stall_retargeting_on_crossing_stays_counted() {
    // The spring is still moving when a 25 ms stall ends at the next crossing.
    // Retargeting cannot excuse that stall without evidence that both CPU and
    // compositor animations had finished before the gap.
    let p = 1000.0 / 240.0;
    let freq: i64 = 10_000_000;
    let qpc = |t_ms: f64| (t_ms * 10_000.0).round() as i64;
    let to_ms = |q: i64| q as f64 * 1000.0 / freq as f64;
    let mut times: Vec<f64> = (0..=10u32).map(|j| f64::from(j) * p).collect();
    let a = times[10]; // 41.67 ms
    let b = a + 25.0; // 66.67 ms
    for j in 0..5u32 {
        times.push(b + f64::from(j) * p);
    }
    let crossing = 64.0;
    let close = 64.5;
    let build_with_idle = |last_idle_ms: Option<f64>, highlight: bool| {
        let mut csv = String::from(
            "window,frame,signal_qpc,guard_next_vblank_qpc,guard_check_qpc,guard_waited,\
             guard_until_qpc,paint_start_qpc,present_done_qpc,commit_done_qpc,present_id,\
             present_count,present_refresh_count,sync_refresh_count,sync_qpc,\
             comp_next_frame_qpc,kind,marks_begun_qpc,marks_painted_qpc,highlight,\
             layers_only,sync_interval,idle_qpc,highlight_left,highlight_right\n\
             # session qpc_freq=10000000\n",
        );
        for (idx, &t) in times.iter().enumerate() {
            let commit_ms = if idx == 10 {
                40.0
            } else if idx == 11 {
                close
            } else {
                t - p + 0.5
            };
            let hl = u8::from(idx == 11 && highlight);
            let idle = if idx == 10 {
                last_idle_ms.map(|m| qpc(m).to_string()).unwrap_or_default()
            } else {
                String::new()
            };
            let (left, right) = if idx < 11 { (1280, 1536) } else { (1536, 1804) };
            csv.push_str(&format!(
                "0,{idx},,,,,,{},{},{},,,,,,,free,,,{hl},1,,{idle},{left},{right}\n",
                qpc(commit_ms - 0.1),
                "",
                qpc(commit_ms),
            ));
        }
        let trace = frame_trace(&csv);
        assert_eq!(trace[0].highlight_edges(), [1280, 1536, 1804]);
        trace
            .iter()
            .flat_map(|s| s.hover_frames(to_ms))
            .collect::<Vec<_>>()
    };
    for (idle, highlight, excused) in [
        (None, true, 0),
        (Some(80.0), true, 0),
        (Some(40.0), true, 1),
        (Some(a - 0.1), true, 1),
        (Some(40.0), false, 0),
    ] {
        let mut pc = late_frames(&times, &[], &[(0.0, 200.0)], &[], p);
        assert_eq!(
            pc.late_after_at,
            vec![11],
            "idle {idle:?} highlight={highlight}"
        );
        assert_eq!(
            pc.excuse_nothing_due(&times, &[crossing], &build_with_idle(idle, highlight), p),
            excused,
            "idle {idle:?} highlight={highlight}"
        );
        assert_eq!(
            pc.passes(),
            excused == 1,
            "idle {idle:?} highlight={highlight}"
        );
    }
}

#[test]
fn a_late_frame_snip_showed_on_time_is_the_recorders_alone() {
    let p = trace_period();
    // A move every refresh, a late gap of three refreshes from just after refresh 10.
    let gap = (10.0 * p + 0.5, 13.0 * p + 0.5);
    let on_time = trace_chains(Drag::default());
    assert_eq!(on_time.len(), 1);
    assert!(snip_on_time(&on_time, gap, p, 1));
    // Frames 4→5 close that gap; frames 8→9 one long after the trace (not a drag).
    let mut times: Vec<f64> = (0..10).map(f64::from).collect();
    (times[4], times[5], times[8], times[9]) = (gap.0, gap.1, 300.0, 320.0);
    let windows = [(0.0, 1e9)];
    let mut pacing = Pacing {
        late_after: 3,
        late_after_at: vec![5, 5, 9],
        ..Pacing::default()
    };
    assert_eq!(
        pacing.excuse_confirmed_on_time(&times, &windows, &[], &on_time, p),
        2
    );
    assert_eq!(
        (pacing.late_after, pacing.on_time, pacing.on_time_at.clone()),
        (1, 2, vec![5])
    );
    assert_eq!(pacing.late_after_at, vec![9]);
    // A 125 Hz mouse: a move every 8 ms, snip presents every other refresh. A gap of
    // four refreshes is late (over 2.5) but snip showed each present as its spacing
    // allows: the recorder's alone, judged at the input's pace.
    let office = trace_chains(Drag {
        every: 2,
        ..Drag::default()
    });
    let gap = (11.0 * p + 0.5, 15.0 * p + 0.5);
    (times[4], times[5]) = gap;
    let moves: Vec<f64> = (0..40).map(|k| f64::from(k) * 8.0).collect();
    assert_eq!(input_refreshes(&moves, windows[0], gap.0, gap.1, p), 2);
    let mut pacing = Pacing {
        late_after: 1,
        late_after_at: vec![5],
        ..Pacing::default()
    };
    assert_eq!(
        pacing.excuse_confirmed_on_time(&times, &windows, &moves, &office, p),
        1
    );
    // With a move every refresh the same presents are snip's own late frames.
    assert!(!snip_on_time(&office, gap, p, 1));
}

#[test]
fn a_late_frame_stays_counted_unless_snips_trace_vouches_for_it() {
    let p = trace_period();
    let gap = (10.0 * p + 0.5, 13.0 * p + 0.5);
    let check = |d: Drag| snip_on_time(&trace_chains(d), gap, p, 1);
    // A present never reported shown inside the gap or just past its end...
    assert!(!check(Drag {
        never: Some(11),
        ..Drag::default()
    }));
    assert!(!check(Drag {
        never: Some(13),
        ..Drag::default()
    }));
    // ...but not one well past it.
    assert!(check(Drag {
        never: Some(19),
        ..Drag::default()
    }));
    // A refresh count that jumped near the gap: its statistics are not trusted.
    assert!(!check(Drag {
        jump: Some(12),
        ..Drag::default()
    }));
    // At the 125 Hz pace, a present shown a refresh later than its spacing allows.
    let office = |late| Drag {
        every: 2,
        late,
        ..Drag::default()
    };
    let gap = (11.0 * p + 0.5, 15.0 * p + 0.5);
    assert!(snip_on_time(&trace_chains(office(None)), gap, p, 2));
    assert!(!snip_on_time(&trace_chains(office(Some(6))), gap, p, 2));
    // No trace, a gap the trace does not reach, a display at another rate.
    let gap = (10.0 * p + 0.5, 13.0 * p + 0.5);
    let on_time = trace_chains(Drag::default());
    assert!(!snip_on_time(&[], gap, p, 1));
    assert!(!snip_on_time(&on_time, (400.0, 415.0), p, 1));
    assert!(!snip_on_time(&on_time, gap, 1000.0 / 60.0, 1));
    // A second window near the gap must be on time too: here it has no statistics.
    let mut text = trace_text(Drag::default(), |_| "select");
    text.push_str(&format!(
        "# session qpc_freq={TRACE_FREQ}\n1,0,,,,0,,{t},,,,,,,,,select\nnot,a,row\n",
        t = 11 * TRACE_PERIOD
    ));
    let two: Vec<Vec<TracedFrame>> = frame_trace(&text)
        .iter()
        .flat_map(|s| s.chains(|q| q as f64 * 1000.0 / TRACE_FREQ as f64))
        .collect();
    assert_eq!(two.len(), 2);
    assert!(!snip_on_time(&two, gap, p, 1));
    // Without the column line nothing is read.
    assert!(frame_trace("# session qpc_freq=10\n0,0,,,,0,,1,,,,,,,,\n").is_empty());
}

/// A pattern row whose green channel is 200 throughout, as the harness picks them.
fn expected_row(n: usize) -> Vec<[u8; 4]> {
    (0..n).map(|x| [(x & 255) as u8, 200, 0x10, 255]).collect()
}

fn scaled(p: [u8; 4], k: f32) -> [u8; 4] {
    let s = |c: u8| (f32::from(c) * k).round() as u8;
    [s(p[0]), s(p[1]), s(p[2]), 255]
}

#[test]
fn late_frames_from_a_synthetic_list() {
    // 240 Hz: 4.17 ms. Frames every refresh, with a 2-refresh gap after frame 1 (at the
    // start: tolerated) and a 3-refresh gap after frame 10.
    let r = 1000.0 / 240.0;
    let mut t = vec![0.0];
    for i in 1..40 {
        let step = match i {
            2 => 2.0,
            11 => 3.0,
            _ => 1.0,
        };
        t.push(t[i - 1] + step * r);
    }
    let p = late_frames(&t, &[], &[(0.0, 1000.0)], &[], r);
    assert_eq!((p.late_start, p.late_after), (1, 1));
    assert_eq!(p.gaps.len(), 39);
    assert!(!p.passes());
    // Outside the window nothing counts.
    let p = late_frames(&t, &[], &[(t[12], 1000.0)], &[], r);
    assert_eq!(p.late(), 0);
    assert!(p.passes());
    // 100 frames with 2 late ones report 2 %.
    let mut t: Vec<f64> = (0..100).map(|i| f64::from(i) * r).collect();
    for x in t.iter_mut().skip(30) {
        *x += r;
    }
    for x in t.iter_mut().skip(70) {
        *x += r;
    }
    let p = late_frames(&t, &[], &[(0.0, 1e9)], &[], r);
    assert_eq!(p.late(), 2);
    assert!((p.late() as f64 / p.gaps.len() as f64 - 0.02).abs() < 0.001);
    // A gap of exactly 1.5 intervals is not late.
    let p = late_frames(&[0.0, 1.5 * r], &[], &[(0.0, 1.0)], &[], r);
    assert_eq!(p.late(), 0);
}

#[test]
fn a_gap_closed_by_merged_presents_counts_as_that_many_frames() {
    let r = 1000.0 / 240.0;
    // Frames every refresh, but the recorder fetched only every other one after frame
    // 5: each of those reports 2 presents merged, 2 refreshes after the last.
    let mut t: Vec<f64> = (0..6).map(|i| f64::from(i) * r).collect();
    let mut merged = vec![1u32; 6];
    for i in 1..=5 {
        t.push((5.0 + 2.0 * f64::from(i)) * r);
        merged.push(2);
    }
    let p = late_frames(&t, &merged, &[(0.0, 1e9)], &[], r);
    assert_eq!(p.late(), 0, "{p:?}");
    assert_eq!(p.split, 5);
    // 5 gaps of one refresh, then 5 split in two.
    assert_eq!(p.gaps.len(), 15);
    assert!(p.gaps.iter().all(|g| (g - r).abs() < 1e-9));
    // Without the counts, the same frames are 5 late gaps.
    assert_eq!(late_frames(&t, &[], &[(0.0, 1e9)], &[], r).late(), 5);
    // A real stall stays late: 6 refreshes for 2 presents.
    let p = late_frames(&[0.0, r, 7.0 * r], &[1, 1, 2], &[(0.0, 1e9)], &[], r);
    assert_eq!(p.late(), 2);
}

/// Frame times on a grid of `period` from 0, one per slot in `slots`.
fn on_grid(slots: impl IntoIterator<Item = i32>, period: f64) -> Vec<f64> {
    slots.into_iter().map(|k| f64::from(k) * period).collect()
}

fn grid(t: &[f64], merged: &[u32], period: f64) -> Grid {
    refresh_grid(t, merged, &[], &[(t[0], 1e9)], &[], period)
}

/// The median gap of a series, as the harness calibrates the grid.
fn median_gap(t: &[f64]) -> f64 {
    median(t.windows(2).map(|w| w[1] - w[0]))
}

/// A repeatable stamp error in `[-amp, amp]` ms for frame `i` (splitmix64 of `i`).
fn noise(i: u64, amp: f64) -> f64 {
    let mut x = i.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^= x >> 31;
    ((x >> 11) as f64 / (1u64 << 53) as f64 * 2.0 - 1.0) * amp
}

const R240: f64 = 1000.0 / 240.0;

#[test]
fn a_gap_costs_one_refresh_unless_the_picture_stayed_still() {
    for (n, slot) in [(101, 50), (41, 20)] {
        let t = on_grid((0..n).filter(|k| *k != slot), R240);
        let slot = slot as usize;
        let g = grid(&t, &[], R240);
        assert_eq!(g.missed, 1, "slot {slot}: {g:?}");
        assert_eq!(g.missed_at, [(slot, 1)], "slot {slot}");
        assert!(!g.nothing_new(slot) && !g.jitter_only(slot), "slot {slot}");
        let mut p = late_frames(&t, &[], &[(0., 1e9)], &[], R240);
        assert_eq!(p.late(), 1, "slot {slot}");
        assert_eq!(p.late_at, [slot], "slot {slot}");
        let mut changed = vec![true; t.len()];
        changed[slot] = false;
        let g = refresh_grid(&t, &[], &changed, &[(0., 1e9)], &[], R240);
        assert_eq!(g.missed, 0, "slot {slot}");
        assert!(g.jitter_only(slot) || g.nothing_new(slot), "slot {slot}");
        p.late_after_at = p.late_at.clone();
        p.late_after = 1;
        assert_eq!(p.excuse_jitter(&g), 1, "slot {slot}");
    }
}

#[test]
fn an_early_and_a_late_stamp_can_still_fill_every_slot() {
    for (first, second, third, late, moved) in [
        (6.5, 1.9, R240, 20, &[20][..]),
        (1.9, 6.43, R240, 21, &[20]),
        (R240 - 1.2, R240 + 2.3, R240 - 1.1, 21, &[]),
    ] {
        let mut t = on_grid(0..40, R240);
        t[20] = t[19] + first;
        t[21] = t[20] + second;
        for k in 22..40 {
            t[k] = t[21] + third + f64::from(k as i32 - 22) * R240;
        }
        let p = late_frames(&t, &[], &[(0., 1e9)], &[], R240);
        assert_eq!(p.late(), 1, "first gap {first}");
        assert_eq!(p.late_at, [late], "first gap {first}");
        let g = grid(&t, &[], R240);
        assert_eq!(g.missed, 0, "first gap {first}: {g:?}");
        assert_eq!(g.jitter_at, moved, "first gap {first}");
        if moved.is_empty() {
            assert!(g.jitter_only(late), "{g:?}");
        }
    }
}

#[test]
fn merged_presents_fill_their_slots() {
    // Every other refresh fetched, each frame standing for 2 presents: nothing missed.
    let t = on_grid((0..50).map(|k| 2 * k), R240);
    let mut merged = vec![2u32; t.len()];
    merged[0] = 1;
    let g = grid(&t, &merged, R240);
    assert_eq!((g.missed, g.slots), (0, 99), "{g:?}");
    // Without the counts, each fetched frame comes after one missed refresh.
    assert_eq!(grid(&t, &[], R240).missed, 49);
    // Every third refresh for 2 presents: one missed each.
    let t = on_grid((0..20).map(|k| 3 * k), R240);
    let g = grid(&t, &[2; 20], R240);
    assert_eq!(g.missed, 19, "{g:?}");
}

#[test]
fn a_drifting_clock_is_followed() {
    // A 239.8 Hz monitor over 1500 frames: the grid from the median gap misses nothing.
    let r = 1000.0 / 239.8;
    let t = on_grid(0..1500, r);
    let g = grid(&t, &[], median_gap(&t));
    assert_eq!((g.missed, g.slots), (0, 1500), "{g:?}");
    assert!(g.jitter_at.is_empty());
    // Even on the nominal 240 Hz grid the phase follows the drift (5 ms by the end).
    assert_eq!(grid(&t, &[], R240).missed, 0);
    // Stamps 3 % slow, with jitter of up to 1.2 ms each: some gaps are late, no
    // refresh is missed.
    let r = R240 * 1.03;
    let t: Vec<f64> = (0..1500u64).map(|i| i as f64 * r + noise(i, 1.2)).collect();
    let p = late_frames(&t, &[], &[(0.0, 1e9)], &[], median_gap(&t));
    assert!(p.late() > 0, "{p:?}");
    let g = grid(&t, &[], median_gap(&t));
    assert_eq!((g.missed, g.slots), (0, 1500), "{:?}", g.missed_at);
    // The same with three real skips.
    let t: Vec<f64> = (0..1503u64)
        .filter(|i| ![300, 800, 1200].contains(i))
        .map(|i| i as f64 * r + noise(i, 1.2))
        .collect();
    let g = grid(&t, &[], median_gap(&t));
    assert_eq!(g.missed, 3, "{:?}", g.missed_at);
}

/// Frames for `moves` (ms) each shown at the first refresh (`R240` from `phase`) at least
/// `delay` ms after it came, one frame per refresh.
fn shown_at_refreshes(moves: &[f64], delay: f64, phase: f64) -> Vec<f64> {
    let mut t: Vec<f64> = moves
        .iter()
        .map(|m| ((m + delay - phase) / R240).ceil() * R240 + phase)
        .collect();
    t.dedup_by(|b, a| (*b - *a).abs() < 1e-6);
    t
}

/// A 125 Hz mouse on a 240 Hz display moves about every other refresh.
#[test]
fn a_125_hz_pointer_is_judged_at_its_own_pace() {
    let moves: Vec<f64> = (0..250).map(|i| 3.0 + 8.0 * f64::from(i)).collect();
    let w = [(moves[0], moves[249])];
    for (delay, phase) in [(5.0, 0.3), (4.1, 2.0), (6.9, 3.9)] {
        let t = shown_at_refreshes(&moves, delay, phase);
        // Mostly two refreshes apart, now and then one, never three.
        assert!(t.windows(2).all(|g| g[1] - g[0] < 2.1 * R240));
        let display = late_frames(&t, &[], &w, &[], R240);
        assert!(display.late() > 200, "{}", display.late());
        assert!(refresh_grid(&t, &[], &[], &w, &[], R240).missed > 200);
        let p = late_frames(&t, &[], &w, &moves, R240);
        assert_eq!(p.late(), 0, "delay {delay}: {:?}", p.late_at);
        assert!(p.input_paced > 200);
        let g = refresh_grid(&t, &[], &[], &w, &moves, R240);
        assert_eq!(g.missed, 0, "delay {delay}: {:?}", g.missed_at);
        // A move shown a refresh late (three refreshes after the last) is still late,
        // and one refresh missed.
        let at = (100..t.len())
            .find(|&i| t[i] - t[i - 1] > 1.5 * R240)
            .unwrap_or(0);
        let mut late = t.clone();
        for x in late.iter_mut().skip(at) {
            *x += R240;
        }
        let p = late_frames(&late, &[], &w, &moves, R240);
        assert_eq!(p.late_at, vec![at]);
        let g = refresh_grid(&late, &[], &[], &w, &moves, R240);
        assert_eq!(g.missed_at, vec![(at, 1)]);
    }
}

/// With a move at least once per refresh the input-paced judge is the display-paced
/// one: the same late gaps and the same missed refreshes, jitter and skips alike.
#[test]
fn with_a_move_every_refresh_the_judge_is_unchanged() {
    for rate in [1000.0, 8000.0, 250.0] {
        let step = 1000.0 / rate;
        let moves: Vec<f64> = (0..(1500.0 / step) as u32)
            .map(|i| 1.0 + step * f64::from(i))
            .collect();
        let w = [(moves[0], moves[moves.len() - 1])];
        // Frames each refresh with stamp jitter, a few skips, a few merged presents.
        let t: Vec<f64> = (0..360u64)
            .filter(|i| ![50, 51, 200, 301].contains(i))
            .map(|i| i as f64 * R240 + noise(i, 1.4))
            .collect();
        let merged: Vec<u32> = (0..t.len()).map(|i| 1 + u32::from(i % 37 == 5)).collect();
        let p = late_frames(&t, &merged, &w, &moves, R240);
        assert_eq!(p, late_frames(&t, &merged, &w, &[], R240), "{rate} Hz");
        assert!(p.late() >= 3 && p.input_paced == 0, "{p:?}");
        let g = refresh_grid(&t, &merged, &[], &w, &moves, R240);
        assert_eq!(
            g,
            refresh_grid(&t, &merged, &[], &w, &[], R240),
            "{rate} Hz"
        );
        assert!(g.missed >= 4, "{g:?}");
    }
}

/// A row of the Text extractor's overlay at 150 % (snip-render's thin outline): dim
/// outside the selection `[left, right)`, the pattern inside; a 3-pixel dark band from 2
/// pixels outside the edge to 1 inside; on it, 1 pixel outside the edge, the white
/// dashed line, 9 on and 6 off. `Across` crosses the selection (the right edge's pixel
/// white or not), `Bottom` is the bottom line's own row, `Below` a row under it all.
#[derive(Clone, Copy)]
enum ExtractorRow {
    Across { right_white: bool },
    Bottom,
    Below,
}

fn extractor_row(n: usize, left: usize, right: usize, row: ExtractorRow) -> Vec<[u8; 4]> {
    let e = expected_row(n);
    let mut px: Vec<[u8; 4]> = e.iter().map(|p| scaled(*p, 0.4)).collect();
    let band = |px: &mut Vec<[u8; 4]>, x: usize| px[x] = scaled(e[x], 0.4 * 0.65);
    match row {
        ExtractorRow::Across { right_white } => {
            px[left..right].copy_from_slice(&e[left..right]);
            for x in [left - 2, left - 1, right, right + 1] {
                band(&mut px, x);
            }
            for x in [left, right - 1] {
                px[x] = scaled(e[x], 0.65);
            }
            px[left - 1] = [0xff; 4];
            if right_white {
                px[right] = [0xff; 4];
            }
        }
        ExtractorRow::Bottom => {
            for x in left - 2..right + 2 {
                band(&mut px, x);
            }
            // The left and right lines' last pixels, and the bottom line's dashes,
            // laid from its right end (`stroke_rect_dashed`'s bottom band).
            px[left - 1] = [0xff; 4];
            px[right] = [0xff; 4];
            let end = right + 1;
            for k in 0..end / 15 {
                let to = end - 15 * k;
                if let Some(dash) = px.get_mut(to.saturating_sub(9).max(left - 1)..to) {
                    dash.fill([0xff; 4]);
                }
            }
        }
        ExtractorRow::Below => {}
    }
    px
}

/// `inside_spec` at 150 %.
const INSIDE_150: EdgeSpec = EdgeSpec {
    mark: Mark::Inside,
    channel: 1,
    merge_gap: 3,
    min_len: 12,
};

fn row_runs(row: &[[u8; 4]]) -> Vec<(u32, u32)> {
    strip_runs(row, &expected_row(row.len()), &INSIDE_150)
}

#[test]
fn a_dashed_bottom_line_on_the_probe_row_is_not_read_as_the_edge() {
    use ExtractorRow::{Across, Below, Bottom};
    let (n, left, right) = (400, 60, 101);
    let across = |w| row_runs(&extractor_row(n, left, right, Across { right_white: w }));
    let bottom = row_runs(&extractor_row(n, left, right, Bottom));
    let below = row_runs(&extractor_row(n, left, right, Below));
    // The misread, as one row reads it: 30 px short of the edge.
    assert_eq!(longest(&bottom), Some((59, 72)));
    assert!(below.is_empty());
    // Across the selection, the edge in either dash phase.
    assert_eq!(longest(&across(true)), Some((59, 102)));
    assert_eq!(longest(&across(false)), Some((59, 101)));
    // Confirmed by the row beside it: the dash phases differ by a pixel.
    let tol = 3;
    assert_eq!(
        confirmed(&across(true), &[across(false)], tol),
        Some((59, 102))
    );
    assert_eq!(
        confirmed(&across(false), &[across(true)], tol),
        Some((59, 101))
    );
    // The probe row on the bottom line, the row beside it under the selection: left out.
    assert_eq!(confirmed(&bottom, std::slice::from_ref(&below), tol), None);
    // The row beside it on the bottom line: left out too, not misread.
    assert_eq!(
        confirmed(&across(true), std::slice::from_ref(&bottom), tol),
        None
    );
    // No row beside it: the probe row alone, as before.
    assert_eq!(confirmed(&bottom, &[], tol), Some((59, 72)));
    assert_eq!(confirmed(&below, &[], tol), None);
}

/// A real stall stays visible: frames that keep coming with a stale picture show the
/// same edge on both rows, so each is confirmed and its latency climbs.
#[test]
fn a_stale_picture_is_confirmed_and_stays_slow() {
    let (n, left) = (400, 60);
    let injected: Vec<(f64, i32)> = (1..=80).map(|j| (2.0 * f64::from(j), 60 + j)).collect();
    let shown: Vec<(f64, Option<i32>)> = (8..30)
        .map(|k| {
            let t = 4.0 * f64::from(k);
            // From 60 ms to 80 ms the picture stands still.
            let at = if (60.0..=80.0).contains(&t) { 54.0 } else { t };
            let right = 60 + ((at - 6.0) / 2.0) as usize + 1;
            let row = |w| {
                row_runs(&extractor_row(
                    n,
                    left,
                    right,
                    ExtractorRow::Across { right_white: w },
                ))
            };
            (
                t,
                confirmed(&row(k % 2 == 0), &[row(k % 2 == 1)], 3).map(|r| r.1 as i32 - 1),
            )
        })
        .collect();
    assert!(shown.iter().all(|(_, e)| e.is_some()));
    let l = latency(&injected, &shown, 1);
    let s = slow_stretches(&l, 2.0 * R240);
    assert_eq!(s.len(), 1, "{s:?}");
    assert!(s[0].frames >= 4 && s[0].worst > 25.0, "{s:?}");
}

#[test]
fn bursts_split_at_quiet_spells() {
    let t = [0.0, 4.0, 8.0, 12.0, 100.0, 104.0, 108.0, 400.0];
    let c = [true, true, false, true, true, true, true, true];
    assert_eq!(bursts(&t, &c, 50.0), vec![(0.0, 12.0), (100.0, 108.0)]);
    assert!(bursts(&t, &[false; 8], 50.0).is_empty());
}

#[test]
fn latency_from_synthetic_series() {
    // The pointer moves 2 px per ms from x = 100; each frame (every 4 ms) shows the
    // position of 6 ms before it, plus the drawing offset of 3 px.
    let injected: Vec<(f64, i32)> = (0..=100).map(|i| (f64::from(i), 100 + 2 * i)).collect();
    let shown_raw: Vec<(f64, i32)> = (0..40)
        .map(|k| {
            let t = 2.0 + 4.0 * f64::from(k);
            let age = (t - 6.0).clamp(0.0, 100.0);
            (t, 100 + 2 * age as i32 + 3)
        })
        .collect();
    // Held still at 300 from 100 ms on.
    let offset = calibrate(&shown_raw, (100.0, 200.0), 300).unwrap_or(99);
    assert_eq!(offset, 3);
    // Only the frames before the end of the hold count, and one must be inside it.
    assert_eq!(calibrate(&shown_raw, (100.0, 101.0), 300), None);
    assert_eq!(
        calibrate(&shown_raw, (40.0, 51.0), 300),
        Some(100 + 2 * 44 + 3 - 300)
    );
    let mut shown: Vec<(f64, Option<i32>)> = shown_raw
        .iter()
        .map(|(t, p)| (*t, Some(p - offset)))
        .collect();
    let l = latency(&injected, &shown, 1);
    assert_eq!(l.beyond, 0);
    assert!(!l.values.is_empty());
    assert!(
        l.values.iter().all(|v| (v - 6.0).abs() < 1e-9),
        "{:?}",
        l.values
    );
    // The last value is the first frame at the final position.
    assert_eq!(l.values.len(), 25);
    // Moving the other way gives the same.
    let back: Vec<(f64, i32)> = injected.iter().map(|(t, x)| (*t, 1000 - x)).collect();
    let shown_back: Vec<(f64, Option<i32>)> = shown
        .iter()
        .map(|(t, p)| (*t, p.map(|p| 1000 - p)))
        .collect();
    assert_eq!(latency(&back, &shown_back, -1).values, l.values);
    // After the release: an edge read far short, none, and one past the end.
    shown.extend([(160.0, Some(150)), (164.0, None), (168.0, Some(320))]);
    assert_eq!(latency(&injected, &shown, 1), l);
    // A frame that shows a position the pointer never reached is counted apart.
    let l = latency(&injected, &[(10.0, Some(400))], 1);
    assert_eq!((l.values.len(), l.beyond), (0, 1));
}

#[test]
fn slow_stretches_tell_a_stall_from_a_misread_frame() {
    // Frames every 4 ms: one misread at 16 ms, then from 40 ms the shown position
    // stands still for four frames (the latency climbs 4 ms a frame).
    let values = [
        5.0, 5.0, 5.0, 5.0, 30.0, 5.0, 5.0, 5.0, 5.0, 5.0, 9.0, 13.0, 17.0, 21.0, 5.0,
    ];
    let at: Vec<(f64, i32)> = (0..values.len())
        .map(|k| (4.0 * k as f64, 100 + k as i32))
        .collect();
    let l = Latency {
        values: values.to_vec(),
        at,
        beyond: 0,
    };
    let s = slow_stretches(&l, 8.0);
    assert_eq!(
        s,
        [
            SlowStretch {
                from: 16.0,
                to: 16.0,
                frames: 1,
                worst: 30.0,
                worst_at: (16.0, 104),
            },
            SlowStretch {
                from: 40.0,
                to: 52.0,
                frames: 4,
                worst: 21.0,
                worst_at: (52.0, 113),
            },
        ]
    );
    assert!(slow_stretches(&l, 40.0).is_empty());
    assert!(slow_stretches(&Latency::default(), 8.0).is_empty());
}

#[test]
fn overlay_activations_are_read_and_judged() {
    let focused = "2026-11-28T04:12:55.564836Z  INFO capture: overlay shown hook_ms=0.03 \
                   quns=\"QUNS_ACCEPTS_NOTIFICATIONS\" covers_monitor=false \
                   pointer_hidden=false activation=Focused clean_pending=false";
    let unfocused = "2026-11-28T04:12:55.564836Z  INFO capture: overlay shown hook_ms=0.03 \
                     quns=\"QUNS_BUSY\" covers_monitor=true pointer_hidden=false \
                     activation=Unfocused clean_pending=false text_extractor=true";
    let f = overlay_shown(focused).unwrap_or_else(|| unreachable!());
    let u = overlay_shown(unfocused).unwrap_or_else(|| unreachable!());
    assert_eq!(f.activation, "Focused");
    assert_eq!(
        (u.activation.as_str(), u.quns.as_deref(), u.covers_monitor),
        ("Unfocused", Some("QUNS_BUSY"), Some(true))
    );
    // Other lines carry it too, but only this one stands for an overlay shown.
    let steps = "t  INFO overlay: shown, step by step total_ms=7.3 activation=Unfocused";
    assert_eq!(activation(steps), Some("Unfocused"));
    assert_eq!(overlay_shown(steps), None);
    assert_eq!(activation("t  INFO overlay drag frames=3"), None);

    assert_eq!(
        activation_problem(std::slice::from_ref(&f), "Focused"),
        None
    );
    assert_eq!(activation_problem(&[], "Focused"), None);
    assert!(activation_problem(std::slice::from_ref(&u), "Focused").is_some());
    assert!(activation_problem(&[f, u], "Unfocused").is_some());
}

#[test]
fn transition_response_measures_first_glide_frame_and_catches_skips() {
    // Desktop (0) and two windows (1, 2) on a 3840 px strip.
    let targets = [(0, 3840), (400, 1000), (1200, 1800)];
    let tol = 12;

    // Glided slow sweep: pointer enters window 1 at t=100, exits to desktop at t=400.
    // The spring kicks ~24 % on the first frame (+5 ms) and finishes settling 150 ms later.
    let expected = [(100.0, 1), (400.0, 0)];
    let shown = [
        (96.0, Some((0, 3840))),
        (101.0, Some((0, 3840))),
        (105.0, Some((96, 3160))),  // first glide frame towards window 1
        (250.0, Some((400, 1002))), // tail still closing in on window 1
        (398.0, Some((400, 1000))),
        (402.0, Some((400, 999))),  // residual 1 px tail away from desktop
        (406.0, Some((300, 1680))), // first glide frame back towards desktop
        (555.0, Some((0, 3840))),
    ];
    let tr = transition_response_latency(&expected, &targets, &shown, 0, tol);
    assert_eq!(tr.missed, 0);
    assert_eq!(tr.values, vec![5.0, 6.0]);

    // Fast sweep: spring turns around mid-flight before reaching window 1, still responds
    // promptly to both entering window 1 and returning to desktop.
    let expected_fast = [(100.0, 1), (150.0, 0), (190.0, 2)];
    let shown_fast = [
        (98.0, Some((0, 3840))),
        (105.0, Some((100, 3100))), // kicks inward towards window 1
        (145.0, Some((320, 1500))), // still mid-flight towards window 1
        (156.0, Some((240, 2100))), // turns outward towards desktop
        (188.0, Some((80, 3300))),  // still mid-flight towards desktop
        (196.0, Some((350, 2900))), // kicks inward towards window 2
    ];
    let tr = transition_response_latency(&expected_fast, &targets, &shown_fast, 0, tol);
    assert_eq!(tr.missed, 0);
    assert_eq!(tr.values, vec![5.0, 6.0, 6.0]);

    // Skipped transition: highlight never leaves desktop for window 1, then enters window 2.
    let shown_skip = [
        (98.0, Some((0, 3840))),
        (105.0, Some((0, 3840))),
        (155.0, Some((0, 3840))), // desktop active after t=150 -> window 1 was missed
        (196.0, Some((300, 3200))),
    ];
    let tr = transition_response_latency(&expected_fast, &targets, &shown_skip, 0, tol);
    assert_eq!(tr.missed, 1);
    assert_eq!(tr.values, vec![5.0, 6.0]);
}

#[test]
fn non_finite_samples_do_not_count_toward_latency_statistics() {
    let s = stats(&[3., 1., 2., f64::NAN]).unwrap();
    assert_eq!((s.n, s.max, s.p50, s.p95), (3, 3., 2., 3.));
    assert_eq!(stats(&[]), None);
}
