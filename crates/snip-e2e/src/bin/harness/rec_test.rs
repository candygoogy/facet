//! `harness rec-test` records the animated test
//! pattern and reads each clip back with `snip_media::inspect`.
//!
//! Four recordings (`--only <name,...>`: some of them), each over a pattern of its own (`pattern.exe --video`, the still pattern
//! on every monitor under it): the primary monitor full screen at 60 frames a second; the
//! same at 30 (the pattern's stripe two frames long); a 1920 by 1080 zone at 60 (the animated
//! window's client area); and a kill test, where the helper is ended at second 20 of a 30 s
//! recording. Each of the first three prints the clip's report, the dropped frames (read from
//! the pattern's counter, `snip_e2e::rec_check`), the helper's remux time, and PASS or FAIL
//! against the recording targets: under 1 % dropped full screen, under 0.1 % for the zone, sound and
//! picture at most 40 ms apart, and the picture the monitor's size (the zone's 1920 by 1080).
//! The kill test passes when the fragmented clip opens and holds at least 18 s, and Core
//! still opens the overlay on Win+Shift+S. The dropped-frame count needs the pattern at 60
//! frames a second: on a primary monitor where it runs otherwise (144 Hz, say), the run is
//! refused.
//!
//! System sound is on for the first three, whose sound and picture are checked against the
//! pattern's tone, and off for the kill test; the microphone is always off.
//!
//! The results go to `stage-5-rec-<yyyymmdd-hhmm>.txt` in [`snip_e2e::results_dir`] (or
//! `--out`), headed by the benchmark's priority line: `provisional` unless the run has
//! Normal priority on every core, that is, unless the user started it from their own
//! terminal. The lines gathered so far are written even when the run stops on an error or a
//! panic. The clips are deleted after each recording and the scratch folder at the end, a
//! panic included.

use std::io::Write;
use std::path::PathBuf;
use std::time::Duration;

use snip_e2e::rec_check::{
    RecCase, describe, drop_times_line, dropped_frames, expected_size, field_u64, judge,
    judge_kill, pattern_rate_refusal, result_line, verdict,
};
use snip_e2e::rec_guard::{run_then_clean, run_until_halted};
use snip_e2e::sys;
use snip_e2e::video_pattern::{
    default_interval, frames_per_second, measured_refresh, primary_refresh_hz,
};
use snip_geometry::Size;

use super::record::{self, Asked, Zone};
use super::{Args, Ctx, log_number, log_word};

/// Seconds each recording lasts without `--seconds`.
pub(super) const DEFAULT_SECONDS: u32 = 120;
/// When the kill test ends the helper.
const KILL_AT: Duration = Duration::from_secs(20);
/// How long the kill test's clip must hold.
const KILL_MIN_SECONDS: f64 = 18.0;
/// The zone of the zone case.
const ZONE_SIZE: &str = "1920x1080";

/// Runs the recordings; whatever happens, a panic included, the scratch folder with every
/// clip in it is deleted (unless `SNIP_E2E_KEEP` is set, as for `e2e`) and the lines
/// gathered so far are written.
pub(super) fn rec_test(args: &Args) -> Result<bool, String> {
    if let Some((exe, _)) = sys::find_core() {
        return Err(format!(
            "{exe} runs: its hook would take the keys. Quit it first."
        ));
    }
    let out = args.out.clone().unwrap_or_else(|| {
        let (y, mo, d, h, mi) = sys::local_minute();
        snip_e2e::results_dir().join(format!("stage-5-rec-{y:04}{mo:02}{d:02}-{h:02}{mi:02}.txt"))
    });
    let mut lines = Vec::new();
    let countdown = args.countdown_runs > 0;
    let result = run_then_clean(
        &mut lines,
        |lines| {
            let r = if countdown {
                countdown_runs(args, lines)
            } else {
                runs(args, lines)
            };
            if let Err(e) = &r {
                lines.push(format!("ERROR {e}"));
            }
            r
        },
        // The countdown runs keep Facet's logs (`<dir>\data\logs`) for reading.
        || {
            if countdown {
                super::keep_only_logs(&args.dir);
            } else {
                super::remove_scratch(&args.dir);
            }
        },
    );
    let mut text = lines.join("\n");
    text.push('\n');
    let written = write_results(&out, &text);
    if written.is_ok() {
        println!("written to {}", out.display());
    }
    let passed = result?;
    written.map(|()| passed)
}

