//! The Text extractor on the overlay: Win+Shift+T's rectangle, its text
//! recognised when the drag ends. The recogniser is the stand-in of the scan tests.

use super::super::extractor::{Extraction, GLOW_HELD, shows_at};
use super::*;

/// A hidden Text extractor overlay with `options`, text on (the stand-in recogniser), with
/// Windows' "Animation effects" as `animations`.
fn extractor_with(options: ExtractorOptions, animations: bool) -> Overlay {
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 1280, 720), animations);
    {
        let mut state = overlay.state.borrow_mut();
        state.text = TextActions::with_submit(true, keep_job);
        state.text_sink = Some(TextSink::new(|_| {}));
    }
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show_extractor(frozen, options, Activation::Focused)
        .unwrap();
    settle_frames(&mut overlay);
    take_jobs();
    overlay
}

fn extractor(options: ExtractorOptions) -> Overlay {
    extractor_with(options, false)
}

/// Drags a rectangle from `from` to `to`, and turns the loop until its pixels have gone
/// to the recogniser: the job.
fn drag(overlay: &mut Overlay, from: Point, to: Point) -> snip_ocr::Job {
    overlay.state.borrow_mut().on_down(from);
    overlay.state.borrow_mut().on_move(to, true);
    overlay.state.borrow_mut().on_up(to);
    wait_for_job(overlay)
}

/// Starts the glow's clock now, as if the drag had ended this moment (the read back of a
/// test's pixels may take a while under load): when what the scan found shows if it is
/// answered now.
fn released_now(overlay: &Overlay) -> Instant {
    let now = Instant::now();
    let mut state = overlay.state.borrow_mut();
    let s = state.session.as_mut().unwrap();
    assert!(s.extraction.glow.is_some(), "the drag's release glows");
    s.extraction.glow = Some(now);
    now + GLOW_HELD
}

/// The extractor's next step at `at`, as the frame or the timer then takes it.
fn due(overlay: &Overlay, at: Instant) {
    overlay.state.borrow_mut().extractor_due(at);
}

fn words_shown(overlay: &Overlay) -> bool {
    let state = overlay.state.borrow();
    state.session.as_ref().unwrap().extraction.shown
}

fn toast_shown(overlay: &Overlay) -> bool {
    let state = overlay.state.borrow();
    state.session.as_ref().unwrap().toast.is_some()
}

/// "Hello world" on one line and "Bye" under it.
fn two_lines() -> snip_text::Recognised {
    let mut words = hello_world();
    let bye = words_at(&[("Bye", 10.0, 50.0)]);
    words.lines.extend(bye.lines);
    words
}

const MS: Duration = Duration::from_millis(1);

/// Clicks the bar's `id`.
fn click_bar(overlay: &mut Overlay, id: ControlId) {
    let p = bar_point(overlay, id);
    click_at(overlay, p);
}

fn bar_state(overlay: &Overlay, id: ControlId) -> Option<ControlState> {
    let state = overlay.state.borrow();
    let bar = &state.session.as_ref()?.bar;
    bar.controls.iter().find(|c| c.id == id).map(|c| c.state)
}

#[test]
fn what_the_scan_found_shows_once_the_glow_has_shown_300_ms() {
    let released = Instant::now();
    // Read in 50 ms: shown at 300 ms. Read in 420 ms: shown then.
    assert_eq!(shows_at(released, released + 50 * MS), released + 300 * MS);
    assert_eq!(shows_at(released, released + 420 * MS), released + 420 * MS);
}

#[test]
fn standalone_extractor_does_not_reapply_a_previous_screenshot_mode() {
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 1280, 720), false);
    overlay.set_text(true, TextSink::new(|_| {}));
    show_grey(&mut overlay, &layout, Mode::FullScreen, true);
    overlay.cancel(CloseReason::DisplayChanged);
    assert!(overlay.take_result().is_some());
    assert_eq!(overlay.last_choices(), Some((Mode::FullScreen, true)));

    // Settings can have changed to Rectangle since the screenshot. The extractor
    // has no Snip choices of its own to write back when it closes.
    let frozen = grey_frozen(&mut overlay, &layout);
    let options = ExtractorOptions {
        auto_copy: false,
        remove_line_breaks: false,
    };
    overlay
        .show_extractor(frozen, options, Activation::Focused)
        .unwrap();
    assert!(overlay.state.borrow_mut().on_key(VK_ESCAPE.0, NO_MODS));
    assert!(overlay.take_result().is_some());
    assert_eq!(overlay.last_choices(), None);
}

