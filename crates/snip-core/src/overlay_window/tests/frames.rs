//! Frames on hidden overlays: the dim's fade, the pointer-free picture, drags and Window mode.

use super::*;

#[test]
fn the_dim_fades_in_and_out_without_frames_of_ours() {
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 1280, 720), true);
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show(frozen, Vec::new(), Mode::Rectangle, true)
        .unwrap();
    // The picture and the marks once each: a picture surface before the windows would
    // show (it keeps it), the rest once they do.
    let shown = 2;
    assert_eq!(paints(&overlay), shown);
    assert!(matches!(stage(&overlay), Some(Stage::Entering { .. })));
    assert!(overlay.state.borrow().windows[0].fade.is_some());
    // The compositor fades the dim in: nothing asks for a frame, none is painted.
    assert!(overlay.frame_waits().is_none());
    turn(&mut overlay);
    assert_eq!(paints(&overlay), shown);
    // No selection yet: one band dims the whole monitor.
    assert_eq!(
        overlay.state.borrow().windows[0].stack.bands(),
        [Some(rect(0, 0, 1280, 720)), None, None, None]
    );

    // A drag during the fade: each of its frames paints the marks layer, in parts, and
    // moves the dim's bands.
    overlay.state.borrow_mut().on_down(at(100, 100));
    turn(&mut overlay);
    let pressed = paints(&overlay);
    overlay.state.borrow_mut().on_move(at(300, 200), true);
    turn(&mut overlay);
    let after_drag = paints(&overlay);
    assert_eq!(after_drag, pressed + 1);
    assert!(matches!(stage(&overlay), Some(Stage::Entering { .. })));
    {
        let state = overlay.state.borrow();
        let drag = state.session.as_ref().and_then(|s| s.drag.as_ref());
        let summary = drag.and_then(DragFrames::summary).unwrap();
        // Bands along the selection's edges and its label, not the monitor.
        assert!(summary.dirty_px_p95 < 1280 * 720 / 4, "{summary:?}");
    }
    {
        let state = overlay.state.borrow();
        let w = &state.windows[0];
        assert!(w.picture_shown && w.marks.presented.is_some());
        // The dim around the selection from (100, 100) to the pointer.
        assert_eq!(
            w.stack.bands(),
            [
                Some(rect(0, 0, 1280, 100)),
                Some(rect(0, 201, 1280, 720)),
                Some(rect(0, 100, 100, 201)),
                Some(rect(301, 100, 1280, 201)),
            ]
        );
    }

    // The fade ends by the timer: the dim is held at full opacity from then on.
    end_fades(&mut overlay);
    assert_eq!(stage(&overlay), Some(Stage::Settled));
    assert_eq!(paints(&overlay), after_drag);
    // A move of the drag paints the marks layer.
    overlay.state.borrow_mut().on_move(at(320, 220), true);
    turn(&mut overlay);
    assert_eq!(paints(&overlay), after_drag + 1);
    overlay.state.borrow_mut().on_up(at(320, 220));
    settle_frames(&mut overlay);

    // Closing: the marks layer keeps its last frame, marks and bars, and the compositor
    // fades it out with the dim, then the windows go, with no frame of ours.
    let before_exit = paints(&overlay);
    overlay.state.borrow_mut().finish_cancelled();
    assert!(overlay.take_result().is_some());
    assert!(overlay.is_fading());
    assert!(run_until(&mut overlay, Duration::from_millis(200), |o| {
        o.state.borrow().windows[0].fade.is_some()
    }));
    assert_eq!(paints(&overlay), before_exit);
    // The fade runs on, but needs nothing of the UI thread, so
    // the toast and the card may show over it (`App::next_waiting`).
    assert!(overlay.is_fading());
    assert!(!overlay.exit_needs_frames());
    assert!(overlay.frame_waits().is_none());
    end_fades(&mut overlay);
    assert!(!overlay.is_fading());
    assert_eq!(paints(&overlay), before_exit);
    assert!(!overlay.exit_needs_frames());
}

fn white(layout: &Layout) -> snip_geometry::Bitmap {
    let mut b = snip_geometry::Bitmap::new(layout.monitors()[0].bounds.size());
    b.bgra.fill(0xff);
    b
}

#[test]
fn the_overlay_opens_before_the_pointer_free_picture_and_swaps_it_in() {
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 640, 360), false);
    let mut frozen = grey_frozen(&mut overlay, &layout);
    // Late enough that the first frames are counted before it comes, on a slow runner too
    // (with 30 ms GitHub's once swapped it in before them).
    frozen
        .clean_later(0, Some(white(&layout)), Duration::from_secs(1))
        .unwrap();
    overlay
        .show(frozen, Vec::new(), Mode::Rectangle, false)
        .unwrap();
    settle_frames(&mut overlay);
    // Open at once, left out of captures while the worker captures the screen under it.
    assert!(overlay.state.borrow().capture_excluded);
    let shown = paints(&overlay);
    let swapped = |o: &Overlay| {
        let state = o.state.borrow();
        let frozen = state.session.as_ref().and_then(|s| s.frozen.as_ref());
        frozen.is_some_and(|f| !f.clean_pending())
    };
    assert!(
        !swapped(&overlay),
        "the picture came before the first frames were counted"
    );
    assert!(run_until(&mut overlay, Duration::from_secs(5), swapped));
    settle_frames(&mut overlay);
    let state = overlay.state.borrow();
    // Repainted with the new picture, and still left out of captures: never set back to
    // `WDA_NONE`, the windows are retired once hidden.
    assert!(state.paints > shown);
    assert!(state.capture_excluded);
    assert_eq!(affinity(state.windows[0].hwnd), WDA_EXCLUDEFROMCAPTURE.0);
    let frozen = state.session.as_ref().and_then(|s| s.frozen.as_ref());
    let note = frozen.map(|f| f.notes()[0].clean());
    assert!(matches!(note, Some(CleanPicture::Replaced(_))), "{note:?}");
}

/// The demo switch (`SNIP_DEMO_SHOW_CHROME=1`): the windows are never left out of captures,
/// so the overlay waits for the pointer-free picture before it shows, as where Windows
/// refuses the exclusion, and the picture is in at once.
#[test]
fn with_the_demo_switch_the_overlay_stays_capturable_and_waits_for_the_picture() {
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 640, 360), false);
    overlay.state.borrow_mut().show_chrome = true;
    let mut frozen = grey_frozen(&mut overlay, &layout);
    frozen
        .clean_later(0, Some(white(&layout)), Duration::from_millis(30))
        .unwrap();
    overlay
        .show(frozen, Vec::new(), Mode::Rectangle, false)
        .unwrap();
    settle_frames(&mut overlay);
    let state = overlay.state.borrow();
    assert!(!state.capture_excluded);
    assert_eq!(affinity(state.windows[0].hwnd), WDA_NONE.0);
    let frozen = state.session.as_ref().and_then(|s| s.frozen.as_ref());
    assert!(frozen.is_some_and(|f| !f.clean_pending()));
}

#[test]
fn a_still_drag_queues_one_read_for_its_exact_bounds_only() {
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 640, 360), true);
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show(frozen, Vec::new(), Mode::Rectangle, false)
        .unwrap();
    let mut state = overlay.state.borrow_mut();
    state.on_down(at(30, 100));
    state.on_move(at(130, 140), true);
    let s = state.session.as_mut().unwrap();
    let now = Instant::now();
    s.prepare_drag_read(now);
    s.prepare_drag_read(now + Duration::from_millis(8));
    assert!(matches!(s.drag_read, Some(DragRead::Still(..))));
    s.prepare_drag_read(now + Duration::from_millis(12));
    let expected = rect(30, 100, 131, 141);
    let mut read = s
        .drag_read
        .take()
        .unwrap()
        .for_region(&Region::Rect(expected))
        .unwrap();
    assert_eq!(read.wait().unwrap().bitmap.size, expected.size());
    // A failed attempt is not retried on every subsequent frame.
    s.drag_read = Some(DragRead::Tried(expected, None));
    s.prepare_drag_read(now + Duration::from_secs(1));
    assert!(matches!(s.drag_read, Some(DragRead::Tried(_, None))));
}

#[test]
fn a_plain_copy_is_already_reading_the_final_selection_when_the_fade_starts() {
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 640, 360), true);
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show(frozen, Vec::new(), Mode::Rectangle, false)
        .unwrap();
    overlay.state.borrow_mut().on_down(at(30, 100));
    overlay.state.borrow_mut().on_move(at(130, 140), true);
    {
        let mut state = overlay.state.borrow_mut();
        state.pointer_now = || Some(at(130, 140));
        state.catch_up_pointer();
        let session = state.session.as_mut().unwrap();
        assert!(matches!(session.drag_read, Some(DragRead::Still(..))));
        session.prepare_drag_read(Instant::now() + Duration::from_millis(12));
        assert!(matches!(
            session.drag_read,
            Some(DragRead::Tried(r, Some(_))) if r == rect(30, 100, 131, 141)
        ));
    }
    overlay.state.borrow_mut().on_up(at(229, 189));
    assert!(overlay.is_fading());
    let pending = |overlay: &Overlay| {
        let state = overlay.state.borrow();
        state.exit.as_ref().unwrap().session.copy_exit_pending
    };
    assert!(pending(&overlay));
    let (result, source) = overlay.take_delivery().unwrap();
    let expected = rect(30, 100, 230, 190);
    assert!(matches!(result, OverlayResult::Copy(Region::Rect(r), None) if r == expected));
    let mut read = source
        .read
        .expect("the exit overlaps the readback")
        .unwrap();
    assert!(overlay.finish_copy_exit());
    assert!(!overlay.finish_copy_exit());
    assert!(!pending(&overlay));
    settle_frames(&mut overlay);
    assert!(overlay.state.borrow().windows[0].fade.is_some());
    let picture = read.wait().unwrap();
    assert_eq!(picture.bitmap.size, expected.size());
    assert_eq!(picture.bitmap.pixel(0, 0), Some([0x80, 0x80, 0x80, 0xff]));
}

#[test]
fn a_capture_confirmed_before_the_pointer_free_picture_reads_that_picture() {
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 640, 360), false);
    let mut frozen = grey_frozen(&mut overlay, &layout);
    frozen
        .clean_later(0, Some(white(&layout)), Duration::from_millis(60))
        .unwrap();
    overlay
        .show(frozen, Vec::new(), Mode::FullScreen, false)
        .unwrap();
    // Enter at once, as with a fast Full screen capture.
    {
        let mut st = overlay.state.borrow_mut();
        let token = st.guard_commit_result().expect("focused desktop commit");
        st.finish_result(OverlayResult::Copy(region(), None), token);
    }
    let (_, source) = overlay.take_delivery().unwrap();
    assert!(source.read.is_none());
    let mut frozen = source.frozen;
    assert!(frozen.clean_pending());
    // What Core does before reading back (`App::deliver`).
    frozen.settle();
    let picture = snip_capture::read_region(&frozen, &region()).unwrap();
    assert_eq!(picture.pixel(0, 0), Some([0xff, 0xff, 0xff, 0xff]));
    // The windows hid, still left out of captures: retired, never set back.
    assert!(overlay.retired());
}

/// A window left out of captures for a pending pointer-free picture is never
/// set back to `WDA_NONE` (after an excluded window was hidden and set back, other
/// programs' pop-ups stopped opening). Once hidden it is retired: a capture before Core
/// makes it again still opens at once on it, and Core's rebuild destroys it and makes a
/// fresh, capturable one that the next capture opens on.
#[test]
fn a_window_left_out_for_the_pointer_free_picture_is_retired_not_set_back() {
    use windows::Win32::UI::WindowsAndMessaging::IsWindow;
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 640, 360), false);
    let mut frozen = grey_frozen(&mut overlay, &layout);
    frozen
        .clean_later(0, Some(white(&layout)), Duration::from_millis(200))
        .unwrap();
    overlay
        .show(frozen, Vec::new(), Mode::Rectangle, false)
        .unwrap();
    let old = overlay.state.borrow().windows[0].hwnd;
    assert_eq!(affinity(old), WDA_EXCLUDEFROMCAPTURE.0);
    // Closed before the picture came in.
    overlay.state.borrow_mut().close();
    end_fades(&mut overlay);
    assert!(!overlay.is_open() && !overlay.is_fading());
    assert!(overlay.retired());
    assert!(overlay.take_retired());
    assert!(!overlay.take_retired(), "noted once");
    assert_eq!(affinity(old), WDA_EXCLUDEFROMCAPTURE.0, "never set back");
    // A capture before the windows are made again opens on them as they are.
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show(frozen, Vec::new(), Mode::Rectangle, false)
        .unwrap();
    assert!(overlay.is_open());
    assert_eq!(overlay.state.borrow().windows[0].hwnd, old);
    overlay.state.borrow_mut().close();
    end_fades(&mut overlay);
    assert!(overlay.retired() && overlay.take_retired());
    assert_eq!(affinity(old), WDA_EXCLUDEFROMCAPTURE.0);
    // Core's renewal: the retired window is destroyed, a fresh one made.
    overlay.rebuild(&layout).unwrap();
    // SAFETY: a plain query; the handle is only compared.
    assert!(!unsafe { IsWindow(Some(old)) }.as_bool());
    let new = overlay.state.borrow().windows[0].hwnd;
    assert_ne!(new, old);
    assert_eq!(affinity(new), WDA_NONE.0);
    assert!(!overlay.retired());
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show(frozen, Vec::new(), Mode::Rectangle, false)
        .unwrap();
    assert!(overlay.is_open());
    assert_eq!(overlay.state.borrow().windows[0].hwnd, new);
    assert!(!overlay.state.borrow().capture_excluded);
    overlay.state.borrow_mut().close();
    end_fades(&mut overlay);
    assert!(!overlay.retired() && !overlay.take_retired());
}

