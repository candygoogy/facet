//! `hidden.exe`: what it starts runs on a desktop that is not the user's. Nothing here shows
//! a window, sends input or touches the clipboard, so it runs everywhere.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::process::Command;

/// `hidden.exe -- hidden.exe --report`, as `key=value` lines. Run again once when
/// `hidden` says the user's clipboard changed (exit 3): the user may have copied something.
fn report() -> Vec<(String, String)> {
    let exe = env!("CARGO_BIN_EXE_hidden");
    for _ in 0..2 {
        let out = Command::new(exe)
            .args(["--timeout-s", "60", "--", exe, "--report"])
            .output()
            .unwrap();
        if out.status.code() == Some(3) {
            continue;
        }
        assert!(
            out.status.success(),
            "hidden exited with {:?}: {}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        );
        return String::from_utf8(out.stdout)
            .unwrap()
            .lines()
            .filter_map(|l| l.split_once('='))
            .map(|(k, v)| (k.to_owned(), v.trim().to_owned()))
            .collect();
    }
    panic!("the user's clipboard changed during both runs");
}

fn value<'a>(lines: &'a [(String, String)], key: &str) -> &'a str {
    lines
        .iter()
        .find(|(k, _)| k == key)
        .map_or("", |(_, v)| v.as_str())
}

#[test]
fn a_hidden_desktop_is_never_the_input_desktop() {
    let lines = report();
    let desktop = value(&lines, "desktop");
    assert!(desktop.starts_with("WinSta0\\snip-hidden-"), "{desktop}");
    assert_eq!(value(&lines, "hidden_var"), desktop);
    // Same window station: the input desktop can be named from there, and it is another.
    assert_ne!(value(&lines, "input"), "");
    assert_ne!(format!("WinSta0\\{}", value(&lines, "input")), desktop);
    assert_eq!(
        value(&lines, "clipboard"),
        "",
        "no clipboard use in WinSta0"
    );
}

