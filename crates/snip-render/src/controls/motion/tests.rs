use snip_geometry::{Mode, Monitor, MonitorId, Point, Rect};

use super::super::{TextMenuKind, capture_bar, color_picker_bar, text_menu};
use super::*;

fn bar() -> Bar {
    capture_bar(&monitor(), Mode::Rectangle, false, false, false, false)
}

fn picker_bar() -> Bar {
    color_picker_bar(
        &monitor(),
        [1, 2, 3, 0xff],
        super::super::ColorFormat::Hex,
        true,
    )
}

/// Animations that have shown `bar` since a second before `now`: its entrance is over.
fn settled(bar: &Bar, now: Instant) -> BarAnimations {
    let mut a = BarAnimations::new(true);
    a.update(bar, None, now - Duration::from_secs(1));
    a
}

fn a_flyout() -> Flyout {
    text_menu(
        TextMenuKind::Word,
        Point { x: 100, y: 100 },
        monitor().bounds,
        100,
    )
}

fn monitor() -> Monitor {
    Monitor {
        id: MonitorId(1),
        bounds: Rect {
            left: 0,
            top: 0,
            right: 800,
            bottom: 600,
        },
        scale_percent: 100,
        hdr: false,
    }
}

fn rect_of(bar: &Bar, id: ControlId) -> Option<Rect> {
    bar.controls.iter().find(|c| c.id == id).map(|c| c.rect)
}

#[test]
fn the_capture_bar_morphs_between_its_photo_and_video_layouts() {
    let now = Instant::now();
    let photo = capture_bar(&monitor(), Mode::Rectangle, false, true, false, false);
    let video = capture_bar(&monitor(), Mode::Rectangle, false, true, true, false);
    assert!(video.rect.width() < photo.rect.width());
    let mut a = settled(&photo, now);
    a.update(&video, None, now);
    let at = |ms: u64| a.motion(now + Duration::from_millis(ms)).bar_morph;
    // It starts from the Photo layout, the pill on Photo...
    let start = at(0).unwrap();
    assert_eq!(start.panel(&video), RectF::from(photo.rect));
    let photo_side = rect_of(&photo, ControlId::Photo).map(RectF::from);
    assert_eq!(start.pill(&video), photo_side);
    assert!(a.running(now + MORPH - Duration::from_millis(1)));
    assert_eq!(at(MORPH.as_millis() as u64), None);
    assert!(!a.running(now + MORPH));
    // Back to Photo halfway: from where it got to, no jump.
    let back = now + MORPH / 2;
    let was = a.motion(back).bar_morph.unwrap().panel(&video);
    a.update(&photo, None, back);
    let m = a.motion(back).bar_morph.unwrap();
    let is = m.panel(&photo);
    assert!((is.left - was.left).abs() <= 1.0 && (is.right - was.right).abs() <= 1.0);
    // No morph with Windows' "Animation effects" off, nor for a change of look only.
    let mut off = BarAnimations::new(false);
    off.update(&photo, None, now);
    off.update(&video, None, now);
    assert_eq!(off.motion(now).bar_morph, None);
    let mut hovered = video.clone();
    hovered.controls[0].state = ControlState::Hovered;
    let mut b = settled(&video, now);
    b.update(&hovered, None, now);
    assert_eq!(b.motion(now).bar_morph, None);
}

