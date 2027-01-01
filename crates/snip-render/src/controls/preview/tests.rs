use super::*;

#[test]
fn motion_pass_card_press_interrupts_hover_at_once() {
    let layout = preview_layout(rect(0, 0, 360, 316), 100, &PreviewNote::None);
    let mut looks = PreviewLooks::default();
    let start = Instant::now();
    let open = Some(PreviewAction::Open);
    looks.set(&layout, open, None, start, true);
    let down = start + PREVIEW_BLEND / 4;
    assert!(looks.set(&layout, open, open, down, true));
    assert!(!looks.running(down, true));
    looks.set(&layout, open, None, down, true);
    assert_eq!(looks.blends_at(down, true)[0].from, ControlState::Pressed);
    assert!(!looks.running(down + PREVIEW_BLEND, true));
}

fn rect(left: i32, top: i32, right: i32, bottom: i32) -> Rect {
    Rect {
        left,
        top,
        right,
        bottom,
    }
}

fn failed_save() -> PreviewNote {
    PreviewNote::SaveFailed {
        reason: String::new(),
        kind: SaveFailure::Other,
    }
}

#[test]
fn recording_cards_offer_only_available_actions_and_fit_the_window() {
    use PreviewAction::{Copy, Dismissed, Folder, Open, Share};
    let saved = PreviewNote::ClipSaved {
        warning: None,
        temporary: false,
    };
    let temporary = PreviewNote::ClipSaved {
        warning: None,
        temporary: true,
    };
    let warning = PreviewNote::ClipSaved {
        warning: Some(ClipWarning::new(
            "Your video was saved without sound",
            "Make sure your audio device is on, isn\u{2019}t being used by another app, and \
             Facet can use it.",
        )),
        temporary: false,
    };

    let message = PreviewNote::ClipMessage(ClipWarning::new(
        "Recording stopped",
        "A display has been disconnected. Check the connection, then try again.",
    ));

    let actions = [
        (Open, CLIP_OPEN),
        (Copy, CLIP_COPY),
        (Share, "Share"),
        (Folder, CLIP_FOLDER),
    ];
    for (note, h, count, on_click) in [
        (&saved, 336, 4, Open),
        (&temporary, 336, 3, Open),
        (&warning, 356, 4, Open),
        (&message, 92, 0, Dismissed),
    ] {
        assert_eq!(card_height_dip(note), h as f32, "{note:?}");
        let l = preview_layout(rect(0, 0, 360, h), 100, note);
        assert_eq!(l.buttons.len(), count, "{note:?}");
        assert_eq!(l.hit(Point { x: 100, y: 50 }), Some(on_click), "{note:?}");
        assert_eq!(l.media.width() == 0, count == 0, "{note:?}");
        for (b, &(action, label)) in l.buttons.iter().zip(&actions) {
            assert_eq!(
                (b.action, b.label, b.accent),
                (action, label, false),
                "{note:?}"
            );
            let at = Point {
                x: b.rect.left + 1,
                y: b.rect.top + 1,
            };
            assert_eq!(l.hit(at), Some(action), "{note:?}");
            if matches!(action, Share | Folder) {
                assert_eq!(l.tip_at(at).map(|t| t.label), Some(label), "{note:?}");
                assert_eq!(l.name_at(at), Some(label), "{note:?}");
            } else {
                assert!(l.tip_at(at).is_none(), "{note:?}");
            }
        }
    }
    assert_eq!(
        preview_layout(rect(0, 0, 360, 336), 100, &temporary).hit(Point { x: 100, y: 330 }),
        Some(Open)
    );
    assert_eq!(content(&warning, true).status, Status::Caution);
    assert_eq!(message_lines("Free up some disk space, then try again."), 1);
    assert_eq!(message_lines(&"word ".repeat(80)), 4);
    // No card is taller: the window made for it never grows.
    let tallest = tallest_preview_rect(rect(0, 0, 1000, 1000), 100);
    let notes = [
        saved,
        PreviewNote::ClipSaved {
            warning: Some(ClipWarning::new("", LONG)),
            temporary: false,
        },
        PreviewNote::None,
        PreviewNote::CopyFailed,
        // The longest of the four failed-save texts.
        PreviewNote::SaveFailed {
            reason: String::new(),
            kind: SaveFailure::NoPermission,
        },
        PreviewNote::MaybeProtected,
        PreviewNote::ClipMessage(ClipWarning::new("", LONG)),
    ];
    for n in &notes {
        let r = preview_rect(rect(0, 0, 1000, 1000), 100, n);
        assert!(r.top >= tallest.top, "{n:?}");
    }
}

