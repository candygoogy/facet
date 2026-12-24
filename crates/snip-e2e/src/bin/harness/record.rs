//! Screen recordings, end to end, and the steps `rec_test.rs`
//! shares with them: the overlay opened on its Record side, a zone chosen and Start pressed,
//! the recording waited for, stopped, and its clip found in a recordings folder of the run's
//! own (`<dir>\Recordings`, deleted with the scratch folder).
//!
//! Only the test pattern is ever recorded: every recording is of the animated pattern
//! (`pattern.exe --video`), whose window covers the zone, over the still pattern on every
//! monitor. A [`Guard`] owns that pattern from just before a recording is asked for until
//! the test's helper is confirmed ended, on every path, an error or a panic included
//! (`snip_e2e::rec_guard`); every wait while a recording may run looks at the pattern every
//! 100 ms and throws the recording away at once when it no longer covers the desktop. The
//! microphone is always off (D3), and system sound too unless the case needs the sound
//! track. Every notice goes to the corner card, never to Windows' notification centre.
//!
//! A recording opens and stops with Win+Shift+R, as the user's do: the recording cases'
//! settings take the key (`take_record_key`). Over the full-screen foreground pattern
//! it records the monitor immediately, without an overlay or countdown.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use snip_e2e::rec_guard::{Helper, Recording, WATCH_STEP, WallClock, Watched, watch};
use snip_e2e::sys;
use snip_geometry::Rect;
use snip_ipc::{VideoProtocol, VideoRequest, send_as, session_pipe_name};

use super::{Ctx, OVERLAY_SHOWN, Proc, drag, line, wait, wait_idle};

/// The helper's program file, started by the test copy of Core.
const HELPER_EXE: &str = "facet-video.exe";
/// The class of the animated pattern's window.
const VIDEO_CLASS: &str = "snip-e2e-pattern-video";
/// The corner card's class.
const CARD: &str = "snip.preview";

/// Core's line once a job went to the helper.
const JOB_SENT: &[&str] = &["record: job sent"];
/// Core's line once the helper reported the clip saved.
pub(super) const CLIP_SAVED: &[&str] = &["record: clip saved"];
/// Core's line once the helper reported the recording thrown away.
const DISCARDED: &[&str] = &["record: discarded"];
/// Core's line when the helper ended during a recording.
pub(super) const HELPER_CRASHED: &[&str] = &["record: facet-video.exe ended during a recording"];
/// The helper's line once frames are being recorded (after any countdown).
const RECORDING: &[&str] = &["recording since_main_ms="];
/// The helper's line once its countdown runs.
const COUNTDOWN: &[&str] = &["state=Countdown"];
/// The helper's line once a clip is saved, with its remux time.
pub(super) const SAVED: &[&str] = &["recording saved", "remux_ms="];

/// How long a helper started cold, its countdown included, may take to record.
const START_LIMIT: Duration = Duration::from_secs(10);
/// How long the end of a recording may take: the remux of a long 4K clip included.
pub(super) const SAVE_LIMIT: Duration = Duration::from_secs(90);
/// How long an ended helper may take to be gone.
const END_LIMIT: Duration = Duration::from_secs(5);
/// How long the helper may take to finish its own work before it is ended (ms).
const SETTLE_LIMIT_MS: u32 = 5000;

// ---------- The guard ----------

/// The test's recording helper: the test copy of Core's child, reached on the test's own
/// helper pipe.
pub(super) struct TestHelper {
    /// The test copy of Core.
    core: u32,
    /// Its helper's pipe, `None` when the name could not be made.
    pipe: Option<String>,
}

impl Helper for TestHelper {
    fn discard(&mut self) {
        if let Some(pipe) = &self.pipe {
            let _ = send_as::<VideoProtocol>(pipe, &VideoRequest::Discard, 1000);
        }
    }

