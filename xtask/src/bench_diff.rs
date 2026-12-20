//! `cargo xtask bench-diff <base> <new> [--fail-pct <N>]`: compares two `cargo xtask bench`
//! text reports and prints median/p95 latency and idle memory/CPU deltas.

use std::fmt::Write as _;

const USAGE: &str = "usage: cargo xtask bench-diff <base> <new> [--fail-pct <N>]";

/// Latency summary parsed from a benchmark metric line.
#[derive(Debug, Clone, PartialEq)]
pub struct Latency {
    /// Median latency in milliseconds.
    pub median: f64,
    /// 95th-percentile latency in milliseconds.
    pub p95: f64,
    /// Number of samples.
    pub n: u32,
    /// Missed triggers, present on `key_to_overlay_ms`.
    pub missed: Option<u32>,
}

/// Idle summary parsed from an `idle_private_mb` line.
#[derive(Debug, Clone, PartialEq)]
pub struct Idle {
    /// First-minute private working memory in MiB.
    pub first_mb: f64,
    /// Last-minute private working memory in MiB.
    pub last_mb: f64,
    /// Total CPU time used during the idle period, in milliseconds.
    pub cpu_ms_total: f64,
    /// Length of the idle sampling period, in minutes.
    pub minutes: u32,
}

/// Parsed fields of a `cargo xtask bench` report.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Report {
    /// Process priority recorded on the header line (e.g. `Normal`).
    pub priority: Option<String>,
    /// Tool measured (`snip` or `snipping-tool`).
    pub tool: Option<String>,
    /// Number of benchmark runs.
    pub runs: Option<u32>,
    /// Inter-run gap in seconds, when recorded.
    pub gap_s: Option<u32>,
    /// `key_to_overlay_ms` summary.
    pub key_to_overlay: Option<Latency>,
    /// `confirm_to_clipboard_ms` summary.
    pub confirm_to_clipboard: Option<Latency>,
    /// Win+Shift+C to the picker bar.
    pub key_to_picker: Option<Latency>,
    /// Ctrl+T to a composed pin.
    pub confirm_to_pin: Option<Latency>,
    /// Idle memory and CPU summary.
    pub idle: Option<Idle>,
}

/// One compared metric row in the diff table.
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    /// Metric label shown in the table.
    pub metric: &'static str,
    /// Display unit (`ms` or `MB`).
    pub unit: &'static str,
    /// Baseline value.
    pub base: f64,
    /// New value.
    pub new: f64,
    /// `new - base`.
    pub delta: f64,
    /// `((new - base) / base) * 100.0`, or `None` when `base == 0.0 && new != 0.0`.
    pub delta_pct: Option<f64>,
}

/// Parses a `cargo xtask bench` report from text.
pub fn parse_report(text: &str) -> Result<Report, String> {
    let mut report = Report::default();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with("priority=") {
            report.priority = find_field(line, "priority").map(str::to_owned);
        } else if line.starts_with("tool=") {
            report.tool = find_field(line, "tool").map(str::to_owned);
            report.runs = parse_opt_u32(line, "runs")?;
            report.gap_s = parse_opt_u32(line, "gap_s")?;
        } else if let Some(rest) = line.strip_prefix("key_to_overlay_ms ") {
            report.key_to_overlay = parse_latency("key_to_overlay_ms", rest)?;
        } else if let Some(rest) = line.strip_prefix("confirm_to_clipboard_ms ") {
            report.confirm_to_clipboard = parse_latency("confirm_to_clipboard_ms", rest)?;
        } else if let Some(rest) = line.strip_prefix("key_to_picker_ms ") {
            report.key_to_picker = parse_latency("key_to_picker_ms", rest)?;
        } else if let Some(rest) = line.strip_prefix("confirm_to_pin_ms ") {
            report.confirm_to_pin = parse_latency("confirm_to_pin_ms", rest)?;
        } else if let Some(rest) = line.strip_prefix("idle_private_mb ") {
            report.idle = Some(parse_idle(rest)?);
        }
    }
    if report.key_to_overlay.is_none()
        && report.confirm_to_clipboard.is_none()
        && report.key_to_picker.is_none()
        && report.confirm_to_pin.is_none()
        && report.idle.is_none()
    {
        return Err("no benchmark metrics found in report".to_owned());
    }
    Ok(report)
}