/// Longer than any card's room.
const LONG: &str = "word word word word word word word word word word word word word word \
                    word word word word word word word word word word word word word word \
                    word word word word word word word word word word word word word word";

/// Narrator: the card's two lines as one text in Snipping Tool's words,
/// and the buttons by their labels, the close button "Close"; the rest of the card is
/// the card itself.
#[test]
fn narrator_hears_the_cards_lines_and_its_buttons_names() {
    assert_eq!(
        preview_announcement(&PreviewNote::None, false),
        "Screenshot copied to clipboard. Automatic save is turned off."
    );
    assert_eq!(
        preview_announcement(&PreviewNote::CopyFailed, true),
        "Couldn\u{2019}t copy that image. Automatically saved to screenshots folder."
    );
    assert_eq!(
        preview_announcement(
            &PreviewNote::ClipSaved {
                warning: None,
                temporary: false
            },
            true
        ),
        "Screen recording saved. Screen recordings are automatically saved to your Screen \
         Recordings folder."
    );
    // Auto-save off: the clip was copied, not saved.
    assert_eq!(
        preview_announcement(
            &PreviewNote::ClipSaved {
                warning: None,
                temporary: true
            },
            false
        ),
        "Screen recording copied to clipboard. Automatic save is turned off. This copy is \
         deleted after a day."
    );
    let l = preview_layout(rect(0, 0, 360, 316), 100, &PreviewNote::None);
    let at = |x, y| l.name_at(Point { x, y });
    assert_eq!(at(330, 220), Some("Close"));
    assert_eq!(at(100, 280), Some(MARKUP_AND_SHARE));
    assert_eq!(at(270, 280), Some("Share"));
    assert_eq!(at(100, 100), None);
    let l = preview_layout(rect(0, 0, 360, 336), 100, &failed_save());
    assert_eq!(l.name_at(Point { x: 100, y: 300 }), Some(SAVE_ELSEWHERE));
}

/// A click on the card outside its buttons opens the editor, as Snipping Tool's
/// notification does (with auto-save off there is no file to show), on the picture, the
/// text and the padding alike, and on the card of a failed save too.
#[test]
fn a_click_on_the_card_outside_its_buttons_opens_the_editor() {
    let l = preview_layout(rect(0, 0, 360, 316), 100, &PreviewNote::None);
    for (x, y) in [
        (100, 100),
        (100, 240),
        (4, 4),
        (355, 310),
        (16, 264),
        (100, 280),
    ] {
        assert_eq!(
            l.hit(Point { x, y }),
            Some(PreviewAction::Open),
            "at {x},{y}"
        );
    }
    // The close button dismisses; off the card, nothing.
    assert_eq!(
        l.hit(Point { x: 330, y: 220 }),
        Some(PreviewAction::Dismissed)
    );
    assert_eq!(l.hit(Point { x: 400, y: 100 }), None);
    let l = preview_layout(rect(0, 0, 360, 336), 100, &failed_save());
    let at = |x, y| l.hit(Point { x, y });
    assert_eq!(at(100, 100), Some(PreviewAction::Open));
    assert_eq!(at(100, 300), Some(PreviewAction::SaveElsewhere));
    assert_eq!(at(300, 300), Some(PreviewAction::Open));
    assert_eq!(at(180, 300), Some(PreviewAction::Open));
}

