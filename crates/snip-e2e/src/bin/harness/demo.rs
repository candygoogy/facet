//! `harness demo`: the README's takes (`cargo xtask demo`), filmed over the demo backdrop
//! (`pattern.exe --demo`), which covers every monitor from before the first key to after
//! the last frame. Facet runs from the scratch folder with `SNIP_DEMO_SHOW_CHROME=1`, so its
//! recording bar, border, card and toast are in the frames.
//! The takes in order are hero, record, clip, editor, settings, extractor, picker, pin
//! and zones. The last uses the backdrop's `--windows` child windows.
//!
//! Each take is driven by scripted input at a hand's pace (`snip_e2e::demo::human_path`),
//! filmed by Desktop Duplication into an MP4 of its crop, and turned into a GIF; the stills
//! are crops of the latest frame. Before every step the backdrop is looked at: a take whose
//! backdrop stopped covering the screen is thrown away and the run ends. Any real key,
//! button or wheel, or a real mouse moving (input not sent by the harness), ends the run the
//! same way; so does Ctrl+C in the console.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use snip_e2e::demo::backdrop::DemoLayout;
use snip_e2e::demo::capture::Filmer;
use snip_e2e::demo::gif::{GIF_CAP_BYTES, make_gif};
use snip_e2e::demo::{self, PathPoint, Take, crop_of, curve, human_path, stroke_path, union};
use snip_e2e::sys;
use snip_geometry::{Monitor, Rect, dip_to_px};
use snip_render::ControlId;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetMessageW, HC_ACTION, KBDLLHOOKSTRUCT, LLKHF_INJECTED,
    LLMHF_INJECTED, MSG, MSLLHOOKSTRUCT, PostThreadMessageW, SW_MINIMIZE, SetWindowsHookExW,
    ShowWindow, UnhookWindowsHookEx, WH_KEYBOARD_LL, WH_MOUSE_LL, WM_MOUSEMOVE, WM_QUIT,
};

use super::{Args, Ctx, OVERLAY, OVERLAY_SHOWN, Proc, overlay_toolbar, record, wait};

/// The clip window's class (`facet-video.exe`).
const CLIP_CLASS: &str = "FacetClipWindow";
/// A pin's picture window, which takes the drag and the wheel.
const PIN: &str = "snip.pin";
/// The windows helper's program and its GPUI windows' class.
const UI_EXE: &str = "facet-ui.exe";
const UI_CLASS: &str = "Zed::Window";
/// The recording helper's program.
const VIDEO_EXE: &str = "facet-video.exe";

// ---------- Real input ends the run ----------

/// Set once real input came: the run stops at its next step.
static STOPPED: AtomicBool = AtomicBool::new(false);
/// Real mouse moves in the current burst, and when it began (ms since the watch started).
static REAL_MOVES: AtomicU32 = AtomicU32::new(0);
static BURST_MS: AtomicU64 = AtomicU64::new(0);
/// The watch's start, for [`BURST_MS`].
static WATCH_START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();

/// Real mouse moves that end the run: this many within [`BURST`]. The harness's own
/// `SetCursorPos` (a couple per trigger) stays under it; a hand on the mouse does not.
const REAL_MOVES_TO_STOP: u32 = 5;
const BURST: u64 = 300;

fn stop_reason() -> Result<(), String> {
    if STOPPED.load(Ordering::SeqCst) {
        Err("stopped: real keyboard or mouse input".to_owned())
    } else {
        Ok(())
    }
}

unsafe extern "system" fn keyboard_hook(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        // SAFETY: for HC_ACTION, `lp` points to the event's KBDLLHOOKSTRUCT.
        let k = unsafe { &*(lp.0 as *const KBDLLHOOKSTRUCT) };
        if k.flags.0 & LLKHF_INJECTED.0 == 0 {
            STOPPED.store(true, Ordering::SeqCst);
        }
    }
    // SAFETY: passes the event on, as every hook must.
    unsafe { CallNextHookEx(None, code, wp, lp) }
}

unsafe extern "system" fn mouse_hook(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        // SAFETY: for HC_ACTION, `lp` points to the event's MSLLHOOKSTRUCT.
        let m = unsafe { &*(lp.0 as *const MSLLHOOKSTRUCT) };
        if m.flags & LLMHF_INJECTED == 0 {
            if wp.0 as u32 == WM_MOUSEMOVE {
                let now = WATCH_START
                    .get()
                    .map_or(0, |s| s.elapsed().as_millis() as u64);
                if now.saturating_sub(BURST_MS.load(Ordering::SeqCst)) > BURST {
                    BURST_MS.store(now, Ordering::SeqCst);
                    REAL_MOVES.store(0, Ordering::SeqCst);
                }
                if REAL_MOVES.fetch_add(1, Ordering::SeqCst) + 1 >= REAL_MOVES_TO_STOP {
                    STOPPED.store(true, Ordering::SeqCst);
                }
            } else {
                STOPPED.store(true, Ordering::SeqCst);
            }
        }
    }
    // SAFETY: passes the event on, as every hook must.
    unsafe { CallNextHookEx(None, code, wp, lp) }
}

/// Watches the keyboard and mouse for real input (low-level hooks on a thread of their
/// own, which only look and pass every event on). Dropped, it unhooks.
struct InputWatch {
    thread: u32,
    join: Option<std::thread::JoinHandle<()>>,
}

