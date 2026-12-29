//! Test-only programs: the test pattern (`pattern.exe`) and the end-to-end harness,
//! benchmark, smoothness measurement and recording test (`harness.exe`, run by
//! `cargo xtask e2e`, `cargo xtask bench`, `cargo xtask smooth` and `cargo xtask rec-test`).
//!
//! Nothing here is shipped. The harness only ever captures while the pattern covers every
//! monitor, and deletes every capture it made.

pub mod dda;
pub mod demo;
pub mod hidden;
pub mod isolation;
pub mod rec_check;
pub mod rec_guard;
pub mod recorder;
pub mod smooth;
pub mod soak;
pub mod split;
pub mod sys;
pub mod text_patch;
pub mod video_pattern;

/// The `[general]` header every demo, smooth, e2e, bench and soak run starts its
/// `settings.toml` with: never added to Windows start-up, and `online = "off"` so the
/// first-open question stays out of recordings, pictures and measurements and no run can
/// start the updater.
pub const TEST_GENERAL_SETTINGS: &str = "[general]\nstart_at_sign_in = false\nonline = \"off\"\n";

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

/// The covering corner window's pixel at `x`, `y` (`pattern.exe --window-target`): the
/// bitwise inversion of [`pattern_pixel`]'s BGR channels, so every pixel differs from the
/// pattern underneath while staying unique up to 4096 by 4096.
pub fn pattern_cover_pixel(x: u32, y: u32) -> [u8; 4] {
    let [b, g, r, _] = pattern_pixel(x, y);
    [!b, !g, !r, 255]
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

/// The class of `pattern.exe --window-target`'s framed target window (with a menu bar and
/// standard invisible resize borders, for Alt+PrtScn tests).
pub const PATTERN_WINDOW_CLASS: &str = "snip-e2e-pattern-window";

/// The class of `pattern.exe --window-target`'s owned corner window that covers one corner
/// of the target window.
pub const PATTERN_COVER_CLASS: &str = "snip-e2e-pattern-cover";

/// `WM_APP + 3` to [`PATTERN_WINDOW_CLASS`]: sets the window layout state (`wParam` is one
/// of the `WINDOW_STATE_*` constants) and flushes DWM. Returns 1 on success.
pub const PATTERN_WINDOW_SET_STATE: u32 = 0x8000 + 3;

/// `WM_APP + 4` to [`PATTERN_WINDOW_CLASS`]: sets display affinity (`wParam = 1` for
/// `WDA_EXCLUDEFROMCAPTURE`, `0` for `WDA_NONE`) and flushes DWM. Returns 1 on success.
pub const PATTERN_WINDOW_SET_AFFINITY: u32 = 0x8000 + 4;

/// `WM_APP + 5` to [`PATTERN_WINDOW_CLASS`]: returns how many times its menu bar or menu
/// loop was entered.
pub const PATTERN_WINDOW_MENU_COUNT: u32 = 0x8000 + 5;

/// `WM_APP + 6` to [`PATTERN_WINDOW_CLASS`]: resets the menu-entry counter to 0.
pub const PATTERN_WINDOW_RESET_MENU: u32 = 0x8000 + 6;

/// Target window restored at its default place, with the covering corner window shown.
pub const WINDOW_STATE_NORMAL_COVER: usize = 0;
/// Target window moved partly off the primary monitor's right and bottom edges; cover hidden.
pub const WINDOW_STATE_OFFSCREEN: usize = 1;
/// Target window maximised on the primary monitor; cover hidden.
pub const WINDOW_STATE_MAXIMIZED: usize = 2;
/// Target window restored at its default place; cover hidden.
pub const WINDOW_STATE_NORMAL_PLAIN: usize = 3;

/// A centred half-size rectangle for the pattern's child and keyboard selection.
pub fn centred_half(parent: snip_geometry::Rect) -> snip_geometry::Rect {
    let (w, h) = (parent.width() as i32, parent.height() as i32);
    let left = parent.left + (w - w / 2) / 2;
    let top = parent.top + (h - h / 2) / 2;
    snip_geometry::Rect {
        left,
        top,
        right: left + w / 2,
        bottom: top + h / 2,
    }
}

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

/// A running copy of the app ([`sys::CORE_IMAGES`]), as [`sys::core_processes`] read it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoreProcess {
    /// Its process id.
    pub pid: u32,
    /// Its program file; `None` when it cannot be read (an elevated copy, say).
    pub path: Option<String>,
    /// When it started, UTC (`2026-12-11T14:44:14Z`); `None` when it cannot be read.
    pub started: Option<String>,
}

