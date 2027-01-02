#[test]
fn home_only_answers_when_the_file_still_says_ask() {
    use super::{Choice, Online, Settings};
    for online in [Online::Ask, Online::On, Online::Off] {
        for yes in [false, true] {
            let mut settings = Settings::default();
            settings.general.online = online;
            Choice::Online(yes).apply(&mut settings);
            let answer = if yes { Online::On } else { Online::Off };
            let expected = if online == Online::Ask {
                answer
            } else {
                online
            };
            assert_eq!(settings.general.online, expected);
        }
    }
}

#[gpui::test]
fn home_announces_an_update_once_even_with_paused_shortcuts(cx: &mut gpui::TestAppContext) {
    for paused in [false, true] {
        check_update_notice(cx, paused);
    }
}

fn check_update_notice(cx: &mut gpui::TestAppContext, paused: bool) {
    use super::{BAR_FIRST_SELECTOR, Bar, Home, RESUME_SELECTOR, SettingsStore, UPDATE_SELECTOR};
    use crate::client::{CoreLink, Tell};
    use snip_ipc::{Always, IpcError, Reply, Request};
    use std::sync::Arc;

    struct Ready(bool);
    impl Tell for Ready {
        fn tell(&self, _: Request) {}
    }
    impl CoreLink for Ready {
        fn send(&self, _: Request) -> Result<Reply, IpcError> {
            Ok(Reply::Status {
                paused: self.0,
                first_run_done: true,
                recording: false,
                hook_alive: true,
                version: env!("CARGO_PKG_VERSION").into(),
                always: Always::Off,
                failed_shortcuts: vec![],
                audio: None,
            })
        }
        fn start_if_needed(&self) -> bool {
            false
        }
    }

    cx.update(crate::init_keyboard);
    let mut settings = snip_settings::Settings::default();
    settings.general.online = snip_settings::Online::Off;
    let mut store = SettingsStore::open(None, Box::new(Ready(paused)));
    store.settle(Some(settings), &[]);
    let (home, cx) = cx.add_window_view(move |window, cx| {
        let mut view = Home::new(Arc::new(Ready(paused)), store, |_, _| {}, window, cx)
            .clipboard_with(|| false);
        assert!(!view.installed, "paused={paused}");
        view.announce_update(cx);
        view
    });
    cx.run_until_parked();
    home.update(cx, |home, _| {
        assert_eq!(home.current_bar(), Some(Bar::Updated), "paused={paused}");
        assert_eq!(
            home.bar_last,
            Some(Bar::Updated),
            "first status must request a frame, paused={paused}"
        );
    });
    cx.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
    });
    assert!(cx.debug_bounds(UPDATE_SELECTOR).is_some());
    let position = cx
        .debug_bounds(BAR_FIRST_SELECTOR)
        .expect("Dismiss")
        .center();
    cx.simulate_click(position, gpui::Modifiers::default());
    cx.executor()
        .advance_clock(crate::widgets::motion::HOVER_FADE);
    cx.run_until_parked();
    home.update(cx, |home, cx| {
        home.show_update(cx);
        assert!(!home.installed, "paused={paused}");
        assert_eq!(home.paused, Some(paused));
        assert_eq!(home.current_bar(), paused.then_some(Bar::Paused));
    });
    cx.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
    });
    assert!(cx.debug_bounds(UPDATE_SELECTOR).is_none());
    let resume = cx.debug_bounds(RESUME_SELECTOR);
    assert_eq!(resume.is_some(), paused);
    if let Some(resume) = resume {
        // The second click of a double click lands where Dismiss was.
        assert!(resume.contains(&position));
        let button = gpui::MouseButton::Left;
        cx.simulate_event(gpui::MouseDownEvent {
            position,
            button,
            click_count: 2,
            ..Default::default()
        });
        cx.simulate_event(gpui::MouseUpEvent {
            position,
            button,
            click_count: 2,
            ..Default::default()
        });
        cx.update(|_, cx| assert_eq!(super::Pauses::current(cx).generation, 0));
    }
}

/// A failed choice may hold Facet open only while its Try again can be seen.
#[gpui::test]
fn a_failed_choice_waits_only_while_its_bar_shows(cx: &mut gpui::TestAppContext) {
    use super::{Choice, Home, OpenProblem, SettingsStore, save_waits};
    use crate::client::{CoreClient, tests::status};
    use std::sync::Arc;

    let client = CoreClient::on_pipe("unused".into());
    let store = SettingsStore::open(None, Box::new(client.clone()));
    let (home, cx) =
        cx.add_window_view(move |w, cx| Home::new(Arc::new(client), store, |_, _| {}, w, cx));
    home.update(cx, |home, cx| {
        home.show_status(Some(status(None)), cx);
        home.written(
            Choice::Online(false),
            Err(crate::client::unknown_folder()),
            cx,
        );
    });
    assert!(cx.read(save_waits));
    home.update(cx, |home, _| {
        home.open_problem = Some(OpenProblem::ManyFiles)
    });
    assert!(!cx.read(save_waits));
    home.update(cx, |home, _| home.open_problem = None);
    cx.update(|w, cx| home.update(cx, |home, cx| home.set_shown(false, w, cx)));
    assert!(!cx.read(save_waits));
}
