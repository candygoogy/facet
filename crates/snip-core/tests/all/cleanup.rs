//! `facet.exe uninstall-cleanup`, with real facet.exe processes.
//!
//! The copies get a data folder of their own (`SNIP_DATA_DIR`, under the target folder) and
//! the test registry store (`SNIP_TEST_REGISTRY`): every Windows setting they read or change
//! lives under `HKCU\Software\snip-test\<tag>`, and Core runs headless (no key, no window,
//! no tray). No copy touches the user's own registry values, settings, journal or Core: the
//! pipe and the single instance are the data folder's own.
//!
//! A release build of facet.exe ignores `SNIP_TEST_REGISTRY`: these tests then fail before
//! they start it ([`test_command`]), and say so.

// A test program: unwrapping is how it reports failure.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use snip_win::test_copy::{KeptApartBy, refusal, test_command};
use snip_win::{Journal, Store, TestRegistryStore};
use snip_win::{notification, screenclip};
use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, RegCloseKey, RegDeleteKeyW, RegDeleteTreeW, RegOpenKeyExW,
};
use windows::core::PCWSTR;

const EXE: &str = env!("CARGO_BIN_EXE_facet");
const PRINT_SCREEN: (&str, &str) = (
    r"HKCU\Control Panel\Keyboard",
    "PrintScreenKeyForSnippingEnabled",
);
const RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
const REGISTERED_APPS: &str = r"HKCU\Software\RegisteredApplications";
/// The values Facet changes, the ones the copy named snip changed, and other programs'
/// values beside them, which must stay.
const WATCHED: [(&str, &str); 7] = [
    PRINT_SCREEN,
    (RUN_KEY, "Facet"),
    (RUN_KEY, "snip"),
    (RUN_KEY, "Other"),
    (REGISTERED_APPS, "Facet"),
    (REGISTERED_APPS, "snip"),
    (REGISTERED_APPS, "Other"),
];
/// The topmost keys `screenclip` creates, relative to the hive, and the ones the copy named
/// snip created.
const SCREENCLIP_KEYS: [&str; 4] = [
    r"Software\Classes\Facet.screenclip",
    r"Software\Facet",
    r"Software\Classes\snip.screenclip",
    r"Software\snip",
];
const SNIP_CLASS: &str = r"HKCU\Software\Classes\snip.screenclip";
const SNIP_COMMAND: &str = r"HKCU\Software\Classes\snip.screenclip\shell\open\command";
const SNIP_CAPABILITIES: &str = r"HKCU\Software\snip\Capabilities";
const SNIP_URLS: &str = r"HKCU\Software\snip\Capabilities\URLAssociations";
const ACTIVATOR_SERVER: &str =
    r"HKCU\Software\Classes\CLSID\{03240D39-C68C-440E-973A-E2E941704E6B}\LocalServer32";
