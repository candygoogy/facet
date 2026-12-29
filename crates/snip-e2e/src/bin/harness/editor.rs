//! Editor on-screen checks (`--only editor`) for round 0.9.0 fixes:
//! - Copy (`Ctrl+C`), Copy as PNG file (`Ctrl+Shift+C`), and Copy as picture in the right-click
//!   menu (`MenuCopy`) while a tall picture with a drawing is still being saved, checking exact
//!   pixels, whole saved PNG, off-thread row assembly, and window responsiveness (`536e2011`,
//!   `3bf1abc6`).
//! - Copied words (`Scan text` -> `Copy all text`), colour (`Colour picker` -> HEX), and
//!   selected caption (`Ctrl+C`) while the harness holds the clipboard open for a moment, plus
//!   failed caption `Cut` keeping the caption intact (`88664ab8`, `76d933e6`).
//! - Undo, Redo, and closing right after without racing keyboard input (`536e2011`, `eddb024c`).
//! - Reserved Windows device stems (`COM¹.png`, `NUL.png`) refused by `facet open` (`175bcd94`).

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use snip_e2e::sys::Qpc;
use snip_e2e::{is_provisional, median_p95};
use snip_geometry::{Bitmap, Point, Rect, Size, dip_to_px};
use snip_render::{ColorFormat, ControlId, FlyoutKind, TextTools};

use super::file::{check_no_clipboard_files, clipboard_png_file, close_all_snip_windows, squeeze};
use super::{
    CLIPBOARD_LIMIT, Ctx, EDITOR_SAVED, centre_of, check_rect, clean_screenshots, click,
    click_card, click_uncaptured, clipboard_picture, close_editor, decode_png, drag,
    drop_saved_files, editor_picture, has_line, hover_card, line, reach_editor, rect_of,
    right_click, row_button, select_rectangle, sys, text, trigger_and_wait_for_overlay, wait,
    wait_for_editor, wait_idle,
};

/// Tall picture size for active-save copy overlap (`> 16384` px tall, fits at `zoom = 1.0`
/// horizontally on 1920+ wide displays via `Zoom::fit_width`).
const TALL_W: u32 = 1600;
const TALL_H: u32 = 20_000;

/// Logged by the background save worker once encoding and writing finish.
const SAVE_WRITTEN_BG: &[&str] = &["editor: encoded and written in the background"];

/// Logged only when the editor falls back to synchronous full flattening on the UI thread.
const EDITOR_FLATTENED: &[&str] = &["editor: flattened"];

/// Logged by Core on the editor's UI thread when `TextActions::finish` completes a scan.
const SCAN_ATTEMPT: &[&str] = &["scan attempt"];

/// Logged when the editor enters colour picker mode.
const EDITOR_PICKER: &[&str] = &["editor: colour picker"];

/// Logged once the editor's queued colour value copy succeeds.
const EDITOR_COLOUR_COPIED: &[&str] = &["editor: colour value copied"];

/// How long to hold the clipboard open during async copy checks: long enough to prove the
/// editor window thread is not blocked by `OpenClipboard`, well inside `snip-output`'s
/// ~103.75 ms retry budget (`RETRY_GAPS`).
const BUSY_HOLD_MS: u64 = 45;

/// Longer than `snip-output`'s 9 retry gaps (~104 ms, up to ~250 ms at 15.6 ms timer tick)
/// so a caption `Ctrl+X` fails cleanly with `ClipError::Busy` and must leave the text intact.
const FAIL_CUT_HOLD_MS: u64 = 300;

/// Timeout for a single `WM_NULL` responsiveness ping before counting the window as hung.
const PING_TIMEOUT_MS: u32 = 1500;

/// Deterministic, low-compressibility opaque BGRA pixel for the tall picture so PNG saving
/// runs long enough for Copy, Copy as PNG file, and Menu Copy to overlap the active save.
pub(super) fn tall_pixel(x: u32, y: u32) -> [u8; 4] {
    let mut v = (u64::from(x) << 32) ^ u64::from(y).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    v ^= v >> 30;
    v = v.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    v ^= v >> 27;
    v = v.wrapping_mul(0x94D0_49BB_1331_11EB);
    v ^= v >> 31;
    let [b, g, r, ..] = v.to_le_bytes();
    [b, g, r, 255]
}

fn make_tall_bitmap(w: u32, h: u32) -> Bitmap {
    let mut bgra = Vec::with_capacity(w as usize * h as usize * 4);
    for y in 0..h {
        for x in 0..w {
            bgra.extend_from_slice(&tall_pixel(x, y));
        }
    }
    Bitmap {
        size: Size { w, h },
        bgra,
    }
}

/// Computes the top visible strip of a tall picture opened at `Zoom::fit_width` in an editor
/// whose screen client rectangle is `client` at `scale` percent: `(shown_top_rect, zoom)`.
pub(super) fn tall_editor_view(client: Rect, scale: u32, pic: Size) -> (Rect, f32) {
    let row_h = dip_to_px(snip_render::COMMAND_ROW_DIP, scale);
    let canvas = Rect {
        left: client.left,
        top: client.top + row_h,
        right: client.right,
        bottom: client.bottom,
    };
    let margin = dip_to_px(super::EDITOR_MARGIN_DIP, scale);
    let vp_w = (canvas.width() as i32 - 2 * margin).max(1) as f32;
    let vp_h = (canvas.height() as i32 - 2 * margin).max(1) as f32;
    let across = (vp_w / pic.w.max(1) as f32).min(1.0);
    let down = vp_h / pic.h.max(1) as f32;
    let zoom = if down < 0.25 && across >= 2.0 * down {
        across.clamp(0.1, 1.0)
    } else {
        across.min(down).clamp(0.1, 1.0)
    };
    let shown_w = (pic.w as f32 * zoom).floor() as i32;
    let pan_x = if shown_w <= canvas.width() as i32 {
        canvas.left + (canvas.width() as i32 - shown_w) / 2
    } else {
        canvas.left
    };
    let rect = Rect {
        left: pan_x,
        top: canvas.top,
        right: (pan_x + shown_w).min(canvas.right),
        bottom: canvas.bottom,
    };
    (rect, zoom)
}

