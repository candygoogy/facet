//! The first-run page, headless: GPUI's test platform draws no window on
//! the screen. The settings file is a test's own under cargo's target folder, never the
//! user's; Core is a fake that only keeps what it was told.

// A test program: unwrapping is how it reports failure.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui::{
    KeyDownEvent, KeyUpEvent, Keystroke, Modifiers, PlatformInput, TestAppContext,
    VisualTestContext, px, size,
};
use snip_geometry::design::motion as table;
use snip_ipc::Request;
use snip_settings::Settings;
use snip_ui::client::{SettingsStore, Tell};
use snip_ui::first_run::{
    BODY_SELECTOR, CONTENT_SELECTOR, DONE_SELECTOR, FirstRunPage, window_height,
};
use snip_ui::settings::setting_selector;
use snip_ui::widgets::drill;
use snip_ui::widgets::motion::open_at;

/// What Core leaves on a fresh install before the page opens.
const FRESH: &str = "[general]\nfirst_run_done = false\n";

/// A Core that only keeps what it was told.
#[derive(Clone, Default)]
struct Told(Arc<Mutex<Vec<Request>>>);

impl Tell for Told {
    fn tell(&self, request: Request) {
        self.0.lock().unwrap().push(request);
    }
}

impl Told {
    fn requests(&self) -> Vec<Request> {
        self.0.lock().unwrap().clone()
    }
}

/// A fresh folder of this test's own beside the test program, under cargo's target folder
/// (never C:'s temp, never the real settings folder), with `settings.toml` holding `text`.
fn scratch(tag: &str, text: &str) -> (PathBuf, PathBuf) {
    let exe = std::env::current_exe().unwrap();
    let dir = exe
        .parent()
        .unwrap()
        .join(format!("snip-ui-first-run-{tag}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("settings.toml");
    std::fs::write(&path, text).unwrap();
    (dir, path)
}

fn read(path: &Path) -> Settings {
    snip_settings::parse(&std::fs::read_to_string(path).unwrap()).unwrap()
}

/// Opens the page on GPUI's test platform, tall enough that every row shows without
/// scrolling, and draws its first frame.
fn open<'a>(cx: &'a mut TestAppContext, path: &Path, core: &Told) -> &'a mut VisualTestContext {
    let store = SettingsStore::open(Some(path.to_owned()), Box::new(core.clone()));
    let (_, cx) = cx.add_window_view(|window, cx| FirstRunPage::new(store, window, cx));
    cx.simulate_resize(size(px(520.0), px(1000.0)));
    draw(cx);
    cx
}

fn draw(cx: &mut VisualTestContext) {
    cx.run_until_parked();
    cx.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
    });
}

/// The rows' entrance against the motion table: each rises the page's 8 DIPs over 180 ms on
/// the open curve, 14 ms after the one before, the sixth and all after it together, and the
/// last is in place at the table's normal 250 ms. Moving, each fades in evenly over the
/// table's 83 ms.
#[test]
fn the_rows_rise_in_one_after_the_other_by_the_motion_table() {
    let ms = Duration::from_millis;
    assert_eq!(drill::stagger_end(), ms(table::NORMAL_MS));
    assert_eq!(drill::STAGGER_RISE, table::PAGE_RISE_DIP);
    assert_eq!(
        (drill::STAGGER_STEP, drill::STAGGER_MAX, drill::STAGGER_SPAN),
        (ms(14), 6, ms(180))
    );
    let at = |ix, t| drill::stagger(ix, ms(t));
    let waiting = (0.0, drill::STAGGER_RISE);
    assert_eq!(at(0, 0), waiting);
    assert_eq!(at(1, 13), waiting, "the second waits 14 ms");
    assert_eq!(at(5, 69), waiting, "the sixth waits 70 ms");
    assert!(at(1, 35).0 > 0.0 && at(1, 35).1 < drill::STAGGER_RISE);
    for ix in 0..8 {
        let delay = 14 * (ix as u64).min(5);
        // The curve of the table, at a quarter, half and three quarters of its time.
        for t in [45, 90, 135] {
            let e = open_at(t as f32 / 180.0);
            let faded = (t as f32 / table::MOVING_FADE_MS as f32).min(1.0);
            let (opacity, rise) = at(ix, delay + t);
            assert!(
                (opacity - faded).abs() < 1e-3
                    && (rise - table::PAGE_RISE_DIP * (1.0 - e)).abs() < 1e-3,
                "row {ix} at {t} ms: {opacity}, {rise}"
            );
        }
        let (opacity, rise) = at(ix, delay + 180);
        assert!(
            (opacity - 1.0).abs() < 1e-3 && rise.abs() < 1e-3,
            "row {ix} is in place: {opacity}, {rise}"
        );
    }
    for t in [0, 90, 180, 240] {
        assert_eq!(at(5, t), at(20, t), "the rest come with the sixth");
    }
}

