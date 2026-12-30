//! High-contrast and theme rendering checks for Frame and Spotlight flyouts.
//! Isolated test binary because `snip_render::contrast::set` is process-wide.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use snip_draw::{Tool, default_style};
use snip_geometry::{Bitmap, Rect, Size, dip_to_px};
use snip_render::contrast::{self, DESERT, NIGHT_SKY};
use snip_render::{
    Backend, ControlId, FlyoutKind, FramePanel, Motion, RecordAction, Renderer, SpotPanel,
    TextTools, ToolbarKind, command_row, flyout, markup_toolbar, paint_command_row, paint_flyout,
};

#[test]
fn frame_and_spotlight_flyouts_follow_dark_light_and_contrast_themes() {
    let renderer = Renderer::new(Backend::Software).unwrap();

    for scale in [100u32, 225] {
        let (w, h) = (dip_to_px(960., scale), dip_to_px(620., scale));
        let bounds = Rect {
            left: 0,
            top: 0,
            right: w,
            bottom: h,
        };
        let bar = markup_toolbar(
            ToolbarKind::Editor,
            scale,
            Tool::Select,
            &default_style(),
            true,
            false,
            TextTools::Off,
            RecordAction::Hidden,
        );
        let row = command_row(&bar, w);
        let frame_anchor = row
            .controls
            .iter()
            .find(|c| c.id == ControlId::FrameOptions)
            .unwrap()
            .rect;
        let spot_anchor = row
            .controls
            .iter()
            .find(|c| c.id == ControlId::Spotlight)
            .unwrap()
            .rect;

        let frame_fly = flyout(
            FlyoutKind::Frame(FramePanel {
                on: true,
                look: 4, // None (transparent checker note)
                shape: [52, 12, 55, 0],
                ..FramePanel::default()
            }),
            frame_anchor,
            bounds,
            scale,
            &default_style(),
        );
        let spot_fly = flyout(
            FlyoutKind::Spotlight(SpotPanel {
                label: "Button",
                size: Size { w: 80, h: 30 },
                count: 1,
                parts: true,
                steps: [false, true],
                dim: 60,
                blur: 25,
            }),
            spot_anchor,
            bounds,
            scale,
            &default_style(),
        );

        let paint_both = |dark: bool, palette: Option<contrast::Contrast>| -> (Bitmap, Bitmap) {
            contrast::set(palette);
            let render = |fly: &snip_render::Flyout| -> Bitmap {
                let mut target = renderer
                    .offscreen(Size {
                        w: w as u32,
                        h: h as u32,
                    })
                    .unwrap();
                let mut p = target.begin().unwrap();
                p.clear(if palette.is_some() {
                    [0, 0, 0, 255]
                } else if dark {
                    [32, 32, 32, 255]
                } else {
                    [243, 243, 243, 255]
                });
                let accent = if dark {
                    [247, 209, 96, 255]
                } else {
                    [184, 103, 0, 255]
                };
                paint_command_row(&mut p, &row, dark, accent, None, &Motion::SETTLED);
                paint_flyout(&mut p, fly, dark, accent, None, &Motion::SETTLED);
                p.finish().unwrap();
                target.read_back().unwrap()
            };
            let out = (render(&frame_fly), render(&spot_fly));
            contrast::set(None);
            out
        };

        let (f_dark, s_dark) = paint_both(true, None);
        let (f_light, s_light) = paint_both(false, None);
        let (f_night, s_night) = paint_both(true, Some(NIGHT_SKY));
        let (f_desert, s_desert) = paint_both(false, Some(DESERT));

        assert_ne!(f_dark.bgra, f_light.bgra);
        assert_ne!(f_dark.bgra, f_night.bgra);
        assert_ne!(f_light.bgra, f_desert.bgra);
        assert_ne!(s_dark.bgra, s_light.bgra);
        assert_ne!(s_dark.bgra, s_night.bgra);
        assert_ne!(s_light.bgra, s_desert.bgra);
    }
}
