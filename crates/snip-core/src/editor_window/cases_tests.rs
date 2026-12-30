//! Focused headless edge-case tests for Frame and Spotlight in `editor_window`.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use super::*;
use snip_draw::frame::{Background, Frame};
use snip_draw::spotlight::{Light, Spotlight};
use snip_draw::{Object, Redaction};
use snip_geometry::frame::wallpaper::{Position, Wallpaper};
use snip_geometry::frame::{Ratio as Aspect, Shape as FrameShape};
use snip_output::ClipError;
use snip_render::{FrameItem, FrameSlider, SpotItem};
use snip_settings::frame::{Look, Style as FrameChoices};
use std::sync::atomic::AtomicBool;
use std::sync::{Mutex, mpsc};
use windows::Win32::UI::WindowsAndMessaging::{
    SendMessageW, WM_CLOSE, WM_DISPLAYCHANGE, WM_DPICHANGED, WM_SETTINGCHANGE, WM_THEMECHANGED,
};

fn rect(left: i32, top: i32, right: i32, bottom: i32) -> Rect {
    Rect {
        left,
        top,
        right,
        bottom,
    }
}

fn solid(w: u32, h: u32, bgra: [u8; 4]) -> Arc<Bitmap> {
    let mut b = Bitmap::new(Size { w, h });
    b.bgra.as_chunks_mut::<4>().0.fill(bgra);
    Arc::new(b)
}

fn two_tone(w: u32, h: u32, left_bgra: [u8; 4], right_bgra: [u8; 4]) -> Arc<Bitmap> {
    let mut b = Bitmap::new(Size { w, h });
    for y in 0..h {
        for x in 0..w {
            let i = ((y * w + x) * 4) as usize;
            let px = if x < w / 2 { left_bgra } else { right_bgra };
            b.bgra[i..i + 4].copy_from_slice(&px);
        }
    }
    Arc::new(b)
}

fn hidden_editor(picture: Arc<Bitmap>, file: Option<PathBuf>, auto_copy: bool) -> Editor {
    snip_win::set_dpi_awareness().unwrap();
    let e = Editor::open_with(
        picture,
        file,
        EditorOptions {
            show: false,
            auto_copy,
            animations: Some(false),
            pins: true,
            ..EditorOptions::default()
        },
    )
    .unwrap();
    e.state.borrow_mut().copy_hold = Duration::ZERO;
    e
}

fn enable_colour_frame(e: &Editor, rgb: [u8; 3], space: u8) {
    let mut s = e.state.borrow_mut();
    let style = FrameChoices {
        look: Look::Colour,
        colour: 5,
        custom: rgb,
        space,
        corners: 0,
        shadow: 0,
        ..FrameChoices::default()
    };
    let frame = Frame {
        shape: FrameShape {
            space,
            corners: 0,
            shadow: 0,
            ratio: Aspect::Auto,
        },
        background: Background::Colour(rgb),
    };
    assert!(s.markup.doc.set_frame(Some(frame)));
    s.frame_style = style;
    let now = Instant::now();
    let before = s.frame_before(now);
    s.frame_history(before, now);
}

fn set_spotlight(e: &Editor, lights: Vec<Rect>, dim: u8, blur: u8) {
    let mut s = e.state.borrow_mut();
    let spot = Spotlight {
        lights: lights
            .into_iter()
            .map(|r| Light {
                rect: r,
                part: None,
            })
            .collect(),
        dim,
        blur,
    };
    assert!(s.markup.doc.set_spotlight(spot, false));
    s.spot_history(true);
}

static COPY_MOCK_LOCK: Mutex<()> = Mutex::new(());
static BUSY_CLIP: AtomicBool = AtomicBool::new(false);
static CAPTURED_COPIES: Mutex<Vec<Arc<Bitmap>>> = Mutex::new(Vec::new());

fn mock_copy_image(input: SaveInput, _: ClipTicket, done: crate::app::CopyDone) {
    if BUSY_CLIP.load(Ordering::Acquire) {
        done(Err(ClipError::Busy));
        return;
    }
    let b = input.bitmap().unwrap();
    CAPTURED_COPIES.lock().unwrap().push(b);
    done(Ok(()));
}

fn take_captured_copies() -> Vec<Arc<Bitmap>> {
    std::mem::take(&mut *CAPTURED_COPIES.lock().unwrap())
}

