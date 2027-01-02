use super::*;

#[test]
fn the_label_stays_on_the_pins_monitor() {
    let m = pin_chrome_margin(100);
    let label = Size { w: 108, h: 30 };
    let pin = Size { w: 400, h: 300 };
    let far = Rect {
        left: -10_000,
        top: -10_000,
        right: 10_000,
        bottom: 10_000,
    };
    let tiny = Size { w: 20, h: 20 };
    let huge = Size { w: 9520, h: 5600 };
    let monitor = Rect {
        left: 0,
        top: 0,
        right: 1920,
        bottom: 1080,
    };
    let window = monitor.translate(3571, 2357);
    let around = Around::of(window);
    assert_eq!(around.origin, Point { x: -3571, y: -2357 });
    let right = Around::of(window.translate(-3000, 0));
    for (case, border, x) in [
        ("oversized", around, -3571 + 9520 / 2 - 54),
        ("past right", right, 1920 - 108),
    ] {
        assert_eq!(
            label_at(huge, border, label, monitor, (100, false)).x,
            x,
            "{case}"
        );
    }
    let left = Rect { left: m, ..far };
    let right = Rect {
        right: m + 20,
        ..far
    };
    for (case, size, screen, badge, x) in [
        ("under", pin, far, false, m + 200 - 54),
        ("left", tiny, left, true, m),
        ("right", tiny, right, true, m + 20 - 108),
    ] {
        let border = Around::margin(size, m);
        assert_eq!(
            label_at(size, border, label, screen, (100, badge)).x,
            x,
            "{case}"
        );
    }
    let at = |size, bottom, badge| {
        label_at(
            size,
            Around::margin(size, m),
            label,
            Rect { bottom, ..far },
            (100, badge),
        )
        .y
    };
    assert_eq!(at(pin, far.bottom, false), m + 300 + 8 - 3, "under");
    assert_eq!(at(pin, m + 310, false), m + 300 - 8 - 24 - 3, "inside");
    assert!(
        at(tiny, m + 30, true) + 3 + 24 <= m + pin_badge(100, true).top - 8,
        "above badge"
    );
    assert_eq!(
        label_at(huge, around, label, monitor, (100, false)).y,
        1080 - 8 - 24 - 3,
        "oversized"
    );
    let usual = Around::margin(Size { w: 400, h: 300 }, 40);
    assert_eq!(
        usual,
        Around::of(Rect {
            left: -40,
            top: -40,
            right: 440,
            bottom: 340
        })
    );
}

#[test]
fn the_frame_slices_tile_round_pins_of_any_size() {
    let scale = 150;
    for art in [
        FrameArt::shadow(&REST_SHADOW, scale),
        FrameArt::ring(PINNED_RING, scale),
    ] {
        assert!(
            art.reach <= pin_chrome_margin(scale),
            "the art fits its window"
        );
        for len in [1, art.inner * 2, art.inner * 2 + 1, 400] {
            let spans: Vec<(f32, f32)> = frame_axis(art, len, (art.down, art.keep))
                .iter()
                .map(|&(a, b, scale, offset)| (a * scale + offset, b * scale + offset))
                .filter(|(a, b)| b > a)
                .collect();
            assert_eq!(spans[0].0, -art.reach as f32, "{scale}% {len}");
            assert_eq!(spans.last().unwrap().1, (len + art.reach) as f32);
            for pair in spans.windows(2) {
                assert_eq!(pair[0].1, pair[1].0, "{scale}% {len}: {spans:?}");
            }
            let [first, middle, last] = frame_axis(art, len, (art.down, art.keep));
            assert_eq!((first.2, last.2), (1.0, 1.0));
            assert_eq!(middle.1 > middle.0, len > 2 * art.inner);
        }
    }
    let parts = frame_slices(FrameArt::shadow(&REST_SHADOW, 100), Size { w: 400, h: 300 });
    assert_eq!(parts.iter().filter(|p| p.stretched).count(), 4);
    assert_eq!(parts[0].scale, (1.0, 1.0));
}