/// Continuously sends `WM_NULL` to `hwnd` on a background thread and records the longest
/// round-trip gap while another operation runs. Fails if any ping times out (window hung).
pub(super) struct WindowProbe {
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<Result<ProbeStats, String>>>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct ProbeStats {
    pub(super) count: usize,
    pub(super) max_ms: f64,
    pub(super) median_ms: f64,
}

impl WindowProbe {
    pub(super) fn start(hwnd: isize) -> Result<Self, String> {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&stop);
        let handle = std::thread::Builder::new()
            .name("harness-win-probe".into())
            .spawn(move || {
                let clock = Qpc::new();
                let mut gaps = Vec::with_capacity(256);
                while !flag.load(Ordering::Relaxed) {
                    let Some(ms) = sys::ping_window(hwnd, PING_TIMEOUT_MS, &clock) else {
                        if flag.load(Ordering::Relaxed) {
                            break;
                        }
                        return Err(format!(
                            "editor window stopped answering WM_NULL within {PING_TIMEOUT_MS} ms"
                        ));
                    };
                    gaps.push(ms);
                    std::thread::sleep(Duration::from_millis(2));
                }
                summarize_probe(&gaps)
            })
            .map_err(|e| format!("spawn window probe: {e}"))?;
        Ok(Self {
            stop,
            handle: Some(handle),
        })
    }

    pub(super) fn finish(mut self) -> Result<ProbeStats, String> {
        self.stop.store(true, Ordering::Relaxed);
        match self.handle.take() {
            Some(h) => h.join().map_err(|_| "window probe panicked".to_owned())?,
            None => Err("window probe already finished".to_owned()),
        }
    }
}

