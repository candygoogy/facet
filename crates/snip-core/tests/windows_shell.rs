//! Share placements.
#![expect(
    clippy::unwrap_used,
    reason = "a missing Share button or empty action row fails the layout test"
)]

use snip_draw::{Tool, default_style};
use snip_geometry::{Point, Rect, dip_to_px};
use snip_render::{
    Bar, ControlId, ControlState, RecordAction, TextTools, ToolbarKind, command_row,
    command_row_min_width, markup_toolbar,
};
use snip_win::share;

fn hover_share(bar: &mut Bar, id: ControlId) {
    assert!(
        bar.controls
            .windows(2)
            .all(|pair| pair[0].rect.right <= pair[1].rect.left)
    );
    let button = bar.controls.iter_mut().find(|c| c.id == id).unwrap();
    assert_eq!(button.tooltip, share::LABEL);
    assert_eq!(button.icon.to_string(), share::GLYPH);
    assert_eq!(button.state, ControlState::Normal);
    button.state = ControlState::Hovered;
}

#[test]
fn share_follows_copy_only_in_the_editor_even_at_minimum_width() {
    use ControlId::{Copy, More, Share};
    for scale in 100..=200 {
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
            let mut row = command_row(&bar, width);
            assert_eq!(command_row_min_width(&row), width);
            assert_eq!(row.next_focus(Some(Copy), false), Share);
            assert_eq!(row.next_focus(Some(More), true), Share);
            assert_eq!(row.next_focus(Some(Share), false), More);
            hover_share(&mut row, Share);
            let bounds = Rect {
                bottom: dip_to_px(400., scale),
                ..row.rect
            };
            let tip = snip_render::tooltip_for(&row, Share, bounds).unwrap();
            assert_eq!(tip.text, share::LABEL);
            let rect = row.controls.iter().find(|c| c.id == Share).unwrap().rect;
            assert!(rect.width() >= dip_to_px(36., scale) as u32);
            for x in rect.left..rect.right {
                assert_eq!(row.hit(Point { x, y: rect.top }), Some(Share));
            }
        }
    }
}
