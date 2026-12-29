//! Pin on-screen checks (`--only pin`) for round 0.9.0 fixes:
//! - A pin with a mark (`400 x 300` + pen stroke), a cropped pin from the editor (`300 x 220`),
//!   and a tall pin (`1200 x 20000`, scaled down past `MAX_BITMAP_SIDE = 16384`) all show the
//!   right pixels on screen and copy exact pixels (`Ctrl+C`). The marked and tall pins also
//!   save exact PNGs (`Ctrl+S`) and complete a cancelled drag (`dc4f5813`, `49deef0f`, `45aa3dc8`).
//! - Ten pins opened and closed return their memory after idle trim, and closing the last pin
//!   after an earlier idle trim rearms a fresh idle trim (`883164d6`).

use std::time::{Duration, Instant};

use snip_e2e::dda::Duplication;
use snip_e2e::is_provisional;
use snip_geometry::{Bitmap, Rect, Size};
use snip_render::ControlId;

use super::editor::{
    check_bitmaps_equal, confirm_save_as_dialog, editor_row_with, open_picture_in_editor,
    tall_pixel,
};
use super::file::{close_all_snip_windows, wait_overlay_closed};
use super::{
    CLIPBOARD_LIMIT, Ctx, centre_of, check_rect, clean_screenshots, click, click_card,
    clipboard_picture, close_editor, decode_png, drag, drop_saved_files, editor_picture, has_line,
    hover_card, line, reach_editor, rect_of, row_button, select_rectangle, sys, toolbar_button,
    trigger_and_wait_for_overlay, wait, wait_for_editor, wait_idle,
};

const PIN_CLASS: &str = "snip.pin";
const PIN_SHOWN: &[&str] = &["pin: shown"];
const PIN_CLOSED: &[&str] = &["pin: closed"];
const PIN_SAVED: &[&str] = &["pin: saved"];
const PIN_DRAG_STARTED: &str = "pin: dragged out";
const EDITOR_PINNED: &[&str] = &["editor: pinned"];
const EDITOR_PINNED_SCALED: &[&str] = &["editor: pinned, scaled down"];
const LARGE_PIN_SCALED: &[&str] = &["editor: large picture scaled down to pin"];
const IDLE_TRIM: &[&str] = &["renderer: idle memory given back"];
const DRIVER_TRIM: &[&str] = &["renderer: returned late driver allocations"];

/// Tall pin source dimensions (`> MAX_BITMAP_SIDE = 16384`), invoking `fit_bitmap_side` and
/// `snip_render::thumbnail`'s SSSE3 pixel-pair averaging (`49deef0f`).
const TALL_PIN_W: u32 = 1200;
const TALL_PIN_H: u32 = 20_000;
const MAX_BITMAP_SIDE: u32 = 16_384;

/// Distinct solid BGRA band colours on the left half of the tall pin so on-screen DWM pixels
/// are exact even when zoomed out to fit the work area.
const BAND_TOP: [u8; 4] = [0xE0, 0x40, 0x20, 255];
const BAND_MID: [u8; 4] = [0x30, 0xD0, 0x50, 255];
const BAND_BOT: [u8; 4] = [0x20, 0x70, 0xE8, 255];

/// Expected band colour for row `y` of a picture of height `h`.
pub(super) fn tall_pin_band_color(y: u32, h: u32) -> [u8; 4] {
    let third = h / 3;
    if y < third {
        BAND_TOP
    } else if y < third * 2 {
        BAND_MID
    } else {
        BAND_BOT
    }
}

/// Builds a `w x h` tall pin bitmap whose left half holds three solid colour bands (for
/// exact zoomed-out on-screen checks) and whose right half holds high-entropy `tall_pixel`
/// values (exercising `49deef0f`'s adjacent pixel-pair averaging across non-constant pixels).
pub(super) fn tall_pin_bitmap(w: u32, h: u32) -> Bitmap {
    let mut bgra = Vec::with_capacity(w as usize * h as usize * 4);
    let split = w / 2;
    for y in 0..h {
        let band = tall_pin_band_color(y, h);
        for x in 0..w {
            let px = if x < split { band } else { tall_pixel(x, y) };
            bgra.extend_from_slice(&px);
        }
    }
    Bitmap {
        size: Size { w, h },
        bgra,
    }
}