fn write_results(out: &PathBuf, text: &str) -> Result<(), String> {
    if let Some(dir) = out.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    }
    let mut f = std::fs::File::create(out).map_err(|e| format!("create {}: {e}", out.display()))?;
    f.write_all(text.as_bytes())
        .map_err(|e| format!("write {}: {e}", out.display()))
}

/// Adds `line` to the results and prints it.
fn say(lines: &mut Vec<String>, line: String) {
    println!("{line}");
    lines.push(line);
}

/// The recordings, their lines added to `lines` as they come: whether every one passed.
fn runs(args: &Args, lines: &mut Vec<String>) -> Result<bool, String> {
    let (class, pm, sm) = sys::own_priority();
    if snip_e2e::is_provisional(class, pm, sm) {
        eprintln!(
            "harness: not at Normal priority on every core; the results are marked provisional. \
             Run `cargo xtask rec-test` from your own terminal for numbers that count."
        );
    }
    if chosen(&args.only).is_empty() {
        let names: Vec<String> = chosen(&[]).into_iter().map(case_name).collect();
        return Err(format!(
            "--only matches no recording; they are: {}",
            names.join(", ")
        ));
    }
    say(lines, sys::header());
    let refresh = primary_refresh_hz();
    let per_frame = default_interval(refresh);
    let pattern_fps = frames_per_second(refresh, per_frame);
    say(
        lines,
        format!(
            "seconds={} refresh_hz={refresh} pattern_fps={pattern_fps} microphone=off \
             record_key=Win+Shift+R",
            args.seconds,
        ),
    );
    if let Some(why) = pattern_rate_refusal(refresh, pattern_fps) {
        return Err(why);
    }
    let ctx = Ctx::new(args)?;
    say(lines, format!("monitors={}", ctx.layout.monitors().len()));
    let snip = ctx.start_snip(args)?;
    ctx.write_settings("rectangle", false)?;
    let mut all_passed = true;
    let length = Duration::from_secs(u64::from(args.seconds));
    let pid = snip.pid();
    // The three recordings, then the kill test (`None`). A pattern kept on the screen ends
    // the run at once: no more cases, no key presses.
    let cases = chosen(&args.only);
    let ran = run_until_halted(
        &ctx.halt,
        cases,
        |case| {
            let (case_lines, passed) = match case {
                Some(case) => one_case(&ctx, pid, case, length, pattern_fps, per_frame)
                    .unwrap_or_else(|e| (vec![format!("FAIL {}: {e}", case.name())], false)),
                None => kill_case(&ctx, pid)
                    .unwrap_or_else(|e| (vec![format!("FAIL {}: {e}", kill_name())], false)),
            };
            if !passed {
                ctx.check_after_failure();
            }
            record::delete_clips(&ctx);
            all_passed &= passed;
            for l in case_lines {
                say(lines, l);
            }
        },
        || record::close_left_overlay(pid),
    );
    if let Err((_, why)) = ran {
        return Err(why);
    }
    ctx.stop_snip(snip);
    Ok(all_passed)
}

/// How long each countdown run records after its countdown.
const COUNTDOWN_RUN_LENGTH: Duration = Duration::from_secs(2);
/// The helper's line once its countdown hid: its frames and longest hole.
const COUNTDOWN_GONE: &[&str] = &["countdown: gone"];
/// The helper's line for a slow loop turn in the countdown's first second.
const COUNTDOWN_SLOW: &[&str] = &["countdown: slow turn"];