#[test]
fn cover_crops_the_middle_without_upscaling() {
    let room = Size { w: 344, h: 192 };
    let empty = Size { w: 0, h: 0 };
    for (w, h, bounds, expected) in [
        (1920, 540, room, room),
        (400, 1200, room, room),
        (100, 100, room, Size { w: 100, h: 56 }),
        (100, 100, empty, empty),
    ] {
        assert_eq!(
            cover(&Bitmap::new(Size { w, h }), bounds).size,
            expected,
            "{w}x{h} in {bounds:?}"
        );
    }
    let mut b = Bitmap::new(Size { w: 3, h: 1 });
    b.bgra
        .copy_from_slice(&[0, 0, 0, 255, 255, 255, 255, 255, 0, 0, 0, 255]);
    assert_eq!(cover(&b, Size { w: 1, h: 1 }).bgra, [255; 4], "middle");
}

/// A bitmap of `size` whose bytes are a fixed pseudo-random sequence.
fn noise(size: Size) -> Bitmap {
    let mut b = Bitmap::new(size);
    let mut x = 0x2545_f491_u32;
    for v in &mut b.bgra {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        *v = (x >> 24) as u8;
    }
    b
}

/// The box filter as it was first written: every output pixel sums its source pixels
/// directly, from a copy of the part.
fn reference_thumbnail(src: &Bitmap, part: Rect, max: Size) -> Bitmap {
    let part = src
        .crop(part)
        .unwrap_or_else(|| Bitmap::new(Size { w: 0, h: 0 }));
    let (sw, sh) = (u64::from(part.size.w), u64::from(part.size.h));
    let (mw, mh) = (u64::from(max.w), u64::from(max.h));
    let (dw, dh) = if mw * sh <= mh * sw {
        (mw, (sh * mw + sw / 2) / sw)
    } else {
        ((sw * mh + sh / 2) / sh, mh)
    };
    if dw >= sw && dh >= sh {
        return part;
    }
    let size = Size {
        w: dw.max(1) as u32,
        h: dh.max(1) as u32,
    };
    let mut out = Bitmap::new(size);
    let span = |i: u64, n: u64, len: u64| {
        let a = i * len / n;
        ((a) as usize, (((i + 1) * len / n).max(a + 1)) as usize)
    };
    for y in 0..u64::from(size.h) {
        let (y0, y1) = span(y, u64::from(size.h), sh);
        for x in 0..u64::from(size.w) {
            let (x0, x1) = span(x, u64::from(size.w), sw);
            let mut sum = [0u64; 4];
            for yy in y0..y1 {
                for xx in x0..x1 {
                    let at = (yy * part.size.w as usize + xx) * 4;
                    for (c, s) in sum.iter_mut().enumerate() {
                        *s += u64::from(part.bgra[at + c]);
                    }
                }
            }
            let count = ((x1 - x0) * (y1 - y0)) as u64;
            let at = (y as usize * size.w as usize + x as usize) * 4;
            for (c, s) in sum.iter().enumerate() {
                out.bgra[at + c] = ((s + count / 2) / count) as u8;
            }
        }
    }
    out
}

#[test]
fn pin_uses_the_edited_rows_even_across_a_scale_boundary() {
    let src = noise(Size { w: 109, h: 91 });
    let crop = rect(5, 11, 101, 83);
    let strip = rect(5, 24, 101, 36);
    let mut patch = Bitmap::new(strip.size());
    patch.bgra.as_chunks_mut::<4>().0.fill([0, 0, 0, 255]);
    let mut painted = src.crop(crop).unwrap();
    let offset = (strip.top - crop.top) as usize * crop.width() as usize * 4;
    painted.bgra[offset..offset + patch.bgra.len()].copy_from_slice(&patch.bgra);
    for max in [crop.size(), Size { w: 13, h: 11 }, Size { w: 64, h: 60 }] {
        let actual = thumbnail_with_strip(&src, crop, Some((strip, &patch)), max);
        assert_eq!(actual, thumbnail(&painted, max));
        assert_eq!(
            thumbnail_with_strip(&src, crop, None, max),
            reference_thumbnail(&src, crop, max)
        );
    }
    let fits = |r, b: &Bitmap| thumbnail_with_strip(&src, crop, Some((r, b)), crop.size());
    assert!(fits(strip.translate(1, 0), &patch).bgra.is_empty());
    assert!(fits(strip.translate(0, -14), &patch).bgra.is_empty());
    patch.bgra.pop();
    assert!(fits(strip, &patch).bgra.is_empty());
}