/// Checks that closing ten pins and completing both idle trims returns private memory.
pub(super) fn check_pin_memory_return(with_10_mb: f64, after_close_mb: f64) -> Result<f64, String> {
    let returned = with_10_mb - after_close_mb;
    if returned <= 0.0 {
        return Err(format!(
            "closing 10 pins did not return private memory (with 10: {with_10_mb:.1} MB, \
             after close+trim: {after_close_mb:.1} MB)"
        ));
    }
    Ok(returned)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Case {
    MarkedPinActions,
    CroppedPin,
    TallPin,
    TenPinsMemoryAndLastClose,
}

pub(super) fn run(ctx: &Ctx, pid: u32, report: &mut impl FnMut(String, Result<(), String>)) {
    let pattern = match ctx.start_pattern(&[]) {
        Ok(p) => p,
        Err(why) => {
            drop_saved_files(ctx);
            return report("pin, setup".to_owned(), Err(why));
        }
    };

    for (case, name) in [
        (
            Case::MarkedPinActions,
            "marked pin: right shown pixels, copy, save and drag-ready (guards dc4f5813, 49deef0f, 45aa3dc8)",
        ),
        (
            Case::CroppedPin,
            "cropped pin from editor: right shown and copied pixels (guards dc4f5813)",
        ),
        (
            Case::TallPin,
            "tall pin (>16384 px): right scaled bands, exact copy/save and drag-ready (guards 49deef0f, dc4f5813)",
        ),
        (
            Case::TenPinsMemoryAndLastClose,
            "ten pins opened and closed return memory; closing last rearms trim (guards 883164d6)",
        ),
    ] {
        let result = match case {
            Case::MarkedPinActions => case_marked_pin_actions(ctx, pid),
            Case::CroppedPin => case_cropped_pin(ctx, pid),
            Case::TallPin => case_tall_pin(ctx, pid),
            Case::TenPinsMemoryAndLastClose => case_ten_pins_memory(ctx, pid),
        };
        if result.is_err() && !ctx.halt.is_set() {
            close_all_pins(pid);
            close_all_snip_windows(pid);
            drop_saved_files(ctx);
        }
        report(format!("pin, {name}"), result);
        if ctx.halt.is_set() {
            break;
        }
    }
    drop(pattern);
}

fn pin_settings(ctx: &Ctx, pid: u32, quick_markup: bool, preview: bool) -> Result<(), String> {
    ctx.apply_settings(format!(
        "{}\
         [shortcuts]\ntake_print_screen = false\nprint_screen_full_screen = false\n\
         take_window_key = false\ntake_record_key = false\n\
         [screenshots]\nmode = \"rectangle\"\nquick_markup = {quick_markup}\n\
         pointer = false\nauto_save = false\nauto_copy_edits = false\n\
         folder = '{}'\npreview = {preview}\npreview_seconds = 3\n\
         copied_toast = false\nsound = false\nstart_tool = \"select\"\n\
         pins = true\npin_hint_shown = 3\nrectangle_zones = \"off\"\n\
         zones_hint_shown = 3\nmagnifier_hint_shown = 3\n\
         [text]\nenabled = true\n",
        snip_e2e::TEST_GENERAL_SETTINGS,
        ctx.shots.display()
    ))?;
    wait_idle(pid);
    Ok(())
}

fn visible_pins(pid: u32) -> Vec<isize> {
    sys::windows_of(pid, PIN_CLASS)
        .into_iter()
        .filter(|&h| sys::is_visible(h))
        .collect()
}

fn close_pin(ctx: &Ctx, pin_h: isize) -> Result<(), String> {
    if ctx.halt.is_set() {
        return Err(ctx.halt.why());
    }
    let before = ctx.log.mark();
    if !sys::close_window(pin_h) {
        return Err("could not post WM_CLOSE to pin".to_owned());
    }
    ctx.log.wait_for_more(PIN_CLOSED, &before, wait::LIMIT)?;
    wait::until(wait::LIMIT, "pin window hidden", || !sys::is_visible(pin_h))
}

fn close_all_pins(pid: u32) {
    for h in visible_pins(pid) {
        let _ = sys::close_window(h);
    }
    let _ = sys::wait_for(Duration::from_secs(3), || visible_pins(pid).is_empty());
}

fn park_away_from(ctx: &Ctx, avoid: Rect) -> Result<(), String> {
    let p = ctx.primary().bounds;
    let candidates = [
        (p.left + 20, p.top + 20),
        (p.right - 20, p.top + 20),
        (p.left + 20, p.bottom - 20),
    ];
    let (x, y) = candidates
        .into_iter()
        .find(|&(x, y)| x < avoid.left || x >= avoid.right || y < avoid.top || y >= avoid.bottom)
        .unwrap_or((p.left + 20, p.top + 20));
    if !sys::move_to(x, y) {
        return Err("could not park pointer away from pin".to_owned());
    }
    Ok(())
}

/// A visible test window must still be on this desktop. IsWindowVisible alone
/// also accepts minimized and DWM-cloaked windows.
fn drawn(h: isize) -> bool {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
    use windows::Win32::UI::WindowsAndMessaging::IsIconic;

    let hwnd = HWND(h as *mut _);
    let mut cloaked = 0u32;
    // SAFETY: plain queries. DWMWA_CLOAKED writes one DWORD to the live local.
    // A vanished window or a failed query must stop the capture.
    sys::is_visible(h)
        && unsafe {
            !IsIconic(hwnd).as_bool()
                && DwmGetWindowAttribute(
                    hwnd,
                    DWMWA_CLOAKED,
                    (&raw mut cloaked).cast(),
                    size_of::<u32>() as u32,
                )
                .is_ok()
                && cloaked == 0
        }
}

/// A point hit-test misses non-activating and click-through windows. Walk
/// from the top to this exact pin, allowing only its own transparent chrome.
fn uncovered(pid: u32, pin: isize, rect: Rect) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{GW_HWNDNEXT, GetTopWindow, GetWindow};

    let chrome = sys::windows_of(pid, "snip.pinchrome");
    // SAFETY: read-only z-order queries. Stop on failure or a changing list.
    let Ok(mut window) = (unsafe { GetTopWindow(None) }) else {
        return false;
    };
    for _ in 0..512 {
        let h = window.0 as isize;
        if h == pin {
            return true;
        }
        if sys::is_visible(h) && !chrome.contains(&h) {
            let Some(other) = sys::window_rect(h) else {
                return false;
            };
            if rect.intersect(&rect_of(other)).is_some() {
                return false;
            }
        }
        // SAFETY: a plain query on the handle just returned by Windows.
        let Ok(next) = (unsafe { GetWindow(window, GW_HWNDNEXT) }) else {
            return false;
        };
        window = next;
    }
    false
}