#[test]
fn crop_then_frame_then_undo() {
    let pic = solid(240, 160, [20, 180, 40, 255]);
    let e = hidden_editor(pic, None, false);
    let crop = rect(40, 20, 160, 100); // 120 x 80

    {
        let mut s = e.state.borrow_mut();
        s.start_crop();
        s.crop = Some(crop);
        s.end_crop(true);
        assert_eq!(s.markup.doc.crop(), Some(crop));
        assert_eq!(s.output_size(), Size { w: 120, h: 80 });
    }

    enable_colour_frame(&e, [200, 10, 30], 20);
    {
        let mut s = e.state.borrow_mut();
        assert_eq!(s.output_size(), Size { w: 160, h: 120 });
        let out = s
            .frame_input(RowRead::Wait, None)
            .unwrap()
            .bitmap()
            .unwrap();
        assert_eq!(out.size, Size { w: 160, h: 120 });
        // Border is red (BGR: 30, 10, 200), centre is green (20, 180, 40).
        assert_eq!(out.pixel(2, 2), Some([30, 10, 200, 255]));
        assert_eq!(out.pixel(80, 60), Some([20, 180, 40, 255]));

        // First undo removes Frame, keeping Crop.
        s.history(true);
        assert!(s.markup.doc.frame().is_none());
        assert_eq!(s.markup.doc.crop(), Some(crop));
        assert_eq!(s.output_size(), Size { w: 120, h: 80 });

        // Second undo removes Crop.
        s.history(true);
        assert_eq!(s.markup.doc.crop(), None);
        assert_eq!(s.output_size(), Size { w: 240, h: 160 });

        // Redo restores Crop, then Frame.
        s.history(false);
        assert_eq!(s.markup.doc.crop(), Some(crop));
        assert!(s.markup.doc.frame().is_none());
        s.history(false);
        assert_eq!(s.markup.doc.crop(), Some(crop));
        assert!(s.markup.doc.frame().is_some());
        assert_eq!(s.output_size(), Size { w: 160, h: 120 });
    }
}

#[test]
fn frame_then_crop_and_undo() {
    // Left half blue, right half red so Match hue changes when cropped to the right half.
    let pic = two_tone(240, 160, [220, 10, 10, 255], [10, 10, 220, 255]);
    let e = hidden_editor(pic, None, false);

    {
        let mut s = e.state.borrow_mut();
        s.frame_item(FrameItem::Toggle, Point::default());
        assert!(s.markup.doc.frame().is_some());
        assert_eq!(s.output_size(), Size { w: 344, h: 264 });

        // Entering Crop hides the frame sheet and shows the full picture; cancelling keeps Frame.
        s.start_crop();
        assert!(s.sheet().is_none());
        assert_eq!(s.visible(), rect(0, 0, 240, 160));
        s.end_crop(false);
        assert!(s.sheet().is_some());
        assert_eq!(s.output_size(), Size { w: 344, h: 264 });

        // Applying a crop to the red right half re-wraps Frame around the cropped 100x80 region.
        let right_crop = rect(130, 40, 230, 120);
        s.start_crop();
        s.crop = Some(right_crop);
        s.end_crop(true);
        assert_eq!(s.markup.doc.crop(), Some(right_crop));
        assert_eq!(s.output_size(), Size { w: 204, h: 184 });
        s.check_preview();
        // Match hue on the cropped red half should be near red (0 deg).
        let hue = s.frame_panel().hue.unwrap();
        assert!(hue <= 50 || hue >= 3550, "expected red hue, got {hue}");
        let out = s
            .frame_input(RowRead::Wait, None)
            .unwrap()
            .bitmap()
            .unwrap();
        assert_eq!(out.size, Size { w: 204, h: 184 });
        assert_eq!(out.pixel(102, 92), Some([10, 10, 220, 255]));

        // Undo removes the crop while preserving Frame at full picture size.
        s.history(true);
        assert_eq!(s.markup.doc.crop(), None);
        assert!(s.markup.doc.frame().is_some());
        assert_eq!(s.output_size(), Size { w: 344, h: 264 });
    }
}

