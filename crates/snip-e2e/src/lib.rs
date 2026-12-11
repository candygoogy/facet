//! Test-only programs: the test pattern (`pattern.exe`) and the end-to-end harness,
//! benchmark, smoothness measurement and recording test (`harness.exe`, run by
//! `cargo xtask e2e`, `cargo xtask bench`, `cargo xtask smooth` and `cargo xtask rec-test`).
//!
//! Nothing here is shipped. The harness only ever captures while the pattern covers every
//! monitor, and deletes every capture it made.

pub mod dda;
pub mod demo;
pub mod rec_check;
pub mod rec_guard;
pub mod recorder;
pub mod smooth;
pub mod soak;
pub mod sys;
pub mod text_patch;
pub mod video_pattern;

/// The folder for measurement reports written without `--out`: `SNIP_RESULTS_DIR` when it
/// is set, otherwise the workspace's `target\results`.
pub fn results_dir() -> std::path::PathBuf {
    match std::env::var_os("SNIP_RESULTS_DIR") {
        Some(dir) if !dir.is_empty() => dir.into(),
        _ => std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(r"..\..\target\results"),
    }
}

/// The test pattern's pixel at `x`, `y` (relative to the pattern's top-left), as BGRA:
/// B = x & 255, G = y & 255, R = ((x >> 8) << 4) | (y >> 8), A = 255. Unique up to 4096 by
/// 4096.
pub fn pattern_pixel(x: u32, y: u32) -> [u8; 4] {
    [
        (x & 255) as u8,
        (y & 255) as u8,
        ((((x >> 8) & 15) << 4) | ((y >> 8) & 15)) as u8,
        255,
    ]
}

/// The position a pattern pixel encodes (the inverse of [`pattern_pixel`] below 4096).
pub fn pattern_position(bgra: [u8; 4]) -> (u32, u32) {
    let [b, g, r, _] = bgra.map(u32::from);
    (((r >> 4) << 8) | b, ((r & 15) << 8) | g)
}

/// Whether `name` is a screenshot file name as Snipping Tool gives it:
/// `Screenshot YYYY-MM-DD HHMMSS.png`, optionally with ` (n)` before the extension.
pub fn is_screenshot_name(name: &str, ext: &str) -> bool {
    is_capture_name(name, "Screenshot", ext)
}

/// Whether `name` is a recording's file name as Facet gives it (`Kind::Recording`):
/// `Screen Recording YYYY-MM-DD HHMMSS.mp4`, optionally with ` (n)` before the extension.
pub fn is_recording_name(name: &str) -> bool {
    is_capture_name(name, "Screen Recording", "mp4")
}

/// `<prefix> YYYY-MM-DD HHMMSS.<ext>`, optionally with ` (n)` before the extension.
fn is_capture_name(name: &str, prefix: &str, ext: &str) -> bool {
    let Some(stem) = name
        .strip_suffix(ext)
        .and_then(|s| s.strip_suffix('.'))
        .and_then(|s| s.strip_prefix(prefix))
        .and_then(|s| s.strip_prefix(' '))
    else {
        return false;
    };
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let (stamp, number_ok) = match stem.split_once(" (") {
        Some((stamp, rest)) => (stamp, rest.strip_suffix(')').is_some_and(digits)),
        None => (stem, true),
    };
    // `d` stands for a digit.
    const SHAPE: &[u8] = b"dddd-dd-dd dddddd";
    let shape = stamp.len() == SHAPE.len()
        && stamp.bytes().zip(SHAPE).all(|(c, &want)| match want {
            b'd' => c.is_ascii_digit(),
            other => c == other,
        });
    shape && number_ok
}

/// The header line of a benchmark result, as the feasibility probes wrote it:
/// `priority=<class> affinity=<hex> build=<n> time=<iso>`, plus ` provisional` unless the
/// process runs at Normal priority (0x20) on every core of the system.
pub fn header_from(
    priority_class: u32,
    process_mask: usize,
    system_mask: usize,
    build: &str,
    time: &str,
) -> String {
    let priority = match priority_class {
        0x20 => "Normal".to_owned(),
        0x4000 => "BelowNormal".to_owned(),
        0x40 => "Idle".to_owned(),
        0x8000 => "AboveNormal".to_owned(),
        0x80 => "High".to_owned(),
        0x100 => "Realtime".to_owned(),
        other => format!("0x{other:x}"),
    };
    let mut s =
        format!("priority={priority} affinity=0x{process_mask:x} build={build} time={time}");
    if is_provisional(priority_class, process_mask, system_mask) {
        s.push_str(" provisional");
    }
    s
}

