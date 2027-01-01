//! `cargo xtask uselog [--since <YYYY-MM-DD>] [--log <file or folder>]`: reads the logs the
//! installed Facet writes while the user really uses it (`%LOCALAPPDATA%\Facet\logs`, the
//! Core and helper run files) and prints the real-use tables of
//! the 2026-12-11 audit: the open's steps by time since the previous capture, which step
//! the foreground switch landed in, how long Win+Shift was held before the letter, the
//! Windows notification's wait, the toast's hold-timer warnings and the clip window's open.
//! Read only: it starts nothing and writes nothing.
//!
//! These are the user's own presses at Normal priority, so unlike an agent's bench run they
//! count; they are also one PC and whatever builds ran on those days.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

const USAGE: &str = "usage: cargo xtask uselog [--since <YYYY-MM-DD>] [--log <file or folder>]";

/// Where an open's foreground switch happened.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Activated {
    InShow,
    OnHelper,
    InTakeForeground,
}

/// Where the overlay took focus, as recorded on the step line.
fn activation_path(line: &str) -> Option<Activated> {
    match (
        word(line, "activated_in_show"),
        word(line, "foreground_on_helper"),
    ) {
        (Some("true"), _) => Some(Activated::InShow),
        (Some(_), Some("true")) => Some(Activated::OnHelper),
        (Some(_), _) => Some(Activated::InTakeForeground),
        (None, _) => None,
    }
}

/// The duplication sessions made at the prefix live this long (`snip-core`'s `warm::LIFE`):
/// a prefix older than this cannot be the one a trigger used.
const PREFIX_LIFE_MS: f64 = 2000.0;

/// `uselog ...`: reads the files and prints the report.
pub fn run(args: &[String]) -> Result<(), String> {
    let (mut since, mut log) = (None, None);
    let mut it = args.iter();
    while let Some(flag) = it.next() {
        let value = it
            .next()
            .ok_or_else(|| format!("{flag} needs a value\n{USAGE}"))?;
        match flag.as_str() {
            "--since" => {
                if !is_date(value) {
                    return Err(format!("--since takes a date like 2026-12-10\n{USAGE}"));
                }
                since = Some(value.clone());
            }
            "--log" => log = Some(PathBuf::from(value)),
            _ => return Err(USAGE.to_owned()),
        }
    }
    let log = match log {
        Some(l) => l,
        None => std::env::var_os("LOCALAPPDATA")
            .map(|d| Path::new(&d).join(r"Facet\logs"))
            .ok_or("LOCALAPPDATA is not set; pass --log")?,
    };
    let (core, helper) = read_logs(&log)?;
    if core.is_empty() && helper.is_empty() {
        return Err(format!("no Facet log files in {}", log.display()));
    }
    print!("{}", report(&core, &helper, since.as_deref()));
    Ok(())
}

/// The texts of Core's and the helper's log files under `path` (one file, or every file of a
/// folder), oldest first.
fn read_logs(path: &Path) -> Result<(Vec<String>, Vec<String>), String> {
    let mut files: Vec<PathBuf> = if path.is_dir() {
        std::fs::read_dir(path)
            .map_err(|e| format!("cannot read {}: {e}", path.display()))?
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "log"))
            .collect()
    } else {
        vec![path.to_path_buf()]
    };
    files.sort_by(|a, b| snip_win::run_log::compare_files(a, b));
    let (mut core, mut helper) = (Vec::new(), Vec::new());
    for f in files {
        let name = f
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let into = if snip_win::run_log::Role::Helper.matches(&name) {
            &mut helper
        } else if snip_win::run_log::Role::Core.matches(&name) {
            &mut core
        } else {
            continue;
        };
        let bytes = std::fs::read(&f).map_err(|e| format!("cannot read {}: {e}", f.display()))?;
        into.push(String::from_utf8_lossy(&bytes).into_owned());
    }
    Ok((core, helper))
}

fn is_date(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 10
        && b.iter().enumerate().all(|(i, c)| {
            if i == 4 || i == 7 {
                *c == b'-'
            } else {
                c.is_ascii_digit()
            }
        })
}

