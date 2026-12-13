//! The soak runner: `harness soak --active|--passive --hours N`.
//!
//! `--active` starts its own copy of Core (its own settings, journal and folders under
//! `--dir`, as the e2e cases) and every `--interval-minutes` runs one cycle over the test
//! pattern on every monitor: Win+Shift+S then Esc; Win+Shift+S, a fixed 400 by 300 zone,
//! the clipboard checked against the pattern, the saved file checked and deleted; with
//! `--with-editor` an editor opened from the corner card and closed; with `--with-ui` Home
//! and Settings (`facet-ui.exe`) opened and closed; with `--with-recording` a 10 s
//! recording of the animated pattern, its clip deleted. After each cycle no
//! `facet-video.exe` or `facet-ui.exe` of the test's Core may stay running. It takes over
//! the screen, the keyboard and the clipboard (put back at the end): run it only when
//! nobody uses the PC.
//!
//! `--passive` touches nothing: it samples the user's running Core, found by its process.
//!
//! Both sample Core once a minute (and, in `--active`, the helpers it started while they
//! run), ask Core's pipe for `Status` to see the keyboard hook alive, and write a CSV
//! (`--out`) and a summary beside it (`.md`) with the verdict (`snip_e2e::soak`). A minute
//! in which a cycle ran is marked in the CSV and does not count as idle.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use snip_e2e::soak::{self, Sample};
use snip_e2e::sys;
use snip_geometry::Rect;
use snip_ipc::{Reply, Request};

use super::{
    Args, CLIPBOARD_LIMIT, Ctx, OVERLAY, check_rect, clipboard_picture, drag, drop_saved_files,
    line, record, remove_scratch, run_card_editor_case, take_saved_file,
    trigger_and_wait_for_overlay, wait_idle,
};

/// The windows helper's program file.
const UI_EXE: &str = "facet-ui.exe";
/// The recording helper's program file.
const VIDEO_EXE: &str = "facet-video.exe";
/// GPUI's window class (gpui-pre-windows 0.3.15, `window.rs`).
const UI_CLASS: &str = "Zed::Window";
/// How long after its minute's sample a cycle starts.
const CYCLE_OFFSET: Duration = Duration::from_secs(5);
/// How long a cycle's recording lasts.
const RECORD_SECONDS: u64 = 10;
/// How long the recording helper may take to leave by itself once idle (its own limit is
/// 10 s, `snip-video`'s `IDLE_EXIT`).
const HELPER_LEAVES: Duration = Duration::from_secs(20);
/// How long the windows helper may take to leave once its last window closed.
const UI_LEAVES: Duration = Duration::from_secs(5);

/// The soak's options, from the harness's command line.
#[derive(Debug, Clone, Default)]
pub(super) struct SoakArgs {
    pub active: bool,
    pub passive: bool,
    pub hours: f64,
    pub interval_minutes: u32,
    pub with_recording: bool,
    pub with_ui: bool,
    pub with_editor: bool,
}

/// Shared between the cycles and the sampler.
#[derive(Default)]
struct Flags {
    /// A cycle runs now.
    busy: AtomicBool,
    /// A cycle ran since the last sample.
    ran: AtomicBool,
    /// The run is over: the sampler stops at once.
    stop: AtomicBool,
    /// The `facet-ui.exe` a cycle opened, 0 when none: sampled while alive.
    ui: AtomicU32,
}

/// What the sampler gathered.
struct Sampled {
    core: Vec<Sample>,
    hook_lost: u32,
    notes: Vec<String>,
}

/// `harness soak`.
pub(super) fn soak(args: &Args) -> Result<bool, String> {
    let s = &args.soak;
    if s.hours.is_nan() || s.hours <= 0.0 {
        return Err("soak needs --hours above 0".to_owned());
    }
    if s.active == s.passive {
        return Err("soak needs one of --active and --passive".to_owned());
    }
    let out = args.out.clone().unwrap_or_else(|| default_out(s.passive));
    if s.passive {
        return passive(s, &out);
    }
    // The user's Core answers on the default pipe; test copies with a data folder of their
    // own (`SNIP_DATA_DIR`, as other test runs start them) have pipes of their own and may
    // run on.
    let users = snip_ipc::session_pipe_name(None).map_err(|e| format!("{e:?}"))?;
    if snip_ipc::send(&users, &Request::Status, 1000).is_ok() {
        return Err("your Facet runs: its hook would take the keys. Quit it first.".to_owned());
    }
    let ctx = Ctx::new(args)?;
    let snip = ctx.start_snip(args)?;
    let backup = sys::backup_clipboard();
    snip_e2e::rec_guard::run_then_clean(
        &mut Vec::new(),
        |_| active(s, &out, ctx, snip),
        || {
            sys::empty_clipboard();
            match &backup {
                Some(b) if sys::restore_clipboard(b) => {}
                _ => eprintln!("harness: the clipboard could not be put back"),
            }
            remove_scratch(&args.dir);
        },
    )
}

