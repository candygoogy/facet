//! Reading, standalone tool mode preservation, and preview card on-screen checks
//! (`--only reading`) for round 0.9.0 fixes:
//! - Text extractor (`Win+Shift+T`), then a normal screenshot (`Win+Shift+S`): the mode chosen
//!   before is kept, and also after changing the settings file in between (`88049a12`,
//!   `08668a86`).
//! - Standalone colour picker (`Win+Shift+C`), then a normal screenshot (`Win+Shift+S`): picks
//!   exact HEX colour and keeps updated screenshot settings (`88049a12`, `08668a86`, `c79572c0`).
//! - Preview card goes away on time, stays while the pointer is on it (including leave and
//!   re-enter), dismisses on time after leaving, and resets its stay timer when replaced by a
//!   newer capture (`0707d5cb`, `78fd36f2`, `9cb6013d`).

use std::time::{Duration, Instant};

use snip_e2e::{is_provisional, median_p95};
use snip_geometry::Rect;

use super::file::{
    EXTRACTOR_SCAN_DONE, ON_CLIPBOARD, close_all_snip_windows, squeeze, wait_overlay_closed,
};
use super::{
    CARD_AT_REST, CLIPBOARD_LIMIT, Ctx, FRAME, OVERLAY, OVERLAY_SHOWN, centre_of, check_rect,
    clipboard_picture, drag, drop_saved_files, line, rect_of, select_rectangle, sys, text,
    trigger_and_wait_for_overlay, wait, wait_idle,
};

const PREVIEW_CLASS: &str = "snip.preview";
const PICKER_COPIED: &[&str] = &["colour picker: the value is on the clipboard"];

