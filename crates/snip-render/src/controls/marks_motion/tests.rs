use super::*;

const FRAME: Duration = Duration::from_nanos(1_000_000_000 / 240);

fn r(left: f32, top: f32, right: f32, bottom: f32) -> RectF {
    RectF {
        left,
        top,
        right,
        bottom,
    }
}

#[test]
fn a_reversal_still_ahead_of_the_outline_does_not_fold_it_to_a_sliver() {
    let start = Instant::now();
    let card = |x| r(x, 36., x + 60., 72.);
    let mut spring = Spring::new(table::SPRING_PER_S, card(-1800.), start);
    spring.retarget_peer(card(1800.), 100, start);
    let turn = start + Duration::from_millis(8);
    let target = card(1690.);
    assert!(spring.at(turn).right < target.left);
    spring.retarget_peer(target, 100, turn);
    let mut last = spring.at(turn);
    for n in 1..=240 {
        let at = spring.at(turn + Duration::from_millis(n));
        assert!(at.left >= last.left && at.right >= last.right);
        let width = at.right - at.left;
        let limit = 60. + table::ZONE_REACH.cap_dip + 0.001;
        assert!((59.5..=limit).contains(&width), "at {n} ms: {at:?}");
        last = at;
    }
    assert_eq!(last, target);
}

#[test]
fn retargeted_spring_turns_immediately_and_seats_without_overshooting() {
    use proptest::prelude::*;
    let now = Instant::now();
    let w = table::SPRING_PER_S;
    let limit = Duration::from_secs_f32(12. / w);
    let check = |s: &mut Spring, to: RectF, at: Instant| {
        s.retarget(to, at);
        let mut last = edges(s.at(at));
        let side = (s.edges_at(at)[0].0 - to.left).signum();
        for n in 1..400u32 {
            let t = at + FRAME * n;
            let next = edges(s.at(t));
            let raw = s.edges_at(t)[0].0;
            let goal = to.left;
            assert!((raw - goal) * side >= -1e-3, "frame {n}: {raw} past {goal}");
            for ((a, b), goal) in last.into_iter().zip(next).zip(edges(to)) {
                assert!(
                    (a.min(goal)..=a.max(goal)).contains(&b),
                    "frame {n}: {a} to {b}, target {goal}"
                );
            }
            if FRAME * n >= limit {
                assert!(s.seated(t), "{to:?} frame {n}");
                assert_eq!(next, edges(to));
            }
            last = next;
        }
    };
    let mut s = Spring::new(w, r(0., 0., 400., 300.), now);
    let to = r(900., 500., 1300., 700.);
    check(&mut s, to, now);
    assert!(s.seated(now + FRAME * (limit.as_nanos() / FRAME.as_nanos()) as u32));
    assert_eq!(s.at(now + Duration::from_secs(1)), to);
    let card = |x| r(x, 0., x + 100., 100.);
    for (x, delay, min) in [
        (500., Duration::from_secs_f32(1.5 / w), 200.),
        (1000., Duration::from_millis(25), 300.),
    ] {
        let mut s = Spring::new(w, card(0.), now);
        s.retarget(card(x), now);
        let turn = now + delay;
        let (before, speed) = s.edges_at(turn)[0];
        assert!(before > min && speed > 0., "{x}: {before} {speed}");
        check(&mut s, card(200.), turn);
        assert_eq!(s.edges_at(turn)[0].0, before, "turn from {x}");
        let next = s.at(turn + FRAME).left;
        assert!(next >= 200. && next < before, "turn from {x}: {next}");
        if x == 1000. {
            assert!(next < before - 10., "{before} to {next}");
        }
    }
    let mut s = Spring::new(w, card(0.), now);
    let mut at = now;
    for (k, x) in [700., 50., 400., 380., -200., 0.].into_iter().enumerate() {
        check(&mut s, card(x), at);
        at += FRAME * (2 + 3 * k as u32);
    }
    proptest!(ProptestConfig::with_cases(48), |(
        turns in prop::collection::vec((-1000i32..1000, -600i32..600, 1u32..40), 1..7)
    )| {
        let mut s = Spring::new(w, card(0.), now);
        let mut at = now;
        for (x, y, frames) in turns {
            let (x, y) = (x as f32, y as f32);
            check(&mut s, r(x, y, x + 100., y + 100.), at);
            at += FRAME * frames;
        }
    });
}