#[test]
fn a_drag_presents_on_its_frames_only_with_the_pointer_where_it_is_then() {
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 1280, 720), false);
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show(frozen, Vec::new(), Mode::Rectangle, true)
        .unwrap();
    settle_frames(&mut overlay);
    overlay.state.borrow_mut().on_down(at(100, 100));
    turn(&mut overlay);
    assert!(overlay.state.borrow().frame_driven());
    still_showing_its_last_frame(&overlay);
    let pressed = paints(&overlay);
    let dragged = |o: &Overlay| {
        let state = o.state.borrow();
        state
            .session
            .as_ref()
            .and_then(|s| s.selection.dragging_rect())
    };
    // Moves change the selection at once and present nothing; the window waits for its
    // swap chain's signal.
    overlay.state.borrow_mut().on_move(at(300, 200), true);
    overlay.state.borrow_mut().on_move(at(320, 210), true);
    assert_eq!(paints(&overlay), pressed);
    assert_eq!(dragged(&overlay), Some(rect(100, 100, 321, 211)));
    assert_eq!(overlay.frame_waits(), Some(vec![pacer_signal(&overlay)]));
    // The frame shows the pointer where it is then, past the last move message.
    overlay.state.borrow_mut().pointer_now = || Some(Point { x: 340, y: 230 });
    turn(&mut overlay);
    assert_eq!(paints(&overlay), pressed + 1);
    assert_eq!(dragged(&overlay), Some(rect(100, 100, 341, 231)));
    // With the pointer still, nothing more is painted; the next frame signal still reads
    // the pointer while the drag is held.
    assert_eq!(overlay.frame_waits(), Some(vec![pacer_signal(&overlay)]));
    turn(&mut overlay);
    assert_eq!(paints(&overlay), pressed + 1);
    // The release ends the drag: the selection is made.
    overlay.state.borrow_mut().pointer_now = || None;
    overlay.state.borrow_mut().on_up(at(340, 230));
    settle_frames(&mut overlay);
    assert!(!overlay.state.borrow().frame_driven());
    assert!(paints(&overlay) > pressed + 1);
}

#[test]
fn during_a_drag_a_move_leaves_a_waiting_frame_signal_for_the_frame() {
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 1280, 720), false);
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show(frozen, Vec::new(), Mode::Rectangle, true)
        .unwrap();
    settle_frames(&mut overlay);
    overlay.state.borrow_mut().on_down(at(100, 100));
    turn(&mut overlay);
    // A frame of the drag, presented on its signal.
    still_showing_its_last_frame(&overlay);
    let h = pacer_signal(&overlay);
    overlay.state.borrow_mut().on_move(at(200, 150), true);
    let before = paints(&overlay);
    overlay.on_frame(Some(h));
    assert_eq!(paints(&overlay), before + 1);
    assert!(!overlay.state.borrow().windows[0].signal_taken);
    // The display takes it (a hidden window's frame is taken too): its signal waits,
    // not yet seen by the loop.
    std::thread::sleep(Duration::from_millis(200));
    // A move handled before the loop's wait looks: it presents nothing and leaves the
    // signal where it is.
    let drawn = paints(&overlay);
    overlay.state.borrow_mut().on_move(at(300, 200), true);
    assert_eq!(paints(&overlay), drawn);
    assert!(!overlay.state.borrow().windows[0].signal_taken);
    assert_eq!(overlay.frame_waits(), Some(vec![h]));
    // SAFETY: a live handle owned by the window's target; a zero timeout never blocks.
    // The loop's wait takes the signal the same way.
    assert_eq!(unsafe { WaitForSingleObject(h, 0) }, WAIT_OBJECT_0);
    // So the frame comes on that signal, in this refresh.
    overlay.on_frame(Some(h));
    assert_eq!(paints(&overlay), drawn + 1);
    // The next signal reads the pointer again.
    assert_eq!(overlay.frame_waits(), Some(vec![h]));
    overlay.state.borrow_mut().on_up(at(300, 200));
    settle_frames(&mut overlay);
}

#[test]
fn after_a_pause_in_a_drag_a_move_presents_at_once() {
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 1280, 720), false);
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show(frozen, Vec::new(), Mode::Rectangle, true)
        .unwrap();
    settle_frames(&mut overlay);
    overlay.state.borrow_mut().on_down(at(100, 100));
    overlay.state.borrow_mut().on_move(at(300, 200), true);
    turn(&mut overlay);
    // The pointer stands still: a frame signal comes and finds nothing to paint. It is
    // gone, and no other comes until a frame is presented: the pointer is read at the
    // compositor's frames meanwhile.
    let h = pacer_signal(&overlay);
    overlay.state.borrow_mut().windows[0].stale = true;
    let paused = paints(&overlay);
    overlay.on_frame(Some(h));
    assert_eq!(paints(&overlay), paused);
    assert!(overlay.state.borrow().windows[0].signal_taken);
    let clock: Vec<HANDLE> = snip_render::window::transient::request_frame()
        .into_iter()
        .collect();
    assert_eq!(overlay.frame_waits(), Some(clock));
    // The next move presents at once instead of waiting for a signal.
    overlay.state.borrow_mut().on_move(at(320, 210), true);
    assert_eq!(paints(&overlay), paused + 1);
    assert!(!overlay.state.borrow().windows[0].signal_taken);
    // And the one after waits for the signal again.
    overlay.state.borrow_mut().on_move(at(340, 220), true);
    assert_eq!(paints(&overlay), paused + 1);
    assert_eq!(overlay.frame_waits(), Some(vec![h]));
    overlay.state.borrow_mut().on_up(at(340, 220));
    settle_frames(&mut overlay);
}

/// Puts window 0's clock in variable refresh: a 240 Hz monitor whose refreshes come 9.4 ms
/// apart, as one real display did.
fn variable_refresh(overlay: &Overlay) {
    let mut state = overlay.state.borrow_mut();
    let clock = &mut state.windows[0].vblank;
    *clock = VblankClock::default();
    clock.set_rate(Some(240.0), 10_000_000);
    for k in 0..4 {
        clock.observe(Some(snip_render::SwapSample {
            present_count: k,
            present_refresh_count: 100 + k,
            sync_refresh_count: 100 + k,
            sync_qpc: 1_000_000 + i64::from(k) * 94_000,
        }));
    }
    assert!(clock.variable());
}

#[test]
fn on_a_variable_refresh_display_a_drag_s_move_presents_once_the_swap_chain_can_take_it() {
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 1280, 720), false);
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show(frozen, Vec::new(), Mode::Rectangle, true)
        .unwrap();
    settle_frames(&mut overlay);
    overlay.state.borrow_mut().on_down(at(100, 100));
    turn(&mut overlay);
    still_showing_its_last_frame(&overlay);
    let h = pacer_signal(&overlay);
    let dragged = |o: &Overlay| {
        let state = o.state.borrow();
        state.session.as_ref().unwrap().selection.dragging_rect()
    };
    // A fixed rate, as before: a frame of the drag on its signal; a move meanwhile presents
    // nothing and leaves the signal, once the display took the frame, for the loop.
    overlay.state.borrow_mut().on_move(at(200, 150), true);
    overlay.on_frame(Some(h));
    let drawn = paints(&overlay);
    overlay.state.borrow_mut().on_move(at(220, 160), true);
    assert_eq!(paints(&overlay), drawn);
    // SAFETY: a live handle owned by the window's target. The loop's wait takes it so.
    assert_eq!(unsafe { WaitForSingleObject(h, 5_000) }, WAIT_OBJECT_0);
    overlay.on_frame(Some(h));
    assert_eq!(paints(&overlay), drawn + 1);
    // Variable refresh: the moves no longer wait for the loop. Each asks the swap chain;
    // the first after the display took that frame (and a 240 Hz refresh after it) presents
    // at once, taking the signal. The time limit only ends a failing run.
    variable_refresh(&overlay);
    let signals = |o: &Overlay| o.state.borrow().windows[0].marks.target.signals_taken();
    let taken = signals(&overlay);
    let limit = Instant::now() + Duration::from_secs(5);
    let mut x = 240;
    while paints(&overlay) == drawn + 1 && Instant::now() < limit {
        x = if x == 240 { 241 } else { 240 };
        overlay.state.borrow_mut().on_move(at(x, 170), true);
        std::thread::yield_now();
    }
    assert_eq!(paints(&overlay), drawn + 2);
    assert_eq!(dragged(&overlay), Some(rect(100, 100, x + 1, 171)));
    assert!(signals(&overlay) > taken);
    {
        let state = overlay.state.borrow();
        assert!(!state.windows[0].signal_taken);
        let drag = state.session.as_ref().and_then(|s| s.drag.as_ref());
        let summary = drag.and_then(DragFrames::summary).unwrap();
        assert_eq!(summary.vrr_frames, 1);
    }
    overlay.state.borrow_mut().on_up(at(x, 170));
    settle_frames(&mut overlay);
}

fn whole_screen_window(bounds: Rect) -> Vec<WindowInfo> {
    vec![WindowInfo {
        id: 1,
        bounds,
        title: "pattern".to_owned(),
    }]
}

#[test]
fn a_click_without_movement_in_window_mode_delivers_at_once() {
    let bounds = rect(0, 0, 1280, 720);
    for (animations, frame_between) in [(false, false), (false, true), (true, false), (true, true)]
    {
        let (mut overlay, layout) = hidden_overlay(bounds, animations);
        let frozen = grey_frozen(&mut overlay, &layout);
        overlay
            .show(frozen, whole_screen_window(bounds), Mode::Window, false)
            .unwrap();
        settle_frames(&mut overlay);
        // The pointer is a pixel off the click (a late mouse move), and stays there.
        overlay.state.borrow_mut().pointer_now = || Some(Point { x: 101, y: 100 });
        overlay.state.borrow_mut().on_down(at(100, 100));
        // A press that drags nothing leaves the frames as they are at other times.
        assert!(!overlay.state.borrow().frame_driven());
        if frame_between {
            turn(&mut overlay);
        }
        overlay.state.borrow_mut().on_up(at(100, 100));
        // The release picks the window there and then, whatever the frames do.
        assert_eq!(
            copied(&mut overlay),
            Some(Region::Rect(bounds)),
            "animations {animations}, a frame between: {frame_between}"
        );
        assert!(!overlay.is_open());
        settle_frames(&mut overlay);
    }
}

