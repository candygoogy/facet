use super::*;

/// A 125 Hz mouse at 1500 px/s, then creeping at 125 px/s: it reads slow at the creep's
/// fourth move, once the 32 ms span holds no travel; a light 110 ms later is the one
/// change after the travel, none during it.
#[test]
fn the_settle_judge_finds_the_slowing_and_the_light() {
    let mut moves: Vec<(f64, i32, i32)> =
        (0..20).map(|i| (8.0 * f64::from(i), 12 * i, 0)).collect();
    let fast_end = moves[19].0;
    moves.extend((1..=50).map(|i| (fast_end + 8.0 * f64::from(i), 228 + i, 0)));
    // 250 DIP/s at 150 %.
    let slowed = slowed_at(&moves, 32.0, 375.0);
    assert_eq!(slowed, Some(fast_end + 32.0));
    assert_eq!(slowed_at(&moves[..20], 32.0, 375.0), None);
    let lit = fast_end + 32.0 + 110.0 + 2.5;
    let times: Vec<f64> = (0..120).map(|k| -20.0 + 4.0 * f64::from(k) + 0.5).collect();
    let changed: Vec<bool> = times.iter().map(|&t| t >= lit && t < lit + 100.0).collect();
    let first = times.iter().copied().find(|&t| t >= lit);
    assert_eq!(settle(&times, &changed, (0.0, fast_end)), (0, first));
    // A frame lit during the travel is counted, and is the first change.
    let mut early = changed.clone();
    early[10] = true;
    assert_eq!(
        settle(&times, &early, (0.0, fast_end)),
        (1, Some(times[10]))
    );
    // The light's window at 240 Hz: 9.5 and 8.6 ms past the dwells pass; before the
    // dwell, or past two refreshes and 3 ms after it, fails.
    let r = 1000.0 / 240.0;
    let ok = |delay: f64, dwell: f64| {
        let (lo, hi) = settle_window(dwell, r);
        (lo..=hi).contains(&delay)
    };
    assert!(ok(59.5, ZONES_REST_MS) && ok(48.6, ZONES_DWELL_MS));
    assert!(ok(50.0, ZONES_REST_MS) && ok(61.3, ZONES_REST_MS));
    assert!(!ok(49.0, ZONES_REST_MS) && !ok(61.5, ZONES_REST_MS));
    assert!(!ok(38.0, ZONES_DWELL_MS) && !ok(51.5, ZONES_DWELL_MS));
}

#[test]
fn pin_zoom_accepts_single_frame_notches_and_rejects_no_change() {
    use snip_e2e::recorder::Frame;
    use snip_geometry::{Monitor, MonitorId};

    let clock = Qpc::new();
    let refresh = 1000.0 / 240.0;
    let p = Rect {
        left: 0,
        top: 0,
        right: 3840,
        bottom: 2160,
    };
    let mon = Monitor {
        id: MonitorId(0),
        bounds: p,
        scale_percent: 150,
        hdr: false,
    };
    let geo = Geo {
        p,
        scale: 150,
        vb: p,
        bar: crate::capture_bar_model(&mon),
        park: (100, 100),
        rows: vec![100],
        parts: Vec::new(),
    };
    let make_frame = |ms: f64, hash: u64| Frame {
        qpc: clock.ticks(ms),
        accumulated: 1,
        hashes: vec![hash],
        runs: Vec::new(),
        beside: Vec::new(),
        edges: Vec::new(),
        means: Vec::new(),
        busy_us: 100,
    };

    // 12 discrete wheel notches 80 ms apart (> 50 ms quiet), each landing cleanly in
    // one frame: `an::bursts` drops every 1-frame burst, so `series.bursts` is empty,
    // yet the pin zoomed on every notch and the scenario must pass.
    let mut zoomed = Outcome::new(Scenario {
        kind: Kind::PinZoom,
        speed: 0.0,
        rate: MOUSE_RATE,
    });
    zoomed.recording.frames.push(make_frame(0.0, 1));
    for k in 1..=12u64 {
        zoomed
            .recording
            .frames
            .push(make_frame(80.0 * k as f64, k + 1));
    }
    let s = Series::new(&zoomed, &clock, refresh);
    assert!(s.bursts.is_empty());
    let row = analyse(&zoomed, &s, &clock, refresh, refresh, &geo);
    assert!(
        row.pass,
        "single-frame pin zoom notches should pass, got reasons: {:?}",
        row.reasons
    );

    // If every recorded frame has the same hash, nothing changed and it must still fail.
    let mut still = Outcome::new(Scenario {
        kind: Kind::PinZoom,
        speed: 0.0,
        rate: MOUSE_RATE,
    });
    for k in 0..=12u64 {
        still.recording.frames.push(make_frame(80.0 * k as f64, 1));
    }
    let s_still = Series::new(&still, &clock, refresh);
    let row_still = analyse(&still, &s_still, &clock, refresh, refresh, &geo);
    assert!(!row_still.pass);
    assert!(
        row_still
            .reasons
            .iter()
            .any(|r| r == "nothing changed on screen while measured"),
        "{:?}",
        row_still.reasons
    );

    // A continuous scenario with only isolated single-frame changes must still fail.
    let mut drag = Outcome::new(Scenario {
        kind: Kind::PinDrag,
        speed: SLOW,
        rate: MOUSE_RATE,
    });
    drag.recording.frames.push(make_frame(0.0, 1));
    drag.recording.frames.push(make_frame(80.0, 2));
    let s_drag = Series::new(&drag, &clock, refresh);
    let row_drag = analyse(&drag, &s_drag, &clock, refresh, refresh, &geo);
    assert!(!row_drag.pass);
    assert!(
        row_drag
            .reasons
            .iter()
            .any(|r| r == "nothing changed on screen while measured"),
        "{:?}",
        row_drag.reasons
    );
}
