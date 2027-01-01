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

/// Windows shows no banner over a full-screen browser or video, so a recording that ended
/// there went unnoticed; the notification itself stays the one the user chose.
#[test]
fn a_recording_over_a_full_screen_app_ends_with_a_toast_beside_its_notification() {
    let warning = snip_render::ClipWarning::new("Problem", "line");
    let check: [(fn() -> FullScreenCheck, bool); 3] = [
        (no_full_screen, false),
        (|| in_front(true), true),
        (|| in_front(false), false),
    ];
    for (check, toast) in check {
        let mut p = SaveProbe::new();
        p.app.settings.screenshots.preview = true;
        p.app.settings.recording.game_mode = false;
        p.app.full_screen_check = check;
        let saved = |warning| Ending::Saved {
            path: p.dir.join("clip.mp4"),
            thumbnail: None,
            warning,
            quiet_game: false,
        };
        let stopped = Ending::Message {
            title: "Stopped",
            line: "line",
        };
        for (ending, title) in [
            (saved(None), "Screen recording saved"),
            (saved(Some(warning)), "Problem"),
            (stopped, "Stopped"),
        ] {
            p.app.show_endings(vec![ending]);
            assert!(p.notices.try_recv().is_ok(), "{title}");
            assert!(p.app.clip_card().is_none(), "{title}");
            let said = std::mem::take(&mut p.app.toasts_said);
            assert_eq!(said, if toast { vec![title] } else { vec![] });
        }
    }
}
