//! The home window, headless: GPUI's test platform draws no window on the
//! screen. Core is a fake pipe server on a pipe name of the test's own, never the name of
//! the user's Core, reached through snip-ui's real client.

// A test program: unwrapping is how it reports failure.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gpui::{
    Bounds, KeyDownEvent, KeyUpEvent, Keystroke, Modifiers, Pixels, TestAppContext,
    VisualTestContext, Window, point, px, size,
};
use snip_ipc::{Always, IpcError, Reply, Request, Server};
use snip_settings::ModeName;
use snip_ui::client::{CoreClient, CoreLink, SettingsStore, Tell};
use snip_ui::home::{self, Hide, Home};
use snip_ui::widgets::tooltip;

/// A pipe name nobody else uses: this process, the time and a counter.
fn random_name() -> String {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    format!(
        r"\\.\pipe\snip-ui-test-{}-{nanos}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

/// A fake Core: answers `Status` (paused as the test says, at first not) and everything
/// else with `Ok`, and keeps every request but `Status`.
struct FakeCore {
    _server: Server,
    seen: Arc<Mutex<Vec<Request>>>,
    paused: Arc<AtomicBool>,
    /// First run is done, as the fake says (at first it is).
    setup_done: Arc<AtomicBool>,
    pipe: String,
}

impl FakeCore {
    fn start() -> FakeCore {
        let pipe = random_name();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&seen);
        let paused = Arc::new(AtomicBool::new(false));
        let says = Arc::clone(&paused);
        let setup_done = Arc::new(AtomicBool::new(true));
        let done = Arc::clone(&setup_done);
        let server = Server::listen(&pipe, move |r| match r {
            Request::Status => Reply::Status {
                paused: says.load(Ordering::Relaxed),
                recording: false,
                hook_alive: true,
                version: "test".into(),
                always: Always::Off,
                failed_shortcuts: vec![],
                first_run_done: done.load(Ordering::Relaxed),
            },
            other => {
                log.lock().unwrap().push(other);
                Reply::Ok
            }
        })
        .unwrap();
        FakeCore {
            _server: server,
            seen,
            paused,
            setup_done,
            pipe,
        }
    }

    fn seen(&self) -> Vec<Request> {
        self.seen.lock().unwrap().clone()
    }

    fn link(&self) -> Arc<dyn CoreLink> {
        Arc::new(TestLink(CoreClient::on_pipe(self.pipe.clone())))
    }
}

/// snip-ui's client on the fake's pipe; "starting" Core only asks whether it answers, so a
/// test never starts a real facet.exe.
struct TestLink(CoreClient);

impl CoreLink for TestLink {
    fn send(&self, request: Request) -> Result<Reply, IpcError> {
        self.0.send(request)
    }

    fn start_if_needed(&self) -> bool {
        self.0.status().is_some()
    }
}

/// Telling Core nothing: the home window never writes the settings.
struct Quiet;

impl Tell for Quiet {
    fn tell(&self, _: Request) {}
}

/// A settings file of the test's own holding `text`, beside the test program under cargo's
/// target folder (never C:'s temp, never the real settings folder).
fn settings_file(tag: &str, text: &str) -> PathBuf {
    let exe = std::env::current_exe().unwrap();
    let dir = exe.parent().unwrap().join(format!("snip-ui-home-{tag}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("settings.toml");
    std::fs::write(&path, text).unwrap();
    path
}

/// The settings with `recording.enabled` as given, in a file of the test's own.
fn settings(tag: &str, recording: bool) -> SettingsStore {
    let path = settings_file(tag, &format!("[recording]\nenabled = {recording}\n"));
    SettingsStore::open(Some(path), Box::new(Quiet))
}

/// Opens the home window on GPUI's test platform and draws its first frame. The test
/// platform's window has no HWND, so New can't cloak it and takes the fallback: it closes
/// the window and waits [`home::HIDE_WAIT`].
fn open(
    cx: &mut TestAppContext,
    core: Arc<dyn CoreLink>,
    store: SettingsStore,
) -> &mut VisualTestContext {
    open_hiding(cx, core, store, None)
}

/// [`open`], New taking the window out of the picture with `hide` when given.
fn open_hiding(
    cx: &mut TestAppContext,
    core: Arc<dyn CoreLink>,
    store: SettingsStore,
    hide: Option<Arc<dyn Hide>>,
) -> &mut VisualTestContext {
    open_with(cx, core, store, hide, false)
}

/// [`open_hiding`], the clipboard holding a picture (`picture`) or not: the user's own
/// clipboard is never looked at.
fn open_with(
    cx: &mut TestAppContext,
    core: Arc<dyn CoreLink>,
    store: SettingsStore,
    hide: Option<Arc<dyn Hide>>,
    picture: bool,
) -> &mut VisualTestContext {
    cx.update(snip_ui::init_keyboard);
    let (_, cx) = cx.add_window_view(move |window, cx| {
        let home = Home::new(core, store, |_, _| {}, window, cx).clipboard_with(move || picture);
        match hide {
            Some(hide) => home.hide_with(hide),
            None => home,
        }
    });
    draw(cx);
    cx
}

/// A cloak that works, and a compositor pass that takes no time; counts the cloaks.
#[derive(Default)]
struct Cloak {
    cloaks: AtomicU32,
}

impl Hide for Cloak {
    fn cloak(&self, _: &Window) -> bool {
        self.cloaks.fetch_add(1, Ordering::Relaxed);
        true
    }

    fn settle(&self) -> bool {
        true
    }
}

fn draw(cx: &mut VisualTestContext) {
    cx.run_until_parked();
    cx.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
    });
}

/// The first frame of the window adopts every state: nothing asks for another frame (the
/// scene's march steps on a timer of its own, not on frames).
#[gpui::test]
fn the_first_frame_runs_no_animation(cx: &mut TestAppContext) {
    let core = FakeCore::start();
    let cx = open(cx, core.link(), settings("first-frame", false));
    assert_eq!(
        cx.update(|window, cx| window.simulate_next_frame(cx)),
        0,
        "no animation on the window's first frame"
    );
}

/// Presses and releases `key` (GPUI's buttons act on the release).
fn press(cx: &mut VisualTestContext, key: &'static str) {
    let keystroke = Keystroke::parse(key).unwrap();
    cx.simulate_event(KeyDownEvent {
        keystroke: keystroke.clone(),
        is_held: false,
        prefer_character_input: false,
    });
    cx.simulate_event(KeyUpEvent { keystroke });
}

fn click(cx: &mut VisualTestContext, bounds: Bounds<Pixels>) {
    cx.simulate_click(bounds.center(), Modifiers::default());
    draw(cx);
}

fn captures(core: &FakeCore) -> Vec<Request> {
    core.seen()
        .into_iter()
        .filter(|r| matches!(r, Request::Capture { .. }))
        .collect()
}

/// After the window is gone: nothing reaches Core before the wait, the request just after.
fn assert_sent_after_the_wait(cx: &mut VisualTestContext, core: &FakeCore, expected: Request) {
    cx.run_until_parked();
    assert!(cx.windows().is_empty(), "the window is gone at once");
    assert!(captures(core).is_empty(), "nothing is sent before the wait");
    cx.executor()
        .advance_clock(home::HIDE_WAIT - Duration::from_millis(1));
    cx.run_until_parked();
    assert!(captures(core).is_empty(), "nothing is sent before the wait");
    cx.executor().advance_clock(Duration::from_millis(1));
    cx.run_until_parked();
    assert_eq!(captures(core), vec![expected]);
}

/// The fallback (no cloak): the window closes, and the request waits out Windows' animation.
#[gpui::test]
fn enter_on_new_hides_the_window_then_sends_the_capture(cx: &mut TestAppContext) {
    let core = FakeCore::start();
    let cx = open(cx, core.link(), settings("enter", false));

    // New has the focus when the window opens.
    press(cx, "enter");

    assert_sent_after_the_wait(
        cx,
        &core,
        Request::Capture {
            mode: None,
            delay_seconds: 0,
        },
    );
}

/// Cloaked, the window is off the screen one compositor pass later: the request goes then,
/// long before [`home::HIDE_WAIT`], and the window closes after it.
#[gpui::test]
fn new_with_the_cloak_sends_at_once_then_closes(cx: &mut TestAppContext) {
    let core = FakeCore::start();
    let cloak = Arc::new(Cloak::default());
    let cx = open_hiding(
        cx,
        core.link(),
        settings("cloak", false),
        Some(cloak.clone()),
    );

    press(cx, "enter");
    // The clock does not move: nothing waits for a timer.
    cx.run_until_parked();
    assert_eq!(cloak.cloaks.load(Ordering::Relaxed), 1);
    assert_eq!(
        captures(&core),
        vec![Request::Capture {
            mode: None,
            delay_seconds: 0,
        }]
    );
    assert!(cx.windows().is_empty(), "the window closes after the send");
}

/// A mode chosen in the segmented control goes with the capture, as the list's did.
#[gpui::test]
fn a_chosen_mode_goes_with_the_capture(cx: &mut TestAppContext) {
    let core = FakeCore::start();
    let cx = open(cx, core.link(), settings("mode", false));

    let window = cx
        .debug_bounds(home::mode_selector(ModeName::Window))
        .expect("a Window segment");
    click(cx, window);

    let new = cx.debug_bounds(home::NEW_SELECTOR).expect("a New button");
    cx.simulate_click(new.center(), Modifiers::default());

    assert_sent_after_the_wait(
        cx,
        &core,
        Request::Capture {
            mode: Some(ModeName::Window),
            delay_seconds: 0,
        },
    );
}

/// Ctrl+N anywhere in the window runs New, with the chosen mode and delay (Snipping Tool's
/// "New screenshot (Ctrl + N)").
#[gpui::test]
fn ctrl_n_runs_new_with_the_chosen_mode_and_delay(cx: &mut TestAppContext) {
    let core = FakeCore::start();
    let cx = open(cx, core.link(), settings("ctrl-n", false));

    let window = cx
        .debug_bounds(home::mode_selector(ModeName::Window))
        .expect("a Window segment");
    click(cx, window);
    let delay = cx.debug_bounds(home::DELAY_SELECTOR).expect("a delay list");
    click(cx, delay);
    cx.simulate_keystrokes("down enter");
    draw(cx);

    // The focus is not on New now. Ctrl+N acts as it goes down (the window is gone before
    // the key comes up).
    cx.simulate_event(KeyDownEvent {
        keystroke: Keystroke::parse("ctrl-n").unwrap(),
        is_held: false,
        prefer_character_input: false,
    });

    assert_sent_after_the_wait(
        cx,
        &core,
        Request::Capture {
            mode: Some(ModeName::Window),
            delay_seconds: 3,
        },
    );
}

/// A row picked in a menu gives the focus back to what opened it, as Escape does (WinUI's
/// combo boxes and menus): Tab moves on from the delay list to the Settings gear, then More.
#[gpui::test]
fn a_picked_row_gives_the_focus_back_to_its_trigger(cx: &mut TestAppContext) {
    let core = FakeCore::start();
    let cx = open(cx, core.link(), settings("pick-focus", false));

    let delay = cx.debug_bounds(home::DELAY_SELECTOR).expect("a delay list");
    click(cx, delay);
    cx.simulate_keystrokes("down enter");
    draw(cx);
    assert!(
        cx.debug_bounds(home::SHORTCUTS_SELECTOR).is_none(),
        "the More menu is shut"
    );

    // From the delay list, Tab goes to the gear, then to More, and Enter opens it.
    cx.simulate_keystrokes("tab tab");
    draw(cx);
    press(cx, "enter");
    draw(cx);

    assert!(captures(&core).is_empty(), "New did not get the keys");
    assert!(
        cx.debug_bounds(home::SHORTCUTS_SELECTOR).is_some(),
        "the More menu opened from the keyboard"
    );
}

/// The settings `text`, in a file of the test's own.
fn settings_with(tag: &str, text: &str) -> SettingsStore {
    SettingsStore::open(Some(settings_file(tag, text)), Box::new(Quiet))
}

/// New's options are the actions, not a copy of the bar: New screenshot always; New recording
/// and Text extractor only while each is on.
#[gpui::test]
fn new_options_offer_only_the_actions_that_are_on(cx: &mut TestAppContext) {
    let core = FakeCore::start();
    let store = settings_with(
        "options-off",
        "[recording]\nenabled = false\n[text]\nenabled = false\n",
    );
    let cx = open(cx, core.link(), store);
    let chevron = cx
        .debug_bounds(home::NEW_OPTIONS_SELECTOR)
        .expect("New's chevron");
    click(cx, chevron);
    assert!(cx.debug_bounds(home::NEW_SCREENSHOT_SELECTOR).is_some());
    assert!(cx.debug_bounds(home::NEW_RECORDING_SELECTOR).is_none());
    assert!(cx.debug_bounds(home::TEXT_EXTRACTOR_SELECTOR).is_none());
}

/// Pin from clipboard, in New's options while Pin to screen is on: greyed while the
/// clipboard holds no picture (a click sends nothing); with one, a click sends
/// `PinClipboard` and the window stays. With Pin to screen off the row is gone.
#[gpui::test]
fn pin_from_clipboard_is_offered_with_pins_on_and_a_picture(cx: &mut TestAppContext) {
    for (picture, pins) in [(false, true), (true, true), (true, false)] {
        let core = FakeCore::start();
        let store = settings_with(
            &format!("pin-clipboard-{picture}-{pins}"),
            &format!("[screenshots]\npins = {pins}\n"),
        );
        let cx = open_with(cx, core.link(), store, None, picture);
        let chevron = cx
            .debug_bounds(home::NEW_OPTIONS_SELECTOR)
            .expect("New's chevron");
        click(cx, chevron);
        let row = cx.debug_bounds(home::PIN_CLIPBOARD_SELECTOR);
        if !pins {
            assert!(row.is_none(), "no row while Pin to screen is off");
            continue;
        }
        let windows = cx.windows().len();
        cx.simulate_click(
            row.expect("a Pin from clipboard row").center(),
            Modifiers::default(),
        );
        cx.run_until_parked();
        let pinned = core.seen().contains(&Request::PinClipboard);
        assert_eq!(pinned, picture, "sent only with a picture");
        assert_eq!(cx.windows().len(), windows, "the window stays");
    }
}

/// New recording, from New's options while recording is on: the window goes, then
/// `Record` in the mode chosen.
#[gpui::test]
fn new_recording_hides_the_window_then_sends_the_recording(cx: &mut TestAppContext) {
    let core = FakeCore::start();
    let store = settings_with(
        "options-on",
        "[recording]\nenabled = true\n[text]\nenabled = true\n",
    );
    let cx = open(cx, core.link(), store);

    let window = cx
        .debug_bounds(home::mode_selector(ModeName::Window))
        .expect("a Window segment");
    click(cx, window);
    let chevron = cx
        .debug_bounds(home::NEW_OPTIONS_SELECTOR)
        .expect("New's chevron");
    click(cx, chevron);
    assert!(cx.debug_bounds(home::TEXT_EXTRACTOR_SELECTOR).is_some());
    let record = cx
        .debug_bounds(home::NEW_RECORDING_SELECTOR)
        .expect("a New recording row");
    cx.simulate_click(record.center(), Modifiers::default());

    cx.run_until_parked();
    assert!(cx.windows().is_empty(), "the window is gone at once");
    cx.executor().advance_clock(home::HIDE_WAIT);
    cx.run_until_parked();
    assert_eq!(
        core.seen(),
        vec![Request::Record {
            mode: Some(ModeName::Window)
        }]
    );
}

/// No Core, and none can be started: New tries to start it, says it can't and stays.
#[gpui::test]
fn new_without_core_says_so_and_stays(cx: &mut TestAppContext) {
    #[derive(Default)]
    struct NoCore {
        starts: AtomicU32,
    }
    impl CoreLink for NoCore {
        fn send(&self, _: Request) -> Result<Reply, IpcError> {
            Err(IpcError::NoServer)
        }
        fn start_if_needed(&self) -> bool {
            self.starts.fetch_add(1, Ordering::Relaxed);
            false
        }
    }

    let core = Arc::new(NoCore::default());
    let cx = open(cx, core.clone(), settings("no-core", false));
    // Opening tried once already.
    assert_eq!(core.starts.load(Ordering::Relaxed), 1);
    press(cx, "enter");
    draw(cx);
    assert_eq!(core.starts.load(Ordering::Relaxed), 2, "New tried again");
    assert_eq!(cx.windows().len(), 1, "the window stays");
    assert!(cx.debug_bounds(home::PROBLEM_SELECTOR).is_some());
}

/// Facet isn't running: the bar says so with Try again, which starts it; once it answers,
/// the bar goes.
#[gpui::test]
fn try_again_starts_facet_and_the_bar_goes(cx: &mut TestAppContext) {
    /// A Core that starts only once the test lets it.
    #[derive(Default)]
    struct LateCore {
        startable: AtomicBool,
        running: AtomicBool,
        starts: AtomicU32,
    }
    impl CoreLink for LateCore {
        fn send(&self, request: Request) -> Result<Reply, IpcError> {
            if !self.running.load(Ordering::Relaxed) {
                return Err(IpcError::NoServer);
            }
            Ok(match request {
                Request::Status => Reply::Status {
                    paused: false,
                    recording: false,
                    hook_alive: true,
                    version: "test".into(),
                    always: Always::Off,
                    failed_shortcuts: vec![],
                    first_run_done: true,
                },
                _ => Reply::Ok,
            })
        }
        fn start_if_needed(&self) -> bool {
            self.starts.fetch_add(1, Ordering::Relaxed);
            if self.startable.load(Ordering::Relaxed) {
                self.running.store(true, Ordering::Relaxed);
            }
            self.running.load(Ordering::Relaxed)
        }
    }

    let core = Arc::new(LateCore::default());
    let cx = open(cx, core.clone(), settings("try-again", false));
    assert_eq!(core.starts.load(Ordering::Relaxed), 1, "opening tried once");
    assert!(cx.debug_bounds(home::PROBLEM_SELECTOR).is_some());
    let retry = cx
        .debug_bounds(home::TRY_AGAIN_SELECTOR)
        .expect("the bar offers Try again");

    core.startable.store(true, Ordering::Relaxed);
    click(cx, retry);
    assert_eq!(
        core.starts.load(Ordering::Relaxed),
        2,
        "Try again started it"
    );
    assert!(
        cx.debug_bounds(home::PROBLEM_SELECTOR).is_none(),
        "the bar goes once Facet answers"
    );
}

/// A key changed and the shortcuts paused elsewhere (the settings window, the tray) while
/// the home window was in the background: coming back to it shows both.
#[gpui::test]
fn activation_shows_the_keys_and_the_pause_as_they_are_now(cx: &mut TestAppContext) {
    let core = FakeCore::start();
    let path = settings_file("activation", "");
    let store = SettingsStore::open(Some(path.clone()), Box::new(Quiet));
    let cx = open(cx, core.link(), store);
    let keys = |shortcut: &str| -> &'static str {
        Box::leak(home::keys_selector(shortcut).into_boxed_str())
    };
    assert!(cx.debug_bounds(keys("Win+Shift+S")).is_some());
    assert!(cx.debug_bounds(home::PAUSED_SELECTOR).is_none());

    cx.deactivate_window();
    std::fs::write(&path, "[shortcuts]\nscreenshot = \"Ctrl+Alt+F10\"\n").unwrap();
    core.paused.store(true, Ordering::Relaxed);
    cx.update(|window, _| window.activate_window());
    draw(cx);

    assert!(cx.debug_bounds(keys("Ctrl+Alt+F10")).is_some());
    assert!(cx.debug_bounds(keys("Win+Shift+S")).is_none());
    assert!(cx.debug_bounds(home::PAUSED_SELECTOR).is_some());
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

/// Coming back to the window when nothing changed (the same settings, Core's same answer)
/// redraws nothing: its content is not told to; a change is (the pause, here).
#[gpui::test]
fn activation_with_nothing_changed_redraws_nothing(cx: &mut TestAppContext) {
    let core = FakeCore::start();
    let store = settings("activation-quiet", false);
    let link = core.link();
    cx.update(snip_ui::init_keyboard);
    let (home, cx) =
        cx.add_window_view(move |window, cx| Home::new(link, store, |_, _| {}, window, cx));
    draw(cx);
    let told = Arc::new(AtomicU32::new(0));
    let count = Arc::clone(&told);
    cx.update(|_, cx| {
        cx.observe(&home, move |_, _| {
            count.fetch_add(1, Ordering::Relaxed);
        })
        .detach();
    });

    cx.deactivate_window();
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    assert_eq!(told.load(Ordering::Relaxed), 0, "nothing changed");

    cx.deactivate_window();
    core.paused.store(true, Ordering::Relaxed);
    cx.update(|window, _| window.activate_window());
    draw(cx);
    assert!(told.load(Ordering::Relaxed) > 0, "the pause changed");
    assert!(cx.debug_bounds(home::PAUSED_SELECTOR).is_some());
}

/// While first run isn't done the setup bar shows, with "Finish setup", over the paused bar;
/// once Core says it is done, it goes when the window is next active.
#[gpui::test]
fn the_setup_bar_shows_until_first_run_is_done(cx: &mut TestAppContext) {
    let core = FakeCore::start();
    core.setup_done.store(false, Ordering::Relaxed);
    core.paused.store(true, Ordering::Relaxed);
    let cx = open(cx, core.link(), settings("setup-bar", false));
    assert!(cx.debug_bounds(home::SETUP_SELECTOR).is_some());
    assert!(cx.debug_bounds(home::FINISH_SETUP_SELECTOR).is_some());
    assert!(cx.debug_bounds(home::PAUSED_SELECTOR).is_none());

    cx.deactivate_window();
    core.setup_done.store(true, Ordering::Relaxed);
    core.paused.store(false, Ordering::Relaxed);
    cx.update(|window, _| window.activate_window());
    draw(cx);
    assert!(cx.debug_bounds(home::SETUP_SELECTOR).is_none());
    assert!(cx.debug_bounds(home::FINISH_SETUP_SELECTOR).is_none());
}

/// The stage shows New's Ctrl+N beside the global keys, labelled "in this window", on their
/// row, which fits the 660-DIP window (GPUI's test fonts are wider than Segoe UI; the test
/// window is wider, so the row's width is what counts).
#[gpui::test]
fn the_stage_shows_ctrl_n_for_this_window(cx: &mut TestAppContext) {
    let core = FakeCore::start();
    let cx = open(cx, core.link(), settings("ctrl-n-hint", false));
    let hint = cx
        .debug_bounds(home::NEW_KEY_SELECTOR)
        .expect("a Ctrl+N hint");
    let global = cx
        .debug_bounds(Box::leak(
            home::keys_selector("Win+Shift+S").into_boxed_str(),
        ))
        .expect("the global keys");
    assert!(hint.left() > global.right(), "after the global keys");
    assert_eq!(hint.center().y, global.center().y, "on their row");
    // The row, from the first cap to "in this window", inside 16 at each side.
    let row = f32::from(hint.right() - global.left());
    assert!(row <= 660.0 - 32.0, "the row needs {row} DIPs");
}

/// In its widest state (recording on, Full screen chosen, the 10-second
/// delay) the balanced command bar fits the 660-DIP window with breathing room between the
/// left cluster and the right-aligned delay field, and the delay field grows to hold its label
/// whole. GPUI's test fonts are wider than Segoe UI, so this errs on the safe side.
#[gpui::test]
fn the_bar_fits_its_widest_state_and_the_delay_hugs_its_label(cx: &mut TestAppContext) {
    let core = FakeCore::start();
    let cx = open(cx, core.link(), settings("widest", true));
    cx.simulate_resize(size(px(660.0), px(home::HOME_HEIGHT)));
    draw(cx);
    let narrow = cx
        .debug_bounds(home::DELAY_SELECTOR)
        .expect("a delay")
        .size
        .width;

    let full = cx
        .debug_bounds(home::mode_selector(ModeName::FullScreen))
        .expect("a Full screen segment");
    click(cx, full);
    let delay = cx.debug_bounds(home::DELAY_SELECTOR).expect("a delay");
    click(cx, delay);
    cx.simulate_keystrokes("down down down enter");
    cx.executor().advance_clock(Duration::from_millis(400));
    draw(cx);

    let delay = cx.debug_bounds(home::DELAY_SELECTOR).expect("a delay");
    let modes = cx.debug_bounds(home::MODE_SELECTOR).expect("modes");
    let new = cx.debug_bounds(home::NEW_SELECTOR).expect("a New button");
    assert!(delay.size.width > narrow, "the field grows to its label");
    assert!(
        delay.left() >= modes.right() + px(8.0),
        "breathing room between Modes and right-aligned Delay: {modes:?} vs {delay:?}"
    );
    let gear = cx
        .debug_bounds(home::SETTINGS_SELECTOR)
        .expect("a Settings gear");
    // New to Modes, 8, Delay, 8, the 32-DIP gear, and 16 DIP of padding on each side.
    let needed = f32::from(modes.right() - new.left())
        + 8.0
        + f32::from(delay.size.width)
        + 8.0
        + f32::from(gear.size.width)
        + 32.0;
    assert!(needed <= 660.0, "the bar needs {needed} DIPs");
    assert_eq!(f32::from(gear.size.width), 32.0);
    assert_eq!(f32::from(gear.size.height), 32.0);
    assert!(
        (f32::from(gear.left() - delay.right()) - 8.0).abs() < 1.0,
        "the gear follows the delay 8 DIP on: {delay:?} vs {gear:?}"
    );
    assert!(
        (f32::from(gear.right()) - (660.0 - 16.0)).abs() < 1.0,
        "the gear stays neatly right-aligned at 16 DIP margin: {gear:?}"
    );
}

/// The gear at the command bar's right end opens the settings, as "…" > Settings does.
#[gpui::test]
fn the_gear_opens_the_settings(cx: &mut TestAppContext) {
    let core = FakeCore::start();
    let opened = Arc::new(AtomicU32::new(0));
    let cx = {
        let opened = Arc::clone(&opened);
        let settings = settings("gear", false);
        let link = core.link();
        let (_, cx) = cx.add_window_view(move |window, cx| {
            Home::new(
                link,
                settings,
                move |_, _| {
                    opened.fetch_add(1, Ordering::Relaxed);
                },
                window,
                cx,
            )
        });
        draw(cx);
        cx
    };
    let gear = cx
        .debug_bounds(home::SETTINGS_SELECTOR)
        .expect("a Settings gear");
    click(cx, gear);
    assert_eq!(opened.load(Ordering::Relaxed), 1);
}

/// New's options: New screenshot captures as New does.
#[gpui::test]
fn new_options_screenshot_captures_as_new_does(cx: &mut TestAppContext) {
    let core = FakeCore::start();
    let cx = open(
        cx,
        core.link(),
        settings_with("options-shot", "[text]\nenabled = true\n"),
    );
    let chevron = cx
        .debug_bounds(home::NEW_OPTIONS_SELECTOR)
        .expect("New's chevron");
    click(cx, chevron);
    let shot = cx
        .debug_bounds(home::NEW_SCREENSHOT_SELECTOR)
        .expect("a New screenshot row");
    cx.simulate_click(shot.center(), Modifiers::default());
    assert_sent_after_the_wait(
        cx,
        &core,
        Request::Capture {
            mode: None,
            delay_seconds: 0,
        },
    );
}

/// New's options: Text extractor asks Core for it.
#[gpui::test]
fn new_options_text_extractor_sends_its_request(cx: &mut TestAppContext) {
    let core = FakeCore::start();
    let cx = open(
        cx,
        core.link(),
        settings_with("options-text", "[text]\nenabled = true\n"),
    );
    let chevron = cx
        .debug_bounds(home::NEW_OPTIONS_SELECTOR)
        .expect("New's chevron");
    click(cx, chevron);
    let text = cx
        .debug_bounds(home::TEXT_EXTRACTOR_SELECTOR)
        .expect("a Text extractor row");
    cx.simulate_click(text.center(), Modifiers::default());
    cx.run_until_parked();
    cx.executor().advance_clock(home::HIDE_WAIT);
    cx.run_until_parked();
    assert_eq!(core.seen(), vec![Request::TextExtractor]);
}

/// "…": the Shortcuts switch pauses the shortcuts, and the menu stays open as it turns.
#[gpui::test]
fn the_shortcuts_switch_pauses_and_the_menu_stays(cx: &mut TestAppContext) {
    let core = FakeCore::start();
    let cx = open(cx, core.link(), settings("switch", false));
    let more = cx.debug_bounds(home::MORE_SELECTOR).expect("a More button");
    click(cx, more);
    let switch = cx
        .debug_bounds(home::SHORTCUTS_SELECTOR)
        .expect("a Shortcuts row");
    click(cx, switch);
    assert_eq!(core.seen(), vec![Request::Pause]);
    assert!(
        cx.debug_bounds(home::SHORTCUTS_SELECTOR).is_some(),
        "the menu stays open"
    );
}

/// A new mode's overlay cross-fades in over the last one's over 250 ms.
#[gpui::test]
fn the_scene_morphs_to_a_new_mode(cx: &mut TestAppContext) {
    use snip_ui::widgets::scene::overlay_selector;
    let core = FakeCore::start();
    let cx = open(cx, core.link(), settings("morph", false));
    assert!(
        cx.debug_bounds(overlay_selector(ModeName::Rectangle))
            .is_some()
    );
    let window = cx
        .debug_bounds(home::mode_selector(ModeName::Window))
        .expect("a Window segment");
    click(cx, window);
    assert!(
        cx.debug_bounds(overlay_selector(ModeName::Rectangle))
            .is_some()
            && cx
                .debug_bounds(overlay_selector(ModeName::Window))
                .is_some(),
        "both while they cross-fade"
    );
    cx.executor().advance_clock(Duration::from_millis(300));
    draw(cx);
    assert!(
        cx.debug_bounds(overlay_selector(ModeName::Rectangle))
            .is_none()
    );
    assert!(
        cx.debug_bounds(overlay_selector(ModeName::Window))
            .is_some()
    );
}

/// A second change of mode during a cross-fade: the first mode's overlay keeps fading from
/// where it was rather than vanishing in one frame.
#[gpui::test]
fn a_second_mode_change_mid_fade_keeps_the_first_fading(cx: &mut TestAppContext) {
    use snip_ui::widgets::scene::overlay_selector;
    let core = FakeCore::start();
    let cx = open(cx, core.link(), settings("morph-twice", false));
    for mode in [ModeName::Window, ModeName::FullScreen] {
        let segment = cx
            .debug_bounds(home::mode_selector(mode))
            .expect("a segment");
        click(cx, segment);
        cx.executor().advance_clock(Duration::from_millis(60));
        draw(cx);
    }
    assert!(
        cx.debug_bounds(overlay_selector(ModeName::Rectangle))
            .is_some(),
        "the first mode is still fading out"
    );
    assert!(
        cx.debug_bounds(overlay_selector(ModeName::FullScreen))
            .is_some()
    );
    cx.executor().advance_clock(Duration::from_millis(400));
    draw(cx);
    assert!(
        cx.debug_bounds(overlay_selector(ModeName::Rectangle))
            .is_none()
    );
    assert!(
        cx.debug_bounds(overlay_selector(ModeName::Window))
            .is_none()
    );
}

/// The right-aligned delay list opens with its chosen row over the field,
/// 6 DIPs above the field's top (row 36 over field 32, plus the list's 4 of padding), and its
/// right edge aligned flush with the trigger's right edge.
#[gpui::test]
fn the_delay_list_opens_over_its_field(cx: &mut TestAppContext) {
    let core = FakeCore::start();
    let cx = open(cx, core.link(), settings("delay-align", false));
    cx.simulate_resize(size(px(660.0), px(home::HOME_HEIGHT)));
    draw(cx);
    let field = cx.debug_bounds(home::DELAY_SELECTOR).expect("a delay");
    click(cx, field);
    cx.executor().advance_clock(Duration::from_millis(400));
    draw(cx);
    let list = cx
        .debug_bounds(Box::leak(
            format!("{}-list", home::DELAY_SELECTOR).into_boxed_str(),
        ))
        .expect("the open list");
    // 6 above the field, or the window's top edge for a field nearer to it than that.
    let expected = (f32::from(field.top()) - 6.0).max(0.0);
    assert_eq!(f32::from(list.top()), expected, "{field:?} {list:?}");
    assert_eq!(list.right(), field.right(), "{field:?} {list:?}");
    assert!(
        list.left() <= field.left(),
        "list covers trigger: {field:?} {list:?}"
    );
}

/// Home's unified `LayerOnMicaBaseAlt` sheet sits directly beneath the 32-DIP title bar,
/// hosting the balanced 44-DIP command bar (left `[+ New v]` + `[Modes]`, right `[No delay v]`)
/// and the 404-DIP stage inside one continuous flat-edged surface.
#[gpui::test]
fn unified_sheet_and_balanced_44px_command_bar_layout(cx: &mut TestAppContext) {
    use snip_ui::widgets::title_bar::{CAPTION_MIN_SELECTOR, TITLE_BAR_HEIGHT, TITLE_BAR_SELECTOR};

    let core = FakeCore::start();
    let cx = open(cx, core.link(), settings("unified-sheet", false));
    cx.simulate_resize(size(px(660.0), px(home::HOME_HEIGHT)));
    draw(cx);

    let title = cx
        .debug_bounds(TITLE_BAR_SELECTOR)
        .expect("32-DIP title bar");
    let more = cx.debug_bounds(home::MORE_SELECTOR).expect("More button");
    let min_cap = cx
        .debug_bounds(CAPTION_MIN_SELECTOR)
        .expect("Minimize caption");
    let sheet = cx
        .debug_bounds(home::SHEET_SELECTOR)
        .expect("unified LayerOnMicaBaseAlt sheet");
    let bar = cx
        .debug_bounds(home::COMMAND_BAR_SELECTOR)
        .expect("44-DIP command bar");
    let new = cx.debug_bounds(home::NEW_SELECTOR).expect("New button");
    let modes = cx.debug_bounds(home::MODE_SELECTOR).expect("Modes");
    let delay = cx.debug_bounds(home::DELAY_SELECTOR).expect("Delay");

    assert_eq!(TITLE_BAR_HEIGHT, 32.0);
    assert_eq!(home::BAR_H, 44.0);
    assert_eq!(home::HOME_HEIGHT, 506.0);
    assert_eq!(f32::from(title.size.height), TITLE_BAR_HEIGHT);
    assert_eq!(f32::from(more.size.height), 28.0);
    assert_eq!(f32::from(more.center().y), 16.0);
    assert_eq!(more.center().y, min_cap.center().y);
    assert_eq!(f32::from(bar.size.height), home::BAR_H);
    assert_eq!(f32::from(bar.top()), TITLE_BAR_HEIGHT);
    assert_eq!(f32::from(sheet.top()), TITLE_BAR_HEIGHT + home::BAR_H);
    assert_eq!(f32::from(sheet.bottom()), home::HOME_HEIGHT);
    assert_eq!(f32::from(modes.top()), TITLE_BAR_HEIGHT + 6.0);
    assert_eq!(f32::from(delay.top()), TITLE_BAR_HEIGHT + 6.0);
    assert!(new.top() >= bar.top() && new.bottom() <= bar.bottom());
    assert!(modes.top() >= bar.top() && modes.bottom() <= bar.bottom());
    assert!(delay.top() >= bar.top() && delay.bottom() <= bar.bottom());
    assert!(
        delay.left() > modes.right() + px(20.0),
        "spacer separates left cluster from right-aligned Delay: {modes:?} vs {delay:?}"
    );
    let gear = cx
        .debug_bounds(home::SETTINGS_SELECTOR)
        .expect("Settings gear");
    assert_eq!(f32::from(gear.top()), TITLE_BAR_HEIGHT + 6.0);
    assert!(
        (f32::from(gear.left() - delay.right()) - 8.0).abs() < 1.0,
        "the gear follows Delay 8 DIP on: {delay:?} vs {gear:?}"
    );
    assert!(
        (f32::from(gear.right()) - (660.0 - 16.0)).abs() < 1.0,
        "the gear sits flush to the 16-DIP right padding: {gear:?}"
    );
}

/// The Full screen chip is clear of both windows.
#[gpui::test]
fn the_full_screen_chip_is_clear_of_the_windows(cx: &mut TestAppContext) {
    use snip_ui::widgets::scene::{FULL_SCREEN_CHIP_SELECTOR, WINDOW_SELECTORS};
    let core = FakeCore::start();
    let cx = open(cx, core.link(), settings("chip", false));
    let full = cx
        .debug_bounds(home::mode_selector(ModeName::FullScreen))
        .expect("a Full screen segment");
    click(cx, full);
    cx.executor().advance_clock(Duration::from_millis(400));
    draw(cx);
    let chip = cx
        .debug_bounds(FULL_SCREEN_CHIP_SELECTOR)
        .expect("the chip");
    for window in WINDOW_SELECTORS {
        let w = cx.debug_bounds(window).expect("a window");
        assert!(!chip.intersects(&w), "{chip:?} over {w:?}");
    }
}

/// Core that says the shortcuts are paused until it goes away, and counts the `Resume`s
/// that reach it.
#[derive(Default)]
struct GoingAway {
    gone: AtomicBool,
    resumes: AtomicU32,
}

impl CoreLink for GoingAway {
    fn send(&self, request: Request) -> Result<Reply, IpcError> {
        match request {
            Request::Status if !self.gone.load(Ordering::Relaxed) => Ok(Reply::Status {
                paused: true,
                recording: false,
                hook_alive: true,
                version: "test".into(),
                always: Always::Off,
                failed_shortcuts: vec![],
                first_run_done: true,
            }),
            Request::Resume => {
                self.resumes.fetch_add(1, Ordering::Relaxed);
                Err(IpcError::NoServer)
            }
            _ => Err(IpcError::NoServer),
        }
    }

    fn start_if_needed(&self) -> bool {
        true
    }
}

/// The paused bar gives way to "not running" (Core went away): a click where Resume was,
/// once the bars have crossed, lands on the new bar, never on the Resume fading out.
fn a_bar_going_away_takes_no_clicks(reduce: bool, tag: &str, cx: &mut TestAppContext) {
    let core = Arc::new(GoingAway::default());
    let cx = open(cx, core.clone(), settings(tag, false));
    cx.update(|_, cx| cx.set_reduce_motion(reduce));
    draw(cx);
    let resume = cx.debug_bounds(home::RESUME_SELECTOR).expect("Resume");

    core.gone.store(true, Ordering::Relaxed);
    cx.deactivate_window();
    cx.update(|window, _| window.activate_window());
    draw(cx);
    assert!(cx.debug_bounds(home::PROBLEM_SELECTOR).is_some());

    // The 83 ms cross-fade is over.
    cx.executor().advance_clock(Duration::from_millis(100));
    draw(cx);
    cx.simulate_click(resume.center(), Modifiers::default());
    cx.run_until_parked();
    assert_eq!(core.resumes.load(Ordering::Relaxed), 0);
}

#[gpui::test]
fn a_bar_going_away_takes_no_clicks_with_animations(cx: &mut TestAppContext) {
    a_bar_going_away_takes_no_clicks(false, "bar-away-on", cx);
}

#[gpui::test]
fn a_bar_going_away_takes_no_clicks_without_animations(cx: &mut TestAppContext) {
    a_bar_going_away_takes_no_clicks(true, "bar-away-off", cx);
}

/// Where the InfoBar's top is now (it slides with its opacity, both from one value).
fn bar_top(cx: &mut VisualTestContext) -> f32 {
    let bar = cx
        .debug_bounds(home::INFO_BAR_SELECTOR)
        .expect("the InfoBar");
    f32::from(bar.origin.y)
}

/// The paused bar, sent away and called back halfway, turns from where it got to: no jump
/// in its opacity (its slide is drawn from the same value, so the slide shows it).
#[gpui::test]
fn an_info_bar_called_back_halfway_turns_without_a_jump(cx: &mut TestAppContext) {
    let core = FakeCore::start();
    core.paused.store(true, Ordering::Relaxed);
    let cx = open(cx, core.link(), settings("bar-back", false));
    cx.executor().advance_clock(Duration::from_millis(400));
    draw(cx);
    let at_rest = bar_top(cx);

    // Resumed: the bar leaves; halfway through its 167 ms it is called back (paused again).
    core.paused.store(false, Ordering::Relaxed);
    let resume = cx.debug_bounds(home::RESUME_SELECTOR).expect("Resume");
    click(cx, resume);
    cx.executor().advance_clock(Duration::from_millis(83));
    draw(cx);
    let halfway = bar_top(cx);
    assert!(
        halfway < at_rest,
        "the bar is on its way up: {halfway} vs {at_rest}"
    );

    core.paused.store(true, Ordering::Relaxed);
    cx.deactivate_window();
    cx.update(|window, _| window.activate_window());
    draw(cx);
    let turned = bar_top(cx);
    assert!(
        (turned - halfway).abs() < 0.5,
        "the bar turns where it was: {turned} vs {halfway}"
    );

    // It ends where it started.
    cx.executor().advance_clock(Duration::from_millis(400));
    draw(cx);
    assert!((bar_top(cx) - at_rest).abs() < 0.01);
}

/// While the two-line "Shortcuts are paused" InfoBar is visible at Home's default height, the
/// hero scene sits cleanly below the InfoBar with breathing room and the keys stay inside
/// the stage sheet.
#[gpui::test]
fn paused_info_bar_never_overlaps_the_scene(cx: &mut TestAppContext) {
    let core = FakeCore::start();
    core.paused.store(true, Ordering::Relaxed);
    let cx = open(cx, core.link(), settings("bar-no-overlap", false));
    cx.simulate_resize(size(px(660.0), px(home::HOME_HEIGHT)));
    cx.executor().advance_clock(Duration::from_millis(400));
    draw(cx);

    let bar = cx
        .debug_bounds(home::INFO_BAR_SELECTOR)
        .expect("paused InfoBar");
    let scene = cx.debug_bounds(home::SCENE_SELECTOR).expect("hero scene");
    let keys = cx.debug_bounds(home::NEW_KEY_SELECTOR).expect("keys row");
    let sheet = cx.debug_bounds(home::SHEET_SELECTOR).expect("stage sheet");
    assert!(
        scene.top() >= bar.bottom() + px(12.0),
        "scene must sit at least 12 DIPs below InfoBar: bar={bar:?}, scene={scene:?}"
    );
    assert!(
        keys.bottom() <= sheet.bottom(),
        "keys row must fit inside stage sheet: keys={keys:?}, sheet={sheet:?}"
    );
}

/// How strongly a tooltip shows in the window, as last drawn.
fn tip_opacity(cx: &mut VisualTestContext) -> Option<f32> {
    cx.update(|window, cx| tooltip::tip_opacity(window, cx))
}

/// Rests the pointer on New until its tooltip shows in full, then moves it away and draws
/// the frame in which GPUI drops the tooltip.
fn rest_on_new_then_leave(cx: &mut VisualTestContext) {
    let new = cx.debug_bounds(home::NEW_SELECTOR).expect("New");
    cx.simulate_mouse_move(new.center(), None, Modifiers::default());
    cx.executor().advance_clock(tooltip::tip_delay());
    draw(cx);
    cx.executor().advance_clock(tooltip::TIP_FADE);
    draw(cx);
    assert_eq!(tip_opacity(cx), Some(1.0), "New's tooltip shows in full");

    let away = point(new.center().x, new.bottom() + px(200.0));
    cx.simulate_mouse_move(away, None, Modifiers::default());
    draw(cx);
}

/// A tooltip fades out as the renderer's do once the pointer leaves: still drawn, at about
/// half its strength 83 ms on (linear), gone at 167 ms.
#[gpui::test]
fn a_tooltip_fades_out_after_the_pointer_leaves(cx: &mut TestAppContext) {
    let core = FakeCore::start();
    let cx = open(cx, core.link(), settings("tip-out", false));
    cx.update(|_, cx| cx.set_reduce_motion(false));
    rest_on_new_then_leave(cx);
    assert_eq!(
        tip_opacity(cx),
        Some(1.0),
        "still drawn as the pointer leaves"
    );

    cx.executor().advance_clock(Duration::from_millis(83));
    draw(cx);
    let half = tip_opacity(cx).expect("still drawn at 83 ms");
    assert!((half - 0.5).abs() < 0.02, "about half at 83 ms: {half}");

    cx.executor().advance_clock(Duration::from_millis(84));
    draw(cx);
    assert_eq!(tip_opacity(cx), None, "gone at 167 ms");
    cx.update(|window, cx| {
        let _ = window.simulate_next_frame(cx);
    });
    draw(cx);
    assert_eq!(
        cx.update(|window, cx| window.simulate_next_frame(cx)),
        0,
        "nothing runs once it has gone"
    );
}

/// With Windows' animation effects off, a tooltip goes at once.
#[gpui::test]
fn a_tooltip_goes_at_once_without_animations(cx: &mut TestAppContext) {
    let core = FakeCore::start();
    let cx = open(cx, core.link(), settings("tip-out-reduced", false));
    cx.update(|_, cx| cx.set_reduce_motion(true));
    rest_on_new_then_leave(cx);
    assert_eq!(tip_opacity(cx), None, "gone as the pointer leaves");
}

/// Once one toolbar tooltip has opened — even if the user dwells reading it for a full second
/// while the window sits idle — sliding onto an adjacent control opens its tooltip immediately
/// at full opacity, and leaving the toolbar for longer than `TIP_WARM_WINDOW` cools back to the
/// cold hover delay and fade-in.
#[gpui::test]
fn adjacent_toolbar_hover_opens_warm_tooltip_immediately(cx: &mut TestAppContext) {
    let core = FakeCore::start();
    let cx = open(cx, core.link(), settings("tip-warm", false));
    cx.update(|_, cx| cx.set_reduce_motion(false));

    let new = cx.debug_bounds(home::NEW_SELECTOR).expect("New");
    cx.simulate_mouse_move(new.center(), None, Modifiers::default());
    cx.executor().advance_clock(tooltip::tip_delay());
    draw(cx);
    cx.executor().advance_clock(tooltip::TIP_FADE);
    draw(cx);
    assert_eq!(tip_opacity(cx), Some(1.0), "cold tooltip faded in");

    // Dwell 1 full second reading the open tooltip with zero frames drawn in between.
    cx.executor().advance_clock(Duration::from_secs(1));

    // Slide straight onto the unselected Window mode segment: warm handoff still opens at full
    // opacity right after TIP_WARM_DELAY without waiting tip_delay() + TIP_FADE.
    let win_seg = cx
        .debug_bounds(home::mode_selector(ModeName::Window))
        .expect("Window segment");
    cx.simulate_mouse_move(win_seg.center(), None, Modifiers::default());
    draw(cx);
    cx.executor().advance_clock(tooltip::TIP_WARM_DELAY);
    draw(cx);
    assert_eq!(
        tip_opacity(cx),
        Some(1.0),
        "warm adjacent tooltip opens at 1.0 after 1 s dwell without fade-in delay"
    );

    // Move away from all controls and let both fade-out and TIP_WARM_WINDOW expire: the next
    // hover cools back down to the cold delay (does not open after TIP_WARM_DELAY).
    let away = point(win_seg.center().x, win_seg.bottom() + px(200.0));
    cx.simulate_mouse_move(away, None, Modifiers::default());
    draw(cx);
    cx.executor()
        .advance_clock(tooltip::TIP_WARM_WINDOW + tooltip::TIP_FADE + Duration::from_millis(50));
    draw(cx);
    assert_eq!(tip_opacity(cx), None, "cooled down and dismissed");

    let full_seg = cx
        .debug_bounds(home::mode_selector(ModeName::FullScreen))
        .expect("FullScreen segment");
    cx.simulate_mouse_move(full_seg.center(), None, Modifiers::default());
    draw(cx);
    cx.executor().advance_clock(tooltip::TIP_WARM_DELAY);
    draw(cx);
    assert_eq!(
        tip_opacity(cx),
        None,
        "after cooling down, tooltip waits for full cold hover delay"
    );

    // Finish opening FullScreen's cold tooltip under reduced motion, leave through empty space
    // for 80 ms (< TIP_WARM_WINDOW), and confirm warm handoff still works when landing on New.
    cx.update(|_, cx| cx.set_reduce_motion(true));
    cx.executor().advance_clock(tooltip::tip_delay());
    draw(cx);
    assert_eq!(tip_opacity(cx), Some(1.0), "open under reduced motion");
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.simulate_mouse_move(away, None, Modifiers::default());
    draw(cx);
    assert_eq!(
        tip_opacity(cx),
        None,
        "dismissed at once under reduced motion"
    );
    cx.executor().advance_clock(Duration::from_millis(80));
    cx.simulate_mouse_move(new.center(), None, Modifiers::default());
    draw(cx);
    cx.executor().advance_clock(tooltip::TIP_WARM_DELAY);
    draw(cx);
    assert_eq!(
        tip_opacity(cx),
        Some(1.0),
        "gap crossing within TIP_WARM_WINDOW opens warm tooltip under reduced motion too"
    );
}
