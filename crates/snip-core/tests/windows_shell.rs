//! Share placements.

use snip_draw::{Tool, default_style};
use snip_geometry::{Point, dip_to_px};
use snip_render::{
    ControlId, RecordAction, TextTools, ToolbarKind, command_row, command_row_min_width,
    markup_toolbar,
};

#[test]
fn share_follows_copy_only_in_the_editor_even_at_minimum_width() {
    use ControlId::{Copy, More, Share};
    let scale = 100;
    for text in [TextTools::Hidden, TextTools::Off, TextTools::On] {
        let toolbar = |kind| {
            markup_toolbar(
                kind,
                scale,
                Tool::Select,
                &default_style(),
                false,
                false,
                text,
                RecordAction::Hidden,
            )
        };
        assert!(
            !toolbar(ToolbarKind::Overlay)
                .controls
                .iter()
                .any(|c| c.id == Share)
        );
        let bar = toolbar(ToolbarKind::Editor);
        let width = command_row_min_width(&bar);
        let row = command_row(&bar, width);
        assert_eq!(command_row_min_width(&row), width);
        assert_eq!(row.next_focus(Some(Copy), false), Share);
        assert_eq!(row.next_focus(Some(More), true), Share);
        assert_eq!(row.next_focus(Some(Share), false), More);
        let rect = row.controls.iter().find(|c| c.id == Share).unwrap().rect;
        assert!(rect.width() >= dip_to_px(36., scale) as u32);
        for x in rect.left..rect.right {
            assert_eq!(
                row.hit(Point { x, y: rect.top }),
                Some(Share),
                "{text:?} x={x}"
            );
        }
    }
}