/// Where the results go without `--out`:
/// `soak-<date>-<hhmm>-<active|passive>.csv` in [`snip_e2e::results_dir`].
fn default_out(passive: bool) -> PathBuf {
    let (y, mo, d, h, mi) = sys::local_minute();
    let mode = if passive { "passive" } else { "active" };
    snip_e2e::results_dir().join(format!(
        "soak-{y:04}-{mo:02}-{d:02}-{h:02}{mi:02}-{mode}.csv"
    ))
}

/// The run's length in whole minutes.
fn minutes_of(hours: f64) -> u32 {
    (hours * 60.0).round().max(1.0) as u32
}

fn active(s: &SoakArgs, out: &Path, ctx: Ctx, snip: super::Proc) -> Result<bool, String> {
    soak_settings(&ctx, s)?;
    let pid = snip.pid();
    let pipe = snip_ipc::session_pipe_name(Some(&ctx.data)).map_err(|e| format!("{e:?}"))?;
    let total = minutes_of(s.hours);
    let interval = s.interval_minutes.max(1);
    let flags = Arc::new(Flags::default());
    let csv = open_csv(out)?;
    let start = Instant::now();
    let sampler = spawn_sampler(pid, pipe, true, total, start, csv, flags.clone());
    let (mut failed, mut notes) = (0u32, Vec::new());
    let mut k = 0u32;
    while k * interval < total && !ctx.halt.is_set() {
        // A little after the minute's sample, so that sample's gap stays idle.
        sleep_until(start + minutes(k * interval) + CYCLE_OFFSET, &flags);
        flags.ran.store(true, Ordering::SeqCst);
        flags.busy.store(true, Ordering::SeqCst);
        let result = cycle(&ctx, pid, s, &flags);
        flags.busy.store(false, Ordering::SeqCst);
        // Marked again at the end: a sample taken during the cycle took the first mark, and
        // the gap in which the cycle ends is not idle either.
        flags.ran.store(true, Ordering::SeqCst);
        match result {
            Ok(()) => println!("PASS cycle {k}"),
            Err(e) => {
                failed += 1;
                println!("FAIL cycle {k}: {e}");
                notes.push(format!("cycle {k} (minute {}): {e}", k * interval));
                ctx.check_after_failure();
                if ctx.halt.is_set() {
                    break;
                }
                record::close_left_overlay(pid);
                drop_saved_files(&ctx);
            }
        }
        k += 1;
    }
    if ctx.halt.is_set() {
        notes.push(format!("the run halted: {}", ctx.halt.why()));
        flags.stop.store(true, Ordering::SeqCst);
    }
    let sampled = sampler
        .join()
        .map_err(|_| "the sampler panicked".to_owned())?;
    ctx.stop_snip(snip);
    let what = format!(
        "active, {total} minutes, a cycle every {interval} min ({k} cycles){}{}{}",
        if s.with_recording { ", recording" } else { "" },
        if s.with_ui { ", Home and Settings" } else { "" },
        if s.with_editor { ", editor" } else { "" },
    );
    finish(out, &what, sampled, failed, notes)
}

fn passive(s: &SoakArgs, out: &Path) -> Result<bool, String> {
    let (exe, pid) = sys::find_core().ok_or("no Facet runs: start it first")?;
    let pipe = snip_ipc::session_pipe_name(None).map_err(|e| format!("{e:?}"))?;
    let total = minutes_of(s.hours);
    let csv = open_csv(out)?;
    println!("soak: sampling {exe} (pid {pid}) for {total} minutes, no input");
    let sampler = spawn_sampler(
        pid,
        pipe,
        false,
        total,
        Instant::now(),
        csv,
        Arc::new(Flags::default()),
    );
    let sampled = sampler
        .join()
        .map_err(|_| "the sampler panicked".to_owned())?;
    let what = format!("passive, the user's {exe} (pid {pid}), {total} minutes");
    finish(out, &what, sampled, 0, Vec::new())
}