#[test]
fn change_frame_and_spotlight_during_slow_save() {
    let dir = crate::fixtures::test_dir("frame-spot-slow-save");
    let frame_path = dir.join("framed.png");
    let spot_path = dir.join("spot.png");

    // 1. Frame changed from Red to Blue while background save of Red is gated.
    let e = hidden_editor(solid(120, 80, [100, 100, 100, 255]), None, false);
    enable_colour_frame(&e, [220, 10, 10], 16);
    let (tx, rx) = mpsc::channel();
    e.save_slowly_for_tests(&frame_path, rx);

    // Change Frame to Blue while save is still waiting on the gate.
    {
        let mut s = e.state.borrow_mut();
        s.frame_value(FrameSlider::Red, 10);
        s.frame_value(FrameSlider::Blue, 220);
    }
    tx.send(()).unwrap();
    e.join_writer_for_tests();
    e.state.borrow_mut().read_answers(true);

    let saved = snip_output::open_picture(&frame_path).unwrap();
    assert_eq!(saved.size, Size { w: 152, h: 112 });
    // Written file must contain the original Red border, NOT the later Blue border.
    assert_eq!(saved.pixel(2, 2), Some([10, 10, 220, 255]));
    {
        let mut s = e.state.borrow_mut();
        assert!(s.markup.doc.is_modified());
        assert_eq!(
            s.save_destination(Saving::Background),
            Some(frame_path.as_path())
        );
        // Undo returns to the saved Red frame, which is clean.
        assert!(s.markup.doc.undo());
        assert!(!s.markup.doc.is_modified());
    }

    // 2. Spotlight light changed from left to right while background save of left light is gated.
    let e2 = hidden_editor(solid(120, 80, [100, 100, 100, 255]), None, false);
    set_spotlight(&e2, vec![rect(0, 0, 40, 80)], 60, 0);
    let (tx2, rx2) = mpsc::channel();
    e2.save_slowly_for_tests(&spot_path, rx2);

    set_spotlight(&e2, vec![rect(80, 0, 120, 80)], 60, 0);
    tx2.send(()).unwrap();
    e2.join_writer_for_tests();
    e2.state.borrow_mut().read_answers(true);

    let saved2 = snip_output::open_picture(&spot_path).unwrap();
    assert_eq!(saved2.pixel(10, 40), Some([100, 100, 100, 255]));
    assert_eq!(saved2.pixel(100, 40), Some([40, 40, 40, 255]));
    assert!(e2.state.borrow().markup.doc.is_modified());

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn busy_clipboard_with_frame_and_spotlight() {
    let _guard = COPY_MOCK_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let e = hidden_editor(solid(120, 80, [100, 150, 200, 255]), None, true);
    e.state.borrow_mut().copy_image = mock_copy_image;
    take_captured_copies();

    enable_colour_frame(&e, [10, 200, 30], 12);
    set_spotlight(&e, vec![rect(20, 20, 80, 60)], 60, 0);

    // Simulate busy clipboard during manual Copy.
    BUSY_CLIP.store(true, Ordering::Release);
    {
        let mut s = e.state.borrow_mut();
        s.copy_by_hand(false);
        s.row_copies.finish();
        s.read_answers(true);
    }
    assert_eq!(
        e.toast().as_deref(),
        Some(COPY_FAILED.trim_end_matches('.'))
    );
    assert!(e.state.borrow().markup.doc.frame().is_some());
    assert!(e.state.borrow().markup.doc.spotlight().is_some());

    // Once clipboard is free again, retry succeeds with framed + spotlighted pixels.
    BUSY_CLIP.store(false, Ordering::Release);
    {
        let mut s = e.state.borrow_mut();
        s.copy_by_hand(false);
        s.row_copies.finish();
        s.read_answers(true);
    }
    let copies = take_captured_copies();
    assert!(!copies.is_empty());
    let copied = copies.last().unwrap();
    assert_eq!(copied.size, Size { w: 144, h: 104 });
    // Frame border is green (BGR: 30, 200, 10).
    assert_eq!(copied.pixel(2, 2), Some([30, 200, 10, 255]));
    // Inside Spotlight light is bright; outside light inside picture is dimmed.
    assert_eq!(copied.pixel(12 + 40, 12 + 40), Some([100, 150, 200, 255]));
    assert_eq!(copied.pixel(12 + 5, 12 + 5), Some([40, 60, 80, 255]));
}

#[test]
fn full_disk_stand_in_with_frame_and_spotlight() {
    let e = hidden_editor(
        solid(120, 80, [100, 120, 140, 255]),
        Some(PathBuf::from("original.png")),
        false,
    );
    enable_colour_frame(&e, [40, 80, 160], 16);
    set_spotlight(&e, vec![rect(10, 10, 50, 50)], 60, 0);

    // Inject a stand-in DiskFull outcome (never filling any real drive).
    {
        let mut s = e.state.borrow_mut();
        let rev = s.markup.doc.revision();
        s.saves_out = 1;
        s.answers.saves.lock().unwrap().push((
            SaveRevision {
                drawing: rev,
                original: false,
                framed: true,
            },
            SaveOutcome::NeedsOtherFolder {
                stage: snip_output::SaveStage::Write,
                kind: snip_win::SaveFailure::DiskFull,
                reason: "stand-in disk full".into(),
                code: None,
            },
            Instant::now(),
        ));
        s.answers.pending.store(true, Ordering::Release);
        s.read_answers(true);
        assert!(s.failed_save);
        assert!(s.markup.doc.is_modified());
        assert_eq!(s.save_destination(Saving::Background), None);
        assert_eq!(s.save_destination(Saving::Wait), None);
        assert_eq!(
            s.toast.as_ref().map(|t| t.text.as_ref()),
            Some(SAVE_FAILED.trim_end_matches('.'))
        );

        // Save after a failed framed write must ask for a new destination (Save as),
        // never silently overwrite `original.png`.
        s.fail_flatten = true;
        s.test_picker_cancelled = Some(false);
        assert!(!s.save_over_file(Saving::Background));
        assert_eq!(s.test_picker_cancelled, Some(true));
    }

    // Closing prompts to save and stays open when cancelled.
    let hwnd = e.state.borrow().hwnd;
    // SAFETY: sending WM_CLOSE to our own hidden test window on its thread.
    unsafe { SendMessageW(hwnd, WM_CLOSE, Some(WPARAM(0)), Some(LPARAM(0))) };
    assert!(e.is_open() && e.asking());
}

#[test]
fn slideshow_changing_keeps_frozen_wallpaper_across_edits_and_outputs() {
    let e = hidden_editor(solid(100, 60, [255, 255, 255, 255]), None, false);
    let monitor = rect(0, 0, 64, 64);
    let slide_one = Arc::new(
        Wallpaper::new(
            monitor,
            monitor,
            Position::Fill,
            [0, 0, 0],
            Some(Bitmap {
                size: Size { w: 4, h: 4 },
                bgra: [210, 40, 20, 255].repeat(16),
            }),
        )
        .unwrap(),
    );
    {
        let mut s = e.state.borrow_mut();
        s.frame_style = FrameChoices {
            look: Look::Wallpaper,
            blur: 0,
            space: 16,
            corners: 0,
            shadow: 0,
            ..FrameChoices::default()
        };
        let frame = Frame {
            shape: FrameShape {
                space: 16,
                corners: 0,
                shadow: 0,
                ratio: Aspect::Auto,
            },
            background: Background::Wallpaper {
                image: Arc::clone(&slide_one),
                blur: 0,
            },
        };
        assert!(s.markup.doc.set_frame(Some(frame)));

        // Adjusting Blur, Space, Corners, Ratio reuses the exact frozen slide 1 Arc<Wallpaper>.
        s.frame_value(FrameSlider::Blur, 35);
        s.frame_value(FrameSlider::Space, 24);
        s.frame_item(FrameItem::Ratio(2), Point::default());
        let Background::Wallpaper { image, blur } = &s.markup.doc.frame().unwrap().background
        else {
            panic!("expected Wallpaper background");
        };
        assert!(Arc::ptr_eq(image, &slide_one));
        assert_eq!(*blur, 35);

        // Output renders slide 1 pixels; undo/redo keep the same frozen Arc without reloading.
        let out = s
            .frame_input(RowRead::Wait, None)
            .unwrap()
            .bitmap()
            .unwrap();
        assert_eq!(out.pixel(2, 2), Some([210, 40, 20, 255]));
        s.history(true);
        assert!(s.markup.doc.frame().is_none());
        s.history(false);
        let Background::Wallpaper { image: after, .. } = &s.markup.doc.frame().unwrap().background
        else {
            panic!("expected Wallpaper after redo");
        };
        assert!(Arc::ptr_eq(after, &slide_one));
    }
}

#[test]
fn monitor_unplugged_display_change_keeps_frozen_wallpaper() {
    let e = hidden_editor(solid(100, 60, [255, 255, 255, 255]), None, false);
    let monitor = rect(1920, 0, 2020, 100);
    let frozen =
        Arc::new(Wallpaper::new(monitor, monitor, Position::Fill, [20, 90, 180], None).unwrap());
    {
        let mut s = e.state.borrow_mut();
        s.frame_style = FrameChoices {
            look: Look::Wallpaper,
            blur: 0,
            space: 12,
            corners: 0,
            shadow: 0,
            ..FrameChoices::default()
        };
        assert!(s.markup.doc.set_frame(Some(Frame {
            shape: FrameShape {
                space: 12,
                corners: 0,
                shadow: 0,
                ratio: Aspect::Auto,
            },
            background: Background::Wallpaper {
                image: Arc::clone(&frozen),
                blur: 0,
            },
        })));
    }
    let hwnd = e.state.borrow().hwnd;
    // SAFETY: sending WM_DISPLAYCHANGE to our own hidden test window on its thread.
    unsafe { SendMessageW(hwnd, WM_DISPLAYCHANGE, Some(WPARAM(32)), Some(LPARAM(0))) };
    let mut s = e.state.borrow_mut();
    let Background::Wallpaper { image, .. } = &s.markup.doc.frame().unwrap().background else {
        panic!("wallpaper lost on display change");
    };
    assert!(Arc::ptr_eq(image, &frozen));
    let out = s
        .frame_input(RowRead::Wait, None)
        .unwrap()
        .bitmap()
        .unwrap();
    assert_eq!(out.pixel(2, 2), Some([180, 90, 20, 255]));
}

#[test]
fn theme_change_updates_frame_and_spotlight_editor() {
    let e = hidden_editor(solid(160, 120, [100, 100, 100, 255]), None, false);
    {
        let mut s = e.state.borrow_mut();
        assert!(s.markup.doc.set_frame(Some(Frame {
            shape: FrameShape::default(),
            background: Background::None,
        })));
        s.frame_style.look = Look::None;
        s.toggle_spot();
    }
    set_spotlight(&e, vec![rect(20, 20, 80, 80)], 60, 20);
    let dark_before = e.state.borrow().dark;

    // Flip theme away from Windows' theme, read back, then deliver Windows' Dark/Light
    // theme notification (`WM_SETTINGCHANGE` with `"ImmersiveColorSet"`) and `WM_THEMECHANGED`:
    // the window must restore the system theme, repaint, and keep Frame + Spotlight intact.
    {
        let mut s = e.state.borrow_mut();
        s.dark = !dark_before;
        s.whole = true;
    }
    let frame_flipped = e.read_back().unwrap();
    let hwnd = e.state.borrow().hwnd;
    let area: Vec<u16> = "ImmersiveColorSet\0".encode_utf16().collect();
    // SAFETY: sending theme change messages to our own hidden test window; `area` outlives the call.
    unsafe {
        SendMessageW(
            hwnd,
            WM_SETTINGCHANGE,
            Some(WPARAM(0)),
            Some(LPARAM(area.as_ptr() as isize)),
        );
        SendMessageW(hwnd, WM_THEMECHANGED, Some(WPARAM(0)), Some(LPARAM(0)));
    }
    let frame_after = e.read_back().unwrap();
    assert_eq!(frame_flipped.size, frame_after.size);
    assert_ne!(
        frame_flipped.bgra, frame_after.bgra,
        "theme change must repaint the editor for the restored theme"
    );
    let s = e.state.borrow();
    assert_eq!(s.dark, dark_before);
    assert!(s.markup.doc.frame().is_some());
    assert!(s.markup.doc.spotlight().is_some());
}

#[test]
fn spotlight_four_lights_edge_repeat_and_clear_in_editor() {
    let e = hidden_editor(solid(200, 120, [100, 150, 200, 255]), None, false);
    let win_pt = |s: &State, x: f32, y: f32| {
        let p = s.view().point(PointF { x, y });
        Point {
            x: p.x.floor() as i32,
            y: p.y.floor() as i32,
        }
    };
    let mut s = e.state.borrow_mut();
    s.toggle_spot();
    assert!(s.spotting());

    let drag_light = |s: &mut State, a: (f32, f32), b: (f32, f32), shift: bool| {
        let p0 = win_pt(s, a.0, a.1);
        let p1 = win_pt(s, b.0, b.1);
        assert!(s.spot_down(p0, shift));
        s.spot_move(Some(p1));
        s.spot_up(p1, shift);
    };

    // Add 4 lights with Shift (including lights touching top-left and bottom-right edges).
    drag_light(&mut s, (0., 0.), (30., 30.), true);
    drag_light(&mut s, (40., 10.), (80., 50.), true);
    drag_light(&mut s, (90., 20.), (130., 60.), true);
    drag_light(&mut s, (150., 70.), (199., 119.), true);

    let lights = s.markup.doc.spotlight().unwrap().lights.clone();
    assert_eq!(lights.len(), 3, "fourth light must replace the oldest");
    assert!(
        lights[0].rect.left >= 35,
        "first edge light must be evicted"
    );

    // Clicking inside a free light without Shift removes that light.
    let mid = win_pt(
        &s,
        (lights[1].rect.left + lights[1].rect.right) as f32 * 0.5,
        (lights[1].rect.top + lights[1].rect.bottom) as f32 * 0.5,
    );
    assert!(s.spot_down(mid, false));
    s.spot_up(mid, false);
    assert_eq!(s.markup.doc.spotlight().unwrap().lights.len(), 2);

    // Clear removes all remaining lights; Undo restores them.
    s.spot_item(SpotItem::Clear, Point::default());
    assert!(s.markup.doc.spotlight().is_none());
    s.history(true);
    assert_eq!(s.markup.doc.spotlight().unwrap().lights.len(), 2);
}

#[test]
fn spotlight_scan_text_reads_dimmed_words_and_redacts_black_box_under_light() {
    let pic = solid(200, 100, [200, 180, 160, 255]);
    let e = hidden_editor(Arc::clone(&pic), None, false);
    // Light covers the right half; left half is dimmed. Black box sits inside the light.
    set_spotlight(&e, vec![rect(100, 0, 200, 100)], 60, 50);
    let redaction = rect(120, 20, 180, 70);
    e.state
        .borrow_mut()
        .markup
        .doc
        .add(Object::Redaction(Redaction {
            rect: RectF::from(redaction),
        }));

    // Output flattens black box on top of the bright light (never revealed).
    let out = e.state.borrow_mut().output_pixels().unwrap();
    assert_eq!(out.pixel(150, 45), Some([0, 0, 0, 255]));
    assert_eq!(out.pixel(105, 10), Some([200, 180, 160, 255]));
    assert_eq!(out.pixel(20, 20), Some([80, 72, 64, 255]));

    // Scan text reads the original un-dimmed picture (so dimmed words stay readable),
    // while covered words under the black box are still marked redacted by Document objects.
    let s = e.state.borrow();
    assert!(Arc::ptr_eq(&s.picture, &pic));
    let job = snip_ocr::Job {
        token: 1,
        picture: Arc::clone(&s.picture),
        crop: s.markup.doc.crop(),
        opened_picture: s.text.opened_picture,
        qr: false,
    };
    let scan_input = job.part().unwrap();
    // Dimmed region in output is still full brightness in OCR input.
    assert_eq!(scan_input.pixel(20, 20), Some([200, 180, 160, 255]));
}

#[test]
fn all_outputs_for_frame_and_spotlight() {
    let _guard = COPY_MOCK_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = crate::fixtures::test_dir("frame-spot-all-outputs");
    let base = solid(160, 100, [100, 150, 200, 255]);

    for (tag, use_frame, use_spot) in [
        ("frame-only", true, false),
        ("spot-only", false, true),
        ("frame-and-spot", true, true),
    ] {
        let e = hidden_editor(
            Arc::clone(&base),
            Some(dir.join(format!("{tag}-orig.png"))),
            true,
        );
        e.state.borrow_mut().copy_image = mock_copy_image;
        BUSY_CLIP.store(false, Ordering::Release);
        take_captured_copies();

        if use_frame {
            enable_colour_frame(&e, [240, 30, 50], 16);
        }
        if use_spot {
            set_spotlight(&e, vec![rect(40, 20, 120, 80)], 60, 0);
        }

        let expected_size = if use_frame {
            Size { w: 192, h: 132 }
        } else {
            Size { w: 160, h: 100 }
        };
        let check_pixels = |b: &Bitmap, label: &str| {
            assert_eq!(b.size, expected_size, "{tag} {label} size");
            let off = if use_frame { 16 } else { 0 };
            if use_frame {
                assert_eq!(
                    b.pixel(2, 2),
                    Some([50, 30, 240, 255]),
                    "{tag} {label} border"
                );
            }
            if use_spot {
                assert_eq!(
                    b.pixel(off + 80, off + 50),
                    Some([100, 150, 200, 255]),
                    "{tag} {label} lit"
                );
                assert_eq!(
                    b.pixel(off + 5, off + 5),
                    Some([40, 60, 80, 255]),
                    "{tag} {label} dim"
                );
            } else {
                assert_eq!(
                    b.pixel(off + 5, off + 5),
                    Some([100, 150, 200, 255]),
                    "{tag} {label} unlit"
                );
            }
        };

        // 1. Manual Copy (clipboard image).
        {
            let mut s = e.state.borrow_mut();
            s.copy_by_hand(false);
            s.row_copies.finish();
            s.read_answers(true);
        }
        let copies = take_captured_copies();
        assert!(!copies.is_empty(), "{tag} manual copy delivered");
        check_pixels(copies.last().unwrap(), "copy");

        // 2. PNG file copy payload.
        let png_input = e.state.borrow_mut().copy_input(None).unwrap();
        let png_bytes = snip_output::encode_png(&png_input.bitmap().unwrap());
        let decoded_png = snip_output::open_picture_bytes(&png_bytes).unwrap();
        check_pixels(&decoded_png, "png-copy");

        // 3. First Save of a framed opened file offers Save as instead of overwriting original.
        if use_frame {
            let mut s = e.state.borrow_mut();
            s.test_picker_cancelled = Some(false);
            assert!(!s.save_over_file(Saving::Wait));
            assert_eq!(s.test_picker_cancelled, Some(true));
            s.test_picker_cancelled = None;
        }

        // 4. Save As to PNG and JPG.
        let out_png = dir.join(format!("{tag}.png"));
        let out_jpg = dir.join(format!("{tag}.jpg"));
        assert!(
            e.state
                .borrow_mut()
                .save_to(out_png.clone(), ImageFormat::Png, Saving::Wait)
        );
        let saved_png = snip_output::open_picture(&out_png).unwrap();
        check_pixels(&saved_png, "save-png");
        assert!(
            e.state
                .borrow_mut()
                .save_to(out_jpg.clone(), ImageFormat::Jpg, Saving::Wait)
        );
        let saved_jpg = snip_output::open_picture(&out_jpg).unwrap();
        assert_eq!(saved_jpg.size, expected_size, "{tag} save-jpg size");

        // 5. Pin source.
        let pin = e.pin_source().unwrap();
        let pin_pixels = pin.framed.unwrap().bitmap().unwrap();
        check_pixels(&pin_pixels, "pin_source");

        // 6. Share request and snapshot carry the saved picture's own name (as PNG) and exact pixels.
        e.state.borrow_mut().request_share();
        assert!(e.take_requests().contains(&EditorRequest::Share));
        let share_data = dir.join(format!("{tag}-share"));
        std::fs::create_dir_all(&share_data).unwrap();
        let rev = e.state.borrow().markup.doc.revision();
        let input = e.state.borrow_mut().save_input(rev, false).unwrap();
        let name = e.transfer_name();
        assert_eq!(name.as_deref(), Some(format!("{tag}.jpg").as_str()));
        let (send, received) = mpsc::channel();
        let (woke, wake) = mpsc::channel();
        let job = crate::sharing::picture_with(
            &share_data,
            name,
            move |_| input.bitmap(),
            Arc::new(move || {
                let _ = woke.send(());
            }),
            move |copy| {
                let _ = send.send(copy);
                Err(snip_win::WinError::new(
                    snip_win::share::FAILED,
                    windows::Win32::Foundation::E_FAIL.0,
                ))
            },
        )
        .unwrap();
        wake.recv_timeout(Duration::from_secs(5)).unwrap();
        drop(job);
        let shared = received.try_recv().unwrap();
        assert_eq!(
            shared.path().file_name().and_then(|n| n.to_str()),
            Some(format!("{tag}.png").as_str()),
            "{tag} share file name must match the saved picture stem"
        );
        let share_pixels = snip_output::open_picture(shared.path()).unwrap();
        check_pixels(&share_pixels, "share");
        drop(shared);
    }

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn match_frame_with_spotlight_preview_hue_matches_output() {
    // Left half has a soft red tint (chroma = 15, above threshold 8); right half is neutral grey.
    // Spotlight dims the left half by 60% (chroma drops to 6 <= 8), lighting only the neutral right half.
    let pic = two_tone(200, 100, [100, 100, 115, 255], [140, 140, 140, 255]);
    let e = hidden_editor(pic, None, false);
    set_spotlight(&e, vec![rect(100, 0, 200, 100)], 60, 0);

    let mut s = e.state.borrow_mut();
    s.frame_item(FrameItem::Toggle, Point::default());
    s.check_preview();

    let preview_hue = s.frame_panel().hue;
    let flat = s.flattened().unwrap();
    let sheet = s.sheet().unwrap();
    let output_hue = snip_render::frame::preview::hue(
        &s.markup.doc,
        sheet,
        snip_render::frame::Picture::Finished(&flat),
    )
    .map(|h| (10. * h).round() as u16);

    assert_eq!(
        preview_hue, output_hue,
        "editor preview Match hue ({preview_hue:?}) must match exported output hue ({output_hue:?}) when Spotlight is active"
    );
}

#[test]
fn a_new_scale_gives_back_the_room_of_the_open_frame_panel() {
    let e = hidden_editor(solid(200, 120, [100, 150, 200, 255]), None, false);
    let hwnd = {
        let mut s = e.state.borrow_mut();
        s.scale = 100;
        s.client = Size { w: 1000, h: 600 };
        s.relayout();
        s.frame_item(FrameItem::Toggle, Point::default());
        let panel = s.frame_panel();
        s.toggle_flyout(FlyoutKind::Frame(panel));
        s.place_frame_panel();
        assert!(s.frame_area().right < s.canvas().right);
        s.hwnd
    };
    // A rectangle on no screen: the window keeps its size, so no WM_SIZE lays it out.
    let place = windows::Win32::Foundation::RECT {
        left: -1_000_000,
        top: -1_000_000,
        right: -999_000,
        bottom: -999_400,
    };
    // SAFETY: sent to our own hidden test window on its thread; `place` outlives the call.
    unsafe {
        SendMessageW(
            hwnd,
            WM_DPICHANGED,
            Some(WPARAM(216 | (216 << 16))),
            Some(LPARAM(&raw const place as isize)),
        );
    }
    let s = e.state.borrow();
    assert_eq!(s.scale, 225);
    assert!(s.markup.flyout.is_none());
    assert_eq!(s.frame_area(), s.canvas());
}

/// The crop tool shows the whole picture again: a filter outside the crop applied before
/// must look as without that crop, also once the crop is pulled out over it.
#[test]
fn filters_outside_the_old_crop_show_while_cropping_again() {
    for look in [snip_draw::BlurLook::Pixelate, snip_draw::BlurLook::Blur] {
        let mut pic = Bitmap::new(Size { w: 1200, h: 800 });
        for (i, p) in pic.bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let v = 120 + (i * 37 % 60) as u8;
            *p = [v, v, v, 255];
        }
        let e = hidden_editor(Arc::new(pic), None, false);
        // One outside the crop, one across its edge.
        for r in [rect(100, 100, 300, 200), rect(400, 350, 600, 450)] {
            let blur = snip_draw::Blur {
                rect: r.into(),
                look,
                strength: 6,
            };
            e.state.borrow_mut().markup.doc.add(Object::Blur(blur));
        }
        let see = || {
            e.state.borrow_mut().whole = true;
            let shot = e.read_back().unwrap();
            let s = e.state.borrow();
            [(200., 150.), (450., 400.), (550., 400.)].map(|(x, y)| {
                let q = s.view().point(PointF { x, y });
                shot.pixel(q.x as u32, q.y as u32).unwrap()[0]
            })
        };
        e.state.borrow_mut().start_crop();
        let plain = see();
        {
            let mut s = e.state.borrow_mut();
            s.crop = Some(rect(500, 300, 900, 600));
            s.end_crop(true);
            assert_eq!(s.markup.doc.crop(), Some(rect(500, 300, 900, 600)));
            s.start_crop();
        }
        for crop in [rect(500, 300, 900, 600), rect(50, 50, 900, 600)] {
            e.state.borrow_mut().crop = Some(crop);
            let points = [(200, 150), (450, 400), (550, 400)];
            for ((v, was), (x, y)) in see().into_iter().zip(plain).zip(points) {
                // The dim outside the crop leaves about half.
                assert!(v > 40, "{look:?} at {x},{y} black: {v}");
                if crop.contains(Point { x, y }) {
                    assert!(v.abs_diff(was) <= 6, "{look:?} at {x},{y}: {v}, was {was}");
                }
            }
        }
    }
}

#[test]
fn a_mosaic_beside_a_black_box_shows_as_it_is_copied() {
    let mut pic = Bitmap::new(Size { w: 400, h: 260 });
    for (i, p) in pic.bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let v = 120 + (i * 37 % 60) as u8;
        *p = [v, v, v, 255];
    }
    let e = hidden_editor(Arc::new(pic), None, false);
    {
        let mut s = e.state.borrow_mut();
        s.markup.doc.add(Object::Blur(snip_draw::Blur {
            rect: rect(140, 100, 260, 160).into(),
            look: snip_draw::BlurLook::Pixelate,
            strength: 6,
        }));
        s.markup.doc.add(Object::Redaction(Redaction {
            rect: rect(50, 100, 110, 160).into(),
        }));
    }
    let at = |x: f32| PointF { x, y: 130. };
    for zoom in [0.25, 0.5, 0.75, 1.] {
        e.state.borrow_mut().zoom_slider_to(zoom);
        let shot = e.read_back().unwrap();
        let mut s = e.state.borrow_mut();
        let copy = s.output_pixels().unwrap();
        for (x, black) in [(200., false), (80., true)] {
            let on_screen = s.view().point(at(x));
            let seen = shot.pixel(on_screen.x as u32, on_screen.y as u32).unwrap()[0];
            let copied = copy.pixel(x as u32, 130).unwrap()[0];
            assert_eq!(copied == 0, black);
            assert!(
                seen.abs_diff(copied) <= 12,
                "{zoom}: {seen}, copied {copied}"
            );
        }
    }
}
