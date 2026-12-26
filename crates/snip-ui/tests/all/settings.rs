//! The settings window, headless: GPUI's test platform draws no window on
//! the screen. The settings file is a test's own under cargo's target folder, never the
//! user's; Core is a fake pipe server on a pipe name of the test's own.

// A test program: unwrapping is how it reports failure.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gpui::{Bounds, Entity, Modifiers, Pixels, TestAppContext, VisualTestContext, px, size};
use snip_ipc::{Always, IpcError, Reply, Request, Server};
use snip_settings::{AfterStop, ModeName, Notification, RectangleZones, Settings};
use snip_ui::Page;
use snip_ui::client::{CoreClient, CoreLink, SettingsStore};
use snip_ui::settings::{
    FINISH_SETUP_SELECTOR, KeySource, Listening, SETUP_SELECTOR, SettingsWindow, always_selector,
    failed_selector, nav_selector, page_selector, setting_selector,
};
use snip_ui::widgets::card::{SUMMARY_TILE_ACTIVE_SELECTOR, SUMMARY_TILE_MUTED_SELECTOR};
use snip_ui::widgets::shortcut_recorder::RecorderEvent;

use crate::common::{self, Quiet, draw};

/// A fake Core: answers `Status` (not paused, with the "always" state and failed shortcuts
/// it was given) and everything else with `Ok`, and keeps every request but `Status`.
struct FakeCore {
    _server: Server,
    seen: Arc<Mutex<Vec<Request>>>,
    pipe: String,
}

impl FakeCore {
    fn start() -> FakeCore {
        FakeCore::with_status(Always::Off, vec![])
    }

    fn with_status(always: Always, failed_shortcuts: Vec<String>) -> FakeCore {
        FakeCore::with_state(always, failed_shortcuts, true)
    }

    fn with_state(always: Always, failed_shortcuts: Vec<String>, first_run_done: bool) -> FakeCore {
        let pipe = common::random_name("snip-ui-settings-test");
        let seen = Arc::new(Mutex::new(Vec::new()));
        let paused = Arc::new(AtomicBool::new(false));
        let log = Arc::clone(&seen);
        let is_paused = Arc::clone(&paused);
        let server = Server::listen(&pipe, move |r| match r {
            Request::Status => Reply::Status {
                audio: Some(snip_ipc::RecordingAudio {
                    microphone: false,
                    system_sound: true,
                }),
                paused: is_paused.load(Ordering::Relaxed),
                recording: false,
                hook_alive: true,
                version: "test".into(),
                always: always.clone(),
                failed_shortcuts: failed_shortcuts.clone(),
                first_run_done,
            },
            other => {
                match other {
                    Request::Pause => is_paused.store(true, Ordering::Relaxed),
                    Request::Resume => is_paused.store(false, Ordering::Relaxed),
                    _ => {}
                }
                log.lock().unwrap().push(other);
                Reply::Ok
            }
        })
        .unwrap();
        FakeCore {
            _server: server,
            seen,
            pipe,
        }
    }

    fn seen(&self) -> Vec<Request> {
        self.seen.lock().unwrap().clone()
    }

    fn link(&self) -> Arc<dyn CoreLink> {
        common::link(self.pipe.clone())
    }

    /// The settings file at `path`, Core told of each change over the fake's pipe.
    fn store(&self, path: &Path) -> SettingsStore {
        SettingsStore::open(
            Some(path.to_owned()),
            Box::new(CoreClient::on_pipe(self.pipe.clone())),
        )
    }