/// The crop's marks grow and fade in as a selected rectangle's handles, the dim on
/// the glide's curve; they go evenly, the marks first; turning back starts from where
/// they got to. At once without "Animation effects".
#[test]
fn the_crop_s_marks_come_in_and_go_from_where_they_are() {
    let now = Instant::now();
    let mut c = CropMotion::new(true);
    c.set(true, now);
    let close = |a: f32, b: f32| (a - b).abs() < 1e-3;
    let half = c.look(now + MARKS_FADE / 2).unwrap();
    let t = (MARKS_FADE / 2).as_secs_f32() / MARKS_GROW.as_secs_f32();
    assert!(close(half.marks, 0.5), "{half:?}");
    assert!(close(half.grow, decelerate(t)) && close(half.dim, decelerate(t)));
    assert!(c.running(now + MARKS_GROW - Duration::from_millis(1)));
    assert_eq!(c.look(now + MARKS_GROW), None);
    let gone = now + MARKS_GROW;
    c.set(false, gone);
    let out = c.look(gone + MARKS_FADE / 2).unwrap();
    assert!(close(out.marks, 0.5) && out.grow == 1.0, "{out:?}");
    assert!(close(out.dim, 1.0 - t), "{out:?}");
    // Back on halfway out: from where it got to.
    let back = gone + MARKS_FADE / 2;
    c.set(true, back);
    assert_eq!(c.look(back), Some(out));
    assert!(c.look(back + MARKS_FADE / 4).unwrap().marks > 0.5);

    let mut c = CropMotion::new(false);
    c.set(true, now);
    assert_eq!(c.look(now), None);
    c.set(false, now);
    assert_eq!(c.look(now), None);
}

const LEFT: Rect = Rect {
    left: 0,
    top: 0,
    right: 600,
    bottom: 400,
};
const RIGHT: Rect = Rect {
    left: 700,
    top: 100,
    right: 1300,
    bottom: 500,
};

/// The zone line at `now`; it must be there.
#[track_caller]
fn zone(a: &SelectionAnimations, now: Instant) -> ZoneLineView {
    a.zone_line(now).expect("a zone line")
}

#[test]
fn only_a_hover_between_peers_reaches_and_it_uses_the_destination_scale() {
    let start = Instant::now();
    let hop = start + Duration::from_millis(300);
    let at = hop + Duration::from_millis(30);
    let part = |rect, control| Zone {
        rect,
        control,
        kind: ZoneKind::Part,
        depth: 0,
        raw_depth: 0,
    };
    let row = part(LEFT.union(&RIGHT), 50_008);
    let a = part(LEFT, 50_007);
    let b = part(RIGHT, 50_007);
    let mut marks = SelectionAnimations::new(true);
    marks.zone_hover(1, a.rect, &[row, a], 100);
    marks.show(Truth::Hover(a.rect), 100, start);
    assert!(zone(&marks, start).entrance.is_some());

    let width = |mut m: SelectionAnimations, to: Rect| {
        m.show(Truth::Hover(to), 100, hop);
        let f = m.motion(at);
        let drawn = f.zone.unwrap().rect;
        assert_eq!(f.light, Some(drawn));
        drawn.width()
    };
    // Wheel steps, other roles and other windows take the ordinary spring.
    assert_eq!(width(marks.clone(), b.rect), a.rect.width());
    for (window, target) in [(2, b), (1, part(RIGHT, 50_000))] {
        let mut other = marks.clone();
        other.zone_hover(window, target.rect, &[row, target], 200);
        assert_eq!(width(other, target.rect), a.rect.width());
    }
    // An intervening hit was never painted. Leave from the last frame's row.
    marks.zone_hover(2, b.rect, &[row, b], 100);
    marks.zone_hover(1, b.rect, &[row, b], 200);
    let extra = dip_to_px(table::ZONE_REACH.cap_dip, 200) as u32;
    assert_eq!(width(marks, b.rect), a.rect.width() + extra);
}

