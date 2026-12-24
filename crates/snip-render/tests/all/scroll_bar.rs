//! The scroll bar's pictures, on the software backend.

use crate::common::{paint_offscreen, rect};
use snip_geometry::Size;
use snip_render::{
    Backend, Motion, Renderer, ScrollBarState, ScrollBarView, ScrollWho, Surface, assert_picture,
    paint_scroll_bar, scroll_bar,
};

/// The bar as it shows while Facet scrolls, while the user does and while it waits for the
/// user to scroll back, dark and light, on the opaque surface.
#[test]
fn scroll_bar_pictures() {
    let r = Renderer::new(Backend::Software).unwrap();
    let zone = rect(200, 200, 1000, 800);
    let area = rect(0, 0, 1920, 1040);
    for (who, height, name) in [
        (ScrollWho::Facet, 12_480, "auto"),
        (ScrollWho::Hand, 9_312, "hand"),
        (ScrollWho::Waiting, 8_240, "waiting"),
    ] {
        let state = ScrollBarState {
            height,
            who,
            max_height: 30_000,
        };
        let placed = scroll_bar(zone, area, 100, &state);
        let bar = placed.translate(20 - placed.rect.left, 20 - placed.rect.top);
        let size = Size {
            w: placed.rect.width() + 40,
            h: placed.rect.height() + 40,
        };
        for (theme, dark) in [("dark", true), ("light", false)] {
            let picture = paint_offscreen(&r, size, |p| {
                p.clear(if dark {
                    [0x1f, 0x1a, 0x16, 0xff]
                } else {
                    [0x9a, 0x94, 0x90, 0xff]
                });
                paint_scroll_bar(
                    p,
                    &ScrollBarView {
                        bar: &bar,
                        state: &state,
                        dark,
                        accent: [0xd4, 0x78, 0x00, 0xff],
                        surface: Surface::Solid,
                        focus: None,
                        motion: &Motion::SETTLED,
                    },
                );
            });
            assert_picture(&format!("scroll-bar-{name}-{theme}"), &picture);
        }
    }
}
