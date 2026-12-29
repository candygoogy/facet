//! The colour picker.

use super::*;

#[test]
fn a_colour_pick_waits_only_for_its_own_display() {
    let left = rect(-96, 0, 0, 64);
    let right = left.translate(96, 0);
    let layout = Layout::new(vec![
        Monitor {
            id: MonitorId(1),
            bounds: left,
            scale_percent: 100,
            hdr: false,
        },
        Monitor {
            id: MonitorId(2),
            bounds: right,
            scale_percent: 150,
            hdr: false,
        },
    ])
    .unwrap();
    let renderer = Renderer::new(Backend::Software).unwrap();
    let mut dirty = snip_geometry::Bitmap::new(left.size());
    dirty.bgra.fill(255);
    let mut frozen =
        Frozen::from_pictures(&renderer.device(), &layout, &[dirty.clone(), dirty.clone()])
            .unwrap();
    for (index, shade) in [42, 84].into_iter().enumerate() {
        let mut clean = dirty.clone();
        for pixel in clean.bgra.as_chunks_mut::<4>().0 {
            pixel[..3].fill(shade);
        }
        frozen.clean_when_waited_for(index, clean).unwrap();
    }
    let bar = snip_render::color_picker_bar(&layout.monitors()[0], [0; 4], ColorFormat::Hex, false);
    let blank = Selection::new(Mode::Rectangle, layout.clone(), Vec::new(), 4);
    let mut picker = Picker::new(&frozen, &layout, bar, blank, ColorFormat::Hex);
    // The magnifier spans the seam. Only the centre determines the colour.
    for (i, point, shade) in [(0, at(-1, 32), 42), (1, at(0, 32), 84)] {
        let sample = Rect::from_points(point, point);
        assert!(frozen.clean_pending_in(sample));
        let settled = frozen.refresh_display(CleanRequest::WaitIn(sample), |_, _| true);
        assert_eq!(settled, [layout.monitors()[i].id]);
        assert!(!frozen.clean_pending_in(sample));
        picker.reread(&frozen, &layout, Some(point));
        assert_eq!(picker.readbacks_started().1, i == 1);
        assert_eq!(picker.fix(point, Some(&frozen), &layout), Some(true));
        assert_eq!(picker.color, [shade, shade, shade, 255]);
        if i == 0 {
            // A failed small read still gets the whole-screen fallback
            // while the other monitor's answer is pending.
            Picker::fail_start_around_for_test(1);
            picker.reread(&frozen, &layout, Some(point));
            assert!(picker.readbacks_started().1);
        }
    }
    assert!(!frozen.clean_pending());
}

/// Read the initial sample, then keep the colour as the click handler does.
/// The bitmap ends at x=48. A worker can replace a larger patch or all pixels.
fn pick_during_replacement(point: Point, whole: bool) {
    let (mut frozen, mut clean) = super::scan::pointer_fixture();
    let layout = frozen.layout().clone();
    let pointer = rect(32, 24, 48, 40);
    let patch = rect(20, 12, 60, 52);
    assert!(!pointer.contains(point));
    assert_eq!(patch.contains(point), !whole);
    clean.bgra.fill(255);
    for y in pointer.top..pointer.bottom {
        let start = (y as usize * clean.size.w as usize + pointer.left as usize) * 4;
        clean.bgra[start..start + pointer.width() as usize * 4].fill(0);
    }
    let offset = (point.y as usize * clean.size.w as usize + point.x as usize) * 4;
    clean.bgra[offset..offset + 3].fill(42);
    if whole {
        frozen.clean_when_waited_for(0, clean).unwrap();
    } else {
        frozen.clean_later_over(0, clean, None, patch).unwrap();
    }
    let bar = snip_render::color_picker_bar(&layout.monitors()[0], [0; 4], ColorFormat::Hex, false);
    let blank = Selection::new(Mode::Rectangle, layout.clone(), Vec::new(), 4);
    let mut picker = Picker::new(&frozen, &layout, bar, blank, ColorFormat::Hex);
    picker.follow(Some(point), &layout, Some(&frozen));
    assert_eq!(picker.live(), Some([255; 4]));
    if frozen.clean_pending_in(Rect::from_points(point, point)) {
        frozen.settle();
        picker.reread(&frozen, &layout, Some(point));
    }
    assert_eq!(picker.fix(point, Some(&frozen), &layout), Some(true));
    assert_eq!(picker.color, [42, 42, 42, 255]);
}

#[test]
fn a_pick_beside_the_pointer_waits_for_the_larger_patch() {
    pick_during_replacement(at(48, 31), false);
}

#[test]
fn a_pick_far_from_the_pointer_waits_for_a_whole_monitor_replacement() {
    pick_during_replacement(at(80, 46), true);
}

/// A frozen screen whose every pixel tells where it is: blue `x`, green `y`, red 7.
fn pattern_frozen(overlay: &mut Overlay, layout: &Layout) -> Frozen {
    let device = overlay.device().unwrap();
    let pictures: Vec<snip_geometry::Bitmap> = layout
        .monitors()
        .iter()
        .map(|m| {
            let size = m.bounds.size();
            let mut b = snip_geometry::Bitmap::new(size);
            for y in 0..size.h {
                for x in 0..size.w {
                    let i = ((y * size.w + x) * 4) as usize;
                    b.bgra[i..i + 4].copy_from_slice(&[x as u8, y as u8, 7, 255]);
                }
            }
            b
        })
        .collect();
    Frozen::from_pictures(&device, layout, &pictures).unwrap()
}

fn bar_ids(overlay: &Overlay) -> Vec<ControlId> {
    let state = overlay.state.borrow();
    let bar = &state.session.as_ref().unwrap().bar;
    bar.controls.iter().map(|c| c.id).collect()
}

fn picking(overlay: &Overlay) -> bool {
    let state = overlay.state.borrow();
    state.session.as_ref().unwrap().is_picker()
}

/// An overlay over `frozen` with a selection 200,200..800,600 (Quick markup on), then the
/// colour picker opened from More tools.
fn overlay_with_the_picker(grey: bool) -> Overlay {
    picker_overlay(grey, false)
}

/// [`overlay_with_the_picker`], with Windows' "Animation effects" as `animations`.
fn picker_overlay(grey: bool, animations: bool) -> Overlay {
    let bounds = rect(0, 0, 1280, 720);
    let (mut overlay, layout) = hidden_overlay(bounds, animations);
    let frozen = if grey {
        grey_frozen(&mut overlay, &layout)
    } else {
        pattern_frozen(&mut overlay, &layout)
    };
    overlay
        .show(frozen, Vec::new(), Mode::Rectangle, true)
        .unwrap();
    settle_frames(&mut overlay);
    pointer_drag(&overlay, at(200, 200), at(800, 600));
    settle_frames(&mut overlay);
    let more = bar_point(&overlay, ControlId::MoreTools);
    click_at(&mut overlay, more);
    {
        let state = overlay.state.borrow();
        let bar = &state.session.as_ref().unwrap().bar;
        assert!(bar.menu_open());
        assert_eq!(bar.menu.button, ControlId::MoreTools);
    }
    let item = bar_point(&overlay, ControlId::ToolColorPicker);
    click_at(&mut overlay, item);
    assert!(picking(&overlay));
    settle_frames(&mut overlay);
    overlay
}

fn bands_shown(overlay: &Overlay) -> bool {
    let state = overlay.state.borrow();
    state
        .windows
        .iter()
        .any(|w| w.stack.bands().iter().any(Option::is_some))
}

/// The overlay's picker bar is [`snip_render::color_picker_bar`] where the capture bar is;
/// the editor shows the same bar under its command row (`editor_window`'s
/// `the_editor_s_picker_bar_is_the_overlay_s_bar`), and both run it with
/// [`crate::picker::bar_key`].
#[test]
fn the_picker_s_bar_is_the_shared_one() {
    let overlay = overlay_with_the_picker(false);
    let state = overlay.state.borrow();
    let bar = &state.session.as_ref().unwrap().bar;
    let monitor = state.layout.nearest(centre_of_rect(bar.rect)).clone();
    let shared = snip_render::color_picker_bar(&monitor, [0; 4], ColorFormat::Hex, false);
    assert_eq!(*bar, shared.with_states_of(bar));
}