#[test]
fn the_light_flies_with_the_line_and_a_click_mid_flight_takes_the_window_under_the_pointer() {
    let bounds = rect(0, 0, 1280, 720);
    let (mut overlay, layout) = hidden_overlay(bounds, true);
    let frozen = grey_frozen(&mut overlay, &layout);
    let (left, right) = (rect(0, 0, 640, 720), rect(640, 0, 1280, 720));
    let side_by_side = vec![
        WindowInfo {
            id: 1,
            bounds: left,
            title: "left".to_owned(),
        },
        WindowInfo {
            id: 2,
            bounds: right,
            title: "right".to_owned(),
        },
    ];
    overlay
        .show(frozen, side_by_side, Mode::Window, false)
        .unwrap();
    settle_frames(&mut overlay);
    POINTER.with(|p| p.set(Some(at(100, 100))));
    overlay.state.borrow_mut().pointer_now = test_pointer;
    overlay.state.borrow_mut().on_move(at(100, 100), false);
    settle_frames(&mut overlay);
    // The pointer crosses into the right window; one frame shows the change. The light
    // and the line set off together from the left window: in that frame the dim still
    // lies mostly right of it, on whole pixels.
    POINTER.with(|p| p.set(Some(at(900, 100))));
    overlay.state.borrow_mut().on_move(at(900, 100), false);
    overlay.state.borrow_mut().paint().unwrap();
    let bands = overlay.state.borrow().windows[0].stack.bands();
    let hole = (bands[2].map_or(0, |b| b.right), bands[3].map(|b| b.left));
    assert!(
        hole.0 < 640 && hole.1.is_some_and(|r| r < 1280),
        "{bands:?}"
    );
    // The frame loop flies them there: the light lands on the right window, the dim left
    // of it.
    settle_frames(&mut overlay);
    assert_eq!(
        overlay.state.borrow().windows[0].stack.bands(),
        [None, None, Some(left), None]
    );
    // Back to the left window, and a click before the light has got there takes the left
    // window, wherever the light and the line are.
    POINTER.with(|p| p.set(Some(at(100, 100))));
    overlay.state.borrow_mut().on_move(at(100, 100), false);
    overlay.state.borrow_mut().paint().unwrap();
    {
        let state = overlay.state.borrow();
        let s = state.session.as_ref().unwrap();
        // The light is still mid-flight from the right window to the left, with the line.
        let bands = state.windows[0].stack.bands();
        assert!(
            bands[2].is_some_and(|b| b.right > 0) && bands[3].is_some_and(|b| b.left < 1280),
            "{bands:?}"
        );
        let line = s.marks_motion.zone_line(Instant::now());
        assert!(line.is_some_and(|l| l.rect.left > 0), "{line:?}");
    }
    overlay.state.borrow_mut().on_down(at(100, 100));
    overlay.state.borrow_mut().on_up(at(100, 100));
    assert_eq!(copied(&mut overlay), Some(Region::Rect(left)));
    settle_frames(&mut overlay);
}

#[test]
fn a_highlight_change_is_counted_with_what_it_repainted() {
    let bounds = rect(0, 0, 1280, 720);
    let (mut overlay, layout) = hidden_overlay(bounds, false);
    let frozen = grey_frozen(&mut overlay, &layout);
    let side_by_side = vec![
        WindowInfo {
            id: 1,
            bounds: rect(0, 0, 640, 720),
            title: "left".to_owned(),
        },
        WindowInfo {
            id: 2,
            bounds: rect(640, 0, 1280, 720),
            title: "right".to_owned(),
        },
    ];
    overlay
        .show(frozen, side_by_side, Mode::Window, false)
        .unwrap();
    settle_frames(&mut overlay);
    for p in [at(100, 100), at(900, 100), at(100, 100)] {
        overlay.state.borrow_mut().on_move(p, false);
        settle_frames(&mut overlay);
    }
    let state = overlay.state.borrow();
    let s = state.session.as_ref().unwrap();
    let summary = s.highlight.summary().unwrap();
    assert!(summary.pacing.frames >= 1, "{summary:?}");
    // One window goes dim and the other bright, which the compositor's bands do: the
    // frames repaint the outlines' strips (and the bar's acrylic, over the hole), never
    // the whole monitor.
    assert!(summary.dirty_px_p95 < 1280 * 720 / 2, "{summary:?}");
    assert_eq!(s.highlight_whole, 0);
    // The bands follow the highlight: around the left window, where the pointer is.
    assert_eq!(
        state.windows[0].stack.bands(),
        [None, None, None, Some(rect(640, 0, 1280, 720))]
    );
}

thread_local! {
    /// Where [`test_pointer`] says the pointer is, per test thread.
    static POINTER: Cell<Option<Point>> = const { Cell::new(None) };
}

fn test_pointer() -> Option<Point> {
    POINTER.with(Cell::get)
}

fn hovered(overlay: &Overlay) -> Option<u64> {
    let state = overlay.state.borrow();
    let s = state.session.as_ref()?;
    s.selection.hover_window().map(|w| w.id)
}

/// Turns of the loop until no window waits for a frame (the pointer watch may still
/// run).
fn settle_windows(overlay: &mut Overlay) {
    run_until(overlay, Duration::from_millis(300), |o| {
        !o.state.borrow().windows.iter().any(|w| w.stale)
    });
}

#[test]
fn window_mode_follows_the_pointer_on_the_compositor_clock_while_it_moves() {
    let bounds = rect(0, 0, 1280, 720);
    let (mut overlay, layout) = hidden_overlay(bounds, false);
    let frozen = grey_frozen(&mut overlay, &layout);
    let side_by_side = vec![
        WindowInfo {
            id: 1,
            bounds: rect(0, 0, 640, 720),
            title: "left".to_owned(),
        },
        WindowInfo {
            id: 2,
            bounds: rect(640, 0, 1280, 720),
            title: "right".to_owned(),
        },
    ];
    overlay
        .show(frozen, side_by_side, Mode::Window, false)
        .unwrap();
    settle_frames(&mut overlay);
    POINTER.with(|p| p.set(Some(at(100, 100))));
    overlay.state.borrow_mut().pointer_now = test_pointer;
    // The first move message of a crossing changes the highlight at once, and starts
    // watching the pointer on the compositor's clock.
    overlay.state.borrow_mut().on_move(at(100, 100), false);
    assert_eq!(hovered(&overlay), Some(1));
    let clock = snip_render::window::transient::FrameClock::get().map(|c| c.handle());
    let waits = overlay.frame_waits().unwrap();
    assert!(clock.is_none_or(|c| waits.contains(&c)), "{waits:?}");
    settle_windows(&mut overlay);
    // The pointer crosses to the right window before its move message: the clock's
    // next frame shows it.
    POINTER.with(|p| p.set(Some(at(900, 100))));
    overlay.on_frame(clock);
    assert_eq!(hovered(&overlay), Some(2));
    settle_windows(&mut overlay);
    // The late message of an earlier position does not bring the left one back.
    overlay.state.borrow_mut().on_move(at(600, 100), false);
    assert_eq!(hovered(&overlay), Some(2));
    settle_windows(&mut overlay);
    // Frames with the pointer still paint nothing.
    let still = paints(&overlay);
    for _ in 0..3 {
        overlay.on_frame(clock);
    }
    assert_eq!(paints(&overlay), still);
    {
        let state = overlay.state.borrow();
        let t = state.session.as_ref().unwrap().highlight_timing.summary();
        assert_eq!((t.by_clock, t.by_message), (1, 1), "{t:?}");
        assert_eq!(t.at_once + t.deferred, 2, "{t:?}");
    }
    // Still for a while: the watch ends, and nothing more wakes the loop.
    std::thread::sleep(crate::pointer_watch::STILL_FOR);
    overlay.on_frame(clock);
    assert!(overlay.frame_waits().is_none());
    assert_eq!(paints(&overlay), still);
    // A press stops the watch: Window mode's press drags nothing.
    overlay.state.borrow_mut().on_move(at(910, 100), false);
    assert!(overlay.frame_waits().is_some());
    overlay.state.borrow_mut().on_down(at(910, 100));
    assert!(!overlay.state.borrow().watching());
}

/// A pointer that moves as the overlay opens is watched from the show, before any move
/// message: the activation's handler reads it before its own work and shows the window it
/// went to.
#[test]
fn the_entrance_follows_the_pointer_from_the_show() {
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 1280, 720), true);
    let frozen = grey_frozen(&mut overlay, &layout);
    let side_by_side = vec![
        WindowInfo {
            id: 1,
            bounds: rect(0, 0, 640, 720),
            title: "left".to_owned(),
        },
        WindowInfo {
            id: 2,
            bounds: rect(640, 0, 1280, 720),
            title: "right".to_owned(),
        },
    ];
    POINTER.with(|p| p.set(Some(at(100, 100))));
    overlay.state.borrow_mut().pointer_now = test_pointer;
    overlay
        .show(frozen, side_by_side, Mode::Window, false)
        .unwrap();
    assert!(matches!(stage(&overlay), Some(Stage::Entering { .. })));
    assert_eq!(hovered(&overlay), Some(1));
    {
        let state = overlay.state.borrow();
        assert!(state.watching());
        // Begun where the pointer was: no hover frame is late latched for it.
        assert!(!state.hover_latches());
    }
    // The pointer crosses to the right window; its move message is not in yet.
    POINTER.with(|p| p.set(Some(at(900, 100))));
    overlay.state.borrow_mut().entrance_pointer_first();
    assert_eq!(hovered(&overlay), Some(2));
}

#[test]
fn a_held_drag_gets_a_frame_per_signal_with_the_pointer_read_then() {
    // Under load the move messages come late, the frames don't.
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 1280, 720), false);
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show(frozen, Vec::new(), Mode::Rectangle, true)
        .unwrap();
    settle_frames(&mut overlay);
    POINTER.with(|p| p.set(Some(at(400, 300))));
    overlay.state.borrow_mut().pointer_now = test_pointer;
    overlay.state.borrow_mut().on_down(at(200, 200));
    overlay.state.borrow_mut().on_move(at(400, 300), true);
    settle_windows(&mut overlay);
    let dragged = |o: &Overlay| {
        let state = o.state.borrow();
        state.session.as_ref().unwrap().selection.dragging_rect()
    };
    assert_eq!(dragged(&overlay), Some(rect(200, 200, 401, 301)));
    // No message since: each frame signal still reads the pointer, and a frame shows it.
    let frame = |o: &mut Overlay| {
        let waits = o
            .frame_waits()
            .expect("a held drag waits for the next frame");
        o.on_frame(waits.first().copied());
    };
    for (i, x) in [500, 600].into_iter().enumerate() {
        let painted = paints(&overlay);
        POINTER.with(|p| p.set(Some(at(x, 350))));
        frame(&mut overlay);
        assert_eq!(
            dragged(&overlay),
            Some(rect(200, 200, x + 1, 351)),
            "frame {i}"
        );
        assert_eq!(paints(&overlay), painted + 1, "frame {i}");
    }
    // The pointer still: nothing is presented, not even a keep-alive pixel (that kept the
    // display no faster on a variable rate and cost latency): the signal taken
    // stays taken.
    let painted = paints(&overlay);
    let px = overlay.state.borrow().marks_px;
    for _ in 0..3 {
        frame(&mut overlay);
    }
    assert_eq!(paints(&overlay), painted);
    let state = overlay.state.borrow();
    assert_eq!(state.marks_px, px);
    assert!(state.windows[0].signal_taken);
    drop(state);
    // The button up: nothing more wakes the loop.
    overlay.state.borrow_mut().on_up(at(600, 350));
    settle_frames(&mut overlay);
    assert!(overlay.frame_waits().is_none());
}

#[test]
fn only_a_drag_s_frame_signal_paints_before_the_messages() {
    assert!(paints_first(true, true));
    // A timeout or messages alone, or no drag: the messages go first, as before.
    assert!(!paints_first(false, true));
    assert!(!paints_first(true, false));
    assert!(!paints_first(false, false));
}

#[test]
fn full_screen_with_quick_markup_copies_on_enter_at_once() {
    let bounds = rect(0, 0, 1280, 720);
    let (mut overlay, layout) = hidden_overlay(bounds, true);
    let frozen = grey_frozen(&mut overlay, &layout);
    // Full screen mode selects the monitor under the pointer when the overlay shows.
    overlay.state.borrow_mut().pointer_now = || Some(Point { x: 640, y: 360 });
    overlay
        .show(frozen, Vec::new(), Mode::FullScreen, true)
        .unwrap();
    settle_frames(&mut overlay);
    assert!(overlay.state.borrow_mut().on_key(VK_RETURN.0, NO_MODS));
    assert_eq!(copied(&mut overlay), Some(Region::Rect(bounds)));
}