impl InputWatch {
    fn start() -> Result<InputWatch, String> {
        let _ = WATCH_START.set(Instant::now());
        let (tx, rx) = std::sync::mpsc::channel();
        let join = std::thread::spawn(move || {
            // SAFETY: the hooks' procedures are above; they are removed before the thread
            // ends; the loop pumps this thread's messages, as low-level hooks need.
            unsafe {
                let k = SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_hook), None, 0);
                let m = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_hook), None, 0);
                let ok = k.is_ok() && m.is_ok();
                let _ =
                    tx.send(ok.then_some(windows::Win32::System::Threading::GetCurrentThreadId()));
                if ok {
                    let mut msg = MSG::default();
                    while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                        DispatchMessageW(&msg);
                    }
                }
                if let Ok(k) = k {
                    let _ = UnhookWindowsHookEx(k);
                }
                if let Ok(m) = m {
                    let _ = UnhookWindowsHookEx(m);
                }
            }
        });
        match rx.recv() {
            Ok(Some(thread)) => Ok(InputWatch {
                thread,
                join: Some(join),
            }),
            _ => Err("the input watch could not hook the keyboard and mouse".to_owned()),
        }
    }
}

impl Drop for InputWatch {
    fn drop(&mut self) {
        // SAFETY: a plain post to the watch's thread.
        let _ = unsafe { PostThreadMessageW(self.thread, WM_QUIT, WPARAM(0), LPARAM(0)) };
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

// ---------- The run ----------

/// Everything a take uses.
struct Demo<'a> {
    ctx: &'a Ctx,
    /// `--wide`: every take in [`Demo::wide_crop`].
    wide: bool,
    pid: u32,
    m: Monitor,
    l: DemoLayout,
    filmer: Filmer,
    out: PathBuf,
    /// The backdrop, given to a recording's guard while it records.
    pattern: Option<Proc>,
    made: Vec<String>,
}

/// Where a run's folder goes without `--out`: `SNIP_DEMO_DIR` when it is set, otherwise
/// the workspace's `target\demo`.
fn demo_root() -> PathBuf {
    match std::env::var_os("SNIP_DEMO_DIR") {
        Some(dir) if !dir.is_empty() => dir.into(),
        _ => Path::new(env!("CARGO_MANIFEST_DIR")).join(r"..\..\target\demo"),
    }
}

/// `harness demo`.
pub(super) fn demo(args: &Args) -> Result<bool, String> {
    let only = args.only.join(",");
    let takes = demo::takes_from((!only.is_empty()).then_some(only.as_str()))?;
    let out = match &args.out {
        Some(out) => out.clone(),
        None => {
            let (y, mo, day, _, _) = sys::local_minute();
            demo_root().join(demo::out_folder_name(&format!("{y:04}-{mo:02}-{day:02}")))
        }
    };
    if let Some((image, pid)) = sys::find_core() {
        return Err(format!(
            "{image} runs (process {pid}); quit Facet before the demo (it uses the same keys)"
        ));
    }
    let ctx = Ctx::new(args)?;
    let snip = ctx.start_snip(args)?;
    let result = run(&ctx, snip, &takes, &out, args.wide);
    super::remove_scratch(&args.dir);
    match result {
        Ok(made) => {
            println!("demo: {} files in {}", made.len(), out.display());
            for f in &made {
                println!("  {f}");
            }
            Ok(true)
        }
        Err(e) => {
            eprintln!("demo: {e}");
            println!("demo: what was made is in {}", out.display());
            Ok(false)
        }
    }
}

fn run(
    ctx: &Ctx,
    snip: Proc,
    takes: &[Take],
    out: &Path,
    wide: bool,
) -> Result<Vec<String>, String> {
    std::fs::create_dir_all(out).map_err(|e| format!("create {}: {e}", out.display()))?;
    let _watch = InputWatch::start()?;
    let pattern = ctx.start_pattern(if takes.contains(&Take::Zones) {
        &["--demo", "--windows"]
    } else {
        &["--demo"]
    })?;
    let shots = ctx.shots.clone();
    let recordings = record::recordings(ctx);
    std::fs::create_dir_all(&recordings).map_err(|e| format!("{e}"))?;
    let m = ctx.primary().clone();
    let mut d = Demo {
        ctx,
        wide,
        pid: snip.pid(),
        l: DemoLayout::new(m.bounds, m.scale_percent),
        m,
        filmer: Filmer::start()?,
        out: out.to_path_buf(),
        pattern: Some(pattern),
        made: Vec::new(),
    };
    let mut failed = Vec::new();
    for &take in takes {
        if let Err(e) = stop_reason() {
            failed.push(e);
            break;
        }
        println!("demo: {}", take.name());
        let settings = demo::settings_toml(&shots, &recordings, take);
        let changed = *ctx.settings.borrow() != settings;
        if changed && let Err(e) = ctx.apply_settings(settings) {
            failed.push(format!("{}: {e}", take.name()));
            break;
        }
        let r = match take {
            Take::Hero => hero(&mut d),
            Take::Record => record_take(&mut d, true),
            Take::Clip => clip(&mut d),
            Take::Editor => editor(&mut d),
            Take::Settings => settings_take(&mut d),
            Take::Extractor => extractor(&mut d),
            Take::Picker => picker(&mut d),
            Take::Pin => pin(&mut d),
            Take::Zones => zones(&mut d),
        };
        tidy(&d);
        if let Err(e) = r {
            eprintln!("demo: {} failed: {e}", take.name());
            failed.push(format!("{}: {e}", take.name()));
            if STOPPED.load(Ordering::SeqCst) || d.pattern.is_none() || !ctx.pattern_covers() {
                break;
            }
        }
    }
    let made = std::mem::take(&mut d.made);
    // Filming stops first, then Facet quits while the backdrop still covers the screen
    // (an editor may ask to save on its way out); the backdrop goes last.
    let pattern = d.pattern.take();
    drop(d);
    ctx.stop_snip(snip);
    drop(pattern);
    if failed.is_empty() {
        Ok(made)
    } else {
        for f in &made {
            println!("  made {f}");
        }
        Err(failed.join("; "))
    }
}

/// After a take: an overlay or pin left open is closed, the clip window and Home closed, an
/// editor minimised (it would ask to save), so the next take starts on the bare backdrop.
fn tidy(d: &Demo) {
    if sys::any_visible(d.pid, OVERLAY) {
        sys::press_key(0x1B);
        let _ = wait::window(d.pid, OVERLAY, false, wait::LIMIT);
    }
    for h in sys::windows_of(d.pid, PIN) {
        if sys::is_visible(h) {
            sys::close_window(h);
        }
    }
    for h in clip_windows(d.pid) {
        sys::close_window(h);
    }
    if let Some(ui) = ui_process() {
        for h in sys::windows_of(ui, UI_CLASS) {
            sys::close_window(h);
        }
    }
    for h in sys::windows_of(d.pid, "snip editor") {
        if sys::is_visible(h) {
            // SAFETY: a plain call on a window of the test copy of Facet.
            let _ = unsafe { ShowWindow(HWND(h as *mut _), SW_MINIMIZE) };
        }
    }
    sys::wait_for(Duration::from_secs(3), || {
        clip_windows(d.pid).is_empty()
            && !sys::any_visible(d.pid, "snip.preview")
            && !sys::any_visible(d.pid, PIN)
    });
}

// ---------- Input at a hand's pace ----------

impl Demo<'_> {
    fn px(&self, dip: f32) -> i32 {
        dip_to_px(dip, self.m.scale_percent)
    }