#[test]
fn with_auto_copy_the_drag_copies_all_the_text_and_the_overlay_closes() {
    for (remove_line_breaks, want) in [(true, "Hello world Bye"), (false, "Hello world\r\nBye")] {
        let mut overlay = extractor(ExtractorOptions {
            auto_copy: true,
            remove_line_breaks,
        });
        // Its own bar: the two switches, Copy all text and Close; no toolbar ever.
        let ids: Vec<ControlId> = {
            let state = overlay.state.borrow();
            let bar = &state.session.as_ref().unwrap().bar;
            bar.controls.iter().map(|c| c.id).collect()
        };
        use ControlId::*;
        assert_eq!(
            ids,
            [
                ExtractorAutoCopy,
                ExtractorRemoveLineBreaks,
                CopyAllText,
                Close
            ]
        );
        let job = drag(&mut overlay, at(200, 200), at(800, 600));
        assert!(!job.qr, "the Text extractor reads no QR codes");
        assert_eq!(job.picture.size, Size { w: 601, h: 401 });
        assert!(scan_text_on(&overlay));
        answer(&mut overlay, &job, two_lines());
        assert!(!overlay.is_open());
        let text = match overlay.take_result() {
            Some((OverlayResult::TextCopied { text, .. }, _)) => Some(text),
            _ => None,
        };
        assert_eq!(text.as_deref(), Some(want));
        // The overlay copies nothing itself (Core does), and the picture is never copied.
        assert!(copied_on_click().is_empty());
        // The rectangle is not what the next Win+Shift+S starts with.
        assert_eq!(overlay.last_choices(), None);
        settle_frames(&mut overlay);
    }
}

#[test]
fn with_auto_copy_the_text_goes_at_once_and_the_glow_holds_the_windows_until_300_ms() {
    let mut overlay = extractor_with(
        ExtractorOptions {
            auto_copy: true,
            remove_line_breaks: true,
        },
        true,
    );
    let job = drag(&mut overlay, at(200, 200), at(800, 600));
    let held_until = released_now(&overlay);
    answer(&mut overlay, &job, two_lines());
    // The text is Core's for the clipboard now, not at 300 ms.
    assert!(matches!(
        overlay.take_result(),
        Some((OverlayResult::TextCopied { .. }, _))
    ));
    let held = |o: &Overlay| o.state.borrow().exit.as_ref().and_then(|e| e.held);
    assert_eq!(held(&overlay), Some(held_until));
    assert!(overlay.is_fading());
    // Its bar fades out over 83 ms while the "Text copied" toast comes in over it (a
    // cross-fade): once the exit's first frame is shown, the toast may come.
    let leaving = |o: &Overlay, ms: u64| {
        let state = o.state.borrow();
        let e = state.exit.as_ref().unwrap();
        let since = e.leaving.as_ref().map(|(_, since)| *since).unwrap();
        e.leaving_at(since + Duration::from_millis(ms))
            .map(|(_, opacity)| opacity)
    };
    assert_eq!(leaving(&overlay, 0), Some(1.0));
    // Fast out (decelerate): mostly gone at half its time, so the toast never shows over it.
    assert!(leaving(&overlay, 41).is_some_and(|o| o > 0.0 && o < 0.25));
    assert_eq!(leaving(&overlay, 83), None);
    settle_until_exit_shown(&mut overlay);
    due(&overlay, held_until - MS);
    assert_eq!(held(&overlay), Some(held_until));
    // At 300 ms the dim fades out, the glow with it.
    due(&overlay, held_until);
    assert!(overlay.is_fading() && held(&overlay).is_none());
    overlay.end_exit();
}

