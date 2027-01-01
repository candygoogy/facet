use super::*;
use crate::palette::default_style;
use snip_geometry::Size;

fn p(x: f32, y: f32) -> PointF {
    PointF { x, y }
}

const NO: Mods = Mods { shift: false };
const SHIFT: Mods = Mods { shift: true };

fn setup(tool: Tool) -> (ToolState, Document) {
    let mut t = ToolState::new(default_style());
    t.set_tool(tool);
    (t, Document::new(Size { w: 100, h: 100 }))
}

fn stroke(d: &Document) -> Stroke {
    match d.objects().last() {
        Some((_, Object::Stroke(s))) => s.clone(),
        other => panic!("not a stroke: {other:?}"),
    }
}

fn shape(d: &Document) -> Shape {
    match d.objects().last() {
        Some((_, Object::Shape(s))) => *s,
        other => panic!("not a shape: {other:?}"),
    }
}

#[test]
fn pen_and_highlighter_commit_one_stroke_only_on_release() {
    for (tool, from, to, moves, width, highlighter) in [
        (Tool::Pen, p(0., 0.), p(20., 0.), 9, 4., false),
        (Tool::Highlighter, p(0., 0.), p(30., 0.), 0, 16., true),
        (Tool::Pen, p(5., 5.), p(5., 5.), 0, 4., false),
    ] {
        let (mut t, mut d) = setup(tool);
        t.on_input(&mut d, Input::Down(from), NO);
        for i in 1..=moves {
            assert_eq!(
                t.on_input(&mut d, Input::Move(p(i as f32 * 2., 0.)), NO),
                Effect::Redraw,
                "{tool:?} move {i}"
            );
        }
        assert!(t.in_progress().is_some(), "{tool:?} to {to:?}");
        assert_eq!(d.objects().count(), 0, "{tool:?} to {to:?}");
        assert_eq!(
            t.on_input(&mut d, Input::Up(to), NO),
            Effect::Changed,
            "{tool:?} to {to:?}"
        );
        assert_eq!(d.objects().count(), 1, "{tool:?} to {to:?}");
        let s = stroke(&d);
        assert_eq!(s.points.len(), moves + 2, "{tool:?} to {to:?}");
        assert_eq!(
            (s.points[0], s.points[moves + 1]),
            (from, to),
            "{tool:?} to {to:?}"
        );
        assert_eq!(
            (s.width, s.highlighter),
            (width, highlighter),
            "{tool:?} to {to:?}"
        );
        if !highlighter {
            assert_eq!(s.color, default_style().pen.0, "pen to {to:?}");
        }
        assert!(t.in_progress().is_none(), "{tool:?} to {to:?}");
    }
}

#[test]
fn shift_pen_keeps_a_straight_line_at_two_points() {
    let (mut t, mut d) = setup(Tool::Pen);
    t.on_input(&mut d, Input::Down(p(0.0, 0.0)), SHIFT);
    for i in 1..=50 {
        t.on_input(&mut d, Input::Move(p(i as f32, (i % 7) as f32)), SHIFT);
        let Some(Object::Stroke(s)) = t.in_progress() else {
            panic!("expected a stroke");
        };
        assert_eq!(s.points.len(), 2, "move {i}");
    }
    t.on_input(&mut d, Input::Up(p(50.0, 1.0)), SHIFT);
    assert_eq!(&stroke(&d).points[..], &[p(0.0, 0.0), p(50.0, 1.0)]);
}

#[test]
fn shift_shape_is_constrained() {
    let (mut t, mut d) = setup(Tool::Shape(ShapeKind::Rectangle));
    t.on_input(&mut d, Input::Down(p(0.0, 0.0)), SHIFT);
    t.on_input(&mut d, Input::Up(p(40.0, 20.0)), SHIFT);
    assert_eq!(shape(&d).b, p(40.0, 40.0));
}

#[test]
fn undersized_shape_and_blur_drags_add_nothing() {
    // A shape needs enough travel. A blur needs both dimensions to be large enough.
    for (tool, end) in [
        (Tool::Shape(ShapeKind::Rectangle), p(11.0, 11.0)),
        (Tool::Blur, p(80.0, 11.0)),
    ] {
        let (mut t, mut d) = setup(tool);
        t.on_input(&mut d, Input::Down(p(10.0, 10.0)), NO);
        assert_eq!(
            t.on_input(&mut d, Input::Up(end), NO),
            Effect::Redraw,
            "{tool:?}"
        );
        assert_eq!(d.objects().count(), 0, "{tool:?}");
    }
}

fn draw_rectangle(a: PointF, b: PointF) -> (ToolState, Document) {
    let (mut t, mut d) = setup(Tool::Shape(ShapeKind::Rectangle));
    t.on_input(&mut d, Input::Down(a), NO);
    t.on_input(&mut d, Input::Up(b), NO);
    (t, d)
}

