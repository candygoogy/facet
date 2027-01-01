use snip_settings::Settings;

use super::shortcuts::key_status;
use crate::widgets::card::HeroState;

#[test]
fn shortcuts_flag_a_dead_hook_missing_core_or_failed_key() {
    let mut s = Settings::default();
    // Shortcuts: (core down, take on, setup done, key failed, paused, hook alive).
    let mut status = |down, take, setup, failed, paused, hook| {
        s.shortcuts.take_screenshot_key = take;
        key_status(&s, down, setup, failed, paused, hook, false).0
    };
    let on = Some(true);
    assert_eq!(
        status(false, true, on, false, Some(false), on),
        Some(HeroState::Active)
    );
    assert_eq!(
        status(false, true, on, false, Some(true), on),
        Some(HeroState::Paused)
    );
    assert_eq!(
        status(false, false, on, false, Some(false), on),
        Some(HeroState::Off)
    );
    assert_eq!(
        status(false, true, Some(false), false, Some(false), on),
        Some(HeroState::Off)
    );
    for (down, failed, hook) in [
        (true, false, on),
        (false, true, on),
        (false, false, Some(false)),
    ] {
        assert_eq!(
            status(down, true, on, failed, Some(false), hook),
            Some(HeroState::Attention)
        );
    }
    assert_eq!(status(false, true, on, false, None, None), None);
}
