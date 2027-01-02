use super::*;

/// A hidden editor on `picture`, its flyouts and toast acrylic, with Windows'
/// "Animation effects" as `animations`.
fn acrylic_editor(picture: Arc<Bitmap>, animations: bool) -> Editor {
    snip_win::set_dpi_awareness().unwrap();
    Editor::open_with(
        picture,
        None,
        EditorOptions {
            show: false,
            auto_copy: false,
            acrylic: Some(true),
            animations: Some(animations),
            ..EditorOptions::default()
        },
    )
    .unwrap()
}

#[test]
fn the_toast_s_acrylic_is_made_again_only_when_the_canvas_under_it_changes() {
    // A tall picture fills the canvas's height: the toast lies over its top.
    let e = acrylic_editor(pattern(800, 2000), false);
    let _ = e.state.borrow_mut().markup.choose_tool(Tool::Pen);
    e.state
        .borrow_mut()
        .show_toast(ToastKind::Note, "There was no text detected".into());
    e.state.borrow_mut().schedule();
    // What the toast's frames read is made once, with it (the blur with its shadow).
    let made = |e: &Editor| {
        let s = e.state.borrow();
        (s.toast_scenes, s.toast_backdrop.made())
    };
    assert_eq!(made(&e), (1, 1));
    let (area, picture) = {
        let s = e.state.borrow();
        // On a small screen it opens fitted to the width and runs on below the canvas.
        let picture = s.shown().whole_pixels().intersect(&s.canvas()).unwrap();
        (s.toast_scene.as_ref().unwrap().area(), picture)
    };
    // Repaints elsewhere leave it: the pointer over the command row, a stroke far
    // below the toast.
    let highlighter = centre(e.control_rect(ControlId::Highlighter).unwrap());
    send(&e, WM_MOUSEMOVE, 0, highlighter);
    let far = Point {
        x: picture.left + 20,
        y: picture.bottom - 40,
    };
    assert!(far.y > area.bottom + 40, "{area:?} {picture:?}");
    stroke(
        &e,
        far,
        Point {
            x: far.x + 60,
            ..far
        },
    );
    assert_eq!(e.state.borrow().markup.doc.objects().count(), 1);
    assert_eq!(made(&e), (1, 1));
    // An edit under it: made again at each step that changed the canvas there (the
    // stroke's press, move and release), only then.
    let under = Point {
        x: (area.left + area.right) / 2,
        y: area.bottom - 20,
    };
    assert!(picture.contains(under), "{area:?} {picture:?}");
    stroke(
        &e,
        under,
        Point {
            x: under.x + 40,
            ..under
        },
    );
    assert_eq!(e.state.borrow().markup.doc.objects().count(), 2);
    assert_eq!(made(&e), (4, 4));
    send(&e, WM_MOUSEMOVE, 0, highlighter);
    assert_eq!(made(&e), (4, 4));
    // A zoom changes what lies under it.
    key(&e, EditorKey::ZoomIn);
    e.state.borrow_mut().schedule();
    assert_eq!(made(&e).0, 5);
    assert!(e.toast().is_some());
}

#[test]
fn another_zoom_extends_the_chip_hold() {
    let e = plain_editor(None, false);
    assert!(e.state.borrow().zoom_chip.is_none());
    let start = Instant::now();
    e.state.borrow_mut().frame_clock = Some(start);
    key(&e, EditorKey::ZoomIn);
    assert!(e.state.borrow().zoom_chip.is_some());
    e.state.borrow_mut().frame_clock = Some(start + ZOOM_CHIP_HOLD / 2);
    key(&e, EditorKey::ZoomIn);
    assert!(e.state.borrow().zoom_chip.is_some());
    let tick = || send(&e, WM_TIMER, ZOOM_CHIP_TIMER, Point { x: 0, y: 0 });
    e.state.borrow_mut().frame_clock = Some(start + ZOOM_CHIP_HOLD);
    tick();
    assert!(e.state.borrow().zoom_chip.is_some());
    e.state.borrow_mut().frame_clock = Some(start + ZOOM_CHIP_HOLD + ZOOM_CHIP_HOLD / 2);
    tick();
    assert!(e.state.borrow().zoom_chip.is_none());
}

#[test]
fn ime_editor_cancellation_restores_the_caption_selection_without_an_undo_step() {
    use windows::Win32::UI::WindowsAndMessaging::{WM_IME_ENDCOMPOSITION, WM_IME_STARTCOMPOSITION};
    let e = held_auto_copying();
    click(&e, ControlId::AddText);
    write_at(&e, over(&e, 120.0, 100.0), "old");
    press_with(&e, VIRTUAL_KEY(0x41), &[VK_CONTROL], false, false);
    let mut s = e.state.borrow_mut();
    assert!(crate::ime::simulate_focus(s.hwnd, true));
    for _ in 0..2 {
        assert_eq!(
            s.handle(WM_IME_STARTCOMPOSITION, WPARAM(0), LPARAM(0)),
            Some(LRESULT(0))
        );
    }
    s.markup.compose("", "가", 1);
    assert_eq!(
        s.handle(WM_IME_ENDCOMPOSITION, WPARAM(0), LPARAM(0)),
        Some(LRESULT(0))
    );
    crate::ime::leave(s.hwnd);
    s.markup.label_char(b'X'.into());
    s.markup.label_key(0x5a, true, false, false);
    s.markup.finish_label(true);
    assert!(
        matches!(s.markup.doc.objects().next(), Some((_, snip_draw::Object::Text(t))) if t.text == "old")
    );
}

#[test]
fn annotation_pin_shortcut_respects_the_current_setting() {
    let e = held_auto_copying();
    click(&e, ControlId::AddText);
    let p = over(&e, 120.0, 100.0);
    let pin = || press_with(&e, VIRTUAL_KEY(0x54), &[VK_CONTROL], false, false);
    for enabled in [false, true] {
        click_at(&e, p);
        send(&e, WM_CHAR, 65, Point { x: 1, y: 0 });
        e.set_pins(enabled);
        pin();
        if enabled {
            assert!(matches!(e.take_requests().as_slice(), [EditorRequest::Pin]));
            let s = e.state.borrow();
            assert!(!s.markup.editing_label());
            assert!(
                matches!(s.markup.doc.objects().next(), Some((_, snip_draw::Object::Text(t))) if t.text == "A")
            );
        } else {
            assert!(e.take_requests().is_empty());
            assert!(e.state.borrow().markup.editing_label());
            send(&e, WM_CHAR, 66, Point { x: 1, y: 0 });
            press_key(&e, VK_ESCAPE.0);
            let s = e.state.borrow();
            assert!(!s.markup.editing_label() && !s.markup.doc.can_undo());
            assert!(!s.copy_due && s.copy_back.is_none() && pictures().is_empty());
        }
    }
}