/// Win+Shift+C: the overlay opens straight in the picker, with no dim, its bar (no Back)
/// at the top of the monitor under the pointer, and the magnifier at the pointer, read
/// ahead of the whole desktop, from the frame its pixels are in by (it fades in: the first
/// frame does not wait for them). The bar stays on its monitor; Esc closes the overlay.
#[test]
fn the_picker_s_key_opens_the_overlay_straight_in_the_picker() {
    let monitor = |id, left| Monitor {
        id: MonitorId(id),
        bounds: rect(left, 0, left + 1280, 720),
        scale_percent: 100,
        hdr: false,
    };
    let layout = Layout::new(vec![monitor(1, 0), monitor(2, 1280)]).unwrap();
    let (mut overlay, layout) = hidden_overlay_on(layout, true);
    let frozen = pattern_frozen(&mut overlay, &layout);
    overlay.state.borrow_mut().pointer_now = || Some(Point { x: 1500, y: 300 });
    overlay.show_picker(frozen, Activation::Focused).unwrap();
    assert!(picking(&overlay));
    use ControlId::*;
    assert_eq!(
        bar_ids(&overlay),
        [HexValue, ColorFormat, CopyOnClick, Close]
    );
    let bar_on_the_second_monitor = |overlay: &Overlay| {
        let state = overlay.state.borrow();
        let bar = state.session.as_ref().unwrap().bar.rect;
        bar.left >= 1280 && bar.top < 100
    };
    assert!(bar_on_the_second_monitor(&overlay));
    {
        let state = overlay.state.borrow();
        let picker = state.session.as_ref().unwrap().picker().unwrap();
        assert!(
            !picker.desktop_in(),
            "the first frame waited for the whole desktop"
        );
    }
    let magnifier_shows = |o: &Overlay| {
        let state = o.state.borrow();
        let picker = state.session.as_ref().unwrap().picker().unwrap();
        picker.view(Instant::now()).is_some()
    };
    assert!(run_until(
        &mut overlay,
        Duration::from_secs(5),
        magnifier_shows
    ));
    {
        let state = overlay.state.borrow();
        let picker = state.session.as_ref().unwrap().picker().unwrap();
        let view = picker.view(Instant::now()).unwrap();
        // The pattern's pixel at 1500,300: 220,300 on the second monitor.
        assert_eq!(centre_cell(&view), Some([220, 44, 7, 255]));
    }
    settle_frames(&mut overlay);
    assert!(!bands_shown(&overlay), "the dim shows");
    // The pointer crosses to the first monitor.
    overlay.state.borrow_mut().pointer_now = || Some(Point { x: 300, y: 200 });
    overlay.state.borrow_mut().on_move(at(300, 200), false);
    assert!(bar_on_the_second_monitor(&overlay));
    {
        let state = overlay.state.borrow();
        let view = state
            .session
            .as_ref()
            .unwrap()
            .picker()
            .unwrap()
            .view(Instant::now());
        assert_eq!(centre_cell(&view.unwrap()), Some([44, 200, 7, 255]));
    }
    assert!(overlay.state.borrow_mut().on_key(VK_ESCAPE.0, NO_MODS));
    assert!(!overlay.is_open());
    assert_eq!(
        overlay.state.borrow().cancelled_by,
        Some("Esc in the overlay's window")
    );
    // Its unseen capture bar was nobody's choice: the next screenshot keeps the user's.
    assert_eq!(overlay.last_choices(), None);
    settle_frames(&mut overlay);
}

#[test]
fn back_returns_to_the_capture_bar() {
    let mut overlay = overlay_with_the_picker(true);
    use ControlId::*;
    assert_eq!(
        bar_ids(&overlay),
        [Back, HexValue, ColorFormat, CopyOnClick, Close]
    );
    // The screen is not dimmed while picking; the selection's toolbar is not shown.
    assert!(!bands_shown(&overlay), "the dim shows while picking");
    overlay.state.borrow_mut().on_move(at(400, 300), false);
    {
        let state = overlay.state.borrow();
        let s = state.session.as_ref().unwrap();
        let picker = s.picker().unwrap();
        let view = picker
            .view(Instant::now())
            .expect("the magnifier follows the pointer");
        assert!(!view.magnifier.rect.contains(at(400, 300)));
        assert_eq!(centre_cell(&view), Some([0x80, 0x80, 0x80, 0xff]));
        assert!(!over_controls(s, at(500, 610)), "the toolbar is hidden");
    }
    let back = bar_point(&overlay, Back);
    click_at(&mut overlay, back);
    assert!(!picking(&overlay));
    assert_eq!(bar_ids(&overlay), [ModeMenu, QuickMarkup, MoreTools, Close]);
    settle_frames(&mut overlay);
    assert!(bands_shown(&overlay), "the dim is back");
    {
        let state = overlay.state.borrow();
        let s = state.session.as_ref().unwrap();
        assert!(s.selection.region().is_some(), "the selection is kept");
        assert!(s.markup.shown_toolbar().is_some(), "its toolbar is back");
    }
    // Esc leaves the picker too, and the overlay stays open.
    let more = bar_point(&overlay, MoreTools);
    click_at(&mut overlay, more);
    let item = bar_point(&overlay, ToolColorPicker);
    click_at(&mut overlay, item);
    assert!(picking(&overlay));
    assert!(overlay.state.borrow_mut().on_key(VK_ESCAPE.0, NO_MODS));
    assert!(!picking(&overlay));
    assert!(overlay.is_open());
    assert_eq!(bar_ids(&overlay), [ModeMenu, QuickMarkup, MoreTools, Close]);
    overlay.cancel(CloseReason::DisplayChanged);
    settle_frames(&mut overlay);
}

/// Opens the colour picker again on `overlay`, over the position pattern, as
/// [`overlay_with_the_picker`] does.
fn picker_again(overlay: &mut Overlay) {
    let layout = overlay.state.borrow().layout.clone();
    let frozen = pattern_frozen(overlay, &layout);
    overlay
        .show(frozen, Vec::new(), Mode::Rectangle, true)
        .unwrap();
    settle_frames(overlay);
    let more = bar_point(overlay, ControlId::MoreTools);
    click_at(overlay, more);
    let item = bar_point(overlay, ControlId::ToolColorPicker);
    click_at(overlay, item);
    assert!(picking(overlay));
    settle_frames(overlay);
}

fn copied_text(overlay: &mut Overlay) -> Option<String> {
    match overlay.take_result().map(|(r, _)| r) {
        Some(OverlayResult::ColorCopied { colour, .. }) => Some(colour.value()),
        _ => None,
    }
}

#[test]
fn copy_on_click_copies_the_clicked_pixel_in_the_set_format() {
    // The toggle on the picker's bar; the pattern at 300,200
    // is red 7, green 200, blue 44.
    for (format, want) in [
        (PickerCopyFormat::Hex, "#07C82C"),
        (PickerCopyFormat::Rgb, "rgb(7, 200, 44)"),
        (PickerCopyFormat::Last, "#07C82C"),
    ] {
        let mut overlay = overlay_with_the_picker(false);
        overlay.set_picker_options(false, format);
        let toggle = bar_point(&overlay, ControlId::CopyOnClick);
        click_at(&mut overlay, toggle);
        assert_eq!(overlay.take_copy_on_click_change(), Some(true));
        assert_eq!(overlay.take_copy_on_click_change(), None);
        {
            let state = overlay.state.borrow();
            let bar = &state.session.as_ref().unwrap().bar;
            let c = bar.controls.iter().find(|c| c.id == ControlId::CopyOnClick);
            assert_eq!(c.map(|c| c.state), Some(ControlState::Checked));
        }
        click_at(&mut overlay, at(300, 200));
        assert_eq!(copied_on_click(), [want], "{format:?}");
        // The picker stays open; the bar shows what was copied, so
        // it confirms it in place: no toast.
        assert!(picking(&overlay));
        settle_frames(&mut overlay);
        assert_eq!(toast_says(&overlay), None);
        assert_eq!(checked(&overlay), Some(ControlId::HexValue), "{format:?}");
        overlay.cancel(CloseReason::DisplayChanged);
        settle_frames(&mut overlay);
    }
}

