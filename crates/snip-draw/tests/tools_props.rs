//! Any input sequence leaves the tools in a sane state.

use proptest::prelude::*;
use snip_draw::{Document, Input, Mods, ShapeKind, Tool, ToolState, default_style};
use snip_geometry::{PointF, Size};

fn point() -> impl Strategy<Value = PointF> {
    (-200.0f32..400.0, -200.0f32..400.0).prop_map(|(x, y)| PointF { x, y })
}

fn input() -> impl Strategy<Value = Input> {
    prop_oneof![
        point().prop_map(Input::Down),
        point().prop_map(Input::Move),
        point().prop_map(Input::Up),
        Just(Input::Cancel),
    ]
}

fn tool() -> impl Strategy<Value = Tool> {
    prop_oneof![
        Just(Tool::Pen),
        Just(Tool::Highlighter),
        Just(Tool::Eraser),
        Just(Tool::Shape(ShapeKind::Rectangle)),
        Just(Tool::Shape(ShapeKind::Arrow)),
        Just(Tool::Select),
        Just(Tool::Blur),
    ]
}

#[derive(Debug, Clone)]
enum Act {
    In(Input, bool),
    Tool(Tool),
    Undo,
    Redo,
}

fn act() -> impl Strategy<Value = Act> {
    prop_oneof![
        8 => (input(), any::<bool>()).prop_map(|(i, s)| Act::In(i, s)),
        1 => tool().prop_map(Act::Tool),
        1 => Just(Act::Undo),
        1 => Just(Act::Redo),
    ]
}

proptest! {
    #[test]
    fn never_panics_and_ends_clean(acts in proptest::collection::vec(act(), 0..80)) {
        let mut t = ToolState::new(default_style());
        let mut d = Document::new(Size { w: 200, h: 200 });
        for a in acts {
            match a {
                Act::In(i, shift) => {
                    t.on_input(&mut d, i, Mods { shift });
                    if matches!(i, Input::Up(_) | Input::Cancel) {
                        prop_assert!(t.in_progress().is_none());
                        prop_assert!(t.hidden().is_none());
                    }
                }
                Act::Tool(x) => { t.set_tool(x); }
                Act::Undo => { t.undo(&mut d); }
                Act::Redo => { t.redo(&mut d); }
            }
            if let Some(id) = t.selected() {
                prop_assert!(d.get(id).is_some());
            }
            if let Some(id) = t.hidden() {
                prop_assert!(d.get(id).is_some());
            }
        }
    }
}