#[test]
fn hover_latches_only_while_highlight_target_matches_shown() {
    let bounds = rect(0, 0, 1280, 720);
    let (mut overlay, layout) = hidden_overlay(bounds, true);
    let frozen = grey_frozen(&mut overlay, &layout);
    let windows = vec![
        WindowInfo {
            id: 1,
            bounds: rect(0, 0, 480, 720),
            title: "left".to_owned(),
        },
        WindowInfo {
            id: 2,
            bounds: rect(480, 0, 960, 720),
            title: "middle".to_owned(),
        },
    ];
    overlay.show(frozen, windows, Mode::Window, true).unwrap();
    POINTER.with(|p| p.set(Some(at(100, 100))));
    overlay.state.borrow_mut().pointer_now = test_pointer;
    overlay.state.borrow_mut().on_move(at(100, 100), false);
    overlay.state.borrow_mut().paint().unwrap();
    overlay.state.borrow_mut().hover_watch = Some(leaving_watch());
    // Not while the dim rises: frames then go at their signal.
    assert!(!overlay.state.borrow().hover_latches());
    end_fades(&mut overlay);
    {
        let state = overlay.state.borrow();
        let s = state.session.as_ref().unwrap();
        assert_eq!(s.highlight_shown, Some(Some(rect(0, 0, 480, 720))));
        assert!(state.hover_latches());
        assert!(state.latch_active());
        assert_eq!(state.latch_margin(), Some(HOVER_LATCH_MARGIN));
    }
    // Switching hover target to another window (before it paints) disables hover latching
    // so the new highlight paints immediately on the next frame signal.
    {
        let mut state = overlay.state.borrow_mut();
        let s = state.session.as_mut().unwrap();
        let _ = s.selection.on_pointer(Pointer::Move(at(600, 100)));
        assert_eq!(s.selection.hover_window().map(|w| w.id), Some(2));
        assert_eq!(s.highlight_shown, Some(Some(rect(0, 0, 480, 720))));
        assert!(!state.hover_latches());
        assert!(!state.latch_active());
        assert!(state.latch_margin().is_none());
    }
    // Moving off all windows onto uncovered space also disables hover latching until painted.
    {
        let mut state = overlay.state.borrow_mut();
        {
            let s = state.session.as_mut().unwrap();
            let _ = s.selection.on_pointer(Pointer::Move(at(1100, 100)));
            assert_eq!(s.selection.hover_window().map(|w| w.id), None);
        }
        assert!(!state.hover_latches());
        assert!(!state.latch_active());
        // Move back to window 2 and paint: hover latching resumes for its spring ticks.
        let s = state.session.as_mut().unwrap();
        let _ = s.selection.on_pointer(Pointer::Move(at(600, 100)));
    }
    overlay.state.borrow_mut().paint().unwrap();
    {
        let state = overlay.state.borrow();
        let s = state.session.as_ref().unwrap();
        assert_eq!(s.highlight_shown, Some(Some(rect(480, 0, 960, 720))));
        assert!(state.hover_latches());
        assert!(state.latch_active());
    }
}

/// A frame of the highlight's flight is held for the late latch only while the pointer, at
/// its speed, may leave the lit window before the refresh after next: the frame that may
/// show the new target.
#[test]
fn hover_latch_holds_only_frames_the_pointer_may_change_the_target_before() {
    use crate::pointer_watch::PointerWatch;
    let bounds = rect(0, 0, 1280, 720);
    let (mut overlay, layout) = hidden_overlay(bounds, true);
    let frozen = grey_frozen(&mut overlay, &layout);
    let windows = vec![
        WindowInfo {
            id: 1,
            bounds: rect(0, 0, 480, 720),
            title: "left".to_owned(),
        },
        WindowInfo {
            id: 2,
            bounds: rect(480, 0, 960, 720),
            title: "middle".to_owned(),
        },
    ];
    overlay.show(frozen, windows, Mode::Window, true).unwrap();
    POINTER.with(|p| p.set(Some(at(100, 100))));
    overlay.state.borrow_mut().pointer_now = test_pointer;
    overlay.state.borrow_mut().on_move(at(100, 100), false);
    overlay.state.borrow_mut().paint().unwrap();
    end_fades(&mut overlay);
    let mut state = overlay.state.borrow_mut();
    let shown = state.session.as_ref().unwrap().highlight_shown;
    assert_eq!(shown, Some(Some(rect(0, 0, 480, 720))));
    // The pointer heads for the window's right edge at 4000 px a second, 40 px from it.
    let t0 = Instant::now();
    let mut fast = PointerWatch::new(at(400, 100), t0);
    fast.message(at(440, 100), t0 + Duration::from_millis(10));
    // At 500 px a second it stays in the window for the next refreshes.
    let mut slow = PointerWatch::new(at(400, 100), t0);
    slow.message(at(405, 100), t0 + Duration::from_millis(10));
    let latches = |state: &mut State, watch: PointerWatch| {
        state.hover_watch = Some(watch);
        state.latch_margin() == Some(HOVER_LATCH_MARGIN)
    };
    assert!(latches(&mut state, fast));
    assert!(!latches(&mut state, slow));
    assert!(!state.latch_active());
}

/// A bar's blend (a button the pointer crosses) shows time, not the pointer: while one
/// runs, no frame is held for the hover latch.
#[test]
fn hover_latch_holds_no_frame_while_the_bars_animate() {
    let bounds = rect(0, 0, 1280, 720);
    let (mut overlay, layout) = hidden_overlay(bounds, true);
    let frozen = grey_frozen(&mut overlay, &layout);
    let windows = vec![WindowInfo {
        id: 1,
        bounds: rect(0, 0, 480, 720),
        title: "left".to_owned(),
    }];
    overlay.show(frozen, windows, Mode::Window, true).unwrap();
    POINTER.with(|p| p.set(Some(at(100, 100))));
    overlay.state.borrow_mut().pointer_now = test_pointer;
    overlay.state.borrow_mut().on_move(at(100, 100), false);
    overlay.state.borrow_mut().paint().unwrap();
    end_fades(&mut overlay);
    let mut state = overlay.state.borrow_mut();
    state.hover_watch = Some(leaving_watch());
    assert!(state.hover_latches());
    {
        let s = state.session.as_mut().unwrap();
        let now = Instant::now();
        s.motion.update(&s.bar, None, now);
        s.bar.controls[0].state = ControlState::Hovered;
        s.motion.update(&s.bar, None, now);
        assert!(s.motion.running(now));
    }
    assert!(!state.hover_latches());
    assert!(state.latch_margin().is_none());
}

/// A pointer watch that leaves any window of these tests within [`HOVER_AHEAD`]: at 1000 px
/// going right at 100 000 px a second. Its speed span starts ahead of the clock, so later
/// moves keep that speed.
fn leaving_watch() -> crate::pointer_watch::PointerWatch {
    let t0 = Instant::now();
    let mut watch = crate::pointer_watch::PointerWatch::new(at(0, 100), t0);
    watch.message(at(1000, 100), t0 + Duration::from_millis(10));
    watch
}

#[test]
fn highlight_change_releases_armed_hover_latch_and_paints_immediately() {
    let bounds = rect(0, 0, 1280, 720);
    let (mut overlay, layout) = hidden_overlay(bounds, true);
    let frozen = grey_frozen(&mut overlay, &layout);
    let side_by_side = vec![
        WindowInfo {
            id: 1,
            bounds: rect(0, 0, 640, 720),
            title: "left".to_owned(),
        },
        WindowInfo {
            id: 2,
            bounds: rect(640, 0, 1280, 720),
            title: "right".to_owned(),
        },
    ];
    overlay
        .show(frozen, side_by_side, Mode::Window, true)
        .unwrap();
    POINTER.with(|p| p.set(Some(at(100, 100))));
    overlay.state.borrow_mut().pointer_now = test_pointer;
    overlay.state.borrow_mut().on_move(at(100, 100), false);
    overlay.state.borrow_mut().paint().unwrap();
    end_fades(&mut overlay);
    overlay.state.borrow_mut().hover_watch = Some(leaving_watch());
    // Arm an active hover latch on window 0, as `on_frame` does when a frame signal arrives
    // during an ongoing hover-spring animation on the same window.
    {
        let mut state = overlay.state.borrow_mut();
        assert!(state.hover_latches());
        state.latch.timer = LatchTimer::new();
        let w = &mut state.windows[0];
        w.signal_taken = true;
        w.stale = true;
        w.latch = Some(Latch {
            at: Instant::now() + Duration::from_secs(1),
            due: false,
            kind: LatchKind::Hover,
        });
        state.arm_latch_timer();
    }
    // A redraw while the highlight target is unchanged stays held behind the armed latch.
    let before = paints(&overlay);
    std::thread::sleep(Duration::from_millis(2));
    overlay.state.borrow_mut().redraw();
    assert_eq!(paints(&overlay), before);
    assert!(overlay.state.borrow().windows[0].latch.is_some());
    assert!(overlay.state.borrow().windows[0].signal_taken);
    // Moving onto a different window immediately releases the armed latch, shows at once
    // and clears `w.latch`. The windows reach under the capture bar, whose acrylic holds the
    // light where it was while it flies: the line and the light commit, nothing is
    // presented, and the display can still take a frame.
    let timing_before = overlay
        .state
        .borrow()
        .session
        .as_ref()
        .unwrap()
        .highlight_timing
        .summary();
    POINTER.with(|p| p.set(Some(at(900, 100))));
    overlay.state.borrow_mut().on_move(at(900, 100), false);
    assert_eq!(paints(&overlay), before);
    let state = overlay.state.borrow();
    let w = &state.windows[0];
    assert!(w.latch.is_none());
    assert!(w.signal_taken);
    let s = state.session.as_ref().unwrap();
    assert_eq!(s.highlight_shown, Some(Some(rect(640, 0, 1280, 720))));
    let timing_after = s.highlight_timing.summary();
    assert_eq!(timing_after.at_once, timing_before.at_once + 1);
    assert_eq!(timing_after.deferred, timing_before.deferred);
    assert!(state.hover_latches());
}

/// The light comes in and goes with the line's fade on the compositor:
/// the move that shows a new highlight commits it in its own call, as with the switch off,
/// the dim's hole open under a cover the compositor fades; the move that shows none keeps
/// the hole open under the cover until the fade's end closes it.
#[test]
fn the_light_fades_with_the_line_from_the_change_s_own_frame() {
    let bounds = rect(0, 0, 1280, 720);
    let window = rect(200, 100, 600, 400);
    for fade in [true, false] {
        let (mut overlay, layout) = hidden_overlay(bounds, true);
        let frozen = grey_frozen(&mut overlay, &layout);
        let one = vec![WindowInfo {
            id: 1,
            bounds: window,
            title: "one".to_owned(),
        }];
        overlay.show(frozen, one, Mode::Window, false).unwrap();
        settle_frames(&mut overlay);
        end_fades(&mut overlay);
        {
            let mut state = overlay.state.borrow_mut();
            state.pointer_now = test_pointer;
            state
                .session
                .as_mut()
                .unwrap()
                .marks_motion
                .set_light_fade(fade);
        }
        POINTER.with(|p| p.set(Some(at(900, 600))));
        overlay.state.borrow_mut().on_move(at(900, 600), false);
        settle_frames(&mut overlay);
        let cover = |o: &Overlay| o.state.borrow().windows[0].stack.light_cover();
        let bands = |o: &Overlay| o.state.borrow().windows[0].stack.bands();
        let open = [
            Some(rect(0, 0, 1280, 100)),
            Some(rect(0, 400, 1280, 720)),
            Some(rect(0, 100, 200, 400)),
            Some(rect(600, 100, 1280, 400)),
        ];
        let closed = [Some(bounds), None, None, None];
        assert_eq!(bands(&overlay), closed);
        // In: the move's own call shows the change, as with the switch off: the hole open
        // and the cover over it, in the commit of its frame.
        POINTER.with(|p| p.set(Some(at(300, 200))));
        overlay.state.borrow_mut().on_move(at(300, 200), false);
        assert_eq!(bands(&overlay), open, "fade {fade}");
        assert_eq!(cover(&overlay), fade.then_some(window));
        settle_frames(&mut overlay);
        // Out: the hole stays open under the cover while it fades, then the dim closes.
        POINTER.with(|p| p.set(Some(at(900, 600))));
        overlay.state.borrow_mut().on_move(at(900, 600), false);
        let expect = if fade { open } else { closed };
        assert_eq!(bands(&overlay), expect, "fade {fade}");
        assert_eq!(cover(&overlay), fade.then_some(window));
        settle_frames(&mut overlay);
        assert_eq!(bands(&overlay), closed, "fade {fade}");
        assert_eq!(cover(&overlay), None);
    }
}