/// What the copy named snip wrote and recorded (its journal ids, keys and values), with the
/// data it wrote. PrtScn and the activator keep their names under Facet.
const SNIP_WROTE: [(&str, &str, &str, &str); 10] = [
    ("startup", RUN_KEY, "snip", r#""D:\Programs\snip\snip.exe""#),
    ("print-screen", PRINT_SCREEN.0, PRINT_SCREEN.1, "0"),
    (
        "notification-activator",
        ACTIVATOR_SERVER,
        "",
        r#""D:\Programs\snip\snip.exe" -ToastActivated"#,
    ),
    ("screenclip-class", SNIP_CLASS, "", "URL:snip screen clip"),
    ("screenclip-url-protocol", SNIP_CLASS, "URL Protocol", ""),
    (
        "screenclip-command",
        SNIP_COMMAND,
        "",
        r#""D:\Programs\snip\snip.exe" --uri "%1""#,
    ),
    (
        "screenclip-app-name",
        SNIP_CAPABILITIES,
        "ApplicationName",
        "snip",
    ),
    (
        "screenclip-app-description",
        SNIP_CAPABILITIES,
        "ApplicationDescription",
        "Screenshots and screen recordings",
    ),
    (
        "screenclip-url-association",
        SNIP_URLS,
        "ms-screenclip",
        "snip.screenclip",
    ),
    (
        "screenclip-registered-app",
        REGISTERED_APPS,
        "snip",
        r"Software\snip\Capabilities",
    ),
];
/// PrtScn takeover, start at sign-in, the "always" switch and the Windows notification on; no key the hook would take
/// (the copy takes none anyway: it is headless).
const SETTINGS: &str = "[general]\nfirst_run_done = true\nstart_at_sign_in = true\n\
                        tray_icon = false\n[shortcuts]\ntake_screenshot_key = false\n\
                        take_record_key = false\ntake_text_key = false\n\
                        take_picker_key = false\n\
                        take_window_key = false\n\
                        take_print_screen = true\nalways_win_shift_s = true\n\
                        [screenshots]\nnotification = \"windows\"\n";
const POLL: Duration = Duration::from_millis(50);
/// Set to 1, a test copy's `uninstall-cleanup` ends the helpers beside it as the installed
/// program's does (a test copy otherwise leaves them: other tests run them from the same
/// folder).
const END_HELPERS_VAR: &str = "SNIP_TEST_END_HELPERS";
/// What Windows keeps about a program by itself: the per-app
/// notification settings, Task Manager's startup on/off, the tray icon settings.
const NOTIFICATION_SETTINGS: &str =
    r"HKCU\Software\Microsoft\Windows\CurrentVersion\Notifications\Settings";
const STARTUP_APPROVED: &str =
    r"HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";
const NOTIFY_ICONS: &str = r"HKCU\Control Panel\NotifyIconSettings";

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Whether `subkey` exists under HKEY_CURRENT_USER.
fn key_exists(subkey: &str) -> bool {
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

/// `HKCU\X` -> `X`.
fn subkey(key: &str) -> &str {
    key.strip_prefix(r"HKCU\").unwrap_or(key)
}

/// The facet.exe these tests start says what it was built with, whatever this test program
/// was: a release one is refused before it starts. Reads the program, never runs it.
#[test]
fn only_a_debug_facet_exe_is_started_on_the_test_registry() {
    let facet = std::fs::read(EXE).unwrap();
    assert_eq!(refusal(&facet, KeptApartBy::DataFolder), None);
    let refused = refusal(&facet, KeptApartBy::TestRegistry);
    assert_eq!(refused.is_none(), cfg!(debug_assertions), "{refused:?}");
}

/// A data folder and a test registry key of their own; both go when dropped, with any copy
/// still running.
struct Sandbox {
    dir: PathBuf,
    tag: String,
    store: TestRegistryStore,
    parent_existed: bool,
    core: Option<Child>,
}

impl Sandbox {
    fn new(test: &str) -> Sandbox {
        let tag = format!("core-cleanup-{}-{test}", std::process::id());
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("snip-{tag}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Sandbox {
            dir,
            store: TestRegistryStore::new(&tag),
            tag,
            parent_existed: key_exists(subkey(TestRegistryStore::PARENT)),
            core: None,
        }
    }

    fn command(&self, args: &[&str]) -> Command {
        self.command_at(Path::new(EXE), args)
    }

    /// [`Sandbox::command`], for the program at `exe`.
    fn command_at(&self, exe: &Path, args: &[&str]) -> Command {
        let mut c =
            test_command(exe, KeptApartBy::TestRegistry).unwrap_or_else(|why| panic!("{why}"));
        c.args(args)
            .env("SNIP_DATA_DIR", &self.dir)
            .env("SNIP_TEST_REGISTRY", &self.tag)
            .env_remove("SNIP_NO_SYSTEM_CHANGES")
            .env_remove("SNIP_CRASH_TEST")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        c
    }

    /// Runs `uninstall-cleanup`; its exit status, and what it printed (its reason on a failure).
    fn cleanup(&self) -> (ExitStatus, String) {
        let out = self
            .command(&["uninstall-cleanup"])
            .stdout(Stdio::piped())
            .output()
            .unwrap();
        (
            out.status,
            String::from_utf8_lossy(&out.stdout).into_owned(),
        )
    }

    /// What Core and the cleanup logged, each line with its time.
    fn log(&self) -> String {
        let files = std::fs::read_dir(self.dir.join("logs"))
            .into_iter()
            .flatten();
        files
            .filter_map(|f| std::fs::read_to_string(f.ok()?.path()).ok())
            .collect()
    }

    fn watched(&self) -> Vec<Option<String>> {
        WATCHED
            .iter()
            .map(|(key, value)| self.store.read(key, value))
            .collect()
    }

    fn pending(&self) -> Vec<String> {
        Journal::open(&self.dir.join("journal.toml"))
            .unwrap()
            .pending()
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        if let Some(core) = self.core.as_mut()
            && core.try_wait().ok().flatten().is_none()
        {
            let _ = core.kill();
            let _ = core.wait();
        }
        let _ = std::fs::remove_dir_all(&self.dir);
        let root = wide(subkey(self.store.root()));
        let parent = wide(subkey(TestRegistryStore::PARENT));
        // SAFETY: the names are NUL-terminated. Only keys under snip-test are deleted, and
        // the parent only if this test created it.
        unsafe {
            let _ = RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(root.as_ptr()));
            if !self.parent_existed {
                let _ = RegDeleteKeyW(HKEY_CURRENT_USER, PCWSTR(parent.as_ptr()));
            }
        }
    }
}

/// Polls `done` until it holds or `limit` has passed; true if it held.
fn wait_until(limit: Duration, mut done: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + limit;
    loop {
        if done() {
            return true;
        }
        if Instant::now() >= end {
            return false;
        }
        std::thread::sleep(POLL);
    }
}

/// Uninstall while Core runs with every system change on puts
/// each value back, removes the keys snip created and ends Core; a second run changes
/// nothing and still succeeds.
#[test]
fn uninstall_cleanup_ends_core_and_puts_every_value_back() {
    let mut sb = Sandbox::new("all");
    let mut store = sb.store.clone();
    // What was there before snip: Windows' PrtScn setting on, other programs' entries.
    store.write(PRINT_SCREEN.0, PRINT_SCREEN.1, Some("1"));
    store.write(RUN_KEY, "Other", Some(r#""D:\Other\other.exe""#));
    store.write(
        REGISTERED_APPS,
        "Other",
        Some(r"Software\Other\Capabilities"),
    );
    let start = sb.watched();
    // What Windows keeps about Facet and the copy named snip by itself, beside another
    // program's tray icon and startup records, which stay.
    for app_id in [notification::APP_ID, notification::LEGACY_APP_ID] {
        let key = format!(r"{NOTIFICATION_SETTINGS}\{app_id}");
        store.write(&key, "AllowUrgentNotifications", Some("1"));
        store.write(&format!(r"{key}\sub"), "Enabled", Some("0"));
    }
    for name in ["Facet", "snip", "Other"] {
        store.write(STARTUP_APPROVED, name, Some("enabled"));
    }
    let snip_exe = Path::new(EXE)
        .parent()
        .and_then(Path::parent)
        .unwrap()
        .join(r"snip\snip.exe");
    let other_exe = Path::new(EXE).with_file_name("other.exe");
    let tray = [
        ("101", EXE.to_uppercase()),
        ("102", snip_exe.display().to_string()),
        ("103", other_exe.display().to_string()),
    ];
    for (id, path) in &tray {
        store.write(
            &format!(r"{NOTIFY_ICONS}\{id}"),
            "ExecutablePath",
            Some(path),
        );
    }
    std::fs::write(sb.dir.join("settings.toml"), SETTINGS).unwrap();

    sb.core = Some(sb.command(&[]).spawn().unwrap());
    let applied = wait_until(Duration::from_secs(20), || {
        screenclip::is_registered(&store)
            && store.read(PRINT_SCREEN.0, PRINT_SCREEN.1).as_deref() == Some("0")
            && store.read(RUN_KEY, "Facet").is_some()
            && notification::is_registered(&store)
    });
    assert!(applied, "Core did not make its changes: {:?}", sb.watched());
    // The clock below is for Core's closing: on a busy PC its start can take seconds more.
    let listens = wait_until(Duration::from_secs(20), || {
        sb.log().contains("pipe: listening")
    });
    assert!(listens, "Core did not start:\n{}", sb.log());
    let pending = sb.pending();
    for id in [
        "print-screen",
        "startup",
        "screenclip-command",
        "notification-activator",
    ] {
        assert!(pending.iter().any(|p| p == id), "{id} in {pending:?}");
    }

    let asked = Instant::now();
    let (status, said) = sb.cleanup();
    let took = asked.elapsed();
    assert!(status.success(), "first run: {status}: {said}");
    let core = sb.core.as_mut().unwrap();
    let mut ended = None;
    wait_until(Duration::from_secs(3), || {
        ended = core.try_wait().unwrap();
        ended.is_some()
    });
    // Ended by its own quit, not by force: it answered the request.
    assert!(
        ended.is_some_and(|s| s.success()),
        "Core: {ended:?}, the cleanup took {took:?}\n{}",
        sb.log()
    );
    assert_eq!(sb.pending(), Vec::<String>::new());
    assert_eq!(sb.watched(), start);
    for key in SCREENCLIP_KEYS {
        let key = format!(r"{}\{key}", subkey(sb.store.root()));
        assert!(!key_exists(&key), "{key} is still there");
    }
    assert!(!notification::is_registered(&store));
    let activator = format!(
        r"{}\Software\Classes\CLSID\{}",
        subkey(sb.store.root()),
        notification::ACTIVATOR_CLSID_TEXT
    );
    assert!(!key_exists(&activator), "{activator} is still there");
    let root = subkey(sb.store.root());
    for app_id in [notification::APP_ID, notification::LEGACY_APP_ID] {
        let key = format!(r"{root}\{}\{app_id}", subkey(NOTIFICATION_SETTINGS));
        assert!(!key_exists(&key), "{key} is still there");
    }
    assert_eq!(store.read(STARTUP_APPROVED, "Facet"), None);
    assert_eq!(store.read(STARTUP_APPROVED, "snip"), None);
    assert_eq!(
        store.read(STARTUP_APPROVED, "Other").as_deref(),
        Some("enabled")
    );
    for (id, path) in &tray {
        let key = format!(r"{root}\{}\{id}", subkey(NOTIFY_ICONS));
        assert_eq!(key_exists(&key), *id == "103", "{key} ({path})");
    }

    let (status, said) = sb.cleanup();
    assert!(status.success(), "second run: {status}: {said}");
    assert_eq!(sb.pending(), Vec::<String>::new());
    assert_eq!(sb.watched(), start);
}

/// The copy named snip left its values and its journal
/// (each value absent before it, PrtScn on). Facet takes the journal over at its first start
/// (snip's names gone, Facet's written) and its uninstall still puts Windows back as it was
/// before snip, with no key of either name left.
#[test]
fn a_journal_snip_left_is_taken_over_and_uninstall_restores_windows_before_snip() {
    let mut sb = Sandbox::new("legacy");
    let mut store = sb.store.clone();
    store.write(PRINT_SCREEN.0, PRINT_SCREEN.1, Some("1"));
    store.write(RUN_KEY, "Other", Some(r#""D:\Other\other.exe""#));
    store.write(
        REGISTERED_APPS,
        "Other",
        Some(r"Software\Other\Capabilities"),
    );
    let start = sb.watched();
    let mut journal = String::from("# Windows settings snip has changed.\n\n");
    for (id, key, value, data) in SNIP_WROTE {
        store.write(key, value, Some(data));
        journal.push_str(&format!(
            "[[change]]\nid = \"{id}\"\nkey = '{key}'\nvalue = '{value}'\n"
        ));
        if id == "print-screen" {
            journal.push_str("old = '1'\n");
        }
        journal.push('\n');
    }
    std::fs::write(sb.dir.join("journal.toml"), journal).unwrap();
    // snip had run here: its logs are there.
    std::fs::create_dir_all(sb.dir.join("logs")).unwrap();
    std::fs::write(sb.dir.join("settings.toml"), SETTINGS).unwrap();

    sb.core = Some(sb.command(&[]).spawn().unwrap());
    let taken_over = wait_until(Duration::from_secs(20), || {
        store.read(RUN_KEY, "Facet").is_some()
            && store.read(RUN_KEY, "snip").is_none()
            && store.read(REGISTERED_APPS, "snip").is_none()
            && screenclip::is_registered(&store)
            && notification::is_registered(&store)
    });
    assert!(taken_over, "Core did not take over: {:?}", sb.watched());
    for key in [r"Software\Classes\snip.screenclip", r"Software\snip"] {
        let key = format!(r"{}\{key}", subkey(sb.store.root()));
        assert!(!key_exists(&key), "{key} is still there");
    }
    assert_eq!(
        store.read(PRINT_SCREEN.0, PRINT_SCREEN.1).as_deref(),
        Some("0")
    );

    let (status, said) = sb.cleanup();
    assert!(status.success(), "cleanup: {status}: {said}");
    assert_eq!(sb.pending(), Vec::<String>::new());
    assert_eq!(sb.watched(), start);
    for key in SCREENCLIP_KEYS {
        let key = format!(r"{}\{key}", subkey(sb.store.root()));
        assert!(!key_exists(&key), "{key} is still there");
    }
    assert!(!notification::is_registered(&store));
}

/// `uninstall-cleanup` also ends the recording helper, `facet-video.exe`,
/// that runs from its own folder: a recording or a clip window holds a file, and the helper
/// can outlive Core while a clip window is open. Facet is copied into a folder of the
/// test's own, with a stand-in helper beside it (facet.exe again, under the helper's name,
/// running as a headless Core of another data folder that changes nothing), so no other
/// test's helper is touched.
#[test]
fn uninstall_cleanup_ends_the_recording_helper_beside_it() {
    let sb = Sandbox::new("video-helper");
    let bin = sb.dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let facet = bin.join("facet.exe");
    let helper = bin.join("facet-video.exe");
    std::fs::copy(EXE, &facet).unwrap();
    std::fs::copy(EXE, &helper).unwrap();
    let helper_data = sb.dir.join("helper-data");
    let mut stand_in = sb
        .command_at(&helper, &[])
        .env("SNIP_DATA_DIR", &helper_data)
        .env("SNIP_NO_SYSTEM_CHANGES", "1")
        .spawn()
        .unwrap();
    // Running, not refused: it answers on its own data folder's pipe as a Core would.
    let pipe = snip_ipc::session_pipe_name(Some(&helper_data)).unwrap();
    let up = wait_until(Duration::from_secs(10), || {
        snip_ipc::send(&pipe, &snip_ipc::Request::Status, 200).is_ok()
    });
    let running = stand_in.try_wait().unwrap().is_none();
    if !(up && running) {
        let _ = stand_in.kill();
        let _ = stand_in.wait();
    }
    assert!(up, "the stand-in never answered as a Core");
    assert!(running, "the stand-in ended at once");

    let out = sb
        .command_at(&facet, &["uninstall-cleanup"])
        .env(END_HELPERS_VAR, "1")
        .stdout(Stdio::piped())
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stdout).into_owned();
    let ended = wait_until(Duration::from_secs(3), || {
        stand_in.try_wait().unwrap().is_some()
    });
    if !ended {
        let _ = stand_in.kill();
    }
    let _ = stand_in.wait();
    assert!(out.status.success(), "{}: {said}", out.status);
    assert!(ended, "facet-video.exe still runs after uninstall-cleanup");
}
