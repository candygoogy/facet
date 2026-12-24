//! The editor window. Pictures are made up (a gradient), never a capture.
//!
//! The tests that are not ignored drive a window that is never shown, with messages sent
//! straight to it: nothing appears on the screen, the mouse is never captured and the
//! clipboard is never touched. The ignored ones show the window and use the clipboard; they
//! run when the user is away.

// A test program: unwrapping is how it reports failure.
#![allow(clippy::unwrap_used)]

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use snip_core::{Editor, EditorOptions, EditorRequest, MAX_ZOOM};
use snip_draw::Object;
use snip_geometry::{Bitmap, Point, PointF, Rect, Size};
use snip_render::{ControlId, FlyoutKind};
use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_CAPTION_BUTTON_BOUNDS, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::ClientToScreen;
use windows::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture;
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, EnumWindows, GW_OWNER, GetWindow, GetWindowRect, HTCLOSE, IsWindowVisible,
    MSG, PM_REMOVE, PeekMessageW, PostMessageW, SendMessageW, TranslateMessage, WM_CAPTURECHANGED,
    WM_CLOSE, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCHITTEST,
    WM_RBUTTONUP,
};
use windows::core::BOOL;

/// A picture with a different colour in every pixel.
fn pattern(w: u32, h: u32) -> Arc<Bitmap> {
    let mut b = Bitmap::new(Size { w, h });
    for y in 0..h {
        for x in 0..w {
            let at = ((y * w + x) * 4) as usize;
            b.bgra[at..at + 4].copy_from_slice(&[(x % 256) as u8, (y % 256) as u8, 0x60, 0xff]);
        }
    }
    Arc::new(b)
}

fn hidden(picture: Arc<Bitmap>) -> Editor {
    snip_win::set_dpi_awareness().unwrap();
    Editor::open_with(
        picture,
        None,
        EditorOptions {
            show: false,
            auto_copy: false,
            ..EditorOptions::default()
        },
    )
    .unwrap()
}

fn shown(picture: Arc<Bitmap>, auto_copy: bool) -> Editor {
    snip_win::set_dpi_awareness().unwrap();
    Editor::open_with(
        picture,
        None,
        EditorOptions {
            auto_copy,
            ..EditorOptions::default()
        },
    )
    .unwrap()
}

fn hwnd(e: &Editor) -> HWND {
    HWND(e.hwnd() as *mut core::ffi::c_void)
}

fn lparam(p: Point) -> LPARAM {
    LPARAM((((p.y as u16 as u32) << 16) | (p.x as u16 as u32)) as isize)
}

fn send(e: &Editor, msg: u32, wp: usize, p: Point) {
    // SAFETY: a message to our own window, on its thread.
    unsafe { SendMessageW(hwnd(e), msg, Some(WPARAM(wp)), Some(lparam(p))) };
}

fn centre(r: Rect) -> Point {
    Point {
        x: (r.left + r.right) / 2,
        y: (r.top + r.bottom) / 2,
    }
}

/// A click on command-row or flyout button `id`.
fn click(e: &Editor, id: ControlId) {
    let p = centre(e.control_rect(id).unwrap());
    send(e, WM_LBUTTONDOWN, 1, p);
    send(e, WM_LBUTTONUP, 0, p);
}

/// The window point over picture point `x`, `y`.
fn on_picture(e: &Editor, x: f32, y: f32) -> Point {
    e.window_point(PointF { x, y }).unwrap()
}

/// A drag of the main button through `points`.
fn drag(e: &Editor, points: &[Point]) {
    let (Some(first), Some(last)) = (points.first(), points.last()) else {
        return;
    };
    send(e, WM_LBUTTONDOWN, 1, *first);
    for p in points {
        send(e, WM_MOUSEMOVE, 1, *p);
    }
    send(e, WM_LBUTTONUP, 0, *last);
}

