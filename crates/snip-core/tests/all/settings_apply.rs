//! Settings applied while Core runs: only the keys that changed are
//! registered again, a key another program holds is reported while the others still work.
//!
//! Core runs with its keys but without windows. The settings take none of Windows' keys
//! (Win+Shift+S, PrtScn...), so no keyboard hook is installed; the only keys registered
//! are the extra screenshot key and, with recording on, the extra recording key, on
//! combinations nobody uses (Ctrl+Alt+Shift with F13 to F19, and Ctrl+Alt+F8, which a thread of this
//! test holds). Each test has keys of its own, as
//! nextest runs them side by side, each in its own process, and a registered key is the
//! whole session's: the crate's own `app::tests` take Ctrl+Alt+Shift+F20 and F21. Windows
//! settings go to memory.
//!
//! Change during a capture: `app::tests::change_during_capture_is_deferred`, in the crate,
//! where the overlay's windows can be kept hidden.

// A test program: unwrapping is how it reports failure.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use snip_core::{App, Options};
use snip_settings::Shortcut;
use snip_win::Store;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN, RegisterHotKey,
    UnregisterHotKey,
};

/// A settings file and a data folder of their own for one test, under the target folder.
struct Sandbox {
    dir: PathBuf,
}

impl Sandbox {
    fn new(test: &str) -> Sandbox {
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("snip-core-apply-{}-{test}", std::process::id()));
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