#[test]
fn a_press_on_a_shape_moves_it_as_one_step() {
    let (mut t, mut d) = draw_rectangle(p(10.0, 10.0), p(50.0, 50.0));
    let id = d.objects().last().map(|(id, _)| id);
    // Press on its top edge and drag by (5, 7).
    t.on_input(&mut d, Input::Down(p(30.0, 10.0)), NO);
    t.on_input(&mut d, Input::Move(p(33.0, 14.0)), NO);
    assert_eq!(t.hidden(), id);
    assert!(t.in_progress().is_some());
    assert_eq!(
        t.on_input(&mut d, Input::Up(p(35.0, 17.0)), NO),
        Effect::Changed
    );
    assert_eq!(d.objects().count(), 1);
    let s = shape(&d);
    assert_eq!((s.a, s.b), (p(15.0, 17.0), p(55.0, 57.0)));
    assert_eq!(t.hidden(), None);
    assert_eq!(t.selected(), id);
    t.undo(&mut d);
    assert_eq!(shape(&d).a, p(10.0, 10.0));
}

#[test]
fn corner_handles_reach_as_far_as_the_display_scale_draws_them() {
    for (scale, off, resizes) in [(1.0, 10.0, false), (2.0, 10.0, true), (2.0, 13.0, false)] {
        let (mut t, mut d) = draw_rectangle(p(10.0, 10.0), p(50.0, 50.0));
        t.set_handle_scale(scale);
        t.on_input(&mut d, Input::Down(p(50.0 + off, 50.0)), NO);
        t.on_input(&mut d, Input::Up(p(80.0 + off, 70.0)), NO);
        let resized = d.objects().count() == 1 && shape(&d).b != p(50.0, 50.0);
        assert_eq!(resized, resizes, "{off} pixels off at {scale}");
    }
}

#[test]
fn select_tool_does_not_draw() {
    let (mut t, mut d) = setup(Tool::Select);
    assert_eq!(
        t.on_input(&mut d, Input::Down(p(10.0, 10.0)), NO),
        Effect::None
    );
    t.on_input(&mut d, Input::Up(p(50.0, 50.0)), NO);
    assert_eq!(d.objects().count(), 0);
}

#[test]
fn eraser_removes_object_under_pointer() {
    let (mut t, mut d) = setup(Tool::Pen);
    for y in [10.0, 50.0] {
        t.on_input(&mut d, Input::Down(p(0.0, y)), NO);
        t.on_input(&mut d, Input::Up(p(90.0, y)), NO);
    }
    t.set_tool(Tool::Eraser);
    assert_eq!(
        t.on_input(&mut d, Input::Move(p(40.0, 10.0)), NO),
        Effect::None
    );
    assert_eq!(d.objects().count(), 2, "hovering must not erase");
    assert_eq!(
        t.on_input(&mut d, Input::Down(p(40.0, 30.0)), NO),
        Effect::None
    );
    assert_eq!(
        t.on_input(&mut d, Input::Move(p(40.0, 11.0)), NO),
        Effect::Changed
    );
    assert_eq!(
        t.on_input(&mut d, Input::Move(p(40.0, 49.0)), NO),
        Effect::Changed
    );
    t.on_input(&mut d, Input::Up(p(40.0, 49.0)), NO);
    assert_eq!(d.objects().count(), 0);
    t.undo(&mut d);
    assert_eq!(d.objects().count(), 1);
}

#[test]
fn undo_during_a_stroke_cancels_it_only() {
    let (mut t, mut d) = setup(Tool::Pen);
    t.on_input(&mut d, Input::Down(p(0.0, 0.0)), NO);
    t.on_input(&mut d, Input::Up(p(10.0, 0.0)), NO);
    t.on_input(&mut d, Input::Down(p(0.0, 20.0)), NO);
    t.on_input(&mut d, Input::Move(p(30.0, 20.0)), NO);
    assert_eq!(t.undo(&mut d), Effect::Redraw);
    assert!(t.in_progress().is_none());
    assert_eq!(d.objects().count(), 1);
    assert!(!d.can_redo());
    // The rest of the cancelled drag draws nothing.
    assert_eq!(
        t.on_input(&mut d, Input::Move(p(40.0, 20.0)), NO),
        Effect::None
    );
    assert_eq!(
        t.on_input(&mut d, Input::Up(p(40.0, 20.0)), NO),
        Effect::None
    );
    assert_eq!(d.objects().count(), 1);
    assert_eq!(t.undo(&mut d), Effect::Changed);
    assert_eq!(d.objects().count(), 0);
    assert_eq!(t.redo(&mut d), Effect::Changed);
    assert_eq!(d.objects().count(), 1);
}

#[test]
fn set_tool_during_a_drag_cancels_it() {
    let (mut t, mut d) = setup(Tool::Pen);
    t.on_input(&mut d, Input::Down(p(0.0, 0.0)), NO);
    t.on_input(&mut d, Input::Move(p(30.0, 0.0)), NO);
    assert_eq!(t.set_tool(Tool::Highlighter), Effect::Redraw);
    assert!(t.in_progress().is_none());
    t.on_input(&mut d, Input::Up(p(30.0, 0.0)), NO);
    assert_eq!(d.objects().count(), 0);
    assert_eq!(t.tool(), Tool::Highlighter);
}