#[test]
fn annotation_editor_accepts_unicode_reopens_and_undoes_one_edit_at_a_time() {
    let e = editor_with_text(Arc::new(Bitmap::new(Size { w: 500, h: 300 })));
    let point = over(&e, 80.0, 100.0);
    let type_text = |text: &str| {
        for unit in text.encode_utf16() {
            send(&e, WM_CHAR, usize::from(unit), Point { x: 1, y: 0 });
        }
    };
    let text = || match e.document().objects().next().unwrap().1 {
        snip_draw::Object::Text(t) => {
            assert_eq!(t.caret, None);
            t.text.clone()
        }
        _ => panic!("expected a text annotation"),
    };
    click(&e, ControlId::AddText);
    click_at(&e, point);
    type_text("Caff\u{e8} \u{1f642}!");
    press_key(&e, 0x25);
    press_key(&e, 0x08);
    type_text("\u{1f30d}");
    press_key(&e, 0x23); // End, past the exclamation mark.
    press_with(&e, VK_RETURN, &[VK_SHIFT], false, false);
    type_text("OK");
    assert_eq!(e.drawing(), (0, true));
    assert!(e.is_modified());
    press_key(&e, VK_RETURN.0);
    let original = "Caff\u{e8} \u{1f30d}!\nOK";
    assert_eq!(text(), original);
    let inside = over(&e, 90.0, 110.0);
    click_at(&e, inside);
    type_text(" discarded");
    press_key(&e, VK_ESCAPE.0);
    assert_eq!(text(), original);
    click_at(&e, inside);
    press_with(
        &e,
        windows::Win32::UI::Input::KeyboardAndMouse::VK_END,
        &[VK_CONTROL],
        false,
        false,
    );
    type_text("!");
    click(&e, ControlId::Select);
    assert_eq!(text(), format!("{original}!"));
    key(&e, EditorKey::Undo);
    assert_eq!(text(), original);
    key(&e, EditorKey::Undo);
    assert_eq!(e.drawing(), (0, false));
    key(&e, EditorKey::Redo);
    assert_eq!(text(), original);
}

/// The overlay and the editor build the picker's bar with the same code: the editor's is
/// [`snip_render::color_picker_bar`], the overlay's, moved under its command row.
#[test]
fn the_editor_s_picker_bar_is_the_overlay_s_bar() {
    let e = picker_editor(false, PickerCopyFormat::Last);
    click(&e, ControlId::ColorPick);
    click_at(&e, over(&e, 30.5, 250.5));
    let bar = picker_bar(&e);
    let (client, scale) = {
        let s = e.state.borrow();
        (s.client, s.scale)
    };
    let monitor = Monitor {
        id: MonitorId(0),
        bounds: Rect {
            left: 0,
            top: 0,
            right: client.w as i32,
            bottom: client.h as i32,
        },
        scale_percent: scale,
        hdr: false,
    };
    let overlay =
        snip_render::color_picker_bar(&monitor, pattern_colour(30, 250), ColorFormat::Hex, false);
    let (dx, dy) = (
        bar.rect.left - overlay.rect.left,
        bar.rect.top - overlay.rect.top,
    );
    let moved = overlay.with_states_of(&bar).translate(dx, dy);
    assert_eq!(bar, moved);
}

/// The overlay's meanings, as an editor allows: Back and Esc return to the tool chosen
/// before the picker, Close leaves picking for Select; Esc first closes the open menu.
#[test]
fn back_esc_and_close_leave_the_picker() {
    let e = picker_editor(false, PickerCopyFormat::Last);
    let gone = |e: &Editor| {
        assert!(e.picker_bar().is_none());
        assert_eq!(e.magnifier_centre(), None);
    };
    click(&e, ControlId::Pen);
    click(&e, ControlId::ColorPick);
    send(&e, WM_MOUSEMOVE, 0, over(&e, 30.5, 250.5));
    assert!(e.magnifier_centre().is_some());
    click(&e, ControlId::Back);
    assert_eq!(e.tool(), Tool::Pen);
    gone(&e);
    click(&e, ControlId::ColorPick);
    let format = centre(e.control_rect(ControlId::ColorFormat).unwrap());
    let state = || {
        picker_bar(&e)
            .controls
            .into_iter()
            .find(|c| c.id == ControlId::ColorFormat)
            .unwrap()
            .state
    };
    send(&e, WM_LBUTTONDOWN, MK_LBUTTON, format);
    assert_eq!(state(), ControlState::Pressed);
    send(&e, WM_CAPTURECHANGED, 0, Point::default());
    send(&e, WM_MOUSEMOVE, 0, Point::default());
    assert_eq!(state(), ControlState::Normal);
    assert!(!picker_bar(&e).menu_open());
    click(&e, ControlId::ColorFormat);
    press_key(&e, VK_ESCAPE.0);
    assert!(!picker_bar(&e).menu_open(), "Esc closes the menu first");
    assert_eq!(e.tool(), Tool::ColorPicker);
    press_key(&e, VK_ESCAPE.0);
    assert_eq!(e.tool(), Tool::Pen);
    gone(&e);
    click(&e, ControlId::ColorPick);
    click(&e, ControlId::Close);
    assert_eq!(e.tool(), Tool::Select);
    gone(&e);
    // Another tool chosen: the bar goes with the picker.
    click(&e, ControlId::ColorPick);
    click(&e, ControlId::Highlighter);
    assert_eq!(e.tool(), Tool::Highlighter);
    gone(&e);
}

