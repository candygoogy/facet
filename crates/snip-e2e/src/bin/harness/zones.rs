//! Rectangle shortcuts over a real child window of the pattern. All observations
//! come from the test process, the clipboard or the run's private folder.

use snip_geometry::Rect;
use snip_ipc::{Reply, Request};
use snip_settings::Shortcut;
use snip_win::{HotKeys, Trigger, overlay_probe as q};

use super::{
    CLIPBOARD_LIMIT, Ctx, OVERLAY, check_rect, clipboard_picture, no_file_appears, sys,
    take_saved_file, trigger_at, wait,
};

const PIN: &str = "snip.pin";
const DIALOG: &str = "#32770";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Case {
    Copy,
    QuickOff,
    Combined,
    Parent,
    SaveAs,
    Pin,
    Moved,
    Drag,
    Enter,
    Space,
    Fade,
    Click,
    Settings,
}

struct Pattern<'a> {
    ctx: &'a Ctx,
    _process: super::Proc,
    pid: u32,
    window: isize,
    parent: Rect,
    child: Rect,
}

fn setup(ctx: &Ctx, pid: u32) -> Result<Pattern<'_>, String> {
    let pattern = ctx.start_pattern(&["--zones"])?;
    let window = visible(pattern.pid(), "snip-e2e-pattern-part").ok_or("no pattern parent")?;
    let [left, top, right, bottom] = sys::window_rect(window).ok_or("no pattern bounds")?;
    let parent = Rect {
        left,
        top,
        right,
        bottom,
    };
    Ok(Pattern {
        ctx,
        _process: pattern,
        pid,
        window,
        parent,
        child: snip_e2e::centred_half(parent),
    })
}

pub(super) fn run(
    ctx: &Ctx,
    pid: u32,
    report: &mut impl FnMut(String, Result<(), String>),
) -> Result<(), String> {
    let p = match setup(ctx, pid) {
        Ok(p) => p,
        Err(why) => {
            report("zones, setup".to_owned(), Err(why));
            return Ok(());
        }
    };
    for (case, name) in [
        (Case::Copy, "Ctrl+C, Quick markup on"),
        (Case::QuickOff, "Ctrl+C, Quick markup off"),
        (Case::Combined, "Ctrl+C, combined overlay"),
        (Case::Parent, "wheel up, Ctrl+C copies the parent"),
        (Case::SaveAs, "Ctrl+S, Cancel keeps the copy alone"),
        (
            Case::Pin,
            "Ctrl+T pins in place and leaves the clipboard alone",
        ),
        (Case::Moved, "one pixel with Ctrl cancels copy"),
        (Case::Drag, "Ctrl+drag places a manual rectangle"),
        (Case::Enter, "Enter starts keyboard selection"),
        (
            Case::Space,
            "Space lights, mutes, restores and resets on reopen",
        ),
        (Case::Fade, "breadcrumb fades without painting marks"),
        (
            Case::Click,
            "wheel then click closes with the breadcrumb gone",
        ),
        (
            Case::Settings,
            "hotkey change after copy reaches the next Status",
        ),
    ] {
        let result = p.run_case(case);
        let failed = result.is_err();
        report(format!("zones, {name}"), result);
        if failed {
            // Never type into a modal dialog left behind by a failed case.
            for class in [DIALOG, OVERLAY, PIN] {
                if let Some(h) = visible(pid, class) {
                    sys::close_window(h);
                    wait::window(pid, class, false, wait::LIMIT)?;
                }
            }
            if ctx.halt.is_set() {
                return Err(ctx.halt.why());
            }
        }
    }
    Ok(())
}

fn visible(pid: u32, class: &str) -> Option<isize> {
    sys::windows_of(pid, class)
        .into_iter()
        .find(|&h| sys::is_visible(h))
}

fn centre(r: Rect) -> (i32, i32) {
    ((r.left + r.right) / 2, (r.top + r.bottom) / 2)
}

fn sent(ok: bool) -> Result<(), String> {
    ok.then_some(())
        .ok_or_else(|| "input was refused".to_owned())
}

fn until(h: isize, question: usize, expected: usize, what: &str) -> Result<(), String> {
    let mut last = 0;
    wait::until(wait::LIMIT, what, || {
        last = sys::overlay_probe(h, question, 0);
        last != 0 && last == expected
    })
    .map_err(|why| format!("{why} (expected {expected:#x}, last {last:#x})"))
}

fn lit(h: isize, area: Rect) -> Result<(), String> {
    until(h, q::LIT, q::rectangle(area), &format!("zone {area:?} lit"))
}

fn with_ctrl(action: impl FnOnce() -> Result<(), String>) -> Result<(), String> {
    sent(sys::ctrl(true))?;
    let result = action();
    let released = sys::ctrl(false);
    result.and(sent(released))
}