/// The marks' frames at 240 Hz: one at each compositor frame turn, and a crossing into
/// another window painted at once between two of them. Every turn samples a moment of its
/// own, a refresh after the one before; the crossing's frame takes the place of the turn's
/// frame, still to be composed, and samples its moment. Before 2026-12-12 it sampled a
/// refresh further, which left the next turn nothing new to show.
#[test]
fn a_crossing_between_two_frames_leaves_no_frame_without_a_step() {
    let lead = Duration::from_micros(4_167);
    let t0 = Instant::now();
    // A frame at a compositor frame turn: one refresh ahead.
    let (_, first) = marks_times(t0, None, lead);
    assert_eq!(first, t0 + lead);
    // The pointer crosses 3 ms later, in the same turn: the same moment, the change set
    // off a refresh before it, from what the screen shows.
    let crossing = t0 + Duration::from_millis(3);
    let (set_off, sampled) = marks_times(crossing, Some((first, true)), lead);
    assert_eq!((set_off, sampled), (t0, first));
    // The next turn: a full refresh on, also when it comes a little early.
    for next in [
        t0 + lead - Duration::from_micros(50),
        t0 + lead + Duration::from_micros(30),
    ] {
        let (_, after) = marks_times(next, Some((sampled, false)), lead);
        assert_eq!(after, next + lead);
    }
    // A crossing with nothing in flight (the last frame long shown, in this turn or not)
    // moves a refresh ahead at once.
    let later = t0 + Duration::from_millis(300);
    for same in [true, false] {
        assert_eq!(
            marks_times(later, Some((first, same)), lead),
            (later, later + lead)
        );
    }
}

/// Window mode, two windows well below the capture bar: a crossing from one to the other
/// changes nothing the marks layer paints (the light under the bar's acrylic stays as it
/// is), so while the marks layer's display has not taken its last frame yet, the line and
/// the light's bands still go to the new window at once, with nothing presented. Before
/// 2026-12-12 they waited for that layer's frame signal, a refresh late.
#[test]
fn a_crossing_that_changes_no_marks_moves_the_line_without_their_signal() {
    let bounds = rect(0, 0, 1280, 720);
    let (mut overlay, layout) = hidden_overlay(bounds, false);
    let frozen = grey_frozen(&mut overlay, &layout);
    let below_the_bar = vec![
        WindowInfo {
            id: 1,
            bounds: rect(40, 400, 600, 700),
            title: "left".to_owned(),
        },
        WindowInfo {
            id: 2,
            bounds: rect(680, 400, 1240, 700),
            title: "right".to_owned(),
        },
    ];
    overlay
        .show(frozen, below_the_bar, Mode::Window, false)
        .unwrap();
    settle_frames(&mut overlay);
    overlay.state.borrow_mut().on_move(at(300, 550), false);
    assert_eq!(hovered(&overlay), Some(1));
    settle_windows(&mut overlay);
    let placed = overlay.state.borrow().windows[0].line.placed();
    let bands = overlay.state.borrow().windows[0].stack.bands();
    let before = paints(&overlay);
    still_showing_its_last_frame(&overlay);
    overlay.state.borrow_mut().on_move(at(900, 550), false);
    assert_eq!(hovered(&overlay), Some(2));
    let state = overlay.state.borrow();
    let w = &state.windows[0];
    assert_eq!(state.paints, before, "the marks layer presented");
    assert_ne!(
        w.line.placed(),
        placed,
        "the line waited for the marks layer"
    );
    assert_ne!(
        w.stack.bands(),
        bands,
        "the light waited for the marks layer"
    );
    // Whether the frame signal is still left is not asserted: the hidden overlay's window
    // is a real one, and the display may hand it a new signal between the drain above and
    // the move (seen under the full parallel test run), which the frame then rightly takes.
}