/// What keeps `pin` from being the shown, uncovered test pin, if anything does.
fn pin_problem(ctx: &Ctx, pid: u32, pin: isize, rect: Rect, focused: bool) -> Option<&'static str> {
    let pattern_pid = ctx.pattern_pid.get();
    let front = sys::foreground_window();
    let (x, y) = centre_of(rect);
    if pid == 0 || pid != ctx.snip_pid.get() {
        return Some("another Core");
    }
    let Some(pattern) = ctx
        .covering_pattern()
        .filter(|&p| pattern_pid != 0 && drawn(p))
    else {
        return Some("the test pattern doesn't cover the screens");
    };
    if front != pin
        && (focused
            || (front != pattern
                && !sys::windows_of(pattern_pid, super::PATTERN_FOCUS_CLASS).contains(&front)))
    {
        return Some("another window is in front");
    }
    if !sys::windows_of(pid, PIN_CLASS).contains(&pin) || !drawn(pin) {
        return Some("the pin isn't shown");
    }
    if sys::window_rect(pin).map(rect_of) != Some(rect) {
        return Some("the pin moved");
    }
    if !uncovered(pid, pin, rect) || sys::window_at(x, y) != pin {
        return Some("a window covers the pin");
    }
    (sys::foreground_window() != front).then_some("the window in front changed")
}

fn guard_pin(ctx: &Ctx, pid: u32, pin: isize, rect: Rect, focused: bool) -> Result<(), String> {
    if ctx.halt.is_set() {
        return Err(ctx.halt.why());
    }
    let problem = pin_problem(ctx, pid, pin, rect, focused);
    if problem.is_none() && !ctx.halt.is_set() {
        return Ok(());
    }
    if let Some(problem) = problem {
        ctx.halt.stop(format!("{problem}. Pin check stopped"));
    }
    Err(ctx.halt.why())
}

/// Waits for the windows to settle after an editor or the capture screen closed: Windows
/// then puts whatever comes next in front, for which the pattern's focus window is asked
/// back. What is still wrong at the limit is for [`guard_pin`] to stop on.
fn settle_pin(ctx: &Ctx, pid: u32, pin: isize, rect: Rect) {
    let mut asked = Instant::now();
    let _ = sys::wait_for(wait::LIMIT, || {
        if ctx.halt.is_set() || pin_problem(ctx, pid, pin, rect, false).is_none() {
            return true;
        }
        if asked.elapsed() >= Duration::from_millis(500) {
            asked = Instant::now();
            if let Some(&focus) =
                sys::windows_of(ctx.pattern_pid.get(), super::PATTERN_FOCUS_CLASS).first()
            {
                let _ = sys::take_foreground_attached(focus);
            }
        }
        false
    });
}

/// Activate and copy the verified pin before comparing it with the compositor.
/// This lets us verify every marked and cropped pixel without returning a screen image.
fn copy_pin(
    ctx: &Ctx,
    pid: u32,
    pin: isize,
    rect: Rect,
    limit: Duration,
) -> Result<Bitmap, String> {
    settle_pin(ctx, pid, pin, rect);
    guard_pin(ctx, pid, pin, rect, false)?;
    focus_pin(pin)?;
    park_away_from(ctx, rect)?;
    guard_pin(ctx, pid, pin, rect, true)?;
    sys::empty_clipboard();
    let seq = sys::clipboard_sequence();
    if !sys::press_ctrl(u16::from(b'C')) {
        return Err("Ctrl+C on pin was refused".to_owned());
    }
    wait::clipboard_change(seq, limit)?;
    clipboard_picture(limit)
}

