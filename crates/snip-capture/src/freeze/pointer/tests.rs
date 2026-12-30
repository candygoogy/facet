//! Synthetic monitors and cursor frames on the software device. No desktop API.

#![allow(clippy::unwrap_used)]

use super::*;
use crate::{CleanFit, read_region, start_luma_read, start_read, start_read_without_pointer};
use snip_geometry::{Bitmap, Layout, Monitor, MonitorId, Region};
use windows::Win32::Foundation::{HMODULE, POINT};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_WARP;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice,
};

fn rect(left: i32, top: i32, right: i32, bottom: i32) -> Rect {
    Rect {
        left,
        top,
        right,
        bottom,
    }
}

fn frozen(bounds: &[Rect], pictures: &[Bitmap]) -> Frozen {
    let mut device = None;
    // SAFETY: no adapter with WARP selects the software rasteriser. The device
    // output is a live local.
    unsafe {
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_WARP,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            None,
        )
    }
    .unwrap();
    let monitors = bounds
        .iter()
        .enumerate()
        .map(|(i, &bounds)| Monitor {
            id: MonitorId(i as u32 + 1),
            bounds,
            scale_percent: if i == 0 { 150 } else { 200 },
            hdr: i == 1,
        })
        .collect();
    Frozen::from_pictures(&device.unwrap(), &Layout::new(monitors).unwrap(), pictures).unwrap()
}

fn include(frozen: &mut Frozen, cursor: Snapshot) {
    let gpu = Gpu {
        device: &frozen.device,
        context: &frozen.context,
        owns_context: true,
    };
    cursor.include(&gpu, &mut frozen.monitors);
}

fn picture(bounds: Rect, invert: Option<Rect>) -> Bitmap {
    let mut out = Bitmap::new(bounds.size());
    for (i, p) in out.bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let at = Point {
            x: bounds.left + (i % bounds.width() as usize) as i32,
            y: bounds.top + (i / bounds.width() as usize) as i32,
        };
        *p = [at.x as u8, at.y as u8, 41, 255];
        if invert.is_some_and(|r| r.contains(at)) {
            for c in &mut p[..3] {
                *c = !*c;
            }
        }
    }
    out
}

fn cursor(bounds: Rect) -> Snapshot {
    let pitch = bounds.width().div_ceil(8);
    let bytes = vec![255; (pitch * bounds.height() * 2) as usize];
    let image = CursorImage::from_frame(bounds, CursorFormat::Monochrome, pitch, &bytes).unwrap();
    Snapshot {
        at: Point {
            x: bounds.left + 1,
            y: bounds.top + 1,
        },
        handle: 1,
        saw_change: false,
        image,
        animated: false,
    }
}

