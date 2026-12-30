//! Core's App. The settings tests run headless (`Options::headless`): no hook, no window
//! shown, no capture, no clipboard; Windows settings go to an injected store. Only the test
//! marked `desktop` shows the overlay, over synthetic pictures: nothing captures the screen.

// A test program: unwrapping is how it reports failure.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::HashMap;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use snip_capture::Frozen;
use snip_core::{App, Command, Options, TrayIcon, UiWindow};
use snip_geometry::Bitmap;
use snip_settings::{Edit, FirstRun};
use snip_win::{Journal, RegistryStore, Store, TrayCommand, Trigger};
use windows::Win32::Foundation::{ERROR_SUCCESS, HWND};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, RegCloseKey, RegDeleteKeyW, RegDeleteTreeW, RegOpenKeyExW,
};
use windows::Win32::UI::WindowsAndMessaging::IsWindowVisible;
use windows::core::PCWSTR;

/// A settings file and a data folder of their own for one test, under the target folder.
struct Sandbox {
    dir: PathBuf,
}

impl Sandbox {
    fn new(test: &str) -> Sandbox {
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("snip-core-app-{}-{test}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Sandbox { dir }
    }

    fn settings(&self) -> PathBuf {
        self.dir.join("settings.toml")
    }

    fn write(&self, text: &str) {
        std::fs::write(self.settings(), text).unwrap();
    }

    fn start(&self, options: Options) -> App {
        App::start_with(self.settings(), self.dir.join("data"), options).unwrap()
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Windows settings kept in memory.
#[derive(Clone, Default)]
struct MemoryStore(Arc<Mutex<HashMap<(String, String), String>>>);

impl Store for MemoryStore {
    fn read(&self, key: &str, value: &str) -> Option<String> {
        self.0
            .lock()
            .unwrap()
            .get(&(key.to_owned(), value.to_owned()))
            .cloned()
    }

    fn write(&mut self, key: &str, value: &str, data: Option<&str>) {
        let mut map = self.0.lock().unwrap();
        let k = (key.to_owned(), value.to_owned());
        match data {
            Some(d) => map.insert(k, d.to_owned()),
            None => map.remove(&k),
        };
    }
}

fn headless() -> Options {
    Options::headless(Box::new(MemoryStore::default()))
}

// A hang guard for a settings change, including the watcher's quiet period,
// pending writes and file retries. Return as soon as Core applies the change.
const SETTINGS_WAIT: Duration = Duration::from_secs(5);

/// Handles Core's events for up to `limit`, until `done` is true.
fn pump_until(app: &mut App, limit: Duration, mut done: impl FnMut(&App) -> bool) -> bool {
    let end = Instant::now() + limit;
    loop {
        // A message may already be waiting when the test thread wakes up late.
        app.run_pending();
        if done(app) {
            return true;
        }
        if Instant::now() >= end {
            return false;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn garbage_settings_keep_last_good() {
    let sb = Sandbox::new("garbage");
    sb.write("[screenshots]\nquick_markup = false\n");
    let mut app = sb.start(headless());
    assert!(!app.settings().screenshots.quick_markup);
    sb.write("]]][");
    app.on_settings_file_changed();
    assert!(!app.settings().screenshots.quick_markup);
    // The watcher's own re-read keeps them too.
    pump_until(&mut app, Duration::from_millis(300), |_| false);
    assert!(!app.settings().screenshots.quick_markup);
}

#[test]
fn locked_settings_file_keeps_last_good() {
    let sb = Sandbox::new("locked");
    sb.write("[screenshots]\npreview_seconds = 7\n");
    let mut app = sb.start(headless());
    let before = app.settings().clone();
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(0)
        .open(sb.settings())
        .unwrap();
    app.on_settings_file_changed();
    assert_eq!(app.settings(), &before);
    drop(lock);
    assert_eq!(app.settings().screenshots.preview_seconds, 7);
}

#[test]
fn valid_change_is_applied_without_restart() {
    let sb = Sandbox::new("change");
    sb.write("[screenshots]\npreview_seconds = 4\n");
    let mut app = sb.start(headless());
    assert_eq!(app.settings().screenshots.preview_seconds, 4);
    sb.write("[screenshots]\npreview_seconds = 9\n");
    assert!(pump_until(&mut app, SETTINGS_WAIT, |a| {
        a.settings().screenshots.preview_seconds == 9
    }));
}

#[test]
fn paused_app_ignores_triggers() {
    // Headless: a trigger that is taken up is counted and goes no further.
    let sb = Sandbox::new("paused");
    let mut app = sb.start(headless());
    app.on_command(Command::Pause);
    assert!(app.is_paused());
    app.on_trigger(Trigger::Screenshot);
    assert_eq!(app.captures_started(), 0);
    app.on_command(Command::Resume);
    app.on_trigger(Trigger::Screenshot);
    assert_eq!(app.captures_started(), 1);
}

#[test]
fn pipe_requests_run_on_core_s_thread_and_end_with_it() {
    // A pipe connection's thread waits while Core's thread runs the request.
    use snip_ipc::{Reply, Request};
    let sb = Sandbox::new("pipe");
    let mut app = sb.start(headless());
    let ask = |app: &mut App, request: Request| {
        let handle = app.handle();
        let asked = std::thread::spawn(move || snip_core::answer(&handle, request));
        assert!(pump_until(app, Duration::from_secs(5), |_| asked.is_finished()));
        asked.join().unwrap()
    };
    assert_eq!(ask(&mut app, Request::Pause), Reply::Ok);
    assert!(app.is_paused());
    let Reply::Status {
        paused, hook_alive, ..
    } = ask(&mut app, Request::Status)
    else {
        panic!("Status is answered with Status");
    };
    assert!(paused && !hook_alive);
    // A request still waiting when the App goes is answered, not left hanging.
    let handle = app.handle();
    let asked = std::thread::spawn(move || snip_core::answer(&handle, Request::Resume));
    std::thread::sleep(Duration::from_millis(50));
    drop(app);
    assert!(matches!(asked.join().unwrap(), Reply::Refused { .. }));
}

#[test]
fn a_call_given_up_on_never_runs() {
    // Core's thread busy (a modal dialog's loop): the caller gives up, and the request must
    // not run later, after its client has been told it did not.
    let sb = Sandbox::new("given-up");
    let mut app = sb.start(headless());
    let handle = app.handle();
    let asked = std::thread::spawn(move || {
        handle.call_within(|a| a.on_command(Command::Pause), Duration::from_millis(100))
    });
    assert_eq!(asked.join().unwrap(), None);
    pump_until(&mut app, Duration::from_millis(100), |_| false);
    assert!(!app.is_paused());
}

#[test]
fn text_off_hides_scan_text_and_never_recognises() {
    // The capture goes no further than the trigger (no overlay
    // without windows), so the toolbar is the one the next capture's markup would get
    // from the settings in use, through the same setter the overlay uses.
    let calls = snip_ocr::calls();
    let sb = Sandbox::new("text-off");
    sb.write(
        "[screenshots]
quick_markup = true
[text]
enabled = false
",
    );
    let mut app = sb.start(headless());
    assert!(!app.markup_shows_scan_text());
    app.on_trigger(Trigger::Screenshot);
    app.run_pending();
    assert_eq!(app.captures_started(), 1);
    assert_eq!(snip_ocr::calls(), calls, "nothing was recognised");
    // Turned on in the file while Core runs: the next capture has the button.
    sb.write(
        "[screenshots]
quick_markup = true
[text]
enabled = true
",
    );
    assert!(pump_until(&mut app, SETTINGS_WAIT, |a| {
        a.settings().text.enabled
    }));
    assert!(app.markup_shows_scan_text());
    app.on_trigger(Trigger::Screenshot);
    app.run_pending();
    assert_eq!(
        snip_ocr::calls(),
        calls,
        "showing the button starts nothing"
    );
}

const TEST_PARENT: &str = r"Software\snip-test";

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn hkcu_key_exists(subkey: &str) -> bool {
    let name = wide(subkey);
    let mut key = HKEY::default();
    // SAFETY: the name is NUL-terminated; the key is closed right away.
    unsafe {
        let opened = RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(name.as_ptr()),
            None,
            KEY_READ,
            &mut key,
        ) == ERROR_SUCCESS;
        if opened {
            let _ = RegCloseKey(key);
        }
        opened
    }
}

/// The registry, with every `HKCU\X` moved to `HKCU\Software\snip-test\<tag>\X`. Dropping
/// the last clone's owner (`Remapped`) deletes the test key.
#[derive(Clone)]
struct RemapStore {
    subkey: String,
}

impl RemapStore {
    fn map(&self, key: &str) -> String {
        let rest = key.strip_prefix(r"HKCU\").unwrap_or(key);
        format!(r"HKCU\{}\{rest}", self.subkey)
    }
}

impl Store for RemapStore {
    fn read(&self, key: &str, value: &str) -> Option<String> {
        RegistryStore.read(&self.map(key), value)
    }

    fn write(&mut self, key: &str, value: &str, data: Option<&str>) {
        RegistryStore.write(&self.map(key), value, data);
    }
}

struct Remapped {
    store: RemapStore,
    parent_existed: bool,
}

impl Remapped {
    fn new(test: &str) -> Remapped {
        Remapped {
            parent_existed: hkcu_key_exists(TEST_PARENT),
            store: RemapStore {
                subkey: format!(r"{TEST_PARENT}\core-app-{}-{test}", std::process::id()),
            },
        }
    }
}

impl Drop for Remapped {
    fn drop(&mut self) {
        let sub = wide(&self.store.subkey);
        let parent = wide(TEST_PARENT);
        // SAFETY: the names are NUL-terminated. Only keys under snip-test are deleted, and
        // the parent only if this test created it.
        unsafe {
            let _ = RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(sub.as_ptr()));
            if !self.parent_existed {
                let _ = RegDeleteKeyW(HKEY_CURRENT_USER, PCWSTR(parent.as_ptr()));
            }
        }
    }
}

#[test]
fn the_always_switch_registers_snip_and_switching_off_puts_everything_back() {
    // In memory only: the real registry is never written.
    use snip_win::screenclip;
    let sb = Sandbox::new("always");
    let store = MemoryStore::default();
    let base = "[general]\nstart_at_sign_in = false\n[shortcuts]\ntake_print_screen = false\n";
    sb.write(base);
    let mut app = sb.start(Options::headless(Box::new(store.clone())));
    let start = store.0.lock().unwrap().clone();
    sb.write(&format!("{base}always_win_shift_s = true\n"));
    app.on_settings_file_changed();
    assert!(screenclip::is_registered(&store));
    assert_eq!(
        screenclip::status(&store),
        screenclip::AlwaysStatus::NeedsUserStep(screenclip::CHOOSE_SNIP)
    );
    sb.write(base);
    app.on_settings_file_changed();
    assert_eq!(*store.0.lock().unwrap(), start);
    drop(app);
}

#[test]
fn turning_print_screen_off_restores_the_setting() {
    const KEY: &str = r"HKCU\Control Panel\Keyboard";
    const VALUE: &str = "PrintScreenKeyForSnippingEnabled";
    let sb = Sandbox::new("prtscn");
    let reg = Remapped::new("prtscn");
    let mut store = reg.store.clone();
    store.write(KEY, VALUE, Some("1"));
    sb.write("[general]\nstart_at_sign_in = false\n[shortcuts]\ntake_print_screen = true\n");
    let mut app = sb.start(Options::headless(Box::new(reg.store.clone())));
    assert_eq!(store.read(KEY, VALUE).as_deref(), Some("0"));
    sb.write("[general]\nstart_at_sign_in = false\n[shortcuts]\ntake_print_screen = false\n");
    app.on_settings_file_changed();
    assert_eq!(store.read(KEY, VALUE).as_deref(), Some("1"));
    // Nothing else was written: no startup entry.
    assert_eq!(
        store.read(
            r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run",
            "Facet"
        ),
        None
    );
    drop(app);
}

#[test]
fn quit_keeps_windows_settings_changed() {
    // While Core is not running PrtScn stays changed, and the startup entry stays.
    const KEY: &str = r"HKCU\Control Panel\Keyboard";
    const VALUE: &str = "PrintScreenKeyForSnippingEnabled";
    const RUN: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
    let sb = Sandbox::new("quit");
    // An existing install, whose first run is done; a fresh one changes nothing until then.
    sb.write("[general]\nfirst_run_done = true\n");
    let mut store = MemoryStore::default();
    store.write(KEY, VALUE, Some("1"));
    let mut app = sb.start(Options::headless(Box::new(store.clone())));
    assert_eq!(store.read(KEY, VALUE).as_deref(), Some("0"));
    assert!(store.read(RUN, "Facet").is_some());
    app.on_command(Command::Quit);
    app.shutdown();
    drop(app);
    assert_eq!(store.read(KEY, VALUE).as_deref(), Some("0"));
    assert!(store.read(RUN, "Facet").is_some());
}

/// One grey picture per monitor.
fn pictures(layout: &snip_geometry::Layout) -> Vec<Bitmap> {
    layout
        .monitors()
        .iter()
        .map(|m| {
            let mut b = Bitmap::new(m.bounds.size());
            b.bgra.fill(0x80);
            b
        })
        .collect()
}

#[test]
#[ignore = "desktop: shows the overlay; run with --ignored when the user is away"]
fn second_trigger_while_open_is_ignored() {
    // The frozen screen is synthetic: nothing is captured.
    let sb = Sandbox::new("second");
    let options = Options {
        keys: false,
        windows: true,
        store: Box::new(MemoryStore::default()),
        system_changes: false,
        freeze: Box::new(|device, layout, _warm, _defer_clean| {
            Frozen::from_pictures(device, layout, &pictures(layout))
        }),
        tray: Box::new(|_, _| Err(snip_win::WinError::new("tray: none in this test", 1))),
        ran_before: false,
        first_run_page: false,
        ui: Box::new(|_| Ok(())),
        notifier: snip_core::no_notifier(),
        video: Box::new(|_| Err(snip_win::WinError::new("facet-video: none", 1))),
        core_pipe: String::new(),
        reveal: Box::new(|_| {}),
        copy_file: Box::new(|_, done| done(Ok(()))),
        display_hold: Box::new(|_| {}),
        full_screen_check: snip_core::no_full_screen,
        session_locked: || Some(false),
        session_notices: snip_win::register_session_notices,
    };
    let mut app = sb.start(options);
    app.on_trigger(Trigger::Screenshot);
    app.run_pending();
    app.on_trigger(Trigger::Screenshot);
    app.run_pending();
    let overlay = app.overlay().unwrap();
    assert!(overlay.is_open());
    assert_eq!(app.captures_started(), 1);
    let handles = overlay.window_handles();
    let visible = handles
        .iter()
        // SAFETY: a plain query on our own windows.
        .filter(|h| unsafe { IsWindowVisible(HWND(**h as *mut _)) }.as_bool())
        .count();
    assert_eq!(visible, snip_win::monitors().unwrap().monitors().len());
    app.on_command(Command::Quit);
}

/// A tray factory that makes no icon: it counts the icons made and removed, keeps the
/// commands' callback and the pause state the icon was last told.
#[derive(Clone, Default)]
struct FakeTray(Arc<Mutex<FakeTrayState>>);

#[derive(Default)]
struct FakeTrayState {
    made: u32,
    removed: u32,
    paused: Vec<bool>,
    /// The pause state each icon was made with.
    made_paused: Vec<bool>,
    on: Option<Rc<dyn Fn(TrayCommand)>>,
}

// SAFETY-free: tests run Core on one thread; the callback is only called from it.
struct FakeIcon(FakeTray);

impl TrayIcon for FakeIcon {
    fn set_paused(&mut self, paused: bool) {
        self.0.0.lock().unwrap().paused.push(paused);
    }
}

impl Drop for FakeIcon {
    fn drop(&mut self) {
        self.0.0.lock().unwrap().removed += 1;
    }
}

impl FakeTray {
    fn options(&self) -> Options {
        let mut options = headless();
        let me = self.clone();
        options.tray = Box::new(move |paused, on| {
            let mut state = me.0.lock().unwrap();
            state.made += 1;
            state.made_paused.push(paused);
            state.on = Some(Rc::from(on));
            Ok(Box::new(FakeIcon(me.clone())))
        });
        options
    }

    fn counts(&self) -> (u32, u32) {
        let state = self.0.lock().unwrap();
        (state.made, state.removed)
    }

    /// The icon's click or menu choice.
    fn send(&self, command: TrayCommand) {
        let on = self.0.lock().unwrap().on.clone().unwrap();
        on(command);
    }
}

#[test]
fn the_tray_icon_follows_its_setting() {
    let sb = Sandbox::new("tray-setting");
    sb.write(
        "[general]
tray_icon = false
",
    );
    let tray = FakeTray::default();
    let mut app = sb.start(tray.options());
    assert_eq!(tray.counts(), (0, 0));

    sb.write(
        "[general]
tray_icon = true
",
    );
    app.on_settings_file_changed();
    assert_eq!(tray.counts(), (1, 0));

    // Another change of the file leaves the icon alone.
    sb.write(
        "[general]
tray_icon = true

[screenshots]
sound = false
",
    );
    app.on_settings_file_changed();
    assert_eq!(tray.counts(), (1, 0));

    sb.write(
        "[general]
tray_icon = false
",
    );
    app.on_settings_file_changed();
    assert_eq!(tray.counts(), (1, 1));
}

#[test]
fn the_tray_icon_is_made_at_start_when_the_setting_is_on() {
    let sb = Sandbox::new("tray-start");
    sb.write(
        "[general]
tray_icon = true
",
    );
    let tray = FakeTray::default();
    let app = sb.start(tray.options());
    assert_eq!(tray.counts(), (1, 0));
    drop(app);
    assert_eq!(tray.counts(), (1, 1));
}

#[test]
fn the_tray_quit_ends_core_as_snip_quit_does() {
    let sb = Sandbox::new("tray-quit");
    sb.write(
        "[general]
tray_icon = true
",
    );
    let tray = FakeTray::default();
    let mut app = sb.start(tray.options());
    tray.send(TrayCommand::Quit);
    app.run_pending();
    assert!(app.quit_requested(), "Quit from the tray ends Core");

    // The same state `snip quit` leaves.
    let sb2 = Sandbox::new("tray-quit-cli");
    let mut other = sb2.start(headless());
    other.on_command(Command::Quit);
    assert!(other.quit_requested());
}

#[test]
fn the_tray_pause_entry_pauses_and_resumes() {
    let sb = Sandbox::new("tray-pause");
    sb.write(
        "[general]
tray_icon = true
",
    );
    let tray = FakeTray::default();
    let mut app = sb.start(tray.options());
    assert!(!app.is_paused());
    tray.send(TrayCommand::PauseToggle);
    app.run_pending();
    assert!(app.is_paused());
    tray.send(TrayCommand::PauseToggle);
    app.run_pending();
    assert!(!app.is_paused());
    assert_eq!(tray.0.lock().unwrap().paused, [true, false]);
}

#[test]
fn pause_outlasts_a_restart_until_resumed() {
    let sb = Sandbox::new("pause-restart");
    sb.write(
        "[general]
first_run_done = true
tray_icon = true
",
    );
    let paused_in_file = || {
        let text = std::fs::read_to_string(sb.settings()).unwrap();
        snip_settings::parse(&text).unwrap().general.paused
    };
    let mut app = sb.start(FakeTray::default().options());
    app.on_command(Command::Pause);
    app.run_pending();
    assert!(paused_in_file(), "Pause is written into the settings file");
    drop(app);

    // Started again: paused at once, the icon made in its paused look, no trigger taken.
    let tray = FakeTray::default();
    let mut app = sb.start(tray.options());
    assert!(app.is_paused());
    assert_eq!(tray.0.lock().unwrap().made_paused, [true]);
    app.on_trigger(Trigger::Screenshot);
    assert_eq!(app.captures_started(), 0);
    app.on_command(Command::Resume);
    assert!(!app.is_paused());
    app.run_pending();
    assert!(!paused_in_file(), "Resume clears the key");
}

// ---------- First run ----------

const PRINT_SCREEN_KEY: &str = r"HKCU\Control Panel\Keyboard";
const PRINT_SCREEN_VALUE: &str = "PrintScreenKeyForSnippingEnabled";
const RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";

/// The windows helper's windows Core asked for, in order; nothing is started.
#[derive(Clone, Default)]
struct Launches(Arc<Mutex<Vec<UiWindow>>>);

impl Launches {
    /// Headless options with Windows settings in `store` and the windows helper counted.
    fn options(&self, store: Box<dyn Store>) -> Options {
        let mut options = Options::headless(store);
        let me = self.clone();
        options.ui = Box::new(move |window| {
            me.0.lock().unwrap().push(window);
            Ok(())
        });
        options
    }

    fn asked(&self) -> Vec<UiWindow> {
        self.0.lock().unwrap().clone()
    }
}

impl Sandbox {
    fn data(&self) -> PathBuf {
        self.dir.join("data")
    }

    /// The ids of the Windows settings Core changed, from its journal file.
    fn journal(&self) -> Vec<String> {
        Journal::open(&self.data().join("journal.toml"))
            .unwrap()
            .pending()
    }

    fn file(&self) -> Option<Vec<u8>> {
        std::fs::read(self.settings()).ok()
    }

    /// A start as `facet.exe` makes it: whether Core ran here before is looked up first.
    fn start_as_core(&self, options: Options) -> App {
        let mut options = options;
        options.ran_before = snip_core::ran_before(&self.data());
        self.start(options)
    }
}

/// "Done" on the first-run page: its choices and `first_run_done = true` in one write.
fn press_done(sb: &Sandbox, app: &mut App) {
    let set = |section, key, value: &str| Edit::Set {
        section,
        key,
        value: value.to_owned(),
    };
    let edits = [
        set("shortcuts", "take_print_screen", "true"),
        set("general", "start_at_sign_in", "true"),
        set("general", "first_run_done", "true"),
    ];
    snip_settings::write_values(&sb.settings(), &edits, |_| true).unwrap();
    app.on_settings_file_changed();
}

/// A fresh install: no key, no journal entry, no Windows setting until "Done"; then the
/// keys and the PrtScn and startup entries at once. Windows settings go to the test's own
/// registry key (`HKCU\Software\snip-test`), the windows helper to a counter.
#[test]
fn a_fresh_install_takes_nothing_until_first_run_is_done() {
    let sb = Sandbox::new("first-run-fresh");
    let reg = Remapped::new("first-run-fresh");
    let store = reg.store.clone();
    let launches = Launches::default();
    let mut app = sb.start_as_core(launches.options(Box::new(reg.store.clone())));

    assert!(!app.first_run_done());
    assert_eq!(launches.asked(), [UiWindow::FirstRun]);
    assert_eq!(sb.journal(), Vec::<String>::new(), "no journal entry");
    assert_eq!(store.read(PRINT_SCREEN_KEY, PRINT_SCREEN_VALUE), None);
    assert_eq!(store.read(RUN_KEY, "Facet"), None);
    let text = String::from_utf8(sb.file().unwrap()).unwrap();
    assert_eq!(text, "[general]\nfirst_run_done = false\n");
    // Pause and resume take nothing either.
    app.on_command(Command::Pause);
    app.on_command(Command::Resume);
    assert_eq!(sb.journal(), Vec::<String>::new());
    assert_eq!(store.read(PRINT_SCREEN_KEY, PRINT_SCREEN_VALUE), None);
    // Facet started again meanwhile: the page comes back rather than Core waiting silently.
    app.on_command(Command::Start);
    assert_eq!(launches.asked(), [UiWindow::FirstRun, UiWindow::FirstRun]);

    press_done(&sb, &mut app);
    assert!(app.first_run_done());
    assert_eq!(
        store.read(PRINT_SCREEN_KEY, PRINT_SCREEN_VALUE).as_deref(),
        Some("0")
    );
    assert!(store.read(RUN_KEY, "Facet").is_some());
    let journal = sb.journal();
    assert!(journal.iter().any(|id| id == "print-screen"), "{journal:?}");
    assert!(journal.iter().any(|id| id == "startup"), "{journal:?}");
    app.on_command(Command::Start);
    assert_eq!(launches.asked().len(), 2, "no page once first run is done");
    drop(app);
}

/// The user's own file (a comment, their lines, no `[general]`): keys and Windows settings
/// as before, no first-run page, and the file gains `first_run_done = true` once, every
/// other byte the same.
#[test]
fn an_existing_install_keeps_its_keys_and_gains_the_key_once() {
    // LF, and CRLF as the user's real file has it on every line (no BOM, no [general]).
    let shapes = [
        (
            "lf",
            "# my settings\n[screenshots]\nauto_save = false\n",
            "\n[general]\nfirst_run_done = true\n",
        ),
        (
            "crlf",
            "# my settings\r\n[screenshots]\r\nauto_save = false\r\n\r\n[text]\r\nenabled = true\r\n\r\n[shortcuts]\r\nalways_win_shift_s = true\r\n",
            "\r\n[general]\r\nfirst_run_done = true\r\n",
        ),
    ];
    for (tag, theirs, added) in shapes {
        let sb = Sandbox::new(&format!("first-run-existing-{tag}"));
        sb.write(theirs);
        let launches = Launches::default();
        let store = MemoryStore::default();
        let app = sb.start_as_core(launches.options(Box::new(store.clone())));

        assert!(app.first_run_done(), "{tag}");
        assert!(!app.settings().screenshots.auto_save, "{tag}");
        assert_eq!(launches.asked(), [], "{tag}");
        assert_eq!(
            store.read(PRINT_SCREEN_KEY, PRINT_SCREEN_VALUE).as_deref(),
            Some("0"),
            "{tag}"
        );
        assert!(store.read(RUN_KEY, "Facet").is_some(), "{tag}");
        let after = String::from_utf8(sb.file().unwrap()).unwrap();
        assert_eq!(after, format!("{theirs}{added}"), "{tag}");
        drop(app);

        // The next start finds it done and writes nothing.
        let app = sb.start_as_core(launches.options(Box::new(store.clone())));
        assert!(app.first_run_done(), "{tag}");
        assert_eq!(
            String::from_utf8(sb.file().unwrap()).unwrap(),
            after,
            "{tag}"
        );
        assert_eq!(launches.asked(), [], "{tag}");
        drop(app);
    }
}

/// Every row of the first-run table, from the file and the logs folder at start.
#[test]
fn first_run_follows_the_file_as_it_was_at_start() {
    struct Row {
        name: &'static str,
        file: Option<&'static [u8]>,
        logs: bool,
        done: bool,
        /// The file afterwards; `None`: as it was.
        after: Option<&'static [u8]>,
    }
    let rows = [
        Row {
            name: "no file, no earlier run",
            file: None,
            logs: false,
            done: false,
            after: Some(b"[general]\nfirst_run_done = false\n"),
        },
        Row {
            name: "not done yet",
            file: Some(b"[general]\nfirst_run_done = false\n"),
            logs: true,
            done: false,
            after: None,
        },
        Row {
            name: "no file, but an earlier run's logs",
            file: None,
            logs: true,
            done: true,
            after: Some(b"[general]\nfirst_run_done = true\n"),
        },
        Row {
            name: "done",
            file: Some(b"[general]\nfirst_run_done = true\n"),
            logs: false,
            done: true,
            after: None,
        },
        Row {
            name: "a file without the key",
            file: Some(b"[screenshots]\nauto_save = false\n"),
            logs: false,
            done: true,
            after: Some(b"[screenshots]\nauto_save = false\n\n[general]\nfirst_run_done = true\n"),
        },
        Row {
            name: "a file that does not parse",
            file: Some(b"= broken"),
            logs: false,
            done: true,
            after: None,
        },
        Row {
            name: "a file that cannot be read (not UTF-8)",
            file: Some(&[0xff, 0xfe, 0x00, 0x9f]),
            logs: false,
            done: true,
            after: None,
        },
    ];
    for (i, row) in rows.iter().enumerate() {
        let sb = Sandbox::new(&format!("first-run-row-{i}"));
        if let Some(bytes) = row.file {
            std::fs::write(sb.settings(), bytes).unwrap();
        }
        if row.logs {
            std::fs::create_dir_all(sb.data().join("logs")).unwrap();
        }
        let launches = Launches::default();
        let app = sb.start_as_core(launches.options(Box::new(MemoryStore::default())));
        let name = row.name;
        assert_eq!(app.first_run_done(), row.done, "{name}");
        let page: &[UiWindow] = if row.done { &[] } else { &[UiWindow::FirstRun] };
        assert_eq!(launches.asked(), page, "{name}");
        // No Windows setting is touched while the file cannot be read: what the user chose
        // is not known.
        let reads = row.file.is_none_or(|bytes| {
            std::str::from_utf8(bytes).is_ok_and(|text| snip_settings::parse(text).is_ok())
        });
        let journal = sb.journal();
        assert_eq!(
            journal.iter().any(|id| id == "print-screen"),
            row.done && reads,
            "{name}: {journal:?}"
        );
        assert_eq!(sb.file().as_deref(), row.after.or(row.file), "{name}");
        drop(app);
    }
}

/// Core writes a key of its own before "Done" (the overlay's mode): the next start still
/// finds first run not done, and shows the page again.
#[test]
fn a_key_core_writes_before_done_keeps_first_run_not_done() {
    let sb = Sandbox::new("first-run-mode");
    let launches = Launches::default();
    let app = sb.start_as_core(launches.options(Box::new(MemoryStore::default())));
    assert!(!app.first_run_done());
    // What Core writes when the overlay closes in another mode.
    let mode = Edit::Set {
        section: "screenshots",
        key: "mode",
        value: "\"window\"".to_owned(),
    };
    snip_settings::write_values(&sb.settings(), &[mode], |_| true).unwrap();
    drop(app);
    // A real run made its logs folder meanwhile.
    std::fs::create_dir_all(sb.data().join("logs")).unwrap();

    let app = sb.start_as_core(launches.options(Box::new(MemoryStore::default())));
    assert!(!app.first_run_done());
    let text = String::from_utf8(sb.file().unwrap()).unwrap();
    assert_eq!(
        snip_settings::first_run(Some(&text), true),
        FirstRun::NotDone
    );
    assert_eq!(launches.asked(), [UiWindow::FirstRun, UiWindow::FirstRun]);
    assert_eq!(sb.journal(), Vec::<String>::new());
    drop(app);
}

/// Once done, a file written again without the key (by hand, by the end-to-end harness)
/// leaves first run done and the keys taken.
#[test]
fn first_run_stays_done_when_the_key_goes() {
    let sb = Sandbox::new("first-run-stays");
    sb.write("[general]\nfirst_run_done = true\n[screenshots]\npreview_seconds = 4\n");
    let store = MemoryStore::default();
    let mut app = sb.start_as_core(Options::headless(Box::new(store.clone())));
    let before = app.settings().clone();
    sb.write("[general]\nfirst_run_done = false\n[screenshots]\npreview_seconds = 4\n");
    app.on_settings_file_changed();
    assert!(app.first_run_done());
    assert_eq!(app.settings(), &before, "nothing to apply");
    sb.write("[screenshots]\npreview_seconds = 9\n");
    app.on_settings_file_changed();
    assert!(app.first_run_done() && app.settings().general.first_run_done);
    assert_eq!(app.settings().screenshots.preview_seconds, 9);
    assert_eq!(
        store.read(PRINT_SCREEN_KEY, PRINT_SCREEN_VALUE).as_deref(),
        Some("0")
    );
    drop(app);
}

// ---------- Recording ----------

/// A stand-in for `facet-video.exe`: the launcher counts its starts, and its pipe takes the
/// requests Core sends. Each start's process "exits" when the test says so.
struct FakeHelper {
    starts: Arc<Mutex<u32>>,
    /// Each start's command line.
    launches: Arc<Mutex<Vec<Vec<String>>>>,
    requests: Arc<Mutex<Vec<snip_ipc::VideoRequest>>>,
    exit: Arc<Mutex<Option<std::sync::mpsc::Sender<u32>>>>,
    /// Each call holding the display on (`true`) or letting it go.
    held: Arc<Mutex<Vec<bool>>>,
    core_pipe: String,
    _server: snip_ipc::Server,
}

impl FakeHelper {
    fn new(test: &str) -> FakeHelper {
        let core_pipe = format!(r"\\.\pipe\snip-core-test-{}-{test}", std::process::id());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&requests);
        let server = snip_ipc::Server::listen_as::<snip_ipc::VideoProtocol>(
            &snip_ipc::video_pipe_name(&core_pipe),
            move |r| {
                // Core's question as it starts, not a job.
                if r == snip_ipc::VideoRequest::Report {
                    return snip_ipc::VideoReply::State {
                        state: snip_ipc::RecState::Idle,
                    };
                }
                seen.lock().unwrap().push(r);
                snip_ipc::VideoReply::Ok
            },
        )
        .unwrap();
        FakeHelper {
            starts: Arc::default(),
            launches: Arc::default(),
            requests,
            exit: Arc::default(),
            held: Arc::default(),
            core_pipe,
            _server: server,
        }
    }

    /// Headless options with this helper and a notifier that keeps what it is shown.
    fn options(&self, shown: &Shown) -> Options {
        let mut options = headless();
        let starts = Arc::clone(&self.starts);
        let exit = Arc::clone(&self.exit);
        let launches = Arc::clone(&self.launches);
        options.video = Box::new(move |args| {
            *starts.lock().unwrap() += 1;
            launches
                .lock()
                .unwrap()
                .push(args.iter().map(|a| (*a).to_owned()).collect());
            let (tx, rx) = std::sync::mpsc::channel();
            *exit.lock().unwrap() = Some(tx);
            Ok(snip_core::VideoChild::simulated(rx))
        });
        options.core_pipe = self.core_pipe.clone();
        let held = Arc::clone(&self.held);
        options.display_hold = Box::new(move |on| held.lock().unwrap().push(on));
        let shown = shown.clone();
        options.notifier = Box::new(move |_, _, _, _| Some(Box::new(shown)));
        options
    }

    fn starts(&self) -> u32 {
        *self.starts.lock().unwrap()
    }

    fn jobs(&self) -> Vec<snip_ipc::RecordJob> {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .filter_map(|r| match r {
                snip_ipc::VideoRequest::Start { job } => Some(job.clone()),
                _ => None,
            })
            .collect()
    }

    /// The file the `n`th job asked for, which is the one the helper reports.
    fn clip(&self, app: &mut App, n: usize) -> PathBuf {
        assert!(pump_until(app, Duration::from_secs(3), |_| {
            self.jobs().len() >= n
        }));
        self.jobs()[n - 1].out_path.clone()
    }

    fn exits(&self, code: u32) {
        let tx = self.exit.lock().unwrap().take().unwrap();
        tx.send(code).unwrap();
    }
}

/// The recordings' notices Core handed to the notifier.
#[derive(Clone, Default)]
struct Shown(Arc<Mutex<Vec<snip_core::ClipNotice>>>);

impl snip_core::Notifier for Shown {
    fn available(&self) -> bool {
        true
    }

    fn show(&mut self, notice: snip_core::Notice) {
        if let Some(clip) = notice.clip {
            self.0.lock().unwrap().push(clip);
        }
    }

    fn withdraw(&mut self, _capture: u64) {}
}

impl Shown {
    fn all(&self) -> Vec<snip_core::ClipNotice> {
        self.0.lock().unwrap().clone()
    }
}

const PRIMARY: snip_geometry::Rect = snip_geometry::Rect {
    left: 0,
    top: 0,
    right: 1920,
    bottom: 1080,
};
const RIGHT: snip_geometry::Rect = snip_geometry::Rect {
    left: 1920,
    top: 0,
    right: 3840,
    bottom: 1080,
};

fn zone(left: i32, top: i32, right: i32, bottom: i32) -> snip_core::RecordSelection {
    snip_core::RecordSelection::Zone {
        zone: snip_geometry::Rect {
            left,
            top,
            right,
            bottom,
        },
        monitors: vec![PRIMARY, RIGHT],
    }
}

/// A sandbox whose recordings go to a folder of its own.
fn recording_sandbox(test: &str) -> (Sandbox, PathBuf) {
    let sb = Sandbox::new(test);
    let videos = sb.dir.join("videos");
    sb.write(&format!(
        "[recording]\nfolder = '{}'\nmicrophone = false\n",
        videos.display()
    ));
    (sb, videos)
}

fn recording(elapsed_ms: u64) -> snip_ipc::RecState {
    snip_ipc::RecState::Recording {
        elapsed_ms,
        mic: snip_ipc::MicState::Off,
    }
}

#[test]
fn start_sends_one_job_into_the_recordings_folder() {
    let (sb, videos) = recording_sandbox("rec-start");
    let helper = FakeHelper::new("rec-start");
    let shown = Shown::default();
    let mut app = sb.start(helper.options(&shown));
    // A zone across two monitors is clipped to the one holding most of it.
    snip_core::start_recording(&mut app, zone(1800, 100, 2400, 500)).unwrap();
    assert!(app.recording());
    assert!(pump_until(&mut app, Duration::from_secs(3), |_| {
        !helper.jobs().is_empty()
    }));
    let jobs = helper.jobs();
    assert_eq!(jobs.len(), 1);
    assert_eq!(helper.starts(), 1);
    let job = &jobs[0];
    assert!(job.out_path.starts_with(&videos), "{:?}", job.out_path);
    let name = job.out_path.file_name().unwrap().to_string_lossy();
    assert!(
        name.starts_with("Screen Recording ") && name.ends_with(".mp4"),
        "{name}"
    );
    assert!(job.thumbnail_path.starts_with(sb.data()));
    assert_eq!(
        job.target,
        snip_ipc::Target::Zone {
            monitor: RIGHT.into(),
            rect: snip_ipc::PixelRect {
                left: 1920,
                top: 100,
                right: 2400,
                bottom: 500
            },
        }
    );
    assert!(!job.microphone);
    assert_eq!(job.fps, 60);
}

/// Windows' display timeout never ends a recording. The display
/// is held on from the start until the recording has ended, whichever way it ends: kept,
/// discarded, or the helper gone.
#[test]
fn the_display_is_held_on_while_a_recording_runs() {
    let (sb, _) = recording_sandbox("rec-display");
    let helper = FakeHelper::new("rec-display");
    let shown = Shown::default();
    let mut app = sb.start(helper.options(&shown));
    let held = || helper.held.lock().unwrap().clone();
    let start = |app: &mut snip_core::App| {
        snip_core::start_recording(app, zone(100, 100, 900, 600)).unwrap();
    };
    start(&mut app);
    assert_eq!(held(), [true]);
    app.on_recording_state(recording(1200));
    app.on_recording_state(snip_ipc::RecState::Finishing);
    assert_eq!(held(), [true], "held once, through the recording");
    let clip = helper.clip(&mut app, 1);
    app.on_recording_state(snip_ipc::RecState::Finished {
        job_id: None,
        path: clip,
        duration_ms: 1200,
        stopped: snip_ipc::StopReason::User,
        without_sound: false,
        thumbnail: None,
        opened: false,
    });
    assert_eq!(held(), [true, false]);
    start(&mut app);
    app.on_recording_state(snip_ipc::RecState::Discarded);
    assert_eq!(held(), [true, false, true, false]);
    start(&mut app);
    app.on_recording_state(recording(800));
    helper.exits(0xC000_0005);
    assert!(pump_until(&mut app, Duration::from_secs(3), |a| !a.recording()));
    assert_eq!(held(), [true, false, true, false, true, false]);
    drop(app);
}

#[test]
fn a_zone_too_small_or_recording_off_is_refused() {
    let (sb, _) = recording_sandbox("rec-refuse");
    let helper = FakeHelper::new("rec-refuse");
    let shown = Shown::default();
    let mut app = sb.start(helper.options(&shown));
    assert_eq!(
        snip_core::start_recording(&mut app, zone(10, 10, 25, 400)),
        Err(snip_core::RecordRefusal::ZoneTooSmall)
    );
    sb.write("[recording]\nenabled = false\n");
    app.on_settings_file_changed();
    assert_eq!(
        snip_core::start_recording(&mut app, zone(10, 10, 500, 400)),
        Err(snip_core::RecordRefusal::Off)
    );
    assert_eq!(helper.starts(), 0);
    assert!(!app.recording());
}

#[test]
fn a_second_record_while_recording_is_refused() {
    let (sb, _) = recording_sandbox("rec-twice");
    let helper = FakeHelper::new("rec-twice");
    let shown = Shown::default();
    let mut app = sb.start(helper.options(&shown));
    snip_core::start_recording(&mut app, zone(100, 100, 900, 600)).unwrap();
    app.on_recording_state(recording(1200));
    assert_eq!(
        snip_core::start_recording(&mut app, zone(100, 100, 900, 600)),
        Err(snip_core::RecordRefusal::AlreadyRunning)
    );
    assert_eq!(helper.starts(), 1);
    // Over the pipe too: refused, and still one start.
    let handle = app.handle();
    let asked = std::thread::spawn(move || {
        snip_core::answer(&handle, snip_ipc::Request::Record { mode: None })
    });
    assert!(pump_until(&mut app, Duration::from_secs(5), |_| {
        asked.is_finished()
    }));
    assert_eq!(
        asked.join().unwrap(),
        snip_ipc::Reply::Refused {
            reason: "A recording is already running".to_owned()
        }
    );
    assert_eq!(helper.starts(), 1);
}

#[test]
fn a_helper_that_exits_while_recording_stops_the_recording() {
    let (sb, _) = recording_sandbox("rec-crash");
    let helper = FakeHelper::new("rec-crash");
    let shown = Shown::default();
    let mut app = sb.start(helper.options(&shown));
    snip_core::start_recording(&mut app, zone(100, 100, 900, 600)).unwrap();
    app.on_recording_state(recording(3000));
    helper.exits(0xC000_0005);
    assert!(pump_until(&mut app, Duration::from_secs(3), |a| !a.recording()));
    assert_eq!(
        shown.all(),
        [snip_core::ClipNotice::Message {
            title: "Recording stopped",
            line: "Something happened, and we\u{2019}ve stopped recording. Wait a bit, then \
                   try again.",
        }]
    );
    // The next recording starts the helper again.
    snip_core::start_recording(&mut app, zone(100, 100, 900, 600)).unwrap();
    assert_eq!(helper.starts(), 2);
}

#[test]
fn the_helper_is_told_the_folders_core_uses() {
    // The helper never looks for Facet's folders itself (Core may be on
    // the old snip ones this run); Core names them on its command line.
    let (sb, _) = recording_sandbox("rec-folders");
    let helper = FakeHelper::new("rec-folders");
    let shown = Shown::default();
    let mut app = sb.start(helper.options(&shown));
    snip_core::start_recording(&mut app, zone(100, 100, 900, 600)).unwrap();
    let data = sb.data().to_string_lossy().into_owned();
    let settings = sb.settings().to_string_lossy().into_owned();
    assert_eq!(
        *helper.launches.lock().unwrap(),
        [vec![
            "--data".to_owned(),
            data,
            "--settings".to_owned(),
            settings,
            "record".to_owned()
        ]]
    );
}

#[test]
fn a_launch_handed_to_a_running_helper_is_no_crash_and_that_helper_is_watched() {
    // A helper that outlived an earlier Core takes the recording; the
    // facet-video.exe this Core started hands it its arguments and ends.
    let (sb, _) = recording_sandbox("rec-forward");
    let helper = FakeHelper::new("rec-forward");
    let shown = Shown::default();
    let mut app = sb.start(helper.options(&shown));
    snip_core::start_recording(&mut app, zone(100, 100, 900, 600)).unwrap();
    assert!(pump_until(&mut app, Duration::from_secs(3), |_| {
        !helper.jobs().is_empty()
    }));
    helper.exits(u32::from(snip_ipc::HELPER_FORWARDED_EXIT));
    assert!(!pump_until(&mut app, Duration::from_millis(500), |a| {
        !a.recording()
    }));
    assert!(shown.all().is_empty(), "{:?}", shown.all());
    // The helper that answered is Core's now: the next recording starts no other.
    app.on_recording_state(snip_ipc::RecState::Discarded);
    assert!(!app.recording());
    snip_core::start_recording(&mut app, zone(100, 100, 900, 600)).unwrap();
    assert!(pump_until(&mut app, Duration::from_secs(3), |_| {
        helper.jobs().len() == 2
    }));
    assert_eq!(helper.starts(), 1);
}

#[test]
fn settings_changed_during_a_recording_apply_after_it_ends() {
    let sb = Sandbox::new("rec-settings");
    let videos = sb.dir.join("videos");
    sb.write(&format!(
        "[recording]\nfolder = '{}'\nmicrophone = false\nafter_stop = \"notify\"\n",
        videos.display()
    ));
    let helper = FakeHelper::new("rec-settings");
    let shown = Shown::default();
    let mut app = sb.start(helper.options(&shown));
    snip_core::start_recording(&mut app, zone(100, 100, 900, 600)).unwrap();
    app.on_recording_state(recording(500));
    sb.write(&format!(
        "[recording]\nfolder = '{}'\nmicrophone = false\nafter_stop = \"notify\"\nfps = 30\n",
        videos.display()
    ));
    app.on_settings_file_changed();
    assert!(app.last_applied().deferred);
    assert_eq!(app.settings().recording.fps, 60);
    let clip = helper.clip(&mut app, 1);
    app.on_recording_state(snip_ipc::RecState::Finished {
        job_id: None,
        path: clip.clone(),
        duration_ms: 4000,
        stopped: snip_ipc::StopReason::User,
        without_sound: false,
        thumbnail: None,
        opened: false,
    });
    assert!(pump_until(&mut app, SETTINGS_WAIT, |a| {
        a.settings().recording.fps == 30
    }));
    assert!(!app.recording());
    assert_eq!(
        shown.all(),
        [snip_core::ClipNotice::Saved {
            path: clip,
            thumbnail: None,
            warning: None,
        }]
    );
}

/// After Stop the clip opens in its clip window, in the helper that recorded it, as Snipping
/// Tool's does (`[recording] after_stop`'s default): the job asks the helper for it, and a
/// report that it opened shows no notice and keeps that helper, with no OpenClip from Core.
/// Missing sound is still said; a clip the helper did not open, or that stopped by itself,
/// shows its notice at once. With "notify" the job does not ask.
#[test]
fn a_clip_the_user_stopped_opens_for_review() {
    let (sb, videos) = recording_sandbox("rec-review");
    let helper = FakeHelper::new("rec-review");
    let shown = Shown::default();
    let mut app = sb.start(helper.options(&shown));
    let jobs = |app: &mut App, n: usize| {
        helper.clip(app, n);
        let jobs = helper.jobs();
        jobs.iter().map(|j| j.review).collect::<Vec<_>>()
    };
    let finish = |app: &mut App, n: usize, stopped, without_sound, opened| {
        snip_core::start_recording(app, zone(100, 100, 900, 600)).unwrap();
        let clip = helper.clip(app, n);
        app.on_recording_state(recording(4000));
        app.on_recording_state(snip_ipc::RecState::Finished {
            job_id: None,
            path: clip.clone(),
            duration_ms: 4000,
            stopped,
            without_sound,
            thumbnail: None,
            opened,
        });
        clip
    };

    finish(&mut app, 1, snip_ipc::StopReason::User, false, true);
    assert_eq!(jobs(&mut app, 1), [true]);
    assert!(shown.all().is_empty(), "{:?}", shown.all());

    finish(&mut app, 2, snip_ipc::StopReason::User, true, true);
    assert_eq!(jobs(&mut app, 2), [true, true]);
    assert_eq!(
        shown.all(),
        [snip_core::ClipNotice::Message {
            title: "Your video was saved without sound",
            line: "Make sure your audio device is on, isn\u{2019}t being used by another app, \
                   and Facet can use it.",
        }]
    );

    // The helper could not open its window: the notice, at once.
    let unopened = finish(&mut app, 3, snip_ipc::StopReason::User, false, false);
    let notices = shown.all();
    assert!(
        matches!(
            notices.last(),
            Some(snip_core::ClipNotice::Saved { path, warning: None, .. }) if *path == unopened
        ),
        "{notices:?}"
    );

    let full = finish(&mut app, 4, snip_ipc::StopReason::DiskFull, false, false);
    let notices = shown.all();
    assert!(
        matches!(
            notices.last(),
            Some(snip_core::ClipNotice::Saved { path, warning: Some(w), .. })
                if *path == full && w.title == "Recording stopped"
        ),
        "{notices:?}"
    );

    sb.write(&format!(
        "[recording]\nfolder = '{}'\nmicrophone = false\nafter_stop = \"notify\"\n",
        videos.display()
    ));
    app.on_settings_file_changed();
    snip_core::start_recording(&mut app, zone(100, 100, 900, 600)).unwrap();
    assert_eq!(jobs(&mut app, 5), [true, true, true, true, false]);
    // One helper all along: the one that opened the clip windows is still Core's.
    assert_eq!(helper.starts(), 1);
    assert!(
        !helper
            .requests
            .lock()
            .unwrap()
            .iter()
            .any(|r| matches!(r, snip_ipc::VideoRequest::OpenClip { .. }))
    );
}

#[test]
fn the_pipe_s_record_requests_and_the_helper_s_reports() {
    use snip_ipc::{Reply, Request};
    let (sb, _) = recording_sandbox("rec-pipe");
    let helper = FakeHelper::new("rec-pipe");
    let shown = Shown::default();
    let mut app = sb.start(helper.options(&shown));
    let ask = |app: &mut App, request: Request| {
        let handle = app.handle();
        let asked = std::thread::spawn(move || snip_core::answer(&handle, request));
        assert!(pump_until(app, Duration::from_secs(5), |_| asked.is_finished()));
        asked.join().unwrap()
    };
    let recording_now = |app: &mut App| match ask(app, Request::Status) {
        Reply::Status { recording, .. } => recording,
        other => panic!("Status is answered with Status, not {other:?}"),
    };
    // Opens the overlay on its Record side (none in a headless run): nothing starts yet.
    assert_eq!(ask(&mut app, Request::Record { mode: None }), Reply::Ok);
    assert_eq!(helper.starts(), 0);
    assert!(!recording_now(&mut app));
    let state = Request::RecordingState {
        state: snip_ipc::RecState::Countdown { seconds_left: 3 },
    };
    assert_eq!(ask(&mut app, state), Reply::Ok);
    assert!(recording_now(&mut app));
    let state = Request::RecordingState {
        state: snip_ipc::RecState::Discarded,
    };
    assert_eq!(ask(&mut app, state), Reply::Ok);
    assert!(!recording_now(&mut app));
}

/// With `[recording] enabled = false` no way in opens a recording and
/// `facet-video.exe` never starts: Win+Shift+R (which Core then leaves to Windows, see
/// `app::tests::the_record_keys_follow_the_recording_switch`), the tray's New recording (not
/// in the menu then either, see `tray_menu`'s tests) and `facet.exe record` over the pipe,
/// refused with its reason. Turned on while Core runs, the next Win+Shift+R opens the
/// overlay (none in a headless run: the capture is only counted).
#[test]
fn recording_off_opens_nothing_and_on_again_the_key_works() {
    use snip_ipc::{Reply, Request};
    let (sb, videos) = recording_sandbox("rec-off");
    sb.write(
        "[general]
tray_icon = true
[recording]
enabled = false
microphone = false
",
    );
    let helper = FakeHelper::new("rec-off");
    let shown = Shown::default();
    let tray = FakeTray::default();
    let mut options = helper.options(&shown);
    options.tray = tray.options().tray;
    let mut app = sb.start(options);
    app.on_trigger(Trigger::Record);
    tray.send(TrayCommand::Record);
    app.run_pending();
    let handle = app.handle();
    let asked =
        std::thread::spawn(move || snip_core::answer(&handle, Request::Record { mode: None }));
    assert!(pump_until(&mut app, Duration::from_secs(5), |_| {
        asked.is_finished()
    }));
    assert_eq!(
        asked.join().unwrap(),
        Reply::Refused {
            reason: "Recording is off in the settings".to_owned()
        }
    );
    assert_eq!(app.captures_started(), 0);
    assert_eq!(helper.starts(), 0);

    sb.write(&format!(
        "[general]
tray_icon = true
[recording]
folder = '{}'
microphone = false
",
        videos.display()
    ));
    app.on_settings_file_changed();
    assert!(app.settings().recording.enabled);
    app.on_trigger(Trigger::Record);
    assert_eq!(app.captures_started(), 1);
    assert_eq!(
        helper.starts(),
        0,
        "the overlay comes first; the helper with Start"
    );
}

/// With `notification = "card"` a saved clip shows the corner card's recording
/// layout, not a Windows notification, and each of its buttons reaches the clip: Open in the
/// player (the running helper's `OpenClip`), the folder with the clip selected, the file on
/// the clipboard. Explorer and the clipboard are stand-ins here.
#[test]
fn a_saved_clip_shows_the_card_whose_buttons_each_reach_the_clip() {
    use snip_core::{PreviewAction, PreviewNote};
    let sb = Sandbox::new("rec-card");
    let videos = sb.dir.join("videos");
    sb.write(&format!(
        "[screenshots]\nnotification = \"card\"\n[recording]\nfolder = '{}'\nmicrophone = false\n\
         after_stop = \"notify\"\n",
        videos.display()
    ));
    let helper = FakeHelper::new("rec-card");
    let shown = Shown::default();
    let revealed = Arc::new(Mutex::new(Vec::<PathBuf>::new()));
    let copied = Arc::new(Mutex::new(Vec::<PathBuf>::new()));
    let mut options = helper.options(&shown);
    let sink = Arc::clone(&revealed);
    options.reveal = Box::new(move |p| sink.lock().unwrap().push(p.to_path_buf()));
    let sink = Arc::clone(&copied);
    options.copy_file = Box::new(move |p, done| {
        sink.lock().unwrap().push(p.to_path_buf());
        done(Ok(()));
    });
    let mut app = sb.start(options);
    snip_core::start_recording(&mut app, zone(100, 100, 900, 600)).unwrap();
    app.on_recording_state(recording(4000));
    let clip = videos.join("Screen Recording 1.mp4");
    std::fs::create_dir_all(&videos).unwrap();
    std::fs::write(&clip, b"clip").unwrap();
    app.on_recording_state(snip_ipc::RecState::Finished {
        job_id: None,
        path: clip.clone(),
        duration_ms: 4000,
        stopped: snip_ipc::StopReason::User,
        without_sound: false,
        thumbnail: None,
        opened: false,
    });
    assert!(shown.all().is_empty(), "no Windows notification");
    let (id, note) = app.clip_card().expect("the card shows");
    assert_eq!(
        note,
        PreviewNote::ClipSaved {
            warning: None,
            temporary: false
        }
    );
    let card = snip_geometry::Rect {
        left: 0,
        top: 0,
        right: 360,
        bottom: 376,
    };
    let actions: Vec<_> = snip_render::preview_layout(card, 100, &note)
        .buttons
        .iter()
        .map(|b| b.action)
        .collect();
    assert_eq!(
        actions,
        [
            PreviewAction::Open,
            PreviewAction::Copy,
            PreviewAction::Share,
            PreviewAction::Folder
        ]
    );

    app.on_clip_card(id, PreviewAction::Folder);
    assert!(pump_until(&mut app, Duration::from_secs(3), |_| {
        !revealed.lock().unwrap().is_empty()
    }));
    assert_eq!(*revealed.lock().unwrap(), std::slice::from_ref(&clip));
    assert!(app.clip_card().is_none(), "a click ends the card");
    app.on_clip_card(id, PreviewAction::Copy);
    assert!(pump_until(&mut app, Duration::from_secs(3), |_| {
        !copied.lock().unwrap().is_empty()
    }));
    assert_eq!(*copied.lock().unwrap(), std::slice::from_ref(&clip));
    app.on_clip_card(id, PreviewAction::Open);
    let opened = |h: &FakeHelper| {
        h.requests
            .lock()
            .unwrap()
            .iter()
            .any(|r| matches!(r, snip_ipc::VideoRequest::OpenClip { path } if *path == clip))
    };
    assert!(pump_until(&mut app, Duration::from_secs(3), |_| opened(
        &helper
    )));
    assert_eq!(helper.starts(), 1, "the running helper opens it");

    // Missing files are checked after the worker replies in
    // a_late_clip_check_respects_deletion_and_a_changed_folder.

    // A message shows on the card too, with nothing to route.
    app.on_recording_state(snip_ipc::RecState::Failed {
        reason: snip_ipc::StopReason::DiskFull,
    });
    let (_, note) = app.clip_card().expect("the message's card shows");
    assert_eq!(
        note,
        PreviewNote::ClipMessage(snip_render::ClipWarning::new(
            "Recording stopped",
            "Free up some disk space, then try again.",
        ))
    );
}

/// With `[recording] auto_save = false` the clip goes to the data folder's temporary
/// recordings folder, never the recordings folder, and its file is on the clipboard as soon
/// as the helper reports it finished; its notice and its Copy button reach it there. A
/// recording that fails copies nothing.
#[test]
fn auto_save_off_records_into_the_temporary_folder_and_copies_at_the_stop() {
    let sb = Sandbox::new("rec-cliponly");
    let videos = sb.dir.join("videos");
    sb.write(&format!(
        "[screenshots]\nnotification = \"card\"\n[recording]\nfolder = '{}'\nmicrophone = false\n\
         after_stop = \"notify\"\nauto_save = false\n",
        videos.display()
    ));
    let helper = FakeHelper::new("rec-cliponly");
    let shown = Shown::default();
    let copied = Arc::new(Mutex::new(Vec::<PathBuf>::new()));
    let mut options = helper.options(&shown);
    let sink = Arc::clone(&copied);
    options.copy_file = Box::new(move |p, done| {
        sink.lock().unwrap().push(p.to_path_buf());
        done(Ok(()));
    });
    let mut app = sb.start(options);
    snip_core::start_recording(&mut app, zone(100, 100, 900, 600)).unwrap();
    assert!(pump_until(&mut app, Duration::from_secs(3), |_| {
        !helper.jobs().is_empty()
    }));
    let temporary = sb.data().join("Recordings (temporary)");
    let clip = helper.jobs()[0].out_path.clone();
    assert!(clip.starts_with(&temporary), "{clip:?}");
    assert!(temporary.is_dir() && !videos.exists());

    app.on_recording_state(recording(4000));
    assert!(
        copied.lock().unwrap().is_empty(),
        "nothing copied while recording"
    );
    std::fs::write(&clip, b"clip").unwrap();
    app.on_recording_state(snip_ipc::RecState::Finished {
        job_id: None,
        path: clip.clone(),
        duration_ms: 4000,
        stopped: snip_ipc::StopReason::User,
        without_sound: false,
        thumbnail: None,
        opened: false,
    });
    app.run_pending();
    assert_eq!(*copied.lock().unwrap(), std::slice::from_ref(&clip));
    let (id, note) = app.clip_card().expect("the card shows");
    assert_eq!(
        note,
        snip_core::PreviewNote::ClipSaved {
            warning: None,
            temporary: true
        }
    );
    // A temporary copy has Open, Copy and Share, without a folder button.
    let card = snip_geometry::Rect {
        left: 0,
        top: 0,
        right: 360,
        bottom: 336,
    };
    let actions: Vec<_> = snip_render::preview_layout(card, 100, &note)
        .buttons
        .iter()
        .map(|b| b.action)
        .collect();
    assert_eq!(
        actions,
        [
            snip_core::PreviewAction::Open,
            snip_core::PreviewAction::Copy,
            snip_core::PreviewAction::Share
        ]
    );
    // Its Copy button reaches the clip in the temporary folder.
    app.on_clip_card(id, snip_core::PreviewAction::Copy);
    assert!(pump_until(&mut app, Duration::from_secs(3), |_| {
        copied.lock().unwrap().len() == 2
    }));
    assert_eq!(copied.lock().unwrap().len(), 2);

    // Stopped early by a fault: the card says the progress was copied, not saved.
    snip_core::start_recording(&mut app, zone(100, 100, 900, 600)).unwrap();
    assert!(pump_until(&mut app, Duration::from_secs(3), |_| {
        helper.jobs().len() == 2
    }));
    let clip = helper.jobs()[1].out_path.clone();
    app.on_recording_state(recording(4000));
    std::fs::write(&clip, b"clip").unwrap();
    app.on_recording_state(snip_ipc::RecState::Finished {
        job_id: None,
        path: clip.clone(),
        duration_ms: 4000,
        stopped: snip_ipc::StopReason::EncoderFailed,
        without_sound: false,
        thumbnail: None,
        opened: false,
    });
    app.run_pending();
    assert_eq!(copied.lock().unwrap().len(), 3);
    let (_, note) = app.clip_card().expect("the card shows");
    assert_eq!(
        note,
        snip_core::PreviewNote::ClipSaved {
            warning: Some(snip_render::ClipWarning::new(
                "Recording stopped",
                "Something happened, and we\u{2019}ve stopped recording. Your progress was \
                 copied to the clipboard.",
            )),
            temporary: true
        }
    );

    snip_core::start_recording(&mut app, zone(100, 100, 900, 600)).unwrap();
    app.on_recording_state(snip_ipc::RecState::Failed {
        reason: snip_ipc::StopReason::EncoderFailed,
    });
    assert_eq!(
        copied.lock().unwrap().len(),
        3,
        "a failed recording copies nothing"
    );
}

/// A clip saved without sound, with `notification = "card"`, shows
/// one card that says so and keeps the clip's three actions; the warning does not get a
/// card of its own that the saved clip's would replace.
#[test]
fn a_clip_saved_without_sound_shows_one_card_with_the_warning_and_the_actions() {
    use snip_core::{PreviewAction, PreviewNote};
    let sb = Sandbox::new("rec-card-warn");
    let videos = sb.dir.join("videos");
    sb.write(&format!(
        "[screenshots]\nnotification = \"card\"\n[recording]\nfolder = '{}'\nmicrophone = false\n\
         after_stop = \"notify\"\n",
        videos.display()
    ));
    let helper = FakeHelper::new("rec-card-warn");
    let shown = Shown::default();
    let revealed = Arc::new(Mutex::new(Vec::<PathBuf>::new()));
    let mut options = helper.options(&shown);
    let sink = Arc::clone(&revealed);
    options.reveal = Box::new(move |p| sink.lock().unwrap().push(p.to_path_buf()));
    let mut app = sb.start(options);
    snip_core::start_recording(&mut app, zone(100, 100, 900, 600)).unwrap();
    app.on_recording_state(recording(4000));
    let clip = videos.join("Screen Recording 1.mp4");
    app.on_recording_state(snip_ipc::RecState::Finished {
        job_id: None,
        path: clip.clone(),
        duration_ms: 4000,
        stopped: snip_ipc::StopReason::User,
        without_sound: true,
        thumbnail: None,
        opened: false,
    });
    assert!(shown.all().is_empty(), "no Windows notification");
    let (id, note) = app.clip_card().expect("the card shows");
    let warning = snip_render::ClipWarning::new(
        "Your video was saved without sound",
        "Make sure your audio device is on, isn\u{2019}t being used by another app, and Facet can \
         use it.",
    );
    assert_eq!(
        note,
        PreviewNote::ClipSaved {
            warning: Some(warning),
            temporary: false
        }
    );
    let card = snip_geometry::Rect {
        left: 0,
        top: 0,
        right: 360,
        bottom: 396,
    };
    let actions: Vec<_> = snip_render::preview_layout(card, 100, &note)
        .buttons
        .iter()
        .map(|b| b.action)
        .collect();
    assert_eq!(
        actions,
        [
            PreviewAction::Open,
            PreviewAction::Copy,
            PreviewAction::Share,
            PreviewAction::Folder
        ]
    );
    // Its actions reach the clip (one that is on disk: a missing clip only gets a toast).
    std::fs::create_dir_all(&videos).unwrap();
    std::fs::write(&clip, b"").unwrap();
    app.on_clip_card(id, PreviewAction::Folder);
    assert!(pump_until(&mut app, Duration::from_secs(3), |_| {
        !revealed.lock().unwrap().is_empty()
    }));
    assert_eq!(*revealed.lock().unwrap(), std::slice::from_ref(&clip));
}
