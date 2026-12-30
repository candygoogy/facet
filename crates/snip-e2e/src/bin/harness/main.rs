//! The end-to-end harness, the benchmark, the smoothness measurement
//! (`smooth.rs`), the split probe (`split.rs`) and the recording test (`rec_test.rs`).
//! `cargo xtask e2e`, `cargo xtask bench`, `cargo xtask smooth` (`--split`: the probe) and
//! `cargo xtask rec-test` build the programs and run this one.
//!
//! ```text
//! harness e2e    --snip <facet.exe> --pattern <pattern.exe> --dir <scratch folder>
//!                [--unfocused] [--only zones|pointer|window|file|editor|pin|reading]
//! harness bench  --snip <facet.exe> --pattern <pattern.exe> --dir <scratch folder> --out <file>
//!                [--runs 100] [--idle-minutes 60] [--tool snip|snipping-tool] [--unfocused]
//!                [--gap-seconds N] [--region full]
//! harness smooth --snip <facet.exe> --pattern <pattern.exe> --dir <scratch folder>
//!                [--out <file>] [--only <name,...>] [--no-recorder] [--unfocused]
//! harness split  --snip <facet.exe> --pattern <pattern.exe> --dir <scratch folder>
//!                [--out <file>]
//! harness rec-test --snip <facet.exe> --pattern <pattern.exe> --dir <scratch folder>
//!                [--out <file>] [--seconds 120] [--countdown-runs N]
//! harness demo   --snip <facet.exe> --pattern <pattern.exe> --dir <scratch folder>
//!                --out <folder> [--only <take,...>] [--wide]
//! harness soak   --snip <facet.exe> --pattern <pattern.exe> --dir <scratch folder>
//!                --out <file.csv> --active|--passive --hours N [--interval-minutes 10]
//!                [--with-recording] [--with-ui] [--with-editor]
//! ```
//!
//! `soak` (`soak.rs`) takes over the screen only with `--active`. `demo` (`demo.rs`) films
//! the README's takes over the demo backdrop (`cargo xtask demo`).
//!
//! `bench --gap-seconds N` waits N seconds before each key press, with no input, once
//! snip's overlay, toast and card are gone: past Core's idle trim (10 s after the last
//! drawing), each press measures the overlay after the renderer gave its memory back.
//!
//! `bench --region full` measures a whole-screen capture instead of the 400 x 300
//! selection: plain PrtScn with "PrtScn takes the whole screen at once" and auto-save on,
//! from the key to the picture on the clipboard (`confirm_to_clipboard_ms`, so
//! `bench-diff` compares it), to the PNG file saved (`confirm_to_saved_ms`), Core's own
//! `read_ms` and `copy_ms` (its `capture: after confirm` line), and Core's peak private
//! bytes over the run.
//!
//! All four take over the screen, the keyboard and the clipboard: run them only when nobody
//! uses the PC. The pattern covers every monitor before any key is pressed, so only the pattern
//! is ever captured. Every capture is deleted afterwards, and the scratch folder with it.
//!
//! snip's overlay opens focused, as in real use: the pattern's small focus window holds the
//! foreground, not its main window, which covers every monitor and would count as a
//! full-screen program (over which snip opens the overlay without the focus). Before each
//! key the harness brings that focus window in front and checks it is there, and stops the
//! run when another copy of Facet runs, whose hook would take the key
//! ([`Ctx::ready_to_trigger`]); and every overlay must open as expected: the e2e cases fail
//! otherwise, and the smoothness report shows each scenario's activation. `--unfocused`
//! gives the pattern's main window the foreground instead, so every overlay opens as over a
//! full-screen program, without the focus. Win+Shift+R then starts recording directly.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "a test program: failing loudly is how it reports"
)]

mod bench_action;
mod demo;
mod editor;
mod file;
mod memory;
mod pin;
mod pointer;
mod reading;
mod rec_test;
mod record;
mod recovery;
mod smooth;
mod soak;
mod split;
mod startup;
mod text;
mod wait;
mod window;
mod zones;

use std::io::{BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode};
use std::time::{Duration, Instant};

use snip_e2e::dda::Duplication;
use snip_e2e::sys::{self, Qpc};
use snip_e2e::{
    PATTERN_FOCUS_CLASS, PATTERN_READY_TITLE, is_provisional, is_screenshot_name, median_p95,
    pattern_pixel, pattern_position,
};
use snip_geometry::{Bitmap, Layout, Rect, dip_to_px};

const USAGE: &str = "usage: harness e2e|recovery|bench|smooth|split|rec-test|soak|demo|memory --snip <exe> --pattern <exe> \
                     --dir <dir> [--out <file>] [--runs N] [--idle-minutes M] \
                     [--tool snip|snipping-tool] [--gap-seconds N|--pause-s N] [--prefix-lead-ms N] \
                     [--grant-foreground] [--trigger keys|uri] [--scenario picker|pin] [--region full] [--only <name,...>] [--no-recorder] \
                     [--unfocused] [--seconds N] [--countdown-runs N] [--zone-settle-ms N] [--rounds N] [--rest-seconds N] [--active|--passive] [--hours N] \
                     [--interval-minutes M] [--with-recording] [--with-ui] [--with-editor] [--wide]";

/// A pixel channel may differ this much and still count as unchanged (the benchmark probe).
const PROBE_TOLERANCE: i16 = 8;

/// The overlay's window class.
const OVERLAY: &str = "snip-overlay";

/// The line snip logs once it has taken in a changed settings file.
/// Whether Core shows the capture bar's Snip and Record switch: it does with `[recording]
/// enabled`, which is on by default and which the harness's settings never turn off.
const RECORD_SWITCH: bool = true;

/// The capture bar as Core lays it out in Rectangle mode with Quick markup on, on `m`: the
/// harness's one model of it (the colour picker case and the smoothness runs click by it).
pub(crate) fn capture_bar_model(m: &snip_geometry::Monitor) -> snip_render::Bar {
    snip_render::capture_bar(
        m,
        snip_geometry::Mode::Rectangle,
        true,
        RECORD_SWITCH,
        false,
        true,
    )
}

/// The line snip logs once a settings change is applied, its keys included (the keyboard
/// hook installed again when its keys changed): only then may a key go.
const SETTINGS_APPLIED: &[&str] = &["settings: changes applied"];

/// How long [`Ctx::hold_foreground`] tries to bring the requested pattern window in front.
const FOREGROUND_LIMIT: Duration = Duration::from_secs(1);
/// How long it waits after each try.
const FOREGROUND_TRY: Duration = Duration::from_millis(100);

/// Who has the foreground, for an error: its program file name and process id (no window
/// title or class: the window may be anyone's).
fn foreground_owner() -> String {
    match sys::foreground_process() {
        Some((pid, Some(name))) => format!("in front: {name}, process {pid}"),
        Some((pid, None)) => format!("in front: process {pid}"),
        None => "no window in front".to_owned(),
    }
}

/// The line snip logs once the overlay's first frame is painted and its bars prepared.
const OVERLAY_SHOWN: &[&str] = &["overlay: shown, step by step"];

/// The line snip logs once the corner card's entrance has ended (with animations on).
const CARD_AT_REST: &[&str] = &["transient animation", "what=\"card\""];

/// The line an editor logs once its Save has written the file.
const EDITOR_SAVED: &[&str] = &["editor: saved"];

struct Args {
    command: String,
    snip: PathBuf,
    pattern: PathBuf,
    dir: PathBuf,
    out: Option<PathBuf>,
    runs: u32,
    idle_minutes: u32,
    /// `bench`: seconds of idle, with no input, before each key press (0: the short pause
    /// the benchmark always had).
    gap_seconds: u32,
    /// `bench`: how long Win+Shift are held before the S (`sys::DEFAULT_PREFIX_LEAD`, 5 ms,
    /// unless `--prefix-lead-ms` says otherwise).
    prefix_lead_ms: u32,
    /// `bench --grant-foreground`: right before each S the pattern, which holds the
    /// foreground, lets snip take it, so the overlay can be activated by its own show as in
    /// most real opens (injected keys alone give snip no such right).
    grant_foreground: bool,
    /// `bench`: how each open is asked for ([`Trigger`]).
    trigger: Trigger,
    scenario: Option<bench_action::Action>,
    /// `bench --region full`: whole-screen captures (PrtScn) instead of a 400 x 300 one.
    full_screen: bool,
    snipping_tool: bool,
    /// `smooth`: only the scenarios whose names contain one of these. `e2e`: `zones` or `pointer`.
    only: Vec<String>,
    /// `smooth`: the drag scenarios only, without the Desktop Duplication recorder.
    no_recorder: bool,
    /// The pattern's main window, over every monitor, holds the foreground: every overlay
    /// opens as over a full-screen program, without the focus.
    unfocused: bool,
    /// `demo`: every take in the website's frame.
    wide: bool,
    /// `rec-test`: how long each recording lasts.
    seconds: u32,
    /// `rec-test --countdown-runs N`: N short recordings with the countdown, each from a cold
    /// helper, instead of the recording cases (0: the cases).
    countdown_runs: u32,
    /// `rec-test --zone-settle-ms N`: pause after releasing a dragged recording zone before
    /// pressing Enter so the helper can remake its kept encoder for the zone size (0: immediate).
    zone_settle_ms: u32,
    /// `memory --rounds N`: rounds per phase (captures, editors, pins).
    memory_rounds: u32,
    /// `memory --rest-seconds N`: idle rest after each action.
    rest_seconds: u32,
    /// `soak`'s options.
    soak: soak::SoakArgs,
}

/// How `bench` asks for each open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Trigger {
    /// Win+Shift+S, injected: the prefix makes Core's warm sessions first.
    Keys,
    /// `facet.exe --uri ms-screenclip:///?source=PrintScreen`, as Windows runs it for a
    /// link (no Default apps setting involved: the harness runs it): Core opens the
    /// overlay as for PrtScn, with no prefix, so a pause of 15 s or more before it makes a
    /// cold open (its sessions and warm paint made at the freeze). Timed from the launch, so `key_to_overlay_ms`
    /// includes starting that process; `shown_ms` is Core's own time from the request.
    Uri,
}

/// The link `--trigger uri` hands to Core: what Windows runs for PrtScn.
const BENCH_LINK: &str = "ms-screenclip:///?source=PrintScreen";

fn parse_args() -> Result<Args, String> {
    parse_args_from(std::env::args().skip(1))
}

/// [`parse_args`] on the arguments after the program's name.
fn parse_args_from(mut it: impl Iterator<Item = String>) -> Result<Args, String> {
    let command = it.next().ok_or(USAGE)?;
    let mut args = Args {
        command,
        snip: PathBuf::new(),
        pattern: PathBuf::new(),
        dir: PathBuf::new(),
        out: None,
        runs: 100,
        idle_minutes: 60,
        gap_seconds: 0,
        prefix_lead_ms: sys::DEFAULT_PREFIX_LEAD.as_millis() as u32,
        grant_foreground: false,
        trigger: Trigger::Keys,
        scenario: None,
        full_screen: false,
        snipping_tool: false,
        only: Vec::new(),
        no_recorder: false,
        unfocused: false,
        wide: false,
        seconds: rec_test::DEFAULT_SECONDS,
        countdown_runs: 0,
        zone_settle_ms: 0,
        memory_rounds: memory::DEFAULT_ROUNDS,
        rest_seconds: memory::DEFAULT_REST_SECONDS,
        soak: soak::SoakArgs {
            interval_minutes: 10,
            ..Default::default()
        },
    };
    let mut explicit_idle = false;
    while let Some(flag) = it.next() {
        if flag == "--no-recorder" {
            args.no_recorder = true;
            continue;
        }
        if flag == "--unfocused" {
            args.unfocused = true;
            continue;
        }
        if flag == "--wide" {
            args.wide = true;
            continue;
        }
        if flag == "--grant-foreground" {
            args.grant_foreground = true;
            continue;
        }
        let switch = match flag.as_str() {
            "--active" => Some(&mut args.soak.active),
            "--passive" => Some(&mut args.soak.passive),
            "--with-recording" => Some(&mut args.soak.with_recording),
            "--with-ui" => Some(&mut args.soak.with_ui),
            "--with-editor" => Some(&mut args.soak.with_editor),
            _ => None,
        };
        if let Some(on) = switch {
            *on = true;
            continue;
        }
        let value = it.next().ok_or_else(|| format!("{flag} needs a value"))?;
        match flag.as_str() {
            "--snip" => args.snip = value.into(),
            "--pattern" => args.pattern = value.into(),
            "--dir" => args.dir = value.into(),
            "--out" => args.out = Some(value.into()),
            "--runs" => args.runs = value.parse().map_err(|_| "--runs takes a number")?,
            "--seconds" => {
                args.seconds = value
                    .parse()
                    .ok()
                    .filter(|&s| s >= 1)
                    .ok_or("--seconds takes a whole number from 1")?;
            }
            "--countdown-runs" => {
                args.countdown_runs = value
                    .parse()
                    .ok()
                    .filter(|&n| n >= 1)
                    .ok_or("--countdown-runs takes a whole number from 1")?;
            }
            "--zone-settle-ms" => {
                args.zone_settle_ms = value
                    .parse()
                    .ok()
                    .filter(|&ms| ms <= 5000)
                    .ok_or("--zone-settle-ms takes a whole number of ms up to 5000")?;
            }
            "--rounds" => {
                args.memory_rounds = value
                    .parse()
                    .ok()
                    .filter(|&n| n >= 1)
                    .ok_or("--rounds takes a whole number from 1")?;
            }
            "--rest-seconds" => {
                args.rest_seconds = value
                    .parse()
                    .ok()
                    .filter(|&n| n >= 1)
                    .ok_or("--rest-seconds takes a whole number from 1")?;
            }
            "--hours" => {
                args.soak.hours = value
                    .parse()
                    .ok()
                    .filter(|h: &f64| h.is_finite() && *h > 0.0)
                    .ok_or("--hours takes a number above 0")?;
            }
            "--interval-minutes" => {
                args.soak.interval_minutes = value
                    .parse()
                    .ok()
                    .filter(|&m| m >= 1)
                    .ok_or("--interval-minutes takes a whole number from 1")?;
            }
            "--idle-minutes" => {
                explicit_idle = true;
                args.idle_minutes = value.parse().map_err(|_| "--idle-minutes takes a number")?;
            }
            // `--pause-s` is the same idle before each press, under the name the audit used.
            "--gap-seconds" | "--pause-s" => {
                args.gap_seconds = value
                    .parse()
                    .map_err(|_| format!("{flag} takes a whole number of seconds"))?;
            }
            "--scenario" if args.command == "bench" && args.scenario.is_none() => {
                args.scenario = Some(match value.as_str() {
                    "picker" => bench_action::Action::Picker,
                    "pin" => bench_action::Action::Pin,
                    _ => return Err("--scenario takes picker or pin".to_owned()),
                });
            }
            "--trigger" => {
                args.trigger = match value.as_str() {
                    "keys" => Trigger::Keys,
                    "uri" => Trigger::Uri,
                    _ => return Err("--trigger takes keys or uri".to_owned()),
                };
            }
            "--prefix-lead-ms" => {
                args.prefix_lead_ms = value
                    .parse()
                    .ok()
                    .filter(|&ms| ms <= 2000)
                    .ok_or("--prefix-lead-ms takes a whole number of ms up to 2000")?;
            }
            "--region" => match value.as_str() {
                "full" => args.full_screen = true,
                "selection" => args.full_screen = false,
                _ => return Err("--region takes full or selection".to_owned()),
            },
            "--tool" => match value.as_str() {
                "snip" => args.snipping_tool = false,
                "snipping-tool" => args.snipping_tool = true,
                _ => return Err("--tool takes snip or snipping-tool".to_owned()),
            },
            "--only" => {
                let groups: Vec<String> = value
                    .split(',')
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty())
                    .collect();
                if args.command == "e2e"
                    && (groups.is_empty()
                        || !groups.iter().all(|g| {
                            matches!(
                                g.as_str(),
                                "zones"
                                    | "pointer"
                                    | "window"
                                    | "file"
                                    | "editor"
                                    | "pin"
                                    | "reading"
                            )
                        }))
                {
                    return Err(
                        "e2e takes --only zones, pointer, window, file, editor, pin or reading"
                            .to_owned(),
                    );
                }
                args.only = groups;
            }
            _ => return Err(format!("unknown flag {flag}\n{USAGE}")),
        }
    }
    if args.pattern.as_os_str().is_empty() || args.dir.as_os_str().is_empty() {
        return Err(USAGE.to_owned());
    }
    if args.scenario.is_some() {
        if args.unfocused
            || args.full_screen
            || args.snipping_tool
            || args.trigger != Trigger::Keys
            || args.runs == 0
        {
            return Err(
                "--scenario needs at least one focused Facet selection run with keyboard shortcuts"
                    .to_owned(),
            );
        }
        if !explicit_idle {
            args.idle_minutes = 0;
        }
    }
    Ok(args)
}