/// True unless the priority class is Normal and the process may use every core.
pub fn is_provisional(priority_class: u32, process_mask: usize, system_mask: usize) -> bool {
    priority_class != 0x20 || process_mask != system_mask
}

/// The median and the 95th percentile (nearest rank) of `values`; `None` when empty.
pub fn median_p95(values: &[f64]) -> Option<(f64, f64)> {
    let mut v: Vec<f64> = values.iter().copied().filter(|x| x.is_finite()).collect();
    if v.is_empty() {
        return None;
    }
    v.sort_by(f64::total_cmp);
    let n = v.len();
    let median = if n % 2 == 1 {
        v[n / 2]
    } else {
        (v[n / 2 - 1] + v[n / 2]) / 2.0
    };
    let rank = (n * 95).div_ceil(100).max(1);
    Some((median, v[rank - 1]))
}

/// The title `pattern.exe` gives its main window once everything it shows is painted and
/// the compositor has put it on the screen; until then the title is its class name.
pub const PATTERN_READY_TITLE: &str = "snip-e2e-pattern ready";

/// The class of `pattern.exe`'s small window that holds the foreground, so that no
/// full-screen program is in front and snip's overlay opens focused, as in real use.
pub const PATTERN_FOCUS_CLASS: &str = "snip-e2e-pattern-focus";

/// A message to `pattern.exe`'s focus window, which holds the foreground: it calls
/// `AllowSetForegroundWindow` with the process id in `wParam` and returns 1 when that
/// worked (`bench --grant-foreground`). `WM_APP + 2`.
pub const PATTERN_GRANT_FOREGROUND: u32 = 0x8000 + 2;

/// The `pattern.exe` flag that gives the foreground to its main window, which covers every
/// monitor: snip then opens its overlay as over a full-screen program, without the focus.
pub const FULL_SCREEN_FOREGROUND: &str = "--full-screen-foreground";

/// The `pattern.exe` flag the harness always passes: Esc does not end the animated pattern
/// (a recording may still be recording it), and Ctrl+C, Ctrl+Break and a closed console do
/// not end either pattern before the harness has ended the recording. Without it, a pattern
/// run by hand closes on Esc as before.
pub const PATTERN_NO_ESC: &str = "--no-esc";

/// How the harness starts `pattern.exe`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PatternLaunch {
    /// Its arguments.
    pub args: Vec<String>,
    /// Its process creation flags: no console at all (`DETACHED_PROCESS`) and a process
    /// group of its own, so no Ctrl+C, Ctrl+Break or closed console of the harness's
    /// reaches it; the harness ends it, after the recording.
    pub creation_flags: u32,
}

/// The pattern's launch with `extra` flags, and [`FULL_SCREEN_FOREGROUND`] when `unfocused`.
pub fn pattern_launch(extra: &[&str], unfocused: bool) -> PatternLaunch {
    let mut args: Vec<String> = extra.iter().map(|a| (*a).to_owned()).collect();
    if unfocused {
        args.push(FULL_SCREEN_FOREGROUND.to_owned());
    }
    args.push(PATTERN_NO_ESC.to_owned());
    PatternLaunch {
        args,
        creation_flags: windows::Win32::System::Threading::DETACHED_PROCESS.0
            | windows::Win32::System::Threading::CREATE_NEW_PROCESS_GROUP.0,
    }
}

/// Whether a window with the bounds `window` (left, top, right, bottom) covers the whole of
/// one of `monitors`: what snip's game rule reads as a full-screen program in front, when
/// that window has the foreground.
pub fn covers_a_monitor(window: [i32; 4], monitors: &[snip_geometry::Rect]) -> bool {
    let [left, top, right, bottom] = window;
    monitors
        .iter()
        .any(|m| left <= m.left && top <= m.top && right >= m.right && bottom >= m.bottom)
}

/// How many lines of `log` hold every one of `parts`: how the harness counts snip's log
/// lines (`overlay: scan done`, `settings: changes applied`, ...) to wait for one more.
pub fn count_lines(log: &str, parts: &[&str]) -> usize {
    log.lines()
        .filter(|l| parts.iter().all(|p| l.contains(p)))
        .count()
}

