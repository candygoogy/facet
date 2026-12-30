use super::*;
use snip_draw::spotlight::{Light, Spotlight};
use snip_settings::frame::{Look, Style as FrameStyle};

fn fixture_bitmap() -> Arc<Bitmap> {
    let mut b = Bitmap::new(Size { w: 256, h: 128 });
    for y in 0..128u32 {
        for x in 0..256u32 {
            let px = if x < 64 {
                [255, 0, 0, 255]
            } else {
                [0, 0, 255, 255]
            };
            let i = ((y * 256 + x) * 4) as usize;
            b.bgra[i..i + 4].copy_from_slice(&px);
        }
    }
    Arc::new(b)
}

fn software_editor(file: Option<PathBuf>) -> Editor {
    editor_with_picture(fixture_bitmap(), file)
}

fn editor_with_picture(picture: Arc<Bitmap>, file: Option<PathBuf>) -> Editor {
    let renderer = Rc::new(Renderer::new(Backend::Software).unwrap());
    let options = EditorOptions {
        frame_style: FrameStyle {
            look: Look::Match,
            shadow: 0,
            ..FrameStyle::default()
        },
        show: false,
        auto_copy: false,
        animations: Some(false),
        acrylic: Some(false),
        ..EditorOptions::default()
    };
    let editor = Editor::finish_open(
        HWND::default(),
        renderer,
        (picture, None),
        file,
        &options,
        Instant::now(),
        EditorForegroundHooks::default(),
    )
    .unwrap();
    // Even an unexpected Save as must never open the native picker here.
    editor.state.borrow_mut().test_picker_cancelled = Some(false);
    editor
}

fn toggle_frame(e: &Editor) {
    e.state
        .borrow_mut()
        .frame_item(snip_render::FrameItem::Toggle, Point { x: 0, y: 0 });
}

fn add_light(e: &Editor, left: i32, right: i32) {
    let light = Light {
        rect: Rect {
            left,
            top: 0,
            right,
            bottom: 128,
        },
        part: None,
    };
    let spot = Spotlight {
        lights: vec![light],
        dim: 60,
        blur: 0,
    };
    assert!(e.state.borrow_mut().markup.doc.set_spotlight(spot, false));
}

fn save_as_path(e: &Editor, path: &Path, how: Saving) -> bool {
    let mut s = e.state.borrow_mut();
    s.test_save_path = Some(path.to_path_buf());
    s.save_as(how)
}

fn framed_editor_at(path: &Path) -> (Editor, Vec<u8>) {
    let e = software_editor(None);
    toggle_frame(&e);
    assert!(save_as_path(&e, path, Saving::Wait));
    (e, std::fs::read(path).unwrap())
}

fn pending_save_as(e: &Editor, path: &Path) -> std::sync::mpsc::Sender<()> {
    let (release, gate) = std::sync::mpsc::channel();
    e.state.borrow_mut().save_gate = Some(gate);
    assert!(save_as_path(e, path, Saving::Background));
    release
}

fn cancel_save_as(e: &Editor) {
    let mut s = e.state.borrow_mut();
    s.test_picker_cancelled = Some(false);
    assert!(!s.save_over_file(Saving::Background));
    assert_eq!(s.test_picker_cancelled, Some(true));
}

fn cancel_save_as_on_close(e: &Editor) {
    close_window(e);
    assert!(e.asking());
    e.state.borrow_mut().test_picker_cancelled = Some(false);
    e.answer_question_for_tests(CloseChoice::Save);
    assert_eq!(e.state.borrow().test_picker_cancelled, Some(true));
    assert!(e.is_open());
}

fn assert_png(path: &Path, expected: &Bitmap) {
    let bytes = std::fs::read(path).unwrap();
    assert!(
        bytes == snip_output::encode_png(expected),
        "wrong bytes at {path:?}"
    );
    assert_eq!(
        snip_output::encode::decode_png(&bytes).as_ref(),
        Some(expected)
    );
}

fn close_window(e: &Editor) {
    e.state.borrow_mut().close_asked(false);
}