#[test]
fn live_ink_reuses_only_complete_chunks_and_shift_discards_them() {
    let (mut t, mut d) = setup(Tool::Highlighter);
    t.on_input(&mut d, Input::Down(p(0.0, 0.0)), NO);
    for i in 1..=16 * INK_CHUNK + 25 {
        t.on_input(&mut d, Input::Move(p((i * 3) as f32, (i % 79) as f32)), NO);
        if !matches!(i % INK_CHUNK, 0 | 1 | 25 | 255) {
            continue;
        }
        let Some(Object::Stroke(s)) = t.in_progress() else {
            panic!("no stroke")
        };
        let baseline = ink_area(&s.points, 0.0);
        assert_eq!(s.points.bounds(), baseline);
        for k in 0..i / INK_CHUNK {
            let chunk = &s.points[k * INK_CHUNK..=(k + 1) * INK_CHUNK];
            assert_eq!(
                s.points.chunk(k),
                Some((ink_area(chunk, 0.0), crate::ink_hash(chunk)))
            );
        }
        assert!(s.points.chunk(i / INK_CHUNK).is_none());
    }
    t.on_input(&mut d, Input::Move(p(7.0, 9.0)), SHIFT);
    let Some(Object::Stroke(s)) = t.in_progress() else {
        panic!("no stroke")
    };
    assert_eq!(
        s.points.bounds(),
        ink_area(&[p(0.0, 0.0), p(7.0, 9.0)], 0.0)
    );
    assert!(s.points.chunk(0).is_none());
}

#[test]
fn sixty_thousand_point_stroke_is_one_undo_step() {
    // Each move reads only its new segment (and a chunk's points once it is complete):
    // a stroke read again on each move would read about 1.8 billion points here.
    crate::hit::POINTS_READ.with(|n| n.set(0));
    let (mut t, mut d) = setup(Tool::Pen);
    t.on_input(&mut d, Input::Down(p(0.0, 0.0)), NO);
    for i in 1..=60_000 {
        let x = (i % 500) as f32 * 2.0;
        let y = (i / 500) as f32 * 2.0;
        t.on_input(&mut d, Input::Move(p(x, y)), NO);
        let _ = t.changed_area();
    }
    t.on_input(&mut d, Input::Up(p(0.0, 300.0)), NO);
    assert_eq!(d.objects().count(), 1);
    assert_eq!(t.undo(&mut d), Effect::Changed);
    assert_eq!(d.objects().count(), 0);
    let read = crate::hit::POINTS_READ.with(std::cell::Cell::get);
    assert!(
        read <= 3 * 60_000,
        "{read} points read for a 60 000-point stroke"
    );
}

#[test]
fn shift_mid_stroke_marks_the_freehand_points_it_replaces() {
    // Freehand down to y = 100 and back up, then Shift: the straight line replaces
    // every point, so the area repainted must cover where the freehand went.
    let (mut t, mut d) = setup(Tool::Pen);
    t.on_input(&mut d, Input::Down(p(10.0, 10.0)), NO);
    t.on_input(&mut d, Input::Move(p(10.0, 100.0)), NO);
    t.on_input(&mut d, Input::Move(p(50.0, 10.0)), NO);
    let _ = t.changed_area();
    t.on_input(&mut d, Input::Move(p(60.0, 10.0)), SHIFT);
    let a = t.changed_area().unwrap_or_default();
    assert!(
        a.bottom >= 100.0,
        "the freehand points are repainted: {a:?}"
    );
}

#[test]
fn changed_area_covers_the_new_segment_and_its_width() {
    let (mut t, mut d) = setup(Tool::Pen);
    t.on_input(&mut d, Input::Down(p(10.0, 10.0)), NO);
    let _ = t.changed_area();
    t.on_input(&mut d, Input::Move(p(20.0, 10.0)), NO);
    let a = t.changed_area().unwrap_or_default();
    assert!(
        a.left <= 8.0 && a.right >= 22.0 && a.top <= 8.0 && a.bottom >= 12.0,
        "{a:?}"
    );
    assert!(a.right - a.left < 20.0, "only the new segment: {a:?}");
    assert_eq!(t.changed_area(), None);
}

fn blur(d: &Document) -> Blur {
    match d.objects().last() {
        Some((_, Object::Blur(b))) => *b,
        other => panic!("not a blur: {other:?}"),
    }
}

fn r(left: f32, top: f32, right: f32, bottom: f32) -> RectF {
    RectF {
        left,
        top,
        right,
        bottom,
    }
}

fn annotation() -> TextBox {
    TextBox {
        rect: r(10.0, 10.0, 50.0, 30.0),
        text: "café".into(),
        style: crate::LetterStyle {
            size: 16,
            color: default_style().pen.0,
            ..Default::default()
        },
        ..Default::default()
    }
}

