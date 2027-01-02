use gpui::{Context, IntoElement, Render, TestAppContext, VisualContext as _, div};

use super::*;

/// A window with nothing in it.
struct Blank;

impl Render for Blank {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

const STAY: Duration = Duration::from_secs(60);

fn test_core() -> Arc<CoreClient> {
    Arc::new(CoreClient::on_pipe(String::new()))
}

/// The program's state on GPUI's test platform (no window on the screen), started with
/// the GPU, staying [`STAY`] after its last window.
fn start(cx: &mut TestAppContext) {
    cx.update(|cx| {
        install(theme_from_system(), test_core(), STAY, true, true, cx);
    });
}

/// Whether the program holds the GPU, counts down idle, and is ending.
fn state(cx: &mut TestAppContext) -> (bool, bool, bool) {
    cx.read(|cx| {
        let s = cx.global::<State>();
        (s.windowed, s.idle.is_some(), s.ending)
    })
}

fn close(cx: &mut TestAppContext, window: gpui::WindowHandle<Blank>) {
    window
        .update(cx, |_, window, _| window.remove_window())
        .unwrap();
    cx.run_until_parked();
}

#[gpui::test]
fn read_ahead_only_for_a_new_window_and_after_the_last_write(cx: &mut TestAppContext) {
    let home = Ask::Open(Open::Home);
    let settings = Ask::Open(Open::Settings(None));
    let welcome = Ask::Open(Open::FirstRun);
    cx.update(|cx| {
        install(
            Theme::standard(false, [0; 3]),
            test_core(),
            STAY,
            false,
            true,
            cx,
        );
        for ask in [home, settings, welcome, Ask::Updated] {
            assert!(read_when_opening(ask, cx));
        }
        for ask in [Ask::Warm, Ask::Cool, Ask::Uninstall] {
            assert!(!read_when_opening(ask, cx));
        }
        cx.global_mut::<State>().windowed = true;
        assert!(!read_when_opening(welcome, cx));
        write_started(cx);
        write_started(cx);
        write_finished(true, cx);
        assert!(!read_when_opening(home, cx));
        assert!(!read_when_opening(Ask::Updated, cx));
        write_finished(true, cx);
        assert!(read_when_opening(settings, cx));
    });
    let handle = cx.add_window(|_, cx| WindowShell(cx.new(|_| Blank).into()));
    cx.update(|cx| {
        cx.global_mut::<State>().windows.insert(
            Kind::Main,
            Opened {
                handle,
                main: None,
                shown: Rc::new(Cell::new(true)),
                install_window: None,
            },
        );
        for ask in [home, settings, Ask::Updated] {
            assert!(!read_when_opening(ask, cx));
        }
    });
}

#[gpui::test]
fn install_window_marker_ends_with_the_requesting_window(cx: &mut TestAppContext) {
    cx.update(|cx| {
        install(
            Theme::standard(false, [0; 3]),
            test_core(),
            STAY,
            true,
            true,
            cx,
        );
        remember_install_window("99.7.1", cx);
        assert!(cx.global::<State>().windows.is_empty());
    });
    let handle = cx.add_window(|_, cx| WindowShell(cx.new(|_| Blank).into()));
    cx.update(|cx| {
        cx.global_mut::<State>().windows.insert(
            Kind::Main,
            Opened {
                handle,
                main: None,
                shown: Rc::new(Cell::new(true)),
                install_window: None,
            },
        );
        remember_install_window("99.7.1", cx);
        assert!(
            cx.global::<State>().windows[&Kind::Main]
                .install_window
                .is_some()
        );
        // A simultaneous user launch already opened Home. The update
        // request cannot open it again or replace that window.
        show(Open::Home, None, None, true, cx);
        assert_eq!(
            cx.global::<State>().windows[&Kind::Main].handle.window_id(),
            handle.window_id()
        );
    });
    handle
        .update(cx, |_, window, _| window.remove_window())
        .unwrap();
    cx.run_until_parked();
    assert!(cx.read(|cx| cx.global::<State>().windows.is_empty()));
    assert_eq!(state(cx), (false, true, false), "helper still alive");
}

#[gpui::test]
fn the_last_window_closing_leaves_the_program_idle_then_a_window_wakes_it(cx: &mut TestAppContext) {
    start(cx);
    let first = cx.add_window(|_, _| Blank);
    let second = cx.add_window(|_, _| Blank);
    close(cx, first);
    assert_eq!(state(cx), (true, false, false), "a window is still open");

    close(cx, second);
    assert_eq!(
        state(cx),
        (false, true, false),
        "the GPU let go, counting down"
    );
    cx.executor().advance_clock(STAY - Duration::from_millis(1));
    cx.run_until_parked();
    assert_eq!(state(cx), (false, true, false), "still there");

    let woken = cx.update(|cx| take_ask(Ask::Open(Open::Settings(None)), cx));
    let Some(Launch::Show(open, attach)) = woken else {
        panic!("expected Settings to open");
    };
    assert_eq!(open, Open::Settings(None));
    assert!(
        attach.is_some(),
        "the GPU is asked back before the window opens"
    );
    assert_eq!(state(cx), (true, false, false));
    cx.executor().advance_clock(STAY);
    cx.run_until_parked();
    assert_eq!(state(cx), (true, false, false), "the count stopped");

    // Open already: nothing to take back.
    let again = cx.update(|cx| take_ask(Ask::Open(Open::Home), cx));
    assert!(matches!(again, Some(Launch::Show(Open::Home, None))));
}

#[gpui::test]
fn idle_expiry_waits_for_the_last_write_even_when_one_fails(cx: &mut TestAppContext) {
    cx.update(|cx| {
        install(
            Theme::standard(false, [0; 3]),
            test_core(),
            STAY,
            false,
            false,
            cx,
        );
        write_started(cx);
        count_down(STAY, cx);
    });
    cx.run_until_parked();
    cx.executor().advance_clock(STAY);
    cx.run_until_parked();
    assert!(!state(cx).2, "one write is still running");
    cx.update(|cx| {
        // Settings starts the next batch before reporting the first.
        write_started(cx);
        write_finished(false, cx);
        assert!(!cx.global::<State>().ending);
        write_finished(true, cx);
    });
    assert!(state(cx).2, "no window remains for a retry");
}

#[gpui::test]
fn opening_settings_cannot_cancel_an_uninstall_waiting_for_a_write(cx: &mut TestAppContext) {
    cx.update(|cx| {
        install(
            Theme::standard(false, [0; 3]),
            test_core(),
            STAY,
            true,
            true,
            cx,
        );
        write_started(cx);
        take_ask(Ask::Uninstall, cx);
        assert!(!cx.global::<State>().ending);
        assert!(!read_when_opening(Ask::Open(Open::Settings(None)), cx));
        let late = take_ask(Ask::Open(Open::Settings(None)), cx);
        write_finished(true, cx);
        assert!(cx.global::<State>().ending, "cleanup lost its exit request");
        assert!(late.is_none());
        assert!(take_ask(Ask::Updated, cx).is_none());
    });
}

/// A save that failed keeps its Try again whether the request to quit came before or
/// after the failure. Saving it, or closing the window, lets the program end.
#[gpui::test]
fn quitting_keeps_a_failed_save_for_its_retry(cx: &mut TestAppContext) {
    let dir = std::env::current_exe()
        .unwrap()
        .parent()
        .unwrap()
        .join(format!("quit-failed-save-{}", std::process::id()));
    let path = dir.join("settings.toml");
    for quit_first in [true, false] {
        // A folder by the file's name: the write fails.
        std::fs::create_dir_all(&path).unwrap();
        let store = SettingsStore::open(Some(path.clone()), Box::new((*test_core()).clone()));
        cx.update(|cx| {
            install(
                Theme::standard(false, [0; 3]),
                test_core(),
                STAY,
                false,
                false,
                cx,
            );
        });
        let window = cx.add_window(|_, _| Blank);
        let model = cx.update(|cx| {
            let model = cx.new(|_| crate::settings::Model::new(test_core(), store));
            model.update(cx, |m, cx| m.set(|s| s.general.tray_icon = true, cx));
            if quit_first {
                take_ask(Ask::Uninstall, cx);
            }
            model
        });
        cx.run_until_parked();
        for _ in 0..2 {
            cx.update(|cx| {
                assert!(crate::settings::save_waits(cx));
                if !quit_first {
                    take_ask(Ask::Uninstall, cx);
                }
                assert!(!cx.global::<State>().ending, "quit first: {quit_first}");
                assert!(can_launch(cx));
            });
        }
        if quit_first {
            std::fs::remove_dir(&path).unwrap();
            cx.update(|cx| {
                model.update(cx, |m, cx| m.retry_write(cx));
                take_ask(Ask::Uninstall, cx);
            });
            cx.run_until_parked();
            let saved = snip_settings::parse(&std::fs::read_to_string(&path).unwrap()).unwrap();
            assert!(saved.general.tray_icon);
            std::fs::remove_file(&path).unwrap();
            assert!(state(cx).2);
            close(cx, window);
        } else {
            close(cx, window);
            cx.update(|cx| take_ask(Ask::Uninstall, cx));
            assert!(state(cx).2);
        }
        drop(model);
    }
    std::fs::remove_dir_all(dir).unwrap();
}

struct OnlineCore;
impl crate::client::CoreLink for OnlineCore {
    fn send(&self, _: snip_ipc::Request) -> Result<snip_ipc::Reply, snip_ipc::IpcError> {
        Ok(crate::client::tests::status(None))
    }
    fn start_if_needed(&self) -> bool {
        false
    }
}

/// Clicking without running the background executor lets a test send Uninstall mid-write.
fn click_now(view: &mut gpui::VisualTestContext, at: gpui::Point<gpui::Pixels>) {
    view.update(|window, cx| {
        let _ = window.dispatch_event(
            gpui::PlatformInput::MouseDown(gpui::MouseDownEvent {
                position: at,
                click_count: 1,
                ..Default::default()
            }),
            cx,
        );
        let _ = window.dispatch_event(
            gpui::PlatformInput::MouseUp(gpui::MouseUpEvent {
                position: at,
                click_count: 1,
                ..Default::default()
            }),
            cx,
        );
    });
}

fn open_save_window(
    cx: &mut TestAppContext,
    is_home: bool,
    store: SettingsStore,
) -> (gpui::AnyWindowHandle, &mut gpui::VisualTestContext) {
    let view = if is_home {
        let (_, v) = cx.add_window_view(|w, cx| {
            crate::home::Home::new(Arc::new(OnlineCore), store, |_, _| {}, w, cx)
                .clipboard_with(|| false)
        });
        v.simulate_resize(gpui::size(gpui::px(600.), gpui::px(520.)));
        v
    } else {
        let (_, v) = cx.add_window_view(|w, cx| crate::first_run::FirstRunPage::new(store, w, cx));
        v.simulate_resize(gpui::size(gpui::px(660.), gpui::px(820.)));
        v
    };
    crate::widgets::draw(view);
    crate::widgets::draw(view);
    (view.window_handle(), view)
}

#[gpui::test]
fn quitting_keeps_home_and_welcome_failed_saves_for_retry(cx: &mut TestAppContext) {
    let dir = std::env::current_exe()
        .unwrap()
        .parent()
        .unwrap()
        .join(format!("quit-home-welcome-save-{}", std::process::id()));
    let path = dir.join("settings.toml");
    for (is_home, quit_first) in [(true, true), (true, false), (false, true), (false, false)] {
        std::fs::create_dir_all(&path).unwrap();
        let store = SettingsStore::open(Some(path.clone()), Box::new((*test_core()).clone()));
        cx.update(|cx| {
            install(
                Theme::standard(false, [0; 3]),
                test_core(),
                STAY,
                false,
                false,
                cx,
            );
            cx.set_reduce_motion(true);
        });
        let extra = cx.add_window(|_, _| Blank);
        let (handle, view) = open_save_window(cx, is_home, store);
        let (trigger, bar, retry) = if is_home {
            (
                crate::home::BAR_SECOND_SELECTOR,
                crate::home::NOT_SAVED_SELECTOR,
                crate::home::BAR_FIRST_SELECTOR,
            )
        } else {
            (
                crate::first_run::DONE_SELECTOR,
                crate::first_run::PROBLEM_SELECTOR,
                crate::first_run::DONE_SELECTOR,
            )
        };
        let at = view.debug_bounds(trigger).expect(trigger).center();
        let hold = (is_home && quit_first)
            .then(|| view.update(|_, cx| crate::home::OnlineWrite::begin(cx)));
        if quit_first {
            click_now(view, at);
            view.update(|_, cx| take_ask(Ask::Uninstall, cx));
            drop(hold);
        } else {
            view.simulate_click(at, gpui::Modifiers::default());
        }
        crate::widgets::draw(view);
        for _ in 0..2 {
            view.update(|_, cx| {
                take_ask(Ask::Uninstall, cx);
                assert!(!cx.global::<State>().ending, "home={is_home} {quit_first}");
                assert!(can_launch(cx));
            });
        }
        assert!(view.debug_bounds(bar).is_some());
        if is_home {
            assert!(view.debug_bounds(crate::home::ONLINE_SELECTOR).is_none());
        }
        if quit_first {
            std::fs::remove_dir(&path).unwrap();
            let again = view.debug_bounds(retry).expect(retry).center();
            view.simulate_click(again, gpui::Modifiers::default());
            cx.run_until_parked();
            let saved = snip_settings::parse(&std::fs::read_to_string(&path).unwrap()).unwrap();
            assert!(if is_home {
                saved.general.online == snip_settings::Online::Off
            } else {
                saved.general.first_run_done
            });
            std::fs::remove_file(&path).unwrap();
            cx.update(|cx| take_ask(Ask::Uninstall, cx));
            assert!(state(cx).2);
            if is_home {
                handle.update(cx, |_, w, _| w.remove_window()).unwrap();
            }
        } else {
            if !is_home {
                assert!(view.simulate_close());
            }
            handle.update(cx, |_, w, _| w.remove_window()).unwrap();
            cx.run_until_parked();
            cx.update(|cx| take_ask(Ask::Uninstall, cx));
            assert!(state(cx).2);
        }
        close(cx, extra);
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[gpui::test]
fn uninstall_drains_a_write_and_the_edits_queued_behind_it(cx: &mut TestAppContext) {
    let dir = std::env::current_exe()
        .unwrap()
        .parent()
        .unwrap()
        .join(format!("uninstall-writes-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let path = dir.join("settings.toml");
    std::fs::write(
        &path,
        "[general]\ntray_icon = false\n[recording]\nmicrophone = false\n",
    )
    .unwrap();
    let store = SettingsStore::open(Some(path.clone()), Box::new((*test_core()).clone()));
    cx.update(|cx| {
        install(
            Theme::standard(false, [0; 3]),
            test_core(),
            STAY,
            false,
            false,
            cx,
        );
        let model = cx.new(|_| crate::settings::Model::new(test_core(), store));
        model.update(cx, |m, cx| {
            m.set(|s| s.general.tray_icon = true, cx);
            m.set(|s| s.recording.microphone = true, cx);
        });
        // Both writes have been requested in one tick. Closing the window
        // drops its model before the first write can report completion.
        drop(model);
        take_ask(parse_ask(&["uninstall".to_owned()]).unwrap(), cx);
        assert!(!cx.global::<State>().ending);
    });
    cx.run_until_parked();
    let saved = snip_settings::parse(&std::fs::read_to_string(&path).unwrap()).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    assert!(saved.general.tray_icon && saved.recording.microphone);
    assert!(state(cx).2);
}

#[gpui::test]
fn warm_takes_the_gpu_ahead_until_cool_and_the_idle_count_goes_on(cx: &mut TestAppContext) {
    start(cx);
    let window = cx.add_window(|_, _| Blank);
    assert!(cx.update(|cx| take_ask(Ask::Warm, cx)).is_none());
    assert!(cx.update(|cx| take_ask(Ask::Cool, cx)).is_none());
    assert_eq!(
        state(cx),
        (true, false, false),
        "open: still open, with the GPU"
    );

    close(cx, window);
    assert_eq!(state(cx), (false, true, false), "idle, headless");
    assert!(matches!(
        cx.update(|cx| take_ask(Ask::Warm, cx)),
        Some(Launch::Warm(_))
    ));
    assert_eq!(
        state(cx),
        (true, true, false),
        "the GPU ahead, still counting"
    );
    assert!(cx.update(|cx| take_ask(Ask::Cool, cx)).is_none());
    assert_eq!(
        state(cx),
        (false, true, false),
        "the menu closed: the GPU goes"
    );

    // No `cool`: the GPU goes after WARM_LINGER; the program stays its whole count.
    cx.update(|cx| take_ask(Ask::Warm, cx));
    cx.executor().advance_clock(WARM_LINGER);
    cx.run_until_parked();
    assert_eq!(state(cx), (false, true, false));
    cx.executor().advance_clock(STAY - WARM_LINGER);
    cx.run_until_parked();
    assert_eq!(state(cx), (false, true, true), "and ends as before");
}

#[gpui::test]
fn a_failed_warm_can_retry_when_a_window_is_requested(cx: &mut TestAppContext) {
    let (send, receive) = unbounded();
    cx.update(|cx| {
        install(
            Theme::standard(false, [0; 3]),
            test_core(),
            STAY,
            false,
            true,
            cx,
        );
        count_down(STAY, cx);
        let watch = cx.background_spawn(async { None });
        spawn_event_loop(watch, receive, None, cx);
    });
    // The test platform cannot attach a GPU. The user's next request
    // needs a fresh attempt, even before the menu has sent Cool.
    send.try_send(Event::Ask(Ask::Warm)).unwrap();
    cx.run_until_parked();
    assert!(send.is_empty());
    assert_eq!(state(cx), (false, true, false), "still idle after failure");
    cx.read(|cx| assert!(cx.global::<State>().cooling.is_none()));
    let Some(Launch::Show(Open::Home, attach)) =
        cx.update(|cx| take_ask(Ask::Open(Open::Home), cx))
    else {
        panic!("expected Home to open");
    };
    assert!(attach.is_some(), "Open skipped a needed GPU request");
    assert_eq!(state(cx), (true, false, false));
}

/// A window made hidden is shown once, after the update that made it (showing it sends
/// it messages GPUI draws in), and not at all once it has closed.
#[gpui::test]
fn a_new_window_is_shown_once_after_the_update_that_made_it(cx: &mut TestAppContext) {
    let count = |shows: &Rc<Cell<u32>>| {
        let shows = Rc::clone(shows);
        Box::new(move || shows.set(shows.get() + 1)) as Box<dyn FnOnce()>
    };
    let (shows, shown) = (Rc::new(Cell::new(0)), Rc::new(Cell::new(false)));
    let window = cx.add_window(|_, _| Blank);
    window
        .update(cx, |_, window, cx| {
            show_once_made(window, cx, Rc::clone(&shown), count(&shows));
            assert_eq!(shows.get(), 0, "not inside the update");
        })
        .unwrap();
    cx.run_until_parked();
    assert_eq!((shows.get(), shown.get()), (1, true));
    window
        .update(cx, |_, window, cx| window.simulate_next_frame(cx))
        .unwrap();
    cx.run_until_parked();
    assert_eq!(shows.get(), 1, "and only once");

    let (gone, gone_shown) = (Rc::new(Cell::new(0)), Rc::new(Cell::new(false)));
    let closed = cx.add_window(|_, _| Blank);
    closed
        .update(cx, |_, window, cx| {
            show_once_made(window, cx, Rc::clone(&gone_shown), count(&gone));
            window.remove_window();
        })
        .unwrap();
    cx.run_until_parked();
    assert_eq!((gone.get(), gone_shown.get()), (0, false), "closed first");
}

#[gpui::test]
fn a_warm_start_keeps_the_gpu_for_its_count(cx: &mut TestAppContext) {
    cx.update(|cx| {
        install(theme_from_system(), test_core(), STAY, true, true, cx);
        count_down(WARM_LINGER, cx);
    });
    assert_eq!(
        state(cx),
        (true, true, false),
        "the device is kept, waiting"
    );
    // A window asked for now finds the GPU there: nothing to wait for.
    assert!(cx.update(wake).is_none());
    assert_eq!(state(cx), (true, false, false));
    cx.update(|cx| count_down(WARM_LINGER, cx));
    cx.executor().advance_clock(WARM_LINGER);
    cx.run_until_parked();
    assert_eq!(state(cx), (true, true, true), "no window came: it leaves");
}

/// The program's end drops the colour watch itself, on the UI thread before GPUI's
/// teardown, and a watch that starts only after that is not kept.
#[gpui::test]
fn the_programs_end_drops_the_colour_watch_before_teardown(cx: &mut TestAppContext) {
    cx.update(|cx| {
        install(theme_from_system(), test_core(), STAY, true, true, cx);
        let state = cx.global_mut::<State>();
        state.colour_watch = ColourWatch::start(|| {}).ok();
        assert!(state.colour_watch.is_some(), "no colour watch to test with");
        end_if_idle(cx);
        let state = cx.global::<State>();
        assert!(state.ending && state.colour_watch.is_none());
        let (_tx, rx) = unbounded();
        let late = cx.background_spawn(async { ColourWatch::start(|| {}).ok() });
        spawn_event_loop(late, rx, None, cx);
    });
    cx.run_until_parked();
    cx.read(|cx| assert!(cx.global::<State>().colour_watch.is_none()));
}