    fn start(&self) -> App {
        // Keys, but no windows; Windows settings in memory.
        let mut options = Options::headless(Box::new(MemoryStore::default()));
        options.keys = true;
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

/// A settings file that takes none of Windows' keys, with `extra` lines in `[shortcuts]`
/// and `screenshots` lines in `[screenshots]`.
fn settings(extra: &str, screenshots: &str) -> String {
    format!(
        "[general]
start_at_sign_in = false
[shortcuts]
take_screenshot_key = false
take_record_key = false
take_print_screen = false
take_window_key = false
take_text_key = false
take_picker_key = false
{extra}
[screenshots]
{screenshots}
"
    )
}

fn shortcut(text: &str) -> Shortcut {
    text.parse().unwrap()
}

fn modifiers(s: Shortcut) -> HOT_KEY_MODIFIERS {
    let mut m = MOD_NOREPEAT;
    for (held, flag) in [
        (s.win, MOD_WIN),
        (s.ctrl, MOD_CONTROL),
        (s.alt, MOD_ALT),
        (s.shift, MOD_SHIFT),
    ] {
        if held {
            m |= flag;
        }
    }
    m
}

/// Registers `s` on this thread; true when it could be (it is then let go at once).
fn try_register(s: Shortcut, id: i32) -> bool {
    let vk = u32::from(s.key.vk().unwrap());
    // SAFETY: no window: the hotkey belongs to this thread, which lets it go right away.
    let ok = unsafe { RegisterHotKey(None, id, modifiers(s), vk) }.is_ok();
    if ok {
        // SAFETY: registered just above, on this thread.
        let _ = unsafe { UnregisterHotKey(None, id) };
    }
    ok
}

/// Whether some program (Core, in these tests) holds `text` registered.
fn is_held(text: &str) -> bool {
    !try_register(shortcut(text), 0x5A01)
}

/// Another program holding a key: a thread of this test with the key registered, until it
/// is dropped.
struct Holder {
    stop: Option<mpsc::Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl Holder {
    fn hold(text: &str) -> Holder {
        let s = shortcut(text);
        let (stop, stopped) = mpsc::channel::<()>();
        let (held_tx, held) = mpsc::channel();
        let thread = std::thread::spawn(move || {
            let vk = u32::from(s.key.vk().unwrap());
            // SAFETY: no window: the hotkey belongs to this thread, which lets it go below.
            let ok = unsafe { RegisterHotKey(None, 0x5A02, modifiers(s), vk) }.is_ok();
            held_tx.send(ok).unwrap();
            if ok {
                let _ = stopped.recv();
                // SAFETY: registered above, on this thread.
                let _ = unsafe { UnregisterHotKey(None, 0x5A02) };
            }
        });
        assert!(held.recv().unwrap(), "{text} is free for the test to hold");
        Holder {
            stop: Some(stop),
            thread: Some(thread),
        }
    }
}

impl Drop for Holder {
    fn drop(&mut self) {
        self.stop.take();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Handles Core's events for up to `limit`, until `done` is true.
fn pump_until(app: &mut App, limit: Duration, mut done: impl FnMut(&App) -> bool) -> bool {
    let end = Instant::now() + limit;
    while Instant::now() < end {
        app.run_pending();
        if done(app) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    done(app)
}

#[test]
fn taken_shortcut_is_reported_and_others_still_apply() {
    // The settings window says which key failed, the other keys keep
    // working, Core does not stop.
    use snip_ipc::{Reply, Request};
    const OTHER: &str = "Ctrl+Alt+Shift+F13";
    let holder = Holder::hold("Ctrl+Alt+F8");
    assert!(!is_held(OTHER));
    let sb = Sandbox::new("taken");
    sb.write(&settings(&format!("extra_screenshot = \"{OTHER}\""), ""));
    let mut app = sb.start();
    assert!(app.last_applied().failed_shortcuts.is_empty());
    assert!(is_held(OTHER), "Core holds the extra screenshot key");
    // As the settings window saves: the file, then `SettingsChanged`, which re-reads it as
    // the folder watcher does.
    sb.write(&settings(
        "extra_screenshot = \"Ctrl+Alt+F8\"",
        "preview_seconds = 9",
    ));
    app.on_settings_file_changed();
    let applied = app.last_applied();
    assert_eq!(applied.failed_shortcuts, vec![shortcut("Ctrl+Alt+F8")]);
    assert!(!applied.deferred);
    assert_eq!(app.settings().screenshots.preview_seconds, 9);
    assert!(!is_held(OTHER), "the old key went back to Windows");
    // The settings window hears it in the status reply.
    let handle = app.handle();
    let asked = std::thread::spawn(move || snip_core::answer(&handle, Request::Status));
    assert!(pump_until(&mut app, Duration::from_secs(5), |_| asked.is_finished()));
    let Reply::Status {
        failed_shortcuts, ..
    } = asked.join().unwrap()
    else {
        panic!("Status is answered with Status");
    };
    assert_eq!(failed_shortcuts, vec!["Ctrl+Alt+F8".to_owned()]);
    drop(app);
    drop(holder);
}

#[test]
fn a_failed_key_is_tried_again_when_the_settings_change_or_status_is_asked() {
    // The program holding the key ends; the same binding then works
    // without being changed.
    use snip_ipc::{Reply, Request};
    const FIRST: &str = "Ctrl+Alt+Shift+F17";
    const SECOND: &str = "Ctrl+Alt+Shift+F18";
    let holder = Holder::hold(FIRST);
    let sb = Sandbox::new("retry");
    sb.write(&settings(&format!("extra_screenshot = \"{FIRST}\""), ""));
    let mut app = sb.start();
    assert_eq!(app.last_applied().failed_shortcuts, vec![shortcut(FIRST)]);
    drop(holder);
    // `SettingsChanged` with nothing changed in the file.
    app.on_settings_file_changed();
    assert!(app.last_applied().failed_shortcuts.is_empty());
    assert!(is_held(FIRST), "Core holds it now");

    let holder = Holder::hold(SECOND);
    sb.write(&settings(&format!("extra_screenshot = \"{SECOND}\""), ""));
    app.on_settings_file_changed();
    assert_eq!(app.last_applied().failed_shortcuts, vec![shortcut(SECOND)]);
    drop(holder);
    // A Status request, as the settings window asks when it comes to the front.
    let handle = app.handle();
    let asked = std::thread::spawn(move || snip_core::answer(&handle, Request::Status));
    assert!(pump_until(&mut app, Duration::from_secs(5), |_| asked.is_finished()));
    let Reply::Status {
        failed_shortcuts, ..
    } = asked.join().unwrap()
    else {
        panic!("Status is answered with Status");
    };
    assert!(failed_shortcuts.is_empty(), "{failed_shortcuts:?}");
    assert!(is_held(SECOND), "Core holds it now");
    drop(app);
    assert!(!is_held(SECOND), "Core let its key go as it ended");
}

#[test]
fn unchanged_keys_are_not_reregistered() {
    const SCREENSHOT: &str = "Ctrl+Alt+Shift+F14";
    const MOVED: &str = "Ctrl+Alt+Shift+F15";
    const RECORD: &str = "Ctrl+Alt+Shift+F16";
    let sb = Sandbox::new("unchanged");
    let keys = |screenshot: &str| {
        format!("extra_screenshot = \"{screenshot}\"\nextra_record = \"{RECORD}\"")
    };
    sb.write(&settings(&keys(SCREENSHOT), "preview_seconds = 4"));
    let mut app = sb.start();
    let registered = app.key_registrations();
    assert_eq!(registered, 2, "the extra screenshot and recording keys");
    assert!(is_held(SCREENSHOT));
    assert!(is_held(RECORD), "recording is on by default");

    let mut new = app.settings().clone();
    new.screenshots.preview_seconds = 9;
    let applied = app.apply(new);
    assert!(!applied.deferred && applied.failed_shortcuts.is_empty());
    assert_eq!(app.settings().screenshots.preview_seconds, 9);
    assert_eq!(app.key_registrations(), registered, "no key was touched");

    let mut new = app.settings().clone();
    new.shortcuts.extra_screenshot = Some(shortcut(MOVED));
    let applied = app.apply(new);
    assert!(!applied.deferred && applied.failed_shortcuts.is_empty());
    assert_eq!(
        app.key_registrations(),
        registered + 1,
        "only the extra screenshot key"
    );
    assert!(is_held(MOVED));
    assert!(!is_held(SCREENSHOT), "the old key went back to Windows");
    assert!(is_held(RECORD), "the recording key stays");
    drop(app);
}

#[test]
fn no_key_is_registered_until_first_run_is_done() {
    // A fresh install whose first-run page is still open takes no key, also
    // across a pause and a resume; "Done" takes them at once.
    const KEY: &str = "Ctrl+Alt+Shift+F19";
    let sb = Sandbox::new("first-run");
    let file = |done: bool| {
        settings(&format!("extra_screenshot = \"{KEY}\""), "").replace(
            "[general]\n",
            &format!("[general]\nfirst_run_done = {done}\n"),
        )
    };
    sb.write(&file(false));
    let mut app = sb.start();
    assert!(!app.first_run_done());
    assert_eq!(app.key_registrations(), 0);
    assert!(!is_held(KEY));
    app.on_command(snip_core::Command::Pause);
    app.on_command(snip_core::Command::Resume);
    assert_eq!(app.key_registrations(), 0);
    // Pause and Resume remember `paused` on the settings writer: on disk before the file
    // is replaced, as the first-run page writes it after the user has read it.
    app.run_pending();

    sb.write(&file(true));
    app.on_settings_file_changed();
    assert!(app.first_run_done());
    assert_eq!(app.key_registrations(), 1);
    assert!(is_held(KEY));
    drop(app);
    assert!(!is_held(KEY));
}