#[test]
fn framed_save_during_pending_save_as_writes_to_b_and_leaves_a_untouched() {
    let dir = crate::fixtures::test_dir("frame-save-pending-b");
    let orig = dir.join("orig.png");
    let a = dir.join("A.png");
    let b = dir.join("B.png");
    std::fs::write(&orig, b"original unframed").unwrap();

    let e = software_editor(Some(orig.clone()));
    toggle_frame(&e);

    // Framed Save must never silently replace the unframed original.
    cancel_save_as(&e);
    assert_eq!(std::fs::read(&orig).unwrap(), b"original unframed");

    assert!(save_as_path(&e, &a, Saving::Wait));
    let a_bytes = std::fs::read(&a).unwrap();
    assert_png(&a, &e.state.borrow_mut().output_pixels().unwrap());
    assert_eq!(std::fs::read(&orig).unwrap(), b"original unframed");

    // Gate Save as B, add a light, then Save while B is still pending.
    let release = pending_save_as(&e, &b);
    add_light(&e, 0, 64);
    let final_pixels = e.state.borrow_mut().output_pixels().unwrap();
    assert!(e.state.borrow_mut().save_over_file(Saving::Background));

    release.send(()).unwrap();
    assert!(e.state.borrow_mut().finish_saves());

    assert_eq!(std::fs::read(&orig).unwrap(), b"original unframed");
    assert!(std::fs::read(&a).unwrap() == a_bytes, "A must not change");
    assert_png(&b, &final_pixels);
    assert_eq!(e.state.borrow().file.as_deref(), Some(b.as_path()));
    assert_eq!(e.title(), window_title(Some(&b)));
    assert!(!e.is_modified());

    drop(e);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn framed_a_then_unframed_b_then_frame_on_save_and_close_prompt_save_as() {
    let dir = crate::fixtures::test_dir("frame-save-a-b-toggle");
    let a = dir.join("A.png");
    let b = dir.join("B.png");
    let c = dir.join("C.png");

    let (e, a_bytes) = framed_editor_at(&a);

    // Frame off, save unframed B.
    toggle_frame(&e);
    assert!(save_as_path(&e, &b, Saving::Wait));
    let b_bytes = std::fs::read(&b).unwrap();
    assert!(a_bytes != b_bytes);
    assert!(std::fs::read(&a).unwrap() == a_bytes);

    // Add a light, turn Frame back on. Editor's file is B (unframed).
    add_light(&e, 0, 64);
    toggle_frame(&e);
    let final_pixels = e.state.borrow_mut().output_pixels().unwrap();
    assert_eq!(e.state.borrow().file.as_deref(), Some(b.as_path()));

    // More -> Save must prompt Save as, never overwrite A or unframed B.
    cancel_save_as(&e);
    assert!(std::fs::read(&a).unwrap() == a_bytes, "A must not change");
    assert!(std::fs::read(&b).unwrap() == b_bytes, "B must not change");
    assert_eq!(e.state.borrow().file.as_deref(), Some(b.as_path()));

    // Close question -> Save must also prompt Save as, not overwrite A or B.
    cancel_save_as_on_close(&e);
    assert!(std::fs::read(&a).unwrap() == a_bytes, "A must not change");
    assert!(std::fs::read(&b).unwrap() == b_bytes, "B must not change");

    // Accepting Save as C in the close question saves C and leaves A and B alone.
    close_window(&e);
    assert!(e.asking());
    e.state.borrow_mut().test_save_path = Some(c.clone());
    e.answer_question_for_tests(CloseChoice::Save);
    assert!(!e.is_open());
    assert!(std::fs::read(&a).unwrap() == a_bytes, "A must not change");
    assert!(std::fs::read(&b).unwrap() == b_bytes, "B must not change");
    assert_png(&c, &final_pixels);

    drop(e);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn framed_save_as_late_arrival_and_failure_keep_a_and_foreign_b_intact() {
    let dir = crate::fixtures::test_dir("frame-save-late-and-fail");
    let a = dir.join("A.png");
    let b = dir.join("B.png");
    let c = dir.join("C.png");
    let blocked_file = dir.join("blocked");
    std::fs::write(&blocked_file, b"not a dir").unwrap();
    let blocked_b = blocked_file.join("B.png");

    // Case 1: free name B arrives from another program while framed Save as B is pending,
    // and Save is pressed while B is still pending.
    let (e, a_bytes) = framed_editor_at(&a);

    let release = pending_save_as(&e, &b);
    std::fs::write(&b, b"foreign arrival").unwrap();
    add_light(&e, 0, 64);
    assert!(e.state.borrow_mut().save_over_file(Saving::Background));
    release.send(()).unwrap();
    assert!(!e.state.borrow_mut().finish_saves());

    assert!(std::fs::read(&a).unwrap() == a_bytes, "A must not change");
    assert_eq!(
        std::fs::read(&b).unwrap(),
        b"foreign arrival",
        "late arrival at B must not be replaced"
    );
    assert_eq!(e.state.borrow().file.as_deref(), Some(a.as_path()));
    assert!(e.state.borrow().failed_save);
    assert_eq!(e.toast().as_deref(), Some(SAVE_EXISTS));

    // Close question after the failed Save as must ask for Save as, not overwrite A.
    cancel_save_as_on_close(&e);
    assert!(std::fs::read(&a).unwrap() == a_bytes, "A must not change");
    assert_eq!(std::fs::read(&b).unwrap(), b"foreign arrival");
    drop(e);

    // Case 2: failed Save as to an unwritable path while pending, followed by Save,
    // retains A on failure and prompts Save as at close.
    let (e, a_bytes) = framed_editor_at(&a);

    let release = pending_save_as(&e, &blocked_b);
    add_light(&e, 0, 64);
    let final_pixels = e.state.borrow_mut().output_pixels().unwrap();
    assert!(e.state.borrow_mut().save_over_file(Saving::Background));
    release.send(()).unwrap();
    assert!(!e.state.borrow_mut().finish_saves());

    assert!(std::fs::read(&a).unwrap() == a_bytes, "A must not change");
    assert_eq!(e.state.borrow().file.as_deref(), Some(a.as_path()));
    assert_eq!(e.title(), window_title(Some(&a)));
    assert!(e.state.borrow().failed_save);

    cancel_save_as_on_close(&e);
    assert!(std::fs::read(&a).unwrap() == a_bytes, "A must not change");

    // Choosing C in Save as succeeds and leaves A untouched.
    assert!(save_as_path(&e, &c, Saving::Wait));
    assert!(std::fs::read(&a).unwrap() == a_bytes, "A must not change");
    assert_png(&c, &final_pixels);
    assert_eq!(e.state.borrow().file.as_deref(), Some(c.as_path()));

    drop(e);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn switching_frame_while_save_as_is_pending_respects_pending_destination() {
    let dir = crate::fixtures::test_dir("frame-save-switch-pending");
    let a = dir.join("A.png");
    let b = dir.join("B.png");

    // Subcase 1: framed A saved, Frame off, unframed Save as B pending, Frame on, Save.
    // Pending B is unframed so framed Save must prompt Save as and never overwrite A or B.
    let (e, a_bytes) = framed_editor_at(&a);

    toggle_frame(&e);
    let unframed_pixels = e.state.borrow_mut().output_pixels().unwrap();
    let release = pending_save_as(&e, &b);
    toggle_frame(&e);
    add_light(&e, 0, 64);
    cancel_save_as(&e);
    release.send(()).unwrap();
    assert!(e.state.borrow_mut().finish_saves());
    assert!(std::fs::read(&a).unwrap() == a_bytes, "A must not change");
    assert_png(&b, &unframed_pixels);
    assert_eq!(e.state.borrow().file.as_deref(), Some(b.as_path()));
    drop(e);

    // Subcase 2: framed A saved, framed Save as B pending, Frame off, edit, Save.
    // Unframed Save follows the newest pending Save as B, never older A.
    let b2 = dir.join("B2.png");
    let (e, a_bytes) = framed_editor_at(&a);

    let release = pending_save_as(&e, &b2);
    toggle_frame(&e);
    add_light(&e, 0, 64);
    let final_unframed = e.state.borrow_mut().output_pixels().unwrap();
    assert!(e.state.borrow_mut().save_over_file(Saving::Background));
    release.send(()).unwrap();
    assert!(e.state.borrow_mut().finish_saves());

    assert!(std::fs::read(&a).unwrap() == a_bytes, "A must not change");
    assert_png(&b2, &final_unframed);
    assert_eq!(e.state.borrow().file.as_deref(), Some(b2.as_path()));

    // Since B2 was now written unframed, turning Frame back on must prompt Save as.
    toggle_frame(&e);
    cancel_save_as(&e);
    assert!(std::fs::read(&a).unwrap() == a_bytes);
    assert_png(&b2, &final_unframed);
    drop(e);

    // Subcase 3: framed A saved, framed Save as B pending, edit while pending, close -> Save.
    // Closing finishes B first, asks, and Save overwrites B (not A).
    let b3 = dir.join("B3.png");
    let (e, a_bytes) = framed_editor_at(&a);

    let release = pending_save_as(&e, &b3);
    add_light(&e, 0, 64);
    let final_framed = e.state.borrow_mut().output_pixels().unwrap();
    e.state.borrow_mut().release_at_join = Some(release);
    close_window(&e);
    assert!(e.asking());
    e.answer_question_for_tests(CloseChoice::Save);
    assert!(!e.is_open());
    assert!(std::fs::read(&a).unwrap() == a_bytes, "A must not change");
    assert_png(&b3, &final_framed);

    drop(e);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn first_frame_destination_belongs_only_to_a_successful_framed_save() {
    let dir = crate::fixtures::test_dir("frame-save-eligibility");
    let orig = dir.join("orig.png");
    let a = dir.join("A.png");
    let b = dir.join("B.png");
    let blocked_file = dir.join("blocked");
    std::fs::write(&orig, b"original").unwrap();
    std::fs::write(&blocked_file, b"not a dir").unwrap();

    let e = software_editor(Some(orig.clone()));
    // Unframed original is eligible when Frame is off, never when Frame is on.
    assert_eq!(
        e.state.borrow().save_destination(Saving::Background),
        Some(orig.as_path())
    );
    toggle_frame(&e);
    assert_eq!(e.state.borrow().save_destination(Saving::Background), None);

    // Failed framed Save as leaves the unframed original ineligible for framed Save.
    assert!(!save_as_path(
        &e,
        &blocked_file.join("nope.png"),
        Saving::Wait
    ));
    assert_eq!(e.state.borrow().file.as_deref(), Some(orig.as_path()));
    assert!(!e.state.borrow().file_framed);
    assert_eq!(e.state.borrow().save_destination(Saving::Background), None);

    // Successful framed Save as makes A eligible for framed Save.
    assert!(save_as_path(&e, &a, Saving::Wait));
    assert_eq!(e.state.borrow().file.as_deref(), Some(a.as_path()));
    assert!(e.state.borrow().file_framed);
    assert_eq!(
        e.state.borrow().save_destination(Saving::Background),
        Some(a.as_path())
    );

    let a_bytes = std::fs::read(&a).unwrap();
    // A failed Save as cannot give up the current framed destination.
    assert!(!save_as_path(
        &e,
        &blocked_file.join("second.png"),
        Saving::Wait
    ));
    assert_eq!(
        e.state.borrow().save_destination(Saving::Background),
        Some(a.as_path())
    );
    assert_eq!(e.state.borrow().save_destination(Saving::Wait), None);
    let next = dir.join("next.png");
    assert!(save_as_path(&e, &next, Saving::Wait));
    assert_eq!(
        e.state.borrow().save_destination(Saving::Background),
        Some(next.as_path())
    );
    assert!(std::fs::read(&a).unwrap() == a_bytes);

    // Subsequent unframed Save as B clears framed eligibility.
    toggle_frame(&e);
    assert!(save_as_path(&e, &b, Saving::Wait));
    assert_eq!(e.state.borrow().file.as_deref(), Some(b.as_path()));
    assert!(!e.state.borrow().file_framed);
    toggle_frame(&e);
    assert_eq!(e.state.borrow().save_destination(Saving::Background), None);

    // Fail before queuing a newer export while another writer is still running.
    let b_bytes = std::fs::read(&b).unwrap();
    let release = pending_save_as(&e, &next);
    e.state.borrow_mut().fail_flatten = true;
    assert!(!save_as_path(&e, &b, Saving::Background));
    assert_eq!(e.state.borrow().save_destination(Saving::Background), None);
    release.send(()).unwrap();
    assert!(e.state.borrow_mut().finish_saves());
    assert_eq!(e.state.borrow().save_destination(Saving::Wait), None);
    assert!(std::fs::read(&a).unwrap() == a_bytes);
    assert!(std::fs::read(&b).unwrap() == b_bytes);
    assert_eq!(std::fs::read(&orig).unwrap(), b"original");

    drop(e);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn undo_and_redo_during_unframed_save_as_never_reactivate_framed_a() {
    let dir = crate::fixtures::test_dir("frame-save-history");
    let a = dir.join("A.png");
    let b = dir.join("B.png");
    let (e, a_bytes) = framed_editor_at(&a);
    toggle_frame(&e);
    let release = pending_save_as(&e, &b);
    assert!(e.state.borrow_mut().markup.doc.undo());
    assert!(e.state.borrow().markup.doc.frame().is_some());
    cancel_save_as(&e);
    assert!(e.state.borrow_mut().markup.doc.redo());
    add_light(&e, 0, 64);
    let pixels = e.state.borrow_mut().output_pixels().unwrap();
    assert!(e.state.borrow_mut().save_over_file(Saving::Background));
    release.send(()).unwrap();
    assert!(e.state.borrow_mut().finish_saves());
    assert!(std::fs::read(&a).unwrap() == a_bytes);
    assert_png(&b, &pixels);
    assert_eq!(e.title(), window_title(Some(&b)));

    toggle_frame(&e);
    cancel_save_as_on_close(&e);
    assert!(std::fs::read(&a).unwrap() == a_bytes);
    assert_png(&b, &pixels);
    drop(e);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn spotlight_pin_dispatches_finished_pixels_with_and_without_frame() {
    let e = software_editor(None);
    let ordinary = crate::app::dispatch_editor_pin(&e, |_, _, _| unreachable!());
    assert!(ordinary.is_some());
    add_light(&e, 0, 64);
    e.state
        .borrow_mut()
        .markup
        .doc
        .add(snip_draw::Object::Redaction(snip_draw::Redaction {
            rect: RectF {
                left: 10.0,
                top: 10.0,
                right: 11.0,
                bottom: 11.0,
            },
        }));
    for step in 0..4 {
        match step {
            1 => toggle_frame(&e),
            2 => assert!(e.state.borrow_mut().markup.doc.undo()),
            3 => assert!(e.state.borrow_mut().markup.doc.redo()),
            _ => {}
        }
        let mut job = None;
        let direct = crate::app::dispatch_editor_pin(&e, |input, shown, fitted| {
            assert!(!fitted);
            assert!(shown.width() > 0 && shown.height() > 0);
            job = Some((input, fitted));
        });
        assert!(direct.is_none());
        let (input, fitted) = job.expect("Pin must dispatch the prepared picture");
        let pixels = crate::app::framed_pin_pixels(input, fitted).unwrap();
        assert_eq!(pixels, e.state.borrow_mut().output_pixels().unwrap());
        if step % 2 == 0 {
            assert_eq!(pixels.pixel(10, 10), Some([0, 0, 0, 255]));
            assert_eq!(pixels.pixel(98, 40), Some([0, 0, 102, 255]));
        }
    }
}

#[test]
fn spotlight_pin_preparation_failure_reports_a_problem() {
    let e = software_editor(None);
    add_light(&e, 0, 64);
    e.state.borrow_mut().fail_flatten = true;
    assert!(crate::app::dispatch_editor_pin(&e, |_, _, _| unreachable!()).is_none());
    assert_eq!(e.toast().as_deref(), Some(PIN_FAILED.trim_end_matches('.')));
    assert!(matches!(
        e.state.borrow().toast.as_ref().unwrap().kind,
        ToastKind::Problem
    ));
}

#[test]
fn spotlight_pin_dispatch_fits_only_oversized_finished_pictures() {
    for h in [16_384, 16_385] {
        let mut picture = Bitmap::new(Size { w: 64, h });
        picture.bgra.fill(255);
        let e = editor_with_picture(Arc::new(picture), None);
        add_light(&e, 0, 64);
        let mut job = None;
        assert!(
            crate::app::dispatch_editor_pin(&e, |input, _, fitted| {
                job = Some((input, fitted));
            })
            .is_none()
        );
        let (input, fitted) = job.expect("Spotlight must reach the pin worker");
        assert_eq!(fitted, h > 16_384);
        let pixels = crate::app::framed_pin_pixels(input, fitted).unwrap();
        assert_eq!(pixels.size, Size { w: 64, h: 16_384 });
        assert_eq!(pixels.pixel(12, 12), Some([255; 4]));
        assert_eq!(pixels.pixel(12, 512), Some([102, 102, 102, 255]));
    }
}