/// The bar's keyboard is the overlay's ([`bar_key`]): Tab moves the focus, Enter or
/// Alt+Down opens the focused drop-down, the arrows and Enter choose in its menu, Enter
/// with nothing focused picks under the pointer.
#[test]
fn the_picker_s_bar_answers_the_overlay_s_keys() {
    use windows::Win32::UI::Input::KeyboardAndMouse::{VK_DOWN, VK_TAB};
    let e = picker_editor(false, PickerCopyFormat::Last);
    click(&e, ControlId::ColorPick);
    click_at(&e, over(&e, 30.5, 250.5));
    // Back, the value, then the format drop-down.
    for _ in 0..3 {
        press_key(&e, VK_TAB.0);
    }
    let focus = |e: &Editor| e.state.borrow().picker.as_ref().and_then(|k| k.focus);
    assert_eq!(focus(&e), Some(ControlId::ColorFormat));
    press_key(&e, VK_RETURN.0);
    assert!(picker_bar(&e).menu_open());
    press_key(&e, VK_DOWN.0);
    press_key(&e, VK_RETURN.0);
    assert!(!picker_bar(&e).menu_open());
    assert_eq!(e.state.borrow().picker_format, ColorFormat::Rgb);
    // Alt+Down opens it too, as a system key.
    send(
        &e,
        WM_SYSKEYDOWN,
        usize::from(VK_DOWN.0),
        Point { x: 0, y: 0 },
    );
    assert!(picker_bar(&e).menu_open());
    press_key(&e, VK_ESCAPE.0);
    assert!(!picker_bar(&e).menu_open());
    assert_eq!(e.tool(), Tool::ColorPicker);
}

#[test]
fn flyouts_fit_the_smallest_editor_window() {
    let e = editor_with_text(pattern(400, 300));
    let hwnd = e.state.borrow().hwnd;
    // Far smaller than it allows: it stops at its least size.
    // SAFETY: our own window, on its thread.
    unsafe {
        SetWindowPos(hwnd, None, 0, 0, 200, 150, SWP_NOZORDER | SWP_NOACTIVATE).unwrap();
    }
    let (client, scale, row) = {
        let s = e.state.borrow();
        let bar = s.markup.shown_toolbar().unwrap().clone();
        (s.client, s.scale, bar)
    };
    let px = |dip: f32| dip_to_px(dip, scale);
    assert_eq!(client.w as i32, command_row_min_width(&row));
    assert_eq!(client.h as i32, command_row_min_height(&row));
    let inner = Rect {
        left: px(8.0),
        top: 0,
        right: client.w as i32 - px(8.0),
        bottom: client.h as i32 - px(8.0),
    };
    let fits = |r: Rect| {
        r.top >= inner.top
            && r.left >= inner.left
            && r.right <= inner.right
            && r.bottom <= inner.bottom
    };
    for id in [
        ControlId::Pen,
        ControlId::Highlighter,
        ControlId::Eraser,
        ControlId::Shapes,
        ControlId::Blur,
        ControlId::Zoom,
        ControlId::More,
    ] {
        // Chosen, then its flyout (a command's opens at once).
        click(&e, id);
        if e.flyout().is_none() {
            click(&e, id);
        }
        let s = e.state.borrow();
        let f = s.markup.flyout.as_ref().unwrap_or_else(|| panic!("{id:?}"));
        assert!(fits(f.rect), "{id:?}: {:?} in {client:?}", f.rect);
        drop(s);
        key(&e, EditorKey::Escape);
        key(&e, EditorKey::Escape);
    }
    click(&e, ControlId::ColorPick);
    let bar = picker_bar(&e);
    assert!(fits(bar.rect), "{:?} in {client:?}", bar.rect);
    click(&e, ControlId::ColorFormat);
    let menu = picker_bar(&e).menu.rect;
    assert!(fits(menu), "{menu:?} in {client:?}");
    key(&e, EditorKey::Escape);
}

/// A move to a monitor of another DPI: the window takes the suggested rectangle with
/// its state free, so it records its new size and keeps the least size of the new
/// scale, even when the rectangle suggested is smaller.
#[test]
fn a_dpi_change_records_the_new_size_and_keeps_the_new_least_size() {
    let e = editor_with_text(pattern(400, 300));
    let hwnd = e.state.borrow().hwnd;
    // SAFETY: a plain query on our window.
    let now = unsafe { GetDpiForWindow(hwnd) };
    // A larger scale: the frame keeps the present one's size here, and at a smaller scale
    // that would take a few pixels of the least size.
    let dpi = now + 48;
    // Far smaller than the least size.
    let mut suggested = RECT {
        left: 0,
        top: 0,
        right: 200,
        bottom: 150,
    };
    // SAFETY: our own window, on its thread; `suggested` lives through the call.
    unsafe {
        SendMessageW(
            hwnd,
            WM_DPICHANGED,
            Some(WPARAM((dpi | (dpi << 16)) as usize)),
            Some(LPARAM(std::ptr::from_mut(&mut suggested) as isize)),
        );
    }
    let s = e.state.borrow();
    assert_eq!(s.scale, dpi * 100 / 96);
    assert_eq!(
        s.client,
        frame_client_size(hwnd.0 as isize),
        "the size the window has"
    );
    let row = s.markup.shown_toolbar().unwrap();
    assert_eq!(row.scale_percent, s.scale);
    assert!(
        s.client.w as i32 >= command_row_min_width(row),
        "{:?}",
        s.client
    );
    assert!(
        s.client.h as i32 >= command_row_min_height(row),
        "{:?}",
        s.client
    );
}

/// The picture point under window point `at` with the zoom and pan `view`.
fn picture_under(view: (Zoom, PointF), at: PointF) -> PointF {
    let (z, pan) = view;
    PointF {
        x: (at.x - pan.x) / z.factor,
        y: (at.y - pan.y) / z.factor,
    }
}

/// The zoom buttons' keys and Fit glide over 167 ms about the point they zoom about,
/// input already where they land; the wheel's zoom is at once; nothing glides with
/// Windows' "Animation effects" off.
#[test]
fn a_zoom_from_the_buttons_glides_about_its_anchor_and_lands() {
    let e = animated_editor_with_text(true);
    let mut s = e.state.borrow_mut();
    let centre = s.canvas_centre();
    let start = (s.zoom, s.pan);
    s.key(EditorKey::ZoomIn);
    let g = s.zoom_glide.unwrap();
    let landed = (s.zoom, s.pan);
    assert!(landed.0.factor > start.0.factor);
    let mid = s.shown_view_at(g.since + Duration::from_millis(40));
    assert!(mid.0.factor > start.0.factor && mid.0.factor < landed.0.factor);
    let (a, b) = (picture_under(start, centre), picture_under(mid, centre));
    // Within a tenth of a picture pixel: the views in between are placed on whole device
    // pixels, so the point under the anchor may move by a fraction of one.
    assert!(
        (a.x - b.x).abs() < 0.1 && (a.y - b.y).abs() < 0.1,
        "{a:?} {b:?}"
    );
    assert_eq!(s.shown_view_at(g.since + ZOOM_GLIDE), landed);
    assert_eq!(s.zoom.factor, landed.0.factor, "input uses where it lands");
    // Fit from there: back to the fitted view, through views in between.
    s.key(EditorKey::Fit);
    let g = s.zoom_glide.unwrap();
    let mid = s.shown_view_at(g.since + Duration::from_millis(40));
    assert!(mid.0.factor < landed.0.factor && mid.0.factor > s.zoom.factor);
    assert_eq!(s.shown_view_at(g.since + ZOOM_GLIDE), (s.zoom, s.pan));
    // The wheel: at once.
    s.zoom_by(1, centre);
    assert!(s.zoom_glide.is_none());
    drop(s);
    let off = animated_editor_with_text(false);
    let mut s = off.state.borrow_mut();
    s.key(EditorKey::ZoomIn);
    assert!(s.zoom_glide.is_none());
}

