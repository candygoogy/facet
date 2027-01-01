use super::*;

#[test]
fn greatest_capture_overlap_then_editor_ignores_detached_monitors() {
    let a = Rect {
        left: -1920,
        top: 0,
        right: 0,
        bottom: 1080,
    };
    let b = Rect {
        left: 0,
        top: -600,
        right: 1920,
        bottom: 1080,
    };
    let displays = [(0, a), (1, Rect::default()), (2, b)];
    let pick =
        |capture| choose(&displays, capture, b).map(|(key, rect, desktop)| (*key, rect, desktop));
    let union = a.union(&b);
    assert_eq!(pick(None), Some((2, b, union)));
    assert_eq!(pick(Some(Rect { right: 100, ..a })), Some((0, a, union)));
    assert_eq!(
        pick(Some(Rect {
            left: 6000,
            right: 7000,
            ..a
        })),
        Some((2, b, union))
    );
    assert!(choose(&displays, None, Rect::default()).is_none());
}

#[test]
fn reject_network_and_device_paths_before_io() {
    for s in [
        r"\\host\share\x.jpg",
        r"\\?\UNC\host\share\x.jpg",
        r"\\.\disk",
        r"//host/share/x.jpg",
        r"x.jpg",
        r"C:x.jpg",
        r"C:\a\..\b.jpg",
    ] {
        assert!(drive_and_parts(Path::new(s)).is_none());
    }
    assert!(drive_and_parts(Path::new(r"D:\wall.png")).is_some());
}

#[test]
fn a_monitor_that_was_attached_before_is_passed_over() {
    use windows::Win32::Foundation::E_FAIL;
    let on = RECT {
        left: 0,
        top: 0,
        right: 3840,
        bottom: 2160,
    };
    assert_eq!(attached(Ok(on)).map(|r| r.right), Some(3840));
    assert_eq!(attached(Err(E_FAIL.into())), None);
    assert_eq!(attached(Ok(RECT::default())), None);
}

/// Reads this PC's real wallpaper settings, changes nothing.
#[test]
#[ignore = "desktop: reads this PC's wallpaper settings. When the user is away, run `cargo test -p snip-win --lib wallpaper::tests::this_pc_s_wallpaper_is_found -- --ignored --exact`"]
fn this_pc_s_wallpaper_is_found() {
    use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
    // SAFETY: this test's own thread, which ends with the test.
    unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.unwrap();
    let editor = Rect {
        left: 0,
        top: 0,
        right: 800,
        bottom: 600,
    };
    let found = current(None, editor).expect("Windows answers for the attached monitors");
    assert!(found.monitor.width() > 0 && found.file.is_none_or(|f| local_image(&f)));
}
