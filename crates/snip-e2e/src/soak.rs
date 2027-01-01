//! The soak test's verdict: from one sample of Core's resources a minute,
//! whether anything grows. Pure, so it runs in `xtask check`; the sampling itself is
//! [`crate::sys::sample_process`].

/// One minute's snapshot of a process's resources.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Sample {
    /// Minutes since the soak started.
    pub minute: u32,
    /// Private bytes (commit charge).
    pub private_bytes: u64,
    /// Open kernel handles.
    pub handles: u32,
    /// USER (window manager) objects.
    pub user_objects: u32,
    /// GDI objects.
    pub gdi_objects: u32,
    /// Threads.
    pub threads: u32,
    /// CPU time so far, user and kernel, in milliseconds.
    pub cpu_ms: u64,
    /// A cycle of the active soak ran (in part) since the previous sample: the gap up to
    /// this sample is not idle.
    pub cycle: bool,
}

/// What a soak's samples show.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Verdict {
    /// Least-squares growth of private bytes, per hour, after the warm-up hour.
    pub memory_slope_bytes_per_hour: f64,
    /// Least-squares growth of the handle count, per hour, after the warm-up hour.
    pub handle_slope_per_hour: f64,
    /// Least-squares growth of USER objects, per hour, after the warm-up hour.
    pub user_object_slope_per_hour: f64,
    /// Least-squares growth of GDI objects, per hour, after the warm-up hour.
    pub gdi_object_slope_per_hour: f64,
    /// CPU use between samples, in percent of one core: the median over the gaps after
    /// the warm-up hour in which no cycle ran ([`Sample::cycle`]).
    pub idle_cpu_percent: f64,
    /// Cycles whose capture, copy or check failed.
    pub failed_cycles: u32,
    /// Times `Request::Status` reported the keyboard hook gone.
    pub hook_lost: u32,
}

/// Samples before this minute are the warm-up: caches fill and nothing counts.
pub(crate) const WARM_UP_MINUTES: u32 = 60;
/// Limit on memory growth: 1 MB in 72 hours.
pub(crate) const MAX_MEMORY_SLOPE_BYTES_PER_HOUR: f64 = 14_000.0;
/// Limit on handle growth, and on USER and GDI object growth: under 4 in 72 hours.
pub(crate) const MAX_OBJECT_SLOPE_PER_HOUR: f64 = 0.05;
/// Limit on idle CPU use, in percent of one core.
pub(crate) const MAX_IDLE_CPU_PERCENT: f64 = 0.1;

/// The verdict on `samples` (in minute order), with the cycles that failed and the times
/// the hook was lost. With fewer than two samples after the warm-up hour the slopes and the
/// CPU figure are NaN, which [`passes`] rejects.
pub fn analyse(samples: &[Sample], cycles_failed: u32, hook_lost: u32) -> Verdict {
    let kept: Vec<&Sample> = samples
        .iter()
        .filter(|s| s.minute >= WARM_UP_MINUTES)
        .collect();
    let hours: Vec<f64> = kept.iter().map(|s| f64::from(s.minute) / 60.0).collect();
    let slope_of = |figure: fn(&Sample) -> f64| {
        let values: Vec<f64> = kept.iter().map(|s| figure(s)).collect();
        slope(&hours, &values)
    };
    let cpu_percent: Vec<f64> = kept
        .windows(2)
        .filter_map(|pair| {
            let [a, b] = pair else { return None };
            if b.cycle {
                return None;
            }
            let minutes = b.minute.checked_sub(a.minute).filter(|&m| m > 0)?;
            let ms = b.cpu_ms.saturating_sub(a.cpu_ms) as f64;
            Some(ms / (f64::from(minutes) * 60_000.0) * 100.0)
        })
        .collect();
    Verdict {
        memory_slope_bytes_per_hour: slope_of(|s| s.private_bytes as f64),
        handle_slope_per_hour: slope_of(|s| f64::from(s.handles)),
        user_object_slope_per_hour: slope_of(|s| f64::from(s.user_objects)),
        gdi_object_slope_per_hour: slope_of(|s| f64::from(s.gdi_objects)),
        idle_cpu_percent: crate::median_p95(&cpu_percent).map_or(f64::NAN, |(median, _)| median),
        failed_cycles: cycles_failed,
        hook_lost,
    }
}

/// True when nothing grows, Core idles, every cycle worked and the hook never went away.
/// A NaN figure (too few samples) fails.
pub fn passes(v: &Verdict) -> bool {
    v.memory_slope_bytes_per_hour < MAX_MEMORY_SLOPE_BYTES_PER_HOUR
        && v.handle_slope_per_hour < MAX_OBJECT_SLOPE_PER_HOUR
        && v.user_object_slope_per_hour < MAX_OBJECT_SLOPE_PER_HOUR
        && v.gdi_object_slope_per_hour < MAX_OBJECT_SLOPE_PER_HOUR
        && v.idle_cpu_percent < MAX_IDLE_CPU_PERCENT
        && v.failed_cycles == 0
        && v.hook_lost == 0
}

