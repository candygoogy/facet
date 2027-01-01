//! The strip's placement and the pointer's shape.

use super::*;

#[test]
fn every_shape_is_a_system_cursor() {
    let shapes = [
        Shape::Arrow,
        Shape::Cross,
        Shape::SizeNs,
        Shape::SizeWe,
        Shape::SizeNesw,
        Shape::SizeNwse,
        Shape::SizeAll,
    ];
    let handles: Vec<isize> = shapes
        .iter()
        .map(|s| system_cursor(*s).unwrap().0 as isize)
        .collect();
    for (i, h) in handles.iter().enumerate() {
        assert_ne!(*h, 0, "{:?}", shapes[i]);
        // Shared cursors: the same handle each time, so the log can compare them.
        assert_eq!(system_cursor(shapes[i]).unwrap().0 as isize, *h);
        assert!(!handles[..i].contains(h), "{:?}", shapes[i]);
    }
}