/// The last line of `log` that holds every one of `parts`.
pub fn last_line<'a>(log: &'a str, parts: &[&str]) -> Option<&'a str> {
    log.lines()
        .rev()
        .find(|l| parts.iter().all(|p| l.contains(p)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pattern_pixel_is_unique_at_the_edges() {
        let points = [(0, 0), (255, 0), (256, 0), (0, 256), (4095, 4095)];
        for (i, a) in points.iter().enumerate() {
            for b in &points[i + 1..] {
                assert_ne!(
                    pattern_pixel(a.0, a.1),
                    pattern_pixel(b.0, b.1),
                    "{a:?} {b:?}"
                );
            }
        }
        for &(x, y) in &points {
            assert_eq!(pattern_position(pattern_pixel(x, y)), (x, y));
        }
    }

    #[test]
    fn capture_names() {
        assert!(is_screenshot_name(
            "Screenshot 2026-11-18 214500.png",
            "png"
        ));
        assert!(!is_screenshot_name("Screenshot 2026-11-18 2145.png", "png"));
        assert!(is_recording_name("Screen Recording 2026-12-03 101500.mp4"));
        assert!(is_recording_name(
            "Screen Recording 2026-12-03 101500 (2).mp4"
        ));
        assert!(!is_recording_name("Screenshot 2026-12-03 101500.mp4"));
        assert!(!is_recording_name("Screen Recording 2026-12-03 101500.png"));
        assert!(!is_recording_name(
            "~Screen Recording 2026-12-03 101500.mp4.1-0.facet-tmp"
        ));
    }

    #[test]
    fn the_pattern_starts_out_of_reach_of_esc_and_ctrl_c() {
        let l = pattern_launch(&["--video", "--size", "1920x1080"], true);
        assert_eq!(
            l.args,
            [
                "--video",
                "--size",
                "1920x1080",
                FULL_SCREEN_FOREGROUND,
                PATTERN_NO_ESC
            ]
        );
        // DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP.
        assert_eq!(l.creation_flags, 0x8 | 0x200);
        assert!(pattern_launch(&[], false).args == [PATTERN_NO_ESC]);
    }

    #[test]
    fn header_marks_anything_but_normal_on_all_cores() {
        assert!(!header_from(0x20, 0xff, 0xff, "1", "t").ends_with("provisional"));
        assert!(header_from(0x4000, 0xff, 0xff, "1", "t").ends_with(" provisional"));
        assert!(header_from(0x20, 0x0f, 0xff, "1", "t").ends_with(" provisional"));
    }

    #[test]
    fn log_lines_count_only_when_every_part_is_there() {
        let log = "t INFO transient animation what=\"toast\" frames=20\n\
                   t INFO transient animation what=\"card\" frames=21\n\
                   t INFO overlay: scan done qr_chips=1\n\
                   t INFO transient animation what=\"card\" frames=22";
        let card = ["transient animation", "what=\"card\""];
        assert_eq!(count_lines(log, &card), 2);
        assert_eq!(
            last_line(log, &card),
            Some("t INFO transient animation what=\"card\" frames=22")
        );
        assert_eq!(count_lines(log, &["overlay: scan done"]), 1);
        assert_eq!(count_lines(log, &["settings: changes applied"]), 0);
        assert_eq!(last_line("", &card), None);
    }

    #[test]
    fn only_a_window_over_a_whole_monitor_counts_as_full_screen() {
        let r = |left, top, right, bottom| snip_geometry::Rect {
            left,
            top,
            right,
            bottom,
        };
        let monitors = [r(0, 0, 3840, 2160), r(-1920, 0, 0, 1080)];
        // The pattern's main window over the virtual desktop; a maximised window reaches
        // past its monitor.
        assert!(covers_a_monitor([-1920, 0, 3840, 2160], &monitors));
        assert!(covers_a_monitor([-8, -8, 3848, 2168], &monitors[..1]));
        // The pattern's focus window, an extra window, one a pixel short.
        assert!(!covers_a_monitor([0, 0, 8, 8], &monitors));
        assert!(!covers_a_monitor([384, 907, 998, 1339], &monitors));
        assert!(!covers_a_monitor([0, 0, 3840, 2159], &monitors));
        assert!(!covers_a_monitor([-1920, 0, 0, 1080], &[]));
    }

    #[test]
    fn percentiles() {
        let v: Vec<f64> = (1..=100).map(f64::from).collect();
        assert_eq!(median_p95(&v), Some((50.5, 95.0)));
        assert_eq!(median_p95(&[]), None);
    }
}