/// `--countdown-runs N`: N recordings of the full-screen pattern with the 3-2-1 countdown,
/// each [`COUNTDOWN_RUN_LENGTH`] long, each from a cold helper (the last one is ended with
/// its recording, so Core starts a new one ahead of the next). Prints for each the helper's
/// `countdown: gone` fields and its `countdown: slow turn` lines; judges nothing.
fn countdown_runs(args: &Args, lines: &mut Vec<String>) -> Result<bool, String> {
    say(lines, sys::header());
    say(
        lines,
        format!(
            "countdown runs={} seconds={}",
            args.countdown_runs,
            COUNTDOWN_RUN_LENGTH.as_secs(),
        ),
    );
    let ctx = Ctx::new(args)?;
    let snip = ctx.start_snip(args)?;
    ctx.write_settings("rectangle", false)?;
    let pid = snip.pid();
    let mut all_ran = true;
    let ran = run_until_halted(
        &ctx.halt,
        1..=args.countdown_runs,
        |n| {
            let run_lines = countdown_run(&ctx, pid, n)
                .unwrap_or_else(|e| vec![format!("FAIL countdown run {n}: {e}")]);
            let failed = run_lines.iter().any(|l| l.starts_with("FAIL"));
            if failed {
                ctx.check_after_failure();
            }
            record::delete_clips(&ctx);
            all_ran &= !failed;
            for l in run_lines {
                say(lines, l);
            }
        },
        || record::close_left_overlay(pid),
    );
    if let Err((_, why)) = ran {
        return Err(why);
    }
    ctx.stop_snip(snip);
    say(
        lines,
        format!(
            "Facet's logs of the run: {}",
            args.dir.join("data").join("logs").display()
        ),
    );
    Ok(all_ran)
}

/// One countdown run: the helper ended first (cold start), a short recording with the
/// countdown, then the helper's countdown lines of this run.
fn countdown_run(ctx: &Ctx, pid: u32, n: u32) -> Result<Vec<String>, String> {
    if !record::end_test_helper(pid) {
        return Err("the last run's helper could not be ended".to_owned());
    }
    let before = ctx.helper_log.mark();
    let pattern = record::start_video_pattern(ctx, &[])?;
    let zone = Zone::FullScreen;
    let asked = Asked {
        fps: 60,
        countdown: true,
        system_sound: false,
    };
    record::settings(ctx, zone, asked)?;
    record::record(ctx, pid, zone, COUNTDOWN_RUN_LENGTH, pattern)?;
    let gone = ctx.helper_log.lines_after(COUNTDOWN_GONE, &before);
    let mut out = vec![match gone.first() {
        Some(line) => {
            let field = |key| field_u64(line, key).map_or("?".to_owned(), |v| v.to_string());
            format!(
                "countdown run {n}: frames={} longest_gap_ms={} longest_gap_at_ms={}",
                field("frames"),
                field("longest_gap_ms"),
                field("longest_gap_at_ms")
            )
        }
        None => format!("countdown run {n}: no \"countdown: gone\" line"),
    }];
    for line in ctx.helper_log.lines_after(COUNTDOWN_SLOW, &before) {
        let at = line.find("countdown: slow turn").unwrap_or(0);
        out.push(format!("  {}", &line[at..]));
    }
    Ok(out)
}