    /// `Finish`, as Core sends when quitting: the helper answers once its workers are done
    /// (a discard's file deleted) and leaves. Ended anyway by [`Helper::end`] after.
    fn settle(&mut self) {
        if let Some(pipe) = &self.pipe {
            let _ = send_as::<VideoProtocol>(pipe, &VideoRequest::Finish, SETTLE_LIMIT_MS);
        }
    }

    fn end(&mut self) -> bool {
        end_test_helper(self.core)
    }
}

/// Ends every `facet-video.exe` the process `core` started (the test copy of Core's helper,
/// never the user's) and waits until each is gone: true once none runs.
pub(super) fn end_test_helper(core: u32) -> bool {
    // One that ends as it is found makes another look worth it.
    for _ in 0..4 {
        match sys::find_child_process(core, HELPER_EXE) {
            None => return true,
            Some(helper) => {
                sys::end_process_and_wait(helper, 1, END_LIMIT);
            }
        }
    }
    sys::find_child_process(core, HELPER_EXE).is_none()
}

/// A recording and the pattern it records: see the module's notes.
pub(super) type Guard = Recording<TestHelper, Proc>;

/// Takes `pattern` before a recording by the test copy of Core `pid` is asked for.
pub(super) fn guard(ctx: &Ctx, pid: u32, pattern: Proc) -> Guard {
    let helper = TestHelper {
        core: pid,
        pipe: helper_pipe(ctx).ok(),
    };
    Recording::new(helper, pattern, ctx.halt.clone())
}

// ---------- Ctrl+C ----------

/// The running test copy of Core, 0 when none: for the console handler.
static RUN_CORE: AtomicU32 = AtomicU32::new(0);
/// The running pattern, 0 when none: for the console handler.
static RUN_PATTERN: AtomicU32 = AtomicU32::new(0);

/// Notes the test copy of Core just started.
pub(super) fn note_core(pid: u32) {
    RUN_CORE.store(pid, Ordering::SeqCst);
}

/// Notes the pattern just started.
pub(super) fn note_pattern(pid: u32) {
    RUN_PATTERN.store(pid, Ordering::SeqCst);
}

/// Forgets `pid` once the process is ended, so no later Ctrl+C ends another process that
/// gets its number.
pub(super) fn forget_pid(pid: u32) {
    let _ = RUN_CORE.compare_exchange(pid, 0, Ordering::SeqCst, Ordering::SeqCst);
    let _ = RUN_PATTERN.compare_exchange(pid, 0, Ordering::SeqCst, Ordering::SeqCst);
}

/// Ctrl+C, Ctrl+Break or a closed console while the harness runs: the pattern (with no
/// console of its own to hear them, `pattern_launch`) stays while `emergency_stop` throws the
/// recording away and ends the test's helper and Core; then the pattern ends and the run's
/// clips are deleted. The default handler then ends the harness.
pub(super) fn on_console_break(ctx: &Ctx) {
    let (pipe, recordings, halt) = (helper_pipe(ctx).ok(), recordings(ctx), ctx.halt.clone());
    let installed = sys::on_console_break(move || {
        let core = RUN_CORE.load(Ordering::SeqCst);
        let mut helper = TestHelper {
            core,
            pipe: pipe.clone(),
        };
        eprintln!("harness: stopped from the console; ending the test recording first");
        snip_e2e::rec_guard::emergency_stop(
            &mut helper,
            &halt,
            || core == 0 || sys::end_process_and_wait(core, 1, END_LIMIT),
            || {
                let pattern = RUN_PATTERN.load(Ordering::SeqCst);
                if pattern != 0 {
                    sys::end_process_and_wait(pattern, 1, END_LIMIT);
                }
            },
            || {
                let _ = std::fs::remove_dir_all(&recordings);
            },
        );
    });
    if !installed {
        eprintln!("harness: no console handler: Ctrl+C would not end the recording first");
    }
}