/// Measured tolerance bounds for preview card dismissal timing:
/// `preview_seconds` configures the stay timer (`stay_ms`). With animations enabled, the card's
/// leave transition adds ~200 ms after the stay timer expires; log/poll observation jitter is
/// under ~100 ms. A dismissal earlier than `stay_ms - 250` indicates premature expiry (e.g. a
/// stale queued timer from an earlier card or hover), and staying past `stay_ms + 2500`
/// indicates a stuck card.
pub(super) fn check_dismiss_duration(elapsed_ms: f64, stay_ms: f64) -> Result<(), String> {
    let min_ms = (stay_ms - 250.0).max(200.0);
    let max_ms = stay_ms + 2500.0;
    if elapsed_ms < min_ms {
        return Err(format!(
            "preview card dismissed too early: {elapsed_ms:.0} ms (stay {stay_ms:.0} ms, \
             min {min_ms:.0} ms)"
        ));
    }
    if elapsed_ms > max_ms {
        return Err(format!(
            "preview card stayed too long: {elapsed_ms:.0} ms (stay {stay_ms:.0} ms, \
             max {max_ms:.0} ms)"
        ));
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Case {
    TextExtractorThenScreenshot,
    ColorPickerThenScreenshot,
    PreviewCardDismissAndHover,
}

pub(super) fn run(ctx: &Ctx, pid: u32, report: &mut impl FnMut(String, Result<(), String>)) {
    let mut pattern = None;

    for (case, name) in [
        (
            Case::TextExtractorThenScreenshot,
            "text extractor then screenshot: prior mode kept, settings change honoured (guards 88049a12, 08668a86)",
        ),
        (
            Case::ColorPickerThenScreenshot,
            "colour picker then screenshot: exact HEX and updated mode kept (guards 88049a12, 08668a86, c79572c0)",
        ),
        (
            Case::PreviewCardDismissAndHover,
            "preview card dismisses on time, stays on hover/re-hover and resets on replacement (guards 0707d5cb, 78fd36f2, 9cb6013d)",
        ),
    ] {
        if case == Case::TextExtractorThenScreenshot {
            pattern = None;
        } else if pattern.is_none() {
            match ctx.start_pattern(&[]) {
                Ok(p) => pattern = Some(p),
                Err(why) => {
                    report(format!("reading, {name}"), Err(why));
                    break;
                }
            }
        }
        let result = match case {
            Case::TextExtractorThenScreenshot => case_text_extractor_then_screenshot(ctx, pid),
            Case::ColorPickerThenScreenshot => case_color_picker_then_screenshot(ctx, pid),
            Case::PreviewCardDismissAndHover => case_preview_card_dismiss_and_hover(ctx, pid),
        };
        if result.is_err() {
            close_all_snip_windows(pid);
            drop_saved_files(ctx);
        }
        report(format!("reading, {name}"), result);
        if ctx.halt.is_set() {
            break;
        }
    }
    drop(pattern);
}

#[allow(clippy::too_many_arguments)]
fn reading_settings(
    ctx: &Ctx,
    pid: u32,
    mode: &str,
    quick_markup: bool,
    preview: bool,
    preview_seconds: u32,
    print_screen_full: bool,
    picker_copy_on_click: bool,
) -> Result<(), String> {
    ctx.apply_settings(format!(
        "{}\
         [shortcuts]\ntake_print_screen = {print_screen_full}\n\
         print_screen_full_screen = {print_screen_full}\n\
         take_window_key = false\ntake_record_key = false\n\
         take_text_key = true\ntake_picker_key = true\n\
         [screenshots]\nmode = \"{mode}\"\nquick_markup = {quick_markup}\n\
         pointer = false\nauto_save = false\nauto_copy_edits = false\n\
         picker_copy_on_click = {picker_copy_on_click}\n\
         folder = '{}'\npreview = {preview}\npreview_seconds = {preview_seconds}\n\
         copied_toast = false\nsound = false\nstart_tool = \"select\"\n\
         rectangle_zones = \"off\"\nzones_hint_shown = 3\nmagnifier_hint_shown = 3\n\
         [text]\nenabled = true\nextractor_auto_copy = false\n",
        snip_e2e::TEST_GENERAL_SETTINGS,
        ctx.shots.display()
    ))?;
    wait_idle(pid);
    Ok(())
}

/// Runs standalone Text extractor (`Win+Shift+T`) over `patch`, optionally copying all text,
/// and closes it with Esc.
fn run_text_extractor(ctx: &Ctx, pid: u32, patch: Rect, verify_copy: bool) -> Result<(), String> {
    wait_idle(pid);
    sys::empty_clipboard();
    let shown_before = ctx.log.mark();
    ctx.ready_to_trigger()?;
    sys::press_win_shift_t(&ctx.clock).ok_or("Win+Shift+T was refused")?;
    wait::overlay(pid, Duration::from_secs(2))?;
    ctx.log
        .wait_for_more(OVERLAY_SHOWN, &shown_before, wait::LIMIT)?;
    let scan_before = ctx.log.mark();
    drag(&line(
        (patch.left, patch.top),
        (patch.right - 1, patch.bottom - 1),
    ))?;
    ctx.log
        .wait_for_more(EXTRACTOR_SCAN_DONE, &scan_before, Duration::from_secs(6))?;
    if verify_copy {
        let seq = sys::clipboard_sequence();
        if !sys::press_ctrl(u16::from(b'C')) {
            return Err("Text extractor Ctrl+C was refused".to_owned());
        }
        wait::clipboard_change(seq, Duration::from_secs(2))?;
        let text = read_clipboard_text(Duration::from_secs(2))?;
        let got = squeeze(&text);
        for want_line in snip_e2e::text_patch::LINES {
            if !got.contains(&squeeze(want_line)) {
                return Err(format!("Text extractor missed the test line {want_line:?}"));
            }
        }
    }
    sys::press_key(0x1B);
    wait_overlay_closed(pid)
}

fn case_text_extractor_then_screenshot(ctx: &Ctx, pid: u32) -> Result<(), String> {
    let patch = text::patch(ctx)?;
    let _text_pat = ctx.start_pattern(&["--text"])?;
    let p = ctx.primary().bounds;

    // 1. Establish FullScreen + Quick markup ON as the current screenshot mode.
    reading_settings(ctx, pid, "full-screen", true, false, 1, false, true)?;
    trigger_and_wait_for_overlay(ctx, pid, true)?;
    sys::press_enter();
    wait_overlay_closed(pid)?;
    let full1 = clipboard_picture(CLIPBOARD_LIMIT)?;
    if full1.size != p.size() {
        return Err(format!(
            "initial full-screen screenshot size {:?}, expected {:?}",
            full1.size,
            p.size()
        ));
    }

    // 2. Run Text extractor, then normal screenshot WITHOUT changing settings:
    //    FullScreen + Quick markup ON must be kept (Enter alone copies the whole monitor).
    run_text_extractor(ctx, pid, patch.patch, true)?;
    wait_idle(pid);
    trigger_and_wait_for_overlay(ctx, pid, true)?;
    let before_copy = ctx.log.mark();
    sys::press_enter();
    wait_overlay_closed(pid).map_err(|_| {
        "after Text extractor, Enter did not confirm: FullScreen+QuickMarkup was lost".to_owned()
    })?;
    ctx.log
        .wait_for_more(ON_CLIPBOARD, &before_copy, wait::LIMIT)?;
    let full2 = clipboard_picture(CLIPBOARD_LIMIT)?;
    if full2.size != p.size() {
        return Err(format!(
            "post-extractor screenshot size {:?}, expected full-screen {:?}",
            full2.size,
            p.size()
        ));
    }

    // 3. Change settings file to Rectangle + Quick markup OFF, run Text extractor again, then
    //    take a normal screenshot. Guards 88049a12 & 08668a86: Text extractor must NOT restore
    //    the earlier FullScreen + Quick markup ON choices over the settings change.
    reading_settings(ctx, pid, "rectangle", false, false, 1, false, true)?;
    run_text_extractor(ctx, pid, patch.patch, false)?;
    wait_idle(pid);
    let sel = Rect {
        left: p.left + 100,
        top: p.top + 100,
        right: p.left + 500,
        bottom: p.top + 400,
    };
    trigger_and_wait_for_overlay(ctx, pid, true)?;
    let before_rect = ctx.log.mark();
    drag(&line((sel.left, sel.top), (sel.right - 1, sel.bottom - 1)))?;
    // With Quick markup OFF and Rectangle mode, releasing the drag closes the overlay at once.
    wait_overlay_closed(pid).map_err(|_| {
        "after settings change + Text extractor, drag did not copy at once (old FullScreen/QuickMarkup restored?)"
            .to_owned()
    })?;
    ctx.log
        .wait_for_more(ON_CLIPBOARD, &before_rect, wait::LIMIT)?;
    let rect_clip = clipboard_picture(CLIPBOARD_LIMIT)?;
    if rect_clip.size != sel.size() {
        return Err(format!(
            "post-settings-change screenshot size {:?}, expected {:?}",
            rect_clip.size,
            sel.size()
        ));
    }
    Ok(())
}

/// Time both outcomes from button down. The picker can release capture in the
/// down handler itself. Observe the clipboard independently so neither a missed
/// capture poll nor the exit fade can inflate the copy time.
fn timed_pick(ctx: &Ctx, pid: u32, x: i32, y: i32) -> Result<(f64, f64), String> {
    let clock = ctx.clock;
    let seq = sys::clipboard_sequence();
    let want = snip_render::format_hex(ctx.expected(x, y));
    std::thread::scope(|scope| {
        let reader = scope.spawn(|| {
            let deadline = Instant::now() + Duration::from_secs(3);
            while sys::clipboard_sequence() == seq {
                if Instant::now() >= deadline {
                    return Err("picker did not change the clipboard".to_owned());
                }
                std::thread::yield_now();
            }
            let text = read_clipboard_text(Duration::from_secs(2))?;
            Ok((clock.now(), text))
        });
        if !sys::move_to(x, y) {
            return Err("could not move onto the picker".to_owned());
        }
        std::thread::sleep(FRAME);
        let target = sys::window_at(x, y);
        if !sys::windows_of(pid, OVERLAY).contains(&target) {
            return Err("picker was not under the pointer".to_owned());
        }
        let down = clock.now();
        super::drag_from(target, &[])?;
        wait_overlay_closed(pid)?;
        let closed = clock.now();
        let (ready, got) = reader.join().map_err(|_| "picker reader panicked")??;
        if ready < down || got != want {
            return Err(format!(
                "colour picker at ({x},{y}) did not copy the expected HEX value"
            ));
        }
        Ok((clock.ms(down, ready), clock.ms(down, closed)))
    })
}

fn case_color_picker_then_screenshot(ctx: &Ctx, pid: u32) -> Result<(), String> {
    let p = ctx.primary().bounds;

    // 1. Establish FullScreen + Quick markup ON, then switch settings to Rectangle + Quick
    //    markup OFF before opening the standalone Colour picker. Start with copy
    //    on click off so this is a real settings change even if the previous
    //    extractor incorrectly put FullScreen + Quick markup back.
    reading_settings(ctx, pid, "full-screen", true, false, 1, false, false)?;
    trigger_and_wait_for_overlay(ctx, pid, true)?;
    sys::press_enter();
    wait_overlay_closed(pid)?;
    let _ = clipboard_picture(CLIPBOARD_LIMIT)?;

    reading_settings(ctx, pid, "rectangle", false, false, 1, false, true)?;

    // 2. Three standalone Colour picker runs (`Win+Shift+C`), verifying exact HEX and timing.
    let points = [
        (p.left + 300, p.top + 200),
        (p.left + 640, p.top + 360),
        (p.left + 980, p.top + 520),
    ];
    let mut open_times = Vec::with_capacity(points.len());
    let mut pick_times = Vec::with_capacity(points.len());
    let mut close_times = Vec::with_capacity(points.len());

    for (x, y) in points {
        wait_idle(pid);
        sys::empty_clipboard();
        let shown_before = ctx.log.mark();
        ctx.ready_to_trigger()?;
        let t0 = sys::press_win_shift_c(&ctx.clock).ok_or("Win+Shift+C was refused")?;
        wait::overlay(pid, Duration::from_secs(2))?;
        ctx.log
            .wait_for_more(OVERLAY_SHOWN, &shown_before, wait::LIMIT)?;
        open_times.push(ctx.clock.ms(t0, ctx.clock.now()));

        let pick_before = ctx.log.mark();
        let (copy_ms, close_ms) = timed_pick(ctx, pid, x, y)?;
        pick_times.push(copy_ms);
        close_times.push(close_ms);
        ctx.log
            .wait_for_more(PICKER_COPIED, &pick_before, wait::LIMIT)?;
    }

    let (open_med, _) = median_p95(&open_times).ok_or("no picker open times")?;
    let (pick_med, _) = median_p95(&pick_times).ok_or("no picker copy times")?;
    let (close_med, _) = median_p95(&close_times).ok_or("no picker close times")?;
    let (class, pm, sm) = sys::own_priority();
    let note = if is_provisional(class, pm, sm) {
        " provisional"
    } else {
        ""
    };
    println!(
        "     reading color_picker open_ms median={open_med:.2} \
         pick_to_clipboard_ms median={pick_med:.2} pick_to_close_ms median={close_med:.2} n={}{note}",
        points.len()
    );
    // 3. Normal screenshot right after Colour picker must use the updated Rectangle + Quick
    //    markup OFF settings and copy the exact 400 x 300 pattern.
    wait_idle(pid);
    let sel = select_rectangle(ctx, pid)?;
    wait_overlay_closed(pid).map_err(|_| {
        "after Colour picker, Rectangle drag did not copy at once (old settings restored?)"
            .to_owned()
    })?;
    let clip = clipboard_picture(CLIPBOARD_LIMIT)?;
    check_rect(ctx, &clip, sel).map_err(|e| format!("screenshot after colour picker: {e}"))
}

fn wait_for_preview_card(ctx: &Ctx, pid: u32, cards_before: &wait::Mark) -> Result<isize, String> {
    let mut card = 0isize;
    wait::until(CLIPBOARD_LIMIT, "the preview card", || {
        card = sys::windows_of(pid, PREVIEW_CLASS)
            .into_iter()
            .find(|&h| sys::is_visible(h))
            .unwrap_or(0);
        card != 0
    })?;
    if snip_win::animations_enabled() {
        ctx.log
            .wait_for_more(CARD_AT_REST, cards_before, wait::LIMIT)?;
    }
    Ok(card)
}

/// Continuously watches `snip.preview` for `duration`, failing immediately if the card
/// disappears before the duration has elapsed.
fn assert_card_stays_visible(pid: u32, duration: Duration, why: &str) -> Result<(), String> {
    let end = Instant::now() + duration;
    while Instant::now() < end {
        if !sys::any_visible(pid, PREVIEW_CLASS) {
            return Err(format!("preview card vanished early while {why}"));
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    if !sys::any_visible(pid, PREVIEW_CLASS) {
        return Err(format!("preview card vanished at end of {why}"));
    }
    Ok(())
}

fn case_preview_card_dismiss_and_hover(ctx: &Ctx, pid: u32) -> Result<(), String> {
    let p = ctx.primary().bounds;
    let away = (p.left + 100, p.top + 100);

    // 1. Preview card dismisses on time (3 runs -> median), pointer parked away from card.
    reading_settings(ctx, pid, "rectangle", false, true, 1, false, true)?;
    let mut dismiss_ms = Vec::with_capacity(3);
    for run in 1..=3 {
        wait_idle(pid);
        let cards_before = ctx.log.mark();
        let _ = select_rectangle(ctx, pid)?;
        let _ = sys::mouse_move_to(away.0, away.1);
        let _card = wait_for_preview_card(ctx, pid, &cards_before)?;
        let t_rest = Instant::now();
        wait::window(pid, PREVIEW_CLASS, false, Duration::from_secs(4))
            .map_err(|e| format!("preview dismiss run {run}: {e}"))?;
        let elapsed = t_rest.elapsed().as_secs_f64() * 1000.0;
        check_dismiss_duration(elapsed, 1000.0)
            .map_err(|e| format!("preview dismiss run {run}: {e}"))?;
        dismiss_ms.push(elapsed);
    }

    // 2. Preview card stays while hovered, survives leave + re-enter (`78fd36f2`), and
    //    dismisses on time once the pointer leaves (`0707d5cb`, `9cb6013d`).
    wait_idle(pid);
    let cards_before = ctx.log.mark();
    let _ = select_rectangle(ctx, pid)?;
    let card = wait_for_preview_card(ctx, pid, &cards_before)?;
    let card_rect = rect_of(sys::window_rect(card).ok_or("preview card has no rect")?);
    let (cx, cy) = centre_of(card_rect);

    // Move onto card using hardware-style absolute move so WM_MOUSEMOVE / TrackMouseEvent fire.
    if !sys::mouse_move_to(cx, cy) {
        return Err("could not move pointer onto preview card".to_owned());
    }
    assert_card_stays_visible(pid, Duration::from_millis(1800), "pointer hovered on card")?;

    // Leave briefly (300 ms, starting a fresh 1 s stay timer), then re-enter before it fires
    // and hold another 1.5 s: any stale queued timer from the first leave must be ignored.
    if !sys::mouse_move_to(away.0, away.1) {
        return Err("could not move pointer off preview card".to_owned());
    }
    assert_card_stays_visible(
        pid,
        Duration::from_millis(300),
        "briefly off card before re-hover",
    )?;
    if !sys::mouse_move_to(cx, cy) {
        return Err("could not move pointer back onto preview card".to_owned());
    }
    assert_card_stays_visible(
        pid,
        Duration::from_millis(1500),
        "re-hovered on card after brief leave",
    )?;

    // Finally leave and verify the card dismisses on time.
    if !sys::mouse_move_to(away.0, away.1) {
        return Err("could not move pointer off preview card after re-hover".to_owned());
    }
    let t_leave = Instant::now();
    wait::window(pid, PREVIEW_CLASS, false, Duration::from_secs(4))
        .map_err(|e| format!("preview card did not dismiss after pointer left: {e}"))?;
    let after_leave_ms = t_leave.elapsed().as_secs_f64() * 1000.0;
    check_dismiss_duration(after_leave_ms, 1000.0)
        .map_err(|e| format!("after pointer left preview card: {e}"))?;

    // 3. Replacement card resets the stay timer (`78fd36f2`): card #1's timer cannot dismiss
    //    card #2 early.
    reading_settings(ctx, pid, "rectangle", false, true, 2, true, true)?;
    wait_idle(pid);
    let _ = sys::mouse_move_to(away.0, away.1);
    let cards1 = ctx.log.mark();
    ctx.ready_to_trigger()?;
    if !sys::press_print_screen() {
        return Err("first PrtScn for replacement card was refused".to_owned());
    }
    let _card1 = wait_for_preview_card(ctx, pid, &cards1)?;
    assert_card_stays_visible(
        pid,
        Duration::from_millis(1000),
        "first card before replacement",
    )?;

    // Trigger second capture halfway through card #1's 2 s stay so it replaces card #1 in place.
    let before2 = ctx.log.mark();
    ctx.ready_to_trigger()?;
    if !sys::press_print_screen() {
        return Err("second PrtScn for replacement card was refused".to_owned());
    }
    ctx.log
        .wait_for_more(ON_CLIPBOARD, &before2, CLIPBOARD_LIMIT)?;
    let t_replace = Instant::now();
    // 1.4 s after replacement is >= 2.4 s after card #1 settled: strictly past card #1's 2 s stay.
    assert_card_stays_visible(
        pid,
        Duration::from_millis(1400),
        "replacement card past first card's stay deadline",
    )?;
    wait::window(pid, PREVIEW_CLASS, false, Duration::from_secs(4))
        .map_err(|e| format!("replacement preview card did not dismiss: {e}"))?;
    let replace_ms = t_replace.elapsed().as_secs_f64() * 1000.0;
    check_dismiss_duration(replace_ms, 2000.0)
        .map_err(|e| format!("replacement preview card: {e}"))?;

    let (med, _) = median_p95(&dismiss_ms).ok_or("no dismiss samples")?;
    println!(
        "     reading preview_dismiss_ms median={med:.0} after_leave_ms={after_leave_ms:.0} \
         replacement_ms={replace_ms:.0} n={}",
        dismiss_ms.len()
    );
    Ok(())
}

fn read_clipboard_text(limit: Duration) -> Result<String, String> {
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
    fn dismiss_duration_rejects_early_and_stuck_cards() {
        assert!(check_dismiss_duration(1180.0, 1000.0).is_ok());
        assert!(check_dismiss_duration(2150.0, 2000.0).is_ok());
        assert!(check_dismiss_duration(400.0, 1000.0).is_err());
        assert!(check_dismiss_duration(1200.0, 2000.0).is_err());
        assert!(check_dismiss_duration(3600.0, 1000.0).is_err());
    }
}