/// One recording of `case`, `length` long, judged against the recording targets. The dropped
/// frames are counted from the clip's own counters and times (`rec_check`); the rate the
/// pattern ran at (its log's measured refresh over `per_frame` refreshes a frame: with
/// variable refresh the full-screen pattern runs the 240 Hz display at about 211 Hz, so about
/// 53 frames a second, not its nominal `pattern_fps`) is printed alongside.
fn one_case(
    ctx: &Ctx,
    pid: u32,
    case: RecCase,
    length: Duration,
    pattern_fps: u32,
    per_frame: u32,
) -> Result<(Vec<String>, bool), String> {
    let log = ctx.data.join("pattern-video.log");
    let _ = std::fs::remove_file(&log);
    let log_arg = log.to_string_lossy().into_owned();
    let mut extra: Vec<&str> = match case {
        RecCase::Full60 => vec![],
        RecCase::Full30 => vec!["--stripe-frames", "2"],
        RecCase::Zone60 => vec!["--size", ZONE_SIZE],
    };
    extra.extend(["--log", log_arg.as_str()]);
    let pattern = record::start_video_pattern(ctx, &extra)?;
    let zone = match case {
        RecCase::Zone60 => Zone::Rect(record::video_window(ctx)?),
        RecCase::Full60 | RecCase::Full30 => Zone::FullScreen,
    };
    // No countdown: the run's seconds go to recording. System sound on: sound and picture
    // are checked against the pattern's tone.
    let asked = Asked {
        fps: case.fps(),
        countdown: false,
        system_sound: true,
    };
    record::settings(ctx, zone, asked)?;
    let helper_before = ctx.helper_log.mark();
    let made = record::record(ctx, pid, zone, length, pattern)?;
    let r = snip_media::inspect(&made.clip).map_err(|e| format!("inspect: {e}"))?;
    let timing_line = format_helper_timing(
        !ctx.helper_log
            .lines_after(
                &["recorder encoder made again for the selection"],
                &helper_before,
            )
            .is_empty(),
        ctx.helper_log
            .lines_after(&["encoder: hardware writer ready"], &helper_before)
            .last()
            .map(String::as_str),
        ctx.helper_log
            .lines_after(&["recording prepared"], &helper_before)
            .last()
            .map(String::as_str),
        ctx.helper_log
            .lines_after(&["finish in place: done"], &helper_before)
            .last()
            .map(String::as_str),
        ctx.helper_log
            .lines_after(&["recording stop: the file is closed"], &helper_before)
            .last()
            .map(String::as_str),
    );
    let measured = std::fs::read_to_string(&log)
        .ok()
        .and_then(|text| measured_refresh(&text));
    let ran_fps = measured.map_or(f64::from(pattern_fps), |hz| hz / f64::from(per_frame));
    let p = ctx.primary().bounds;
    let primary = Size {
        w: p.right.abs_diff(p.left),
        h: p.bottom.abs_diff(p.top),
    };
    let why = judge(case, &r, expected_size(case, primary));
    let helper = |key| field_u64(&made.saved_line, key).map_or("?".to_owned(), |n| n.to_string());
    let lines = vec![
        result_line(
            case.name(),
            &why,
            dropped_frames(&r, case.fps()),
            field_u64(&made.saved_line, "remux_ms"),
        ),
        format!("  clip: {}", describe(&r)),
        format!("  drops at: {}", drop_times_line(&r, case.fps())),
        match measured {
            Some(hz) => format!(
                "  pattern: {ran_fps:.1} frames a second (the display measured at {hz:.1} Hz)"
            ),
            None => format!(
                "  pattern: no measured rate in its log; {pattern_fps} frames a second assumed"
            ),
        },
        format!(
            "  helper: frames written {}, dropped while the encoder was busy {}",
            helper("frames"),
            helper("dropped")
        ),
        timing_line,
    ];
    Ok((lines, why.is_empty()))
}

fn format_helper_timing(
    made_again: bool,
    writer_ready: Option<&str>,
    prepared: Option<&str>,
    finish_done: Option<&str>,
    stop_closed: Option<&str>,
) -> String {
    let reused = writer_ready
        .and_then(|l| log_word(l, "reused"))
        .unwrap_or("?");
    let fmt = |line: Option<&str>, key: &str| {
        line.and_then(|l| log_number(l, key))
            .map_or_else(|| "?".to_owned(), |v| format!("{v:.1}"))
    };
    let since_stop = stop_closed
        .and_then(|l| field_u64(l, "since_stop_ms"))
        .map_or_else(|| "?".to_owned(), |v| v.to_string());
    format!(
        "  timing: made_again={made_again} reused={reused} encoder_ms={} frames_ready_ms={} append_ms={} since_stop_ms={since_stop}",
        fmt(prepared, "encoder_ms"),
        fmt(prepared, "frames_ready_ms"),
        fmt(finish_done, "append_ms"),
    )
}

