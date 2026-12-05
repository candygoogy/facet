//! Corner card: placement and picture (pure), and pictures on the software backend.

// Test helpers outside `#[test]` functions unwrap too.
#![allow(clippy::unwrap_used)]

use crate::common::rect;
use snip_geometry::{Bitmap, Rect, Size};
use snip_render::{
    Backend, PreviewAction, PreviewNote, PreviewView, Renderer, Surface, assert_picture, cover,
    fit_clip_lines, paint_preview, preview_layout, preview_rect, preview_text_fits, thumbnail,
};
use snip_win::SaveFailure;

#[test]
fn preview_sits_bottom_right_of_work_area() {
    // 360×316 DIPs, 12 DIPs from the right and bottom: at 150 %, 540×474 pixels, 18 in.
    let r = preview_rect(rect(0, 0, 3840, 2088), 150, &PreviewNote::None);
    assert_eq!(r, rect(3282, 1596, 3822, 2070));
}

#[test]
fn thumbnail_keeps_ratio_and_never_enlarges() {
    let max = Size { w: 320, h: 200 };
    let t = thumbnail(&Bitmap::new(Size { w: 1000, h: 500 }), max);
    assert_eq!(t.size, Size { w: 320, h: 160 });
    assert_eq!(t.bgra.len(), 320 * 160 * 4);
    let small = Bitmap::new(Size { w: 100, h: 50 });
    assert_eq!(thumbnail(&small, max), small);
}

/// A synthetic screenshot, 960×540: a window with a title bar and a few coloured blocks
/// on a blue backdrop. Never a capture of the real screen.
fn pattern() -> Bitmap {
    let size = Size { w: 960, h: 540 };
    let mut b = Bitmap::new(size);
    let fill = |b: &mut Bitmap, r: Rect, bgra: [u8; 4]| {
        for y in r.top..r.bottom {
            for x in r.left..r.right {
                let at = (y as usize * size.w as usize + x as usize) * 4;
                b.bgra[at..at + 4].copy_from_slice(&bgra);
            }
        }
    };
    for y in 0..540 {
        let shade = (0x90 + y * 0x50 / 540) as u8;
        fill(&mut b, rect(0, y, 960, y + 1), [shade, 0x70, 0x30, 0xff]);
    }
    fill(&mut b, rect(120, 80, 840, 460), [0xf8, 0xf8, 0xf8, 0xff]);
    fill(&mut b, rect(120, 80, 840, 120), [0xe6, 0xe0, 0xdc, 0xff]);
    fill(&mut b, rect(160, 160, 440, 300), [0x3c, 0x9a, 0xf0, 0xff]);
    fill(&mut b, rect(480, 160, 800, 200), [0x60, 0x60, 0x60, 0xff]);
    fill(&mut b, rect(480, 220, 760, 240), [0xa0, 0xa0, 0xa0, 0xff]);
    fill(&mut b, rect(480, 260, 720, 280), [0xa0, 0xa0, 0xa0, 0xff]);
    fill(&mut b, rect(160, 340, 800, 420), [0x50, 0xb0, 0x40, 0xff]);
    b
}

/// Room around the card in the pictures, so its corners show.
const MARGIN: i32 = 16;