/// A crop handle dragged on a shown window, its frames on the display's signal as on
/// screen (one signal, taken by a frame's wait, back once a frame is presented). The
/// press changes nothing, so its frame presents nothing and keeps the signal: each move
/// after still paints, and what its frame repaints holds all that changed. Each
/// frame's parts painted over the frame before (as the swap chain keeps the rest) give
/// the canvas the whole window painted gives: marks and dim where the crop is, none
/// where it was.
#[test]
fn each_move_of_a_crop_drag_shows_the_crop_where_it_is_and_clears_where_it_was() {
    // "Animation effects" off: the crop tool is in at once, so its frames are the drag's.
    let e = animated_editor_with_text(false);
    let (mut screen, corner, mine) = {
        let mut s = e.state.borrow_mut();
        s.start_crop();
        // Painted whole, and what it shows kept to compare the next frames with.
        s.schedule();
        assert!(!s.whole && s.last.is_some());
        let size = Size {
            w: s.client.w,
            h: s.client.h,
        };
        let mut screen = s.renderer.offscreen(size).unwrap();
        s.paint_into(&mut screen, None).unwrap();
        s.show = true;
        let c = s.crop_on_screen().unwrap();
        let mine = s.target.as_ref().and_then(Target::frame_waitable);
        (
            screen,
            Point {
                x: c.right - 1,
                y: c.bottom - 1,
            },
            mine,
        )
    };
    assert!(mine.is_some());
    let mut signal = true;
    // After a message: what it presented (`Some(None)`: the whole window), at once or
    // at the frame it asked for.
    let mut settle = |e: &Editor| {
        let taken = |e: &Editor| {
            let mut s = e.state.borrow_mut();
            match s.presented.replace(Vec::new()) {
                Some(p) if p.is_empty() => None,
                p => Some(p),
            }
        };
        let mut shown = taken(e);
        if e.state.borrow().deferred {
            assert!(signal, "a frame waits for a signal that never comes");
            signal = false;
            e.on_frame(mine);
            shown = taken(e).or(shown);
        }
        signal |= shown.is_some();
        shown
    };
    e.state.borrow_mut().presented = Some(Vec::new());
    send(&e, WM_LBUTTONDOWN, MK_LBUTTON, corner);
    assert!(
        e.state.borrow().crop_drag.is_some(),
        "the corner's handle held"
    );
    assert_eq!(settle(&e), None, "the press shows nothing new");
    let canvas = e.state.borrow().canvas();
    for k in 1..=5 {
        let before = e.state.borrow().crop_on_screen().unwrap();
        let to = Point {
            x: corner.x - 37 * k,
            y: corner.y - 23 * k,
        };
        send(&e, WM_MOUSEMOVE, MK_LBUTTON, to);
        let parts = settle(&e).unwrap_or_else(|| panic!("move {k}: nothing presented"));
        let s = e.state.borrow();
        let now = s.crop_on_screen().unwrap();
        assert_ne!(now, before, "move {k}: the crop follows the pointer");
        s.paint_into(&mut screen, parts.as_deref()).unwrap();
        let size = screen.size();
        let mut whole = s.renderer.offscreen(size).unwrap();
        s.paint_into(&mut whole, None).unwrap();
        let (got, want) = (screen.read_back().unwrap(), whole.read_back().unwrap());
        // The picture's high-quality scaling may differ by a step or two in a part;
        // marks or dim left behind differ by far more.
        let w = size.w as i32;
        let stale = (canvas.top..canvas.bottom)
            .flat_map(|y| (canvas.left..canvas.right).map(move |x| (x, y)))
            .find(|&(x, y)| {
                let at = ((y * w + x) * 4) as usize;
                let (a, b) = (&got.bgra[at..at + 4], &want.bgra[at..at + 4]);
                a.iter().zip(b).any(|(a, b)| a.abs_diff(*b) > 8)
            });
        assert_eq!(
            stale, None,
            "move {k}, crop {before:?} -> {now:?}, parts {parts:?}"
        );
    }
    send(&e, WM_LBUTTONUP, 0, corner);
    e.state.borrow_mut().show = false;
}

#[test]
fn crop_uses_the_release_position_even_without_a_move() {
    let e = animated_editor(false);
    click(&e, ControlId::Crop);
    let r = e.state.borrow().crop_on_screen().unwrap();
    let corner = Point {
        x: r.right,
        y: r.bottom,
    };
    send(&e, WM_LBUTTONDOWN, MK_LBUTTON, corner);
    send(
        &e,
        WM_LBUTTONUP,
        0,
        Point {
            x: corner.x - 16,
            y: corner.y - 20,
        },
    );
    key(&e, EditorKey::Enter);
    assert_eq!(e.crop(), Some(rect(0, 0, 384, 280)));
    key(&e, EditorKey::Undo);
    assert_eq!(e.crop(), None);
    key(&e, EditorKey::Redo);
    assert_eq!(e.crop(), Some(rect(0, 0, 384, 280)));
}

fn animated_editor(on: bool) -> Editor {
    snip_win::set_dpi_awareness().unwrap();
    let e = Editor::open_with(
        pattern(400, 300),
        None,
        EditorOptions {
            show: false,
            auto_copy: false,
            text: true,
            animations: Some(on),
            ..EditorOptions::default()
        },
    )
    .unwrap();
    e.state.borrow_mut().copy_text = record_text;
    e
}

fn only_shape(e: &Editor) -> snip_draw::Shape {
    match e.document().objects().next() {
        Some((_, snip_draw::Object::Shape(s))) => *s,
        other => panic!("{other:?}"),
    }
}

