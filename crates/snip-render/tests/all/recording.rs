//! The recording controls: the record bar, the countdown disc, the zone
//! border and the capture bar's video side with Start. Placement and text (pure), and
//! pictures on the software backend.

// Test helpers outside `#[test]` functions unwrap too.

use crate::common::{
    changed_only_in, control_rect as cell, ids, inside, monitor, paint_offscreen, rect,
    row_control as row,
};
use snip_geometry::{Bitmap, Mode, Point, Rect, Size};
use snip_render::{
    Backdrop, Backend, ControlId, ControlState, DotOpacity, Motion, Painter, RecMic,
    RecordBarState, RecordBarView, Renderer, StartBarState, Surface, assert_picture, border_rect,
    capture_bar, countdown_frame, countdown_zero, format_elapsed, mic_cell, paint_bar,
    paint_border, paint_countdown, paint_mic_cell, paint_record_bar, paint_time_slot, record_bar,
    record_dot, record_slot_px, slot_fit_key, start_bar, start_size, start_slot_px,
    time_slot_repaint_ms, tooltip_for,
};

const ACCENT: [u8; 4] = [0xd4, 0x78, 0x00, 0xff];

#[test]
fn elapsed_text() {
    assert_eq!(format_elapsed(0), "0:00");
    assert_eq!(format_elapsed(7_000), "0:07");
    assert_eq!(format_elapsed(7_999), "0:07");
    assert_eq!(format_elapsed(723_000), "12:03");
    assert_eq!(format_elapsed(3_723_000), "1:02:03");
    assert_eq!(format_elapsed(36_005_000), "10:00:05");
}

fn state(paused: bool, mic: RecMic) -> RecordBarState {
    RecordBarState {
        paused,
        elapsed_ms: 7_000,
        system_sound: true,
        mic,
    }
}

#[test]
fn record_bar_sits_under_the_zone_or_above_when_no_room() {
    let m = rect(0, 0, 3840, 2160);
    let s = state(false, RecMic::Off);
    // Room below: under the zone, right edges lined up (as every toolbar under a
    // selection), 8 DIPs down, 48 DIPs high.
    let zone = rect(1000, 500, 2000, 1100);
    let bar = record_bar(zone, m, 150, &s);
    assert_eq!(bar.rect.top, 1100 + 12);
    assert_eq!(bar.rect.height(), 72);
    assert_eq!(bar.rect.right, 2000);
    // No room below: above it.
    let zone = rect(1000, 500, 2000, 2100);
    let bar = record_bar(zone, m, 150, &s);
    assert_eq!(bar.rect.bottom, 500 - 12);
    // No room either side (full screen): inside its bottom edge.
    let bar = record_bar(m, m, 150, &s);
    assert_eq!(bar.rect.bottom, 2160 - 12);
    assert!(inside(bar.rect, m));
    // Near a side: kept on the monitor.
    let zone = rect(3700, 100, 3840, 300);
    let bar = record_bar(zone, m, 150, &s);
    assert!(inside(bar.rect, m), "{:?}", bar.rect);
    // A monitor left of the primary one.
    let left = rect(-1920, 0, 0, 1080);
    let bar = record_bar(rect(-1900, 10, -1800, 60), left, 100, &s);
    assert!(inside(bar.rect, left), "{:?}", bar.rect);
}

