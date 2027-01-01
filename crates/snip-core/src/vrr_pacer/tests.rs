use super::*;

const FREQ: i64 = 10_000_000;
const P240: Duration = Duration::from_nanos(4_166_667);
const P240_TICKS: i64 = 41_667;
const P60_TICKS: i64 = 166_667;

fn swap(present: u32, refresh: u32, qpc: i64) -> SwapSample {
    SwapSample {
        present_count: present,
        present_refresh_count: refresh,
        sync_refresh_count: refresh,
        sync_qpc: qpc,
    }
}

fn comp(frame: u64, refreshes: u32, vblank: u64, presented_time: u64) -> DetailedCounts {
    DetailedCounts {
        frame,
        presents: refreshes,
        refreshes,
        vblank_duration: vblank,
        presented_time,
    }
}

// A synthetic 240 Hz compositor. An 8 ms delay can cover two fixed refreshes
// or a single stretched one, so each wake supplies its refresh count separately.
struct Compositor {
    pacer: VrrPacer,
    now: Instant,
    refreshes: u32,
    ticks: u64,
    probes: u32,
}

impl Compositor {
    fn new(ticks: u64) -> Self {
        let mut pacer = VrrPacer::new();
        pacer.set_nominal_for_test(Some(P240));
        let now = Instant::now();
        pacer.note_present(now);
        Self {
            pacer,
            now,
            refreshes: 0,
            ticks,
            probes: 0,
        }
    }

    fn advance(&mut self, wait: Duration, refreshes: u32, ticks: u64) -> DetailedCounts {
        self.now += wait;
        self.refreshes = self.refreshes.wrapping_add(refreshes);
        self.ticks += ticks;
        let r = self.refreshes;
        comp(u64::from(r), r, P240_TICKS as u64, self.ticks)
    }

    // None means no statistics were requested. A probe returns whether it confirmed VRR.
    fn present(&mut self, sample: DetailedCounts) -> Option<bool> {
        let result = self.pacer.on_signal_wake(self.now).then(|| {
            self.probes += 1;
            self.pacer
                .observe_stretch(self.now, None, Some(sample), FREQ)
        });
        self.pacer.note_present(self.now);
        result
    }

    fn wake(&mut self, wait: Duration, refreshes: u32, ticks: u64) -> Option<bool> {
        let sample = self.advance(wait, refreshes, ticks);
        self.present(sample)
    }

    fn fixed(&mut self, wait_us: u64, refreshes: u32) -> Option<bool> {
        self.wake(
            Duration::from_micros(wait_us),
            refreshes,
            u64::from(refreshes) * P240_TICKS as u64,
        )
    }

    #[track_caller]
    fn confirmed(ticks: u64, waits_us: [u64; 3], name: &str) -> Self {
        let mut display = Self::new(ticks);
        for (i, wait_us) in waits_us.into_iter().enumerate() {
            assert_eq!(
                display.fixed(wait_us, 2),
                Some(false),
                "{name}: confirmation wake {i} ({wait_us} us) must probe and stay fixed-rate"
            );
        }
        assert_eq!(display.probes, 3, "{name}: expected 3 confirm probes");
        display
    }

    // One refresh per wake at 10 MHz QPC. Report the first confirmation, counting from 1.
    fn switch_to_vrr(
        &mut self,
        waits_us: impl IntoIterator<Item = u64>,
    ) -> Option<(u32, Duration)> {
        let start = self.now;
        for (index, us) in waits_us.into_iter().enumerate() {
            if self.wake(Duration::from_micros(us), 1, us * 10) == Some(true) {
                return Some((index as u32 + 1, self.now.saturating_duration_since(start)));
            }
        }
        None
    }
}

