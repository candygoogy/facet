use super::*;
use snip_draw::{BlurLook, BlurToolLook, Object, default_style};
use snip_geometry::{Bitmap, Mode, Monitor, MonitorId, Outcome, Pointer};
use snip_render::{Backend, Renderer, flatten};

const MONITOR: Rect = Rect {
    left: 0,
    top: 0,
    right: 1600,
    bottom: 1000,
};

fn layout() -> Layout {
    Layout::new(vec![Monitor {
        id: MonitorId(1),
        bounds: MONITOR,
        scale_percent: 100,
        hdr: false,
    }])
    .unwrap()
}

fn at(x: i32, y: i32) -> Point {
    Point { x, y }
}

/// A rectangle selected from `a` to `b` (the last pixel included).
fn selected(a: Point, b: Point) -> Selection {
    let mut s = Selection::new(Mode::Rectangle, layout(), Vec::new(), 8);
    s.on_pointer(Pointer::Down(a));
    s.on_pointer(Pointer::Move(b));
    let outcome = s.on_pointer(Pointer::Up(b));
    assert!(matches!(outcome, Outcome::Selected(_)), "{outcome:?}");
    s
}

fn markup_for(sel: &Selection) -> Markup {
    let mut m = Markup::new(MONITOR, default_style());
    if let Some(Region::Rect(r)) = sel.region() {
        m.place_toolbar(&layout(), *r);
    }
    m
}

fn button(m: &Markup, id: ControlId) -> Point {
    let r = m
        .shown_toolbar()
        .unwrap()
        .controls
        .iter()
        .find(|c| c.id == id)
        .unwrap()
        .rect;
    at((r.left + r.right) / 2, (r.top + r.bottom) / 2)
}

/// A click on toolbar button `id`, through the routing as the overlay does it.
fn click(m: &mut Markup, sel: &Selection, id: ControlId) {
    let p = button(m, id);
    assert_eq!(
        m.route_pointer(sel, p, PointerKind::Down, Mods::default()),
        Route::ToToolbar(id)
    );
    assert_eq!(
        m.route_pointer(sel, p, PointerKind::Up, Mods::default()),
        Route::ToToolbar(id)
    );
    m.click_toolbar(id, &layout());
}

/// Pick a tool on a 400 by 300 selection starting at (100, 100).
fn with_tool(tool: ControlId) -> (Selection, Markup) {
    let sel = selected(at(100, 100), at(499, 399));
    let mut m = markup_for(&sel);
    click(&mut m, &sel, tool);
    (sel, m)
}

const NO: Mods = Mods { shift: false };

fn drag(m: &mut Markup, sel: &Selection, a: Point, b: Point) -> Route {
    m.route_pointer(sel, a, PointerKind::Down, NO);
    m.route_pointer(sel, b, PointerKind::Move, NO);
    m.route_pointer(sel, b, PointerKind::Up, NO)
}

fn quick_caption() -> Markup {
    let sel = selected(at(100, 100), at(1200, 700));
    let mut m = markup_for(&sel);
    click(&mut m, &sel, ControlId::AddText);
    for kind in [PointerKind::Down, PointerKind::Up] {
        m.route_pointer(&sel, at(350, 350), kind, NO);
    }
    for unit in "one".encode_utf16() {
        m.label_char(unit);
    }
    m.label_key(0x0d, false, true, false);
    for unit in "私🌱".encode_utf16() {
        m.label_char(unit);
    }
    m.label_key(0x41, true, false, false);
    m
}

#[test]
fn ime_partial_result_then_cancel_and_undo_restore_rich_selection() {
    let mut m = quick_caption();
    let original = draft(&m);
    m.start_composition();
    m.start_composition();
    m.compose("", "ni", 2);
    m.compose("你", "🌱hao", 1);
    assert_eq!(draft(&m).caret, Some("你".len()));
    m.compose("", "🌱hao", 3);
    assert_eq!(draft(&m).text, "你🌱hao");
    assert_eq!(draft(&m).caret, Some("你🌱h".len()));
    m.compose("", "", 0);
    assert_eq!(draft(&m).text, "你");
    assert_eq!(m.compose("", "", 0), Effect::None);
    m.label_key(0x5a, true, false, false);
    assert_eq!(draft(&m), original);
    m.label_key(0x59, true, false, false);
    assert_eq!(draft(&m).text, "你");
    m.compose("好", "", 0);
    m.compose("", "", 0);
    assert_eq!(draft(&m).text, "你好");
    assert!(!m.doc.can_undo());
}

#[test]
fn ime_interrupted_draft_keeps_text_without_leaking_the_caret() {
    use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::*;
    for msg in [
        WM_KILLFOCUS,
        WM_ACTIVATE,
        WM_DISPLAYCHANGE,
        WM_INPUTLANGCHANGE,
        WM_CLOSE,
        WM_IME_SETCONTEXT,
        WM_LBUTTONDOWN,
        crate::uia::WM_UIA_ACT,
    ] {
        let mut m = quick_caption();
        m.compose("", "にほん", 2);
        assert!(m.ime_caret().is_some());
        assert_eq!(
            crate::ime::message(HWND::default(), &mut m, msg, WPARAM(0), LPARAM(0)),
            None
        );
        assert!(!m.composing());
        m.compose("", "", 0);
        let doc = m.take_drawing().unwrap();
        let (_, Object::Text(t)) = doc.objects().next().unwrap() else {
            panic!()
        };
        assert_eq!(t.text, "にほん");
        assert_eq!((t.caret, t.selection), (None, None));
    }
}

#[test]
fn quick_caption_copy_and_cut_leave_the_selection_until_the_owner_answers() {
    let mut m = quick_caption();
    for key in *b"CX" {
        m.label_key(key.into(), true, false, false);
        assert_eq!(m.take_caption_copy().as_deref(), Some("one\r\n私🌱"));
        assert!(m.take_caption_copy().is_none());
        assert_eq!(draft(&m).text, "one\n私🌱");
        assert_eq!(draft(&m).selection, Some(0));
    }
}

#[test]
fn a_quick_caption_cut_applies_only_to_the_unchanged_selection() {
    let cut = |m: &mut Markup| {
        m.label_key(b'X'.into(), true, false, false);
        assert!(m.take_caption_copy().is_some());
    };
    let mut m = quick_caption();
    cut(&mut m);
    m.label_key(0x25, false, true, false); // Shift+Left, a different selection.
    let changed = draft(&m);
    assert_eq!(m.caption_copied(), Effect::None);
    assert_eq!(draft(&m), changed);

    m.label_key(b'A'.into(), true, false, false);
    cut(&mut m);
    m.label_key(b'C'.into(), true, false, false);
    assert!(m.take_caption_copy().is_some());
    assert_eq!(m.caption_copied(), Effect::None);
    assert_eq!(draft(&m).text, "one\n私🌱");

    cut(&mut m);
    assert_eq!(m.caption_copied(), Effect::Redraw);
    assert!(draft(&m).text.is_empty());
    m.label_key(b'Z'.into(), true, false, false);
    assert_eq!(draft(&m).text, "one\n私🌱");
    assert_eq!(draft(&m).selection, Some(0));

    cut(&mut m);
    m.label_char(b'z'.into());
    assert_eq!(m.caption_copied(), Effect::None);
    assert_eq!(draft(&m).text, "z");
}

