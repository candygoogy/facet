//! Share placements.
#![expect(
    clippy::unwrap_used,
    reason = "a missing Share button or empty action row fails the layout test"
)]

use snip_draw::{Tool, default_style};
use snip_geometry::{Point, Rect, dip_to_px};
use snip_render::{
    Bar, ClipBarState, ControlId, ControlState, PreviewAction, PreviewLayout, PreviewNote,
    RecordAction, TextTools, ToolbarKind, clip_bar, command_row, command_row_min_width,
    markup_toolbar, preview_layout, preview_rect,
};
use snip_win::share;

const ACTION: PreviewAction = PreviewAction::Share;

fn card(scale: u32, note: &PreviewNote, left: i32) -> PreviewLayout {
    let rect = preview_rect(Rect::default(), scale, note);
    let bounds = rect.translate(left - rect.left, -rect.top);
    let layout = preview_layout(bounds, scale, note);
    let (count, row) = match note {
        PreviewNote::ClipSaved { temporary, .. } => (if *temporary { 3 } else { 4 }, 288.),
        _ => (2, 268.),
    };
    assert_eq!(layout.card, bounds);
    assert_eq!(layout.buttons.len(), count);
    assert_eq!(layout.buttons.capacity(), count);
    assert_eq!(layout.buttons[0].rect.left, left + dip_to_px(16., scale));
    assert_eq!(
        layout.buttons.last().unwrap().rect.right,
        left + dip_to_px(344., scale)
    );
    assert_eq!(
        layout.buttons.iter().filter(|b| b.action == ACTION).count(),
        1
    );
    let mut end = left;
    for button in &layout.buttons {
        let r = button.rect;
        assert!(r.left >= end && r.right < layout.card.right && r.bottom < layout.card.bottom);
        assert_eq!(r.top, dip_to_px(row, scale));
        assert_eq!(r.bottom, dip_to_px(row + 32., scale));
        if button.icon_only {
            assert!(r.width().abs_diff(r.height()) <= 1);
        } else {
            assert!(r.width() >= dip_to_px(100., scale) as u32);
        }
        let point = Point {
            x: (r.left + r.right) / 2,
            y: (r.top + r.bottom) / 2,
        };
        assert_eq!(layout.hit(point), Some(button.action));
        assert_eq!(layout.name_at(point), Some(button.label));
        if button.action == ACTION {
            assert_eq!(button.label, share::LABEL);
            assert_eq!(button.glyph, Some(share::GLYPH));
            assert_eq!(layout.tip_at(point).is_some(), button.icon_only);
        } else if button.action == PreviewAction::Folder {
            assert_eq!(Some(button), layout.buttons.last());
            assert_eq!(r.left, left + dip_to_px(312., scale));
        }
        end = r.right + dip_to_px(7., scale);
    }
    layout
}

fn notes() -> [PreviewNote; 3] {
    [
        PreviewNote::None,
        PreviewNote::ClipSaved {
            warning: None,
            temporary: false,
        },
        PreviewNote::ClipSaved {
            warning: None,
            temporary: true,
        },
    ]
}

#[test]
fn the_action_row_fits_at_every_scale_and_uses_one_layout_for_clicks_and_names() {
    for scale in 100..=200 {
        for note in notes() {
            card(scale, &note, 0);
        }
    }
}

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

#[test]
fn saved_clip_share_uses_the_shared_label_and_icon_at_each_scale() {
    let state = ClipBarState {
        playing: false,
        muted: false,
        position_ms: 0,
        duration_ms: 81000,
        trimming: false,
        busy: None,
        kept_ms: 0,
        kept_frames: 0,
        temporary: false,
    };
    for scale in [100, 125, 150, 200] {
        let px = |dip| dip_to_px(dip, scale);
        let mut bar = clip_bar(
            Rect {
                left: 0,
                top: px(396.),
                right: px(1104.),
                bottom: px(440.),
            },
            scale,
            &state,
        );
        hover_share(&mut bar, ControlId::ClipShare);
    }
}