#[test]
fn stretched_vrr_gates_immediate_presents_to_known_gaps_and_clears_on_fixed_idle() {
    let mut p = VrrPacer::new();
    p.set_nominal_for_test(Some(P240));
    let t0 = Instant::now();
    p.note_present(t0);

    // Two consecutive 11.3 ms stretched waits with matching SwapSample refresh intervals.
    let t1 = t0 + Duration::from_micros(11_300);
    assert!(p.on_signal_wake(t1));
    assert!(!p.observe_stretch(
        t1,
        Some(swap(1, 50, 5_000_000)),
        Some(comp(50, 50, P240_TICKS as u64, 5_000_000)),
        FREQ,
    ));
    p.note_present(t1);

    let t2 = t1 + Duration::from_micros(11_300);
    assert!(p.on_signal_wake(t2));
    assert!(p.observe_stretch(
        t2,
        Some(swap(2, 51, 5_000_000 + 113_000)),
        Some(comp(51, 51, P240_TICKS as u64, 5_000_000 + 113_000)),
        FREQ,
    ));
    assert!(p.is_vrr_active());
    p.note_present(t2);

    // Fast drag input inside 7.3 ms (< MIN_VRR_DRAG_INTERVAL) coalesces on the lazy
    // cooldown timer rather than interleaving sync_interval=1; 125 Hz (8 ms) presents directly.
    assert!(!p.input_immediate_due(t2 + Duration::from_millis(2)));
    assert!(!p.input_immediate_due(t2 + P240));
    assert!(!p.input_immediate_due(t2 + Duration::from_millis(6)));
    assert!(p.cooldown_handle().is_none());
    let h = p.arm_drag_cooldown(t2 + Duration::from_millis(4));
    assert!(h.is_some());
    assert_eq!(p.cooldown_handle(), h);
    assert!(p.input_immediate_due(t2 + Duration::from_millis(8)));
    p.disarm_cooldown();
    assert!(p.cooldown_handle().is_none());

    // Settle snapshot at 60 Hz idle -> stays VRR after 200 ms idle.
    p.note_burst_settled(Some(comp(60, 60, P240_TICKS as u64, 6_000_000)));
    let after_idle = t2 + Duration::from_millis(200);
    assert!(p.needs_idle_recheck(after_idle));
    p.finish_idle_recheck(
        after_idle,
        Some(comp(
            72,
            72,
            P240_TICKS as u64,
            6_000_000 + 12 * P60_TICKS as u64,
        )),
        FREQ,
    );
    assert!(p.is_vrr_active(), "still 60 Hz while game visible");

    // Now game closes: 48 refreshes at 240 Hz over 200 ms -> clears VRR cleanly.
    p.finish_idle_recheck(
        after_idle + Duration::from_millis(200),
        Some(comp(
            120,
            120,
            P240_TICKS as u64,
            6_000_000 + 12 * P60_TICKS as u64 + 48 * P240_TICKS as u64,
        )),
        FREQ,
    );
    assert!(!p.is_vrr_active(), "returned to fixed 240 Hz");
    assert!(!p.input_immediate_due(after_idle + Duration::from_millis(20)));
}

#[test]
fn active_vrr_clears_only_after_two_nominal_windows_with_either_clock() {
    for swap_only in [false, true] {
        let mut p = VrrPacer::new();
        p.set_nominal_for_test(Some(P240));
        let mut t0 = Instant::now();
        if swap_only {
            p.note_present(t0);
            for (present, qpc) in [(1, 10_000_000), (2, 10_000_000 + 113_636)] {
                t0 += Duration::from_micros(11_400);
                assert!(p.on_signal_wake(t0));
                let found =
                    p.observe_stretch(t0, Some(swap(present, 99 + present, qpc)), None, FREQ);
                assert_eq!(found, present == 2);
                p.note_present(t0);
            }
        } else {
            let sample = comp(1, 1, P60_TICKS as u64, 1_000_000);
            assert!(p.observe_stretch(t0, None, Some(sample), FREQ));
        }
        p.note_present(t0);

        // First active recheck seeds the baseline immediately.
        assert!(p.needs_active_recheck(t0));
        let mut now = t0;
        let mut refresh = 100;
        let mut ticks = 10_000_000;
        for (index, (count, period)) in [
            (0, P240_TICKS),
            (4, P240_TICKS),
            (60, P240_TICKS),
            (15, P60_TICKS),
            (60, P240_TICKS),
            (60, P240_TICKS),
        ]
        .into_iter()
        .enumerate()
        {
            if index == 4 {
                let _ = p.arm_drag_cooldown(now + Duration::from_millis(2));
                assert!(p.cooldown_handle().is_some());
            }
            if index > 0 {
                now += VRR_ACTIVE_RECHECK;
            }
            if index == 1 {
                p.note_present(now - Duration::from_millis(8));
                assert!(!p.needs_idle_recheck(now));
                assert!(p.needs_active_recheck(now));
            }
            refresh += count;
            ticks += i64::from(count) * period;
            p.finish_active_recheck(
                now,
                swap_only.then(|| swap(refresh, refresh, ticks)),
                (!swap_only)
                    .then(|| comp(u64::from(refresh), refresh, P240_TICKS as u64, ticks as u64)),
                FREQ,
            );
            assert_eq!(
                p.is_vrr_active(),
                index < 5,
                "swap_only={swap_only}, window {index}"
            );
            if index == 0 {
                assert!(!p.needs_active_recheck(t0 + Duration::from_millis(200)));
            }
        }
        assert!(p.cooldown_handle().is_none(), "swap_only={swap_only}");
    }
}