fn marks(h: isize) -> Result<usize, String> {
    let mut count = 0;
    wait::until(wait::LIMIT, "the marks paint count", || {
        count = sys::overlay_probe(h, q::MARKS, 0);
        count != 0
    })?;
    Ok(count)
}

impl Pattern<'_> {
    fn open(&self, space: bool) -> Result<isize, String> {
        let ctx = self.ctx;
        if !ctx.pattern_covers() || !sys::is_visible(self.window) {
            return Err("the pattern no longer covers every monitor".to_owned());
        }
        let (x, y) = centre(self.child);
        let start = if space {
            (x, y)
        } else {
            // A game freeze keeps the immediate frame, including any software cursor.
            // Start well outside both copies, then move onto the child after the freeze.
            ((ctx.primary().bounds.left + self.parent.left) / 2, y)
        };
        trigger_at(ctx, self.pid, true, start)?;
        let h = visible(self.pid, OVERLAY).ok_or("no overlay")?;
        wait::until(
            wait::LIMIT,
            "unlit overlay with the pattern's child available",
            || sys::overlay_probe(h, q::READY, self.window) == 1,
        )?;
        if !space {
            sent(sys::mouse_move_to(x, y))?;
            lit(h, self.child)?;
        }
        if sys::cursor_pos() != Some((x, y)) {
            return Err("pointer did not reach the centre of the child".to_owned());
        }
        Ok(h)
    }

    fn run_case(&self, case: Case) -> Result<(), String> {
        let ctx = self.ctx;
        let quick = !matches!(case, Case::QuickOff | Case::Click | Case::Drag);
        let save = matches!(case, Case::SaveAs | Case::Pin);
        let combined = case == Case::Combined;
        // On the last case the wheel gives Core a hint count to write back as
        // the capture ends, alongside the settings helper's edit.
        let hints = if case == Case::Settings { 0 } else { 3 };
        ctx.apply_settings(format!(
            "{}\
             [shortcuts]\ntake_print_screen = false\ntake_record_key = false\n\
             [screenshots]\nmode = \"rectangle\"\nquick_markup = {quick}\nauto_save = {save}\n\
             folder = '{}'\npreview = false\ncopied_toast = false\nsound = false\n\
             start_tool = \"select\"\npins = true\npin_hint_shown = 3\nunified_overlay = {combined}\n\
             rectangle_zones = \"parts\"\nzones_light = \"settled\"\nzones_hint_shown = {hints}\n\
             magnifier_slow_pointer = false\nmagnifier_hint_shown = 3\n",
            snip_e2e::TEST_GENERAL_SETTINGS,
            ctx.shots.display()
        ))?;
        let h = self.open(case == Case::Space)?;
        let before = sys::clipboard_sequence();
        let (x, y) = centre(self.child);
        let mut expected = self.child;
        if matches!(case, Case::Parent | Case::Click | Case::Settings) {
            sent(sys::wheel_up())?;
            lit(h, self.parent)?;
            expected = self.parent;
        }
        match case {
            Case::Copy | Case::QuickOff | Case::Combined | Case::Parent => {
                sent(sys::press_ctrl(b'C' as u16))?;
            }
            Case::SaveAs => {
                sent(sys::press_ctrl(b'S' as u16))?;
                wait::window(self.pid, DIALOG, true, wait::LIMIT)?;
                let dialog = visible(self.pid, DIALOG).ok_or("Save as disappeared")?;
                wait::clipboard_change(before, CLIPBOARD_LIMIT)?;
                // Close this process's dialog even when the pattern still has focus.
                sent(sys::close_window(dialog))?;
                wait::window(self.pid, DIALOG, false, wait::LIMIT)?;
                no_file_appears(ctx)?;
            }
            Case::Pin => {
                sent(sys::press_ctrl(b'T' as u16))?;
                wait::window(self.pid, PIN, true, wait::LIMIT)?;
                let pin = visible(self.pid, PIN).ok_or("pin disappeared")?;
                let Rect {
                    left,
                    top,
                    right,
                    bottom,
                } = self.child;
                wait::until(wait::LIMIT, "pin at the child's bounds", || {
                    sys::window_rect(pin) == Some([left, top, right, bottom])
                })?;
                check_rect(ctx, &take_saved_file(ctx)?, self.child)?;
                sent(sys::close_window(pin))?;
                wait::window(self.pid, PIN, false, wait::LIMIT)?;
            }
            Case::Moved => {
                with_ctrl(|| {
                    sent(sys::mouse_move_to(x + 1, y))?;
                    until(h, q::DARK, 1, "the Ctrl move put the zone out")?;
                    if sys::cursor_pos() != Some((x + 1, y)) {
                        return Err("the pointer did not move exactly one pixel".to_owned());
                    }
                    sent(sys::press_key(b'C' as u16))?;
                    until(
                        h,
                        q::COPY_IGNORED,
                        1,
                        "Ctrl+C handled without taking a zone",
                    )
                })?;
                sent(sys::press_key(0x1b))?;
            }
            Case::Drag => {
                let end = (x + 79, y + 49);
                with_ctrl(|| super::drag(&super::line((x, y), end)))?;
                expected = Rect {
                    left: x,
                    top: y,
                    right: end.0 + 1,
                    bottom: end.1 + 1,
                };
            }
            Case::Enter => {
                sent(sys::press_enter())?;
                let r = snip_e2e::centred_half(ctx.primary().bounds);
                until(
                    h,
                    q::KEYBOARD,
                    q::rectangle(r),
                    "centred keyboard selection",
                )?;
                sent(sys::close_window(h))?;
            }
            Case::Space => {
                sent(sys::press_key(0x20))?;
                lit(h, self.child)?;
                sent(sys::press_key(0x20))?;
                until(h, q::DARK, 1, "muted zone")?;
                sent(sys::press_key(0x20))?;
                lit(h, self.child)?;
                // Close muted, so a leaked mute cannot pass by coincidence.
                sent(sys::press_key(0x20))?;
                until(h, q::DARK, 1, "muted before closing")?;
                sent(sys::press_key(0x1b))?;
                wait::window(self.pid, OVERLAY, false, wait::LIMIT)?;
                let next = self.open(true)?;
                sent(sys::press_key(0x20))?;
                lit(next, self.child)?;
                sent(sys::press_key(0x1b))?;
                return wait::window(self.pid, OVERLAY, false, wait::LIMIT);
            }
            Case::Fade => {
                let paints = marks(h)?;
                sent(sys::wheel_up())?;
                lit(h, self.parent)?;
                until(h, q::CRUMB, 1, "breadcrumb on the hint layer")?;
                until(h, q::FADED, 1, "breadcrumb faded out")?;
                let after = marks(h)?;
                if after != paints {
                    return Err(format!(
                        "marks paints from wheel through fade: {paints} -> {after}"
                    ));
                }
                sent(sys::press_key(0x1b))?;
            }
            Case::Click => {
                until(h, q::CRUMB, 1, "breadcrumb before click")?;
                if sys::cursor_pos() != Some((x, y))
                    || !sys::windows_of(self.pid, OVERLAY).contains(&sys::window_at(x, y))
                {
                    return Err("the pointer left the overlay".to_owned());
                }
                sent(sys::left_button(true))?;
                sent(sys::left_button(false))?;
            }
            Case::Settings => change_hotkey(ctx, before)?,
        }
        wait::window(self.pid, OVERLAY, false, wait::LIMIT)?;
        if case == Case::Click {
            until(h, q::HIDDEN, 1, "all hint layers cleared on hide")?;
        }
        if matches!(case, Case::Moved | Case::Enter | Case::Pin | Case::Fade) {
            if sys::clipboard_sequence() != before || sys::clipboard_has_bitmap() {
                return Err("clipboard changed".to_owned());
            }
            return Ok(());
        }
        wait::clipboard_change(before, CLIPBOARD_LIMIT)?;
        check_rect(ctx, &clipboard_picture(CLIPBOARD_LIMIT)?, expected)
    }
}