#[test]
fn quick_markup_s_toolbar_and_the_start_bar_take_each_other_s_place() {
    let toolbar = super::super::markup_toolbar(
        super::super::ToolbarKind::Overlay,
        100,
        snip_draw::Tool::Select,
        &snip_draw::default_style(),
        false,
        false,
        super::super::TextTools::Hidden,
        super::super::RecordAction::Hidden,
    );
    let selection = Rect {
        left: 100,
        top: 100,
        right: 400,
        bottom: 300,
    };
    let mut start = super::super::start_bar(
        selection,
        monitor().bounds,
        100,
        &super::super::StartBarState {
            size: selection.size(),
            system_sound: true,
            mic: super::super::RecMic::Off,
        },
    );
    let now = Instant::now();
    let photo_bar =
        super::super::capture_bar(&monitor(), Mode::Rectangle, true, true, false, false);
    let mut video_bar =
        super::super::capture_bar(&monitor(), Mode::Rectangle, true, true, true, false);
    let mut a = settled(&photo_bar, now);
    a.set_toolbar(Some(&toolbar), now - Duration::from_secs(1));
    a.set_toolbar(Some(&start), now);
    a.update(&video_bar, Some(&start), now);
    let m = a.motion(now);
    assert!(m.toolbar_ghost.is_none());
    assert!(m.toolbar_entrance.is_none());
    let morph = m.toolbar_morph.expect("standing strip morph");
    assert_eq!(morph.from.rect, toolbar.rect);
    assert_eq!(morph.t, 0.0);
    assert!(a.running(now + Duration::from_millis(100)));

    // Mid-flight progress matches the capture bar's glide() curve identically and reverses cleanly.
    let mid_t = now + Duration::from_millis(100);
    let m_mid = a.motion(mid_t);
    let bar_mid = m_mid.bar_morph.expect("top capture bar morph");
    let mid = m_mid.toolbar_morph.expect("mid-flight strip morph");
    assert_eq!(
        mid.t, bar_mid.t,
        "standing pill and capture bar must share the exact 250 ms glide() curve"
    );
    let panel_before = mid.panel(&start);
    a.set_toolbar(Some(&toolbar), mid_t);
    let rev = a.motion(mid_t).toolbar_morph.expect("reversed morph");
    assert_eq!(rev.from.rect, start.rect);
    assert_eq!(
        rev.panel(&toolbar),
        panel_before,
        "mid-flight reversal must preserve panel rect"
    );
    assert!(
        a.motion(mid_t + MORPH).toolbar_morph.is_none(),
        "morph finishes within MORPH (250 ms)"
    );

    // Holding Close on the capture bar must leave the Start bar's cancel button alone.
    let cancel = start.controls.len() - 2;
    let close = video_bar
        .controls
        .iter()
        .position(|c| c.id == ControlId::Close)
        .unwrap();
    video_bar.controls[close].state = ControlState::Pressed;
    let held = mid_t + Duration::from_secs(1);
    a.update(&video_bar, Some(&start), held);
    a.update(&video_bar, Some(&start), held + STATE_BLEND);
    let now = held + STATE_BLEND;
    assert!(a.motion(now).blend(start.controls[cancel].id).is_none());
    assert!(!a.running(now));
    start.controls[cancel].state = ControlState::Hovered;
    a.update(&video_bar, Some(&start), now);
    assert!(a.motion(now).blend(ControlId::Close).is_none());
}

#[test]
fn the_bar_enters_with_its_first_frame_as_a_popup() {
    // Every element that appears animates: the bar fades in over 83 ms and slides down
    // on Windows' popup curve, landing on whole pixels within the fade, usable from the
    // first frame.
    let now = Instant::now();
    let mut a = BarAnimations::new(true);
    a.update(&bar(), None, now);
    let at = |ms: u64| a.motion(now + Duration::from_millis(ms)).bar_entrance;
    assert_eq!(
        at(0),
        Some(Appear {
            opacity: 0.0,
            slide: 0.0,
            reveal: 1.0,
        })
    );
    assert!(at(20).is_some_and(|e| e.slide > 0.6 && e.slide < 1.0));
    assert!(at(41).is_some_and(|e| (e.opacity - 41.0 / 83.0).abs() < 0.01));
    // In place and opaque at 83 ms: nothing is left to paint, though the curve runs on.
    assert!(at(82).is_some_and(|e| e.slide == 1.0));
    assert!(a.running(now + Duration::from_millis(82)));
    assert_eq!(a.motion(now + Duration::from_millis(83)), Motion::SETTLED);
    assert!(!a.running(now + Duration::from_millis(83)));
}

