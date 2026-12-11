//! The recording controls: the record bar, the countdown disc, the zone
//! border and the capture bar's video side with Start. Placement and text (pure), and
//! pictures on the software backend.

// Test helpers outside `#[test]` functions unwrap too.
#![allow(clippy::unwrap_used)]

use crate::common::{changed_only_in, ids, inside, monitor, rect};
use snip_geometry::design::motion::FAST_MS;
use snip_geometry::{Bitmap, Mode, Point, Rect, Size};
use snip_render::{
    BORDER_DIP, Backdrop, Backend, BarAnimations, COUNTDOWN_DISC_DIP, COUNTDOWN_SECONDS, ControlId,
    ControlState, DotOpacity, Handover, Motion, RecMic, RecordBarState, RecordBarView, Renderer,
    StartBarState, Surface, assert_picture, border_rect, capture_bar, countdown_frame,
    countdown_zero, decelerate, format_elapsed, glide_slot_px, mic_cell, paint_bar, paint_bar_with,
    paint_border, paint_countdown, paint_mic_cell, paint_record_bar, paint_time_slot, record_bar,
    record_bar_with_slot, record_dot, record_slot_px, slot_fit_key, slot_glide_share, start_bar,
    start_size, start_slot_px, time_slot_repaint_ms, tooltip_for,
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
fn record_bar_controls_and_labels() {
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
    let c = |bar: &snip_render::Bar, id| bar.controls.iter().find(|c| c.id == id).unwrap().clone();
    assert_eq!(
        c(&bar, RecTime).state,
        ControlState::Disabled,
        "not a button"
    );
    assert_eq!(c(&bar, RecPause).tooltip, "Pause recording");
    assert_eq!(c(&bar, RecStop).tooltip, "Stop recording");
    assert_eq!(c(&bar, RecDiscard).tooltip, "Discard recording");
    assert_eq!(c(&bar, RecSystemSound).tooltip, "Mute system audio");
    assert_eq!(c(&bar, RecSystemSound).state, ControlState::Checked);
    assert_eq!(c(&bar, RecMicrophone).tooltip, "Unmute microphone");
    assert_eq!(c(&bar, RecMicrophone).state, ControlState::Normal);
    // The time slot fits what it shows. Recording, the time alone: the same width from
    // second to second, wider when it gains a digit (10:00, 1:00:00, 10:00:00). Paused,
    // the wider of the time and "Paused", which take turns: wider than "0:07", and the
    // same at 10:00, "Paused" being the wider. The right edge never moves.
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
    assert_eq!(c(&bar, RecPause).tooltip, "Resume recording");
    assert_eq!(c(&bar, RecSystemSound).tooltip, "Unmute system audio");
    assert_eq!(c(&bar, RecSystemSound).state, ControlState::Normal);
    assert_eq!(c(&bar, RecMicrophone).tooltip, "Mute microphone");
    assert_eq!(c(&bar, RecMicrophone).state, ControlState::Checked);

    let blocked = state(
        false,
        RecMic::Unavailable("We don\u{2019}t have access to your microphone."),
    );
    let bar = record_bar(zone, m, 100, &blocked);
    let mic = c(&bar, RecMicrophone);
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
    let bar = capture_bar(&m, Mode::Rectangle, true, true, true, false);
    use ControlId::*;
    // Quick markup and More tools leave the bar on the video side: recording has neither.
    assert_eq!(ids(&bar), [ModeMenu, Photo, Video, Close]);
    let tip =
        |bar: &snip_render::Bar, id| bar.controls.iter().find(|c| c.id == id).unwrap().tooltip;
    assert_eq!(tip(&bar, ModeMenu), "Recording area");
    assert_eq!(tip(&bar, Close), "Cancel recording (Esc)");
    let photo = capture_bar(&m, Mode::Rectangle, true, true, false, false);
    assert_eq!(tip(&photo, ModeMenu), "Screenshot area");
    assert_eq!(tip(&photo, Close), "Close (Esc)");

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
            Close,
            RecStart
        ]
    );
    assert_eq!(tip(&start, RecStart), "Start recording");
    assert_eq!(tip(&start, Close), "Cancel recording (Esc)");
    assert_eq!(tip(&start, RecSystemSound), "Mute system audio");
    assert_eq!(tip(&start, RecMicrophone), "Unmute microphone");
    assert_eq!(start.rect.top, 708);
    assert_eq!(start.rect.right, 1200);
    assert!(inside(start.rect, m.bounds));
    let muted = start_bar(selection, m.bounds, 100, &start_state(false, true));
    let state =
        |bar: &snip_render::Bar, id| bar.controls.iter().find(|c| c.id == id).unwrap().state;
    assert_eq!(state(&muted, RecSystemSound), ControlState::Normal);
    assert_eq!(state(&muted, RecMicrophone), ControlState::Checked);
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

