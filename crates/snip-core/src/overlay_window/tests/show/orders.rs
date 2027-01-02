use super::*;

const OTHER: isize = 0x7780;

#[test]
fn the_same_drag_survives_either_side_of_publication_and_the_last_show_refusal() {
    let make = pending_game_shows();
    for (before_down, published, refused) in [
        (true, true, false),
        (false, true, false),
        (false, false, false),
        (false, false, true),
    ] {
        let mut overlay = make(false);
        let mut st = overlay.state.borrow_mut();
        let pending = st.foreground_pending.as_mut().unwrap();
        if refused {
            pending.attempts = FOREGROUND_HELPER_MAX_ATTEMPTS;
        }
        let p = pending.clone();
        let front = if refused { GAME } else { p.target.0 as isize };
        DRAG_FG.set(front);
        let publish = || {
            p.reply.store(snip_win::ForegroundReply {
                set: !refused,
                observed: [GAME, front].into(),
            })
        };
        if published {
            publish();
        }
        if before_down {
            st.on_foreground_done(p.generation, true);
        }
        st.mouse_shift = true;
        st.on_down(at(200, 250));
        for i in 1..=80 {
            st.on_move(at(200 + 4 * i, 250 + 3 * i), true);
        }
        st.on_up(at(520, 500));
        if !published {
            assert!(st.session.is_some());
            let drag = st.pending_game_pointer.as_ref().unwrap();
            assert!(drag.shift);
            assert_eq!(drag.moves.len(), 64);
            assert_eq!(drag.moves.last(), Some(&at(520, 490)));
            st.mouse_shift = false;
            publish();
        }
        st.on_foreground_done(p.generation, !refused);
        assert_eq!(st.mouse_shift, published);
        drop(st);
        let (OverlayResult::Copy(Region::Rect(region), None), _) = overlay.take_result().unwrap()
        else {
            panic!("drag did not produce one copy");
        };
        assert_eq!(region, rect(200, 250, 521, 501));
        assert!(overlay.take_result().is_none());
    }
}

#[test]
fn capture_loss_and_foreign_observations_discard_pending_drags() {
    let make = pending_game_shows();
    for loss in [WM_CAPTURECHANGED, WM_CANCELMODE, 0] {
        let mut overlay = make(false);
        let mut st = overlay.state.borrow_mut();
        let p = st.foreground_pending.clone().unwrap();
        st.on_down(at(200, 250));
        st.on_move(at(520, 500), true);
        if loss != 0 {
            st.handle_message(p.target, loss, WPARAM(0), LPARAM(0));
        }
        st.on_up(at(520, 500));
        p.reply.store(snip_win::ForegroundReply {
            set: true,
            observed: [GAME, if loss == 0 { OTHER } else { GAME }, GAME].into(),
        });
        DRAG_FG.set(p.target.0 as isize);
        st.on_foreground_done(p.generation, true);
        assert!(st.pending_game_pointer.is_none());
        assert_eq!(st.session.is_none(), loss == 0);
        drop(st);
        assert_eq!(
            matches!(overlay.take_result(), Some((OverlayResult::Cancelled, _))),
            loss == 0
        );
        assert!(overlay.take_result().is_none());
    }
}

#[test]
fn a_switch_seen_only_at_repair_cancels_even_after_a_clean_show() {
    let mut overlay = pending_game_shows()(true);
    let route = Rc::new(Cell::new(None));
    let notified = Rc::clone(&route);
    overlay.set_on_activation_change(move |a| notified.set(Some(a)));
    let mut st = overlay.state.borrow_mut();
    let p = st.foreground_pending.clone().unwrap();
    let front = p.target.0 as isize;
    DRAG_FG.set(front);
    assert!(st.wants_hook_escape());
    st.on_foreground_done(p.generation, true);
    assert_eq!(route.take(), Some(Activation::Focused));
    assert!(!st.wants_hook_escape());
    st.focus_moved(front, true);
    assert!(st.session.as_ref().unwrap().had_focus);
    DRAG_FG.set(OTHER);
    st.repair_focus();
    DRAG_FG.set(front);
    assert!(st.session_restore_revoke.is_revoked());
    drop(st);
    assert!(matches!(
        overlay.take_result(),
        Some((OverlayResult::Cancelled, _))
    ));
}

#[test]
fn only_an_owned_hide_can_restore_over_a_null_foreground() {
    thread_local! {
        static RESTORE: Cell<Option<snip_win::RestoreForegroundRequest>> = const { Cell::new(None) };
    }
    let make = pending_game_shows();
    for (before, after, queued) in [
        (OURS, 0, true),
        (OURS, OURS, true),
        (0, 0, false),
        (OTHER, 0, false),
        (OURS, OTHER, false),
        (OURS, SNIP, false),
        (OURS, GAME, false),
    ] {
        let overlay = make(false);
        let mut st = overlay.state.borrow_mut();
        let p = st.foreground_pending.clone().unwrap();
        let front = p.target.0 as isize;
        DRAG_FG.set(front);
        st.on_foreground_done(p.generation, true);
        st.owns_window = |h| h == SNIP;
        st.restore_foreground_on_helper = |req| {
            assert!(RESTORE.replace(Some(req)).is_none());
            true
        };
        let resolve = |h| if h == OURS { front } else { h };
        DRAG_FG.set(resolve(before));
        thread_local! { static AFTER: Cell<isize> = const { Cell::new(0) }; }
        AFTER.set(resolve(after));
        st.foreground = || DRAG_FG.replace(AFTER.get());
        let start = Instant::now();
        st.close();
        let request = RESTORE.take();
        assert_eq!(request.is_some(), queued, "{before} to {after}");
        if let Some(req) = request {
            assert_eq!(req.target, GAME);
            let until = req.allow_none_until.unwrap();
            assert!(until >= start + Duration::from_millis(80));
            assert!(until <= Instant::now() + Duration::from_millis(80));
        }
    }
}

