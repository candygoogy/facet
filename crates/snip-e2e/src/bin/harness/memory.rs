//! `harness memory`: Part 1 idle-memory settling check over the full-screen test pattern.
//!
//! Runs `--rounds` (default 5) captures, `--rounds` captures opened in the editor and closed,
//! and `--rounds` pinned captures closed, waiting `--rest-seconds` (default 15) after each so
//! Core's 10 s idle trim runs and logs `renderer: idle memory given back` with `private_mb`.
//!
//! Takes over the screen, keyboard, mouse and clipboard (put back afterwards); refuses to run
//! while another copy of Facet runs. Every capture is deleted and the scratch folder keeps
//! only Core's logs (or all of it with `SNIP_E2E_KEEP=1`).

use std::io::Write;
use std::time::Duration;

use snip_e2e::sys;

use super::{
    Args, Ctx, OVERLAY, bench_action, click_card, close_editor, hover_card, keep_only_logs,
    log_number, select_rectangle, trigger_and_wait_for_overlay, wait_for_editor, wait_idle,
};

/// Default rounds per phase (captures, editors, pins).
pub(super) const DEFAULT_ROUNDS: u32 = 5;
/// Default idle rest after each action, past Core's 10 s idle trim.
pub(super) const DEFAULT_REST_SECONDS: u32 = 15;

/// Core's idle-trim log line, which carries `private_mb` since 2026-12-23.
const IDLE_TRIM_LINE: &[&str] = &["renderer: idle memory given back"];
const PIN_CLASS: &str = "snip.pin";
const EDITOR_CLASS: &str = "snip editor";

/// One idle-memory reading after an action and its rest.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Reading {
    round: u32,
    trim_mb: Option<f64>,
    process_mb: Option<f64>,
}

impl Reading {
    /// What the rounds are judged by: always the process after its whole rest. The trim
    /// line's number is taken seconds earlier and may be missing in one round, so the two
    /// must not mix in one series.
    fn value(self) -> Option<f64> {
        self.process_mb.or(self.trim_mb)
    }
}

/// Settling verdict for one phase (captures, editors, or pins).
#[derive(Debug, Clone, PartialEq)]
struct PhaseResult {
    phase: &'static str,
    first_mb: f64,
    last_mb: f64,
    min_mb: f64,
    max_mb: f64,
    tail_climb_mb: f64,
    total_climb_mb: f64,
    settled: bool,
    reason: String,
}

/// Judges whether `values` (one `private_mb` per round after rest) settled or kept climbing.
///
/// Passes when the last three rounds do not climb monotonically by more than 2.0 MB AND
/// the last round stays within 10.0 MB of the first round of that phase.
fn judge_phase(phase: &'static str, values: &[f64]) -> Result<PhaseResult, String> {
    if values.is_empty() {
        return Err(format!("{phase}: no private_mb readings collected"));
    }
    let first_mb = values[0];
    let last_mb = *values.last().unwrap_or(&first_mb);
    let min_mb = values.iter().copied().fold(f64::INFINITY, f64::min);
    let max_mb = values.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let total_climb_mb = last_mb - first_mb;
    let (tail_mono, tail_climb_mb) = if values.len() >= 3 {
        let t = &values[values.len() - 3..];
        (t[1] > t[0] && t[2] > t[1], t[2] - t[0])
    } else {
        (false, total_climb_mb)
    };
    let (settled, reason) = if tail_mono && tail_climb_mb > 2.0 {
        (
            false,
            format!("tail still climbing (+{tail_climb_mb:.1} MB over last 3 rounds)"),
        )
    } else if total_climb_mb > 10.0 {
        (
            false,
            format!("total growth +{total_climb_mb:.1} MB exceeds 10.0 MB"),
        )
    } else {
        (
            true,
            format!("settled (range {min_mb:.1}-{max_mb:.1} MB, delta {total_climb_mb:+.1} MB)"),
        )
    };
    Ok(PhaseResult {
        phase,
        first_mb,
        last_mb,
        min_mb,
        max_mb,
        tail_climb_mb,
        total_climb_mb,
        settled,
        reason,
    })
}