#[test]
fn record_bar_fits_the_time_and_skips_disabled_buttons() {
    let m = rect(0, 0, 1920, 1080);
    let zone = rect(400, 300, 1200, 700);
    use ControlId::*;
    let bar = record_bar(zone, m, 100, &state(false, RecMic::Off));
    assert_eq!(
        ids(&bar),
        [
            RecTime,
            RecSystemSound,
            RecMicrophone,
            RecPause,
            RecDiscard,
            RecStop
        ]
    );
    assert_eq!(
        row(&bar, RecTime).state,
        ControlState::Disabled,
        "not a button"
    );
    assert_eq!(row(&bar, RecSystemSound).state, ControlState::Checked);
    assert_eq!(row(&bar, RecMicrophone).state, ControlState::Normal);
    let at = |elapsed_ms, paused| {
        let s = RecordBarState {
            elapsed_ms,
            ..state(paused, RecMic::Off)
        };
        record_bar(zone, m, 100, &s).rect
    };
    for ms in [0, 59_000, 599_999] {
        assert_eq!(at(ms, false), bar.rect, "{ms}");
    }
    let mut was = bar.rect;
    for ms in [600_000, 3_600_000, 36_000_000] {
        let now = at(ms, false);
        assert!(now.width() > was.width(), "{ms}: {was:?} then {now:?}");
        assert_eq!(now.right, bar.rect.right, "{ms}");
        was = now;
    }
    let paused_at = at(7_000, true);
    assert!(paused_at.width() > bar.rect.width());
    assert_eq!(paused_at.right, bar.rect.right);
    assert_eq!(
        at(600_000, true),
        paused_at,
        "\"Paused\" is wider than 10:00"
    );
    assert_eq!(
        at(36_000_000, true),
        at(36_000_000, false),
        "10:00:00 is wider"
    );
    assert_eq!(slot_fit_key(599_999, false), slot_fit_key(0, false));
    assert_ne!(slot_fit_key(600_000, false), slot_fit_key(599_999, false));
    assert_ne!(slot_fit_key(7_000, true), slot_fit_key(7_000, false));

    let paused = RecordBarState {
        system_sound: false,
        ..state(true, RecMic::On)
    };
    let bar = record_bar(zone, m, 100, &paused);
    assert_eq!(row(&bar, RecSystemSound).state, ControlState::Normal);
    assert_eq!(row(&bar, RecMicrophone).state, ControlState::Checked);

    let blocked = state(
        false,
        RecMic::Unavailable("We don\u{2019}t have access to your microphone."),
    );
    let bar = record_bar(zone, m, 100, &blocked);
    let mic = row(&bar, RecMicrophone);
    assert_eq!(mic.state, ControlState::Disabled);
    assert_eq!(
        mic.tooltip,
        "We don\u{2019}t have access to your microphone."
    );
    let big = rect(-5000, -5000, 5000, 5000);
    assert_eq!(
        tooltip_for(&bar, RecMicrophone, big).unwrap().text,
        "We don\u{2019}t have access to your microphone."
    );
    // Clicks and Tab skip the time and the unavailable switch.
    assert_eq!(bar.next_focus(None, false), RecSystemSound);
    assert_eq!(bar.next_focus(Some(RecSystemSound), false), RecPause);
}

#[test]
fn capture_bar_video_side_and_start() {
    let m = monitor(rect(0, 0, 1920, 1080), 100);
    let bar = capture_bar(&m, Mode::Rectangle, true, true, true, true);
    use ControlId::*;
    // Quick markup and More tools leave the bar on the video side: recording has neither.
    assert_eq!(ids(&bar), [ModeMenu, Photo, Video, Close]);
    let photo = capture_bar(&m, Mode::Rectangle, true, true, false, false);
    assert_eq!(
        ids(&photo),
        [ModeMenu, Photo, Video, QuickMarkup, MoreTools, Close]
    );

    // Start sits where the Quick markup toolbar would, 8 DIPs under the selection.
    let selection = rect(400, 300, 1200, 700);
    let start = start_bar(selection, m.bounds, 100, &start_state(true, false));
    let size = Size { w: 800, h: 400 };
    assert_eq!(
        ids(&start),
        [
            RecZoneSize(size),
            RecSystemSound,
            RecMicrophone,
            RecPause,
            RecCancel,
            RecStart
        ]
    );
    assert_eq!(start.rect.top, 708);
    assert_eq!(start.rect.right, 1200);
    assert!(inside(start.rect, m.bounds));
    let muted = start_bar(selection, m.bounds, 100, &start_state(false, true));
    assert_eq!(row(&muted, RecSystemSound).state, ControlState::Normal);
    assert_eq!(row(&muted, RecMicrophone).state, ControlState::Checked);
    // The size shown is the recorded part's, each side even.
    let monitors = [rect(0, 0, 1920, 1080), rect(1920, 0, 3840, 1080)];
    assert_eq!(
        start_size(rect(1001, 0, 2000, 301), &monitors),
        Size { w: 918, h: 300 }
    );
}