#[test]
fn thumbnail_matches_box_means_across_crops_scales_and_rounding_boundaries() {
    use proptest::prelude::*;
    let check = |src: &Bitmap, part: Rect, max: Size| {
        assert_eq!(
            thumbnail_with_strip(src, part, None, max),
            reference_thumbnail(src, part, max),
            "{part:?} into {max:?}"
        );
    };
    let src = noise(Size { w: 517, h: 233 });
    let max = Size { w: 61, h: 40 };
    for part in [
        rect(0, 0, 517, 233),
        rect(37, 11, 400, 230),
        rect(100, 0, 333, 233),
        rect(5, 5, 9, 200),
    ] {
        check(&src, part, max);
    }
    assert_eq!(
        thumbnail_with_strip(&src, rect(500, 0, 600, 10), None, max).size,
        Size { w: 0, h: 0 }
    );
    let mut src = noise(Size { w: 47, h: 31 });
    // Cover maximum sums and ties, including the alpha channel.
    src.bgra[..47 * 12 * 4].fill(255);
    src.bgra[47 * 3 * 4..47 * 4 * 4].fill(254);
    for part in [
        rect(1, 1, 45, 29),
        rect(2, 2, 47, 31),
        rect(0, 0, 1, 31),
        rect(0, 12, 47, 13),
    ] {
        for w in 1..=47 {
            for h in [1, 14, 15, 16, 29, 31] {
                check(&src, part, Size { w, h });
            }
        }
    }
    let mut src = noise(Size { w: 747, h: 721 });
    let part = rect(5, 3, 746, 718);
    // Long runs of ties, alpha included. Keep a sentinel outside the crop.
    src.bgra[747 * 6 * 4..747 * 9 * 4].fill(254);
    src.bgra[747 * 9 * 4..747 * 11 * 4].fill(255);
    for w in 736..=739 {
        check(&src, part, Size { w, h: 715 });
    }
    // More than 255 rows per output row exercises wide accumulation.
    for (w, h, max) in [
        (37, 600, Size { w: 7, h: 2 }),
        (1201, 701, Size { w: 364, h: 180 }),
    ] {
        let src = noise(Size { w, h });
        assert_eq!(
            thumbnail(&src, max),
            reference_thumbnail(&src, rect(0, 0, w as i32, h as i32), max),
            "{w}x{h}"
        );
    }
    for count in (1u64..=2048).chain([
        4095,
        4096,
        4097,
        65_535,
        65_536,
        1_000_000,
        MAX_THUMB_RECIP_COUNT,
        MAX_THUMB_RECIP_COUNT + 1,
    ]) {
        let recip = thumb_recip(count);
        let half = count / 2;
        for q in 0u64..=255 {
            let s_max = (255 * count).min(q * count + (count - 1).saturating_sub(half));
            let s_min = (q * count).saturating_sub(half);
            for s in [s_min, s_max, (s_min + s_max) / 2] {
                if s <= 255 * count {
                    let want = ((s + half) / count) as u8;
                    assert_eq!(
                        thumb_avg_channel(s, count, recip),
                        want,
                        "count={count}, s={s}"
                    );
                }
            }
        }
    }

    proptest!(ProptestConfig::with_cases(48), |(
        x in 0i32..16, y in 0i32..16, w in 1i32..180, h in 1i32..140,
        mw in 1u32..160, mh in 1u32..120
    )| {
        let src = noise(Size { w: (x + w + 1) as u32, h: (y + h) as u32 });
        check(&src, rect(x, y, x + w, y + h), Size { w: mw, h: mh });
    });
}
