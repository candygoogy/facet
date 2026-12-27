//! Windows' contrast themes: pictures of a representative set of surfaces painted with a
//! fixed contrast palette ("Night sky", and "Desert" for a light one), off-screen on the
//! software backend.
//!
//! A test binary of its own: the contrast theme is kept for the whole process
//! (`snip_render::contrast`), so these never share a process with the other pictures,
//! under nextest or `cargo test`. Every test here sets the palette it paints with.

// Test helpers outside `#[test]` functions unwrap too.
#![allow(clippy::unwrap_used)]

use std::sync::Mutex;

use snip_draw::{ShapeKind, Tool, default_style};
use snip_geometry::{Bitmap, Mode, Monitor, MonitorId, Point, Rect, Size};
use snip_render::contrast::{self, Contrast, DESERT, NIGHT_SKY};
use snip_render::{
    Backend, Bar, ChromeLook, ControlId, ControlState, FlyoutKind, Motion, PIN_HINT, PinChrome,
    PreviewNote, PreviewView, RecMic, RecordAction, RecordBarState, RecordBarView, Renderer,
    Surface, TextTools, ToastKind, ToastMessage, ToastView, ToolbarKind, assert_picture,
    capture_bar, command_row, flyout, markup_toolbar, paint_bar, paint_canvas, paint_command_row,
    paint_flyout, paint_picture_edge, paint_preview, paint_record_bar, paint_toast, preview_layout,
    preview_rect, record_bar, toast_layout, toast_message_width, toast_rect,
};

/// The palette is the process's: one test paints at a time.
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

/// An accent no contrast picture may show: Highlight takes its place.
const ACCENT: [u8; 4] = [0x00, 0x80, 0xff, 0xff];

fn rect(left: i32, top: i32, right: i32, bottom: i32) -> Rect {
    Rect {
        left,
        top,
        right,
        bottom,
    }
}

fn centre(r: Rect) -> Point {
    Point {
        x: (r.left + r.right) / 2,
        y: (r.top + r.bottom) / 2,
    }
}

/// Paints with `paint` on a `size` picture cleared to `under`, with `palette` kept.
fn picture(
    palette: Contrast,
    size: Size,
    under: [u8; 4],
    paint: impl FnOnce(&Renderer, &mut snip_render::Painter<'_>),
) -> Bitmap {
    contrast::set(Some(palette));
    let r = Renderer::new(Backend::Software).unwrap();
    let mut t = r.offscreen(size).unwrap();
    let mut p = t.begin().unwrap();
    p.clear(under);
    paint(&r, &mut p);
    p.finish().unwrap();
    t.read_back().unwrap()
}

/// A frozen screen under the dim: what bars over the overlay sit on.
const SCREEN: [u8; 4] = [0x6a, 0x5e, 0x50, 0xff];

fn on(c: &[u8; 4], picture: &Bitmap) -> usize {
    picture
        .bgra
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|p| *p == c)
        .count()
}

/// The capture bar with its mode menu open (Rectangle current, Window highlighted) and,
/// below, the closed bar with the drop-down hovered, Video pressed, Quick markup disabled
/// and the keyboard focus on Close.
fn capture_bar_sheet(palette: Contrast) -> Bitmap {
    let size = Size {
        w: 400,
        h: if cfg!(feature = "scrolling") {
            360
        } else {
            320
        },
    };
    picture(palette, size, SCREEN, |_, p| {
        let m = Monitor {
            id: MonitorId(1),
            bounds: rect(0, 0, 400, 240),
            hdr: false,
            scale_percent: 100,
        };
        let mut open = capture_bar(&m, Mode::Rectangle, true, true, true, false);
        let at = |bar: &Bar, id| {
            let item = bar.menu.items.iter().find(|i| i.id == id).map(|i| i.rect);
            centre(item.unwrap_or_else(|| bar.controls.iter().find(|c| c.id == id).unwrap().rect))
        };
        open.click(at(&open, ControlId::ModeMenu));
        open.hover(Some(at(&open, ControlId::ModeWindow)));
        paint_bar(p, &open, true, ACCENT, None);
        let mut closed = capture_bar(&m, Mode::Rectangle, true, true, false, false);
        for c in &mut closed.controls {
            c.state = match c.id {
                ControlId::ModeMenu => ControlState::Hovered,
                ControlId::Video => ControlState::Pressed,
                ControlId::QuickMarkup => ControlState::Disabled,
                _ => c.state,
            };
        }
        let closed = closed.translate(0, size.h as i32 - 72);
        paint_bar(p, &closed, true, ACCENT, Some(ControlId::Close));
    })
}