#[test]
fn a_bar_replaced_by_another_leaves_while_the_new_one_enters() {
    // The overlay's capture bar and the colour picker's bar change places.
    let now = Instant::now();
    let capture = bar();
    let mut a = settled(&capture, now);
    let picker = picker_bar();
    a.update(&picker, None, now);
    let m = a.motion(now);
    assert_eq!(
        m.bar_entrance,
        Some(Appear {
            opacity: 0.0,
            slide: 0.0,
            reveal: 1.0,
        })
    );
    let ghost = m.bar_ghost.as_ref().map(|(b, e)| (b.rect, *e));
    assert_eq!(ghost, Some((capture.rect, Appear::IN)));
    // It fades out evenly over 83 ms while it slides back up on the accelerate curve,
    // slow first; faded out, it is gone.
    let half = a.motion(now + MOVING_FADE / 2).bar_ghost.map(|(_, e)| e);
    assert!(
        half.is_some_and(|e| (e.opacity - 0.5).abs() < 0.01 && e.slide > 0.9 && e.slide < 1.0),
        "{half:?}"
    );
    assert_eq!(a.motion(now + MOVING_FADE).bar_ghost, None);
    // Back to the capture bar halfway through its fade: it comes back from where it got
    // to, while the picker's bar goes from where it is.
    let back = now + MOVING_FADE / 2;
    let picker_then = a.motion(back).bar_entrance;
    a.update(&capture, None, back);
    let m = a.motion(back);
    assert_eq!(m.bar_entrance, half);
    assert_eq!(
        m.bar_ghost.map(|(b, e)| (b.rect, Some(e))),
        Some((picker.rect, picker_then.or(Some(Appear::IN))))
    );
}

#[test]
fn the_menu_fades_out_over_167_ms_and_comes_back_from_where_it_got_to() {
    let now = Instant::now();
    let mut bar = bar();
    let mut a = settled(&bar, now);
    bar.menu.open = true;
    a.update(&bar, None, now);
    // Closed early in its opening: gone for input, it fades out as far as it was
    // revealed.
    let closed = now + MENU_OPEN / 8;
    let reached = a.motion(closed).menu_reveal.unwrap();
    bar.menu.open = false;
    a.update(&bar, None, closed);
    let m = a.motion(closed);
    assert_eq!(m.menu_reveal, None);
    let ghost = m.menu_ghost.as_ref().map(|(g, a)| (g.rect, *a));
    let start = Appear {
        opacity: 1.0,
        slide: 1.0,
        reveal: reached,
    };
    assert_eq!(ghost, Some((bar.menu.rect, start)));
    let half = a
        .motion(closed + CLOSE / 2)
        .menu_ghost
        .map(|(_, a)| a.opacity);
    assert!(
        half.is_some_and(|o| (o - 0.5).abs() < 0.01),
        "evenly: {half:?}"
    );
    assert!(a.menu_closing(closed + CLOSE - Duration::from_millis(1)));
    assert_eq!(a.motion(closed + CLOSE).menu_ghost, None);
    // Opened again while it fades: from how it looked, no jump, no new unrolling.
    let again = closed + CLOSE / 2;
    bar.menu.open = true;
    a.update(&bar, None, again);
    let m = a.motion(again);
    assert_eq!(m.menu_ghost, None);
    assert_eq!(m.menu_fade, half);
    assert!(m.menu_reveal.is_some_and(|r| (r - reached).abs() < 1e-6));
    assert_eq!(a.motion(again + MENU_OPEN), Motion::SETTLED);
    // Opened again once it has gone: revealed from its top.
    bar.menu.open = false;
    a.update(&bar, None, again + MENU_OPEN);
    let later = again + MENU_OPEN + CLOSE;
    bar.menu.open = true;
    a.update(&bar, None, later);
    assert_eq!(a.motion(later).menu_reveal, Some(0.0));
    assert_eq!(a.motion(later).menu_fade, None);
}

#[test]
fn a_press_shows_at_once_and_its_release_blends() {
    let now = Instant::now();
    let mut bar = bar();
    let mut a = settled(&bar, now);
    let id = bar.controls[0].id;
    bar.controls[0].state = ControlState::Hovered;
    a.update(&bar, None, now);
    bar.controls[0].state = ControlState::Pressed;
    a.update(&bar, None, now + Duration::from_millis(20));
    assert!(
        a.motion(now + Duration::from_millis(20))
            .blend(id)
            .is_none()
    );
    let up = now + Duration::from_millis(200);
    bar.controls[0].state = ControlState::Hovered;
    a.update(&bar, None, up);
    let back = a.motion(up + Duration::from_millis(20)).blend(id).copied();
    assert!(
        back.is_some_and(|b| b.from == ControlState::Pressed && b.t < 1.0),
        "{back:?}"
    );
}

