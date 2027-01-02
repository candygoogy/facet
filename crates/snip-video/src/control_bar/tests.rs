use super::*;
use snip_render::record_bar;

const ZONE: Rect = Rect {
    left: 100,
    top: 100,
    right: 1380,
    bottom: 820,
};
const AREA: Rect = Rect {
    left: 0,
    top: 0,
    right: 1920,
    bottom: 1040,
};
const DARK: Look = Look {
    dark: true,
    accent: [215, 120, 0, 255],
    animate: true,
};
const LIGHT: Look = Look {
    dark: false,
    ..DARK
};
const REDUCED_MOTION: Look = Look {
    animate: false,
    ..DARK
};

fn software_renderer() -> Renderer {
    let Ok(renderer) = Renderer::new(snip_render::Backend::Software) else {
        panic!("no software renderer");
    };
    renderer
}

fn bar_state(elapsed_ms: u64, mic: RecMic) -> RecordBarState {
    RecordBarState {
        paused: false,
        elapsed_ms,
        system_sound: true,
        mic,
    }
}

fn initial_state() -> RecordBarState {
    bar_state(0, rec_mic(MicState::Off))
}

fn hidden_bar(renderer: &Renderer, zone: Rect, state: RecordBarState, look: Look) -> ControlBar {
    let Ok(mut bar) = ControlBar::new(renderer, zone, AREA, 100, state, look) else {
        panic!("no record bar");
    };
    bar.show_window = |_, _| {};
    bar
}

#[test]
fn the_greyed_microphone_has_a_tooltip_target_and_the_time_none() {
    let state = bar_state(0, rec_mic(MicState::Blocked));
    let bar = record_bar(ZONE, AREA, 100, &state);
    let mic = bar
        .controls
        .iter()
        .find(|c| c.id == ControlId::RecMicrophone)
        .map(|c| c.rect)
        .unwrap_or(ZONE);
    let centre = Point {
        x: (mic.left + mic.right) / 2,
        y: (mic.top + mic.bottom) / 2,
    };
    // `Bar::hit` skips it, the tooltip's own test does not.
    assert_eq!(bar.hit(centre), None);
    assert_eq!(tip_target(&bar, centre), Some(ControlId::RecMicrophone));
    let tip = tooltip_for(&bar, ControlId::RecMicrophone, AREA).map(|t| t.text);
    assert_eq!(tip.as_deref(), Some(MIC_BLOCKED));
    let time = bar.controls[0].rect;
    let in_time = Point {
        x: time.left + 2,
        y: time.top + 2,
    };
    assert_eq!(tip_target(&bar, in_time), None);
    // Under the zone: it comes from above.
    assert!(from_above(bar.rect, ZONE));
}

#[test]
fn a_microphone_click_shows_at_once_and_stale_reports_are_ignored() {
    let mut m = MicSwitch::new(false);
    assert_eq!(m.heard(MicState::Off), MicState::Off);
    // Turned on: shown on at once, and the recorder's old "off" does not flip it back.
    m.ask(true);
    assert_eq!(m.shown(), MicState::On);
    assert_eq!(m.heard(MicState::Off), MicState::On);
    // The recorder acted: blocked shows only now.
    assert_eq!(m.heard(MicState::Blocked), MicState::Blocked);
    // Turned off: off at once, a late "blocked" is ignored, then off is confirmed.
    m.ask(false);
    assert_eq!(m.shown(), MicState::Off);
    assert_eq!(m.heard(MicState::Blocked), MicState::Off);
    assert_eq!(m.heard(MicState::Off), MicState::Off);
    // Once acted on, reports are shown as they come (the device went away).
    let mut on = MicSwitch::new(true);
    assert_eq!(on.heard(MicState::On), MicState::On);
    assert_eq!(on.heard(MicState::Missing), MicState::Missing);
    assert!(on.wanted());
}