#[test]
fn capture_bar_and_menu_follow_the_contrast_theme() {
    let _one = ONE_AT_A_TIME.lock().unwrap();
    for (palette, name) in [(NIGHT_SKY, "night-sky"), (DESERT, "desert")] {
        let shown = capture_bar_sheet(palette);
        assert_eq!(on(&ACCENT, &shown), 0, "no accent in a contrast theme");
        assert!(
            on(&palette.highlight, &shown) > 0,
            "hover and the menu's item in Highlight"
        );
        let bar = if cfg!(feature = "scrolling") {
            "contrast-capture-bar-scrolling"
        } else {
            "contrast-capture-bar"
        };
        assert_picture(&format!("{bar}-{name}"), &shown);
    }
}

/// Quick markup's toolbar with the pen chosen and its flyout open, and the editor's with
/// the shapes flyout, Redo focused.
#[test]
fn markup_toolbar_and_flyouts_follow_the_contrast_theme() {
    let _one = ONE_AT_A_TIME.lock().unwrap();
    let size = Size { w: 720, h: 420 };
    let shown = picture(NIGHT_SKY, size, SCREEN, |_, p| {
        let style = default_style();
        let bounds = rect(0, 0, 720, 420);
        let bar = |kind, tool, at: i32| {
            markup_toolbar(
                kind,
                100,
                tool,
                &style,
                true,
                false,
                TextTools::Hidden,
                RecordAction::Hidden,
            )
            .translate(8, at)
        };
        let over = bar(ToolbarKind::Overlay, Tool::Pen, 8);
        let ed = bar(ToolbarKind::Editor, Tool::Shape(ShapeKind::Oval), 80);
        let anchor = |b: &Bar, id| b.controls.iter().find(|c| c.id == id).unwrap().rect;
        let pen = flyout(
            FlyoutKind::Pen,
            anchor(&over, ControlId::Pen),
            bounds,
            100,
            &style,
        );
        let shapes = flyout(
            FlyoutKind::Shapes(ShapeKind::Oval),
            anchor(&ed, ControlId::Shapes),
            bounds,
            100,
            &style,
        );
        paint_bar(p, &over, true, ACCENT, None);
        paint_bar(p, &ed, true, ACCENT, Some(ControlId::Redo));
        paint_flyout(p, &pen, true, ACCENT, None, &Motion::SETTLED);
        paint_flyout(p, &shapes, true, ACCENT, None, &Motion::SETTLED);
    });
    assert_eq!(on(&ACCENT, &shown), 0, "no accent in a contrast theme");
    assert_picture("contrast-markup-night-sky", &shown);

    // Normal caption grips are white on any picture. Contrast themes must
    // use Window for the grips and WindowText for the frame instead.
    let caption = snip_draw::TextBox {
        rect: rect(30, 50, 130, 94).into(),
        handle_scale: 1.,
        ..Default::default()
    };
    for palette in [NIGHT_SKY, DESERT] {
        let frame = picture(palette, Size { w: 160, h: 120 }, SCREEN, |_, p| {
            snip_render::paint_caption_frame(
                p,
                &caption,
                snip_render::ViewTransform::IDENTITY,
                ACCENT,
                false,
                1.,
            );
        });
        assert_eq!(frame.pixel(22, 42), Some(palette.window));
        assert_eq!(frame.pixel(50, 42), Some(palette.text));
    }
}

#[test]
fn toasts_follow_the_contrast_theme() {
    let _one = ONE_AT_A_TIME.lock().unwrap();
    let messages = [
        ToastMessage {
            kind: ToastKind::Done,
            text: "Screenshot copied to clipboard",
        },
        ToastMessage {
            kind: ToastKind::Problem,
            text: "Facet couldn't save the screenshot",
        },
    ];
    let size = Size { w: 440, h: 128 };
    let shown = picture(NIGHT_SKY, size, [0x20, 0x20, 0x20, 0xff], |r, p| {
        for (i, message) in messages.into_iter().enumerate() {
            let width = toast_message_width(r, &message, 100).unwrap();
            let placed = toast_rect(rect(0, 0, 440, 400), 100, width);
            let top = 16 + 56 * i as i32;
            let toast = rect(
                16,
                top,
                16 + placed.right - placed.left,
                top + placed.bottom - placed.top,
            );
            let layout = toast_layout(toast, 100);
            let view = ToastView {
                layout: &layout,
                message,
                dark: true,
                surface: Surface::System,
            };
            paint_toast(p, &view);
        }
    });
    assert_picture("contrast-toast-night-sky", &shown);
}