/// Lets `length` go by while the recording runs, looking at the pattern every 100 ms. Errs
/// at once when it no longer covers the desktop: the caller's [`Guard`] then throws the
/// recording away as it drops.
pub(super) fn hold(ctx: &Ctx, length: Duration) -> Result<(), String> {
    match watch(
        length,
        WATCH_STEP,
        &mut WallClock::start(),
        || ctx.pattern_covers(),
        || false,
    ) {
        Watched::Elapsed | Watched::Done => Ok(()),
        Watched::PatternLost(at) => Err(pattern_lost(at)),
    }
}

/// [`wait::Log::wait_for_more`] while a recording may run: the pattern is looked at every
/// 100 ms too, and the wait ends at once when it no longer covers the desktop.
fn watched_line(
    ctx: &Ctx,
    log: &wait::Log,
    parts: &[&str],
    before: &wait::Mark,
    limit: Duration,
) -> Result<String, String> {
    let mut last = None;
    let seen = watch(
        limit,
        WATCH_STEP,
        &mut WallClock::start(),
        || ctx.pattern_covers(),
        || {
            last = log.newer_than(parts, before);
            last.is_some()
        },
    );
    match seen {
        Watched::Done => Ok(last.unwrap_or_default()),
        Watched::Elapsed => Err(format!(
            "log line {parts:?}: not within {:.1} s",
            limit.as_secs_f64()
        )),
        Watched::PatternLost(at) => Err(pattern_lost(at)),
    }
}

fn pattern_lost(at: Duration) -> String {
    format!(
        "the pattern stopped covering the screen {:.1} s into the wait; the recording was \
         thrown away",
        at.as_secs_f64()
    )
}

/// The test helper's pipe.
fn helper_pipe(ctx: &Ctx) -> Result<String, String> {
    let core = session_pipe_name(Some(&ctx.data)).map_err(|e| format!("Core's pipe: {e:?}"))?;
    Ok(snip_ipc::video_pipe_name(&core))
}

// ---------- Settings ----------

/// What a recording case's `[recording]` table says.
pub(super) struct RecordSettings {
    /// `[screenshots] mode`: the mode Win+Shift+R opens in.
    pub mode: &'static str,
    /// What the case asks for.
    pub asked: Asked,
    /// Where clips go.
    pub folder: PathBuf,
}

/// What a recording case asks for.
#[derive(Debug, Clone, Copy)]
pub(super) struct Asked {
    /// 30 or 60.
    pub fps: u8,
    /// The 3-2-1 countdown.
    pub countdown: bool,
    /// System sound: on only for a case that needs the sound track (the pattern's tone).
    pub system_sound: bool,
}

impl RecordSettings {
    /// The lines that end the `[screenshots]` table (the corner card for every notice) and
    /// the `[recording]` table. The microphone is always off, and a stopped clip shows its
    /// card rather than opening a clip window over the next case.
    pub fn toml(&self) -> String {
        format!(
            "notification = \"card\"\n\
             [recording]\nenabled = true\nfps = {}\nsystem_sound = {}\nmicrophone = false\n\
             pointer = true\ncountdown = {}\nfolder = '{}'\nafter_stop = \"notify\"\n",
            self.asked.fps,
            self.asked.system_sound,
            self.asked.countdown,
            self.folder.display()
        )
    }
}

/// The run's recordings folder: `Recordings` beside the run's `Screenshots`.
pub(super) fn recordings(ctx: &Ctx) -> PathBuf {
    ctx.shots.with_file_name("Recordings")
}

/// What a recording covers.
#[derive(Debug, Clone, Copy)]
pub(super) enum Zone {
    /// The primary monitor, in Full screen mode.
    FullScreen,
    /// A rectangle dragged in Rectangle mode.
    Rect(Rect),
}

impl Zone {
    pub(super) fn mode(self) -> &'static str {
        match self {
            Zone::FullScreen => "full-screen",
            Zone::Rect(_) => "rectangle",
        }
    }
}

/// The pattern with the animated window over the primary monitor (`extra`: `--size WxH`,
/// `--stripe-frames 2`).
pub(super) fn start_video_pattern(ctx: &Ctx, extra: &[&str]) -> Result<Proc, String> {
    let mut a = vec!["--video"];
    a.extend_from_slice(extra);
    ctx.start_pattern(&a)
}