    /// Fails when the run must stop: real input came, or the backdrop no longer covers
    /// every monitor.
    fn check(&self) -> Result<(), String> {
        stop_reason()?;
        if !self.ctx.pattern_covers() {
            return Err("the backdrop stopped covering the screen".to_owned());
        }
        Ok(())
    }

    /// Lets `ms` go by, checking every 100 ms.
    fn pause(&self, ms: u64) -> Result<(), String> {
        let end = Instant::now() + Duration::from_millis(ms);
        loop {
            self.check()?;
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(());
            }
            std::thread::sleep(left.min(Duration::from_millis(100)));
        }
    }

    /// Plays `path`'s moves at their times.
    fn play(&self, path: &[PathPoint]) -> Result<(), String> {
        let start = Instant::now();
        let mut checked = Instant::now();
        for p in path {
            let due = start + Duration::from_secs_f64(p.ms / 1000.0);
            std::thread::sleep(due.saturating_duration_since(Instant::now()));
            sys::mouse_move_to(p.x, p.y);
            if checked.elapsed() > Duration::from_millis(100) {
                self.check()?;
                checked = Instant::now();
            }
        }
        self.check()
    }

    /// Moves the pointer to `to` as a hand does.
    fn glide(&self, to: (i32, i32)) -> Result<(), String> {
        let from = sys::cursor_pos().unwrap_or(to);
        let bend = if (to.0 + to.1) % 2 == 0 { 1.0 } else { -1.0 };
        self.play(&human_path(from, to, None, bend))
    }

    /// Glides to `at` and clicks there.
    fn click(&self, at: (i32, i32)) -> Result<(), String> {
        self.glide(at)?;
        self.click_here()
    }

    /// Clicks without moving off the pixel or the zone the wheel picked.
    fn click_here(&self) -> Result<(), String> {
        self.pause(90)?;
        sys::left_button(true);
        std::thread::sleep(Duration::from_millis(70));
        sys::left_button(false);
        self.pause(120)
    }

    /// Clicks the pixel or lit zone under the pointer and holds on the copy toast.
    fn click_to_copy(&self) -> Result<(), String> {
        let before = sys::clipboard_sequence();
        self.click_here()?;
        wait::clipboard_change(before, wait::LIMIT)?;
        wait::window(self.pid, "snip.toast", true, wait::LIMIT)?;
        wait::window(self.pid, OVERLAY, false, wait::LIMIT)?;
        self.pause(1400)
    }

    /// Turns a notched wheel at a hand's pace, checking the backdrop between notches.
    fn scroll(&self, wheel: fn(i32) -> bool, notches: i32) -> Result<(), String> {
        for _ in 0..notches.unsigned_abs() {
            self.check()?;
            if !wheel(notches.signum()) {
                return Err("the wheel input was refused".to_owned());
            }
            self.pause(100)?;
        }
        Ok(())
    }

    /// Glides to the first of `points`, presses, draws through them at `speed` pixels a
    /// second, releases; returns once the window under the press has handled the release.
    fn draw(&self, points: &[(i32, i32)], speed: f64) -> Result<(), String> {
        let Some(&first) = points.first() else {
            return Ok(());
        };
        self.glide(first)?;
        self.pause(120)?;
        let target = sys::window_at(first.0, first.1);
        sys::left_button(true);
        if let Err(e) = wait::press_taken(target) {
            sys::left_button(false);
            return Err(e);
        }
        let played = self.play(&stroke_path(points, speed));
        sys::left_button(false);
        played?;
        wait::release_taken(target)?;
        self.pause(150)
    }

    /// A hotkey, once the foreground and pointer are as a trigger needs
    /// ([`Ctx::ready_to_trigger`]); returns once the overlay has painted.
    fn trigger(&self, press: impl FnOnce() -> bool) -> Result<(), String> {
        self.check()?;
        self.ctx.ready_to_trigger()?;
        let before = self.ctx.log.mark();
        if !press() {
            return Err("the key press was refused".to_owned());
        }
        wait::overlay(self.pid, Duration::from_secs(3))?;
        self.ctx
            .log
            .wait_for_more(OVERLAY_SHOWN, &before, wait::LIMIT)
            .map(drop)
            .map_err(|e| format!("the overlay did not paint: {e}"))
    }

    /// Films `crop` (screen pixels) while `steps` run, as take `name`: its MP4 and GIF go in
    /// the output folder. A take that fails is thrown away.
    fn film(
        &mut self,
        name: &str,
        crop: Rect,
        steps: impl FnOnce(&mut Self) -> Result<(), String>,
    ) -> Result<(), String> {
        self.check()?;
        let crop = if self.wide { self.wide_crop() } else { crop };
        let crop = crop_of(crop, 0, self.m.bounds).ok_or("the take's crop is off the screen")?;
        let local = crop.translate(-self.m.bounds.left, -self.m.bounds.top);
        let mp4 = self.out.join(format!("{name}.mp4"));
        self.filmer.begin(local, &mp4)?;
        let r = steps(self);
        if let Err(e) = r {
            self.filmer.discard(&mp4);
            return Err(e);
        }
        let report = self.filmer.end()?;
        self.made.push(file_name(&mp4));
        let gif = self.out.join(format!("{name}.gif"));
        let made = make_gif(&mp4, &gif, GIF_CAP_BYTES)?;
        println!(
            "  {name}: {:.1} s, {} frames; GIF {} px at {} fps, {:.1} MB{}",
            report.seconds,
            report.frames,
            made.options.width.min((crop.right - crop.left) as u32),
            made.options.quality.fps(),
            made.bytes as f64 / 1_048_576.0,
            if made.over_cap { " (over 6 MB)" } else { "" }
        );
        self.made.push(file_name(&gif));
        Ok(())
    }

    /// A still of `area` (screen pixels) from the latest frame, as `name`.png.
    fn still(&mut self, name: &str, area: Rect) -> Result<(), String> {
        self.check()?;
        let area = crop_of(area, 0, self.m.bounds).ok_or("the still is off the screen")?;
        let png = self.out.join(format!("{name}.png"));
        // A frame newer than the last change: the filmer keeps the latest one.
        std::thread::sleep(Duration::from_millis(60));
        self.filmer.still(
            area.translate(-self.m.bounds.left, -self.m.bounds.top),
            &png,
        )?;
        self.made.push(file_name(&png));
        Ok(())
    }

    /// The website's crop: all the demo's windows in one 16:9 frame, the same for every take.
    fn wide_crop(&self) -> Rect {
        let left = self.l.notes.left - self.px(48.0);
        let right = self.l.photo.right + self.px(75.0);
        Rect {
            left,
            top: self.m.bounds.top,
            right,
            bottom: self.m.bounds.top + (right - left) * 9 / 16,
        }
    }

    /// The crop round the notes window, reaching up to the top of the monitor, where the
    /// toasts show.
    fn notes_crop(&self) -> Rect {
        let n = self.l.notes;
        let centre = (self.m.bounds.left + self.m.bounds.right) / 2;
        Rect {
            left: n.left - self.px(48.0),
            top: self.m.bounds.top,
            right: n.right.max(centre + self.px(200.0)) + self.px(48.0),
            bottom: n.bottom + self.px(120.0),
        }
    }
}