fn main() -> ExitCode {
    let args = match parse_args() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(2);
        }
    };
    snip_win::set_dpi_awareness().unwrap();
    let result = match args.command.as_str() {
        "e2e" => e2e(&args),
        "recovery" => recovery::run(args),
        "bench" => bench(&args),
        "smooth" => smooth::smooth(&args),
        "split" => split::split(&args),
        "rec-test" => rec_test::rec_test(&args),
        "soak" => soak::soak(&args),
        "demo" => demo::demo(&args),
        "memory" => memory::memory(&args),
        _ => Err(USAGE.to_owned()),
    };
    match result {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(e) => {
            eprintln!("harness: {e}");
            ExitCode::FAILURE
        }
    }
}

// ---------- Programs ----------

/// A child process, ended when dropped.
struct Proc(Child);

impl Proc {
    fn pid(&self) -> u32 {
        self.0.id()
    }
}

impl Drop for Proc {
    /// A test copy of Core ended this way would leave its recording helper running, maybe
    /// recording: the helper it started (its child, never the user's) is ended first.
    fn drop(&mut self) {
        if !record::end_test_helper(self.pid()) {
            eprintln!("harness: the test's facet-video.exe could not be ended");
        }
        if matches!(self.0.try_wait(), Ok(None)) {
            let _ = self.0.kill();
        }
        let _ = self.0.wait();
        record::forget_pid(self.pid());
    }
}

struct Ctx {
    snip: PathBuf,
    pattern: PathBuf,
    data: PathBuf,
    shots: PathBuf,
    layout: Layout,
    clock: Qpc,
    /// The running pattern's process, checked before every key press.
    pattern_pid: std::cell::Cell<u32>,
    /// `--unfocused`: the pattern's main window holds the foreground.
    unfocused: bool,
    /// Set only once the test copy has confirmed isolation. Zero forbids settings writes.
    snip_pid: std::cell::Cell<u32>,
    /// The settings file as last written.
    settings: std::cell::RefCell<String>,
    log: wait::Log,
    /// The recording helper's log.
    helper_log: wait::Log,
    /// `rec-test`: wait after releasing a zone drag before pressing Enter (`--zone-settle-ms`).
    zone_settle_ms: std::cell::Cell<u32>,
    /// Set once a pattern had to be kept on the screen: the run ends, pressing no key.
    halt: snip_e2e::rec_guard::Halt,
}

impl Ctx {
    fn new(args: &Args) -> Result<Ctx, String> {
        // A run stopped hard (before the console handler existed, or killed) may have left a
        // helper recording into its folder: that one must be gone before this run starts.
        let leftover = args.dir.join("Recordings");
        if leftover.exists() {
            std::fs::remove_dir_all(&leftover).map_err(|e| {
                format!(
                    "a previous run left {} and it cannot be deleted ({e}): a facet-video.exe \
                     of that run may still be recording. End it in Task Manager first",
                    leftover.display()
                )
            })?;
        }
        if let Err(e) = std::fs::remove_dir_all(&args.dir)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            return Err(format!("clear scratch folder {}: {e}", args.dir.display()));
        }
        let data = args.dir.join("data");
        let shots = args.dir.join("Screenshots");
        for d in [&data, &shots] {
            std::fs::create_dir_all(d).map_err(|e| format!("create {}: {e}", d.display()))?;
        }
        Ok(Ctx {
            snip: args.snip.clone(),
            pattern: args.pattern.clone(),
            layout: snip_win::monitors().map_err(|e| e.to_string())?,
            clock: Qpc::new(),
            pattern_pid: std::cell::Cell::new(0),
            unfocused: args.unfocused,
            snip_pid: std::cell::Cell::new(0),
            settings: std::cell::RefCell::new(String::new()),
            log: wait::Log::new(&data),
            helper_log: wait::Log::helper(&data),
            zone_settle_ms: std::cell::Cell::new(args.zone_settle_ms),
            halt: snip_e2e::rec_guard::Halt::default(),
            data,
            shots,
        })
        .inspect(record::on_console_break)
    }

    fn virtual_bounds(&self) -> Rect {
        self.layout.virtual_bounds()
    }

    /// The primary monitor: the one at 0,0.
    fn primary(&self) -> &snip_geometry::Monitor {
        self.layout.nearest(snip_geometry::Point { x: 0, y: 0 })
    }

    /// The pattern's pixel at `x`, `y` of the virtual desktop.
    fn expected(&self, x: i32, y: i32) -> [u8; 4] {
        let vb = self.virtual_bounds();
        pattern_pixel((x - vb.left) as u32, (y - vb.top) as u32)
    }

    fn write_settings(&self, mode: &str, quick_markup: bool) -> Result<(), String> {
        self.write_settings_with(mode, quick_markup, true, false)
    }

    /// The settings file, with auto-save and the PrtScn takeover as given. Every capture and
    /// editor starts with Select (`start_tool`), as the cases expect: by default the tool
    /// one case chose would carry into the next, and a click on it opens its flyout instead
    /// of choosing it. While snip runs,
    /// returns once snip has taken the change in (its log line [`SETTINGS_APPLIED`]); a
    /// file as it already was changes nothing, so nothing is waited for.
    fn write_settings_with(
        &self,
        mode: &str,
        quick_markup: bool,
        auto_save: bool,
        print_screen: bool,
    ) -> Result<(), String> {
        self.write_settings_full(mode, quick_markup, auto_save, print_screen, None)
    }

    /// The settings of a recording case: [`Ctx::write_settings`]'s with `[recording]` as
    /// `recording` says (microphone always off, D3), Win+Shift+R taken (the cases open and
    /// stop recordings with it), and every notice on the corner card, never in Windows'
    /// notification centre.
    fn write_record_settings(&self, recording: &record::RecordSettings) -> Result<(), String> {
        self.write_settings_full(recording.mode, false, true, false, Some(recording))
    }

    fn write_settings_full(
        &self,
        mode: &str,
        quick_markup: bool,
        auto_save: bool,
        print_screen: bool,
        recording: Option<&record::RecordSettings>,
    ) -> Result<(), String> {
        // Only a recording case takes Win+Shift+R; the others leave it to Windows.
        let record_key = recording.is_some();
        let mut text = format!(
            "{}\
             [shortcuts]\ntake_print_screen = {print_screen}\n\
             print_screen_full_screen = {print_screen}\ntake_record_key = {record_key}\n\
             [screenshots]\nmode = \"{mode}\"\nquick_markup = {quick_markup}\n\
             auto_save = {auto_save}\n\
             folder = '{}'\npreview_seconds = 1\nsound = false\n\
             start_tool = \"select\"\n",
            snip_e2e::TEST_GENERAL_SETTINGS,
            self.shots.display()
        );
        if let Some(r) = recording {
            text.push_str(&r.toml());
        }
        text.push_str("[text]\nenabled = true\n");
        self.apply_settings(text)
    }

    fn apply_settings(&self, text: String) -> Result<(), String> {
        if self.snip_pid.get() == 0 {
            return Err("cannot write settings before verifying the Facet test copy".to_owned());
        }
        let changed = *self.settings.borrow() != text;
        let before = self.log.mark();
        let path = self.data.join("settings.toml");
        std::fs::write(&path, &text).map_err(|e| format!("write {}: {e}", path.display()))?;
        *self.settings.borrow_mut() = text;
        if changed {
            self.log
                .wait_for_more(SETTINGS_APPLIED, &before, wait::LIMIT)
                .map_err(|e| format!("Facet did not take the new settings in: {e}"))?;
        }
        Ok(())
    }

    /// How every overlay must open: snip's `Activation`, as its log writes it.
    fn activation(&self) -> &'static str {
        if self.unfocused {
            "Unfocused"
        } else {
            "Focused"
        }
    }

    fn start_pattern(&self, extra: &[&str]) -> Result<Proc, String> {
        use std::os::windows::process::CommandExt;
        let launch = snip_e2e::pattern_launch(extra, self.unfocused);
        let child = Command::new(&self.pattern)
            .args(&launch.args)
            .creation_flags(launch.creation_flags)
            // No console to write to (DETACHED_PROCESS): nothing inherited.
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|e| format!("start {}: {e}", self.pattern.display()))?;
        let p = Proc(child);
        record::note_pattern(p.pid());
        // The title changes once the pattern is painted and the compositor shows it.
        let ready = wait::until(Duration::from_secs(10), "the pattern on the screen", || {
            sys::windows_of(p.pid(), "snip-e2e-pattern")
                .into_iter()
                .any(|h| sys::is_visible(h) && sys::title(h) == PATTERN_READY_TITLE)
        });
        if ready.is_err() {
            return Err("the pattern window did not appear".to_owned());
        }
        self.pattern_pid.set(p.pid());
        self.pattern_shown()?;
        Ok(p)
    }

    /// Before every trigger: stops the run when another copy of Facet runs
    /// ([`Ctx::stop_on_foreign_core`]); brings the requested pattern window in front
    /// ([`Ctx::hold_foreground`]); lifts a pointer suppressed by earlier
    /// touch or pen input, which snip would otherwise read as a game's hidden pointer; then
    /// checks the pattern ([`Ctx::pattern_shown`]) and, last, that the focus window is still
    /// in front. The moves are over and the pointer back in place before the key goes: they
    /// never reach the overlay. On any error no key may be pressed.
    fn ready_to_trigger(&self) -> Result<isize, String> {
        if self.halt.is_set() {
            return Err(self.halt.why());
        }
        self.stop_on_foreign_core()?;
        let focus = self.hold_foreground()?;
        if !sys::nudge_mouse() {
            eprintln!("harness: the mouse nudge was not seen; the pointer may stay suppressed");
        }
        self.pattern_shown()?;
        if sys::foreground_window() != focus {
            return Err(format!(
                "the pattern lost the foreground before the key ({}); no key \
                 was pressed",
                foreground_owner()
            ));
        }
        Ok(focus)
    }

    /// Stops the run (the [`Ctx::halt`] with the reason, so no more cases run and no key is
    /// pressed) when a copy of Facet runs from another program file than the test's own,
    /// such as the user's installed Facet that Windows started for a key the test's hook did
    /// not take: its hook would take every key that follows. It is only reported, never
    /// ended: the user's program is not the harness's to touch.
    fn stop_on_foreign_core(&self) -> Result<(), String> {
        let own = std::fs::canonicalize(&self.snip).unwrap_or_else(|_| self.snip.clone());
        let running = sys::core_processes();
        let foreign = snip_e2e::foreign_cores(&running, &own.to_string_lossy());
        if foreign.is_empty() {
            return Ok(());
        }
        let why = snip_e2e::foreign_core_message(&foreign);
        eprintln!("harness: {why}");
        self.halt.stop(why.clone());
        Err(why)
    }

    /// After a case that failed: the same check as before a key ([`Ctx::stop_on_foreign_core`]),
    /// so a copy of Facet the failure let start ends the run there, reported, instead of
    /// failing every case after it.
    fn check_after_failure(&self) {
        let _ = self.stop_on_foreign_core();
    }

    /// Brings the small focus window in front, or the full-screen main window for
    /// `--unfocused`. Checking the PID alone would also accept the video pattern's
    /// smaller window. Windows lets a process take the foreground only
    /// on some conditions (Microsoft's notes on `SetForegroundWindow`), so it tries in turn,
    /// until one works or [`FOREGROUND_LIMIT`] is over: the call right after an injected
    /// input of the harness's own, the call with the harness's input attached to the
    /// foreground window's thread, and a click on the focus window (only when that window
    /// is the one under its centre, so the click reaches nothing else). Errs when the focus
    /// window is not in front by then.
    /// Before every trigger targeting a specific pattern window `target` (such as
    /// `pattern --window-target`'s framed window): same safety checks as
    /// [`Ctx::ready_to_trigger`], keeping `target` in the foreground.
    fn ready_to_trigger_window(&self, target: isize) -> Result<isize, String> {
        if self.halt.is_set() {
            return Err(self.halt.why());
        }
        self.stop_on_foreign_core()?;
        self.hold_foreground_window(target, false)?;
        if !sys::nudge_mouse() {
            eprintln!("harness: the mouse nudge was not seen; the pointer may stay suppressed");
        }
        self.pattern_shown()?;
        if sys::foreground_window() != target {
            return Err(format!(
                "the pattern target lost the foreground before the key ({}); no key was pressed",
                foreground_owner()
            ));
        }
        Ok(target)
    }

    fn hold_foreground_window(
        &self,
        focus: isize,
        full_screen_shell: bool,
    ) -> Result<isize, String> {
        let ready = || {
            sys::foreground_window() == focus
                && (!full_screen_shell || snip_win::is_full_screen_app())
        };
        let attempts = if full_screen_shell { 2 } else { 3 };
        let start = Instant::now();
        for attempt in 0.. {
            if ready() {
                return Ok(focus);
            }
            if start.elapsed() >= FOREGROUND_LIMIT {
                break;
            }
            match attempt % attempts {
                0 => {
                    sys::take_foreground_after_input(focus);
                }
                1 => {
                    sys::take_foreground_attached(focus);
                }
                _ => self.click_focus(focus),
            }
            sys::wait_for(FOREGROUND_TRY, ready);
        }
        Err(format!(
            "target window did not come in front within {:.1} s ({}); no key was pressed",
            FOREGROUND_LIMIT.as_secs_f64(),
            foreground_owner()
        ))
    }

    fn hold_foreground(&self) -> Result<isize, String> {
        let class = if self.unfocused {
            "snip-e2e-pattern"
        } else {
            PATTERN_FOCUS_CLASS
        };
        let focus = sys::windows_of(self.pattern_pid.get(), class)
            .into_iter()
            .find(|&h| sys::is_visible(h))
            .ok_or_else(|| format!("the pattern window {class} is missing"))?;
        self.hold_foreground_window(focus, self.unfocused)
            .map_err(|_| {
                format!(
                    "{class} did not come in front within {:.1} s ({}); no key was pressed",
                    FOREGROUND_LIMIT.as_secs_f64(),
                    foreground_owner()
                )
            })
    }

    /// A click on the middle of the pattern's focus window, the pointer put back after it;
    /// nothing when another window is under that point (the click would reach it instead).
    fn click_focus(&self, focus: isize) {
        let Some([left, top, right, bottom]) = sys::window_rect(focus) else {
            return;
        };
        let (x, y) = ((left + right) / 2, (top + bottom) / 2);
        if sys::window_at(x, y) != focus {
            return;
        }
        let back = sys::cursor_pos();
        sys::move_to(x, y);
        std::thread::sleep(Duration::from_millis(20));
        sys::left_button(true);
        std::thread::sleep(Duration::from_millis(20));
        sys::left_button(false);
        // The click is handled later, on Windows' input thread: the pointer stays until it
        // has taken effect, so the click cannot land where the pointer goes back to.
        sys::wait_for(FOREGROUND_TRY, || sys::foreground_window() == focus);
        if let Some((x, y)) = back {
            sys::move_to(x, y);
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// The main pattern window, only while it covers the whole virtual desktop.
    fn covering_pattern(&self) -> Option<isize> {
        sys::windows_of(self.pattern_pid.get(), "snip-e2e-pattern")
            .into_iter()
            .find(|&h| {
                sys::is_visible(h)
                    && pattern_matches(
                        self.virtual_bounds(),
                        sys::window_rect(h),
                        snip_win::monitors().ok().map(|m| m.virtual_bounds()),
                    )
            })
    }

    fn pattern_covers(&self) -> bool {
        self.covering_pattern().is_some()
    }

    /// Fails unless the pattern still covers the screen: nothing else may be captured.
    fn pattern_shown(&self) -> Result<(), String> {
        if self.pattern_covers() {
            Ok(())
        } else {
            Err("the pattern window does not cover every monitor".to_owned())
        }
    }
}

// The pattern keeps its startup size even if another monitor comes online.
fn pattern_matches(initial: Rect, window: Option<[i32; 4]>, live: Option<Rect>) -> bool {
    live == Some(initial)
        && window == Some([initial.left, initial.top, initial.right, initial.bottom])
}

// ---------- Input ----------

/// One frame at 60 Hz.
const FRAME: Duration = Duration::from_millis(16);

/// The time between two moves of a drag: 250 moves a second, twice an office mouse.
const DRAG_STEP: Duration = Duration::from_millis(4);

/// A press at the first of `points`, moves through the rest, and the release, on one of
/// snip's windows that takes the mouse capture while pressed (the overlay, an editor).
/// Returns once that window has handled the release, so whatever the next step sends
/// (a key too, which may reach the overlay by the keyboard hook) comes after it.
fn drag(points: &[(i32, i32)]) -> Result<(), String> {
    let Some(&(x, y)) = points.first() else {
        return Ok(());
    };
    sys::move_to(x, y);
    // Kept: nothing outside the window shows that it has seen the pointer arrive (its
    // hover look, Window mode's highlight); one frame lets it, as a user's pointer would.
    std::thread::sleep(FRAME);
    let target = sys::window_at(x, y);
    drag_from(target, &points[1..])
}

/// Press at the current pointer position, take any remaining steps and release.
fn drag_from(target: isize, steps: &[(i32, i32)]) -> Result<(), String> {
    sys::left_button(true);
    if let Err(e) = wait::press_taken(target) {
        sys::left_button(false);
        return Err(e);
    }
    for &(x, y) in steps {
        // Kept: the drag's pace, not a wait.
        std::thread::sleep(DRAG_STEP);
        sys::move_to(x, y);
    }
    sys::left_button(false);
    wait::release_taken(target)
}

/// A click on a window that takes no mouse capture (the corner card): returns once Windows
/// has handed on the press and the release; what the click does is waited for by the case.
fn click_uncaptured(x: i32, y: i32) -> Result<(), String> {
    sys::move_to(x, y);
    // Kept, as in [`drag`]: the card's hover look follows a move it handles.
    std::thread::sleep(FRAME);
    sys::left_button(true);
    let pressed = wait::button_seen(true);
    sys::left_button(false);
    pressed?;
    wait::button_seen(false)
}

/// A straight line from `a` to `b` in steps of about 20 pixels.
fn line(a: (i32, i32), b: (i32, i32)) -> Vec<(i32, i32)> {
    let steps = ((b.0 - a.0).abs().max((b.1 - a.1).abs()) / 20).max(1);
    (0..=steps)
        .map(|i| (a.0 + (b.0 - a.0) * i / steps, a.1 + (b.1 - a.1) * i / steps))
        .collect()
}

fn click(x: i32, y: i32) -> Result<(), String> {
    drag(&[(x, y)])
}

/// Clicks `(x, y)` while holding Left Shift (for Shift+click on Copy), always releasing
/// Shift afterwards.
fn click_shift(x: i32, y: i32) -> Result<(), String> {
    if !sys::shift(true) {
        return Err("could not hold Shift".to_owned());
    }
    std::thread::sleep(sys::DEFAULT_PREFIX_LEAD);
    let res = click(x, y);
    let _ = sys::shift(false);
    res
}

/// Right-clicks `(x, y)` on a window that handles `WM_RBUTTONUP` without mouse capture (the
/// editor's context menu).
fn right_click(x: i32, y: i32) -> Result<(), String> {
    sys::move_to(x, y);
    std::thread::sleep(FRAME);
    sys::right_button(true);
    let pressed = wait::until(wait::LIMIT, "the right press seen by Windows", || {
        sys::right_button_held()
    });
    sys::right_button(false);
    pressed?;
    wait::until(wait::LIMIT, "the right release seen by Windows", || {
        !sys::right_button_held()
    })
}

// ---------- Checks ----------

/// How long a capture may take to be readable on the clipboard. The e2e run uses a release
/// build of snip, whose PNG of a whole 4K screen takes about 0.05 s to encode; the limit
/// leaves room for `cargo xtask e2e --debug`, where it takes about 0.4 s (2.7 s before the
/// PNG crates were optimised in debug builds too). The first program to ask for it (this
/// harness, or another program watching the clipboard) holds the clipboard open meanwhile.
const CLIPBOARD_LIMIT: Duration = Duration::from_secs(10);

/// The picture on the clipboard, once a bitmap is there and can be read; otherwise why not.
fn clipboard_picture(limit: Duration) -> Result<Bitmap, String> {
    let end = Instant::now() + limit;
    let mut seen = false;
    loop {
        if sys::clipboard_has_bitmap() {
            seen = true;
            if let Some(b) = snip_output::read_image() {
                return Ok(b);
            }
        }
        if Instant::now() >= end {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Err(if !seen {
        "no picture on the clipboard".to_owned()
    } else if !sys::clipboard_can_open() {
        format!(
            "a picture is on the clipboard, but another program kept the clipboard open for              {} s",
            limit.as_secs()
        )
    } else {
        "the picture on the clipboard cannot be read (its PNG and bitmap differ?)".to_owned()
    })
}

/// After a failed case: whatever it saved goes (once its save is written), so the next
/// case counts only its own file.
fn drop_saved_files(ctx: &Ctx) {
    sys::wait_for(Duration::from_secs(5), || {
        !list_files(&ctx.shots).is_empty()
    });
    clean_screenshots(&ctx.shots);
}

/// Compares `actual` with the pattern over `r`.
fn check_rect(ctx: &Ctx, actual: &Bitmap, r: Rect) -> Result<(), String> {
    if actual.size != r.size() {
        return Err(format!("size {:?}, expected {:?}", actual.size, r.size()));
    }
    let mut wrong = 0u64;
    let mut first = None;
    for y in 0..r.height() {
        for x in 0..r.width() {
            let want = ctx.expected(r.left + x as i32, r.top + y as i32);
            if actual.pixel(x, y) != Some(want) {
                wrong += 1;
                first.get_or_insert((x, y));
            }
        }
    }
    match first {
        None => Ok(()),
        Some(p) => Err(format!(
            "{wrong} pixels differ, the first at {p:?} of the picture"
        )),
    }
}

/// A freeform result: its opaque pixels are the pattern at one consistent place near
/// `bounds`, the rest is transparent, and the shape fills about π/4 of a circle's box.
fn check_freeform(ctx: &Ctx, actual: &Bitmap, bounds: Rect) -> Result<(), String> {
    let (w, h) = (actual.size.w, actual.size.h);
    let centre = actual
        .pixel(w / 2, h / 2)
        .filter(|p| p[3] == 255)
        .ok_or("the centre is not opaque")?;
    let vb = ctx.virtual_bounds();
    let (cx, cy) = pattern_position(centre);
    let origin = (
        vb.left + cx as i32 - (w / 2) as i32,
        vb.top + cy as i32 - (h / 2) as i32,
    );
    if (origin.0 - bounds.left).abs() > 12 || (origin.1 - bounds.top).abs() > 12 {
        return Err(format!(
            "the picture starts at {origin:?}, expected near {bounds:?}"
        ));
    }
    let mut opaque = 0u64;
    for y in 0..h {
        for x in 0..w {
            let p = actual.pixel(x, y).unwrap_or_default();
            match p[3] {
                255 => {
                    opaque += 1;
                    if p != ctx.expected(origin.0 + x as i32, origin.1 + y as i32) {
                        return Err(format!("pixel {x},{y} is not the pattern"));
                    }
                }
                0 => {}
                a => return Err(format!("pixel {x},{y} has alpha {a}")),
            }
        }
    }
    let fill = opaque as f64 / (f64::from(w) * f64::from(h));
    if !(0.65..=0.9).contains(&fill) {
        return Err(format!("the shape fills {fill:.2} of its box"));
    }
    for (x, y) in [(0, 0), (w - 1, 0), (0, h - 1), (w - 1, h - 1)] {
        if actual.pixel(x, y).is_some_and(|p| p[3] != 0) {
            return Err(format!("corner {x},{y} is not transparent"));
        }
    }
    Ok(())
}

/// The screenshot file that appears in the Screenshots folder; checks its name, decodes it,
/// and deletes it.
fn take_saved_file(ctx: &Ctx) -> Result<Bitmap, String> {
    let mut found = None;
    sys::wait_for(Duration::from_secs(5), || {
        found = std::fs::read_dir(&ctx.shots).ok().and_then(|entries| {
            entries
                .filter_map(Result::ok)
                .map(|e| e.path())
                .find(|p| p.extension().is_some_and(|x| x == "png"))
        });
        found.is_some()
    });
    let path = found.ok_or("no file was saved")?;
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let decoded = decode_png(&path);
    let _ = std::fs::remove_file(&path);
    let leftover = std::fs::read_dir(&ctx.shots)
        .map(|d| d.count())
        .unwrap_or(0);
    if !is_screenshot_name(&name, "png") {
        return Err(format!("the file name {name:?} is not Snipping Tool's"));
    }
    if leftover != 0 {
        return Err(format!("{leftover} more files in the Screenshots folder"));
    }
    decoded
}

/// A PNG as a premultiplied bitmap (only opaque and fully transparent pixels occur here).
fn decode_png(path: &Path) -> Result<Bitmap, String> {
    let file = std::fs::File::open(path).map_err(|e| format!("open the saved file: {e}"))?;
    let limits = png::Limits { bytes: 1 << 30 };
    let mut decoder = png::Decoder::new_with_limits(BufReader::new(file), limits);
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().map_err(|e| format!("png: {e}"))?;
    let mut buf = vec![0; reader.output_buffer_size().ok_or("png: too big")?];
    let info = reader
        .next_frame(&mut buf)
        .map_err(|e| format!("png: {e}"))?;
    let samples = info.color_type.samples();
    let mut bgra = Vec::with_capacity(info.width as usize * info.height as usize * 4);
    for y in 0..info.height as usize {
        let row = &buf[y * info.line_size..][..info.width as usize * samples];
        for s in row.chunks_exact(samples) {
            let px = match *s {
                [r, g, b] => [b, g, r, 255],
                [_, _, _, 0] => [0, 0, 0, 0],
                [r, g, b, a] => [b, g, r, a],
                _ => return Err("png: unexpected colour type".to_owned()),
            };
            bgra.extend_from_slice(&px);
        }
    }
    Ok(Bitmap {
        size: snip_geometry::Size {
            w: info.width,
            h: info.height,
        },
        bgra,
    })
}

// ---------- End to end ----------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Case {
    Rectangle,
    Window,
    FullScreen,
    Freeform,
}

impl Case {
    fn setting(self) -> &'static str {
        match self {
            Case::Rectangle => "rectangle",
            Case::Window => "window",
            Case::FullScreen => "full-screen",
            Case::Freeform => "freeform",
        }
    }
}

/// Runs the cases; whatever happens, a panic included, the clipboard is emptied and the
/// scratch folder, with every capture in it, deleted.
fn e2e(args: &Args) -> Result<bool, String> {
    let ctx = Ctx::new(args)?;
    let snip = ctx.start_snip(args)?;
    snip_e2e::rec_guard::run_then_clean(
        &mut Vec::new(),
        |_| e2e_cases(ctx, snip, &args.only),
        || {
            sys::empty_clipboard();
            remove_scratch(&args.dir);
        },
    )
}

/// Deletes the scratch folder. `SNIP_E2E_KEEP=1` (any non-empty value other than `"0"`)
/// keeps it (snip's logs, captures of the pattern only) for a failure to be read; whoever
/// sets it deletes the folder afterwards.
fn keep_scratch_value(v: Option<&std::ffi::OsStr>) -> bool {
    v.is_some_and(|s| !s.is_empty() && s != "0")
}

/// The bench's end: everything in `dir` goes but Facet's logs of the run, which stay in
/// `data\logs` for reading afterwards (the next run with the same `--dir` starts by deleting
/// them). `SNIP_E2E_KEEP` keeps the whole folder, as for `e2e`.
fn keep_only_logs(dir: &Path) {
    if keep_scratch_value(std::env::var_os("SNIP_E2E_KEEP").as_deref()) {
        println!(
            "harness: SNIP_E2E_KEEP is set: {} is kept whole",
            dir.display()
        );
        return;
    }
    // Everything but `data\logs`: the captures, and `data\notifications` (their pictures).
    let logs = dir.join("data").join("logs");
    for top in list_entries(dir) {
        if top.file_name().is_some_and(|n| n == "data") {
            for entry in list_entries(&top) {
                if entry != logs {
                    remove_entry(&entry);
                }
            }
        } else {
            remove_entry(&top);
        }
    }
    println!(
        "harness: Facet's logs of the run are in {}",
        dir.join("data").join("logs").display()
    );
}

/// The entries of folder `dir`; none when it cannot be read.
fn list_entries(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir)
        .map(|d| d.flatten().map(|e| e.path()).collect())
        .unwrap_or_default()
}