#[test]
fn text_preview_replaces_only_the_painted_version() {
    let (mut t, mut d) = setup(Tool::Text);
    let at = p(20.0, 20.0);
    for input in [Input::Down(at), Input::Move(at), Input::Up(at)] {
        assert_eq!(t.on_input(&mut d, input, NO), Effect::None);
    }
    let mut draft = annotation();
    draft.caret = Some(draft.text.len());
    t.preview_text(&d, None, draft.clone());
    assert_eq!(t.hidden(), None);
    assert_eq!(t.in_progress(), Some(&Object::Text(draft.clone())));
    assert_eq!(t.changed_area(), Some(draft.rect.grow(16.)));
    // A trip to the far edge must not keep repainting the entire journey.
    let mut moved = draft.clone();
    moved.rect.left += 800.;
    moved.rect.right += 800.;
    t.preview_text(&d, None, moved);
    t.preview_text(&d, None, draft.clone());
    assert!(t.changed_area().unwrap().right > 800.);
    t.preview_text(&d, None, draft.clone());
    assert_eq!(t.changed_area(), Some(draft.rect.grow(16.)));
    t.end_text_preview();
    assert_eq!(t.in_progress(), None);
    assert_eq!(t.changed_area(), Some(draft.rect.grow(16.)));
    assert!(!d.can_undo());

    let id = d.add(Object::Text(draft.clone()));
    let original = Object::Text(annotation());
    assert_eq!(d.get(id), Some(&original));
    d.mark_saved();
    t.preview_text(&d, Some(id), draft.clone());
    assert_eq!(t.changed_area(), Some(draft.rect.grow(16.)));
    draft.text = "é".into();
    draft.caret = Some(2);
    draft.rect.right = 25.0;
    t.preview_text(&d, Some(id), draft.clone());
    assert_eq!(t.changed_area(), Some(bounds(&original)));
    assert_eq!(t.hidden(), Some(id));
    assert_eq!(t.in_progress(), Some(&Object::Text(draft.clone())));
    assert_eq!(d.get(id), Some(&original));
    t.end_text_preview();
    assert_eq!(t.hidden(), None);
    assert_eq!(t.in_progress(), None);
    assert_eq!(t.changed_area(), Some(bounds(&original)));
    assert!(!d.is_modified());

    assert!(d.replace(id, Object::Text(draft.clone())));
    assert!(d.undo());
    assert_eq!(d.get(id), Some(&original));
    assert!(d.redo());
    draft.caret = None;
    assert_eq!(d.get(id), Some(&Object::Text(draft)));
}

#[test]
fn select_moves_text_from_its_corner_and_by_key_without_resizing_or_turning() {
    let (mut t, mut d) = setup(Tool::Text);
    let original = Object::Text(annotation());
    let id = d.add(original.clone());
    let corner = p(10.0, 10.0);
    assert_eq!(hit_test(&d, p(6.0, 15.0), HIT_TOLERANCE), Some(id));
    assert_eq!(hit_test(&d, p(5.0, 15.0), HIT_TOLERANCE), None);
    assert!(!t.grabs(&d, corner));
    t.preview_text(&d, Some(id), annotation());
    assert_eq!(t.set_tool(Tool::Select), Effect::Redraw);
    assert!(t.grabs(&d, corner));
    t.on_input(&mut d, Input::Down(corner), NO);
    t.on_input(&mut d, Input::Up(corner), NO);
    assert_eq!(t.selected(), Some(id));
    assert!(!t.on_handle(&d, corner));
    t.on_input(&mut d, Input::Down(corner), NO);
    t.on_input(&mut d, Input::Move(p(11.0, 9.0)), NO);
    assert_eq!(t.hidden(), Some(id));
    assert_eq!(
        t.in_progress().map(bounds),
        Some(r(11.0, 9.0, 51.0, 29.0).grow(16.0))
    );
    assert_eq!(d.get(id), Some(&original));
    assert_eq!(
        t.on_input(&mut d, Input::Up(p(30.0, 5.0)), NO),
        Effect::Changed
    );
    let moved = Object::Text(TextBox {
        rect: r(30.0, 5.0, 70.0, 25.0),
        ..annotation()
    });
    assert_eq!(d.get(id), Some(&moved));
    for edit in [
        KeyEdit::Rotate { degrees: 45.0 },
        KeyEdit::Resize { dw: 2.0, dh: 2.0 },
    ] {
        assert_eq!(t.key_edit(&mut d, edit, false), Effect::None);
    }
    let right = KeyEdit::Move { dx: 1.0, dy: 0.0 };
    assert_eq!(t.key_edit(&mut d, right, false), Effect::Changed);
    assert_eq!(t.key_edit(&mut d, right, true), Effect::Changed);
    assert_eq!(
        d.get(id).map(bounds),
        Some(r(32.0, 5.0, 72.0, 25.0).grow(16.0))
    );
    t.undo(&mut d);
    assert_eq!(d.get(id), Some(&moved));
    t.undo(&mut d);
    assert_eq!(d.get(id), Some(&original));
    t.redo(&mut d);
    assert_eq!(d.get(id), Some(&moved));
    t.set_tool(Tool::Shape(ShapeKind::Rectangle));
    assert_eq!(t.selected(), None);
}