fn editor_caption() -> Markup {
    let mut m = Markup::for_editor(MONITOR, default_style(), 100, MONITOR.right);
    m.choose_tool(Tool::Text);
    let point = at(180, 260);
    m.begin_label(point, centre(point), MONITOR, false);
    m.end_label_drag();
    for unit in "one".encode_utf16() {
        m.label_char(unit);
    }
    m.label_key(0x0d, false, true, false);
    for unit in "私🌱".encode_utf16() {
        m.label_char(unit);
    }
    m.label_key(0x41, true, false, false);
    m
}

#[test]
fn editor_caption_paste_replaces_the_selection_and_undo_restores_it() {
    let mut m = editor_caption();
    let selected = draft(&m);
    m.read_clipboard_text = || Some("first\r\nsecond\r🌱".into());
    m.label_key(b'V'.into(), true, false, false);
    assert_eq!(draft(&m).text, "first\nsecond\n🌱");
    m.label_key(b'Z'.into(), true, false, false);
    assert_eq!(draft(&m), selected);
}

#[test]
fn annotation_formats_only_the_selected_range_and_commits_one_edit() {
    use ControlId::Format;
    use snip_render::{FormatAction::*, FormatMenu};
    let (sel, mut m) = with_tool(ControlId::AddText);
    let point = at(140, 180);
    drag(&mut m, &sel, point, point);
    for unit in "one two".encode_utf16() {
        m.label_char(unit);
    }
    for _ in 0..3 {
        m.label_key(0x25, false, true, false);
    }
    flyout_click(&mut m, &sel, Format(Open(FormatMenu::Font)));
    for unit in "sEgOe uI".encode_utf16() {
        m.label_char(unit);
    }
    assert_eq!(
        snip_render::caption_fonts()[m.format.font_index],
        "Segoe UI"
    );
    assert_eq!(m.format.font_prefix, 8);
    m.label_key(0x08, false, false, false);
    assert_eq!(m.format.font_prefix, 7);
    assert!(m.format_wheel(-120));
    assert_eq!(m.format.font_prefix, 0);
    let face = snip_render::caption_fonts()[m.format.font_index].as_str();
    for id in [
        Format(Font(m.format.font_index as u32)),
        Format(Bold),
        Format(Italic),
        Format(Underline),
        Format(Open(FormatMenu::Ink)),
        ControlId::Swatch(3),
        Format(Open(FormatMenu::Marker)),
        ControlId::Swatch(5),
        Format(Open(FormatMenu::Paragraph)),
        Format(Align(snip_draw::Alignment::Center)),
    ] {
        let at = flyout_control(&m, id);
        assert!(m.keeps_label(at, centre(at)));
        flyout_click(&mut m, &sel, id);
        assert!(m.editing_label() && !m.doc.can_undo());
    }
    flyout_click(&mut m, &sel, Format(Open(FormatMenu::Size)));
    for digit in "41".encode_utf16() {
        m.label_char(digit);
    }
    m.label_key(0x0d, false, false, false);
    assert!(m.editing_label());
    assert_eq!(m.finish_label(true), Effect::Changed);
    {
        let Object::Text(t) = m.doc.objects().next().unwrap().1 else {
            panic!()
        };
        assert_eq!(t.text, "one two");
        assert!(!t.plain && !t.style.bold && t.style.highlight.is_none());
        assert_eq!(t.alignment, snip_draw::Alignment::Center);
        assert_eq!(t.changes.len(), 1);
        let s = t.style_at(4);
        assert!(s.bold && s.italic && s.underline);
        assert_eq!((s.family, s.size), (face, 41));
        assert_eq!(s.color, PALETTE[3].color);
        assert_eq!(s.highlight, Some(PALETTE[5].color));
        assert!(t.caret.is_none() && t.selection.is_none());
    }
    assert!(m.doc.undo());
    assert!(!m.doc.can_undo());
}

#[test]
fn annotation_vertical_navigation_recovers_the_column_after_a_short_row() {
    let (sel, mut m) = with_tool(ControlId::AddText);
    let point = at(145, 165);
    drag(&mut m, &sel, point, point);
    for unit in "abcd\nx\nabcd".encode_utf16() {
        if unit == 10 {
            m.label_key(0x0d, false, true, false);
        } else {
            m.label_char(unit);
        }
    }
    m.label_key(0x25, false, false, false); // before the final d
    m.label_key(0x26, false, true, false);
    assert_eq!(draft(&m).caret, Some(6)); // end of the short row
    m.label_key(0x26, false, true, false);
    let t = draft(&m);
    assert_eq!((t.selection, t.caret), (Some(10), Some(3)));
    m.label_key(0x28, false, true, false);
    m.label_key(0x28, false, true, false);
    assert_eq!(draft(&m).caret, Some(10));
}

#[test]
fn annotation_double_click_selects_the_hit_word_and_drags_in_whole_words() {
    let (sel, mut m) = with_tool(ControlId::AddText);
    let point = at(140, 180);
    drag(&mut m, &sel, point, point);
    for unit in "one café three".encode_utf16() {
        m.label_char(unit);
    }
    let Object::Text(t) = m.tools.in_progress().unwrap() else {
        panic!()
    };
    // Hit the trailing half of the last letter, where a single click would
    // put the insertion point immediately before the space.
    let hit = |byte| {
        let y = ((t.rect.top + t.rect.bottom) / 2.) as i32;
        let x = (t.rect.left as i32..t.rect.right as i32)
            .find(|&x| {
                snip_render::caption_hit(
                    t,
                    PointF {
                        x: x as f32,
                        y: y as f32,
                    },
                )
                .caret
                    == byte
            })
            .unwrap();
        at(x, y)
    };
    let (left, word, right) = (hit(1), hit(9), hit(12));
    let selected = |m: &Markup| {
        let Object::Text(t) = m.tools.in_progress().unwrap() else {
            panic!()
        };
        let (a, b) = (t.selection.unwrap(), t.caret.unwrap());
        t.text[a.min(b)..a.max(b)].to_owned()
    };
    drag(&mut m, &sel, word, word);
    assert_eq!(selected(&m), "");
    m.route_pointer(&sel, word, PointerKind::Down, NO);
    assert_eq!(selected(&m), "café");
    // Wobbling over the same word must not rebuild the preview.
    assert_eq!(
        m.route_pointer(&sel, at(word.x - 1, word.y), PointerKind::Move, NO),
        Route::ToTool(Effect::None)
    );
    m.route_pointer(&sel, left, PointerKind::Move, NO);
    assert_eq!(selected(&m), "one café");
    m.route_pointer(&sel, right, PointerKind::Move, NO);
    assert_eq!(selected(&m), "café three");
    m.route_pointer(&sel, word, PointerKind::Up, NO);
    assert_eq!(selected(&m), "café");
    m.label_char(u16::from(b'X'));
    let Object::Text(t) = m.tools.in_progress().unwrap() else {
        panic!()
    };
    assert_eq!(t.text, "one X three");
}