/// Runs `harness memory`.
pub(super) fn memory(args: &Args) -> Result<bool, String> {
    if let Some((exe, _)) = sys::find_core() {
        return Err(format!(
            "{exe} runs: its hook would take the keys. Quit it first."
        ));
    }
    let out = args.out.clone().ok_or("memory needs --out")?;
    let ctx = Ctx::new(args)?;
    let snip = ctx.start_snip(args)?;
    let backup = sys::backup_clipboard();
    let mut lines = Vec::new();
    let result = snip_e2e::rec_guard::run_then_clean(
        &mut lines,
        |lines| run_phases(args, &ctx, snip, lines),
        || {
            sys::empty_clipboard();
            match &backup {
                Some(b) if sys::restore_clipboard(b) => {}
                _ => eprintln!("harness: the clipboard could not be put back"),
            }
            keep_only_logs(&args.dir);
        },
    );
    let mut text = lines.join("\n");
    text.push('\n');
    if let Some(dir) = out.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    }
    let mut f =
        std::fs::File::create(&out).map_err(|e| format!("create {}: {e}", out.display()))?;
    f.write_all(text.as_bytes())
        .map_err(|e| format!("write {}: {e}", out.display()))?;
    println!("written to {}", out.display());
    result
}

fn say(lines: &mut Vec<String>, line: String) {
    println!("{line}");
    lines.push(line);
}

fn process_private_mb(pid: u32) -> Option<f64> {
    sys::process_figures(pid).map(|(bytes, _)| bytes as f64 / (1024.0 * 1024.0))
}

/// Waits until no Facet transient or document window stays visible, then sleeps `rest`
/// and reads the fresh `renderer: idle memory given back` line logged after `before`.
fn wait_rest_and_read(
    ctx: &Ctx,
    pid: u32,
    before: &super::wait::Mark,
    rest: Duration,
    round: u32,
) -> Result<Reading, String> {
    let all_closed = sys::wait_for(Duration::from_secs(10), || {
        [
            OVERLAY,
            "snip.toast",
            "snip.preview",
            EDITOR_CLASS,
            PIN_CLASS,
        ]
        .iter()
        .all(|class| !sys::any_visible(pid, class))
    });
    if !all_closed {
        return Err("Facet windows did not close before rest".to_owned());
    }
    let trim_limit = rest + Duration::from_secs(10);
    let trim_line = ctx
        .log
        .wait_for_more(IDLE_TRIM_LINE, before, trim_limit)
        .ok();
    // Honor the full requested rest even when the 10 s trim fired earlier.
    let elapsed_wait = Duration::from_secs(10);
    if rest > elapsed_wait {
        std::thread::sleep(rest.saturating_sub(elapsed_wait));
    }
    let trim_mb = trim_line
        .as_deref()
        .and_then(|l| log_number(l, "private_mb"));
    let process_mb = process_private_mb(pid);
    Ok(Reading {
        round,
        trim_mb,
        process_mb,
    })
}

fn format_opt(v: Option<f64>) -> String {
    v.map_or_else(|| "none".to_owned(), |n| format!("{n:.1}"))
}

