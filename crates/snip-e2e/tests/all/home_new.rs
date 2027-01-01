//! Home's New sends its request with no 200 ms wait (cloak +
//! DwmFlush), and Home is still not in the picture it starts. A test copy of Core (its own
//! data folder, `full-screen` mode, auto-save on) over the full-screen pattern; `facet.exe
//! home`; a real click on New; the saved file's pixels where Home was compared with the
//! pattern. Desktop only. Home is raised above the (topmost) pattern first, so it is both
//! clickable and in the picture unless New takes it out.
//!
//! `FACET_EXE`: the `facet.exe` to run (`facet-ui.exe` beside it). New is found by its name
//! through UI Automation, as Narrator finds it, so the click follows Home's layout.
//! The test runs per-monitor DPI aware, as Facet does, so rectangles, the click and the
//! picture are all in physical pixels.

use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use snip_e2e::{PATTERN_READY_TITLE, pattern_launch, pattern_pixel, sys};
use snip_win::test_copy::{KeptApartBy, test_command, test_command_with_others};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
};
use windows::Win32::UI::Accessibility::{
    CUIAutomation8, IUIAutomation, IUIAutomationElement, TreeScope_Descendants,
    UIA_ButtonControlTypeId, UIA_ControlTypePropertyId, UIA_NamePropertyId,
};

const UI_CLASS: &str = "Zed::Window";
/// New's name for Narrator (`home.rs`, `NEW_NAME`).
const NEW_NAME: &str = "New screenshot";

struct Ended(Child);
impl Drop for Ended {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Ends what a run leaves behind, even when it fails: the windows helper (its Home would
/// stay open and later start a Core of the test's folder, which then holds that folder's
/// single instance against the next run's Core) and the folder's Core.
struct Leftovers<'a> {
    facet: &'a Path,
    data: &'a Path,
    ui: u32,
}
impl Drop for Leftovers<'_> {
    fn drop(&mut self) {
        if self.ui != 0 && sys::process_running(self.ui) {
            sys::end_process_and_wait(self.ui, 1, Duration::from_secs(3));
        }
        // Never a panic here, and nothing to quit when the program was refused.
        let Ok(mut quit) = test_command(self.facet, KeptApartBy::DataFolder) else {
            return;
        };
        let _ = quit
            .env("SNIP_DATA_DIR", self.data)
            .env("SNIP_NO_SYSTEM_CHANGES", "1")
            .arg("quit")
            .status();
    }
}

/// Puts the user's clipboard back at the end, even when the test fails.
struct Clipboard(Option<sys::ClipboardBackup>);
impl Drop for Clipboard {
    fn drop(&mut self) {
        if let Some(kept) = &self.0
            && !sys::restore_clipboard(kept)
        {
            eprintln!("the clipboard could not be put back");
        }
    }
}

/// The middle of the button named `name` in the window `hwnd`, on the screen, once UI
/// Automation has it (Home makes its tree when the first client asks).
fn button_centre(hwnd: isize, name: &str) -> Option<(i32, i32)> {
    let find = || -> windows::core::Result<IUIAutomationElement> {
        // SAFETY: plain COM calls with live arguments, on a thread inside COM (below).
        unsafe {
            let uia: IUIAutomation = CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)?;
            let window = uia.ElementFromHandle(HWND(hwnd as *mut _))?;
            let named = uia.CreatePropertyCondition(UIA_NamePropertyId, &name.into())?;
            let button = uia.CreatePropertyCondition(
                UIA_ControlTypePropertyId,
                &UIA_ButtonControlTypeId.0.into(),
            )?;
            window.FindFirst(
                TreeScope_Descendants,
                &uia.CreateAndCondition(&named, &button)?,
            )
        }
    };
    // SAFETY: plain call; the test's thread stays in COM until it ends.
    let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    let mut at = None;
    sys::wait_for(Duration::from_secs(5), || {
        at = find()
            // SAFETY: a plain getter on a live element.
            .and_then(|e| unsafe { e.CurrentBoundingRectangle() })
            .ok()
            .filter(|r| r.right > r.left && r.bottom > r.top)
            .map(|r| {
                (
                    i32::midpoint(r.left, r.right),
                    i32::midpoint(r.top, r.bottom),
                )
            });
        at.is_some()
    });
    at
}