/// Deletes the file or folder `path`.
fn remove_entry(path: &Path) {
    let _ = if path.is_dir() {
        std::fs::remove_dir_all(path)
    } else {
        std::fs::remove_file(path)
    };
}

fn remove_scratch(dir: &Path) {
    if !keep_scratch_value(std::env::var_os("SNIP_E2E_KEEP").as_deref()) {
        let _ = std::fs::remove_dir_all(dir);
    }
}

fn e2e_cases(ctx: Ctx, snip: Proc, only: &[String]) -> Result<bool, String> {
    let mut all_passed = true;
    let mut report = |name: String, result: Result<(), String>| match result {
        Ok(()) => println!("PASS {name}"),
        Err(e) => {
            all_passed = false;
            println!("FAIL {name}: {e}");
            // Another Facet started by the failure halts the run: every later case is
            // refused before its key.
            ctx.check_after_failure();
        }
    };
    if !only.is_empty() {
        for group in only {
            match group.as_str() {
                "zones" => zones::run(&ctx, snip.pid(), &mut report)?,
                "pointer" => pointer::run(&ctx, snip.pid(), &mut report),
                "window" => window::run(&ctx, snip.pid(), &mut report),
                "file" => file::run(&ctx, snip.pid(), &mut report),
                "editor" => editor::run(&ctx, snip.pid(), &mut report),
                "pin" => pin::run(&ctx, snip.pid(), &mut report),
                "reading" => reading::run(&ctx, snip.pid(), &mut report),
                _ => unreachable!(),
            }
            if ctx.halt.is_set() {
                break;
            }
        }
        ctx.stop_snip(snip);
        return Ok(all_passed);
    }
    zones::run(&ctx, snip.pid(), &mut report)?;
    pointer::run(&ctx, snip.pid(), &mut report);
    if !ctx.unfocused {
        window::run(&ctx, snip.pid(), &mut report);
        file::run(&ctx, snip.pid(), &mut report);
    }
    ctx.write_settings("rectangle", false)?;
    let pattern = ctx.start_pattern(&[])?;
    for case in [
        Case::Rectangle,
        Case::Window,
        Case::FullScreen,
        Case::Freeform,
    ] {
        for quick_markup in [false, true] {
            let name = format!(
                "{case:?}, quick markup {}",
                if quick_markup { "on" } else { "off" }
            );
            report(name, run_case(&ctx, snip.pid(), case, quick_markup));
        }
    }
    for case in [
        MarkupCase::Line,
        MarkupCase::Undone,
        MarkupCase::FreeformEdge,
    ] {
        report(
            format!("quick markup, {case:?}"),
            run_markup_case(&ctx, snip.pid(), case),
        );
    }
    // A game retains keyboard focus. Never send text to it.
    if !ctx.unfocused {
        report(
            "quick markup, editable caption".to_owned(),
            run_caption_case(&ctx, snip.pid()),
        );
    }
    // Blur before Pixelate: the look chosen stays for the rest of the session.
    for look in [snip_draw::BlurLook::Blur, snip_draw::BlurLook::Pixelate] {
        report(
            format!("quick markup, {look:?} over half"),
            run_blur_case(&ctx, snip.pid(), look),
        );
    }
    report(
        "colour picker, HEX copied".to_owned(),
        run_colour_picker_case(&ctx, snip.pid()),
    );
    // Saving rules and the corner card.
    for auto_save in [true, false] {
        let on = if auto_save { "on" } else { "off" };
        report(
            format!("auto-save {on}, quick markup on, Esc: no file, clipboard untouched"),
            run_escape_case(&ctx, snip.pid(), auto_save),
        );
        report(
            format!("auto-save {on}, quick markup off, then the editor from the card"),
            run_card_editor_case(&ctx, snip.pid(), auto_save),
        );
    }
    report(
        "auto-save off, quick markup on, line copied: no file".to_owned(),
        run_copied_line_no_file_case(&ctx, snip.pid()),
    );
    report(
        "PrtScn, then the editor from the card".to_owned(),
        run_print_screen_case(&ctx, snip.pid()),
    );
    // The recordings, each over a pattern of its own.
    drop(pattern);
    let (results, halted) = record::e2e_cases(&ctx, snip.pid());
    for (name, result) in results {
        report(name, result);
    }
    if let Some(why) = halted {
        // A pattern is kept on the screen: no more cases, no key presses.
        return Err(why);
    }
    // An open menu stays in the shot.
    let menu_pattern = ctx.start_pattern(&["--menu"])?;
    report("open menu".to_owned(), run_menu_case(&ctx, snip.pid()));
    drop(menu_pattern);
    // Games keep the immediate frame. Only desktop captures patch out a software pointer.
    let plain_pattern = ctx.start_pattern(&[])?;
    let policy = if ctx.unfocused {
        "immediate game frame"
    } else {
        "pointer-only clean patch"
    };
    report(
        format!("pointer inside the selection, {policy}"),
        run_pointer_case(&ctx, snip.pid()),
    );
    drop(plain_pattern);
    // The text tools, on the pattern's patch of text.
    match text::patch(&ctx) {
        Ok(patch) => {
            let text_pattern = ctx.start_pattern(&["--text"])?;
            for case in text::TextCase::ALL {
                report(
                    case.name().to_owned(),
                    text::run_text_case(&ctx, snip.pid(), &patch, case),
                );
            }
            ctx.stop_snip(snip);
            drop(text_pattern);
        }
        Err(why) => {
            for case in text::TextCase::ALL {
                println!("SKIP {}: {why}", case.name());
            }
            ctx.stop_snip(snip);
        }
    }
    Ok(all_passed)
}

/// Full screen with Quick markup off copies at once: the overlay may never be seen, and
/// never logs its first frame.
fn opens_at_once(mode: &str, quick_markup: bool) -> bool {
    mode == "full-screen" && !quick_markup
}

/// Waits for the previous capture's overlay and preview to be gone.
fn wait_idle(pid: u32) {
    sys::wait_for(Duration::from_secs(6), || {
        !sys::any_visible(pid, "snip-overlay") && !sys::any_visible(pid, "snip.preview")
    });
}

/// Win+Shift+S with the pointer at 100,100 of the primary monitor. With `expect_visible`,
/// returns once the overlay shows and has logged its first frame ([`OVERLAY_SHOWN`]); errs
/// when it opened otherwise than the run expects (focused, or without the focus with
/// `--unfocused`).
fn trigger_and_wait_for_overlay(ctx: &Ctx, pid: u32, expect_visible: bool) -> Result<(), String> {
    let p = ctx.primary().bounds;
    trigger_at(ctx, pid, expect_visible, (p.left + 100, p.top + 100))
}