/// With a shape selected, the arrows move it
/// by a picture pixel (Ctrl: 10), Alt and the arrows turn it, Shift and the arrows
/// resize it; each press is an undo step, a held key's repeats join it.
#[test]
fn the_arrows_move_turn_and_resize_the_selected_shape() {
    use windows::Win32::UI::Input::KeyboardAndMouse::{VK_DOWN, VK_LEFT, VK_RIGHT};
    let e = plain_editor(None, false);
    click(&e, ControlId::Shapes);
    let (a, b) = (over(&e, 50.0, 20.0), over(&e, 150.0, 80.0));
    send(&e, WM_LBUTTONDOWN, MK_LBUTTON, a);
    send(&e, WM_MOUSEMOVE, MK_LBUTTON, b);
    send(&e, WM_LBUTTONUP, 0, b);
    let s0 = only_shape(&e);
    press_with(&e, VK_RIGHT, &[], false, false);
    press_with(&e, VK_RIGHT, &[], false, true);
    assert_eq!(only_shape(&e).a.x, s0.a.x + 2.0);
    press_with(&e, VK_LEFT, &[VK_CONTROL], false, false);
    assert_eq!(only_shape(&e).a.x, s0.a.x - 8.0);
    press_with(&e, VK_DOWN, &[VK_SHIFT], false, false);
    let s = only_shape(&e);
    assert_eq!((s.b.y - s.a.y).abs(), (s0.b.y - s0.a.y).abs() + 1.0);
    press_with(&e, VK_RIGHT, &[], true, false);
    assert!((only_shape(&e).angle.to_degrees() - 1.0).abs() < 1e-3);
    // Four presses, four steps (the repeat joined the first).
    for _ in 0..4 {
        key(&e, EditorKey::Undo);
    }
    assert_eq!(only_shape(&e), s0);
    // The shape repainted where it went: the drawing's revision moved.
    let before = e.state.borrow().markup.revision();
    press_with(&e, VK_DOWN, &[], false, false);
    assert_ne!(e.state.borrow().markup.revision(), before);
}

fn row_focus(e: &Editor) -> Option<ControlId> {
    e.state.borrow().row_focus
}

/// Tab walks the command row's buttons (and back to the picture after the
/// last), the arrows move along it, Enter or Space presses the focused button; the
/// focus ring shows in the row's picture.
#[test]
fn tab_and_the_arrows_walk_the_command_row_and_enter_presses_the_focused_button() {
    use windows::Win32::UI::Input::KeyboardAndMouse::{VK_LEFT, VK_RIGHT, VK_SPACE, VK_TAB};
    let e = plain_editor(None, false);
    let row = |e: &Editor| e.state.borrow().markup.shown_toolbar().cloned().unwrap();
    let print = |e: &Editor| e.state.borrow().shown_now().bar;
    let unfocused = print(&e);
    press_key(&e, VK_TAB.0);
    let first = row(&e).next_focus(None, false);
    assert_eq!(row_focus(&e), Some(first));
    assert_ne!(print(&e), unfocused, "the focus ring repaints the row");
    press_key(&e, VK_RIGHT.0);
    assert_eq!(row_focus(&e), Some(row(&e).next_focus(Some(first), false)));
    press_key(&e, VK_LEFT.0);
    assert_eq!(row_focus(&e), Some(first));
    // Shift+Tab from the first button: back to the picture.
    press_with(&e, VK_TAB, &[VK_SHIFT], false, false);
    assert_eq!(row_focus(&e), None);
    // Space on the Shapes button chooses the tool, as a click does.
    for _ in 0..40 {
        press_key(&e, VK_TAB.0);
        if row_focus(&e) == Some(ControlId::Shapes) {
            break;
        }
    }
    press_key(&e, VK_SPACE.0);
    assert!(matches!(e.tool(), Tool::Shape(_)), "{:?}", e.tool());
    // A press with the mouse hides the focus.
    send(&e, WM_LBUTTONDOWN, MK_LBUTTON, over(&e, 10.0, 10.0));
    send(&e, WM_LBUTTONUP, 0, over(&e, 10.0, 10.0));
    assert_eq!(row_focus(&e), None);
}

/// Enter on
/// the focused Crop button starts cropping with the crop bar focused; once the focus
/// is back on the picture, the arrows move the crop area within the picture, Shift
/// and the arrows resize it, and Enter applies it.
#[test]
fn the_arrows_move_and_resize_the_crop_area() {
    use windows::Win32::UI::Input::KeyboardAndMouse::{VK_LEFT, VK_RIGHT, VK_TAB, VK_UP};
    let e = plain_editor(None, false);
    let live = |e: &Editor| e.state.borrow().crop;
    for _ in 0..40 {
        press_key(&e, VK_TAB.0);
        if row_focus(&e) == Some(ControlId::Crop) {
            break;
        }
    }
    press_key(&e, VK_RETURN.0);
    assert_eq!(live(&e), Some(rect(0, 0, 200, 100)));
    let focus = row_focus(&e).expect("the crop bar keeps the focus");
    let bar = e.state.borrow().markup.shown_toolbar().cloned().unwrap();
    assert!(bar.controls.iter().any(|c| c.id == focus), "{focus:?}");
    for _ in 0..40 {
        if row_focus(&e).is_none() {
            break;
        }
        press_key(&e, VK_TAB.0);
    }
    assert_eq!(row_focus(&e), None);
    press_with(&e, VK_LEFT, &[VK_SHIFT, VK_CONTROL], false, false);
    assert_eq!(live(&e), Some(rect(0, 0, 190, 100)));
    press_with(&e, VK_UP, &[VK_SHIFT], false, false);
    assert_eq!(live(&e), Some(rect(0, 0, 190, 99)));
    press_key(&e, VK_RIGHT.0);
    press_key(&e, VK_RIGHT.0);
    assert_eq!(live(&e), Some(rect(2, 0, 192, 99)));
    // Never out of the picture.
    press_with(&e, VK_RIGHT, &[VK_CONTROL], false, false);
    assert_eq!(live(&e), Some(rect(10, 0, 200, 99)));
    press_key(&e, VK_RETURN.0);
    assert_eq!(live(&e), None);
    assert_eq!(e.crop(), Some(rect(10, 0, 200, 99)));
}