/// The card at 100 % over a plain desktop, on its solid surface (the system backdrop is
/// Windows' and cannot be painted here). `hover` is what the pointer is over.
fn card_picture(
    note: &PreviewNote,
    auto_save: bool,
    hover: Option<PreviewAction>,
    dark: bool,
) -> Bitmap {
    let scale = 100;
    let r = Renderer::new(Backend::Software).unwrap();
    // A recording's lines measured, as the card's window does.
    let mut note = note.clone();
    fit_clip_lines(&r, &mut note, scale).unwrap();
    let note = &note;
    let work = rect(0, 0, 360 + 12 + MARGIN, 400);
    let placed = preview_rect(work, scale, note);
    let card = rect(
        MARGIN,
        MARGIN,
        MARGIN + placed.right - placed.left,
        MARGIN + placed.bottom - placed.top,
    );
    let layout = preview_layout(card, scale, note);
    let src = match note {
        // What protected content gives: an all-black picture.
        PreviewNote::MaybeProtected => {
            let mut b = Bitmap::new(Size { w: 960, h: 540 });
            b.bgra
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .for_each(|p| p[3] = 0xff);
            b
        }
        _ => pattern(),
    };
    // A recording's message has no picture.
    let thumb =
        (layout.media.width() > 0).then(|| r.image(&cover(&src, layout.media.size())).unwrap());
    let size = Size {
        w: (card.right + MARGIN) as u32,
        h: (card.bottom + MARGIN) as u32,
    };
    let mut t = r.offscreen(size).unwrap();
    let mut p = t.begin().unwrap();
    p.clear(if dark {
        [0x20, 0x20, 0x20, 0xff]
    } else {
        [0xe8, 0xe4, 0xe0, 0xff]
    });
    paint_preview(
        &mut p,
        &PreviewView {
            layout: &layout,
            note,
            auto_save,
            thumb: thumb.as_ref(),
            dark,
            // Windows' default blue, as AccentFillColorDefault in each theme.
            accent: if dark {
                [0xff, 0xc2, 0x4c, 0xff]
            } else {
                [0xb8, 0x5f, 0x00, 0xff]
            },
            surface: Surface::System,
            hover,
            pressed: None,
            blends: &[],
        },
    );
    p.finish().unwrap();
    t.read_back().unwrap()
}

/// Each of the four failed-save texts fits the card's room at 100,
/// 125 and 150 %: the title on one line, the message on the lines it is given, none ending
/// with "…". Measured with the renderer's own text layout (software, nothing shown).
#[test]
fn every_failed_save_text_fits_the_card() {
    let renderer = Renderer::new(Backend::Software).unwrap();
    let mut target = renderer.offscreen(Size { w: 8, h: 8 }).unwrap();
    let mut p = target.begin().unwrap();
    for kind in [
        SaveFailure::FolderMissing,
        SaveFailure::NoPermission,
        SaveFailure::DiskFull,
        SaveFailure::Other,
    ] {
        let note = PreviewNote::SaveFailed {
            reason: String::new(),
            kind,
        };
        for scale in [100, 125, 150] {
            assert!(
                preview_text_fits(&mut p, &note, scale),
                "{kind:?} at {scale} %"
            );
        }
    }
    p.finish().unwrap();
}

#[test]
fn preview_pictures() {
    let save_failed = PreviewNote::SaveFailed {
        // As `snip_output::auto_save` words it for a folder it may not write to; the card
        // shows the longest of the four texts, not this.
        reason: "Access is denied. (os error 5)".to_string(),
        kind: SaveFailure::NoPermission,
    };
    let cards = [
        ("saved", PreviewNote::None, true, None),
        ("autosave-off", PreviewNote::None, false, None),
        ("save-failed", save_failed, true, None),
        (
            "close-hover",
            PreviewNote::None,
            true,
            Some(PreviewAction::Dismissed),
        ),
        ("copy-failed", PreviewNote::CopyFailed, true, None),
        ("maybe-protected", PreviewNote::MaybeProtected, true, None),
        // A saved screen recording; the picture stands for its thumbnail.
        (
            "clip-saved",
            PreviewNote::ClipSaved {
                warning: None,
                temporary: false,
            },
            true,
            None,
        ),
        // Auto-save off: copied, never saved, so no folder button and one row.
        (
            "clip-copied",
            PreviewNote::ClipSaved {
                warning: None,
                temporary: true,
            },
            false,
            None,
        ),
        // Saved after a problem: the warning, with the picture and the buttons kept.
        (
            "clip-saved-warning",
            PreviewNote::ClipSaved {
                warning: Some(snip_render::ClipWarning::new(
                    "Your video was saved without sound",
                    "Make sure your audio device is on, isn\u{2019}t being used by another \
                           app, and Facet can use it.",
                )),
                temporary: false,
            },
            true,
            None,
        ),
        // A recording that ended with a message: the longest line Core has.
        (
            "clip-error",
            PreviewNote::ClipMessage(snip_render::ClipWarning::new(
                "Recording stopped",
                "Facet can\u{2019}t save your video in the current save location. Change your \
                       default save location to a folder you can use, then record again.",
            )),
            true,
            None,
        ),
    ];
    for (name, note, auto_save, hover) in &cards {
        for (theme, dark) in [("dark", true), ("light", false)] {
            assert_picture(
                &format!("preview-{name}-{theme}"),
                &card_picture(note, *auto_save, *hover, dark),
            );
        }
    }
}