/// `path` as the harness compares program files: no `\\?\` prefix, backslashes, lower case.
fn comparable_path(path: &str) -> String {
    path.strip_prefix(r"\\?\")
        .unwrap_or(path)
        .replace('/', "\\")
        .to_lowercase()
}

/// The copies in `running` that are not the test's own (`own`, its program file): every one
/// from another program file, the user's installed Facet say, and every one whose file
/// cannot be read. Their keyboard hook would take the keys the harness presses.
pub fn foreign_cores<'a>(running: &'a [CoreProcess], own: &str) -> Vec<&'a CoreProcess> {
    let own = comparable_path(own);
    running
        .iter()
        .filter(|p| p.path.as_deref().map(comparable_path) != Some(own.clone()))
        .collect()
}

/// Why a run stops on the copies in `foreign` (see [`foreign_cores`]).
pub fn foreign_core_message(foreign: &[&CoreProcess]) -> String {
    let each: Vec<String> = foreign
        .iter()
        .map(|p| {
            format!(
                "{} (pid {}, started {})",
                p.path
                    .as_deref()
                    .unwrap_or("a program file that cannot be read"),
                p.pid,
                p.started.as_deref().unwrap_or("at an unknown time")
            )
        })
        .collect();
    format!(
        "another Facet runs: {}. Its keyboard hook would take the keys, so the run stopped \
         here; quit it and run again",
        each.join(", ")
    )
}

/// A `FILETIME` (100 ns steps since 1601-01-01 UTC) as `yyyy-mm-ddThh:mm:ssZ`.
pub fn filetime_utc(filetime: u64) -> String {
    // 1601-01-01 to 1970-01-01.
    const UNIX_FROM_1601_S: u64 = 11_644_473_600;
    let secs = (filetime / 10_000_000).saturating_sub(UNIX_FROM_1601_S);
    let (days, rest) = (secs / 86_400, secs % 86_400);
    // Days to a civil date (Howard Hinnant's `civil_from_days`), for dates from 1970 on.
    let z = days + 719_468;
    let era = z / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + u64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rest / 3600,
        rest / 60 % 60,
        rest % 60
    )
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
            let base = pattern_pixel(x, y);
            let cover = pattern_cover_pixel(x, y);
            assert_eq!(cover[3], 255);
            for c in 0..3 {
                assert_ne!(cover[c], base[c], "channel {c} at ({x},{y})");
            }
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
    fn a_copy_from_another_program_file_is_foreign() {
        let core = |pid, path: Option<&str>| CoreProcess {
            pid,
            path: path.map(str::to_owned),
            started: None,
        };
        let own = r"\\?\E:\build\snip\target\release\facet.exe";
        let running = [
            core(1, Some(r"e:\build\snip\target\release\FACET.exe")),
            core(
                2,
                Some(r"C:\Users\u\AppData\Local\Programs\Facet\facet.exe"),
            ),
            core(3, None),
        ];
        let foreign = foreign_cores(&running, own);
        assert_eq!(foreign.iter().map(|p| p.pid).collect::<Vec<_>>(), [2, 3]);
        assert!(foreign_cores(&running[..1], own).is_empty());
        let why = foreign_core_message(&foreign[..1]);
        assert!(why.contains(r"Programs\Facet\facet.exe (pid 2, started at an unknown time)"));
    }

    #[test]
    fn filetimes_read_as_utc() {
        // 1970-01-01, and 2026-12-11 14:44:14 UTC (Unix 1797000254).
        assert_eq!(
            filetime_utc(116_444_736_000_000_000),
            "1970-01-01T00:00:00Z"
        );
        let t = (1_797_000_254 + 11_644_473_600) * 10_000_000;
        assert_eq!(filetime_utc(t), "2026-12-11T14:44:14Z");
        // 2024-02-29 (a leap day), Unix 1709164800.
        let leap = (1_709_164_800 + 11_644_473_600) * 10_000_000;
        assert_eq!(filetime_utc(leap), "2024-02-29T00:00:00Z");
    }

    #[test]
    fn test_general_settings_keeps_online_and_sign_in_off() {
        let parsed = snip_settings::read(TEST_GENERAL_SETTINGS).unwrap();
        assert!(parsed.wrong.is_empty(), "{:?}", parsed.wrong);
        assert!(!parsed.settings.general.start_at_sign_in);
        assert_eq!(parsed.settings.general.online, snip_settings::Online::Off);
    }

    #[test]
    fn percentiles() {
        let v: Vec<f64> = (1..=100).map(f64::from).collect();
        assert_eq!(median_p95(&v), Some((50.5, 95.0)));
        assert_eq!(median_p95(&[]), None);
    }
}