#[test]
fn fixed_rate_backoff_ignores_spikes_but_detects_a_sustained_switch() {
    for (name, wakes, spike) in [("steady", 117, false), ("one spike", 100, true)] {
        let mut display = Compositor::confirmed(1_000_000, [8_000; 3], name);
        for i in 0..wakes {
            let wait = if spike && i == 10 { 9500 } else { 8000 };
            assert_ne!(display.fixed(wait, 2), Some(true), "{name}: wake {i}");
        }
        assert!(!display.pacer.is_vrr_active(), "{name}");
        assert!(display.probes <= 6, "{name}: {} probes", display.probes);
    }
    let mut display = Compositor::confirmed(1_000_000, [8_000; 3], "8 to 11 ms");
    let (wake, elapsed) = display.switch_to_vrr([11_000; 150]).unwrap();
    assert!(
        wake <= 2 && elapsed <= Duration::from_millis(30),
        "{wake} {elapsed:?}"
    );
    assert!(display.probes <= 5);
    assert!(display.pacer.is_vrr_active());

    let mut fast = Compositor::new(1_000_000);
    for _ in 0..120 {
        assert_eq!(fast.fixed(4167, 1), None);
    }
    assert!(!fast.pacer.is_vrr_active());
    assert!(fast.pacer.fixed_backoff.is_none());
    assert!(fast.pacer.probe_limiter.is_none());

    // The first sample of each new burst still describes the previous one.
    let mut p_stale = VrrPacer::new();
    p_stale.set_nominal_for_test(Some(P240));
    let t_stale0 = Instant::now();
    let mut t_stale = t_stale0;
    p_stale.note_present(t_stale);
    let mut stale_reqs = 0u32;
    let mut prev_snap: Option<DetailedCounts> = None;
    for idx in 0..99u32 {
        let group = idx / 3;
        let wait_ms = if group.is_multiple_of(2) { 8 } else { 11 };
        t_stale += Duration::from_millis(wait_ms);
        let elapsed_ticks = t_stale.saturating_duration_since(t_stale0).as_micros() as u64 * 10;
        let fresh_r = (elapsed_ticks / P240_TICKS as u64) as u32;
        let fresh_snap = comp(
            u64::from(fresh_r),
            fresh_r,
            P240_TICKS as u64,
            1_000_000 + u64::from(fresh_r) * P240_TICKS as u64,
        );
        if p_stale.on_signal_wake(t_stale) {
            stale_reqs += 1;
            let snap = if idx >= 3 && idx.is_multiple_of(3) {
                prev_snap.unwrap_or(fresh_snap)
            } else {
                fresh_snap
            };
            prev_snap = Some(snap);
            assert!(
                !p_stale.observe_stretch(t_stale, None, Some(snap), FREQ),
                "stale-group fixed-rate wake {idx} must not activate VRR"
            );
        }
        p_stale.note_present(t_stale);
    }
    assert!(!p_stale.is_vrr_active());
    assert!(
        stale_reqs <= PROBE_MAX_PER_SEC,
        "stale samples sent {stale_reqs} probes in 936 ms"
    );
}