/// From its first frame the page rises into place (its rows one after the other) while the
/// footer stays put; once it has settled, nothing asks for another frame.
#[gpui::test]
fn the_page_rises_into_place_then_rests(cx: &mut TestAppContext) {
    let core = Told::default();
    let (dir, path) = scratch("entrance", FRESH);
    let cx = open(cx, &path, &core);
    let row = leak(setting_selector("general.start_at_sign_in"));
    let rising = cx.debug_bounds(row).expect("Start at sign-in").top();
    let done = cx.debug_bounds(DONE_SELECTOR).expect("Done");

    cx.executor().advance_clock(drill::stagger_end());
    // The frames the entrance asked for run, then the page is drawn at rest.
    cx.update(|window, cx| window.simulate_next_frame(cx));
    draw(cx);
    let rest = cx.debug_bounds(row).expect("Start at sign-in").top();
    assert!(rising > rest, "it rose from {rising:?} to {rest:?}");
    assert_eq!(
        cx.debug_bounds(DONE_SELECTOR),
        Some(done),
        "the footer stays put"
    );
    assert_eq!(
        cx.update(|window, cx| window.simulate_next_frame(cx)),
        0,
        "no animation once the entrance is over"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// Windows' "Animation effects" turned off while the page rises in: it is in place at once
/// and asks for no more frames; turned on again, nothing replays.
#[gpui::test]
fn animation_effects_turned_off_mid_entrance_land_at_once(cx: &mut TestAppContext) {
    let core = Told::default();
    let (dir, path) = scratch("effects-live", FRESH);
    let cx = open(cx, &path, &core);
    let row = leak(setting_selector("general.start_at_sign_in"));
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(40));
    draw(cx);
    let rising = cx.debug_bounds(row).expect("Start at sign-in").top();
    cx.update(|_, cx| cx.set_reduce_motion(true));
    draw(cx);
    let landed = cx.debug_bounds(row).expect("Start at sign-in").top();
    assert!(
        rising > landed,
        "in place at once: {rising:?} -> {landed:?}"
    );
    // The frames asked for while it moved run, then it is drawn at rest and asks for none.
    let _ = cx.update(|window, cx| window.simulate_next_frame(cx));
    draw(cx);
    assert_eq!(cx.update(|window, cx| window.simulate_next_frame(cx)), 0);
    cx.update(|_, cx| cx.set_reduce_motion(false));
    cx.executor().advance_clock(drill::stagger_end());
    draw(cx);
    assert_eq!(
        cx.debug_bounds(row).expect("Start at sign-in").top(),
        landed
    );
    assert_eq!(cx.update(|window, cx| window.simulate_next_frame(cx)), 0);
    let _ = std::fs::remove_dir_all(&dir);
}

/// `debug_bounds` takes a `'static` name.
fn leak(name: String) -> &'static str {
    Box::leak(name.into_boxed_str())
}