#[test]
fn settled_at_once_when_animations_are_off() {
    let now = Instant::now();
    let mut a = BarAnimations::new(false);
    let mut bar = bar();
    a.update(&bar, None, now);
    bar.menu.open = true;
    bar.controls[0].state = ControlState::Hovered;
    a.update(&bar, None, now);
    assert_eq!(a.motion(now), Motion::SETTLED);
}

#[test]
fn the_outline_pulses_once_then_settles() {
    // Up over 83 ms, down over 250 ms, both on cubic-bezier(0, 0, 0, 1).
    let now = Instant::now();
    let mut a = settled(&bar(), now);
    a.flash(now);
    let at = |ms: u64| a.motion(now + Duration::from_millis(ms)).border_flash;
    assert_eq!(at(0), Some(0.0));
    // Full at the top of the pulse, dropping quickly after it, gone once over.
    assert!(at(83).is_some_and(|f| f > 0.99), "{:?}", at(83));
    assert!(at(150).is_some_and(|f| f > 0.0 && f < 0.5), "{:?}", at(150));
    assert!(at(300).is_some_and(|f| f > 0.0), "{:?}", at(300));
    assert_eq!(at(333), None);
    assert!(a.running(now + Duration::from_millis(332)));
    assert!(!a.running(now + Duration::from_millis(333)));

    let mut a = BarAnimations::new(false);
    a.flash(now);
    let at = |ms: u64| a.motion(now + Duration::from_millis(ms)).border_flash;
    assert_eq!(at(0), Some(1.0));
    assert_eq!(at(249), Some(1.0));
    assert_eq!(at(250), None);
    assert!(a.running(now + Duration::from_millis(100)));
}

#[test]
fn a_hint_fades_in_and_out_over_167_ms() {
    // Windows' TAS_FADEIN and TAS_FADEOUT, linear.
    let now = Instant::now();
    let ms = |n: u64| now + Duration::from_millis(n);
    let mut a = BarAnimations::new(true);
    a.show_hint(now);
    let o = a.hint_opacity(now).unwrap();
    assert_eq!((o.from, o.to), (0.0, 1.0));
    assert!(o.done(ms(167)));
    assert_eq!(o.at(ms(167)), 1.0);
    assert!(!a.running(ms(40)));
    a.show_hint(ms(40));
    assert_eq!(a.hint_opacity(ms(40)), Some(o));
    a.show_hint(ms(500));
    assert_eq!(a.hint_opacity(ms(500)), Some(o));

    a.hide_hint(ms(1000), true);
    let out = a.hint_opacity(ms(1000)).unwrap();
    assert_eq!((out.from, out.to), (1.0, 0.0));
    assert!(!a.running(ms(1100)));
    assert_eq!(a.hint_opacity(ms(1167)), None);

    // Shown again while it fades out: on from where it got to. Without a fade: gone at once.
    a.show_hint(ms(2000));
    a.hide_hint(ms(2083), true);
    let out = a.hint_opacity(ms(2123)).unwrap();
    a.show_hint(ms(2123));
    assert_eq!(a.hint_opacity(ms(2123)).unwrap().from, out.at(ms(2123)));
    a.hide_hint(ms(2170), false);
    assert_eq!(a.hint_opacity(ms(2170)), None);

    a.show_hint(ms(3000));
    a.set_enabled(false);
    assert_eq!(a.hint_opacity(ms(3040)), Some(HintOpacity::full(ms(3040))));
    a.hide_hint(ms(3050), true);
    assert_eq!(a.hint_opacity(ms(3050)), None);
    a.show_hint(ms(3060));
    assert_eq!(a.hint_opacity(ms(3060)), Some(HintOpacity::full(ms(3060))));
    a.set_enabled(true);
    a.hide_hint(ms(3070), true);
    a.set_enabled(false);
    assert_eq!(a.hint_opacity(ms(3080)), None);

    // Hint (167 ms) and zone line (83 ms) share linear math with their own full durations.
    let hint = HintOpacity {
        from: 0.0,
        to: 1.0,
        since: now,
    };
    let line = super::super::LineOpacity {
        from: 0.0,
        to: 1.0,
        since: now,
    };
    assert!((hint.at(ms(83)) - 83.0 / 167.0).abs() < 1e-4 && line.at(ms(83)) == 1.0);
    assert!(!hint.done(ms(83)) && line.done(ms(83)));
    let (hc, lc) = (hint.curve(), line.curve());
    assert!((hc.duration - 0.167).abs() < 1e-6 && (lc.duration - 0.083).abs() < 1e-6);
    assert!(
        (hc.pieces[0].linear - 1.0 / 0.167).abs() < 1e-4
            && (lc.pieces[0].linear - 1.0 / 0.083).abs() < 1e-4
    );
    assert_eq!(HintOpacity::full(now), HintOpacity::full(ms(50)));
    assert_eq!(
        super::super::LineOpacity::full(now),
        super::super::LineOpacity::full(ms(50))
    );
    assert!(HintOpacity::full(now).curve().pieces.is_empty());
    assert_ne!(
        hint,
        HintOpacity {
            since: ms(1),
            ..hint
        }
    );
    let rev = hint.towards(0.0, ms(83));
    assert!(!rev.done(ms(83 + 82)) && rev.done(ms(83 + 83)));
    assert!((rev.curve().pieces[0].linear + 1.0 / 0.167).abs() < 1e-4);
}