/// Runs this thread's messages for up to `limit`, until `done` is true.
fn pump_until(limit: Duration, mut done: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + limit;
    while Instant::now() < end {
        let mut msg = MSG::default();
        // SAFETY: `msg` is a live local; messages of this thread only.
        while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
            // SAFETY: `msg` came from PeekMessageW.
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        if done() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    done()
}

// ---------- Never shown ----------

#[test]
fn opens_fitted_with_the_picture_untitled() {
    let picture = pattern(400, 300);
    let e = hidden(Arc::clone(&picture));
    // 400 x 300 fits the 800 x 500 DIP window at 100 % or more: never enlarged.
    assert_eq!(e.zoom(), 1.0);
    assert_eq!(e.title(), "Untitled - Facet");
    assert!(!e.is_modified());
    assert!(e.is_open());
    // The picture is on screen, pixel for pixel.
    let frame = e.read_back().unwrap();
    for (x, y) in [(0.5, 0.5), (200.5, 150.5), (399.5, 299.5)] {
        let w = on_picture(&e, x, y);
        assert_eq!(
            frame.pixel(w.x as u32, w.y as u32),
            picture.pixel(x as u32, y as u32),
            "picture pixel {x},{y} at window {w:?}"
        );
    }
}

/// The command row has Scan text only with `[text] enabled`; opening a
/// window with it runs no recognition.
#[test]
fn scan_text_shows_only_with_text_enabled() {
    let calls = snip_ocr::calls();
    let off = hidden(pattern(400, 300));
    assert_eq!(off.control_rect(ControlId::ScanText), None);
    snip_win::set_dpi_awareness().unwrap();
    let on = Editor::open_with(
        pattern(400, 300),
        None,
        EditorOptions {
            show: false,
            auto_copy: false,
            text: true,
            ..EditorOptions::default()
        },
    )
    .unwrap();
    assert!(on.control_rect(ControlId::ScanText).is_some());
    assert_eq!(snip_ocr::calls(), calls);
}

/// "Mark up" while the capture's auto-save still runs opens the editor at
/// once, untitled; the file's name comes when the save ends.
#[test]
fn a_file_saved_after_opening_names_an_untitled_editor() {
    let e = hidden(pattern(400, 300));
    let file = PathBuf::from(r"D:\shots\Screenshot 2026-11-26 101500.png");
    e.file_saved(file);
    assert_eq!(e.title(), "Screenshot 2026-11-26 101500.png - Facet");
    assert!(!e.is_modified());
    // More now offers Save, over that file.
    click(&e, ControlId::More);
    assert_eq!(
        e.flyout(),
        Some(FlyoutKind::More {
            save: true,
            pin: true
        })
    );
    // An editor that already has a file (the user saved it elsewhere first) keeps it.
    e.file_saved(PathBuf::from(r"D:\other\later.png"));
    assert_eq!(e.title(), "Screenshot 2026-11-26 101500.png - Facet");
}

/// "Settings" in More asks Core for the Settings window, as Snipping Tool's "…" menu has it.
#[test]
fn more_menu_opens_settings() {
    let e = hidden(pattern(400, 300));
    click(&e, ControlId::More);
    click(&e, ControlId::MoreSettings);
    assert_eq!(e.flyout(), None);
    assert_eq!(e.take_requests(), vec![EditorRequest::OpenSettings]);
}

/// "Pin to screen" in More asks Core to pin the picture as it is; the window stays, and
/// gives Core the picture and where it shows.
#[test]
fn more_menu_pins_the_picture() {
    let e = hidden(pattern(400, 300));
    click(&e, ControlId::More);
    click(&e, ControlId::MorePin);
    assert_eq!(e.take_requests(), vec![EditorRequest::Pin]);
    assert!(e.is_open());
    let src = e.pin_source().unwrap();
    assert_eq!(
        src.part,
        Rect {
            left: 0,
            top: 0,
            right: 400,
            bottom: 300
        }
    );
    assert!(src.shown.width() > 0 && src.shown.height() > 0);
}

/// With Pin to screen off (`[screenshots] pins`), More has no "Pin to screen", and an open
/// More closes when it is turned off.
#[test]
fn more_menu_has_no_pin_with_pins_off() {
    let e = hidden(pattern(400, 300));
    click(&e, ControlId::More);
    assert!(e.control_rect(ControlId::MorePin).is_some());
    e.set_pins(false);
    assert_eq!(e.flyout(), None, "an open More closes");
    click(&e, ControlId::More);
    assert_eq!(
        e.flyout(),
        Some(FlyoutKind::More {
            save: false,
            pin: false
        })
    );
    assert_eq!(e.control_rect(ControlId::MorePin), None);
    assert!(e.control_rect(ControlId::MoreSettings).is_some());
}

/// A folder of this test program's own under cargo's temporary folder (never C:'s temp).
fn scratch(tag: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("snip-editor-{tag}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Snipping Tool's editor says "File saved" after a save.
#[test]
fn editor_save_says_file_saved() {
    let dir = scratch("save");
    let e = hidden(pattern(400, 300));
    e.file_saved(dir.join("shot.png"));
    assert_eq!(e.toast(), None);
    click(&e, ControlId::Pen);
    drag(
        &e,
        &[on_picture(&e, 50.0, 50.0), on_picture(&e, 150.0, 90.0)],
    );
    // More, Save: over the file, no dialog, written on a thread of its own.
    click(&e, ControlId::More);
    click(&e, ControlId::MoreSave);
    assert!(pump_until(Duration::from_secs(10), || e.toast().is_some()));
    assert!(dir.join("shot.png").is_file());
    assert!(!e.is_modified());
    assert_eq!(e.toast().as_deref(), Some("File saved"));
    // A save that fails says so in the editor's toast (no message box).
    let blocked = dir.join("not a folder");
    std::fs::write(&blocked, b"x").unwrap();
    let f = hidden(pattern(400, 300));
    f.file_saved(blocked.join("shot.png"));
    click(&f, ControlId::More);
    click(&f, ControlId::MoreSave);
    assert!(pump_until(Duration::from_secs(10), || f.toast().is_some()));
    assert_eq!(f.toast().as_deref(), Some("Couldn’t save that image"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// The rotation handle stands 20 DIPs off the outline on screen, whatever the zoom; a drag
/// on it with the Select tool turns the rectangle.
#[test]
fn the_select_tool_turns_a_rectangle_by_its_handle_at_any_zoom() {
    let e = hidden(pattern(400, 300));
    click(&e, ControlId::Shapes);
    drag(
        &e,
        &[on_picture(&e, 150.0, 100.0), on_picture(&e, 250.0, 160.0)],
    );
    click(&e, ControlId::Select);
    let handle = e.rotation_handle().unwrap();
    let top = on_picture(&e, 200.0, 100.0);
    let off_at_1 = top.y - handle.y;
    // One Ctrl+wheel notch round the picture's centre: zoom 1.1, the outline 10 % wider.
    let wp = (120usize << 16) | 0x8;
    let c = on_picture(&e, 200.0, 150.0);
    let mut screen = POINT { x: c.x, y: c.y };
    // SAFETY: our window; `screen` is a live local.
    let _ = unsafe { ClientToScreen(hwnd(&e), &mut screen) };
    send(
        &e,
        WM_MOUSEWHEEL,
        wp,
        Point {
            x: screen.x,
            y: screen.y,
        },
    );
    assert!((e.zoom() - 1.1).abs() < 1e-4);
    let handle = e.rotation_handle().unwrap();
    let top = on_picture(&e, 200.0, 100.0);
    assert!(
        ((top.y - handle.y) - off_at_1).abs() <= 1,
        "{off_at_1} at 1.0"
    );
    // Turned a quarter: dragged from the handle to the right of the centre.
    let centre = on_picture(&e, 200.0, 130.0);
    let right = Point {
        x: centre.x + 120,
        y: centre.y,
    };
    drag(&e, &[handle, right]);
    let d = e.document();
    match d.objects().next() {
        Some((_, Object::Shape(s))) => {
            assert!((s.angle.to_degrees() - 90.0).abs() < 1.0, "{}", s.angle)
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(d.objects().count(), 1);
}

#[test]
fn a_pen_stroke_is_one_object_and_undo_removes_it() {
    let e = hidden(pattern(400, 300));
    click(&e, ControlId::Pen);
    drag(
        &e,
        &[
            on_picture(&e, 50.0, 50.0),
            on_picture(&e, 120.0, 80.0),
            on_picture(&e, 200.0, 90.0),
        ],
    );
    assert_eq!(e.drawing(), (1, false));
    assert!(e.is_modified());
    click(&e, ControlId::Undo);
    assert_eq!(e.drawing(), (0, false));
    assert!(!e.is_modified());
}

#[test]
fn a_stroke_leaving_the_window_ends_where_it_is_released() {
    // Started on the picture, released far outside the window.
    let e = hidden(pattern(400, 300));
    click(&e, ControlId::Pen);
    let start = on_picture(&e, 200.0, 150.0);
    drag(
        &e,
        &[
            start,
            Point {
                x: -300,
                y: start.y,
            },
            Point { x: -3000, y: -2000 },
        ],
    );
    assert_eq!(e.drawing(), (1, false));
}

#[test]
fn losing_the_capture_drops_the_stroke_under_way() {
    // Without the screen: the capture's loss is told by its message.
    let e = hidden(pattern(400, 300));
    click(&e, ControlId::Pen);
    send(&e, WM_LBUTTONDOWN, 1, on_picture(&e, 50.0, 50.0));
    send(&e, WM_MOUSEMOVE, 1, on_picture(&e, 150.0, 60.0));
    assert_eq!(e.drawing(), (0, true));
    send(&e, WM_CAPTURECHANGED, 0, Point { x: 0, y: 0 });
    assert_eq!(e.drawing(), (0, false));
    // The rest of that press does nothing.
    send(&e, WM_MOUSEMOVE, 1, on_picture(&e, 160.0, 70.0));
    send(&e, WM_LBUTTONUP, 0, on_picture(&e, 160.0, 70.0));
    assert_eq!(e.drawing(), (0, false));
    assert!(!e.is_modified());
}

#[test]
fn a_move_without_the_button_mid_stroke_is_a_lost_release() {
    // A modal dialog (Ctrl+S, Alt+F4 with the button held) takes
    // the capture while the window is busy, so no WM_CAPTURECHANGED reaches it; the next
    // move without the button tells it the release went elsewhere.
    let e = hidden(pattern(400, 300));
    click(&e, ControlId::Pen);
    send(&e, WM_LBUTTONDOWN, 1, on_picture(&e, 50.0, 50.0));
    send(&e, WM_MOUSEMOVE, 1, on_picture(&e, 150.0, 60.0));
    assert_eq!(e.drawing(), (0, true));
    send(&e, WM_MOUSEMOVE, 0, on_picture(&e, 160.0, 70.0));
    assert_eq!(e.drawing(), (0, false), "the stroke under way is dropped");
    assert!(!e.is_modified());
    // The next press draws.
    drag(
        &e,
        &[on_picture(&e, 60.0, 200.0), on_picture(&e, 160.0, 220.0)],
    );
    assert_eq!(e.drawing(), (1, false));
}

#[test]
fn ctrl_wheel_zooms_around_the_pointer_at_once() {
    let e = hidden(pattern(400, 300));
    // One notch up with Ctrl (MK_CONTROL); the position is in screen coordinates.
    let wp = (120usize << 16) | 0x8;
    let wheel_at = |w: Point| {
        let mut screen = POINT { x: w.x, y: w.y };
        // SAFETY: our window; `screen` is a live local.
        let _ = unsafe { ClientToScreen(hwnd(&e), &mut screen) };
        send(
            &e,
            WM_MOUSEWHEEL,
            wp,
            Point {
                x: screen.x,
                y: screen.y,
            },
        );
    };
    // While the picture fits the canvas it stays centred; past it (6.7 times: wider and
    // taller than the canvas at any scale), the pixel under the pointer stays under it.
    let centre_px = on_picture(&e, 200.0, 150.0);
    for _ in 0..20 {
        wheel_at(centre_px);
    }
    let at = PointF { x: 205.5, y: 152.5 };
    let w = on_picture(&e, at.x, at.y);
    let mut screen = POINT { x: w.x, y: w.y };
    // SAFETY: our window; `screen` is a live local.
    let _ = unsafe { ClientToScreen(hwnd(&e), &mut screen) };
    let before = e.zoom();
    send(
        &e,
        WM_MOUSEWHEEL,
        wp,
        Point {
            x: screen.x,
            y: screen.y,
        },
    );
    assert!((e.zoom() - before * 1.1).abs() < 1e-4, "{}", e.zoom());
    // The picture pixel under the pointer is still there, within half a pixel of screen.
    let now = e.window_point(at).unwrap();
    assert!(
        (now.x - w.x).abs() <= 1 && (now.y - w.y).abs() <= 1,
        "{w:?} -> {now:?}"
    );
    for _ in 0..60 {
        send(
            &e,
            WM_MOUSEWHEEL,
            wp,
            Point {
                x: screen.x,
                y: screen.y,
            },
        );
    }
    assert_eq!(e.zoom(), MAX_ZOOM);
}

#[test]
fn crop_applies_with_apply_and_cancels_with_cancel() {
    let e = hidden(pattern(400, 300));
    click(&e, ControlId::Crop);
    // The crop starts as the whole picture; its top-left corner is dragged in.
    drag(&e, &[on_picture(&e, 0.5, 0.5), on_picture(&e, 50.5, 40.5)]);
    click(&e, ControlId::CropApply);
    assert_eq!(
        e.crop(),
        Some(Rect {
            left: 50,
            top: 40,
            right: 400,
            bottom: 300
        })
    );
    assert!(e.is_modified());
    // Cancel leaves it as it was.
    click(&e, ControlId::Crop);
    drag(
        &e,
        &[on_picture(&e, 399.0, 299.0), on_picture(&e, 300.0, 200.0)],
    );
    click(&e, ControlId::CropCancel);
    assert_eq!(e.crop().map(|r| r.right), Some(400));
    click(&e, ControlId::Undo);
    assert_eq!(e.crop(), None);
}

#[test]
fn a_flyout_opens_on_the_display_s_frames() {
    // The pen flyout fades and slides in, frame after frame of
    // the display (the window waits for its frame signal between them), then settles.
    snip_win::set_dpi_awareness().unwrap();
    // The opening takes real time, so a turn that a busy PC holds up skips frames of it: only
    // an opening without such a turn tells how many frames it is made of.
    let frames = (0..10).find_map(|_| flyout_frames(Duration::from_millis(30)));
    let frames = frames.expect("an opening that nothing held up");
    assert!(frames > 2, "{frames} frames");
}

/// Opens the pen flyout and plays it to its end: the frames it took, or `None` when a turn
/// took longer than `slow`.
fn flyout_frames(slow: Duration) -> Option<usize> {
    let e = Editor::open_with(
        pattern(400, 300),
        None,
        EditorOptions {
            show: false,
            auto_copy: false,
            animations: Some(true),
            ..EditorOptions::default()
        },
    )
    .unwrap();
    click(&e, ControlId::Pen);
    click(&e, ControlId::Pen);
    assert_eq!(e.flyout(), Some(FlyoutKind::Pen));
    assert!(e.flyout_opening());
    assert!(e.frame_waits().is_some(), "a frame waits for the display");
    let start = std::time::Instant::now();
    let (mut frames, mut held_up, mut turn) = (0, false, start);
    // The tool's button can still blend once the flyout is in place: frames go on until
    // both have settled, and then none waits.
    while e.frame_waits().is_some() && start.elapsed() < Duration::from_secs(2) {
        let opening = e.flyout_opening();
        frames += usize::from(opening);
        e.on_frame(None);
        std::thread::sleep(Duration::from_millis(8));
        held_up |= opening && turn.elapsed() > slow;
        turn = std::time::Instant::now();
    }
    assert!(!e.flyout_opening());
    assert!(e.frame_waits().is_none(), "frames stop once all is settled");
    (!held_up).then_some(frames)
}

#[test]
fn flyouts_are_acrylic_over_the_canvas_when_windows_allows_it() {
    // The editor's flyouts are acrylic, made from the canvas under
    // them; with "Transparency effects" off or the energy saver on, they are opaque.
    snip_win::set_dpi_awareness().unwrap();
    for acrylic in [true, false] {
        let e = Editor::open_with(
            pattern(400, 300),
            None,
            EditorOptions {
                show: false,
                auto_copy: false,
                animations: Some(false),
                acrylic: Some(acrylic),
                ..EditorOptions::default()
            },
        )
        .unwrap();
        click(&e, ControlId::Pen);
        click(&e, ControlId::Pen);
        assert_eq!(e.flyout(), Some(FlyoutKind::Pen));
        assert_eq!(e.flyout_acrylic(), acrylic);
        // Closed: nothing kept for it.
        click(&e, ControlId::Pen);
        assert_eq!(e.flyout(), None);
        assert!(!e.flyout_acrylic());
    }
}

#[test]
fn right_click_on_the_picture_opens_the_menu() {
    let e = hidden(pattern(400, 300));
    send(&e, WM_RBUTTONUP, 0, on_picture(&e, 100.0, 100.0));
    assert_eq!(
        e.flyout(),
        Some(FlyoutKind::Context {
            delete: false,
            undo: false,
            redo: false
        })
    );
    // A press elsewhere closes it.
    send(&e, WM_LBUTTONDOWN, 1, on_picture(&e, 10.0, 10.0));
    send(&e, WM_LBUTTONUP, 0, on_picture(&e, 10.0, 10.0));
    assert_eq!(e.flyout(), None);
}

#[test]
fn the_colour_picker_picks_picture_pixels_whatever_the_zoom() {
    let picture = pattern(400, 300);
    let e = hidden(Arc::clone(&picture));
    // Picking: the picker's bar, no flyout.
    click(&e, ControlId::ColorPick);
    assert_eq!(e.flyout(), None);
    assert!(e.picker_bar().is_some());
    for _ in 0..8 {
        click(&e, ControlId::Zoom);
        click(&e, ControlId::ZoomIn);
    }
    let p = on_picture(&e, 203.5, 211.5);
    send(&e, WM_LBUTTONDOWN, 1, p);
    send(&e, WM_LBUTTONUP, 0, p);
    let c = picture.pixel(203, 211).unwrap();
    // The bar shows the colour picked.
    assert_eq!(
        e.picker_bar().unwrap().ink,
        vec![(ControlId::HexValue, [c[0], c[1], c[2], 0xff])]
    );
}

#[test]
fn the_magnifier_shows_a_blur_as_painted_never_what_it_hides() {
    // A 1-pixel checkerboard under a blur reads grey.
    let mut b = Bitmap::new(Size { w: 400, h: 300 });
    for (i, px) in b.bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let (x, y) = (i % 400, i / 400);
        let v = if (x + y) % 2 == 0 { 0 } else { 0xff };
        *px = [v, v, v, 0xff];
    }
    let e = hidden(Arc::new(b));
    click(&e, ControlId::Blur);
    drag(
        &e,
        &[on_picture(&e, 60.0, 120.0), on_picture(&e, 340.0, 290.0)],
    );
    assert_eq!(e.drawing(), (1, false));
    // The picker, picking (no flyout yet), over the blur.
    click(&e, ControlId::ColorPick);

    send(&e, WM_MOUSEMOVE, 0, on_picture(&e, 200.5, 230.5));
    let c = e.magnifier_centre().expect("the magnifier shows");
    assert!(
        c[..3].iter().all(|&v| (100..=156).contains(&v)),
        "{c:?}: the checkerboard's own pixel shows"
    );
}

// ---------- On the screen (run when the user is away) ----------

#[test]
#[ignore = "desktop: shows a window and uses the clipboard; run with --ignored when the user is away"]
fn copy_flattens_drawings_and_crop() {
    let e = shown(pattern(400, 300), false);
    click(&e, ControlId::Shapes);
    drag(
        &e,
        &[on_picture(&e, 20.0, 20.0), on_picture(&e, 60.0, 40.0)],
    );
    assert_eq!(e.drawing(), (1, false));
    click(&e, ControlId::Crop);
    drag(&e, &[on_picture(&e, 0.5, 0.5), on_picture(&e, 10.5, 10.5)]);
    drag(
        &e,
        &[on_picture(&e, 399.0, 299.0), on_picture(&e, 109.0, 59.0)],
    );
    click(&e, ControlId::CropApply);
    assert_eq!(
        e.crop(),
        Some(Rect {
            left: 10,
            top: 10,
            right: 110,
            bottom: 60
        })
    );
    click(&e, ControlId::Copy);
    let got = std::cell::RefCell::new(None);
    assert!(pump_until(Duration::from_secs(2), || {
        *got.borrow_mut() = snip_output::read_image().filter(|b| b.size == Size { w: 100, h: 50 });
        got.borrow().is_some()
    }));
    let b = got.into_inner().unwrap();
    // The rectangle's outline crosses (10, 20) of the copy (picture 20, 30).
    let pen = snip_draw::default_style().shape_outline.0;
    assert_eq!(b.pixel(10, 20), Some([pen.b, pen.g, pen.r, 0xff]));
}

/// The window owned by `owner` that shows (the dialog), searched from another thread.
fn owned_window(owner: isize) -> Option<isize> {
    struct Find {
        owner: isize,
        found: isize,
    }
    unsafe extern "system" fn each(w: HWND, lp: LPARAM) -> BOOL {
        // SAFETY: `lp` is the `Find` passed below, alive through EnumWindows.
        let f = unsafe { &mut *(lp.0 as *mut Find) };
        // SAFETY: plain queries.
        let (o, visible) = unsafe { (GetWindow(w, GW_OWNER), IsWindowVisible(w).as_bool()) };
        if visible && o.is_ok_and(|o| o.0 as isize == f.owner) {
            f.found = w.0 as isize;
            return BOOL(0);
        }
        BOOL(1)
    }
    let mut f = Find { owner, found: 0 };
    // SAFETY: `f` outlives the call.
    let _ = unsafe { EnumWindows(Some(each), LPARAM(&raw mut f as isize)) };
    (f.found != 0).then_some(f.found)
}

#[test]
#[ignore = "desktop: shows a window and a dialog; run with --ignored when the user is away"]
fn closing_modified_document_asks() {
    // Nothing is lost silently.
    let e = shown(pattern(400, 300), false);
    click(&e, ControlId::Pen);
    drag(
        &e,
        &[on_picture(&e, 50.0, 50.0), on_picture(&e, 150.0, 60.0)],
    );
    assert!(e.is_modified());
    let owner = e.hwnd();
    // The dialog is modal on this thread: another one finds it and answers Cancel (Esc).
    let answer = std::thread::spawn(move || {
        let end = Instant::now() + Duration::from_secs(5);
        while Instant::now() < end {
            if let Some(d) = owned_window(owner) {
                // SAFETY: posting to a window of this process.
                let _ = unsafe {
                    PostMessageW(
                        Some(HWND(d as *mut core::ffi::c_void)),
                        WM_CLOSE,
                        WPARAM(0),
                        LPARAM(0),
                    )
                };
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        false
    });
    send(&e, WM_CLOSE, 0, Point { x: 0, y: 0 });
    assert!(
        answer.join().unwrap(),
        "no dialog owned by the editor appeared"
    );
    assert!(e.is_open());
    assert!(e.is_modified());
}

#[test]
#[ignore = "desktop: shows a window and takes the mouse capture; run with --ignored when the user is away"]
fn losing_mouse_capture_cancels_the_stroke() {
    // The capture taken on the press is released by someone else.
    let e = shown(pattern(400, 300), false);
    click(&e, ControlId::Pen);
    send(&e, WM_LBUTTONDOWN, 1, on_picture(&e, 50.0, 50.0));
    send(&e, WM_MOUSEMOVE, 1, on_picture(&e, 150.0, 60.0));
    assert_eq!(e.drawing(), (0, true));
    // SAFETY: plain call; it sends WM_CAPTURECHANGED to the editor.
    let _ = unsafe { ReleaseCapture() };
    assert_eq!(e.drawing(), (0, false));
}

#[test]
#[ignore = "desktop: shows a window; timing is provisional unless the user starts the run"]
fn opens_within_100_ms() {
    snip_win::set_dpi_awareness().unwrap();
    Editor::prepare().unwrap();
    let started = Instant::now();
    let e = shown(pattern(3840, 2160), false);
    let first = e.first_frame().unwrap();
    eprintln!(
        "editor: first frame after {:.1} ms (open returned after {:.1} ms)",
        first.as_secs_f64() * 1000.0,
        started.elapsed().as_secs_f64() * 1000.0
    );
    assert!(first <= Duration::from_millis(100), "{first:?}");
}

#[test]
#[ignore = "desktop: shows a window; run with --ignored when the user is away"]
fn has_mica_and_system_caption_buttons() {
    let e = shown(pattern(400, 300), false);
    assert_eq!(
        snip_win::backdrop_type(e.hwnd()),
        Some(snip_win::MICA_BACKDROP)
    );
    let mut buttons = RECT::default();
    let mut window = RECT::default();
    // SAFETY: live locals of the attribute's size; our window.
    unsafe {
        DwmGetWindowAttribute(
            hwnd(&e),
            DWMWA_CAPTION_BUTTON_BOUNDS,
            (&raw mut buttons).cast(),
            size_of::<RECT>() as u32,
        )
        .unwrap();
        GetWindowRect(hwnd(&e), &mut window).unwrap();
    }
    // The close button is the rightmost of the three; its middle, in screen coordinates.
    let x = window.left + buttons.right - (buttons.right - buttons.left) / 6;
    let y = window.top + (buttons.top + buttons.bottom) / 2;
    // SAFETY: a message to our own window.
    let hit = unsafe {
        SendMessageW(
            hwnd(&e),
            WM_NCHITTEST,
            Some(WPARAM(0)),
            Some(lparam(Point { x, y })),
        )
    };
    assert_eq!(hit.0, HTCLOSE as isize);
}

#[test]
#[ignore = "desktop: shows a window and uses the clipboard; run with --ignored when the user is away"]
fn auto_copy_follows_each_undo_step() {
    // Each finished step is on the clipboard within 50 ms; undo too; off, nothing.
    let picture = pattern(400, 300);
    let e = shown(Arc::clone(&picture), true);
    click(&e, ControlId::Pen);
    drag(
        &e,
        &[on_picture(&e, 50.0, 150.0), on_picture(&e, 350.0, 150.0)],
    );
    let pen = snip_draw::default_style().pen.0;
    let line = |b: &Bitmap| b.pixel(200, 150) == Some([pen.b, pen.g, pen.r, 0xff]);
    let started = Instant::now();
    assert!(pump_until(Duration::from_secs(1), || {
        snip_output::read_image().is_some_and(|b| b.size == picture.size && line(&b))
    }));
    let took = started.elapsed();
    eprintln!(
        "auto-copy: on the clipboard after {:.1} ms",
        took.as_secs_f64() * 1000.0
    );
    assert!(took <= Duration::from_millis(50), "{took:?}");
    click(&e, ControlId::Undo);
    assert!(pump_until(Duration::from_secs(1), || {
        snip_output::read_image().is_some_and(|b| b == *picture)
    }));
    e.set_auto_copy(false);
    drag(
        &e,
        &[on_picture(&e, 50.0, 100.0), on_picture(&e, 350.0, 100.0)],
    );
    pump_until(Duration::from_millis(300), || false);
    assert!(snip_output::read_image().is_some_and(|b| b == *picture));
}