/// One overlay open: its steps (`overlay: shown, step by step`) and what the capture line
/// after it adds.
#[derive(Default)]
struct Open {
    /// Time since the previous trigger, including deferred and incomplete opens.
    gap_s: Option<f64>,
    focused: bool,
    shown_ms: f64,
    steps: [Option<f64>; STEPS.len()],
    /// Where the foreground switch happened.
    path: Option<Activated>,
    /// Win+Shift held before the letter, when the prefix made the sessions this open used.
    prefix_lead_ms: Option<f64>,
}

/// The step fields, in the order they run, with their column names.
const STEPS: [(&str, &str); 7] = [
    ("setup_ms", "setup"),
    ("show_windows_ms", "show_windows"),
    ("take_foreground_ms", "take_fg"),
    ("paint_ms", "paint"),
    ("present_ms", "present"),
    ("first_frame_ms", "first_frame"),
    ("total_ms", "total"),
];
const TAKE_FG: usize = 2;

/// The report over Core's log texts and the helper's, each list oldest first; lines dated
/// before `since` are left out.
pub fn report(core: &[String], helper: &[String], since: Option<&str>) -> String {
    let keep = |l: &&str| since.is_none_or(|s| l.get(..10).is_some_and(|d| d >= s));
    let mut opens: Vec<Open> = Vec::new();
    let mut prefix_made = Vec::new();
    let mut prefix_at: Option<f64>;
    let mut first_day: Option<String> = None;
    let mut last_day = String::new();
    let (mut waited, mut after_clip, mut busy_first) = (Vec::new(), Vec::new(), 0usize);
    let (mut toast_gaps, mut toast_frames, mut hold_warnings) = (Vec::new(), Vec::new(), 0usize);
    let (mut deferred, mut missing) = (0, 0);
    for text in core {
        prefix_at = None;
        let mut hidden = None;
        let mut previous_trigger = None;
        // A pending step line, with its capture's span (`capture{id=3}`).
        let mut steps: Option<(String, [Option<f64>; STEPS.len()], Option<Activated>)> = None;
        for line in text.lines() {
            if line == "[... earlier log entries omitted ...]" {
                previous_trigger = None;
                steps = None;
                prefix_at = None;
                hidden = None;
                continue;
            }
            if !keep(&line) {
                continue;
            }
            let Some(t) = seconds(line) else { continue };
            if let Some(day) = line.get(..10) {
                first_day.get_or_insert_with(|| day.to_owned());
                day.clone_into(&mut last_day);
            }
            if line.contains("warm-up: duplication sessions made ahead") {
                let made = number(line, "made_ms").unwrap_or(0.0);
                prefix_made.push(made);
                prefix_at = Some(t - made / 1000.0);
            } else if line.contains("overlay: shown, step by step") {
                steps = Some((
                    span(line),
                    STEPS.map(|(k, _)| number(line, k)),
                    activation_path(line),
                ));
            } else if line.contains("overlay: keeping windows hidden") {
                hidden = Some(span(line));
            } else if line.contains("capture: overlay shown")
                || line.contains("capture: overlay prepared")
            {
                let id = span(line);
                let was_hidden = hidden.take().is_some_and(|s| s == id);
                let shown_ms = number(line, "shown_ms").filter(|ms| ms.is_finite() && *ms >= 0.0);
                let trigger = shown_ms.map(|ms| t - ms / 1000.0);
                let gap_s = trigger
                    .zip(previous_trigger)
                    .map(|(now, before)| now - before);
                previous_trigger = trigger;
                let prefix = prefix_at.take();
                let paired = steps.take().filter(|(s, _, _)| *s == id);
                if was_hidden
                    || word(line, "deferred") == Some("true")
                    || line.contains("capture: overlay prepared")
                {
                    deferred += 1;
                    continue;
                }
                let (Some(shown_ms), Some(trigger_s), Some((_, steps, path))) =
                    (shown_ms, trigger, paired)
                else {
                    missing += 1;
                    continue;
                };
                let warm = number(line, "warm_sessions").is_some_and(|n| n > 0.0);
                let prefix_lead_ms = prefix
                    .map(|p| (trigger_s - p) * 1000.0)
                    .filter(|&lead| warm && lead > 0.0 && lead <= PREFIX_LIFE_MS);
                opens.push(Open {
                    gap_s,
                    focused: line.contains("activation=Focused"),
                    shown_ms,
                    steps,
                    path,
                    prefix_lead_ms,
                });
            } else if line.contains("notification: shown") {
                waited.extend(number(line, "waited_ms"));
                after_clip.extend(number(line, "after_clipboard_ms"));
                // 5 is QUNS_ACCEPTS_NOTIFICATIONS; anything else made the notifier wait.
                if number(line, "state_first").is_some_and(|s| s != 5.0) {
                    busy_first += 1;
                }
            } else if line.contains("transient animation") && line.contains("what=\"toast\"") {
                toast_gaps.extend(number(line, "longest_gap_ms"));
                toast_frames.extend(number(line, "frames"));
            } else if line.contains("the toast's hold timer did not wake the loop") {
                hold_warnings += 1;
            }
        }
    }

    let mut out = String::new();
    let _ = writeln!(
        out,
        "uselog: {} opens from {} to {} (real use, Normal priority; one PC)",
        opens.len() + deferred + missing,
        first_day.as_deref().unwrap_or("-"),
        if last_day.is_empty() { "-" } else { &last_day },
    );
    let _ = writeln!(
        out,
        "normal={} deferred={deferred} missing_steps={missing}",
        opens.len()
    );
    let shown: Vec<f64> = opens.iter().map(|o| o.shown_ms).collect();
    let _ = writeln!(
        out,
        "key to overlay shown (shown_ms): p50={} p90={} p95={} max={} n={}",
        fmt(pct(&shown, 0.50)),
        fmt(pct(&shown, 0.90)),
        fmt(pct(&shown, 0.95)),
        fmt(pct(&shown, 1.0)),
        shown.len()
    );

    // The steps by time since the previous capture.
    let _ = writeln!(
        out,
        "\nopen steps by gap since the previous capture, ms p50/p90/max"
    );
    let mut header = format!("{:<10} {:>4}", "gap", "n");
    for (_, name) in STEPS {
        let _ = write!(header, " {name:>18}");
    }
    let _ = writeln!(out, "{header}");
    let buckets: [(&str, f64, f64); 5] = [
        ("<15s", 0.0, 15.0),
        ("15s-2m", 15.0, 120.0),
        ("2m-10m", 120.0, 600.0),
        (">10m", 600.0, f64::INFINITY),
        ("all", f64::NEG_INFINITY, f64::INFINITY),
    ];
    for (name, lo, hi) in buckets {
        let rows: Vec<&Open> = opens
            .iter()
            .filter(|o| name == "all" || o.gap_s.is_some_and(|g| g >= lo && g < hi))
            .collect();
        let mut row = format!("{name:<10} {:>4}", rows.len());
        for i in 0..STEPS.len() {
            let v: Vec<f64> = rows.iter().filter_map(|o| o.steps[i]).collect();
            let _ = write!(row, " {:>18}", triple(&v));
        }
        let _ = writeln!(out, "{row}");
    }

    // Where the foreground switch was paid.
    let _ = writeln!(
        out,
        "\nfocused opens by where the window was activated, ms p50/p90/max"
    );
    let _ = writeln!(
        out,
        "{:<22} {:>4} {:>18} {:>18} {:>18} {:>18}",
        "path", "n", "show_windows", "take_fg", "first_frame", "total"
    );
    let focused: Vec<&Open> = opens.iter().filter(|o| o.focused).collect();
    for (name, path) in [
        ("activated_in_show", Activated::InShow),
        ("activated_on_helper", Activated::OnHelper),
        ("activated_in_take_fg", Activated::InTakeForeground),
    ] {
        let rows: Vec<&&Open> = focused.iter().filter(|o| o.path == Some(path)).collect();
        let col = |i: usize| triple(&rows.iter().filter_map(|o| o.steps[i]).collect::<Vec<_>>());
        let _ = writeln!(
            out,
            "{name:<22} {:>4} {:>18} {:>18} {:>18} {:>18}",
            rows.len(),
            col(1),
            col(TAKE_FG),
            col(5),
            col(6)
        );
    }
    let _ = writeln!(out, "unfocused opens: {}", opens.len() - focused.len());

    // The prefix.
    let leads: Vec<f64> = opens.iter().filter_map(|o| o.prefix_lead_ms).collect();
    let _ = writeln!(
        out,
        "\nWin+Shift held before the letter (prefix lead), ms: min={} p10={} p50={} p90={} \
         max={} n={} (opens without a measured prefix: {})",
        fmt(pct(&leads, 0.0)),
        fmt(pct(&leads, 0.10)),
        fmt(pct(&leads, 0.50)),
        fmt(pct(&leads, 0.90)),
        fmt(pct(&leads, 1.0)),
        leads.len(),
        opens.len() - leads.len()
    );
    let _ = writeln!(
        out,
        "duplication sessions made at the prefix, made_ms: {} n={}",
        triple(&prefix_made),
        prefix_made.len()
    );

    // After the capture.
    let _ = writeln!(
        out,
        "\nnotification: n={} busy_at_first={} waited_ms {} after_clipboard_ms {} (p50/p90/max)",
        waited.len(),
        busy_first,
        triple(&waited),
        triple(&after_clip)
    );
    let _ = writeln!(
        out,
        "toast: n={} hold_timer_warnings={} frames p50={} longest_gap_ms {} (p50/p90/max)",
        toast_frames.len(),
        hold_warnings,
        fmt(pct(&toast_frames, 0.5)),
        triple(&toast_gaps)
    );

    // The clip window (the helper's log).
    let (mut gaps, mut frames, mut opened, mut playable) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let mut each = Vec::new();
    for text in helper {
        for line in text.lines().filter(keep) {
            if line.contains("clip: open traced") {
                let g = number(line, "longest_gap_ms");
                gaps.extend(g);
                frames.extend(number(line, "frames"));
                each.push(format!(
                    "  {} frames={} longest_gap_ms={}",
                    line.get(..19).unwrap_or(""),
                    number(line, "frames").map_or("-".to_owned(), |f| format!("{f:.0}")),
                    fmt(g)
                ));
            } else if line.contains("clip: player opened") {
                opened.extend(number(line, "ms"));
            } else if line.contains("clip: first frame, playable") {
                playable.extend(number(line, "since_stop_ms"));
            }
        }
    }
    let _ = writeln!(
        out,
        "\nclip window opens: n={} longest_gap_ms {} frames {} player_opened_ms {} \
         stop_to_playable_ms {} (p50/p90/max)",
        gaps.len(),
        triple(&gaps),
        triple(&frames),
        triple(&opened),
        triple(&playable)
    );
    for e in each {
        let _ = writeln!(out, "{e}");
    }
    out
}