#[test]
fn erase_and_delete_restore_text_in_place_on_undo() {
    let (mut t, mut d) = setup(Tool::Eraser);
    let at = p(30.0, 20.0);
    let back = d.add(Object::Redaction(Redaction {
        rect: annotation().rect,
    }));
    let id = d.add(Object::Text(annotation()));
    assert_eq!(t.on_input(&mut d, Input::Down(at), NO), Effect::Changed);
    t.on_input(&mut d, Input::Up(at), NO);
    assert_eq!(hit_test(&d, at, 0.0), Some(back));
    t.undo(&mut d);
    assert_eq!(hit_test(&d, at, 0.0), Some(id));
    t.set_tool(Tool::Select);
    t.on_input(&mut d, Input::Down(at), NO);
    t.on_input(&mut d, Input::Up(at), NO);
    assert_eq!(t.selected(), Some(id));
    assert!(d.remove(id));
    t.undo(&mut d);
    assert_eq!(d.get(id), Some(&Object::Text(annotation())));
    t.redo(&mut d);
    assert_eq!(t.selected(), None);
    assert_eq!(hit_test(&d, at, 0.0), Some(back));
}

#[test]
fn select_moves_a_redaction_and_the_eraser_removes_it() {
    let (mut t, mut d) = setup(Tool::Select);
    let id = d.add(Object::Redaction(crate::Redaction {
        rect: r(10.0, 10.0, 50.0, 30.0),
    }));
    assert!(t.grabs(&d, p(20.0, 20.0)));
    t.on_input(&mut d, Input::Down(p(20.0, 20.0)), NO);
    t.on_input(&mut d, Input::Move(p(25.0, 22.0)), NO);
    assert_eq!(t.hidden(), Some(id));
    assert_eq!(
        t.on_input(&mut d, Input::Up(p(30.0, 25.0)), NO),
        Effect::Changed
    );
    let moved = Object::Redaction(crate::Redaction {
        rect: r(20.0, 15.0, 60.0, 35.0),
    });
    assert_eq!(d.get(id), Some(&moved));
    // The shape tools take no hold of it, nor keep it selected.
    t.set_tool(Tool::Shape(ShapeKind::Rectangle));
    assert_eq!(t.selected(), None);
    t.set_tool(Tool::Eraser);
    t.on_input(&mut d, Input::Down(p(40.0, 25.0)), NO);
    t.on_input(&mut d, Input::Up(p(40.0, 25.0)), NO);
    assert_eq!(d.objects().count(), 0);
    t.undo(&mut d);
    assert_eq!(d.get(id), Some(&moved));
}

#[test]
fn blur_is_one_undo_step_and_movable() {
    let (mut t, mut d) = setup(Tool::Blur);
    t.on_input(&mut d, Input::Down(p(50.0, 40.0)), NO);
    t.on_input(&mut d, Input::Move(p(30.0, 30.0)), NO);
    assert!(matches!(t.in_progress(), Some(Object::Blur(_))));
    assert_eq!(
        t.on_input(&mut d, Input::Up(p(10.0, 10.0)), NO),
        Effect::Changed
    );
    assert_eq!(d.objects().count(), 1);
    let b = blur(&d);
    assert_eq!(b.rect, r(10.0, 10.0, 50.0, 40.0));
    assert_eq!(
        (b.look, b.strength),
        (BlurLook::Blur, crate::BLUR_DEFAULT_STRENGTH)
    );
    let id = d.objects().last().map(|(id, _)| id);
    assert_eq!(t.selected(), id);
    // A press inside moves it, as one step.
    t.on_input(&mut d, Input::Down(p(30.0, 25.0)), NO);
    t.on_input(&mut d, Input::Move(p(33.0, 27.0)), NO);
    assert_eq!(t.hidden(), id);
    assert_eq!(
        t.on_input(&mut d, Input::Up(p(35.0, 30.0)), NO),
        Effect::Changed
    );
    assert_eq!(d.objects().count(), 1);
    assert_eq!(blur(&d).rect, r(15.0, 15.0, 55.0, 45.0));
    assert!(t.undo(&mut d) == Effect::Changed);
    assert_eq!(blur(&d).rect, r(10.0, 10.0, 50.0, 40.0));
    assert!(t.undo(&mut d) == Effect::Changed);
    assert_eq!(d.objects().count(), 0);
}

#[test]
fn blur_corner_resizes_and_stays_upright() {
    let (mut t, mut d) = setup(Tool::Blur);
    t.on_input(&mut d, Input::Down(p(10.0, 10.0)), NO);
    t.on_input(&mut d, Input::Up(p(50.0, 40.0)), NO);
    // The bottom-right corner, dragged past the top-left one.
    t.on_input(&mut d, Input::Down(p(50.0, 40.0)), NO);
    t.on_input(&mut d, Input::Up(p(0.0, 5.0)), NO);
    assert_eq!(blur(&d).rect, r(0.0, 5.0, 10.0, 10.0));
    assert_eq!(d.objects().count(), 1);
}

