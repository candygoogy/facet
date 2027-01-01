//! `harness memory`: idle-memory settling check over the full-screen test pattern.
//!
//! Runs `--rounds` (default 5) captures, `--rounds` captures opened in the editor and closed,
//! and `--rounds` pinned captures closed, waiting `--rest-seconds` (default 15) after each so
//! Core's 10 s idle trim runs and logs `renderer: idle memory given back` with `private_mb`.
//!
//! Takes over the screen, keyboard, mouse and clipboard (put back afterwards); refuses to run
//! while another copy of Facet runs. Every capture is deleted and the scratch folder keeps
//! only Core's logs (or all of it with `SNIP_E2E_KEEP=1`).

use super::rec_test::say;
use std::time::{Duration, Instant};

use snip_e2e::sys;

use super::{
    Args, Ctx, OVERLAY, bench_action, click_card, close_editor, hover_card, keep_only_logs,
    log_number, select_rectangle, trigger_and_wait_for_overlay, wait_for_editor, wait_idle,
};

/// Default rounds per phase (captures, editors, pins).
pub(super) const DEFAULT_ROUNDS: u32 = 5;
/// Default idle rest after each action, past Core's 10 s idle trim.
pub(super) const DEFAULT_REST_SECONDS: u32 = 15;

/// Core's idle-trim log line, which carries `private_mb`.
const IDLE_TRIM_LINE: &[&str] = &["renderer: idle memory given back"];
const PIN_CLASS: &str = "snip.pin";
const EDITOR_CLASS: &str = "snip editor";

/// One idle-memory reading after an action and its rest.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Reading {
    trim_mb: Option<f64>,
    process_mb: Option<f64>,
}

/// Settling verdict for one phase (captures, editors, or pins).
#[derive(Debug, Clone, PartialEq)]
struct PhaseResult {
    first_mb: f64,
    last_mb: f64,
    min_mb: f64,
    max_mb: f64,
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
        first_mb,
        last_mb,
        min_mb,
        max_mb,
        settled,
        reason,
    })
}

/// Runs `harness memory`.
pub(super) fn memory(args: &Args) -> Result<bool, String> {
    super::refuse_running("keys")?;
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
    super::smooth::write_report(&out, &text, "create")?;
    println!("written to {}", out.display());
    result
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
    let resting = Instant::now();
    let trim_limit = rest + Duration::from_secs(10);
    let trim_line = ctx
        .log
        .wait_for_more(IDLE_TRIM_LINE, before, trim_limit)
        .ok();
    // The whole rest, whenever the trim came.
    std::thread::sleep(rest.saturating_sub(resting.elapsed()));
    let trim_mb = trim_line
        .as_deref()
        .and_then(|l| log_number(l, "private_mb"));
    let process_mb = process_private_mb(pid);
    Ok(Reading {
        trim_mb,
        process_mb,
    })
}

fn format_opt(v: Option<f64>) -> String {
    v.map_or_else(|| "none".to_owned(), |n| format!("{n:.1}"))
}

fn run_phase(
    name: &'static str,
    ctx: &Ctx,
    pid: u32,
    rounds: u32,
    rest: Duration,
    lines: &mut Vec<String>,
    mut action: impl FnMut() -> Result<(), String>,
) -> Result<bool, String> {
    let mut values = Vec::new();
    for round in 1..=rounds {
        wait_idle(pid);
        let mark = ctx.log.mark();
        action()?;
        let r = wait_rest_and_read(ctx, pid, &mark, rest)?;
        say(
            lines,
            format!(
                "phase={name} round={round} trim_private_mb={} process_private_mb={}",
                format_opt(r.trim_mb),
                format_opt(r.process_mb)
            ),
        );
        values.push(r.process_mb.ok_or_else(|| {
            format!("{name}: incomplete phase, no process reading for round {round}")
        })?);
    }
    let result = judge_phase(name, &values)?;
    say(
        lines,
        format!(
            "summary phase={name} verdict={} first_mb={:.1} last_mb={:.1} min_mb={:.1} max_mb={:.1} note={}",
            if result.settled { "PASS" } else { "FAIL" },
            result.first_mb,
            result.last_mb,
            result.min_mb,
            result.max_mb,
            result.reason
        ),
    );
    Ok(result.settled)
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
    let baseline = wait_rest_and_read(ctx, pid, &startup_mark, rest)?;
    say(
        lines,
        format!(
            "baseline trim_private_mb={} process_private_mb={}",
            format_opt(baseline.trim_mb),
            format_opt(baseline.process_mb)
        ),
    );

    let mut all_settled = true;

    all_settled &= run_phase("capture", ctx, pid, args.memory_rounds, rest, lines, || {
        select_rectangle(ctx, pid).map(|_| ())
    })?;
    all_settled &= run_phase("editor", ctx, pid, args.memory_rounds, rest, lines, || {
        let cards = ctx.log.mark();
        select_rectangle(ctx, pid)?;
        let card = hover_card(pid)?;
        let clicked = click_card(ctx, card, false, cards)?;
        let (h, _ms) = wait_for_editor(pid, "Untitled - Facet", clicked)?;
        close_editor(pid, h)
    })?;

    // Phase 3: pins created via Ctrl+T from quick markup and closed.
    ctx.write_settings_with("rectangle", true, false, false)?;
    let m = ctx.primary();
    let p = m.bounds;
    let top = snip_geometry::dip_to_px(100.0, m.scale_percent);
    let a = (p.left + 100, p.top + top);
    let b = (a.0 + 399, a.1 + 299);
    all_settled &= run_phase("pin", ctx, pid, args.memory_rounds, rest, lines, || {
        trigger_and_wait_for_overlay(ctx, pid, true)?;
        bench_action::pin(ctx, pid, a, b).map(|_| ())
    })?;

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