/// The soak's settings: Rectangle, Quick markup off, auto-save on; with recording, the
/// recording settings of the e2e cases (30 fps, countdown, no sound, no microphone).
fn soak_settings(ctx: &Ctx, s: &SoakArgs) -> Result<(), String> {
    if s.with_recording {
        let folder = record::recordings(ctx);
        std::fs::create_dir_all(&folder)
            .map_err(|e| format!("create {}: {e}", folder.display()))?;
        ctx.write_record_settings(&record_settings(ctx))
    } else {
        ctx.write_settings("rectangle", false)
    }
}

fn record_settings(ctx: &Ctx) -> record::RecordSettings {
    record::RecordSettings {
        mode: "rectangle",
        asked: asked(),
        folder: record::recordings(ctx),
    }
}

fn asked() -> record::Asked {
    record::Asked {
        fps: 30,
        countdown: true,
        system_sound: false,
    }
}

// ---------- One cycle ----------

fn cycle(ctx: &Ctx, pid: u32, s: &SoakArgs, flags: &Flags) -> Result<(), String> {
    wait_idle(pid);
    let pattern = ctx.start_pattern(&[])?;
    escape_step(ctx, pid)?;
    zone_step(ctx, pid)?;
    if s.with_editor {
        run_card_editor_case(ctx, pid, false).map_err(|e| format!("editor: {e}"))?;
        soak_settings(ctx, s)?;
    }
    // A failed Home and Settings step still lets the recording run: each is checked.
    let ui = if s.with_ui {
        ui_step(ctx, flags)
    } else {
        Ok(())
    };
    drop(pattern);
    let recorded = if s.with_recording {
        record_step(ctx, pid)
    } else {
        Ok(())
    };
    ui.and(recorded).and(leftovers(pid))
}

/// Win+Shift+S, then Esc: the overlay closes.
fn escape_step(ctx: &Ctx, pid: u32) -> Result<(), String> {
    trigger_and_wait_for_overlay(ctx, pid, true)?;
    sys::press_key(0x1B);
    if sys::wait_for(Duration::from_secs(2), || !sys::any_visible(pid, OVERLAY)) {
        Ok(())
    } else {
        Err("the overlay did not close on Esc".to_owned())
    }
}

/// Win+Shift+S, a 400 by 300 zone at 100,100 of the primary monitor: the clipboard and the
/// saved file hold the pattern there; the file is deleted.
fn zone_step(ctx: &Ctx, pid: u32) -> Result<(), String> {
    wait_idle(pid);
    trigger_and_wait_for_overlay(ctx, pid, true)?;
    let p = ctx.primary().bounds;
    let zone = Rect {
        left: p.left + 100,
        top: p.top + 100,
        right: p.left + 500,
        bottom: p.top + 400,
    };
    drag(&line(
        (zone.left, zone.top),
        (zone.right - 1, zone.bottom - 1),
    ))?;
    if !sys::wait_for(Duration::from_secs(2), || !sys::any_visible(pid, OVERLAY)) {
        sys::press_key(0x1B);
        return Err("the overlay did not close".to_owned());
    }
    let clip = clipboard_picture(CLIPBOARD_LIMIT)
        .and_then(|b| check_rect(ctx, &b, zone).map_err(|e| format!("clipboard: {e}")));
    if let Err(e) = clip {
        drop_saved_files(ctx);
        return Err(e);
    }
    let saved = take_saved_file(ctx)?;
    check_rect(ctx, &saved, zone).map_err(|e| format!("saved file: {e}"))
}