fn start_state(system_sound: bool, microphone: bool) -> StartBarState {
    StartBarState {
        size: Size { w: 800, h: 400 },
        system_sound,
        mic: if microphone { RecMic::On } else { RecMic::Off },
    }
}

#[test]
fn the_start_bar_and_the_record_bar_coincide() {
    use ControlId::*;
    let area = rect(0, 0, 1920, 1040);
    for scale in [100, 150] {
        for zone in [rect(400, 300, 1200, 700), rect(0, 0, 1920, 1040)] {
            // What the overlay shows: the part recorded, each side even.
            let size = start_size(zone, &[area]);
            let start = start_bar(
                zone,
                area,
                scale,
                &StartBarState {
                    size,
                    ..start_state(true, false)
                },
            );
            let s = state(false, RecMic::Off);
            let rec = record_bar(zone, area, scale, &s);
            let at = format!("{zone:?} at {scale} %");
            assert!(inside(rec.rect, area), "{at}");
            assert!(inside(start.rect, area), "{at}");
            let from = start_slot_px(size, scale);
            let to = record_slot_px(s.elapsed_ms, s.paused, scale);
            assert_eq!(cell(&start, RecZoneSize(size)).width() as i32, from, "{at}");
            assert_eq!(cell(&rec, RecTime).width() as i32, to, "{at}");
            assert!(
                to < from,
                "{at}: \"0:07\" needs less room than the zone's size"
            );
            // The text fits with the mark's padding on the right: "0:07" is 27 DIPs wide,
            // "1280 × 720" over 60.
            assert!(to * 100 >= (32 + 27 + 12) * scale as i32, "{at}: {to}");
            assert!(from * 100 >= (32 + 60 + 12) * scale as i32, "{at}: {from}");
            assert_eq!(
                (rec.rect.right, rec.rect.top, rec.rect.bottom),
                (start.rect.right, start.rect.top, start.rect.bottom),
                "{at}"
            );
            assert_eq!(
                rec.rect.width() as i32,
                start.rect.width() as i32 - from + to
            );
            let slot = cell(&rec, RecTime);
            assert_eq!(slot.right, cell(&start, RecZoneSize(size)).right, "{at}");
            assert_eq!(
                slot.left - rec.rect.left,
                cell(&start, RecZoneSize(size)).left - start.rect.left
            );
            assert_eq!(cell(&start, RecCancel), cell(&rec, RecDiscard), "{at}");
            assert_eq!(cell(&start, RecStart), cell(&rec, RecStop), "{at}");
            for id in [RecSystemSound, RecMicrophone, RecPause] {
                assert_eq!(cell(&start, id), cell(&rec, id), "{at}");
            }
        }
    }
    // The Start bar's slot changes width only when a side gains or loses a digit.
    let w = |w, h| start_slot_px(Size { w, h }, 100);
    assert_eq!(w(1192, 494), w(1000, 100));
    assert!(w(998, 494) < w(1000, 494));
    assert!(w(1192, 98) < w(1192, 100));
}

