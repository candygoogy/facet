//! Copy as PNG file (`--only file`): `Ctrl+Shift+C`, `Shift+click` on Copy, editor keys and
//! right-click menu row, interaction with `Ctrl+C`/Enter, cropping and later edits, newer
//! copy precedence, non-screenshot modes (text, colour picker, recording) and 20-press
//! latency.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use snip_e2e::{is_provisional, is_screenshot_name, median_p95};
use snip_geometry::{Bitmap, Rect};
use snip_render::{ControlId, FlyoutKind, TextTools};

use super::{
    CLIPBOARD_LIMIT, Ctx, OVERLAY, OVERLAY_SHOWN, canvas_middle, centre_of, check_rect,
    clean_screenshots, click, click_card, click_shift, clipboard_picture, close_editor, decode_png,
    drag, drop_saved_files, editor_picture, editor_row, has_line, hover_card, line,
    no_file_appears, overlay_toolbar, reach_editor, right_click, row_button, select_rectangle, sys,
    text, toolbar_button, toolbar_rect, trigger_and_wait_for_overlay, wait, wait_for_editor,
    wait_idle,
};

/// Logged by Core once a copy lands on the clipboard.
pub(super) const ON_CLIPBOARD: &[&str] = &["capture: on the clipboard"];

/// Core took its clipboard ticket and submitted the GPU work before logging this.
const DELIVERY: &[&str] = &["capture delivery"];

/// Logged once GPU flattening finishes, right before the PNG file encode starts.
const DRAWING_FLATTENED: &[&str] = &["capture: drawing flattened"];

/// Logged by Core when a running copy is rejected because something newer reached the
/// clipboard first.
const NOT_COPIED_NEWER: &[&str] = &["capture: not copied", "stage=\"newer copy\""];

/// Logged by Core once Scan text finishes reading a patch.
const SCAN_DONE: &[&str] = &["overlay: scan done"];

/// Logged by Core once the Text extractor finishes reading a patch.
pub(super) const EXTRACTOR_SCAN_DONE: &[&str] = &["overlay: text extractor's scan done"];

/// `DROPEFFECT_COPY` expected in "Preferred DropEffect" beside `CF_HDROP`.
const DROPEFFECT_COPY: u32 = 1;

/// Number of timed warm `Ctrl+Shift+C` presses.
const TIMING_RUNS: usize = 20;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Case {
    OverlayMarkupAndBlackBox,
    ShiftClickCopy,
    CtrlCAndEnterAfterFile,
    EditorCropMenuAndLaterEdit,
    NewerCopyWins,
    OtherModes,
    Timing,
}

struct FileRig<'a> {
    ctx: &'a Ctx,
    pid: u32,
}

pub(super) fn run(ctx: &Ctx, pid: u32, report: &mut impl FnMut(String, Result<(), String>)) {
    let rig = FileRig { ctx, pid };
    let setup = (|| {
        let pattern = ctx.start_pattern(&[])?;
        rig.warm_up()?;
        Ok::<_, String>(pattern)
    })();
    let mut pattern = match setup {
        Ok(p) => Some(p),
        Err(why) => {
            drop_saved_files(ctx);
            return report("file, setup".to_owned(), Err(why));
        }
    };

    // Keep the first copied PNG file path and bytes so `CtrlCAndEnterAfterFile` can verify
    // it stays unchanged byte-for-byte after normal picture copies.
    let mut earlier_file: Option<(PathBuf, Vec<u8>)> = None;

    for (case, name) in [
        (
            Case::OverlayMarkupAndBlackBox,
            "Ctrl+Shift+C: one PNG file, no picture, pen stroke and black box",
        ),
        (
            Case::ShiftClickCopy,
            "Shift+click on Copy produces a PNG file",
        ),
        (
            Case::CtrlCAndEnterAfterFile,
            "Ctrl+C and Enter right after put a picture and leave earlier file unchanged",
        ),
        (
            Case::EditorCropMenuAndLaterEdit,
            "editor crop with Ctrl+Shift+C and menu row; later edit leaves files unchanged",
        ),
        (
            Case::NewerCopyWins,
            "newer copy wins over a running 4K file copy",
        ),
        (
            Case::OtherModes,
            "text, colour picker and recording keep 0.8.0 behaviour on Ctrl+Shift+C",
        ),
        (Case::Timing, "timing, 20 presses, key to clipboard"),
    ] {
        // OtherModes spawns `pattern --text` for the text subcases, so drop the plain pattern
        // first and restore it afterwards for Timing.
        if case == Case::OtherModes {
            pattern = None;
        } else if pattern.is_none() {
            match ctx.start_pattern(&[]) {
                Ok(p) => pattern = Some(p),
                Err(why) => {
                    report(format!("file, {name}"), Err(why));
                    break;
                }
            }
        }
        let result = rig.run_case(case, &mut earlier_file);
        if result.is_err() {
            close_all_snip_windows(pid);
            drop_saved_files(ctx);
        }
        report(format!("file, {name}"), result);
        if ctx.halt.is_set() {
            break;
        }
    }
    drop(pattern);
}

