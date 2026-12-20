//! For any sequence of changes, undoing every step gives back the empty document and redoing
//! every step gives back the final one.

use proptest::prelude::*;
use snip_draw::{Color, Document, Object, ObjectId, Shape, ShapeKind};
use snip_geometry::{PointF, Rect, Size};

#[derive(Debug, Clone)]
enum Op {
    Add(f32),
    Remove(usize),
    Replace(usize, f32),
    Clear,
    Crop(Option<(i32, i32)>),
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        (0.0f32..100.0).prop_map(Op::Add),
        (0usize..8).prop_map(Op::Remove),
        ((0usize..8), (1.0f32..20.0)).prop_map(|(i, w)| Op::Replace(i, w)),
        Just(Op::Clear),
        proptest::option::of((0i32..50, 0i32..50)).prop_map(Op::Crop),
    ]
}

fn shape(x: f32, width: f32) -> Object {
    Object::Shape(Shape {
        kind: ShapeKind::Line,
        a: PointF { x, y: 0.0 },
        b: PointF { x, y: 10.0 },
        outline: Color {
            r: 1,
            g: 2,
            b: 3,
            a: 255,
        },
        width,
        fill: None,
        angle: 0.0,
    })
}

fn snapshot(d: &Document) -> (Vec<(ObjectId, Object)>, Option<Rect>) {
    (
        d.objects().map(|(id, o)| (id, o.clone())).collect(),
        d.crop(),
    )
}

proptest! {
    #[test]
    fn undo_all_then_redo_all(ops in proptest::collection::vec(op(), 0..40)) {
        let mut d = Document::new(Size { w: 100, h: 100 });
        let mut steps = 0usize;
        for op in ops {
            let ids: Vec<ObjectId> = d.objects().map(|(id, _)| id).collect();
            let changed = match op {
                Op::Add(x) => {
                    d.add(shape(x, 2.0));
                    true
                }
                Op::Remove(i) => ids.get(i).is_some_and(|&id| d.remove(id)),
                Op::Replace(i, w) => ids.get(i).is_some_and(|&id| d.replace(id, shape(1.0, w))),
                Op::Clear => d.clear(),
                Op::Crop(c) => d.set_crop(
                    c.map(|(x, y)| Rect { left: x, top: y, right: x + 10, bottom: y + 10 }),
                ),
            };
            if changed {
                steps += 1;
            }
        }
        let end = snapshot(&d);
        for _ in 0..steps {
            prop_assert!(d.undo());
        }
        prop_assert!(!d.can_undo());
        prop_assert_eq!(snapshot(&d), (Vec::new(), None));
        for _ in 0..steps {
            prop_assert!(d.redo());
        }
        prop_assert!(!d.can_redo());
        prop_assert_eq!(snapshot(&d), end);
    }
}