#[test]
fn a_highlight_fades_in_and_closes_in_on_the_compositor_with_no_frame() {
    let now = Instant::now();
    let mut a = SelectionAnimations::new(true);
    a.show(Truth::Hover(LEFT), 150, now);
    let z = zone(&a, now);
    // On its window, closed in from outside it by the compositor, fading in from nothing.
    assert_eq!((z.rect, z.target, z.entrance), (LEFT, LEFT, Some(now)));
    assert_eq!(
        (z.opacity.from, z.opacity.to, z.opacity.since),
        (0.0, 1.0, now)
    );
    assert!((z.opacity.at(now + MARKS_FADE / 2) - 0.5).abs() < 0.01);
    // The marks show nothing of it, and no frame is asked for.
    assert_eq!(a.motion(now).light, None);
    assert!(!a.running(now));
    assert!(!a.running(now + MARKS_FADE / 2));
    // Held: the same line, the same curves, whenever asked.
    assert_eq!(a.zone_line(now + Duration::from_secs(1)), Some(z));
}

#[test]
fn a_click_opens_the_line_steps_the_dashes_and_grows_the_handles() {
    let now = Instant::now();
    let mut a = SelectionAnimations::new(true);
    a.show(Truth::Hover(LEFT), 100, now);
    a.show(Truth::Hover(RIGHT), 100, now + Duration::from_millis(200));
    let click = now + Duration::from_millis(220);
    a.show(Truth::Selected(RIGHT), 100, click);
    let m = a.motion(click);
    // The zone line is gone in the click's frame: the selection's outline opens from it,
    // solid, the handles not grown yet.
    assert_eq!(m.zone, None);
    assert_eq!(
        (m.gap, m.step, m.handles),
        (Some(0.0), Some(0.0), Some((0.0, 0.0)))
    );
    assert_eq!(m.label_fade, Some(0.0));
    let later = a.motion(click + MARKS_GROW);
    assert_eq!((later.gap, later.handles), (None, None));
    assert!(later.step.is_some_and(|s| s > 0.9 && s < 1.0));
    assert!(!a.running(click + DASH_STEP));
    // A drag's release only steps the dashes: they were dashes already.
    a.show(Truth::Drag(LEFT), 100, click + DASH_STEP);
    let release = click + Duration::from_secs(1);
    a.show(Truth::Selected(LEFT), 100, release);
    let m = a.motion(release);
    assert_eq!((m.gap, m.label_fade), (None, None));
    assert!(m.step.is_some() && m.handles.is_some());
    // Resizing it is never eased.
    let resized = release + Duration::from_secs(1);
    a.show(Truth::Selected(RIGHT), 100, resized);
    assert_eq!(a.motion(resized), SelectionMotion::SETTLED);
}

#[test]
fn the_light_flies_with_the_line_on_whole_pixels_and_lands_on_the_window() {
    let now = Instant::now();
    let mut a = SelectionAnimations::new(true);
    // Appearing: the light is on the window at once while the line closes in.
    a.show(Truth::Hover(LEFT), 150, now);
    assert_eq!(a.motion(now).light, None);
    let moved = now + Duration::from_secs(1);
    a.show(Truth::Hover(RIGHT), 150, moved);
    let mut seated = None;
    for n in 0..240u32 {
        let m = a.motion(moved + FRAME * n);
        let z = m.zone.expect("the line");
        assert_eq!((z.target, z.entrance), (RIGHT, None), "frame {n}");
        match m.light {
            // One piece: the light is the line's rectangle, on whole pixels.
            Some(light) => assert_eq!(light, z.rect, "frame {n}"),
            None => {
                assert_eq!(z.rect, RIGHT, "frame {n}");
                seated = Some(n);
                break;
            }
        }
        assert!(a.running(moved + FRAME * n), "frame {n}");
    }
    // In the change's frame both are still on the window left; mid-flight between them.
    assert_eq!(a.motion(moved).light, Some(LEFT));
    let mid = a
        .motion(moved + Duration::from_secs_f32(1.0 / a.omega))
        .light;
    assert!(mid.is_some_and(|m| m.left > LEFT.left && m.left < RIGHT.left));
    assert!(seated.is_some());
    assert!(!a.running(moved + Duration::from_secs(1)));
}