/// Two matching compositor frames must both belong to the same test. A
/// timeout, interruption or bad picture never supplies pixels to the caller.
fn capture_pin_settled(
    ctx: &Ctx,
    pid: u32,
    pin: isize,
    rect: Rect,
    settled: impl FnMut(&Bitmap) -> bool,
) -> Result<(), String> {
    let deadline = Instant::now() + Duration::from_secs(3);
    let check = || guard_pin(ctx, pid, pin, rect, true);
    wait_for_pin_pixels(
        check,
        || {
            let _ = snip_win::wait_for_composition();
            Duplication::capture_rect(rect, check)
        },
        settled,
        || Instant::now() >= deadline,
    )
}

fn wait_for_pin_pixels(
    mut guard: impl FnMut() -> Result<(), String>,
    mut read: impl FnMut() -> Result<Bitmap, String>,
    mut settled: impl FnMut(&Bitmap) -> bool,
    expired: impl Fn() -> bool,
) -> Result<(), String> {
    let mut prev = None;
    loop {
        guard()?;
        let frame = read()?;
        guard()?;
        if expired() {
            return Err("timed out waiting for matching pin pixels".to_owned());
        }
        if prev.as_ref() == Some(&frame) && settled(&frame) {
            return Ok(());
        }
        prev = Some(frame);
    }
}

fn focus_pin(pin_h: isize) -> Result<Rect, String> {
    let r = rect_of(sys::window_rect(pin_h).ok_or("pin has no rect")?);
    let (cx, cy) = centre_of(r);
    click_uncaptured_or_focus(pin_h, cx, cy)?;
    Ok(r)
}

fn click_uncaptured_or_focus(pin_h: isize, cx: i32, cy: i32) -> Result<(), String> {
    super::click_uncaptured(cx, cy)?;
    if sys::foreground_window() != pin_h {
        let _ = sys::take_foreground_attached(pin_h);
    }
    wait::until(wait::LIMIT, "pin in foreground", || {
        sys::foreground_window() == pin_h
    })
}

fn wait_for_pin_drag(log: &wait::Log, before: &wait::Mark, limit: Duration) -> Result<(), String> {
    let mut result = Ok(());
    wait::until(limit, "the pin drag to return without a drop", || {
        let mut started = false;
        let mut finished = false;
        for line in log.lines_after(&["pin: "], before) {
            if line.contains("pin: cannot drag it out") {
                result = Err("pin: cannot drag it out".to_owned());
                return true;
            }
            if line.contains("pin: dropped") {
                result = Err("unexpected drop during the pin drag check".to_owned());
                return true;
            }
            if line.contains(PIN_DRAG_STARTED) {
                started = true;
                finished = false;
            } else if started && line.contains("pin: drag finished") {
                finished = true;
            }
        }
        finished
    })?;
    result
}

/// Hold until Core starts the drag, then release over the test surface.
/// The shell can pump messages while dragging, so a ping alone cannot prove it returned.
fn verify_pin_drag_ready(ctx: &Ctx, pin_h: isize) -> Result<(), String> {
    let r = rect_of(sys::window_rect(pin_h).ok_or("pin has no rect for drag")?);
    let (cx, cy) = centre_of(r);
    if !sys::move_to(cx, cy) {
        return Err("could not move pointer onto pin for drag".to_owned());
    }
    let before_drag = ctx.log.mark();
    if !sys::ctrl(true) {
        return Err("could not hold Ctrl for pin drag".to_owned());
    }
    let drag_res = (|| {
        wait::until(wait::LIMIT, "Ctrl held for pin drag", sys::ctrl_held)?;
        if !sys::left_button(true) {
            return Err("could not press left button for pin drag".to_owned());
        }
        let pressed = wait::button_seen(true);
        if let Err(e) = pressed {
            let _ = sys::left_button(false);
            return Err(e);
        }
        // Move past `Drag::slop` to trigger `PinEvent::DragOut` -> `SHDoDragDrop`.
        let _ = sys::move_to(cx + 32, cy + 32);
        let logged = ctx
            .log
            .wait_for_more(&[PIN_DRAG_STARTED], &before_drag, wait::LIMIT);
        let released = sys::left_button(false);
        let up = wait::button_seen(false);
        logged?;
        if !released {
            return Err("could not release the left button for pin drag".to_owned());
        }
        up
    })();
    let _ = sys::ctrl(false);
    drag_res?;
    wait_for_pin_drag(&ctx.log, &before_drag, wait::LIMIT)?;

    // Confirm `SHDoDragDrop` exited cleanly and the pin is still open and responsive.
    sys::ping_window(pin_h, 2000, &ctx.clock)
        .ok_or("pin stopped answering WM_NULL after drag-out cancelled")?;
    if !sys::is_visible(pin_h) {
        return Err("pin closed unexpectedly after cancelled drag-out".to_owned());
    }
    Ok(())
}