#[test]
fn annotation_triple_click_selects_a_wrapped_paragraph_and_shift_click_extends_it() {
    let (sel, mut m) = with_tool(ControlId::AddText);
    drag(&mut m, &sel, at(175, 155), at(270, 155));
    let paragraph = "one two three";
    for unit in paragraph.encode_utf16() {
        m.label_char(unit);
    }
    m.label_key(0x0d, false, true, false);
    m.label_char(u16::from(b'X'));
    let t = draft(&m);
    let first = at(t.rect.left as i32 + 4, (t.rect.top + t.em() * 0.7) as i32);
    for _ in 0..3 {
        drag(&mut m, &sel, first, first);
    }
    let range = |m: &Markup| {
        let t = draft(m);
        t.text[t.selection.unwrap()..t.caret.unwrap()].to_owned()
    };
    assert_eq!(range(&m), paragraph);
    let last = at(
        t.rect.right as i32 - 2,
        (t.rect.bottom - t.em() * 0.7) as i32,
    );
    for k in [PointerKind::Down, PointerKind::Up] {
        m.route_pointer(&sel, last, k, Mods { shift: true });
    }
    assert_eq!(range(&m), t.text);
}

#[test]
fn annotation_altgr_characters_do_not_trigger_control_shortcuts() {
    use snip_render::{FormatAction, FormatMenu};
    let (sel, mut m) = with_tool(ControlId::AddText);
    flyout_click(
        &mut m,
        &sel,
        ControlId::Format(FormatAction::Open(FormatMenu::Font)),
    );
    assert!(m.format_field() && !m.editing_label());
    for key in b"SCZ" {
        assert!(matches!(
            m.label_key(u16::from(*key), true, false, true),
            Some(Effect::None)
        ));
    }
    m.label_key(0x1b, false, false, false);
    let point = at(140, 180);
    drag(&mut m, &sel, point, point);
    m.label_char(u16::from(b'!'));
    // Windows reports Ctrl+Alt for AltGr. Replay the key and translated
    // character separately, as on a Polish keyboard, without switching layouts.
    for (key, ch) in [(b'A', 'ą'), (b'S', 'ś'), (b'Z', 'ż'), (b'X', 'ź')] {
        assert!(matches!(
            m.label_key(u16::from(key), true, false, true),
            Some(Effect::None)
        ));
        m.label_char(ch as u16);
    }
    assert_eq!(draft(&m).text, "!ąśżź");
}

#[test]
fn annotation_navigation_and_deletion_keep_graphemes_whole() {
    let (sel, mut m) = with_tool(ControlId::AddText);
    let point = at(140, 180);
    drag(&mut m, &sel, point, point);
    for unit in "e\u{301}👩‍💻!".encode_utf16() {
        m.label_char(unit);
    }
    m.label_key(0x25, false, false, false); // Left past the punctuation.
    m.label_key(0x25, false, true, false); // Shift+Left selects the joined emoji.
    let Object::Text(t) = m.tools.in_progress().unwrap() else {
        panic!()
    };
    assert_eq!(&t.text[t.caret.unwrap()..t.selection.unwrap()], "👩‍💻");
    m.label_key(0x2e, false, false, false); // Delete the selection.
    m.label_key(0x08, false, false, false); // Backspace removes the accented letter.
    let Object::Text(t) = m.tools.in_progress().unwrap() else {
        panic!()
    };
    assert_eq!(t.text, "!");
}

fn draft(m: &Markup) -> snip_draw::TextBox {
    let Some(Object::Text(t)) = m.tools.in_progress() else {
        panic!("expected an active text box")
    };
    t.clone()
}

#[test]
fn annotation_entire_edges_resize_and_corners_reflow_without_scaling() {
    let (sel, mut m) = with_tool(ControlId::AddText);
    drag(&mut m, &sel, at(160, 180), at(320, 280));
    m.label_char(u16::from(b'A'));
    let t = draft(&m);
    let f = t.edit_frame(t.handle_scale);
    for x in [f.a.x, f.b.x] {
        for y in [f.a.y, f.b.y] {
            let edge = |x: f32, y: f32| m.label_handle(PointF { x, y });
            assert_eq!(edge(x, f.a.y + 20.), Some(Handle::E));
            assert_eq!(edge(f.a.x + 20., y), Some(Handle::N));
            let dir = if (x == f.a.x) == (y == f.a.y) {
                Handle::SE
            } else {
                Handle::NE
            };
            assert_eq!(edge(x + 5., y - 5.), Some(dir));
        }
    }
    let start = at(f.b.x as i32 - 4, f.b.y as i32 - 4);
    drag(&mut m, &sel, start, at(start.x + 37, start.y - 17));
    let changed = draft(&m);
    assert_eq!(changed.frame().a, t.frame().a);
    assert_eq!(changed.rect.right, t.rect.right + 37.);
    assert_eq!(changed.rect.bottom, t.rect.bottom - 17.);
    assert_eq!(changed.style, t.style);
}

#[test]
fn dragging_the_move_grip_moves_the_caption_without_resizing_it() {
    let (sel, mut m) = with_tool(ControlId::AddText);
    drag(&mut m, &sel, at(175, 192), at(355, 277));
    m.label_char(u16::from(b'A'));
    let t = draft(&m);
    let grab = t.edit_handles(t.handle_scale).0;
    let p = at(grab.x as i32, grab.y as i32);
    drag(&mut m, &sel, p, at(p.x + 18, p.y + 29));
    let moved = draft(&m);
    assert_eq!(moved.rect.left, t.rect.left + 18.);
    assert_eq!(moved.rect.top, t.rect.top + 29.);
    assert_eq!((moved.wrap, moved.min_height), (t.wrap, t.min_height));
}

#[test]
fn annotation_context_keeps_selected_text_and_esc_restores_the_strip() {
    use snip_render::CaptionCommand as Cmd;
    let (sel, mut m) = with_tool(ControlId::AddText);
    let point = at(170, 208);
    drag(&mut m, &sel, point, point);
    for unit in "one two".encode_utf16() {
        m.label_char(unit);
    }
    m.label_key(0x41, true, false, false);
    let p = at(189, 224);
    let clip = region_for_test(&sel);
    let strip = m.flyout.as_ref().unwrap().rect;
    let over_format = at(strip.left + 12, strip.top + 10);
    m.caption_context(p, centre(p), clip, &layout(), None)
        .unwrap();
    assert!(!m.flyout.as_ref().unwrap().rect.contains(over_format));
    assert_eq!(m.pinned_format().unwrap().rect, strip);
    assert!(
        m.over_controls(over_format),
        "formatting strip lost while menu is open"
    );
    assert_eq!(draft(&m).selection, Some(0));
    assert!(m.caption_menu_key(0x20));
    assert!(m.dismiss_caption_menu());
    m.label_char(0x20);
    assert!(m.pinned_format().is_none());
    assert_eq!(draft(&m).text, "one two");
    assert!(matches!(
        m.flyout.as_ref().unwrap().kind,
        FlyoutKind::Caption(_)
    ));
    assert!(m.caption_menu_by_key(snip_render::ViewTransform::IDENTITY, &layout(), None));
    assert_eq!(draft(&m).selection, Some(0));
    flyout_click(
        &mut m,
        &sel,
        ControlId::CaptionCommand(Cmd::ClearFormatting),
    );
    assert_eq!(draft(&m).text, "one two");
    m.label_key(0x42, true, false, false);
    assert!(draft(&m).style.bold);
    click(&mut m, &sel, ControlId::Undo);
    assert!(!draft(&m).style.bold);
    click(&mut m, &sel, ControlId::Redo);
    assert!(draft(&m).style.bold);
    assert!(!m.doc.can_undo());
    let end = at(236, 224);
    m.label_key(0x27, false, false, false);
    m.caption_context(end, centre(end), clip, &layout(), None)
        .unwrap();
    assert!(m.keeps_label(at(110, 110), centre(at(110, 110))));
    let before = draft(&m);
    assert!(matches!(
        drag(&mut m, &sel, over_format, over_format),
        Route::Swallowed
    ));
    assert_eq!(draft(&m), before);
    assert!(!m.caption_menu_open());
    assert_eq!(draft(&m).text, "one two");
}