/// The frame that first shows the bar asks for one more whole paint at the next frame
/// (2026-12-04: the bar showed dark at its entrance, its first present before the show
/// not on screen); after that, a still bar paints only its time slot. Nothing shows: the
/// window stays hidden.
#[test]
fn the_frame_that_shows_the_bar_asks_for_a_whole_paint_after_it() {
    let renderer = software_renderer();
    let mut bar = hidden_bar(&renderer, ZONE, initial_state(), REDUCED_MOTION);
    let t0 = Instant::now();
    bar.show(t0);
    assert!(bar.frame(&renderer, t0, 0, 0.0).is_ok());
    assert!(bar.shown);
    assert_eq!(bar.placed.alpha, 0);
    assert!(bar.stale, "one more whole paint once it shows");
    assert!(bar.needs_frame(t0));
    assert!(bar.frame(&renderer, t0, 0, 0.0).is_ok());
    assert_eq!(bar.placed.alpha, 255);
    assert!(
        bar.stale,
        "first non-zero LWA_ALPHA frame schedules one whole paint while DWM composes it"
    );
    assert!(bar.frame(&renderer, t0, 0, 0.0).is_ok());
    assert!(!bar.stale);
}

/// Pause is greyed while the recording counts down and usable from time 0. When the time
/// or "Paused" needs another width the bar changes windows: the right edge and Stop stay
/// where they were and no window changes size. Nothing shows.
#[test]
fn a_new_width_changes_windows_and_stop_stays() {
    let renderer = software_renderer();
    let state = bar_state(0, RecMic::Off);
    let mut bar = hidden_bar(&renderer, ZONE, state, DARK);
    let t0 = Instant::now();
    let on_screen = |b: &ControlBar| b.bar.rect.translate(b.origin.x, b.origin.y);
    let cell = |b: &ControlBar, id| {
        let c = b.bar.controls.iter().find(|c| c.id == id).unwrap();
        (c.rect.translate(b.origin.x, b.origin.y), c.state)
    };
    bar.enter_counting(t0);
    assert!(bar.entered());
    assert_eq!(
        cell(&bar, ControlId::RecPause).1,
        ControlState::Disabled,
        "counting down"
    );
    for ms in [0, 4, 200, 400] {
        let at = t0 + Duration::from_millis(ms);
        assert!(bar.frame(&renderer, at, 0, 0.0).is_ok());
    }
    assert!(!bar.needs_frame(t0 + Duration::from_millis(401)));
    assert_eq!((bar.wins.len(), bar.swap.front()), (1, 0));
    let fitted = record_bar(ZONE, AREA, 100, &state).rect;
    assert_eq!(on_screen(&bar), fitted);
    let stop = cell(&bar, ControlId::RecStop).0;
    bar.show(t0 + Duration::from_secs(3));
    assert_eq!(cell(&bar, ControlId::RecPause).1, ControlState::Normal);
    // At 10:00 the time gains a digit: the other window takes the wider bar, the right
    // edge kept.
    let t1 = t0 + Duration::from_secs(4);
    assert_eq!(swap_through(&mut bar, &renderer, t1, 600_000), 0);
    let wider = on_screen(&bar);
    assert!(wider.width() > fitted.width(), "{wider:?}");
    assert_eq!(wider.right, fitted.right);
    assert_eq!(cell(&bar, ControlId::RecStop).0, stop);
    assert_eq!((bar.wins[0].rect, bar.wins[1].rect), (fitted, wider));
    // A pause makes it wider still, to fit "Paused"; the resume brings it back.
    let t2 = t1 + Duration::from_secs(1);
    let paused = RecordBarState {
        paused: true,
        elapsed_ms: 600_000,
        ..state
    };
    bar.set_state(paused, t2);
    assert_eq!(swap_through(&mut bar, &renderer, t2, 600_000), 1);
    let paused_at = on_screen(&bar);
    assert!(paused_at.width() > wider.width(), "{paused_at:?}");
    assert_eq!(paused_at.right, fitted.right);
    assert_eq!(cell(&bar, ControlId::RecStop).0, stop);
    let t3 = t2 + Duration::from_secs(1);
    bar.set_state(
        RecordBarState {
            paused: false,
            ..paused
        },
        t3,
    );
    assert_eq!(swap_through(&mut bar, &renderer, t3, 600_000), 0);
    assert_eq!(on_screen(&bar), wider);
}