thread_local! {
    static DRAW_FAILURES: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

pub(super) fn draw_fails() -> bool {
    let remaining = DRAW_FAILURES.get();
    DRAW_FAILURES.set(remaining.saturating_sub(1));
    remaining != 0
}

fn analysis(f: &Frozen, bounds: Rect) -> Bitmap {
    start_read_without_pointer(f, &Region::Rect(bounds))
        .unwrap()
        .wait()
        .unwrap()
        .bitmap
}

fn luma(f: &Frozen, bounds: Rect) -> Vec<u8> {
    start_luma_read(f, bounds, vec![])
        .unwrap()
        .wait()
        .unwrap()
        .luma
}

#[test]
fn a_cached_background_serves_crops_that_do_not_need_the_shown_pointer() {
    let _serial = crate::staging::tests::SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let bounds = rect(-731, -241, 0, 350);
    let mark = rect(-130, -8, -114, 8);
    let far = rect(-670, -215, -270, 85);
    let near = rect(-330, -160, -30, 112);
    let mut f = frozen(&[bounds], &[picture(bounds, None)]);
    include(&mut f, cursor(mark));
    luma(&f, bounds);
    let cached = |f: &Frozen, r: Rect, clean| {
        let parts = f.stage_parts(r, clean).unwrap();
        assert_eq!(parts.len(), 1);
        let staged = &parts[0].1;
        drop(staged.map(true).unwrap().unwrap());
        staged.cached
    };
    assert_eq!(cached(&f, far, false), Some((61 * 4, 26)));
    assert_eq!(cached(&f, near, true), Some((401 * 4, 81)));
    // A clean read from a nonzero offset must leave the entire background intact.
    assert_eq!(analysis(&f, bounds), picture(bounds, None));
    for shown in [true, false, true] {
        f.show_pointer(shown);
        assert_eq!(cached(&f, near, false), (!shown).then_some((401 * 4, 81)));
        assert_eq!(
            read_region(&f, &Region::Rect(near)).unwrap(),
            picture(near, shown.then_some(mark))
        );
    }
    crate::staging::release_of(&f.device);

    let mut late = frozen(&[bounds], &[picture(bounds, Some(mark))]);
    luma(&late, bounds);
    late.clean_when_waited_for(0, picture(bounds, None))
        .unwrap();
    assert_eq!(cached(&late, near, true), None);
    assert_eq!(late.settle(), [MonitorId(1)]);
    assert_eq!(cached(&late, near, false), None);
    luma(&late, bounds);
    assert_eq!(cached(&late, near, false), Some((401 * 4, 81)));
    assert_eq!(
        read_region(&late, &Region::Rect(near)).unwrap(),
        picture(near, None)
    );
    crate::staging::release_of(&late.device);
}

#[test]
fn a_completed_background_needs_only_the_shown_pointer_inside_a_large_selection() {
    let _serial = crate::staging::tests::SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let bounds = rect(-811, -300, -10, 359);
    let mark = rect(-165, -12, -133, 20);
    let mut f = frozen(&[bounds], &[picture(bounds, None)]);
    include(&mut f, cursor(mark));
    for r in [bounds, rect(-761, -200, -149, 310)] {
        let expected = picture(r, Some(mark));
        let first = f.stage_parts(r, false).unwrap();
        assert_eq!(first[0].1.copied, Some(area(r, bounds)));
        crate::freeze::tests::check_rows(&first[0].1, &expected);
        drop(first);
        luma(&f, bounds);
        let shown = f.stage_parts(r, false).unwrap();
        // A later tool change must not change the pixels already queued.
        assert!(f.show_pointer(false));
        let staged = &shown[0].1;
        crate::freeze::tests::check_rows(staged, &expected);
        assert_eq!(staged.cached, None);
        assert_eq!(
            staged.copied,
            Some(area(mark.intersect(&r).unwrap(), bounds))
        );
        drop(shown);
        // Even a successful map of the patch no longer holds a clean background.
        let hidden = f.stage_parts(r, false).unwrap();
        assert_eq!(hidden[0].1.copied, Some(area(r, bounds)));
        crate::freeze::tests::check_rows(&hidden[0].1, &picture(r, None));
        drop(hidden);
        assert!(f.show_pointer(true));
    }
    crate::staging::release_of(&f.device);
}

#[test]
fn a_cancelled_pointer_copy_cannot_seed_a_later_clean_read() {
    let _serial = crate::staging::tests::SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let bounds = rect(-640, -30, 0, 450);
    let mark = rect(-9, 8, 7, 24);
    let mut f = frozen(&[bounds], &[picture(bounds, None)]);
    include(&mut f, cursor(mark));
    luma(&f, bounds);
    let cancelled = f.stage_parts(bounds, false).unwrap();
    assert_eq!(
        cancelled[0].1.copied,
        Some(area(mark.intersect(&bounds).unwrap(), bounds))
    );
    drop(cancelled);
    let clean = f.stage_parts(bounds, true).unwrap();
    assert_eq!(clean[0].1.copied, Some(area(bounds, bounds)));
    crate::freeze::tests::check_rows(&clean[0].1, &picture(bounds, None));
    // Keep that completed read on loan. Another freeze of exactly the same
    // display leaves different pixels in the only available staging texture.
    let other = Bitmap::new(bounds.size());
    let different =
        Frozen::from_pictures(&f.device, f.layout(), std::slice::from_ref(&other)).unwrap();
    let stale = different.stage_parts(bounds, true).unwrap();
    crate::freeze::tests::check_rows(&stale[0].1, &other);
    drop(stale);
    let now = f.stage_parts(bounds, false).unwrap();
    assert_eq!(now[0].1.copied, Some(area(bounds, bounds)));
    crate::freeze::tests::check_rows(&now[0].1, &picture(bounds, Some(mark)));
    drop(now);
    drop(clean);
    crate::staging::release_of(&f.device);
}

#[test]
fn a_partial_scan_followed_by_cancelled_drags_keeps_the_other_background() {
    let _serial = crate::staging::tests::SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let left = rect(-640, 0, 0, 512);
    let right = rect(0, 0, 640, 512);
    let mark = rect(-64, 16, -32, 48);
    let mut f = frozen(&[left, right], &[picture(left, None), picture(right, None)]);
    include(&mut f, cursor(mark));
    // Two equal-sized slots, with only the first one holding useful pixels.
    let old = f.stage_parts(right, true).unwrap();
    let spare = f.stage_parts(left, false).unwrap();
    crate::freeze::tests::check_rows(&old[0].1, &picture(right, None));
    drop(old);
    drop(spare);

    // The scan takes all of the left display and only part of the right.
    // Then two paused drags queue a copy each without mapping it.
    luma(&f, rect(-640, 0, 512, 512));
    drop(f.stage_parts(rect(10, 10, 20, 20), false).unwrap());
    drop(f.stage_parts(rect(-512, 0, 0, 512), false).unwrap());
    // Each subsequent crop is just below the pool threshold. A miss means
    // another allocation and almost a megabyte copied every time.
    let corner = rect(-635, 4, -124, 512);
    for _ in 0..3 {
        let next = f.stage_parts(corner, true).unwrap();
        crate::freeze::tests::check_rows(&next[0].1, &picture(corner, None));
        assert_eq!(next[0].1.cached, Some((5 * 4, 4)));
    }
    crate::staging::release_of(&f.device);
}

#[test]
fn a_pointer_on_one_display_leaves_the_other_displays_analysis_ready() {
    let _serial = crate::staging::tests::SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let left = rect(-640, -20, 0, 460);
    let right = rect(0, -20, 640, 460);
    let all = left.union(&right);
    let mark = rect(-17, 7, -1, 23);
    let mut f = frozen(&[left, right], &[picture(left, None), picture(right, None)]);
    include(&mut f, cursor(mark));
    luma(&f, all);
    let parts = f.stage_parts(all, false).unwrap();
    assert_eq!(parts[0].1.cached, None, "the pointer must be included");
    assert_eq!(parts[1].1.cached, Some((0, 0)));
    drop(parts);
    for show in [true, false, true] {
        f.show_pointer(show);
        assert_eq!(
            read_region(&f, &Region::Rect(all)).unwrap(),
            picture(all, show.then_some(mark))
        );
    }
    crate::staging::release_of(&f.device);
}

#[test]
fn cached_edges_across_monitors_follow_their_own_pixels_and_exclude_pointer_changes() {
    let _serial = crate::staging::tests::SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let left = rect(-731, -241, 0, 350);
    let right = rect(0, -241, 731, 350);
    let all = rect(-731, -241, 731, 350);
    let crop = rect(-621, -157, 608, 350);
    let mark = rect(-24, 23, -8, 39);
    let region = Region::Rect(crop);
    let mut f = frozen(&[left, right], &[picture(left, None), picture(right, None)]);
    luma(&f, all);
    for (i, (_, staged)) in f.stage_parts(crop, false).unwrap().into_iter().enumerate() {
        assert_eq!(staged.cached, Some(([110 * 4, 0][i], 84)));
        drop(staged.map(true).unwrap().unwrap());
    }
    assert_eq!(read_region(&f, &region).unwrap(), picture(crop, None));

    // Even an earlier analysis copy cannot supply the visible pointer once toggled.
    include(&mut f, cursor(mark));
    for show in [true, false, true] {
        f.show_pointer(show);
        assert_eq!(analysis(&f, all), picture(all, None));
        assert_eq!(
            read_region(&f, &region).unwrap(),
            picture(crop, show.then_some(mark))
        );
    }
    crate::staging::release_of(&f.device);

    let mut late = frozen(&[left], &[picture(left, Some(mark))]);
    late.clean_when_waited_for(0, picture(left, None)).unwrap();
    luma(&late, left);
    assert_eq!(
        read_region(&late, &Region::Rect(left)).unwrap(),
        picture(left, Some(mark))
    );
    assert_eq!(late.settle(), [MonitorId(1)]);
    assert_eq!(
        read_region(&late, &Region::Rect(left)).unwrap(),
        picture(left, None)
    );
    crate::staging::release_of(&late.device);
}

#[test]
fn an_excluded_pointer_needs_only_the_neighbouring_pieces_of_its_shape() {
    let left = rect(-48, 0, 0, 64);
    let right = rect(0, 0, 48, 64);
    let mark = rect(-4, 12, 12, 28);
    let at = Point { x: -3, y: 13 };
    for order in [[left, right], [right, left]] {
        let mut f = frozen(&order, &order.map(|b| picture(b, None)));
        for m in &mut f.monitors {
            m.method = Method::Duplication;
            m.duplication_pointer = Some(DuplicationPointer {
                updated: m.bounds == left,
                separate: false,
                x: 0,
                y: 0,
                drawn_here: m.bounds == left,
            });
        }
        let neighbours = super::hidden_neighbours(&mut f.monitors, at, || Some(mark))
            .map(|m| m.bounds)
            .collect::<Vec<_>>();
        assert_eq!(neighbours, [right]);
        for shape in [Some(left), None] {
            assert_eq!(
                super::hidden_neighbours(&mut f.monitors, at, || shape).count(),
                0
            );
        }
        // A hardware pointer is reported only on its hotspot's output.
        let primary = f.monitors.iter_mut().find(|m| m.bounds == left).unwrap();
        primary.duplication_pointer.as_mut().unwrap().separate = true;
        assert_eq!(
            super::hidden_neighbours(&mut f.monitors, at, || {
                panic!("a separate pointer needs no shape query")
            })
            .count(),
            0
        );
    }
}

#[test]
fn separate_pointer_crosses_a_seam_and_is_clipped_only_for_output() {
    let left = rect(-64, -8, 0, 40);
    let right = rect(0, -8, 64, 40);
    let mark = rect(-7, 3, 9, 19);
    let mut f = frozen(&[left, right], &[picture(left, None), picture(right, None)]);
    let desktop = f.layout().virtual_bounds();
    let edges = luma(&f, desktop);
    let baseline = read_region(&f, &Region::Rect(desktop)).unwrap();
    assert_eq!(baseline, picture(desktop, None));
    assert!(!f.show_pointer(true));
    assert_eq!(f.pointer_at(), None);
    for (i, m) in f.monitors.iter_mut().enumerate() {
        m.method = Method::Duplication;
        m.hdr = i == 1;
        m.pointer_in_picture = i == 1;
        m.duplication_pointer = Some(DuplicationPointer {
            updated: true,
            separate: i == 0,
            x: 57,
            y: 11,
            drawn_here: true,
        });
    }
    include(&mut f, cursor(mark));
    assert_eq!(f.pointer_at(), Some(Point { x: -6, y: 4 }));
    assert_eq!(
        read_region(&f, &Region::Rect(desktop)).unwrap(),
        picture(desktop, Some(mark))
    );
    let crop = rect(-2, 1, 13, 14);
    let mut queued = start_read(&f, &Region::Rect(crop)).unwrap();
    assert_eq!(analysis(&f, crop), picture(crop, None));
    assert_eq!(analysis(&f, desktop), baseline);
    assert_eq!(luma(&f, desktop), edges);
    assert!(f.show_pointer(false));
    assert!(!f.show_pointer(false));
    assert_eq!(queued.wait().unwrap().bitmap, picture(crop, Some(mark)));
    assert_eq!(read_region(&f, &Region::Rect(desktop)).unwrap(), baseline);
    assert!(f.show_pointer(true));
    assert!(!f.show_pointer(true));
    assert_eq!(
        read_region(&f, &Region::Rect(crop)).unwrap(),
        picture(crop, Some(mark))
    );
}

#[test]
fn the_final_copy_waits_only_for_clean_pixels_it_will_use() {
    let left = rect(-64, 0, 0, 48);
    let right = rect(0, 0, 64, 48);
    let both = rect(left.left, left.top, right.right, right.bottom);
    let mark = rect(-48, 4, -32, 20);
    let original = [picture(left, Some(mark)), picture(right, None)];

    for (include_pointer, show, bounds, expected) in [
        (true, true, left, vec![MonitorId(1)]),
        (true, false, left, vec![MonitorId(1)]),
        (false, false, left, vec![MonitorId(1)]),
        (false, false, right, vec![MonitorId(2)]),
        (true, true, both, vec![MonitorId(1), MonitorId(2)]),
        (false, false, both, vec![MonitorId(1), MonitorId(2)]),
    ] {
        let mut f = frozen(&[left, right], &original);
        let local = mark.translate(-left.left, -left.top);
        f.clean_later_with(
            0,
            Some(picture(left, None)),
            None,
            Ok([local, Rect::default()]),
        )
        .unwrap();
        f.clean_when_waited_for(1, picture(right, None)).unwrap();
        if include_pointer {
            include(&mut f, cursor(mark));
            f.show_pointer(show);
        }
        let waited = f.settle_for_output(bounds);
        assert_eq!(waited, expected, "{include_pointer} {show} {bounds:?}");
        assert_eq!(
            read_region(&f, &Region::Rect(bounds)).unwrap(),
            picture(bounds, show.then_some(mark))
        );
        assert!(!f.clean_pending());
    }
}

#[test]
fn a_preview_can_read_the_first_picture_without_caching_it_for_replacement() {
    let bounds = rect(-16, -24, 80, 56);
    let mark = rect(-4, 5, 12, 21);
    let local = mark.translate(-bounds.left, -bounds.top);
    let shown = picture(bounds, Some(mark));
    let clean = picture(bounds, None);
    for hide_first in [false, true] {
        let mut f = frozen(&[bounds], std::slice::from_ref(&shown));
        f.clean_later_with(0, Some(clean.clone()), None, Ok([local, Rect::default()]))
            .unwrap();
        include(&mut f, cursor(mark));
        if hide_first {
            f.show_pointer(false);
        }
        // The magnifier can preview the first frame anywhere on the pending monitor.
        assert!(f.clean_pending_in(mark));
        assert_eq!(analysis(&f, bounds), shown);
        let away = rect(40, 12, 72, 39);
        assert!(f.clean_pending_in(away));
        assert_eq!(analysis(&f, away), picture(away, None));
        assert!(f.clean_pending());
        assert_eq!(f.settle(), [MonitorId(1)]);
        assert!(!f.clean_pending_in(mark));
        assert_eq!(analysis(&f, mark), picture(mark, None));
    }
}

#[test]
fn an_expired_worker_allows_reads_of_the_original_frame() {
    let bounds = rect(-16, -24, 80, 56);
    let mark = rect(-4, 5, 12, 21);
    let shown = picture(bounds, Some(mark));
    let mut f = frozen(&[bounds], std::slice::from_ref(&shown));
    let expected = luma(&f, bounds);
    f.clean_when_waited_for(0, picture(bounds, None)).unwrap();
    assert!(f.clean_pending_in(mark));
    // Let polling encounter an expired deadline without a real-time sleep.
    f.expire_clean_for_test(0);
    let away = bounds.translate(bounds.width() as i32, 0);
    assert!(f.take_clean_for(Some(away)).is_empty());
    assert_eq!(f.take_clean_for(Some(bounds)), [MonitorId(1)]);
    assert!(!f.clean_pending_in(mark));
    assert_eq!(
        f.notes()[0].clean(),
        super::super::CleanPicture::NotDelivered
    );
    assert_eq!(analysis(&f, bounds), shown);
    assert_eq!(luma(&f, bounds), expected);
}

#[test]
fn hdr_screenshot_and_analysis_keep_the_same_scene_outside_the_pointer() {
    let bounds = rect(0, 0, 640, 480);
    let mark = rect(100, 100, 132, 132);
    let far = rect(400, 260, 490, 290);
    let mut first = picture(bounds, Some(mark));
    let mut clean = picture(bounds, None);
    // Different tone mapping affects the area around the pointer too. An SDR
    // patch comparison would reject this valid whole HDR picture.
    for pixel in clean.bgra.as_chunks_mut::<4>().0 {
        pixel[2] = 199;
    }
    for y in far.top..far.bottom {
        let start = y as usize * bounds.width() as usize + far.left as usize;
        for (frame, value) in [(&mut first, 101), (&mut clean, 202)] {
            let pixels = frame.bgra.as_chunks_mut::<4>().0;
            pixels[start..start + far.width() as usize].fill([value, value, value, 255]);
        }
    }
    let mut f = frozen(&[bounds], &[first]);
    f.monitors[0].hdr = true;
    f.clean_later_over(0, clean, None, mark).unwrap();
    include(&mut f, cursor(mark));
    let before = read_region(&f, &Region::Rect(far)).unwrap();
    assert_eq!(before.pixel(0, 0), Some([101, 101, 101, 255]));
    f.settle();
    let note = f.notes()[0];
    assert!(
        matches!(note.clean_fit(), Some(CleanFit::Whole(_))),
        "fit {:?}, clean {:?}",
        note.clean_fit(),
        note.clean()
    );
    let scan = analysis(&f, far);
    assert_eq!(scan.pixel(0, 0), Some([202, 202, 202, 255]));
    for show in [true, false, true] {
        f.show_pointer(show);
        let saved = read_region(&f, &Region::Rect(far)).unwrap();
        assert!(
            saved == scan,
            "toggling the pointer changed pixels outside its patch"
        );
    }
}

#[test]
fn stationary_pointer_missing_from_the_first_picture_is_drawn_on_the_clean_patch() {
    check_embedded_pointer(false);
}

#[test]
fn an_idle_watch_before_a_late_reply_keeps_the_clean_picture() {
    check_idle_watch(false);
}

#[test]
fn a_late_reply_before_an_idle_watch_keeps_the_clean_picture() {
    check_idle_watch(true);
}

fn check_idle_watch(reply_first: bool) {
    let bounds = rect(0, 0, 96, 64);
    let mark = rect(32, 24, 48, 40);
    let clean = picture(bounds, None);
    let mut f = frozen(&[bounds], &[picture(bounds, Some(mark))]);
    f.clean_when_waited_for(0, clean.clone()).unwrap();
    // Hold the worker's answer separately so both orders use the same picture
    // and no amount of clock jitter can change which event happened first.
    let Clean::Pending { slot, .. } = &mut f.monitors[0].clean else {
        unreachable!()
    };
    let worker = std::mem::replace(slot, super::super::CleanSlot::new());
    let slot = std::sync::Arc::clone(slot);
    f.expire_clean_for_test(0);
    if !reply_first {
        f.take_clean();
    }
    // The test chooses the worker's completion, independently of the expired
    // consumer wait. The zero-time take must find the reply already there.
    worker.fill_for_test();
    slot.put(worker.wait_take(std::time::Instant::now()).unwrap());
    f.take_clean();
    f.settle_for_output(bounds);
    let saved = read_region(&f, &Region::Rect(bounds)).unwrap();
    let wrong = saved
        .bgra
        .as_chunks::<4>()
        .0
        .iter()
        .zip(clean.bgra.as_chunks::<4>().0)
        .filter(|(a, b)| a != b)
        .count();
    assert_eq!(
        wrong,
        0,
        "reply first {reply_first}, {:?}",
        f.notes()[0].clean()
    );
    assert_eq!(analysis(&f, bounds), clean);
}

#[test]
fn a_pointer_crossing_monitors_is_drawn_only_at_its_frozen_position() {
    check_crossing(32, 128, false);
}

#[test]
fn a_moved_pointer_can_cross_the_seam_without_its_hotspot() {
    check_crossing(32, 86, false);
}

#[test]
fn a_separate_pointer_moving_off_the_seam_keeps_the_neighbours_job() {
    check_crossing(86, 128, true);
}

fn check_crossing(from: i32, to: i32, separate: bool) {
    let a = rect(0, 0, 96, 64);
    let b = a.translate(96, 0);
    let mark = rect(from, 16, from + 32, 48);
    let moved = mark.translate(to - from, 0);
    let mut f = frozen(&[a, b], &[picture(a, None), picture(b, Some(moved))]);
    let mut snapshot = cursor(mark);
    for (index, bounds) in [a, b].into_iter().enumerate() {
        let p = DuplicationPointer {
            drawn_here: bounds.contains(snapshot.at)
                || snapshot.on_monitor(
                    bounds,
                    Some(CursorState {
                        flags: 1,
                        handle: 1,
                        x: moved.left + 1,
                        y: moved.top + 1,
                    }),
                ),
            updated: index == 0 && separate,
            separate: index == 0 && separate,
            x: mark.left,
            y: mark.top,
        };
        f.monitors[index].duplication_pointer = Some(p);
        if p.in_picture() {
            f.clean_when_waited_for(index, picture(bounds, None))
                .unwrap();
        }
    }
    include(&mut f, snapshot);
    f.settle_for_output(a.union(&b));
    let right = read_region(&f, &Region::Rect(b)).unwrap();
    let expected = picture(b, Some(mark));
    let wrong = right
        .bgra
        .as_chunks::<4>()
        .0
        .iter()
        .zip(expected.bgra.as_chunks::<4>().0)
        .filter(|(a, b)| a != b)
        .count();
    assert_eq!(wrong, 0, "wrong pixels on the second monitor");
    assert_eq!(analysis(&f, b), picture(b, None));
    assert_eq!(
        read_region(&f, &Region::Rect(a.union(&b))).unwrap(),
        picture(a.union(&b), Some(mark))
    );
}

#[test]
fn a_moved_embedded_pointer_uses_the_snapshot_for_preview_and_immediate_output() {
    let bounds = rect(-16, -24, 80, 56);
    let at_freeze = rect(-4, 5, 12, 21);
    let moved = rect(40, 21, 56, 37);
    let expected = picture(bounds, Some(at_freeze));
    let clean = picture(bounds, None);
    for immediate in [false, true] {
        let mut f = frozen(&[bounds], &[picture(bounds, Some(moved))]);
        f.clean_later_with(
            0,
            Some(clean.clone()),
            None,
            Err("pointer moving at the freeze"),
        )
        .unwrap();
        include(&mut f, cursor(at_freeze));
        assert!(f.clean_pending());
        assert_eq!(
            read_region(&f, &Region::Rect(bounds)).unwrap(),
            picture(bounds, Some(moved))
        );
        if immediate {
            f.settle_for_output(bounds);
        } else {
            f.settle();
        }
        assert_eq!(f.pointer_at(), Some(Point { x: -3, y: 6 }));
        assert_eq!(read_region(&f, &Region::Rect(bounds)).unwrap(), expected);
        if !immediate {
            f.show_pointer(false);
            assert_eq!(analysis(&f, bounds), clean);
            f.show_pointer(true);
            assert_eq!(read_region(&f, &Region::Rect(bounds)).unwrap(), expected);
        }
    }
    // Never paint A on top of B if the replacement failed.
    let original = picture(bounds, Some(moved));
    let mut f = frozen(&[bounds], std::slice::from_ref(&original));
    f.clean_later_with(0, None, None, Err("pointer moving at the freeze"))
        .unwrap();
    include(&mut f, cursor(at_freeze));
    f.settle_for_output(bounds);
    assert_eq!(read_region(&f, &Region::Rect(bounds)).unwrap(), original);
}

#[test]
fn an_incomplete_patch_cannot_invert_the_tip_of_the_pointer_twice() {
    let bounds = rect(-16, -24, 80, 56);
    let mark = rect(-4, 5, 12, 21);
    let mut local = mark.translate(-bounds.left, -bounds.top);
    local.right -= 1;
    let shown = picture(bounds, Some(mark));
    let mut f = frozen(&[bounds], std::slice::from_ref(&shown));
    f.clean_later_over(0, picture(bounds, None), None, local)
        .unwrap();
    include(&mut f, cursor(mark));
    f.settle();
    let actual = read_region(&f, &Region::Rect(mark)).unwrap();
    let tip = picture(mark, Some(mark));
    assert_eq!(actual, tip);
    assert!(matches!(f.notes()[0].clean_fit(), Some(CleanFit::Kept(_))));
}

#[test]
fn missing_or_rejected_background_keeps_the_embedded_frame_for_all_reads() {
    let bounds = rect(-16, -24, 80, 56);
    let mark = rect(-4, 5, 12, 21);
    let local = mark.translate(-bounds.left, -bounds.top);
    let away = rect(55, 22, 65, 34);
    let shown = picture(bounds, Some(mark));
    let changed = picture(bounds, Some(bounds));
    for answer in [None, Some(changed)] {
        let mut f = frozen(&[bounds], std::slice::from_ref(&shown));
        f.clean_later_with(0, answer, None, Ok([local, Rect::default()]))
            .unwrap();
        include(&mut f, cursor(mark));
        f.show_pointer(false);
        f.settle();
        assert_eq!(
            f.notes()[0].clean(),
            super::super::CleanPicture::NotDelivered
        );
        assert_eq!(read_region(&f, &Region::Rect(bounds)).unwrap(), shown);
        assert_eq!(analysis(&f, away), picture(away, None));
        assert!(!f.clean_pending_in(mark));
        assert_eq!(analysis(&f, mark), picture(mark, Some(mark)));
        assert_eq!(analysis(&f, bounds), shown);
    }
}

#[test]
fn a_failed_display_binding_keeps_the_replacement_in_the_shown_texture() {
    let bounds = rect(-16, -24, 80, 56);
    let mark = rect(-4, 5, 12, 21);
    let local = mark.translate(-bounds.left, -bounds.top);
    let first = picture(bounds, Some(mark));
    for whole in [false, true] {
        for bind in [false, true] {
            let mut f = frozen(&[bounds], std::slice::from_ref(&first));
            let mut clean = picture(bounds, None);
            if whole {
                clean.bgra[0] = 73; // Distinguish the two scenes away from the pointer.
                f.clean_when_waited_for(0, clean.clone()).unwrap();
            } else {
                f.clean_later_over(0, clean.clone(), None, local).unwrap();
            }
            include(&mut f, cursor(mark));
            let id = MonitorId(1);
            let mut shown = f.texture(id).unwrap().clone();
            let mut attempts = 0;
            let settled = f.refresh_display(super::super::CleanRequest::Wait, |monitor, new| {
                assert_eq!(monitor, id);
                assert_ne!(new, &shown);
                attempts += 1;
                if bind {
                    shown = new.clone();
                }
                bind
            });
            assert_eq!(attempts, usize::from(whole));
            assert_eq!(settled, [id]);
            assert_eq!(f.texture(id), Some(&shown));
            assert_eq!(analysis(&f, bounds), clean);
            let mut expected = first.clone();
            expected.bgra[0] = clean.bgra[0];
            assert_eq!(read_region(&f, &Region::Rect(bounds)).unwrap(), expected);
            assert!(f.show_pointer(false));
            assert_eq!(read_region(&f, &Region::Rect(bounds)).unwrap(), clean);
            assert!(f.show_pointer(true));
            assert_eq!(f.texture(id), Some(&shown));
            assert_eq!(read_region(&f, &Region::Rect(bounds)).unwrap(), expected);
        }
    }
}

#[test]
fn a_separate_pointer_without_pixels_has_no_usable_hotspot() {
    let bounds = rect(-16, -24, 80, 56);
    let mark = rect(-4, 5, 12, 21);
    let clean = picture(bounds, None);
    let mut f = frozen(&[bounds], std::slice::from_ref(&clean));
    DRAW_FAILURES.set(u32::MAX);
    include(&mut f, cursor(mark));
    assert_eq!(u32::MAX - DRAW_FAILURES.replace(0), 2);
    assert!(f.pointer_draw_failed());
    assert_eq!(f.pointer_at(), None);
    assert!(!f.show_pointer(false));
    assert_eq!(analysis(&f, bounds), clean);
}

#[test]
fn a_failed_redraw_cannot_erase_an_embedded_pointer() {
    let bounds = rect(-16, -24, 80, 56);
    let mark = rect(-4, 5, 12, 21);
    let local = mark.translate(-bounds.left, -bounds.top);
    let shown = picture(bounds, Some(mark));
    for hdr in [false, true] {
        let mut f = frozen(&[bounds], std::slice::from_ref(&shown));
        f.monitors[0].hdr = hdr;
        f.clean_later_with(
            0,
            Some(picture(bounds, None)),
            None,
            Ok([local, Rect::default()]),
        )
        .unwrap();
        include(&mut f, cursor(mark));
        DRAW_FAILURES.set(u32::MAX);
        f.settle_for_output(bounds);
        let attempts = u32::MAX - DRAW_FAILURES.replace(0);
        assert_eq!(attempts, 2);
        assert!(f.pointer_draw_failed());
        assert_eq!(
            f.notes()[0].clean_fit(),
            Some(CleanFit::Kept("pointer drawing failed"))
        );
        assert_eq!(
            read_region(&f, &Region::Rect(mark)).unwrap(),
            picture(mark, Some(mark))
        );
        assert_eq!(
            f.notes()[0].clean(),
            super::super::CleanPicture::NotDelivered
        );
        assert_eq!(read_region(&f, &Region::Rect(bounds)).unwrap(), shown);
    }
}

#[test]
fn a_transient_drawing_failure_keeps_the_frozen_shape_and_clean_pixels() {
    let bounds = rect(-16, -24, 80, 56);
    let mark = rect(-4, 5, 12, 21);
    let clean = picture(bounds, None);
    for pending in [false, true] {
        let mut f = frozen(&[bounds], std::slice::from_ref(&clean));
        if pending {
            f.clean_when_waited_for(0, clean.clone()).unwrap();
        }
        DRAW_FAILURES.set(1);
        include(&mut f, cursor(mark));
        f.settle();
        assert_eq!(DRAW_FAILURES.get(), 0);
        assert!(!f.pointer_draw_failed());
        assert_eq!(
            read_region(&f, &Region::Rect(mark)).unwrap(),
            picture(mark, Some(mark))
        );
        assert_eq!(analysis(&f, bounds), clean);
        assert!(f.show_pointer(false));
        assert_eq!(read_region(&f, &Region::Rect(bounds)).unwrap(), clean);
        assert!(f.show_pointer(true));
        assert_eq!(
            read_region(&f, &Region::Rect(bounds)).unwrap(),
            picture(bounds, Some(mark))
        );
    }
}

#[test]
fn embedded_pointer_never_blends_twice_or_flickers_when_clean_pixels_arrive() {
    check_embedded_pointer(true);
}

fn check_embedded_pointer(present: bool) {
    let bounds = rect(-16, -24, 80, 56);
    let mark = rect(-4, 5, 12, 21);
    let local = mark.translate(-bounds.left, -bounds.top);
    let shown = picture(bounds, Some(mark));
    let clean = picture(bounds, None);
    let region = Region::Rect(bounds);
    let first = if present { &shown } else { &clean };
    for hdr in [false, true] {
        for hide_first in [false, true] {
            let mut f = frozen(&[bounds], std::slice::from_ref(first));
            f.monitors[0].hdr = hdr;
            f.clean_later_with(0, Some(clean.clone()), None, Ok([local, Rect::default()]))
                .unwrap();
            include(&mut f, cursor(mark));
            assert!(f.clean_pending());
            assert!(f.take_clean().is_empty());
            assert_eq!(&read_region(&f, &region).unwrap(), first);
            if hide_first {
                f.show_pointer(false);
            }
            assert_eq!(f.settle(), [MonitorId(1)]);
            assert_eq!(
                matches!(f.notes()[0].clean_fit(), Some(CleanFit::Whole(_))),
                hdr
            );
            assert_eq!(analysis(&f, bounds), clean);
            assert_eq!(
                &read_region(&f, &region).unwrap(),
                if hide_first { &clean } else { &shown }
            );
            f.show_pointer(false);
            assert_eq!(read_region(&f, &region).unwrap(), clean);
            f.show_pointer(true);
            assert_eq!(read_region(&f, &region).unwrap(), shown);
            assert!(f.take_clean().is_empty());
        }
    }
}

#[test]
fn hdr_is_tone_mapped_before_the_pointer_inverts_it() {
    let bounds = rect(0, 0, 32, 24);
    let mark = rect(4, 3, 20, 19);
    let mut f = frozen(&[bounds], &[picture(bounds, None)]);
    // scRGB 2.0, 0.5, 0.125, 1.0, with 160 nits SDR white. Supply the white level
    // here so this exercises the actual half-float path without asking a display.
    let rgba = [0x4000u16, 0x3800, 0x3000, 0x3c00];
    let data: Vec<_> = rgba.into_iter().flat_map(u16::to_le_bytes).collect();
    let gpu = f.gpu();
    let src = gpu
        .texture(
            32,
            24,
            super::super::DXGI_FORMAT_R16G16B16A16_FLOAT,
            Use::Shown,
            Some(&data.repeat(32 * 24)),
        )
        .unwrap();
    let shot = super::super::keep_half_float(&gpu, &src, 32, 24, 160.0, true, &mut None).unwrap();
    f.monitors[0].texture = shot.texture;
    f.monitors[0].hdr = shot.hdr;
    let clean = read_region(&f, &Region::Rect(bounds)).unwrap();
    let [r, g, b, _] = crate::scrgb_to_srgb8([2.0, 0.5, 0.125, 1.0], 160.0);
    for (actual, expected) in clean.bgra[..3].iter().zip([b, g, r]) {
        assert!(actual.abs_diff(expected) <= 1);
    }
    include(&mut f, cursor(mark));
    let shown = read_region(&f, &Region::Rect(bounds)).unwrap();
    assert_eq!(analysis(&f, bounds), clean);
    for (i, p) in shown.bgra.as_chunks::<4>().0.iter().enumerate() {
        let invert = mark.contains(Point {
            x: (i % 32) as i32,
            y: (i / 32) as i32,
        });
        for (c, &v) in p[..3].iter().zip(&clean.bgra[i * 4..]) {
            assert_eq!(*c, if invert { !v } else { v });
        }
    }
}

fn still_at_freeze(c: &Snapshot) -> CursorState {
    CursorState {
        flags: 1,
        handle: c.handle,
        x: c.at.x,
        y: c.at.y,
    }
}

#[test]
fn an_animated_pointer_changed_by_its_owner_keeps_the_frozen_shape() {
    // At a seam the first monitor can see the handle change before the
    // other one delivers a shape for the very same hotspot.
    let mark = rect(-1, 10, 15, 26);
    let same = still_at_freeze(&cursor(mark));
    let changed = CursorState { handle: 2, ..same };
    let shape = DXGI_OUTDUPL_POINTER_SHAPE_INFO {
        Type: DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR.0 as u32,
        Width: 16,
        Height: 16,
        Pitch: 64,
        HotSpot: POINT { x: 1, y: 1 },
    };
    for (seen, current) in [
        (true, Some(same)),
        (false, Some(changed)),
        (false, Some(CursorState { x: 1, ..same })),
        (false, Some(CursorState { flags: 0, ..same })),
        (false, None),
    ] {
        let mut c = cursor(mark);
        c.animated = true;
        let mut expected = picture(mark, None);
        assert!(c.image.draw(mark, &mut expected.bgra));
        if seen {
            assert!(c.on_monitor(rect(-64, 0, 0, 48), Some(changed)));
            assert!(c.saw_change);
        }
        let origin = Point { x: -1, y: 10 };
        let pixels = [255; 16 * 16 * 4];
        c.take_shape(origin, &shape, &pixels, current);
        if current == Some(changed) {
            // Moving back does not date a later driver frame to the freeze.
            c.take_shape(origin, &shape, &pixels, Some(same));
        }
        let mut shown = picture(mark, None);
        assert!(c.image.draw(mark, &mut shown.bgra));
        assert!(shown == expected, "adopted the replacement cursor");
    }
}

#[test]
fn a_later_static_shape_at_the_same_position_does_not_replace_the_frozen_copy() {
    let mark = rect(8, 10, 24, 26);
    let mut c = cursor(mark);
    let mut want = picture(mark, None);
    assert!(c.image.draw(mark, &mut want.bgra));
    let shape = DXGI_OUTDUPL_POINTER_SHAPE_INFO {
        Type: DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR.0 as u32,
        Width: 16,
        Height: 16,
        Pitch: 64,
        HotSpot: POINT { x: 1, y: 1 },
    };
    c.take_shape(
        Point { x: 8, y: 10 },
        &shape,
        &[255; 16 * 16 * 4],
        Some(still_at_freeze(&c)),
    );
    let mut shown = picture(mark, None);
    assert!(c.image.draw(mark, &mut shown.bgra));
    assert!(shown == want, "a later shape replaced the frozen pointer");
}

#[test]
fn a_new_animation_step_replaces_the_fallback_but_a_later_move_does_not() {
    let mark = rect(8, 10, 24, 26);
    let mut c = cursor(mark);
    c.animated = true;
    let shape = DXGI_OUTDUPL_POINTER_SHAPE_INFO {
        Type: DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR.0 as u32,
        Width: 16,
        Height: 16,
        Pitch: 64,
        HotSpot: POINT { x: 1, y: 1 },
    };
    let correct = [88u8, 122, 214, 255].repeat(16 * 16);
    c.take_shape(
        Point { x: 8, y: 10 },
        &shape,
        &correct,
        Some(still_at_freeze(&c)),
    );
    c.take_shape(
        Point { x: 9, y: 11 },
        &shape,
        &[255; 16 * 16 * 4],
        Some(still_at_freeze(&c)),
    );
    c.take_shape(
        Point { x: 8, y: 10 },
        &shape,
        &[0; 3],
        Some(still_at_freeze(&c)),
    );
    let mut f = frozen(&[mark], &[picture(mark, None)]);
    include(&mut f, c);
    assert_eq!(read_region(&f, &Region::Rect(mark)).unwrap().bgra, correct);
    assert_eq!(analysis(&f, mark), picture(mark, None));
}