/// The copy button showing the check on the picker's bar as last painted, if any.
fn checked(overlay: &Overlay) -> Option<ControlId> {
    let state = overlay.state.borrow();
    let s = state.session.as_ref().unwrap();
    let marked: Vec<ControlId> = s
        .bar
        .controls
        .iter()
        .filter(|c| c.copied)
        .map(|c| c.id)
        .collect();
    assert!(marked.len() <= 1, "{marked:?}");
    marked.first().copied()
}

/// The check's clock moved on by `ms`, as if that much time had passed.
fn check_later(overlay: &Overlay, ms: u64) {
    let mut state = overlay.state.borrow_mut();
    let s = state.session.as_mut().unwrap();
    s.copied.age_by(Duration::from_millis(ms));
}

/// A picker copy shows the check on the value's copy button for 1.5 s, not a toast; a new
/// copy starts it again; at its end (the timer) it goes back to Copy's glyph.
#[test]
fn a_picker_copy_shows_the_check_for_1_5_s_and_a_new_copy_starts_it_again() {
    let mut overlay = overlay_with_the_picker(false);
    overlay.set_picker_options(true, PickerCopyFormat::Hex);
    click_at(&mut overlay, at(300, 200));
    assert_eq!(copied_on_click(), ["#07C82C"]);
    settle_frames(&mut overlay);
    assert_eq!(checked(&overlay), Some(ControlId::HexValue));
    assert_eq!(toast_says(&overlay), None);
    // Its tooltip says so meanwhile.
    {
        let state = overlay.state.borrow();
        let s = state.session.as_ref().unwrap();
        let bounds = state.layout.nearest(centre_of_rect(s.bar.rect)).bounds;
        let tip = tooltip_for(&s.bar, ControlId::HexValue, bounds).unwrap();
        assert_eq!(tip.text, snip_render::COPIED_TIP);
    }
    // 1 s on, another pick copies again: 1.5 s from then.
    check_later(&overlay, 1000);
    click_at(&mut overlay, at(310, 200));
    assert_eq!(copied_on_click().len(), 1);
    check_later(&overlay, 1000);
    overlay.state.borrow_mut().on_extract_timer();
    settle_frames(&mut overlay);
    assert_eq!(
        checked(&overlay),
        Some(ControlId::HexValue),
        "started again"
    );
    check_later(&overlay, 500);
    overlay.state.borrow_mut().on_extract_timer();
    settle_frames(&mut overlay);
    assert_eq!(checked(&overlay), None, "back to Copy's glyph");
    assert_eq!(toast_says(&overlay), None);
    overlay.cancel(CloseReason::DisplayChanged);
    settle_frames(&mut overlay);
}

/// Leaving the picker ends the check at once, and a colour picked without a copy ends it
/// too: the bar no longer shows what was copied.
#[test]
fn leaving_the_picker_or_a_new_colour_ends_the_check() {
    let mut overlay = overlay_with_the_picker(false);
    overlay.set_picker_options(true, PickerCopyFormat::Hex);
    click_at(&mut overlay, at(300, 200));
    settle_frames(&mut overlay);
    assert_eq!(checked(&overlay), Some(ControlId::HexValue));
    let back = bar_point(&overlay, ControlId::Back);
    click_at(&mut overlay, back);
    assert!(!picking(&overlay));
    {
        let state = overlay.state.borrow();
        assert_eq!(state.session.as_ref().unwrap().copied.id(), None);
    }
    // Copy on click off: a new colour takes the check away.
    let more = bar_point(&overlay, ControlId::MoreTools);
    click_at(&mut overlay, more);
    let item = bar_point(&overlay, ControlId::ToolColorPicker);
    click_at(&mut overlay, item);
    click_at(&mut overlay, at(300, 200));
    settle_frames(&mut overlay);
    assert_eq!(checked(&overlay), Some(ControlId::HexValue));
    let toggle = bar_point(&overlay, ControlId::CopyOnClick);
    click_at(&mut overlay, toggle);
    click_at(&mut overlay, at(320, 220));
    settle_frames(&mut overlay);
    assert_eq!(checked(&overlay), None);
    overlay.cancel(CloseReason::DisplayChanged);
    settle_frames(&mut overlay);
}

/// The check cross-fades with Copy's glyph; with Windows' "Animation effects" off the
/// glyphs swap at once.
#[test]
fn the_check_fades_in_only_with_animation_effects_on() {
    for animations in [true, false] {
        let mut overlay = picker_overlay(false, animations);
        overlay.set_picker_options(true, PickerCopyFormat::Hex);
        // The fade is read as of before the click, so a slow PC can't outlast it.
        let now = Instant::now();
        click_at(&mut overlay, at(300, 200));
        let fading = {
            let mut state = overlay.state.borrow_mut();
            let s = state.session.as_mut().unwrap();
            s.copied.mark(&mut s.bar.controls, now);
            s.motion.update(&s.bar, None, now);
            s.motion
                .motion(now)
                .copy_fades
                .iter()
                .any(|f| f.id == ControlId::HexValue)
        };
        assert_eq!(fading, animations);
        overlay.cancel(CloseReason::DisplayChanged);
        settle_frames(&mut overlay);
    }
}

/// `last` copies in the format last copied by hand, or last chosen on the bar's format
/// drop-down.
#[test]
fn last_follows_the_format_copied_by_hand_or_chosen_on_the_bar() {
    let mut overlay = overlay_with_the_picker(false);
    // By hand: RGB, from the format menu, then the value.
    click_at(&mut overlay, at(300, 200));
    let format = bar_point(&overlay, ControlId::ColorFormat);
    click_at(&mut overlay, format);
    let rgb = bar_point(&overlay, ControlId::FormatRgb);
    click_at(&mut overlay, rgb);
    let value = bar_point(&overlay, ControlId::RgbValue);
    click_at(&mut overlay, value);
    assert_eq!(
        copied_text(&mut overlay).as_deref(),
        Some("rgb(7, 200, 44)")
    );
    settle_frames(&mut overlay);
    // In the next picker "last" copies RGB, until HEX is chosen on the bar.
    overlay.set_picker_options(true, PickerCopyFormat::Last);
    picker_again(&mut overlay);
    click_at(&mut overlay, at(300, 200));
    assert_eq!(copied_on_click(), ["rgb(7, 200, 44)"]);
    let format = bar_point(&overlay, ControlId::ColorFormat);
    click_at(&mut overlay, format);
    let hex = bar_point(&overlay, ControlId::FormatHex);
    click_at(&mut overlay, hex);
    click_at(&mut overlay, at(300, 200));
    assert_eq!(copied_on_click(), ["#07C82C"]);
    overlay.cancel(CloseReason::DisplayChanged);
    settle_frames(&mut overlay);
}

#[test]
fn a_click_fixes_the_colour_and_its_value_is_copied() {
    let mut overlay = overlay_with_the_picker(false);
    // Before a click the bar has no colour: only the magnifier follows the pointer.
    overlay.state.borrow_mut().on_move(at(300, 200), false);
    let color = |o: &Overlay| {
        let state = o.state.borrow();
        state.session.as_ref().unwrap().picker().unwrap().color
    };
    assert_eq!(color(&overlay), [0; 4]);
    {
        let state = overlay.state.borrow();
        let s = state.session.as_ref().unwrap();
        let value = s.bar.controls.iter().find(|c| c.id == ControlId::HexValue);
        assert_eq!(value.map(|c| c.state), Some(ControlState::Disabled));
        let view = s.picker().unwrap().view(Instant::now()).unwrap();
        assert_eq!(centre_cell(&view), Some([44, 200, 7, 255]));
    }
    click_at(&mut overlay, at(300, 200));
    // Copy on click off: the click only fixes the colour; nothing is copied, the overlay
    // stays.
    assert!(overlay.is_open());
    assert!(copied_on_click().is_empty());
    // The pattern: blue 300 % 256, green 200, red 7. Moving on leaves it.
    assert_eq!(color(&overlay), [44, 200, 7, 255]);
    overlay.state.borrow_mut().on_move(at(310, 210), false);
    assert_eq!(color(&overlay), [44, 200, 7, 255]);
    // RGB from the format drop-down, then the value is clicked.
    let format = bar_point(&overlay, ControlId::ColorFormat);
    click_at(&mut overlay, format);
    let rgb = bar_point(&overlay, ControlId::FormatRgb);
    click_at(&mut overlay, rgb);
    assert_eq!(
        bar_ids(&overlay),
        [
            ControlId::Back,
            ControlId::RgbValue,
            ControlId::ColorFormat,
            ControlId::CopyOnClick,
            ControlId::Close
        ]
    );
    let value = bar_point(&overlay, ControlId::RgbValue);
    click_at(&mut overlay, value);
    let result = overlay.take_result().map(|(r, _)| r);
    assert!(
        matches!(
            &result,
            Some(OverlayResult::ColorCopied { colour, .. }) if colour.value() == "rgb(7, 200, 44)"
        ),
        "{result:?}"
    );
    settle_frames(&mut overlay);
    // The format is kept for the next picker; HEX as the value's text.
    assert_eq!(overlay.state.borrow().picker_format, ColorFormat::Rgb);
    assert_eq!(snip_render::format_hex([44, 200, 7, 255]), "#07C82C");
}

