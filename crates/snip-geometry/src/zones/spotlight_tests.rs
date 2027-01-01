use super::*;
fn rect(x: i32, w: i32) -> Rect {
    Rect {
        left: x,
        top: 0,
        right: x + w,
        bottom: 120,
    }
}
fn part(r: Rect) -> Zone {
    Zone {
        rect: r,
        kind: ZoneKind::Part,
        depth: 1,
        raw_depth: 0,
        control: 50000,
    }
}
#[test]
fn clipping_preserves_nested_levels_and_z_order_on_a_negative_monitor() {
    let tree = ZoneTree::at_scale(
        rect(-600, 900),
        [
            part(rect(-500, 500)),
            part(rect(-430, 130)),
            part(rect(-415, 130)),
            part(rect(50, 90)),
        ],
        ZoneScale::new(150),
    );
    let mut remaining = 4000;
    let copy = tree.captured(rect(-460, 440), &mut remaining).unwrap();
    assert_eq!(copy.window().rect, rect(0, 440));
    assert_eq!(copy.bridge_px, tree.bridge_px);
    assert_eq!(
        copy.chain(Point { x: 60, y: 4 }).last().unwrap().rect,
        rect(45, 130)
    );
    assert_eq!(remaining, 3996);
    assert!(
        copy.zones()
            .all(|z| z.rect.left >= 0 && z.rect.right <= 440)
    );
}
#[test]
fn the_budget_is_shared_by_all_windows_and_native_alternates() {
    let window = rect(0, 600);
    let tree = ZoneTree::new(window, [part(rect(44, 100)), part(rect(180, 160))]);
    let tree = tree
        .clone()
        .with_native_hits(std::sync::Arc::new(tree), window, vec![]);
    let mut left = 5;
    let copy = tree.captured(window, &mut left).unwrap();
    assert_eq!(left, 0);
    assert!(tree.captured(window, &mut left).is_none());
    assert_eq!(copy.len() + copy.native.unwrap().tree.len(), 5);
}
