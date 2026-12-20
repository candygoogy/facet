//! Tests for `xtask::bench_diff`.

use xtask::bench_diff::{compare, format_table, parse_report, regressions};

const BASE: &str = "\
priority=Normal affinity=0xffff build=26300.10075 time=2026-11-22T23:59:54Z
tool=snip runs=10 monitors=1 gap_s=0
key_to_overlay_ms median=10.00 p95=15.00 n=10 missed=0
confirm_to_clipboard_ms median=2.00 p95=4.00 n=10
idle minute=1 private_mb=60.0 cpu_ms=100.0
idle_private_mb first=60.0 last=60.0 idle_cpu_ms_total=100.0 minutes=1
";

const NEW: &str = "\
priority=Normal affinity=0xffff build=26300.10075 time=2026-11-29T20:45:44Z
tool=snip runs=10 monitors=1 gap_s=0
key_to_overlay_ms median=12.00 p95=15.00 n=10 missed=0
confirm_to_clipboard_ms median=1.80 p95=4.00 n=10
idle minute=1 private_mb=66.0 cpu_ms=90.0
idle_private_mb first=66.0 last=66.0 idle_cpu_ms_total=90.0 minutes=1
";

#[test]
fn parses_and_diffs_real_bench_format_and_checks_fail_threshold() {
    let base = parse_report(BASE).unwrap();
    let new = parse_report(NEW).unwrap();
    let rows = compare(&base, &new);
    assert_eq!(rows.len(), 7);

    // key_to_overlay median rose +20.0%, idle_private rose +10.0%, confirm median fell -10.0%.
    let over_15 = regressions(&rows, 15.0);
    assert_eq!(over_15.len(), 1);
    assert_eq!(over_15[0].metric, "key_to_overlay median");

    let over_25 = regressions(&rows, 25.0);
    assert!(over_25.is_empty());

    let table = format_table(&base, &new, &rows);
    assert!(table.contains("key_to_overlay median"));
    assert!(table.contains("+20.0%"));
    assert!(table.contains("-10.0%"));
}

#[test]
fn rejects_empty_or_non_bench_input() {
    assert!(parse_report("just some random text\n").is_err());
}

#[test]
fn action_timings_compare_only_like_scenarios_even_with_idle_samples() {
    let report = |key: &str, ms: u32| {
        parse_report(&format!("{key}_ms median={ms} p95=12 n=3 missed=0\nidle_private_mb first=60 last=60 idle_cpu_ms_total=10 minutes=1")).unwrap()
    };
    for key in ["key_to_picker", "confirm_to_pin"] {
        let before = report(key, 5);
        let rows = compare(&before, &report(key, 6));
        assert_eq!(rows[0].metric, format!("{key} median"));
        assert_eq!(rows[1].metric, format!("{key} p95"));
        assert_eq!(regressions(&rows, 10.0).len(), 1);
        assert!(compare(&before, &parse_report(BASE).unwrap()).is_empty());
    }
    assert!(compare(&report("key_to_picker", 5), &report("confirm_to_pin", 5)).is_empty());
}