#[test]
fn annotation_lost_drag_clears_guides_and_fade_retains_only_geometry() {
    use std::time::Duration;
    let (sel, mut m) = with_tool(ControlId::AddText);
    drag(&mut m, &sel, at(160, 180), at(320, 280));
    m.label_char(b'A' as u16);
    let t = draft(&m);
    let b = t.edit_frame(t.handle_scale).b;
    let corner = at(b.x as i32, b.y as i32);
    m.route_pointer(&sel, corner, PointerKind::Down, NO);
    m.route_pointer(
        &sel,
        at(corner.x + 25, corner.y + 32),
        PointerKind::Move,
        NO,
    );
    assert_eq!(draft(&m).feedback, snip_draw::TextFeedback::Resizing);
    m.capture_lost();
    assert_eq!(draft(&m).feedback, snip_draw::TextFeedback::Idle);
    m.undo();
    assert_eq!(draft(&m), t);
    m.format_click(ControlId::Format(snip_render::FormatAction::Size(
        t.style.size,
    )));
    assert!(m.history_buttons().1);
    let start = std::time::Instant::now();
    let end = start + Duration::from_millis(120);
    assert!(m.step_caption(start, true).unwrap().1);
    assert!(!m.step_caption(end, true).unwrap().1);
    assert!(m.step_caption(end, true).is_none());
    m.finish_label(true);
    assert!(m.step_caption(end, true).unwrap().1);
    let (frame, _) = m.caption_frame().unwrap();
    assert_eq!(frame.rect, t.rect);
    assert!(frame.text.is_empty() && frame.changes.is_empty());
    m.step_caption(end, false);
    assert!(m.caption_frame().is_none());
}

/// The caption's frame fades linearly over 83 ms from what shows, both ways: ended
/// half-way in, it fades out from there on the next frame (it stalled until a falling
/// curve came down to it); begun again half-way out, it comes back from there (it
/// dropped to a quarter). Frame by frame at 60 and 240 Hz.
#[test]
fn the_caption_frame_turns_back_from_what_shows() {
    use std::time::Duration;
    for hz in [60u64, 240] {
        let frame = Duration::from_nanos(1_000_000_000 / hz);
        let (sel, mut m) = with_tool(ControlId::AddText);
        drag(&mut m, &sel, at(160, 180), at(320, 280));
        m.label_char(b'A' as u16);
        let alpha = |m: &Markup| m.caption_frame().map_or(0.0, |(_, a)| a);
        let t0 = std::time::Instant::now();
        m.step_caption(t0, true);
        assert!(
            (alpha(&m) - 0.25).abs() < 1e-4,
            "{hz} Hz: starts at a quarter"
        );
        let mut last = alpha(&m);
        let mut n = 1;
        let turned = t0 + Duration::from_millis(20);
        while t0 + frame * n < turned {
            m.step_caption(t0 + frame * n, true);
            let a = alpha(&m);
            let want = 0.25 + (frame * n).as_secs_f32() / 0.083;
            assert!((a - want).abs() < 1e-3, "{hz} Hz in {n}: {a} not {want}");
            last = a;
            n += 1;
        }
        m.finish_label(true);
        let out = t0 + frame * n;
        m.step_caption(out, true);
        let at_turn = alpha(&m);
        let one = frame.as_secs_f32() / 0.083;
        assert!(
            at_turn <= last + one + 1e-3,
            "{hz} Hz: {last} then {at_turn}"
        );
        m.step_caption(out + frame, true);
        let next = alpha(&m);
        assert!(next < at_turn, "{hz} Hz: stalls at {at_turn} (next {next})");
        // Begun again while it fades out: from where it is, not from a quarter.
        drag(&mut m, &sel, at(350, 300), at(470, 380));
        m.label_char(b'B' as u16);
        assert!(m.draft.is_some());
        m.step_caption(out + frame, true);
        let back = alpha(&m);
        assert!((back - next).abs() < 1e-4, "{hz} Hz: {next} then {back}");
        m.step_caption(out + frame * 2, true);
        assert!(alpha(&m) > back, "{hz} Hz: comes back in");
    }
}

fn region_for_test(sel: &Selection) -> Rect {
    let Some(Region::Rect(r)) = sel.region() else {
        panic!()
    };
    *r
}

#[test]
fn annotation_undo_tracks_words_geometry_and_redo_without_leaving_edit_mode() {
    let (sel, mut m) = with_tool(ControlId::AddText);
    let p = at(160, 198);
    drag(&mut m, &sel, p, p);
    for unit in "one two".encode_utf16() {
        m.label_key(
            (unit as u8).to_ascii_uppercase().into(),
            false,
            false,
            false,
        );
        m.label_char(unit);
    }
    let t = draft(&m);
    let b = t.edit_frame(t.handle_scale).b;
    drag(
        &mut m,
        &sel,
        at(b.x as i32, b.y as i32),
        at(b.x as i32 + 31, b.y as i32 + 18),
    );
    assert_ne!(draft(&m).rect, t.rect);
    m.label_key(0x5a, true, false, false);
    assert_eq!(draft(&m), t);
    m.label_key(0x5a, true, false, false);
    assert_eq!(draft(&m).text, "one ");
    m.label_key(0x5a, true, true, false);
    assert_eq!(draft(&m).text, "one two");
    m.label_char(b'!' as u16);
    assert!(!m.history_buttons().1);
    m.finish_label(true);
    assert!(m.doc.undo());
    assert!(m.doc.objects().next().is_none());
}

#[test]
fn annotation_select_double_click_and_frame_commands_keep_layers_undoable() {
    use snip_render::CaptionCommand as Cmd;
    let (sel, mut m) = with_tool(ControlId::AddText);
    let p = at(221, 210);
    drag(&mut m, &sel, p, p);
    m.label_char(b'A' as u16);
    m.finish_label(true);
    click(&mut m, &sel, ControlId::Select);
    let body = at(234, 227);
    for _ in 0..2 {
        m.check_text_click(body, centre(body), &layout());
        drag(&mut m, &sel, body, body);
    }
    let t = draft(&m);
    let f = t.edit_frame(t.handle_scale);
    let frame = at(f.b.x as i32, f.b.y as i32);
    let clip = region_for_test(&sel);
    m.caption_context(frame, centre(frame), clip, &layout(), None)
        .unwrap();
    assert!(m.pinned_format().is_some());
    flyout_click(&mut m, &sel, ControlId::CaptionCommand(Cmd::Duplicate));
    let ids = |m: &Markup| m.doc.objects().map(|(id, _)| id).collect::<Vec<_>>();
    let before = ids(&m);
    assert_eq!(before.len(), 2);
    let overlap = at(244, 235);
    m.caption_context(overlap, centre(overlap), clip, &layout(), None)
        .unwrap();
    flyout_click(&mut m, &sel, ControlId::CaptionCommand(Cmd::Backward));
    assert_eq!(ids(&m), [before[1], before[0]]);
    m.undo();
    assert_eq!(ids(&m), before);
    m.caption_context(overlap, centre(overlap), clip, &layout(), None)
        .unwrap();
    flyout_click(&mut m, &sel, ControlId::CaptionCommand(Cmd::Delete));
    assert_eq!(ids(&m), [before[0]]);
    m.undo();
    assert_eq!(ids(&m), before);
}