fn case_marked_pin_actions(ctx: &Ctx, pid: u32) -> Result<(), String> {
    pin_settings(ctx, pid, true, false)?;
    clean_screenshots(&ctx.shots);
    let m = ctx.primary().clone();
    let p = m.bounds;
    let bounds = Rect {
        left: p.left + 120,
        top: p.top + 120,
        right: p.left + 520,
        bottom: p.top + 420,
    };

    trigger_and_wait_for_overlay(ctx, pid, true)?;
    drag(&line(
        (bounds.left, bounds.top),
        (bounds.right - 1, bounds.bottom - 1),
    ))?;
    let (px, py) =
        toolbar_button(&m, bounds, ControlId::Pen).ok_or("no Pen button on overlay toolbar")?;
    click(px, py)?;
    let stroke_y = bounds.top + 100;
    drag(&line(
        (bounds.left + 50, stroke_y),
        (bounds.left + 350, stroke_y),
    ))?;

    let before_pin = ctx.log.mark();
    if !sys::press_ctrl(u16::from(b'T')) {
        return Err("Ctrl+T on overlay was refused".to_owned());
    }
    wait_overlay_closed(pid)?;
    ctx.log.wait_for_more(PIN_SHOWN, &before_pin, wait::LIMIT)?;
    let mut pin_h = 0isize;
    wait::until(wait::LIMIT, "marked pin visible at selection", || {
        pin_h = visible_pins(pid)
            .into_iter()
            .find(|&h| {
                sys::window_rect(h) == Some([bounds.left, bounds.top, bounds.right, bounds.bottom])
            })
            .unwrap_or(0);
        pin_h != 0
    })?;

    let result = (|| {
        let copied = copy_pin(ctx, pid, pin_h, bounds, CLIPBOARD_LIMIT)?;
        if !has_line(&copied, 96..105, 60, 340) {
            return Err("marked pin is missing the pen stroke".to_owned());
        }
        for y in (0u32..80).chain(120..300) {
            for x in 0u32..400 {
                let want = ctx.expected(bounds.left + x as i32, bounds.top + y as i32);
                if copied.pixel(x, y) != Some(want) {
                    return Err(format!("marked pin pixel mismatch at ({x},{y})"));
                }
            }
        }
        capture_pin_settled(ctx, pid, pin_h, bounds, |frame| frame == &copied)?;

        // 3. Save from pin (`Ctrl+S`): exact bit-for-bit match with copied pixels.
        let save_path = ctx.shots.join("pin-marked.png");
        let before_save = ctx.log.mark();
        if !sys::press_ctrl(u16::from(b'S')) {
            return Err("Ctrl+S on marked pin was refused".to_owned());
        }
        confirm_save_as_dialog(pid, pin_h, &save_path)?;
        ctx.log
            .wait_for_more(PIN_SAVED, &before_save, Duration::from_secs(10))?;
        let saved = decode_png(&save_path)?;
        check_bitmaps_equal("marked pin saved PNG vs copied", &saved, &copied)?;

        // 4. Drag-ready (`Ctrl+drag`).
        verify_pin_drag_ready(ctx, pin_h)
    })();

    let closed = close_pin(ctx, pin_h);
    clean_screenshots(&ctx.shots);
    result.and(closed)
}