/// A soak's result, as its summary states it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// [`passes`].
    Pass,
    /// A cycle failed, the hook went away, or a figure is over its limit.
    Fail,
    /// Nothing failed, but too few samples came after the warm-up hour to judge growth or
    /// idle CPU (a run shorter than about an hour and a half).
    TooShort,
}

impl Outcome {
    /// The word the summary's `Verdict:` line uses.
    pub fn word(self) -> &'static str {
        match self {
            Outcome::Pass => "PASS",
            Outcome::Fail => "FAIL",
            Outcome::TooShort => "TOO SHORT TO JUDGE",
        }
    }
}

/// The outcome of `v`: a failed cycle or a lost hook fails whatever the length; otherwise a
/// NaN figure (too few samples) is [`Outcome::TooShort`].
pub fn judge(v: &Verdict) -> Outcome {
    let figures = [
        v.memory_slope_bytes_per_hour,
        v.handle_slope_per_hour,
        v.user_object_slope_per_hour,
        v.gdi_object_slope_per_hour,
        v.idle_cpu_percent,
    ];
    if v.failed_cycles > 0 || v.hook_lost > 0 {
        Outcome::Fail
    } else if figures.iter().any(|f| f.is_nan()) {
        Outcome::TooShort
    } else if passes(v) {
        Outcome::Pass
    } else {
        Outcome::Fail
    }
}

/// The CSV file's first line.
pub const CSV_HEADER: &str =
    "process,minute,private_bytes,handles,user_objects,gdi_objects,threads,cpu_ms,cycle";

/// One CSV line: `process` (`facet`, `facet-video`, `facet-ui`) and its sample.
pub fn csv_line(process: &str, s: &Sample) -> String {
    format!(
        "{process},{},{},{},{},{},{},{},{}",
        s.minute,
        s.private_bytes,
        s.handles,
        s.user_objects,
        s.gdi_objects,
        s.threads,
        s.cpu_ms,
        u8::from(s.cycle)
    )
}

/// The summary written beside the CSV: what ran, each figure against its limit, the
/// `notes` (one line each: failed cycles, leftovers, a sample that could not be taken), and
/// the `Verdict:` line last.
pub fn summary(what: &str, samples: usize, v: &Verdict, notes: &[String]) -> String {
    let mut out = format!("# Soak: {what}\n\n");
    out.push_str(&format!(
        "Samples of Core: {samples}; the first {WARM_UP_MINUTES} minutes are the warm-up and \
         do not count.\n\n"
    ));
    let rows = [
        (
            "Memory growth (bytes/hour)",
            v.memory_slope_bytes_per_hour,
            MAX_MEMORY_SLOPE_BYTES_PER_HOUR,
        ),
        (
            "Handle growth (/hour)",
            v.handle_slope_per_hour,
            MAX_OBJECT_SLOPE_PER_HOUR,
        ),
        (
            "USER object growth (/hour)",
            v.user_object_slope_per_hour,
            MAX_OBJECT_SLOPE_PER_HOUR,
        ),
        (
            "GDI object growth (/hour)",
            v.gdi_object_slope_per_hour,
            MAX_OBJECT_SLOPE_PER_HOUR,
        ),
        (
            "Idle CPU (% of one core, median)",
            v.idle_cpu_percent,
            MAX_IDLE_CPU_PERCENT,
        ),
    ];
    out.push_str("| Figure | Value | Limit |\n|---|---|---|\n");
    for (name, value, limit) in rows {
        let shown = if value.is_nan() {
            "n/a".to_owned()
        } else {
            format!("{value:.3}")
        };
        out.push_str(&format!("| {name} | {shown} | < {limit} |\n"));
    }
    out.push_str(&format!(
        "| Failed cycles | {} | 0 |\n| Hook lost | {} | 0 |\n",
        v.failed_cycles, v.hook_lost
    ));
    if !notes.is_empty() {
        out.push_str("\nNotes:\n");
        for n in notes {
            out.push_str(&format!("- {n}\n"));
        }
    }
    out.push_str(&format!("\nVerdict: {}\n", judge(v).word()));
    out
}