fn click(cx: &mut VisualTestContext, selector: &str) {
    let bounds = cx
        .debug_bounds(leak(selector.to_owned()))
        .unwrap_or_else(|| panic!("no {selector} on the page"));
    cx.simulate_click(bounds.center(), Modifiers::default());
    draw(cx);
}

/// Clicks "Done", which closes the window.
fn press_done(cx: &mut VisualTestContext) {
    let bounds = cx.debug_bounds(DONE_SELECTOR).expect("a Done button");
    cx.simulate_click(bounds.center(), Modifiers::default());
    cx.run_until_parked();
}

#[gpui::test]
fn done_writes_the_switches_the_offer_and_first_run_done(cx: &mut TestAppContext) {
    let core = Told::default();
    let (dir, path) = scratch("done", FRESH);
    let cx = open(cx, &path, &core);
    // Recording is on by default: its key has a row, as on the Shortcuts page.
    assert!(
        cx.debug_bounds(leak(setting_selector("shortcuts.take_record_key")))
            .is_some()
    );

    click(cx, &setting_selector("shortcuts.take_print_screen"));
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        FRESH,
        "nothing is written before Done"
    );
    press_done(cx);

    assert!(cx.windows().is_empty(), "Done closes the window");
    let text = std::fs::read_to_string(&path).unwrap();
    for line in [
        "take_print_screen = false\n",
        "always_win_shift_s = true\n",
        "first_run_done = true\n",
        "take_screenshot_key = true\n",
        "take_text_key = true\n",
        "take_picker_key = true\n",
        "take_record_key = true\n",
        "start_at_sign_in = true\n",
    ] {
        assert!(text.contains(line), "{line:?} in {text:?}");
    }
    assert!(!text.contains("first_run_done = false"));
    let s = read(&path);
    assert!(!s.shortcuts.take_print_screen && s.shortcuts.always_win_shift_s);
    assert!(s.general.first_run_done);
    assert_eq!(core.requests(), [Request::SettingsChanged]);
    let _ = std::fs::remove_dir_all(&dir);
}