fn trigger_at(ctx: &Ctx, pid: u32, expect_visible: bool, at: (i32, i32)) -> Result<(), String> {
    sys::empty_clipboard();
    // The pointer is there when this returns; the nudge waits for its own move.
    if !sys::move_to(at.0, at.1) {
        return Err("could not position the pointer before capture".to_owned());
    }
    let shown_before = ctx.log.mark();
    ctx.ready_to_trigger()?;
    sys::press_win_shift_s(&ctx.clock).ok_or("the key press was refused")?;
    if expect_visible {
        if wait::overlay(pid, Duration::from_secs(2)).is_err() {
            return Err("the overlay did not appear".to_owned());
        }
        let line = ctx
            .log
            .wait_for_more(OVERLAY_SHOWN, &shown_before, wait::LIMIT)
            .map_err(|e| format!("the overlay shows but did not paint: {e}"))?;
        let opened = snip_e2e::smooth::activation(&line).unwrap_or("?");
        if opened != ctx.activation() {
            sys::press_key(0x1B);
            return Err(format!(
                "the overlay opened {opened}, not {}",
                ctx.activation()
            ));
        }
    }
    Ok(())
}

fn run_case(ctx: &Ctx, pid: u32, case: Case, quick_markup: bool) -> Result<(), String> {
    ctx.write_settings(case.setting(), quick_markup)?;
    wait_idle(pid);
    let p = ctx.primary().bounds;
    let instant = opens_at_once(case.setting(), quick_markup);
    trigger_and_wait_for_overlay(ctx, pid, !instant)?;
    let at = |x: i32, y: i32| (p.left + x, p.top + y);
    let expected = match case {
        Case::Rectangle => {
            drag(&line(at(100, 100), at(499, 399)))?;
            Rect {
                left: p.left + 100,
                top: p.top + 100,
                right: p.left + 500,
                bottom: p.top + 400,
            }
        }
        Case::Window => {
            let (x, y) = at(100, 100);
            click(x, y)?;
            ctx.virtual_bounds()
        }
        Case::FullScreen => p,
        Case::Freeform => {
            let (cx, cy) = at(300, 250);
            let r = 120.0f64;
            let points: Vec<(i32, i32)> = (0..=60)
                .map(|i| {
                    let a = f64::from(i) * std::f64::consts::TAU / 60.0;
                    (
                        cx + (r * a.cos()).round() as i32,
                        cy + (r * a.sin()).round() as i32,
                    )
                })
                .collect();
            drag(&points)?;
            Rect {
                left: cx - 120,
                top: cy - 120,
                right: cx + 121,
                bottom: cy + 121,
            }
        }
    };
    if quick_markup {
        // The overlay has handled the release: the toolbar is up.
        sys::press_enter();
    }
    if !sys::wait_for(Duration::from_secs(2), || {
        !sys::any_visible(pid, "snip-overlay")
    }) {
        sys::press_key(0x1B);
        return Err("the overlay did not close".to_owned());
    }
    let check = |b: &Bitmap| match case {
        Case::Freeform => check_freeform(ctx, b, expected),
        _ => check_rect(ctx, b, expected),
    };
    let clip = match clipboard_picture(CLIPBOARD_LIMIT) {
        Ok(clip) => clip,
        Err(e) => {
            drop_saved_files(ctx);
            return Err(e);
        }
    };
    if let Err(e) = check(&clip) {
        drop_saved_files(ctx);
        return Err(format!("clipboard: {e}"));
    }
    let saved = take_saved_file(ctx)?;
    check(&saved).map_err(|e| format!("saved file: {e}"))
}

fn run_menu_case(ctx: &Ctx, pid: u32) -> Result<(), String> {
    ctx.write_settings("rectangle", false)?;
    wait_idle(pid);
    // The menu is at (200,200) of the screen; the selection holds it.
    trigger_and_wait_for_overlay(ctx, pid, true)?;
    drag(&line((150, 150), (649, 549)))?;
    if !sys::wait_for(Duration::from_secs(2), || {
        !sys::any_visible(pid, "snip-overlay")
    }) {
        sys::press_key(0x1B);
        return Err("the overlay did not close".to_owned());
    }
    let clip = clipboard_picture(CLIPBOARD_LIMIT);
    let _ = take_saved_file(ctx);
    let clip = clip?;
    if clip.size.w != 500 || clip.size.h != 400 {
        return Err(format!("size {:?}", clip.size));
    }
    // The menu's top-left part: (205,205) to (300,230) of the screen.
    let (mut differ, mut total) = (0u32, 0u32);
    for y in 205..230 {
        for x in 205..300 {
            total += 1;
            let got = clip.pixel((x - 150) as u32, (y - 150) as u32);
            if got != Some(ctx.expected(x, y)) {
                differ += 1;
            }
        }
    }
    if differ * 2 < total {
        return Err(format!("only {differ} of {total} pixels show the menu"));
    }
    // Outside the menu the pattern is untouched.
    let corner = clip.pixel(0, 0);
    if corner != Some(ctx.expected(150, 150)) {
        return Err("the pattern outside the menu is changed".to_owned());
    }
    Ok(())
}

/// Facet's log line for each monitor's pointer-free picture, with how it was used (`fit=`).
const CLEAN_PICTURE: &[&str] = &["overlay clean picture"];

/// Ending the helper mid-recording can leave the pointer in Desktop Duplication's
/// picture. Desktop captures patch just the pointer. Games keep that frame as-is.
fn run_pointer_case(ctx: &Ctx, pid: u32) -> Result<(), String> {
    ctx.write_settings("rectangle", false)?;
    wait_idle(pid);
    let cleans_before = ctx.log.mark();
    let freeze = &["overlay freeze monitor=", "pointer_drawn_here=true"];
    let freezes_before = ctx.log.mark();
    let p = ctx.primary().bounds;
    // Room for the pointer's part inside the selection up to 300 % (124 px every way).
    let cursor = (p.left + 160, p.top + 160);
    trigger_at(ctx, pid, true, cursor)?;
    let pointer = sys::cursor_pos();
    let sel = Rect {
        left: p.left + 20,
        top: p.top + 20,
        right: p.left + 420,
        bottom: p.top + 320,
    };
    drag(&line((sel.left, sel.top), (sel.right - 1, sel.bottom - 1)))?;
    if !sys::wait_for(Duration::from_secs(2), || !sys::any_visible(pid, OVERLAY)) {
        sys::press_key(0x1B);
        return Err("the overlay did not close".to_owned());
    }
    let clip = clipboard_picture(CLIPBOARD_LIMIT);
    let saved = take_saved_file(ctx)?;
    let clip = clip?;
    if clip.size != sel.size() || clip != saved {
        return Err(format!(
            "expected matching clipboard and file at {:?}",
            sel.size()
        ));
    }
    if ctx.unfocused {
        let line = ctx
            .log
            .wait_for_more(freeze, &freezes_before, wait::LIMIT)?;
        if !line.contains("clean_pending=false")
            || ctx.log.newer_than(CLEAN_PICTURE, &cleans_before).is_some()
        {
            return Err(format!("unexpected pointer cleanup over a game: {line}"));
        }
        match log_word(&line, "pointer_in_picture") {
            Some("false") => return check_rect(ctx, &clip, sel),
            Some("true") => (),
            _ => return Err(format!("missing pointer state: {line}")),
        }
        // A software arrow must mark the hotspot, and leave the pattern untouched
        // outside the system arrow's 32 DIP and a margin for its shadow.
        let reach = dip_to_px(40.0, ctx.primary().scale_percent) as u32;
        let (mut differing, mut nearest) = (0, u32::MAX);
        for y in sel.top..sel.bottom {
            for x in sel.left..sel.right {
                let got = clip.pixel((x - sel.left) as u32, (y - sel.top) as u32);
                if got != Some(ctx.expected(x, y)) {
                    let distance = x.abs_diff(cursor.0).max(y.abs_diff(cursor.1));
                    if distance > reach {
                        return Err(format!("pixel ({x}, {y}) differs away from the pointer"));
                    }
                    differing += 1;
                    nearest = nearest.min(distance);
                }
            }
        }
        // Without a pointer update Windows never says whether it drew one, so the log's
        // "true" is a guess. None differing: the frame never held the pointer, which is the
        // picture wanted with pointers switched off. Some, but far: it moved.
        return (differing == 0 || nearest <= 8).then_some(()).ok_or_else(|| {
            format!(
                "the pointer moved in the game frame: {differing} pixels differ, nearest {nearest} px \
                 away; the pointer was at {pointer:?}, expected {cursor:?}"
            )
        });
    }
    let line = ctx
        .log
        .wait_for_more(CLEAN_PICTURE, &cleans_before, wait::LIMIT)
        .map_err(|e| format!("no pointer-free picture: Windows drew the pointer apart ({e})"))?;
    let part = pointer_part(&line)
        .ok_or_else(|| format!("not the pointer-only path: {}", fit_of(&line)))?;
    // The part, on the primary monitor (its own pixels), lies wholly in the selection, so
    // the check below covers the pointer, its margin and the part's edges.
    let part = part.translate(p.left, p.top);
    if part.intersect(&sel) != Some(part) {
        return Err(format!(
            "the pointer's part {part:?} is not inside the selection {sel:?}"
        ));
    }
    check_rect(ctx, &clip, sel).map_err(|why| format!("{why} (pointer part {part:?})"))
}

/// The first part of `fit=Some(Pointer([Rect { left: .., top: .., right: .., bottom: .. }, ..]))`
/// in a clean-picture log line; `None` for any other fit.
fn pointer_part(line: &str) -> Option<Rect> {
    let rest = &line[line.find("fit=Some(Pointer([Rect {")? + 24..];
    let num = |key: &str| -> Option<i32> {
        let at = rest.find(key)? + key.len();
        let digits: String = rest[at..]
            .chars()
            .take_while(|c| c.is_ascii_digit() || *c == '-')
            .collect();
        digits.parse().ok()
    };
    let r = Rect {
        left: num("left: ")?,
        top: num("top: ")?,
        right: num("right: ")?,
        bottom: num("bottom: ")?,
    };
    (!r.is_empty()).then_some(r)
}

/// The `fit=` field of a clean-picture log line, for the failure message.
fn fit_of(line: &str) -> &str {
    line.find("fit=")
        .map(|at| line[at..].split(" pointer_in_picture").next().unwrap_or(""))
        .unwrap_or("no fit= field")
}

// ---------- Quick markup ----------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum MarkupCase {
    /// A pen line across a rectangle, copied with it.
    Line,
    /// The same line, undone before the copy: the plain pattern.
    Undone,
    /// A freeform shape with a line across its edge: outside the shape, transparent.
    FreeformEdge,
}

/// Where the centre of the Quick markup toolbar's `id` button is for a selection of
/// `bounds` on `monitor`, as the overlay places it (no tool chosen yet).
fn toolbar_button(
    monitor: &snip_geometry::Monitor,
    bounds: Rect,
    id: snip_render::ControlId,
) -> Option<(i32, i32)> {
    let r = toolbar_rect(monitor, bounds, id)?;
    Some(((r.left + r.right) / 2, (r.top + r.bottom) / 2))
}

/// The rectangle of that button.
fn toolbar_rect(
    monitor: &snip_geometry::Monitor,
    bounds: Rect,
    id: snip_render::ControlId,
) -> Option<Rect> {
    overlay_toolbar(monitor, bounds, snip_render::TextTools::Off)
        .controls
        .iter()
        .find(|c| c.id == id)
        .map(|c| c.rect)
}

/// The Quick markup toolbar the overlay shows for a selection of `bounds` on `monitor`, no
/// tool chosen yet, with `text` tools. The settings turn text on, so it is placed with
/// Scan text at rest ([`snip_render::TextTools::Off`]); Scan text mode's wider bar keeps
/// that top-left beside the selection, and is placed again at its own width inside it
/// (snip-core's `Markup::refresh_toolbar`).
fn overlay_toolbar(
    monitor: &snip_geometry::Monitor,
    bounds: Rect,
    text: snip_render::TextTools,
) -> snip_render::Bar {
    let scale = monitor.scale_percent;
    let bar = |text| {
        snip_render::markup_toolbar(
            snip_render::ToolbarKind::Overlay,
            scale,
            snip_draw::Tool::Select,
            &snip_draw::default_style(),
            false,
            false,
            text,
            snip_render::RecordAction::Hidden,
        )
    };
    let place = |size| {
        snip_render::place_toolbar(
            bounds,
            size,
            monitor.bounds,
            dip_to_px(snip_render::TOOLBAR_GAP_DIP, scale),
        )
    };
    let at_rest = bar(snip_render::TextTools::Off);
    let at = place(at_rest.rect.size());
    let placed = at_rest.translate(at.x, at.y).rect;
    // Neither wholly below nor wholly above the selection: inside it.
    let inside = placed.top < bounds.bottom && placed.bottom > bounds.top;
    let shown = bar(text);
    let at = if inside { place(shown.rect.size()) } else { at };
    shown.translate(at.x, at.y)
}

/// The pen's default ink, as the clipboard holds it (`[b, g, r, a]`).
fn pen_ink() -> [u8; 4] {
    let c = snip_draw::default_style().pen.0;
    [c.b, c.g, c.r, 0xff]
}

/// Type only into the verified overlay or editor. A second click inside
/// the committed label must reopen it and extend the same line.
fn add_caption(window: isize, button: (i32, i32), at: (i32, i32)) -> Result<(), String> {
    click(button.0, button.1)?;
    for (offset, keys) in [(0, &b"W"[..]), (4, &b"MMMM"[..])] {
        click(at.0 + offset, at.1 + offset)?;
        for &key in keys {
            if sys::foreground_window() != window || !sys::press_key(u16::from(key)) {
                return Err("caption input lost focus".to_owned());
            }
        }
        if sys::foreground_window() != window || !sys::press_enter() {
            return Err("caption did not receive Enter".to_owned());
        }
    }
    Ok(())
}

fn check_caption(b: &Bitmap) -> Result<(), String> {
    // One W alone is too narrow. Require white glyphs across the edited
    // line, above the pen stroke and away from the image edges.
    let mut columns = 0;
    for x in 40..380 {
        if (20..133).any(
            |y| matches!(b.pixel(x, y), Some([b, g, r, 255]) if b >= 240 && g >= 240 && r >= 240),
        ) {
            columns += 1;
        }
    }
    if columns < 70 {
        return Err(format!(
            "expected an edited caption, got {columns} columns of ink"
        ));
    }
    Ok(())
}

fn run_caption_case(ctx: &Ctx, pid: u32) -> Result<(), String> {
    ctx.write_settings("rectangle", true)?;
    wait_idle(pid);
    let bounds = select_rectangle(ctx, pid)?;
    let window = sys::foreground_window();
    if !sys::windows_of(pid, "snip-overlay").contains(&window) {
        return Err("overlay lost focus before Add text".to_owned());
    }
    let button = toolbar_button(ctx.primary(), bounds, snip_render::ControlId::AddText)
        .ok_or("no Add text button")?;
    add_caption(window, button, (bounds.left + 60, bounds.top + 40))?;
    sys::press_ctrl(u16::from(b'C'));
    if !sys::wait_for(Duration::from_secs(2), || {
        !sys::any_visible(pid, "snip-overlay")
    }) {
        return Err("caption overlay did not close on Copy".to_owned());
    }
    let copied = clipboard_picture(CLIPBOARD_LIMIT);
    let saved = take_saved_file(ctx);
    let copied = copied?;
    let saved = saved?;
    if saved.size != bounds.size() || copied.size != saved.size {
        return Err("unexpected caption capture size".to_owned());
    }
    check_caption(&copied)?;
    check_caption(&saved)
}