/// The Start bar and the record bar are one bar in two states: for any zone (room below,
/// above, none: inside at the bottom centre) and at 100, 125 and 150 %, the same right
/// edge, top and height, the same switches, Close on Discard's cell and Start on Stop's,
/// to the pixel. The record bar's front slot is fitted to the time: narrower, its right
/// edge on the Start bar's slot's, the bar's left edge moved in by as much. At every width
/// the slot glides through, nothing but the slot and the left edge moves.
#[test]
fn the_start_bar_and_the_record_bar_coincide() {
    use ControlId::*;
    let area = rect(0, 0, 1920, 1040);
    let cell = |bar: &snip_render::Bar, id| bar.controls.iter().find(|c| c.id == id).unwrap().rect;
    for scale in [100, 125, 150] {
        for zone in [
            rect(400, 300, 1200, 700),
            rect(400, 300, 1200, 1030),
            rect(0, 0, 1920, 1040),
            rect(1700, 900, 1910, 1000),
        ] {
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
            for share in [0.0, 0.3, 0.5, 1.0] {
                let px = glide_slot_px(from, to, share);
                let glide = record_bar_with_slot(zone, area, scale, &s, px);
                let at = format!("{at}, {share} of the glide");
                assert_eq!(
                    (glide.rect.right, glide.rect.top, glide.rect.bottom),
                    (start.rect.right, start.rect.top, start.rect.bottom),
                    "{at}"
                );
                assert_eq!(
                    glide.rect.width() as i32,
                    start.rect.width() as i32 - from + px
                );
                let slot = cell(&glide, RecTime);
                assert_eq!(slot.right, cell(&start, RecZoneSize(size)).right, "{at}");
                assert_eq!(
                    slot.left - glide.rect.left,
                    cell(&start, RecZoneSize(size)).left - start.rect.left
                );
                assert_eq!(cell(&start, Close), cell(&glide, RecDiscard), "{at}");
                assert_eq!(cell(&start, RecStart), cell(&glide, RecStop), "{at}");
                for id in [RecSystemSound, RecMicrophone, RecPause] {
                    assert_eq!(cell(&start, id), cell(&glide, id), "{at}");
                }
            }
            assert_eq!(rec, record_bar_with_slot(zone, area, scale, &s, to), "{at}");
        }
    }
    // The Start bar's slot changes width only when a side gains or loses a digit.
    let w = |w, h| start_slot_px(Size { w, h }, 100);
    assert_eq!(w(1192, 494), w(1000, 100));
    assert!(w(998, 494) < w(1000, 494));
    assert!(w(1192, 98) < w(1192, 100));
    // The glide: the table's 250 ms, decelerating; at once without Windows' animations.
    assert_eq!(slot_glide_share(0, true), 0.0);
    assert!(slot_glide_share(125, true) > 0.5);
    assert_eq!(slot_glide_share(250, true), 1.0);
    assert_eq!(slot_glide_share(0, false), 1.0);
}