#[test]
fn blur_takes_the_style() {
    let mut style = default_style();
    style.blur = BlurStyle {
        look: BlurToolLook::Pixelate,
        blur_strength: 9,
        pixel_strength: 2,
    };
    let mut t = ToolState::new(style);
    t.set_tool(Tool::Blur);
    let mut d = Document::new(Size { w: 100, h: 100 });
    t.on_input(&mut d, Input::Down(p(10.0, 10.0)), NO);
    t.on_input(&mut d, Input::Up(p(50.0, 40.0)), NO);
    assert_eq!((blur(&d).look, blur(&d).strength), (BlurLook::Pixelate, 2));
}

#[test]
fn blur_tool_does_not_take_hold_of_shapes() {
    let (mut t, mut d) = draw_rectangle(p(10.0, 10.0), p(50.0, 50.0));
    t.set_tool(Tool::Blur);
    // The selected rectangle is let go, and a press on its edge draws a blur.
    assert_eq!(t.selected(), None);
    t.on_input(&mut d, Input::Down(p(30.0, 10.0)), NO);
    t.on_input(&mut d, Input::Up(p(70.0, 70.0)), NO);
    assert_eq!(d.objects().count(), 2);
    assert!(matches!(d.objects().last(), Some((_, Object::Blur(_)))));
    assert!(matches!(d.objects().next(), Some((_, Object::Shape(_)))));
}

/// A line from 10,50 to 90,50 with a blur over 30,30..70,70 in front of it.
fn line_under_blur() -> (ToolState, Document) {
    let (mut t, mut d) = setup(Tool::Shape(ShapeKind::Line));
    t.on_input(&mut d, Input::Down(p(10.0, 50.0)), NO);
    t.on_input(&mut d, Input::Up(p(90.0, 50.0)), NO);
    t.set_tool(Tool::Blur);
    t.on_input(&mut d, Input::Down(p(30.0, 30.0)), NO);
    t.on_input(&mut d, Input::Up(p(70.0, 70.0)), NO);
    let _ = t.changed_area();
    (t, d)
}

fn covers(a: RectF, b: RectF) -> bool {
    a.left <= b.left && a.top <= b.top && a.right >= b.right && a.bottom >= b.bottom
}

#[test]
fn moving_what_a_blur_covers_repaints_the_blur() {
    // The blurred pixels anywhere in the blur depend on what is under it.
    let (mut t, mut d) = line_under_blur();
    t.set_tool(Tool::Select);
    t.on_input(&mut d, Input::Down(p(15.0, 50.0)), NO);
    t.on_input(&mut d, Input::Move(p(15.0, 52.0)), NO);
    let a = t.changed_area().unwrap_or_default();
    assert!(covers(a, r(30.0, 30.0, 70.0, 70.0)), "{a:?}");
    t.on_input(&mut d, Input::Up(p(15.0, 52.0)), NO);
    let (mut t, mut d) = line_under_blur();
    t.set_tool(Tool::Eraser);
    t.on_input(&mut d, Input::Down(p(15.0, 50.0)), NO);
    let a = t.changed_area().unwrap_or_default();
    assert!(covers(a, r(30.0, 30.0, 70.0, 70.0)), "{a:?}");
}

// ---------- Rotation ----------

fn near(a: PointF, b: PointF, by: f32) -> bool {
    (a.x - b.x).abs() <= by && (a.y - b.y).abs() <= by
}

/// A rectangle from 20,30 to 80,70 (centre 50,50, outline 4 px), selected, with the
/// Select tool on. Its rotation handle is 20 DIPs (here pixels) above the outline's
/// outer edge: at 50,8.
fn selected_rectangle() -> (ToolState, Document) {
    let (mut t, d) = draw_rectangle(p(20.0, 30.0), p(80.0, 70.0));
    t.set_tool(Tool::Select);
    assert!(t.selected().is_some());
    (t, d)
}

/// The point `r` pixels from 50,50, `deg` degrees clockwise from straight up.
fn around_centre(deg: f32, r: f32) -> PointF {
    let a = deg.to_radians();
    p(50.0 + r * a.sin(), 50.0 - r * a.cos())
}

#[test]
fn rotation_is_one_undo_step() {
    let (mut t, mut d) = selected_rectangle();
    t.on_input(&mut d, Input::Down(p(50.0, 8.0)), NO);
    assert_eq!(
        t.on_input(&mut d, Input::Move(p(70.0, 20.0)), NO),
        Effect::Redraw
    );
    assert_eq!(
        t.on_input(&mut d, Input::Up(p(92.0, 50.0)), NO),
        Effect::Changed
    );
    assert_eq!(d.objects().count(), 1);
    let s = shape(&d);
    assert!(
        (s.angle - 90.0_f32.to_radians()).abs() < 1e-4,
        "{}",
        s.angle
    );
    // Turned, not moved or resized.
    assert_eq!((s.a, s.b), (p(20.0, 30.0), p(80.0, 70.0)));
    assert_eq!(t.undo(&mut d), Effect::Changed);
    assert_eq!(shape(&d).angle, 0.0);
    assert_eq!(t.undo(&mut d), Effect::Changed);
    assert_eq!(d.objects().count(), 0);
}