impl Drop for WindowProbe {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn summarize_probe(gaps: &[f64]) -> Result<ProbeStats, String> {
    if gaps.is_empty() {
        return Err("window probe collected no samples".to_owned());
    }
    let max_ms = gaps.iter().copied().fold(0.0_f64, f64::max);
    let (median_ms, _) = median_p95(gaps).ok_or("no finite probe samples")?;
    Ok(ProbeStats {
        count: gaps.len(),
        max_ms,
        median_ms,
    })
}

/// The editor's command row for a given `TextTools` state (`Off` or `On`), in screen pixels.
pub(super) fn editor_row_with(
    ctx: &Ctx,
    h: isize,
    text_tools: TextTools,
) -> Result<(Rect, u32, snip_render::Bar), String> {
    let client = rect_of(sys::client_rect(h).ok_or("the editor has no client area")?);
    let (cx, cy) = centre_of(client);
    let scale = ctx.layout.nearest(Point { x: cx, y: cy }).scale_percent;
    let bar = snip_render::markup_toolbar(
        snip_render::ToolbarKind::Editor,
        scale,
        snip_draw::Tool::Select,
        &snip_draw::default_style(),
        false,
        false,
        text_tools,
        snip_render::RecordAction::Hidden,
    );
    let row =
        snip_render::command_row(&bar, client.width() as i32).translate(client.left, client.top);
    Ok((client, scale, row))
}

/// Opens `path` in Core via `facet open <path>` and waits for the new editor window to show.
pub(super) fn open_picture_in_editor(ctx: &Ctx, pid: u32, path: &Path) -> Result<isize, String> {
    let before: Vec<isize> = sys::windows_of(pid, "snip editor")
        .into_iter()
        .filter(|&h| sys::is_visible(h))
        .collect();
    let out = ctx
        .snip_command()?
        .args(["open", &path.to_string_lossy()])
        .output()
        .map_err(|e| format!("run facet open {}: {e}", path.display()))?;
    if !out.status.success() {
        return Err(format!(
            "facet open {} exited with {:?}",
            path.display(),
            out.status.code()
        ));
    }
    let mut found = None;
    wait::until(Duration::from_secs(10), "the opened editor window", || {
        found = sys::windows_of(pid, "snip editor")
            .into_iter()
            .find(|&h| sys::is_visible(h) && !before.contains(&h));
        found.is_some()
    })?;
    found.ok_or_else(|| "no editor opened".to_owned())
}

/// Drives Windows' `IFileSaveDialog` (`#32770`) opened by `owner` to save to `dest` (which
/// must not exist yet so overwrite prompts never appear). Always cancels the dialog on error
/// so Core's UI thread cannot stay inside a modal loop.
pub(super) fn confirm_save_as_dialog(pid: u32, owner: isize, dest: &Path) -> Result<(), String> {
    let mut dlg = 0isize;
    wait::until(wait::LIMIT, "the Save as dialog", || {
        let dialogs = sys::windows_of(pid, "#32770");
        dlg = dialogs
            .iter()
            .copied()
            .find(|&h| sys::is_visible(h) && sys::window_owner(h) == owner)
            .or_else(|| dialogs.into_iter().find(|&h| sys::is_visible(h)))
            .unwrap_or(0);
        dlg != 0
    })?;

    let drive = (|| -> Result<(), String> {
        let mut controls = None;
        wait::until(wait::LIMIT, "Save as dialog File name box ready", || {
            if let Some((edit, btn)) = sys::find_save_dialog_controls(dlg)
                && !sys::window_text_long(edit).is_empty()
            {
                controls = Some((edit, btn));
                return true;
            }
            false
        })?;
        let (edit, btn) = controls.ok_or("missing Save as dialog controls")?;
        let dest_str = dest.to_string_lossy().replace('/', "\\");
        if !sys::set_window_text(edit, &dest_str) {
            return Err(format!("could not set Save as path {dest_str:?}"));
        }
        let actual = sys::window_text_long(edit);
        if actual != dest_str {
            return Err(format!("Save as did not accept the path {dest_str:?}"));
        }
        let btn_rect = rect_of(sys::window_rect(btn).ok_or("Save button has no rect")?);
        let (bx, by) = centre_of(btn_rect);
        if sys::window_at(bx, by) != dlg {
            let _ = sys::make_topmost(dlg);
            wait::until(wait::LIMIT, "Save as dialog on top", || {
                sys::window_at(bx, by) == dlg
            })?;
        }
        click_uncaptured(bx, by)?;
        wait::until(wait::LIMIT, "Save as dialog closed", || {
            !sys::is_visible(dlg)
        })
    })();

    if drive.is_err() && sys::is_visible(dlg) {
        sys::cancel_dialog(dlg);
        let _ = sys::wait_for(Duration::from_secs(2), || !sys::is_visible(dlg));
    }
    drive
}

/// Verifies `bmp` contains `tall_pixel` at top, middle and bottom sentinel pixels away from
/// the drawn strokes.
fn check_tall_sentinels(bmp: &Bitmap, expected_size: Size) -> Result<(), String> {
    if bmp.size != expected_size {
        return Err(format!(
            "tall picture size {:?}, expected {:?}",
            bmp.size, expected_size
        ));
    }
    for &(x, y) in &[
        (10u32, 10u32),
        (expected_size.w - 10, 10),
        (expected_size.w / 2, expected_size.h / 2),
        (10, expected_size.h - 10),
        (expected_size.w - 10, expected_size.h - 10),
    ] {
        let want = tall_pixel(x, y);
        let got = bmp.pixel(x, y);
        if got != Some(want) {
            return Err(format!(
                "tall sentinel ({x},{y}) got {got:?}, want {want:?}"
            ));
        }
    }
    Ok(())
}

/// Checks `a` and `b` match bit-for-bit across every pixel, reporting the first mismatch.
pub(super) fn check_bitmaps_equal(label: &str, a: &Bitmap, b: &Bitmap) -> Result<(), String> {
    if a.size != b.size {
        return Err(format!(
            "{label}: size {:?} differs from {:?}",
            a.size, b.size
        ));
    }
    if a.bgra == b.bgra {
        return Ok(());
    }
    for y in 0..a.size.h {
        for x in 0..a.size.w {
            if a.pixel(x, y) != b.pixel(x, y) {
                return Err(format!(
                    "{label}: first pixel mismatch at ({x},{y}): {:?} vs {:?}",
                    a.pixel(x, y),
                    b.pixel(x, y)
                ));
            }
        }
    }
    Err(format!("{label}: raw buffers differ"))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CopyKind {
    CtrlC,
    CtrlShiftC,
    MenuCopy,
}

impl CopyKind {
    fn label(self) -> &'static str {
        match self {
            Self::CtrlC => "Ctrl+C",
            Self::CtrlShiftC => "Ctrl+Shift+C",
            Self::MenuCopy => "Menu Copy",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Case {
    TallCopyDuringSave,
    HeldClipboardTextColourCaption,
    UndoRedoClose,
    ReservedDeviceOpen,
}

pub(super) fn run(ctx: &Ctx, pid: u32, report: &mut impl FnMut(String, Result<(), String>)) {
    let mut pattern = match ctx.start_pattern(&[]) {
        Ok(p) => Some(p),
        Err(why) => {
            drop_saved_files(ctx);
            return report("editor, setup".to_owned(), Err(why));
        }
    };

    for (case, name) in [
        (
            Case::TallCopyDuringSave,
            "tall save: Copy, Copy as PNG file and menu Copy while saving (guards 536e2011, 3bf1abc6)",
        ),
        (
            Case::HeldClipboardTextColourCaption,
            "words, colour and caption copied while clipboard held; failed cut intact (guards 88664ab8, 76d933e6)",
        ),
        (
            Case::UndoRedoClose,
            "undo, redo and closing right after (guards 536e2011, eddb024c)",
        ),
        (
            Case::ReservedDeviceOpen,
            "reserved Windows device stems refused on open (guards 175bcd94)",
        ),
    ] {
        if case == Case::HeldClipboardTextColourCaption {
            pattern = None;
        } else if pattern.is_none() {
            match ctx.start_pattern(&[]) {
                Ok(p) => pattern = Some(p),
                Err(why) => {
                    report(format!("editor, {name}"), Err(why));
                    break;
                }
            }
        }
        let result = match case {
            Case::TallCopyDuringSave => case_tall_copy_during_save(ctx, pid),
            Case::HeldClipboardTextColourCaption => {
                case_held_clipboard_text_colour_caption(ctx, pid)
            }
            Case::UndoRedoClose => case_undo_redo_close(ctx, pid),
            Case::ReservedDeviceOpen => case_reserved_device_open(ctx, pid),
        };
        if result.is_err() {
            close_all_snip_windows(pid);
            drop_saved_files(ctx);
        }
        report(format!("editor, {name}"), result);
        if ctx.halt.is_set() {
            break;
        }
    }
    drop(pattern);
}

fn editor_settings(
    ctx: &Ctx,
    pid: u32,
    preview: bool,
    picker_copy_on_click: bool,
) -> Result<(), String> {
    ctx.apply_settings(format!(
        "{}\
         [shortcuts]\ntake_print_screen = false\nprint_screen_full_screen = false\n\
         take_window_key = false\ntake_record_key = false\n\
         take_text_key = true\ntake_picker_key = true\n\
         [screenshots]\nmode = \"rectangle\"\nquick_markup = false\n\
         pointer = false\nauto_save = false\nauto_copy_edits = false\n\
         picker_copy_on_click = {picker_copy_on_click}\n\
         folder = '{}'\npreview = {preview}\npreview_seconds = 3\n\
         copied_toast = false\nsound = false\nstart_tool = \"select\"\n\
         pins = true\nrectangle_zones = \"off\"\nzones_hint_shown = 3\nmagnifier_hint_shown = 3\n\
         [text]\nenabled = true\nextractor_auto_copy = false\n",
        snip_e2e::TEST_GENERAL_SETTINGS,
        ctx.shots.display()
    ))?;
    wait_idle(pid);
    Ok(())
}

fn focus_editor(ctx: &Ctx, h: isize) -> Result<(Rect, u32, snip_render::Bar), String> {
    reach_editor(ctx, h)?;
    let (client, scale, row) = editor_row_with(ctx, h, TextTools::Off)?;
    click(client.left + 4, client.bottom - 4)?;
    wait::until(wait::LIMIT, "the editor in front", || {
        sys::foreground_window() == h
    })?;
    Ok((client, scale, row))
}

fn case_tall_copy_during_save(ctx: &Ctx, pid: u32) -> Result<(), String> {
    editor_settings(ctx, pid, false, false)?;
    clean_screenshots(&ctx.shots);

    // Build and write a tall incompressible PNG into our scratch folder, then open it in Facet.
    let src_path = ctx.shots.with_file_name("tall-src.png");
    let save_path = ctx.shots.join("tall-saved.png");
    let src_bmp = make_tall_bitmap(TALL_W, TALL_H);
    let png_bytes = snip_output::encode::encode_png_fast(&src_bmp, || false)
        .ok_or("could not encode tall-src.png")?;
    std::fs::write(&src_path, png_bytes)
        .map_err(|e| format!("write {}: {e}", src_path.display()))?;
    drop(src_bmp);

    let h = open_picture_in_editor(ctx, pid, &src_path)?;
    let result = (|| {
        let (client, scale, row) = focus_editor(ctx, h)?;

        // Bind the editor to `save_path` via Save as once so subsequent saves use More -> Save
        // directly without a modal dialog.
        let before_first = ctx.log.mark();
        if !sys::press_ctrl(u16::from(b'S')) {
            return Err("Ctrl+S for initial tall save was refused".to_owned());
        }
        confirm_save_as_dialog(pid, h, &save_path)?;
        ctx.log
            .wait_for_more(EDITOR_SAVED, &before_first, Duration::from_secs(15))?;
        wait::until(wait::LIMIT, "editor title updated to saved file", || {
            sys::title(h) == "tall-saved.png - Facet"
        })?;
        // Restore focus to the editor after the modal Save as dialog closed.
        click(client.left + 4, client.bottom - 4)?;
        wait::until(wait::LIMIT, "editor back in front after Save as", || {
            sys::foreground_window() == h
        })?;

        let (top_view, zoom) = tall_editor_view(
            client,
            scale,
            Size {
                w: TALL_W,
                h: TALL_H,
            },
        );
        let pen_btn = centre_of(row_button(&row, ControlId::Pen)?);
        let more_rect = row_button(&row, ControlId::More)?;
        let more_btn = centre_of(more_rect);
        let local = Rect {
            left: 0,
            top: 0,
            right: client.width() as i32,
            bottom: client.height() as i32,
        };
        let more_menu = snip_render::flyout(
            FlyoutKind::More {
                save: true,
                pin: true,
            },
            more_rect.translate(-client.left, -client.top),
            local,
            scale,
            &snip_draw::default_style(),
        );
        let more_save_btn = centre_of(
            more_menu
                .controls
                .iter()
                .find(|c| c.id == ControlId::MoreSave)
                .ok_or("no Save in More menu")?
                .rect
                .translate(client.left, client.top),
        );
        // Right-click high inside the visible canvas so > 1000 px remain below it and MenuCopy
        // stays row 0 (never flipped upward even if Delete is present).
        let rclick = (
            (top_view.left + top_view.right) / 2,
            top_view.top + 120.min(top_view.height() as i32 / 4),
        );
        let ctx_anchor = Rect {
            left: rclick.0 - client.left,
            top: rclick.1 - client.top,
            right: rclick.0 - client.left + 1,
            bottom: rclick.1 - client.top + 1,
        };
        let ctx_menu = snip_render::flyout(
            FlyoutKind::Context {
                delete: false,
                undo: true,
                redo: false,
            },
            ctx_anchor,
            local,
            scale,
            &snip_draw::default_style(),
        );
        let menu_copy_btn = centre_of(
            ctx_menu
                .controls
                .iter()
                .find(|c| c.id == ControlId::MenuCopy)
                .ok_or("no Copy row in editor context menu")?
                .rect
                .translate(client.left, client.top),
        );

        // Select Pen once, then draw a new horizontal stroke on each trial so every save gets a
        // fresh revision and exercises `SaveInput::Rows` -> `row_copy::Building::prepare`.
        click(pen_btn.0, pen_btn.1)?;

        let mut max_gaps = Vec::with_capacity(3);
        let mut save_times = Vec::with_capacity(3);

        for (i, kind) in [
            (0i32, CopyKind::CtrlC),
            (1, CopyKind::CtrlShiftC),
            (2, CopyKind::MenuCopy),
        ] {
            let y_screen = top_view.top + 180 + i * 110;
            let x0 = top_view.left + (top_view.width() as i32 / 5);
            let x1 = top_view.left + (top_view.width() as i32 * 4 / 5);
            drag(&line((x0, y_screen), (x1, y_screen)))?;

            // Open More before starting the probe so the probe covers Save + Copy cleanly.
            click(more_btn.0, more_btn.1)?;
            sys::empty_clipboard();
            let seq0 = sys::clipboard_sequence();
            let before_save = ctx.log.mark();
            let probe = WindowProbe::start(h)?;

            // Start the background save via More -> Save, then immediately trigger Copy while
            // the tall PNG is still being encoded.
            click(more_save_btn.0, more_save_btn.1)?;
            match kind {
                CopyKind::CtrlC => {
                    if !sys::press_ctrl(u16::from(b'C')) {
                        return Err("Ctrl+C during tall save was refused".to_owned());
                    }
                }
                CopyKind::CtrlShiftC => {
                    if !sys::press_ctrl_shift(u16::from(b'C')) {
                        return Err("Ctrl+Shift+C during tall save was refused".to_owned());
                    }
                }
                CopyKind::MenuCopy => {
                    right_click(rclick.0, rclick.1)?;
                    click(menu_copy_btn.0, menu_copy_btn.1)?;
                }
            }
            let overlapped = ctx.log.newer_than(SAVE_WRITTEN_BG, &before_save).is_none();

            wait::clipboard_change(seq0, Duration::from_secs(15))?;
            let copied = match kind {
                CopyKind::CtrlC | CopyKind::MenuCopy => {
                    check_no_clipboard_files()?;
                    clipboard_picture(Duration::from_secs(15))?
                }
                CopyKind::CtrlShiftC => {
                    let (_, _, bmp) = clipboard_png_file(ctx, Duration::from_secs(15))?;
                    bmp
                }
            };
            let bg_line =
                ctx.log
                    .wait_for_more(SAVE_WRITTEN_BG, &before_save, Duration::from_secs(15))?;
            ctx.log
                .wait_for_more(EDITOR_SAVED, &before_save, Duration::from_secs(15))?;
            let stats = probe.finish()?;
            max_gaps.push(stats.max_ms);
            if let Some(ms) = super::log_number(&bg_line, "ms") {
                save_times.push(ms);
            }

            if !overlapped {
                return Err(format!(
                    "{}: background tall save finished before Copy was issued (no overlap)",
                    kind.label()
                ));
            }
            if ctx.log.newer_than(EDITOR_FLATTENED, &before_save).is_some() {
                return Err(format!(
                    "{}: editor fell back to synchronous UI-thread flattening instead of off-thread rows",
                    kind.label()
                ));
            }

            let saved = decode_png(&save_path)?;
            check_tall_sentinels(
                &saved,
                Size {
                    w: TALL_W,
                    h: TALL_H,
                },
            )?;
            let pic_y = (((y_screen - top_view.top) as f32) / zoom).round() as u32;
            let row_lo = pic_y.saturating_sub(8);
            let row_hi = (pic_y + 9).min(TALL_H);
            let px0 = (((x0 - top_view.left) as f32) / zoom).round() as u32 + 20;
            let px1 = (((x1 - top_view.left) as f32) / zoom).round() as u32 - 20;
            if !has_line(&saved, row_lo..row_hi, px0, px1) {
                return Err(format!(
                    "{}: saved tall PNG is missing stroke {i} near y={pic_y}",
                    kind.label()
                ));
            }
            check_bitmaps_equal(kind.label(), &copied, &saved)?;
        }

        let (med_gap, _) = median_p95(&max_gaps).ok_or("no gap samples")?;
        let worst_gap = max_gaps.iter().copied().fold(0.0_f64, f64::max);
        let save_med = median_p95(&save_times).map_or(0.0, |(m, _)| m);
        let (class, pm, sm) = sys::own_priority();
        let note = if is_provisional(class, pm, sm) {
            " provisional"
        } else {
            ""
        };
        println!(
            "     editor tall save+copy window_max_gap_ms median={med_gap:.2} max={worst_gap:.2} \
             save_ms median={save_med:.1} n={}{note}",
            max_gaps.len()
        );
        Ok(())
    })();

    let closed = close_editor(pid, h);
    let _ = std::fs::remove_file(&src_path);
    clean_screenshots(&ctx.shots);
    result.and(closed)
}

fn case_held_clipboard_text_colour_caption(ctx: &Ctx, pid: u32) -> Result<(), String> {
    let patch = text::patch(ctx)?;
    let _text_pat = ctx.start_pattern(&["--text"])?;
    // `picker_copy_on_click = false` so clicking a pixel fixes the colour in the bar and
    // clicking HexValue performs the queued copy while our process holds the clipboard.
    editor_settings(ctx, pid, true, false)?;

    let p = ctx.primary().bounds;
    // Include a 48 px strip of the unique pattern to the left of the white text patch so we
    // can pick a non-white deterministic pattern pixel in the same editor.
    let strip = 48.min(patch.patch.left - p.left);
    if strip < 24 {
        return Err(format!(
            "not enough pattern room left of text patch {:?}",
            patch.patch
        ));
    }
    let cap = Rect {
        left: patch.patch.left - strip,
        top: patch.patch.top,
        right: patch.patch.right,
        bottom: patch.patch.bottom,
    };

    let cards = ctx.log.mark();
    trigger_and_wait_for_overlay(ctx, pid, true)?;
    drag(&line((cap.left, cap.top), (cap.right - 1, cap.bottom - 1)))?;
    let card = hover_card(pid)?;
    let clicked = click_card(ctx, card, false, cards)?;
    let (h, _) = wait_for_editor(pid, "Untitled - Facet", clicked)?;

    let result = (|| {
        let (client, scale, row_off) = focus_editor(ctx, h)?;
        let mut held_pings = Vec::with_capacity(3);

        // 1. Copied words while clipboard is held (guards 88664ab8).
        let before_scan = ctx.log.mark();
        let scan_btn = centre_of(row_button(&row_off, ControlId::ScanText)?);
        click(scan_btn.0, scan_btn.1)?;
        ctx.log
            .wait_for_more(SCAN_ATTEMPT, &before_scan, Duration::from_secs(8))?;
        let (_, _, row_on) = editor_row_with(ctx, h, TextTools::On)?;
        let copy_all_btn = centre_of(row_button(&row_on, ControlId::CopyAllText)?);

        sys::empty_clipboard();
        let seq0 = sys::clipboard_sequence();
        let hold = sys::ClipboardHold::acquire()?;
        let held_at = Instant::now();
        click(copy_all_btn.0, copy_all_btn.1)?;
        let ping_words = sys::ping_window(h, 500, &ctx.clock)
            .ok_or("editor did not answer WM_NULL while clipboard held during Copy all text")?;
        held_pings.push(ping_words);
        // Release after BUSY_HOLD_MS (well within RETRY_GAPS' 103.75 ms) so the retry lands.
        let left = Duration::from_millis(BUSY_HOLD_MS).saturating_sub(held_at.elapsed());
        if !left.is_zero() {
            std::thread::sleep(left);
        }
        hold.release();

        wait::clipboard_change(seq0, Duration::from_secs(3))?;
        let copied_words = read_clipboard_text_until(Duration::from_secs(2))?;
        let got = squeeze(&copied_words);
        for want_line in snip_e2e::text_patch::LINES {
            if !got.contains(&squeeze(want_line)) {
                return Err(format!("copied words missed the test line {want_line:?}"));
            }
        }

        // 2. Copied colour while clipboard is held (guards 88664ab8).
        let before_pick = ctx.log.mark();
        let pick_btn = centre_of(row_button(&row_on, ControlId::ColorPick)?);
        click(pick_btn.0, pick_btn.1)?;
        ctx.log
            .wait_for_more(EDITOR_PICKER, &before_pick, wait::LIMIT)?;

        let pic = editor_picture(client, scale, (cap.width() as i32, cap.height() as i32));
        let local = Rect {
            left: 0,
            top: 0,
            right: client.width() as i32,
            bottom: client.height() as i32,
        };
        let bar_screen =
            snip_render::editor_picker_bar(local, scale, [0; 4], ColorFormat::Hex, false)
                .rect
                .translate(client.left, client.top);
        // Pick a pixel inside the coloured pattern strip on the left edge of `pic`, safely
        // below the picker bar so it never collides with controls.
        let sample_y = (pic.bottom - 20)
            .max(bar_screen.bottom + 8)
            .min(pic.bottom - 4);
        let sample_screen = (pic.left + 12, sample_y);
        let zoom = pic.width() as f64 / cap.width() as f64;
        let sample_px_x = ((f64::from(sample_screen.0 - pic.left) + 0.5) / zoom).floor() as i32;
        let sample_px_y = ((f64::from(sample_screen.1 - pic.top) + 0.5) / zoom).floor() as i32;
        let want_color = ctx.expected(cap.left + sample_px_x, cap.top + sample_px_y);
        let want_hex = snip_render::format_hex(want_color);
        // The editor samples on button down without taking mouse capture. The bar
        // does capture, and the exact HEX check below confirms the sample took.
        click_uncaptured(sample_screen.0, sample_screen.1)?;

        let picker_bar =
            snip_render::editor_picker_bar(local, scale, want_color, ColorFormat::Hex, false);
        let hex_btn = centre_of(
            picker_bar
                .controls
                .iter()
                .find(|c| c.id == ControlId::HexValue)
                .ok_or("no HexValue button on editor colour picker bar")?
                .rect
                .translate(client.left, client.top),
        );

        sys::empty_clipboard();
        let seq1 = sys::clipboard_sequence();
        let before_colour_copy = ctx.log.mark();
        let hold = sys::ClipboardHold::acquire()?;
        let held_at = Instant::now();
        click(hex_btn.0, hex_btn.1)?;
        let ping_colour = sys::ping_window(h, 500, &ctx.clock)
            .ok_or("editor did not answer WM_NULL while clipboard held during colour copy")?;
        held_pings.push(ping_colour);
        let left = Duration::from_millis(BUSY_HOLD_MS).saturating_sub(held_at.elapsed());
        if !left.is_zero() {
            std::thread::sleep(left);
        }
        hold.release();

        ctx.log
            .wait_for_more(EDITOR_COLOUR_COPIED, &before_colour_copy, wait::LIMIT)?;
        wait::clipboard_change(seq1, Duration::from_secs(3))?;
        let got_hex = read_clipboard_text_until(Duration::from_secs(2))?;
        if got_hex != want_hex {
            return Err("copied colour did not match the sampled pixel".to_owned());
        }
        // Leave Colour picker.
        sys::press_key(0x1B);

        // 3. Selected caption Copy while clipboard held + failed Cut intact (guards 76d933e6).
        let text_btn = centre_of(row_button(&row_off, ControlId::AddText)?);
        click(text_btn.0, text_btn.1)?;
        click(pic.left + 120, pic.top + 80)?;
        if sys::foreground_window() != h || !sys::type_text("FACET") {
            return Err("caption typing lost editor focus or was refused".to_owned());
        }
        if !sys::press_ctrl(u16::from(b'A')) {
            return Err("Ctrl+A in caption was refused".to_owned());
        }

        sys::empty_clipboard();
        let seq2 = sys::clipboard_sequence();
        let hold = sys::ClipboardHold::acquire()?;
        let held_at = Instant::now();
        if !sys::press_ctrl(u16::from(b'C')) {
            return Err("Ctrl+C in caption was refused".to_owned());
        }
        let ping_caption = sys::ping_window(h, 500, &ctx.clock)
            .ok_or("editor did not answer WM_NULL while clipboard held during caption copy")?;
        held_pings.push(ping_caption);
        let left = Duration::from_millis(BUSY_HOLD_MS).saturating_sub(held_at.elapsed());
        if !left.is_zero() {
            std::thread::sleep(left);
        }
        hold.release();

        wait::clipboard_change(seq2, Duration::from_secs(3))?;
        let got_caption = read_clipboard_text_until(Duration::from_secs(2))?;
        if got_caption != "FACET" {
            return Err("caption copy did not match the selected text".to_owned());
        }

        // Failed Cut (clipboard held past RETRY_GAPS' 9 sleeps, even at 15.6 ms timer tick)
        // must keep the text intact. Ping the editor before releasing so WM_KEYDOWN(Ctrl+X)
        // has already finished returning ClipError::Busy while the clipboard is still held.
        let hold = sys::ClipboardHold::acquire()?;
        let held_at = Instant::now();
        if !sys::press_ctrl(u16::from(b'X')) {
            return Err("Ctrl+X in caption was refused".to_owned());
        }
        let left = Duration::from_millis(FAIL_CUT_HOLD_MS).saturating_sub(held_at.elapsed());
        if !left.is_zero() {
            std::thread::sleep(left);
        }
        sys::ping_window(h, 1500, &ctx.clock)
            .ok_or("editor did not answer WM_NULL after failed caption Cut")?;
        hold.release();
        // Verify caption text is still intact by selecting all and copying with a free clipboard.
        sys::empty_clipboard();
        let seq3 = sys::clipboard_sequence();
        if !sys::press_ctrl(u16::from(b'A')) || !sys::press_ctrl(u16::from(b'C')) {
            return Err("post-failed-cut caption copy was refused".to_owned());
        }
        wait::clipboard_change(seq3, Duration::from_secs(3))?;
        let intact = read_clipboard_text_until(Duration::from_secs(2))?;
        if intact != "FACET" {
            return Err("failed caption cut did not preserve the text".to_owned());
        }

        // Discard draft caption (Esc) and verify clean picture before closing.
        sys::press_key(0x1B);
        sys::empty_clipboard();
        let seq4 = sys::clipboard_sequence();
        sys::press_ctrl(u16::from(b'C'));
        wait::clipboard_change(seq4, CLIPBOARD_LIMIT)?;
        let _ = clipboard_picture(CLIPBOARD_LIMIT)?;

        let (med, _) = median_p95(&held_pings).ok_or("no ping samples")?;
        let max = held_pings.iter().copied().fold(0.0_f64, f64::max);
        let (class, pm, sm) = sys::own_priority();
        let note = if is_provisional(class, pm, sm) {
            " provisional"
        } else {
            ""
        };
        println!(
            "     editor held_clipboard window_ping_ms median={med:.2} max={max:.2} n={}{note}",
            held_pings.len()
        );
        Ok(())
    })();

    let closed = close_editor(pid, h);
    result.and(closed)
}

fn case_undo_redo_close(ctx: &Ctx, pid: u32) -> Result<(), String> {
    editor_settings(ctx, pid, true, false)?;
    let cards = ctx.log.mark();
    let bounds = select_rectangle(ctx, pid)?;
    let card = hover_card(pid)?;
    let clicked = click_card(ctx, card, false, cards)?;
    let (h, _) = wait_for_editor(pid, "Untitled - Facet", clicked)?;

    let result = (|| {
        let (client, scale, row) = focus_editor(ctx, h)?;
        let pic = editor_picture(
            client,
            scale,
            (bounds.width() as i32, bounds.height() as i32),
        );
        let pen_btn = centre_of(row_button(&row, ControlId::Pen)?);
        click(pen_btn.0, pen_btn.1)?;

        // Draw two distinct horizontal strokes (at y = 90 and y = 210 in picture coordinates).
        let y1 = pic.top + 90;
        let y2 = pic.top + 210;
        drag(&line((pic.left + 40, y1), (pic.left + 360, y1)))?;
        drag(&line((pic.left + 40, y2), (pic.left + 360, y2)))?;

        // Both strokes present.
        let both = editor_ctrl_c()?;
        if !has_line(&both, 85..96, 60, 340) || !has_line(&both, 205..216, 60, 340) {
            return Err("expected both pen strokes before undo".to_owned());
        }

        // Undo stroke 2: stroke 1 stays, stroke 2's band is exact pattern again.
        if !sys::press_ctrl(u16::from(b'Z')) {
            return Err("Ctrl+Z was refused".to_owned());
        }
        let after_undo = editor_ctrl_c()?;
        if !has_line(&after_undo, 85..96, 60, 340) {
            return Err("stroke 1 vanished after undoing stroke 2".to_owned());
        }
        for y in 205u32..216 {
            for x in 60u32..340 {
                let want = ctx.expected(bounds.left + x as i32, bounds.top + y as i32);
                if after_undo.pixel(x, y) != Some(want) {
                    return Err(format!(
                        "after undo, stroke 2 pixel ({x},{y}) was not restored"
                    ));
                }
            }
        }

        // Redo stroke 2: both strokes are back.
        if !sys::press_ctrl(u16::from(b'Y')) {
            return Err("Ctrl+Y was refused".to_owned());
        }
        let after_redo = editor_ctrl_c()?;
        if !has_line(&after_redo, 85..96, 60, 340) || !has_line(&after_redo, 205..216, 60, 340) {
            return Err("redo did not restore stroke 2".to_owned());
        }

        // Undo both strokes back to clean state, order a copy after both undos so WM_CLOSE
        // cannot overtake keyboard input, verify original pixels, and close right after.
        sys::empty_clipboard();
        let seq = sys::clipboard_sequence();
        for key in b"ZZC" {
            if !sys::press_ctrl(u16::from(*key)) {
                return Err("final undo+copy was refused".to_owned());
            }
        }
        wait::clipboard_change(seq, CLIPBOARD_LIMIT)?;
        let restored = clipboard_picture(CLIPBOARD_LIMIT)?;
        check_rect(ctx, &restored, bounds).map_err(|e| format!("after undoing both strokes: {e}"))
    })();

    let closed = close_editor(pid, h);
    result.and(closed)
}

fn case_reserved_device_open(ctx: &Ctx, pid: u32) -> Result<(), String> {
    let before: Vec<isize> = sys::windows_of(pid, "snip editor")
        .into_iter()
        .filter(|&h| sys::is_visible(h))
        .collect();
    for name in ["COM\u{00B9}.png", "NUL.png", "LPT\u{00B2}.photo.png"] {
        let target = ctx.shots.join(name);
        let out = ctx
            .snip_command()?
            .args(["open", &target.to_string_lossy()])
            .output()
            .map_err(|e| format!("run facet open {name}: {e}"))?;
        if out.status.success() {
            return Err(format!(
                "facet open unexpectedly succeeded for reserved device stem {name:?}"
            ));
        }
    }
    let after: Vec<isize> = sys::windows_of(pid, "snip editor")
        .into_iter()
        .filter(|&h| sys::is_visible(h))
        .collect();
    if after != before {
        return Err("facet open opened an editor for a reserved device stem".to_owned());
    }
    Ok(())
}

fn editor_ctrl_c() -> Result<Bitmap, String> {
    sys::empty_clipboard();
    let seq = sys::clipboard_sequence();
    if !sys::press_ctrl(u16::from(b'C')) {
        return Err("Ctrl+C in editor was refused".to_owned());
    }
    wait::clipboard_change(seq, CLIPBOARD_LIMIT)?;
    clipboard_picture(CLIPBOARD_LIMIT)
}

fn read_clipboard_text_until(limit: Duration) -> Result<String, String> {
    let end = Instant::now() + limit;
    loop {
        if let Some(t) = snip_output::read_text().filter(|s| !s.is_empty()) {
            return Ok(t);
        }
        if Instant::now() >= end {
            return Err("no text arrived on the clipboard".to_owned());
        }
        std::thread::sleep(Duration::from_millis(15));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tall_pixel_is_opaque_and_varies_across_rows_and_columns() {
        let a = tall_pixel(0, 0);
        let b = tall_pixel(1, 0);
        let c = tall_pixel(0, 1);
        let d = tall_pixel(1599, 19_999);
        for p in [a, b, c, d] {
            assert_eq!(p[3], 255);
        }
        assert_ne!(a, b);
        assert_ne!(a, c);
        assert_ne!(a, d);
        assert_eq!(tall_pixel(123, 14_567), tall_pixel(123, 14_567));
    }

    #[test]
    fn tall_editor_view_fits_width_at_one_to_one_on_4k_window() {
        let client = Rect {
            left: 384,
            top: 200,
            right: 384 + 3072,
            bottom: 200 + 1600,
        };
        let (view, zoom) = tall_editor_view(
            client,
            150,
            Size {
                w: TALL_W,
                h: TALL_H,
            },
        );
        assert_eq!(zoom, 1.0);
        assert_eq!(view.width(), TALL_W);
        // Top of picture sits right below the 72 px command row at 150%.
        assert_eq!(view.top, client.top + 72);
        assert_eq!(view.bottom, client.bottom);
    }

    #[test]
    fn summarize_probe_reports_max_and_median() {
        assert!(summarize_probe(&[]).is_err());
        let stats = summarize_probe(&[0.5, 1.0, 2.0, 12.5, 1.5]).unwrap();
        assert_eq!(stats.count, 5);
        assert_eq!(stats.max_ms, 12.5);
        assert_eq!(stats.median_ms, 1.5);
    }

    #[test]
    fn check_bitmaps_equal_pinpoints_first_mismatch() {
        let mut a = make_tall_bitmap(4, 3);
        let b = make_tall_bitmap(4, 3);
        assert!(check_bitmaps_equal("same", &a, &b).is_ok());
        // Pixel (2, 1) in a 4x3 image is at index (row 1 * width 4 + col 2) = 6.
        a.bgra[6 * 4] ^= 1;
        let err = check_bitmaps_equal("diff", &a, &b).unwrap_err();
        assert!(err.contains("(2,1)"), "{err}");
    }
}