fn case_cropped_pin(ctx: &Ctx, pid: u32) -> Result<(), String> {
    pin_settings(ctx, pid, false, true)?;
    let cards = ctx.log.mark();
    let bounds = select_rectangle(ctx, pid)?;
    let card = hover_card(pid)?;
    let clicked = click_card(ctx, card, false, cards)?;
    let (ed_h, _) = wait_for_editor(pid, "Untitled - Facet", clicked)?;

    let mut pin_h = 0isize;
    let editor_res = (|| {
        reach_editor(ctx, ed_h)?;
        let (client, scale, row) = editor_row_with(ctx, ed_h, snip_render::TextTools::Off)?;
        super::click(client.left + 4, client.bottom - 4)?;
        wait::until(wait::LIMIT, "editor in front for crop pin", || {
            sys::foreground_window() == ed_h
        })?;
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

        let before_pin = ctx.log.mark();
        if !sys::press_ctrl(u16::from(b'T')) {
            return Err("Ctrl+T for cropped pin was refused".to_owned());
        }
        ctx.log
            .wait_for_more(EDITOR_PINNED, &before_pin, wait::LIMIT)?;
        ctx.log.wait_for_more(PIN_SHOWN, &before_pin, wait::LIMIT)?;
        wait::until(wait::LIMIT, "cropped pin visible", || {
            pin_h = visible_pins(pid).into_iter().next().unwrap_or(0);
            pin_h != 0
        })?;

        // Undo the crop in the editor and order Ctrl+C before WM_CLOSE so the editor closes
        // cleanly without prompting and without covering the pin.
        sys::empty_clipboard();
        let seq = sys::clipboard_sequence();
        if !sys::press_ctrl(u16::from(b'Z')) || !sys::press_ctrl(u16::from(b'C')) {
            return Err("undo+copy before closing crop editor was refused".to_owned());
        }
        wait::clipboard_change(seq, CLIPBOARD_LIMIT)?;
        let _ = clipboard_picture(CLIPBOARD_LIMIT)?;
        Ok(())
    })();
    let ed_closed = close_editor(pid, ed_h);
    editor_res.and(ed_closed)?;

    let cropped = Rect {
        left: bounds.left,
        top: bounds.top,
        right: bounds.left + 300,
        bottom: bounds.top + 220,
    };
    let pin_res = (|| {
        let pin_rect = rect_of(sys::window_rect(pin_h).ok_or("cropped pin has no rect")?);
        if pin_rect.size() != cropped.size() {
            return Err(format!(
                "cropped pin size {:?}, expected {:?}",
                pin_rect.size(),
                cropped.size()
            ));
        }
        let copied = copy_pin(ctx, pid, pin_h, pin_rect, CLIPBOARD_LIMIT)?;
        check_rect(ctx, &copied, cropped).map_err(|e| format!("cropped pin Ctrl+C: {e}"))?;
        capture_pin_settled(ctx, pid, pin_h, pin_rect, |frame| frame == &copied)
    })();

    let closed = close_pin(ctx, pin_h);
    pin_res.and(closed)
}

fn case_tall_pin(ctx: &Ctx, pid: u32) -> Result<(), String> {
    pin_settings(ctx, pid, false, false)?;
    clean_screenshots(&ctx.shots);

    let src_path = ctx.shots.with_file_name("tall-pin-src.png");
    let src_bmp = tall_pin_bitmap(TALL_PIN_W, TALL_PIN_H);
    let expected = snip_render::thumbnail(
        &src_bmp,
        Size {
            w: MAX_BITMAP_SIDE,
            h: MAX_BITMAP_SIDE,
        },
    );
    let png_bytes = snip_output::encode::encode_png_fast(&src_bmp, || false)
        .ok_or("could not encode tall-pin-src.png")?;
    std::fs::write(&src_path, png_bytes)
        .map_err(|e| format!("write {}: {e}", src_path.display()))?;
    drop(src_bmp);

    let ed_h = open_picture_in_editor(ctx, pid, &src_path)?;
    let mut pin_h = 0isize;
    let mut tall_pin_ms = 0.0f64;
    let open_res = (|| {
        reach_editor(ctx, ed_h)?;
        let client = rect_of(sys::client_rect(ed_h).ok_or("tall pin editor has no client")?);
        super::click(client.left + 4, client.bottom - 4)?;
        wait::until(wait::LIMIT, "tall pin editor in front", || {
            sys::foreground_window() == ed_h
        })?;

        let before_pin = ctx.log.mark();
        let t0 = ctx.clock.now();
        if !sys::press_ctrl(u16::from(b'T')) {
            return Err("Ctrl+T for tall pin was refused".to_owned());
        }
        ctx.log
            .wait_for_more(LARGE_PIN_SCALED, &before_pin, Duration::from_secs(15))?;
        ctx.log
            .wait_for_more(EDITOR_PINNED_SCALED, &before_pin, Duration::from_secs(10))?;
        ctx.log
            .wait_for_more(PIN_SHOWN, &before_pin, Duration::from_secs(10))?;
        wait::until(wait::LIMIT, "tall pin visible", || {
            pin_h = visible_pins(pid).into_iter().next().unwrap_or(0);
            pin_h != 0
        })?;
        let _ = snip_win::wait_for_composition();
        tall_pin_ms = ctx.clock.ms(t0, ctx.clock.now());
        Ok(())
    })();
    let ed_closed = close_editor(pid, ed_h);
    let _ = std::fs::remove_file(&src_path);
    open_res.and(ed_closed)?;

    let pin_res = (|| {
        let pin_rect = rect_of(sys::window_rect(pin_h).ok_or("tall pin has no rect")?);
        if pin_rect.height() < pin_rect.width() * 8 {
            return Err(format!(
                "tall pin rect {pin_rect:?} did not keep tall aspect ratio"
            ));
        }
        let copied = copy_pin(ctx, pid, pin_h, pin_rect, Duration::from_secs(15))?;
        check_bitmaps_equal("tall pin Ctrl+C vs thumbnail", &copied, &expected)?;
        let lx = (pin_rect.width() / 4).max(2);
        let y_top = pin_rect.height() / 6;
        let y_mid = pin_rect.height() / 2;
        let y_bot = pin_rect.height() * 5 / 6;
        capture_pin_settled(ctx, pid, pin_h, pin_rect, |bmp| {
            bmp.pixel(lx, y_top) == Some(BAND_TOP)
                && bmp.pixel(lx, y_mid) == Some(BAND_MID)
                && bmp.pixel(lx, y_bot) == Some(BAND_BOT)
        })?;

        // Save from tall pin (`Ctrl+S`): exact bit-for-bit equality with `snip_render::thumbnail`.
        let save_path = ctx.shots.join("pin-tall.png");
        let before_save = ctx.log.mark();
        if !sys::press_ctrl(u16::from(b'S')) {
            return Err("Ctrl+S on tall pin was refused".to_owned());
        }
        confirm_save_as_dialog(pid, pin_h, &save_path)?;
        ctx.log
            .wait_for_more(PIN_SAVED, &before_save, Duration::from_secs(15))?;
        let saved = decode_png(&save_path)?;
        check_bitmaps_equal("tall pin saved PNG vs thumbnail", &saved, &expected)?;

        // Drag-ready after tall pin creation.
        verify_pin_drag_ready(ctx, pin_h)?;

        let (class, pm, sm) = sys::own_priority();
        let note = if is_provisional(class, pm, sm) {
            " provisional"
        } else {
            ""
        };
        println!("     pin tall_pin_shown_ms={tall_pin_ms:.1} n=1{note}");
        Ok(())
    })();

    let closed = close_pin(ctx, pin_h);
    clean_screenshots(&ctx.shots);
    pin_res.and(closed)
}

