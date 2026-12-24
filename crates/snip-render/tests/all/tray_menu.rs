//! The tray icon's menu: pictures on the software backend, light and dark, on and paused.

// Test helpers outside `#[test]` functions unwrap too.
#![allow(clippy::unwrap_used)]

use snip_geometry::{Bitmap, Size};
use snip_render::{
    Backend, Renderer, Surface, TrayItem, TrayMenuContent, TrayMenuView, assert_picture,
    paint_tray_menu, tray_menu,
};

/// Room around the menu in the pictures, so its corners show.
const MARGIN: i32 = 16;

/// The menu at 100 % over a plain desktop, with the acrylic layers it paints over
/// Windows' backdrop (the backdrop itself is Windows' and cannot be painted here), with
/// `lit` highlighted. No app icon: the tile stands in for it.
fn menu_picture(dark: bool, paused: bool, lit: TrayItem) -> Bitmap {
    let r = Renderer::new(Backend::Software).unwrap();
    let keys = |k: &str| vec!["Win".to_string(), "Shift".to_string(), k.to_string()];
    let mut menu = tray_menu(
        TrayMenuContent {
            paused,
            recording: false,
            text_extractor: true,
            screenshot_keys: keys("S"),
            record_keys: Vec::new(),
            text_keys: keys("T"),
            ..TrayMenuContent::default()
        },
        100,
    );
    menu.highlight = Some(lit);
    let size = Size {
        w: menu.size.w + 2 * MARGIN as u32,
        h: menu.size.h + 2 * MARGIN as u32,
    };
    let mut t = r.offscreen(size).unwrap();
    let mut p = t.begin().unwrap();
    p.clear(if dark {
        [0x20, 0x20, 0x20, 0xff]
    } else {
        [0xe8, 0xe4, 0xe0, 0xff]
    });
    p.translate(MARGIN as f32, MARGIN as f32, |p| {
        paint_tray_menu(
            p,
            &TrayMenuView {
                menu: &menu,
                dark,
                accent: if dark {
                    [0xff, 0xcd, 0x60, 0xff]
                } else {
                    [0xb8, 0x5f, 0x00, 0xff]
                },
                surface: Surface::System,
                icon: None,
                switch: if paused { 0.0 } else { 1.0 },
                line: if paused { 0.0 } else { 1.0 },
                knob: None,
                thumb: None,
                fades: &[],
            },
        );
    });
    p.finish().unwrap();
    t.read_back().unwrap()
}

#[test]
fn tray_menu_pictures() {
    for (theme, dark) in [("dark", true), ("light", false)] {
        assert_picture(
            &format!("tray-menu-{theme}"),
            &menu_picture(dark, false, TrayItem::NewScreenshot),
        );
        assert_picture(
            &format!("tray-menu-paused-{theme}"),
            &menu_picture(dark, true, TrayItem::TextExtractor),
        );
    }
}