fn file_name(p: &Path) -> String {
    p.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn centre(r: Rect) -> (i32, i32) {
    ((r.left + r.right) / 2, (r.top + r.bottom) / 2)
}

/// A window's visible frame (without the invisible resize borders), screen pixels.
fn frame_of(h: isize) -> Option<Rect> {
    let mut r = RECT::default();
    // SAFETY: `r` is a live RECT, passed with its size, as the attribute expects.
    unsafe {
        DwmGetWindowAttribute(
            HWND(h as *mut _),
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&raw mut r).cast(),
            size_of::<RECT>() as u32,
        )
    }
    .ok()?;
    Some(Rect {
        left: r.left,
        top: r.top,
        right: r.right,
        bottom: r.bottom,
    })
}

/// The visible clip windows of the test copy of Facet `core`'s recording helper.
fn clip_windows(core: u32) -> Vec<isize> {
    sys::find_child_process(core, VIDEO_EXE)
        .map(|v| {
            sys::windows_of(v, CLIP_CLASS)
                .into_iter()
                .filter(|&h| sys::is_visible(h))
                .collect()
        })
        .unwrap_or_default()
}

/// The windows helper the settings take started (`facet.exe home`), if any.
fn ui_process() -> Option<u32> {
    Some(UI_PID.load(Ordering::SeqCst)).filter(|&p| p != 0)
}

/// The windows helper the settings take started.
static UI_PID: AtomicU32 = AtomicU32::new(0);

// ---------- The takes ----------

/// Win+Shift+S, a rectangle over the notes window, the Pen, an arrow from the headline to
/// June's bar, Enter: the copy toast.
fn hero(d: &mut Demo) -> Result<(), String> {
    let crop = d.notes_crop();
    let n = d.l.notes;
    d.film("hero", crop, |d| {
        d.glide((n.left + d.px(140.0), n.top + d.px(60.0)))?;
        d.pause(500)?;
        d.trigger(|| sys::press_win_shift_s(&d.ctx.clock).is_some())?;
        d.pause(450)?;
        let sel = Rect {
            left: n.left - d.px(14.0),
            top: n.top - d.px(14.0),
            right: n.right + d.px(14.0),
            bottom: n.bottom + d.px(14.0),
        };
        d.draw(
            &curve(
                (sel.left, sel.top),
                (sel.left + (sel.right - sel.left) / 2, sel.top + d.px(20.0)),
                (sel.right, sel.bottom),
                24,
            ),
            1800.0 * f64::from(d.m.scale_percent) / 100.0,
        )?;
        d.pause(500)?;
        let pen = overlay_toolbar(&d.m, sel, snip_render::TextTools::Off)
            .controls
            .iter()
            .find(|c| c.id == ControlId::Pen)
            .map(|c| centre(c.rect))
            .ok_or("no Pen on the toolbar")?;
        d.click(pen)?;
        d.pause(350)?;
        for stroke in arrow(d) {
            d.draw(&stroke, 900.0 * f64::from(d.m.scale_percent) / 100.0)?;
        }
        d.pause(600)?;
        sys::press_enter();
        wait::window(d.pid, OVERLAY, false, Duration::from_secs(3))?;
        d.pause(1800)
    })
}