/// Window mode, two windows side by side under the capture bar: while the light flies from
/// one to the other, the bar's acrylic keeps showing it where it was and the marks layer
/// presents nothing; once it lands, one frame brings the acrylic up to date. Before
/// 2026-12-12 every frame of the flight repainted the acrylic, so a crossing right after
/// found a frame queued and showed a refresh late (`cargo xtask smooth`, window sweep fast).
#[test]
fn a_flight_under_a_bar_repaints_its_acrylic_once_when_it_lands() {
    let bounds = rect(0, 0, 1280, 720);
    let (mut overlay, layout) = hidden_overlay(bounds, true);
    let frozen = grey_frozen(&mut overlay, &layout);
    let side_by_side = vec![
        WindowInfo {
            id: 1,
            bounds: rect(0, 0, 640, 720),
            title: "left".to_owned(),
        },
        WindowInfo {
            id: 2,
            bounds: rect(640, 0, 1280, 720),
            title: "right".to_owned(),
        },
    ];
    overlay
        .show(frozen, side_by_side, Mode::Window, false)
        .unwrap();
    settle_frames(&mut overlay);
    overlay.state.borrow_mut().on_move(at(100, 400), false);
    assert_eq!(hovered(&overlay), Some(1));
    settle_windows(&mut overlay);
    let before = paints(&overlay);
    overlay.state.borrow_mut().on_move(at(1100, 400), false);
    assert_eq!(hovered(&overlay), Some(2));
    // The flight's frames: the line and the light move, the marks layer does not.
    let mut steps = 0;
    let mut last = overlay.state.borrow().windows[0].line.placed();
    let end = Instant::now() + Duration::from_secs(1);
    while overlay.state.borrow().windows[0].stale && Instant::now() < end {
        turn(&mut overlay);
        let placed = overlay.state.borrow().windows[0].line.placed();
        if placed != last {
            steps += 1;
        }
        last = placed;
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(steps > 5, "the line flew in {steps} steps");
    assert_eq!(
        paints(&overlay),
        before + 1,
        "one frame of the marks, once it landed"
    );
}

#[test]
fn zone_line_flight_waits_on_compositor_clock_not_marks_swap_chain() {
    let bounds = rect(0, 0, 1280, 720);
    let (mut overlay, layout) = hidden_overlay(bounds, true);
    let frozen = grey_frozen(&mut overlay, &layout);
    let below_the_bar = vec![
        WindowInfo {
            id: 1,
            bounds: rect(40, 400, 600, 700),
            title: "left".to_owned(),
        },
        WindowInfo {
            id: 2,
            bounds: rect(680, 400, 1240, 700),
            title: "right".to_owned(),
        },
    ];
    overlay
        .show(frozen, below_the_bar, Mode::Window, false)
        .unwrap();
    settle_frames(&mut overlay);
    overlay.state.borrow_mut().on_move(at(300, 550), false);
    settle_windows(&mut overlay);
    still_showing_its_last_frame(&overlay);
    let swap_waitable = overlay.state.borrow().windows[0]
        .pacer()
        .frame_waitable()
        .expect("marks target is paced");

    // Start a zone-line flight: frame 1 bypasses the marks swap chain and keeps
    // `marks_waiting == false`, so `frame_waits` paces on the compositor clock alone.
    overlay.state.borrow_mut().on_move(at(900, 550), false);
    {
        let s = overlay.state.borrow();
        let w = &s.windows[0];
        assert!(w.stale, "zone line flight must request frames");
        assert!(
            !w.marks_waiting,
            "pure DComp zone-line flight must not wait on marks swap chain"
        );
    }
    let waits = overlay.frame_waits().expect("flight wants frame waits");
    assert!(
        !waits.contains(&swap_waitable),
        "DComp-only flight must not include the marks swap chain waitable handle"
    );

    // Moving onto a capture bar button starts a bar blend: now marks DOES need frames,
    // so `frame_waits` includes the marks swap chain waitable handle again.
    let btn = {
        let s = overlay.state.borrow();
        let c = s.session.as_ref().unwrap().bar.controls[0].rect;
        at((c.left + c.right) / 2, (c.top + c.bottom) / 2)
    };
    overlay.state.borrow_mut().on_move(btn, false);
    assert!(overlay.state.borrow().windows[0].marks_waiting);
    overlay.state.borrow_mut().windows[0].signal_taken = false;
    let waits = overlay.frame_waits().expect("bar blend wants frame waits");
    assert!(
        waits.contains(&swap_waitable),
        "bar animation must wait on the marks swap chain handle"
    );
}

const CONTROLLED_HZ: f64 = 60.0;
const CONTROLLED_PERIOD: Duration = Duration::from_nanos(16_666_667);

/// A deterministic 60 Hz compositor clock with a full refresh of headroom before the next
/// composition deadline, independent of the host display's refresh rate or wake phase.
fn controlled_compositor_clock() -> Option<CompositorClock> {
    Some(CompositorClock {
        next: Instant::now() + CONTROLLED_PERIOD,
        period: CONTROLLED_PERIOD,
    })
}

/// The compositor frame-clock handle recognised by `transient::is_frame`, without requesting
/// or waiting on a real compositor tick.
fn compositor_clock_signal() -> HANDLE {
    snip_render::window::transient::FrameClock::get()
        .map(snip_render::window::transient::FrameClock::handle)
        .unwrap_or(HANDLE(std::ptr::without_provenance_mut(usize::MAX)))
}

/// A pointer watch moving from `from` to `to` over 10 ms, anchored ahead of wall-clock time
/// so `STILL_FOR` cannot expire under load between test steps.
fn approaching_edge_watch(from: Point, to: Point) -> crate::pointer_watch::PointerWatch {
    let t0 = Instant::now() + Duration::from_secs(1);
    let mut watch = crate::pointer_watch::PointerWatch::new(from, t0);
    watch.message(to, t0 + Duration::from_millis(10));
    watch
}

#[test]
fn dcomp_only_zone_flight_does_not_hover_latch_on_compositor_clock() {
    let bounds = rect(0, 0, 1280, 720);
    let (mut overlay, layout) = hidden_overlay(bounds, true);
    {
        let mut state = overlay.state.borrow_mut();
        state.monitor_hz = |_| Some(CONTROLLED_HZ);
        state.compositor_clock = |_| controlled_compositor_clock();
    }
    let frozen = grey_frozen(&mut overlay, &layout);
    let below_the_bar = vec![
        WindowInfo {
            id: 1,
            bounds: rect(40, 400, 600, 700),
            title: "left".to_owned(),
        },
        WindowInfo {
            id: 2,
            bounds: rect(680, 400, 1240, 700),
            title: "right".to_owned(),
        },
    ];
    overlay
        .show(frozen, below_the_bar, Mode::Window, true)
        .unwrap();
    settle_frames(&mut overlay);
    end_fades(&mut overlay);
    POINTER.with(|p| p.set(Some(at(300, 550))));
    overlay.state.borrow_mut().pointer_now = test_pointer;
    overlay.state.borrow_mut().on_move(at(300, 550), false);
    settle_windows(&mut overlay);
    // Cross onto the right window: starts a pure DComp zone-line flight (`!marks_waiting`).
    POINTER.with(|p| p.set(Some(at(1200, 550))));
    overlay.state.borrow_mut().on_move(at(1200, 550), false);
    {
        let mut state = overlay.state.borrow_mut();
        state.latch.timer = LatchTimer::new();
        assert!(state.latch.timer.is_some(), "high-res latch timer");
        state.hover_watch = Some(approaching_edge_watch(at(700, 550), at(1200, 550)));
        assert!(state.hover_latches(), "precondition: pointer nearing edge");
        let w = &state.windows[0];
        assert!(w.stale);
        assert!(!w.marks_waiting);
        assert!(w.latch.is_none());
    }
    let clock = compositor_clock_signal();
    overlay.on_frame(Some(clock));
    let state = overlay.state.borrow();
    assert!(
        state.windows[0].latch.is_none(),
        "DComp-only zone flight must commit on the compositor clock without arming a hover latch"
    );
    assert_eq!(
        state.session.as_ref().unwrap().hover_latched,
        0,
        "DComp-only zone flight must not count as hover_latched"
    );
    assert!(
        state.windows[0].hover_check.is_some(),
        "controlled compositor clock must have headroom to arm the non-blocking late pointer check"
    );
}

#[test]
fn late_hover_pointer_check_recommits_only_on_crossing() {
    let bounds = rect(0, 0, 1280, 720);
    let left = rect(40, 400, 600, 700);
    let right = rect(680, 400, 1240, 700);
    let below_the_bar = vec![
        WindowInfo {
            id: 1,
            bounds: left,
            title: "left".to_owned(),
        },
        WindowInfo {
            id: 2,
            bounds: right,
            title: "right".to_owned(),
        },
    ];
    let clock = compositor_clock_signal();

    for unfocused in [false, true] {
        let (mut overlay, layout) = hidden_overlay(bounds, true);
        {
            let mut state = overlay.state.borrow_mut();
            state.monitor_hz = |_| Some(CONTROLLED_HZ);
            state.compositor_clock = |_| controlled_compositor_clock();
        }
        let frozen = grey_frozen(&mut overlay, &layout);
        overlay
            .show(frozen, below_the_bar.clone(), Mode::Window, !unfocused)
            .unwrap();
        settle_frames(&mut overlay);
        end_fades(&mut overlay);
        if unfocused {
            overlay
                .state
                .borrow_mut()
                .session
                .as_mut()
                .unwrap()
                .activation = Activation::Unfocused;
        }
        POINTER.with(|p| p.set(Some(at(300, 550))));
        overlay.state.borrow_mut().pointer_now = test_pointer;
        overlay.state.borrow_mut().on_move(at(300, 550), false);
        settle_windows(&mut overlay);
        // Cross onto `right` near its far edge so a DComp-only flight runs and hover_latches() is true.
        POINTER.with(|p| p.set(Some(at(1200, 550))));
        overlay.state.borrow_mut().on_move(at(1200, 550), false);
        let timer_handle = {
            let mut state = overlay.state.borrow_mut();
            state.latch.timer = LatchTimer::new();
            state.hover_watch = Some(approaching_edge_watch(at(700, 550), at(1200, 550)));
            assert!(state.hover_latches(), "precondition: pointer nearing edge");
            state
                .latch
                .timer
                .as_ref()
                .expect("high-res latch timer")
                .handle()
        };

        // 1) Compositor clock commits the flight early without blocking `w.latch`, AND arms
        //    the late pointer check for the same refresh.
        overlay.state.borrow_mut().windows[0].stack.clear_commits();
        overlay.on_frame(Some(clock));
        {
            let state = overlay.state.borrow();
            assert!(
                state.windows[0].latch.is_none(),
                "DComp flight must commit early without a blocking latch (unfocused={unfocused})"
            );
            assert!(
                state.windows[0].hover_check.is_some(),
                "late pointer check must set hover_check near an edge (unfocused={unfocused})"
            );
            assert!(
                state.latch.timer.as_ref().unwrap().armed().is_some(),
                "late pointer check must arm the latch timer near an edge (unfocused={unfocused})"
            );
        }
        let waits = overlay.frame_waits().expect("active flight wants waits");
        assert!(
            waits.contains(&timer_handle),
            "frame_waits must include the late pointer check timer (unfocused={unfocused})"
        );

        // 2) Pointer stays inside `right`: when the late check fires, it commits nothing.
        POINTER.with(|p| p.set(Some(at(1202, 550))));
        let paints_before = paints(&overlay);
        {
            let mut state = overlay.state.borrow_mut();
            state.windows[0].stack.clear_commits();
            state.windows[0].hover_check = Some(Instant::now() - Duration::from_millis(10));
        }
        overlay.on_frame(Some(timer_handle));
        {
            let state = overlay.state.borrow();
            assert_eq!(
                state.windows[0].stack.commits().len(),
                0,
                "unchanged hover target on late check must not re-commit (unfocused={unfocused})"
            );
            assert_eq!(
                paints(&overlay),
                paints_before,
                "unchanged hover target on late check must not paint marks (unfocused={unfocused})"
            );
            assert_eq!(
                state.session.as_ref().unwrap().selection.hover_rect(),
                Some(right)
            );
            assert!(
                state.windows[0].hover_check.is_none(),
                "fired late pointer check must clear hover_check (unfocused={unfocused})"
            );
            assert!(
                state.latch.timer.as_ref().unwrap().armed().is_none(),
                "fired late pointer check must disarm the latch timer (unfocused={unfocused})"
            );
        }

        // 3) Next refresh: early commit on clock, then pointer crosses back onto `left`
        //    without a WM_MOUSEMOVE. Late check fires and re-commits immediately.
        {
            let mut state = overlay.state.borrow_mut();
            state.hover_watch = Some(approaching_edge_watch(at(700, 550), at(1202, 550)));
            assert!(state.hover_latches());
        }
        overlay.on_frame(Some(clock));
        {
            let state = overlay.state.borrow();
            assert!(
                state.windows[0].hover_check.is_some(),
                "late check must re-arm hover_check on next compositor clock (unfocused={unfocused})"
            );
            assert!(
                state.latch.timer.as_ref().unwrap().armed().is_some(),
                "late check must re-arm on next compositor clock (unfocused={unfocused})"
            );
        }
        let by_clock_before = overlay
            .state
            .borrow()
            .session
            .as_ref()
            .unwrap()
            .highlight_timing
            .summary()
            .by_clock;
        POINTER.with(|p| p.set(Some(at(300, 550))));
        {
            let mut state = overlay.state.borrow_mut();
            state.windows[0].stack.clear_commits();
            state.windows[0].hover_check = Some(Instant::now() - Duration::from_millis(10));
        }
        overlay.on_frame(Some(timer_handle));
        {
            let state = overlay.state.borrow();
            let s = state.session.as_ref().unwrap();
            assert_eq!(
                s.selection.hover_rect(),
                Some(left),
                "late check must pick up the crossing onto left (unfocused={unfocused})"
            );
            assert_eq!(
                s.highlight_shown,
                Some(Some(left)),
                "late check must commit the new highlight target (unfocused={unfocused})"
            );
            assert_eq!(
                state.windows[0].stack.commits().len(),
                1,
                "late check must re-commit once on crossing (unfocused={unfocused})"
            );
            assert_eq!(
                s.highlight_timing.summary().by_clock,
                by_clock_before + 1,
                "late check crossing must record by_clock (unfocused={unfocused})"
            );
        }

        // 4) VRR rate mismatch: monitor_hz disagrees with compositor period -> late check skipped.
        POINTER.with(|p| p.set(Some(at(580, 550))));
        {
            let mut state = overlay.state.borrow_mut();
            state.monitor_hz = |_| Some(10.0);
            state.windows[0].refresh_hz = None;
            state.hover_watch = Some(approaching_edge_watch(at(200, 550), at(580, 550)));
            assert!(state.hover_latches());
        }
        overlay.on_frame(Some(clock));
        {
            let state = overlay.state.borrow();
            assert!(
                state.windows[0].hover_check.is_none(),
                "VRR rate mismatch must leave hover_check unarmed (unfocused={unfocused})"
            );
            assert!(
                state.latch.timer.as_ref().unwrap().armed().is_none(),
                "VRR rate mismatch must skip arming the late pointer check (unfocused={unfocused})"
            );
        }
    }
}

/// Extracts the single rectangular hole left by the compositor's four dim bands on a window of
/// `bounds` (in window-local pixels), or `None` if no compositor dim hole exists (either full
/// monitor dimmed or all bands cleared for painted dim).
fn hole_of_bands(bands: [Option<Rect>; 4], bounds: Rect) -> Option<Rect> {
    if bands.iter().all(Option::is_none) {
        return None;
    }
    let w = bounds.width() as i32;
    let h = bounds.height() as i32;
    if bands[0] == Some(rect(0, 0, w, h)) && bands[1..].iter().all(Option::is_none) {
        return None;
    }
    let top = bands[0].map_or(0, |r| r.bottom);
    let bottom = bands[1].map_or(h, |r| r.top);
    let left = bands[2].map_or(0, |r| r.right);
    let right = bands[3].map_or(w, |r| r.left);
    Some(rect(left, top, right, bottom))
}

/// Asserts that EVERY recorded `Layers::commit()` snapshot on window 0 kept `dim_bands`'s
/// hole, `SelectionLine`'s placed rect, and any active `UnderlayLayer` clip in lockstep.
#[track_caller]
fn assert_commits_lockstep(overlay: &Overlay, bounds: Rect, context: &str) {
    let commits = overlay.state.borrow().windows[0].stack.commits();
    for (i, snap) in commits.iter().enumerate() {
        let hole = hole_of_bands(snap.bands, bounds);
        assert_eq!(
            hole, snap.selection_placed,
            "{context}: commit #{i} split dim bands hole {hole:?} from SelectionLine {:?} ({snap:?})",
            snap.selection_placed
        );
        if let Some(clip) = snap.underlay_clip {
            assert_eq!(
                Some(clip),
                hole,
                "{context}: commit #{i} split underlay clip {clip:?} from dim bands hole {hole:?}"
            );
        }
    }
}

#[test]
fn a_rectangle_drag_updates_selection_line_and_dim_bands_in_one_commit() {
    let bounds = rect(0, 0, 1280, 720);
    let (mut overlay, layout) = hidden_overlay(bounds, true);
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show(frozen, Vec::new(), Mode::Rectangle, true)
        .unwrap();
    end_fades(&mut overlay);
    // Warm-up pre-creates and paints the selection line's templates off the open path.
    assert!(overlay.state.borrow().windows[0].selection_line.prepared());
    assert_eq!(
        overlay.state.borrow().windows[0].stack.selection_set(),
        snip_render::MarksSet::Held(0.0)
    );

    let check_lockstep = |overlay: &Overlay, expected: Rect, handles: bool, label: &str| {
        let state = overlay.state.borrow();
        let w = &state.windows[0];
        assert_eq!(
            hole_of_bands(w.stack.bands(), bounds),
            Some(expected),
            "{label}: dim bands hole"
        );
        assert_eq!(
            w.selection_line.placed(),
            Some(expected),
            "{label}: selection line placed"
        );
        assert_eq!(
            w.selection_line.shown().map(|v| (v.rect, v.handles)),
            Some((expected, handles)),
            "{label}: selection line view"
        );
        assert_eq!(
            w.stack.selection_set(),
            snip_render::MarksSet::Held(1.0),
            "{label}: selection layer visible"
        );
    };

    // Start dragging, sweep, then jump BIG -> SMALL -> BIG (mirroring the split probe).
    let commit_count = |overlay: &Overlay| overlay.state.borrow().windows[0].stack.commits().len();
    let line_paints_before = overlay.state.borrow().windows[0].selection_line.paints();
    overlay.state.borrow().windows[0].stack.clear_commits();
    overlay.state.borrow_mut().on_down(at(100, 120));
    turn(&mut overlay);
    assert_commits_lockstep(&overlay, bounds, "drag down");
    assert_eq!(
        overlay.state.borrow().windows[0].selection_line.paints(),
        line_paints_before,
        "initial tiny 1x1 press must reuse pre-warmed base with zero template paints"
    );
    let before = commit_count(&overlay);
    overlay.state.borrow_mut().on_move(at(500, 420), true);
    turn(&mut overlay);
    assert_commits_lockstep(&overlay, bounds, "drag sweep 1");
    assert_eq!(
        commit_count(&overlay) - before,
        1,
        "drag sweep 1 must update dim bands and SelectionLine in one commit"
    );
    check_lockstep(&overlay, rect(100, 120, 501, 421), false, "drag sweep 1");

    let before = commit_count(&overlay);
    overlay.state.borrow_mut().on_move(at(1100, 640), true);
    turn(&mut overlay);
    assert_commits_lockstep(&overlay, bounds, "drag jump BIG");
    assert_eq!(
        commit_count(&overlay) - before,
        1,
        "drag jump BIG must update dim bands and SelectionLine in one commit"
    );
    check_lockstep(&overlay, rect(100, 120, 1101, 641), false, "drag jump BIG");

    let before = commit_count(&overlay);
    overlay.state.borrow_mut().on_move(at(220, 200), true);
    turn(&mut overlay);
    assert_commits_lockstep(&overlay, bounds, "drag jump SMALL");
    assert_eq!(
        commit_count(&overlay) - before,
        1,
        "drag jump SMALL must update dim bands and SelectionLine in one commit"
    );
    check_lockstep(&overlay, rect(100, 120, 221, 201), false, "drag jump SMALL");

    let before = commit_count(&overlay);
    overlay.state.borrow_mut().on_move(at(980, 580), true);
    turn(&mut overlay);
    assert_commits_lockstep(&overlay, bounds, "drag jump BIG 2");
    assert_eq!(
        commit_count(&overlay) - before,
        1,
        "drag jump BIG 2 must update dim bands and SelectionLine in one commit"
    );
    check_lockstep(&overlay, rect(100, 120, 981, 581), false, "drag jump BIG 2");

    // Release mouse button: handles appear on SelectionLine in lockstep with dim bands.
    overlay.state.borrow_mut().on_up(at(980, 580));
    settle_frames(&mut overlay);
    check_lockstep(&overlay, rect(100, 120, 981, 581), true, "standing");

    // Resize standing selection via SE corner jump: handles stay on SelectionLine in lockstep.
    overlay.state.borrow_mut().on_down(at(980, 580));
    turn(&mut overlay);
    overlay.state.borrow_mut().on_move(at(420, 360), true);
    turn(&mut overlay);
    check_lockstep(
        &overlay,
        rect(100, 120, 421, 361),
        true,
        "standing resize jump",
    );
    overlay.state.borrow_mut().on_up(at(420, 360));
    settle_frames(&mut overlay);

    // Cancel exit: SelectionLine fades out with the marks layer and hides when the fade ends.
    overlay.state.borrow_mut().finish_cancelled();
    assert!(run_until(&mut overlay, Duration::from_millis(200), |o| {
        o.state.borrow().windows[0].fade.is_some()
    }));
    assert!(matches!(
        overlay.state.borrow().windows[0].stack.selection_set(),
        snip_render::MarksSet::Fading { to, .. } if to == 0.0
    ));
    let recorded = overlay.state.borrow().windows[0].stack.commits().len();
    assert!(recorded >= 5, "expected multiple commits, saw {recorded}");
    assert_commits_lockstep(&overlay, bounds, "rectangle drag, jumps, resize, and exit");
    end_fades(&mut overlay);
    assert!(
        overlay.state.borrow().windows[0]
            .selection_line
            .shown()
            .is_none()
    );
    assert_eq!(
        overlay.state.borrow().windows[0].stack.selection_set(),
        snip_render::MarksSet::Held(0.0)
    );
}

/// Finding 1: releasing straight into an instant copy at a newer pointer position (without an
/// intervening move frame, or after release snapping) must never split dim bands from
/// `SelectionLine` on the exit fade.
#[test]
fn instant_copy_release_freezes_dim_bands_and_selection_line_together() {
    let bounds = rect(0, 0, 1280, 720);
    let (mut overlay, layout) = hidden_overlay(bounds, true);
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show(frozen, Vec::new(), Mode::Rectangle, false)
        .unwrap();
    end_fades(&mut overlay);
    overlay.state.borrow().windows[0].stack.clear_commits();

    overlay.state.borrow_mut().on_down(at(100, 120));
    turn(&mut overlay);
    overlay.state.borrow_mut().on_move(at(500, 420), true);
    turn(&mut overlay);
    let displayed = rect(100, 120, 501, 421);
    assert_eq!(
        hole_of_bands(overlay.state.borrow().windows[0].stack.bands(), bounds),
        Some(displayed)
    );
    assert_eq!(
        overlay.state.borrow().windows[0].selection_line.placed(),
        Some(displayed)
    );

    // Release at a different point without another move frame: goes straight into instant copy.
    overlay.state.borrow_mut().on_up(at(700, 520));
    let _ = overlay.finish_copy_exit();
    assert!(run_until(&mut overlay, Duration::from_millis(200), |o| {
        o.state.borrow().windows[0].fade.is_some()
    }));

    assert_commits_lockstep(&overlay, bounds, "instant copy release exit");
    let state = overlay.state.borrow();
    let w = &state.windows[0];
    assert_eq!(
        hole_of_bands(w.stack.bands(), bounds),
        Some(displayed),
        "instant copy exit must keep dim bands frozen at last displayed rect"
    );
    assert_eq!(
        w.selection_line.placed(),
        Some(displayed),
        "instant copy exit must keep SelectionLine frozen at last displayed rect"
    );
    assert!(matches!(
        w.stack.selection_set(),
        snip_render::MarksSet::Fading { to, .. } if to == 0.0
    ));
    drop(state);
    end_fades(&mut overlay);
}

/// Finding 1: cancelling an overlay right after an unpresented drag move must keep dim bands
/// and `SelectionLine` frozen together on the exit fade.
#[test]
fn cancel_exit_after_unpresented_move_never_splits_bands_and_line() {
    let bounds = rect(0, 0, 1280, 720);
    let (mut overlay, layout) = hidden_overlay(bounds, true);
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show(frozen, Vec::new(), Mode::Rectangle, true)
        .unwrap();
    end_fades(&mut overlay);
    overlay.state.borrow().windows[0].stack.clear_commits();

    overlay.state.borrow_mut().on_down(at(100, 120));
    turn(&mut overlay);
    overlay.state.borrow_mut().on_move(at(500, 420), true);
    turn(&mut overlay);
    let displayed = rect(100, 120, 501, 421);

    // Queue a newer move that has not presented yet, then cancel immediately.
    still_showing_its_last_frame(&overlay);
    overlay.state.borrow_mut().on_move(at(760, 540), true);
    overlay.state.borrow_mut().finish_cancelled();
    assert!(run_until(&mut overlay, Duration::from_millis(200), |o| {
        o.state.borrow().windows[0].fade.is_some()
    }));

    assert_commits_lockstep(&overlay, bounds, "cancel exit after unpresented move");
    let state = overlay.state.borrow();
    let w = &state.windows[0];
    assert_eq!(hole_of_bands(w.stack.bands(), bounds), Some(displayed));
    assert_eq!(w.selection_line.placed(), Some(displayed));
    drop(state);
    end_fades(&mut overlay);
}

/// Finding 1: an early rectangle drag while `Window::veiled` is still true (GPU delayed on
/// first frame reveal) must update `SelectionLine` in the same commit as `dim_bands`.
#[test]
fn early_drag_while_veiled_never_splits_dim_bands_and_selection_line() {
    let bounds = rect(0, 0, 1280, 720);
    let (mut overlay, layout) = hidden_overlay(bounds, true);
    // Simulate GPU busy on frame 1 so `w.veiled` stays true for the first turns.
    overlay.state.borrow_mut().frame_drawn = |_| false;
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show(frozen, Vec::new(), Mode::Rectangle, true)
        .unwrap();
    assert!(
        overlay.state.borrow().windows[0].veiled,
        "window must remain veiled while frame_drawn returns false"
    );
    overlay.state.borrow().windows[0].stack.clear_commits();

    overlay.state.borrow_mut().on_down(at(100, 120));
    overlay.state.borrow_mut().on_move(at(500, 420), true);
    turn(&mut overlay);

    assert_commits_lockstep(&overlay, bounds, "early drag while veiled");
    let state = overlay.state.borrow();
    let w = &state.windows[0];
    assert_eq!(
        hole_of_bands(w.stack.bands(), bounds),
        Some(rect(100, 120, 501, 421))
    );
    assert_eq!(w.selection_line.placed(), Some(rect(100, 120, 501, 421)));
    drop(state);
    overlay.state.borrow_mut().finish_cancelled();
    end_fades(&mut overlay);
}

/// Finding 1 & Round 4: if `show_selection_line` fails, the overlay must never commit a bare
/// dim hole with no frame (falling back to painting both dim and frame on `marks` with
/// compositor bands cleared), must stay in fallback for the remainder of that capture session
/// (including recording hand-off exit fade), and must start on the compositor line again on the
/// next capture after closing.
#[test]
fn selection_line_failure_falls_back_to_marks_without_leaving_a_bare_dim_hole() {
    let bounds = rect(0, 0, 1280, 720);
    let (mut overlay, layout) = hidden_overlay(bounds, true);
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show(frozen, Vec::new(), Mode::Rectangle, true)
        .unwrap();
    end_fades(&mut overlay);
    overlay.state.borrow().windows[0].stack.clear_commits();

    overlay.state.borrow_mut().on_down(at(100, 120));
    turn(&mut overlay);
    // Inject a failure before moving to x=500, then continue moving to 600.
    overlay.state.borrow_mut().windows[0]
        .selection_line
        .fail_next_show = true;
    overlay.state.borrow_mut().on_move(at(500, 420), true);
    turn(&mut overlay);

    // Move 1 (x=500): fault consumed -> fallback on marks, compositor bands cleared.
    assert_commits_lockstep(&overlay, bounds, "SelectionLine failure fallback");
    {
        let state = overlay.state.borrow();
        let w = &state.windows[0];
        assert!(w.selection_line.fallback_marks);
        assert_eq!(
            w.stack.bands(),
            [None; 4],
            "fallback must clear compositor bands so dim and frame paint together on marks"
        );
        assert_eq!(w.stack.selection_set(), snip_render::MarksSet::Held(0.0));
        assert!(
            w.marks
                .presented
                .as_ref()
                .is_some_and(|f| f.painted_dim() && f.selection_on_marks()),
            "fallback marks frame must paint both dim and selection frame"
        );
    }

    // Move 2 (x=600): stays on marks fallback for the rest of this session (no mid-session
    // recovery handoff back to compositor layers).
    overlay.state.borrow_mut().on_move(at(600, 420), true);
    turn(&mut overlay);
    assert_commits_lockstep(&overlay, bounds, "SelectionLine sticky fallback move 2");
    {
        let state = overlay.state.borrow();
        let w = &state.windows[0];
        assert!(
            w.selection_line.fallback_marks,
            "window must remain in marks fallback until the overlay closes"
        );
        assert_eq!(w.stack.bands(), [None; 4]);
        assert_eq!(w.stack.selection_set(), snip_render::MarksSet::Held(0.0));
        assert!(
            w.marks
                .presented
                .as_ref()
                .is_some_and(|f| f.painted_dim() && f.selection_on_marks()),
            "subsequent moves in the same session must keep painting dim and frame on marks"
        );
    }

    // Close the overlay and open a new capture: starts on the compositor SelectionLine again.
    overlay.state.borrow_mut().on_up(at(600, 420));
    settle_frames(&mut overlay);
    overlay.state.borrow_mut().finish_cancelled();
    end_fades(&mut overlay);
    assert!(
        !overlay.state.borrow().windows[0]
            .selection_line
            .fallback_marks,
        "closing the overlay must reset marks fallback for the next capture"
    );
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show(frozen, Vec::new(), Mode::Rectangle, true)
        .unwrap();
    end_fades(&mut overlay);
    overlay.state.borrow().windows[0].stack.clear_commits();
    overlay.state.borrow_mut().on_down(at(100, 120));
    turn(&mut overlay);
    overlay.state.borrow_mut().on_move(at(700, 420), true);
    turn(&mut overlay);
    assert_commits_lockstep(&overlay, bounds, "next capture starts on compositor line");
    {
        let state = overlay.state.borrow();
        let w = &state.windows[0];
        assert!(!w.selection_line.fallback_marks);
        assert_eq!(w.selection_line.placed(), Some(rect(100, 120, 701, 421)));
        assert_eq!(
            hole_of_bands(w.stack.bands(), bounds),
            Some(rect(100, 120, 701, 421))
        );
    }
    overlay.state.borrow_mut().on_up(at(700, 420));
    settle_frames(&mut overlay);
    overlay.state.borrow_mut().finish_cancelled();
    end_fades(&mut overlay);

    // Recording hand-off with a failure right before clicking Record: paints fallback dim +
    // fading frame on marks and stays on marks throughout the hand-off fade.
    let (mut rec, rec_layout) = hidden_overlay(bounds, false);
    rec.set_video(true, false);
    rec.set_unified_overlay(true);
    rec.set_record_countdown(true);
    rec.state.borrow_mut().animations_override = Some(true);
    let frozen = grey_frozen(&mut rec, &rec_layout);
    rec.show(frozen, Vec::new(), Mode::Rectangle, false)
        .unwrap();
    settle_frames(&mut rec);
    rec.state.borrow_mut().on_down(at(200, 200));
    rec.state.borrow_mut().on_move(at(800, 600), true);
    rec.state.borrow_mut().on_up(at(800, 600));
    settle_frames(&mut rec);
    rec.state.borrow().windows[0].stack.clear_commits();
    rec.state.borrow_mut().windows[0]
        .selection_line
        .fail_next_show = true;
    let record_btn = toolbar_button(&rec, ControlId::RecordSelection);
    rec.state.borrow_mut().on_down(record_btn);
    rec.state.borrow_mut().on_up(record_btn);
    // First hand-off paint hits the injected fault: fallback paints dim + fading frame on marks.
    if rec.state.borrow().windows[0].selection_line.fail_next_show {
        turn(&mut rec);
    }
    assert!(
        !rec.state.borrow().windows[0].selection_line.fail_next_show,
        "recording hand-off must attempt SelectionLine on its first frame"
    );
    {
        let state = rec.state.borrow();
        let w = &state.windows[0];
        assert!(w.selection_line.fallback_marks);
        assert_eq!(w.stack.bands(), [None; 4]);
        assert!(
            w.marks
                .presented
                .as_ref()
                .is_some_and(|f| f.painted_dim() && f.selection_on_marks()),
            "recording hand-off fallback must paint dim and exit frame on marks"
        );
    }
    // Next frame turn stays on marks fallback without attempting mid-session recovery.
    turn(&mut rec);
    assert_commits_lockstep(&rec, bounds, "recording hand-off sticky fallback");
    {
        let state = rec.state.borrow();
        let w = &state.windows[0];
        assert!(
            w.selection_line.fallback_marks,
            "recording hand-off must stay in marks fallback until the overlay closes"
        );
        assert_eq!(w.stack.bands(), [None; 4]);
        assert!(
            w.marks
                .presented
                .as_ref()
                .is_some_and(|f| f.painted_dim() && f.selection_on_marks())
        );
    }
    rec.release_record_hold();
    rec.end_exit();
}

/// Cost note: Text extractor pre-warms the `thin` variant of `SelectionLine` (both on direct
/// `show_extractor` and when switching from the capture bar via `open_extractor`) so the first
/// thin drag paints zero base/dash surfaces.
#[test]
fn text_extractor_warms_thin_selection_line_so_first_drag_paints_zero_surfaces() {
    let bounds = rect(0, 0, 1280, 720);
    let (mut overlay, layout) = hidden_overlay(bounds, false);
    {
        let mut state = overlay.state.borrow_mut();
        state.text = TextActions::with_submit(true, keep_job);
        state.text_sink = Some(TextSink::new(|_| {}));
    }
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show_extractor(
            frozen,
            ExtractorOptions {
                auto_copy: false,
                remove_line_breaks: false,
            },
            Activation::Focused,
        )
        .unwrap();
    settle_frames(&mut overlay);
    let (base_after_open, dash_after_open) = {
        let state = overlay.state.borrow();
        let w = &state.windows[0];
        assert!(
            w.selection_line.prepared_for(true),
            "thin variant must be pre-warmed"
        );
        (
            w.selection_line.base_paints(),
            w.selection_line.dash_paints(),
        )
    };
    overlay.state.borrow_mut().on_down(at(100, 120));
    turn(&mut overlay);
    overlay.state.borrow_mut().on_move(at(500, 420), true);
    turn(&mut overlay);
    {
        let state = overlay.state.borrow();
        let w = &state.windows[0];
        assert_eq!(
            w.selection_line.base_paints(),
            base_after_open,
            "first direct Text extractor drag must repaint zero standard base surfaces"
        );
        assert_eq!(
            w.selection_line.dash_paints(),
            dash_after_open,
            "first direct Text extractor drag must repaint zero dash strips"
        );
    }
    overlay.state.borrow_mut().finish_cancelled();
    end_fades(&mut overlay);

    // Also test switching into Text extractor from normal Rectangle mode via the capture bar.
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show(frozen, Vec::new(), Mode::Rectangle, false)
        .unwrap();
    settle_frames(&mut overlay);
    assert!(
        overlay.state.borrow().windows[0]
            .selection_line
            .prepared_for(false),
        "normal Rectangle open must warm thin=false (zero cost added for thin)"
    );
    overlay.state.borrow_mut().open_extractor();
    settle_frames(&mut overlay);
    let (base_after_switch, dash_after_switch) = {
        let state = overlay.state.borrow();
        let w = &state.windows[0];
        assert!(
            w.selection_line.prepared_for(true),
            "open_extractor must pre-warm the thin SelectionLine variant"
        );
        (
            w.selection_line.base_paints(),
            w.selection_line.dash_paints(),
        )
    };
    overlay.state.borrow_mut().on_down(at(120, 140));
    turn(&mut overlay);
    overlay.state.borrow_mut().on_move(at(520, 440), true);
    turn(&mut overlay);
    {
        let state = overlay.state.borrow();
        let w = &state.windows[0];
        assert_eq!(
            w.selection_line.base_paints(),
            base_after_switch,
            "first drag after open_extractor must repaint zero standard base surfaces"
        );
        assert_eq!(
            w.selection_line.dash_paints(),
            dash_after_switch,
            "first drag after open_extractor must repaint zero dash strips"
        );
    }
    overlay.state.borrow_mut().finish_cancelled();
    end_fades(&mut overlay);
}

/// Cost note: `Overlay::trim_idle` releases all virtual surfaces, targets/contexts, and visual
/// bindings for `SelectionLine` and `UnderlayLayer`, and the next capture re-warms cleanly.
#[test]
fn trim_idle_releases_selection_line_and_underlay_surfaces_and_rewarms_cleanly() {
    let (mut overlay, layout) = overlay_with_the_pen();
    // Draw a stroke so both SelectionLine (base/dashes/handles) and UnderlayLayer allocate surfaces.
    overlay.state.borrow_mut().on_down(at(250, 260));
    turn(&mut overlay);
    overlay.state.borrow_mut().on_move(at(450, 320), true);
    turn(&mut overlay);
    overlay.state.borrow_mut().on_up(at(450, 320));
    settle_frames(&mut overlay);
    {
        let state = overlay.state.borrow();
        let w = &state.windows[0];
        assert!(w.selection_line.has_surfaces());
        assert!(w.underlay.has_surface());
    }
    overlay.state.borrow_mut().finish_cancelled();
    end_fades(&mut overlay);

    overlay.trim_idle();
    {
        let state = overlay.state.borrow();
        let w = &state.windows[0];
        assert!(
            !w.selection_line.has_surfaces(),
            "trim_idle must drop SelectionLine's virtual surfaces, targets, and contexts"
        );
        assert!(
            !w.underlay.has_surface(),
            "trim_idle must drop UnderlayLayer's virtual surface, target, and context"
        );
    }

    // Next capture re-warms and commits atomically with zero errors.
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show(frozen, Vec::new(), Mode::Rectangle, true)
        .unwrap();
    settle_frames(&mut overlay);
    let bounds = rect(0, 0, 1280, 720);
    overlay.state.borrow().windows[0].stack.clear_commits();
    overlay.state.borrow_mut().on_down(at(100, 120));
    turn(&mut overlay);
    overlay.state.borrow_mut().on_move(at(500, 420), true);
    turn(&mut overlay);
    assert_commits_lockstep(&overlay, bounds, "re-warmed capture after trim_idle");
    assert_eq!(
        overlay.state.borrow().windows[0].selection_line.placed(),
        Some(rect(100, 120, 501, 421))
    );
    overlay.state.borrow_mut().finish_cancelled();
    end_fades(&mut overlay);
}

/// Round 3 Finding 1: a late pointer-free replacement picture must submit its surface update in
/// the SAME DirectComposition device commit as SelectionLine, dim bands, and underlay clip
/// (never an intermediate `w.picture.present()` commit with the new line and old dim hole).
#[test]
fn late_pointer_free_picture_commits_atomically_with_line_and_bands() {
    let bounds = rect(0, 0, 1280, 720);
    let (mut overlay, layout) = hidden_overlay(bounds, false);
    let mut frozen = grey_frozen(&mut overlay, &layout);
    frozen
        .clean_later(0, Some(white(&layout)), Duration::from_millis(80))
        .unwrap();
    overlay
        .show(frozen, Vec::new(), Mode::Rectangle, true)
        .unwrap();
    end_fades(&mut overlay);

    overlay.state.borrow_mut().on_down(at(100, 120));
    overlay.state.borrow_mut().on_move(at(500, 420), true);
    turn(&mut overlay);
    assert_eq!(
        overlay.state.borrow().windows[0].selection_line.placed(),
        Some(rect(100, 120, 501, 421))
    );

    // Clear recorded commits, simulate a queued move before the replacement picture arrives,
    // wait for the replacement to become ready, and invoke `take_clean()`.
    {
        let mut state = overlay.state.borrow_mut();
        let w = &mut state.windows[0];
        w.stack.clear_commits();
        w.signal_taken = false;
        w.vblank.forget_rate();
        state.on_move(at(700, 520), true);
    }
    let paints_before = overlay.state.borrow().windows[0].picture_paints;
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        overlay.state.borrow_mut().take_clean();
        if overlay.state.borrow().windows[0].picture_paints > paints_before
            || Instant::now() >= deadline
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        overlay.state.borrow().windows[0].picture_paints > paints_before,
        "replacement picture did not arrive before deadline"
    );

    let commits = overlay.state.borrow().windows[0].stack.commits();
    assert_eq!(
        commits.len(),
        1,
        "replacement picture, SelectionLine, dim bands, and underlay must submit in one device commit (saw {commits:?})"
    );
    assert_commits_lockstep(&overlay, bounds, "late pointer-free picture replacement");
    assert_eq!(
        overlay.state.borrow().windows[0].selection_line.placed(),
        Some(rect(100, 120, 701, 521))
    );
    assert_eq!(
        hole_of_bands(overlay.state.borrow().windows[0].stack.bands(), bounds),
        Some(rect(100, 120, 701, 521))
    );
    overlay.state.borrow_mut().finish_cancelled();
    end_fades(&mut overlay);
}