#[test]
fn deleting_a_shape_repaints_its_rotation_handle() {
    let e = animated_editor(false);
    click(&e, ControlId::Shapes);
    send(&e, WM_LBUTTONDOWN, MK_LBUTTON, over(&e, 50., 120.));
    send(&e, WM_LBUTTONUP, 0, over(&e, 300., 200.));
    let handle = e.rotation_handle().unwrap();
    let mut s = e.state.borrow_mut();
    let mut screen = s.renderer.offscreen(s.client).unwrap();
    s.paint_into(&mut screen, None).unwrap();
    s.key(EditorKey::Delete);
    s.collect_changes();
    s.paint_into(&mut screen, Some(&s.parts)).unwrap();
    let got = screen.read_back().unwrap();
    s.paint_into(&mut screen, None).unwrap();
    let want = screen.read_back().unwrap();
    let i = (handle.y as usize * s.client.w as usize + handle.x as usize) * 4;
    assert_eq!(
        &got.bgra[i..i + 4],
        &want.bgra[i..i + 4],
        "parts: {:?}",
        s.parts
    );
}

/// The context-menu key and Shift+F10 (Windows sends WM_CONTEXTMENU with no
/// point) open the right-click menu at the selected shape, its first item focused; the
/// arrows move in it and Enter picks the item.
#[test]
fn the_context_menu_key_opens_the_menu_and_the_keys_use_it() {
    use windows::Win32::UI::Input::KeyboardAndMouse::{VK_DOWN, VK_UP};
    use windows::Win32::UI::WindowsAndMessaging::WM_CONTEXTMENU;
    // The six-row menu opens above a selection near the bottom.
    // Leave room below this shape to check its top-left anchor.
    let e = editor_with_text(pattern(400, 600));
    click(&e, ControlId::Shapes);
    let (a, b) = (over(&e, 50.0, 20.0), over(&e, 150.0, 80.0));
    send(&e, WM_LBUTTONDOWN, MK_LBUTTON, a);
    send(&e, WM_MOUSEMOVE, MK_LBUTTON, b);
    send(&e, WM_LBUTTONUP, 0, b);
    let hwnd = e.state.borrow().hwnd;
    // SAFETY: our own window, on its thread.
    unsafe { SendMessageW(hwnd, WM_CONTEXTMENU, Some(WPARAM(0)), Some(LPARAM(-1))) };
    assert_eq!(
        e.flyout(),
        Some(FlyoutKind::Context {
            delete: true,
            undo: true,
            redo: false
        })
    );
    let flyout_focus = |e: &Editor| e.state.borrow().flyout_focus;
    assert_eq!(flyout_focus(&e), Some(ControlId::MenuCopy));
    // At the shape: its top-left corner inside the shape's box on screen.
    let at = e
        .state
        .borrow()
        .markup
        .flyout
        .as_ref()
        .map(|f| f.rect)
        .unwrap();
    assert!(
        at.left >= a.x && at.left <= b.x && at.top >= a.y && at.top <= b.y,
        "{at:?}"
    );
    // Up from the first item wraps to the last enabled one (Redo is disabled).
    press_key(&e, VK_UP.0);
    assert_eq!(flyout_focus(&e), Some(ControlId::MenuUndo));
    press_key(&e, VK_DOWN.0);
    assert_eq!(flyout_focus(&e), Some(ControlId::MenuCopy));
    press_key(&e, VK_UP.0);
    press_key(&e, VK_RETURN.0);
    assert_eq!(e.flyout(), None);
    assert_eq!(
        e.document().objects().count(),
        0,
        "Undo took the shape away"
    );
}

/// The zoom flyout has a slider from "Best fit" to "Maximum zoom". A drag
/// zooms live about the canvas's centre, the slider follows a zoom made elsewhere, and
/// with the keyboard focus on it Left and Right step the zoom.
#[test]
fn the_zoom_flyout_s_slider_zooms_and_follows_the_zoom() {
    use windows::Win32::UI::Input::KeyboardAndMouse::{VK_DOWN, VK_LEFT, VK_RIGHT};
    let e = editor_with_text(pattern(400, 300));
    click(&e, ControlId::Zoom);
    let flyout = |e: &Editor| e.state.borrow().markup.flyout.clone().unwrap();
    let f = flyout(&e);
    assert_eq!(f.kind, FlyoutKind::Zoom);
    assert_eq!(f.slider_id(), ControlId::ZoomLevel);
    let s = f.slider.expect("the zoom flyout has a slider");
    assert_eq!((s.min, s.max), (0.0, snip_render::ZOOM_SLIDER_END));
    // Opened fitted, at its "Best fit" end, showing the zoom.
    let fit = e.zoom();
    assert_eq!(s.value, 0.0);
    assert_eq!(f.zoom_percent, Some((fit * 100.0).round() as u32));
    // Dragged past its right end: maximum zoom, the canvas's centre kept.
    let middle = |e: &Editor| {
        let s = e.state.borrow();
        s.picture_at(Point {
            x: s.canvas_centre().x as i32,
            y: s.canvas_centre().y as i32,
        })
    };
    let before = middle(&e);
    let thumb = centre(s.thumb);
    send(&e, WM_LBUTTONDOWN, MK_LBUTTON, thumb);
    let mid = Point {
        x: (s.track.left + s.track.right) / 2,
        y: thumb.y,
    };
    send(&e, WM_MOUSEMOVE, MK_LBUTTON, mid);
    let halfway = e.zoom();
    assert!(halfway > fit && halfway < MAX_ZOOM, "{halfway}");
    let end = Point {
        x: s.track.right + 60,
        y: thumb.y + 40,
    };
    send(&e, WM_MOUSEMOVE, MK_LBUTTON, end);
    send(&e, WM_LBUTTONUP, 0, end);
    assert_eq!(e.zoom(), MAX_ZOOM);
    let after = middle(&e);
    assert!(
        (after.x - before.x).abs() < 1.0 && (after.y - before.y).abs() < 1.0,
        "{before:?} -> {after:?}"
    );
    let f = flyout(&e);
    assert_eq!(f.slider.unwrap().value, snip_render::ZOOM_SLIDER_END);
    assert_eq!(f.zoom_percent, Some(800));
    // Ctrl+minus: the open slider follows.
    key(&e, EditorKey::ZoomOut);
    let s = flyout(&e).slider.unwrap();
    assert!((s.value - zoom_slider_position(e.zoom(), fit)).abs() < 1e-3);
    assert!(s.value < snip_render::ZOOM_SLIDER_END);
    // The keyboard: the slider is the flyout's first stop; Left and Right step the zoom.
    press_key(&e, VK_DOWN.0);
    assert_eq!(e.state.borrow().flyout_focus, Some(ControlId::ZoomLevel));
    let z = e.zoom();
    press_key(&e, VK_LEFT.0);
    assert!((e.zoom() - z / ZOOM_STEP).abs() < 1e-3, "{}", e.zoom());
    press_key(&e, VK_RIGHT.0);
    assert!((e.zoom() - z).abs() < 1e-3);
    assert_eq!(e.state.borrow().flyout_focus, Some(ControlId::ZoomLevel));
    // Down leaves it for the items.
    press_key(&e, VK_DOWN.0);
    assert_eq!(e.state.borrow().flyout_focus, Some(ControlId::ZoomIn));
    assert!((e.zoom() - z).abs() < 1e-3);
}