/// Runs the frames of one change of windows from `t`, `elapsed_ms` into the recording,
/// checking each step: prepared and painted under the old window, revealed, then the
/// old window lets the pointer through and fades over 167 ms; at the end it hides and
/// is the spare. The old window's index.
fn swap_through(bar: &mut ControlBar, renderer: &Renderer, t: Instant, elapsed_ms: u64) -> usize {
    use windows::Win32::UI::WindowsAndMessaging::{
        GWL_EXSTYLE, GetWindowLongPtrW, WS_EX_TRANSPARENT,
    };
    let click_through = |h: HWND| {
        // SAFETY: plain call on our own window.
        unsafe { GetWindowLongPtrW(h, GWL_EXSTYLE) & WS_EX_TRANSPARENT.0 as isize != 0 }
    };
    let at = |ms: u64| t + Duration::from_millis(ms);
    let old = bar.swap.front();
    assert!(bar.swap.still());
    assert!(bar.frame(renderer, at(0), elapsed_ms, 0.0).is_ok());
    assert_eq!(bar.swap.front(), 1 - old, "prepared and painted");
    let (new_hwnd, old_hwnd) = (bar.wins[1 - old].host.hwnd(), bar.wins[old].host.hwnd());
    assert!(
        click_through(new_hwnd) && !click_through(old_hwnd),
        "the transparent spare stays click-through until Reveal"
    );
    assert_eq!(bar.wins[old].rect.right, bar.wins[1 - old].rect.right);
    assert!(bar.needs_frame(at(4)));
    assert!(bar.frame(renderer, at(4), elapsed_ms, 0.0).is_ok());
    assert!(
        !click_through(new_hwnd) && !click_through(old_hwnd),
        "Reveal clears click-through once the new window is visible"
    );
    assert!(bar.needs_frame(at(8)));
    assert!(bar.frame(renderer, at(8), elapsed_ms, 0.0).is_ok());
    assert!(
        click_through(old_hwnd),
        "the pointer goes to the new window"
    );
    assert!(!click_through(new_hwnd));
    assert!(!bar.swap.still(), "fading");
    assert!(bar.frame(renderer, at(100), elapsed_ms, 0.0).is_ok());
    assert!(!bar.swap.still());
    assert!(bar.frame(renderer, at(8 + 167), elapsed_ms, 0.0).is_ok());
    assert!(bar.swap.still(), "the old window hid");
    assert_eq!(bar.swap.other(), old);
    old
}

/// The bar by keyboard: Tab, Shift+Tab and the arrows move round the buttons, skipping
/// the time and a greyed switch; Enter and Space press the focused one, once per press;
/// Esc gives the focus back. A press on the bar's own surface asks for the focus, a
/// press on a button never does.
#[test]
fn the_bar_by_keyboard_moves_presses_and_gives_back() {
    const TAB: u16 = 0x09;
    const ENTER: u16 = 0x0D;
    const ESC: u16 = 0x1B;
    const SPACE: u16 = 0x20;
    const LEFT: u16 = 0x25;
    const RIGHT: u16 = 0x27;
    let state = bar_state(0, rec_mic(MicState::Blocked));
    let placed = record_bar(ZONE, AREA, 100, &state);
    let bar = placed.translate(-placed.rect.left, -placed.rect.top);

    let k = |vk, shift, ctrl, repeat| key_of(vk, shift, ctrl, repeat);
    assert_eq!(k(TAB, false, false, false), Some(BarKey::Next));
    assert_eq!(k(TAB, true, false, false), Some(BarKey::Previous));
    assert_eq!(k(RIGHT, false, false, true), Some(BarKey::Next));
    assert_eq!(k(LEFT, false, false, false), Some(BarKey::Previous));
    assert_eq!(k(ENTER, false, false, false), Some(BarKey::Press));
    assert_eq!(k(SPACE, false, false, false), Some(BarKey::Press));
    assert_eq!(k(SPACE, false, false, true), None, "held, it presses once");
    assert_eq!(k(ESC, false, false, false), Some(BarKey::Leave));
    assert_eq!(k(TAB, false, true, false), None);
    assert_eq!(k(u16::from(b'P'), false, false, false), None);

    let focus = |id| Some(KeyOutcome::Focus(id));
    assert_eq!(
        on_key(&bar, None, BarKey::Next),
        focus(ControlId::RecSystemSound)
    );
    assert_eq!(
        on_key(&bar, Some(ControlId::RecSystemSound), BarKey::Previous),
        focus(ControlId::RecStop),
        "wraps round"
    );
    assert_eq!(
        on_key(&bar, Some(ControlId::RecSystemSound), BarKey::Next),
        focus(ControlId::RecPause),
        "past the greyed microphone"
    );
    assert_eq!(
        on_key(&bar, Some(ControlId::RecStop), BarKey::Press),
        Some(KeyOutcome::Act(BarAction::Stop))
    );
    assert_eq!(on_key(&bar, None, BarKey::Press), None);
    assert_eq!(
        on_key(&bar, Some(ControlId::RecMicrophone), BarKey::Press),
        None,
        "a greyed switch does nothing"
    );
    assert_eq!(
        on_key(&bar, Some(ControlId::RecPause), BarKey::Leave),
        Some(KeyOutcome::GiveBack)
    );

    let centre = |id| {
        let r = bar
            .controls
            .iter()
            .find(|c| c.id == id)
            .map(|c| c.rect)
            .unwrap_or(bar.rect);
        Point {
            x: (r.left + r.right) / 2,
            y: (r.top + r.bottom) / 2,
        }
    };
    assert!(takes_focus(&bar, centre(ControlId::RecTime)));
    assert!(!takes_focus(&bar, centre(ControlId::RecPause)));
    assert!(!takes_focus(&bar, centre(ControlId::RecMicrophone)));
    let outside = Point {
        x: bar.rect.right + 5,
        y: bar.rect.top,
    };
    assert!(!takes_focus(&bar, outside));
}

