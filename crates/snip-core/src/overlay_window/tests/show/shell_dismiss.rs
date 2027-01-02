use super::*;

thread_local! {
    static FG: Cell<isize> = const { Cell::new(0) };
}

fn dismiss(
    overlay: &mut Overlay,
    layout: &Layout,
    settled: bool,
    foreground: Option<isize>,
) -> HWND {
    FG.set(SHELL_HWND);
    let mut state = overlay.state.borrow_mut();
    state.foreground = || FG.get();
    state.full_screen_check = || (FG.get() == GAME).then_some(GAME);
    drop(state);
    let target = dismissing_start(overlay, layout);
    let mut state = overlay.state.borrow_mut();
    state.raw_input_requested = slow_pointer::RawMode::Off;
    state.wheel_sink_requested = false;
    state.windows[0].veiled = true;
    state.windows[0].picture_shown = true;
    let s = state.session.as_mut().unwrap();
    s.cursor_trap = None;
    s.windows_hidden = true;
    if settled {
        s.stage = Stage::Settled;
    }
    if foreground == Some(0)
        && let ShellCheck::Running(d) = &mut s.shell
    {
        d.started = Instant::now() - Duration::from_secs(3);
    }
    FG.set(foreground.unwrap_or(target.0 as isize));
    state.on_shell_timer(target);
    target
}

#[test]
fn settled_deferred_shell_dismissal_unveils_and_runs_post_show_on_done_and_give_up() {
    let setup = overlay_cases(rect(0, 0, 640, 360));
    for give_up in [false, true] {
        let (mut overlay, layout) = setup(false);
        dismiss(&mut overlay, &layout, true, give_up.then_some(0));
        {
            let state = overlay.state.borrow();
            let s = state.session.as_ref().unwrap();
            assert_eq!(s.shell, ShellCheck::Idle, "give_up={give_up}");
            assert!(!s.post_show_pending, "give_up={give_up}");
            assert!(!state.windows[0].veiled, "give_up={give_up}");
            assert!(matches!(s.stage, Stage::Settled), "give_up={give_up}");
        }
        overlay.state.borrow_mut().close();
        settle_frames(&mut overlay);
    }
}

#[test]
fn deferred_shell_dismissal_keeps_unfocused_input_on_game_fallback_and_timeout() {
    let setup = overlay_cases(rect(0, 0, 640, 360));
    for (case, foreground) in [
        ("game", Some(GAME)),
        ("timeout", Some(0)),
        ("focused", None),
    ] {
        let (mut overlay, layout) = setup(true);
        let target = dismiss(&mut overlay, &layout, false, foreground);
        {
            let state = overlay.state.borrow();
            let s = state.session.as_ref().unwrap();
            assert!(!s.post_show_pending, "{case}");
            if case == "focused" {
                assert_eq!(s.activation, Activation::Focused);
                assert!(s.cursor_trap.is_none());
                assert_eq!(state.raw_input_requested, slow_pointer::RawMode::Foreground);
            } else {
                assert_eq!(s.activation, Activation::Unfocused, "{case}");
                assert!(s.cursor_trap.is_some(), "{case}");
                assert!(state.wheel_sink_requested, "{case}");
                assert_eq!(
                    state.raw_input_requested,
                    slow_pointer::RawMode::InputSink(target.0 as isize),
                    "{case}"
                );
            }
        }
        overlay.state.borrow_mut().close();
        settle_frames(&mut overlay);
    }
}