/// The pen flyout's thickness slider is a stop of its Tab order, after
/// the swatches; Right steps the pen's width live, End and Home send it to the ends.
#[test]
fn tab_reaches_the_pen_s_thickness_slider_and_the_keys_set_it() {
    use windows::Win32::UI::Input::KeyboardAndMouse::{VK_END, VK_HOME, VK_RIGHT, VK_TAB};
    let e = plain_editor(None, false);
    let width = |e: &Editor| e.state.borrow().markup.tools.style().pen.1;
    let flyout_focus = |e: &Editor| e.state.borrow().flyout_focus;
    for _ in 0..40 {
        press_key(&e, VK_TAB.0);
        if row_focus(&e) == Some(ControlId::Pen) {
            break;
        }
    }
    // The first press chooses the pen, the second opens its flyout.
    press_key(&e, VK_RETURN.0);
    if e.flyout().is_none() {
        press_key(&e, VK_RETURN.0);
    }
    assert_eq!(e.flyout(), Some(FlyoutKind::Pen));
    for _ in 0..40 {
        if flyout_focus(&e) == Some(ControlId::Thickness) {
            break;
        }
        press_key(&e, VK_TAB.0);
    }
    assert_eq!(flyout_focus(&e), Some(ControlId::Thickness));
    let w = width(&e);
    press_key(&e, VK_RIGHT.0);
    assert_eq!(width(&e), w + 1.0);
    let shown = |e: &Editor| e.state.borrow().markup.flyout.as_ref().unwrap().slider;
    assert_eq!(shown(&e).map(|s| s.value), Some(w + 1.0));
    assert_eq!(flyout_focus(&e), Some(ControlId::Thickness));
    press_key(&e, VK_END.0);
    assert_eq!(width(&e), 12.0);
    press_key(&e, VK_HOME.0);
    assert_eq!(width(&e), 1.0);
    assert_eq!(e.flyout(), Some(FlyoutKind::Pen));
}

/// Enter on the focused Undo that empties the history leaves the focus
/// on Redo, not on the now disabled Undo (WinUI moves it off a disabled control).
#[test]
fn undo_disabled_by_its_own_press_hands_the_focus_to_redo() {
    use windows::Win32::UI::Input::KeyboardAndMouse::VK_TAB;
    let e = plain_editor(None, false);
    click(&e, ControlId::Shapes);
    let (a, b) = (over(&e, 50.0, 20.0), over(&e, 150.0, 80.0));
    send(&e, WM_LBUTTONDOWN, MK_LBUTTON, a);
    send(&e, WM_MOUSEMOVE, MK_LBUTTON, b);
    send(&e, WM_LBUTTONUP, 0, b);
    for _ in 0..40 {
        press_key(&e, VK_TAB.0);
        if row_focus(&e) == Some(ControlId::Undo) {
            break;
        }
    }
    assert_eq!(row_focus(&e), Some(ControlId::Undo));
    press_key(&e, VK_RETURN.0);
    assert_eq!(e.document().objects().count(), 0);
    assert_eq!(row_focus(&e), Some(ControlId::Redo));
}

/// An opening flyout and a toast coming in end at a frame that shows them whole: all of
/// a frame, what it paints and whether another follows, is worked out at one time. The
/// frames' clock runs an hour ahead here, so anything of a frame that read the real one
/// would never move.
#[test]
fn an_opening_flyout_and_a_toast_come_to_rest_whole() {
    const HOUR: Duration = Duration::from_secs(3_600);
    let e = animated_editor(true);
    let clock = std::cell::Cell::new(Instant::now() + HOUR);
    let picture = || {
        let s = e.state.borrow();
        let size = s.target.as_ref().unwrap().size();
        let mut whole = s.renderer.offscreen(size).unwrap();
        s.paint_into(&mut whole, None).unwrap();
        whole.read_back().unwrap()
    };
    for toast in [false, true] {
        snip_render::assert_last_frame_is_settled(
            if toast {
                "the editor's toast"
            } else {
                "the editor's flyout"
            },
            Duration::from_secs(1),
            &(1.0, 1.0),
            || {
                // Each run its own ten seconds, the one before long over.
                clock.set(clock.get() + Duration::from_secs(10));
                e.state.borrow_mut().frame_clock = Some(clock.get());
                if toast {
                    let mut s = e.state.borrow_mut();
                    s.toast = None;
                    s.show_toast(ToastKind::Note, "There was no text detected".into());
                } else {
                    if e.flyout().is_some() {
                        press_key(&e, VK_ESCAPE.0);
                        e.state.borrow_mut().paint_now().unwrap();
                        clock.set(clock.get() + Duration::from_secs(1));
                        e.state.borrow_mut().frame_clock = Some(clock.get());
                        e.state.borrow_mut().paint_now().unwrap();
                    }
                    click(&e, ControlId::Pen);
                    if e.flyout().is_none() {
                        click(&e, ControlId::Pen);
                    }
                    assert_eq!(e.flyout(), Some(FlyoutKind::Pen));
                }
                (true, clock.get())
            },
            |first, now| {
                let mut s = e.state.borrow_mut();
                s.frame_clock = Some(now);
                if !std::mem::take(first) && !s.deferred {
                    return None;
                }
                s.present_immediate_next = true;
                s.paint_now().unwrap();
                Some(if toast {
                    let t = s.toast_shown().unwrap();
                    assert!(t.opacity < 255 || t.offset == 0);
                    (f32::from(t.opacity) / 255.0, 1.0)
                } else {
                    s.flyout_appear()
                        .map_or((1.0, 1.0), |a| (a.opacity, a.slide))
                })
            },
        );
        // And so it paints: as with "Animation effects" off.
        let last = picture();
        e.state.borrow_mut().animations_changed(false);
        assert!(picture() == last, "toast: {toast}");
        e.state.borrow_mut().animations_changed(true);
        if !toast {
            press_key(&e, VK_ESCAPE.0);
        }
    }
}