#[test]
fn border_grows_the_zone_and_the_countdown_runs_three_seconds() {
    assert_eq!(
        border_rect(rect(100, 100, 300, 200), 150),
        rect(97, 97, 303, 203)
    );
    // 3, 2, 1, one arc draining per second, nothing refilled.
    let at = |ms| countdown_frame(ms, true);
    assert_eq!(at(100).number, 3);
    assert_eq!(at(1_000).number, 2);
    assert!((at(1_500).left - 1.5).abs() < 1e-3);
    assert!(at(999).left > at(1_001).left);
    assert_eq!(at(2_999).number, 1);
    // It fades and grows in, and each digit rises into place.
    assert!(at(0).opacity == 0.0 && at(0).scale < 1.0);
    assert_eq!((at(500).opacity, at(500).scale), (1.0, 1.0));
    assert!(at(1_000).digit == 0.0 && at(1_000).digit_dip > 0.0);
    assert_eq!((at(1_200).digit, at(1_200).digit_dip), (1.0, 0.0));
    // At 0 the dial holds, empty, until the recording starts (a late recorder).
    for ms in [3_000, 5_000] {
        let held = at(ms);
        assert_eq!(
            (held.number, held.left, held.hint, held.dot),
            (0, 0.0, 0.0, 0.0)
        );
    }
    let zero = |ms| countdown_zero(&at(3_000), ms, true);
    // The dot comes in, then the disc shrinks as it fades out.
    assert_eq!((zero(0).unwrap().dot, zero(83).unwrap().dot), (0.0, 1.0));
    let fading = zero(83 + 41).unwrap();
    assert!(fading.opacity < 1.0 && fading.scale < 1.0, "{fading:?}");
    assert!(zero(83 + 82).is_some());
    assert!(zero(83 + 83).is_none());
    // Without Windows' animations: there at once, the arcs out one a second, the digits
    // swapped, gone at 0 without the dot.
    let still = countdown_frame(0, false);
    assert_eq!((still.opacity, still.scale, still.left), (1.0, 1.0, 3.0));
    assert_eq!(countdown_frame(999, false).left, 3.0);
    assert_eq!(countdown_frame(1_250, false).left, 2.0);
    let swapped = countdown_frame(1_000, false);
    assert_eq!(
        (swapped.number, swapped.digit, swapped.digit_dip),
        (2, 1.0, 0.0)
    );
    assert_eq!(countdown_frame(2_990, false).hint, 1.0);
    assert!(countdown_zero(&countdown_frame(3_000, false), 0, false).is_none());
}

// ---------- pictures ----------

const DARK_DESKTOP: [u8; 4] = [0x2b, 0x24, 0x1f, 0xff];

fn canvas(r: &Renderer, size: Size, dark: bool, paint: impl FnOnce(&mut Painter<'_>)) -> Bitmap {
    paint_offscreen(r, size, |p| {
        p.clear(if dark {
            DARK_DESKTOP
        } else {
            [0xe8, 0xe2, 0xdc, 0xff]
        });
        paint(p);
    })
}

fn pictures(name: &str, size: Size, paint: impl Fn(&mut Painter<'_>, bool)) {
    let r = Renderer::new(Backend::Software).unwrap();
    for (theme, dark) in [("dark", true), ("light", false)] {
        let picture = canvas(&r, size, dark, |p| paint(p, dark));
        assert_picture(&format!("{name}-{theme}"), &picture);
    }
}

fn record_view<'a>(
    bar: &'a snip_render::Bar,
    state: &'a RecordBarState,
    motion: &'a Motion,
    dark: bool,
    since_ms: u64,
) -> RecordBarView<'a> {
    RecordBarView {
        bar,
        state,
        since_ms,
        changed: false,
        word_from: 0.0,
        dark,
        accent: ACCENT,
        surface: Surface::Solid,
        focus: None,
        motion,
        animate: true,
        mic_level: 0.0,
        dot_layer: false,
    }
}

/// The record bar's states at 100 %, one per row: recording (system sound on, microphone
/// off: the defaults); paused, showing the time; paused, showing "Paused"; microphone on;
/// microphone unavailable. Pause is hovered on the paused rows.
#[test]
fn record_bar_pictures() {
    let row_h = 64;
    let paused = RecordBarState {
        elapsed_ms: 84_000,
        ..state(true, RecMic::Off)
    };
    let rows: [(RecordBarState, u64); 5] = [
        (state(false, RecMic::Off), 1_600),
        (paused, 1_500),
        (paused, 500),
        (
            RecordBarState {
                elapsed_ms: 723_000,
                ..state(false, RecMic::On)
            },
            400,
        ),
        (
            RecordBarState {
                elapsed_ms: 3_723_000,
                ..state(false, RecMic::Unavailable("No microphone found"))
            },
            400,
        ),
    ];
    let size = Size {
        w: 440,
        h: row_h as u32 * rows.len() as u32,
    };
    pictures("record-bar", size, |p, dark| {
        for (i, (s, phase)) in rows.iter().enumerate() {
            let top = i as i32 * row_h;
            // A zone just above each row: the bar goes 8 DIPs under it.
            let zone = rect(20, top - 400, 420, top);
            let mut bar = record_bar(zone, rect(0, top - 400, 440, top + row_h), 100, s);
            if s.paused {
                for c in &mut bar.controls {
                    if c.id == ControlId::RecPause {
                        c.state = ControlState::Hovered;
                    }
                }
            }
            paint_record_bar(p, &record_view(&bar, s, &Motion::SETTLED, dark, *phase));
        }
    });
}