/// The editor's command row over its canvas, with a picture of grey stripes.
#[test]
fn editor_command_row_follows_the_contrast_theme() {
    let _one = ONE_AT_A_TIME.lock().unwrap();
    let size = Size { w: 720, h: 240 };
    let shown = picture(NIGHT_SKY, size, NIGHT_SKY.window, |r, p| {
        let mut bar = markup_toolbar(
            ToolbarKind::Editor,
            100,
            Tool::Pen,
            &default_style(),
            true,
            false,
            TextTools::Hidden,
            RecordAction::Hidden,
        );
        for c in &mut bar.controls {
            if c.id == ControlId::Highlighter {
                c.state = ControlState::Hovered;
            }
        }
        let row = command_row(&bar, 720);
        let mut stripes = Bitmap::new(Size { w: 300, h: 150 });
        for (i, px) in stripes.bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let v = if (i % 300) / 20 % 2 == 0 { 0xe0 } else { 0x60 };
            *px = [v, v, v, 0xff];
        }
        let image = r.image(&stripes).unwrap();
        let shown_at = rect(210, 69, 510, 219);
        paint_canvas(p, rect(0, 48, 720, 240), shown_at, true, 100);
        p.bitmap(&image, rect(0, 0, 300, 150), shown_at.into());
        paint_picture_edge(p, shown_at, true, 100);
        paint_command_row(
            p,
            &row,
            true,
            ACCENT,
            Some(ControlId::Undo),
            &Motion::SETTLED,
        );
    });
    assert_eq!(on(&ACCENT, &shown), 0, "no accent in a contrast theme");
    assert_picture("contrast-editor-night-sky", &shown);
}

/// The corner card of a saved screen recording, its Copy button under the pointer.
#[test]
fn corner_card_follows_the_contrast_theme() {
    let _one = ONE_AT_A_TIME.lock().unwrap();
    let note = PreviewNote::ClipSaved {
        warning: None,
        temporary: false,
    };
    let placed = preview_rect(rect(0, 0, 388, 400), 100, &note);
    let card = rect(
        16,
        16,
        16 + placed.right - placed.left,
        16 + placed.bottom - placed.top,
    );
    let size = Size {
        w: (card.right + 16) as u32,
        h: (card.bottom + 16) as u32,
    };
    let shown = picture(NIGHT_SKY, size, [0x20, 0x20, 0x20, 0xff], |r, p| {
        let layout = preview_layout(card, 100, &note);
        let mut b = Bitmap::new(layout.media.size());
        for (i, px) in b.bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            *px = [(i % 251) as u8, 0x70, 0xc0, 0xff];
        }
        let thumb = r.image(&b).unwrap();
        let hover = layout
            .buttons
            .iter()
            .find(|b| b.label == "Copy")
            .map(|b| b.action);
        paint_preview(
            p,
            &PreviewView {
                layout: &layout,
                note: &note,
                auto_save: true,
                thumb: Some(&thumb),
                dark: true,
                accent: ACCENT,
                surface: Surface::System,
                hover,
                pressed: None,
                blends: &[],
            },
        );
    });
    assert_eq!(on(&ACCENT, &shown), 0, "no accent in a contrast theme");
    assert_picture("contrast-card-night-sky", &shown);
}

/// The record bar recording, and paused with Pause under the pointer.
#[test]
fn record_bar_follows_the_contrast_theme() {
    let _one = ONE_AT_A_TIME.lock().unwrap();
    let states = [
        RecordBarState {
            paused: false,
            elapsed_ms: 7_000,
            system_sound: true,
            mic: RecMic::On,
        },
        RecordBarState {
            paused: true,
            elapsed_ms: 84_000,
            system_sound: true,
            mic: RecMic::Off,
        },
    ];
    let size = Size { w: 440, h: 128 };
    let shown = picture(NIGHT_SKY, size, [0x2b, 0x24, 0x1f, 0xff], |_, p| {
        for (i, s) in states.iter().enumerate() {
            let top = i as i32 * 64;
            let zone = rect(20, top - 400, 420, top);
            let mut bar = record_bar(zone, rect(0, top - 400, 440, top + 64), 100, s);
            if s.paused {
                for c in &mut bar.controls {
                    if c.id == ControlId::RecPause {
                        c.state = ControlState::Hovered;
                    }
                }
            }
            paint_record_bar(
                p,
                &RecordBarView {
                    bar: &bar,
                    state: s,
                    since_ms: 1_500,
                    changed: false,
                    word_from: 0.0,
                    dark: true,
                    accent: ACCENT,
                    surface: Surface::System,
                    focus: None,
                    motion: &Motion::SETTLED,
                    animate: false,
                    mic_level: 0.0,
                    dot_layer: false,
                },
            );
        }
    });
    assert_eq!(on(&ACCENT, &shown), 0, "no accent in a contrast theme");
    assert_picture("contrast-record-bar-night-sky", &shown);
}