#[test]
fn shift_snaps_to_15_degrees() {
    let (mut t, mut d) = selected_rectangle();
    t.on_input(&mut d, Input::Down(p(50.0, 8.0)), SHIFT);
    t.on_input(&mut d, Input::Move(around_centre(37.0, 42.0)), SHIFT);
    t.on_input(&mut d, Input::Up(around_centre(37.0, 42.0)), SHIFT);
    let s = shape(&d);
    assert!(
        (s.angle - 30.0_f32.to_radians()).abs() < 1e-4,
        "{}",
        s.angle
    );
    // Without Shift, the angle follows the pointer.
    let (mut t, mut d) = selected_rectangle();
    t.on_input(&mut d, Input::Down(p(50.0, 8.0)), NO);
    t.on_input(&mut d, Input::Up(around_centre(37.0, 42.0)), NO);
    assert!((shape(&d).angle - 37.0_f32.to_radians()).abs() < 1e-4);
}

#[test]
fn rotated_resize_keeps_the_far_corner() {
    let (mut t, mut d) = setup(Tool::Select);
    d.add(Object::Shape(Shape {
        kind: ShapeKind::Rectangle,
        a: p(20.0, 30.0),
        b: p(80.0, 70.0),
        outline: Color::default(),
        width: 4.0,
        fill: None,
        angle: 30.0_f32.to_radians(),
    }));
    let [_, top_right, _, bottom_left] = shape(&d).corners();
    // Select it by its outline (the top-right corner), then drag that corner.
    t.on_input(&mut d, Input::Down(top_right), NO);
    t.on_input(&mut d, Input::Up(top_right), NO);
    assert!(t.selected().is_some());
    let to = p(top_right.x + 15.0, top_right.y - 10.0);
    t.on_input(&mut d, Input::Down(top_right), NO);
    t.on_input(&mut d, Input::Move(to), NO);
    assert_eq!(t.on_input(&mut d, Input::Up(to), NO), Effect::Changed);
    let s = shape(&d);
    let [_, tr, _, bl] = s.corners();
    assert!(
        near(bl, bottom_left, 0.01),
        "{bl:?} moved from {bottom_left:?}"
    );
    assert!(near(tr, to, 0.01), "{tr:?} is not under the pointer {to:?}");
    assert!((s.angle - 30.0_f32.to_radians()).abs() < 1e-6);
}

#[test]
fn line_rotation_turns_the_ends() {
    let (mut t, mut d) = setup(Tool::Shape(ShapeKind::Line));
    t.on_input(&mut d, Input::Down(p(0.0, 0.0)), NO);
    t.on_input(&mut d, Input::Up(p(100.0, 0.0)), NO);
    t.set_tool(Tool::Select);
    // The handle: 20 px from the outline (2 px) on the line's upper side, at its middle.
    let (handle, _) = crate::rotation_handle(&shape(&d), 1.0);
    assert!(near(handle, p(50.0, -22.0), 1e-3), "{handle:?}");
    t.on_input(&mut d, Input::Down(handle), NO);
    t.on_input(&mut d, Input::Move(p(90.0, -10.0)), NO);
    t.on_input(&mut d, Input::Up(p(90.0, 0.0)), NO);
    let s = shape(&d);
    assert!(near(s.a, p(50.0, -50.0), 1e-3), "{:?}", s.a);
    assert!(near(s.b, p(50.0, 50.0), 1e-3), "{:?}", s.b);
    assert_eq!(s.angle, 0.0, "lines have no angle");
}

#[test]
fn select_takes_hold_of_shapes_and_blurs_only() {
    let (mut t, mut d) = selected_rectangle();
    assert!(t.grabs(&d, p(50.0, 8.0)), "the rotation handle");
    assert!(t.grabs(&d, p(80.0, 70.0)), "a corner");
    assert!(t.grabs(&d, p(50.0, 30.0)), "the outline");
    assert!(!t.grabs(&d, p(50.0, 50.0)), "inside an unfilled rectangle");
    t.set_tool(Tool::Pen);
    t.on_input(&mut d, Input::Down(p(5.0, 90.0)), NO);
    t.on_input(&mut d, Input::Up(p(60.0, 90.0)), NO);
    t.set_tool(Tool::Select);
    assert!(!t.grabs(&d, p(30.0, 90.0)), "a stroke");
    t.set_tool(Tool::Pen);
    assert!(!t.grabs(&d, p(50.0, 30.0)), "a drawing tool takes nothing");
}