#[test]
fn a_closed_flyout_loses_input_and_can_reopen_during_its_fade() {
    let now = Instant::now();
    let mut a = settled(&bar(), now);
    let f = a_flyout();
    a.set_flyout(Some(&f), now);
    let at = |a: &BarAnimations, ms: u64| a.motion(now + Duration::from_millis(ms)).flyout_reveal;
    assert_eq!(at(&a, 0), Some(0.0));
    assert!(a.running(now + Duration::from_millis(82)));
    assert!(!a.running(now + Duration::from_millis(83)));
    // Closed, it is gone for input and fades out evenly over 83 ms while it slides
    // back on accelerate; opened again meanwhile, it comes back from there; once gone,
    // it opens from the start.
    let ghost = |a: &BarAnimations, ms: u64| {
        a.motion(now + Duration::from_millis(ms))
            .flyout_ghost
            .map(|(g, t)| (g.kind, t))
    };
    a.set_flyout(None, now + Duration::from_millis(300));
    assert_eq!(at(&a, 300), None);
    assert_eq!(ghost(&a, 300), Some((f.kind, Appear::IN)));
    let half = ghost(&a, 341).map(|(_, t)| t);
    assert!(!a.flyout_open());
    a.set_flyout(Some(&f), now + Duration::from_millis(341));
    assert_eq!(at(&a, 341), half.map(|t| t.opacity));
    let slide = a.motion(now + Duration::from_millis(341)).flyout_slide;
    assert_eq!(slide, half.map(|t| t.slide));
    assert_eq!(ghost(&a, 341), None);
    a.set_flyout(None, now + Duration::from_millis(1000));
    assert_eq!(ghost(&a, 1083), None);
    assert!(!a.running(now + Duration::from_millis(1083)));
    a.set_flyout(Some(&f), now + Duration::from_millis(1200));
    assert_eq!(at(&a, 1200), Some(0.0));
}

