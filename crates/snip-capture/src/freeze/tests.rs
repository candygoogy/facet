use super::*;
use crate::fixtures::rect;

use Method::{Duplication as D, GraphicsCapture as G, ScreenCopy as S};

#[test]
fn skipped_outputs_keep_their_order_and_the_first_error_ends_enumeration() {
    let first = HMONITOR(std::ptr::without_provenance_mut(1));
    let second = HMONITOR(std::ptr::without_provenance_mut(2));
    let missing = HMONITOR(std::ptr::without_provenance_mut(3));
    let late = HMONITOR(std::ptr::without_provenance_mut(4));
    let mut find = outputs_by_monitor((0..).map_while(|i| match i {
        0 => Some((first, 'a')),
        1 => Some((first, 'b')),
        2 => Some((second, 'c')),
        4 => Some((late, 'd')),
        _ => None,
    }));
    assert_eq!(find(second), Some('c'));
    assert_eq!(find(missing), None);
    assert_eq!(find(first), Some('a'));
    assert_eq!(find(late), None);
}

fn generated_frame(device: &ID3D11Device, shade: u8) -> (Frozen, snip_geometry::Bitmap) {
    frame_at(device, shade, rect(-64, 0, 0, 32))
}

fn frame_at(device: &ID3D11Device, shade: u8, bounds: Rect) -> (Frozen, snip_geometry::Bitmap) {
    let layout = Layout::new(vec![snip_geometry::Monitor {
        id: MonitorId(7),
        bounds,
        scale_percent: 150,
        hdr: false,
    }])
    .unwrap();
    let picture = patterned_picture(bounds, shade);
    let mut frozen =
        Frozen::from_pictures(device, &layout, std::slice::from_ref(&picture)).unwrap();
    frozen.monitors[0].method = D;
    (frozen, picture)
}

fn patterned_picture(bounds: Rect, shade: u8) -> snip_geometry::Bitmap {
    let mut picture = snip_geometry::Bitmap::new(bounds.size());
    for (i, p) in picture.bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        *p = [shade, (i % 251) as u8, 255 - shade, 255];
    }
    picture
}

pub(super) fn check_rows(staged: &Staged, picture: &snip_geometry::Bitmap) {
    let mapped = staged.map(true).unwrap().unwrap();
    let row = picture.size.w as usize * 4;
    assert_eq!(staged.row, row);
    assert_eq!(staged.rows, picture.size.h as usize);
    for (y, expected) in picture.bgra.chunks_exact(row).enumerate() {
        let start = y * mapped.pitch();
        assert!(
            &mapped.data()[start..start + row] == expected,
            "different row {y}"
        );
    }
}

#[test]
fn a_crop_can_use_only_a_completed_unmapped_copy_of_its_own_frame() {
    let _serial = crate::staging::tests::SERIAL
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let (device, _) = crate::staging::tests::software_device();
    let bounds = rect(-731, -241, 0, 350);
    let crop = rect(-621, -157, 0, 350);
    let (f, image) = frame_at(&device, 23, bounds);
    let (other, changed) = frame_at(&device, 211, bounds);
    let region = snip_geometry::Region::Rect(crop);
    let expected = image.crop(crop.translate(731, 241)).unwrap();
    let stage = |area, clean| f.stage_parts(area, clean).unwrap().pop().unwrap().1;

    drop(stage(bounds, true)); // Cancelled before mapping.
    assert_eq!(stage(crop, false).cached, None);
    let all = stage(bounds, true);
    let held = all.map(true).unwrap().unwrap();
    drop(all);
    assert_eq!(
        stage(crop, false).cached,
        None,
        "the copy thread still owns the map"
    );
    drop(held);
    let same = stage(crop, false);
    assert_eq!(
        same.cached,
        Some((110 * 4, 84)),
        "prefer the full image to a smaller spare"
    );
    drop(same.map(true).unwrap().unwrap());
    drop(same);
    assert_eq!(crate::read_region(&f, &region).unwrap(), expected);
    assert_eq!(
        crate::read_region(&other, &snip_geometry::Region::Rect(bounds)).unwrap(),
        changed
    );
    assert_eq!(
        stage(crop, false).cached,
        None,
        "a different frame overwrote it"
    );
    assert_eq!(crate::read_region(&f, &region).unwrap(), expected);
    crate::start_luma_read(&f, bounds, vec![])
        .unwrap()
        .wait()
        .unwrap();
    staging::release_of(&device);
    assert_eq!(stage(crop, false).cached, None, "trimmed");
    staging::release_of(&device);
}