#[allow(
    clippy::unwrap_used,
    reason = "a desktop test's helper: a bad file fails the test"
)]
fn decode(path: &Path) -> (u32, u32, Vec<u8>) {
    let file = std::fs::File::open(path).unwrap();
    let mut decoder =
        png::Decoder::new_with_limits(BufReader::new(file), png::Limits { bytes: 1 << 30 });
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().unwrap();
    let mut buf = vec![0; reader.output_buffer_size().unwrap()];
    let info = reader.next_frame(&mut buf).unwrap();
    let samples = info.color_type.samples();
    let mut rgb = Vec::with_capacity(info.width as usize * info.height as usize * 3);
    for px in buf[..info.buffer_size()].chunks(samples) {
        rgb.extend_from_slice(&px[..3]);
    }
    (info.width, info.height, rgb)
}

#[test]
#[ignore = "desktop: Home's New over the pattern; run with --ignored when the user is away"]
fn homes_new_leaves_home_out_of_the_picture() {
    // Physical pixels everywhere, as Facet's windows and its picture use them.
    snip_win::set_dpi_awareness().unwrap();
    let facet = PathBuf::from(std::env::var("FACET_EXE").expect("FACET_EXE"));
    let root = PathBuf::from(concat!(env!("CARGO_TARGET_TMPDIR"), "/home-new"));
    let _ = std::fs::remove_dir_all(&root);
    let (data, shots) = (root.join("data"), root.join("shots"));
    std::fs::create_dir_all(&data).unwrap();
    std::fs::create_dir_all(&shots).unwrap();
    std::fs::write(
        data.join("settings.toml"),
        format!(
            "{}first_run_done = true\n\
             [shortcuts]\ntake_print_screen = false\nprint_screen_full_screen = false\n\
             take_record_key = false\n\
             [screenshots]\nmode = \"full-screen\"\nquick_markup = false\nauto_save = true\n\
             folder = '{}'\npreview_seconds = 1\nsound = false\n",
            snip_e2e::TEST_GENERAL_SETTINGS,
            shots.display()
        ),
    )
    .unwrap();
    // Before the programs it starts, so it is put back once they have ended.
    let _clipboard = Clipboard(sys::backup_clipboard());
    let command = || {
        let mut c = test_command_with_others(&facet, KeptApartBy::DataFolder)
            .unwrap_or_else(|why| panic!("{why}"));
        c.env("SNIP_DATA_DIR", &data)
            .env("SNIP_NO_SYSTEM_CHANGES", "1");
        c
    };

    // Made before the pattern shows: a refused program ends the test with nothing started.
    let mut start_core = command();
    let launch = pattern_launch(&[], false);
    let pattern = Ended({
        use std::os::windows::process::CommandExt;
        Command::new(env!("CARGO_BIN_EXE_pattern"))
            .args(&launch.args)
            .creation_flags(launch.creation_flags)
            .spawn()
            .unwrap()
    });
    assert!(sys::wait_for(Duration::from_secs(15), || {
        sys::windows_of(pattern.0.id(), "snip-e2e-pattern")
            .into_iter()
            .any(|h| sys::title(h) == PATTERN_READY_TITLE)
    }));
    let core = Ended(start_core.spawn().unwrap());
    let mut leftovers = Leftovers {
        facet: &facet,
        data: &data,
        ui: 0,
    };
    assert!(
        sys::wait_for(Duration::from_secs(15), || {
            sys::windows_of(core.0.id(), "snip-core")
                .into_iter()
                .any(|h| sys::title(h) == "snip ready")
        }),
        "Core (pid {}) did not get ready",
        core.0.id()
    );
    let mut c = command();
    let mut launcher = c.arg("home").spawn().unwrap();
    let launcher_pid = launcher.id();
    let mut ui = 0;
    sys::wait_for(Duration::from_secs(5), || {
        ui = sys::find_child_process(launcher_pid, "facet-ui.exe").unwrap_or(0);
        ui != 0
    });
    let _ = launcher.wait();
    leftovers.ui = ui;
    assert_ne!(ui, 0, "no facet-ui.exe");
    let mut home = 0;
    assert!(sys::wait_for(Duration::from_secs(10), || {
        home = sys::windows_of(ui, UI_CLASS)
            .into_iter()
            .find(|&h| sys::is_visible(h) && sys::title(h) == "Facet")
            .unwrap_or(0);
        home != 0
    }));
    std::thread::sleep(Duration::from_millis(1500));
    let [l, t, r, b] = sys::window_rect(home).unwrap();
    let (px, py) = button_centre(home, NEW_NAME).expect("no New button in Home");
    println!("Home {l},{t} to {r},{b}; New at {px},{py}");

    // The pattern is topmost over every monitor, so Home opens under it, where it is neither
    // clickable nor in any picture: raised among the topmost windows above it, without
    // activating it (the click does that, as for the user), as the harness raises the editor.
    if sys::window_at(px, py) != home {
        assert!(sys::make_topmost(home), "Home could not be raised");
        std::thread::sleep(Duration::from_millis(300));
    }
    assert_eq!(
        sys::window_at(px, py),
        home,
        "Home is not the window under New"
    );

    let layout = snip_win::monitors().unwrap();
    let vb = layout.virtual_bounds();
    sys::mouse_move_to(px, py);
    std::thread::sleep(Duration::from_millis(300));
    let clicked = Instant::now();
    sys::left_button(true);
    std::thread::sleep(Duration::from_millis(40));
    sys::left_button(false);
    let mut saved = None;
    sys::wait_for(Duration::from_secs(10), || {
        saved = std::fs::read_dir(&shots).ok().and_then(|d| {
            d.filter_map(Result::ok)
                .map(|e| e.path())
                .find(|p| p.extension().is_some_and(|x| x == "png"))
        });
        saved.is_some()
    });
    println!(
        "saved after {:.0} ms",
        clicked.elapsed().as_secs_f64() * 1000.0
    );
    // The file may still be written: give it a moment.
    std::thread::sleep(Duration::from_millis(700));
    let saved = saved.unwrap_or_else(|| {
        panic!(
            "no saved file; Home shown: {}, facet-ui running: {}",
            sys::is_visible(home),
            sys::process_running(ui)
        )
    });
    let (w, h, rgb) = decode(&saved);
    // The picture's origin: the virtual desktop when it is that big, else the monitor of
    // Home whose size it has.
    let (ox, oy) = if (w, h) == (vb.width() as u32, vb.height() as u32) {
        (vb.left, vb.top)
    } else {
        let m = layout
            .monitors()
            .iter()
            .find(|m| (m.bounds.width(), m.bounds.height()) == (w, h))
            .expect("a picture the size of a monitor");
        (m.bounds.left, m.bounds.top)
    };
    println!("picture {w}x{h} from {ox},{oy}; virtual {:?}", vb);
    let count = |x0: i32, y0: i32, x1: i32, y1: i32| {
        let (mut all, mut off) = (0u64, 0u64);
        for y in y0.max(oy)..y1.min(oy + h as i32) {
            for x in x0.max(ox)..x1.min(ox + w as i32) {
                let i = (((y - oy) as usize) * w as usize + (x - ox) as usize) * 3;
                let e = pattern_pixel((x - vb.left) as u32, (y - vb.top) as u32);
                all += 1;
                if rgb[i] != e[2] || rgb[i + 1] != e[1] || rgb[i + 2] != e[0] {
                    off += 1;
                }
            }
        }
        (all, off)
    };
    let (all, off) = count(l, t, r, b);
    let (call, coff) = count(l, b + 20, r, b + 220);
    println!(
        "where Home was: {off} of {all} pixels differ from the pattern; below it: {coff} of {call}"
    );

    let _ = sys::windows_of(ui, UI_CLASS)
        .into_iter()
        .map(sys::close_window)
        .count();
    let mut c = command();
    let _ = c.arg("quit").status();
    sys::wait_for(Duration::from_secs(5), || {
        !sys::process_running(core.0.id())
    });
    if sys::process_running(ui) {
        sys::end_process_and_wait(ui, 1, Duration::from_secs(3));
    }
    drop(leftovers);
    drop(core);
    drop(pattern);
    let _ = std::fs::remove_dir_all(&root);
    assert!(all > 0, "Home is not in the picture's bounds");
    assert_eq!(off, 0, "Home (or something) shows in the frozen picture");
}
