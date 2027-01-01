//! facet-ui.exe as a program: the main window opens on Settings, a second
//! launch brings it forward instead of opening another, and closing it ends the program.
//!
//! The copies get a data folder of their own under cargo's target folder (`SNIP_DATA_DIR`):
//! their settings file, pipe and single instance are the test's, never the user's. Only the
//! windows of the processes the test started are looked at.

// A test program: unwrapping is how it reports failure.

use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::time::{Duration, Instant};

use snip_win::test_copy::{KeptApartBy, test_command, test_command_with_others};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindowTextW, GetWindowThreadProcessId, IsWindowVisible, PostMessageW, WM_CLOSE,
};
use windows::core::BOOL;

const EXE: &str = env!("CARGO_BIN_EXE_facet-ui");
const TITLE: &str = "Facet Settings";
const POLL: Duration = Duration::from_millis(50);
const WAIT: Duration = Duration::from_secs(2);

/// A data folder of the test's own, with a settings file in it.
fn data_dir(test: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("snip-ui-start-{}-{test}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("settings.toml"),
        "# test settings\n[general]\nonline = \"off\"\n",
    )
    .unwrap();
    dir
}

fn start(dir: &Path, args: &[&str]) -> Child {
    // With the facet.exe beside it, which the settings window may start.
    test_command_with_others(Path::new(EXE), KeptApartBy::DataFolder)
        .unwrap_or_else(|why| panic!("{why}"))
        .args(args)
        .env("SNIP_DATA_DIR", dir)
        // The settings window starts a Core when none answers; it inherits these, so it
        // never changes a Windows setting.
        .env("SNIP_NO_SYSTEM_CHANGES", "1")
        .env_remove("SNIP_UI_MEASURE")
        // These tests check that the program ends with its windows: no idle stay after.
        .env("SNIP_UI_LINGER_MS", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap()
}

/// The visible top-level windows titled `title` of the processes `pids`.
fn windows_of(pids: &[u32], title: &str) -> Vec<isize> {
    struct Search<'a> {
        pids: &'a [u32],
        title: &'a str,
        found: Vec<isize>,
    }
    unsafe extern "system" fn each(hwnd: HWND, lparam: LPARAM) -> BOOL {
        // SAFETY: `lparam` is the `Search` passed to EnumWindows below, alive for the call.
        let search = unsafe { &mut *(lparam.0 as *mut Search) };
        let mut pid = 0u32;
        let mut text = [0u16; 128];
        // SAFETY: `hwnd` comes from EnumWindows; `pid` and `text` are live locals.
        let (visible, len) = unsafe {
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if !search.pids.contains(&pid) {
                return BOOL::from(true);
            }
            (
                IsWindowVisible(hwnd).as_bool(),
                GetWindowTextW(hwnd, &mut text),
            )
        };
        let len = usize::try_from(len).unwrap_or(0);
        if visible && String::from_utf16_lossy(&text[..len]) == search.title {
            search.found.push(hwnd.0 as isize);
        }
        BOOL::from(true)
    }
    let mut search = Search {
        pids,
        title,
        found: Vec::new(),
    };
    // SAFETY: `search` outlives the call, and `each` only uses it during the call.
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM((&raw mut search) as isize));
    }
    search.found
}