/// The hero's arrow, as three pen strokes: a curved shaft from beside the headline to just
/// short of June's bar, then the two sides of its head.
fn arrow(d: &Demo) -> Vec<Vec<(i32, i32)>> {
    let (c, h) = (d.l.chart, d.l.headline);
    let inner = c.right - c.left - d.px(48.0);
    let june = c.left + d.px(24.0) + inner * 11 / 12;
    let tip = (june - d.px(34.0), c.top + d.px(36.0));
    let tail = (h.left + d.px(330.0), h.top + d.px(22.0));
    let bend = (june - d.px(150.0), h.top + d.px(4.0));
    let shaft = curve(tail, bend, tip, 20);
    // The head's sides, 30 degrees off the shaft's last direction, 18 DIPs long.
    let back = shaft[shaft.len() - 4];
    let (dx, dy) = (f64::from(tip.0 - back.0), f64::from(tip.1 - back.1));
    let len = dx.hypot(dy).max(1.0);
    let (ux, uy) = (dx / len, dy / len);
    let side = |a: f64| {
        let (s, c) = a.sin_cos();
        let (rx, ry) = (ux * c - uy * s, ux * s + uy * c);
        let l = f64::from(d.px(18.0));
        (
            (f64::from(tip.0) - rx * l).round() as i32,
            (f64::from(tip.1) - ry * l).round() as i32,
        )
    };
    let a = 30f64.to_radians();
    vec![shaft, vec![side(a), tip], vec![side(-a), tip]]
}

/// Win+Shift+R, a zone over the photo and the card, the Start bar a beat, the microphone
/// switch turned on and off again (nothing is recorded from it), Start, about 3 s of the
/// card's moving line, Stop on the record bar, then the clip window. With `film` false the
/// same, unfilmed (the clip take's clip, when it runs alone).
fn record_take(d: &mut Demo, film: bool) -> Result<(), String> {
    let zone = union(&[d.l.photo, d.l.widget]).ok_or("no zone")?;
    let zone = Rect {
        left: zone.left - d.px(16.0),
        top: zone.top - d.px(16.0),
        right: zone.right + d.px(16.0),
        bottom: zone.bottom + d.px(16.0),
    };
    let monitors: Vec<Rect> = d.ctx.layout.monitors().iter().map(|m| m.bounds).collect();
    let start = snip_render::start_bar(
        zone,
        d.m.bounds,
        d.m.scale_percent,
        &snip_render::StartBarState {
            size: snip_render::start_size(zone, &monitors),
            system_sound: false,
            mic: snip_render::RecMic::Off,
        },
    );
    let stop_bar = snip_render::record_bar(
        zone,
        d.m.bounds,
        d.m.scale_percent,
        &snip_render::RecordBarState {
            paused: false,
            elapsed_ms: 3000,
            system_sound: false,
            mic: snip_render::RecMic::Off,
        },
    );
    let find = |bar: &snip_render::Bar, id| {
        bar.controls
            .iter()
            .find(|c| c.id == id)
            .map(|c| centre(c.rect))
            .ok_or_else(|| format!("no {id:?} on the bar"))
    };
    let (mic, go, stop) = (
        find(&start, ControlId::RecMicrophone)?,
        find(&start, ControlId::RecStart)?,
        find(&stop_bar, ControlId::RecStop)?,
    );
    let crop = union(&[zone, start.rect, stop_bar.rect]).ok_or("no crop")?;
    let crop = Rect {
        left: crop.left - d.px(120.0),
        top: crop.top - d.px(80.0),
        right: crop.right + d.px(80.0),
        bottom: crop.bottom + d.px(80.0),
    };
    let saved_before = d.ctx.log.mark();
    let pattern = d.pattern.take().ok_or("the backdrop is gone")?;
    // From the key on, a recording may run: the guard throws it away on any way out.
    let recording = record::guard(d.ctx, d.pid, pattern);
    let steps = |d: &mut Demo| -> Result<(), String> {
        d.glide((zone.left - d.px(60.0), zone.top + d.px(40.0)))?;
        d.pause(400)?;
        d.trigger(sys::press_win_shift_r)?;
        d.pause(400)?;
        d.draw(
            &[(zone.left, zone.top), (zone.right - 1, zone.bottom - 1)],
            1600.0 * f64::from(d.m.scale_percent) / 100.0,
        )?;
        d.pause(800)?;
        d.click(mic)?;
        d.pause(700)?;
        d.click(mic)?;
        d.pause(500)?;
        d.click(go)?;
        // Recording: the pointer drifts over the card while its line moves.
        let w = d.l.widget;
        d.glide((
            w.left + (w.right - w.left) * 2 / 3,
            w.top + (w.bottom - w.top) / 2,
        ))?;
        d.pause(1200)?;
        d.glide((
            w.left + (w.right - w.left) / 3,
            w.top + (w.bottom - w.top) * 2 / 3,
        ))?;
        d.pause(800)?;
        d.click(stop)?;
        super::wait::until(super::record::SAVE_LIMIT, "the clip saved", || {
            STOPPED.load(Ordering::SeqCst)
                || d.ctx
                    .log
                    .newer_than(record::CLIP_SAVED, &saved_before)
                    .is_some()
        })?;
        d.check()?;
        let mut clip = None;
        super::wait::until(Duration::from_secs(10), "the clip window", || {
            clip = clip_windows(d.pid).into_iter().next();
            clip.is_some()
        })?;
        if let Some(h) = clip {
            sys::make_topmost(h);
        }
        d.pause(1400)
    };
    let r = if film {
        d.film("record", crop, steps)
    } else {
        steps(d)
    };
    // Saved: the backdrop comes back and the helper stays, its clip window open. Anything
    // else: the guard throws the recording away and ends the helper before the backdrop
    // goes, and the run ends.
    match r {
        Ok(()) => {
            d.pattern = Some(recording.saved());
            Ok(())
        }
        Err(e) => {
            drop(recording);
            Err(format!("{e}; the run ends"))
        }
    }
}

