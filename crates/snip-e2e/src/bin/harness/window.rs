//! Alt+PrtScn active-window capture (`--only window`).
//!
//! Runs against `pattern.exe --window-target`, which puts a real framed `WS_OVERLAPPEDWINDOW`
//! (with invisible Win11 resize borders and a real menu bar) and an owned covering corner
//! window above the full-screen pattern backdrop. Every capture is checked pixel for pixel
//! against a reference whole-screen capture of the same static frame plus the pattern and
//! cover formulas directly.

use std::time::{Duration, Instant};

use snip_e2e::{
    PATTERN_COVER_CLASS, PATTERN_WINDOW_CLASS, PATTERN_WINDOW_MENU_COUNT,
    PATTERN_WINDOW_RESET_MENU, PATTERN_WINDOW_SET_AFFINITY, PATTERN_WINDOW_SET_STATE,
    WINDOW_STATE_MAXIMIZED, WINDOW_STATE_NORMAL_COVER, WINDOW_STATE_NORMAL_PLAIN,
    WINDOW_STATE_OFFSCREEN, is_provisional, is_screenshot_name, median_p95, pattern_cover_pixel,
};
use snip_geometry::{Bitmap, Rect, dip_to_px};

use super::{
    CLIPBOARD_LIMIT, Ctx, OVERLAY, OVERLAY_SHOWN, clean_screenshots, clipboard_picture,
    drop_saved_files, list_files, no_file_appears, rect_of, sys, take_saved_file, wait, wait_idle,
};

/// Logged by Core once a screenshot has been placed on the clipboard.
const ON_CLIPBOARD: &[&str] = &["capture: on the clipboard"];

/// Logged by Core when Alt+PrtScn passed to Windows over a capture-excluded window.
const HIDES_FROM_SCREENSHOTS: &[&str] =
    &["alt+prtscn: the active window hides itself from screenshots"];

/// Number of timed warm Alt+PrtScn presses.
const TIMING_RUNS: usize = 20;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Case {
    VisibleFrameAndCover,
    PartlyOffScreen,
    Maximised,
    AutoSave,
    AltKeysAndRepeats,
    Pointer,
    SwitchOff,
    HiddenTarget,
    Timing,
}

struct WindowRig<'a> {
    ctx: &'a Ctx,
    pid: u32,
    pattern_pid: u32,
    target: isize,
}

pub(super) fn run(ctx: &Ctx, pid: u32, report: &mut impl FnMut(String, Result<(), String>)) {
    let setup = (|| {
        let pattern = ctx.start_pattern(&["--window-target"])?;
        let target = sys::windows_of(pattern.pid(), PATTERN_WINDOW_CLASS)
            .into_iter()
            .find(|&h| sys::is_visible(h))
            .ok_or("no pattern target window")?;
        let rig = WindowRig {
            ctx,
            pid,
            pattern_pid: pattern.pid(),
            target,
        };
        rig.warm_up()?;
        Ok::<_, String>((pattern, rig))
    })();
    let (_pattern, rig) = match setup {
        Ok(s) => s,
        Err(why) => {
            drop_saved_files(ctx);
            return report("window, setup".to_owned(), Err(why));
        }
    };

    for (case, name) in [
        (
            Case::VisibleFrameAndCover,
            "visible frame, no border, overlapping corner, focus and menu untouched",
        ),
        (Case::PartlyOffScreen, "partly off-screen cut at edge"),
        (Case::Maximised, "maximised exact"),
        (Case::AutoSave, "auto-save on and off"),
        (
            Case::AltKeysAndRepeats,
            "left and right Alt, key held once, two presses twice",
        ),
        (Case::Pointer, "mouse pointer on and off"),
        (Case::SwitchOff, "switch off leaves key to Windows, no save"),
        (Case::HiddenTarget, "target hiding from capture, no save"),
        (Case::Timing, "timing, 20 presses, key to clipboard"),
    ] {
        let result = rig.run_case(case);
        if result.is_err() {
            // Always restore affinity and state so a failure does not poison later cases.
            let _ = sys::send_window_cmd(rig.target, PATTERN_WINDOW_SET_AFFINITY, 0, 0);
            let _ = sys::send_window_cmd(
                rig.target,
                PATTERN_WINDOW_SET_STATE,
                WINDOW_STATE_NORMAL_PLAIN,
                0,
            );
            for h in sys::windows_of(pid, OVERLAY) {
                if sys::is_visible(h) {
                    sys::close_window(h);
                }
            }
            drop_saved_files(ctx);
        }
        report(format!("window, {name}"), result);
        if ctx.halt.is_set() {
            break;
        }
    }
}