/// Waits up to [`WAIT`] for `done`.
fn within_wait(mut done: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + WAIT;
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

fn ended(child: &mut Child) -> bool {
    matches!(child.try_wait(), Ok(Some(_)))
}

/// Quits the Core the settings window may have started for `dir` and deletes the folder when
/// dropped, so a failed test leaves no program running either. Made before the copies'
/// [`KillOnDrop`], so they end first and start no other Core.
struct TestFolder(PathBuf);

impl Drop for TestFolder {
    fn drop(&mut self) {
        quit_core(&self.0);
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn quit_core(dir: &Path) {
    let core = Path::new(EXE).with_file_name("facet.exe");
    // Missing, or one that would ask the user's own Core to quit: left alone.
    if let Ok(mut quit) = test_command(&core, KeptApartBy::DataFolder) {
        let _ = quit
            .arg("quit")
            .env("SNIP_DATA_DIR", dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

/// Ends a copy still running when the test fails, so no window is left on the screen.
struct KillOnDrop(Child);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        if !ended(&mut self.0) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

/// Time the native window as well as the view. A warm open starts with the helper
/// already running, as when the tray menu has taken the GPU ahead of the click.
/// SNIP_UI_WARM_HEADLESS=1 also times a request that must take the GPU
/// back and prints the recorded phases for all three routes.
#[test]
#[ignore = "desktop: times opening Home and Settings. When the user is away, run `cargo test -p snip-ui --release --test all start::measure_main_open_on_screen -- --ignored --exact --nocapture`"]
fn measure_main_open_on_screen() {
    measure_main(false);
}

/// Memory in the same process, after GPUI has let go of the window and GPU.
/// Set SNIP_UI_LINGER_MS to the usual 180000 to sample again after
/// 15 seconds and wait for the real idle deadline on the last close.
#[test]
#[ignore = "desktop: measures memory after closing Home and Settings. When the user is away, run `cargo test -p snip-ui --release --test all start::measure_main_memory_on_screen -- --ignored --exact --nocapture`"]
fn measure_main_memory_on_screen() {
    measure_main(true);
}

fn private_mib(child: &Child) -> f64 {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::ProcessStatus::{
        GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
    };
    let mut counters = PROCESS_MEMORY_COUNTERS_EX {
        cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        ..Default::default()
    };
    // SAFETY: this test owns the child. Its process handle remains open
    // and the extended counter buffer has the advertised size.
    unsafe {
        GetProcessMemoryInfo(
            HANDLE(child.as_raw_handle()),
            (&raw mut counters).cast::<PROCESS_MEMORY_COUNTERS>(),
            counters.cb,
        )
    }
    .unwrap();
    counters.PrivateUsage as f64 / 1_048_576.0
}

fn measure_main(memory: bool) {
    use std::io::Read as _;

    use snip_ipc::{RecordingAudio, Reply, Request, Server};

    let (_folder, settings) = crate::common::scratch(
        if memory { "memory" } else { "open" },
        &std::process::id().to_string(),
        Some("[general]\nonline = \"off\"\n"),
    );
    let dir = settings.parent().unwrap();
    // Only the helper in this folder. Even a failed status call cannot launch a Core.
    let exe = dir.join("facet-ui.exe");
    std::fs::copy(EXE, &exe).unwrap();
    let pipe = snip_ipc::session_pipe_name(Some(dir)).unwrap();
    let _server = Server::listen(&pipe, |request| match request {
        Request::Status | Request::SettingsStatus(_) => {
            let mut reply = crate::common::status(false, true);
            if let Reply::Status { audio, .. } = &mut reply {
                *audio = Some(RecordingAudio {
                    microphone: false,
                    system_sound: true,
                });
            }
            reply
        }
        _ => Reply::Ok,
    })
    .unwrap();
    let instance = snip_ipc::ui_instance(Some(dir));
    let include_idle =
        !memory && std::env::var("SNIP_UI_WARM_HEADLESS").is_ok_and(|value| value.trim() == "1");
    let usual_linger = memory
        && std::env::var("SNIP_UI_LINGER_MS")
            .is_ok_and(|v| v.trim().parse::<u128>().ok() == Some(snip_ui::LINGER.as_millis()));
    let launch = |args: &[&str], headless: bool| {
        let mut command = test_command_with_others(&exe, KeptApartBy::DataFolder).unwrap();
        command
            .args(args)
            .env("SNIP_DATA_DIR", dir)
            .env("SNIP_NO_SYSTEM_CHANGES", "1")
            .env("SNIP_UI_MEASURE", if memory { "350" } else { "200" })
            .env("SNIP_UI_LINGER_MS", if memory { "1300" } else { "0" })
            .env_remove("SNIP_UI_WARM_HEADLESS")
            .stdin(Stdio::null())
            .stdout(if memory {
                Stdio::null()
            } else {
                Stdio::piped()
            })
            .stderr(Stdio::null());
        if usual_linger {
            command.env_remove("SNIP_UI_LINGER_MS");
        }
        if headless {
            command.env("SNIP_UI_WARM_HEADLESS", "1");
        }
        let at = std::time::UNIX_EPOCH.elapsed().unwrap().as_micros();
        (KillOnDrop(command.spawn().unwrap()), at)
    };
    let finish = |child: &mut Child| {
        assert!(within_wait(|| ended(child)), "helper did not exit");
        assert!(child.wait().unwrap().success());
    };
    if memory {
        let (mut ui, _) = launch(&["home"], false);
        let pid = ui.0.id();
        let mut closed = Instant::now();
        for round in 1..=12 {
            for (page, title) in [
                ("home", snip_ui::Open::Home.title()),
                ("screenshots", TITLE),
            ] {
                if round > 1 || page != "home" {
                    let settings = ["settings", page];
                    let args: &[&str] = if page == "home" { &["home"] } else { &settings };
                    let (mut request, _) = launch(args, false);
                    finish(&mut request.0);
                }
                let shown = || !windows_of(&[pid], title).is_empty();
                assert!(within_wait(shown), "opening {page} {round}");
                let live = private_mib(&ui.0);
                assert!(within_wait(|| !shown()), "closing {page} {round}");
                closed = Instant::now();
                // Allow the platform to detach before sampling the idle process.
                std::thread::sleep(Duration::from_millis(300));
                assert!(!ended(&mut ui.0));
                let idle = private_mib(&ui.0);
                println!("round={round} page={page} open_mib={live:.2} closed_mib={idle:.2}");
            }
        }
        if usual_linger {
            std::thread::sleep(Duration::from_secs(15).saturating_sub(closed.elapsed()));
            assert!(!ended(&mut ui.0));
            println!("idle_15s_mib={:.2}", private_mib(&ui.0));

            // Leave the idle interval quiet. Observe exit only near the
            // deadline, allowing the usual WAIT on either side of it.
            std::thread::sleep(snip_ui::LINGER.saturating_sub(closed.elapsed() + WAIT));
            assert!(!ended(&mut ui.0), "helper exited before the idle deadline");
            while closed.elapsed() < snip_ui::LINGER && !ended(&mut ui.0) {
                std::thread::sleep(POLL);
            }
        }
        finish(&mut ui.0);
        if usual_linger {
            println!("idle_exit_ms={}", closed.elapsed().as_millis());
        }
        return;
    }
    let mut pages = [
        "home",
        "general",
        "shortcuts",
        "screenshots",
        "recording",
        "text",
        "about",
    ];
    for round in 0..3 {
        for page in pages {
            let settings = ["settings", page];
            let args: &[&str] = if page == "home" { &["home"] } else { &settings };
            for (warm, headless) in [round == 1, round != 1]
                .map(|warm| (warm, false))
                .into_iter()
                .chain(include_idle.then_some((true, true)))
            {
                let (mut ui, at) = if warm {
                    let (ui, _) = launch(&["warm"], headless);
                    assert!(within_wait(|| !snip_win::wait_for_instance_free(
                        &instance,
                        Duration::ZERO
                    )));
                    // Allow startup to finish before the click on either warm path.
                    std::thread::sleep(Duration::from_millis(500));
                    let (mut request, at) = launch(args, false);
                    finish(&mut request.0);
                    (ui, at)
                } else {
                    launch(args, false)
                };
                finish(&mut ui.0);
                let mut record = String::new();
                ui.0.stdout
                    .take()
                    .unwrap()
                    .read_to_string(&mut record)
                    .unwrap();
                let kind = if warm { "open=warm" } else { "open=cold" };
                assert!(record.lines().any(|line| line == kind));
                let ms = |phase: &str| {
                    let stamp = record
                        .lines()
                        .filter_map(|line| line.split_once('='))
                        .find(|(name, _)| *name == phase)
                        .and_then(|(_, value)| value.parse::<u128>().ok())
                        .unwrap_or_else(|| panic!("missing {phase}"));
                    stamp.saturating_sub(at) as f64 / 1000.0
                };
                let ready = ms(if warm {
                    "asked_unix_us"
                } else {
                    "app_ready_unix_us"
                });
                let made = ms("window_made_unix_us");
                let first = ms("first_frame_unix_us");
                let presented = ms("presented_unix_us");
                if headless {
                    assert!(
                        record
                            .lines()
                            .any(|line| line.starts_with("gpu_attached_unix_us="))
                    );
                } else {
                    println!(
                        "round={round} page={page} {kind} ready_ms={ready:.3} made_ms={made:.3} \
                         first_ms={first:.3} presented_ms={presented:.3}"
                    );
                }
                if include_idle {
                    let route = if headless { "open=idle" } else { kind };
                    let phases = record
                        .lines()
                        .filter_map(|line| {
                            let (phase, value) = line.split_once("_unix_us=")?;
                            let elapsed = value.parse::<u128>().ok()?.saturating_sub(at);
                            Some(format!("{phase}_ms={:.3}", elapsed as f64 / 1000.0))
                        })
                        .collect::<Vec<_>>()
                        .join(" ");
                    println!("phases trial={round} page={page} {route} {phases}");
                }
            }
        }
        pages.rotate_left(2);
    }
}

#[test]
#[ignore = "desktop: shows a window. When the user is away, run `cargo test -p snip-ui --test all start::settings_window_opens_once_and_closing_it_ends_the_program -- --ignored --exact`"]
fn settings_window_opens_once_and_closing_it_ends_the_program() {
    let folder = TestFolder(data_dir("settings"));
    let dir = &folder.0;
    let mut first = KillOnDrop(start(dir, &["settings"]));
    let pid = first.0.id();

    assert!(
        within_wait(|| windows_of(&[pid], TITLE).len() == 1),
        "a window titled {TITLE:?} within 2 s"
    );
    let hwnd = windows_of(&[pid], TITLE)[0];
    assert_eq!(
        snip_win::backdrop_type(hwnd),
        Some(snip_win::MICA_ALT_BACKDROP),
        "Mica Alt behind the window"
    );

    // A second launch hands its words to the first copy and ends; no second window.
    let mut second = KillOnDrop(start(dir, &["settings"]));
    let second_pid = second.0.id();
    assert!(
        within_wait(|| ended(&mut second.0)),
        "the second launch ends"
    );
    assert!(second.0.wait().unwrap().success());
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(windows_of(&[pid, second_pid], TITLE), vec![hwnd]);
    assert!(!ended(&mut first.0), "the first copy still runs");

    // Closing the window ends the program.
    // SAFETY: posting to a window handle is safe even if the window is gone meanwhile.
    unsafe {
        PostMessageW(Some(HWND(hwnd as *mut _)), WM_CLOSE, WPARAM(0), LPARAM(0)).unwrap();
    }
    assert!(
        within_wait(|| ended(&mut first.0)),
        "the program ends within 2 s of its window closing"
    );
    assert!(first.0.wait().unwrap().success());
}

/// A second launch turns the Home window to Settings. Wait on the original
/// process itself to check that closing the window ends the program.
#[test]
#[ignore = "desktop: shows a window. When the user is away, run `cargo test -p snip-ui --test all start::closing_home_and_settings_ends_the_program -- --ignored --exact`"]
fn closing_home_and_settings_ends_the_program() {
    let folder = TestFolder(data_dir("home-settings"));
    let dir = &folder.0;
    let mut first = KillOnDrop(start(dir, &["home"]));
    let pid = first.0.id();
    assert!(
        within_wait(|| windows_of(&[pid], "Facet").len() == 1),
        "the home window within 2 s"
    );
    let home = windows_of(&[pid], "Facet")[0];
    let mut second = KillOnDrop(start(dir, &["settings"]));
    assert!(
        within_wait(|| ended(&mut second.0)),
        "the second launch ends"
    );
    assert!(
        within_wait(|| windows_of(&[pid], TITLE) == vec![home]),
        "the same window turned to Settings within 2 s"
    );
    assert!(windows_of(&[pid], "Facet").is_empty(), "no second window");
    // SAFETY: posting to a window handle is safe even if the window is gone meanwhile.
    unsafe {
        PostMessageW(Some(HWND(home as *mut _)), WM_CLOSE, WPARAM(0), LPARAM(0)).unwrap();
    }
    assert!(
        within_wait(|| ended(&mut first.0)),
        "the program ends within 2 s of its window closing"
    );
    assert!(first.0.wait().unwrap().success());
}