/// Narrator hears the focused button by Snipping Tool's names, which follow
/// its state; with no focus, the toolbar itself.
#[test]
fn narrator_names_follow_each_button_and_its_state() {
    let mut state = bar_state(0, RecMic::On);
    let name = |s: &RecordBarState, id| described(s, Some(id)).name;
    assert_eq!(name(&state, ControlId::RecPause), "Pause recording");
    assert_eq!(name(&state, ControlId::RecStop), "Stop recording");
    assert_eq!(name(&state, ControlId::RecDiscard), "Discard recording");
    assert_eq!(
        name(&state, ControlId::RecSystemSound),
        "System audio unmuted. Select to mute system audio."
    );
    assert_eq!(
        name(&state, ControlId::RecMicrophone),
        "Microphone unmuted. Select to mute microphone."
    );
    let pause = described(&state, Some(ControlId::RecPause));
    assert_eq!(pause.role, ROLE_SYSTEM_PUSHBUTTON);
    assert_ne!(pause.state & STATE_SYSTEM_FOCUSED, 0);
    let mic = described(&state, Some(ControlId::RecMicrophone));
    assert_eq!(mic.role, ROLE_SYSTEM_CHECKBUTTON);
    assert_ne!(mic.state & STATE_SYSTEM_CHECKED, 0);

    state.paused = true;
    state.system_sound = false;
    state.mic = RecMic::Off;
    assert_eq!(name(&state, ControlId::RecPause), "Resume recording");
    assert_eq!(
        name(&state, ControlId::RecSystemSound),
        "System audio muted. Select to unmute system audio."
    );
    assert_eq!(
        name(&state, ControlId::RecMicrophone),
        "Microphone muted. Select to unmute microphone."
    );
    let off = described(&state, Some(ControlId::RecMicrophone));
    assert_eq!(off.state & STATE_SYSTEM_CHECKED, 0);

    state.mic = RecMic::Unavailable(MIC_BLOCKED);
    let greyed = described(&state, Some(ControlId::RecMicrophone));
    assert_eq!(greyed.name, MIC_BLOCKED);
    assert_ne!(greyed.state & STATE_SYSTEM_UNAVAILABLE.0, 0);

    let bar = described(&state, None);
    assert_eq!(bar.name, snip_render::RECORD_BAR_NAME);
    assert_eq!(bar.role, ROLE_SYSTEM_TOOLBAR);
}

/// A pause, a resume and each sound switch are said in Snipping Tool's words
/// whether the bar has the focus or not; the time and a greyed microphone say
/// nothing.
#[test]
fn state_changes_are_said_in_the_sheets_words() {
    let was = bar_state(1_000, RecMic::Off);
    let said = |now: RecordBarState| state_speech(&was, &now);
    let paused = RecordBarState {
        paused: true,
        ..was
    };
    assert_eq!(said(paused), ["Recording paused"]);
    assert_eq!(state_speech(&paused, &was), ["Recording resumed"]);
    assert_eq!(
        said(RecordBarState {
            system_sound: false,
            ..was
        }),
        ["System audio muted. Select to unmute system audio."]
    );
    let on = RecordBarState {
        mic: RecMic::On,
        ..was
    };
    assert_eq!(said(on), ["Microphone unmuted. Select to mute microphone."]);
    assert_eq!(
        state_speech(&on, &was),
        ["Microphone muted. Select to unmute microphone."]
    );
    assert!(
        said(RecordBarState {
            elapsed_ms: 2_000,
            ..was
        })
        .is_empty()
    );
    assert!(
        said(RecordBarState {
            mic: RecMic::Unavailable(MIC_BLOCKED),
            ..was
        })
        .is_empty()
    );
    assert!(
        state_speech(
            &on,
            &RecordBarState {
                mic: RecMic::Unavailable(MIC_MISSING),
                ..was
            }
        )
        .is_empty()
    );
}