fn run_markup_case(ctx: &Ctx, pid: u32, case: MarkupCase) -> Result<(), String> {
    let freeform = case == MarkupCase::FreeformEdge;
    ctx.write_settings(if freeform { "freeform" } else { "rectangle" }, true)?;
    wait_idle(pid);
    trigger_and_wait_for_overlay(ctx, pid, true)?;
    let m = ctx.primary().clone();
    let p = m.bounds;
    let at = |x: i32, y: i32| (p.left + x, p.top + y);
    let bounds = if freeform {
        let (cx, cy) = at(300, 250);
        let points: Vec<(i32, i32)> = (0..=60)
            .map(|i| {
                let a = f64::from(i) * std::f64::consts::TAU / 60.0;
                (
                    cx + (120.0 * a.cos()).round() as i32,
                    cy + (120.0 * a.sin()).round() as i32,
                )
            })
            .collect();
        drag(&points)?;
        Rect {
            left: cx - 120,
            top: cy - 120,
            right: cx + 121,
            bottom: cy + 121,
        }
    } else {
        drag(&line(at(100, 100), at(499, 399)))?;
        Rect {
            left: p.left + 100,
            top: p.top + 100,
            right: p.left + 500,
            bottom: p.top + 400,
        }
    };
    // Each drag and click returns once the overlay has handled its release: the toolbar is
    // up, then the pen chosen, then the line drawn.
    let (px, py) = toolbar_button(&m, bounds, snip_render::ControlId::Pen)
        .ok_or("no pen button on the toolbar")?;
    click(px, py)?;
    // The line: across the rectangle; from the circle's centre out past its edge, towards
    // a corner of its box.
    let (from, to) = if freeform {
        (at(300, 250), at(450, 400))
    } else {
        (at(150, 200), at(450, 200))
    };
    drag(&line(from, to))?;
    // Keys reach the overlay in the order they are sent.
    if case == MarkupCase::Undone {
        sys::press_ctrl(u16::from(b'Z'));
    }
    sys::press_ctrl(u16::from(b'C'));
    if !sys::wait_for(Duration::from_secs(2), || {
        !sys::any_visible(pid, "snip-overlay")
    }) {
        sys::press_key(0x1B);
        return Err("the overlay did not close".to_owned());
    }
    let clip = clipboard_picture(CLIPBOARD_LIMIT);
    let saved = take_saved_file(ctx);
    let clip = clip?;
    let check = |b: &Bitmap| -> Result<(), String> {
        match case {
            MarkupCase::Undone => check_rect(ctx, b, bounds),
            MarkupCase::Line => {
                if b.size != bounds.size() {
                    return Err(format!("size {:?}", b.size));
                }
                let y = (from.1 - bounds.top) as u32;
                // Along the middle of the line: the ink, opaque.
                for x in (from.0 - bounds.left + 4) as u32..(to.0 - bounds.left - 4) as u32 {
                    if b.pixel(x, y) != Some(pen_ink()) {
                        return Err(format!("pixel {x},{y} is not the pen's ink"));
                    }
                }
                // Away from it: the pattern, untouched.
                for (x, y) in [(10, 10), (200, y + 40), (390, 290)] {
                    let want = ctx.expected(bounds.left + x as i32, bounds.top + y as i32);
                    if b.pixel(x, y) != Some(want) {
                        return Err(format!("pixel {x},{y} is not the pattern"));
                    }
                }
                Ok(())
            }
            MarkupCase::FreeformEdge => {
                let (w, h) = (b.size.w, b.size.h);
                let (cx, cy) = (w / 2, h / 2);
                // On the line inside the circle: the ink.
                let inside = b.pixel(cx + 40, cy + 40);
                if inside != Some(pen_ink()) {
                    return Err(format!("inside the shape the line is {inside:?}"));
                }
                // On the line past the circle's edge, still inside its box: cut off with
                // the shape.
                let outside = b.pixel(w - 8, h - 8);
                if outside.is_some_and(|p| p[3] != 0) {
                    return Err(format!("outside the shape the line is {outside:?}"));
                }
                for (x, y) in [(0, 0), (w - 1, 0), (0, h - 1), (w - 1, h - 1)] {
                    if b.pixel(x, y).is_some_and(|p| p[3] != 0) {
                        return Err(format!("corner {x},{y} is not transparent"));
                    }
                }
                Ok(())
            }
        }
    };
    check(&clip).map_err(|e| format!("clipboard: {e}"))?;
    check(&saved?).map_err(|e| format!("saved file: {e}"))
}

// ---------- Blur and pixelate ----------

/// Win+Shift+S, a 400 x 300 selection of the pattern, Ctrl+U (and for `Pixelate`, the Blur
/// button again and Pixelate in its flyout), a blur dragged over the left half, Ctrl+C.
/// Outside the blur the copy is the pattern, bit for bit. Inside: with `Blur`, the seam
/// where the pattern's blue wraps from 255 to 0 (x = 256 on the primary monitor) is
/// smoothed away, so no pixel beside it keeps its value (a blur leaves the pattern's even
/// gradient as it is, so the plan's "no pixel at its original value" cannot hold there);
/// with `Pixelate`, every pixel is the mean of its block of 24 (strength 6, aligned to
/// the blur's top left, cut by its edges), within 1.
fn run_blur_case(ctx: &Ctx, pid: u32, look: snip_draw::BlurLook) -> Result<(), String> {
    use snip_render::ControlId;
    ctx.write_settings("rectangle", true)?;
    wait_idle(pid);
    trigger_and_wait_for_overlay(ctx, pid, true)?;
    let m = ctx.primary().clone();
    let p = m.bounds;
    let at = |x: i32, y: i32| (p.left + x, p.top + y);
    drag(&line(at(100, 100), at(499, 399)))?;
    let bounds = Rect {
        left: p.left + 100,
        top: p.top + 100,
        right: p.left + 500,
        bottom: p.top + 400,
    };
    // The overlay has handled the selection's release (and each click's below before the
    // next input): the toolbar is up, then Blur chosen, then its flyout open.
    sys::press_ctrl(u16::from(b'U'));
    if look == snip_draw::BlurLook::Pixelate {
        let (bx, by) =
            toolbar_button(&m, bounds, ControlId::Blur).ok_or("no Blur button on the toolbar")?;
        click(bx, by)?;
        let anchor = toolbar_rect(&m, bounds, ControlId::Blur).ok_or("no Blur button")?;
        let f = snip_render::flyout(
            snip_render::FlyoutKind::Blur,
            anchor,
            m.bounds,
            m.scale_percent,
            &snip_draw::default_style(),
        );
        let r = f
            .controls
            .iter()
            .find(|c| c.id == ControlId::BlurLookPixelate)
            .ok_or("no Pixelate in the Blur flyout")?
            .rect;
        click((r.left + r.right) / 2, (r.top + r.bottom) / 2)?;
        // A press inside the selection closes the flyout and does nothing else.
        let (cx, cy) = at(400, 300);
        click(cx, cy)?;
    }
    // From pixel 130,130 to 299,389: the blur covers 130..300 by 130..390. The press is
    // 30 px inside the selection's corner, beyond its handle's reach (8 DIPs, 12 px at
    // 150 %): a press within it resizes the selection whatever the tool.
    drag(&line(at(130, 130), at(299, 389)))?;
    let blur = Rect {
        left: p.left + 130,
        top: p.top + 130,
        right: p.left + 300,
        bottom: p.top + 390,
    };
    sys::press_ctrl(u16::from(b'C'));
    if !sys::wait_for(Duration::from_secs(2), || {
        !sys::any_visible(pid, "snip-overlay")
    }) {
        sys::press_key(0x1B);
        return Err("the overlay did not close".to_owned());
    }
    let clip = clipboard_picture(CLIPBOARD_LIMIT);
    let saved = take_saved_file(ctx);
    let check = |b: &Bitmap| check_blur(ctx, b, bounds, blur, look);
    check(&clip?).map_err(|e| format!("clipboard: {e}"))?;
    check(&saved?).map_err(|e| format!("saved file: {e}"))
}

fn check_blur(
    ctx: &Ctx,
    b: &Bitmap,
    bounds: Rect,
    blur: Rect,
    look: snip_draw::BlurLook,
) -> Result<(), String> {
    if b.size != bounds.size() {
        return Err(format!("size {:?}", b.size));
    }
    let px = |x: i32, y: i32| b.pixel((x - bounds.left) as u32, (y - bounds.top) as u32);
    // The Blur look fades out over a band outside its box; Pixelate has none.
    let band = match look {
        snip_draw::BlurLook::Blur => {
            snip_draw::blur_feather(snip_draw::default_style().blur.blur_strength).ceil() as i32 + 1
        }
        snip_draw::BlurLook::Pixelate => 0,
    };
    for y in bounds.top..bounds.bottom {
        for x in bounds.left..bounds.right {
            let inside = x >= blur.left - band
                && x < blur.right + band
                && y >= blur.top - band
                && y < blur.bottom + band;
            if !inside && px(x, y) != Some(ctx.expected(x, y)) {
                return Err(format!("pixel {x},{y} outside the blur is not the pattern"));
            }
        }
    }
    match look {
        snip_draw::BlurLook::Blur => {
            let vb = ctx.virtual_bounds();
            let seam = vb.left + 256;
            if seam - 4 < blur.left || seam + 4 > blur.right {
                return Err(format!("the seam at x {seam} is not inside the blur"));
            }
            for y in [
                blur.top + 40,
                (blur.top + blur.bottom) / 2,
                blur.bottom - 40,
            ] {
                for x in seam - 3..seam + 3 {
                    if px(x, y) == Some(ctx.expected(x, y)) {
                        return Err(format!("pixel {x},{y} by the seam kept its value"));
                    }
                }
            }
            Ok(())
        }
        snip_draw::BlurLook::Pixelate => {
            let n = snip_draw::pixel_block(snip_draw::default_style().blur.pixel_strength) as i32;
            for y in blur.top..blur.bottom {
                for x in blur.left..blur.right {
                    let x0 = blur.left + (x - blur.left) / n * n;
                    let y0 = blur.top + (y - blur.top) / n * n;
                    let (x1, y1) = ((x0 + n).min(blur.right), (y0 + n).min(blur.bottom));
                    let mut sum = [0i64; 3];
                    for yy in y0..y1 {
                        for xx in x0..x1 {
                            let e = ctx.expected(xx, yy);
                            for c in 0..3 {
                                sum[c] += i64::from(e[c]);
                            }
                        }
                    }
                    let count = i64::from((x1 - x0) * (y1 - y0));
                    let got = px(x, y).ok_or("outside the picture")?;
                    for c in 0..3 {
                        let mean = (sum[c] + count / 2) / count;
                        if (i64::from(got[c]) - mean).abs() > 1 {
                            return Err(format!(
                                "pixel {x},{y} is {got:?}, its block's mean channel {c} {mean}"
                            ));
                        }
                    }
                }
            }
            Ok(())
        }
    }
}

// ---------- Colour picker ----------

/// Win+Shift+S, More tools, Colour picker; a click on the pattern's pixel 300, 200 of the
/// primary monitor fixes its colour; a click on the value copies it: the clipboard's text
/// is that pixel as HEX, and the overlay is closed.
fn run_colour_picker_case(ctx: &Ctx, pid: u32) -> Result<(), String> {
    ctx.write_settings("rectangle", true)?;
    wait_idle(pid);
    let p = ctx.primary().bounds;
    pick_colour(
        ctx,
        pid,
        (p.left + 100, p.top + 100),
        (p.left + 300, p.top + 200),
    )
}