/// A hidden window for a pin's layer and its chrome's.
fn hidden_window() -> isize {
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_POPUP,
    };
    // SAFETY: a plain popup of the predefined STATIC class, without WS_VISIBLE.
    unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOREDIRECTIONBITMAP,
            windows::core::w!("STATIC"),
            windows::core::w!(""),
            WS_POPUP,
            0,
            0,
            100,
            100,
            None,
            None,
            None,
            None,
        )
    }
    .unwrap()
    .0 as isize
}

/// A pin that shows as a contrast theme comes, changes or goes paints every part of its
/// chrome again, its shadows and hint too, as a pin made then would.
#[test]
fn a_pin_s_chrome_follows_the_contrast_theme() {
    let _one = ONE_AT_A_TIME.lock().unwrap();
    contrast::set(None);
    let r = Renderer::new(Backend::Software).unwrap();
    let layer = r.for_pin_window(hidden_window()).unwrap();
    let look = || {
        let c = contrast::current();
        ChromeLook {
            dark: true,
            accent: c.map_or(ACCENT, |c| c.highlight),
            on_accent: c.map_or([0, 0, 0, 255], |c| c.highlight_text),
            high_contrast: c.is_some(),
            animate: false,
        }
    };
    let show = |chrome: &PinChrome| {
        let before = chrome.arts_painted();
        let pin = Size { w: 400, h: 300 };
        chrome.layout(Some(&r), pin, None, 100, look()).unwrap();
        let monitor = rect(0, 0, 1920, 1080);
        let at = Point { x: 40, y: 40 };
        chrome.hint(&r, PIN_HINT, at, monitor).unwrap();
        chrome.arts_painted() - before
    };
    let chrome = r.pin_chrome(&layer, hidden_window(), 100, look()).unwrap();
    show(&chrome);
    let all = chrome.arts_painted();
    assert_eq!(show(&chrome), 0, "nothing changed");
    contrast::set(Some(NIGHT_SKY));
    assert_eq!(show(&chrome), all, "a contrast theme comes");
    // The same Highlight: what shows only that stays (the ring, glow, lift and badge).
    contrast::set(Some(Contrast {
        highlight: NIGHT_SKY.highlight,
        highlight_text: NIGHT_SKY.highlight_text,
        ..DESERT
    }));
    assert!(
        show(&chrome) >= 4,
        "another one: the button's looks and the hint"
    );
    contrast::set(None);
    assert_eq!(show(&chrome), all, "it goes");
}

/// Without a contrast theme the bars paint as before: the theme is only a cached check.
#[test]
fn turning_the_contrast_theme_off_brings_the_normal_look_back() {
    let _one = ONE_AT_A_TIME.lock().unwrap();
    let with = capture_bar_sheet(NIGHT_SKY);
    contrast::set(None);
    assert!(!contrast::is_on());
    let r = Renderer::new(Backend::Software).unwrap();
    let mut t = r.offscreen(Size { w: 400, h: 320 }).unwrap();
    let mut p = t.begin().unwrap();
    p.clear(SCREEN);
    let m = Monitor {
        id: MonitorId(1),
        bounds: rect(0, 0, 400, 240),
        hdr: false,
        scale_percent: 100,
    };
    let bar = capture_bar(&m, Mode::Rectangle, true, true, false, false);
    paint_bar(&mut p, &bar, true, ACCENT, None);
    p.finish().unwrap();
    let without = t.read_back().unwrap();
    assert_ne!(with, without);
    assert_eq!(
        on(&NIGHT_SKY.window, &without),
        0,
        "no Window black on the normal bar"
    );
}
