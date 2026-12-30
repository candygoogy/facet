use super::*;

fn editor() -> Editor {
    let mut picture = Bitmap::new(Size { w: 256, h: 128 });
    picture.bgra.as_chunks_mut::<4>().0.fill([0, 0, 255, 255]);
    Editor::finish_open(
        HWND::default(),
        Rc::new(Renderer::new(Backend::Software).unwrap()),
        (Arc::new(picture), None),
        None,
        &EditorOptions {
            show: false,
            auto_copy: false,
            animations: Some(false),
            acrylic: Some(false),
            ..Default::default()
        },
        Instant::now(),
        EditorForegroundHooks::default(),
    )
    .unwrap()
}

fn drag(s: &mut State) -> Point {
    let point = |x, y| {
        let p = s.view().point(PointF { x, y });
        Point {
            x: p.x.floor() as i32,
            y: p.y.floor() as i32,
        }
    };
    let from = point(78., 38.);
    let to = point(125., 90.);
    s.left_down(from, Mods::default());
    s.mouse_move(to, Mods::default(), MK_LBUTTON);
    to
}

#[test]
fn history_during_a_light_preserves_the_redaction_redo_and_copy() {
    for key in [EditorKey::Undo, EditorKey::Redo] {
        let e = editor();
        let mut s = e.state.borrow_mut();
        let redaction = snip_draw::Object::Redaction(snip_draw::Redaction {
            rect: RectF {
                left: 64.,
                top: 20.,
                right: 170.,
                bottom: 100.,
            },
        });
        s.markup.doc.add(redaction.clone());
        s.markup.doc.add(redaction);
        assert!(s.markup.doc.undo());
        let revision = s.markup.doc.revision();
        s.toggle_spot();
        let to = drag(&mut s);
        assert!(s.dragging_light() && s.pressing);
        s.auto.note(Effect::Changed);
        assert!(s.auto.settle(true, false));
        let auto = s.auto;
        s.key(key);
        assert_eq!(s.markup.doc.revision(), revision);
        assert!(s.spotting());
        assert!(!s.dragging_light() && !s.pressing);
        s.left_up(to, Mods::default());
        assert_eq!(s.markup.doc.revision(), revision);
        assert!(s.markup.doc.can_redo());
        assert_eq!(s.auto, auto);
        assert!(!s.auto.settle(true, false) && !s.auto.wanted());
        let pixels = s.output_pixels().unwrap();
        let at = (40 * 256 + 98) * 4;
        assert_eq!(&pixels.bgra[at..at + 4], &[0, 0, 0, 255]);
    }
}

fn keyboard_drag(s: &mut State) {
    s.flyout_focus = Some(ControlId::SpotItem(if s.markup.doc.spotlight().is_some() {
        SpotItem::Clear
    } else {
        SpotItem::Blur
    }));
    for key in [VK_TAB, VK_SPACE, VK_RIGHT, VK_DOWN] {
        assert!(s.focus_key(key.0, ArrowMods::default(), false));
    }
    assert!(s.dragging_light());
}

#[test]
fn keyboard_placement_does_not_intercept_a_toolbar_undo() {
    let e = editor();
    let mut s = e.state.borrow_mut();
    s.toggle_spot();
    let to = drag(&mut s);
    s.left_up(to, Mods::default());
    let revision = s.markup.doc.revision();
    keyboard_drag(&mut s);
    let undo = s
        .markup
        .shown_toolbar()
        .unwrap()
        .controls
        .iter()
        .find(|c| c.id == ControlId::Undo)
        .unwrap()
        .rect;
    let p = Point {
        x: (undo.left + undo.right) / 2,
        y: (undo.top + undo.bottom) / 2,
    };
    s.left_down(p, Mods::default());
    s.left_up(p, Mods::default());
    assert!(!s.markup.pressed() && !s.pressing && !s.dragging_light());
    assert!(s.spotting());
    assert_eq!(s.markup.doc.revision(), revision);
}

#[test]
fn shortcut_reselects_the_tool_under_spotlight() {
    for key in [EditorKey::Blur, EditorKey::Select] {
        let e = editor();
        let mut s = e.state.borrow_mut();
        s.key(key);
        s.toggle_spot();
        s.row_focus = Some(ControlId::Spotlight);
        s.focus_flyout(None);
        s.key(key);
        assert!(s.row_focus.is_none() && s.flyout_focus.is_none());
        let button = if key == EditorKey::Blur {
            ControlId::Blur
        } else {
            ControlId::Select
        };
        assert!(
            s.markup
                .shown_toolbar()
                .unwrap()
                .controls
                .iter()
                .any(|c| c.id == button && c.state == ControlState::Checked)
        );
        let to = drag(&mut s);
        s.left_up(to, Mods::default());
        assert!(s.markup.doc.spotlight().is_none());
        assert!(!s.spotting());
        if key == EditorKey::Blur {
            assert!(
                s.markup
                    .doc
                    .objects()
                    .any(|(_, o)| matches!(o, snip_draw::Object::Blur(_)))
            );
        }
        s.toggle_spot();
        let to = drag(&mut s);
        assert!(s.dragging_light());
        s.key(key);
        s.left_up(to, Mods::default());
        assert!(!s.pressing && !s.dragging_light() && !s.spotting());
        assert!(s.markup.doc.spotlight().is_none());
    }
}
