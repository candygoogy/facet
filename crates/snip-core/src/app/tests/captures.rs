use super::*;

/// Two captures finished because their overlay closed, each with its save still running:
/// each says what became of it.
#[test]
fn each_closed_capture_says_what_became_of_it() {
    let dir = app_test_path("closed-two");
    let _ = std::fs::remove_dir_all(&dir);
    let mut app = headless_app(&dir);
    for id in [4, 5] {
        let picture = Arc::new(Bitmap::new(snip_geometry::Size { w: 2, h: 2 }));
        let mut last = LastCapture::new(id, picture, false, true, true);
        last.saving = true;
        app.last = Some(last);
        app.closed.push(closed(id, true));
        app.stage = Stage::Copying(id);
        app.on_copied(id, Ok(()), Instant::now(), Default::default());
    }
    let failed = SaveOutcome::NeedsOtherFolder {
        kind: SaveFailure::DiskFull,
        reason: "the disk is full".to_owned(),
        stage: snip_output::SaveStage::Write,
        code: None,
    };
    app.on_saved(4, failed);
    app.on_saved(5, SaveOutcome::Saved(dir.join("a.png")));
    app.show_waiting();
    assert_eq!(app.toasts_said, [CLOSED_COPIED, CLOSED_COPIED_SAVED]);
    drop(app);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A capture finished because its overlay was closed says so, never "copied" when it was
/// not, whatever `copied_toast` is, and after the unlock when the session is locked.
#[test]
fn a_capture_closed_from_outside_says_what_became_of_it() {
    for (failed, says) in [(false, CLOSED_COPIED), (true, CLOSED_NOT_COPIED)] {
        let dir = app_test_path("closed-copy");
        let _ = std::fs::remove_dir_all(&dir);
        let mut app = headless_app(&dir);
        app.settings.screenshots.copied_toast = false;
        app.set_locked(true);
        app.closed.push(closed(4, false));
        app.stage = Stage::Copying(4);
        let result = if failed {
            Err(snip_output::ClipError::Busy)
        } else {
            Ok(())
        };
        app.on_copied(4, result, Instant::now(), Default::default());
        app.show_waiting();
        assert!(app.toasts_said.is_empty(), "locked");
        app.set_locked(false);
        app.show_waiting();
        assert_eq!(app.toasts_said, [says]);
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A capture whose picture cannot be read back from the graphics card never goes without
/// a word: it could not be copied, or saved when that was asked for. A pin shows its
/// picture already, so it misses only its automatic save.
#[test]
fn a_capture_that_cannot_be_read_back_says_so() {
    use crate::{editor_window::SAVE_FAILED, record_flow::COPY_FAILED_TITLE};
    let dir = app_test_path("unread");
    let _ = std::fs::remove_dir_all(&dir);
    let renderer = Renderer::new(snip_render::Backend::Software).unwrap();
    let layout = Layout::new(vec![monitor(1, 0, 64, 32)]).unwrap();
    for (pin, save_as, auto_save, says) in [
        (None, false, false, Some(COPY_FAILED_TITLE)),
        (None, false, true, Some(COPY_FAILED_TITLE)),
        (None, true, false, Some(SAVE_FAILED)),
        (Some(PinId(1)), false, true, Some(SAVE_FAILED)),
        (Some(PinId(1)), false, false, None),
    ] {
        let mut app = headless_app(&dir);
        app.settings.screenshots.copied_toast = false;
        app.settings.screenshots.auto_save = auto_save;
        app.fail_read = true;
        app.pin_delivery = pin;
        let picture = Bitmap::new(snip_geometry::Size { w: 64, h: 32 });
        let source = CaptureSource {
            parts: None,
            frozen: snip_capture::Frozen::from_pictures(&renderer.device(), &layout, &[picture])
                .unwrap(),
            read: None,
            attempt: None,
        };
        let region = Region::Rect(layout.monitors()[0].bounds);
        let output = if save_as {
            CaptureOutput::SaveAs
        } else {
            CaptureOutput::Image
        };
        app.deliver(region, None, output, source, true, true);
        assert!(app.reading.is_none() && app.stage == Stage::Idle);
        app.show_waiting();
        let expected: Vec<_> = says.into_iter().collect();
        assert_eq!(app.toasts_said, expected, "{pin:?} {save_as} {auto_save}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A pin whose drawing could not be painted in is its picture's only copy and closes with
/// its graphics device: the masked picture is offered then, and no copy is ever reported.
#[test]
fn a_pin_whose_drawing_fails_keeps_its_masked_picture_through_a_device_loss() {
    for (style, auto_save, end, offered) in [
        (Notification::Windows, false, "stays", false),
        (Notification::Card, false, "lost before", true),
        (Notification::Windows, false, "lost after", true),
        (Notification::Card, false, "closed, lost after", false),
        (Notification::Windows, true, "stays", true),
        (Notification::Card, true, "lost after", true),
    ] {
        let mut p = SaveProbe::new();
        let pin = p.hidden_pin();
        p.use_software_renderer();
        p.app.settings.screenshots.notification = style;
        p.app.settings.screenshots.auto_save = auto_save;
        (p.app.last, p.app.next_capture) = (Some(capture(false)), 2);
        let lose_device = |app: &mut App, lost: bool| {
            app.device_generation = app.device_generation.wrapping_sub(lost.into());
            app.follow_device();
        };
        lose_device(&mut p.app, end == "lost before");
        p.app.pin_delivery = Some(pin);
        let blur = blur_doc(rf(2.0, 2.0, 10.0, 10.0));
        p.start_drawn_copy(2, CaptureOutput::Image, Some(blur));
        let last = p.app.last.as_ref().map(|l| l.id);
        assert_eq!((last, p.app.stage), (Some(1), Stage::Idle));
        if end.starts_with("closed") {
            p.app.pins.close(pin);
            p.app.serve_pins();
        }
        lose_device(&mut p.app, end.ends_with("lost after"));
        p.app.show_waiting();
        let notes = p.notices.try_iter().map(|n| (n.capture, n.note));
        let said: Vec<_> = notes.chain(p.cards.try_iter()).collect();
        let failed = matches!(said[..], [(2, PreviewNote::SaveFailed { .. })]);
        assert!(failed == offered && p.app.toasts_said.is_empty());
        assert!(offered || said.is_empty(), "{auto_save} {end}: {said:?}");
        if let Some(f) = p.app.waiting.recovery.get(2) {
            let bitmap = f.source.picture().get().unwrap();
            assert_eq!(bitmap.bgra[4 * (32 * 5 + 5)..][..4], [128, 128, 128, 255]);
            assert_eq!(bitmap.bgra[4 * 32 * 23..][..4], [2, 20, 30, 255]);
        }
    }
}

#[test]
fn failed_pin_retries_refresh_the_warning_or_open_card() {
    for preview in [true, false] {
        let mut p = SaveProbe::new();
        p.app.settings.screenshots.preview_errors = preview;
        let pin = p.hidden_pin();
        let id = p.app.pins.picture_id(pin);
        let png = Arc::new(vec![1]);
        let path = p.dir.join("a.png");
        let fail = |p: &mut SaveProbe, a, outcome| {
            p.app
                .save_pin_to(pin, Arc::clone(&png), path.clone(), ImageFormat::Png, a);
            p.app
                .on_pin_saved(p.jobs.try_recv().unwrap().0.capture, outcome);
        };
        let area = crate::fixtures::rect(30, 40, 70, 80);
        fail(&mut p, crate::fixtures::rect(10, 20, 50, 60), disk_full());
        p.app.show_waiting();
        let since = p.app.waiting.recovery.get(id).unwrap().since;
        let exists = SaveOutcome::NeedsOtherFolder {
            kind: SaveFailure::AlreadyExists,
            reason: "exists".into(),
            stage: snip_output::SaveStage::Write,
            code: None,
        };
        fail(&mut p, area, exists);
        if preview {
            p.app.show_waiting();
            assert_eq!(p.cards.try_recv().unwrap().0, id);
            let note = PreviewNote::SaveFailed {
                kind: SaveFailure::AlreadyExists,
                reason: "exists".into(),
            };
            assert_eq!(p.cards.try_recv().unwrap(), (id, note));
        } else {
            p.app.toast_ended();
            assert_eq!(p.app.next_recovery(), Some(Show::SaveWarning(id, area)));
            p.app.show_waiting();
            p.app.toast_ended();
            fail(&mut p, area, disk_full());
            assert_eq!(p.app.next_recovery(), Some(Show::SaveWarning(id, area)));
        }
        let rec = &p.app.waiting.recovery;
        assert_eq!((rec.pending.len(), rec.get(id).unwrap().since), (1, since));
    }
}

/// Something was copied after a capture, a clip or a pin asked for its own copy: that
/// stays, and nothing says "couldn't copy" or "copied". The capture's card does not claim
/// either, and a clip that is saved nowhere says where it is.
#[test]
fn a_newer_copy_is_no_failure() {
    let dir = app_test_path("newer-copy");
    let _ = std::fs::remove_dir_all(&dir);
    let mut options = Options::headless(Box::new(Values::default()));
    options.copy_file = Box::new(|_, done| done(Err(snip_output::ClipError::Newer)));
    let mut app = App::start_with(dir.join("settings.toml"), dir.join("data"), options).unwrap();
    let newer = || Err(snip_output::ClipError::Newer);
    let picture = Arc::new(Bitmap::new(snip_geometry::Size { w: 2, h: 2 }));
    app.last = Some(LastCapture::new(4, picture, false, false, true));
    app.stage = Stage::Copying(4);
    app.waiting.toast = Some((Rect::default(), ToastSays::Copied));
    let lines = crate::logging::events(|| {
        app.on_copied(4, newer(), Instant::now(), Default::default());
    });
    assert!(lines.contains("stage=\"newer copy\""), "{lines}");
    assert!(app.waiting.toast.is_none() && !app.stage.holds_windows());
    let note = app.last.as_ref().map(LastCapture::note);
    assert_eq!(note, Some(PreviewNote::NewerCopy));
    // Finished because its overlay was closed.
    for (saved, says) in [(false, None), (true, Some(CLOSED_SAVED))] {
        app.closed.push(ClosedCapture {
            saved,
            ..closed(5, false)
        });
        app.stage = Stage::Copying(5);
        app.on_copied(5, newer(), Instant::now(), Default::default());
        app.show_waiting();
        assert_eq!(app.toasts_said.pop(), says);
    }
    // A clip copied from its notice, and one with auto-save off as it ends.
    app.copy_clip(&dir.join("a.mp4"), App::say_clip_copied);
    app.say_pin_copied(CopyEnd::Newer, Rect::default());
    app.show_endings(vec![
        Ending::Copy {
            path: dir.join("a.mp4"),
            temporary: true,
        },
        Ending::Saved {
            path: dir.join("a.mp4"),
            thumbnail: None,
            warning: None,
            quiet_game: false,
        },
    ]);
    app.run_pending();
    assert!(app.toasts_said.is_empty(), "{:?}", app.toasts_said);
    let still_here = crate::record_flow::still_here();
    assert!(app.clip_card().is_some_and(|(_, note)| matches!(
        note,
        PreviewNote::ClipSaved { warning: Some(w), .. } if w == still_here
    )));
    drop(app);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The clipboard was given a capture's block before its picture failed to come: its
/// answer, before or after the failure, decides what is said.
#[test]
fn an_unread_capture_the_clipboard_has_says_what_became_of_it() {
    use crate::{editor_window::SAVE_FAILED, record_flow::COPY_FAILED_TITLE};
    let dir = app_test_path("unread-handed");
    let _ = std::fs::remove_dir_all(&dir);
    let renderer = Renderer::new(snip_render::Backend::Software).unwrap();
    let layout = Layout::new(vec![monitor(1, 0, 64, 32)]).unwrap();
    for answer_first in [true, false] {
        for (copied, auto_save, says) in [
            (true, false, None),
            (true, true, Some(SAVE_FAILED)),
            (false, false, Some(COPY_FAILED_TITLE)),
        ] {
            let mut app = headless_app(&dir);
            app.settings.screenshots.auto_save = auto_save;
            let picture = Bitmap::new(snip_geometry::Size { w: 64, h: 32 });
            let device = renderer.device();
            let frozen = snip_capture::Frozen::from_pictures(&device, &layout, &[picture]).unwrap();
            let bounds = layout.monitors()[0].bounds;
            let (sender, _receiver) = snip_output::picture_channel();
            app.stage = Stage::Copying(4);
            app.reading = Some(Reading {
                parts: None,
                id: 4,
                coming: Coming::Read(start_read(&frozen, &Region::Rect(bounds)).unwrap()),
                bounds,
                drawing: None,
                output: CaptureOutput::Image,
                corner_card: true,
                skip_hidden_scan: true,
                started: Instant::now(),
                pin: None,
                instant: None,
                ticket: snip_output::ClipTicket::now(),
                clip: Some(ClipFeed {
                    slot: Arc::default(),
                    handed: Some((
                        Rc::new(RefCell::new(Some(sender))),
                        snip_output::ClipPng::default(),
                    )),
                    answer: None,
                }),
            });
            app.fail_read = true;
            let result = || copied.then_some(()).ok_or(snip_output::ClipError::Busy);
            if answer_first {
                app.on_copied(4, result(), Instant::now(), Default::default());
            }
            app.poll_reading(false);
            if !answer_first {
                app.show_waiting();
                assert!(app.toasts_said.is_empty(), "not known yet");
                app.on_copied(4, result(), Instant::now(), Default::default());
            }
            let plain = app.waiting.toast.is_some_and(|t| t.1 == ToastSays::Copied);
            assert_eq!(plain, says.is_none(), "copied, with nothing else to say");
            app.show_waiting();
            let expected: Vec<_> = says.into_iter().collect();
            assert_eq!(
                app.toasts_said, expected,
                "{answer_first} {copied} {auto_save}"
            );
            assert!(app.closed.is_empty());
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// The PC locked, disconnected, went to sleep or turned its display off during a delay:
/// no capture starts when the seconds are over. A monitor change cancels no delay.
#[test]
fn leaving_cancels_a_waiting_delay() {
    let dir = app_test_path("delay-left");
    let _ = std::fs::remove_dir_all(&dir);
    let mut app = headless_app(&dir);
    let delayed = || Command::Capture {
        mode: None,
        delay: Some(250),
    };
    for reason in [
        CloseReason::SessionLocked,
        CloseReason::SessionDisconnected,
        CloseReason::Suspending,
        CloseReason::DisplayOff,
    ] {
        app.on_command(delayed());
        assert!(app.delay_pending());
        app.handle_event(Event::CloseOverlay(reason));
        assert!(!app.delay_pending(), "{reason:?}");
        // Its time was up just then.
        app.handle_event(Event::DelayOver(None, app.delay_id));
        assert_eq!(app.captures_started(), 0, "{reason:?}");
    }
    app.on_command(delayed());
    app.handle_event(Event::CloseOverlay(CloseReason::DisplayChanged));
    assert!(app.delay_pending());
    drop(app);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_capture_with_a_drawing_is_read_back_once_and_never_uploaded() {
    // Flattened straight from the frozen textures on the
    // graphics card; the pixels are those of the picture read back and then flattened.
    let r = Renderer::new(snip_render::Backend::Software).unwrap();
    let layout = Layout::new(vec![monitor(1, 0, 64, 48), monitor(2, 64, 112, 32)]).unwrap();
    // Each pixel different, alpha 0 as a desktop frame may have it.
    let pictures: Vec<Bitmap> = layout
        .monitors()
        .iter()
        .map(|m| {
            let mut b = Bitmap::new(m.bounds.size());
            let w = m.bounds.width();
            for (i, px) in b.bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let (x, y) = (i as u32 % w, i as u32 / w);
                *px = [
                    (x * 7 + y * 3) as u8,
                    (y * 5 + x) as u8,
                    m.id.0 as u8 * 90,
                    0,
                ];
            }
            b
        })
        .collect();
    let frozen = Frozen::from_pictures(&r.device(), &layout, &pictures).unwrap();
    // Across both monitors and the gap below the second.
    let region = Region::Rect(Rect {
        left: 40,
        top: 10,
        right: 90,
        bottom: 44,
    });
    let mut doc = blur_doc(rf(55.0, 14.0, 75.0, 30.0));
    doc.add(snip_draw::Object::Redaction(snip_draw::Redaction {
        rect: rf(42.0, 36.0, 50.0, 40.0),
    }));
    let before = r.copies();
    let got = flatten_frozen(&r, &frozen, &doc, &region).unwrap();
    let (up, back) = r.copies();
    assert_eq!(
        (up - before.0, back - before.1),
        (0, 1),
        "uploads, read-backs"
    );
    let plain = snip_capture::read_region(&frozen, &region).unwrap();
    let want = flatten(&r, &plain, &doc, Point { x: 40, y: 10 }, &region).unwrap();
    assert!(got.bitmap == want, "the pixels changed");
    assert!(!got.all_black);
}

/// An outline hides only what lies under itself: all that the painted shape does, and the
/// middle it points at stays.
#[test]
fn a_withheld_capture_s_card_covers_an_outline_but_not_its_middle() {
    use snip_draw::ShapeKind::{Oval, Rectangle};
    let r = Renderer::new(snip_render::Backend::Software).unwrap();
    let size = snip_geometry::Size { w: 160, h: 120 };
    let region = Region::Rect(Rect {
        left: 0,
        top: 0,
        right: 160,
        bottom: 120,
    });
    for (kind, angle) in [(Rectangle, 0.), (Rectangle, 0.7), (Oval, 0.), (Oval, 0.7)] {
        for (across, down, width) in [(90., 60., 12.), (100., 13., 12.), (100., 8., 12.)] {
            let mut d = Document::new(size);
            d.add(snip_draw::Object::Shape(snip_draw::Shape {
                kind,
                a: snip_geometry::PointF { x: 30., y: 30. },
                b: snip_geometry::PointF {
                    x: 30. + across,
                    y: 30. + down,
                },
                outline: snip_draw::PALETTE[0].color,
                width,
                angle,
                ..Default::default()
            }));
            let painted = [0, 255].map(|v| {
                let plain = filled(160, 120, [v, v, v, 255]);
                flatten(&r, &plain, &d, Point { x: 0, y: 0 }, &region).unwrap()
            });
            let plain = [10, 20, 30, 255];
            let card = masked(filled(160, 120, plain), &d, Point { x: 0, y: 0 });
            for (x, y) in (0..120).flat_map(|y| (0..160).map(move |x| (x, y))) {
                let hidden = painted[0].pixel(x, y) == painted[1].pixel(x, y);
                let open = card.pixel(x, y) == Some(plain);
                assert!(!(hidden && open), "{kind:?} {angle} {down}: {x},{y}");
            }
            let middle = card.pixel(30 + across as u32 / 2, 30 + down as u32 / 2);
            assert_eq!(middle == Some(plain), down == 60.);
        }
    }
}

#[test]
fn a_withheld_capture_s_card_covers_what_the_drawing_hides() {
    // The picture starts at 100,200 on the virtual desktop; the blur covers its pixels
    // 2..5 across and 1..3 down (rounded outwards).
    let plain = filled(8, 6, [10, 20, 30, 255]);
    // A blur covers its feather band too (strength 5: 8 pixels round its box), so the
    // whole of this small picture; a pixelation only its box.
    let card = masked(
        plain.clone(),
        &blur_doc(rf(102.5, 201.0, 104.2, 202.5)),
        Point { x: 100, y: 200 },
    );
    assert!(
        card.bgra
            .as_chunks::<4>()
            .0
            .iter()
            .all(|px| *px != [10, 20, 30, 255])
    );
    // A pen line too, over the same pixels.
    let stroke = |a| {
        snip_draw::Object::Stroke(snip_draw::Stroke {
            points: vec![
                snip_geometry::PointF { x: 103.0, y: 202.0 },
                snip_geometry::PointF { x: 104.0, y: 202.0 },
            ]
            .into(),
            color: snip_draw::Color {
                a,
                ..snip_draw::Color::default()
            },
            width: 1.8,
            highlighter: false,
        })
    };
    let mut d = Document::new(snip_geometry::Size { w: 4000, h: 3000 });
    d.add(stroke(0));
    let card = masked(plain.clone(), &d, Point { x: 100, y: 200 });
    assert_eq!(card.bgra, plain.bgra, "a see-through line hides nothing");
    for object in [
        snip_draw::Object::Redaction(snip_draw::Redaction {
            rect: rf(102.5, 201., 104.2, 202.5),
        }),
        snip_draw::Object::Blur(snip_draw::Blur {
            rect: rf(102.5, 201.0, 104.2, 202.5),
            look: snip_draw::BlurLook::Pixelate,
            strength: 5,
        }),
        stroke(255),
    ] {
        let mut d = Document::new(snip_geometry::Size { w: 4000, h: 3000 });
        let kind = format!("{object:?}");
        d.add(object);
        let card = masked(plain.clone(), &d, Point { x: 100, y: 200 });
        for y in 0..6 {
            for x in 0..8 {
                let covered = (2..5).contains(&x) && (1..3).contains(&y);
                let px = card.pixel(x, y).unwrap();
                assert_eq!(
                    px != [10, 20, 30, 255],
                    covered,
                    "{kind} at {x},{y}: {px:?}"
                );
                if covered {
                    assert_eq!(px[3], 255, "opaque");
                }
            }
        }
    }
}

#[test]
fn alt_prt_scn_never_uses_a_stale_frame() {
    let old = Rect {
        left: 10,
        top: 20,
        right: 310,
        bottom: 220,
    };
    let moved = Rect {
        left: -500,
        top: 20,
        right: -50,
        bottom: 320,
    };
    for (samples, expected, count) in [
        (vec![Some(old), None], None, 1),
        (vec![Some(old), Some(moved), Some(moved)], Some(moved), 2),
        (vec![Some(old), Some(moved), Some(old)], None, 2),
        (vec![Some(old), Some(old)], Some(old), 1),
    ] {
        let mut frames = samples.into_iter();
        let mut freezes = 0;
        let result = freeze_window(
            42,
            |hwnd| {
                assert_eq!(hwnd, 42);
                frames.next().unwrap()
            },
            |area| {
                freezes += 1;
                Ok(area)
            },
        )
        .unwrap();
        assert_eq!(result, expected);
        assert_eq!(freezes, count);
    }
}

#[test]
fn only_a_fullscreen_game_with_a_free_pointer_keeps_focus() {
    use Activation::{Focused, Unfocused};
    use snip_win::NotificationState::{
        AcceptsNotifications, Busy, PresentationMode, RunningD3dFullScreen,
    };
    for (state, covers, free) in [
        (Busy, true, Unfocused),
        (RunningD3dFullScreen, false, Unfocused),
        (Busy, false, Focused),
        (AcceptsNotifications, true, Focused),
        (PresentationMode, true, Focused),
    ] {
        for (hidden, clipped, want) in [
            (false, false, free),
            (false, true, Focused),
            (true, false, Focused),
            (true, true, Focused),
        ] {
            assert_eq!(
                overlay_activation(&check(state, covers, hidden, clipped)),
                want,
                "{state:?} covers={covers} hidden={hidden} clipped={clipped}"
            );
        }
    }
}

#[test]
fn fitting_a_bitmap_caps_either_side_even_when_the_short_side_rounds_up() {
    let size = |w, h| snip_geometry::Size { w, h };
    for (input, want) in [
        (size(32_768, 4), size(16_384, 2)),
        (size(16_384, 3), size(16_384, 3)),
        (size(32, 16_385), size(32, 16_384)),
        (size(16_385, 32), size(16_384, 32)),
        (size(40, 30), size(40, 30)),
    ] {
        let bitmap = Bitmap::new(input);
        assert_eq!(fit_bitmap_side_of(&bitmap).size, want, "borrowed {input:?}");
        assert_eq!(fit_bitmap_side(bitmap).size, want, "owned {input:?}");
    }
}

/// A flattening of a very tall picture (ten bands) on its way for a pin, in a headless
/// Core, with the time it began by the test's clock.
fn app_with_tall_pin(dir: &Path) -> (App, Instant) {
    let size = snip_geometry::Size { w: 16, h: 40_960 };
    let picture = Bitmap::new(size);
    let renderer = Renderer::new(snip_render::Backend::Software).unwrap();
    let image = renderer.image(&picture).unwrap();
    let mut doc = Document::new(size);
    doc.add(snip_draw::Object::Redaction(snip_draw::Redaction {
        rect: snip_geometry::RectF {
            left: 2.0,
            top: 100.0,
            right: 12.0,
            bottom: 200.0,
        },
    }));
    let whole = Region::Rect(Rect {
        left: 0,
        top: 0,
        right: 16,
        bottom: 40_960,
    });
    let at = Point { x: 0, y: 0 };
    let work =
        snip_render::start_flatten_image(&renderer, &picture, &image, &doc, at, &whole, None)
            .unwrap();
    let mut app = headless_app(dir);
    let pin = PinWork::new(PinFlat::Png(PinId(1)), work);
    let start = pin.since;
    app.pin_flattens.push(pin);
    (app, start)
}

/// A card that stops half-way is given up [`READ_LIMIT`] after the last band it gave, not
/// sooner and not later.
#[test]
fn a_card_that_hangs_half_way_through_a_tall_pin_is_given_up_after_the_limit() {
    let dir = app_test_path("tall-pin-hangs");
    let _ = std::fs::remove_dir_all(&dir);
    let (mut app, start) = app_with_tall_pin(&dir);
    let last = start + Duration::from_millis(900);
    for _ in 0..60_000 {
        if app.pin_flattens[0].work.arrived() > 0 {
            break;
        }
        std::thread::sleep(Duration::from_micros(500));
        app.poll_pin_flattens_at(last);
    }
    assert!(app.pin_flattens[0].work.arrived() > 0, "no band came");
    app.pin_flattens[0].work.hang_for_tests();
    app.poll_pin_flattens_at(last);
    app.poll_pin_flattens_at(last + READ_LIMIT - Duration::from_millis(1));
    assert_eq!(app.pin_flattens.len(), 1, "given up too soon");
    // The band given last may still be on the copy thread, which is not the card's fault.
    for _ in 0..60_000 {
        app.poll_pin_flattens_at(last + READ_LIMIT);
        if app.pin_flattens.is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_micros(500));
    }
    assert!(app.pin_flattens.is_empty(), "never given up");
    drop(app);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A picture too tall for one pin whose flattening fails is not pinned, and the editor it
/// was asked in says so in its toast. Headless, with a hidden editor.
#[test]
fn a_tall_pin_that_cannot_be_painted_says_so_in_its_editor() {
    let dir = app_test_path("tall-pin-fails");
    let _ = std::fs::remove_dir_all(&dir);
    let (mut app, _) = app_with_tall_pin(&dir);
    let editor = hidden_editor(false);
    let mut pin = app.pin_flattens.pop().unwrap();
    pin.what = PinFlat::Large {
        editor: PinEditor {
            name: None,
            hwnd: editor.hwnd(),
            opened_picture: false,
        },
        centre: Point { x: 0, y: 0 },
    };
    let last = pin.since;
    app.editors.push(editor);
    app.pin_flattens.push(pin);
    app.pin_flattens[0].work.hang_for_tests();
    for _ in 0..60_000 {
        app.poll_pin_flattens_at(last + READ_LIMIT * 2);
        if app.pin_flattens.is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_micros(500));
    }
    assert!(app.pin_flattens.is_empty(), "never given up");
    assert_eq!(app.pin_count(), 0);
    assert_eq!(
        app.editors[0].toast().as_deref(),
        Some("Couldn\u{2019}t pin that image")
    );
    drop(app);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn only_the_current_capture_advances_and_releases_the_windows() {
    assert!(!Stage::Idle.holds_windows());
    let reading = Stage::Reading(7);
    assert!(reading.holds_windows());
    let copying = reading.read(7);
    assert_eq!(copying, Stage::Copying(7));
    assert!(copying.holds_windows());
    assert_eq!(copying.read(7), Stage::Copying(7));
    for ok in [true, false] {
        let answered = Stage::Answered(7, ok);
        assert_eq!(copying.answer(7, ok), Some(answered), "ok={ok}");
        assert!(!answered.holds_windows(), "ok={ok}");
        for stage in [Stage::Idle, Stage::Reading(8), Stage::Copying(8), answered] {
            assert_eq!(stage.answer(7, ok), None, "{stage:?} ok={ok}");
            assert_eq!(stage.read(7), stage, "{stage:?}");
        }
    }
}

#[test]
fn a_picture_reply_hands_back_once_during_its_own_fade() {
    for copied in [true, false] {
        let waiting = Waiting {
            picture_attempt: Some(11),
            ..Waiting::default()
        };
        let mut stage = Stage::Copying(7);
        let mut count = 0;
        assert!(waiting.answer_picture(&mut stage, 7, copied, Some(11), || count += 1));
        assert!(!waiting.answer_picture(&mut stage, 7, copied, Some(11), || count += 1));
        assert_eq!(count, 1);
    }
}

#[test]
fn text_copy_toasts_and_hands_back_only_for_its_own_capture() {
    let mut waiting = Waiting::default();
    let at = Rect {
        left: 10,
        top: 20,
        right: 12,
        bottom: 22,
    };
    let text = TextNotice {
        capture: 5,
        at,
        success: Some(ToastSays::TextCopied),
    };
    let quiet = TextNotice {
        success: None,
        ..text
    };
    assert!(quiet.finish(5, true, &mut waiting));
    assert!(waiting.toast.is_none());
    assert!(quiet.finish(5, false, &mut waiting));
    assert_eq!(waiting.toast, Some((at, copy_failed_toast())));
    assert!(!text.finish(6, true, &mut waiting));
    assert_eq!(waiting.toast, Some((at, copy_failed_toast())));
    assert!(text.finish(5, true, &mut waiting));
    assert_eq!(waiting.toast, Some((at, ToastSays::TextCopied)));
    assert!(!text.finish(6, false, &mut waiting));
    assert_eq!(waiting.toast, Some((at, ToastSays::TextCopied)));
}

#[test]
fn the_sound_and_the_toast_come_only_for_a_copy_that_worked_with_their_switch_on() {
    // Each switch turns off its own only.
    let on = Screenshots::default();
    let sound_off = Screenshots {
        sound: false,
        ..Screenshots::default()
    };
    let toast_off = Screenshots {
        copied_toast: false,
        ..Screenshots::default()
    };
    type Wanted = fn(CopyEnd, &Screenshots) -> bool;
    let cases: [(Wanted, Screenshots); 2] = [(sound_wanted, sound_off), (toast_wanted, toast_off)];
    for (wanted, off) in cases {
        assert!(wanted(CopyEnd::Copied, &on));
        assert!(!wanted(CopyEnd::Copied, &off));
        for ended in [CopyEnd::Failed, CopyEnd::Newer] {
            assert!(!wanted(ended, &on));
            assert!(!wanted(ended, &off));
        }
    }
}

#[test]
fn spotlight_geometry_follows_the_card_and_the_compressed_notification() {
    let mut last = capture(false);
    let parts = crate::overlay_window::Parts::sample();
    last.parts = Some(parts.clone());
    let mut kept = last.kept();
    let from = editor_from_card(&last);
    drop(last);
    kept.let_go();
    assert!(Arc::ptr_eq(&parts, from.parts.as_ref().unwrap()));
    assert!(Arc::ptr_eq(&parts, kept.parts.as_ref().unwrap()));
}

// Saving rules. The overlay delivers a capture
// on release with Quick markup off and on Copy with it on (an Esc delivers nothing), so
// these rules make the file at capture time and at copy time, with the drawing in it.

#[test]
fn only_auto_save_looks_up_the_folder_and_reports_a_missing_one() {
    use FilePlan::{AskWhere, AutoInto, Cannot, Nothing};
    let dir = PathBuf::from(r"D:\shots");
    let missing = "no Screenshots folder";
    for (ask, auto, expected) in [
        (true, true, AskWhere),
        (true, false, AskWhere),
        (false, false, Nothing),
        (false, true, AutoInto(dir.clone())),
        (false, true, Cannot(missing.to_owned())),
    ] {
        let mut looked = false;
        let plan = file_plan(ask, auto, || {
            looked = true;
            if matches!(expected, Cannot(_)) {
                Err(missing.to_owned())
            } else {
                Ok(dir.clone())
            }
        });
        assert_eq!(plan, expected, "ask={ask} auto={auto}");
        assert_eq!(looked, !ask && auto, "ask={ask} auto={auto} {plan:?}");
        if let Cannot(reason) = plan {
            let mut last = capture(true);
            last.save_failed = Some((SaveFailure::FolderMissing, reason));
            assert!(matches!(
                last.note(),
                PreviewNote::SaveFailed {
                    kind: SaveFailure::FolderMissing,
                    ..
                }
            ));
        }
    }
}

#[test]
fn the_card_opens_its_picture_with_a_saved_pending_or_absent_file() {
    let mut pending = capture(true);
    pending.saving = true;
    let mut saved = capture(true);
    saved.saved = Some(PathBuf::from(r"D:\shots\Screenshot 2026-11-26 101500.png"));
    let mut failed = capture(true);
    failed.save_failed = Some((SaveFailure::FolderMissing, "the folder is gone".to_owned()));
    for (case, last) in [
        ("saving", pending),
        ("saved", saved),
        ("failed", failed),
        ("untitled", capture(false)),
    ] {
        let from = editor_from_card(&last);
        assert!(Arc::ptr_eq(&from.picture, &last.bitmap), "{case}");
        assert_eq!(from.file, last.saved, "{case}");
        assert_eq!(from.file_coming, last.saving, "{case}");
    }
}

#[test]
fn only_instant_copies_take_the_clipboard_number_at_key_down() {
    let seen = Instant::now();
    for (hook, expected) in [
        (HookEvent::Trigger(Trigger::Screenshot, seen), 0),
        (HookEvent::WindowCopy(seen), 0),
        (HookEvent::WindowCapture(23, seen), 1),
        (HookEvent::Trigger(Trigger::WindowNow, seen), 1),
        (HookEvent::Trigger(Trigger::FullScreenNow, seen), 1),
    ] {
        let mut reads = 0;
        let event = hook_event(hook, || {
            reads += 1;
            41
        });
        assert_eq!(reads, expected, "before the first freeze");
        if expected == 1 {
            let Event::InstantCapture(request, at) = event else {
                panic!("instant copy needs its key-down ticket");
            };
            assert_eq!(at, seen);
            let window = match hook {
                HookEvent::WindowCapture(hwnd, _) => Some(hwnd),
                HookEvent::Trigger(Trigger::WindowNow, _) => Some(0),
                _ => None,
            };
            assert_eq!(request.window, window);
        }
    }
}

#[test]
fn a_closed_capture_gets_its_status_once_and_only_the_requested_error_card() {
    for errors in [true, false] {
        for copy_first in [true, false] {
            let mut p = SaveProbe::new();
            p.app.settings.screenshots.preview_errors = errors;
            p.app.settings.screenshots.notification = Notification::Card;
            let mut last = capture(true);
            last.saving = true;
            p.app.last = Some(last);
            p.app.closed.push(closed(1, true));
            p.app.stage = Stage::Copying(1);
            if copy_first {
                p.app
                    .on_copied(1, Ok(()), Instant::now(), Default::default());
            }
            p.app.on_saved(1, disk_full());
            if !copy_first {
                p.app
                    .on_copied(1, Ok(()), Instant::now(), Default::default());
            }
            p.app.show_waiting();
            let status = if errors {
                CLOSED_COPIED
            } else {
                crate::editor_window::SAVE_FAILED
            };
            assert_eq!(p.app.toasts_said, [status]);
            p.app.toasts_said.clear();
            if errors {
                p.expect_first_error();
            }
            p.expect_no_more();
        }
    }
}

#[test]
fn alt_prt_scn_after_an_in_flight_full_screen_copy_keeps_its_own_answer() {
    let dir = app_test_path("instant-burst");
    let mut app = headless_app(&dir);
    app.settings.screenshots.auto_save = false;
    app.settings.screenshots.sound = false;
    app.settings.screenshots.copied_toast = true;
    let renderer = Renderer::new(snip_render::Backend::Software).unwrap();
    let layout = Layout::new(vec![monitor(1, 0, 800, 600)]).unwrap();
    let screen = layout.virtual_bounds();
    let frame = Rect {
        left: 20,
        top: 40,
        right: 80,
        bottom: 60,
    };
    let (tx, rx) = mpsc::channel();
    app.copy_image = Box::new(move |image, ticket, reply| {
        tx.send((image, ticket, reply)).unwrap();
        Default::default()
    });
    let first = InstantRequest::new(None, 41);
    let second = InstantRequest::new(Some(23), 42);
    for (index, (area, request)) in [(screen, first), (frame, second)].into_iter().enumerate() {
        let picture = Bitmap::new(screen.size());
        let frozen = Frozen::from_pictures(&renderer.device(), &layout, &[picture]).unwrap();
        app.instant_delivery = Some(request);
        app.deliver(
            Region::Rect(area),
            None,
            CaptureOutput::Image,
            CaptureSource {
                parts: None,
                frozen,
                read: None,
                attempt: Some(index as u64 + 1),
            },
            true,
            true,
        );
        // Give the large readback its normal nonblocking turns. A forced wait
        // before the texture is ready would intentionally bypass the DIB tap.
        while app.reading.is_some() {
            app.poll_reading(false);
            std::thread::yield_now();
        }
        assert!(app.stage.holds_windows());
    }
    let (old, old_ticket, earlier) = rx.try_recv().unwrap();
    let (new, new_ticket, current) = rx.try_recv().unwrap();
    assert_ne!(old_ticket, new_ticket);
    assert_eq!((old_ticket, new_ticket), (first.ticket, second.ticket));
    assert!(
        matches!(old, CaptureImage::Dib(..)),
        "large capture uses the tap"
    );
    assert!(matches!(new, CaptureImage::Bitmap(b) if b.size == frame.size()));
    assert!(rx.try_recv().is_err());
    let id = current.capture;
    current.send(Ok(()), Default::default());
    earlier.send(Err(snip_output::ClipError::Newer), Default::default());
    app.run_pending();
    assert_eq!(app.stage, Stage::Answered(id, true));
    assert_eq!(app.waiting.toast, Some((frame, ToastSays::WindowCopied)));
    assert_eq!(app.last.as_ref().unwrap().copy, CopyEnd::Copied);
    drop(app);
    let _ = std::fs::remove_dir_all(&dir);
}

fn record_small_copies(app: &mut App) -> Arc<Mutex<Vec<Arc<Bitmap>>>> {
    let copies = Arc::new(Mutex::new(Vec::new()));
    let target = Arc::clone(&copies);
    app.copy_image = Box::new(move |image, _, reply| {
        let CaptureImage::Bitmap(bitmap) = image else {
            panic!("unexpected early DIB for a small capture");
        };
        target.lock().unwrap().push(bitmap);
        reply.send(Ok(()), Default::default());
        Default::default()
    });
    copies
}

#[test]
fn alt_prt_scn_delivers_cropped_window_with_auto_save_off_and_on() {
    for auto_save in [false, true] {
        let tag = if auto_save {
            "alt-prtscn-save-on"
        } else {
            "alt-prtscn-save-off"
        };
        let dir = app_test_path(tag);
        let _ = std::fs::remove_dir_all(&dir);
        let save_dir = dir.join("shots");
        std::fs::create_dir_all(&save_dir).unwrap();

        let mut app = app_with_hidden_overlay(&dir);
        app.settings.screenshots.auto_save = auto_save;
        app.settings.screenshots.folder = save_dir.to_string_lossy().into_owned();
        app.settings.screenshots.sound = false;
        app.settings.screenshots.copied_toast = true;
        app.settings.screenshots.preview = true;

        let copied = record_small_copies(&mut app);

        // Synthetic desktop (800x600) with a distinct colour inside the active window's
        // visible frame (100..340 x 80..260), plus a small top-most window overlapping it
        // (150..200 x 100..140) that must appear in the captured pixels.
        let layout = Layout::new(vec![monitor(1, 0, 800, 600)]).unwrap();
        let mut screen = Bitmap::new(snip_geometry::Size { w: 800, h: 600 });
        for y in 0..600usize {
            for x in 0..800usize {
                let px = if (150..200).contains(&x) && (100..140).contains(&y) {
                    [0x10, 0x20, 0xF0, 0xFF] // overlapping window on top
                } else if (100..340).contains(&x) && (80..260).contains(&y) {
                    [0xE0, 0x80, 0x20, 0xFF] // active window
                } else {
                    [0x11, 0x11, 0x11, 0xFF] // desktop behind
                };
                let i = (y * 800 + x) * 4;
                screen.bgra[i..i + 4].copy_from_slice(&px);
            }
        }
        let freeze_layout = layout.clone();
        let freeze_screen = screen.clone();
        app.freeze = Box::new(move |device, _, _, _| {
            Frozen::from_pictures(device, &freeze_layout, std::slice::from_ref(&freeze_screen))
        });
        app.active_window_frame = |hwnd| {
            assert_eq!(hwnd, 0x4242);
            Some(Rect {
                left: 100,
                top: 80,
                right: 340,
                bottom: 260,
            })
        };
        // Arm the old Windows copy watch first to verify Facet's own capture disarms it
        // so the old toast can never fire twice.
        app.window_copy.arm(
            Instant::now(),
            Rect {
                left: 0,
                top: 0,
                right: 100,
                bottom: 100,
            },
        );

        app.on_instant_capture(InstantRequest::new(Some(0x4242), 1), Instant::now());
        app.poll_reading(true);
        app.run_pending();

        assert!(
            !app.window_copy.is_armed(),
            "Facet's own Alt+PrtScn must disarm the Windows copy watch"
        );
        let got = copied.lock().unwrap();
        assert_eq!(got.len(), 1, "auto_save={auto_save}");
        let bmp = &got[0];
        assert_eq!(bmp.size, snip_geometry::Size { w: 240, h: 180 });
        // Pixel (0, 0) in cropped window corresponds to (100, 80): active window colour.
        assert_eq!(&bmp.bgra[0..4], &[0xE0, 0x80, 0x20, 0xFF]);
        // Pixel (60, 30) corresponds to (160, 110): overlapping window colour shows through.
        let overlap = (30 * 240 + 60) * 4;
        assert_eq!(&bmp.bgra[overlap..overlap + 4], &[0x10, 0x20, 0xF0, 0xFF]);
        drop(got);

        let want_toast = if auto_save {
            ToastSays::WindowCopiedAndSaved
        } else {
            ToastSays::WindowCopied
        };
        assert_eq!(
            app.waiting.toast,
            Some((
                Rect {
                    left: 100,
                    top: 80,
                    right: 340,
                    bottom: 260,
                },
                want_toast,
            )),
            "auto_save={auto_save}"
        );
        assert!(app.waiting.card, "preview card/notification queued");

        if auto_save {
            // Dropping the sender joins this app's save worker, including its reply.
            app.saver = None;
            app.run_pending();
            assert!(!app.last.as_ref().is_some_and(|l| l.saving));
            let saved: Vec<_> = std::fs::read_dir(&save_dir)
                .unwrap()
                .filter_map(Result::ok)
                .collect();
            assert_eq!(saved.len(), 1, "one PNG saved when auto_save is on");
            let bytes = std::fs::read(saved[0].path()).unwrap();
            let decoded = snip_output::encode::decode_png(&bytes).unwrap();
            assert_eq!(decoded.size, snip_geometry::Size { w: 240, h: 180 });
        } else {
            let saved: Vec<_> = std::fs::read_dir(&save_dir)
                .unwrap()
                .filter_map(Result::ok)
                .collect();
            assert!(saved.is_empty(), "no file saved when auto_save is off");
        }

        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    // With copied_toast off, Alt+PrtScn still copies the window but clears the toast.
    let dir = app_test_path("alt-prtscn-no-toast");
    let _ = std::fs::remove_dir_all(&dir);
    let mut app = app_with_hidden_overlay(&dir);
    app.settings.screenshots.auto_save = false;
    app.settings.screenshots.sound = false;
    app.settings.screenshots.copied_toast = false;
    let copied = record_small_copies(&mut app);
    let layout = Layout::new(vec![monitor(1, 0, 800, 600)]).unwrap();
    let screen = Bitmap::new(snip_geometry::Size { w: 800, h: 600 });
    app.freeze = Box::new(move |device, _, _, _| {
        Frozen::from_pictures(device, &layout, std::slice::from_ref(&screen))
    });
    app.active_window_frame = |_| {
        Some(Rect {
            left: 20,
            top: 20,
            right: 120,
            bottom: 100,
        })
    };
    app.on_instant_capture(InstantRequest::new(Some(0x1111), 1), Instant::now());
    app.poll_reading(true);
    app.run_pending();
    assert_eq!(copied.lock().unwrap().len(), 1);
    assert_eq!(app.waiting.toast, None);
    drop(app);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn alt_prt_scn_fallbacks_never_fail_silently_and_respect_pause_and_busy() {
    let dir = app_test_path("alt-prtscn-fallbacks");
    let _ = std::fs::remove_dir_all(&dir);
    let mut app = app_with_hidden_overlay(&dir);
    app.settings.screenshots.sound = false;
    let copied = record_small_copies(&mut app);

    // 1. Window gone since press (active_window_frame returns None): problem toast, no copy.
    app.active_window_frame = |_| None;
    app.on_instant_capture(InstantRequest::new(Some(0x9999), 1), Instant::now());
    assert_eq!(app.toasts_said, [crate::window_copy::WINDOW_CAPTURE_FAILED]);
    assert!(copied.lock().unwrap().is_empty());
    app.toasts_said.clear();

    // 2. Freeze fails: problem toast, never silent.
    app.active_window_frame = |_| {
        Some(Rect {
            left: 50,
            top: 50,
            right: 300,
            bottom: 250,
        })
    };
    app.freeze = Box::new(|_, _, _, _| Err(CaptureError::Unsupported));
    app.on_instant_capture(InstantRequest::new(Some(0x1234), 1), Instant::now());
    assert_eq!(app.toasts_said, [crate::window_copy::WINDOW_CAPTURE_FAILED]);
    assert!(copied.lock().unwrap().is_empty());
    app.toasts_said.clear();

    // 3. Window wholly off-screen after freeze: problem toast, no copy.
    let layout = Layout::new(vec![monitor(1, 0, 800, 600)]).unwrap();
    let screen = Bitmap::new(snip_geometry::Size { w: 800, h: 600 });
    app.freeze = Box::new(move |device, _, _, _| {
        Frozen::from_pictures(device, &layout, std::slice::from_ref(&screen))
    });
    app.active_window_frame = |_| {
        Some(Rect {
            left: 2000,
            top: 2000,
            right: 2400,
            bottom: 2300,
        })
    };
    app.on_instant_capture(InstantRequest::new(Some(0x5678), 1), Instant::now());
    assert_eq!(app.toasts_said, [crate::window_copy::WINDOW_CAPTURE_FAILED]);
    assert!(copied.lock().unwrap().is_empty());
    app.toasts_said.clear();

    // 4. While paused: trigger ignored cleanly, no capture or toast.
    app.paused = true;
    app.on_instant_capture(InstantRequest::new(Some(0x1234), 1), Instant::now());
    assert!(app.toasts_said.is_empty());
    assert!(copied.lock().unwrap().is_empty());
    app.paused = false;

    // 5. A new press during Home's delay belongs to Windows.
    use snip_win::{Decision, KeyEvent, KeyMachine};

    let delay = Arc::clone(&app.delay_pending);
    app.request_screenshot(None, Some(250));
    let (bindings, _) = key_bindings(&app.settings.shortcuts, true, true, true);
    let mut keys = KeyMachine::new(bindings);
    let press = |vk| KeyEvent {
        vk,
        down: true,
        injected_by_us: false,
    };
    keys.on_event(press(0xA4)); // Left Alt
    assert_eq!(
        keys.on_event_with(press(0x2C), || !delay.load(Ordering::Acquire)),
        Decision::PassWindowCopy
    );
    // A trigger already queued before the delay must not start a second capture.
    app.on_instant_capture(InstantRequest::new(Some(0x1234), 1), Instant::now());
    assert!(app.toasts_said.is_empty());
    assert!(copied.lock().unwrap().is_empty());
    app.cancel_delay();
    assert!(!delay.load(Ordering::Acquire));

    drop(app);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_failed_pin_picture_answers_the_pending_save_and_later_requests() {
    let dir = scratch_dir("pin-no-png");
    let mut app = headless_app(&dir);
    let renderer = Renderer::new(snip_render::Backend::Software).unwrap();
    app.pins = PinManager::new(PinOptions {
        show: false,
        animate: Some(false),
    });
    let id = app
        .pins
        .pin_bitmap(&renderer, &filled(100, 100, [255; 4]), Point { x: 0, y: 0 })
        .unwrap();
    app.pin_request(id, PinRequest::SaveAs);
    assert!(app.toasts_said.is_empty());
    app.pin_png_failed(id);
    app.pin_png_failed(id);
    assert_eq!(app.toasts_said, [crate::editor_window::SAVE_FAILED]);
    app.toasts_said.clear();
    app.pin_request(id, PinRequest::SaveAs);
    app.pin_request(id, PinRequest::Edit);
    assert_eq!(
        app.toasts_said,
        [
            crate::editor_window::SAVE_FAILED,
            crate::open_picture::OPEN_BUSY
        ]
    );
    assert!(app.pins.png(id).is_none());
    assert_eq!(app.pins.count(), 1);
    drop(app);
    std::fs::remove_dir_all(dir).unwrap();
}

/// A pin's Copy says "Copied to clipboard" on the top toast, unless the "copied" toast is
/// off; a failed copy always says so. Headless: the toast is only asked for.
#[test]
fn a_pin_copy_says_copied_unless_the_copied_toast_is_off() {
    let dir = app_test_path("pin-copied");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("settings.toml"), "").unwrap();
    let mut app = headless_app(&dir);
    let area = Rect {
        left: 100,
        top: 120,
        right: 500,
        bottom: 420,
    };
    app.say_pin_copied(CopyEnd::Copied, area);
    assert_eq!(app.toasts_said, [crate::record_flow::COPIED]);
    app.toasts_said.clear();
    app.settings.screenshots.copied_toast = false;
    app.say_pin_copied(CopyEnd::Copied, area);
    assert!(app.toasts_said.is_empty());
    app.say_pin_copied(CopyEnd::Failed, area);
    assert_eq!(app.toasts_said, [crate::record_flow::COPY_FAILED_TITLE]);
    drop(app);
    let _ = std::fs::remove_dir_all(&dir);
}