/// With recording off the Record row is hidden, and Done writes nothing for it.
#[gpui::test]
fn no_record_row_while_recording_is_off(cx: &mut TestAppContext) {
    let core = Told::default();
    let off = "[general]\nfirst_run_done = false\n\n[recording]\nenabled = false\n";
    let (dir, path) = scratch("record-off", off);
    let cx = open(cx, &path, &core);
    assert!(
        cx.debug_bounds(leak(setting_selector("shortcuts.take_record_key")))
            .is_none()
    );

    press_done(cx);
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(!text.contains("take_record_key"), "{text:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
fn the_offer_answered_no_leaves_always_off(cx: &mut TestAppContext) {
    let core = Told::default();
    let (dir, path) = scratch("no", FRESH);
    let cx = open(cx, &path, &core);

    click(cx, &setting_selector("shortcuts.always_win_shift_s"));
    press_done(cx);

    let s = read(&path);
    assert!(!s.shortcuts.always_win_shift_s);
    assert!(s.general.first_run_done && s.shortcuts.take_print_screen);
    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
fn closing_without_done_writes_nothing(cx: &mut TestAppContext) {
    let core = Told::default();
    let (dir, path) = scratch("close", FRESH);
    let cx = open(cx, &path, &core);

    click(cx, &setting_selector("shortcuts.take_print_screen"));
    click(cx, &setting_selector("shortcuts.always_win_shift_s"));
    cx.update(|window, _| window.remove_window());
    cx.run_until_parked();

    assert!(cx.windows().is_empty());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), FRESH);
    assert_eq!(core.requests(), []);
    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
fn keyboard_focus_reveals_the_last_choice_on_a_short_screen(cx: &mut TestAppContext) {
    cx.update(snip_ui::init_keyboard);
    let (dir, path) = scratch("keyboard-scroll", FRESH);
    let cx = open(cx, &path, &Told::default());
    cx.update(|_, cx| cx.set_reduce_motion(false));
    cx.simulate_resize(size(px(660.0), px(506.0)));
    cx.executor().advance_clock(drill::stagger_end());
    draw(cx);
    let body = cx.debug_bounds(BODY_SELECTOR).unwrap();
    let last = leak(setting_selector("shortcuts.always_win_shift_s"));
    let start = cx.debug_bounds(last).unwrap().bottom();
    assert!(start > body.bottom());
    cx.simulate_keystrokes("shift-tab");
    draw(cx);
    let mut previous = start;
    for frame in 0..30 {
        cx.executor().advance_clock(Duration::from_millis(16));
        draw(cx);
        let current = cx.debug_bounds(last).unwrap().bottom();
        if frame == 0 {
            assert!(
                current < start && current > body.bottom(),
                "eases into view"
            );
        }
        assert!(current <= previous);
        previous = current;
    }
    let end = cx.debug_bounds(last).unwrap().bottom();
    assert!(
        end < body.bottom(),
        "last switch at {end:?}, body ends at {:?}",
        body.bottom()
    );
    crate::home::press(cx, "space");
    cx.simulate_keystrokes("tab");
    crate::home::press(cx, "enter");
    cx.run_until_parked();
    assert!(cx.windows().is_empty());
    assert!(!read(&path).shortcuts.always_win_shift_s);
    let _ = std::fs::remove_dir_all(&dir);
}

/// W1: the page fits its window without scrolling, with the offer's hint folded out, both
/// with recording's key row and without it.
#[gpui::test]
fn the_page_fits_its_window_without_scrolling(cx: &mut TestAppContext) {
    for (tag, recording) in [("fits-on", true), ("fits-off", false)] {
        let core = Told::default();
        let text = format!("[recording]\nenabled = {recording}\n");
        let (dir, path) = scratch(tag, &text);
        let height = window_height(&read(&path));
        let cx = open(cx, &path, &core);
        cx.simulate_resize(size(px(660.0), px(height)));
        draw(cx);
        let body = cx.debug_bounds(BODY_SELECTOR).expect("a body");
        let content = cx.debug_bounds(CONTENT_SELECTOR).expect("the content");
        assert!(
            content.size.height <= body.size.height,
            "{tag}: {:?} in {:?}",
            content.size.height,
            body.size.height
        );
        let done = cx.debug_bounds(DONE_SELECTOR).expect("Done");
        assert!(
            f32::from(done.bottom()) <= height,
            "{tag}: Done at {done:?}"
        );
        cx.update(|window, _| window.remove_window());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// Closing the window (its close button, Alt+F4) or Esc takes the choices as they stand,
/// as "Done" does: the same write, and Core told once.
#[gpui::test]
fn closing_writes_what_done_writes(cx: &mut TestAppContext) {
    let run = |tag: &str, end: fn(&mut VisualTestContext), cx: &mut TestAppContext| {
        let core = Told::default();
        let (dir, path) = scratch(tag, FRESH);
        let cx = open(cx, &path, &core);
        click(cx, &setting_selector("shortcuts.take_print_screen"));
        end(cx);
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(core.requests(), [Request::SettingsChanged], "{tag}");
        let _ = std::fs::remove_dir_all(&dir);
        text
    };
    let done = run("close-done", press_done, cx);
    let closed = run(
        "close-button",
        |cx| {
            assert!(cx.simulate_close(), "the window closes");
            // A second close (the window going) writes nothing more.
            assert!(cx.simulate_close());
        },
        cx,
    );
    let esc = run(
        "close-esc",
        |cx| {
            cx.simulate_keystrokes("escape");
            cx.run_until_parked();
        },
        cx,
    );
    assert!(done.contains("first_run_done = true\n"), "{done:?}");
    assert_eq!(closed, done);
    assert_eq!(esc, done);
}

#[gpui::test]
fn keyboard_cannot_change_choices_after_done_until_the_write_fails(cx: &mut TestAppContext) {
    cx.update(snip_ui::init_keyboard);
    let core = Told::default();
    let (dir, path) = scratch("saving-choices", FRESH);
    let cx = open(cx, &path, &core);
    cx.update(|_, cx| cx.set_reduce_motion(true));
    draw(cx);
    std::fs::write(&path, "[broken").unwrap();
    // Keep the worker parked. A slow disk leaves time to reach the last switch from Done.
    cx.update(|window, cx| {
        for key in ["enter", "shift-tab", "space"] {
            let keystroke = Keystroke::parse(key).unwrap();
            let _ = window.dispatch_event(
                PlatformInput::KeyDown(KeyDownEvent {
                    keystroke: keystroke.clone(),
                    is_held: false,
                    prefer_character_input: false,
                }),
                cx,
            );
            let _ = window.dispatch_event(PlatformInput::KeyUp(KeyUpEvent { keystroke }), cx);
            window.refresh();
            window.draw(cx).clear(cx);
        }
    });
    draw(cx);
    assert!(
        cx.debug_bounds(snip_ui::first_run::PROBLEM_SELECTOR)
            .is_some()
    );
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "[broken");
    assert!(core.requests().is_empty());
    std::fs::write(&path, FRESH).unwrap();
    click(cx, &setting_selector("general.start_at_sign_in"));
    press_done(cx);
    let saved = read(&path);
    assert!(
        saved.shortcuts.always_win_shift_s,
        "a late key changed a submitted choice"
    );
    assert!(
        !saved.general.start_at_sign_in,
        "the failed form is editable again"
    );
    assert_eq!(core.requests(), [Request::SettingsChanged]);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Pressing Esc or clicking Close while Done's background write is still running must not
/// start a second synchronous write or close the window before the in-flight write settles.
#[gpui::test]
fn close_and_escape_during_done_write_do_not_double_write(cx: &mut TestAppContext) {
    for (tag, action) in [("close-mid-write", "close"), ("esc-mid-write", "esc")] {
        let core = Told::default();
        let (dir, path) = scratch(tag, FRESH);
        let cx = open(cx, &path, &core);

        // Trigger Done via its focused Enter key directly without calling `run_until_parked()`,
        // leaving Done's background settings write in flight (`writing == true`).
        cx.update(|window, cx| {
            let enter = Keystroke::parse("enter").unwrap();
            let _ = window.dispatch_event(
                PlatformInput::KeyDown(KeyDownEvent {
                    keystroke: enter.clone(),
                    is_held: false,
                    prefer_character_input: false,
                }),
                cx,
            );
            let _ =
                window.dispatch_event(PlatformInput::KeyUp(KeyUpEvent { keystroke: enter }), cx);
        });

        // Close or Esc arrives before Done's background write completes.
        if action == "close" {
            assert!(
                !cx.simulate_close(),
                "{tag}: close must wait for the in-flight Done write"
            );
        } else {
            cx.update(|window, cx| {
                let _ = window.dispatch_event(
                    PlatformInput::KeyDown(KeyDownEvent {
                        keystroke: Keystroke::parse("escape").unwrap(),
                        is_held: false,
                        prefer_character_input: false,
                    }),
                    cx,
                );
            });
        }
        assert!(
            !cx.windows().is_empty(),
            "{tag}: window stays open until Done finishes"
        );
        assert_eq!(
            core.requests(),
            [],
            "{tag}: no duplicate synchronous write while Done is running"
        );

        // Once Done's background write finishes, Core is told once and the window closes.
        cx.run_until_parked();
        assert!(cx.windows().is_empty(), "{tag}: Done closed the window");
        assert_eq!(core.requests(), [Request::SettingsChanged], "{tag}");
        assert!(read(&path).general.first_run_done, "{tag}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