impl WindowRig<'_> {
    fn settings(
        &self,
        take_window: bool,
        auto_save: bool,
        pointer: bool,
        copied_toast: bool,
        print_screen_full: bool,
    ) -> Result<(), String> {
        self.ctx.apply_settings(format!(
            "{}\
             [shortcuts]\ntake_print_screen = {print_screen_full}\n\
             print_screen_full_screen = {print_screen_full}\n\
             take_window_key = {take_window}\ntake_record_key = false\n\
             [screenshots]\nmode = \"rectangle\"\nquick_markup = false\n\
             pointer = {pointer}\nauto_save = {auto_save}\n\
             folder = '{}'\npreview = false\ncopied_toast = {copied_toast}\n\
             sound = false\nstart_tool = \"select\"\n",
            snip_e2e::TEST_GENERAL_SETTINGS,
            self.ctx.shots.display()
        ))?;
        wait_idle(self.pid);
        Ok(())
    }

    fn set_state(&self, state: usize) -> Result<(), String> {
        if sys::send_window_cmd(self.target, PATTERN_WINDOW_SET_STATE, state, 0) != 1 {
            return Err(format!("could not switch pattern target to state {state}"));
        }
        Ok(())
    }

    fn visible_frame(&self) -> Result<Rect, String> {
        sys::extended_frame_bounds(self.target)
            .map(rect_of)
            .ok_or_else(|| "could not read target DWMWA_EXTENDED_FRAME_BOUNDS".to_owned())
    }

    fn raw_frame(&self) -> Result<Rect, String> {
        sys::window_rect(self.target)
            .map(rect_of)
            .ok_or_else(|| "could not read target GetWindowRect".to_owned())
    }

    fn client_frame(&self) -> Result<Rect, String> {
        sys::client_rect(self.target)
            .map(rect_of)
            .ok_or_else(|| "could not read target client rect".to_owned())
    }

    fn cover_frame(&self) -> Option<Rect> {
        sys::windows_of(self.pattern_pid, PATTERN_COVER_CLASS)
            .into_iter()
            .find(|&h| sys::is_visible(h))
            .and_then(sys::window_rect)
            .map(rect_of)
    }

    fn reset_menu_count(&self) {
        let _ = sys::send_window_cmd(self.target, PATTERN_WINDOW_RESET_MENU, 0, 0);
    }

    /// Waits until Windows has released Alt and `target`'s thread has processed pending
    /// messages, then verifies neither `WM_ENTERMENULOOP`/`SC_KEYMENU` nor `GUI_INMENUMODE`
    /// fired.
    fn check_menu_untouched(&self) -> Result<(), String> {
        let _ = sys::wait_for(Duration::from_secs(1), || !sys::alt_held());
        let count = sys::send_window_cmd(self.target, PATTERN_WINDOW_MENU_COUNT, 0, 0);
        if count != 0 {
            return Err(format!(
                "releasing Alt activated the target window's menu ({count} times)"
            ));
        }
        if sys::in_menu_mode(self.target) {
            return Err("target window thread is in GUI_INMENUMODE after Alt+PrtScn".to_owned());
        }
        Ok(())
    }

    fn park_pointer_away(&self) -> Result<(), String> {
        let mon = self.ctx.primary().bounds;
        if !sys::move_to(mon.left + 20, mon.top + 20) {
            return Err("could not park pointer".to_owned());
        }
        Ok(())
    }

    /// One warm-up Alt+PrtScn so first-capture setup is out of the way before cases and
    /// timings.
    fn warm_up(&self) -> Result<(), String> {
        self.settings(true, false, false, false, false)?;
        self.set_state(WINDOW_STATE_NORMAL_PLAIN)?;
        self.park_pointer_away()?;
        self.ctx.ready_to_trigger_window(self.target)?;
        sys::empty_clipboard();
        let seq0 = sys::clipboard_sequence();
        let before = self.ctx.log.mark();
        sys::press_alt_print_screen(false, &self.ctx.clock)
            .ok_or("warm-up Alt+PrtScn was refused")?;
        wait::clipboard_change(seq0, CLIPBOARD_LIMIT)?;
        self.ctx
            .log
            .wait_for_more(ON_CLIPBOARD, &before, wait::LIMIT)?;
        let _ = clipboard_picture(CLIPBOARD_LIMIT)?;
        wait_idle(self.pid);
        Ok(())
    }

    /// Reference whole-screen capture via instant PrtScn while `target` stays focused (so its
    /// active title bar, menu bar, edges, client area and cover match what Alt+PrtScn sees).
    fn reference_whole_screen(&self) -> Result<Bitmap, String> {
        self.settings(true, false, false, false, true)?;
        self.park_pointer_away()?;
        self.ctx.ready_to_trigger_window(self.target)?;
        sys::empty_clipboard();
        let seq0 = sys::clipboard_sequence();
        let before = self.ctx.log.mark();
        if !sys::press_print_screen() {
            return Err("reference PrtScn was refused".to_owned());
        }
        wait::clipboard_change(seq0, CLIPBOARD_LIMIT)?;
        self.ctx
            .log
            .wait_for_more(ON_CLIPBOARD, &before, wait::LIMIT)?;
        let whole = clipboard_picture(CLIPBOARD_LIMIT)?;
        let vb = self.ctx.virtual_bounds();
        if whole.size != vb.size() {
            return Err(format!(
                "reference whole screen size {:?}, expected {:?}",
                whole.size,
                vb.size()
            ));
        }
        if sys::foreground_window() != self.target {
            return Err("reference PrtScn changed the foreground window".to_owned());
        }
        Ok(whole)
    }

    /// Triggers Alt+PrtScn on `target` and returns `(clipboard_bitmap, log_mark_before)`.
    fn capture_window(&self, right_alt: bool) -> Result<(Bitmap, wait::Mark), String> {
        self.ctx.ready_to_trigger_window(self.target)?;
        sys::empty_clipboard();
        let seq0 = sys::clipboard_sequence();
        let before = self.ctx.log.mark();
        sys::press_alt_print_screen(right_alt, &self.ctx.clock).ok_or("Alt+PrtScn was refused")?;
        wait::clipboard_change(seq0, CLIPBOARD_LIMIT)?;
        self.ctx
            .log
            .wait_for_more(ON_CLIPBOARD, &before, wait::LIMIT)?;
        let clip = clipboard_picture(CLIPBOARD_LIMIT)?;
        Ok((clip, before))
    }

    /// Checks the captured frame against the corresponding part of the virtual desktop.
    fn check_reference(
        actual: &Bitmap,
        ref_whole: &Bitmap,
        expected_rect: Rect,
        vb: Rect,
    ) -> Result<(), String> {
        if actual.size != expected_rect.size() {
            return Err(format!(
                "size {:?}, expected {:?} (frame {expected_rect:?})",
                actual.size,
                expected_rect.size()
            ));
        }
        let mut wrong = 0u64;
        let mut first = None;
        for y in 0..expected_rect.height() {
            for x in 0..expected_rect.width() {
                let sx = expected_rect.left + x as i32;
                let sy = expected_rect.top + y as i32;
                let want = ref_whole.pixel((sx - vb.left) as u32, (sy - vb.top) as u32);
                let got = actual.pixel(x, y);
                if got != want {
                    wrong += 1;
                    first.get_or_insert((x, y));
                }
            }
        }
        if let Some((x, y)) = first {
            return Err(format!(
                "{wrong} pixels differ from visible frame reference; first at ({x},{y})"
            ));
        }

        Ok(())
    }

    /// Check the frame reference and independently verify the client and cover patterns.
    fn check_pixels(
        &self,
        actual: &Bitmap,
        ref_whole: &Bitmap,
        expected_rect: Rect,
        cover: Option<Rect>,
    ) -> Result<(), String> {
        let vb = self.ctx.virtual_bounds();
        Self::check_reference(actual, ref_whole, expected_rect, vb)?;
        let client = self.client_frame()?;
        let visible_client = client
            .intersect(&expected_rect)
            .ok_or("visible client area is empty")?;
        let mut client_checked = 0u64;
        let mut cover_checked = 0u64;
        // Shrink client check by 2 px from client edges so any 1 px theme/border seam never
        // causes false mismatches while verifying tens of thousands of exact pixels.
        let inner = Rect {
            left: visible_client.left + 2,
            top: visible_client.top + 2,
            right: visible_client.right - 2,
            bottom: visible_client.bottom - 2,
        };
        for sy in inner.top..inner.bottom {
            for sx in inner.left..inner.right {
                let px = actual.pixel(
                    (sx - expected_rect.left) as u32,
                    (sy - expected_rect.top) as u32,
                );
                let in_cover = cover
                    .is_some_and(|c| sx >= c.left && sx < c.right && sy >= c.top && sy < c.bottom);
                if in_cover {
                    let want = pattern_cover_pixel((sx - vb.left) as u32, (sy - vb.top) as u32);
                    if px != Some(want) {
                        return Err(format!("cover corner pixel at screen ({sx},{sy}) differs"));
                    }
                    cover_checked += 1;
                } else {
                    let want = self.ctx.expected(sx, sy);
                    if px != Some(want) {
                        return Err(format!("client pixel at screen ({sx},{sy}) differs"));
                    }
                    client_checked += 1;
                }
            }
        }
        if client_checked < 10_000 {
            return Err(format!("too few client pixels checked ({client_checked})"));
        }
        if cover.is_some() && cover_checked < 5_000 {
            return Err(format!(
                "covering corner overlap too small ({cover_checked} pixels)"
            ));
        }
        Ok(())
    }

    fn run_case(&self, case: Case) -> Result<(), String> {
        match case {
            Case::VisibleFrameAndCover => self.case_visible_frame_and_cover(),
            Case::PartlyOffScreen => self.case_partly_off_screen(),
            Case::Maximised => self.case_maximised(),
            Case::AutoSave => self.case_auto_save(),
            Case::AltKeysAndRepeats => self.case_alt_keys_and_repeats(),
            Case::Pointer => self.case_pointer(),
            Case::SwitchOff => self.case_switch_off(),
            Case::HiddenTarget => self.case_hidden_target(),
            Case::Timing => self.case_timing(),
        }
    }

    fn case_visible_frame_and_cover(&self) -> Result<(), String> {
        self.set_state(WINDOW_STATE_NORMAL_COVER)?;
        let raw = self.raw_frame()?;
        let vis = self.visible_frame()?;
        if raw == vis {
            return Err(format!(
                "target window has no invisible resize border (raw == vis == {raw:?})"
            ));
        }
        let cover = self
            .cover_frame()
            .ok_or("covering corner window is missing")?;
        if cover.intersect(&vis).is_none() {
            return Err(format!(
                "covering window {cover:?} does not overlap target visible frame {vis:?}"
            ));
        }
        let reference = self.reference_whole_screen()?;
        self.settings(true, false, false, false, false)?;
        self.park_pointer_away()?;
        self.reset_menu_count();
        let (clip, before) = self.capture_window(false)?;
        if sys::any_visible(self.pid, OVERLAY)
            || self.ctx.log.newer_than(OVERLAY_SHOWN, &before).is_some()
        {
            return Err("the capture screen opened on Alt+PrtScn".to_owned());
        }
        if sys::foreground_window() != self.target {
            return Err("focus moved away from the target window on Alt+PrtScn".to_owned());
        }
        self.check_menu_untouched()?;
        self.check_pixels(&clip, &reference, vis, Some(cover))
    }

    fn case_partly_off_screen(&self) -> Result<(), String> {
        self.set_state(WINDOW_STATE_OFFSCREEN)?;
        let mon = self.ctx.primary().bounds;
        let vis = self.visible_frame()?;
        if vis.right <= mon.right && vis.bottom <= mon.bottom {
            return Err(format!(
                "target {vis:?} did not move past the monitor edge {mon:?}"
            ));
        }
        let clipped = visible_part(vis, self.ctx.layout.monitors().iter().map(|m| m.bounds))
            .ok_or("off-screen target does not intersect any monitor")?;
        let reference = self.reference_whole_screen()?;
        self.settings(true, false, false, false, false)?;
        self.park_pointer_away()?;
        let (clip, _) = self.capture_window(false)?;
        self.check_pixels(&clip, &reference, clipped, None)
    }

    fn case_maximised(&self) -> Result<(), String> {
        self.set_state(WINDOW_STATE_MAXIMIZED)?;
        let mon = self.ctx.primary().bounds;
        let raw = self.raw_frame()?;
        let vis = self.visible_frame()?;
        if raw == vis {
            return Err(format!(
                "maximised target has no expected overhang (raw == vis == {raw:?})"
            ));
        }
        let clipped = vis
            .intersect(&mon)
            .ok_or("maximised target does not intersect the monitor")?;
        let reference = self.reference_whole_screen()?;
        self.settings(true, false, false, false, false)?;
        let (clip, _) = self.capture_window(false)?;
        let check = self.check_pixels(&clip, &reference, clipped, None);
        self.set_state(WINDOW_STATE_NORMAL_PLAIN)?;
        check
    }

    fn case_auto_save(&self) -> Result<(), String> {
        self.set_state(WINDOW_STATE_NORMAL_PLAIN)?;
        self.park_pointer_away()?;
        let vis = self.visible_frame()?;

        // Auto-save ON: one Screenshot PNG with exact same pixels as clipboard.
        self.settings(true, true, false, false, false)?;
        clean_screenshots(&self.ctx.shots);
        let (clip_on, _) = self.capture_window(false)?;
        if clip_on.size != vis.size() {
            drop_saved_files(self.ctx);
            return Err(format!(
                "auto-save on: size {:?}, want {:?}",
                clip_on.size,
                vis.size()
            ));
        }
        let saved = take_saved_file(self.ctx)?;
        if saved != clip_on {
            return Err("auto-save on: saved file differs from clipboard".to_owned());
        }

        // Auto-save OFF: no file written.
        self.settings(true, false, false, false, false)?;
        let (clip_off, _) = self.capture_window(false)?;
        if clip_off != clip_on {
            return Err("auto-save off: clipboard pixels differ from auto-save on".to_owned());
        }
        no_file_appears(self.ctx)
    }

    fn case_alt_keys_and_repeats(&self) -> Result<(), String> {
        self.set_state(WINDOW_STATE_NORMAL_PLAIN)?;
        self.park_pointer_away()?;
        let vis = self.visible_frame()?;
        self.settings(true, true, false, false, false)?;
        clean_screenshots(&self.ctx.shots);

        // 1. Right Alt + PrtScn.
        self.reset_menu_count();
        let (right_clip, _) = self.capture_window(true)?;
        if right_clip.size != vis.size() {
            drop_saved_files(self.ctx);
            return Err(format!(
                "right Alt: size {:?}, want {:?}",
                right_clip.size,
                vis.size()
            ));
        }
        let right_saved = take_saved_file(self.ctx)?;
        if right_saved != right_clip {
            return Err("right Alt: saved file differs from clipboard".to_owned());
        }
        if sys::foreground_window() != self.target {
            return Err("right Alt: focus moved".to_owned());
        }
        self.check_menu_untouched()?;

        // 2. Key held (auto-repeat): one capture, one file.
        self.ctx.ready_to_trigger_window(self.target)?;
        sys::empty_clipboard();
        let seq0 = sys::clipboard_sequence();
        let before = self.ctx.log.mark();
        if !sys::hold_alt_print_screen_repeat(false, 4) {
            return Err("auto-repeat key press was refused".to_owned());
        }
        wait::clipboard_change(seq0, CLIPBOARD_LIMIT)?;
        self.ctx
            .log
            .wait_for_more(ON_CLIPBOARD, &before, wait::LIMIT)?;
        let repeat_saved = take_saved_file(self.ctx)?;
        if repeat_saved.size != vis.size() {
            return Err(format!(
                "key held: size {:?}, want {:?}",
                repeat_saved.size,
                vis.size()
            ));
        }
        // Confirm no delayed second capture arrives.
        no_file_appears(self.ctx)?;
        let logged = self.ctx.log.lines_after(ON_CLIPBOARD, &before).len();
        if logged != 1 {
            return Err(format!("key held: {logged} captures logged, expected 1"));
        }
        self.check_menu_untouched()?;

        // 3. Two distinct PrtScn presses while Alt is held: two captures, two files.
        self.ctx.ready_to_trigger_window(self.target)?;
        clean_screenshots(&self.ctx.shots);
        let before_two = self.ctx.log.mark();
        if !sys::alt(false, true) {
            return Err("could not hold Alt".to_owned());
        }
        std::thread::sleep(sys::DEFAULT_PREFIX_LEAD);
        let two_result = (|| {
            for press in 1..=2 {
                let mark = self.ctx.log.mark();
                let seq = sys::clipboard_sequence();
                if !sys::press_print_screen() {
                    return Err(format!("press {press} of two was refused"));
                }
                wait::clipboard_change(seq, CLIPBOARD_LIMIT)?;
                self.ctx
                    .log
                    .wait_for_more(ON_CLIPBOARD, &mark, wait::LIMIT)?;
                // Brief gap so second auto-save gets a distinct file or numbered suffix cleanly.
                wait::until(wait::LIMIT, "saved file for press", || {
                    list_files(&self.ctx.shots)
                        .iter()
                        .filter(|p| {
                            p.file_name()
                                .is_some_and(|n| is_screenshot_name(&n.to_string_lossy(), "png"))
                        })
                        .count()
                        >= press
                })?;
            }
            Ok(())
        })();
        let _ = sys::alt(false, false);
        two_result?;
        let count_logged = self.ctx.log.lines_after(ON_CLIPBOARD, &before_two).len();
        let pngs: Vec<_> = list_files(&self.ctx.shots)
            .into_iter()
            .filter(|p| {
                p.file_name()
                    .is_some_and(|n| is_screenshot_name(&n.to_string_lossy(), "png"))
            })
            .collect();
        clean_screenshots(&self.ctx.shots);
        if count_logged != 2 || pngs.len() != 2 {
            return Err(format!(
                "two presses: logged {count_logged}, saved {} files (expected 2 each)",
                pngs.len()
            ));
        }
        self.check_menu_untouched()
    }

    fn case_pointer(&self) -> Result<(), String> {
        self.set_state(WINDOW_STATE_NORMAL_PLAIN)?;
        let vis = self.visible_frame()?;
        let client = self.client_frame()?;
        let at = (client.left + 180, client.top + 140);

        // Pointer OFF: client area around `at` has no pointer drawn.
        self.settings(true, false, false, false, false)?;
        if !sys::move_to(at.0, at.1) {
            return Err("could not place pointer inside target window".to_owned());
        }
        let (off_clip, _) = self.capture_window(false)?;
        if off_clip.size != vis.size() {
            return Err(format!(
                "pointer off: size {:?}, want {:?}",
                off_clip.size,
                vis.size()
            ));
        }
        let reach = dip_to_px(40.0, self.ctx.primary().scale_percent) as i32;
        for sy in (at.1 - reach).max(client.top + 2)..(at.1 + reach).min(client.bottom - 2) {
            for sx in (at.0 - reach).max(client.left + 2)..(at.0 + reach).min(client.right - 2) {
                let got = off_clip.pixel((sx - vis.left) as u32, (sy - vis.top) as u32);
                let want = self.ctx.expected(sx, sy);
                if got != Some(want) {
                    return Err(format!(
                        "pointer off: pixel at ({sx},{sy}) differs from pattern (pointer leaked?)"
                    ));
                }
            }
        }

        // Pointer ON: arrow drawn at `at`, and rest of the window matches `off_clip`.
        self.settings(true, false, true, false, false)?;
        if !sys::move_to(at.0, at.1) {
            return Err("could not place pointer inside target window".to_owned());
        }
        let (on_clip, _) = self.capture_window(false)?;
        if on_clip.size != vis.size() {
            return Err(format!(
                "pointer on: size {:?}, want {:?}",
                on_clip.size,
                vis.size()
            ));
        }
        let (hx, hy) = (at.0 - vis.left, at.1 - vis.top);
        let reach_u = reach as u32;
        let (mut drawn, mut tip) = (0u32, false);
        for y in 0..vis.height() {
            for x in 0..vis.width() {
                if on_clip.pixel(x, y) == off_clip.pixel(x, y) {
                    continue;
                }
                let dist = (x as i32).abs_diff(hx).max((y as i32).abs_diff(hy));
                if dist > reach_u {
                    return Err(format!(
                        "pointer on: pixel ({x},{y}) differs away from pointer ({hx},{hy})"
                    ));
                }
                drawn += 1;
                tip |= dist <= 3;
            }
        }
        if drawn < 50 || !tip {
            return Err(format!(
                "pointer on: no pointer drawn at ({hx},{hy}) ({drawn} differing pixels)"
            ));
        }
        Ok(())
    }

    fn case_switch_off(&self) -> Result<(), String> {
        self.set_state(WINDOW_STATE_NORMAL_PLAIN)?;
        self.park_pointer_away()?;
        self.settings(false, true, false, true, false)?;
        clean_screenshots(&self.ctx.shots);
        self.ctx.ready_to_trigger_window(self.target)?;
        sys::empty_clipboard();
        let seq0 = sys::clipboard_sequence();
        let before = self.ctx.log.mark();
        sys::press_alt_print_screen(false, &self.ctx.clock)
            .ok_or("switch-off Alt+PrtScn was refused")?;
        wait::clipboard_change(seq0, CLIPBOARD_LIMIT)?;
        // Windows' own Alt+PrtScn places CF_BITMAP (synthesised as CF_DIB/CF_DIBV5) with no
        // clipboard owner; use `paste_image` so CF_DIB is accepted too.
        let win_bmp = wait_pasted_bitmap(CLIPBOARD_LIMIT)?;
        if win_bmp.size.w == 0 || win_bmp.size.h == 0 {
            return Err("Windows' Alt+PrtScn produced an empty bitmap".to_owned());
        }
        if sys::clipboard_owner_pid() == Some(self.pid) {
            return Err("Facet owned the clipboard when take_window_key was off".to_owned());
        }
        if self.ctx.log.newer_than(ON_CLIPBOARD, &before).is_some() {
            return Err("Facet logged a capture while take_window_key was off".to_owned());
        }
        no_file_appears(self.ctx)
    }

    fn case_hidden_target(&self) -> Result<(), String> {
        self.set_state(WINDOW_STATE_NORMAL_PLAIN)?;
        self.park_pointer_away()?;
        self.settings(true, true, false, true, false)?;
        clean_screenshots(&self.ctx.shots);
        if sys::send_window_cmd(self.target, PATTERN_WINDOW_SET_AFFINITY, 1, 0) != 1 {
            return Err("could not set WDA_EXCLUDEFROMCAPTURE on pattern target".to_owned());
        }
        let check = (|| {
            self.ctx.ready_to_trigger_window(self.target)?;
            sys::empty_clipboard();
            let before = self.ctx.log.mark();
            sys::press_alt_print_screen(false, &self.ctx.clock)
                .ok_or("hidden-target Alt+PrtScn was refused")?;
            self.ctx
                .log
                .wait_for_more(HIDES_FROM_SCREENSHOTS, &before, wait::LIMIT)
                .map_err(|e| format!("Facet did not pass the excluded target to Windows: {e}"))?;
            if self.ctx.log.newer_than(ON_CLIPBOARD, &before).is_some() {
                return Err("Facet captured a window with WDA_EXCLUDEFROMCAPTURE".to_owned());
            }
            no_file_appears(self.ctx)
        })();
        let _ = sys::send_window_cmd(self.target, PATTERN_WINDOW_SET_AFFINITY, 0, 0);
        check
    }

    fn case_timing(&self) -> Result<(), String> {
        self.set_state(WINDOW_STATE_NORMAL_PLAIN)?;
        self.park_pointer_away()?;
        self.settings(true, false, false, false, false)?;
        let vis = self.visible_frame()?;

        // One warm press with the timing settings before measuring 20 presses.
        let (warm, _) = self.capture_window(false)?;
        if warm.size != vis.size() {
            return Err(format!(
                "timing warm-up size {:?}, want {:?}",
                warm.size,
                vis.size()
            ));
        }

        let mut times = Vec::with_capacity(TIMING_RUNS);
        for i in 1..=TIMING_RUNS {
            wait_idle(self.pid);
            self.ctx.ready_to_trigger_window(self.target)?;
            sys::empty_clipboard();
            let seq0 = sys::clipboard_sequence();
            let before = self.ctx.log.mark();
            let t0 = sys::press_alt_print_screen(false, &self.ctx.clock)
                .ok_or_else(|| format!("timing press {i} was refused"))?;
            let end = Instant::now() + CLIPBOARD_LIMIT;
            let mut ready = None;
            while Instant::now() < end {
                if sys::clipboard_sequence() != seq0 && sys::clipboard_has_bitmap() {
                    ready = Some(self.ctx.clock.now());
                    break;
                }
                std::thread::yield_now();
            }
            let t1 = ready.ok_or_else(|| format!("timing press {i}: clipboard did not update"))?;
            self.ctx
                .log
                .wait_for_more(ON_CLIPBOARD, &before, wait::LIMIT)?;
            times.push(self.ctx.clock.ms(t0, t1));
        }

        let last = clipboard_picture(CLIPBOARD_LIMIT)?;
        if last.size != vis.size() {
            return Err(format!(
                "timing final picture size {:?}, want {:?}",
                last.size,
                vis.size()
            ));
        }
        let (med, p95) = median_p95(&times).ok_or("no timing samples")?;
        let (class, pm, sm) = sys::own_priority();
        let note = if is_provisional(class, pm, sm) {
            " provisional"
        } else {
            ""
        };
        println!(
            "     window Alt+PrtScn key_to_clipboard_ms median={med:.2} p95={p95:.2} n={}{note}",
            times.len()
        );
        Ok(())
    }
}