    /// Waits until Core has been told the settings changed; the telling runs on a thread of
    /// its own. 5 s is only an upper bound for a slow machine.
    fn wait_for_settings_changed(&self) {
        let end = Instant::now() + Duration::from_secs(5);
        while Instant::now() < end {
            if self
                .seen
                .lock()
                .unwrap()
                .contains(&Request::SettingsChanged)
            {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("Core was not told the settings changed");
    }
}

fn scratch(tag: &str, text: Option<&str>) -> (PathBuf, PathBuf) {
    common::scratch("settings", tag, text)
}

fn read(path: &Path) -> Settings {
    snip_settings::parse(&std::fs::read_to_string(path).unwrap()).unwrap()
}

/// Opens the settings window on GPUI's test platform at the settings window's size and
/// draws its first frame.
fn open<'a>(
    cx: &'a mut TestAppContext,
    core: &FakeCore,
    path: &Path,
    page: Option<Page>,
) -> (Entity<SettingsWindow>, &'a mut VisualTestContext) {
    let link = core.link();
    let store = core.store(path);
    let (view, cx) =
        cx.add_window_view(|window, cx| SettingsWindow::new(link, store, page, window, cx));
    cx.simulate_resize(size(px(1000.0), px(700.0)));
    draw(cx);
    (view, cx)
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

fn setting_bounds(cx: &mut VisualTestContext, key: &str) -> Option<Bounds<Pixels>> {
    cx.debug_bounds(leak(setting_selector(key)))
}

fn shown(cx: &mut VisualTestContext, page: Page) -> bool {
    cx.debug_bounds(leak(page_selector(page))).is_some()
}

/// The folder rows' names are read off the UI thread as the window is made, while the
/// first page (General) shows none of them: the Screenshots and Recording pages' first
/// frames then read no known folder.
#[gpui::test]
fn the_folder_names_are_read_before_their_pages_show(cx: &mut TestAppContext) {
    let core = FakeCore::start();
    let (dir, path) = scratch("folders-ahead", None);
    let (view, cx) = open(cx, &core, &path, None);
    assert!(shown(cx, Page::General));
    cx.run_until_parked();
    assert!(cx.update(|_, cx| view.read(cx).folder_names_read(cx)));
    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
fn show_tray_icon_writes_the_file_and_tells_core(cx: &mut TestAppContext) {
    let core = FakeCore::start();
    let (dir, path) = scratch("tray", None);
    let (_, cx) = open(cx, &core, &path, None);
    assert!(shown(cx, Page::General), "General is the first page");

    click(cx, &setting_selector("general.tray_icon"));

    // The click shows at once; the write runs off the UI thread, done once `draw` returns.
    assert!(read(&path).general.tray_icon);
    let text = std::fs::read_to_string(&path).unwrap();
    assert_eq!(
        text, "[general]\ntray_icon = true\n",
        "only the changed key"
    );
    core.wait_for_settings_changed();
    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
fn settings_file_problems_keep_hand_edits_until_an_explicit_retry(cx: &mut TestAppContext) {
    use snip_ui::settings::{PROBLEM_SELECTOR, RETRY_SELECTOR};

    let core = FakeCore::start();
    let (dir, path) = scratch("retry", Some("[general]\ntray_icon = false\n"));
    let (_, cx) = open(cx, &core, &path, None);
    cx.update(|_, cx| cx.set_reduce_motion(true));
    cx.simulate_resize(snip_ui::main_window::min_size());
    draw(cx);
    std::fs::write(&path, "[broken").unwrap();
    click(cx, &setting_selector("general.tray_icon"));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "[broken");
    let retry = cx.debug_bounds(RETRY_SELECTOR).expect("retry action");
    let bar = cx.debug_bounds(PROBLEM_SELECTOR).expect("write failure");
    assert!(retry.right() <= bar.right() && retry.bottom() <= bar.bottom());

    cx.deactivate_window();
    let repaired = "# hand edit\n[general]\nstart_at_sign_in = false\n";
    std::fs::write(&path, repaired).unwrap();
    cx.update(|window, _| window.activate_window());
    draw(cx);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), repaired);
    click(cx, RETRY_SELECTOR);
    assert!(cx.debug_bounds(PROBLEM_SELECTOR).is_none());
    assert!(read(&path).general.tray_icon);
    assert!(!read(&path).general.start_at_sign_in);
    assert!(
        std::fs::read_to_string(&path)
            .unwrap()
            .contains("# hand edit")
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The page reads the file again before it writes, so a key Core wrote while
/// the window was open stays as Core wrote it.
#[gpui::test]
fn a_write_keeps_a_key_core_wrote_meanwhile(cx: &mut TestAppContext) {
    let core = FakeCore::start();
    let (dir, path) = scratch("d2", Some("[screenshots]\nmode = \"rectangle\"\n"));
    let (_, cx) = open(cx, &core, &path, None);

    // Core remembers the last mode used.
    std::fs::write(&path, "[screenshots]\nmode = \"window\"\n").unwrap();
    click(cx, &setting_selector("general.tray_icon"));

    let s = read(&path);
    assert!(s.general.tray_icon);
    assert_eq!(s.screenshots.mode, ModeName::Window);
    let _ = std::fs::remove_dir_all(&dir);
}

/// `settings <page>` opens that page, and asks an open window to show it.
#[gpui::test]
fn the_page_asked_for_is_shown(cx: &mut TestAppContext) {
    let core = FakeCore::start();
    let (dir, path) = scratch("pages", None);
    let (view, cx) = open(cx, &core, &path, Some(Page::About));
    assert!(shown(cx, Page::About));
    assert!(!shown(cx, Page::General));

    for page in [
        Page::Text,
        Page::Shortcuts,
        Page::Screenshots,
        Page::Recording,
    ] {
        cx.update(|_, cx| view.update(cx, |v, cx| v.show_page(page, cx)));
        draw(cx);
        assert!(shown(cx, page), "{page:?} is shown");
        assert!(!shown(cx, Page::About));
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Opens the settings window at `page`, tall enough that every row shows without scrolling.
fn open_tall<'a>(
    cx: &'a mut TestAppContext,
    core: &FakeCore,
    path: &Path,
    page: Page,
) -> &'a mut VisualTestContext {
    let (_, cx) = open(cx, core, path, Some(page));
    cx.simulate_resize(size(px(1000.0), px(1400.0)));
    draw(cx);
    assert!(shown(cx, page));
    cx
}

/// The Recording page: the folder card first, then the switches and the frame rate, in
/// order.
#[gpui::test]
fn the_recording_page_lists_its_rows_in_order(cx: &mut TestAppContext) {
    let core = FakeCore::start();
    let (dir, path) = scratch("recording-rows", None);
    let cx = open_tall(cx, &core, &path, Page::Recording);
    assert!(
        setting_bounds(cx, "recording.folder_more").is_some(),
        "the folder's More menu"
    );

    let rows = [
        "recording.folder",
        "recording.enabled",
        "recording.auto_save",
        "recording.system_sound",
        "recording.microphone",
        "recording.fps",
        "recording.pointer",
        "recording.countdown",
        "recording.after_stop",
    ];
    let mids: Vec<f32> = rows
        .iter()
        .map(|key| {
            let b = setting_bounds(cx, key).unwrap_or_else(|| panic!("no {key} on the page"));
            f32::from(b.center().y)
        })
        .collect();
    for (i, pair) in mids.windows(2).enumerate() {
        assert!(
            pair[0] < pair[1],
            "{} comes before {}: {mids:?}",
            rows[i],
            rows[i + 1]
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Each switch of the Recording page writes its own key, Frame rate writes `fps` and After
/// a recording writes `after_stop`.
#[gpui::test]
fn the_recording_switches_and_frame_rate_write_their_keys(cx: &mut TestAppContext) {
    let core = FakeCore::start();
    let (dir, path) = scratch("recording-keys", None);
    let cx = open_tall(cx, &core, &path, Page::Recording);

    click(cx, &setting_selector("recording.system_sound"));
    assert!(!read(&path).recording.system_sound);
    click(cx, &setting_selector("recording.microphone"));
    assert!(read(&path).recording.microphone);
    click(cx, &setting_selector("recording.pointer"));
    assert!(!read(&path).recording.pointer);
    click(cx, &setting_selector("recording.countdown"));
    assert!(!read(&path).recording.countdown);
    // "Automatically save screen recordings", on by default.
    assert!(read(&path).recording.auto_save);
    click(cx, &setting_selector("recording.auto_save"));
    assert!(!read(&path).recording.auto_save);

    // Open the list, move from 60 down to 30, choose it.
    click(cx, &setting_selector("recording.fps"));
    cx.simulate_keystrokes("down enter");
    draw(cx);
    assert!(
        std::fs::read_to_string(&path)
            .unwrap()
            .contains("fps = 30\n")
    );
    // From "Open it for review" (the default) down to "Show a notification".
    assert_eq!(read(&path).recording.after_stop, AfterStop::Review);
    click(cx, &setting_selector("recording.after_stop"));
    cx.simulate_keystrokes("down enter");
    draw(cx);
    assert!(
        std::fs::read_to_string(&path)
            .unwrap()
            .contains("after_stop = \"notify\"\n")
    );

    click(cx, &setting_selector("recording.enabled"));
    let s = read(&path);
    assert!(!s.recording.enabled);
    assert!(s.recording.microphone && !s.recording.pointer && s.recording.fps == 30);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The Shortcuts page shows the Record rows while recording is on (its default), and none
/// with `recording.enabled = false`.
#[gpui::test]
fn the_record_rows_show_only_while_recording_is_on(app: &mut TestAppContext) {
    let core = FakeCore::start();
    let (dir, path) = scratch("record-rows-on", None);
    let cx = open_tall(app, &core, &path, Page::Shortcuts);
    for key in ["shortcuts.record.keys", "shortcuts.extra_record.keys"] {
        assert!(setting_bounds(cx, key).is_some(), "on: {key}");
    }
    let _ = std::fs::remove_dir_all(&dir);

    let (dir, path) = scratch("record-rows-off", Some("[recording]\nenabled = false\n"));
    let cx = open_tall(app, &core, &path, Page::Shortcuts);
    assert!(setting_bounds(cx, "shortcuts.screenshot.keys").is_some());
    for key in ["shortcuts.record.keys", "shortcuts.extra_record.keys"] {
        assert!(setting_bounds(cx, key).is_none(), "off: {key}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// What hangs under "Show a preview after a capture or recording"
/// (General, Notifications) folds with it. The error switch sits right under it; the
/// preview's style, Do Not Disturb and time hang under both, so with the preview off they
/// stay for error notices, and fold only once the error switch is off too.
#[gpui::test]
fn the_preview_rows_fold_when_both_preview_switches_are_off(cx: &mut TestAppContext) {
    let core = FakeCore::start();
    let (dir, path) = scratch(
        "preview-fold",
        Some("[screenshots]\npreview = false\npreview_errors = true\nnotification = \"card\"\n"),
    );
    let cx = open_tall(cx, &core, &path, Page::General);
    // Do Not Disturb holds back Windows notifications only: no row for it with the card.
    assert!(setting_bounds(cx, "screenshots.notification_priority").is_none());
    let shared = ["screenshots.notification", "screenshots.preview_seconds"];
    let rows: Vec<&str> = ["screenshots.preview", "screenshots.preview_errors"]
        .into_iter()
        .chain(shared)
        .collect();
    let mids: Vec<f32> = rows
        .iter()
        .map(|key| {
            let b = setting_bounds(cx, key)
                .unwrap_or_else(|| panic!("no {key} with the error previews on"));
            f32::from(b.center().y)
        })
        .collect();
    for (i, pair) in mids.windows(2).enumerate() {
        assert!(
            pair[0] < pair[1],
            "{} comes before {}: {mids:?}",
            rows[i],
            rows[i + 1]
        );
    }

    click(cx, &setting_selector("screenshots.preview_errors"));
    assert!(!read(&path).screenshots.preview_errors);
    cx.executor().advance_clock(Duration::from_secs(2));
    draw(cx);
    assert!(setting_bounds(cx, "screenshots.preview_errors").is_some());
    for key in shared {
        assert!(
            setting_bounds(cx, key).is_none(),
            "{key} folds with both switches off"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// The preview serves recordings too, so its rows are General's Notifications section, not
/// the Screenshots page's; they still write their `[screenshots]` keys.
#[gpui::test]
fn the_general_page_holds_the_notifications(cx: &mut TestAppContext) {
    let core = FakeCore::start();
    let (dir, path) = scratch("general-notifications", None);
    let (view, cx) = open(cx, &core, &path, None);
    cx.simulate_resize(size(px(1000.0), px(1400.0)));
    draw(cx);
    assert!(shown(cx, Page::General));
    assert!(
        setting_bounds(cx, "general.pause").is_none(),
        "no redundant lower pause switch on General"
    );
    let tray = setting_bounds(cx, "general.tray_icon").expect("the tray switch on General");
    let preview = setting_bounds(cx, "screenshots.preview").expect("the preview switch on General");
    assert!(
        tray.center().y < preview.center().y,
        "after the General switches"
    );

    click(cx, &setting_selector("screenshots.preview"));
    assert!(!read(&path).screenshots.preview);
    click(cx, &setting_selector("screenshots.notification"));
    cx.executor().advance_clock(Duration::from_millis(300));
    draw(cx);
    cx.simulate_keystrokes("down enter");
    draw(cx);
    let s = read(&path);
    assert_eq!(s.screenshots.notification, Notification::Card);
    assert!(!s.screenshots.preview, "the preview switch kept");

    cx.update(|_, cx| view.update(cx, |v, cx| v.show_page(Page::Screenshots, cx)));
    cx.executor().advance_clock(Duration::from_secs(1));
    draw(cx);
    assert!(shown(cx, Page::Screenshots));
    for key in ["screenshots.preview", "screenshots.notification"] {
        assert!(
            setting_bounds(cx, key).is_none(),
            "{key} is not on the Screenshots page"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// About's Copy version puts the program's name and version on the clipboard.
#[gpui::test]
fn copy_version_puts_name_and_version_on_the_clipboard(cx: &mut TestAppContext) {
    let core = FakeCore::start();
    let (dir, path) = scratch("copy-version", None);
    let (_, cx) = open(cx, &core, &path, Some(Page::About));

    click(cx, &setting_selector("about.copy_version"));

    let copied = cx.read_from_clipboard().and_then(|item| item.text());
    assert_eq!(
        copied.as_deref(),
        Some(concat!("Facet ", env!("CARGO_PKG_VERSION")))
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// Core could not register a shortcut: the Shortcuts page names it.
#[gpui::test]
fn a_shortcut_core_could_not_register_has_its_line(cx: &mut TestAppContext) {
    let core = FakeCore::with_status(Always::Off, vec!["Ctrl+Alt+F10".into()]);
    let (dir, path) = scratch("failed", None);
    let (_, cx) = open(cx, &core, &path, Some(Page::Shortcuts));
    assert!(shown(cx, Page::Shortcuts));

    assert!(
        cx.debug_bounds(leak(failed_selector("Ctrl+Alt+F10")))
            .is_some(),
        "a line for the shortcut that failed"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// "Always use this tool for Win+Shift+S" waiting for the user's choice in Default apps:
/// the page says so and offers the button.
#[gpui::test]
fn needs_one_step_offers_default_apps(cx: &mut TestAppContext) {
    let step = Always::NeedsUserStep {
        step: snip_win::screenclip::CHOOSE_SNIP.into(),
    };
    let core = FakeCore::with_status(step, vec![]);
    let (dir, path) = scratch(
        "always",
        Some(
            "[shortcuts]
always_win_shift_s = true
",
        ),
    );
    let (_, cx) = open(cx, &core, &path, Some(Page::Shortcuts));

    assert!(
        cx.debug_bounds(leak(always_selector("needs-step")))
            .is_some()
    );
    assert!(setting_bounds(cx, "shortcuts.default_apps").is_some());
    let _ = std::fs::remove_dir_all(&dir);
}

/// Before first run is done the switch, on, waits for the setup: no step in Windows is
/// asked for (not even one Core still reports), and the setup bar shows above the page.
#[gpui::test]
fn before_setup_the_always_switch_waits_for_it(cx: &mut TestAppContext) {
    let stale = Always::NeedsUserStep {
        step: snip_win::screenclip::CHOOSE_SNIPPING_TOOL.into(),
    };
    let core = FakeCore::with_state(stale, vec![], false);
    let (dir, path) = scratch(
        "always-before-setup",
        Some("[shortcuts]\nalways_win_shift_s = true\n"),
    );
    let (_, cx) = open(cx, &core, &path, Some(Page::Shortcuts));

    assert!(
        cx.debug_bounds(leak(always_selector("after-setup")))
            .is_some()
    );
    assert!(setting_bounds(cx, "shortcuts.default_apps").is_none());
    assert!(cx.debug_bounds(SETUP_SELECTOR).is_some());
    assert!(cx.debug_bounds(FINISH_SETUP_SELECTOR).is_some());
    let _ = std::fs::remove_dir_all(&dir);
}

/// The test's keyboard: the recorder's keys come from the test, never from the user's.
#[derive(Clone, Default)]
struct FakeKeys {
    keys: Rc<RefCell<Option<async_channel::Sender<RecorderEvent>>>>,
    started: Rc<Cell<u32>>,
    ended: Rc<Cell<u32>>,
}

struct FakeListening(Rc<Cell<u32>>);

impl Listening for FakeListening {
    fn end(self: Box<Self>) {
        self.0.set(self.0.get() + 1);
    }
}

impl FakeKeys {
    fn install(view: &Entity<SettingsWindow>, cx: &mut VisualTestContext) -> Self {
        let keys = Self::default();
        let source = keys.source();
        cx.update(|_, cx| view.update(cx, |v, cx| v.set_key_source(source, cx)));
        keys
    }

    fn source(&self) -> KeySource {
        let me = self.clone();
        Rc::new(move |keys| {
            me.started.set(me.started.get() + 1);
            *me.keys.borrow_mut() = Some(keys);
            Ok(Box::new(FakeListening(Rc::clone(&me.ended))) as Box<dyn Listening>)
        })
    }

    fn press(&self, cx: &mut VisualTestContext, events: &[RecorderEvent]) {
        for e in events {
            self.keys
                .borrow()
                .as_ref()
                .expect("listening")
                .try_send(*e)
                .unwrap();
        }
        draw(cx);
    }
}

/// Clicking a shortcut and pressing new keys writes them; the keys come through snip-ui's
/// own capture, so Core is neither paused nor resumed meanwhile.
#[gpui::test]
fn a_recorded_shortcut_is_written_without_pausing_core(cx: &mut TestAppContext) {
    let core = FakeCore::start();
    let (dir, path) = scratch("record", None);
    let (view, cx) = open(cx, &core, &path, Some(Page::Shortcuts));
    assert!(setting_bounds(cx, "shortcuts.screenshot.caps").is_some());
    assert!(setting_bounds(cx, "shortcuts.screenshot.keys").is_some());
    assert!(setting_bounds(cx, "shortcuts.text_extractor.caps").is_some());
    let keys = FakeKeys::install(&view, cx);

    click(cx, &setting_selector("shortcuts.screenshot.keys"));
    assert_eq!(keys.started.get(), 1, "listening");
    // Left Ctrl, left Alt, F10.
    keys.press(
        cx,
        &[
            RecorderEvent::KeyDown(0xA2),
            RecorderEvent::KeyDown(0xA4),
            RecorderEvent::KeyDown(0x79),
        ],
    );

    assert_eq!(read(&path).shortcuts.screenshot.to_string(), "Ctrl+Alt+F10");
    assert_eq!(keys.ended.get(), 1, "listening ended with the shortcut");
    assert!(
        !core
            .seen()
            .iter()
            .any(|r| matches!(r, Request::Pause | Request::Resume)),
        "Core's pause state is left alone"
    );

    // Backspace on the extra key removes it; Esc on a main key keeps it.
    std::fs::write(
        &path,
        "[shortcuts]
screenshot = \"Ctrl+Alt+F10\"
extra_screenshot = \"F9\"
",
    )
    .unwrap();
    click(cx, &setting_selector("shortcuts.extra_screenshot.keys"));
    keys.press(cx, &[RecorderEvent::Backspace]);
    assert_eq!(read(&path).shortcuts.extra_screenshot, None);
    click(cx, &setting_selector("shortcuts.screenshot.keys"));
    keys.press(cx, &[RecorderEvent::KeyDown(0xA0), RecorderEvent::Escape]);
    assert_eq!(read(&path).shortcuts.screenshot.to_string(), "Ctrl+Alt+F10");
    assert_eq!(keys.ended.get(), 3);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A key still on its way from the last recording (its key-up swallowed when that one
/// ended) never lands in the next: F10 pressed alone records F10, not Ctrl+F10.
#[gpui::test]
fn a_key_from_the_last_recording_stays_out_of_the_next(cx: &mut TestAppContext) {
    let core = FakeCore::start();
    let (dir, path) = scratch("stale-key", None);
    let (view, cx) = open(cx, &core, &path, Some(Page::Shortcuts));
    let keys = FakeKeys::install(&view, cx);
    let caps = setting_selector("shortcuts.screenshot.keys");

    click(cx, &caps);
    let last = keys.keys.borrow().clone().expect("listening");
    click(cx, &caps);
    assert_eq!(keys.ended.get(), 1, "a second click stops listening");
    click(cx, &caps);
    assert_eq!(keys.started.get(), 2, "listening again");

    // Left Ctrl from the last recording, then F10 in this one.
    last.try_send(RecorderEvent::KeyDown(0xA2)).unwrap();
    keys.press(cx, &[RecorderEvent::KeyDown(0x79)]);

    assert_eq!(read(&path).shortcuts.screenshot.to_string(), "F10");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Esc only cancels: it writes nothing, so a key Core wrote while the recorder listened
/// stays as Core wrote it.
#[gpui::test]
fn esc_in_the_recorder_writes_nothing(cx: &mut TestAppContext) {
    let core = FakeCore::start();
    let (dir, path) = scratch(
        "esc",
        Some(
            "[shortcuts]
screenshot = \"Ctrl+Alt+F10\"
",
        ),
    );
    let (view, cx) = open(cx, &core, &path, Some(Page::Shortcuts));
    let keys = FakeKeys::install(&view, cx);

    click(cx, &setting_selector("shortcuts.screenshot.keys"));
    let meanwhile = "[shortcuts]
screenshot = \"Ctrl+Alt+F11\"
";
    std::fs::write(&path, meanwhile).unwrap();
    keys.press(cx, &[RecorderEvent::Escape]);

    assert_eq!(keys.ended.get(), 1, "Esc stops listening");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), meanwhile);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A shortcut that differs from its default has a Reset beside it, and only then; Reset
/// writes the default through the path a recorded shortcut takes, and goes.
#[gpui::test]
fn reset_shows_only_for_a_changed_shortcut_and_writes_its_default(cx: &mut TestAppContext) {
    let core = FakeCore::start();
    let (dir, path) = scratch(
        "reset",
        Some(
            "[shortcuts]
extra_screenshot = \"F9\"
",
        ),
    );
    let (_, cx) = open(cx, &core, &path, Some(Page::Shortcuts));
    let reset = |which: &str| leak(setting_selector(&format!("shortcuts.{which}.reset")));

    assert!(cx.debug_bounds(reset("extra_screenshot")).is_some());
    assert!(
        cx.debug_bounds(reset("screenshot")).is_none(),
        "a default key has none"
    );

    click(cx, reset("extra_screenshot"));

    assert_eq!(read(&path).shortcuts.extra_screenshot, None);
    assert!(cx.debug_bounds(reset("extra_screenshot")).is_none());
    let _ = std::fs::remove_dir_all(&dir);
}

/// The navigation pane keeps a fixed 220-DIP width below the integrated 32-DIP title bar,
/// with 40-DIP items (42-DIP pitch), a gliding `NavSelection` card, a 3×16 vertical accent
/// pill, and 36-DIP horizontal page padding inside the layer (including at narrow widths).
#[gpui::test]
fn the_navigation_matches_fixed_220_sidebar_and_title_bar(cx: &mut TestAppContext) {
    use snip_ui::settings::{NAV_PILL_SELECTOR, NAV_SELECTION_SELECTOR};
    use snip_ui::widgets::title_bar::{TITLE_BAR_HEIGHT, TITLE_BAR_SELECTOR};

    let core = FakeCore::start();
    let (dir, path) = scratch("nav-width", None);
    let (_, cx) = open(cx, &core, &path, None);

    // Integrated 32-DIP title bar sits above the nav and layer.
    let tb = cx
        .debug_bounds(TITLE_BAR_SELECTOR)
        .expect("integrated 32-DIP title bar");
    assert_eq!(f32::from(tb.size.height), TITLE_BAR_HEIGHT);

    // Fixed 220-DIP pane with 10-DIP side insets and 8-DIP top inset -> item spans 10..210,
    // starting at y = 40 below the 32-DIP bar, 40-DIP item height, 42-DIP pitch.
    let general = cx
        .debug_bounds(leak(nav_selector(Page::General)))
        .expect("a General item");
    let keys = cx
        .debug_bounds(leak(nav_selector(Page::Shortcuts)))
        .expect("a Shortcuts item");
    assert_eq!(f32::from(general.left()), 10.0);
    assert_eq!(f32::from(general.right()), 210.0);
    assert_eq!(
        f32::from(general.top()),
        TITLE_BAR_HEIGHT + 8.0,
        "nav starts 8 DIPs below 32-DIP title bar: {general:?}"
    );
    assert_eq!(f32::from(general.size.height), 40.0);
    assert_eq!(f32::from(keys.top() - general.top()), 42.0);

    let sel = cx
        .debug_bounds(NAV_SELECTION_SELECTOR)
        .expect("the gliding navigation selection card");
    assert_eq!(sel.top(), general.top());
    assert_eq!(f32::from(sel.size.height), 40.0);

    let pill = cx
        .debug_bounds(NAV_PILL_SELECTOR)
        .expect("the navigation pill");
    assert_eq!(f32::from(pill.size.width), 3.0);
    assert_eq!(f32::from(pill.size.height), 16.0);

    // Page padding is 36 DIPs inside the layer (1-DIP left border at x = 220).
    let title = cx
        .debug_bounds(leak(page_selector(Page::General)))
        .expect("the General title block");
    assert_eq!(f32::from(title.left()), 221.0);
    let summary = setting_bounds(cx, "general.summary.card")
        .or_else(|| setting_bounds(cx, "general.tray_icon"));
    if let Some(card) = summary {
        assert!(
            f32::from(card.left()) >= 221.0 + 36.0,
            "content respects 36-DIP page padding: {card:?}"
        );
    }

    // Narrow window (760 DIPs): sidebar stays visible at 220 DIPs (no LeftMinimal collapse).
    cx.simulate_resize(size(px(760.0), px(700.0)));
    draw(cx);
    let general_narrow = cx
        .debug_bounds(leak(nav_selector(Page::General)))
        .expect("fixed 220-DIP nav stays visible at 760 DIPs");
    assert_eq!(f32::from(general_narrow.left()), 10.0);
    assert_eq!(f32::from(general_narrow.right()), 210.0);
    let narrow_title = cx
        .debug_bounds(leak(page_selector(Page::General)))
        .expect("General title stays beside fixed 220-DIP nav");
    assert_eq!(f32::from(narrow_title.left()), 221.0);

    // Picking Shortcuts switches page and glides both NavSelection and NavPill to Shortcuts.
    let shortcuts_item = cx
        .debug_bounds(leak(nav_selector(Page::Shortcuts)))
        .expect("Shortcuts nav item");
    cx.simulate_click(shortcuts_item.center(), Modifiers::default());
    cx.executor().advance_clock(Duration::from_millis(350));
    draw(cx);
    assert!(shown(cx, Page::Shortcuts), "picking item switches page");
    let sel_after = cx
        .debug_bounds(NAV_SELECTION_SELECTOR)
        .expect("gliding nav selection after switch");
    assert_eq!(sel_after.top(), shortcuts_item.top());
    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
fn keyboard_tab_scrolls_a_long_page_in_both_directions(cx: &mut TestAppContext) {
    cx.update(snip_ui::init_keyboard);
    let core = FakeCore::start();
    let (dir, path) = scratch("tab-page", None);
    let (_, cx) = open(cx, &core, &path, Some(Page::Screenshots));
    cx.update(|_, cx| cx.set_reduce_motion(true));
    cx.simulate_resize(snip_ui::main_window::min_size());
    draw(cx);
    let first = "screenshots.quick_markup";
    let last = "screenshots.picker_copy_on_click";
    let bottom = snip_ui::main_window::min_size().height;
    let top = cx
        .debug_bounds(leak(page_selector(Page::Screenshots)))
        .unwrap()
        .bottom();
    assert!(setting_bounds(cx, last).unwrap().bottom() > bottom);
    for (key, row) in [("tab", last), ("shift-tab", first)] {
        for _ in 0..40 {
            cx.simulate_keystrokes(key);
            draw(cx);
            draw(cx);
            let bounds = setting_bounds(cx, row).unwrap();
            if bounds.bottom() < bottom && bounds.top() >= top {
                break;
            }
        }
        let bounds = setting_bounds(cx, row).unwrap();
        assert!(
            bounds.bottom() < bottom && bounds.top() >= top,
            "{key}: {bounds:?}"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// After scrolling away, Tab shows the control it goes to, also when that one stands beside
/// the last ("Change" and "…" on the folder card).
#[gpui::test]
fn tab_after_scrolling_away_always_shows_its_control(cx: &mut TestAppContext) {
    use gpui::{ScrollDelta, ScrollEvent, point};
    cx.update(snip_ui::init_keyboard);
    for (page, row) in [
        (Page::Screenshots, "screenshots.quick_markup"),
        (Page::Recording, "recording.enabled"),
    ] {
        let core = FakeCore::start();
        let (dir, path) = scratch("tab-beside", None);
        let (_, cx) = open(cx, &core, &path, Some(page));
        cx.update(|_, cx| cx.set_reduce_motion(true));
        cx.simulate_resize(snip_ui::main_window::min_size());
        draw(cx);
        let at = point(px(500.0), px(400.0));
        cx.simulate_mouse_move(at, None, Modifiers::default());
        let y = |cx: &mut VisualTestContext| setting_bounds(cx, row).unwrap().top();
        // '#' where Tab moved the page up from its end: once per control of the upper part.
        let mut moves = String::new();
        for _ in 0..24 {
            cx.simulate_event(ScrollEvent {
                position: at,
                delta: ScrollDelta::Pixels(point(px(0.0), px(-8000.0))),
                ..Default::default()
            });
            draw(cx);
            draw(cx);
            let end = y(cx);
            cx.simulate_keystrokes("tab");
            draw(cx);
            draw(cx);
            moves.push(if y(cx) > end { '#' } else { '.' });
        }
        let upper = moves.trim_matches('.');
        assert!(
            upper.len() > 5 && !upper.contains('.'),
            "{page:?}: a control stayed out of sight: {moves}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// The overlay scrollbar stays hidden at rest, shows a 2-DIP panning thumb while scrolling,
/// expands to a 12-DIP track with a 6-DIP thumb after a 400 ms hover, and rests with zero
/// animation frames after hiding.
#[gpui::test]
fn settings_overlay_scrollbar_pans_expands_and_rests_idle(cx: &mut TestAppContext) {
    use gpui::{ScrollDelta, ScrollEvent, point};
    use snip_ui::settings::PAGE_SCROLLBAR_SELECTOR;

    let core = FakeCore::start();
    let (dir, path) = scratch("winui-scrollbar", None);
    let (_, cx) = open(cx, &core, &path, Some(Page::Shortcuts));
    cx.update(|_, cx| cx.set_reduce_motion(false));
    draw(cx);

    let thumb_sel = leak(format!("{PAGE_SCROLLBAR_SELECTOR}.thumb"));
    let track_sel = leak(format!("{PAGE_SCROLLBAR_SELECTOR}.track"));

    // Hidden at rest before scrolling or hovering.
    assert!(cx.debug_bounds(thumb_sel).is_none(), "thumb hidden at rest");
    assert!(cx.debug_bounds(track_sel).is_none(), "track hidden at rest");

    // Scroll triggers 2-DIP panning thumb (no expanded track).
    cx.simulate_mouse_move(point(px(600.0), px(400.0)), None, Modifiers::default());
    cx.simulate_event(ScrollEvent {
        position: point(px(600.0), px(400.0)),
        delta: ScrollDelta::Pixels(point(px(0.0), px(-120.0))),
        ..Default::default()
    });
    cx.executor().advance_clock(Duration::from_millis(100));
    draw(cx);
    let panning = cx.debug_bounds(thumb_sel).expect("panning thumb visible");
    assert_eq!(f32::from(panning.size.width), 2.0);
    assert!(cx.debug_bounds(track_sel).is_none(), "track stays hidden");

    // Hovering the 12-DIP scrollbar zone expands to 12-DIP track + 6-DIP thumb after 400+167 ms.
    let bar = cx
        .debug_bounds(PAGE_SCROLLBAR_SELECTOR)
        .expect("scrollbar hit zone");
    assert_eq!(f32::from(bar.size.width), 12.0);
    cx.simulate_mouse_move(bar.center(), None, Modifiers::default());
    draw(cx);
    cx.executor().advance_clock(Duration::from_millis(600));
    draw(cx);
    let track = cx.debug_bounds(track_sel).expect("expanded track visible");
    assert_eq!(f32::from(track.size.width), 12.0);
    let expanded = cx.debug_bounds(thumb_sel).expect("expanded thumb visible");
    assert_eq!(f32::from(expanded.size.width), 6.0);

    // Leaving the scrollbar contracts and hides after 2 s, leaving zero frames requested.
    cx.simulate_mouse_move(point(px(500.0), px(400.0)), None, Modifiers::default());
    draw(cx);
    cx.executor().advance_clock(Duration::from_secs(3));
    cx.update(|window, cx| {
        let _ = window.simulate_next_frame(cx);
    });
    draw(cx);
    assert!(cx.debug_bounds(thumb_sel).is_none(), "thumb hidden again");
    assert!(cx.debug_bounds(track_sel).is_none(), "track hidden again");
    assert_eq!(
        cx.update(|window, cx| window.simulate_next_frame(cx)),
        0,
        "zero frames requested at rest"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[track_caller]
fn summary_card(cx: &mut VisualTestContext, key: &str) -> (Bounds<Pixels>, Bounds<Pixels>) {
    let card = setting_bounds(cx, key).unwrap_or_else(|| panic!("missing {key}"));
    let title = cx
        .debug_bounds(leak(setting_selector(key) + "-title"))
        .unwrap_or_else(|| panic!("missing {key} title"));
    assert_eq!(f32::from(title.left() - card.left()), 72.0, "{key}");
    (card, title)
}

/// A summary card's text starts at 72, after its 40-DIP tile at 16, as every row's text
/// lines up on its own edge.
#[gpui::test]
fn the_summary_text_starts_at_72(cx: &mut TestAppContext) {
    let core = FakeCore::start();
    let (dir, path) = scratch("summary-72", None);
    let (_, cx) = open(cx, &core, &path, Some(Page::Screenshots));
    summary_card(cx, "screenshots.folder.summary");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Scrolled content stops at a clean line under the page
/// title rather than being cut bare; at the top of the page there is no line. Captures r3,
/// N1: a wheel over a page too short to scroll (About) draws no line.
#[gpui::test]
fn a_scrolled_page_shows_a_line_under_its_title(app: &mut TestAppContext) {
    use gpui::{ScrollDelta, ScrollEvent, point};
    use snip_ui::settings::PAGE_EDGE_SELECTOR;
    let core = FakeCore::start();
    let (dir, path) = scratch("page-edge", None);
    let (_, cx) = open(app, &core, &path, Some(Page::Shortcuts));
    assert!(cx.debug_bounds(PAGE_EDGE_SELECTOR).is_none(), "at the top");
    // The wheel goes to what is under the pointer.
    cx.simulate_mouse_move(point(px(600.0), px(400.0)), None, Modifiers::default());
    cx.simulate_event(ScrollEvent {
        position: point(px(600.0), px(400.0)),
        delta: ScrollDelta::Pixels(point(px(0.0), px(-300.0))),
        ..Default::default()
    });
    draw(cx);
    assert!(cx.debug_bounds(PAGE_EDGE_SELECTOR).is_some(), "scrolled");
    let _ = std::fs::remove_dir_all(&dir);

    let (dir, path) = scratch("page-edge-short", None);
    let (_, cx) = open(app, &core, &path, Some(Page::About));
    cx.simulate_mouse_move(point(px(600.0), px(300.0)), None, Modifiers::default());
    cx.simulate_event(ScrollEvent {
        position: point(px(600.0), px(300.0)),
        delta: ScrollDelta::Pixels(point(px(0.0), px(-300.0))),
        ..Default::default()
    });
    draw(cx);
    assert!(
        cx.debug_bounds(PAGE_EDGE_SELECTOR).is_none(),
        "a page too short to scroll"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A page turned back to while it still fades out keeps its scroll: its rows stay where they
/// are on the screen, and the wheel goes on from there. A page newly chosen starts at its top.
#[gpui::test]
fn a_page_turned_back_half_way_keeps_its_scroll(cx: &mut TestAppContext) {
    use gpui::{ScrollDelta, ScrollEvent, point};
    let core = FakeCore::start();
    let (dir, path) = scratch("turned-back", None);
    let (view, cx) = open(cx, &core, &path, Some(Page::Shortcuts));
    cx.update(|_, cx| cx.set_reduce_motion(false));
    draw(cx);
    let row = leak(setting_selector("shortcuts.text_extractor.caps"));
    let row_y = |cx: &mut VisualTestContext| {
        f32::from(cx.debug_bounds(row).expect("the row is drawn").origin.y)
    };
    let choose = |cx: &mut VisualTestContext, page: Page| {
        cx.update(|_, cx| view.update(cx, |v, cx| v.show_page(page, cx)));
        draw(cx);
    };
    let scroll = |cx: &mut VisualTestContext, delta: ScrollDelta| {
        cx.simulate_mouse_move(point(px(600.0), px(400.0)), None, Modifiers::default());
        cx.simulate_event(ScrollEvent {
            position: point(px(600.0), px(400.0)),
            delta,
            ..Default::default()
        });
        draw(cx);
    };
    let wait = |cx: &mut VisualTestContext, ms: u64| {
        cx.executor().advance_clock(Duration::from_millis(ms));
        draw(cx);
    };
    let at_top = row_y(cx);
    scroll(cx, ScrollDelta::Pixels(point(px(0.0), px(-120.0))));
    let scrolled = row_y(cx);
    assert!(scrolled < at_top - 50.0, "{at_top} to {scrolled}");

    // To About, too short to scroll, and back while Shortcuts still shows, twice.
    for _ in 0..2 {
        choose(cx, Page::About);
        wait(cx, 30);
        assert!((row_y(cx) - scrolled).abs() < 0.5, "it goes as it was");
        choose(cx, Page::Shortcuts);
        let back = row_y(cx);
        assert!(
            (back - scrolled).abs() < 0.5,
            "turned back it jumped from {scrolled} to {back}"
        );
        wait(cx, 30);
    }
    wait(cx, 400);
    assert!((row_y(cx) - scrolled).abs() < 0.5, "and it stays there");
    let line = f32::from(cx.update(|window, _| window.line_height()));
    scroll(cx, ScrollDelta::Lines(point(0.0, 1.0)));
    wait(cx, 600);
    let up = row_y(cx) - scrolled;
    assert!((up - line).abs() < 1.0, "a notch up went {up}, not {line}");

    // Once it has gone, it is a page newly chosen.
    choose(cx, Page::About);
    wait(cx, 400);
    choose(cx, Page::Shortcuts);
    wait(cx, 400);
    assert!((row_y(cx) - at_top).abs() < 0.5, "from its top");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A mouse-wheel notch on the Settings page eases over time instead of jumping at once,
/// settles at the target offset, and stops requesting frames once idle.
#[gpui::test]
fn wheel_scroll_eases_and_settles_on_settings_page(cx: &mut TestAppContext) {
    use gpui::{ScrollDelta, ScrollEvent, point};
    let core = FakeCore::start();
    let (dir, path) = scratch("wheel-smooth", None);
    let (_, cx) = open(cx, &core, &path, Some(Page::Shortcuts));
    cx.update(|_, cx| cx.set_reduce_motion(false));
    draw(cx);

    let row = leak(setting_selector("shortcuts.text_extractor.caps"));
    let y_start = f32::from(cx.debug_bounds(row).expect("row visible").origin.y);
    let line_h = f32::from(cx.update(|window, _| window.line_height()));
    let lines = -6.0_f32;
    let expected_travel = (lines * line_h).abs();

    cx.simulate_mouse_move(point(px(600.0), px(400.0)), None, Modifiers::default());
    cx.simulate_event(ScrollEvent {
        position: point(px(600.0), px(400.0)),
        delta: ScrollDelta::Lines(point(0.0, lines)),
        ..Default::default()
    });

    // First frame (~16 ms) has already moved partway, not jumped straight to the target.
    cx.executor().advance_clock(Duration::from_millis(16));
    draw(cx);
    let y_16 = f32::from(cx.debug_bounds(row).expect("row at 16 ms").origin.y);
    let moved_16 = y_start - y_16;
    assert!(
        moved_16 > 1.0 && moved_16 < expected_travel - 1.0,
        "16 ms should be partway ({moved_16} of {expected_travel})"
    );
    assert!(
        cx.update(|window, cx| window.simulate_next_frame(cx)) > 0,
        "frames requested while animating"
    );

    // Mid-flight (~60 ms total) has progressed further toward the target.
    cx.executor().advance_clock(Duration::from_millis(44));
    draw(cx);
    let y_60 = f32::from(cx.debug_bounds(row).expect("row at 60 ms").origin.y);
    let moved_60 = y_start - y_60;
    assert!(
        moved_60 > moved_16 && moved_60 < expected_travel,
        "60 ms should advance ({moved_60} > {moved_16})"
    );

    // After the motion completes, the page rests at the target and requests no more frames.
    cx.executor().advance_clock(Duration::from_millis(400));
    draw(cx);
    let y_done = f32::from(cx.debug_bounds(row).expect("row settled").origin.y);
    let moved_done = y_start - y_done;
    assert!(
        (moved_done - expected_travel).abs() < 1.0,
        "settled at target ({moved_done} vs {expected_travel})"
    );

    // Flush pending animation callbacks (scroll settle, header hairline, scrollbar fade),
    // draw once more at rest, and confirm no further animation frames are requested.
    cx.executor().advance_clock(Duration::from_secs(3));
    cx.update(|window, cx| {
        let _ = window.simulate_next_frame(cx);
    });
    draw(cx);
    cx.update(|window, cx| {
        let _ = window.simulate_next_frame(cx);
    });
    draw(cx);
    assert_eq!(
        cx.update(|window, cx| window.simulate_next_frame(cx)),
        0,
        "no animation frames requested once idle"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The centre of the knob of `key`'s switch, across the window.
fn knob_x(cx: &mut VisualTestContext, key: &str) -> f32 {
    let knob = leak(format!("{}.knob", setting_selector(key)));
    f32::from(cx.debug_bounds(knob).expect("a knob").center().x)
}

/// The first frame of the window adopts every state: nothing asks for another frame. Core
/// stays silent here: its answer is a change of state, which may move what it changes (the
/// pause switch, greyed until Core answers).
#[gpui::test]
fn the_first_frame_runs_no_animation(cx: &mut TestAppContext) {
    let core = FakeCore::start();
    let (dir, path) = scratch("first-frame", None);
    let silent = common::link(common::random_name("snip-ui-settings-test"));
    let (link, store) = (silent, core.store(&path));
    let (_, cx) =
        cx.add_window_view(|window, cx| SettingsWindow::new(link, store, None, window, cx));
    assert!(shown(cx, Page::General), "the first frame is drawn");
    assert_eq!(
        cx.update(|window, cx| window.simulate_next_frame(cx)),
        0,
        "no animation on the window's first frame"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// Core's first answer shows the pause switch in its state at once: the frame after it has
/// no fade running (the switch is no longer greyed, at full strength), as on a first frame.
#[gpui::test]
fn the_pause_switch_takes_cores_first_answer_without_a_fade(cx: &mut TestAppContext) {
    let core = FakeCore::start();
    let (dir, path) = scratch("pause-first-answer", None);
    cx.update(|cx| cx.set_reduce_motion(false));
    let (link, store) = (core.link(), core.store(&path));
    let (_, cx) =
        cx.add_window_view(|window, cx| SettingsWindow::new(link, store, None, window, cx));
    // The first frame is drawn before Core answers; the answer comes in here.
    draw(cx);
    assert_eq!(
        cx.update(|window, cx| window.simulate_next_frame(cx)),
        0,
        "nothing fades on Core's first answer"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A switch's knob crosses on WinUI 3's `ControlFastOutSlowIn` `(0,0,0,1)` curve over 167 ms:
/// responsive start after 20 ms (~48 % on `0,0,0,1`), and at rest at 167 ms.
#[gpui::test]
fn a_switch_knob_crosses_on_the_renderers_curve(cx: &mut TestAppContext) {
    let core = FakeCore::start();
    let (dir, path) = scratch("knob", None);
    let (_, cx) = open(cx, &core, &path, None);
    cx.update(|_, cx| cx.set_reduce_motion(false));
    draw(cx);
    let key = "general.tray_icon";
    let off = knob_x(cx, key);

    click(cx, &setting_selector(key));
    cx.executor().advance_clock(Duration::from_millis(20));
    draw(cx);
    let early = knob_x(cx, key);
    cx.executor().advance_clock(Duration::from_millis(147));
    draw(cx);
    let at_167 = knob_x(cx, key);
    cx.executor().advance_clock(Duration::from_secs(1));
    draw(cx);
    let on = knob_x(cx, key);

    assert!(on - off > 10.0, "the knob crosses ({off} to {on})");
    let travel = (early - off) / (on - off);
    assert!(
        travel > 0.35 && travel < 0.65,
        "ControlFastOutSlowIn (0,0,0,1) start (35–65 %) after 20 ms: {travel}"
    );
    assert!(
        (at_167 - on).abs() < 0.01,
        "at rest at 167 ms: {at_167} vs {on}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A switch turned back while its knob crosses: the knob turns from where it got to, with no
/// jump.
#[gpui::test]
fn a_knob_turned_back_midway_continues_from_where_it_got_to(cx: &mut TestAppContext) {
    let core = FakeCore::start();
    let (dir, path) = scratch("knob-back", None);
    let (_, cx) = open(cx, &core, &path, None);
    cx.update(|_, cx| cx.set_reduce_motion(false));
    draw(cx);
    let key = "general.tray_icon";
    let off = knob_x(cx, key);

    click(cx, &setting_selector(key));
    cx.executor().advance_clock(Duration::from_millis(40));
    draw(cx);
    let midway = knob_x(cx, key);
    assert!(midway > off + 1.0, "under way: {off} to {midway}");

    click(cx, &setting_selector(key));
    assert!(!read(&path).general.tray_icon, "turned back off");
    let turned = knob_x(cx, key);
    assert!(
        (turned - midway).abs() < 0.5,
        "continues from {midway}, not from {turned}"
    );
    cx.executor().advance_clock(Duration::from_millis(20));
    draw(cx);
    let back = knob_x(cx, key);
    assert!(
        back < turned && back > off,
        "on its way back: {turned} to {back}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A row picked in a list: the list fades out (167 ms, evenly) rather than vanishing, and is
/// gone once the fade is over.
#[gpui::test]
fn a_picked_list_fades_out(cx: &mut TestAppContext) {
    let core = FakeCore::start();
    let (dir, path) = scratch("picked-list", None);
    let (_, cx) = open(cx, &core, &path, Some(Page::Screenshots));
    cx.update(|_, cx| cx.set_reduce_motion(false));
    draw(cx);
    let list = leak(format!("{}-list", setting_selector("screenshots.mode")));

    click(cx, &setting_selector("screenshots.mode"));
    cx.executor().advance_clock(Duration::from_millis(300));
    draw(cx);
    assert!(cx.debug_bounds(list).is_some(), "the list is open");

    cx.simulate_keystrokes("down enter");
    draw(cx);
    assert_eq!(read(&path).screenshots.mode, ModeName::Window);
    cx.executor().advance_clock(Duration::from_millis(4));
    draw(cx);
    assert!(cx.debug_bounds(list).is_some(), "still drawn a frame later");

    cx.executor().advance_clock(Duration::from_millis(200));
    draw(cx);
    draw(cx);
    assert!(cx.debug_bounds(list).is_none(), "gone once it has faded");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Combined capture mode and Snap to borders default off and write their `[screenshots]`
/// keys when toggled.
#[gpui::test]
fn combined_capture_mode_and_magnetic_edges_write_their_keys(cx: &mut TestAppContext) {
    let core = FakeCore::start();
    let (dir, path) = scratch("combined-magnetic", None);
    let cx = open_tall(cx, &core, &path, Page::Screenshots);

    click(cx, &setting_selector("screenshots.unified_overlay"));
    assert!(read(&path).screenshots.unified_overlay);
    assert!(!read(&path).screenshots.magnetic_edges);

    click(cx, &setting_selector("screenshots.magnetic_edges"));
    let s = read(&path);
    assert!(s.screenshots.unified_overlay);
    assert!(s.screenshots.magnetic_edges);

    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.contains("unified_overlay = true\n"), "{text}");
    assert!(text.contains("magnetic_edges = true\n"), "{text}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// "Pick windows and parts with a click" is a drop-down under "Snap to borders" that
/// writes `[screenshots] rectangle_zones`.
#[gpui::test]
fn rectangle_zones_drop_down_writes_its_key(cx: &mut TestAppContext) {
    let core = FakeCore::start();
    let (dir, path) = scratch("rectangle-zones", None);
    let cx = open_tall(cx, &core, &path, Page::Screenshots);

    click(cx, &setting_selector("screenshots.rectangle_zones"));
    cx.executor().advance_clock(Duration::from_millis(300));
    draw(cx);
    cx.simulate_keystrokes("down enter");
    draw(cx);
    assert_eq!(
        read(&path).screenshots.rectangle_zones,
        RectangleZones::Windows
    );
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(
        text.contains(
            "rectangle_zones = \"windows\"
"
        ),
        "{text}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// General opens with a single summary card whose action pauses and resumes shortcuts across
/// connecting, running, paused, and Core-down states (with no redundant lower pause card).
#[gpui::test]
fn general_summary_card_shows_status_and_pauses_shortcuts(cx: &mut TestAppContext) {
    let core = FakeCore::start();
    let (dir, path) = scratch("general-summary", None);
    let link = core.link();
    let store = core.store(&path);
    let handle = cx
        .add_window(|window, cx| SettingsWindow::new(link, store, Some(Page::General), window, cx));
    let cx = &mut VisualTestContext::from_window(handle.into(), cx);
    // First synchronous frame before background tasks run: connecting state, Pause disabled.
    cx.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
    });
    assert!(
        setting_bounds(cx, "general.summary.connecting").is_some(),
        "connecting state before Core answers"
    );
    assert!(
        cx.debug_bounds(SUMMARY_TILE_ACTIVE_SELECTOR).is_some(),
        "accent tile shown while connecting"
    );
    let pause_bounds =
        setting_bounds(cx, "general.summary.pause").expect("summary Pause button while connecting");
    cx.simulate_click(pause_bounds.center(), Modifiers::default());
    assert!(
        core.seen().is_empty(),
        "Pause button is disabled while connecting"
    );

    // Resize and let background tasks settle: Core has answered -> running state.
    cx.simulate_resize(size(px(1000.0), px(700.0)));
    draw(cx);
    let (card, title) = summary_card(cx, "general.summary");
    let start_row =
        setting_bounds(cx, "general.start_at_sign_in").expect("Start at sign-in switch");
    assert!(
        card.bottom() < start_row.top(),
        "summary card sits above the first row"
    );
    assert!(
        setting_bounds(cx, "general.pause").is_none(),
        "redundant lower pause row is removed"
    );
    let running_sub =
        setting_bounds(cx, "general.summary.running").expect("running state when Core answered");
    assert_eq!(
        running_sub.left(),
        title.left(),
        "running subtitle aligns cleanly with title (no inline status dot)"
    );
    assert!(
        cx.debug_bounds(SUMMARY_TILE_ACTIVE_SELECTOR).is_some(),
        "accent tile shown when running"
    );
    assert!(
        cx.debug_bounds(SUMMARY_TILE_MUTED_SELECTOR).is_none(),
        "tile is not muted when running"
    );

    let width_running = f32::from(
        setting_bounds(cx, "general.summary.pause")
            .expect("Pause shortcuts button")
            .size
            .width,
    );
    click(cx, &setting_selector("general.summary.pause"));
    let paused_sub = setting_bounds(cx, "general.summary.paused")
        .expect("paused state after clicking Pause shortcuts");
    assert!(
        paused_sub.left() > title.left(),
        "paused subtitle follows the Pause glyph at the start of the line"
    );
    assert!(
        cx.debug_bounds(SUMMARY_TILE_MUTED_SELECTOR).is_some(),
        "muted tile shown when shortcuts are paused"
    );
    let width_paused = f32::from(
        setting_bounds(cx, "general.summary.pause")
            .expect("Resume shortcuts button")
            .size
            .width,
    );
    assert!(
        (width_running - width_paused).abs() < 0.5,
        "Pause/Resume button keeps constant width across toggle ({width_running} vs {width_paused})"
    );
    assert!(core.seen().contains(&Request::Pause));

    click(cx, &setting_selector("general.summary.pause"));
    assert!(
        setting_bounds(cx, "general.summary.running").is_some(),
        "running state after clicking Resume shortcuts"
    );
    assert!(
        cx.debug_bounds(SUMMARY_TILE_ACTIVE_SELECTOR).is_some(),
        "accent tile restored after resuming"
    );
    assert!(core.seen().contains(&Request::Resume));
    let _ = std::fs::remove_dir_all(&dir);
}

/// When Core is unreachable, General's summary card shows the down state, and Try again in
/// Pause shortcuts' place, which starts Core.
#[gpui::test]
fn general_summary_card_shows_down_state_when_core_unreachable(cx: &mut TestAppContext) {
    struct DeadCore(AtomicU32, AtomicU32);
    impl CoreLink for DeadCore {
        fn send(&self, request: Request) -> Result<Reply, IpcError> {
            if matches!(request, Request::Pause | Request::Resume) {
                self.0.fetch_add(1, Ordering::Relaxed);
            }
            Err(IpcError::NoServer)
        }
        fn start_if_needed(&self) -> bool {
            self.1.fetch_add(1, Ordering::Relaxed);
            false
        }
    }

    let (dir, path) = scratch("general-summary-down", None);
    let dead = Arc::new(DeadCore(AtomicU32::new(0), AtomicU32::new(0)));
    let link: Arc<dyn CoreLink> = Arc::clone(&dead) as Arc<dyn CoreLink>;
    let store = SettingsStore::open(Some(path), Box::new(Quiet));
    let (_, cx) = cx.add_window_view(|window, cx| {
        SettingsWindow::new(link, store, Some(Page::General), window, cx)
    });
    cx.simulate_resize(size(px(1000.0), px(700.0)));
    draw(cx);

    assert!(
        setting_bounds(cx, "general.summary.down").is_some(),
        "down state when Core cannot be reached"
    );
    assert!(
        cx.debug_bounds(SUMMARY_TILE_MUTED_SELECTOR).is_some(),
        "muted tile shown when Core is down"
    );
    assert!(
        setting_bounds(cx, "general.pause").is_none(),
        "no redundant lower pause row"
    );
    assert!(
        setting_bounds(cx, "general.summary.pause").is_none(),
        "no Pause while Core is down"
    );
    let starts = dead.1.load(Ordering::Relaxed);
    click(cx, &setting_selector("general.summary.start"));
    assert_eq!(
        dead.1.load(Ordering::Relaxed),
        starts + 1,
        "Try again starts Core"
    );
    assert_eq!(dead.0.load(Ordering::Relaxed), 0, "nothing paused");
    assert!(
        setting_bounds(cx, "general.summary.down").is_some(),
        "still down: Core didn't start"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// Text recognition opens with a summary card that reflects the enabled switch and keeps
/// the Windows language settings action.
#[gpui::test]
fn text_summary_card_reflects_enabled_state(cx: &mut TestAppContext) {
    let core = FakeCore::start();
    let (dir, path) = scratch("text-summary", None);
    let (_, cx) = open(cx, &core, &path, Some(Page::Text));

    let (card, title) = summary_card(cx, "text.summary");
    let toggle = setting_bounds(cx, "text.enabled").expect("Text recognition switch");
    assert!(
        card.bottom() < toggle.top(),
        "summary card sits above the Text recognition switch"
    );
    assert!(
        setting_bounds(cx, "text.languages").is_some(),
        "Windows language settings button"
    );
    // Let the deferred OCR-language load settle before asserting the corner status badge.
    draw(cx);
    let on_sub = setting_bounds(cx, "text.summary.on").expect("on state by default");
    // With no OCR language installed (Attention) a warning glyph leads the line.
    if cx.debug_bounds(SUMMARY_TILE_ACTIVE_SELECTOR).is_some() {
        assert_eq!(
            on_sub.left(),
            title.left(),
            "Text summary subtitle aligns cleanly with title"
        );
    }
    assert!(
        cx.debug_bounds(SUMMARY_TILE_ACTIVE_SELECTOR).is_some()
            || cx.debug_bounds(SUMMARY_TILE_MUTED_SELECTOR).is_some(),
        "summary tile rendered while Text recognition is on"
    );

    click(cx, &setting_selector("text.enabled"));
    assert!(!read(&path).text.enabled);
    let off_sub = setting_bounds(cx, "text.summary.off")
        .expect("off state after toggling Text recognition off");
    assert_eq!(
        off_sub.left(),
        title.left(),
        "off subtitle aligns cleanly with title (no inline status dot)"
    );
    assert!(
        cx.debug_bounds(SUMMARY_TILE_MUTED_SELECTOR).is_some(),
        "muted tile shown while Text recognition is off"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// Shortcuts has a row for the colour picker's key (Win+Shift+C), its take-over switch on by
/// default; turning it off writes `take_picker_key = false`.
#[gpui::test]
fn the_colour_picker_key_has_its_row_and_switch(cx: &mut TestAppContext) {
    let core = FakeCore::start();
    let (dir, path) = scratch("picker-key", None);
    let cx = open_tall(cx, &core, &path, Page::Shortcuts);
    assert!(setting_bounds(cx, "shortcuts.color_picker.caps").is_some());
    click(cx, &setting_selector("shortcuts.take_picker_key"));
    assert!(!read(&path).shortcuts.take_picker_key);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Screenshots has the "Pin to screen" switch, on by default; off writes `pins = false`,
/// and Shortcuts then hides the Pin from clipboard row.
#[gpui::test]
fn the_pin_to_screen_switch_writes_pins_and_hides_the_pin_key(cx: &mut TestAppContext) {
    let core = FakeCore::start();
    let (dir, path) = scratch("pins", None);
    let (view, cx) = open(cx, &core, &path, Some(Page::Shortcuts));
    cx.simulate_resize(size(px(1000.0), px(1400.0)));
    draw(cx);
    let row = leak(setting_selector("shortcuts.pin_clipboard.keys"));
    assert!(cx.debug_bounds(row).is_some(), "Pin from clipboard's row");
    cx.update(|_, cx| view.update(cx, |v, cx| v.show_page(Page::Screenshots, cx)));
    draw(cx);
    click(cx, &setting_selector("screenshots.pins"));
    assert!(!read(&path).screenshots.pins);
    cx.update(|_, cx| view.update(cx, |v, cx| v.show_page(Page::Shortcuts, cx)));
    draw(cx);
    assert!(
        cx.debug_bounds(row).is_none(),
        "no row while Pin to screen is off"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// Pin from clipboard has no key at first, and its switch is off and greyed; a key set
/// with the recorder turns the switch on, Backspace clears both.
#[gpui::test]
fn the_pin_clipboard_key_starts_unset_and_a_set_key_turns_it_on(cx: &mut TestAppContext) {
    let core = FakeCore::start();
    let (dir, path) = scratch("pin-key", None);
    let (view, cx) = open(cx, &core, &path, Some(Page::Shortcuts));
    cx.simulate_resize(size(px(1000.0), px(1400.0)));
    draw(cx);
    let keys = FakeKeys::install(&view, cx);
    assert!(
        setting_bounds(cx, "shortcuts.pin_clipboard.caps").is_none(),
        "no keys yet: Set shortcut"
    );
    click(cx, &setting_selector("shortcuts.pin_clipboard.keys"));
    // Left Ctrl, left Alt, V.
    keys.press(
        cx,
        &[
            RecorderEvent::KeyDown(0xA2),
            RecorderEvent::KeyDown(0xA4),
            RecorderEvent::KeyDown(0x56),
        ],
    );
    let s = read(&path).shortcuts;
    assert_eq!(
        s.pin_clipboard.map(|k| k.to_string()).as_deref(),
        Some("Ctrl+Alt+V")
    );
    assert!(s.take_pin_clipboard_key, "a set key turns its switch on");
    click(cx, &setting_selector("shortcuts.pin_clipboard.keys"));
    keys.press(cx, &[RecorderEvent::Backspace]);
    let s = read(&path).shortcuts;
    assert_eq!(s.pin_clipboard, None);
    assert!(!s.take_pin_clipboard_key);
    let _ = std::fs::remove_dir_all(&dir);
}

/// While text recognition is off, the Text extractor take-over toggle on Shortcuts is
/// disabled and ignores clicks.
#[gpui::test]
fn text_extractor_take_over_toggle_is_disabled_while_text_is_off(cx: &mut TestAppContext) {
    let core = FakeCore::start();
    let (dir, path) = scratch(
        "text-extractor-disabled",
        Some("[text]\nenabled = false\n[shortcuts]\ntake_text_key = true\n"),
    );
    let cx = open_tall(cx, &core, &path, Page::Shortcuts);
    click(cx, &setting_selector("shortcuts.take_text_key"));
    assert!(
        read(&path).shortcuts.take_text_key,
        "disabled toggle ignores clicks while text recognition is off"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A touchpad (or a wheel under a hand that doesn't move the pointer) scrolls away
/// from a control that shows the keyboard's ring, at every display scale.
#[gpui::test]
fn a_touchpad_scrolls_away_from_the_focused_row(cx: &mut TestAppContext) {
    touchpad_leaves_the_focused_row(cx, false);
}

#[gpui::test]
fn a_touchpad_scrolls_away_from_the_focused_row_without_animations(cx: &mut TestAppContext) {
    touchpad_leaves_the_focused_row(cx, true);
}

fn touchpad_leaves_the_focused_row(cx: &mut TestAppContext, reduce: bool) {
    use gpui::{ScrollDelta, ScrollEvent, point};
    cx.update(snip_ui::init_keyboard);
    let mut wrong = Vec::new();
    for scale in [1.0_f32, 1.25, 1.5, 1.75, 2.0] {
        let core = FakeCore::start();
        let (dir, path) = scratch(
            if reduce {
                "touchpad-ring-still"
            } else {
                "touchpad-ring"
            },
            None,
        );
        let (_, cx) = open(cx, &core, &path, Some(Page::Screenshots));
        cx.update(|_, cx| cx.set_reduce_motion(reduce));
        cx.simulate_resize(snip_ui::main_window::min_size());
        cx.simulate_scale_factor_change(scale);
        draw(cx);
        let at = point(px(500.0), px(400.0));
        cx.simulate_mouse_move(at, None, Modifiers::default());
        let row = leak(setting_selector("screenshots.quick_markup"));
        let y = |cx: &mut VisualTestContext| f32::from(cx.debug_bounds(row).unwrap().origin.y);
        // Eight rows down the page, so the ring stands inside it.
        for _ in 0..8 {
            cx.simulate_keystrokes("tab");
            draw(cx);
            draw(cx);
        }
        for _ in 0..4 {
            cx.executor().advance_clock(Duration::from_millis(200));
            draw(cx);
        }
        let start = y(cx);
        let mut before = start;
        let mut worst = 0.0_f32;
        // One long stroke takes the ring out of sight; the small steps after it must not
        // bring it back.
        for step in std::iter::once(-500.0).chain([-5.3; 24]) {
            cx.simulate_event(ScrollEvent {
                position: at,
                delta: ScrollDelta::Pixels(point(px(0.0), px(step))),
                ..Default::default()
            });
            cx.executor().advance_clock(Duration::from_millis(8));
            draw(cx);
            let now = y(cx);
            worst = worst.max(now - before);
            before = now;
        }
        if worst > 1.0 {
            wrong.push((reduce, scale, start, before, worst));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
    assert!(wrong.is_empty(), "the page jumped back: {wrong:?}");
}