#[test]
fn annotation_drawn_upward_grows_along_its_rotated_vertical_axis() {
    let (sel, mut m) = with_tool(ControlId::AddText);
    drag(&mut m, &sel, at(340, 285), at(220, 205));
    m.label_char(u16::from(b'A'));
    let t = draft(&m);
    assert_eq!((t.wrap, t.min_height), (Some(120.), 80.));
    assert_eq!(t.frame().a, centre(at(220, 205)));
    let c = t.frame().centre();
    let handle = t.edit_handles(t.handle_scale).1;
    // Exact picture points exercise the editor path, independent of screen zoom.
    let stroke = |m: &mut Markup, a: PointF, b: PointF| {
        for (p, kind) in [
            (a, PointerKind::Down),
            (b, PointerKind::Move),
            (b, PointerKind::Up),
        ] {
            m.route_canvas(at(p.x as i32, p.y as i32), p, true, kind, NO);
        }
    };
    stroke(
        &mut m,
        handle,
        PointF {
            x: c.x + (c.y - handle.y),
            y: c.y + (handle.x - c.x),
        },
    );
    let rotated = draft(&m);
    let frame = rotated.edit_frame(rotated.handle_scale);
    let bottom = PointF {
        x: c.x - (frame.b.y - c.y),
        y: c.y,
    };
    assert_eq!(m.label_handle(bottom), Some(Handle::E));
    stroke(
        &mut m,
        bottom,
        PointF {
            x: bottom.x - 32.,
            y: bottom.y,
        },
    );
    let grown = draft(&m);
    assert!((grown.min_height - 112.).abs() < 0.01);
    assert_eq!(grown.wrap, t.wrap);
    let fixed = |t: &snip_draw::TextBox| {
        let frame = t.frame();
        snip_draw::rotate_about(
            PointF {
                x: frame.centre().x,
                y: frame.a.y,
            },
            frame.centre(),
            t.angle,
        )
    };
    let (a, b) = (fixed(&rotated), fixed(&grown));
    assert!((a.x - b.x).hypot(a.y - b.y) < 0.01);
    let corners = grown.edit_frame(grown.handle_scale).corners();
    let p = corners[2];
    stroke(
        &mut m,
        p,
        PointF {
            x: p.x - 16.,
            y: p.y + 24.,
        },
    );
    let wide = draft(&m);
    let fixed = wide.edit_frame(wide.handle_scale).corners()[0];
    assert!((fixed.x - corners[0].x).hypot(fixed.y - corners[0].y) < 0.01);
    assert!((wide.wrap.unwrap() - 144.).abs() < 0.01);
    assert!((wide.min_height - 128.).abs() < 0.01);
}

#[test]
fn annotation_handles_wrap_scale_turn_and_reopen_from_picture_coordinates() {
    let (sel, mut m) = with_tool(ControlId::AddText);
    let start = at(150, 205);
    drag(&mut m, &sel, start, start);
    for unit in "Two words".encode_utf16() {
        m.label_char(unit);
    }
    let t = draft(&m);
    let first = at(t.rect.left as i32 + 1, t.frame().centre().y as i32);
    assert!(
        m.label_handle(centre(first)).is_none(),
        "the first letter must be selectable"
    );
    let frame = t.edit_frame(t.handle_scale);
    let side = at(frame.b.x as i32, frame.centre().y as i32);
    drag(&mut m, &sel, side, at(side.x - 38, side.y));
    let wrapped = draft(&m);
    assert!(wrapped.rect.bottom > t.rect.bottom);
    assert_eq!(wrapped.em(), t.em());
    let corner = wrapped.edit_frame(wrapped.handle_scale).b;
    let corner = at(corner.x as i32, corner.y as i32);
    let end = at(corner.x + 20, corner.y + 20);
    for (p, k) in [
        (corner, PointerKind::Down),
        (end, PointerKind::Move),
        (end, PointerKind::Up),
    ] {
        m.route_pointer(&sel, p, k, Mods { shift: true });
    }
    let larger = draft(&m);
    assert!(larger.em() > t.em());
    let handle = larger.edit_handles(larger.handle_scale).1;
    let c = larger.frame().centre();
    drag(
        &mut m,
        &sel,
        at(handle.x as i32, handle.y as i32),
        at((c.x + c.y - handle.y) as i32, (c.y + handle.x - c.x) as i32),
    );
    let turned = draft(&m);
    assert!((turned.angle - std::f32::consts::FRAC_PI_2).abs() < 0.03);
    assert_eq!(m.finish_label(true), Effect::Changed);
    let at = PointF { x: c.x, y: c.y };
    m.route_canvas(start, at, true, PointerKind::Down, NO);
    m.route_canvas(start, at, true, PointerKind::Up, NO);
    assert_eq!(draft(&m).text, "Two words");
    m.label_key(0x41, true, false, false);
    m.label_char(u16::from(b'X'));
    assert_eq!(draft(&m).text, "X");
    m.finish_label(false);
    assert_eq!(m.doc.objects().count(), 1);
}

#[test]
fn drag_keeps_its_route_outside_the_selection() {
    let (sel, mut m) = with_tool(ControlId::Pen);
    let route = m.route_pointer(&sel, at(300, 250), PointerKind::Down, NO);
    assert!(matches!(route, Route::ToTool(_)), "{route:?}");
    assert!(m.take_dirty().is_some());
    for p in [at(450, 300), at(700, 700), at(-50, 900)] {
        let route = m.route_pointer(&sel, p, PointerKind::Move, NO);
        assert!(matches!(route, Route::ToTool(_)), "{route:?} at {p:?}");
    }
    let up = m.route_pointer(&sel, at(-50, 900), PointerKind::Up, NO);
    assert_eq!(up, Route::ToTool(Effect::Changed));
    assert_eq!(m.doc.objects().count(), 1);
    // The next press inside draws again; outside, it is the selection's.
    assert_eq!(
        m.route_pointer(&sel, at(900, 900), PointerKind::Down, NO),
        Route::ToSelection
    );
}

#[test]
fn open_flyout_wins_over_the_selection() {
    // A selection over the whole monitor: the toolbar sits inside it, and the flyout
    // opens over the selection.
    let sel = selected(at(0, 0), at(1599, 999));
    let mut m = markup_for(&sel);
    click(&mut m, &sel, ControlId::Pen);
    click(&mut m, &sel, ControlId::Pen);
    let f = m.flyout.clone().unwrap();
    assert_eq!(f.kind, FlyoutKind::Pen);
    let (id, _, r) = f.swatches[0];
    let p = at((r.left + r.right) / 2, (r.top + r.bottom) / 2);
    assert_eq!(sel.handle_at(p), Some(Handle::Body));
    assert_eq!(
        m.route_pointer(&sel, p, PointerKind::Down, NO),
        Route::ToFlyout(id)
    );
    assert_eq!(
        m.route_pointer(&sel, p, PointerKind::Up, NO),
        Route::ToFlyout(id)
    );
    m.click_flyout(id, p, &layout());
    assert_eq!(m.tools.style().pen.0, PALETTE[0].color);
    assert!(m.doc.objects().next().is_none());
}