pub(super) fn close_all_snip_windows(pid: u32) {
    for _ in 0..2 {
        if !sys::any_visible(pid, OVERLAY) {
            break;
        }
        sys::press_key(0x1B);
        let _ = sys::wait_for(Duration::from_secs(1), || !sys::any_visible(pid, OVERLAY));
    }
    for class in [OVERLAY, "snip editor"] {
        for h in sys::windows_of(pid, class) {
            if sys::is_visible(h) {
                sys::close_window(h);
            }
        }
    }
}

/// Another program can win the clipboard during a run. Open only a file of
/// this run, and keep a foreign path or name out of the message.
fn check_run_file(path: &Path, run: &Path) -> Result<(), String> {
    let full = |p| std::path::absolute(p).map_err(|_| "a path cannot be resolved".to_owned());
    if !full(path)?.starts_with(full(run)?) {
        return Err("the file on the clipboard is not from this test run".to_owned());
    }
    if !path
        .file_name()
        .is_some_and(|n| is_screenshot_name(&n.to_string_lossy(), "png"))
    {
        return Err("the file on the clipboard is not named as a Screenshot PNG".to_owned());
    }
    Ok(())
}

/// Waits for `CF_HDROP` with exactly one existing Screenshot PNG file of this run,
/// `DROPEFFECT_COPY`, and no picture formats on the clipboard. Returns
/// `(path, raw_bytes, decoded_bitmap)`.
pub(super) fn clipboard_png_file(
    ctx: &Ctx,
    limit: Duration,
) -> Result<(PathBuf, Vec<u8>, Bitmap), String> {
    let run = ctx.data.parent().ok_or("the test data has no folder")?;
    let end = Instant::now() + limit;
    let mut last_err = "no file on the clipboard".to_owned();
    loop {
        if sys::clipboard_has_files() {
            if sys::clipboard_has_any_picture() {
                return Err("clipboard holds a picture format alongside CF_HDROP".to_owned());
            }
            if let Some((paths, effect)) = snip_output::read_files() {
                if paths.len() != 1 {
                    return Err(format!("clipboard holds {} files, expected 1", paths.len()));
                }
                if effect != Some(DROPEFFECT_COPY) {
                    return Err(format!(
                        "Preferred DropEffect is {effect:?}, expected Some({DROPEFFECT_COPY})"
                    ));
                }
                let path = paths.into_iter().next().unwrap();
                check_run_file(&path, run)?;
                let bytes = std::fs::read(&path)
                    .map_err(|e| format!("cannot read clipboard PNG {}: {e}", path.display()))?;
                let bitmap = decode_png(&path)?;
                if sys::clipboard_has_any_picture() {
                    return Err("a picture format appeared on the clipboard".to_owned());
                }
                return Ok((path, bytes, bitmap));
            }
            last_err = "CF_HDROP is present but could not be read".to_owned();
        }
        if Instant::now() >= end {
            return Err(last_err);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

pub(super) fn check_no_clipboard_files() -> Result<(), String> {
    if sys::clipboard_has_files() {
        return Err("clipboard unexpectedly still holds CF_HDROP".to_owned());
    }
    Ok(())
}

pub(super) fn wait_overlay_closed(pid: u32) -> Result<(), String> {
    if sys::wait_for(Duration::from_secs(3), || !sys::any_visible(pid, OVERLAY)) {
        Ok(())
    } else {
        sys::press_key(0x1B);
        Err("the overlay did not close".to_owned())
    }
}

impl FileRig<'_> {
    #[allow(clippy::too_many_arguments)]
    fn settings(
        &self,
        mode: &str,
        quick_markup: bool,
        auto_save: bool,
        preview: bool,
        auto_copy_edits: bool,
        take_record_key: bool,
    ) -> Result<(), String> {
        let mut text = format!(
            "{}\
             [shortcuts]\ntake_print_screen = false\nprint_screen_full_screen = false\n\
             take_window_key = false\ntake_record_key = {take_record_key}\n\
             take_text_key = true\ntake_picker_key = true\n\
             [screenshots]\nmode = \"{mode}\"\nquick_markup = {quick_markup}\n\
             pointer = false\nauto_save = {auto_save}\nauto_copy_edits = {auto_copy_edits}\n\
             folder = '{}'\npreview = {preview}\npreview_seconds = 3\n\
             copied_toast = false\nsound = false\nstart_tool = \"select\"\n\
             rectangle_zones = \"off\"\nzones_hint_shown = 3\nmagnifier_hint_shown = 3\n\
             [text]\nenabled = true\nextractor_auto_copy = false\n",
            snip_e2e::TEST_GENERAL_SETTINGS,
            self.ctx.shots.display()
        );
        if take_record_key {
            let rec_dir = self.ctx.shots.with_file_name("Recordings");
            let _ = std::fs::create_dir_all(&rec_dir);
            text.push_str(&format!(
                "[recording]\nenabled = true\nauto_save = false\nfolder = '{}'\n\
                 countdown = false\nmic_audio = false\nsystem_audio = false\n",
                rec_dir.display()
            ));
        }
        self.ctx.apply_settings(text)?;
        wait_idle(self.pid);
        Ok(())
    }

    /// One warm capture so first-start setup is settled before assertions and timing.
    fn warm_up(&self) -> Result<(), String> {
        self.settings("rectangle", true, false, false, false, false)?;
        let bounds = select_rectangle(self.ctx, self.pid)?;
        let seq0 = sys::clipboard_sequence();
        let before = self.ctx.log.mark();
        sys::press_ctrl_shift(u16::from(b'C'));
        wait_overlay_closed(self.pid)?;
        wait::clipboard_change(seq0, CLIPBOARD_LIMIT)?;
        self.ctx
            .log
            .wait_for_more(ON_CLIPBOARD, &before, wait::LIMIT)?;
        let (_, _, bmp) = clipboard_png_file(self.ctx, CLIPBOARD_LIMIT)?;
        check_rect(self.ctx, &bmp, bounds)?;
        wait_idle(self.pid);
        Ok(())
    }

    fn run_case(
        &self,
        case: Case,
        earlier_file: &mut Option<(PathBuf, Vec<u8>)>,
    ) -> Result<(), String> {
        match case {
            Case::OverlayMarkupAndBlackBox => self.case_overlay_markup_and_black_box(earlier_file),
            Case::ShiftClickCopy => self.case_shift_click_copy(earlier_file),
            Case::CtrlCAndEnterAfterFile => self.case_ctrl_c_and_enter_after_file(earlier_file),
            Case::EditorCropMenuAndLaterEdit => self.case_editor_crop_menu_and_later_edit(),
            Case::NewerCopyWins => self.case_newer_copy_wins(),
            Case::OtherModes => self.case_other_modes(),
            Case::Timing => self.case_timing(),
        }
    }

    fn case_overlay_markup_and_black_box(
        &self,
        earlier_file: &mut Option<(PathBuf, Vec<u8>)>,
    ) -> Result<(), String> {
        self.settings("rectangle", true, false, false, false, false)?;
        let m = self.ctx.primary().clone();
        let bounds = select_rectangle(self.ctx, self.pid)?;

        // 1. Draw a horizontal pen stroke along y = bounds.top + 60.
        let (px, py) =
            toolbar_button(&m, bounds, ControlId::Pen).ok_or("no Pen button on overlay toolbar")?;
        click(px, py)?;
        let line_y = bounds.top + 60;
        drag(&line(
            (bounds.left + 40, line_y),
            (bounds.left + 360, line_y),
        ))?;

        // 2. Choose Blur -> flyout -> Black box, close flyout, drag black box over
        //    [60..260, 130..240] inside `bounds`.
        sys::press_ctrl(u16::from(b'U'));
        let (bx, by) = toolbar_button(&m, bounds, ControlId::Blur)
            .ok_or("no Blur button on overlay toolbar")?;
        click(bx, by)?;
        let anchor = toolbar_rect(&m, bounds, ControlId::Blur).ok_or("no Blur button rect")?;
        let fly = snip_render::flyout(
            FlyoutKind::Blur,
            anchor,
            m.bounds,
            m.scale_percent,
            &snip_draw::default_style(),
        );
        let black_btn = fly
            .controls
            .iter()
            .find(|c| c.id == ControlId::BlurLookBlackBox)
            .ok_or("no Black box button in Blur flyout")?
            .rect;
        click(centre_of(black_btn).0, centre_of(black_btn).1)?;
        // Click inside the selection away from handles to close the flyout without drawing.
        click(bounds.left + 350, bounds.top + 250)?;
        let box_rect = Rect {
            left: bounds.left + 60,
            top: bounds.top + 130,
            right: bounds.left + 260,
            bottom: bounds.top + 240,
        };
        drag(&line(
            (box_rect.left, box_rect.top),
            (box_rect.right - 1, box_rect.bottom - 1),
        ))?;

        // 3. Ctrl+Shift+C -> one PNG file, no picture, exact pixels.
        let seq0 = sys::clipboard_sequence();
        let before = self.ctx.log.mark();
        if !sys::press_ctrl_shift(u16::from(b'C')) {
            return Err("Ctrl+Shift+C was refused".to_owned());
        }
        wait_overlay_closed(self.pid)?;
        wait::clipboard_change(seq0, CLIPBOARD_LIMIT)?;
        self.ctx
            .log
            .wait_for_more(ON_CLIPBOARD, &before, wait::LIMIT)?;
        let (path, bytes, bmp) = clipboard_png_file(self.ctx, CLIPBOARD_LIMIT)?;
        if bmp.size != bounds.size() {
            return Err(format!(
                "PNG size {:?}, expected {:?}",
                bmp.size,
                bounds.size()
            ));
        }
        // Pen stroke present along y = 60.
        if !has_line(&bmp, 57..64, 50, 350) {
            return Err("PNG file is missing the pen stroke".to_owned());
        }
        // Inside the black box: every pixel is pure opaque black [0, 0, 0, 255] with zero
        // trace of the pattern underneath.
        for sy in (box_rect.top + 2)..(box_rect.bottom - 2) {
            for sx in (box_rect.left + 2)..(box_rect.right - 2) {
                let px = bmp.pixel((sx - bounds.left) as u32, (sy - bounds.top) as u32);
                if px != Some([0, 0, 0, 255]) {
                    return Err(format!(
                        "pixel ({sx},{sy}) under black box is {px:?}, not solid black"
                    ));
                }
            }
        }
        // Outside both the pen stroke and the black box: exact original pattern pixels.
        for &(lx, ly) in &[(10u32, 10u32), (380, 10), (10, 280), (350, 270), (320, 180)] {
            let want = self
                .ctx
                .expected(bounds.left + lx as i32, bounds.top + ly as i32);
            if bmp.pixel(lx, ly) != Some(want) {
                return Err(format!(
                    "untouched pixel ({lx},{ly}) is {:?}, want {want:?}",
                    bmp.pixel(lx, ly)
                ));
            }
        }
        no_file_appears(self.ctx)?;
        *earlier_file = Some((path, bytes));
        Ok(())
    }

    fn case_shift_click_copy(
        &self,
        earlier_file: &mut Option<(PathBuf, Vec<u8>)>,
    ) -> Result<(), String> {
        self.settings("rectangle", true, false, false, false, false)?;
        let m = self.ctx.primary().clone();
        let bounds = select_rectangle(self.ctx, self.pid)?;
        let (px, py) =
            toolbar_button(&m, bounds, ControlId::Pen).ok_or("no Pen button on overlay toolbar")?;
        click(px, py)?;
        drag(&line(
            (bounds.left + 50, bounds.top + 100),
            (bounds.left + 350, bounds.top + 100),
        ))?;

        let (cx, cy) = toolbar_button(&m, bounds, ControlId::Copy)
            .ok_or("no Copy button on overlay toolbar")?;
        let seq0 = sys::clipboard_sequence();
        let before = self.ctx.log.mark();
        click_shift(cx, cy)?;
        wait_overlay_closed(self.pid)?;
        wait::clipboard_change(seq0, CLIPBOARD_LIMIT)?;
        self.ctx
            .log
            .wait_for_more(ON_CLIPBOARD, &before, wait::LIMIT)?;
        let (path, bytes, bmp) = clipboard_png_file(self.ctx, CLIPBOARD_LIMIT)?;
        if bmp.size != bounds.size() {
            return Err(format!(
                "Shift+click PNG size {:?}, expected {:?}",
                bmp.size,
                bounds.size()
            ));
        }
        if !has_line(&bmp, 96..105, 60, 340) {
            return Err("Shift+click PNG is missing the pen line".to_owned());
        }
        if let Some((prev_path, prev_bytes)) = earlier_file.as_ref() {
            if prev_path == &path {
                return Err("Shift+click reused the previous PNG file path".to_owned());
            }
            let now =
                std::fs::read(prev_path).map_err(|e| format!("earlier PNG file vanished: {e}"))?;
            if now != *prev_bytes {
                return Err("Shift+click modified the earlier PNG file".to_owned());
            }
        }
        *earlier_file = Some((path, bytes));
        Ok(())
    }

    fn case_ctrl_c_and_enter_after_file(
        &self,
        earlier_file: &Option<(PathBuf, Vec<u8>)>,
    ) -> Result<(), String> {
        let (earlier_path, earlier_bytes) = earlier_file
            .as_ref()
            .ok_or("no earlier PNG file recorded from previous case")?;
        self.settings("rectangle", true, false, false, false, false)?;
        let p = self.ctx.primary().bounds;

        for (i, use_enter) in [(1, false), (2, true)] {
            wait_idle(self.pid);
            trigger_and_wait_for_overlay(self.ctx, self.pid, true)?;
            let offset = i * 80;
            let bounds = Rect {
                left: p.left + 100 + offset,
                top: p.top + 100 + offset,
                right: p.left + 500 + offset,
                bottom: p.top + 400 + offset,
            };
            drag(&line(
                (bounds.left, bounds.top),
                (bounds.right - 1, bounds.bottom - 1),
            ))?;
            let seq0 = sys::clipboard_sequence();
            let before = self.ctx.log.mark();
            if use_enter {
                sys::press_enter();
            } else {
                sys::press_ctrl(u16::from(b'C'));
            }
            wait_overlay_closed(self.pid)?;
            wait::clipboard_change(seq0, CLIPBOARD_LIMIT)?;
            self.ctx
                .log
                .wait_for_more(ON_CLIPBOARD, &before, wait::LIMIT)?;
            check_no_clipboard_files()?;
            let clip = clipboard_picture(CLIPBOARD_LIMIT)?;
            check_rect(self.ctx, &clip, bounds)?;
            let still = std::fs::read(earlier_path)
                .map_err(|e| format!("earlier PNG file vanished after picture copy: {e}"))?;
            if still != *earlier_bytes {
                return Err("earlier PNG file changed after picture copy".to_owned());
            }
        }
        Ok(())
    }

    fn case_editor_crop_menu_and_later_edit(&self) -> Result<(), String> {
        // Quick markup off + preview card on so clicking the card opens "Untitled - Facet".
        self.settings("rectangle", false, false, true, false, false)?;
        let cards = self.ctx.log.mark();
        let bounds = select_rectangle(self.ctx, self.pid)?;
        let card = hover_card(self.pid)?;
        let clicked = click_card(self.ctx, card, false, cards)?;
        let (h, _) = wait_for_editor(self.pid, "Untitled - Facet", clicked)?;

        let result = (|| {
            reach_editor(self.ctx, h)?;
            let (client, scale, row) = editor_row(self.ctx, h)?;
            // Focus the editor cleanly on the canvas margin outside the picture.
            click(client.left + 4, client.bottom - 4)?;
            wait::until(wait::LIMIT, "the editor in front", || {
                sys::foreground_window() == h
            })?;

            // Crop the 400 x 300 picture from bottom-right by (-100, -80) -> 300 x 220.
            let pic = editor_picture(
                client,
                scale,
                (bounds.width() as i32, bounds.height() as i32),
            );
            let crop_btn = centre_of(row_button(&row, ControlId::Crop)?);
            click(crop_btn.0, crop_btn.1)?;
            drag(&line(
                (pic.right, pic.bottom),
                (pic.right - 100, pic.bottom - 80),
            ))?;
            sys::press_enter();
            let cropped = Rect {
                left: bounds.left,
                top: bounds.top,
                right: bounds.left + 300,
                bottom: bounds.top + 220,
            };

            // 1. Editor Ctrl+Shift+C -> cropped 300 x 220 PNG file, no picture.
            sys::empty_clipboard();
            let seq0 = sys::clipboard_sequence();
            if !sys::press_ctrl_shift(u16::from(b'C')) {
                return Err("editor Ctrl+Shift+C was refused".to_owned());
            }
            wait::clipboard_change(seq0, CLIPBOARD_LIMIT)?;
            let (path1, bytes1, bmp1) = clipboard_png_file(self.ctx, CLIPBOARD_LIMIT)?;
            check_rect(self.ctx, &bmp1, cropped)
                .map_err(|e| format!("editor Ctrl+Shift+C crop: {e}"))?;

            // 2. Editor right-click > Copy as PNG file -> identical cropped pixels.
            // Wait briefly for the post-crop fit glide to finish so canvas_middle is settled.
            if snip_win::animations_enabled() {
                std::thread::sleep(Duration::from_millis(350));
            }
            let (mx, my) = canvas_middle(client, scale);
            right_click(mx, my)?;
            let local = Rect {
                left: 0,
                top: 0,
                right: client.width() as i32,
                bottom: client.height() as i32,
            };
            let anchor = Rect {
                left: mx - client.left,
                top: my - client.top,
                right: mx - client.left + 1,
                bottom: my - client.top + 1,
            };
            let menu = snip_render::flyout(
                FlyoutKind::Context {
                    delete: false,
                    undo: true,
                    redo: false,
                },
                anchor,
                local,
                scale,
                &snip_draw::default_style(),
            );
            let menu_row = menu
                .controls
                .iter()
                .find(|c| c.id == ControlId::MenuCopyPngFile)
                .ok_or("no Copy as PNG file row in editor context menu")?
                .rect
                .translate(client.left, client.top);
            sys::empty_clipboard();
            let seq1 = sys::clipboard_sequence();
            click(centre_of(menu_row).0, centre_of(menu_row).1)?;
            wait::clipboard_change(seq1, CLIPBOARD_LIMIT)?;
            let (path2, bytes2, bmp2) = clipboard_png_file(self.ctx, CLIPBOARD_LIMIT)?;
            check_rect(self.ctx, &bmp2, cropped)
                .map_err(|e| format!("editor menu Copy as PNG file: {e}"))?;
            if path2 == path1 {
                return Err("editor menu row reused the Ctrl+Shift+C file path".to_owned());
            }

            // 3. Draw a later pen edit in the editor and copy with Ctrl+C: verify the edit
            //    took effect while neither earlier PNG file changed.
            let pen_btn = centre_of(row_button(&row, ControlId::Pen)?);
            click(pen_btn.0, pen_btn.1)?;
            drag(&line((mx - 100, my), (mx + 100, my)))?;
            sys::empty_clipboard();
            let seq2 = sys::clipboard_sequence();
            sys::press_ctrl(u16::from(b'C'));
            wait::clipboard_change(seq2, CLIPBOARD_LIMIT)?;
            let edited = clipboard_picture(CLIPBOARD_LIMIT)?;
            if edited.size != cropped.size() {
                return Err(format!(
                    "edited picture size {:?}, want {:?}",
                    edited.size,
                    cropped.size()
                ));
            }
            if !has_line(&edited, 100..122, 60, 240) {
                return Err("later pen edit did not appear in editor Ctrl+C".to_owned());
            }
            for (label, path, orig) in [
                ("Ctrl+Shift+C file", &path1, &bytes1),
                ("menu row file", &path2, &bytes2),
            ] {
                let after = std::fs::read(path)
                    .map_err(|e| format!("{label} disappeared after later edit: {e}"))?;
                if after != *orig {
                    return Err(format!("{label} changed after a later edit"));
                }
            }
            // A posted WM_CLOSE can overtake keyboard input. Wait for a copy
            // ordered after both undos and verify it is the original picture.
            sys::empty_clipboard();
            let seq3 = sys::clipboard_sequence();
            for key in b"ZZC" {
                if !sys::press_ctrl(u16::from(*key)) {
                    return Err("undo and copy in the editor was refused".to_owned());
                }
            }
            wait::clipboard_change(seq3, CLIPBOARD_LIMIT)?;
            check_rect(self.ctx, &clipboard_picture(CLIPBOARD_LIMIT)?, bounds)
                .map_err(|e| format!("editor after undoing stroke and crop: {e}"))
        })();

        let closed = close_editor(self.pid, h);
        result.and(closed)
    }

    fn case_newer_copy_wins(&self) -> Result<(), String> {
        // Full-screen mode with Quick markup on selects the whole 3840 x 2160 monitor. Adding
        // a blur object makes the file copy include a GPU flatten and readback.
        self.settings("full-screen", true, false, false, false, false)?;
        let p = self.ctx.primary().bounds;
        let marker = "facet-e2e-newer-copy-wins";
        // Starting our clipboard owner can take longer than the entire PNG encode.
        snip_output::start_clipboard_thread();

        for attempt in 1..=3 {
            wait_idle(self.pid);
            trigger_and_wait_for_overlay(self.ctx, self.pid, true)?;
            sys::press_ctrl(u16::from(b'U'));
            drag(&line(
                (p.left + 400, p.top + 400),
                (p.left + 1000, p.top + 800),
            ))?;

            sys::empty_clipboard();
            let seq0 = sys::clipboard_sequence();
            let before = self.ctx.log.mark();
            if !sys::press_ctrl_shift(u16::from(b'C')) {
                return Err("Ctrl+Shift+C for race test was refused".to_owned());
            }
            // Place the marker after the ticket, while the copy is still in flight.
            // Waiting for the readback first left just 3 ms on a 4K pattern.
            let end = Instant::now() + wait::LIMIT;
            while self.ctx.log.newer_than(DELIVERY, &before).is_none() {
                if Instant::now() >= end {
                    return Err("did not see capture delivery".to_owned());
                }
                std::thread::yield_now();
            }
            let already_done = sys::clipboard_sequence() != seq0;
            snip_output::copy_text(marker)
                .map_err(|e| format!("could not place newer marker text: {e}"))?;
            self.ctx
                .log
                .wait_for_more(DRAWING_FLATTENED, &before, wait::LIMIT)?;

            // Wait for Facet's file copy worker to finish (either rejected as newer copy or
            // unexpectedly placed).
            let end = Instant::now() + CLIPBOARD_LIMIT;
            let mut outcome = None;
            while Instant::now() < end {
                if self.ctx.log.newer_than(NOT_COPIED_NEWER, &before).is_some() {
                    outcome = Some(true);
                    break;
                }
                if self.ctx.log.newer_than(ON_CLIPBOARD, &before).is_some() {
                    outcome = Some(false);
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            wait_overlay_closed(self.pid)?;
            match outcome {
                Some(true) => {
                    check_no_clipboard_files()?;
                    if sys::clipboard_has_any_picture() {
                        return Err("a picture replaced the newer copy".to_owned());
                    }
                    let got = snip_output::read_text();
                    if got.as_deref() != Some(marker) {
                        return Err("clipboard text did not match the newer marker".to_owned());
                    }
                    return Ok(());
                }
                Some(false) if already_done && attempt < 3 => {
                    // The 4K PNG finished before our thread placed the marker; retry once.
                    continue;
                }
                Some(false) => {
                    return Err(
                        "the running PNG file copy overwrote or finished ahead of the newer copy"
                            .to_owned(),
                    );
                }
                None => {
                    return Err("timed out waiting for the running file copy to settle".to_owned());
                }
            }
        }
        Err("could not hit the running file-copy window in 3 attempts".to_owned())
    }

    fn case_other_modes(&self) -> Result<(), String> {
        // 1. Text modes (Text extractor and Scan text on the capture screen).
        let patch = text::patch(self.ctx)?;
        {
            let _text_pat = self.ctx.start_pattern(&["--text"])?;
            self.settings("rectangle", true, false, false, false, false)?;

            // 1a. Text extractor (Win+Shift+T): Ctrl+Shift+C copies all text and stays open.
            sys::empty_clipboard();
            let shown_before = self.ctx.log.mark();
            self.ctx.ready_to_trigger()?;
            sys::press_win_shift_t(&self.ctx.clock).ok_or("Win+Shift+T was refused")?;
            wait::overlay(self.pid, Duration::from_secs(2))?;
            self.ctx
                .log
                .wait_for_more(OVERLAY_SHOWN, &shown_before, wait::LIMIT)?;
            let scan_before = self.ctx.log.mark();
            drag(&line(
                (patch.patch.left, patch.patch.top),
                (patch.patch.right - 1, patch.patch.bottom - 1),
            ))?;
            self.ctx.log.wait_for_more(
                EXTRACTOR_SCAN_DONE,
                &scan_before,
                Duration::from_secs(5),
            )?;
            let seq0 = sys::clipboard_sequence();
            if !sys::press_ctrl_shift(u16::from(b'C')) {
                return Err("Text extractor Ctrl+Shift+C was refused".to_owned());
            }
            wait::clipboard_change(seq0, Duration::from_secs(2))?;
            check_no_clipboard_files()?;
            if sys::clipboard_has_any_picture() {
                return Err("Text extractor Ctrl+Shift+C placed a picture".to_owned());
            }
            let copied_text = snip_output::read_text().unwrap_or_default();
            let squeezed = squeeze(&copied_text);
            for line_text in snip_e2e::text_patch::LINES {
                if !squeezed.contains(&squeeze(line_text)) {
                    return Err(format!(
                        "Text extractor Ctrl+Shift+C missed the test line {line_text:?}"
                    ));
                }
            }
            if !sys::any_visible(self.pid, OVERLAY) {
                return Err("Text extractor closed on Ctrl+Shift+C".to_owned());
            }
            sys::press_key(0x1B);
            wait_overlay_closed(self.pid)?;

            // 1b. Scan text on capture screen (no words selected): Ctrl+Shift+C copies a
            //     picture (0.8.0 behaviour), not a PNG file.
            wait_idle(self.pid);
            trigger_and_wait_for_overlay(self.ctx, self.pid, true)?;
            drag(&line(
                (patch.patch.left, patch.patch.top),
                (patch.patch.right - 1, patch.patch.bottom - 1),
            ))?;
            let m = self.ctx.primary().clone();
            let scan_btn = overlay_toolbar(&m, patch.patch, TextTools::Off)
                .controls
                .iter()
                .find(|c| c.id == ControlId::ScanText)
                .ok_or("no Scan text button on overlay toolbar")?
                .rect;
            let scan_before = self.ctx.log.mark();
            click(centre_of(scan_btn).0, centre_of(scan_btn).1)?;
            self.ctx
                .log
                .wait_for_more(SCAN_DONE, &scan_before, Duration::from_secs(5))?;
            sys::empty_clipboard();
            let seq1 = sys::clipboard_sequence();
            let before_copy = self.ctx.log.mark();
            if !sys::press_ctrl_shift(u16::from(b'C')) {
                return Err("Scan text Ctrl+Shift+C was refused".to_owned());
            }
            wait_overlay_closed(self.pid)?;
            wait::clipboard_change(seq1, CLIPBOARD_LIMIT)?;
            self.ctx
                .log
                .wait_for_more(ON_CLIPBOARD, &before_copy, wait::LIMIT)?;
            check_no_clipboard_files()?;
            let pic = clipboard_picture(CLIPBOARD_LIMIT)?;
            if pic.size != patch.patch.size() {
                return Err(format!(
                    "Scan text Ctrl+Shift+C picture size {:?}, want {:?}",
                    pic.size,
                    patch.patch.size()
                ));
            }
        }

        // 2. Colour picker (Win+Shift+C) and 3. Recording (Win+Shift+R) over plain pattern.
        let _plain = self.ctx.start_pattern(&[])?;
        self.settings("rectangle", true, false, false, false, true)?;

        // 2. Colour picker: Ctrl+Shift+C does nothing; overlay stays open, clipboard untouched.
        sys::empty_clipboard();
        let shown_before = self.ctx.log.mark();
        self.ctx.ready_to_trigger()?;
        sys::press_win_shift_c(&self.ctx.clock).ok_or("Win+Shift+C was refused")?;
        wait::overlay(self.pid, Duration::from_secs(2))?;
        self.ctx
            .log
            .wait_for_more(OVERLAY_SHOWN, &shown_before, wait::LIMIT)?;
        let seq_pick = sys::clipboard_sequence();
        if !sys::press_ctrl_shift(u16::from(b'C')) {
            return Err("Colour picker Ctrl+Shift+C was refused".to_owned());
        }
        // Wait for the clipboard sequence to stay quiet briefly and confirm overlay stayed open.
        if sys::wait_for(Duration::from_millis(300), || {
            sys::clipboard_sequence() != seq_pick || !sys::any_visible(self.pid, OVERLAY)
        }) {
            return Err(
                "Colour picker reacted to Ctrl+Shift+C (closed or changed clipboard)".to_owned(),
            );
        }
        check_no_clipboard_files()?;
        sys::press_key(0x1B);
        wait_overlay_closed(self.pid)?;

        // 3. Recording (Win+Shift+R): select a zone, Ctrl+Shift+C does nothing; overlay stays
        //    open, clipboard untouched.
        wait_idle(self.pid);
        sys::empty_clipboard();
        let shown_before = self.ctx.log.mark();
        self.ctx.ready_to_trigger()?;
        if !sys::press_win_shift_r() {
            return Err("Win+Shift+R was refused".to_owned());
        }
        wait::overlay(self.pid, Duration::from_secs(2))?;
        self.ctx
            .log
            .wait_for_more(OVERLAY_SHOWN, &shown_before, wait::LIMIT)?;
        let p = self.ctx.primary().bounds;
        drag(&line(
            (p.left + 100, p.top + 100),
            (p.left + 499, p.top + 399),
        ))?;
        let seq_rec = sys::clipboard_sequence();
        if !sys::press_ctrl_shift(u16::from(b'C')) {
            return Err("Record side Ctrl+Shift+C was refused".to_owned());
        }
        if sys::wait_for(Duration::from_millis(300), || {
            sys::clipboard_sequence() != seq_rec || !sys::any_visible(self.pid, OVERLAY)
        }) {
            return Err(
                "Record side reacted to Ctrl+Shift+C (closed or changed clipboard)".to_owned(),
            );
        }
        check_no_clipboard_files()?;
        sys::press_key(0x1B);
        wait_overlay_closed(self.pid)?;
        clean_screenshots(&self.ctx.shots);
        Ok(())
    }

    fn case_timing(&self) -> Result<(), String> {
        self.settings("rectangle", true, false, false, false, false)?;
        // One warm press before measuring 20 presses.
        let bounds = select_rectangle(self.ctx, self.pid)?;
        let seq0 = sys::clipboard_sequence();
        let before = self.ctx.log.mark();
        sys::press_ctrl_shift(u16::from(b'C'));
        wait_overlay_closed(self.pid)?;
        wait::clipboard_change(seq0, CLIPBOARD_LIMIT)?;
        self.ctx
            .log
            .wait_for_more(ON_CLIPBOARD, &before, wait::LIMIT)?;
        let (_, _, warm_bmp) = clipboard_png_file(self.ctx, CLIPBOARD_LIMIT)?;
        check_rect(self.ctx, &warm_bmp, bounds)?;

        let mut times = Vec::with_capacity(TIMING_RUNS);
        for i in 1..=TIMING_RUNS {
            wait_idle(self.pid);
            let _ = select_rectangle(self.ctx, self.pid)?;
            sys::empty_clipboard();
            let seq0 = sys::clipboard_sequence();
            let before = self.ctx.log.mark();
            let t0 = sys::press_ctrl_shift_timed(&self.ctx.clock, u16::from(b'C'))
                .ok_or_else(|| format!("timing press {i} was refused"))?;
            let end = Instant::now() + CLIPBOARD_LIMIT;
            let mut ready = None;
            while Instant::now() < end {
                if sys::clipboard_sequence() != seq0 && sys::clipboard_has_files() {
                    ready = Some(self.ctx.clock.now());
                    break;
                }
                std::thread::yield_now();
            }
            let t1 = ready.ok_or_else(|| format!("timing press {i}: CF_HDROP did not appear"))?;
            wait_overlay_closed(self.pid)?;
            self.ctx
                .log
                .wait_for_more(ON_CLIPBOARD, &before, wait::LIMIT)?;
            times.push(self.ctx.clock.ms(t0, t1));
        }

        let (_, _, last_bmp) = clipboard_png_file(self.ctx, CLIPBOARD_LIMIT)?;
        check_rect(self.ctx, &last_bmp, bounds)?;
        let (med, p95) = median_p95(&times).ok_or("no timing samples")?;
        let (class, pm, sm) = sys::own_priority();
        let note = if is_provisional(class, pm, sm) {
            " provisional"
        } else {
            ""
        };
        println!(
            "     file Ctrl+Shift+C key_to_clipboard_ms median={med:.2} p95={p95:.2} n={}{note}",
            times.len()
        );
        Ok(())
    }
}

pub(super) fn squeeze(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_whitespace())
        .flat_map(char::to_lowercase)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_screenshot_of_this_run_is_opened_and_no_name_is_reported() {
        let run = Path::new(r"D:\Runs\one");
        let name = "Screenshot 2026-12-29 163000.png";
        assert_eq!(check_run_file(&run.join("data").join(name), run), Ok(()));
        for other in [
            Path::new(r"D:\Runs\one-more").join(name),
            Path::new(r"C:\Private").join(name),
            run.join("..").join("two").join(name),
            run.join("data").join("private notes.png"),
        ] {
            let why = check_run_file(&other, run).unwrap_err();
            for part in ["2026", "Private", "private", "Runs"] {
                assert!(!why.contains(part), "{why}");
            }
        }
    }
}