/// Builds comparison rows for every metric present in both `base` and `new`.
pub fn compare(base: &Report, new: &Report) -> Vec<Row> {
    let mut rows = Vec::new();
    // A shared idle sample does not make two different scenarios comparable.
    if base.key_to_picker.is_some() != new.key_to_picker.is_some()
        || base.confirm_to_pin.is_some() != new.confirm_to_pin.is_some()
    {
        return rows;
    }
    for (before, after, median, p95) in [
        (
            &base.key_to_overlay,
            &new.key_to_overlay,
            "key_to_overlay median",
            "key_to_overlay p95",
        ),
        (
            &base.confirm_to_clipboard,
            &new.confirm_to_clipboard,
            "confirm_to_clipboard median",
            "confirm_to_clipboard p95",
        ),
        (
            &base.key_to_picker,
            &new.key_to_picker,
            "key_to_picker median",
            "key_to_picker p95",
        ),
        (
            &base.confirm_to_pin,
            &new.confirm_to_pin,
            "confirm_to_pin median",
            "confirm_to_pin p95",
        ),
    ] {
        if let (Some(b), Some(n)) = (before, after) {
            rows.push(make_row(median, "ms", b.median, n.median));
            rows.push(make_row(p95, "ms", b.p95, n.p95));
        }
    }
    if let (Some(b), Some(n)) = (&base.idle, &new.idle) {
        rows.push(make_row("idle_private first", "MB", b.first_mb, n.first_mb));
        rows.push(make_row("idle_private last", "MB", b.last_mb, n.last_mb));
        rows.push(make_row(
            "idle_cpu_ms_total",
            "ms",
            b.cpu_ms_total,
            n.cpu_ms_total,
        ));
    }
    rows
}

/// Returns rows whose percentage increase exceeds `max_pct`.
pub fn regressions(rows: &[Row], max_pct: f64) -> Vec<&Row> {
    rows.iter()
        .filter(|row| row.delta_pct.is_some_and(|pct| pct > max_pct))
        .collect()
}

/// Formats `rows` as an aligned plain-text comparison table.
pub fn format_table(base: &Report, new: &Report, rows: &[Row]) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "{:<28} {:>12} {:>12} {:>12} {:>10}",
        "Metric", "Base", "New", "Delta", "Delta %"
    );
    let _ = writeln!(
        out,
        "{:-<28} {:-<12} {:-<12} {:-<12} {:-<10}",
        "", "", "", "", ""
    );
    for row in rows {
        let base_s = format!("{:.2} {}", row.base, row.unit);
        let new_s = format!("{:.2} {}", row.new, row.unit);
        let delta_s = format!("{:+.2} {}", row.delta, row.unit);
        let pct_s = match row.delta_pct {
            Some(p) => format!("{p:+.1}%"),
            None => "n/a".to_owned(),
        };
        let _ = writeln!(
            out,
            "{:<28} {:>12} {:>12} {:>12} {:>10}",
            row.metric, base_s, new_s, delta_s, pct_s
        );
    }

    if let (Some(b), Some(n)) = (&base.key_to_overlay, &new.key_to_overlay)
        && (b.missed.unwrap_or(0) > 0 || n.missed.unwrap_or(0) > 0)
    {
        let _ = writeln!(
            out,
            "note: missed triggers {} -> {}",
            b.missed.unwrap_or(0),
            n.missed.unwrap_or(0)
        );
    }
    if let (Some(b), Some(n)) = (&base.idle, &new.idle)
        && b.minutes != n.minutes
    {
        let _ = writeln!(
            out,
            "note: idle duration differs ({} min vs {} min)",
            b.minutes, n.minutes
        );
    }
    out
}