#[test]
fn countdown_pictures() {
    let r = Renderer::new(Backend::Software).unwrap();
    let cell = 200;
    let held = countdown_frame(3_000, true);
    let frames = [
        countdown_frame(400, true),
        countdown_frame(1_500, true),
        countdown_frame(2_600, true),
        countdown_frame(2_960, true),
        countdown_zero(&held, 83, true).unwrap(),
    ];
    let size = Size {
        w: cell * frames.len() as u32,
        h: cell,
    };
    let picture = canvas(&r, size, true, |p| {
        let backdrop = Backdrop::new(0.0);
        for (i, frame) in frames.iter().enumerate() {
            let centre = Point {
                x: (cell as i32) * i as i32 + cell as i32 / 2,
                y: 90,
            };
            paint_countdown(p, centre, 100, frame, true, ACCENT, &backdrop);
        }
    });
    assert_picture("countdown-dark", &picture);
}

/// The border at 100 % around two zones over white and over an accent-coloured patch:
/// recording (full accent) and paused (half).
#[test]
fn border_picture() {
    let r = Renderer::new(Backend::Software).unwrap();
    let picture = canvas(&r, Size { w: 320, h: 140 }, true, |p| {
        let white = snip_geometry::RectF::from(rect(0, 0, 160, 140));
        p.fill_rect(white, [0xff, 0xff, 0xff, 0xff]);
        let patch = snip_geometry::RectF::from(rect(100, 40, 220, 100));
        p.fill_rect(patch, ACCENT);
        let zone = |left: i32| rect(left, 30, left + 120, 110);
        paint_border(p, border_rect(zone(20), 100), 100, ACCENT);
        let half = [ACCENT[0], ACCENT[1], ACCENT[2], 0x80];
        paint_border(p, border_rect(zone(180), 100), 100, half);
    });
    assert_picture("record-border", &picture);
}

/// The capture bar on its video side at the top of a small monitor, a zone chosen, and the
/// Start bar under it with Start hovered.
#[test]
fn capture_bar_video_pictures() {
    let m = monitor(rect(0, 0, 480, 300), 100);
    let bar = capture_bar(&m, Mode::Rectangle, false, true, true, false);
    let selection = rect(140, 90, 440, 220);
    let state = StartBarState {
        size: selection.size(),
        ..start_state(true, false)
    };
    let mut start = start_bar(selection, m.bounds, 100, &state);
    for c in &mut start.controls {
        if c.id == ControlId::RecStart {
            c.state = ControlState::Hovered;
        }
    }
    pictures("capture-bar-video", m.bounds.size(), |p, dark| {
        p.stroke_rect(
            snip_geometry::RectF::from(selection).grow(-0.5),
            1.0,
            [0xff, 0xff, 0xff, 0xff],
        );
        paint_bar(p, &bar, dark, ACCENT, None);
        paint_bar(p, &start, dark, ACCENT, None);
    });
}