/// The clip window: Trim, the handles dragged in from both ends, Create GIF with the kept
/// part. A still of the window comes first.
fn clip(d: &mut Demo) -> Result<(), String> {
    if clip_windows(d.pid).is_empty() {
        println!("  (no clip window: an unfilmed recording first)");
        record_take(d, false)?;
    }
    let h = *clip_windows(d.pid)
        .first()
        .ok_or("no clip window to film")?;
    sys::make_topmost(h);
    let frame = frame_of(h).ok_or("the clip window has no frame")?;
    let [cl, ct, cr, cb] = sys::client_rect(h).ok_or("the clip window has no client area")?;
    let scale = sys::dpi_of(h) * 100 / 96;
    let size = snip_geometry::Size {
        w: (cr - cl) as u32,
        h: (cb - ct) as u32,
    };
    let at = |r: Rect| (cl + (r.left + r.right) / 2, ct + (r.top + r.bottom) / 2);
    let layout = snip_video::clip_window::clip_layout(size, scale);
    let bar = |trimming| {
        snip_render::clip_bar(
            layout.bar,
            scale,
            &snip_render::ClipBarState {
                playing: false,
                muted: false,
                volume: 1.0,
                position_ms: 0,
                duration_ms: 3000,
                trimming,
                busy: None,
                kept_ms: 3000,
                kept_frames: 180,
                temporary: false,
            },
        )
    };
    let button = |trimming, id| {
        bar(trimming)
            .controls
            .iter()
            .find(|c| c.id == id)
            .map(|c| at(c.rect))
    };
    let trim = button(false, ControlId::ClipTrim).ok_or("no Trim on the clip bar")?;
    let gif = button(true, ControlId::ClipGif).or_else(|| button(false, ControlId::ClipGif));
    let strip = snip_video::clip_window::clip_layout_for(size, scale, 1.0).timeline;
    let handle = dip_to_px(7.0, scale);
    let mid_y = ct + (strip.top + strip.bottom) / 2;
    let (left, right) = (cl + strip.left - handle, cl + strip.right + handle);
    let span = right - left;
    d.pause(600)?;
    d.still("clip-window", frame)?;
    let crop = Rect {
        left: frame.left - d.px(40.0),
        top: frame.top - d.px(40.0),
        right: frame.right + d.px(40.0),
        bottom: frame.bottom + d.px(40.0),
    };
    d.film("clip", crop, |d| {
        d.pause(500)?;
        d.click(trim)?;
        d.pause(700)?;
        d.draw(&[(left, mid_y), (left + span / 4, mid_y)], 500.0)?;
        d.pause(300)?;
        d.draw(&[(right, mid_y), (right - span / 5, mid_y)], 500.0)?;
        d.pause(500)?;
        match gif {
            Some(at) => d.click(at)?,
            None => {
                sys::press_ctrl(u16::from(b'G'));
            }
        }
        d.pause(2200)
    })
}