/// The animated window's client area on the virtual desktop.
pub(super) fn video_window(ctx: &Ctx) -> Result<Rect, String> {
    let h = sys::windows_of(ctx.pattern_pid.get(), VIDEO_CLASS)
        .into_iter()
        .find(|&h| sys::is_visible(h))
        .ok_or("the animated pattern's window is missing")?;
    let [left, top, right, bottom] =
        sys::client_rect(h).ok_or("the animated pattern's window has no place")?;
    Ok(Rect {
        left,
        top,
        right,
        bottom,
    })
}

/// The settings of a recording case, the folder emptied first.
pub(super) fn settings(ctx: &Ctx, zone: Zone, asked: Asked) -> Result<(), String> {
    let folder = recordings(ctx);
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir_all(&folder).map_err(|e| format!("create {}: {e}", folder.display()))?;
    ctx.write_record_settings(&RecordSettings {
        mode: zone.mode(),
        asked,
        folder,
    })
}

// ---------- Steps ----------

/// Starts directly over a full-screen game, otherwise chooses the zone on the Record
/// overlay and presses Enter. Returns once Core has sent the job, with its rectangle (the
/// primary monitor for Full screen). The pointer is then left in the zone's lower middle,
/// clear of the pattern's marks along the top. It takes the [`Guard`] that is to end the
/// recording: from the trigger on, one may start. It presses no Esc on a failure: Esc comes
/// only once the guard has ended the recording (the case runner's `close_left_overlay`).
pub(super) fn start(ctx: &Ctx, pid: u32, zone: Zone, _recording: &Guard) -> Result<Rect, String> {
    wait_idle(pid);
    let p = ctx.primary().bounds;
    // Full screen mode selects the monitor under the pointer as the overlay opens.
    sys::move_to(p.left + 100, p.top + 100);
    let shown_before = ctx.log.mark();
    ctx.ready_to_trigger()?;
    sys::press_win_shift_r()
        .then_some(())
        .ok_or("the key press was refused")?;
    if ctx.unfocused {
        let job = watched_line(ctx, &ctx.log, JOB_SENT, &shown_before, wait::LIMIT)
            .map_err(|e| format!("no instant recording job: {e}"))?;
        if !job.contains("quiet_game=true") || !job.contains("countdown=false") {
            return Err(format!("expected a quiet job without countdown: {job}"));
        }
        if sys::any_visible(pid, super::OVERLAY)
            || ctx.log.newer_than(OVERLAY_SHOWN, &shown_before).is_some()
        {
            return Err("the Record overlay appeared during a quiet start".to_owned());
        }
        sys::move_to((p.left + p.right) / 2, p.bottom - 40);
        return Ok(p);
    }
    wait::overlay(pid, Duration::from_secs(2))
        .map_err(|e| format!("the Record overlay did not appear: {e}"))?;
    let shown = ctx
        .log
        .wait_for_more(OVERLAY_SHOWN, &shown_before, wait::LIMIT)
        .map_err(|e| format!("the Record overlay shows but did not paint: {e}"))?;
    let opened = snip_e2e::smooth::activation(&shown).unwrap_or("?");
    if opened != ctx.activation() {
        return Err(format!(
            "the Record overlay opened {opened}, not {}, so Enter would not reach it",
            ctx.activation(),
        ));
    }
    let rect = match zone {
        Zone::FullScreen => p,
        Zone::Rect(r) => {
            drag(&line((r.left, r.top), (r.right - 1, r.bottom - 1)))?;
            let settle_ms = ctx.zone_settle_ms.get();
            if settle_ms > 0 {
                hold(ctx, Duration::from_millis(u64::from(settle_ms)))?;
            }
            r
        }
    };
    sys::press_enter();
    watched_until(ctx, Duration::from_secs(2), || {
        !sys::any_visible(pid, super::OVERLAY)
    })
    .map_err(|e| format!("the overlay did not close on Enter (it opened {opened}): {e}"))?;
    watched_line(ctx, &ctx.log, JOB_SENT, &shown_before, wait::LIMIT)
        .map_err(|e| format!("no job went to the helper: {e}"))?;
    sys::move_to((rect.left + rect.right) / 2, rect.bottom - 40);
    Ok(rect)
}