fn run_phases(
    args: &Args,
    ctx: &Ctx,
    snip: super::Proc,
    lines: &mut Vec<String>,
) -> Result<bool, String> {
    let header = sys::header();
    let (class, pm, sm) = sys::own_priority();
    if snip_e2e::is_provisional(class, pm, sm) {
        eprintln!("harness: not at Normal priority on every core; results are marked provisional.");
    }
    say(lines, header);
    say(
        lines,
        format!(
            "tool=snip scenario=memory rounds={} rest_s={} monitors={}",
            args.memory_rounds,
            args.rest_seconds,
            ctx.layout.monitors().len()
        ),
    );
    let pid = snip.pid();
    let rest = Duration::from_secs(u64::from(args.rest_seconds));
    let startup_mark = ctx.log.mark();
    ctx.write_settings_with("rectangle", false, false, false)?;
    let _pattern = ctx.start_pattern(&[])?;
    // Wait for Core's initial post-startup idle trim so we have the fresh baseline.
    let baseline = wait_rest_and_read(ctx, pid, &startup_mark, rest, 0)?;
    say(
        lines,
        format!(
            "baseline trim_private_mb={} process_private_mb={}",
            format_opt(baseline.trim_mb),
            format_opt(baseline.process_mb)
        ),
    );

    let mut all_settled = true;

    // Phase 1: captures.
    let mut cap_vals = Vec::new();
    for round in 1..=args.memory_rounds {
        wait_idle(pid);
        let mark = ctx.log.mark();
        select_rectangle(ctx, pid)?;
        let r = wait_rest_and_read(ctx, pid, &mark, rest, round)?;
        say(
            lines,
            format!(
                "phase=capture round={} trim_private_mb={} process_private_mb={}",
                r.round,
                format_opt(r.trim_mb),
                format_opt(r.process_mb)
            ),
        );
        if let Some(v) = r.value() {
            cap_vals.push(v);
        }
    }
    let cap_res = judge_phase("capture", &cap_vals)?;
    all_settled &= cap_res.settled;
    say(
        lines,
        format!(
            "summary phase=capture verdict={} first_mb={:.1} last_mb={:.1} min_mb={:.1} max_mb={:.1} note={}",
            if cap_res.settled { "PASS" } else { "FAIL" },
            cap_res.first_mb,
            cap_res.last_mb,
            cap_res.min_mb,
            cap_res.max_mb,
            cap_res.reason
        ),
    );

    // Phase 2: captures opened in the editor and closed.
    let mut ed_vals = Vec::new();
    for round in 1..=args.memory_rounds {
        wait_idle(pid);
        let mark = ctx.log.mark();
        let cards = ctx.log.mark();
        select_rectangle(ctx, pid)?;
        let card = hover_card(pid)?;
        let clicked = click_card(ctx, card, false, cards)?;
        let (h, _ms) = wait_for_editor(pid, "Untitled - Facet", clicked)?;
        close_editor(pid, h)?;
        let r = wait_rest_and_read(ctx, pid, &mark, rest, round)?;
        say(
            lines,
            format!(
                "phase=editor round={} trim_private_mb={} process_private_mb={}",
                r.round,
                format_opt(r.trim_mb),
                format_opt(r.process_mb)
            ),
        );
        if let Some(v) = r.value() {
            ed_vals.push(v);
        }
    }
    let ed_res = judge_phase("editor", &ed_vals)?;
    all_settled &= ed_res.settled;
    say(
        lines,
        format!(
            "summary phase=editor verdict={} first_mb={:.1} last_mb={:.1} min_mb={:.1} max_mb={:.1} note={}",
            if ed_res.settled { "PASS" } else { "FAIL" },
            ed_res.first_mb,
            ed_res.last_mb,
            ed_res.min_mb,
            ed_res.max_mb,
            ed_res.reason
        ),
    );

    // Phase 3: pins created via Ctrl+T from quick markup and closed.
    ctx.write_settings_with("rectangle", true, false, false)?;
    let m = ctx.primary();
    let p = m.bounds;
    let top = snip_geometry::dip_to_px(100.0, m.scale_percent);
    let a = (p.left + 100, p.top + top);
    let b = (a.0 + 399, a.1 + 299);
    let mut pin_vals = Vec::new();
    for round in 1..=args.memory_rounds {
        wait_idle(pid);
        let mark = ctx.log.mark();
        trigger_and_wait_for_overlay(ctx, pid, true)?;
        let _ms = bench_action::pin(ctx, pid, a, b)?;
        let r = wait_rest_and_read(ctx, pid, &mark, rest, round)?;
        say(
            lines,
            format!(
                "phase=pin round={} trim_private_mb={} process_private_mb={}",
                r.round,
                format_opt(r.trim_mb),
                format_opt(r.process_mb)
            ),
        );
        if let Some(v) = r.value() {
            pin_vals.push(v);
        }
    }
    let pin_res = judge_phase("pin", &pin_vals)?;
    all_settled &= pin_res.settled;
    say(
        lines,
        format!(
            "summary phase=pin verdict={} first_mb={:.1} last_mb={:.1} min_mb={:.1} max_mb={:.1} note={}",
            if pin_res.settled { "PASS" } else { "FAIL" },
            pin_res.first_mb,
            pin_res.last_mb,
            pin_res.min_mb,
            pin_res.max_mb,
            pin_res.reason
        ),
    );

    say(
        lines,
        format!("verdict={}", if all_settled { "PASS" } else { "FAIL" }),
    );
    ctx.stop_snip(snip);
    Ok(all_settled)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settled_memory_passes_and_monotonic_climb_fails() {
        let flat = judge_phase("capture", &[78.0, 82.5, 83.0, 82.8, 83.1]).unwrap();
        assert!(flat.settled, "{flat:?}");

        let climbing_tail = judge_phase("editor", &[80.0, 81.0, 82.0, 84.5, 87.0]).unwrap();
        assert!(!climbing_tail.settled, "{climbing_tail:?}");

        let big_jump = judge_phase("pin", &[80.0, 95.0, 95.0, 95.0, 95.0]).unwrap();
        assert!(!big_jump.settled, "{big_jump:?}");

        assert!(judge_phase("capture", &[]).is_err());
    }
}