/// The overlay opened with the pointer at `opened`, the colour picker from More tools, a
/// click at `picked`, and the pattern's colour there copied as HEX.
fn pick_colour(ctx: &Ctx, pid: u32, opened: (i32, i32), picked: (i32, i32)) -> Result<(), String> {
    use snip_render::ControlId;
    trigger_at(ctx, pid, true, opened)?;
    let m = ctx.primary().clone();
    let centre = |r: Rect| ((r.left + r.right) / 2, (r.top + r.bottom) / 2);
    let mut bar = capture_bar_model(&m);
    let more = bar
        .controls
        .iter()
        .find(|c| c.id == ControlId::MoreTools)
        .ok_or("no More tools button")?
        .rect;
    // Each click returns once the overlay has handled its release: the menu open, then the
    // picker on, then the colour fixed where the press was.
    click(centre(more).0, centre(more).1)?;
    let (mx, my) = centre(more);
    bar.click(snip_geometry::Point { x: mx, y: my });
    let item = bar
        .menu
        .items
        .iter()
        .find(|c| c.id == ControlId::ToolColorPicker)
        .ok_or("no Colour picker item")?
        .rect;
    click(centre(item).0, centre(item).1)?;
    let (px, py) = picked;
    click(px, py)?;
    let want_color = ctx.expected(px, py);
    let picker =
        snip_render::color_picker_bar(&m, want_color, snip_render::ColorFormat::Hex, false);
    let value = picker
        .controls
        .iter()
        .find(|c| c.id == ControlId::HexValue)
        .ok_or("no value on the picker's bar")?
        .rect;
    let before = sys::clipboard_sequence();
    click(centre(value).0, centre(value).1)?;
    if !sys::wait_for(Duration::from_secs(2), || {
        !sys::any_visible(pid, "snip-overlay")
    }) {
        sys::press_key(0x1B);
        sys::press_key(0x1B);
        return Err("the overlay did not close".to_owned());
    }
    let want = snip_render::format_hex(want_color);
    wait::clipboard_change(before, Duration::from_secs(2))
        .map_err(|e| format!("no HEX copied: {e}"))?;
    let end = Instant::now() + Duration::from_secs(2);
    loop {
        let text = snip_output::read_text();
        if text.as_deref() == Some(want.as_str()) {
            return Ok(());
        }
        if Instant::now() >= end {
            return Err(format!("the clipboard text is not {want}"));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

// ---------- Benchmark ----------

// ---------- Saving rules and the corner card ----------
//
// Read with "clipboard first". "Auto-save on, Quick markup on, a line drawn,
// Ctrl+C: exactly one new file holding the line" is `quick markup, Line` above (it checks
// the clipboard and the one saved file); these cases add the rest of the saving rules.

/// How long a file may take to appear, and how long to watch for one that must not.
const FILE_LIMIT: Duration = Duration::from_secs(5);
const NO_FILE_WATCH: Duration = Duration::from_millis(1500);

fn centre_of(r: Rect) -> (i32, i32) {
    ((r.left + r.right) / 2, (r.top + r.bottom) / 2)
}

fn rect_of(r: [i32; 4]) -> Rect {
    Rect {
        left: r[0],
        top: r[1],
        right: r[2],
        bottom: r[3],
    }
}

/// Win+Shift+S and a 400 x 300 rectangle at 100,100 of the primary monitor.
fn select_rectangle(ctx: &Ctx, pid: u32) -> Result<Rect, String> {
    trigger_and_wait_for_overlay(ctx, pid, true)?;
    let p = ctx.primary().bounds;
    drag(&line(
        (p.left + 100, p.top + 100),
        (p.left + 499, p.top + 399),
    ))?;
    Ok(Rect {
        left: p.left + 100,
        top: p.top + 100,
        right: p.left + 500,
        bottom: p.top + 400,
    })
}

/// With Quick markup on and `bounds` selected: the Pen, and a line across the middle.
fn draw_overlay_line(ctx: &Ctx, bounds: Rect) -> Result<(), String> {
    let m = ctx.primary().clone();
    // The selection's release, then the pen's click, are handled before the next input.
    let (px, py) = toolbar_button(&m, bounds, snip_render::ControlId::Pen)
        .ok_or("no pen button on the toolbar")?;
    click(px, py)?;
    let y = bounds.top + 100;
    drag(&line((bounds.left + 50, y), (bounds.left + 350, y)))
}

/// Whether `b` holds the pen's ink along a horizontal line from `x0` to `x1`, on some row
/// of `rows`.
fn has_line(b: &Bitmap, rows: std::ops::Range<u32>, x0: u32, x1: u32) -> bool {
    rows.into_iter()
        .any(|y| (x0..x1).all(|x| b.pixel(x, y) == Some(pen_ink())))
}

/// Fails if a file turns up in the Screenshots folder within [`NO_FILE_WATCH`].
fn no_file_appears(ctx: &Ctx) -> Result<(), String> {
    let appeared = sys::wait_for(NO_FILE_WATCH, || !list_files(&ctx.shots).is_empty());
    if appeared {
        let names: Vec<_> = list_files(&ctx.shots)
            .iter()
            .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
            .collect();
        clean_screenshots(&ctx.shots);
        return Err(format!("a file was written: {names:?}"));
    }
    Ok(())
}

/// Auto-save on or off, Quick markup on: a selection, a line, Esc. No file, and the
/// clipboard is not touched.
fn run_escape_case(ctx: &Ctx, pid: u32, auto_save: bool) -> Result<(), String> {
    ctx.write_settings_with("rectangle", true, auto_save, false)?;
    wait_idle(pid);
    let bounds = select_rectangle(ctx, pid)?;
    draw_overlay_line(ctx, bounds)?;
    let before = sys::clipboard_sequence();
    sys::press_key(0x1B);
    if !sys::wait_for(Duration::from_secs(2), || {
        !sys::any_visible(pid, "snip-overlay")
    }) {
        sys::press_key(0x1B);
        return Err("the overlay did not close on Esc".to_owned());
    }
    no_file_appears(ctx)?;
    if sys::clipboard_sequence() != before || sys::clipboard_has_bitmap() {
        return Err("the clipboard changed".to_owned());
    }
    Ok(())
}

/// Auto-save off, Quick markup on: a line, Ctrl+C. The line is on the clipboard; no file.
fn run_copied_line_no_file_case(ctx: &Ctx, pid: u32) -> Result<(), String> {
    ctx.write_settings_with("rectangle", true, false, false)?;
    wait_idle(pid);
    let bounds = select_rectangle(ctx, pid)?;
    draw_overlay_line(ctx, bounds)?;
    sys::press_ctrl(u16::from(b'C'));
    if !sys::wait_for(Duration::from_secs(2), || {
        !sys::any_visible(pid, "snip-overlay")
    }) {
        sys::press_key(0x1B);
        return Err("the overlay did not close".to_owned());
    }
    let clip = clipboard_picture(CLIPBOARD_LIMIT)?;
    if clip.size != bounds.size() {
        return Err(format!("clipboard: size {:?}", clip.size));
    }
    if !has_line(&clip, 96..105, 60, 340) {
        return Err("clipboard: no pen line".to_owned());
    }
    no_file_appears(ctx)
}

/// Waits for the corner card and puts the pointer over it, which keeps it past
/// `preview_seconds` (1 s, less than some checks take before the click); the card's window.
fn hover_card(pid: u32) -> Result<isize, String> {
    let card = || {
        sys::windows_of(pid, "snip.preview")
            .into_iter()
            .find(|&h| sys::is_visible(h))
    };
    if wait::until(CLIPBOARD_LIMIT, "the corner card", || card().is_some()).is_err() {
        return Err("the corner card did not appear".to_owned());
    }
    let h = card().ok_or("the corner card went")?;
    let first = sys::window_rect(h).ok_or("the card has no rectangle")?;
    let (x, y) = centre_of(rect_of(first));
    sys::move_to(x, y);
    Ok(h)
}

/// Clicks "Mark up" (`on_button`) or the picture (a click outside its
/// buttons opens the editor too) of card `h` ([`hover_card`]), once its entrance has ended:
/// it rises into place, logging [`CARD_AT_REST`] after the pre-capture mark. Returns when the click was released.
fn click_card(
    ctx: &Ctx,
    h: isize,
    on_button: bool,
    cards_before: wait::Mark,
) -> Result<Instant, String> {
    if snip_win::animations_enabled() {
        ctx.log
            .wait_for_more(CARD_AT_REST, &cards_before, wait::LIMIT)
            .map_err(|e| format!("the corner card's entrance did not end: {e}"))?;
    }
    let r = rect_of(sys::window_rect(h).ok_or("the card has no rectangle")?);
    let scale = ctx.primary().scale_percent;
    let layout = snip_render::preview_layout(r, scale, &snip_render::PreviewNote::None);
    let (x, y) = if on_button {
        let b = layout
            .buttons
            .iter()
            .find(|b| b.action == snip_render::PreviewAction::Open)
            .ok_or("no Mark up on the card")?;
        centre_of(b.rect)
    } else {
        centre_of(layout.media)
    };
    click_uncaptured(x, y)?;
    Ok(Instant::now())
}

/// The editor window of `pid` that shows with the title `title`, waited for; and how long
/// it took from `since`.
fn wait_for_editor(pid: u32, title: &str, since: Instant) -> Result<(isize, f64), String> {
    let mut found = None;
    sys::wait_for(Duration::from_secs(3), || {
        found = sys::windows_of(pid, "snip editor")
            .into_iter()
            .find(|&h| sys::is_visible(h) && sys::title(h) == title);
        found.is_some()
    });
    let ms = since.elapsed().as_secs_f64() * 1000.0;
    match found {
        Some(h) => Ok((h, ms)),
        None => {
            let titles: Vec<String> = sys::windows_of(pid, "snip editor")
                .into_iter()
                .filter(|&h| sys::is_visible(h))
                .map(sys::title)
                .collect();
            Err(format!("no editor titled {title:?} (editors: {titles:?})"))
        }
    }
}

/// Makes editor `h` reachable by the harness's clicks. The pattern window is topmost over
/// every monitor, so an ordinary window such as the editor opens under it, and clicks
/// there reach the pattern; the editor is put among the topmost windows above it, without
/// activating it (a click does that, as for the user). Fails if its client area is still
/// not the window under the pointer there.
fn reach_editor(ctx: &Ctx, h: isize) -> Result<(), String> {
    let client = rect_of(sys::client_rect(h).ok_or("the editor has no client area")?);
    let (x, y) = centre_of(client);
    let under = |w: isize| {
        if w == h {
            "the editor"
        } else if sys::windows_of(ctx.pattern_pid.get(), "snip-e2e-pattern").contains(&w) {
            "the pattern window"
        } else {
            "another window"
        }
    };
    let before = sys::window_at(x, y);
    if before != h {
        println!(
            "     the editor opened under {}; raised among the topmost windows",
            under(before)
        );
        if !sys::make_topmost(h) {
            return Err("the editor could not be raised".to_owned());
        }
    }
    // The editor may still be in the middle of showing itself: the raise counts once it is
    // done with that.
    let raised = Instant::now();
    if !sys::wait_for(wait::LIMIT, || sys::window_at(x, y) == h) {
        return Err(format!("{} covers the editor", under(sys::window_at(x, y))));
    }
    if before != h {
        let ms = raised.elapsed().as_secs_f64() * 1000.0;
        println!("     on top {ms:.0} ms after the raise");
    }
    Ok(())
}

/// Closes editor `h` with WM_CLOSE; fails if it stays (it asked to save: a change was not
/// saved).
fn close_editor(pid: u32, h: isize) -> Result<(), String> {
    sys::close_window(h);
    let closed = sys::wait_for(Duration::from_secs(2), || {
        !sys::windows_of(pid, "snip editor").contains(&h) || !sys::is_visible(h)
    });
    if closed {
        Ok(())
    } else {
        Err("the editor did not close: it asks to save, so a change was not saved".to_owned())
    }
}

/// The editor's client area on the screen, its scale and its command row (in screen
/// pixels), laid out as the editor lays it out with no tool chosen.
fn editor_row(ctx: &Ctx, h: isize) -> Result<(Rect, u32, snip_render::Bar), String> {
    let client = rect_of(sys::client_rect(h).ok_or("the editor has no client area")?);
    let (cx, cy) = centre_of(client);
    let scale = ctx
        .layout
        .nearest(snip_geometry::Point { x: cx, y: cy })
        .scale_percent;
    let bar = snip_render::markup_toolbar(
        snip_render::ToolbarKind::Editor,
        scale,
        snip_draw::Tool::Select,
        &snip_draw::default_style(),
        false,
        false,
        // The settings turn text on: Scan text, at rest, is on the row and moves the tools.
        snip_render::TextTools::Off,
        snip_render::RecordAction::Hidden,
    );
    let row =
        snip_render::command_row(&bar, client.width() as i32).translate(client.left, client.top);
    Ok((client, scale, row))
}

fn row_button(row: &snip_render::Bar, id: snip_render::ControlId) -> Result<Rect, String> {
    row.controls
        .iter()
        .find(|c| c.id == id)
        .map(|c| c.rect)
        .ok_or_else(|| format!("no {id:?} on the editor's row"))
}

/// The middle of the editor's canvas: the picture's middle at fit zoom.
fn canvas_middle(client: Rect, scale: u32) -> (i32, i32) {
    let row = dip_to_px(snip_render::COMMAND_ROW_DIP, scale);
    (
        (client.left + client.right) / 2,
        (client.top + row + client.bottom) / 2,
    )
}

/// Where an editor whose client area is `client` (screen pixels) at `scale` shows a
/// picture of `w` x `h` pixels at fit zoom: under the command row, [`EDITOR_MARGIN_DIP`]
/// clear of the canvas's sides, never enlarged, centred. Drawing tools draw only on it (a
/// press beside it draws nothing).
fn editor_picture(client: Rect, scale: u32, (w, h): (i32, i32)) -> Rect {
    let top = client.top + dip_to_px(snip_render::COMMAND_ROW_DIP, scale);
    let (cw, ch) = (client.right - client.left, client.bottom - top);
    let m = dip_to_px(EDITOR_MARGIN_DIP, scale);
    let k = (f64::from(cw - 2 * m) / f64::from(w.max(1)))
        .min(f64::from(ch - 2 * m) / f64::from(h.max(1)))
        .min(1.0);
    let (sw, sh) = (f64::from(w) * k, f64::from(h) * k);
    let left = client.left + ((f64::from(cw) - sw) / 2.0).floor() as i32;
    let top = top + ((f64::from(ch) - sh) / 2.0).floor() as i32;
    Rect {
        left,
        top,
        right: left + sw.floor() as i32,
        bottom: top + sh.floor() as i32,
    }
}

/// The editor's space round the picture at fit zoom (snip-core's `editor::MARGIN_DIP`).
const EDITOR_MARGIN_DIP: f32 = 48.0;

/// In editor `h` on a 400 x 300 picture: the Pen, a line across the middle, then More ->
/// Save (over the file).
fn draw_and_save_in_editor(ctx: &Ctx, h: isize) -> Result<(), String> {
    use snip_render::ControlId;
    reach_editor(ctx, h)?;
    let (client, scale, row) = editor_row(ctx, h)?;
    // Each click and drag returns once the editor has handled its release: the pen
    // chosen, the line drawn, then More open.
    let (px, py) = centre_of(row_button(&row, ControlId::Pen)?);
    click(px, py)?;
    let (mx, my) = canvas_middle(client, scale);
    drag(&line((mx - 150, my), (mx + 150, my)))?;
    let text = centre_of(row_button(&row, ControlId::AddText)?);
    add_caption(h, text, (mx - 140, my - 110))?;
    let more = row_button(&row, ControlId::More)?;
    let (x, y) = centre_of(more);
    click(x, y)?;
    let local = Rect {
        left: 0,
        top: 0,
        right: client.width() as i32,
        bottom: client.height() as i32,
    };
    let menu = snip_render::flyout(
        snip_render::FlyoutKind::More {
            save: true,
            pin: true,
        },
        more.translate(-client.left, -client.top),
        local,
        scale,
        &snip_draw::default_style(),
    );
    let save = menu
        .controls
        .iter()
        .find(|c| c.id == ControlId::MoreSave)
        .ok_or("no Save in More")?
        .rect
        .translate(client.left, client.top);
    let (x, y) = centre_of(save);
    click(x, y)
}

/// Auto-save on or off, Quick markup off: a 400 x 300 rectangle, then the corner card.
/// With auto-save on, the file is there right after the release and is the plain pattern;
/// "Mark up" opens an editor titled after it (within 100 ms, provisional); a
/// line drawn there and More -> Save write it into the same file, with no second file.
/// With auto-save off: no file, and a click on the card's picture opens "Untitled - Facet".
fn run_card_editor_case(ctx: &Ctx, pid: u32, auto_save: bool) -> Result<(), String> {
    ctx.write_settings_with("rectangle", false, auto_save, false)?;
    wait_idle(pid);
    let cards = ctx.log.mark();
    let bounds = select_rectangle(ctx, pid)?;
    let released = Instant::now();
    let name = if auto_save {
        let mut found = None;
        sys::wait_for(FILE_LIMIT, || {
            found = list_files(&ctx.shots)
                .into_iter()
                .find(|p| p.extension().is_some_and(|x| x == "png"));
            found.is_some()
        });
        let path = found.ok_or("no file was saved at capture time")?;
        println!(
            "     the file was there {:.0} ms after the release",
            released.elapsed().as_secs_f64() * 1000.0
        );
        Some(path)
    } else {
        None
    };
    let card = hover_card(pid)?;
    match &name {
        // Written whole under a temporary name, then renamed: whole once it has its name.
        Some(path) => {
            let saved = decode_png(path)?;
            check_rect(ctx, &saved, bounds).map_err(|e| format!("saved at capture: {e}"))?;
        }
        None => no_file_appears(ctx)?,
    }
    let clicked = click_card(ctx, card, auto_save, cards)?;
    let title = match &name {
        Some(p) => format!(
            "{} - Facet",
            p.file_name()
                .map(|n| n.to_string_lossy())
                .unwrap_or_default()
        ),
        None => "Untitled - Facet".to_owned(),
    };
    let (h, ms) = wait_for_editor(pid, &title, clicked)?;
    println!("     the editor showed {ms:.0} ms after the click (provisional; plan: 100 ms)");
    let Some(path) = name else {
        return close_editor(pid, h);
    };
    let saves = ctx.log.mark();
    draw_and_save_in_editor(ctx, h)?;
    if let Err(e) = ctx.log.wait_for_more(EDITOR_SAVED, &saves, wait::LIMIT) {
        clean_screenshots(&ctx.shots);
        let _ = close_editor(pid, h);
        return Err(format!("More -> Save wrote nothing: {e}"));
    }
    let files = list_files(&ctx.shots);
    if files != [path.clone()] {
        clean_screenshots(&ctx.shots);
        let _ = close_editor(pid, h);
        return Err(format!(
            "after Save the folder holds {files:?}, not only {path:?}"
        ));
    }
    let saved = decode_png(&path);
    let closed = close_editor(pid, h);
    clean_screenshots(&ctx.shots);
    let saved = saved?;
    if saved.size != bounds.size() {
        return Err(format!("saved from the editor: size {:?}", saved.size));
    }
    if !has_line(&saved, 140..161, 70, 330) {
        return Err("the file saved from the editor has no pen line".to_owned());
    }
    check_caption(&saved)?;
    if saved.pixel(10, 10) != Some(ctx.expected(bounds.left + 10, bounds.top + 10)) {
        return Err("the file saved from the editor lost the pattern".to_owned());
    }
    closed
}

/// Plain PrtScn with `print_screen_full_screen` on (auto-save off): the whole screen at once, then "Mark up" opens
/// an untitled editor on it, whose Ctrl+C gives the whole screen's pattern back.
fn run_print_screen_case(ctx: &Ctx, pid: u32) -> Result<(), String> {
    ctx.write_settings_with("rectangle", true, false, true)?;
    wait_idle(pid);
    sys::empty_clipboard();
    let p = ctx.primary().bounds;
    sys::move_to(p.left + 100, p.top + 100);
    let cards = ctx.log.mark();
    ctx.ready_to_trigger()?;
    if !sys::press_print_screen() {
        return Err("the key press was refused".to_owned());
    }
    // No overlay: the capture is on the clipboard at once, and the card follows; the
    // pointer keeps it while the whole screen is compared.
    let card = hover_card(pid)?;
    let whole = ctx.virtual_bounds();
    let clip = clipboard_picture(CLIPBOARD_LIMIT)?;
    check_rect(ctx, &clip, whole).map_err(|e| format!("clipboard after PrtScn: {e}"))?;
    let clicked = click_card(ctx, card, true, cards)?;
    let (h, ms) = wait_for_editor(pid, "Untitled - Facet", clicked)?;
    println!("     the editor showed {ms:.0} ms after the click (provisional)");
    // A click on the canvas beside the picture gives the editor the keyboard; no tool is
    // chosen, so it draws nothing.
    if let Err(e) = reach_editor(ctx, h) {
        let _ = close_editor(pid, h);
        return Err(e);
    }
    let client = rect_of(sys::client_rect(h).ok_or("the editor has no client area")?);
    let in_front = click(client.left + 4, client.bottom - 4).and_then(|()| {
        wait::until(wait::LIMIT, "the editor in front", || {
            sys::foreground_window() == h
        })
    });
    if let Err(e) = in_front {
        let _ = close_editor(pid, h);
        return Err(e);
    }
    sys::empty_clipboard();
    sys::press_ctrl(u16::from(b'C'));
    let copied = clipboard_picture(CLIPBOARD_LIMIT);
    let closed = close_editor(pid, h);
    check_rect(ctx, &copied?, whole).map_err(|e| format!("the editor's copy: {e}"))?;
    no_file_appears(ctx)?;
    closed
}

fn differs(a: [u8; 4], b: [u8; 4]) -> bool {
    (0..3).any(|i| (i16::from(a[i]) - i16::from(b[i])).abs() > PROBE_TOLERANCE)
}

/// Runs the benchmark. Clipboard benchmarks empty the clipboard even on failure. The
/// scratch folder is emptied but for Facet's logs of the run ([`keep_only_logs`]; all of it
/// stays with `SNIP_E2E_KEEP`), and the pattern captures Snipping Tool saved in the
/// Screenshots folder are removed. Picker and pin runs leave both user locations alone.
fn bench(args: &Args) -> Result<bool, String> {
    validate_bench(args)?;
    let ctx = Ctx::new(args)?;
    let snip = if args.snipping_tool {
        None
    } else {
        Some(ctx.start_snip(args)?)
    };
    let real_shots = args
        .scenario
        .is_none()
        .then(|| snip_win::screenshots_folder().ok())
        .flatten();
    let shots_before = real_shots.as_deref().map(list_files).unwrap_or_default();
    let mut notes = Vec::new();
    let result = snip_e2e::rec_guard::run_then_clean(
        &mut Vec::new(),
        |_| bench_runs(args, ctx, snip),
        || {
            if args.scenario.is_none() {
                sys::empty_clipboard();
            }
            keep_only_logs(&args.dir);
        },
    );
    if let Some(folder) = &real_shots {
        let (deleted, left) = delete_new_screenshots(folder, &shots_before);
        if deleted > 0 {
            notes.push(format!(
                "deleted {deleted} pattern captures from the Screenshots folder"
            ));
        }
        if left > 0 {
            notes.push(format!(
                "{left} other new files are in the Screenshots folder: delete them by hand"
            ));
        }
    }
    let (mut text, passed) = match result {
        Ok(r) => r,
        Err(e) => {
            for n in &notes {
                eprintln!("harness: {n}");
            }
            return Err(e);
        }
    };
    for n in &notes {
        text.push_str(n);
        text.push('\n');
    }
    print!("{text}");
    let out = args.out.clone().ok_or("bench needs --out")?;
    if let Some(dir) = out.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    }
    let mut f =
        std::fs::File::create(&out).map_err(|e| format!("create {}: {e}", out.display()))?;
    f.write_all(text.as_bytes())
        .map_err(|e| format!("write {}: {e}", out.display()))?;
    println!("written to {}", out.display());
    Ok(passed)
}

fn validate_bench(args: &Args) -> Result<(), String> {
    args.out.as_ref().ok_or("bench needs --out")?;
    if let Some((exe, _)) = sys::find_core() {
        return Err(format!(
            "{exe} runs: its hook would take the key. Quit it first."
        ));
    }
    if args.grant_foreground && (args.unfocused || args.snipping_tool || args.full_screen) {
        return Err(
            "--grant-foreground needs Facet opening focused over the pattern (no --unfocused, \
             --tool snipping-tool or --region full)"
                .to_owned(),
        );
    }
    if args.trigger == Trigger::Uri
        && (args.snipping_tool || args.full_screen || args.grant_foreground)
    {
        return Err(
            "--trigger uri measures Facet's overlay only (no --tool snipping-tool, \
             --region full or --grant-foreground)"
                .to_owned(),
        );
    }
    if args.full_screen && args.snipping_tool {
        return Err("--region full measures Facet only".to_owned());
    }
    Ok(())
}

/// The runs and the idle sampling: the result text and whether no key press was missed.
fn bench_runs(args: &Args, ctx: Ctx, snip: Option<Proc>) -> Result<(String, bool), String> {
    let header = sys::header();
    let (class, pm, sm) = sys::own_priority();
    if is_provisional(class, pm, sm) {
        eprintln!(
            "harness: not at Normal priority on every core; the results are marked provisional. \
             Run `cargo xtask bench` from your own terminal for numbers that count."
        );
    }
    if let Some(action) = args.scenario {
        let snip = snip.ok_or("--scenario needs Facet")?;
        return bench_action::run(action, args, &ctx, snip, header);
    }
    let tool = if args.snipping_tool {
        "snipping-tool"
    } else {
        "snip"
    };
    if args.full_screen {
        // PrtScn takes the whole screen at once and the file is saved, as by default.
        ctx.write_settings_with("rectangle", false, true, true)?;
    } else if snip.is_some() {
        ctx.write_settings("rectangle", false)?;
    }
    let pattern = ctx.start_pattern(&[])?;
    let snip = match snip {
        Some(s) if args.full_screen => {
            let result = full_screen_runs(args, &ctx, s.pid());
            drop(pattern);
            ctx.stop_snip(s);
            return result;
        }
        other => other,
    };

    let primary = ctx.primary().clone();
    let probe = (
        primary.bounds.width() / 2,
        dip_to_px(40.0, primary.scale_percent).max(0) as u32,
    );
    let probe_expected = ctx.expected(
        primary.bounds.left + probe.0 as i32,
        primary.bounds.top + probe.1 as i32,
    );
    let mut dda = Duplication::primary()?;
    let (mut overlay_ms, mut clipboard_ms, mut missed) = (Vec::new(), Vec::new(), 0u32);
    // Where the open paid for the foreground switch, from snip's own step line.
    let (mut show_windows_ms, mut take_fg_ms, mut refused) = (Vec::new(), Vec::new(), 0u32);
    let mut paths = Vec::new();
    let (mut shown_ms, mut cold_warm_ms) = (Vec::new(), Vec::new());
    let lead = Duration::from_millis(u64::from(args.prefix_lead_ms));
    let grant_to = snip
        .as_ref()
        .filter(|_| args.grant_foreground)
        .map(Proc::pid);
    let p = primary.bounds;
    for run in 1..=args.runs {
        match &snip {
            Some(s) => {
                sys::wait_for(Duration::from_secs(3), || {
                    !sys::any_visible(s.pid(), "snip-overlay")
                });
                if args.gap_seconds > 0 {
                    // The idle trim's timer starts once nothing draws: the toast and the
                    // card closed too.
                    sys::wait_for(Duration::from_secs(15), || {
                        ["snip-overlay", "snip.toast", "snip.preview"]
                            .iter()
                            .all(|class| !sys::any_visible(s.pid(), class))
                    });
                }
                std::thread::sleep(Duration::from_millis(300));
            }
            None => std::thread::sleep(Duration::from_millis(1500)),
        }
        // No input and nothing drawn during the gap (`--gap-seconds`).
        std::thread::sleep(Duration::from_secs(u64::from(args.gap_seconds)));
        sys::empty_clipboard();
        let seq0 = sys::clipboard_sequence();
        sys::move_to(p.left + 100, p.top + 100);
        std::thread::sleep(Duration::from_millis(50));
        dda.drain();
        ctx.ready_to_trigger()?;
        let steps_before = ctx.log.mark();
        let mut granted = true;
        // `--trigger uri`: the launch, reaped once the run is over.
        let mut launched = None;
        let t0 = match args.trigger {
            Trigger::Keys => sys::press_win_shift_s_with(&ctx.clock, lead, || {
                if let Some(pid) = grant_to {
                    granted = grant_foreground(&ctx, pid);
                }
            })
            .ok_or("the key press was refused")?,
            Trigger::Uri => {
                let mut c = ctx.snip_command()?;
                c.args(["--uri", BENCH_LINK]);
                let t0 = ctx.clock.now();
                launched = Some(
                    c.spawn()
                        .map_err(|e| format!("start {} --uri: {e}", ctx.snip.display()))?,
                );
                t0
            }
        };
        if !granted {
            refused += 1;
        }
        let end = Instant::now() + Duration::from_secs(2);
        let mut shown = None;
        let mut frames = 0u32;
        let mut last_px = None;
        while Instant::now() < end && shown.is_none() {
            if let Some((t, px)) = dda.next(50, probe.0, probe.1)? {
                frames += 1;
                last_px = Some(px);
                if differs(px, probe_expected) {
                    shown = Some(t);
                }
            }
        }
        let Some(shown) = shown else {
            missed += 1;
            let visible = snip
                .as_ref()
                .is_some_and(|s| sys::any_visible(s.pid(), OVERLAY));
            println!(
                "run={run} overlay=timeout frames={frames} last={last_px:?} expected={probe_expected:?} overlay_visible={visible}"
            );
            sys::press_key(0x1B);
            continue;
        };
        let o = ctx.clock.ms(t0, shown);
        std::thread::sleep(Duration::from_millis(150));
        let points = line((p.left + 100, p.top + 100), (p.left + 499, p.top + 399));
        sys::move_to(points[0].0, points[0].1);
        std::thread::sleep(Duration::from_millis(20));
        sys::left_button(true);
        for &(x, y) in &points[1..] {
            std::thread::sleep(Duration::from_millis(4));
            sys::move_to(x, y);
        }
        std::thread::sleep(Duration::from_millis(20));
        let t1 = ctx.clock.now();
        sys::left_button(false);
        let end = Instant::now() + Duration::from_secs(3);
        let mut ready = None;
        while Instant::now() < end {
            if sys::clipboard_sequence() != seq0 && sys::clipboard_has_bitmap() {
                ready = Some(ctx.clock.now());
                break;
            }
            std::thread::yield_now();
        }
        let c = ready.map(|t2| ctx.clock.ms(t1, t2));
        let steps = snip
            .as_ref()
            .and_then(|_| {
                ctx.log
                    .wait_for_more(OVERLAY_SHOWN, &steps_before, Duration::from_secs(1))
                    .ok()
            })
            .map(|l| {
                (
                    log_number(&l, "show_windows_ms"),
                    log_number(&l, "take_foreground_ms"),
                    activation_path(&l),
                )
            });
        let (sw, tf, path) = steps.unwrap_or_default();
        show_windows_ms.extend(sw);
        take_fg_ms.extend(tf);
        paths.extend(path);
        // Core's own view of the open: its time from the request, and whether the sessions
        // came from the prefix (`warm_sessions`) or the cold-open warm-up (`cold_*`).
        let captured = snip.as_ref().and_then(|_| {
            ctx.log
                .wait_for_more(CAPTURE_SHOWN, &steps_before, Duration::from_secs(1))
                .ok()
        });
        let freeze = snip
            .as_ref()
            .and_then(|_| ctx.log.newer_than(FREEZE_TIMING, &steps_before));
        let field = |l: &Option<String>, k: &str| l.as_deref().and_then(|l| log_number(l, k));
        let core_shown = field(&captured, "shown_ms");
        shown_ms.extend(core_shown);
        let cold_warm = field(&captured, "cold_warm_ms");
        cold_warm_ms.extend(cold_warm);
        let show = |v: Option<f64>| v.map_or("none".to_owned(), |v| format!("{v:.2}"));
        println!(
            "run={run} overlay_ms={o:.2} clipboard_ms={} show_windows_ms={} take_foreground_ms={} \
             activated={} shown_ms={} warm_sessions={} cold_sessions={} cold_warm_ms={} freeze_warm={} \
             freeze_first_frame_ms={}{}",
            c.map_or("timeout".to_owned(), |c| format!("{c:.2}")),
            show(sw),
            show(tf),
            path.map_or("none", ActivationPath::name),
            show(core_shown),
            field(&captured, "warm_sessions").map_or("none".to_owned(), |n| format!("{n}")),
            field(&captured, "cold_sessions").map_or("none".to_owned(), |n| format!("{n}")),
            show(cold_warm),
            freeze
                .as_deref()
                .and_then(|l| log_word(l, "warm"))
                .unwrap_or("none"),
            show(field(&freeze, "first_frame_ms")),
            if granted { "" } else { " grant=refused" }
        );
        overlay_ms.push(o);
        if let Some(c) = c {
            clipboard_ms.push(c);
        } else {
            // No capture came (a tool not yet taking input on its first opening, say): its
            // overlay is still up over the whole monitor. Esc closes it so the next run starts
            // from the desktop, as every other run does.
            sys::press_key(0x1B);
            std::thread::sleep(Duration::from_millis(500));
        }
        clean_screenshots(&ctx.shots);
        if let Some(mut child) = launched {
            let _ = child.wait();
        }
    }

    let mut lines = vec![
        header,
        format!(
            "tool={tool} runs={} monitors={} gap_s={} prefix_lead_ms={} grant_foreground={} \
             trigger={}",
            args.runs,
            ctx.layout.monitors().len(),
            args.gap_seconds,
            args.prefix_lead_ms,
            args.grant_foreground,
            match args.trigger {
                Trigger::Keys => "keys",
                Trigger::Uri => "uri",
            }
        ),
    ];
    let stat = |name: &str, v: &[f64]| match median_p95(v) {
        Some((m, p95)) => format!("{name} median={m:.2} p95={p95:.2} n={}", v.len()),
        None => format!("{name} no values"),
    };
    lines.push(format!(
        "{} missed={missed}",
        stat("key_to_overlay_ms", &overlay_ms)
    ));
    lines.push(stat("confirm_to_clipboard_ms", &clipboard_ms));
    if snip.is_some() {
        // Under injected keys snip may not take the foreground in its show: the switch is
        // then paid in `take_foreground_ms` instead of `show_windows_ms` (the two trade
        // places), unlike most real opens (`cargo xtask uselog`).
        lines.push(stat("show_windows_ms", &show_windows_ms));
        lines.push(stat("take_foreground_ms", &take_fg_ms));
        lines.push(stat("shown_ms", &shown_ms));
        lines.push(stat("cold_warm_ms", &cold_warm_ms));
        let count = |p: ActivationPath| paths.iter().filter(|&&q| q == p).count();
        lines.push(format!(
            "activation in_show={} on_helper={} in_take_foreground={} grant_refused={refused}",
            count(ActivationPath::InShow),
            count(ActivationPath::OnHelper),
            count(ActivationPath::InTakeForeground),
        ));
    }

    // The idle hour needs no pattern; a still picture that long would mark an OLED.
    drop(pattern);
    let target = match &snip {
        Some(s) => Some(s.pid()),
        None => sys::find_process("SnippingTool.exe"),
    };
    match target {
        Some(pid) => lines.extend(idle(pid, args.idle_minutes)),
        None => lines.push("idle: the tool's process is not running".to_owned()),
    }

    if let Some(s) = snip {
        ctx.stop_snip(s);
    }
    let mut text = lines.join("\n");
    text.push('\n');
    Ok((text, missed == 0))
}

/// The line Core logs once the overlay is up, with `shown_ms` and where its Duplication
/// sessions came from (`warm_sessions`, `cold_sessions`, `cold_warm_ms`).
const CAPTURE_SHOWN: &[&str] = &["capture: overlay ", "shown_ms="];

/// The line Core logs for each monitor's freeze (`warm`, `first_frame_ms`).
const FREEZE_TIMING: &[&str] = &["overlay freeze timing"];

/// The word after ` key=` in a log line (`warm=true`), if any.
fn log_word<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let at = line.find(&format!(" {key}="))? + key.len() + 2;
    let rest = &line[at..];
    Some(&rest[..rest.find([' ', ',']).unwrap_or(rest.len())])
}

/// For a step line without `activated_in_show` (Facet before 2026-12-11): a
/// `take_foreground_ms` under this means the overlay was in front already, activated inside
/// the show (as `cargo xtask uselog` splits older real opens).
const ACTIVATED_IN_SHOW_MS: f64 = 0.5;

/// Where an open's foreground switch happened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActivationPath {
    /// Windows activated the overlay inside the show's `SetWindowPos`.
    InShow,
    /// The switch went to the helper thread after the first frame.
    OnHelper,
    /// `take_foreground` on the UI thread did it.
    InTakeForeground,
}