/// The span a line was logged in (`capture{id=3}`), or empty.
fn span(line: &str) -> String {
    line.find("capture{")
        .and_then(|a| line[a..].find('}').map(|b| line[a..=a + b].to_owned()))
        .unwrap_or_default()
}

/// The number after ` key=` in a line (tracing writes `key=1.25`).
fn number(line: &str, key: &str) -> Option<f64> {
    let at = line.find(&format!(" {key}="))? + key.len() + 2;
    let rest = &line[at..];
    let end = rest.find([' ', ',']).unwrap_or(rest.len());
    rest[..end].parse().ok()
}

/// The word after ` key=` in a line (`activated_in_show=true`).
fn word<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let at = line.find(&format!(" {key}="))? + key.len() + 2;
    let rest = &line[at..];
    Some(&rest[..rest.find([' ', ',']).unwrap_or(rest.len())])
}

fn seconds(line: &str) -> Option<f64> {
    Some(word(line, "utc_ms")?.parse::<u64>().ok()? as f64 / 1000.0)
}

/// The `p` quantile of `v` (nearest rank; 0 is the minimum, 1 the maximum).
fn pct(v: &[f64], p: f64) -> Option<f64> {
    if v.is_empty() {
        return None;
    }
    let mut s = v.to_vec();
    s.sort_by(f64::total_cmp);
    let rank = (p * s.len() as f64).ceil() as usize;
    Some(s[rank.clamp(1, s.len()) - 1])
}