/// Turns the loop until the windows have shown the exit's frame, without the bars.
fn settle_until_exit_shown(overlay: &mut Overlay) {
    let shown = run_until(overlay, Duration::from_secs(1), |o| !o.exit_needs_frames());
    assert!(shown, "the frame without the bars never showed");
}

#[test]
fn without_auto_copy_the_words_stay_to_select_copy_or_drag_anew() {
    let mut overlay = extractor(ExtractorOptions {
        auto_copy: false,
        remove_line_breaks: true,
    });
    assert_eq!(
        bar_state(&overlay, ControlId::CopyAllText),
        Some(ControlState::Disabled)
    );
    // No text: the area glows its time, then goes; the toast says so, and the overlay stays.
    let job = drag(&mut overlay, at(200, 200), at(800, 600));
    let shows = released_now(&overlay);
    answer(&mut overlay, &job, snip_text::Recognised::default());
    due(&overlay, shows - MS);
    assert!(selection_and_strip(&overlay).0.is_some() && !toast_shown(&overlay));
    due(&overlay, shows);
    assert!(overlay.is_open());
    assert!(toast_shown(&overlay));
    assert_eq!(hint_text(&overlay), None);
    assert_eq!(selection_and_strip(&overlay).0, None);
    // A new drag reads another area; its words show once it has glowed its time, and
    // stay to select. "Copy all text" works as soon as they are read.
    let job = drag(&mut overlay, at(200, 200), at(800, 600));
    let shows = released_now(&overlay);
    answer(&mut overlay, &job, two_lines());
    assert_eq!(
        bar_state(&overlay, ControlId::CopyAllText),
        Some(ControlState::Normal)
    );
    assert!(!words_shown(&overlay));
    due(&overlay, shows);
    assert!(words_shown(&overlay));
    assert!(overlay.is_open() && scan_text_on(&overlay));
    // Copy all text, on one line; the overlay stays.
    click_bar(&mut overlay, ControlId::CopyAllText);
    assert_eq!(copied_on_click(), vec!["Hello world Bye".to_owned()]);
    assert_eq!(toast_says(&overlay), Some(as_toast("Text copied")));
    // A press on "Hello" selects it; Ctrl+C copies it, never the picture.
    overlay.state.borrow_mut().on_down(at(215, 220));
    overlay.state.borrow_mut().on_up(at(220, 220));
    assert!(overlay.state.borrow_mut().on_key(u16::from(b'C'), CTRL));
    assert_eq!(copied_on_click(), vec!["Hello".to_owned()]);
    // Enter and Ctrl+S neither copy nor save it.
    overlay.state.borrow_mut().on_key(VK_RETURN.0, NO_MODS);
    overlay.state.borrow_mut().on_key(u16::from(b'S'), CTRL);
    assert!(overlay.is_open() && overlay.take_result().is_none());
    // A switch turns over on the bar and goes to Core for the settings.
    click_bar(&mut overlay, ControlId::ExtractorRemoveLineBreaks);
    assert_eq!(
        overlay.take_extractor_change(),
        Some(ExtractorOptions {
            auto_copy: false,
            remove_line_breaks: false,
        })
    );
    assert_eq!(overlay.take_extractor_change(), None);
    click_bar(&mut overlay, ControlId::CopyAllText);
    assert_eq!(copied_on_click(), vec!["Hello world\r\nBye".to_owned()]);
    // A drag outside the area starts a new one; its words go.
    let job = drag(&mut overlay, at(900, 100), at(1100, 300));
    assert_eq!(job.picture.size, Size { w: 201, h: 201 });
    assert!(!words_shown(&overlay));
    // Esc closes it.
    overlay.state.borrow_mut().on_key(VK_ESCAPE.0, NO_MODS);
    assert!(matches!(
        overlay.take_result(),
        Some((OverlayResult::Cancelled, _))
    ));
    settle_frames(&mut overlay);
}