#[test]
fn a_reused_destination_never_identifies_the_old_staged_pixels() {
    let _serial = crate::staging::tests::SERIAL
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let (device, _) = crate::staging::tests::software_device();
    let bounds = rect(0, 0, 613, 571);
    let (first, original) = frame_at(&device, 23, bounds);
    let (mut second, expected) = frame_at(&device, 211, bounds);
    let all = snip_geometry::Region::Rect(bounds);
    assert_eq!(
        crate::start_read_without_pointer(&first, &all)
            .unwrap()
            .wait()
            .unwrap()
            .bitmap,
        original
    );
    let mut warm = first.into_pictures().unwrap().attach(None);
    let mut ahead = take_picture(&mut warm.pictures, &second.layout.monitors()[0]);
    let screen = Screen {
        handle: HMONITOR::default(),
        device: [0; 32],
    };
    let shot = keep(
        &second.gpu(),
        &second.monitors[0].texture,
        &screen,
        bounds,
        false,
        &mut ahead,
    )
    .unwrap();
    assert!(ahead.is_none());
    second.monitors[0].texture = shot.texture;
    assert_eq!(
        crate::start_read_without_pointer(&second, &all)
            .unwrap()
            .wait()
            .unwrap()
            .bitmap,
        expected
    );
    assert_eq!(crate::read_region(&second, &all).unwrap(), expected);
    staging::release_of(&device);
}

#[test]
fn recycling_a_finished_picture_keeps_reads_in_flight_separate() {
    let (device, _) = crate::staging::tests::software_device();
    let (first, original) = generated_frame(&device, 23);
    let monitor = first.layout.monitors()[0].clone();
    let region = snip_geometry::Region::Rect(monitor.bounds);
    let crop = snip_geometry::Region::Rect(rect(-42, 4, -10, 25));
    let cropped = crate::read_region(&first, &crop).unwrap();
    let mut read = crate::start_read(&first, &region).unwrap();
    let mut part = crate::start_read(&first, &crop).unwrap();
    let address = first.monitors[0].texture.as_raw();
    let spare = first.into_pictures().unwrap();
    // A cancelled prefix hands the destinations back without using them.
    let spare = spare.attach(None).into_pictures().unwrap();
    let mut warm = spare.attach(None);
    let mut ahead = take_picture(&mut warm.pictures, &monitor);
    assert!(take_picture(&mut warm.pictures, &monitor).is_none());
    let (mut second, expected) = generated_frame(&device, 211);
    let screen = Screen {
        handle: HMONITOR::default(),
        device: [0; 32],
    };
    let shot = keep(
        &second.gpu(),
        &second.monitors[0].texture,
        &screen,
        monitor.bounds,
        false,
        &mut ahead,
    )
    .unwrap();
    assert!(ahead.is_none());
    assert_eq!(shot.texture.as_raw(), address);
    second.monitors[0].texture = shot.texture;
    assert_eq!(crate::read_region(&second, &region).unwrap(), expected);
    assert_eq!(part.wait().unwrap().bitmap, cropped);
    assert_eq!(read.wait().unwrap().bitmap, original);
}

#[test]
fn spare_pictures_reject_a_different_device_layout_or_capture_path() {
    let (device, _) = crate::staging::tests::software_device();
    let (other, _) = crate::staging::tests::software_device();
    let (frame, _) = generated_frame(&device, 0);
    let mut changed = frame.layout.monitors()[0].clone();
    let spare = frame.into_pictures().unwrap();
    let mut warm = spare.attach(None);
    let same = changed.clone();
    changed.id = MonitorId(8);
    assert!(take_picture(&mut warm.pictures, &changed).is_none());
    changed = same.clone();
    changed.scale_percent = 200;
    assert!(take_picture(&mut warm.pictures, &changed).is_none());
    changed = same;
    changed.hdr = true;
    assert!(take_picture(&mut warm.pictures, &changed).is_none());
    changed.hdr = false;
    changed.bounds.left += 1;
    assert!(take_picture(&mut warm.pictures, &changed).is_none());
    let spare = warm.into_pictures().unwrap();
    let (other_frame, _) = generated_frame(&other, 0);
    let mut other_sessions = other_frame.into_pictures().unwrap().attach(None);
    other_sessions.pictures.clear();
    assert!(spare.attach(Some(other_sessions)).pictures.is_empty());
    let (mut abandoned, _) = generated_frame(&device, 0);
    abandoned.monitors[0].duplication_pointer = Some(dda(false));
    assert!(abandoned.into_pictures().is_none());
    for (method, hdr, clean) in [
        (S, false, Clean::NotNeeded),
        (G, false, Clean::NotNeeded),
        (D, true, Clean::NotNeeded),
        (D, false, Clean::Replaced(Duration::ZERO)),
    ] {
        let (mut frame, _) = generated_frame(&device, 0);
        let m = &mut frame.monitors[0];
        (m.method, m.hdr, m.clean) = (method, hdr, clean);
        assert!(frame.into_pictures().is_none());
    }
    for discard in [false, true] {
        let (mut frame, clean) = generated_frame(&device, 1);
        frame.clean_when_waited_for(0, clean).unwrap();
        if discard {
            // A worker might already hold its own reference even if we
            // no longer need its answer for this crop.
            frame.settle_for_output(rect(0, 0, 32, 32));
            assert!(!frame.clean_pending());
        }
        assert!(frame.into_pictures().is_none(), "discard={discard}");
    }

    let (frame, _) = generated_frame(&device, 2);
    let mut warm = frame.into_pictures().unwrap().attach(None);
    warm.pictures[0].0.hdr = true;
    assert!(warm.into_pictures().is_none());
}