#[test]
fn a_press_outside_the_flyout_closes_it_and_does_nothing_else() {
    let (sel, mut m) = with_tool(ControlId::Pen);
    click(&mut m, &sel, ControlId::Pen);
    assert!(m.flyout.is_some());
    assert_eq!(
        m.route_pointer(&sel, at(300, 200), PointerKind::Down, NO),
        Route::Swallowed
    );
    assert!(m.flyout.is_none());
    assert_eq!(
        m.route_pointer(&sel, at(310, 210), PointerKind::Move, NO),
        Route::Swallowed
    );
    m.route_pointer(&sel, at(310, 210), PointerKind::Up, NO);
    assert!(m.doc.objects().next().is_none());
}

#[test]
fn the_slider_sets_the_pen_width() {
    let (sel, mut m) = with_tool(ControlId::Pen);
    click(&mut m, &sel, ControlId::Pen);
    let s = m.flyout.as_ref().unwrap().slider.unwrap();
    let y = (s.track.top + s.track.bottom) / 2;
    let p = at(s.track.right - 1, y);
    assert_eq!(
        m.route_pointer(&sel, p, PointerKind::Down, NO),
        Route::ToFlyout(ControlId::Thickness)
    );
    m.click_flyout(ControlId::Thickness, p, &layout());
    assert_eq!(m.tools.style().pen.1, s.max);
    // Dragged off the slider, it still follows.
    let left = at(s.track.left - 200, y + 300);
    assert_eq!(
        m.route_pointer(&sel, left, PointerKind::Move, NO),
        Route::ToFlyout(ControlId::Thickness)
    );
    m.slide(left.x, &layout());
    assert_eq!(m.tools.style().pen.1, s.min);

    let pressed = |m: &Markup| {
        m.flyout
            .as_ref()
            .unwrap()
            .controls
            .iter()
            .any(|c| c.state == ControlState::Pressed)
    };
    assert!(pressed(&m));
    m.capture_lost();
    m.hover(Some(at(0, 0)));
    assert!(!pressed(&m), "slider stayed pressed after capture loss");

    m.close_flyout();
    m.set_text_tools(TextTools::On);
    click(&mut m, &sel, ControlId::RedactOptions);
    let id = ControlId::RedactEmails;
    let before = m.flyout.as_ref().unwrap().switch(id);
    let p = flyout_control(&m, id);
    m.route_pointer(&sel, p, PointerKind::Down, NO);
    assert!(pressed(&m));
    m.lost_release(at(0, 0));
    m.hover(Some(at(0, 0)));
    assert!(!pressed(&m), "switch stayed pressed after a missed release");
    assert_eq!(m.flyout.as_ref().unwrap().switch(id), before);
}

fn last_blur(m: &Markup) -> snip_draw::Blur {
    match m.doc.objects().last() {
        Some((_, Object::Blur(b))) => *b,
        other => panic!("not a blur: {other:?}"),
    }
}

fn flyout_control(m: &Markup, id: ControlId) -> Point {
    let r = m
        .flyout
        .as_ref()
        .unwrap()
        .controls
        .iter()
        .find(|c| c.id == id)
        .unwrap()
        .rect;
    at((r.left + r.right) / 2, (r.top + r.bottom) / 2)
}

fn flyout_click(m: &mut Markup, sel: &Selection, id: ControlId) -> Effect {
    let p = flyout_control(m, id);
    assert_eq!(
        m.route_pointer(sel, p, PointerKind::Down, NO),
        Route::ToFlyout(id)
    );
    assert_eq!(
        m.route_pointer(sel, p, PointerKind::Up, NO),
        Route::ToFlyout(id)
    );
    m.click_flyout(id, p, &layout())
}

#[test]
fn the_blur_flyout_restyles_the_selected_blur_as_one_step() {
    let (sel, mut m) = with_tool(ControlId::Blur);
    assert!(m.drawing_tool());
    let up = drag(&mut m, &sel, at(150, 150), at(300, 250));
    assert_eq!(up, Route::ToTool(Effect::Changed));
    assert!(m.take_dirty().is_some());
    assert!(m.tools.selected().is_some());
    click(&mut m, &sel, ControlId::Blur);
    assert_eq!(m.flyout.as_ref().map(|f| f.kind), Some(FlyoutKind::Blur));
    let _ = m.take_dirty();
    // The old feather extends past the selection frame at maximum strength.
    assert_eq!(m.slider_to_end(true, &layout()), Effect::Changed);
    let feather = bounds(m.selected_object().unwrap()).whole_pixels();
    drop(m.take_dirty_parts());
    // A look: the style for the next blur, and the selected one, as one step.
    assert_eq!(
        flyout_click(&mut m, &sel, ControlId::BlurLookPixelate),
        Effect::Changed
    );
    assert_eq!(m.tools.style().blur.look, BlurToolLook::Pixelate);
    assert_eq!(last_blur(&m).look, BlurLook::Pixelate);
    let dirty = m.take_dirty_parts().reduce(|a, b| a.union(&b)).unwrap();
    assert_eq!(dirty.intersect(&feather), Some(feather));
    // The intensity, dragged along the slider: one step for the whole drag.
    let s = m.flyout.as_ref().unwrap().slider.unwrap();
    let y = (s.track.top + s.track.bottom) / 2;
    let p = at(s.track.left, y);
    assert_eq!(
        m.route_pointer(&sel, p, PointerKind::Down, NO),
        Route::ToFlyout(ControlId::BlurStrength)
    );
    m.click_flyout(ControlId::BlurStrength, p, &layout());
    assert_eq!(last_blur(&m).strength, 1);
    for x in [s.track.left + 20, s.track.right] {
        assert_eq!(
            m.route_pointer(&sel, at(x, y), PointerKind::Move, NO),
            Route::ToFlyout(ControlId::BlurStrength)
        );
        assert_eq!(m.slide(x, &layout()), Effect::Changed);
    }
    m.route_pointer(&sel, at(s.track.right, y), PointerKind::Up, NO);
    assert_eq!(last_blur(&m).strength, 10);
    assert_eq!(m.tools.style().blur.pixel_strength, 10);
    assert!(m.take_dirty().is_some());
    m.undo();
    assert_eq!(
        (last_blur(&m).look, last_blur(&m).strength),
        (BlurLook::Pixelate, snip_draw::BLUR_DEFAULT_STRENGTH)
    );
    m.undo();
    assert_eq!(last_blur(&m).look, BlurLook::Blur);
    m.undo();
    assert_eq!(last_blur(&m).strength, snip_draw::BLUR_DEFAULT_STRENGTH);
    m.undo();
    assert!(m.doc.objects().next().is_none());
}

/// A weaker blur repaints its old feather, not a blur beyond it that only the selection
/// frame's reach would touch.
#[test]
fn weakening_a_blur_leaves_the_next_one_alone() {
    let (sel, mut m) = with_tool(ControlId::Blur);
    drag(&mut m, &sel, at(150, 150), at(300, 250));
    click(&mut m, &sel, ControlId::Blur);
    m.slider_to_end(true, &layout());
    let feather = bounds(m.selected_object().unwrap()).whole_pixels();
    let beside = Rect {
        left: feather.right + 1,
        right: feather.right + 160,
        ..feather
    };
    m.doc.add(Object::Blur(snip_draw::Blur {
        rect: beside.into(),
        look: BlurLook::Pixelate,
        strength: 5,
    }));
    drop(m.take_dirty_parts());
    assert_eq!(m.slider_to_end(false, &layout()), Effect::Changed);
    let dirty = m.take_dirty_parts().reduce(|a, b| a.union(&b)).unwrap();
    assert_eq!(dirty.intersect(&feather), Some(feather));
    assert_eq!(dirty.intersect(&beside), None);
}