/// Home, then Settings, through Core's command line as the Start menu's entries open them:
/// `facet.exe home` starts `facet-ui.exe` itself (its child, not Core's), and `facet.exe
/// settings` hands its window to that one. Both windows must show, close on WM_CLOSE, and
/// the helper leave.
fn ui_step(ctx: &Ctx, flags: &Flags) -> Result<(), String> {
    let mut ui = 0;
    for (seen, word) in ["home", "settings"].into_iter().enumerate() {
        // The helper would otherwise stay idle for minutes after its windows close (its
        // `LINGER`); the cycle checks that it ends.
        let mut command = ctx
            .snip_command()
            .arg(word)
            .env("SNIP_UI_LINGER_MS", "0")
            .spawn()
            .map_err(|e| format!("facet.exe {word}: {e}"))?;
        let launcher = command.id();
        let status = command
            .wait()
            .map_err(|e| format!("facet.exe {word}: {e}"))?;
        if !status.success() {
            return Err(format!("facet.exe {word} exited with {status}"));
        }
        if ui == 0 {
            sys::wait_for(Duration::from_secs(5), || {
                ui = sys::find_child_process(launcher, UI_EXE).unwrap_or(0);
                ui != 0
            });
            if ui == 0 {
                return Err(format!("facet.exe {word} started no {UI_EXE}"));
            }
            flags.ui.store(ui, Ordering::SeqCst);
        }
        let shown = sys::wait_for(Duration::from_secs(10), || ui_windows(ui).len() > seen);
        if !shown {
            sys::end_process_and_wait(ui, 1, UI_LEAVES);
            return Err(format!("{word}: no window of {UI_EXE} showed"));
        }
    }
    let closed = ui_windows(ui);
    for &h in &closed {
        sys::close_window(h);
    }
    let left = sys::wait_for(UI_LEAVES, || !sys::process_running(ui));
    let still = ui_windows(ui).len();
    flags.ui.store(0, Ordering::SeqCst);
    if left {
        Ok(())
    } else {
        sys::end_process_and_wait(ui, 1, UI_LEAVES);
        Err(format!(
            "{UI_EXE} stayed {} s after WM_CLOSE to its {} windows ({still} still visible)",
            UI_LEAVES.as_secs(),
            closed.len()
        ))
    }
}

/// The visible GPUI windows of process `ui`.
fn ui_windows(ui: u32) -> Vec<isize> {
    sys::windows_of(ui, UI_CLASS)
        .into_iter()
        .filter(|&h| sys::is_visible(h))
        .collect()
}

/// A 10 s recording of the animated pattern's window; the helper must leave by itself
/// once idle, before the guard would end it. The clip is deleted.
fn record_step(ctx: &Ctx, pid: u32) -> Result<(), String> {
    let pattern = record::start_video_pattern(ctx, &["--size", "1280x720"])?;
    let zone = record::Zone::Rect(record::video_window(ctx)?);
    record::settings(ctx, zone, asked())?;
    let saved_before = ctx.log.count(record::CLIP_SAVED);
    let recording = record::guard(ctx, pid, pattern);
    let result = record_round(ctx, pid, zone, &recording, saved_before);
    let finished = recording.finish().map(drop);
    let clip = record::one_clip(&record::recordings(ctx)).map(drop);
    record::delete_clips(ctx);
    result.and(finished).and(clip)
}

/// Start, 10 s, stop; Core hears of the clip and the helper leaves by itself.
fn record_round(
    ctx: &Ctx,
    pid: u32,
    zone: record::Zone,
    recording: &record::Guard,
    saved_before: usize,
) -> Result<(), String> {
    record::begin(ctx, pid, zone, recording)?;
    record::hold(ctx, Duration::from_secs(RECORD_SECONDS))?;
    record::stop(recording)?;
    ctx.log
        .wait_for_more(record::CLIP_SAVED, saved_before, record::SAVE_LIMIT)
        .map_err(|e| format!("Core heard of no saved clip: {e}"))?;
    let left = sys::wait_for(HELPER_LEAVES, || {
        sys::find_child_process(pid, VIDEO_EXE).is_none()
    });
    if left {
        Ok(())
    } else {
        Err(format!(
            "{VIDEO_EXE} stayed {} s after the recording",
            HELPER_LEAVES.as_secs()
        ))
    }
}

/// No helper of the test's Core may stay between cycles.
fn leftovers(pid: u32) -> Result<(), String> {
    let left: Vec<&str> = [UI_EXE, VIDEO_EXE]
        .into_iter()
        .filter(|exe| sys::find_child_process(pid, exe).is_some())
        .collect();
    if left.is_empty() {
        Ok(())
    } else {
        for exe in &left {
            if let Some(p) = sys::find_child_process(pid, exe) {
                sys::end_process_and_wait(p, 1, Duration::from_secs(5));
            }
        }
        Err(format!(
            "still running after the cycle: {}",
            left.join(", ")
        ))
    }
}

// ---------- Sampling ----------

fn minutes(m: u32) -> Duration {
    Duration::from_secs(u64::from(m) * 60)
}