/// At 240 Hz, every frame of a flight shows the line somewhere new until it is on its
/// window, long flights and short, whatever the phase; then it stays, with nothing
/// left running. Drawn where the spring has it, the last pixels came two refreshes
/// apart (the line stood still for a refresh just before it landed).
#[test]
fn a_flight_never_shows_the_same_place_twice_before_it_lands() {
    let now = Instant::now();
    for d in [8, 20, 40, 90, 250, 800] {
        let to = Rect {
            left: LEFT.left + d,
            top: LEFT.top + d / 2,
            right: LEFT.right + d,
            bottom: LEFT.bottom + d / 3,
        };
        for phase in 0..8u32 {
            let mut a = SelectionAnimations::new(true);
            a.show(Truth::Hover(LEFT), 150, now);
            let moved = now + Duration::from_secs(1) + FRAME * phase / 8;
            a.show(Truth::Hover(to), 150, moved);
            let mut shown = a.zone_line(moved).map(|z| z.rect);
            let mut n = 1;
            while shown != Some(to) {
                let at = moved + FRAME * n;
                let now_shown = a.zone_line(at).map(|z| z.rect);
                assert_ne!(
                    now_shown, shown,
                    "{d} px, phase {phase}: still at refresh {n}"
                );
                shown = now_shown;
                n += 1;
                assert!(n < 240, "{d} px, phase {phase}: not landed");
            }
            let at = moved + FRAME * n;
            assert_eq!(a.zone_line(at).map(|z| z.rect), Some(to));
            assert!(!a.running(at), "{d} px, phase {phase}: still running");
        }
    }
}

#[test]
fn with_animation_effects_off_nothing_moves() {
    let now = Instant::now();
    let mut a = SelectionAnimations::new(false);
    a.show(Truth::Hover(LEFT), 100, now);
    a.show(Truth::Hover(RIGHT), 100, now);
    let m = a.motion(now);
    // The line on the window under the pointer, in full, at once.
    assert_eq!(
        m.zone.map(|z| (z.rect, z.entrance, z.opacity)),
        Some((RIGHT, None, LineOpacity::full(now)))
    );
    assert_eq!(
        SelectionMotion { zone: None, ..m },
        SelectionMotion::SETTLED
    );
    a.show(Truth::Selected(RIGHT), 100, now);
    a.show(Truth::None, 100, now);
    assert_eq!(a.motion(now), SelectionMotion::SETTLED);
    assert!(!a.running(now));
}

#[test]
fn the_light_comes_in_and_goes_with_the_lines_fade_on_the_compositor() {
    let now = Instant::now();
    let ms = |n: u64| now + Duration::from_millis(n);
    let mut a = SelectionAnimations::new(true);
    // Coming in: its cover fades from the dim to nothing over the line's fade, on the
    // compositor, which asks for no frame.
    a.show(Truth::Hover(LEFT), 100, now);
    let f = a.motion(now).light_fade.expect("comes in");
    assert_eq!(
        (f.rect, f.from, f.to, f.length()),
        (LEFT, 1.0, 0.0, MARKS_FADE)
    );
    assert!(!a.running(ms(20)));
    assert!((a.motion(ms(40)).light_fade.unwrap().opacity - (1.0 - 40.0 / 83.0)).abs() < 0.01);
    assert_eq!(a.motion(now + MARKS_FADE).light_fade, None);
    // Going, it stays where it was under a cover fading back to the dim; frames close the
    // dim at its end.
    let gone = ms(500);
    a.show(Truth::None, 100, gone);
    let f = a.motion(gone).light_fade.expect("goes");
    assert_eq!((f.rect, f.from, f.to), (LEFT, 0.0, 1.0));
    assert!(a.running(gone));
    assert_eq!(a.motion(gone + MARKS_FADE).light_fade, None);
    assert!(!a.running(gone + MARKS_FADE));
    // Turned back a quarter of the way, it comes in again from there.
    a.show(Truth::Hover(LEFT), 100, ms(1000));
    let back = ms(1100);
    a.show(Truth::None, 100, back);
    a.show(Truth::Hover(LEFT), 100, back + MARKS_FADE / 4);
    let f = a.motion(back + MARKS_FADE / 4).light_fade.unwrap();
    assert!((f.from - 0.25).abs() < 0.01 && f.to == 0.0, "{f:?}");
    let mut still = SelectionAnimations::new(false);
    still.show(Truth::Hover(LEFT), 100, now);
    assert_eq!(still.motion(now).light_fade, None);
    still.show(Truth::None, 100, ms(500));
    assert_eq!(still.motion(ms(500)).light_fade, None);
}