/// Drags the open flyout's slider to `x`.
fn slide_to(m: &mut Markup, sel: &Selection, x: i32) {
    let s = m.flyout.as_ref().unwrap().slider.unwrap();
    let p = at(x, (s.track.top + s.track.bottom) / 2);
    m.route_pointer(sel, p, PointerKind::Down, NO);
    m.click_flyout(ControlId::BlurStrength, p, &layout());
    m.route_pointer(sel, p, PointerKind::Up, NO);
}

fn slider_value(m: &Markup) -> Option<f32> {
    m.flyout.as_ref().unwrap().slider.map(|s| s.value)
}

#[test]
fn each_blur_look_keeps_its_own_strength() {
    let (sel, mut m) = with_tool(ControlId::Blur);
    click(&mut m, &sel, ControlId::Blur);
    let six = f32::from(snip_draw::BLUR_DEFAULT_STRENGTH);
    flyout_click(&mut m, &sel, ControlId::BlurLookPixelate);
    let left = m.flyout.as_ref().unwrap().slider.unwrap().track.left;
    slide_to(&mut m, &sel, left);
    let b = m.tools.style().blur;
    assert_eq!((b.pixel_strength, b.blur_strength), (1, 6));
    // Blur shows and changes its own value.
    flyout_click(&mut m, &sel, ControlId::BlurLookBlur);
    assert_eq!(slider_value(&m), Some(six));
    let right = m.flyout.as_ref().unwrap().slider.unwrap().track.right;
    slide_to(&mut m, &sel, right);
    let b = m.tools.style().blur;
    assert_eq!((b.blur_strength, b.pixel_strength), (10, 1));
    flyout_click(&mut m, &sel, ControlId::BlurLookPixelate);
    assert_eq!(slider_value(&m), Some(1.0));
}

#[test]
fn black_box_draws_a_redaction_as_one_step() {
    let (sel, mut m) = with_tool(ControlId::Blur);
    click(&mut m, &sel, ControlId::Blur);
    flyout_click(&mut m, &sel, ControlId::BlurLookBlackBox);
    assert_eq!(m.tools.style().blur.look, BlurToolLook::BlackBox);
    assert_eq!(slider_value(&m), None);
    m.close_flyout();
    let up = drag(&mut m, &sel, at(150, 150), at(300, 250));
    assert_eq!(up, Route::ToTool(Effect::Changed));
    let all: Vec<&Object> = m.doc.objects().map(|(_, o)| o).collect();
    let [Object::Redaction(r)] = all.as_slice() else {
        panic!("not one redaction: {all:?}");
    };
    assert_eq!(
        (r.rect.right - r.rect.left, r.rect.bottom - r.rect.top),
        (150.0, 100.0)
    );
    m.undo();
    assert!(m.doc.objects().next().is_none());
}

fn state_of(m: &Markup, id: ControlId) -> ControlState {
    m.shown_toolbar()
        .unwrap()
        .controls
        .iter()
        .find(|c| c.id == id)
        .unwrap()
        .state
}

/// A rectangle from 200,200 to 300,260 drawn on the overlay, then the Select tool.
fn rectangle_then_select(sel: &Selection) -> Markup {
    let mut m = markup_for(sel);
    click(&mut m, sel, ControlId::Shapes);
    drag(&mut m, sel, at(200, 200), at(300, 260));
    click(&mut m, sel, ControlId::Select);
    m
}

#[test]
fn the_rotation_handle_outside_the_selection_still_turns_the_shape() {
    // The shape's top is 10 px under the selection's: its handle stands outside.
    let sel = selected(at(100, 190), at(499, 399));
    let mut m = rectangle_then_select(&sel);
    let handle = at(250, 178);
    assert!(matches!(
        m.route_pointer(&sel, handle, PointerKind::Down, NO),
        Route::ToTool(_)
    ));
    m.route_pointer(&sel, handle, PointerKind::Up, NO);
    // Elsewhere outside, a press still goes to the selection.
    assert_eq!(
        m.route_pointer(&sel, at(600, 150), PointerKind::Down, NO),
        Route::ToSelection
    );
}

/// The Start bar's front slot fits the zone's size: resized to a size with another
/// digit count while it shows, the slot glides to its new width over 250 ms, the right
/// edge where the new place has it and every button on its final pixels from the
/// first frame; at once without Windows' animations.
#[test]
fn the_start_bar_s_slot_glides_to_the_new_size() {
    let mut m = Markup::new(MONITOR, default_style());
    m.set_video(true);
    let small = Rect {
        left: 100,
        top: 100,
        right: 500,
        bottom: 400,
    };
    m.place_toolbar(&layout(), small);
    let slot = |m: &Markup| zone_slot(m.shown_toolbar().unwrap()).unwrap();
    let narrow = slot(&m);
    assert!(m.start_glide.is_none());
    let big = Rect {
        right: 1200,
        ..small
    };
    m.place_toolbar(&layout(), big);
    let mut end = Markup::new(MONITOR, default_style());
    end.set_video(true);
    end.place_toolbar(&layout(), big);
    let fitted = end.shown_toolbar().unwrap().clone();
    let wide = zone_slot(&fitted).unwrap();
    assert!(wide > narrow, "1100 is a digit more than 400");
    let t0 = Instant::now();
    let ms = std::time::Duration::from_millis;
    let cells = |b: &Bar| -> Vec<Rect> { b.controls.iter().skip(1).map(|c| c.rect).collect() };
    assert!(m.step_start_glide(t0, true));
    let first = m.shown_toolbar().unwrap().clone();
    assert_eq!(slot(&m), narrow);
    assert_eq!(first.rect.right, fitted.rect.right);
    assert_eq!(cells(&first), cells(&fitted));
    assert!(m.step_start_glide(t0 + ms(100), true));
    let mid = slot(&m);
    assert!(mid > narrow && mid < wide, "{mid}");
    assert!(!m.step_start_glide(t0 + ms(250), true));
    assert_eq!(m.shown_toolbar().unwrap().rect, fitted.rect);
    assert!(m.start_glide.is_none());
    // Without animations: there at once.
    m.place_toolbar(&layout(), small);
    assert!(!m.step_start_glide(t0, false));
    assert_eq!(slot(&m), narrow);
}

#[test]
fn undo_and_redo_buttons_follow_the_history() {
    let sel = selected(at(100, 100), at(499, 399));
    let mut m = markup_for(&sel);
    assert_eq!(state_of(&m, ControlId::Undo), ControlState::Disabled);
    click(&mut m, &sel, ControlId::Pen);
    m.route_pointer(&sel, at(200, 200), PointerKind::Down, NO);
    m.route_pointer(&sel, at(300, 250), PointerKind::Up, NO);
    m.refresh_toolbar();
    assert_ne!(state_of(&m, ControlId::Undo), ControlState::Disabled);
    click(&mut m, &sel, ControlId::Undo);
    assert!(m.doc.objects().next().is_none());
    assert_ne!(state_of(&m, ControlId::Redo), ControlState::Disabled);
    // Undo marks where the drawing was, not the whole desktop.
    let dirty = m.take_dirty().unwrap();
    let drawn = Rect {
        left: 200,
        top: 200,
        right: 300,
        bottom: 250,
    };
    assert_eq!(dirty.intersect(&drawn), Some(drawn));
    assert!(dirty.width() < 200 && dirty.height() < 150, "{dirty:?}");
}