fn fmt(v: Option<f64>) -> String {
    v.map_or("-".to_owned(), |v| format!("{v:.2}"))
}

/// `p50/p90/max` of `v`, or `-`.
fn triple(v: &[f64]) -> String {
    if v.is_empty() {
        return "-".to_owned();
    }
    format!(
        "{}/{}/{}",
        fmt(pct(v, 0.5)),
        fmt(pct(v, 0.9)),
        fmt(pct(v, 1.0))
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const CORE: &str = "\
2026-12-09T23:00:00.000000Z  INFO utc_ms=1796857200000 capture{id=1}: overlay: shown, step by step setup_ms=9.0 show_windows_ms=9.0 take_foreground_ms=9.0 paint_ms=9.0 present_ms=9.0 total_ms=99.0 activation=Focused activated_in_show=false foreground_on_helper=false
2026-12-09T23:00:00.000100Z  INFO utc_ms=1796857200000 capture{id=1}: capture: overlay shown hook_ms=0.03 shown_ms=99.0 warm_sessions=0 activation=Focused
2026-12-10T12:00:00.001000Z  INFO utc_ms=1796904000001 warm-up: duplication sessions made ahead sessions=1 monitors=1 made_ms=1.0
2026-12-10T12:00:00.209000Z  INFO utc_ms=1796904000209 capture{id=2}: overlay: shown, step by step setup_ms=0.7 show_windows_ms=4.4 take_foreground_ms=0.1 paint_ms=1.0 present_ms=0.3 total_ms=6.6 first_frame_ms=6.5 first_frame_early=true activation=Focused activated_in_show=true foreground_on_helper=false
2026-12-10T12:00:00.210000Z  INFO utc_ms=1796904000210 capture{id=2}: capture: overlay shown hook_ms=0.03 shown_ms=10.0 warm_sessions=1 activation=Focused
2026-12-10T12:00:01.000000Z  INFO utc_ms=1796904001000 capture: after confirm read_ms=1.0 copy_ms=2.0
2026-12-10T12:00:01.380000Z  INFO utc_ms=1796904001380 notification: shown capture=2 built_ms=10.0 state_first=2 state=5 waited_ms=360.0 show_ms=6.0 after_clipboard_ms=380.0 bytes=1
2026-12-10T12:00:01.300000Z  INFO utc_ms=1796904001300 transient animation what=\"toast\" frames=61 ms=250.0 longest_gap_ms=4.5
2026-12-10T12:00:02.000000Z  WARN utc_ms=1796904002000 transient: the toast's hold timer did not wake the loop; it leaves now
2026-12-10T12:00:30.012000Z  INFO utc_ms=1796904030012 capture{id=3}: overlay: shown, step by step setup_ms=0.8 show_windows_ms=2.0 take_foreground_ms=6.0 paint_ms=1.2 present_ms=0.5 total_ms=11.0 activation=Focused activated_in_show=false foreground_on_helper=false
2026-12-10T12:00:30.012000Z  INFO utc_ms=1796904030012 capture{id=3}: capture: overlay shown hook_ms=0.03 shown_ms=12.0 warm_sessions=1 activation=Focused
";

    const HELPER: &str = "\
2026-12-10T13:09:00.100000Z  INFO utc_ms=1796908140100 clip: player opened ms=242 ok=true
2026-12-10T13:09:00.110000Z  INFO utc_ms=1796908140110 clip: first frame, playable ms=253 since_stop_ms=370
2026-12-10T13:09:00.400000Z  INFO clip: open traced frames=78 longest_gap_ms=189.5 playable=true
";
}