/// The text menu open in the extractor, with its items.
fn copy_menu() -> Option<(snip_render::FlyoutKind, Vec<ControlId>)> {
    use snip_render::TextMenuItem::{CopyText, SelectAll};
    Some((
        snip_render::FlyoutKind::TextMenu(snip_render::TextMenuKind::CopyOnly),
        [CopyText, SelectAll].map(ControlId::TextMenu).to_vec(),
    ))
}

#[test]
fn a_right_click_on_a_word_offers_to_copy_it_and_keeps_the_words() {
    use snip_render::TextMenuItem::{CopyText, SelectAll};
    let mut overlay = extractor(ExtractorOptions {
        auto_copy: false,
        remove_line_breaks: true,
    });
    let job = drag(&mut overlay, at(200, 200), at(800, 600));
    let shows = released_now(&overlay);
    answer(&mut overlay, &job, two_lines());
    due(&overlay, shows);
    assert!(words_shown(&overlay));
    // The word under the pointer is selected first; nothing here offers to redact.
    overlay.state.borrow_mut().on_right_down(at(285, 220));
    assert_eq!(menu_of(&overlay), copy_menu());
    settle_frames(&mut overlay);
    click_menu(&mut overlay, CopyText);
    assert_eq!(copied_on_click(), vec!["world".to_owned()]);
    assert_eq!(toast_says(&overlay), Some(as_toast("Text copied")));
    assert_eq!(menu_of(&overlay), None);
    // Esc closes the menu alone; the words and their selection stay.
    overlay.state.borrow_mut().on_right_down(at(285, 220));
    assert!(overlay.state.borrow_mut().on_key(VK_ESCAPE.0, NO_MODS));
    assert_eq!(menu_of(&overlay), None);
    assert!(overlay.is_open() && words_shown(&overlay));
    // The keyboard picks from it as from every flyout: Select all is its second item.
    overlay.state.borrow_mut().on_right_down(at(285, 220));
    for vk in [VK_DOWN.0, VK_DOWN.0, VK_RETURN.0] {
        assert!(overlay.state.borrow_mut().on_key(vk, NO_MODS));
    }
    assert_eq!(menu_of(&overlay), None);
    // Every word is selected, and a right-click between two of them keeps them all.
    overlay.state.borrow_mut().on_right_down(at(265, 220));
    assert_eq!(menu_of(&overlay), copy_menu());
    click_menu(&mut overlay, CopyText);
    assert_eq!(copied_on_click(), vec!["Hello world Bye".to_owned()]);
    overlay.state.borrow_mut().on_right_down(at(285, 220));
    click_menu(&mut overlay, SelectAll);
    assert!(copied_on_click().is_empty());
    assert!(overlay.is_open() && words_shown(&overlay));
    // Off the words it starts over, as before.
    overlay.state.borrow_mut().on_right_down(at(600, 500));
    assert_eq!(menu_of(&overlay), None);
    assert_eq!(selection_and_strip(&overlay).0, None);
    settle_frames(&mut overlay);
}

#[test]
fn a_held_no_text_toast_takes_no_frames_and_its_leaving_rides_a_held_drags_frames() {
    let leaves = snip_render::toast_leaves(snip_render::ToastKind::Note.hold(), None, true);
    let mut overlay = extractor_with(
        ExtractorOptions {
            auto_copy: false,
            remove_line_breaks: false,
        },
        true,
    );
    // Without the magnifier while selecting: its fade-in as the drag below starts (the
    // test's pointer never hovered first) would give that frame something to paint.
    overlay.set_selection_magnifier(snip_settings::MagnifierMode::Off);
    let job = drag(&mut overlay, at(200, 200), at(800, 600));
    let shows = released_now(&overlay);
    answer(&mut overlay, &job, snip_text::Recognised::default());
    due(&overlay, shows);
    assert!(toast_shown(&overlay));
    let toast_since = |o: &Overlay, since: Instant| {
        let mut state = o.state.borrow_mut();
        if let Some(t) = &mut state.session.as_mut().unwrap().toast {
            t.since = since;
        }
    };
    // Come in and held: the toast wants no frames.
    toast_since(&overlay, Instant::now() - Duration::from_secs(1));
    settle_frames(&mut overlay);
    assert!(toast_shown(&overlay));
    // A new drag, held still after a frame: its signal was taken with nothing to paint.
    overlay.state.borrow_mut().on_down(at(100, 100));
    overlay.state.borrow_mut().on_move(at(300, 200), true);
    turn(&mut overlay);
    let h = pacer_signal(&overlay);
    overlay.state.borrow_mut().windows[0].stale = true;
    overlay.on_frame(Some(h));
    assert!(overlay.state.borrow().windows[0].signal_taken);
    // The toast starts to leave on its timer: no frame of its own, the drag's next one.
    toast_since(
        &overlay,
        Instant::now() - leaves - Duration::from_millis(30),
    );
    let held = paints(&overlay);
    overlay.state.borrow_mut().on_extract_timer();
    assert_eq!(paints(&overlay), held);
    assert!(overlay.state.borrow().windows[0].stale);
    let clock: Vec<HANDLE> = snip_render::window::transient::request_frame()
        .into_iter()
        .collect();
    assert_eq!(overlay.frame_waits(), Some(clock.clone()));
    overlay.on_frame(clock.first().copied());
    assert_eq!(paints(&overlay), held + 1);
    overlay.state.borrow_mut().on_key(VK_ESCAPE.0, NO_MODS);
    overlay.end_exit();
}