/// A capture of the notes window opened in the editor (through the corner card); there two
/// arrows and a highlight (the still), then a crop.
fn editor(d: &mut Demo) -> Result<(), String> {
    let n = d.l.notes;
    let cards = d.ctx.log.mark();
    d.glide((n.left + d.px(100.0), n.top + d.px(100.0)))?;
    d.trigger(|| sys::press_win_shift_s(&d.ctx.clock).is_some())?;
    d.draw(
        &[(n.left, n.top), (n.right, n.bottom)],
        2400.0 * f64::from(d.m.scale_percent) / 100.0,
    )?;
    d.pause(300)?;
    sys::press_enter();
    wait::window(d.pid, OVERLAY, false, Duration::from_secs(3))?;
    let card = super::hover_card(d.pid)?;
    super::click_card(d.ctx, card, true, cards)?;
    let (h, _) = super::wait_for_editor(d.pid, "Untitled - Facet", Instant::now())?;
    super::reach_editor(d.ctx, h)?;
    d.pause(900)?;
    let (client, scale, row) = super::editor_row(d.ctx, h)?;
    let frame = frame_of(h).ok_or("the editor has no frame")?;
    // The picture at fit zoom, centred in the canvas under the command row.
    let canvas = Rect {
        top: client.top + dip_to_px(snip_render::COMMAND_ROW_DIP, scale),
        ..client
    };
    let (pw, ph) = (f64::from(n.right - n.left), f64::from(n.bottom - n.top));
    let margin = f64::from(dip_to_px(24.0, scale));
    let k = ((f64::from(canvas.right - canvas.left) - 2.0 * margin) / pw)
        .min((f64::from(canvas.bottom - canvas.top) - 2.0 * margin) / ph)
        .min(1.0);
    let (cx, cy) = centre(canvas);
    // A point of the notes window (screen pixels on the backdrop) where the editor shows it.
    let on = |p: (i32, i32)| {
        (
            cx + (f64::from(p.0 - (n.left + n.right) / 2) * k).round() as i32,
            cy + (f64::from(p.1 - (n.top + n.bottom) / 2) * k).round() as i32,
        )
    };
    let button = |id| {
        row.controls
            .iter()
            .find(|c| c.id == id)
            .map(|c| centre(c.rect))
            .ok_or_else(|| format!("no {id:?} on the editor's row"))
    };
    let shapes = button(ControlId::Shapes)?;
    let highlighter = button(ControlId::Highlighter)?;
    let crop_tool = button(ControlId::Crop)?;
    let shapes_rect = row
        .controls
        .iter()
        .find(|c| c.id == ControlId::Shapes)
        .map(|c| c.rect)
        .ok_or("no Shapes")?;
    let local = Rect {
        left: 0,
        top: 0,
        right: client.right - client.left,
        bottom: client.bottom - client.top,
    };
    let flyout = snip_render::flyout(
        snip_render::FlyoutKind::Shapes(snip_draw::ShapeKind::Rectangle),
        shapes_rect.translate(-client.left, -client.top),
        local,
        scale,
        &snip_draw::default_style(),
    );
    let arrow_kind = flyout
        .controls
        .iter()
        .find(|c| c.id == ControlId::ShapeArrow)
        .map(|c| centre(c.rect.translate(client.left, client.top)))
        .ok_or("no Arrow in the Shapes flyout")?;
    let (c, p) = (d.l.chart, d.l.paragraph);
    let crop = Rect {
        left: frame.left - d.px(24.0),
        top: frame.top - d.px(24.0),
        right: frame.right + d.px(24.0),
        bottom: frame.bottom + d.px(24.0),
    };
    let speed = 1400.0 * f64::from(scale) / 100.0;
    d.film("editor", crop, |d| {
        d.pause(400)?;
        // Shapes chosen, then its flyout (a second click), then Arrow.
        d.click(shapes)?;
        d.pause(250)?;
        d.click(shapes)?;
        d.pause(400)?;
        d.click(arrow_kind)?;
        d.pause(300)?;
        let june = c.right - d.px(60.0);
        d.draw(
            &[
                on((c.left + (c.right - c.left) / 2, c.bottom + d.px(40.0))),
                on((june - d.px(20.0), c.top + d.px(40.0))),
            ],
            speed,
        )?;
        d.pause(300)?;
        d.draw(
            &[
                on((p.left + d.px(470.0), p.top + d.px(60.0))),
                on((p.left + d.px(300.0), p.top + d.px(10.0))),
            ],
            speed,
        )?;
        d.pause(300)?;
        d.click(highlighter)?;
        d.pause(250)?;
        d.draw(
            &[
                on((p.left, p.top + d.px(12.0))),
                on((p.left + d.px(380.0), p.top + d.px(12.0))),
            ],
            speed,
        )?;
        d.pause(500)?;
        d.still("editor", frame)?;
        // The crop: the bottom-right corner in, to the paragraph's end, then Enter.
        d.click(crop_tool)?;
        d.pause(500)?;
        let corner = on((n.right, n.bottom));
        let to = on((n.right - d.px(120.0), p.bottom + d.px(24.0)));
        d.draw(&[corner, to], speed / 2.0)?;
        d.pause(500)?;
        sys::press_enter();
        d.pause(1400)
    })
}

/// Home (`facet.exe home`), its "…" menu, Settings (the drill-in) and Back. Stills of Home
/// and of Settings' first page.
fn settings_take(d: &mut Demo) -> Result<(), String> {
    // `facet.exe home` starts the windows helper as its own child, then ends.
    let mut launcher = d
        .ctx
        .snip_command()?
        .arg("home")
        .env("SNIP_UI_LINGER_MS", "0")
        .spawn()
        .map_err(|e| format!("facet.exe home: {e}"))?;
    let launcher_pid = launcher.id();
    let _ = launcher.wait();
    let mut ui = 0;
    super::wait::until(Duration::from_secs(10), "facet-ui.exe", || {
        ui = sys::find_child_process(launcher_pid, UI_EXE)
            .or_else(|| sys::find_child_process(d.pid, UI_EXE))
            .unwrap_or(0);
        ui != 0
    })?;
    UI_PID.store(ui, Ordering::SeqCst);
    let mut home = None;
    super::wait::until(Duration::from_secs(10), "the Home window", || {
        home = sys::windows_of(ui, UI_CLASS)
            .into_iter()
            .find(|&h| sys::is_visible(h));
        home.is_some()
    })?;
    let h = home.ok_or("no Home window")?;
    sys::make_topmost(h);
    d.pause(1200)?;
    let frame = frame_of(h).ok_or("Home has no frame")?;
    d.still("home", frame)?;
    let [cl, ct, cr, _] = sys::client_rect(h).ok_or("Home has no client area")?;
    let scale = sys::dpi_of(h) * 100 / 96;
    let px = |v: f32| dip_to_px(v, scale);
    // "…": the command bar's last button (16-DIP inset, 4 DIPs down, 32 DIPs square); its
    // menu opens under it, right-aligned: Shortcuts, a separator, Settings.
    let more = (cr - px(16.0 + 16.0), ct + px(4.0 + 16.0));
    let settings = (
        cr - px(16.0 + 120.0),
        ct + px(36.0 + 4.0 + 4.0 + 36.0 + 2.0 + 9.0 + 18.0),
    );
    let back = (cl + px(10.0 + 20.0), ct + px(6.0 + 20.0));
    let crop = Rect {
        left: frame.left - d.px(32.0),
        top: frame.top - d.px(32.0),
        right: frame.right + d.px(32.0),
        bottom: frame.bottom + d.px(32.0),
    };
    d.film("settings", crop, |d| {
        d.glide((cl + (cr - cl) / 2, ct + px(200.0)))?;
        d.pause(500)?;
        d.click(more)?;
        d.pause(600)?;
        d.click(settings)?;
        d.pause(1500)?;
        if let Some(f) = frame_of(h) {
            d.still("settings", f)?;
        }
        d.pause(300)?;
        d.click(back)?;
        d.pause(1300)
    })
}