fn wait_pasted_bitmap(limit: Duration) -> Result<Bitmap, String> {
    let end = Instant::now() + limit;
    loop {
        if sys::clipboard_has_bitmap()
            && let Some(b) = snip_output::paste_image()
        {
            return Ok(b);
        }
        if Instant::now() >= end {
            return Err("no bitmap arrived from Windows' Alt+PrtScn".to_owned());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn visible_part(frame: Rect, monitors: impl Iterator<Item = Rect>) -> Option<Rect> {
    monitors
        .filter_map(|screen| frame.intersect(&screen))
        .reduce(|bounds, part| bounds.union(&part))
}

#[test]
fn offscreen_oracle_matches_visible_monitor_union() {
    let primary = Rect {
        left: 0,
        top: 0,
        right: 1920,
        bottom: 1080,
    };
    let right = Rect {
        left: 1920,
        top: 0,
        right: 3840,
        bottom: 1080,
    };
    let frame = Rect {
        left: 1750,
        top: 970,
        right: 2362,
        bottom: 1330,
    };
    assert_eq!(
        visible_part(frame, [primary].into_iter()),
        Some(Rect {
            right: 1920,
            bottom: 1080,
            ..frame
        })
    );
    assert_eq!(
        visible_part(frame, [primary, right].into_iter()),
        Some(Rect {
            bottom: 1080,
            ..frame
        })
    );
    let short = Rect {
        bottom: 900,
        ..right
    };
    assert_eq!(
        visible_part(frame, [primary, short].into_iter()),
        Some(Rect {
            right: 1920,
            bottom: 1080,
            ..frame
        })
    );
    assert_eq!(visible_part(frame, [short].into_iter()), None);
}

#[test]
fn window_mismatch_keeps_unexpected_pixel_private() {
    let frame = Rect {
        left: -8,
        top: 0,
        right: 0,
        bottom: 8,
    };
    let mut reference = Bitmap::new(frame.size());
    reference.bgra.fill(77);
    let mut actual = reference.clone();
    let offset = (3 * 8 + 2) * 4;
    actual.bgra[offset..offset + 8].fill(99);
    let error = WindowRig::check_reference(&actual, &reference, frame, frame).unwrap_err();
    assert!(error == "2 pixels differ from visible frame reference; first at (2,3)");
}