/// Waits until the helper records (its countdown over): a fresh line after the mark.
fn wait_recording(ctx: &Ctx, before: wait::Mark) -> Result<(), String> {
    watched_line(ctx, &ctx.helper_log, RECORDING, &before, START_LIMIT)
        .map(drop)
        .map_err(|e| format!("the recording did not begin: {e}"))
}

/// [`start`], then [`wait_recording`]: returns once frames are being recorded. `recording`
/// ends a recording that went wrong.
pub(super) fn begin(ctx: &Ctx, pid: u32, zone: Zone, recording: &Guard) -> Result<Rect, String> {
    let begun = ctx.helper_log.mark();
    let rect = start(ctx, pid, zone, recording)?;
    wait_recording(ctx, begun)?;
    Ok(rect)
}

/// Stops the recording `_recording` guards with Win+Shift+R.
pub(super) fn stop(_recording: &Guard) -> Result<(), String> {
    sys::press_win_shift_r()
        .then_some(())
        .ok_or_else(|| "the key press was refused".to_owned())
}

/// Waits up to `limit` for `done` while a recording may run, the pattern watched as in
/// [`hold`].
fn watched_until(ctx: &Ctx, limit: Duration, done: impl FnMut() -> bool) -> Result<(), String> {
    match watch(
        limit,
        WATCH_STEP,
        &mut WallClock::start(),
        || ctx.pattern_covers(),
        done,
    ) {
        Watched::Done => Ok(()),
        Watched::Elapsed => Err(format!("not within {:.1} s", limit.as_secs_f64())),
        Watched::PatternLost(at) => Err(pattern_lost(at)),
    }
}

/// After a case: an overlay it left open (a failure before or at Enter) is closed with
/// Esc. Run only once the case's [`Guard`] has ended its recording, and never once the run
/// is halted (`rec_guard::run_until_halted`).
pub(super) fn close_left_overlay(pid: u32) {
    if sys::any_visible(pid, super::OVERLAY) {
        sys::press_key(0x1B);
        let _ = wait::window(pid, super::OVERLAY, false, wait::LIMIT);
    }
}

/// A finished recording: the clip, and the helper's "recording saved" line (its remux time,
/// its own frame counts).
pub(super) struct Made {
    pub clip: PathBuf,
    pub saved_line: String,
}

/// Records `zone` over `pattern` for `length` after its countdown and stops: the clip, once
/// Core has its report and the test's helper is ended. Any way out before that throws the
/// recording away before the pattern goes ([`Guard`]).
pub(super) fn record(
    ctx: &Ctx,
    pid: u32,
    zone: Zone,
    length: Duration,
    pattern: Proc,
) -> Result<Made, String> {
    let (saved_before, helper_saved_before) = (ctx.log.mark(), ctx.helper_log.mark());
    let recording = guard(ctx, pid, pattern);
    begin(ctx, pid, zone, &recording)?;
    hold(ctx, length)?;
    // A quiet start must also have left the game in front. Do not steal it back.
    if ctx.unfocused && ctx.covering_pattern() != Some(sys::foreground_window()) {
        return Err("the full-screen pattern lost the foreground before Stop".to_owned());
    }
    stop(&recording)?;
    let saved = watched_line(ctx, &ctx.log, CLIP_SAVED, &saved_before, SAVE_LIMIT)
        .map_err(|e| format!("Core heard of no saved clip: {e}"))?;
    if ctx.unfocused && !saved.contains("stopped=User") {
        return Err(format!(
            "the quiet recording did not stop on the key: {saved}"
        ));
    }
    let saved_line = watched_line(
        ctx,
        &ctx.helper_log,
        SAVED,
        &helper_saved_before,
        wait::LIMIT,
    )
    .unwrap_or_default();
    drop(recording.finish()?);
    let clip = one_clip(&recordings(ctx))?;
    Ok(Made { clip, saved_line })
}