#[test]
fn morph_reveal_handles_away_restore_leave_and_early_show() {
    let renderer = software_renderer();
    let make = || hidden_bar(&renderer, ZONE, initial_state(), LIGHT);
    let t0 = Instant::now();
    let at = |ms: u64| t0 + Duration::from_millis(ms);

    // 1. Minimising during MorphReveal::Waiting hides the unrevealed window, then restoring
    //    during the countdown brings the counting bar into view.
    let mut bar = make();
    bar.enter_counting_after(Duration::from_millis(195), t0);
    assert!(!bar.gone(t0), "not gone while waiting to reveal");
    assert!(bar.frame(&renderer, t0, 0, 0.0).is_ok());
    assert!(bar.shown);
    bar.set_away(true, at(50));
    assert!(!bar.shown, "pre-warmed window hidden when away");
    assert!(bar.morph_reveal.is_none());
    assert!(bar.frame(&renderer, at(60), 0, 0.0).is_ok());
    assert!(!bar.shown);
    bar.set_away(false, at(100));
    assert!(bar.needs_frame(at(100)));
    assert!(bar.frame(&renderer, at(100), 0, 0.0).is_ok());
    assert!(
        bar.on_screen(),
        "restoring the window shows the counting bar"
    );

    // 2. Cancelling (leave) during MorphReveal::Waiting hides cleanly and reports gone.
    let mut bar = make();
    bar.enter_counting_after(Duration::from_millis(195), t0);
    assert!(bar.frame(&renderer, t0, 0, 0.0).is_ok());
    assert!(bar.shown);
    bar.leave(at(40));
    assert!(!bar.shown);
    assert!(bar.gone(at(40)));

    // 3. Countdown off + fast prepare: show() during MorphReveal::Waiting enables Pause
    //    without cutting short the morph reveal delay.
    let mut bar = make();
    bar.enter_counting_after(Duration::from_millis(195), t0);
    assert!(bar.frame(&renderer, t0, 0, 0.0).is_ok());
    assert!(bar.frame(&renderer, at(4), 0, 0.0).is_ok());
    bar.show(at(100));
    assert!(!bar.counting, "Pause enabled once recording starts");
    assert!(!bar.on_screen(), "still waiting for morph reveal");
    assert!(bar.needs_frame(at(100)), "repaints pre-warmed swap chain");
    assert!(bar.frame(&renderer, at(100), 0, 0.0).is_ok());
    assert!(!bar.on_screen());
    assert!(bar.frame(&renderer, at(195), 0, 0.0).is_ok());
    assert!(bar.on_screen(), "reveals in place at morph completion");
}

#[test]
fn the_bar_becomes_opaque_with_countdown_or_motion_off() {
    let renderer = software_renderer();
    let state = initial_state();
    let t0 = Instant::now();
    let at = |ms: u64| t0 + Duration::from_millis(ms);
    let mut bar = hidden_bar(&renderer, ZONE, state, REDUCED_MOTION);
    bar.enter_counting_after(Duration::from_millis(195), t0);
    assert!(bar.frame(&renderer, t0, 0, 0.0).is_ok());
    assert_eq!(bar.placed.alpha, 0, "its first picture stays unseen");
    assert!(bar.frame(&renderer, at(4), 0, 0.0).is_ok());
    assert!(bar.settled);
    assert!(bar.on_screen());
    assert_eq!(bar.placed.alpha, 255, "frame 2 reveals straight to opaque");
    let mut bar = hidden_bar(&renderer, ZONE, state, DARK);
    bar.show_primed(t0);
    assert!(bar.frame(&renderer, t0, 0, 0.0).is_ok());
    assert!(bar.frame(&renderer, at(4), 0, 0.0).is_ok());
    assert!(bar.frame(&renderer, at(50), 0, 0.0).is_ok());
    assert_eq!(bar.placed.alpha, 255);
    assert!(bar.on_screen());
}