fn process_private_mb(pid: u32) -> Result<f64, String> {
    sys::process_figures(pid)
        .map(|(bytes, _)| bytes as f64 / (1024.0 * 1024.0))
        .ok_or_else(|| "could not read Core private memory".to_owned())
}

fn case_ten_pins_memory(ctx: &Ctx, pid: u32) -> Result<(), String> {
    pin_settings(ctx, pid, true, false)?;
    let p = ctx.primary().bounds;
    let w = 1400i32.min(p.width() as i32 - 320);
    let h = 900i32.min(p.height() as i32 - 320);
    let mut pins = Vec::with_capacity(10);

    // 1. Open 10 distinct large pins.
    for i in 0..10i32 {
        let left = p.left + 80 + i * 20;
        let top = p.top + 80 + i * 20;
        let before_pin = ctx.log.mark();
        trigger_and_wait_for_overlay(ctx, pid, true)?;
        drag(&line((left, top), (left + w - 1, top + h - 1)))?;
        if !sys::press_ctrl(u16::from(b'T')) {
            return Err(format!("Ctrl+T for pin {} was refused", i + 1));
        }
        wait_overlay_closed(pid)?;
        ctx.log.wait_for_more(PIN_SHOWN, &before_pin, wait::LIMIT)?;
        wait::until(wait::LIMIT, "new pin visible", || {
            visible_pins(pid).len() >= (i as usize + 1)
        })?;
    }
    pins.extend(visible_pins(pid));
    if pins.len() != 10 {
        return Err(format!("expected 10 visible pins, found {}", pins.len()));
    }

    // 2. Wait for an idle trim WHILE all 10 pins stay open (Core trims 10 s after last draw).
    //    This puts Core in the exact post-trim state where `883164d6` must rearm on pin close.
    let before_open_trim = ctx.log.mark();
    ctx.log
        .wait_for_more(IDLE_TRIM, &before_open_trim, Duration::from_secs(16))?;
    if visible_pins(pid).len() != 10 {
        return Err("pins disappeared before close".to_owned());
    }
    let with_10_mb = process_private_mb(pid)?;

    // 3. Close 9 pins, then close the 10th (last) pin and verify it rearms a fresh idle trim
    //    and late driver trim, returning memory.
    for &pin_h in &pins[..9] {
        let _ = sys::close_window(pin_h);
    }
    wait::until(wait::LIMIT, "9 pins closed, 1 remaining", || {
        visible_pins(pid).len() == 1
    })?;

    let last_pin = pins[9];
    let before_last_close = ctx.log.mark();
    if !sys::close_window(last_pin) {
        return Err("could not close the 10th pin".to_owned());
    }
    ctx.log
        .wait_for_more(PIN_CLOSED, &before_last_close, wait::LIMIT)?;
    wait::until(wait::LIMIT, "last pin hidden", || {
        visible_pins(pid).is_empty()
    })?;

    // Guards 883164d6: without rearming on `PinEvent::Closed`, no idle trim fires here.
    ctx.log
        .wait_for_more(IDLE_TRIM, &before_last_close, Duration::from_secs(16))
        .map_err(|e| format!("closing the last pin did not rearm idle trim: {e}"))?;
    ctx.log
        .wait_for_more(DRIVER_TRIM, &before_last_close, Duration::from_secs(3))?;

    let after_close_mb = process_private_mb(pid)?;
    let returned_mb = check_pin_memory_return(with_10_mb, after_close_mb)?;
    println!(
        "     pin ten_pins_memory with_10_mb={with_10_mb:.1} after_close_mb={after_close_mb:.1} \
         returned_mb={returned_mb:.1}"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pin_drag_needs_a_clean_return_after_this_press() -> std::io::Result<()> {
        use std::fs;
        let dir = std::env::temp_dir().join(format!("facet-pin-drag-{}", std::process::id()));
        fs::create_dir(&dir)?;
        let logs = dir.join("logs");
        fs::create_dir(&logs)?;
        let path = logs.join("facet-2026-12-19_10-00-00.log");
        let log = wait::Log::new(&dir);
        let old = "pin: dragged out\npin: drag finished\n";
        fs::write(&path, old)?;
        let before = log.mark();
        let mut results = Vec::new();
        for tail in [
            "",
            "pin: drag finished",
            "pin: cannot drag it out: test error\n",
            "pin: dropped\n",
            "pin: drag finished\n",
            "pin: drag finished\npin: dragged out\npin: cannot drag it out\n",
        ] {
            fs::write(&path, format!("{old}pin: dragged out\n{tail}"))?;
            results.push(wait_for_pin_drag(&log, &before, Duration::ZERO));
        }
        fs::remove_file(path)?;
        fs::remove_dir(logs)?;
        fs::remove_dir(dir)?;
        assert!(
            results[2]
                .as_ref()
                .is_err_and(|why| why.contains("cannot drag"))
        );
        assert!(results[0].is_err() && results[1].is_err() && results[3].is_err());
        assert_eq!(results[4], Ok(()));
        assert!(results[5].is_err());
        Ok(())
    }

    #[test]
    fn a_lost_pin_guard_stops_before_reading_or_using_the_next_frame() {
        use std::cell::Cell;
        for lost_at in 0usize..4 {
            let polls = Cell::new(0);
            let reads = Cell::new(0);
            let result = wait_for_pin_pixels(
                || {
                    let n = polls.replace(polls.get() + 1);
                    (n < lost_at)
                        .then_some(())
                        .ok_or_else(|| "interrupted".to_owned())
                },
                || {
                    reads.set(reads.get() + 1);
                    Ok(tall_pin_bitmap(2, 3))
                },
                |_| true,
                || reads.get() >= 3,
            );
            assert_eq!(result.unwrap_err(), "interrupted");
            assert_eq!(reads.get(), lost_at.div_ceil(2));
        }
    }

    #[test]
    fn a_pin_timeout_cannot_release_an_unverified_frame() {
        let result =
            wait_for_pin_pixels(|| Ok(()), || Ok(tall_pin_bitmap(2, 3)), |_| false, || true);
        assert!(result.is_err());
    }

    #[test]
    fn only_a_matching_stable_pair_can_pass_the_pin_check() {
        let mut frames = [2, 2, 3, 3].into_iter();
        let mut accepted = Vec::new();
        let result = wait_for_pin_pixels(
            || Ok(()),
            || Ok(tall_pin_bitmap(2, frames.next().expect("too many reads"))),
            |frame| {
                accepted.push(frame.size.h);
                frame.size.h == 3
            },
            || false,
        );
        assert_eq!(result, Ok(()));
        assert_eq!(accepted, [2, 3]);
    }

    #[test]
    fn tall_pin_bitmap_has_three_solid_bands_on_left_and_varying_right() {
        let bmp = tall_pin_bitmap(20, 30);
        assert_eq!(bmp.pixel(2, 2), Some(BAND_TOP));
        assert_eq!(bmp.pixel(2, 15), Some(BAND_MID));
        assert_eq!(bmp.pixel(2, 27), Some(BAND_BOT));
        assert_eq!(bmp.pixel(15, 5), Some(tall_pixel(15, 5)));
        assert_ne!(bmp.pixel(15, 5), bmp.pixel(16, 5));
    }

    #[test]
    fn pin_memory_return_requires_positive_drop() {
        assert_eq!(check_pin_memory_return(220.0, 140.0), Ok(80.0));
        assert!(check_pin_memory_return(140.0, 140.0).is_err());
        assert!(check_pin_memory_return(140.0, 155.0).is_err());
    }
}