/// The bar's value colour and whether it can be clicked (fixed).
fn bar_value(overlay: &Overlay) -> ([u8; 4], bool) {
    let state = overlay.state.borrow();
    let bar = &state.session.as_ref().unwrap().bar;
    let (id, ink) = bar.ink[0];
    let state = bar.controls.iter().find(|c| c.id == id).unwrap().state;
    (ink, state != ControlState::Disabled)
}

/// Before a pick the bar shows the colour under the pointer, live (not clickable), and
/// follows it; a click fixes it, and moving on no longer changes it.
#[test]
fn before_a_pick_the_bar_shows_the_colour_under_the_pointer() {
    let mut overlay = overlay_with_the_picker(false);
    overlay.state.borrow_mut().on_move(at(300, 200), false);
    assert_eq!(bar_value(&overlay), ([44, 200, 7, 255], false));
    overlay.state.borrow_mut().on_move(at(310, 210), false);
    assert_eq!(bar_value(&overlay), ([54, 210, 7, 255], false));
    click_at(&mut overlay, at(310, 210));
    assert_eq!(bar_value(&overlay), ([54, 210, 7, 255], true));
    overlay.state.borrow_mut().on_move(at(320, 220), false);
    assert_eq!(bar_value(&overlay), ([54, 210, 7, 255], true));
    overlay.cancel(CloseReason::DisplayChanged);
    settle_frames(&mut overlay);

    // Opened by its key, the pixel under the pointer is on the bar from the first frame.
    let mut overlay = picker_by_key(false, PickerCopyFormat::Hex, false);
    assert_eq!(bar_value(&overlay), ([44, 200, 7, 255], false));
    overlay.cancel(CloseReason::DisplayChanged);
    settle_frames(&mut overlay);
}

#[test]
fn enter_picks_the_colour_under_the_pointer() {
    let mut overlay = overlay_with_the_picker(false);
    overlay.state.borrow_mut().pointer_now = || Some(Point { x: 100, y: 50 });
    assert!(overlay.state.borrow_mut().on_key(VK_RETURN.0, NO_MODS));
    {
        let state = overlay.state.borrow();
        let picker = state.session.as_ref().unwrap().picker().unwrap();
        assert_eq!(picker.color, [100, 50, 7, 255]);
    }
    overlay.cancel(CloseReason::DisplayChanged);
    settle_frames(&mut overlay);
}

#[test]
fn the_magnifier_repaints_only_around_itself() {
    let mut overlay = overlay_with_the_picker(true);
    overlay.state.borrow_mut().on_move(at(400, 300), false);
    settle_frames(&mut overlay);
    let mut presented = 0;
    for x in (405..=600).step_by(5) {
        overlay.state.borrow_mut().marks_px = 0;
        overlay
            .state
            .borrow_mut()
            .on_move(at(x, 300 + x % 7), false);
        turn(&mut overlay);
        let px = overlay.state.borrow().marks_px;
        if px > 0 {
            presented += 1;
        }
        // Where the magnifier was and where it is (with their shadows), not the bar or
        // the screen: about 2 x 196 x 228 pixels at most.
        assert!(px < 2 * 200 * 232, "{px} pixels at x {x}");
    }
    assert!(presented > 0, "the magnifier never moved on screen");
    overlay.cancel(CloseReason::DisplayChanged);
    settle_frames(&mut overlay);
}

#[test]
fn tab_leaves_the_open_format_menu_from_its_button() {
    for shift in [false, true] {
        let mut overlay = picker_overlay(true, false);
        let format = bar_point(&overlay, ControlId::ColorFormat);
        click_at(&mut overlay, format);
        let before = {
            let state = overlay.state.borrow();
            let bar = &state.session.as_ref().unwrap().bar;
            assert!(bar.menu_open());
            bar.controls.clone()
        };
        let mods = Mods { shift, ..NO_MODS };
        assert!(key(&overlay, VK_TAB.0, mods));
        let state = overlay.state.borrow();
        let s = state.session.as_ref().unwrap();
        assert!(!s.bar.menu_open());
        let next = s.bar.next_focus(Some(ControlId::ColorFormat), shift);
        assert_eq!(s.focus, Some(next));
        assert!(before.iter().any(|c| c.id == next), "on the bar itself");
    }
}

/// With the picker's format drop-down open, a click on the screen only closes the menu:
/// nothing is copied, no check shows. A check showing stays while the menu opens: it is
/// on the bar, never under the menu.
#[test]
fn with_the_format_menu_open_a_click_on_the_screen_only_closes_it() {
    let mut overlay = overlay_with_the_picker(false);
    let toggle = bar_point(&overlay, ControlId::CopyOnClick);
    click_at(&mut overlay, toggle);
    let format = bar_point(&overlay, ControlId::ColorFormat);
    click_at(&mut overlay, format);
    assert!(
        overlay
            .state
            .borrow()
            .session
            .as_ref()
            .unwrap()
            .bar
            .menu_open()
    );
    click_at(&mut overlay, at(300, 200));
    assert!(copied_on_click().is_empty());
    settle_frames(&mut overlay);
    assert_eq!(checked(&overlay), None);
    assert_eq!(toast_says(&overlay), None);
    assert!(
        !overlay
            .state
            .borrow()
            .session
            .as_ref()
            .unwrap()
            .bar
            .menu_open()
    );
    // Copied with the menu closed: the check; the menu opening leaves it.
    click_at(&mut overlay, at(300, 200));
    assert_eq!(copied_on_click(), ["#07C82C"]);
    click_at(&mut overlay, format);
    settle_frames(&mut overlay);
    assert_eq!(checked(&overlay), Some(ControlId::HexValue));
    assert_eq!(toast_says(&overlay), None);
    overlay.cancel(CloseReason::DisplayChanged);
    settle_frames(&mut overlay);
}

/// The middle cell of the picker's magnifier.
fn centre_cell(view: &snip_render::MagnifierView<'_>) -> Option<[u8; 4]> {
    match view.cells {
        snip_render::Cells::Pixels(b) => b.pixel(5, 5),
        snip_render::Cells::Picture(_) => None,
    }
}