#[test]
fn a_highlight_back_while_the_last_one_fades_flies_on_from_it() {
    let now = Instant::now();
    let ms = |n: u64| now + Duration::from_millis(n);
    let mut a = SelectionAnimations::new(true);
    a.show(Truth::Hover(LEFT), 100, now);
    let went = ms(500);
    a.show(Truth::None, 100, went);
    // Another window lights a quarter of the way into its fade.
    let back = went + MARKS_FADE / 4;
    a.show(Truth::Hover(RIGHT), 100, back);
    let m = a.motion(back);
    // One line, the one that went: where it was, at the opacity it had, rising again;
    // no entrance, no ghost.
    let z = m.zone.expect("the line");
    assert_eq!((z.rect, z.target, z.entrance), (LEFT, RIGHT, None));
    assert!(
        (z.opacity.from - 0.75).abs() < 0.01 && z.opacity.to == 1.0,
        "{z:?}"
    );
    assert_eq!(m.light, Some(LEFT));
    assert_eq!(m.ghost, None);
    // The light's cover turns back from where it got to, over the light as it flies.
    let f = m.light_fade.expect("turns back");
    assert!((f.from - 0.25).abs() < 0.01 && f.to == 0.0, "{f:?}");
    assert_eq!(f.rect, LEFT);
    // It flies to the other window, line and light as one, the opacity only rising.
    let (mut left, mut opacity) = (LEFT.left, z.opacity.at(back));
    for t in 1..=60 {
        let at = back + FRAME * t;
        let m = a.motion(at);
        let z = m.zone.expect("the line");
        assert!(z.rect.left >= left && z.rect.left <= RIGHT.left, "{z:?}");
        assert_eq!(m.light.unwrap_or(RIGHT), z.rect);
        if let Some(f) = m.light_fade {
            assert_eq!(f.rect, z.rect, "the cover lies on the light");
        }
        let o = z.opacity.at(at);
        assert!(o >= opacity, "{o} after {opacity}");
        (left, opacity) = (z.rect.left, o);
    }
    assert!(!a.running(ms(1200)));
    assert_eq!(zone(&a, ms(1200)).rect, RIGHT);
    // The same window again, mid-fade: the line turns back where it is.
    a.show(Truth::None, 100, ms(2000));
    a.show(Truth::Hover(RIGHT), 100, ms(2000) + MARKS_FADE / 2);
    let z = zone(&a, ms(2000) + MARKS_FADE / 2);
    assert_eq!((z.rect, z.entrance), (RIGHT, None));
    assert!((z.opacity.from - 0.5).abs() < 0.01 && z.opacity.to == 1.0);
    // Once its fade is over, a highlight comes in as from nothing.
    a.show(Truth::None, 100, ms(3000));
    let later = ms(3000) + MARKS_FADE + FRAME;
    a.show(Truth::Hover(LEFT), 100, later);
    let m = a.motion(later);
    assert_eq!(m.light_fade.map(|f| (f.rect, f.from)), Some((LEFT, 1.0)));
    assert_eq!(m.light, None, "the light is on its window at once");
    assert_eq!(m.zone.and_then(|z| z.entrance), Some(later));
}