#[test]
fn border_grows_the_zone_and_the_countdown_runs_three_seconds() {
    assert_eq!(BORDER_DIP, 2.0);
    assert_eq!(
        border_rect(rect(100, 100, 300, 200), 150),
        rect(97, 97, 303, 203)
    );
    assert_eq!((COUNTDOWN_SECONDS, COUNTDOWN_DISC_DIP), (3, 96.0));
    // 3, 2, 1, one arc draining per second, nothing refilled.
    let at = |ms| countdown_frame(ms, true);
    assert_eq!(at(100).number, 3);
    assert_eq!(at(1_000).number, 2);
    assert!((at(1_500).left - 1.5).abs() < 1e-3);
    assert!(at(999).left > at(1_001).left);
    assert_eq!(at(2_999).number, 1);
    // It fades and grows in.
    assert_eq!(at(0).opacity, 0.0);
    assert!(at(0).scale < 1.0);
    assert_eq!((at(500).opacity, at(500).scale), (1.0, 1.0));
    // One digit at a time: each leaves upwards in the 83 ms before its second ends, the
    // next rises in from below on the second.
    let leaving = at(960);
    assert_eq!(leaving.number, 3);
    assert!(
        leaving.digit < 0.6 && leaving.digit_dip < 0.0,
        "{leaving:?}"
    );
    let entering = at(1_000);
    assert_eq!(
        (entering.number, entering.digit, entering.digit_dip),
        (2, 0.0, 10.0)
    );
    assert_eq!((at(1_200).digit, at(1_200).digit_dip), (1.0, 0.0));
    // The hint stays until the "1" leaves, and both are gone at 0.
    assert_eq!(at(2_900).hint, 1.0);
    assert!(at(2_990).hint < 0.2);
    // At 0 the dial holds, empty, until the recording starts (a late recorder).
    for ms in [3_000, 5_000] {
        let held = at(ms);
        assert_eq!(
            (held.number, held.left, held.hint, held.dot),
            (0, 0.0, 0.0, 0.0)
        );
        assert_eq!(held.opacity, 1.0);
    }
    // Then the dot comes in over 83 ms, and the disc leaves over the next 167 ms.
    let zero = |ms| countdown_zero(&at(3_000), ms, true);
    assert_eq!(zero(0).unwrap().dot, 0.0);
    let dot = zero(83).unwrap();
    assert_eq!((dot.dot, dot.dot_scale, dot.opacity), (1.0, 1.0, 1.0));
    let fading = zero(83 + 83).unwrap();
    assert!((fading.opacity - 0.5).abs() < 0.01, "{fading:?}");
    assert!(fading.scale < 1.0 && fading.dot == 1.0);
    assert!(zero(250).is_none());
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

fn canvas(size: Size, dark: bool, paint: impl FnOnce(&mut snip_render::Painter<'_>)) -> Bitmap {
    let r = Renderer::new(Backend::Software).unwrap();
    let mut t = r.offscreen(size).unwrap();
    let mut p = t.begin().unwrap();
    // A plain desktop, light or dark.
    p.clear(if dark {
        [0x2b, 0x24, 0x1f, 0xff]
    } else {
        [0xe8, 0xe2, 0xdc, 0xff]
    });
    paint(&mut p);
    p.finish().unwrap();
    t.read_back().unwrap()
}

/// The record bar's states at 100 %, one per row: recording (system sound on, microphone
/// off: the defaults); paused, showing the time; paused, showing "Paused"; microphone on;
/// microphone unavailable. Pause is hovered on the paused rows.
fn record_bar_sheet(dark: bool) -> Bitmap {
    let row_h = 64;
    let rows: [(RecordBarState, u64); 5] = [
        (state(false, RecMic::Off), 1_600),
        (
            RecordBarState {
                elapsed_ms: 84_000,
                ..state(true, RecMic::Off)
            },
            1_500,
        ),
        (
            RecordBarState {
                elapsed_ms: 84_000,
                ..state(true, RecMic::Off)
            },
            500,
        ),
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
    canvas(size, dark, |p| {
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
            let view = RecordBarView {
                bar: &bar,
                state: s,
                since_ms: *phase,
                changed: false,
                word_from: 0.0,
                dark,
                accent: ACCENT,
                surface: Surface::Solid,
                focus: None,
                motion: &Motion::SETTLED,
                animate: true,
                handover: None,
                mic_level: 0.0,
                dot_layer: false,
            };
            paint_record_bar(p, &view);
        }
    })
}

/// The record bar taking over from the Start bar at 100 %, one per row: the Start bar
/// (painted as the record bar paints itself), the record bar's first window (the Start
/// bar, to the pixel), then its one change of windows: the record bar at the time's width
/// under the first window, which fades out on top on decelerate, 20 ms and 60 ms in and
/// over at 167 ms; all during the countdown (Pause greyed on both). The right edge never
/// moves.
fn handover_sheet(dark: bool) -> Bitmap {
    let row_h = 64;
    let moments = [None, Some(0), Some(20), Some(60), Some(FAST_MS)];
    let s = RecordBarState {
        elapsed_ms: 0,
        ..state(false, RecMic::Off)
    };
    let size = Size {
        w: 440,
        h: row_h as u32 * moments.len() as u32,
    };
    canvas(size, dark, |p| {
        for (i, ms) in moments.iter().enumerate() {
            let top = i as i32 * row_h;
            let zone = rect(20, top - 400, 420, top);
            let area = rect(0, top - 400, 440, top + row_h);
            let start = start_bar(zone, area, 100, &start_state(true, false));
            let from = start_slot_px(start_state(true, false).size, 100);
            let to = record_slot_px(s.elapsed_ms, s.paused, 100);
            // As the helper has it while the recording counts down: Pause greyed.
            let counting = |mut bar: snip_render::Bar| {
                for c in &mut bar.controls {
                    if c.id == ControlId::RecPause {
                        c.state = ControlState::Disabled;
                    }
                }
                bar
            };
            let first = counting(record_bar_with_slot(zone, area, 100, &s, from));
            let second = counting(record_bar_with_slot(zone, area, 100, &s, to));
            let paint = |p: &mut snip_render::Painter<'_>, bar, handover| {
                let view = RecordBarView {
                    bar,
                    state: &s,
                    since_ms: 0,
                    changed: false,
                    word_from: 0.0,
                    dark,
                    accent: ACCENT,
                    surface: Surface::Solid,
                    focus: None,
                    motion: &Motion::SETTLED,
                    animate: false,
                    handover,
                    mic_level: 0.0,
                    dot_layer: false,
                };
                paint_record_bar(p, &view);
            };
            let looks_like_start = Some(Handover {
                start: &start,
                share: 0.0,
            });
            match *ms {
                None => paint(p, &start, None),
                Some(0) => paint(p, &first, looks_like_start),
                Some(ms) => {
                    paint(p, &second, None);
                    let opacity = 1.0 - decelerate(ms as f32 / FAST_MS as f32);
                    p.opacity(opacity, |p| paint(p, &first, looks_like_start));
                }
            }
        }
    })
}

/// The record bar's first frame is the Start bar's, to the pixel: the windows hand over
/// with nothing changing on screen. Then the Start bar fades out over the record bar.
#[test]
fn the_record_bar_starts_as_the_start_bar_and_cross_fades() {
    let sheet = handover_sheet(true);
    let row = |i: u32| -> Vec<u8> {
        let stride = sheet.size.w as usize * 4;
        let from = (i * 64) as usize * stride;
        sheet.bgra[from..from + 64 * stride].to_vec()
    };
    assert!(
        row(0) == row(1),
        "the change's first frame is the Start bar"
    );
    assert!(row(1) != row(2) && row(2) != row(3) && row(3) != row(4));
    assert_picture("record-bar-handover-dark", &sheet);
    assert_picture("record-bar-handover-light", &handover_sheet(false));
}

/// The record bar recording with the microphone on, at 100 % and 150 %, one per row: the
/// microphone's mark at rest (silence), at a mid level and at full level, widening from
/// its middle as the system sound's mark sits beside it.
fn mic_level_sheet(dark: bool) -> Bitmap {
    let levels = [0.0, 0.5, 1.0];
    let s = RecordBarState {
        elapsed_ms: 723_000,
        ..state(false, RecMic::On)
    };
    let mut rows = Vec::new();
    for scale in [100, 150] {
        for level in levels {
            rows.push((scale, level));
        }
    }
    let row_h = |scale: i32| 64 * scale / 100;
    let h: i32 = rows.iter().map(|(scale, _)| row_h(*scale)).sum();
    canvas(
        Size {
            w: 660,
            h: h as u32,
        },
        dark,
        |p| {
            let mut top = 0;
            for (scale, level) in rows {
                let zone = rect(20, top - 400, 640, top);
                let area = rect(0, top - 400, 660, top + row_h(scale));
                let bar = record_bar(zone, area, scale as u32, &s);
                let view = RecordBarView {
                    bar: &bar,
                    state: &s,
                    since_ms: 400,
                    changed: false,
                    word_from: 0.0,
                    dark,
                    accent: ACCENT,
                    surface: Surface::Solid,
                    focus: None,
                    motion: &Motion::SETTLED,
                    animate: true,
                    handover: None,
                    mic_level: level,
                    dot_layer: false,
                };
                paint_record_bar(p, &view);
                top += row_h(scale);
            }
        },
    )
}

#[test]
fn record_bar_mic_level_pictures() {
    assert_picture("record-bar-mic-level-dark", &mic_level_sheet(true));
    assert_picture("record-bar-mic-level-light", &mic_level_sheet(false));
}

#[test]
fn record_bar_pictures() {
    assert_picture("record-bar-dark", &record_bar_sheet(true));
    assert_picture("record-bar-light", &record_bar_sheet(false));
}

/// The countdown at 100 % at a few moments, one per cell: "3" early, "2" with its arc half
/// gone, "1" late in its second, the "1" leaving with the hint just before 0, and the dot
/// at 0. With `animate` false (Windows' "Animation effects" off): "3", "2" and "1" each
/// mid-second, the arcs going out whole.
fn countdown_sheet(dark: bool, animate: bool) -> Bitmap {
    let cell = 200;
    let frames: Vec<_> = if animate {
        let held = countdown_frame(3_000, true);
        vec![
            countdown_frame(400, true),
            countdown_frame(1_500, true),
            countdown_frame(2_600, true),
            countdown_frame(2_960, true),
            countdown_zero(&held, 83, true).unwrap(),
        ]
    } else {
        [500, 1_500, 2_500]
            .map(|ms| countdown_frame(ms, false))
            .to_vec()
    };
    let size = Size {
        w: cell * frames.len() as u32,
        h: cell,
    };
    canvas(size, dark, |p| {
        let backdrop = Backdrop::new(0.0);
        for (i, frame) in frames.iter().enumerate() {
            let centre = Point {
                x: (cell as i32) * i as i32 + cell as i32 / 2,
                y: 90,
            };
            paint_countdown(p, centre, 100, frame, dark, ACCENT, &backdrop);
        }
    })
}

#[test]
fn countdown_pictures() {
    assert_picture("countdown-dark", &countdown_sheet(true, true));
    assert_picture("countdown-light", &countdown_sheet(false, true));
    assert_picture("countdown-still-dark", &countdown_sheet(true, false));
}

/// The border at 100 % around two zones over white and over an accent-coloured patch:
/// recording (full accent) and paused (half).
#[test]
fn border_picture() {
    let picture = canvas(Size { w: 320, h: 140 }, true, |p| {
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
fn video_side_picture(dark: bool) -> Bitmap {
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
    canvas(Size { w: 480, h: 300 }, dark, |p| {
        let r: Rect = selection;
        p.stroke_rect(
            snip_geometry::RectF::from(r).grow(-0.5),
            1.0,
            [0xff, 0xff, 0xff, 0xff],
        );
        paint_bar(p, &bar, dark, ACCENT, None);
        paint_bar(p, &start, dark, ACCENT, None);
    })
}

#[test]
fn capture_bar_video_pictures() {
    assert_picture("capture-bar-video-dark", &video_side_picture(true));
    assert_picture("capture-bar-video-light", &video_side_picture(false));
}

/// The capture bar 40 ms into its change from Photo to Video: the panel closing up, Close
/// gliding left, Quick markup and More tools half faded out, the pill on its way to Video.
fn morph_picture(dark: bool) -> Bitmap {
    let m = monitor(rect(0, 0, 480, 100), 100);
    let photo = capture_bar(&m, Mode::Rectangle, false, true, false, false);
    let video = capture_bar(&m, Mode::Rectangle, false, true, true, false);
    let now = std::time::Instant::now();
    let mut a = BarAnimations::new(true);
    a.bar_at_once(&photo);
    a.update(&photo, None, now - std::time::Duration::from_secs(1));
    a.update(&video, None, now);
    let motion = a.motion(now + std::time::Duration::from_millis(40));
    assert!(motion.bar_morph.is_some());
    let backdrop = Backdrop::new(0.0);
    canvas(Size { w: 480, h: 100 }, dark, |p| {
        paint_bar_with(p, &video, dark, ACCENT, None, &motion, &backdrop, None);
    })
}

#[test]
fn capture_bar_morph_pictures() {
    assert_picture("capture-bar-morph-dark", &morph_picture(true));
    assert_picture("capture-bar-morph-light", &morph_picture(false));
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
    fn slot_view<'a>(
        bar: &'a snip_render::Bar,
        s: &'a RecordBarState,
        motion: &'a Motion,
        since_ms: u64,
    ) -> RecordBarView<'a> {
        RecordBarView {
            bar,
            state: s,
            since_ms,
            changed: false,
            word_from: 0.0,
            dark: true,
            accent: ACCENT,
            surface: Surface::Solid,
            focus: None,
            motion,
            animate: true,
            handover: None,
            mic_level: 0.0,
            dot_layer: false,
        }
    }
    let settled = Motion::SETTLED;
    let view = |s, since_ms| slot_view(&bar, s, &settled, since_ms);
    let (s7, s8) = (&s7, &s8);
    let size = Size { w: 440, h: 64 };
    let r = Renderer::new(Backend::Software).unwrap();
    let paint = |t: &mut snip_render::Target, f: &dyn Fn(&mut snip_render::Painter<'_>)| {
        let mut p = t.begin().unwrap();
        f(&mut p);
        p.finish().unwrap();
        t.read_back().unwrap()
    };
    let backdrop = [0x2b, 0x24, 0x1f, 0xff];
    let mut t = r.offscreen(size).unwrap();
    let before = paint(&mut t, &|p| {
        p.clear(backdrop);
        paint_record_bar(p, &view(s7, 400));
    });
    let after = paint(&mut t, &|p| paint_time_slot(p, &view(s8, 1_200)));
    let slot = bar
        .controls
        .iter()
        .find(|c| c.id == ControlId::RecTime)
        .unwrap()
        .rect;
    assert!(changed_only_in(&before, &after, slot) > 0);
    let mut whole = r.offscreen(size).unwrap();
    let whole = paint(&mut whole, &|p| {
        p.clear(backdrop);
        paint_record_bar(p, &view(s8, 1_200));
    });
    assert!(
        whole == after,
        "the slot alone paints as the whole bar does"
    );

    // The microphone's cell alone: its level line moves, nothing else does.
    let on = state(false, RecMic::On);
    let mic_bar = record_bar(rect(20, -400, 420, 0), rect(0, -400, 440, 64), 100, &on);
    let level = |mic_level| RecordBarView {
        mic_level,
        ..slot_view(&mic_bar, &on, &settled, 400)
    };
    let mut t = r.offscreen(size).unwrap();
    let before = paint(&mut t, &|p| {
        p.clear(backdrop);
        paint_record_bar(p, &level(0.2));
    });
    let after = paint(&mut t, &|p| paint_mic_cell(p, &level(0.7)));
    let cell = mic_cell(&mic_bar).unwrap();
    let cell = rect(
        cell.left as i32,
        cell.top as i32,
        cell.right as i32,
        cell.bottom as i32,
    );
    assert!(changed_only_in(&before, &after, cell) > 0);
    let mut whole = r.offscreen(size).unwrap();
    let whole = paint(&mut whole, &|p| {
        p.clear(backdrop);
        paint_record_bar(p, &level(0.7));
    });
    assert!(
        whole == after,
        "the microphone alone paints as the whole bar does"
    );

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
    assert_eq!(
        time_slot_repaint_ms(&slot_view(&bar, &paused, &settled, 500)),
        500
    );
    assert_eq!(
        time_slot_repaint_ms(&slot_view(&bar, &paused, &settled, 1_050)),
        0
    );
    assert!(record_dot(&slot_view(&bar, &paused, &settled, 500), from).is_none());
}

/// On a resume, "Paused" fades out with the change from where it stood: the slot starts as
/// the paused one showing the word, and ends as a recording one that never paused.
#[test]
fn resume_fades_the_paused_word_out() {
    let paused = state(true, RecMic::Off);
    let going = state(false, RecMic::Off);
    let bar = record_bar(rect(20, -400, 420, 0), rect(0, -400, 440, 64), 100, &going);
    let settled = Motion::SETTLED;
    let view = |s, since_ms, changed, word_from| RecordBarView {
        bar: &bar,
        state: s,
        since_ms,
        changed,
        word_from,
        dark: true,
        accent: ACCENT,
        surface: Surface::Solid,
        focus: None,
        motion: &settled,
        animate: false,
        handover: None,
        mic_level: 0.0,
        dot_layer: false,
    };
    let r = Renderer::new(Backend::Software).unwrap();
    let slot = |v: &RecordBarView<'_>| {
        let mut t = r.offscreen(Size { w: 440, h: 64 }).unwrap();
        let mut p = t.begin().unwrap();
        p.clear([0x2b, 0x24, 0x1f, 0xff]);
        paint_time_slot(&mut p, v);
        p.finish().unwrap();
        t.read_back().unwrap()
    };
    // Animated so the change runs; the dot's pulse is held still by the views below.
    let resumed = |since_ms, word_from| RecordBarView {
        animate: true,
        ..view(&going, since_ms, true, word_from)
    };
    let word_shown = RecordBarView {
        animate: true,
        ..view(&paused, 500, false, 0.0)
    };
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