#[test]
fn picker_dim_fades_smoothly_with_animations_and_snaps_without() {
    // With animations on: opening picker mid-entrance settles Stage::Entering, stops the
    // fade timer, starts a smooth fade down to 0.0, and keeps bands attached until done.
    let bounds = rect(0, 0, 1280, 720);
    let (mut overlay, layout) = hidden_overlay(bounds, true);
    let frozen = pattern_frozen(&mut overlay, &layout);
    overlay
        .show(frozen, Vec::new(), Mode::Rectangle, true)
        .unwrap();
    settle_frames(&mut overlay);
    {
        let mut state = overlay.state.borrow_mut();
        let since = Instant::now() - Duration::from_millis(120);
        state.session.as_mut().unwrap().stage = Stage::Entering { since };
        state.extend_fade(Instant::now() + Duration::from_millis(200));
        assert!(state.fade_end.is_some());
    }
    overlay.state.borrow_mut().open_picker();
    turn(&mut overlay);
    {
        let state = overlay.state.borrow();
        let s = state.session.as_ref().unwrap();
        assert!(s.is_picker());
        assert_eq!(s.stage, Stage::Settled);
        assert!(state.fade_end.is_none(), "fade timer must be stopped");
        let pd = s.picker_dim.expect("picker fade started");
        assert!(pd.from > 0.0 && pd.from <= 1.0, "from = {}", pd.from);
        assert_eq!(pd.to, 0.0);
    }
    assert!(
        bands_shown(&overlay),
        "bands stay attached during 167 ms fade-out"
    );
    // Firing on_fade_timer while picking must not restore dim.
    overlay.state.borrow_mut().on_fade_timer();
    {
        let state = overlay.state.borrow();
        let s = state.session.as_ref().unwrap();
        assert_eq!(s.picker_dim.unwrap().to, 0.0);
    }
    // Once the fade-out finishes, bands detach cleanly and dim opacity reads 0.0.
    {
        let mut state = overlay.state.borrow_mut();
        let s = state.session.as_mut().unwrap();
        s.picker_dim.as_mut().unwrap().since =
            Instant::now() - PICKER_DIM_TIME - PICKER_BAND_MARGIN - Duration::from_millis(10);
        assert_eq!(session_dim_opacity(s, Instant::now()), 0.0);
    }
    overlay.state.borrow_mut().on_move(at(400, 300), false);
    settle_frames(&mut overlay);
    assert!(!bands_shown(&overlay), "bands cleared once faded to 0");

    // Closing picker fades back 0.0 -> 1.0 and re-attaches bands.
    overlay.state.borrow_mut().close_picker();
    settle_frames(&mut overlay);
    {
        let state = overlay.state.borrow();
        let s = state.session.as_ref().unwrap();
        assert!(!s.is_picker());
        let pd = s.picker_dim.expect("picker fade back in started");
        assert_eq!(pd.from, 0.0);
        assert_eq!(pd.to, 1.0);
    }
    assert!(bands_shown(&overlay), "bands restored on close");
    overlay.cancel(CloseReason::DisplayChanged);
    settle_frames(&mut overlay);

    // With animations off: picker_dim stays None and bands snap immediately.
    let mut overlay = picker_overlay(true, false);
    assert!(
        overlay
            .state
            .borrow()
            .session
            .as_ref()
            .unwrap()
            .picker_dim
            .is_none()
    );
    assert!(!bands_shown(&overlay));
    overlay.state.borrow_mut().close_picker();
    settle_frames(&mut overlay);
    assert!(
        overlay
            .state
            .borrow()
            .session
            .as_ref()
            .unwrap()
            .picker_dim
            .is_none()
    );
    assert!(bands_shown(&overlay));
    overlay.cancel(CloseReason::DisplayChanged);
    settle_frames(&mut overlay);
}

#[test]
fn color_copied_exit_from_picker_starts_exit_fade_from_zero() {
    let mut overlay = picker_overlay(false, true);
    // Let the picker's 167 ms dim fade-out finish before copying a colour.
    {
        let mut state = overlay.state.borrow_mut();
        let s = state.session.as_mut().unwrap();
        if let Some(pd) = s.picker_dim.as_mut() {
            pd.since =
                Instant::now() - PICKER_DIM_TIME - PICKER_BAND_MARGIN - Duration::from_millis(10);
        }
    }
    click_at(&mut overlay, at(300, 200));
    let value = bar_point(&overlay, ControlId::HexValue);
    click_at(&mut overlay, value);
    let result = overlay.take_result().map(|(r, _)| r);
    assert!(matches!(result, Some(OverlayResult::ColorCopied { .. })));
    settle_frames(&mut overlay);
    {
        let state = overlay.state.borrow();
        let exit = state.exit.as_ref().expect("animated exit active");
        assert_eq!(
            exit.from, 0.0,
            "exiting from Color Picker must not flash dim back up"
        );
        assert!(
            matches!(
                state.windows[0].stack.marks_set(),
                snip_render::MarksSet::Fading { to: 0.0, .. }
            ),
            "picker bar still fades out cleanly"
        );
    }
    overlay.end_exit();
}

/// The overlay opened by the picker's key over the position pattern on one 1280 x 720
/// monitor, the pointer at 300,200 (red 7, green 200, blue 44), "Copy on click" `on` in
/// `format`, with Windows' "Animation effects" as `animations`.
fn picker_by_key(on: bool, format: PickerCopyFormat, animations: bool) -> Overlay {
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 1280, 720), animations);
    let frozen = pattern_frozen(&mut overlay, &layout);
    overlay.set_picker_options(on, format);
    overlay.state.borrow_mut().pointer_now = || Some(Point { x: 300, y: 200 });
    overlay.show_picker(frozen, Activation::Focused).unwrap();
    assert!(picking(&overlay));
    copied_on_click();
    overlay
}

/// Opened by its key, a click copies and closes: the overlay hands the colour, in the
/// format "Copy on click" copies, and the pixel clicked (its monitor gets the toast with
/// the swatch and value) to Core, which copies it. Nothing is copied by the overlay itself.
#[test]
fn the_key_opened_picker_copies_on_click_and_closes() {
    let mut overlay = picker_by_key(true, PickerCopyFormat::Rgb, false);
    click_at(&mut overlay, at(300, 200));
    assert!(!overlay.is_open());
    match overlay.take_result().map(|(r, _)| r) {
        Some(OverlayResult::ColorCopied { colour, at: area }) => {
            assert_eq!(colour.color, [44, 200, 7, 255]);
            assert_eq!(colour.format, ColorFormat::Rgb);
            assert_eq!(colour.value(), "rgb(7, 200, 44)");
            assert_eq!(area, rect(300, 200, 301, 201));
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(copied_on_click(), Vec::<String>::new());
    settle_frames(&mut overlay);
}

/// Shift+click copies and stays, the bar confirming it in place; with "Copy on click" off
/// a click only fixes the colour on the bar, and the picker stays.
#[test]
fn the_key_opened_picker_stays_on_shift_click_or_with_copy_on_click_off() {
    let mut overlay = picker_by_key(true, PickerCopyFormat::Hex, false);
    overlay.state.borrow_mut().mouse_shift = true;
    click_at(&mut overlay, at(300, 200));
    assert!(picking(&overlay));
    assert_eq!(copied_on_click(), ["#07C82C"]);
    settle_frames(&mut overlay);
    assert_eq!(checked(&overlay), Some(ControlId::HexValue));
    overlay.cancel(CloseReason::DisplayChanged);
    settle_frames(&mut overlay);

    let mut overlay = picker_by_key(false, PickerCopyFormat::Hex, false);
    click_at(&mut overlay, at(300, 200));
    assert!(picking(&overlay));
    {
        let state = overlay.state.borrow();
        let picker = state.session.as_ref().unwrap().picker().unwrap();
        assert_eq!(picker.color, [44, 200, 7, 255], "fixed on the bar");
    }
    assert_eq!(copied_on_click(), Vec::<String>::new());
    assert!(overlay.take_result().is_none());
    overlay.cancel(CloseReason::DisplayChanged);
    settle_frames(&mut overlay);
}

/// Opened by its key, the magnifier fades in over 83 ms where it first appears (linear,
/// as a bar's fade), from the frame its pixels are in by; with "Animation effects" off it
/// is there at once.
#[test]
fn the_key_opened_picker_s_magnifier_fades_in() {
    // From the frame it first appeared in, however long that frame took.
    let opacity = |overlay: &Overlay, ms: u64| {
        let state = overlay.state.borrow();
        let picker = state.session.as_ref().unwrap().picker().unwrap();
        let first = picker.magnifier_first_at().unwrap_or_else(Instant::now);
        let now = first + Duration::from_millis(ms);
        (
            picker.view(now).map(|v| v.opacity),
            picker.magnifier_moving(now),
        )
    };
    let mut overlay = picker_by_key(true, PickerCopyFormat::Hex, true);
    let appeared = |o: &Overlay| opacity(o, 0).0.is_some();
    assert!(run_until(&mut overlay, Duration::from_secs(5), appeared));
    let (start, moving) = opacity(&overlay, 0);
    assert!(start.is_some_and(|o| o < 0.5), "{start:?}");
    assert!(moving);
    assert_eq!(opacity(&overlay, 90), (Some(1.0), false));
    overlay.cancel(CloseReason::DisplayChanged);
    settle_frames(&mut overlay);

    let mut overlay = picker_by_key(true, PickerCopyFormat::Hex, false);
    assert_eq!(opacity(&overlay, 0), (Some(1.0), false));
    overlay.cancel(CloseReason::DisplayChanged);
    settle_frames(&mut overlay);
}

/// [`picker_by_key`] (Copy on click, HEX, no animations) over a first picture that may
/// hold the pointer: the white background under it comes `after` the overlay opens,
/// or with `None` as the overlay begins to wait for it (never, if it does not).
fn picker_by_key_before_the_clean_picture(after: Option<Duration>) -> Overlay {
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 1280, 720), false);
    let mut frozen = pattern_frozen(&mut overlay, &layout);
    let mark = rect(296, 196, 328, 228);
    let mut clean =
        snip_capture::read_region(&frozen, &Region::Rect(layout.virtual_bounds())).unwrap();
    for y in mark.top..mark.bottom {
        let start = (y as usize * clean.size.w as usize + mark.left as usize) * 4;
        clean.bgra[start..start + mark.width() as usize * 4].fill(0xff);
    }
    frozen.clean_later_over(0, clean, after, mark).unwrap();
    overlay.set_picker_options(true, PickerCopyFormat::Hex);
    overlay.state.borrow_mut().pointer_now = || Some(Point { x: 300, y: 200 });
    overlay.show_picker(frozen, Activation::Focused).unwrap();
    assert!(picking(&overlay));
    copied_on_click();
    overlay
}