/// Win+Shift+T, a drag over the paragraph: the glow (a still mid-way), then the
/// text-copied toast.
fn extractor(d: &mut Demo) -> Result<(), String> {
    let p = d.l.paragraph;
    let crop = d.notes_crop();
    let notes = Rect {
        left: d.l.notes.left - d.px(24.0),
        top: d.l.notes.top - d.px(24.0),
        right: d.l.notes.right + d.px(24.0),
        bottom: d.l.notes.bottom + d.px(24.0),
    };
    d.film("extractor", crop, |d| {
        d.glide((p.left - d.px(30.0), p.top - d.px(40.0)))?;
        d.pause(400)?;
        d.trigger(|| sys::press_win_shift_t(&d.ctx.clock).is_some())?;
        d.pause(400)?;
        let right = p.right.min(p.left + d.px(450.0));
        d.draw(
            &[
                (p.left - d.px(12.0), p.top - d.px(10.0)),
                (right, p.bottom + d.px(6.0)),
            ],
            1200.0 * f64::from(d.m.scale_percent) / 100.0,
        )?;
        d.pause(200)?;
        d.still("extractor-glow", notes)?;
        d.pause(2400)
    })
}

/// Win+Shift+C over the lake, across the hill and sky to the sun. Keep the magnifier
/// beside the pointer and the picker bar and "Colour copied" toast at the top in shot.
fn picker(d: &mut Demo) -> Result<(), String> {
    let [lake, hill, sky, sun] = d.l.picker_path();
    let mid = centre(d.m.bounds).0;
    let crop = Rect {
        left: (d.l.photo.left - d.px(48.0)).min(mid - d.px(220.0)),
        top: d.m.bounds.top,
        right: (d.l.photo.right + d.px(96.0)).max(mid + d.px(220.0)),
        bottom: d.l.photo.bottom + d.px(180.0),
    };
    d.film("picker", crop, |d| {
        d.glide(lake)?;
        d.pause(300)?;
        d.trigger(|| sys::press_win_shift_c(&d.ctx.clock).is_some())?;
        d.pause(450)?;
        for (at, hold) in [(hill, 450), (sky, 250), (sun, 350)] {
            d.glide(at)?;
            d.pause(hold)?;
        }
        d.click_to_copy()
    })
}

/// Pin the lake picture, drag it onto the chart, zoom in and let the bars show through.
fn pin(d: &mut Demo) -> Result<(), String> {
    let p = d.l.picture;
    let mid = centre(d.m.bounds).0;
    let crop = Rect {
        left: d.l.notes.left - d.px(48.0),
        top: d.m.bounds.top,
        right: (d.l.photo.right + d.px(100.0)).max(mid + d.px(220.0)),
        bottom: d.l.notes.bottom.max(p.bottom) + d.px(64.0),
    };
    let scale = f64::from(d.m.scale_percent) / 100.0;
    d.film("pin", crop, |d| {
        d.glide(centre(p))?;
        d.pause(300)?;
        d.trigger(|| sys::press_win_shift_s(&d.ctx.clock).is_some())?;
        d.pause(350)?;
        d.draw(&[(p.left, p.top), (p.right, p.bottom)], 1200.0 * scale)?;
        d.pause(350)?;
        if !sys::press_ctrl(u16::from(b'T')) {
            return Err("Ctrl+T was refused".to_owned());
        }
        wait::window(d.pid, PIN, true, wait::LIMIT)?;
        d.pause(500)?;
        let pin = sys::windows_of(d.pid, PIN)
            .into_iter()
            .find(|&h| sys::is_visible(h))
            .ok_or("the pin disappeared")?;
        let [left, top, right, bottom] = sys::window_rect(pin).ok_or("the pin has no frame")?;
        let from = ((left + right) / 2, (top + bottom) / 2);
        d.draw(&[from, centre(d.l.chart)], 1100.0 * scale)?;
        d.pause(250)?;
        d.scroll(sys::ctrl_wheel, 3)?;
        d.pause(450)?;
        d.scroll(sys::shift_wheel, -5)?;
        d.pause(750)?;
        sys::press_key(0x1B);
        wait::window(d.pid, PIN, false, wait::LIMIT)?;
        d.pause(400)
    })
}

/// Rectangle mode, no button down: let the headline light, glide to the chart, scroll
/// up to the notes and back down to the chart. Quick markup is off, so one click copies.
fn zones(d: &mut Demo) -> Result<(), String> {
    let (n, h) = (d.l.notes, d.l.headline);
    d.film("zones", d.notes_crop(), |d| {
        d.glide((n.left + d.px(80.0), n.top + d.px(60.0)))?;
        d.pause(300)?;
        d.trigger(|| sys::press_win_shift_s(&d.ctx.clock).is_some())?;
        d.pause(350)?;
        d.glide((h.left + d.px(135.0), centre(h).1))?;
        d.pause(450)?;
        d.glide(centre(d.l.chart))?;
        d.pause(500)?;
        d.scroll(sys::wheel, 1)?;
        d.pause(750)?;
        d.scroll(sys::wheel, -1)?;
        d.pause(700)?;
        d.click_to_copy()
    })
}