/// The time slot repainted alone changes only its own rectangle, and leaves the bar as a
/// whole repaint would; how soon it is repainted again follows what moves in it.
#[test]
fn time_slot_paint_touches_only_the_slot() {
    let s7 = state(false, RecMic::Off);
    let s8 = RecordBarState {
        elapsed_ms: 8_000,
        ..s7
    };
    let bar = record_bar(rect(20, -400, 420, 0), rect(0, -400, 440, 64), 100, &s7);
    let settled = Motion::SETTLED;
    let view = |s, since_ms| record_view(&bar, s, &settled, true, since_ms);
    let (s7, s8) = (&s7, &s8);
    let size = Size { w: 440, h: 64 };
    let r = Renderer::new(Backend::Software).unwrap();
    let check = |label: &str,
                 area: Rect,
                 before: &RecordBarView<'_>,
                 after: &RecordBarView<'_>,
                 paint_part: fn(&mut Painter<'_>, &RecordBarView<'_>)| {
        let mut target = r.offscreen(size).unwrap();
        let mut p = target.begin().unwrap();
        p.clear(DARK_DESKTOP);
        paint_record_bar(&mut p, before);
        p.finish().unwrap();
        let initial = target.read_back().unwrap();
        let mut p = target.begin().unwrap();
        paint_part(&mut p, after);
        p.finish().unwrap();
        let partial = target.read_back().unwrap();
        assert!(
            changed_only_in(&initial, &partial, area) > 0,
            "{label} did not change"
        );
        let whole = canvas(&r, size, true, |p| paint_record_bar(p, after));
        assert!(
            whole == partial,
            "the {label} alone paints as the whole bar does"
        );
    };
    let slot = cell(&bar, ControlId::RecTime);
    check(
        "slot",
        slot,
        &view(s7, 400),
        &view(s8, 1_200),
        paint_time_slot,
    );

    // The microphone's cell alone: its level line moves, nothing else does.
    let on = state(false, RecMic::On);
    let mic_bar = record_bar(rect(20, -400, 420, 0), rect(0, -400, 440, 64), 100, &on);
    let level = |mic_level| RecordBarView {
        mic_level,
        ..record_view(&mic_bar, &on, &settled, true, 400)
    };
    let cell = mic_cell(&mic_bar).unwrap();
    let cell = rect(
        cell.left as i32,
        cell.top as i32,
        cell.right as i32,
        cell.bottom as i32,
    );
    check("microphone", cell, &level(0.2), &level(0.7), paint_mic_cell);

    // Recording: the pulse's rate; without animations, the next second.
    assert_eq!(time_slot_repaint_ms(&view(s7, 400)), 33);
    let still = RecordBarView {
        animate: false,
        ..view(s7, 400)
    };
    assert_eq!(time_slot_repaint_ms(&still), 1_000);
    // With the dot in a layer of its own, which pulses it, only the clock: the next second.
    let layered = RecordBarView {
        dot_layer: true,
        ..view(s7, 400)
    };
    assert_eq!(time_slot_repaint_ms(&layered), 1_000);
    let from = std::time::Instant::now();
    assert!(matches!(
        record_dot(&layered, from).map(|d| d.opacity),
        Some(DotOpacity::Pulse { since, .. }) if since == from
    ));
    assert_eq!(
        record_dot(&still, from).map(|d| d.opacity),
        Some(DotOpacity::Held(1.0))
    );
    // Paused: the next turn of "Paused", or the display's next frame (0) while they
    // cross-fade.
    let paused = state(true, RecMic::Off);
    let word = record_view(&bar, &paused, &settled, true, 500);
    assert_eq!(time_slot_repaint_ms(&word), 500);
    assert_eq!(
        time_slot_repaint_ms(&record_view(&bar, &paused, &settled, true, 1_050)),
        0
    );
    assert!(record_dot(&word, from).is_none());
}

/// On a resume, "Paused" fades out with the change from where it stood: the slot starts as
/// the paused one showing the word, and ends as a recording one that never paused.
#[test]
fn resume_fades_the_paused_word_out() {
    let paused = state(true, RecMic::Off);
    let going = state(false, RecMic::Off);
    let bar = record_bar(rect(20, -400, 420, 0), rect(0, -400, 440, 64), 100, &going);
    let settled = Motion::SETTLED;
    let r = Renderer::new(Backend::Software).unwrap();
    let slot =
        |v: &RecordBarView<'_>| canvas(&r, Size { w: 440, h: 64 }, true, |p| paint_time_slot(p, v));
    let resumed = |since_ms, word_from| RecordBarView {
        changed: true,
        word_from,
        ..record_view(&bar, &going, &settled, true, since_ms)
    };
    let word_shown = record_view(&bar, &paused, &settled, true, 500);
    assert!(
        slot(&resumed(0, 1.0)) == slot(&word_shown),
        "the resume starts from the word"
    );
    assert!(
        slot(&resumed(40, 1.0)) != slot(&resumed(40, 0.0)),
        "the word is still fading out midway"
    );
    assert!(
        slot(&resumed(200, 1.0)) == slot(&resumed(200, 0.0)),
        "the word is gone once the change is over"
    );
}