/// `side` pixels a side painted by `paint`, read back: a pixel by its coordinates.
fn painted(side: i32, paint: impl FnOnce(&mut Painter<'_>)) -> impl Fn(i32, i32) -> [u8; 4] {
    let renderer = crate::Renderer::new(crate::Backend::Software).unwrap();
    let side = side as u32;
    let mut target = renderer.offscreen(Size { w: side, h: side }).unwrap();
    let mut p = target.begin().unwrap();
    p.clear([0, 0, 0, 0]);
    paint(&mut p);
    p.finish().unwrap();
    let picture = target.read_back().unwrap();
    move |x: i32, y: i32| {
        let i = ((y as u32 * side + x as u32) * 4) as usize;
        [
            picture.bgra[i],
            picture.bgra[i + 1],
            picture.bgra[i + 2],
            picture.bgra[i + 3],
        ]
    }
}

const ACCENT: [u8; 4] = [0xd4, 0x78, 0x00, 0xff];

/// The pinned ring's art: a crisp accent border just outside the picture with round
/// outer corners, nothing over the picture, and no glow at rest; its glow (hover, focus,
/// drag) is its own art, the accent's soft halo outside it.
#[test]
fn the_pinned_ring_is_a_crisp_accent_border_with_round_outer_corners() {
    for scale in [100, 150] {
        let art = FrameArt::ring(PINNED_RING, scale);
        let px = painted(art.size(), |p| {
            paint_ring_art(p, art, PINNED_RING, ACCENT, scale);
        });
        // Along the middle of the top edge (the column the pin's long edges stretch).
        let x = art.reach + art.inner;
        let t = border_px(PINNED_RING, scale);
        assert_eq!(t, dip_to_px(2.0, scale), "{scale}%");
        for y in art.reach - t..art.reach {
            assert_eq!(px(x, y), ACCENT, "{scale}% border at y {y}");
        }
        assert_eq!(px(x, art.reach)[3], 0, "{scale}%: nothing over the picture");
        assert_eq!(px(x, art.reach - t - 1)[3], 0, "{scale}%: no resting glow");
        // The outer corner is round; the inner one square, at the picture's corner.
        let corner = art.reach - t;
        assert!(
            px(corner, corner)[3] < 0x80,
            "{scale}% corner {:?}",
            px(corner, corner)
        );
        assert_eq!(
            px(art.reach, art.reach - 1),
            ACCENT,
            "{scale}% inner corner"
        );

        let art = FrameArt::glow(scale);
        let px = painted(art.size(), |p| paint_glow_art(p, art, ACCENT, scale));
        let x = art.reach + art.inner;
        let next = px(x, art.reach - t - 1);
        assert!((20..=110).contains(&next[3]), "{scale}% glow {next:?}");
        assert!(
            next[0] > next[1] && next[1] > next[2],
            "{scale}% hue {next:?}"
        );
        assert!(
            px(x, 0)[3] < 8,
            "{scale}% glow reaches too far: {:?}",
            px(x, 0)
        );
        assert_eq!(
            px(x, art.reach + 1)[3],
            0,
            "{scale}%: no glow over the picture"
        );
    }
}

#[test]
fn close_button_active_states_follow_contrast_theme() {
    let palette = crate::contrast::NIGHT_SKY;
    let hc = crate::controls::paint::contrast_theme(palette);
    for pressed in [false, true] {
        assert_eq!(
            close_active_colors(&hc, pressed),
            (palette.highlight, palette.highlight_text)
        );
    }
    let ordinary = crate::controls::paint::theme(true);
    assert_eq!(close_active_colors(ordinary, false), (CLOSE_HOT, [0xff; 4]));
    assert_eq!(
        close_active_colors(ordinary, true),
        (CLOSE_PRESSED, [0xb3; 4])
    );
}