/// The one file in `folder`, which must be named as a recording.
pub(super) fn one_clip(folder: &Path) -> Result<PathBuf, String> {
    let files = super::list_files(folder);
    match files.as_slice() {
        [one] => {
            let name = one
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            if snip_e2e::is_recording_name(&name) {
                Ok(one.clone())
            } else {
                Err(format!("the clip is named {name:?}, not as a recording"))
            }
        }
        [] => Err("no clip in the recordings folder".to_owned()),
        more => Err(format!(
            "{} files in the recordings folder, not one",
            more.len()
        )),
    }
}

/// Ends the helper the test copy of Core started, as a crash would, and waits for Core to
/// log it; then checks that Core is alive and its card says so.
fn end_helper(ctx: &Ctx, pid: u32) -> Result<(), String> {
    let before = ctx.log.mark();
    let helper = sys::find_child_process(pid, HELPER_EXE)
        .ok_or("no facet-video.exe started by the test copy of Facet")?;
    if !sys::end_process_and_wait(helper, 1, END_LIMIT) {
        return Err("facet-video.exe could not be ended".to_owned());
    }
    watched_line(ctx, &ctx.log, HELPER_CRASHED, &before, wait::LIMIT)
        .map_err(|e| format!("Core did not notice the helper's end: {e}"))?;
    if !sys::process_running(pid) {
        return Err("Facet ended with its helper".to_owned());
    }
    wait::window(pid, CARD, true, wait::LIMIT)
        .map_err(|e| format!("no \"Recording stopped\" card: {e}"))
}

/// [`end_helper`], then [`overlay_still_opens`]: what Core did once its helper crashed.
/// `recording` hands the pattern back only once no helper of the test runs; on an error it
/// throws the recording away first.
pub(super) fn crash(ctx: &Ctx, pid: u32, recording: Guard) -> Result<(), String> {
    end_helper(ctx, pid)?;
    let pattern = recording.finish()?;
    overlay_still_opens(ctx, pid, pattern)
}

/// Win+Shift+S still opens the overlay; it is then closed with Esc. The animated pattern
/// ends on Esc, so `pattern` is ended first: the overlay shows the frozen pattern and
/// nothing is captured after it.
fn overlay_still_opens(ctx: &Ctx, pid: u32, pattern: Proc) -> Result<(), String> {
    let (mode, quick_markup) = after_crash_overlay();
    ctx.write_settings(mode, quick_markup)?;
    wait_idle(pid);
    let opened = super::trigger_and_wait_for_overlay(ctx, pid, true);
    drop(pattern);
    if sys::any_visible(pid, super::OVERLAY) {
        sys::press_key(0x1B);
        let _ = wait::window(pid, super::OVERLAY, false, wait::LIMIT);
    }
    opened
}

/// The screenshot settings the overlay is checked with after the helper was ended:
/// Rectangle, so the overlay shows and paints whatever mode the recording used (Full screen
/// with Quick markup off would copy at once and never paint).
pub(super) fn after_crash_overlay() -> (&'static str, bool) {
    ("rectangle", false)
}

/// Deletes every clip in the run's recordings folder.
pub(super) fn delete_clips(ctx: &Ctx) {
    for f in super::list_files(&recordings(ctx)) {
        let _ = std::fs::remove_file(f);
    }
}

// ---------- End to end ----------

/// The zone the e2e cases record: the animated window's client area, 1280 by 720.
const E2E_SIZE: &str = "1280x720";
/// How long the e2e clip records.
const E2E_SECONDS: f64 = 4.0;
/// How far its length may be off.
const E2E_SLACK: f64 = 0.3;
/// When the helper is ended in the crash case.
const E2E_KILL_AT: Duration = Duration::from_secs(3);