#[test]
fn uncertain_confirmation_keeps_escape_and_the_game_clip() {
    use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;
    let make = pending_game_shows();
    for first in [0, OURS] {
        let mut overlay = make(false);
        {
            let mut st = overlay.state.borrow_mut();
            let p = st.foreground_pending.clone().unwrap();
            DRAG_FG.set(if first == OURS {
                p.target.0 as isize
            } else {
                0
            });
            st.foreground = || DRAG_FG.replace(0);
            st.free_clip = || panic!("null confirmation released the clip");
            st.on_foreground_done(p.generation, true);
            assert!(st.foreground_pending.is_none());
            assert!(st.wants_hook_escape());
            assert!(st.guard_commit_result().is_none());
        }
        overlay.on_hook_key(hooked_key(VK_ESCAPE.0, NO_MODS));
        assert!(matches!(
            overlay.take_result(),
            Some((OverlayResult::Cancelled, _))
        ));
    }
    for escape in [false, true] {
        let overlay = make(false);
        DRAG_FG.set(OTHER);
        let mut st = overlay.state.borrow_mut();
        assert!(!st.guard_game_input(escape));
        assert!(st.session.is_none());
        assert!(st.session_restore_revoke.is_revoked());
    }
}

#[test]
fn timeout_and_worker_revocation_both_veto_a_late_success() {
    let make = pending_game_shows();
    for timeout in [true, false] {
        let mut overlay = make(false);
        let mut st = overlay.state.borrow_mut();
        let p = st.foreground_pending.clone().unwrap();
        st.on_down(at(200, 250));
        st.on_up(at(520, 500));
        if timeout {
            st.foreground_pending.as_mut().unwrap().since =
                Instant::now() - Duration::from_millis(500);
        } else {
            st.session_restore_revoke.revoke();
        }
        st.watch();
        assert!(st.session.is_none());
        DRAG_FG.set(p.target.0 as isize);
        st.restore_foreground_on_helper = |_| panic!("lost ownership");
        st.on_foreground_done(p.generation, true);
        drop(st);
        assert!(matches!(
            overlay.take_result(),
            Some((OverlayResult::Cancelled, _))
        ));
    }
}

#[test]
fn leaving_full_screen_on_the_same_window_ends_both_game_exceptions() {
    let overlay = pending_game_shows()(true);
    let mut st = overlay.state.borrow_mut();
    let p = st.foreground_pending.as_mut().unwrap();
    p.attempts = FOREGROUND_HELPER_MAX_ATTEMPTS;
    let generation = p.generation;
    st.on_foreground_done(generation, false);
    let s = st.session.as_mut().unwrap();
    s.full_screen_app = s.full_screen_game;
    assert!(s.full_screen_app.is_some());
    st.full_screen_check = || None;
    st.watch();
    let s = st.session.as_ref().unwrap();
    assert!(s.full_screen_game.is_none() && s.full_screen_app.is_none());
    assert_eq!(s.shown_over, GAME);
    assert!(s.restore_allowed);
}

#[test]
fn a_restore_reply_without_a_message_only_retries_after_clean_failure() {
    use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;
    let make = pending_game_shows();
    for (restored, saw, target) in [(true, GAME, 0), (false, GAME, GAME), (false, OTHER, 0)] {
        let overlay = make(false);
        let mut st = overlay.state.borrow_mut();
        let p = st.foreground_pending.clone().unwrap();
        let hwnd = p.target.0 as isize;
        DRAG_FG.set(hwnd);
        st.on_foreground_done(p.generation, true);
        st.session.as_mut().unwrap().animations = true;
        assert!(st.on_key(VK_ESCAPE.0, NO_MODS));
        let restore = st.exit_restore_pending.as_ref().unwrap().clone();
        st.on_restore_done(restore.generation + 1, true);
        assert_eq!(st.exit.as_ref().unwrap().session.shown_over, GAME);
        restore.reply.store(snip_win::RestoreReply {
            restored,
            observed: [hwnd, saw, hwnd].into(),
        });
        st.focus_moved(hwnd, true);
        assert_eq!(st.exit.as_ref().unwrap().session.shown_over, target);
        assert_eq!(st.session_restore_revoke.is_revoked(), saw == OTHER);
        st.on_restore_done(restore.generation, restored);
        assert_eq!(st.exit.as_ref().unwrap().session.shown_over, target);
    }
}
