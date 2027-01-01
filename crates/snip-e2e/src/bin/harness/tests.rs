use super::*;

#[test]
fn bench_pattern_must_cover_the_current_desktop_before_the_shortcut() {
    let desktop = |left, right| Rect {
        left,
        top: 0,
        right,
        bottom: 1080,
    };
    let initial = desktop(0, 1920);
    let window = Some([0, 0, 1920, 1080]);
    assert!(pattern_matches(initial, window, Some(initial)));
    for live in [Some(desktop(0, 3840)), Some(desktop(-1920, 1920)), None] {
        assert!(!pattern_matches(initial, window, live), "{live:?}");
    }
    let partial = Some([0, 0, 960, 1080]);
    assert!(!pattern_matches(initial, partial, Some(initial)));
}