/// One e2e recording case.
type RecordCase = fn(&Ctx, u32) -> Result<(), String>;

/// One e2e case's name and result.
type CaseResult = (String, Result<(), String>);

/// The recording cases, each over a pattern of its own; the clips are deleted after each,
/// and an overlay a failed case left open is closed. A pattern kept on the screen ends them
/// at once: the results so far and why.
pub(super) fn e2e_cases(ctx: &Ctx, pid: u32) -> (Vec<CaseResult>, Option<String>) {
    let countdown: [(&str, RecordCase); 2] = [
        (
            "recording, stopped during the countdown: no file",
            countdown_stop_case,
        ),
        (
            "recording, Esc during the countdown: no file",
            countdown_esc_case,
        ),
    ];
    let mut cases: Vec<(&str, RecordCase)> = Vec::new();
    if ctx.unfocused {
        cases.push(("recording, quiet full screen, 4 s", saved_clip_case));
        for (name, _) in countdown {
            println!("SKIP {name}: quiet full-screen recording has no countdown");
        }
        cases.push((
            "recording, quiet full screen, helper ended at second 3",
            helper_crash_case,
        ));
    } else {
        cases.push(("recording, 1280x720 zone, 4 s", saved_clip_case));
        cases.extend(countdown);
        cases.push(("recording, helper ended at second 3", helper_crash_case));
    }
    let ran = snip_e2e::rec_guard::run_until_halted(
        &ctx.halt,
        cases,
        |(name, case)| {
            let result = case(ctx, pid);
            if result.is_err() {
                ctx.check_after_failure();
            }
            delete_clips(ctx);
            (name.to_owned(), result)
        },
        || close_left_overlay(pid),
    );
    match ran {
        Ok(done) => (done, None),
        Err((done, why)) => (done, Some(why)),
    }
}

/// A sized video window would take the foreground and leave the coloured desktop pattern
/// around it. The full-screen animated pattern does not activate.
fn e2e_pattern(ctx: &Ctx) -> Result<(Proc, Zone), String> {
    if ctx.unfocused {
        Ok((start_video_pattern(ctx, &[])?, Zone::FullScreen))
    } else {
        let pattern = start_video_pattern(ctx, &["--size", E2E_SIZE])?;
        Ok((pattern, Zone::Rect(video_window(ctx)?)))
    }
}

/// Start, 4 s, stop: one clip named as a recording, 4 s long, with sound, a plain MP4, and
/// nothing but the grey pattern in it (no border, bar or countdown).
fn saved_clip_case(ctx: &Ctx, pid: u32) -> Result<(), String> {
    let (pattern, zone) = e2e_pattern(ctx)?;
    // System sound on: the clip must have its sound track.
    let asked = Asked {
        fps: 60,
        countdown: true,
        system_sound: true,
    };
    settings(ctx, zone, asked)?;
    let made = record(
        ctx,
        pid,
        zone,
        Duration::from_secs_f64(E2E_SECONDS),
        pattern,
    )?;
    let r = snip_media::inspect(&made.clip).map_err(|e| format!("inspect: {e}"))?;
    let held = snip_e2e::rec_check::seconds(r.duration);
    let mut why = Vec::new();
    let expected = match zone {
        Zone::FullScreen => ctx.primary().bounds,
        Zone::Rect(r) => r,
    };
    if r.size != expected.size() || r.frames == 0 {
        why.push(format!("expected video at {:?}", expected.size()));
    }
    if (held - E2E_SECONDS).abs() > E2E_SLACK {
        why.push(format!(
            "{held:.3} s long, not {E2E_SECONDS} ± {E2E_SLACK} s"
        ));
    }
    if !r.has_audio {
        why.push("no sound track".to_owned());
    }
    if r.fragmented {
        why.push("still fragmented".to_owned());
    }
    if r.coloured_pixels != 0 {
        why.push(format!("{} coloured pixels", r.coloured_pixels));
    }
    if why.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "{} ({})",
            why.join("; "),
            snip_e2e::rec_check::describe(&r)
        ))
    }
}

