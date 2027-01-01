use super::super::Activation::{self, Focused, Unfocused};
use super::*;
use crate::fixtures::rect;
use snip_geometry::{Monitor, MonitorId};

#[test]
fn only_a_shown_picture_surface_can_take_the_clean_patch() {
    use snip_capture::CleanFit;

    let a = rect(10, 7, 37, 45);
    let b = rect(70, 65, 103, 87);
    let patch = Some(CleanFit::Pointer([a, b]));
    assert_eq!(clean_area(false, true, patch), None);
    assert_eq!(clean_area(true, false, patch), None);
    assert_eq!(clean_area(true, true, None), None);
    assert_eq!(clean_area(true, true, Some(CleanFit::Whole("HDR"))), None);
    assert_eq!(clean_area(true, true, patch), Some(a.union(&b)));
    assert_eq!(
        clean_area(true, true, Some(CleanFit::Pointer([a, Rect::default()]))),
        Some(a)
    );
}

#[test]
fn a_picture_repair_paints_monitor_pixels_and_keeps_everything_outside() {
    use snip_geometry::Bitmap;
    use snip_render::{Backend, Renderer};

    let renderer = Renderer::new(Backend::Software).unwrap();
    let origin = rect(-420, -19, -100, 221);
    let area = rect(173, 64, 302, 193);
    let mut target = renderer.offscreen(origin.size()).unwrap();
    let mut first = Bitmap::new(origin.size());
    let mut next = first.clone();
    for (i, (a, b)) in first
        .bgra
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(next.bgra.as_chunks_mut::<4>().0)
        .enumerate()
    {
        let (x, y) = (i % 320, i / 320);
        a.copy_from_slice(&[x as u8, y as u8, 92, 255]);
        b.copy_from_slice(&[y as u8, x as u8, 193, 255]);
    }
    let image = renderer.image(&first).unwrap();
    assert_eq!(
        paint_bottom(&mut target, &image, origin, None).unwrap(),
        None
    );
    assert_eq!(target.read_back().unwrap(), first);
    let image = renderer.image(&next).unwrap();
    let drawn = paint_bottom(&mut target, &image, origin, Some(area)).unwrap();
    for y in area.top..area.bottom {
        let start = (y as usize * 320 + area.left as usize) * 4;
        let end = start + area.width() as usize * 4;
        first.bgra[start..end].copy_from_slice(&next.bgra[start..end]);
    }
    assert_eq!(target.read_back().unwrap(), first);
    assert_eq!(drawn, Some(area));

    // An invalid update falls back to the full image.
    let outside = rect(-1, 0, 40, 100);
    assert_eq!(
        paint_bottom(&mut target, &image, origin, Some(outside)).unwrap(),
        None
    );
    assert_eq!(target.read_back().unwrap(), next);
    check_repaired_view(&renderer, &mut target, origin, &next);
}

// Keep the original Direct2D view while Capture patches its texture in place.
fn check_repaired_view(
    renderer: &snip_render::Renderer,
    target: &mut Target,
    bounds: Rect,
    scene: &snip_geometry::Bitmap,
) {
    use snip_capture::{CleanRequest, Frozen, read_region};

    let id = MonitorId(7);
    let layout = Layout::new(vec![Monitor {
        id,
        bounds,
        scale_percent: 150,
        hdr: false,
    }])
    .unwrap();
    for area in [
        rect(0, 0, 17, 7),
        rect(73, 89, 202, 218),
        rect(311, 221, 320, 240),
    ] {
        let mut first = scene.clone();
        for y in area.top..area.bottom {
            let i = (y as usize * bounds.width() as usize + area.left as usize) * 4;
            first.bgra[i..i + area.width() as usize * 4].fill(255);
        }
        let mut frozen =
            Frozen::from_pictures(&renderer.device(), &layout, std::slice::from_ref(&first))
                .unwrap();
        frozen
            .clean_later_over(0, scene.clone(), None, area)
            .unwrap();
        let view = renderer.texture_image(frozen.texture(id).unwrap()).unwrap();
        paint_bottom(target, &view, bounds, None).unwrap();
        assert_eq!(target.read_back().unwrap(), first);
        let settled = frozen.refresh_display(CleanRequest::Wait, |_, _| {
            panic!("a patch keeps the first picture's texture")
        });
        assert_eq!(settled, [id]);
        let part = clean_area(true, true, frozen.notes()[0].clean_fit);
        assert_eq!(part, Some(area));
        assert_eq!(paint_bottom(target, &view, bounds, part).unwrap(), part);
        assert_eq!(target.read_back().unwrap(), *scene);
        assert_eq!(read_region(&frozen, &Region::Rect(bounds)).unwrap(), *scene);
    }
}

const HZ240: Option<Duration> = Some(Duration::from_micros(4_167));

// The input wait and the actual present must agree on when a gap is long enough.
#[track_caller]
fn check_input_pacing(due: impl Fn(Activation, bool, Option<Duration>, Option<Duration>) -> bool) {
    let ms = |n| Some(Duration::from_millis(n));
    let hz60 = Some(Duration::from_micros(16_667));
    for (activation, on_game, gap, period, expected) in [
        (Focused, true, ms(20), HZ240, false),
        (Focused, true, ms(750), HZ240, false),
        (Unfocused, false, ms(20), HZ240, false),
        (Unfocused, false, ms(750), HZ240, false),
        // Fast 240 Hz bursts stay paced. A gap past 1.25 periods bypasses the wait.
        (Unfocused, true, ms(4), HZ240, false),
        (Unfocused, true, HZ240, HZ240, false),
        (Unfocused, true, ms(8), HZ240, true),
        (Unfocused, true, ms(750), HZ240, true),
        // On the 60 Hz output only gaps past 1.25 * 16.67 ms present immediately.
        (Unfocused, true, ms(17), hz60, false),
        (Unfocused, true, ms(22), hz60, true),
        // Unknown rate must not assume 240 Hz. A missing gap also stays paced.
        (Unfocused, true, ms(16), None, false),
        (Unfocused, true, None, HZ240, false),
    ] {
        assert_eq!(
            due(activation, on_game, gap, period),
            expected,
            "{activation:?} game={on_game} gap={gap:?} period={period:?}"
        );
    }
}

#[test]
fn immediate_present_runs_on_unveil_and_unfocused_game_vrr_gaps_only() {
    let one_ms = Some(Duration::from_millis(1));
    assert!(use_immediate_present(
        true,
        Taker::Input,
        Focused,
        false,
        one_ms,
        HZ240
    ));
    // Animation, timer, frame-signal and exit repaints never repeat SyncInterval=0.
    let gap = Some(Duration::from_millis(20));
    for taker in [Taker::Frame, Taker::Timer, Taker::LoopWait, Taker::Exit] {
        assert!(
            !use_immediate_present(false, taker, Unfocused, true, gap, HZ240),
            "{taker:?}"
        );
    }
    check_input_pacing(|activation, on_game, gap, period| {
        use_immediate_present(false, Taker::Input, activation, on_game, gap, period)
    });
}

#[test]
fn vblank_guard_skips_unfocused_game_output_only() {
    assert!(!use_vblank_guard(Unfocused, true));
    assert!(use_vblank_guard(Unfocused, false));
    assert!(use_vblank_guard(Focused, true));
    assert!(use_vblank_guard(Focused, false));
}