#[test]
fn a_no_text_result_shows_the_shared_toast_under_the_extractor_s_bar() {
    let mut overlay = extractor_with(
        ExtractorOptions {
            auto_copy: false,
            remove_line_breaks: false,
        },
        true,
    );
    let job = drag(&mut overlay, at(200, 200), at(800, 600));
    let shows = released_now(&overlay);
    answer(&mut overlay, &job, snip_text::Recognised::default());
    due(&overlay, shows);
    assert_eq!(
        toast_says(&overlay).as_deref(),
        Some("There was no text detected")
    );
    assert_eq!(toast_kind(&overlay), Some(snip_render::ToastKind::Note));
    let state = overlay.state.borrow();
    let s = state.session.as_ref().unwrap();
    let toast =
        super::super::extractor::session_toast(s, s.toast.as_ref(), &state.layout, Instant::now())
            .unwrap();
    assert_eq!(toast.anchor.bar, s.bar.rect);
    assert_eq!(toast.anchor.side, snip_render::ToastSide::Below);
}

#[test]
fn with_auto_copy_and_no_animations_the_bar_goes_at_once_for_the_toast() {
    let mut overlay = extractor(ExtractorOptions {
        auto_copy: true,
        remove_line_breaks: true,
    });
    let job = drag(&mut overlay, at(200, 200), at(800, 600));
    released_now(&overlay);
    answer(&mut overlay, &job, two_lines());
    {
        let state = overlay.state.borrow();
        let e = state.exit.as_ref().expect("held");
        assert!(e.held.is_some());
        assert!(e.leaving.is_none() && e.leaving_at(Instant::now()).is_none());
    }
    settle_until_exit_shown(&mut overlay);
    overlay.end_exit();
}

/// Scan text's glow on the overlay's selection: a scan that ends within 167 ms never shows
/// it; a slower one's fades out from its end (or goes at once with Windows' "Animation
/// effects" off).
#[test]
fn a_scan_glows_only_when_slow_and_fades_out_at_its_end() {
    let t0 = Instant::now();
    let mut e = Extraction::default();
    e.scan_started(t0);
    e.scan_ended(t0 + Duration::from_millis(100), true);
    assert_eq!(e.scan, None);
    e.scan_started(t0);
    let end = t0 + Duration::from_millis(400);
    e.scan_ended(end, true);
    assert_eq!(e.scan, Some((t0, Some(end))));
    let glow = |at| snip_render::scan_glow(t0, Some(end), at, true);
    assert!(glow(end).is_some());
    assert!(glow(end + snip_render::GLOW_FADE).is_none());
    e.scan_started(t0);
    e.scan_ended(end, false);
    assert_eq!(e.scan, None);
}