/// Runs `cargo xtask bench-diff <base> <new> [--fail-pct <N>]`.
pub fn run(args: &[String]) -> Result<(), String> {
    let mut positional: Vec<&str> = Vec::new();
    let mut fail_pct: Option<f64> = None;

    let mut it = args.iter();
    while let Some(arg) = it.next() {
        if arg == "--fail-pct" {
            let raw = it
                .next()
                .ok_or_else(|| format!("--fail-pct needs a number\n{USAGE}"))?;
            let value: f64 = raw
                .parse()
                .ok()
                .filter(|v: &f64| v.is_finite() && *v >= 0.0)
                .ok_or_else(|| format!("--fail-pct takes a non-negative number, got `{raw}`"))?;
            fail_pct = Some(value);
        } else if arg.starts_with("--") {
            return Err(format!("unknown flag `{arg}`\n{USAGE}"));
        } else {
            positional.push(arg);
        }
    }

    let [base_path, new_path] = positional.as_slice() else {
        return Err(USAGE.to_owned());
    };

    let base_text = std::fs::read_to_string(base_path)
        .map_err(|e| format!("cannot read `{base_path}`: {e}"))?;
    let new_text =
        std::fs::read_to_string(new_path).map_err(|e| format!("cannot read `{new_path}`: {e}"))?;
    let base = parse_report(&base_text).map_err(|e| format!("`{base_path}`: {e}"))?;
    let new = parse_report(&new_text).map_err(|e| format!("`{new_path}`: {e}"))?;

    let rows = compare(&base, &new);
    if rows.is_empty() {
        return Err("no overlapping metrics between the two reports".to_owned());
    }
    print!("{}", format_table(&base, &new, &rows));

    if let Some(limit) = fail_pct {
        let exceeded = regressions(&rows, limit);
        if !exceeded.is_empty() {
            let names: Vec<String> = exceeded
                .iter()
                .map(|r| {
                    format!(
                        "{} ({:+.1}%)",
                        r.metric,
                        r.delta_pct.unwrap_or(f64::INFINITY)
                    )
                })
                .collect();
            return Err(format!(
                "regression exceeds --fail-pct {limit:.1}%: {}",
                names.join(", ")
            ));
        }
    }
    Ok(())
}

fn make_row(metric: &'static str, unit: &'static str, base: f64, new: f64) -> Row {
    let delta = new - base;
    let delta_pct = if base > 0.0 {
        Some((delta / base) * 100.0)
    } else if new == 0.0 {
        Some(0.0)
    } else {
        None
    };
    Row {
        metric,
        unit,
        base,
        new,
        delta,
        delta_pct,
    }
}

fn find_field<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    for token in line.split_whitespace() {
        if let Some((k, v)) = token.split_once('=')
            && k == key
        {
            return Some(v);
        }
    }
    None
}

fn parse_req_f64(line: &str, key: &str, ctx: &str) -> Result<f64, String> {
    let raw = find_field(line, key).ok_or_else(|| format!("{ctx}: missing `{key}`"))?;
    raw.parse::<f64>()
        .ok()
        .filter(|v| v.is_finite())
        .ok_or_else(|| format!("{ctx}: invalid `{key}` value `{raw}`"))
}

fn parse_req_u32(line: &str, key: &str, ctx: &str) -> Result<u32, String> {
    let raw = find_field(line, key).ok_or_else(|| format!("{ctx}: missing `{key}`"))?;
    raw.parse::<u32>()
        .map_err(|_| format!("{ctx}: invalid `{key}` value `{raw}`"))
}

fn parse_opt_u32(line: &str, key: &str) -> Result<Option<u32>, String> {
    match find_field(line, key) {
        None => Ok(None),
        Some(raw) => raw
            .parse::<u32>()
            .map(Some)
            .map_err(|_| format!("invalid `{key}` value `{raw}`")),
    }
}

fn parse_latency(name: &str, rest: &str) -> Result<Option<Latency>, String> {
    if rest.starts_with("no values") {
        return Ok(None);
    }
    Ok(Some(Latency {
        median: parse_req_f64(rest, "median", name)?,
        p95: parse_req_f64(rest, "p95", name)?,
        n: parse_req_u32(rest, "n", name)?,
        missed: parse_opt_u32(rest, "missed")?,
    }))
}

fn parse_idle(rest: &str) -> Result<Idle, String> {
    Ok(Idle {
        first_mb: parse_req_f64(rest, "first", "idle_private_mb")?,
        last_mb: parse_req_f64(rest, "last", "idle_private_mb")?,
        cpu_ms_total: parse_req_f64(rest, "idle_cpu_ms_total", "idle_private_mb")?,
        minutes: parse_req_u32(rest, "minutes", "idle_private_mb")?,
    })
}