#[test]
fn alt_space_passes_through_without_firing_focused_controls() {
    use windows::Win32::UI::Input::KeyboardAndMouse::VK_SPACE;
    let e = picker_editor(false, PickerCopyFormat::Last);
    let alt_space = || {
        hold_keys_for_tests(&[]);
        let result = e.state.borrow_mut().handle(
            WM_SYSKEYDOWN,
            WPARAM(usize::from(VK_SPACE.0)),
            LPARAM(1 | (1 << 29)),
        );
        assert_eq!(result, None);
    };
    e.mark_modified_for_tests();
    let rev = e.state.borrow().markup.doc.revision();
    e.state.borrow_mut().markup.refresh_toolbar();
    e.state.borrow_mut().row_focus = Some(ControlId::Undo);
    alt_space();
    assert_eq!(e.state.borrow().markup.doc.revision(), rev);
    press_key(&e, VK_SPACE.0);
    assert_ne!(e.state.borrow().markup.doc.revision(), rev);

    click(&e, ControlId::More);
    e.state.borrow_mut().focus_flyout(None);
    alt_space();
    assert!(e.flyout().is_some());
    press_key(&e, VK_ESCAPE.0);
    click(&e, ControlId::ColorPick);
    e.state.borrow_mut().picker.as_mut().unwrap().focus = Some(ControlId::Back);
    alt_space();
    assert!(e.picker_bar().is_some());
}

fn toast_test_editor(animations: bool, with_qr: bool) -> (Editor, snip_render::Target, HANDLE) {
    let e = Editor::open_with(
        pattern(800, if with_qr { 2000 } else { 600 }),
        None,
        EditorOptions {
            show: false,
            auto_copy: true,
            text: with_qr,
            animations: Some(animations),
            ..EditorOptions::default()
        },
    )
    .unwrap();
    if with_qr {
        {
            let mut s = e.state.borrow_mut();
            s.text = TextActions::with_submit(true, keep_job);
            s.zoom.factor = 2.0;
            s.pan = PointF::default();
        }
        click(&e, ControlId::ScanText);
        let (job, reply) = JOBS
            .with(|j| j.borrow_mut().pop())
            .expect("Scan text started a scan");
        reply(Done {
            token: job.token,
            text: Ok(snip_text::Recognised::default()),
            qr: vec![snip_ocr::QrHit {
                text: "https://example.com".into(),
                rect: rect(150, 0, 250, 5),
            }],
        });
        pump();
    }
    let settled = Instant::now() + Duration::from_secs(2);
    {
        let mut s = e.state.borrow_mut();
        s.frame_clock = Some(settled);
        s.schedule();
        while s.deferred {
            s.paint_now().unwrap();
        }
    }
    let (screen, mine) = {
        let mut s = e.state.borrow_mut();
        let size = s.target.as_ref().unwrap().size();
        let mut screen = s.renderer.offscreen(size).unwrap();
        s.paint_into(&mut screen, None).unwrap();
        s.presented = Some(Vec::new());
        let mine = s.target.as_ref().and_then(Target::frame_waitable).unwrap();
        (screen, mine)
    };
    assert!(e.frame_waits().is_none(), "settled editor should be idle");
    (e, screen, mine)
}

fn assert_toast_frame_matches(
    e: &Editor,
    screen: &mut snip_render::Target,
    mine: HANDLE,
    label: &str,
) {
    let wait = e
        .frame_waits()
        .unwrap_or_else(|| panic!("{label}: toast must queue a frame"));
    assert_eq!(wait, mine, "{label}");
    e.on_frame(Some(mine));
    let parts = {
        let mut s = e.state.borrow_mut();
        match s.presented.replace(Vec::new()) {
            Some(p) if p.is_empty() => panic!("{label}: frame presented nothing"),
            p => p,
        }
    };
    let s = e.state.borrow();
    s.paint_into(screen, parts.as_deref()).unwrap();
    let mut whole = s.renderer.offscreen(screen.size()).unwrap();
    s.paint_into(&mut whole, None).unwrap();
    assert_eq!(
        screen.read_back().unwrap(),
        whole.read_back().unwrap(),
        "{label}: presented region missed toast or moved chips"
    );
}

#[test]
fn external_and_timer_toasts_paint_without_animations_and_redraw_moved_chips() {
    let (e, mut screen, mine) = toast_test_editor(false, false);
    e.say_pinned();
    assert_toast_frame_matches(&e, &mut screen, mine, "say_pinned");
    assert!(e.frame_waits().is_none());
    e.say_pin_failed();
    assert_toast_frame_matches(&e, &mut screen, mine, "say_pin_failed");
    assert!(e.frame_waits().is_none());
    e.folder_failed();
    assert_toast_frame_matches(&e, &mut screen, mine, "folder_failed");
    assert!(e.frame_waits().is_none());

    let (e, mut screen, mine) = toast_test_editor(false, false);
    let start = Instant::now();
    {
        let mut s = e.state.borrow_mut();
        s.frame_clock = Some(start);
        s.copy_hold = AUTO_COPY_HOLD;
        redact_step(&mut s, redaction(20.0));
        s.schedule();
        s.paint_into(&mut screen, None).unwrap();
        s.presented = Some(Vec::new());
        s.frame_clock = Some(start + AUTO_COPY_HOLD);
        s.fail_flatten = true;
    }
    send(&e, WM_TIMER, AUTO_COPY_TIMER, Point { x: 0, y: 0 });
    assert_eq!(e.toast().as_deref(), Some("Something went wrong"));
    assert_toast_frame_matches(&e, &mut screen, mine, "auto_copy_timer_fail_flatten");

    for animations in [false, true] {
        let (e, mut screen, mine) = toast_test_editor(animations, true);
        let before = e.state.borrow().shown_chips()[0].rect;
        e.say_pinned();
        let after = e.state.borrow().shown_chips()[0].rect;
        assert_ne!(after, before, "animations={animations}: chip should move");
        assert_toast_frame_matches(&e, &mut screen, mine, "displaced_qr_chip");
    }
}