#[test]
fn morph_reveal_follow_and_slot_ticks_keep_full_bar_painted() {
    let renderer = software_renderer();
    let mut zone = Rect {
        left: 200,
        top: 150,
        right: 860,
        bottom: 638,
    };
    let mut bar = hidden_bar(&renderer, zone, initial_state(), DARK);
    let t0 = Instant::now();
    let at = |ms: u64| t0 + Duration::from_millis(ms);
    bar.enter_counting_after(Duration::from_millis(195), t0);
    assert!(bar.needs_frame(t0), "shows unseen");
    assert!(bar.frame(&renderer, t0, 0, 0.0).is_ok());
    assert!(bar.needs_frame(at(4)), "paints its second picture");
    assert!(bar.frame(&renderer, at(4), 0, 0.0).is_ok());
    assert_eq!(bar.placed.alpha, 0);
    assert!(!bar.stale);
    assert!(!bar.needs_frame(at(100)), "quiet while waiting for reveal");
    assert!(bar.needs_frame(at(195)), "wakes at reveal time");
    assert!(bar.frame(&renderer, at(195), 0, 0.0).is_ok());
    assert_eq!(bar.placed.alpha, 0);
    assert!(bar.needs_frame(at(210)), "goes on fading in");
    assert!(bar.frame(&renderer, at(210), 0, 0.0).is_ok());
    assert!((1..255).contains(&bar.placed.alpha), "fades in");
    assert!(
        bar.stale,
        "first non-zero alpha frame after MorphReveal must trigger a whole paint"
    );
    assert!(bar.frame(&renderer, at(214), 0, 0.0).is_ok());
    assert!(!bar.stale);
    assert!(bar.frame(&renderer, at(240), 0, 0.0).is_ok());
    assert_eq!(bar.placed.alpha, 255);
    assert!(bar.morph_reveal.is_none());

    bar.show(at(3_000));
    assert!(bar.frame(&renderer, at(3_000), 0, 0.0).is_ok());
    assert!(!bar.stale);

    for step in 1..=8u32 {
        zone.right = 860 + (step as i32) * 42;
        zone.bottom = 638 + (step as i32) * 26;
        let t = at(3_100 + u64::from(step) * 16);
        bar.follow(zone, AREA, 100, t);
        assert!(
            bar.frame(&renderer, t, 100 + u64::from(step) * 16, 0.0)
                .is_ok()
        );
    }

    let assert_controls_painted = |bar: &mut ControlBar, label: &str| {
        let control = |id| bar.bar.controls.iter().find(|c| c.id == id).unwrap().rect;
        let (stop, sound, time) = (
            control(ControlId::RecStop),
            control(ControlId::RecSystemSound),
            control(ControlId::RecTime),
        );
        assert!(
            stop.left >= time.right && sound.left >= time.right,
            "controls checked must lie outside RecTime"
        );
        let bmp = bar
            .front_mut()
            .host
            .target_mut()
            .expect("target")
            .read_back()
            .expect("read_back");
        let has_opaque_in = |r: Rect| {
            (r.top..r.bottom).any(|y| {
                (r.left..r.right)
                    .any(|x| bmp.pixel(x as u32, y as u32).is_some_and(|px| px[3] > 200))
            })
        };
        assert!(
            has_opaque_in(stop),
            "{label}: RecStop accent pill outside RecTime must stay painted"
        );
        assert!(
            has_opaque_in(sound),
            "{label}: RecSystemSound outside RecTime must stay painted"
        );
    };

    // 4. Drive multiple `slot_due` ticks (the clock's seconds: the dot pulses in a layer
    //    of its own) across both buffers of the 2-buffer swap chain; every buffer must
    //    keep all controls outside RecTime painted (never blank).
    for tick in 1..=6u64 {
        let ms = 3_000 + tick * 1_000;
        let t = at(ms);
        assert!(!bar.stale, "tick {tick} runs on the slot_due path");
        assert!(bar.needs_frame(t), "tick {tick} wakes on slot_due");
        assert!(bar.frame(&renderer, t, ms - 3_000, 0.0).is_ok());
        assert_controls_painted(&mut bar, &format!("slot tick {tick}"));
    }
}