/// The recordings whose names contain one of `only` (`-` stands for a space), all without:
/// the three of [`RecCase::ALL`], then the kill test (`None`).
fn chosen(only: &[String]) -> Vec<Option<RecCase>> {
    RecCase::ALL
        .map(Some)
        .into_iter()
        .chain([None])
        .filter(|&case| {
            only.is_empty()
                || only
                    .iter()
                    .any(|o| case_name(case).contains(&o.replace('-', " ").to_lowercase()))
        })
        .collect()
}

fn case_name(case: Option<RecCase>) -> String {
    case.map_or_else(kill_name, |c| c.name().to_owned())
}

fn kill_name() -> String {
    format!(
        "kill test (helper ended at second {} of 30)",
        KILL_AT.as_secs()
    )
}

/// The helper ended at second 20 of a full-screen recording: the fragmented clip opens and
/// holds at least 18 s, and Core still opens the overlay. Nothing reads its sound: system
/// sound is off.
fn kill_case(ctx: &Ctx, pid: u32) -> Result<(Vec<String>, bool), String> {
    let pattern = record::start_video_pattern(ctx, &[])?;
    let zone = Zone::FullScreen;
    let asked = Asked {
        fps: 60,
        countdown: false,
        system_sound: false,
    };
    record::settings(ctx, zone, asked)?;
    let recording = record::guard(ctx, pid, pattern);
    record::begin(ctx, pid, zone, &recording)?;
    // The recording's length before the crash, the pattern watched throughout.
    record::hold(ctx, KILL_AT)?;
    let core = record::crash(ctx, pid, recording);
    let report = record::one_clip(&record::recordings(ctx))
        .and_then(|c| snip_media::inspect(&c).map_err(|e| e.to_string()));
    let why = judge_kill(
        report.as_ref().map_err(String::as_str),
        KILL_MIN_SECONDS,
        core.as_ref().map(|_| ()).map_err(String::as_str),
    );
    let mut lines = vec![format!("{} {}", verdict(&why), kill_name())];
    if let Ok(r) = &report {
        lines.push(format!("  clip: {}", describe(r)));
    }
    Ok((lines, why.is_empty()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_chooses_recordings_by_name_and_none_chooses_all() {
        let pick =
            |only: &[&str]| chosen(&only.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>());
        let (full60, full30, zone) = (
            Some(RecCase::Full60),
            Some(RecCase::Full30),
            Some(RecCase::Zone60),
        );
        assert_eq!(pick(&[]), [full60, full30, zone, None]);
        assert_eq!(pick(&["full-screen-at-60", "zone"]), [full60, zone]);
        assert_eq!(pick(&["kill"]), [None]);
        assert_eq!(pick(&["window"]), []);
    }

    #[test]
    fn helper_timing_line_extracts_reuse_and_stop_fields() {
        let got = format_helper_timing(
            true,
            Some("INFO encoder: hardware writer ready reused=true"),
            Some("INFO frames_ready_ms=31.4 encoder_ms=0.3 recording prepared"),
            Some("INFO append_ms=4.8 commit_ms=0.4 ms=5.2 finish in place: done"),
            Some("INFO since_stop_ms=19 recording stop: the file is closed"),
        );
        assert_eq!(
            got,
            "  timing: made_again=true reused=true encoder_ms=0.3 frames_ready_ms=31.4 append_ms=4.8 since_stop_ms=19"
        );
    }
}
