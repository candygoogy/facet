use super::*;

fn in_front(non_game_app: bool) -> FullScreenCheck {
    FullScreenCheck {
        state: snip_win::NotificationState::Busy,
        covers_monitor: true,
        non_game_app,
        foreground: Some(0x1234),
        ..no_full_screen()
    }
}

/// Windows shows no banner over a full-screen browser or video, so a notification there
/// reaches nobody.
#[test]
fn news_over_a_full_screen_app_shows_on_the_corner_card() {
    let browser: fn() -> FullScreenCheck = || in_front(true);
    for (check, on_card) in [
        (no_full_screen as fn() -> FullScreenCheck, false),
        (browser, true),
        (|| in_front(false), false),
    ] {
        let mut p = SaveProbe::new();
        p.app.settings.screenshots.preview = true;
        p.app.settings.recording.game_mode = false;
        p.app.full_screen_check = check;
        let clip = Ending::Saved {
            path: p.dir.join("clip.mp4"),
            thumbnail: None,
            warning: None,
            quiet_game: false,
        };
        p.app.show_endings(vec![clip]);
        assert_eq!(p.app.clip_card().is_some(), on_card);
        assert_eq!(p.notices.try_recv().is_ok(), !on_card);

        p.copy(1);
        assert_eq!(p.cards.try_recv().is_ok(), on_card);
        let notice = p.notices.try_recv().ok();
        assert_eq!(notice.is_some(), !on_card);

        // The app came to the front while the notice waited at Windows.
        if let Some(notice) = notice {
            p.app.full_screen_check = browser;
            p.app.on_notification_returned(notice);
            p.app.show_waiting();
            assert!(p.cards.try_recv().is_ok());
        }
    }
}