/// Through every hand-off the zone line has at most one drawer per refresh.
/// The marks never duplicate it, and nothing remains after the fade.
#[test]
fn the_zone_line_has_one_drawer_through_every_hand_off() {
    let now = Instant::now();
    let ms = |n: u64| now + Duration::from_millis(n);
    let a_zone = Rect {
        left: 340,
        top: 342,
        right: 672,
        bottom: 1281,
    };
    let b_zone = Rect {
        left: 340,
        top: 342,
        right: 2060,
        bottom: 469,
    };
    let mut a = SelectionAnimations::new(true);
    let steps: [(u64, Truth); 13] = [
        (0, Truth::Hover(a_zone)),       // settle: comes in
        (400, Truth::None),              // leave: fades where it is
        (900, Truth::Hover(a_zone)),     // lit again from nothing
        (1000, Truth::Hover(b_zone)),    // taken back mid-entrance: flies from its way in
        (1400, Truth::None),             // hold's end
        (1420, Truth::Hover(a_zone)),    // fly-on while it fades
        (1500, Truth::Hover(b_zone)),    // warm flight
        (1900, Truth::None),             // Space mutes: leaves
        (1930, Truth::Hover(b_zone)),    // Space again mid-leave: back
        (2300, Truth::Drag(b_zone)),     // a press that drags: leaves where it is
        (2700, Truth::Hover(a_zone)),    // released elsewhere and started over
        (3100, Truth::Selected(a_zone)), // a click: the selection's outline takes it
        (3500, Truth::None),
    ];
    let mut t = 0;
    for (i, (at, truth)) in steps.iter().enumerate() {
        let until = steps.get(i + 1).map_or(*at + 600, |s| s.0);
        a.show(*truth, 150, ms(*at));
        while t < until {
            let when = ms(t);
            let z = a.motion(when).zone;
            match truth {
                // Lit: the one line goes to what is lit, from wherever it was.
                Truth::Hover(r) => assert_eq!(z.map(|z| z.target), Some(*r), "{t} ms"),
                // A click: the selection's outline took it at once.
                Truth::Selected(_) => assert_eq!(z, None, "{t} ms"),
                // Nothing lit: it fades where it went, then is gone.
                _ => {
                    let left = ms(*at) + MARKS_FADE;
                    if when >= left {
                        assert_eq!(z, None, "{t} ms: left behind");
                    } else if let Some(z) = z {
                        assert_eq!((z.rect, z.opacity.to), (z.target, 0.0), "{t} ms");
                    }
                }
            }
            t += 4;
        }
    }
    // A click took it: none, and none after the last leave.
    assert_eq!(a.zone_line(ms(3200)), None);
    assert_eq!(a.zone_line(ms(4100)), None);
    assert!(!a.running(ms(4100)));
}

#[test]
fn the_compositors_scale_keeps_the_lines_outer_edge_where_the_spring_has_it() {
    let now = Instant::now();
    let out = appear_out_px(150);
    let (sx, sy) = appear_curves(LEFT, out);
    let opacity = LineOpacity {
        from: 0.0,
        to: 1.0,
        since: now,
    }
    .curve();
    let mut spring = Spring::new(table::SPRING_PER_S, RectF::from(LEFT).grow(out), now);
    spring.retarget(RectF::from(LEFT), now);
    let (cx, cy) = (300.0, 200.0);
    for t in (0..=120).step_by(4) {
        let at = spring.at(now + Duration::from_millis(t));
        let s = t as f64 / 1000.0;
        let left = cx - (cx - 0.0) * sx.at(s);
        let top = cy - (cy - 0.0) * sy.at(s);
        // On the way within a twentieth of a pixel; the marks' spring stops on the window
        // half a pixel early, where the line is drawn on whole pixels already.
        let near = if at == RectF::from(LEFT) { 0.5 } else { 0.05 };
        assert!(
            (left - at.left).abs() < near,
            "{t} ms: {left} against {}",
            at.left
        );
        assert!(
            (top - at.top).abs() < near,
            "{t} ms: {top} against {}",
            at.top
        );
        let fade = (s / MARKS_FADE.as_secs_f64()).min(1.0) as f32;
        assert!((opacity.at(s) - fade).abs() < 1e-4, "{t} ms");
    }
    assert_eq!(sx.at(1.0), 1.0);
}