/// While the recording runs and nothing changes, the bar paints and presents only when
/// its clock ticks: the dot's pulse runs in its own layer, on the compositor's clock.
/// Nothing shows: the window stays hidden.
#[test]
fn a_running_recording_repaints_the_bar_only_when_the_clock_ticks() {
    use snip_render::DotOpacity;
    let renderer = software_renderer();
    let mut bar = hidden_bar(&renderer, ZONE, initial_state(), DARK);
    let t0 = Instant::now();
    bar.show(t0);
    // The entrance, then three seconds of a still recording, looked at every 4 ms.
    let mut woken = Vec::new();
    for ms in (0..=3_000u64).step_by(4) {
        let t = t0 + Duration::from_millis(ms);
        if !bar.needs_frame(t) {
            continue;
        }
        assert!(bar.frame(&renderer, t, ms, 0.0).is_ok());
        if ms > 600 {
            woken.push(ms);
        }
    }
    assert_eq!(woken, [1_000, 2_000, 3_000], "frames after the entrance");
    assert!(bar.dot_layer, "the dot has its own layer");
    let since = bar.since;
    let shown = bar
        .front_mut()
        .host
        .target_mut()
        .and_then(|t| t.dot_shown());
    assert!(
        matches!(shown, Some(DotOpacity::Pulse { since: s, .. }) if s == since),
        "the dot pulses from the recording's start: {shown:?}"
    );
    // Between two ticks it sleeps until the next one.
    let t = t0 + Duration::from_millis(3_400);
    assert!(!bar.needs_frame(t));
    assert_eq!(bar.next_due(), Some(t0 + Duration::from_millis(4_000)));
}

/// The frame that first shows a tooltip asks for one more paint on the next frame (so
/// its flip-model swap chain does not stay blank after presenting while hidden); after
/// that repaint it settles. Nothing shows: both windows keep a no-op show hook.
#[test]
fn the_frame_that_shows_a_tooltip_asks_for_a_paint_after_it() {
    let renderer = software_renderer();
    let mut bar = hidden_bar(&renderer, ZONE, initial_state(), REDUCED_MOTION);
    let t0 = Instant::now();
    bar.show(t0);
    // Show and settle the bar itself first.
    assert!(bar.frame(&renderer, t0, 0, 0.0).is_ok());
    assert!(bar.frame(&renderer, t0, 0, 0.0).is_ok());
    // Prepare a tooltip layer with a no-op show hook so nothing shows on the desktop.
    let tip_window = Rect {
        left: 0,
        top: 0,
        right: 80,
        bottom: 40,
    };
    let Ok(mut layer) = Layer::new(&renderer, w!("Facet test tooltip"), tip_window) else {
        panic!("no tooltip layer");
    };
    layer.show_window = |_| {};
    bar.tip = Some((
        Tooltip {
            text: "".into(),
            rect: tip_window,
            crumb: None,
        },
        layer,
    ));
    bar.rest = Some((ControlId::RecStop, t0));
    let hover_at = t0 + bar.hover_time;
    assert!(bar.tip_due(hover_at));
    assert!(bar.tip_frame(&renderer, hover_at).is_ok());
    assert!(bar.tip.as_ref().is_some_and(|(_, l)| l.shown()));
    assert!(bar.tip_stale, "one more paint once the tooltip shows");
    assert!(bar.needs_frame(hover_at));
    assert!(bar.tip_frame(&renderer, hover_at).is_ok());
    assert!(!bar.tip_stale);
}

#[test]
fn bar_started_away_with_morph_reveal_stays_hidden_until_restored() {
    let renderer = software_renderer();
    let mut bar = hidden_bar(&renderer, ZONE, initial_state(), DARK);
    bar.present_immediate = true;
    let t0 = Instant::now();
    bar.set_away(true, t0);
    bar.enter_counting_after(Duration::from_millis(220), t0);
    for ms in [0, 16, 220, 300] {
        let t = t0 + Duration::from_millis(ms);
        assert!(bar.frame(&renderer, t, 0, 0.0).is_ok());
        assert!(!bar.shown, "bar showed at {ms} ms while target was away");
    }
    let restore = t0 + Duration::from_millis(400);
    bar.set_away(false, restore);
    assert!(bar.needs_frame(restore));
    assert!(
        bar.frame(&renderer, restore + Duration::from_millis(83), 0, 0.0)
            .is_ok()
    );
    assert!(bar.shown);
}