/// Sleeps until `t`, waking early once `flags.stop` is set.
fn sleep_until(t: Instant, flags: &Flags) {
    while !flags.stop.load(Ordering::SeqCst) {
        let now = Instant::now();
        if now >= t {
            return;
        }
        std::thread::sleep((t - now).min(Duration::from_millis(500)));
    }
}

fn open_csv(out: &Path) -> Result<std::fs::File, String> {
    if let Some(dir) = out.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    }
    let mut f = std::fs::File::create(out).map_err(|e| format!("create {}: {e}", out.display()))?;
    writeln!(f, "{}", soak::CSV_HEADER).map_err(|e| format!("write {}: {e}", out.display()))?;
    Ok(f)
}

/// Samples Core `core` at minutes 0 to `total` from `start` (with `children`, the helpers it
/// started too) and asks its pipe for `Status`; each line goes to `csv` as it is taken.
fn spawn_sampler(
    core: u32,
    pipe: String,
    children: bool,
    total: u32,
    start: Instant,
    mut csv: std::fs::File,
    flags: Arc<Flags>,
) -> JoinHandle<Sampled> {
    std::thread::spawn(move || {
        let mut got = Sampled {
            core: Vec::new(),
            hook_lost: 0,
            notes: Vec::new(),
        };
        let (mut status_unavailable, mut no_user_objects) = (false, false);
        for minute in 0..=total {
            sleep_until(start + minutes(minute), &flags);
            if flags.stop.load(Ordering::SeqCst) {
                break;
            }
            let cycle = flags.ran.swap(false, Ordering::SeqCst) | flags.busy.load(Ordering::SeqCst);
            let Some(sample) = sys::sample_process(core, minute) else {
                got.notes.push(format!(
                    "minute {minute}: Core could not be sampled (gone?)"
                ));
                break;
            };
            let sample = Sample { cycle, ..sample };
            if sample.user_objects == 0 && !no_user_objects {
                no_user_objects = true;
                got.notes.push(format!(
                    "minute {minute}: GetGuiResources gave 0 USER objects (failed?)"
                ));
            }
            let mut lines = vec![soak::csv_line("facet", &sample)];
            if children {
                let ui = Some(flags.ui.load(Ordering::SeqCst)).filter(|&p| p != 0);
                let helpers = [
                    ("facet-video", sys::find_child_process(core, VIDEO_EXE)),
                    ("facet-ui", ui),
                ];
                for (name, p) in helpers {
                    if let Some(s) = p.and_then(|p| sys::sample_process(p, minute)) {
                        lines.push(soak::csv_line(name, &Sample { cycle, ..s }));
                    }
                }
            }
            for l in &lines {
                let _ = writeln!(csv, "{l}");
            }
            let _ = csv.flush();
            got.core.push(sample);
            match snip_ipc::send(&pipe, &Request::Status, 2000) {
                Ok(Reply::Status { hook_alive, .. }) => {
                    if !hook_alive {
                        got.hook_lost += 1;
                        got.notes
                            .push(format!("minute {minute}: Status says the hook is gone"));
                    }
                }
                Ok(other) if !status_unavailable => {
                    status_unavailable = true;
                    got.notes
                        .push(format!("minute {minute}: Status answered {other:?}"));
                }
                Err(e) if !status_unavailable => {
                    status_unavailable = true;
                    got.notes.push(format!(
                        "minute {minute}: Core's pipe did not answer Status ({e:?}); hook \
                         not checked from then on when it fails"
                    ));
                }
                _ => {}
            }
        }
        got
    })
}

/// Writes the summary beside the CSV and prints it; true when the verdict is a pass.
fn finish(
    out: &Path,
    what: &str,
    sampled: Sampled,
    failed: u32,
    mut notes: Vec<String>,
) -> Result<bool, String> {
    notes.extend(sampled.notes);
    let v = soak::analyse(&sampled.core, failed, sampled.hook_lost);
    // The machine's line under the title: `provisional` unless at Normal priority on every
    // core (the user's own terminal).
    let text = soak::summary(what, sampled.core.len(), &v, &notes).replacen(
        "

",
        &format!(
            "

{}

",
            sys::header()
        ),
        1,
    );
    let path: PathBuf = out.with_extension("md");
    std::fs::write(&path, &text).map_err(|e| format!("write {}: {e}", path.display()))?;
    println!("{text}");
    println!("soak: {} and {}", out.display(), path.display());
    Ok(soak::judge(&v) == soak::Outcome::Pass)
}