/// The least-squares slope of `y` over `x`; NaN with fewer than two distinct `x`.
fn slope(x: &[f64], y: &[f64]) -> f64 {
    if x.len() < 2 || x.len() != y.len() {
        return f64::NAN;
    }
    let n = x.len() as f64;
    let mean_x = x.iter().sum::<f64>() / n;
    let mean_y = y.iter().sum::<f64>() / n;
    let (num, den) = x.iter().zip(y).fold((0.0, 0.0), |(num, den), (xi, yi)| {
        let dx = xi - mean_x;
        (num + dx * (yi - mean_y), den + dx * dx)
    });
    if den > 0.0 { num / den } else { f64::NAN }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: Sample = Sample {
        minute: 0,
        private_bytes: 40_000_000,
        handles: 400,
        user_objects: 60,
        gdi_objects: 30,
        threads: 20,
        cpu_ms: 0,
        cycle: false,
    };

    /// 300 samples, one a minute, from `f(minute)`; CPU time grows 20 ms a minute (0.033 %).
    fn run(f: impl Fn(u32, Sample) -> Sample) -> Vec<Sample> {
        (0..300)
            .map(|m| {
                f(
                    m,
                    Sample {
                        minute: m,
                        cpu_ms: u64::from(m) * 20,
                        ..BASE
                    },
                )
            })
            .collect()
    }

    #[test]
    fn flat_samples_pass() {
        let v = analyse(&run(|_, s| s), 0, 0);
        assert_eq!(v.memory_slope_bytes_per_hour, 0.0);
        assert_eq!(v.handle_slope_per_hour, 0.0);
        assert_eq!(v.user_object_slope_per_hour, 0.0);
        assert_eq!(v.gdi_object_slope_per_hour, 0.0);
        assert!((v.idle_cpu_percent - 20.0 / 60_000.0 * 100.0).abs() < 1e-9);
        assert!(passes(&v), "{v:?}");
    }

    #[test]
    fn steady_leak_fails() {
        let v = analyse(
            &run(|m, s| Sample {
                private_bytes: s.private_bytes + u64::from(m) * 100_000 / 60,
                ..s
            }),
            0,
            0,
        );
        assert!(
            (v.memory_slope_bytes_per_hour - 100_000.0).abs() < 100.0,
            "{v:?}"
        );
        assert!(!passes(&v));
    }

    #[test]
    fn warm_up_hour_is_ignored() {
        let v = analyse(
            &run(|m, s| Sample {
                private_bytes: s.private_bytes + u64::from(m.min(WARM_UP_MINUTES)) * 500_000,
                handles: s.handles + m.min(WARM_UP_MINUTES),
                ..s
            }),
            0,
            0,
        );
        assert_eq!(v.memory_slope_bytes_per_hour, 0.0);
        assert!(passes(&v), "{v:?}");
    }

    // The s6-soak report's concern 1: with a cycle in most gaps, a plain median of every
    // gap would be the cycles' CPU use.
    #[test]
    fn cycle_minutes_do_not_count_as_idle() {
        let mut cpu = 0;
        let samples: Vec<Sample> = (0..300)
            .map(|m| {
                let cycle = m % 3 != 0;
                cpu += if cycle { 6_000 } else { 20 };
                Sample {
                    minute: m,
                    cpu_ms: cpu,
                    cycle,
                    ..BASE
                }
            })
            .collect();
        let v = analyse(&samples, 0, 0);
        assert!(
            (v.idle_cpu_percent - 20.0 / 60_000.0 * 100.0).abs() < 1e-9,
            "{v:?}"
        );
        assert!(passes(&v), "{v:?}");
    }

    #[test]
    fn handle_leak_fails() {
        let v = analyse(
            &run(|m, s| Sample {
                handles: s.handles + m / 60,
                ..s
            }),
            0,
            0,
        );
        assert!((v.handle_slope_per_hour - 1.0).abs() < 0.2, "{v:?}");
        assert!(!passes(&v));
    }

    #[test]
    fn csv_line_has_every_figure_in_header_order() {
        let s = Sample {
            minute: 7,
            cpu_ms: 1234,
            cycle: true,
            ..BASE
        };
        assert_eq!(
            csv_line("facet", &s),
            "facet,7,40000000,400,60,30,20,1234,1"
        );
        assert_eq!(
            CSV_HEADER.split(',').count(),
            csv_line("facet", &s).split(',').count()
        );
    }

    #[test]
    fn summary_ends_with_the_verdict() {
        let pass = analyse(&run(|_, s| s), 0, 0);
        assert!(summary("active", 300, &pass, &[]).ends_with("Verdict: PASS\n"));
        // Fifteen minutes: nothing after the warm-up hour.
        let short: Vec<Sample> = run(|_, s| s).into_iter().take(15).collect();
        let v = analyse(&short, 0, 0);
        assert_eq!(judge(&v), Outcome::TooShort);
        let text = summary("smoke", 15, &v, &["one note".to_owned()]);
        assert!(text.contains("| n/a |"), "{text}");
        assert!(text.contains("- one note\n"), "{text}");
        assert!(text.ends_with("Verdict: TOO SHORT TO JUDGE\n"), "{text}");
        // A failed cycle fails even a short run.
        assert_eq!(judge(&analyse(&short, 1, 0)), Outcome::Fail);
        assert_eq!(judge(&analyse(&short, 0, 1)), Outcome::Fail);
    }
}