/// A hidden Snip overlay with text recognition enabled and `options` configured for
/// sub-mode Text extractor.
fn snip_with_text(mode: Mode, quick_markup: bool, options: ExtractorOptions) -> Overlay {
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 1280, 720), false);
    {
        let mut state = overlay.state.borrow_mut();
        state.text = TextActions::with_submit(true, keep_job);
        state.text_sink = Some(TextSink::new(|_| {}));
    }
    overlay.set_extractor_options(options);
    show_grey(&mut overlay, &layout, mode, quick_markup);
    settle_frames(&mut overlay);
    take_jobs();
    overlay
}

#[test]
fn the_capture_bars_text_extractor_button_shows_the_key_that_opens_it() {
    let options = ExtractorOptions {
        auto_copy: false,
        remove_line_breaks: true,
    };
    let mut overlay = snip_with_text(Mode::Rectangle, true, options);
    let tip = |overlay: &mut Overlay| {
        let p = bar_point(overlay, ControlId::ToolTextExtractor);
        overlay.state.borrow_mut().on_move(p, false);
        overlay.state.borrow_mut().show_tip();
        let state = overlay.state.borrow();
        let shown = state.session.as_ref().unwrap().tip.shown.as_ref();
        shown.map(|t| t.text.to_string())
    };
    assert_eq!(tip(&mut overlay).as_deref(), Some("Text extractor"));
    overlay.cancel(CloseReason::DisplayChanged);
    settle_frames(&mut overlay);
    overlay.set_tool_keys(snip_render::ToolKeys {
        text_extractor: vec!["Ctrl".into(), "Alt".into(), "T".into()],
        color_picker: Vec::new(),
    });
    let layout = overlay.state.borrow().layout.clone();
    show_grey(&mut overlay, &layout, Mode::Rectangle, true);
    settle_frames(&mut overlay);
    assert_eq!(
        tip(&mut overlay).as_deref(),
        Some("Text extractor (Ctrl + Alt + T)")
    );
    settle_frames(&mut overlay);
}

fn bar_ids(overlay: &Overlay) -> Vec<ControlId> {
    let state = overlay.state.borrow();
    let bar = &state.session.as_ref().unwrap().bar;
    bar.controls.iter().map(|c| c.id).collect()
}

#[test]
fn clicking_text_extractor_on_capture_bar_enters_extractor_and_back_returns_to_snip() {
    use ControlId::*;
    let mut overlay = snip_with_text(
        Mode::Rectangle,
        true,
        ExtractorOptions {
            auto_copy: false,
            remove_line_breaks: true,
        },
    );
    assert_eq!(
        bar_ids(&overlay),
        [ModeMenu, QuickMarkup, ToolTextExtractor, MoreTools, Close]
    );
    // Make a Snip selection first so we verify Back restores it cleanly.
    pointer_drag(&overlay, at(100, 100), at(500, 400));
    settle_frames(&mut overlay);
    assert!(selection_and_strip(&overlay).0.is_some());
    assert!(selection_and_strip(&overlay).1.is_some());

    // Click Text extractor on the capture bar: switches to extractor bar with Back.
    click_bar(&mut overlay, ToolTextExtractor);
    assert!(overlay.is_open());
    assert_eq!(
        bar_ids(&overlay),
        [
            Back,
            ExtractorAutoCopy,
            ExtractorRemoveLineBreaks,
            CopyAllText,
            Close
        ]
    );
    assert_eq!(
        bar_state(&overlay, ExtractorAutoCopy),
        Some(ControlState::Normal)
    );
    assert_eq!(
        bar_state(&overlay, ExtractorRemoveLineBreaks),
        Some(ControlState::Checked)
    );
    assert_eq!(
        bar_state(&overlay, CopyAllText),
        Some(ControlState::Disabled)
    );
    assert_eq!(selection_and_strip(&overlay).0, None);
    assert_eq!(selection_and_strip(&overlay).1, None);

    // Drag a region in sub-mode extractor, detect text, copy it, toggle a switch.
    let job = drag(&mut overlay, at(200, 200), at(800, 600));
    let shows = released_now(&overlay);
    answer(&mut overlay, &job, two_lines());
    due(&overlay, shows);
    assert!(words_shown(&overlay));
    assert_eq!(bar_state(&overlay, CopyAllText), Some(ControlState::Normal));
    click_bar(&mut overlay, CopyAllText);
    assert_eq!(copied_on_click(), vec!["Hello world Bye".to_owned()]);
    click_bar(&mut overlay, ExtractorRemoveLineBreaks);
    assert_eq!(
        overlay.take_extractor_change(),
        Some(ExtractorOptions {
            auto_copy: false,
            remove_line_breaks: false,
        })
    );

    // Click Back: returns to Snip mode with its capture bar, selection and toolbar intact,
    // and no leaked extractor words, glow or toast.
    click_bar(&mut overlay, Back);
    assert!(overlay.is_open());
    assert_eq!(
        bar_ids(&overlay),
        [ModeMenu, QuickMarkup, ToolTextExtractor, MoreTools, Close]
    );
    assert!(selection_and_strip(&overlay).0.is_some());
    assert!(selection_and_strip(&overlay).1.is_some());
    assert!(!words_shown(&overlay));
    assert!(!toast_shown(&overlay));
    assert!(!scan_text_on(&overlay));
    {
        let state = overlay.state.borrow();
        let s = state.session.as_ref().unwrap();
        assert!(!s.is_extractor());
        assert!(!s.can_return_to_snip());
        assert!(s.extraction.glow.is_none());
        assert!(s.quick_markup());
    }
    overlay.cancel(CloseReason::DisplayChanged);
    settle_frames(&mut overlay);
}