#[test]
fn the_toolbar_fades_and_slides_in_on_windows_popup_timing() {
    // Windows' TAS_SHOWPOPUP, as WinUI's PopupThemeTransition
    // plays it, the fade started at once.
    let now = Instant::now();
    let mut a = settled(&bar(), now);
    let strip = bar();
    a.set_toolbar(Some(&strip), now);
    let at = |a: &BarAnimations, ms: u64| {
        a.motion(now + Duration::from_millis(ms))
            .toolbar_entrance
            .map(|e| (e.opacity, e.slide))
    };
    assert_eq!(at(&a, 0), Some((0.0, 0.0)));
    // Linear fade over 83 ms; the slide on cubic-bezier(0.1, 0.9, 0.2, 1) over 367 ms,
    // aimed past its place: in place before the fade is over, and then it is done.
    assert!(at(&a, 20).is_some_and(|(_, s)| s > 0.6 && s < 1.0));
    assert!(at(&a, 41).is_some_and(|(o, _)| (o - 41.0 / 83.0).abs() < 0.01));
    assert!(at(&a, 82).is_some_and(|(o, s)| o < 1.0 && s == 1.0));
    assert_eq!(at(&a, 83), None);
    assert!(a.running(now + Duration::from_millis(82)));
    assert!(!a.running(now + Duration::from_millis(83)));
    // Told again while shown, it does not start over; hidden, it fades out and slides
    // back; shown once gone, it enters again.
    a.set_toolbar(Some(&strip), now + Duration::from_millis(400));
    assert_eq!(at(&a, 400), None);
    a.set_toolbar(None, now + Duration::from_millis(500));
    let ghost = a.motion(now + Duration::from_millis(500)).toolbar_ghost;
    assert!(ghost.is_some_and(|(b, e)| b.rect == strip.rect && e.opacity == 1.0));
    assert!(
        a.motion(now + Duration::from_millis(667))
            .toolbar_ghost
            .is_none()
    );
    a.set_toolbar(Some(&strip), now + Duration::from_millis(700));
    assert_eq!(at(&a, 700), Some((0.0, 0.0)));
    // Off with Windows' "Animation effects": in place at once, gone at once.
    let mut off = BarAnimations::new(false);
    off.update(&bar(), None, now);
    off.set_toolbar(Some(&strip), now);
    assert_eq!(off.motion(now), Motion::SETTLED);
    off.set_toolbar(None, now);
    assert_eq!(off.motion(now), Motion::SETTLED);
}

#[test]
fn running_tracks_the_copy_check_and_menu_motion() {
    let now = Instant::now();
    let mut picker = picker_bar();
    let mut copy = settled(&picker, now);
    for c in &mut picker.controls {
        c.copied = c.id == ControlId::HexValue;
    }
    copy.update(&picker, None, now);
    let fades = copy.motion(now + Duration::from_millis(100)).copy_fades;
    assert_eq!(
        fades.iter().map(|f| f.id).collect::<Vec<_>>(),
        [ControlId::HexValue]
    );
    assert!(!copy.running(now + Duration::from_millis(250)));
    let mut menu = BarAnimations::new(true);
    let mut bar = bar();
    menu.update(&bar, None, now);
    bar.menu.open = true;
    bar.controls[0].state = ControlState::Hovered;
    menu.update(&bar, None, now);
    for (case, a) in [("copy", copy), ("menu", menu)] {
        for ms in (0..300).step_by(7) {
            let t = now + Duration::from_millis(ms);
            assert_eq!(
                a.running(t),
                a.motion(t) != Motion::SETTLED,
                "{case} at {ms} ms"
            );
        }
    }
}

#[test]
fn a_tooltip_fades_in_and_out_over_167_ms_as_the_hint() {
    let now = Instant::now();
    let mut a = settled(&bar(), now);
    let tip = Tooltip {
        text: "Copy".into(),
        rect: Rect {
            left: 10,
            top: 10,
            right: 60,
            bottom: 40,
        },
        crumb: None,
    };
    a.set_tooltip(Some(&tip), now);
    let fade = |a: &BarAnimations, ms: u64| a.motion(now + Duration::from_millis(ms));
    assert_eq!(fade(&a, 0).tooltip_fade, Some(0.0));
    let half = fade(&a, 83).tooltip_fade;
    assert!(
        half.is_some_and(|o| (o - 83.0 / 167.0).abs() < 0.01),
        "{half:?}"
    );
    assert_eq!(fade(&a, 167).tooltip_fade, None);
    // Another button's tooltip takes its place without a new fade.
    let other = Tooltip {
        text: "Close".into(),
        ..tip.clone()
    };
    a.set_tooltip(Some(&other), now + Duration::from_millis(300));
    assert_eq!(fade(&a, 300).tooltip_fade, None);
    // It goes: gone for input, it fades out linearly.
    a.set_tooltip(None, now + Duration::from_millis(400));
    let ghost = fade(&a, 483)
        .tooltip_ghost
        .map(|(t, o)| (t.text.clone(), o));
    assert!(
        ghost
            .as_ref()
            .is_some_and(|(t, o)| t == "Close" && (o - 84.0 / 167.0).abs() < 0.01),
        "{ghost:?}"
    );
    assert!(!a.running(now + Duration::from_millis(567)));
    // Off with Windows' "Animation effects".
    let mut off = BarAnimations::new(false);
    off.update(&bar(), None, now);
    off.set_tooltip(Some(&tip), now);
    assert_eq!(off.motion(now), Motion::SETTLED);
    off.set_tooltip(None, now);
    assert_eq!(off.motion(now), Motion::SETTLED);
}