fn dda(separate: bool) -> DuplicationPointer {
    DuplicationPointer {
        updated: true,
        separate,
        x: 0,
        y: 0,
        drawn_here: true,
    }
}

/// Desktop Duplication's pointer position counts only while it shows the pointer apart:
/// otherwise it is undefined, and a stale (0, 0) would patch the monitor's corner (found
/// in review).
#[test]
fn a_pointer_position_counts_only_while_the_pointer_is_shown_apart() {
    let bounds = rect(1920, 0, 3840, 1080);
    assert_eq!(duplication_place(Some(dda(false)), bounds), None);
    assert_eq!(
        duplication_place(Some(dda(true)), bounds),
        Some(snip_geometry::Point { x: 1920, y: 0 })
    );
}

#[test]
fn pointer_only_frames_have_no_desktop_image() {
    let pointer_only = DXGI_OUTDUPL_FRAME_INFO {
        LastMouseUpdateTime: 42,
        ..Default::default()
    };
    assert!(!has_desktop_image(&pointer_only));
    let image = DXGI_OUTDUPL_FRAME_INFO {
        LastPresentTime: 42,
        AccumulatedFrames: 1,
        ..Default::default()
    };
    assert!(has_desktop_image(&image));
}

fn frame(mouse_time: i64, visible: bool, x: i32) -> DXGI_OUTDUPL_FRAME_INFO {
    let mut info = DXGI_OUTDUPL_FRAME_INFO {
        LastMouseUpdateTime: mouse_time,
        ..Default::default()
    };
    info.PointerPosition.Visible = visible.into();
    info.PointerPosition.Position.x = x;
    info
}

#[test]
fn the_pointer_state_carries_over_frames_without_pointer_information() {
    let mut p = DuplicationPointer {
        updated: false,
        ..dda(false)
    };
    // A pointer-only frame says the card shows it apart; the desktop frame after it has
    // no pointer information (no change), which must not undo that.
    p.take_frame(&frame(7, true, 40));
    p.take_frame(&frame(0, false, 0));
    assert!(p.updated && p.separate && p.x == 40);
    assert!(!p.in_picture());
    // A later frame says the pointer is no longer apart (Windows draws it in software).
    p.take_frame(&frame(9, false, 41));
    assert!(p.in_picture());
}

#[test]
fn a_picture_holds_the_pointer_as_its_method_tells() {
    // Duplication uses the session's last pointer state, including when no update arrived.
    let pointer = |updated, separate, drawn_here| DuplicationPointer {
        updated,
        separate,
        x: 10,
        y: 20,
        drawn_here,
    };
    for (p, expected) in [
        (pointer(true, false, true), true),
        (pointer(true, true, true), false),
        (pointer(true, false, false), false),
        (pointer(false, false, false), false),
        (pointer(false, false, true), true),
    ] {
        assert_eq!(p.in_picture(), expected, "duplication state {p:?}");
        let held = holds_pointer(Some(&p), false, true);
        assert_eq!(held, expected, "picture {p:?}");
    }
    // Graphics Capture that could not leave the pointer out, with the pointer here.
    assert!(holds_pointer(None, true, true));
    assert!(!holds_pointer(None, true, false));
    // Graphics Capture with the pointer left out, and the screen copy: never.
    assert!(!holds_pointer(None, false, true));
}

#[test]
fn capture_methods_keep_order_without_duplicates_or_cross_adapter_duplication() {
    for (methods, same, expected) in [
        (&Method::ALL[..], true, &[D, G, S][..]),
        (&[S, G, S, G], true, &[S, G]),
        (&Method::ALL, false, &[G, S]),
        (&[D], false, &[]),
    ] {
        assert_eq!(
            methods_for(methods, same).as_slice(),
            expected,
            "{methods:?}, same adapter={same}"
        );
    }
}