#[test]
fn delete_removes_the_selected_shape() {
    let (sel, mut m) = with_tool(ControlId::Shapes);
    drag(&mut m, &sel, at(200, 200), at(300, 300));
    assert!(m.tools.selected().is_some());
    assert!(m.delete_selected());
    assert!(m.doc.objects().next().is_none());
    assert!(!m.delete_selected());
}

#[test]
fn a_confirmed_capture_takes_the_drawing_and_its_undo_history() {
    let (sel, mut m) = with_tool(ControlId::Pen);
    drag(&mut m, &sel, at(200, 200), at(300, 200));
    let canvas = m.doc.canvas();
    let mut drawing = m.take_drawing().unwrap();
    assert_eq!(drawing.objects().count(), 1);
    assert!(drawing.undo());
    assert!(drawing.objects().next().is_none());
    assert_eq!(m.doc.canvas(), canvas);
    assert!(!m.has_drawing());
    assert!(!m.doc.can_undo());
}

#[test]
fn annotation_actions_fit_a_narrow_monitor_even_after_scan_expands() {
    let bounds = Rect {
        left: -1280,
        top: 0,
        right: 0,
        bottom: 960,
    };
    let layout = Layout::new(vec![Monitor {
        id: MonitorId(1),
        bounds,
        scale_percent: 200,
        hdr: false,
    }])
    .unwrap();
    let mut m = Markup::new(bounds, default_style());
    m.set_text_tools(TextTools::Off);
    m.set_record_action(RecordAction::Available);
    m.place_toolbar(
        &layout,
        Rect {
            left: -540,
            top: 230,
            right: -5,
            bottom: 500,
        },
    );
    for scan in [false, true, false] {
        m.set_scan_text(scan);
        let b = m.shown_toolbar().unwrap();
        assert!(b.rect.left >= bounds.left && b.rect.right <= bounds.right);
        for c in &b.controls {
            assert!(bounds.contains(button(&m, c.id)));
        }
    }
}

#[test]
fn drawing_survives_a_selection_resize() {
    // A dot at (300,300); the selection shrinks to 250,250..350,350;
    // the copy has the dot at (50,50).
    let mut sel = selected(at(100, 100), at(499, 499));
    let mut m = markup_for(&sel);
    click(&mut m, &sel, ControlId::Pen);
    m.route_pointer(&sel, at(300, 300), PointerKind::Down, NO);
    m.route_pointer(&sel, at(300, 300), PointerKind::Up, NO);
    assert_eq!(m.doc.objects().count(), 1);
    for (from, to) in [(at(100, 100), at(250, 250)), (at(499, 499), at(349, 349))] {
        assert_eq!(
            m.route_pointer(&sel, from, PointerKind::Down, NO),
            Route::ToSelection
        );
        sel.on_pointer(Pointer::Down(from));
        sel.on_pointer(Pointer::Move(to));
        sel.on_pointer(Pointer::Up(to));
        m.route_pointer(&sel, to, PointerKind::Up, NO);
    }
    let region = sel.region().cloned().unwrap();
    let r = region.bounds();
    assert_eq!(
        r,
        Rect {
            left: 250,
            top: 250,
            right: 350,
            bottom: 350
        }
    );
    let mut base = Bitmap::new(r.size());
    base.bgra.fill(0xff);
    let renderer = Renderer::new(Backend::Software).unwrap();
    let doc = m.take_drawing().unwrap();
    let flat = flatten(&renderer, &base, &doc, at(r.left, r.top), &region).unwrap();
    let pen = default_style().pen.0;
    assert_eq!(flat.pixel(50, 50), Some([pen.b, pen.g, pen.r, 0xff]));
    assert_eq!(flat.pixel(10, 10), Some([0xff; 4]));
}

#[test]
fn click_toolbar_and_shortcuts_propagate_label_commit_effect() {
    let sel = selected(at(100, 100), at(499, 399));
    let lay = layout();
    let type_draft = |m: &mut Markup| {
        m.click_toolbar(ControlId::AddText, &lay);
        m.route_pointer(&sel, at(220, 220), PointerKind::Down, NO);
        m.route_pointer(&sel, at(220, 220), PointerKind::Up, NO);
        for unit in "hello".encode_utf16() {
            m.label_char(unit);
        }
        assert!(m.editing_label());
    };

    // Switching to Pen while editing a modified caption must report Effect::Changed.
    let mut m = markup_for(&sel);
    type_draft(&mut m);
    assert_eq!(
        m.click_toolbar(ControlId::Pen, &lay),
        Some(Effect::Changed),
        "click_toolbar(Pen) dropped Effect::Changed from finish_label(true)"
    );
    assert_eq!(m.doc.objects().count(), 1);

    // Ctrl+U (choose_blur) and Ctrl+W (choose_select) must also report Effect::Changed.
    let mut m = markup_for(&sel);
    type_draft(&mut m);
    assert_eq!(
        m.choose_blur(&lay),
        Some(Effect::Changed),
        "choose_blur dropped Effect::Changed from finish_label(true)"
    );
    assert_eq!(m.doc.objects().count(), 1);

    let mut m = markup_for(&sel);
    type_draft(&mut m);
    assert_eq!(
        m.choose_select(&lay),
        Some(Effect::Changed),
        "choose_select dropped Effect::Changed from finish_label(true)"
    );
    assert_eq!(m.doc.objects().count(), 1);

    // Opening RedactOptions while editing a caption must commit it and report Changed.
    let mut m = markup_for(&sel);
    m.set_text_tools(TextTools::Off);
    type_draft(&mut m);
    assert_eq!(
        m.click_toolbar(ControlId::RedactOptions, &lay),
        Some(Effect::Changed),
        "click_toolbar(RedactOptions) dropped Effect::Changed from finish_label(true)"
    );
    assert_eq!(m.doc.objects().count(), 1);
}

#[test]
fn a_new_box_repaints_the_blur_that_reads_it_even_on_redo() {
    let (sel, mut m) = with_tool(ControlId::Blur);
    click(&mut m, &sel, ControlId::Blur);
    flyout_click(&mut m, &sel, ControlId::BlurLookBlackBox);
    m.close_flyout();
    let area = Rect {
        left: 301,
        top: 150,
        right: 460,
        bottom: 250,
    };
    m.doc.add(Object::Blur(snip_draw::Blur {
        rect: area.into(),
        look: snip_draw::BlurLook::Blur,
        strength: 5,
    }));
    drop(m.take_dirty_parts());
    assert_eq!(
        drag(&mut m, &sel, at(150, 150), at(300, 250)),
        Route::ToTool(Effect::Changed)
    );
    let check = |m: &mut Markup| {
        assert!(
            m.take_dirty_parts()
                .any(|d| d.intersect(&area) == Some(area))
        )
    };
    check(&mut m);
    m.undo();
    check(&mut m);
    m.redo();
    check(&mut m);
}