/// As Snipping Tool's shape keyboard: the arrows move the selected shape, Alt and the
/// arrows turn it, Shift and the arrows change its width or height; a key held down
/// (Windows' repeats) is one undo step, each new press another.
#[test]
fn keys_move_turn_and_resize_the_selected_shape() {
    let (mut t, mut d) = selected_rectangle();
    // A drag under way: the keys wait.
    t.on_input(&mut d, Input::Down(p(50.0, 30.0)), NO);
    assert_eq!(
        t.key_edit(&mut d, KeyEdit::Move { dx: 1.0, dy: 0.0 }, false),
        Effect::None
    );
    t.on_input(&mut d, Input::Cancel, NO);
    let _ = t.changed_area();
    assert_eq!(
        t.key_edit(&mut d, KeyEdit::Move { dx: 1.0, dy: 0.0 }, false),
        Effect::Changed
    );
    let s = shape(&d);
    assert_eq!((s.a, s.b), (p(21.0, 30.0), p(81.0, 70.0)));
    let a = t.changed_area().unwrap_or_default();
    assert!(a.left <= 18.0 && a.right >= 83.0, "{a:?}");
    // Held: the repeats join the press's step.
    t.key_edit(&mut d, KeyEdit::Move { dx: 0.0, dy: 10.0 }, true);
    t.key_edit(&mut d, KeyEdit::Move { dx: 0.0, dy: 10.0 }, true);
    assert_eq!(shape(&d).a, p(21.0, 50.0));
    d.undo();
    assert_eq!(
        shape(&d).a,
        p(20.0, 30.0),
        "one step for the press and its repeats"
    );
    d.redo();
    // A new press is a step of its own.
    t.key_edit(&mut d, KeyEdit::Resize { dw: 5.0, dh: 0.0 }, false);
    let s = shape(&d);
    assert_eq!(
        (s.a, s.b),
        (p(21.0, 50.0), p(86.0, 90.0)),
        "wider by 5, left edge kept"
    );
    t.key_edit(
        &mut d,
        KeyEdit::Resize {
            dw: 0.0,
            dh: -100.0,
        },
        false,
    );
    let s = shape(&d);
    assert!(
        (s.b.y - s.a.y - MIN_SHAPE_DRAG).abs() < 1e-3,
        "never below the smallest shape"
    );
    d.undo();
    assert_eq!(shape(&d).b, p(86.0, 90.0));
    t.key_edit(&mut d, KeyEdit::Rotate { degrees: 15.0 }, false);
    assert!((shape(&d).angle - 15.0_f32.to_radians()).abs() < 1e-5);
    // Turned, a resize follows the shape's own sides: its top-left corner stays put.
    let corner = shape(&d).corners()[0];
    t.key_edit(&mut d, KeyEdit::Resize { dw: 10.0, dh: 0.0 }, false);
    let s = shape(&d);
    assert!(near(s.corners()[0], corner, 1e-3), "{:?}", s.corners());
    assert!((s.b.x - s.a.x - 75.0).abs() < 1e-3, "{s:?}");
    assert!((s.angle - 15.0_f32.to_radians()).abs() < 1e-5);
    // Nothing selected: the keys do nothing.
    t.set_tool(Tool::Pen);
    assert_eq!(
        t.key_edit(&mut d, KeyEdit::Move { dx: 1.0, dy: 0.0 }, false),
        Effect::None
    );
}

#[test]
fn keys_move_and_resize_a_blur_and_only_move_a_black_box() {
    let (mut t, mut d) = setup(Tool::Blur);
    t.on_input(&mut d, Input::Down(p(10.0, 10.0)), NO);
    t.on_input(&mut d, Input::Up(p(40.0, 30.0)), NO);
    t.key_edit(&mut d, KeyEdit::Move { dx: -1.0, dy: 0.0 }, false);
    t.key_edit(&mut d, KeyEdit::Resize { dw: 0.0, dh: 10.0 }, false);
    t.key_edit(&mut d, KeyEdit::Rotate { degrees: 15.0 }, false);
    match d.objects().next() {
        Some((_, Object::Blur(b))) => assert_eq!(b.rect, r(9.0, 10.0, 39.0, 40.0)),
        other => panic!("{other:?}"),
    }
    let id = d.add(Object::Redaction(Redaction {
        rect: r(50.0, 50.0, 60.0, 60.0),
    }));
    t.set_tool(Tool::Select);
    t.on_input(&mut d, Input::Down(p(55.0, 55.0)), NO);
    t.on_input(&mut d, Input::Up(p(55.0, 55.0)), NO);
    assert_eq!(t.selected(), Some(id));
    assert_eq!(
        t.key_edit(&mut d, KeyEdit::Resize { dw: 5.0, dh: 5.0 }, false),
        Effect::None
    );
    t.key_edit(&mut d, KeyEdit::Move { dx: 0.0, dy: 1.0 }, false);
    assert_eq!(
        d.get(id),
        Some(&Object::Redaction(Redaction {
            rect: r(50.0, 51.0, 60.0, 61.0),
        }))
    );
}