/// Hold an extra shortcut in this process, so Status has a deterministic change
/// to report. Keep it held through both replies: Status retries failed keys.
fn change_hotkey(ctx: &Ctx, before: u32) -> Result<(), String> {
    let key: Shortcut = "Ctrl+Alt+Shift+F24".parse().map_err(|e| format!("{e:?}"))?;
    let _held = HotKeys::register(vec![(key, Trigger::Screenshot)], |_| {})
        .map_err(|_| format!("could not reserve {key}"))?;
    let pipe = snip_ipc::session_pipe_name(Some(&ctx.data)).map_err(|e| format!("{e:?}"))?;
    let path = ctx.data.join("settings.toml");
    sent(sys::press_ctrl(b'C' as u16))?;
    wait::clipboard_change(before, CLIPBOARD_LIMIT)?;
    for wanted in [Some(key), None] {
        let text = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
        let old = snip_settings::parse(&text).map_err(|e| e.to_string())?;
        let mut new = old.clone();
        new.shortcuts.extra_screenshot = wanted;
        let edits = snip_settings::edits_between(&old, &new);
        snip_settings::write_values(&path, &edits, |s| s.shortcuts.extra_screenshot == wanted)
            .map_err(|e| e.to_string())?;
        match snip_ipc::send(&pipe, &Request::SettingsChanged, 5000) {
            Ok(Reply::Ok) => {}
            other => return Err(format!("SettingsChanged: {other:?}")),
        }
        match snip_ipc::send(&pipe, &Request::Status, 5000) {
            Ok(Reply::Status {
                failed_shortcuts, ..
            }) if failed_shortcuts.contains(&key.to_string()) == wanted.is_some() => {}
            other => {
                return Err(format!(
                    "first Status with extra_screenshot {wanted:?}: {other:?}"
                ));
            }
        }
    }
    Ok(())
}