/// Opened by its key the pointer sits on the pixel picked, and the first picture may hold
/// it (a software pointer, a Desktop Duplication frame with it drawn in): a click before
/// the pointer-free picture is in waits for it and copies its colour, never the pointer's.
#[test]
fn the_key_opened_picker_copies_from_the_pointer_free_picture() {
    let mut overlay = picker_by_key_before_the_clean_picture(None);
    click_at(&mut overlay, at(300, 200));
    assert!(!overlay.is_open());
    match overlay.take_result().map(|(r, _)| r) {
        Some(OverlayResult::ColorCopied { colour, .. }) => {
            assert_eq!(colour.color, [0xff, 0xff, 0xff, 0xff]);
        }
        other => panic!("{other:?}"),
    }
    settle_frames(&mut overlay);
}

/// When the pointer-free picture comes in, the key-opened picker's magnifier stays at the
/// pointer, showing its pixels, without waiting for the mouse to move.
#[test]
fn the_key_opened_picker_s_magnifier_stays_when_the_clean_picture_comes() {
    let mut overlay = picker_by_key_before_the_clean_picture(Some(Duration::from_millis(30)));
    let clean_in = |o: &Overlay| {
        let state = o.state.borrow();
        let frozen = state.session.as_ref().and_then(|s| s.frozen.as_ref());
        frozen.is_some_and(|f| !f.clean_pending())
    };
    assert!(run_until(&mut overlay, Duration::from_secs(5), clean_in));
    {
        let state = overlay.state.borrow();
        let picker = state.session.as_ref().unwrap().picker().unwrap();
        let view = picker
            .view(Instant::now())
            .expect("the magnifier still shows");
        assert_eq!(centre_cell(&view), Some([0xff, 0xff, 0xff, 0xff]));
        assert_eq!(view.opacity, 1.0);
    }
    overlay.cancel(CloseReason::DisplayChanged);
    settle_frames(&mut overlay);
}

/// Until the whole desktop's pixels are in (here they are not even asked for: the
/// pointer-free picture is still on its way), a move to another point reads the pixels
/// around it, never waiting for the whole desktop's.
#[test]
fn a_move_before_the_desktop_s_pixels_are_in_reads_around_its_point() {
    let mut overlay = picker_by_key_before_the_clean_picture(None);
    overlay.state.borrow_mut().pointer_now = || Some(Point { x: 500, y: 400 });
    overlay.state.borrow_mut().on_move(at(500, 400), false);
    {
        let state = overlay.state.borrow();
        let picker = state.session.as_ref().unwrap().picker().unwrap();
        let view = picker.view(Instant::now()).expect("the magnifier shows");
        // The pattern's pixel at 500,400.
        assert_eq!(centre_cell(&view), Some([244, 144, 7, 255]));
        assert!(
            !picker.desktop_in(),
            "the move waited for the whole desktop"
        );
    }
    overlay.cancel(CloseReason::DisplayChanged);
    settle_frames(&mut overlay);
}

/// Opened by its key with animations on, the picker bar starts one refresh into its
/// entrance so Frame 1 actually draws the bar (opacity > 0, never a wasted blank frame),
/// its entrance paints ahead of queued non-input messages, and the magnifier starts one
/// refresh into its fade-in on the frame its 11 x 11 pixels arrive.
/// Samples only at the recorded first-paint timestamps so a slow runner never affects the
/// opacity or priority assertions.
#[test]
fn the_key_opened_picker_paints_its_bar_on_the_first_frame_and_prioritizes_its_entrance() {
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 1280, 720), true);
    let frozen = pattern_frozen(&mut overlay, &layout);
    overlay.set_picker_options(true, PickerCopyFormat::Hex);
    {
        let mut state = overlay.state.borrow_mut();
        state.pointer_now = || Some(Point { x: 300, y: 200 });
        // Pin a 60 Hz refresh (16.67 ms head start -> 16.67 / 83.0 ~= 0.2008 opacity on Frame 1).
        state.monitor_hz = |_| Some(60.0);
        for w in &mut state.windows {
            w.refresh_hz = None;
        }
    }
    overlay.show_picker(frozen, Activation::Focused).unwrap();
    {
        let state = overlay.state.borrow();
        let s = state.session.as_ref().unwrap();
        let t_bar = s
            .first_bar_paint_at
            .expect("key-opened picker must record its first bar paint timestamp");
        let e = s
            .motion
            .motion(t_bar)
            .bar_entrance
            .expect("key-opened picker bar must still animate its entrance");
        // At 60 Hz, 1 refresh into the 83 ms linear fade is ~0.2008 regardless of wall time.
        assert!(
            (0.19..=0.21).contains(&e.opacity),
            "Frame 1 must have the 1-refresh head start opacity (~0.20 at 60 Hz): {e:?}"
        );
        assert!(
            e.slide > 0.0 && e.slide < 1.0,
            "Frame 1 must already have started sliding: {e:?}"
        );
        let at_start = s
            .motion
            .motion(t_bar - s.frame_period)
            .bar_entrance
            .expect("entrance curve starts one refresh before Frame 1");
        assert_eq!(
            at_start.opacity, 0.0,
            "bar entrance must begin exactly one refresh before first_bar_paint_at"
        );
        assert!(
            state.entrance_paints_first_at(t_bar),
            "key-opened picker entrance must paint ahead of queued messages at first paint"
        );
    }
    // Wait for GPU readback completion independently of wall-clock opacity thresholds.
    let appeared = |o: &Overlay| {
        let state = o.state.borrow();
        let picker = state.session.as_ref().unwrap().picker().unwrap();
        picker.magnifier_first_at().is_some()
    };
    assert!(run_until(&mut overlay, Duration::from_secs(5), appeared));
    {
        let state = overlay.state.borrow();
        let picker = state.session.as_ref().unwrap().picker().unwrap();
        let t_mag = picker.magnifier_first_at().unwrap();
        let view = picker.view(t_mag).unwrap();
        assert!(
            (0.19..=0.21).contains(&view.opacity),
            "magnifier must start 1 refresh into its fade at its recorded first frame (~0.20 at 60 Hz): {}",
            view.opacity
        );
        assert!(picker.magnifier_moving(t_mag));
        let settled_at = t_mag + Duration::from_millis(83);
        assert_eq!(picker.view(settled_at).unwrap().opacity, 1.0);
        assert!(!picker.magnifier_moving(settled_at));
    }
    overlay.cancel(CloseReason::DisplayChanged);
    settle_frames(&mut overlay);
}