fn highlights() -> Highlights {
    let words = snip_text::Recognised {
        lines: vec![snip_text::Line {
            words: vec![snip_text::Word {
                text: "Hello".to_owned(),
                height: None,
                rect: snip_geometry::RectF {
                    left: 0.0,
                    top: 0.0,
                    right: 40.0,
                    bottom: 16.0,
                },
            }],
        }],
    };
    Highlights {
        lines: Arc::new(super::super::WordLines::of(&words)),
        words: Arc::new(words),
        selected: None,
        hovered: None,
        origin: Point { x: 10, y: 10 },
    }
}

#[test]
fn selection_does_not_restart_the_fade_and_scan_off_clears_the_ghosts() {
    let now = Instant::now();
    let at = |a: &BarAnimations, ms: u64| a.motion(now + Duration::from_millis(ms));
    let words = highlights();
    let chip = super::super::qr_chip(
        Rect {
            left: 100,
            top: 100,
            right: 200,
            bottom: 200,
        },
        monitor().bounds,
        100,
        "https://example.com".to_owned(),
        snip_text::QrKind::Link,
        0,
    );
    let chips = vec![chip];
    let mut a = settled(&bar(), now);
    a.set_words(Some(&words), now);
    a.set_chips(Some(&chips), now);
    let m = at(&a, 0);
    assert_eq!(m.words_fade, Some(0.0));
    assert_eq!(m.chips_fade, [(ControlId::QrCopy(0), 0.0)]);
    let m = at(&a, 167);
    assert_eq!(m.words_fade, None);
    assert!(m.chips_fade.is_empty());
    assert!(!a.running(now + HINT_FADE));
    // A new selection of the same words is no new appearance.
    let mut selected = words.clone();
    selected.selected = Some((
        snip_text::WordIndex { line: 0, word: 0 },
        snip_text::WordIndex { line: 0, word: 0 },
    ));
    a.set_words(Some(&selected), now + HINT_FADE);
    assert_eq!(at(&a, 167).words_fade, None);
    // Scan text turned off: they go for input at once and fade out over 167 ms.
    let off = now + Duration::from_millis(200);
    a.set_words(None, off);
    a.set_chips(None, off);
    let m = at(&a, 200 + 42);
    assert_eq!(
        m.words_ghost.as_ref().map(|(w, _)| w.selected),
        Some(selected.selected)
    );
    assert_eq!(m.chips_ghost.len(), 1);
    let gone = a.motion(off + HINT_FADE);
    assert!(gone.words_ghost.is_none() && gone.chips_ghost.is_empty());
    // A new scan's highlights cross-fade with the old ones.
    a.set_words(Some(&words), off + HINT_FADE);
    let later = now + Duration::from_secs(1);
    a.set_words(Some(&highlights()), later);
    let m = a.motion(later);
    assert!(
        m.words_ghost.is_some() && m.words_fade == Some(0.0),
        "{m:?}"
    );
    // Off with Windows' "Animation effects": shown and gone at once.
    let mut off = BarAnimations::new(false);
    off.update(&bar(), None, now);
    off.set_words(Some(&words), now);
    off.set_chips(Some(&chips), now);
    assert_eq!(off.motion(now), Motion::SETTLED);
    off.set_words(None, now);
    off.set_chips(Some(&Vec::new()), now);
    assert_eq!(off.motion(now), Motion::SETTLED);
    assert!(!off.running(now));
}