#[test]
fn window_target_pattern_runs_on_hidden_desktop() {
    let hidden = env!("CARGO_BIN_EXE_hidden");
    let current = std::env::current_exe().unwrap();
    for _ in 0..2 {
        let out = Command::new(hidden)
            .args([
                "--timeout-s",
                "60",
                "--",
                &current.to_string_lossy(),
                "hidden::window_target_probe",
                "--ignored",
                "--exact",
                "--nocapture",
            ])
            .output()
            .unwrap();
        if out.status.code() == Some(3) {
            continue;
        }
        assert!(
            out.status.success(),
            "hidden window_target_probe exited with {:?}\nstdout:\n{}\nstderr:\n{}",
            out.status,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        return;
    }
    panic!("the user's clipboard changed during both hidden runs");
}

#[test]
#[ignore = "runs inside hidden.exe via window_target_pattern_runs_on_hidden_desktop"]
fn window_target_probe() {
    use std::time::Duration;

    use snip_e2e::{
        PATTERN_COVER_CLASS, PATTERN_NO_ESC, PATTERN_READY_TITLE, PATTERN_WINDOW_CLASS,
        PATTERN_WINDOW_MENU_COUNT, PATTERN_WINDOW_RESET_MENU, PATTERN_WINDOW_SET_AFFINITY,
        PATTERN_WINDOW_SET_STATE, WINDOW_STATE_MAXIMIZED, WINDOW_STATE_NORMAL_COVER,
        WINDOW_STATE_NORMAL_PLAIN, WINDOW_STATE_OFFSCREEN, hidden::HIDDEN_DESKTOP_VAR, sys,
    };

    let desktop = std::env::var(HIDDEN_DESKTOP_VAR).unwrap_or_default();
    assert!(
        desktop.starts_with("WinSta0\\snip-hidden-"),
        "window_target_probe must only run inside hidden.exe (got {desktop:?})"
    );
    snip_win::set_dpi_awareness().unwrap();
    let monitor = snip_win::monitors()
        .unwrap()
        .nearest(snip_geometry::Point { x: 0, y: 0 })
        .bounds;

    let mut child = Command::new(env!("CARGO_BIN_EXE_pattern"))
        .args(["--window-target", PATTERN_NO_ESC])
        .spawn()
        .unwrap();
    let pid = child.id();
    let check = std::panic::catch_unwind(|| {
        assert!(
            sys::wait_for(Duration::from_secs(10), || {
                sys::windows_of(pid, "snip-e2e-pattern")
                    .into_iter()
                    .any(|h| sys::is_visible(h) && sys::title(h) == PATTERN_READY_TITLE)
            }),
            "pattern --window-target never became ready"
        );
        let target = sys::windows_of(pid, PATTERN_WINDOW_CLASS)
            .into_iter()
            .find(|&h| sys::is_visible(h))
            .expect("target window visible");
        let cover = sys::windows_of(pid, PATTERN_COVER_CLASS)
            .into_iter()
            .find(|&h| sys::is_visible(h))
            .expect("cover window visible");

        // Normal state: real invisible resize borders and cover overlapping target.
        let raw = sys::window_rect(target).unwrap();
        let vis = sys::extended_frame_bounds(target).unwrap();
        assert_ne!(
            raw, vis,
            "WS_OVERLAPPEDWINDOW should have invisible borders"
        );
        let cov = sys::window_rect(cover).unwrap();
        assert!(
            cov[0] < vis[2] && cov[2] > vis[0] && cov[1] < vis[3] && cov[3] > vis[1],
            "cover {cov:?} should overlap visible frame {vis:?}"
        );
        assert_eq!(
            sys::send_window_cmd(target, PATTERN_WINDOW_MENU_COUNT, 0, 0),
            0
        );
        assert!(!sys::in_menu_mode(target));

        // Partly off-screen: cover hidden and target extends past right/bottom edges.
        assert_eq!(
            sys::send_window_cmd(target, PATTERN_WINDOW_SET_STATE, WINDOW_STATE_OFFSCREEN, 0),
            1
        );
        assert!(!sys::is_visible(cover));
        let off_vis = sys::extended_frame_bounds(target).unwrap();
        assert!(
            off_vis[2] > monitor.right || off_vis[3] > monitor.bottom,
            "off-screen frame {off_vis:?} should extend past monitor {monitor:?}"
        );

        // Maximised: cover hidden and GetWindowRect overhangs DWMWA_EXTENDED_FRAME_BOUNDS.
        assert_eq!(
            sys::send_window_cmd(target, PATTERN_WINDOW_SET_STATE, WINDOW_STATE_MAXIMIZED, 0),
            1
        );
        assert!(!sys::is_visible(cover));
        let max_raw = sys::window_rect(target).unwrap();
        let max_vis = sys::extended_frame_bounds(target).unwrap();
        assert_ne!(
            max_raw, max_vis,
            "maximised window should overhang raw rect"
        );

        // Normal plain and back to normal with cover.
        assert_eq!(
            sys::send_window_cmd(
                target,
                PATTERN_WINDOW_SET_STATE,
                WINDOW_STATE_NORMAL_PLAIN,
                0
            ),
            1
        );
        assert!(!sys::is_visible(cover));
        assert_eq!(
            sys::send_window_cmd(
                target,
                PATTERN_WINDOW_SET_STATE,
                WINDOW_STATE_NORMAL_COVER,
                0
            ),
            1
        );
        assert!(sys::is_visible(cover));

        // Display affinity toggle: WDA_EXCLUDEFROMCAPTURE (0x11) and back to WDA_NONE (0).
        assert_eq!(
            sys::send_window_cmd(target, PATTERN_WINDOW_SET_AFFINITY, 1, 0),
            1
        );
        assert_eq!(sys::window_display_affinity(target), Some(0x11));
        assert_eq!(
            sys::send_window_cmd(target, PATTERN_WINDOW_SET_AFFINITY, 0, 0),
            1
        );
        assert_eq!(sys::window_display_affinity(target), Some(0));
        assert_eq!(
            sys::send_window_cmd(target, PATTERN_WINDOW_RESET_MENU, 0, 0),
            1
        );
    });
    let _ = child.kill();
    let _ = child.wait();
    if let Err(payload) = check {
        std::panic::resume_unwind(payload);
    }
}