impl ActivationPath {
    fn name(self) -> &'static str {
        match self {
            ActivationPath::InShow => "in_show",
            ActivationPath::OnHelper => "on_helper",
            ActivationPath::InTakeForeground => "in_take_foreground",
        }
    }
}

/// The path of the open in the step line `line` ("overlay: shown, step by step"): from its
/// `activated_in_show` and `foreground_on_helper` fields, or for an older line without them
/// from `take_foreground_ms` (a hand-off to the helper is short too, so newer lines are not
/// read that way).
fn activation_path(line: &str) -> Option<ActivationPath> {
    match (
        log_word(line, "activated_in_show"),
        log_word(line, "foreground_on_helper"),
    ) {
        (Some("true"), _) => Some(ActivationPath::InShow),
        (Some(_), Some("true")) => Some(ActivationPath::OnHelper),
        (Some(_), _) => Some(ActivationPath::InTakeForeground),
        (None, _) => log_number(line, "take_foreground_ms").map(|t| {
            if t < ACTIVATED_IN_SHOW_MS {
                ActivationPath::InShow
            } else {
                ActivationPath::InTakeForeground
            }
        }),
    }
}

/// `bench --grant-foreground`: asks the pattern's focus window, in front, to let `pid` take
/// the foreground. False when the window is missing or the call failed.
fn grant_foreground(ctx: &Ctx, pid: u32) -> bool {
    sys::windows_of(ctx.pattern_pid.get(), PATTERN_FOCUS_CLASS)
        .into_iter()
        .find(|&h| sys::is_visible(h))
        .is_some_and(|h| sys::ask_grant_foreground(h, pid))
}

/// The line Core logs once a capture's toast and card have shown, with `read_ms` and
/// `copy_ms`.
const AFTER_CONFIRM: &[&str] = &["capture: after confirm"];

/// The number after `key=` in a log line (tracing writes `key=1.25`), if any.
fn log_number(line: &str, key: &str) -> Option<f64> {
    let at = line.find(&format!(" {key}="))? + key.len() + 2;
    let rest = &line[at..];
    let end = rest.find([' ', ',']).unwrap_or(rest.len());
    rest[..end].parse().ok()
}

/// `bench --region full`: `args.runs` plain PrtScn presses over the pattern, each taking
/// the whole screen at once and saving it. The result text and whether every press made
/// a picture on the clipboard.
fn full_screen_runs(args: &Args, ctx: &Ctx, pid: u32) -> Result<(String, bool), String> {
    let header = sys::header();
    let (mut clip_ms, mut saved_ms, mut read_ms, mut copy_ms) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let mut missed = 0u32;
    let p = ctx.primary().bounds;
    for run in 1..=args.runs {
        sys::wait_for(Duration::from_secs(15), || {
            ["snip-overlay", "snip.toast", "snip.preview"]
                .iter()
                .all(|class| !sys::any_visible(pid, class))
        });
        std::thread::sleep(Duration::from_millis(300));
        std::thread::sleep(Duration::from_secs(u64::from(args.gap_seconds)));
        clean_screenshots(&ctx.shots);
        sys::empty_clipboard();
        let seq0 = sys::clipboard_sequence();
        let delivered = ctx.log.mark();
        sys::move_to(p.left + 100, p.top + 100);
        std::thread::sleep(Duration::from_millis(50));
        ctx.ready_to_trigger()?;
        let t0 = ctx.clock.now();
        if !sys::press_print_screen() {
            return Err("the key press was refused".to_owned());
        }
        let (mut clip, mut saved) = (None, None);
        let end = Instant::now() + Duration::from_secs(5);
        let mut looked = Instant::now();
        while Instant::now() < end && (clip.is_none() || saved.is_none()) {
            if clip.is_none() && sys::clipboard_sequence() != seq0 && sys::clipboard_has_bitmap() {
                clip = Some(ctx.clock.now());
            }
            // The folder at most once a millisecond: the file appears under its name only
            // once written (a temporary file renamed).
            if saved.is_none() && looked.elapsed() >= Duration::from_millis(1) {
                looked = Instant::now();
                let done = list_files(&ctx.shots).iter().any(|f| {
                    f.file_name()
                        .is_some_and(|n| is_screenshot_name(&n.to_string_lossy(), "png"))
                });
                if done {
                    saved = Some(ctx.clock.now());
                }
            }
            std::thread::yield_now();
        }
        let c = clip.map(|t| ctx.clock.ms(t0, t));
        let s = saved.map(|t| ctx.clock.ms(t0, t));
        let line = ctx
            .log
            .wait_for_more(AFTER_CONFIRM, &delivered, Duration::from_secs(3))
            .ok();
        let r = line.as_deref().and_then(|l| log_number(l, "read_ms"));
        let k = line.as_deref().and_then(|l| log_number(l, "copy_ms"));
        let show = |v: Option<f64>| v.map_or("none".to_owned(), |v| format!("{v:.2}"));
        println!(
            "run={run} clipboard_ms={} saved_ms={} read_ms={} copy_ms={}",
            show(c),
            show(s),
            show(r),
            show(k)
        );
        match c {
            Some(c) => clip_ms.push(c),
            None => missed += 1,
        }
        saved_ms.extend(s);
        read_ms.extend(r);
        copy_ms.extend(k);
    }
    clean_screenshots(&ctx.shots);
    let stat = |name: &str, v: &[f64]| match median_p95(v) {
        Some((m, p95)) => format!("{name} median={m:.2} p95={p95:.2} n={}", v.len()),
        None => format!("{name} no values"),
    };
    let vb = ctx.virtual_bounds();
    let mut lines = vec![
        header,
        format!(
            "tool=snip runs={} monitors={} gap_s={} region=full width={} height={}",
            args.runs,
            ctx.layout.monitors().len(),
            args.gap_seconds,
            vb.width(),
            vb.height()
        ),
        format!(
            "{} missed={missed}",
            stat("confirm_to_clipboard_ms", &clip_ms)
        ),
        stat("confirm_to_saved_ms", &saved_ms),
        stat("read_ms", &read_ms),
        stat("copy_ms", &copy_ms),
    ];
    match sys::peak_private(pid) {
        Some((now, peak)) => {
            let mb = |b: u64| b as f64 / (1024.0 * 1024.0);
            lines.push(format!(
                "private_mb now={:.1} peak={:.1}",
                mb(now),
                mb(peak)
            ));
        }
        None => lines.push("private_mb the process cannot be read".to_owned()),
    }
    let mut text = lines.join("\n");
    text.push('\n');
    Ok((text, missed == 0))
}