#[test]
fn esc_in_submode_extractor_returns_to_snip_without_closing_overlay() {
    use ControlId::*;
    let mut overlay = snip_with_text(
        Mode::Rectangle,
        true,
        ExtractorOptions {
            auto_copy: false,
            remove_line_breaks: true,
        },
    );
    click_bar(&mut overlay, ToolTextExtractor);
    assert_eq!(
        bar_ids(&overlay),
        [
            Back,
            ExtractorAutoCopy,
            ExtractorRemoveLineBreaks,
            CopyAllText,
            Close
        ]
    );

    // First, with an active extraction showing words: first Esc clears the extraction,
    // staying in sub-mode extractor; second Esc returns to Snip without closing the overlay.
    let job = drag(&mut overlay, at(200, 200), at(800, 600));
    let shows = released_now(&overlay);
    answer(&mut overlay, &job, two_lines());
    due(&overlay, shows);
    assert!(words_shown(&overlay));

    assert!(overlay.state.borrow_mut().on_key(VK_ESCAPE.0, NO_MODS));
    assert!(overlay.is_open());
    assert!(overlay.take_result().is_none());
    assert!(!words_shown(&overlay));
    assert_eq!(selection_and_strip(&overlay).0, None);
    assert_eq!(
        bar_state(&overlay, CopyAllText),
        Some(ControlState::Disabled)
    );
    assert!(
        overlay
            .state
            .borrow()
            .session
            .as_ref()
            .unwrap()
            .is_extractor(),
        "still in sub-mode extractor after clearing active words"
    );

    // Second Esc (now idle in sub-mode extractor) returns to Snip mode without closing.
    assert!(overlay.state.borrow_mut().on_key(VK_ESCAPE.0, NO_MODS));
    assert!(overlay.is_open());
    assert!(overlay.take_result().is_none());
    assert_eq!(
        bar_ids(&overlay),
        [ModeMenu, QuickMarkup, ToolTextExtractor, MoreTools, Close]
    );
    assert!(
        !overlay
            .state
            .borrow()
            .session
            .as_ref()
            .unwrap()
            .is_extractor()
    );

    // Re-enter and press Esc immediately while idle: returns to Snip in one press.
    click_bar(&mut overlay, ToolTextExtractor);
    assert!(overlay.state.borrow_mut().on_key(VK_ESCAPE.0, NO_MODS));
    assert!(overlay.is_open());
    assert!(overlay.take_result().is_none());
    assert_eq!(
        bar_ids(&overlay),
        [ModeMenu, QuickMarkup, ToolTextExtractor, MoreTools, Close]
    );

    // Now in Snip mode, Esc closes the overlay.
    assert!(overlay.state.borrow_mut().on_key(VK_ESCAPE.0, NO_MODS));
    assert!(matches!(
        overlay.take_result(),
        Some((OverlayResult::Cancelled, _))
    ));
    settle_frames(&mut overlay);
}