/// The key-opened picker starts the small 11 x 11 read ahead of Frame 1 and keeps only the
/// full-desktop `presented` readback deferred off Frame 1's critical path (started in
/// `prepare_bars`).
#[test]
fn key_opened_picker_defers_readbacks_off_frame_1() {
    let bounds = rect(0, 0, 1280, 720);
    let (mut overlay, layout) = hidden_overlay(bounds, true);
    let frozen = pattern_frozen(&mut overlay, &layout);
    let monitor = layout.monitors()[0].clone();
    let bar = snip_render::color_picker_bar_for(&monitor, [0; 4], ColorFormat::Hex, true, false);
    let blank = Selection::new(Mode::Rectangle, layout.clone(), Vec::new(), 8);
    let animated = crate::picker::Picker::by_key(
        &frozen,
        &layout,
        bar.clone(),
        blank.clone(),
        ColorFormat::Hex,
        Some(at(300, 200)),
        true,
        Duration::from_micros(4_167),
    );
    assert_eq!(
        animated.readbacks_started(),
        (true, false),
        "animations-on by_key must start the small 11 x 11 read and defer only desktop"
    );
    let instant = crate::picker::Picker::by_key(
        &frozen,
        &layout,
        bar,
        blank,
        ColorFormat::Hex,
        Some(at(300, 200)),
        false,
        Duration::from_micros(4_167),
    );
    assert_eq!(
        instant.readbacks_started(),
        (true, false),
        "animations-off by_key must settle around and defer desktop before Frame 1"
    );
    // Live `show_picker` (which runs `prepare_bars` in test_mode after Frame 1) must queue
    // the deferred whole-desktop readback after Frame 1.
    overlay.state.borrow_mut().pointer_now = || Some(at(300, 200));
    overlay.show_picker(frozen, Activation::Focused).unwrap();
    {
        let state = overlay.state.borrow();
        let picker = state.session.as_ref().unwrap().picker().unwrap();
        assert_eq!(
            picker.readbacks_started(),
            (true, true),
            "post-Frame-1 show_picker must queue both readbacks"
        );
    }
    overlay.cancel(CloseReason::DisplayChanged);
    settle_frames(&mut overlay);
}

/// A failed pick must leave the picker open with no copy and no check mark (never reusing
/// the previous colour), a failed whole-desktop cache must fall back to a local read, a
/// successful repeat of the same colour must still copy and close, and Enter at a failing
/// point must not copy or close either.
#[test]
fn failed_pick_does_not_copy_previous_colour_and_falls_back_from_failed_desktop() {
    // 1. Shift+click A fixes A and copies it in place; then a failed pick at off-screen B
    // must keep the picker open with no copy, no check mark, and no result.
    let mut overlay = picker_by_key(true, PickerCopyFormat::Hex, false);
    overlay.state.borrow_mut().mouse_shift = true;
    click_at(&mut overlay, at(300, 200));
    assert!(picking(&overlay));
    assert_eq!(copied_on_click(), ["#07C82C"]);
    settle_frames(&mut overlay);
    assert_eq!(checked(&overlay), Some(ControlId::HexValue));
    // Clear the check mark by aging past 1.5 s so we can observe any spurious new check.
    check_later(&overlay, 2000);
    overlay.state.borrow_mut().on_extract_timer();
    settle_frames(&mut overlay);
    assert_eq!(checked(&overlay), None);

    // Clicking an unsampleable point B (without Shift) must NOT copy A or close.
    overlay.state.borrow_mut().mouse_shift = false;
    overlay.state.borrow_mut().pick_at(at(-50, -50), false);
    assert!(
        overlay.is_open() && picking(&overlay),
        "failed pick must leave the picker open"
    );
    assert!(
        overlay.take_result().is_none(),
        "failed pick must not commit"
    );
    assert!(copied_on_click().is_empty(), "failed pick must not copy");
    settle_frames(&mut overlay);
    assert_eq!(checked(&overlay), None, "failed pick must not set check");

    // Shift+click at a failing point B must also not copy A or set check.
    overlay.state.borrow_mut().pick_at(at(-50, -50), true);
    assert!(copied_on_click().is_empty());
    settle_frames(&mut overlay);
    assert_eq!(checked(&overlay), None);

    // 2. Pressing Enter at a failing point after A was fixed must not copy A or close.
    overlay.state.borrow_mut().pointer_now = || Some(at(-50, -50));
    assert!(overlay.state.borrow_mut().on_key(VK_RETURN.0, NO_MODS));
    assert!(
        overlay.is_open() && picking(&overlay),
        "Enter at a failing point must leave the picker open"
    );
    assert!(overlay.take_result().is_none());
    assert!(copied_on_click().is_empty());

    // 3. Even if whole-desktop readback failed, a valid point B falls back to reading
    // locally from the frozen picture and picks B's colour (not A's).
    {
        let mut state = overlay.state.borrow_mut();
        state
            .session
            .as_mut()
            .unwrap()
            .picker_mut()
            .unwrap()
            .fail_desktop_for_test();
    }
    overlay.state.borrow_mut().mouse_shift = true;
    click_at(&mut overlay, at(310, 210));
    assert!(picking(&overlay));
    assert_eq!(
        copied_on_click(),
        ["#07D236"],
        "failed desktop read must fall back to local read from frozen"
    );

    // 4. Repeating the same fixed colour A/B successfully (without Shift) must still copy
    // and close the key-opened picker.
    overlay.state.borrow_mut().mouse_shift = false;
    click_at(&mut overlay, at(310, 210));
    assert!(
        !overlay.is_open(),
        "successful repeat of the same colour must close the key-opened picker"
    );
    match overlay.take_result().map(|(r, _)| r) {
        Some(OverlayResult::ColorCopied { colour, .. }) => {
            assert_eq!(colour.value(), "#07D236");
        }
        other => panic!("expected ColorCopied on successful repeat, got {other:?}"),
    }
    settle_frames(&mut overlay);
}

/// Spec §7.1: with animations on, `Picker::by_key` starts the small 11 x 11 read before
/// Frame 1 (leaving only the whole-desktop read deferred) so a ready sample shows the
/// magnifier on Frame 1, and a failed initial start recovers without pointer movement (its
/// second try, never waited for, or the deferred whole-desktop readback).
#[test]
fn animated_picker_starts_small_read_before_frame_1_and_recovers_failed_start() {
    let bounds = rect(0, 0, 1280, 720);
    let (mut overlay, layout) = hidden_overlay(bounds, true);
    let frozen = pattern_frozen(&mut overlay, &layout);
    let monitor = layout.monitors()[0].clone();
    let bar = snip_render::color_picker_bar_for(&monitor, [0; 4], ColorFormat::Hex, true, false);
    let blank = Selection::new(Mode::Rectangle, layout.clone(), Vec::new(), 8);

    // 1. `by_key` with animations on starts ONLY the small 11 x 11 read, keeping desktop deferred.
    let mut animated = crate::picker::Picker::by_key(
        &frozen,
        &layout,
        bar,
        blank,
        ColorFormat::Hex,
        Some(at(300, 200)),
        true,
        Duration::from_micros(4_167),
    );
    assert_eq!(
        animated.readbacks_started(),
        (true, false),
        "animations-on by_key must start the small 11 x 11 read before Frame 1 and defer only desktop"
    );
    // Once that small read finishes, `poll` shows the magnifier on Frame 1 (without desktop).
    let deadline = Instant::now() + Duration::from_secs(5);
    while !animated.poll(&layout) && Instant::now() < deadline {
        std::thread::yield_now();
    }
    let view = animated
        .view(Instant::now())
        .expect("ready small read must show the magnifier on Frame 1");
    assert_eq!(centre_cell(&view), Some([44, 200, 7, 255]));
    assert!(!animated.desktop_in());

    // 2. A failed first start is tried again at once and left to `poll`, not waited for.
    let blank = Selection::new(Mode::Rectangle, layout.clone(), Vec::new(), 8);
    crate::picker::Picker::fail_start_around_for_test(1);
    let retried = crate::picker::Picker::by_key(
        &frozen,
        &layout,
        snip_render::color_picker_bar_for(&monitor, [0; 4], ColorFormat::Hex, true, false),
        blank,
        ColorFormat::Hex,
        Some(at(300, 200)),
        true,
        Duration::from_micros(4_167),
    );
    assert_eq!(retried.readbacks_started(), (true, false));
    assert!(retried.magnifier_moving(Instant::now()));

    // 3. Even if both tries fail, the magnifier appears once the whole-desktop readback
    // completes, with no pointer move, and the opening reads nothing it would wait for.
    overlay.state.borrow_mut().pointer_now = || Some(at(300, 200));
    crate::picker::Picker::fail_start_around_for_test(2);
    overlay.show_picker(frozen, Activation::Focused).unwrap();
    {
        let state = overlay.state.borrow();
        let picker = state.session.as_ref().unwrap().picker().unwrap();
        assert!(!picker.readbacks_started().0);
    }
    let appeared = |o: &Overlay| {
        let state = o.state.borrow();
        let picker = state.session.as_ref().unwrap().picker().unwrap();
        picker.view(Instant::now()).is_some()
    };
    assert!(
        run_until(&mut overlay, Duration::from_secs(5), appeared),
        "magnifier must recover from failed small reads once desktop readback arrives without pointer motion"
    );
    {
        let state = overlay.state.borrow();
        let picker = state.session.as_ref().unwrap().picker().unwrap();
        let view = picker.view(Instant::now()).unwrap();
        assert_eq!(centre_cell(&view), Some([44, 200, 7, 255]));
    }
    overlay.cancel(CloseReason::DisplayChanged);
    settle_frames(&mut overlay);
}