/// Starts a recording of a 1280 by 720 zone over the still pattern and waits for the
/// countdown; `cancel` then ends it. Core must hear of it thrown away, and no file may
/// stay.
fn countdown_case(
    ctx: &Ctx,
    pid: u32,
    cancel: impl FnOnce(&Guard) -> Result<(), String>,
) -> Result<(), String> {
    // The still pattern only: the animated one ends on Esc, and nothing is recorded.
    let pattern = ctx.start_pattern(&[])?;
    let p = ctx.primary().bounds;
    let zone = Zone::Rect(Rect {
        left: p.left + 100,
        top: p.top + 100,
        right: p.left + 1380,
        bottom: p.top + 820,
    });
    let asked = Asked {
        fps: 60,
        countdown: true,
        system_sound: false,
    };
    settings(ctx, zone, asked)?;
    let (counting, discarded) = (ctx.helper_log.mark(), ctx.log.mark());
    let recording = guard(ctx, pid, pattern);
    start(ctx, pid, zone, &recording)?;
    watched_line(ctx, &ctx.helper_log, COUNTDOWN, &counting, START_LIMIT)
        .map_err(|e| format!("no countdown: {e}"))?;
    cancel(&recording)?;
    watched_line(ctx, &ctx.log, DISCARDED, &discarded, wait::LIMIT)
        .map_err(|e| format!("Core heard of nothing thrown away: {e}"))?;
    drop(recording.finish()?);
    let left: Vec<String> = super::list_files(&recordings(ctx))
        .iter()
        .map(|f| {
            let bytes = std::fs::metadata(f).map_or(0, |m| m.len());
            let name = f.file_name().map(|n| n.to_string_lossy().into_owned());
            format!("{} ({bytes} bytes)", name.unwrap_or_default())
        })
        .collect();
    if left.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "{} files left in the recordings folder: {}",
            left.len(),
            left.join(", ")
        ))
    }
}

/// Win+Shift+R during the countdown (the helper turns the stop into a discard).
fn countdown_stop_case(ctx: &Ctx, pid: u32) -> Result<(), String> {
    countdown_case(ctx, pid, stop)
}

/// Esc during the countdown: Core's keyboard hook takes it and sends `Discard`.
fn countdown_esc_case(ctx: &Ctx, pid: u32) -> Result<(), String> {
    // The still pattern under the countdown does not close on Esc.
    countdown_case(ctx, pid, |_| {
        sys::press_key(0x1B)
            .then_some(())
            .ok_or_else(|| "the key press was refused".to_owned())
    })
}

/// The helper ended at second 3 of a recording: Core lives on and says "Recording stopped",
/// Win+Shift+S still opens the overlay, and the fragmented clip opens and holds at least 1 s.
fn helper_crash_case(ctx: &Ctx, pid: u32) -> Result<(), String> {
    let (pattern, zone) = e2e_pattern(ctx)?;
    let asked = Asked {
        fps: 60,
        countdown: true,
        system_sound: false,
    };
    settings(ctx, zone, asked)?;
    let recording = guard(ctx, pid, pattern);
    begin(ctx, pid, zone, &recording)?;
    // The recording's length before the crash, the pattern watched throughout.
    hold(ctx, E2E_KILL_AT)?;
    let core = crash(ctx, pid, recording);
    let clip = one_clip(&recordings(ctx));
    let report = clip
        .as_ref()
        .map_err(Clone::clone)
        .and_then(|c| snip_media::inspect(c).map_err(|e| e.to_string()));
    let why = snip_e2e::rec_check::judge_kill(
        report.as_ref().map_err(String::as_str),
        1.0,
        core.as_ref().map(|_| ()).map_err(String::as_str),
    );
    if why.is_empty() {
        Ok(())
    } else {
        Err(why.join("; "))
    }
}