/// Round 4 Finding 2: if `show_selection_line` fails on a turn where `marks` cannot present
/// (e.g. a second monitor whose `marks` are unchanged and whose swap chain is busy), the
/// overlay must keep the last complete visual state untouched (never hiding `SelectionLine`,
/// clearing `dim_bands`, or committing a blank frame) and enter the `marks` fallback only once
/// `marks` can present.
#[test]
fn selection_line_failure_while_marks_busy_keeps_last_visual_state_until_fallback_presents() {
    let left_bounds = rect(0, 0, 1280, 720);
    let right_bounds = rect(1280, 0, 2560, 720);
    let layout = Layout::new(vec![
        Monitor {
            id: snip_geometry::MonitorId(1),
            bounds: left_bounds,
            scale_percent: 100,
            hdr: false,
        },
        Monitor {
            id: snip_geometry::MonitorId(2),
            bounds: right_bounds,
            scale_percent: 100,
            hdr: false,
        },
    ])
    .unwrap();
    let (mut overlay, layout) = hidden_overlay_on(layout, false);
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show(frozen, Vec::new(), Mode::Rectangle, true)
        .unwrap();
    settle_frames(&mut overlay);

    // Drag across both monitors to (1800, 600) and present so both outputs have a complete frame.
    overlay.state.borrow_mut().on_down(at(200, 200));
    overlay.state.borrow_mut().on_move(at(1800, 600), true);
    turn(&mut overlay);

    let prev_right_bands = {
        let mut state = overlay.state.borrow_mut();
        for w in &mut state.windows {
            w.stack.clear_commits();
            w.signal_taken = false;
        }
        let right = &state.windows[1];
        assert_eq!(
            right.stack.selection_set(),
            snip_render::MarksSet::Held(1.0)
        );
        assert_eq!(
            right.selection_line.placed(),
            Some(rect(200 - 1280, 200, 1801 - 1280, 601))
        );
        let bands = right.stack.bands();
        assert_eq!(
            hole_of_bands(bands, right_bounds),
            Some(rect(0, 200, 521, 601))
        );
        bands
    };

    // Queue (1900, 600), inject a line failure on the right output, and run a frame turn with
    // busy marks (`Go::Wait`). Neither output may commit a bare frame without dim or outline.
    {
        let mut state = overlay.state.borrow_mut();
        state.on_move(at(1900, 600), true);
        state.windows[1].selection_line.fail_next_show = true;
        state
            .paint_windows(Taker::Frame, |w| w.stale, |_, _, _, _| Go::Wait)
            .unwrap();
    }
    {
        let state = overlay.state.borrow();
        let right = &state.windows[1];
        assert!(
            right.stack.commits().is_empty(),
            "busy marks must not commit an empty-band hidden-line frame (saw {:?})",
            right.stack.commits()
        );
        assert_eq!(
            right.stack.bands(),
            prev_right_bands,
            "busy marks must keep previous dim bands intact until fallback can present"
        );
        assert_eq!(
            right.stack.selection_set(),
            snip_render::MarksSet::Held(1.0),
            "busy marks must not hide SelectionLine before fallback paints on marks"
        );
        assert!(
            right.stale && right.marks_waiting,
            "deferred fallback window must stay stale and marks_waiting for the next signal"
        );
    }

    // Once marks can present, the right output enters fallback atomically with dim + outline on
    // marks and cleared compositor bands + hidden SelectionLine.
    {
        let mut state = overlay.state.borrow_mut();
        state
            .paint_windows(Taker::Frame, |w| w.stale, |_, _, _, _| Go::Always)
            .unwrap();
    }
    {
        let state = overlay.state.borrow();
        let right = &state.windows[1];
        assert!(right.selection_line.fallback_marks);
        assert_eq!(right.stack.bands(), [None; 4]);
        assert_eq!(
            right.stack.selection_set(),
            snip_render::MarksSet::Held(0.0)
        );
        assert!(
            right
                .marks
                .presented
                .as_ref()
                .is_some_and(|f| f.painted_dim() && f.selection_on_marks()),
            "fallback must paint dim and selection outline on marks once marks can present"
        );
    }

    overlay.state.borrow_mut().on_up(at(1900, 600));
    settle_frames(&mut overlay);
    overlay.state.borrow_mut().finish_cancelled();
    end_fades(&mut overlay);
}