#[test]
fn only_upright_outputs_can_use_a_duplication_frame_as_is() {
    use windows::Win32::Graphics::Dxgi::Common::{
        DXGI_MODE_ROTATION_ROTATE90, DXGI_MODE_ROTATION_ROTATE180, DXGI_MODE_ROTATION_ROTATE270,
    };

    assert!(upright(DXGI_MODE_ROTATION_UNSPECIFIED));
    assert!(upright(DXGI_MODE_ROTATION_IDENTITY));
    assert!(!upright(DXGI_MODE_ROTATION_ROTATE90));
    assert!(!upright(DXGI_MODE_ROTATION_ROTATE180));
    assert!(!upright(DXGI_MODE_ROTATION_ROTATE270));
}

/// Only a screen that was taken away for a moment gets a second try.
#[test]
fn a_screen_taken_away_is_told_from_other_failures() {
    let sorted = |code| {
        capture_error(
            "DuplicateOutput1",
            &windows::core::Error::from_hresult(code),
        )
    };
    for code in [
        DXGI_ERROR_ACCESS_LOST,
        DXGI_ERROR_ACCESS_DENIED,
        DXGI_ERROR_SESSION_DISCONNECTED,
        E_ACCESSDENIED,
    ] {
        assert_eq!(sorted(code), CaptureError::AccessLost, "{code:?}");
    }
    assert_eq!(sorted(DXGI_ERROR_UNSUPPORTED), CaptureError::Unsupported);
    let removed = WinError::new("DuplicateOutput1", DXGI_ERROR_DEVICE_REMOVED.0);
    assert_eq!(
        sorted(DXGI_ERROR_DEVICE_REMOVED),
        CaptureError::Win(removed)
    );
}

#[test]
fn an_empty_pool_waits_but_device_loss_ends_the_frame_wait() {
    use windows::core::Error;

    // A notification is already queued. Only a genuinely empty pool should
    // consume it and ask for another frame.
    let after = |error| {
        let (send, arrived) = mpsc::channel();
        send.send(()).unwrap();
        let mut first = Some(error);
        let result = wait_for_capture_frame(|| first.take().map_or(Ok(7), Err), Some(&arrived));
        (result, arrived.try_recv().is_ok())
    };
    assert_eq!(after(Error::empty()), (Ok(7), false));
    for code in [DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET] {
        let error = Error::from_hresult(code);
        let expected = capture_error("TryGetNextFrame", &error);
        assert_eq!(after(error), (Err(expected), true));
    }
}

#[test]
fn full_screen_game_freeze_disables_deferred_clean_capture() {
    use PointerAction::{DeferToWorker, KeepFinal, TryNextSync};

    // Full-screen games keep the immediate picture even on a protected device.
    let game = |method, rest: &[Method], protected| pointer_action(method, rest, false, protected);
    assert_eq!(game(D, &[G, S], true), KeepFinal);
    assert_eq!(game(D, &[G, S], false), KeepFinal);
    assert_eq!(game(G, &[S], true), KeepFinal);

    // Only a protected duplication device with Graphics Capture left may use the worker.
    let desktop =
        |method, rest: &[Method], protected| pointer_action(method, rest, true, protected);
    assert_eq!(desktop(D, &[G, S], true), DeferToWorker);
    assert_eq!(desktop(D, &[G], true), DeferToWorker);
    assert_eq!(desktop(D, &[G, S], false), TryNextSync);
    assert_eq!(desktop(D, &[S], true), TryNextSync);
    assert_eq!(desktop(D, &[], true), TryNextSync);
    assert_eq!(desktop(G, &[S], true), TryNextSync);
}

#[test]
fn a_late_hdr_query_cannot_restore_the_previous_displays_white_level() {
    let levels = Mutex::new(WhiteLevels::default());
    let device = [1; 32];
    let old = cached_white_nits(&levels, &device, || {
        // A display change and the new capture both happen while the clean
        // worker is still querying the old monitor under the same name.
        levels.lock().unwrap().clear();
        assert_eq!(cached_white_nits(&levels, &device, || 160.0), 160.0);
        240.0
    });
    assert_eq!(old, 240.0);
    assert_eq!(
        cached_white_nits(&levels, &device, || unreachable!()),
        160.0
    );
}

#[test]
fn recording_resizes_reuse_white_until_the_next_recording() {
    let device = [b'R' as u16; 32];
    let read = |nits| cached_white_nits(&SDR_WHITE_CACHE, &device, || nits);
    crate::forget_monitors();
    let first = read(160.0);
    let resized = read(200.0);
    crate::forget_monitors();
    let second = read(240.0);
    crate::forget_monitors();
    assert_eq!((first, resized, second), (160.0, 160.0, 240.0));
    assert_ne!(crate::white_scale(first), crate::white_scale(second));
}