/// Private bytes and CPU time of `pid` once a minute for `minutes`.
fn idle(pid: u32, minutes: u32) -> Vec<String> {
    let mut lines = Vec::new();
    let Some((_, cpu_start)) = sys::process_figures(pid) else {
        return vec!["idle: the process cannot be read".to_owned()];
    };
    let mut last_cpu = cpu_start;
    let mut private = Vec::new();
    for minute in 1..=minutes {
        std::thread::sleep(Duration::from_secs(60));
        let Some((bytes, cpu)) = sys::process_figures(pid) else {
            lines.push(format!("idle minute={minute} the process is gone"));
            break;
        };
        let mb = bytes as f64 / (1024.0 * 1024.0);
        private.push(mb);
        lines.push(format!(
            "idle minute={minute} private_mb={mb:.1} cpu_ms={:.1}",
            cpu.saturating_sub(last_cpu) as f64 / 10_000.0
        ));
        last_cpu = cpu;
    }
    if let (Some(first), Some(last)) = (private.first(), private.last()) {
        lines.push(format!(
            "idle_private_mb first={first:.1} last={last:.1} idle_cpu_ms_total={:.1} minutes={minutes}",
            last_cpu.saturating_sub(cpu_start) as f64 / 10_000.0
        ));
    }
    lines
}

fn list_files(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir)
        .map(|d| d.filter_map(Result::ok).map(|e| e.path()).collect())
        .unwrap_or_default()
}

/// Deletes the captures snip saved during a run (all of them are of the pattern).
fn clean_screenshots(dir: &Path) {
    for f in list_files(dir) {
        let _ = std::fs::remove_file(f);
    }
}

/// Deletes the screenshot files that appeared in `folder` since `before`: Snipping Tool's
/// saved captures of the pattern. Returns how many were deleted, and how many other new
/// files were left alone.
fn delete_new_screenshots(folder: &Path, before: &[PathBuf]) -> (usize, usize) {
    let (mut deleted, mut left) = (0, 0);
    for f in list_files(folder)
        .into_iter()
        .filter(|f| !before.contains(f))
    {
        let named = f
            .file_name()
            .is_some_and(|n| is_screenshot_name(&n.to_string_lossy(), "png"));
        if named && std::fs::remove_file(&f).is_ok() {
            deleted += 1;
        } else {
            left += 1;
        }
    }
    (deleted, left)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pointer_part_is_read_from_the_clean_picture_line() {
        let line = "INFO overlay clean picture monitor=0 method=GraphicsCapture clean_ms=13.5 \
                    replaced=true fit=Some(Pointer([Rect { left: 36, top: 36, right: 165, bottom: 165 }, \
                    Rect { left: 0, top: 0, right: 0, bottom: 0 }])) pointer_in_picture=false";
        assert_eq!(
            pointer_part(line),
            Some(Rect {
                left: 36,
                top: 36,
                right: 165,
                bottom: 165
            })
        );
        let whole = "INFO overlay clean picture replaced=true fit=Some(Whole(\"HDR monitor\")) \
                     pointer_in_picture=false";
        assert_eq!(pointer_part(whole), None);
        assert_eq!(fit_of(whole), "fit=Some(Whole(\"HDR monitor\"))");
    }

    /// The smooth run's editor: a 2401 x 1401 capture at 150 % opens in a window of the
    /// picture at 100 % (2545 x 1617 client pixels on a 4K work area), where it shows
    /// whole, 144 pixels under the client's top. The old strokes began 60 pixels under the
    /// 72-pixel command row: above the picture, where the pen draws nothing.
    #[test]
    fn the_editor_shows_its_picture_under_the_row_and_the_margin() {
        let client = Rect {
            left: 648,
            top: 260,
            right: 648 + 2545,
            bottom: 260 + 1617,
        };
        let pic = editor_picture(client, 150, (2401, 1401));
        assert_eq!(
            (pic.left, pic.top, pic.right, pic.bottom),
            (720, 404, 720 + 2401, 404 + 1401)
        );
        assert!(client.top + 72 + 60 < pic.top);
        // A small picture is never enlarged, only centred.
        let small = editor_picture(client, 150, (400, 300));
        assert_eq!(
            (small.right - small.left, small.bottom - small.top),
            (400, 300)
        );
    }

    fn parse(extra: &[&str]) -> Result<Args, String> {
        let base = ["bench", "--pattern", "p.exe", "--dir", "d"];
        parse_args_from(base.iter().chain(extra).map(|s| (*s).to_owned()))
    }

    #[test]
    fn bench_pattern_must_cover_the_current_desktop_before_the_shortcut() {
        let desktop = |left, right| Rect {
            left,
            top: 0,
            right,
            bottom: 1080,
        };
        let initial = desktop(0, 1920);
        let window = Some([0, 0, 1920, 1080]);
        assert!(pattern_matches(initial, window, Some(initial)));
        for live in [Some(desktop(0, 3840)), Some(desktop(-1920, 1920)), None] {
            assert!(!pattern_matches(initial, window, live), "{live:?}");
        }
        let partial = Some([0, 0, 960, 1080]);
        assert!(!pattern_matches(initial, partial, Some(initial)));
    }

    #[test]
    fn bench_actions_require_a_focused_facet_key_and_skip_idle_by_default() {
        use bench_action::Action;
        let plain = parse(&[]).unwrap();
        assert_eq!((plain.scenario, plain.idle_minutes), (None, 60));
        for (name, action) in [("pin", Action::Pin), ("picker", Action::Picker)] {
            let args = parse(&["--scenario", name]).unwrap();
            assert_eq!((args.scenario, args.idle_minutes), (Some(action), 0));
            assert_eq!(
                parse(&["--idle-minutes", "3", "--scenario", name])
                    .unwrap()
                    .idle_minutes,
                3
            );
            for invalid in [
                &["--unfocused"][..],
                &["--tool", "snipping-tool"],
                &["--region", "full"],
                &["--runs", "0"],
                &["--trigger", "uri"],
                &["--scenario", "pin"],
            ] {
                assert!(
                    parse(&[&["--scenario", name], invalid].concat()).is_err(),
                    "{invalid:?}"
                );
            }
        }
        assert!(parse(&["--scenario", "copy"]).is_err());
    }

    #[test]
    fn bench_region_full_or_selection_and_log_numbers() {
        assert!(!parse(&[]).unwrap().full_screen);
        assert!(parse(&["--region", "full"]).unwrap().full_screen);
        assert!(!parse(&["--region", "selection"]).unwrap().full_screen);
        assert!(parse(&["--region", "half"]).is_err());
        let line = "2026-12-10T10:00:00.000Z  INFO snip_core::app: read_ms=7.25 copy_ms=3.5 \
                    toast_at_ms=12.0 over_fade=false capture: after confirm";
        assert_eq!(log_number(line, "read_ms"), Some(7.25));
        assert_eq!(log_number(line, "copy_ms"), Some(3.5));
        assert_eq!(log_number(line, "card_ms"), None);
    }

    #[test]
    fn bench_takes_a_gap_in_whole_seconds_and_has_none_by_default() {
        assert_eq!(parse(&[]).unwrap().gap_seconds, 0);
        assert_eq!(parse(&["--gap-seconds", "15"]).unwrap().gap_seconds, 15);
        assert!(parse(&["--gap-seconds", "-1"]).is_err());
        assert!(parse(&["--gap-seconds", "1.5"]).is_err());
        assert!(parse(&["--gap-seconds"]).is_err());
    }

    #[test]
    fn bench_keeps_the_5_ms_prefix_unless_told_and_takes_the_real_use_options() {
        let plain = parse(&[]).unwrap();
        assert_eq!((plain.prefix_lead_ms, plain.grant_foreground), (5, false));
        let real = parse(&[
            "--prefix-lead-ms",
            "160",
            "--pause-s",
            "600",
            "--grant-foreground",
        ])
        .unwrap();
        assert_eq!(real.prefix_lead_ms, 160);
        assert_eq!(real.gap_seconds, 600);
        assert!(real.grant_foreground);
        assert!(parse(&["--prefix-lead-ms", "2001"]).is_err());
        assert!(parse(&["--prefix-lead-ms", "-5"]).is_err());
    }

    #[test]
    fn the_activation_path_comes_from_the_fields_and_from_the_time_only_in_old_lines() {
        let path = |fields: &str| {
            activation_path(&format!(
                "INFO capture{{id=1}}: overlay: shown, step by step take_foreground_ms=0.05 {fields}"
            ))
        };
        let new = |show: bool, helper: bool| {
            path(&format!(
                "activated_in_show={show} foreground_on_helper={helper} activation=Focused"
            ))
        };
        // A quick hand-off to the helper is not an activation in the show.
        assert_eq!(new(false, true), Some(ActivationPath::OnHelper));
        assert_eq!(new(true, false), Some(ActivationPath::InShow));
        assert_eq!(new(false, false), Some(ActivationPath::InTakeForeground));
        assert_eq!(path("activation=Focused"), Some(ActivationPath::InShow));
        assert_eq!(
            activation_path("x take_foreground_ms=5.9 activation=Focused"),
            Some(ActivationPath::InTakeForeground)
        );
    }

    #[test]
    fn bench_keeps_only_the_logs_of_its_run() {
        // Under the workspace's `target`, not the system's temporary folder.
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!(
            r"..\..\target\snip-e2e-keep-{}",
            std::process::id()
        ));
        for sub in [r"data\logs", r"data\notifications", "Screenshots"] {
            std::fs::create_dir_all(dir.join(sub)).unwrap();
        }
        std::fs::write(dir.join(r"data\logs\facet.log"), "x").unwrap();
        std::fs::write(dir.join(r"data\settings.toml"), "x").unwrap();
        keep_only_logs(&dir);
        let mut left: Vec<_> = walk(&dir);
        left.sort();
        assert_eq!(left, [dir.join(r"data\logs\facet.log")]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn walk(dir: &Path) -> Vec<PathBuf> {
        list_entries(dir)
            .into_iter()
            .flat_map(|p| if p.is_dir() { walk(&p) } else { vec![p] })
            .collect()
    }

    #[test]
    fn bench_triggers_with_keys_unless_told_uri() {
        assert_eq!(parse(&[]).unwrap().trigger, Trigger::Keys);
        assert_eq!(
            parse(&["--trigger", "keys"]).unwrap().trigger,
            Trigger::Keys
        );
        assert_eq!(parse(&["--trigger", "uri"]).unwrap().trigger, Trigger::Uri);
        assert!(parse(&["--trigger", "prtscn"]).is_err());
        assert!(parse(&["--trigger"]).is_err());
    }

    #[test]
    fn keep_scratch_ignores_unset_empty_and_zero() {
        use std::ffi::OsStr;
        assert!(!keep_scratch_value(None));
        assert!(!keep_scratch_value(Some(OsStr::new(""))));
        assert!(!keep_scratch_value(Some(OsStr::new("0"))));
        assert!(keep_scratch_value(Some(OsStr::new("1"))));
    }

    /// Core's bar has the Snip and Record switch, which moves More tools;
    /// the harness's model lacked it and clicked beside it.
    /// The kill case: after the helper was ended during a full-screen recording,
    /// Win+Shift+S opened the overlay in Full screen mode with Quick markup off, which copies
    /// at once and never logs a first frame; the check waited for that line in vain.
    #[test]
    fn the_overlay_after_a_crash_is_checked_in_a_mode_that_shows_it() {
        let (mode, quick_markup) = record::after_crash_overlay();
        assert!(
            !opens_at_once(mode, quick_markup),
            "checked with {mode}, quick markup {quick_markup}: it copies at once"
        );
        // What the kill case recorded with, and what made the check wait in vain.
        assert!(opens_at_once(record::Zone::FullScreen.mode(), false));
    }

    #[test]
    fn rec_test_parses_zone_settle_ms_with_zero_default() {
        let base = [
            "rec-test",
            "--snip",
            "f.exe",
            "--pattern",
            "p.exe",
            "--dir",
            "d",
        ];
        let def = parse_args_from(base.iter().map(|s| (*s).to_owned())).unwrap();
        assert_eq!(def.zone_settle_ms, 0);

        let custom = parse_args_from(
            base.iter()
                .chain(&["--seconds", "60", "--zone-settle-ms", "500"])
                .map(|s| (*s).to_owned()),
        )
        .unwrap();
        assert_eq!(custom.seconds, 60);
        assert_eq!(custom.zone_settle_ms, 500);

        assert!(
            parse_args_from(
                base.iter()
                    .chain(&["--zone-settle-ms", "5001"])
                    .map(|s| (*s).to_owned()),
            )
            .is_err()
        );
    }

    #[test]
    fn memory_parses_rounds_and_rest_seconds_with_defaults() {
        let base = [
            "memory",
            "--snip",
            "f.exe",
            "--pattern",
            "p.exe",
            "--dir",
            "d",
        ];
        let def = parse_args_from(base.iter().map(|s| (*s).to_owned())).unwrap();
        assert_eq!(def.command, "memory");
        assert_eq!(def.memory_rounds, memory::DEFAULT_ROUNDS);
        assert_eq!(def.rest_seconds, memory::DEFAULT_REST_SECONDS);

        let custom = parse_args_from(
            base.iter()
                .chain(&["--rounds", "3", "--rest-seconds", "20", "--out", "m.txt"])
                .map(|s| (*s).to_owned()),
        )
        .unwrap();
        assert_eq!(custom.memory_rounds, 3);
        assert_eq!(custom.rest_seconds, 20);
        assert_eq!(custom.out, Some(PathBuf::from("m.txt")));

        for bad in [&["--rounds", "0"][..], &["--rest-seconds", "0"]] {
            assert!(
                parse_args_from(base.iter().chain(bad).map(|s| (*s).to_owned())).is_err(),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn e2e_accepts_window_and_file_only_groups() {
        let base = ["e2e", "--snip", "f.exe", "--pattern", "p.exe", "--dir", "d"];
        for group in [
            "zones", "pointer", "window", "file", "editor", "pin", "reading",
        ] {
            let parsed = parse_args_from(
                base.iter()
                    .chain(&["--only", group])
                    .map(|s| (*s).to_owned()),
            )
            .unwrap();
            assert_eq!(parsed.only, [group]);
        }
        let multi = parse_args_from(
            base.iter()
                .chain(&["--only", "editor,pin,reading"])
                .map(|s| (*s).to_owned()),
        )
        .unwrap();
        assert_eq!(multi.only, ["editor", "pin", "reading"]);
        for bad in ["unknown", "", "editor,unknown"] {
            assert!(
                parse_args_from(base.iter().chain(&["--only", bad]).map(|s| (*s).to_owned()))
                    .is_err(),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn the_bar_model_has_core_s_snip_and_record_switch() {
        let m = snip_geometry::Monitor {
            id: snip_geometry::MonitorId(1),
            bounds: Rect {
                left: 0,
                top: 0,
                right: 3840,
                bottom: 2160,
            },
            scale_percent: 150,
            hdr: false,
        };
        let bar = capture_bar_model(&m);
        let has = |id| bar.controls.iter().any(|c| c.id == id);
        assert!(
            has(snip_render::ControlId::Photo) && has(snip_render::ControlId::Video),
            "the harness's bar has no Snip and Record switch"
        );
    }
}