#[test]
fn esc_in_direct_win_shift_t_extractor_closes_overlay() {
    let mut overlay = extractor(ExtractorOptions {
        auto_copy: false,
        remove_line_breaks: true,
    });
    assert!(!bar_ids(&overlay).contains(&ControlId::Back));
    assert!(overlay.state.borrow_mut().on_key(VK_ESCAPE.0, NO_MODS));
    assert!(!overlay.is_open());
    assert!(matches!(
        overlay.take_result(),
        Some((OverlayResult::Cancelled, _))
    ));
    settle_frames(&mut overlay);
}

#[test]
fn esc_mid_drag_in_submode_extractor_clears_magnetic_guides_and_press() {
    use ControlId::*;
    let bounds = rect(0, 0, 1280, 720);
    let win = WindowInfo {
        id: 1,
        bounds: rect(200, 200, 500, 400),
        title: "Target".into(),
    };
    let (mut overlay, layout) = hidden_overlay(bounds, false);
    overlay.set_text(true, TextSink::new(|_| {}));
    overlay.set_magnetic_edges(true);
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show(frozen, vec![win], Mode::Rectangle, false)
        .unwrap();
    settle_frames(&mut overlay);

    click_bar(&mut overlay, ToolTextExtractor);
    overlay.state.borrow_mut().on_down(at(200, 200));
    overlay.state.borrow_mut().on_move(at(496, 396), true);
    assert!(
        overlay
            .state
            .borrow()
            .session
            .as_ref()
            .unwrap()
            .press
            .is_some()
    );
    // First Esc mid-drag clears active drag, press state and any magnetic guides.
    assert!(overlay.state.borrow_mut().on_key(VK_ESCAPE.0, NO_MODS));
    {
        let state = overlay.state.borrow();
        let s = state.session.as_ref().unwrap();
        assert!(s.press.is_none());
        assert!(s.magnetic.guides.is_none());
        assert!(s.selection.dragging_rect().is_none());
        assert!(s.is_extractor());
    }
    overlay.cancel(CloseReason::DisplayChanged);
    settle_frames(&mut overlay);
}

#[test]
fn returning_from_extractor_clears_aborted_scan_text_scanning_state() {
    use ControlId::*;
    let mut overlay = snip_with_text(
        Mode::Rectangle,
        true,
        ExtractorOptions {
            auto_copy: false,
            remove_line_breaks: true,
        },
    );

    // Select a rectangle in Snip mode and start a Scan text operation that stays in flight
    // (no words delivered yet).
    {
        let mut s = overlay.state.borrow_mut();
        s.on_down(at(100, 100));
        s.on_move(at(400, 300), true);
        s.on_up(at(400, 300));
    }
    overlay.state.borrow_mut().press_toolbar(ScanText);
    {
        let state = overlay.state.borrow();
        let s = state.session.as_ref().unwrap();
        let scan_btn = s
            .markup
            .shown_toolbar()
            .and_then(|b| b.controls.iter().find(|c| c.id == ScanText))
            .expect("ScanText button on toolbar while scanning");
        assert_eq!(scan_btn.state, ControlState::Pressed);
    }

    // Enter Text extractor while the scan is in flight, then click Back.
    click_bar(&mut overlay, ToolTextExtractor);
    click_bar(&mut overlay, Back);
    let state = overlay.state.borrow();
    let s = state.session.as_ref().unwrap();
    assert!(!s.markup.scan_text_on());
    let scan_btn = s
        .markup
        .shown_toolbar()
        .and_then(|b| b.controls.iter().find(|c| c.id == ScanText))
        .expect("ScanText button on restored toolbar");
    assert_eq!(scan_btn.state, ControlState::Normal);
    drop(state);
    overlay.cancel(CloseReason::DisplayChanged);
    settle_frames(&mut overlay);
}