/// With animations off nothing else asks for a frame: the whole-desktop readback itself
/// must, when the magnifier has no other pixels to show.
#[test]
fn an_instant_picker_without_its_small_read_shows_the_magnifier_from_the_desktops() {
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 1280, 720), false);
    let frozen = pattern_frozen(&mut overlay, &layout);
    overlay.state.borrow_mut().pointer_now = || Some(at(300, 200));
    // The two tries at the opening and the one `follow` makes.
    crate::picker::Picker::fail_start_around_for_test(3);
    overlay.show_picker(frozen, Activation::Focused).unwrap();
    let shown = |o: &Overlay| {
        let state = o.state.borrow();
        let picker = state.session.as_ref().unwrap().picker().unwrap();
        picker.view(Instant::now()).is_some()
    };
    assert!(!shown(&overlay));
    assert!(run_until(&mut overlay, Duration::from_secs(5), shown));
    overlay.cancel(CloseReason::DisplayChanged);
    settle_frames(&mut overlay);
}

/// While an ordinary desktop foreground switch is still pending on the helper thread,
/// neither `entrance_paints_first` nor `entrance_pointer_first` may jump ahead of the
/// queued `WM_OVERLAY_FOREGROUND` reply (so a refused helper switch falls back to
/// `take_foreground` before an early Esc is missed). Once the reply runs, entrance
/// priority resumes; game ownership checks remain untouched.
#[test]
fn picker_entrance_priority_waits_for_pending_desktop_focus_switch() {
    use std::cell::Cell;
    use windows::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, PostMessageW,
    };

    const DESKTOP: isize = 0x5555;
    const GAME: isize = 0x7777;
    thread_local! {
        static FG: Cell<isize> = const { Cell::new(0) };
        static SYNC_TAKE: Cell<usize> = const { Cell::new(0) };
        static QUEUED_GEN: Cell<usize> = const { Cell::new(0) };
    }

    let bounds = rect(0, 0, 1280, 720);
    let (mut overlay, layout) = hidden_overlay(bounds, true);
    let frozen = pattern_frozen(&mut overlay, &layout);
    overlay.set_full_screen_open_check(Some((DESKTOP, false)));
    FG.set(DESKTOP);
    SYNC_TAKE.set(0);
    QUEUED_GEN.set(0);
    {
        let mut st = overlay.state.borrow_mut();
        st.pointer_now = || Some(at(300, 200));
        st.foreground = || FG.get();
        st.owns_window = |_| false;
        st.take_foreground = |h| {
            SYNC_TAKE.set(SYNC_TAKE.get() + 1);
            FG.set(h);
            true
        };
        // Simulate a refused desktop switch whose reply (`set = false`) is already queued
        // in the UI thread's message queue waiting for dispatch.
        st.take_foreground_on_helper = |req| {
            QUEUED_GEN.set(req.wparam);
            // SAFETY: posting a private app message to our own hidden test window.
            let _ = unsafe {
                PostMessageW(
                    Some(HWND(req.hwnd as *mut _)),
                    req.msg,
                    WPARAM(req.wparam),
                    LPARAM(0),
                )
            };
            true
        };
    }

    overlay.show_picker(frozen, Activation::Focused).unwrap();

    // The window can take a frame, WITHOUT pumping the queued `WM_OVERLAY_FOREGROUND` reply.
    overlay.state.borrow_mut().windows[0].signal_taken = true;

    let paints_before = paints(&overlay);
    let t_bar = {
        let mut st = overlay.state.borrow_mut();
        let t_bar = st
            .session
            .as_ref()
            .unwrap()
            .first_bar_paint_at
            .expect("first bar paint timestamp recorded");
        let p = st
            .foreground_pending
            .as_ref()
            .expect("desktop helper switch must be pending");
        assert!(!p.over_game);
        assert_eq!(p.generation, QUEUED_GEN.get());
        assert!(st.windows.iter().any(|w| w.stale && w.image.is_some()));
        assert!(
            !st.entrance_paints_first_at(t_bar),
            "picker entrance_paints_first must yield while desktop focus switch is pending"
        );
        // `WM_OVERLAY_PREPARE_BARS` calls `entrance_pointer_first()` before its own work;
        // with a ready frame and pending desktop switch it must not paint ahead of the reply.
        st.entrance_pointer_first_at(t_bar);
        t_bar
    };
    assert_eq!(
        paints(&overlay),
        paints_before,
        "picker entrance_pointer_first must not paint ahead of a queued desktop focus reply"
    );

    // Now dispatch the queued refused `WM_OVERLAY_FOREGROUND` reply; the synchronous
    // fallback takes focus, clears `foreground_pending`, and entrance priority resumes.
    let mut msg = MSG::default();
    let mut dispatched = false;
    // SAFETY: pumping only messages for our own hidden test window.
    while unsafe {
        PeekMessageW(
            &mut msg,
            Some(overlay.state.borrow().windows[0].hwnd),
            WM_OVERLAY_FOREGROUND,
            WM_OVERLAY_FOREGROUND,
            PM_REMOVE,
        )
    }
    .as_bool()
    {
        dispatched = true;
        // SAFETY: `msg` was just dequeued for our own hidden test window by `PeekMessageW`.
        unsafe { DispatchMessageW(&msg) };
    }
    assert!(
        dispatched,
        "queued WM_OVERLAY_FOREGROUND reply must dispatch"
    );
    assert_eq!(
        SYNC_TAKE.get(),
        1,
        "refused desktop reply must fall back to synchronous take_foreground"
    );
    {
        let st = overlay.state.borrow();
        assert!(st.foreground_pending.is_none());
        assert!(st.session.as_ref().unwrap().had_focus);
        assert!(
            st.entrance_paints_first_at(t_bar),
            "picker entrance priority must resume once desktop focus switch completes"
        );
    }
    let paints_before = paints(&overlay);
    {
        let mut st = overlay.state.borrow_mut();
        st.windows[0].signal_taken = true;
        st.windows[0].stale = true;
        st.entrance_pointer_first_at(t_bar);
    }
    assert!(
        paints(&overlay) > paints_before,
        "with the switch done, a ready frame goes first again"
    );
    overlay.cancel(CloseReason::DisplayChanged);
    settle_frames(&mut overlay);

    // Game ownership checks remain untouched when opening the picker over a full-screen game.
    let frozen_game = pattern_frozen(&mut overlay, &layout);
    overlay.set_full_screen_open_check(Some((GAME, true)));
    FG.set(GAME);
    SYNC_TAKE.set(0);
    overlay.state.borrow_mut().take_foreground_on_helper = |_| true;
    overlay
        .show_picker(frozen_game, Activation::Focused)
        .unwrap();
    {
        let st = overlay.state.borrow();
        let p = st
            .foreground_pending
            .as_ref()
            .expect("game helper switch must be pending");
        assert!(p.over_game);
        assert!(
            st.wants_hook_escape(),
            "game ownership Esc routing must stay active while game focus is pending"
        );
        assert_eq!(SYNC_TAKE.get(), 0, "game open must never call sync take");
    }
    overlay.cancel(CloseReason::DisplayChanged);
    settle_frames(&mut overlay);
}
