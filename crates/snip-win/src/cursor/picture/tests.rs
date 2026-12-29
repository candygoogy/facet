//! Only cursors we create, drawn into memory. Neither the live pointer nor its owner
//! participates in these tests.

#![allow(clippy::unwrap_used)]

use super::*;
use windows::Win32::UI::WindowsAndMessaging::CreateIconFromResourceEx;

#[derive(Clone, Copy, Debug)]
enum Kind {
    Arrow,
    Invert,
    Alpha,
    Masked,
}

fn bitmap(width: i32, height: i32, depth: u32, bits: &[u8]) -> HBITMAP {
    let pitch = (width as usize * depth as usize).div_ceil(16) * 2;
    assert_eq!(bits.len(), pitch * height as usize);
    // SAFETY: the source has the required number of word-aligned rows.
    let b = unsafe { CreateBitmap(width, height, 1, depth, Some(bits.as_ptr().cast())) };
    assert!(!b.is_invalid());
    b
}

fn pointer(kind: Kind, n: i32) -> (OwnedCursor, CursorFormat, u32, Vec<u8>) {
    let mono = matches!(kind, Kind::Arrow | Kind::Invert);
    let stride = (n as usize).div_ceil(16) * 2;
    let plane = stride * n as usize;
    let mut mask = vec![255u8; plane];
    let mut colour = Vec::new();
    if mono {
        mask.resize(plane * 2, 0);
    }
    for y in 0..n {
        for x in 0..n {
            let at = y as usize * stride + x as usize / 8;
            let bit = 128 >> (x % 8);
            match kind {
                Kind::Arrow => {
                    if x <= y && y < n * 3 / 4 {
                        mask[at] &= !bit;
                        if x > 0 && x < y && y + 1 < n * 3 / 4 {
                            mask[plane + at] |= bit;
                        }
                    }
                }
                Kind::Invert => {
                    if x == n / 2 || ((y == 0 || y == n - 1) && (x - n / 2).abs() < n / 4) {
                        mask[plane + at] |= bit;
                    }
                }
                Kind::Alpha => colour.extend_from_slice(&[21, 86, 107, 128]),
                Kind::Masked => {
                    if x >= n / 3 {
                        mask[at] &= !bit;
                        colour.extend_from_slice(&[71, 143, 191, 0]);
                    } else if x < n / 6 {
                        colour.extend_from_slice(&[42, 127, 255, 0]);
                    } else {
                        colour.extend_from_slice(&[0; 4]);
                    }
                }
            }
        }
    }
    let info = ICONINFO {
        fIcon: false.into(),
        xHotspot: 3,
        yHotspot: 5,
        hbmMask: bitmap(n, if mono { 2 * n } else { n }, 1, &mask),
        hbmColor: if mono {
            HBITMAP::default()
        } else {
            bitmap(n, n, 32, &colour)
        },
    };
    // SAFETY: mask and colour bitmaps are live and not selected. USER32 copies
    // both, so we can delete them whether or not creating the cursor worked.
    let icon = unsafe {
        let icon = CreateIconIndirect(&info);
        let _ = DeleteObject(info.hbmMask.into());
        if !info.hbmColor.is_invalid() {
            let _ = DeleteObject(info.hbmColor.into());
        }
        icon
    }
    .unwrap();
    let (format, pitch, pixels) = match kind {
        Kind::Arrow | Kind::Invert => (CursorFormat::Monochrome, stride as u32, mask),
        Kind::Alpha => (CursorFormat::Colour, n as u32 * 4, colour),
        Kind::Masked => {
            for row in colour.chunks_exact_mut(n as usize * 4) {
                for pixel in row.as_chunks_mut::<4>().0.iter_mut().take(n as usize / 3) {
                    pixel[3] = 255;
                }
            }
            (CursorFormat::Masked, n as u32 * 4, colour)
        }
    };
    (OwnedCursor(HCURSOR(icon.0)), format, pitch, pixels)
}

fn state(cursor: &OwnedCursor) -> CursorState {
    CursorState {
        flags: 1,
        handle: cursor.0.0 as isize,
        x: -9,
        y: 29,
    }
}

// Solid 32 px cursor frames in a RIFF ACON resource. No files, system scheme,
// animation timer or live cursor.
fn animated(opening_steps: u32) -> OwnedCursor {
    fn chunk(name: &[u8; 4], bytes: &[u8]) -> Vec<u8> {
        assert_eq!(bytes.len() % 2, 0);
        [name, &(bytes.len() as u32).to_le_bytes(), bytes].concat()
    }
    let mut frames = b"fram".to_vec();
    let first = [50u8, 67, 200, 255];
    let steps = opening_steps + 1;
    for step in 0..steps {
        let bgra = if step < opening_steps {
            first
        } else {
            [101, 200, 9, 255]
        };
        let mut cur = vec![0, 0, 2, 0, 1, 0, 32, 32, 0, 0, 3, 0, 5, 0];
        for word in [
            40u32 + 32 * 32 * 4 + 128,
            22,
            40,
            32,
            64,
            0x0020_0001,
            0,
            0,
            0,
            0,
            0,
            0,
        ] {
            cur.extend_from_slice(&word.to_le_bytes());
        }
        cur.extend_from_slice(&bgra.repeat(32 * 32));
        cur.extend_from_slice(&[0; 128]);
        frames.extend(chunk(b"icon", &cur));
    }
    let header: Vec<_> = [36u32, steps, steps, 0, 0, 0, 0, 6, 1]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect();
    let mut body = b"ACON".to_vec();
    body.extend(chunk(b"anih", &header));
    body.extend(chunk(b"LIST", &frames));
    let resource = chunk(b"RIFF", &body);
    assert!(resource.as_ptr().cast::<u32>().is_aligned());
    // SAFETY: the aligned resource and all of its complete frames are live for
    // the call. With no LR_SHARED the resulting cursor belongs to us.
    let icon =
        unsafe { CreateIconFromResourceEx(&resource, false, 0x30000, 32, 32, LR_DEFAULTCOLOR) }
            .unwrap();
    OwnedCursor(HCURSOR(icon.0))
}

#[test]
fn animated_pointer_can_pause_on_the_first_frame() {
    for opening in [2, 3, 7] {
        let original = animated(opening);
        let first = reference(&original, 32, 0);
        for step in 1..opening {
            assert!(first == reference(&original, 32, step));
        }
        assert!(first != reference(&original, 32, opening));
        assert!(
            state(&original).copy_for_capture().unwrap().1,
            "{opening} opening steps"
        );
    }
}

#[test]
fn animation_probes_are_bounded_and_only_a_new_picture_counts() {
    let mut calls = 0;
    assert!(!animation_changes(|_| {
        calls += 1;
        Some(false)
    }));
    assert_eq!(calls, 4);
    assert!(!animation_changes(|_| None));

    for opening in 1..=255 {
        for changes in [false, true] {
            let mut calls = 0;
            let animated = animation_changes(|step| {
                calls += 1;
                (step <= opening).then_some(changes && step == opening)
            });
            assert_eq!(animated, changes, "{opening} opening steps");
            assert!(calls <= 16);
        }
    }
}

#[test]
fn animated_pointer_uses_the_current_frame_with_a_stable_fallback() {
    let original = animated(1);
    let first = reference(&original, 32, 0);
    let second = reference(&original, 32, 1);
    assert!(first != second);
    let (fallback, animated) = state(&original).copy_for_capture().unwrap();
    assert!(animated);
    // CopyImage on its own can return a static cursor even for an animated handle.
    // Desktop Duplication supplies the pixels of the currently displayed step.
    let current = [101, 200, 9, 255].repeat(32 * 32);
    let copy =
        CursorImage::from_frame(fallback.bounds(), CursorFormat::Colour, 128, &current).unwrap();
    drop(current);
    drop(original);
    assert!(reference(&fallback.cursor, 32, 0) == first);
    assert!(reference(&copy.cursor, 32, 1) == second);
    let mut pixels = vec![0; 32 * 32 * 4];
    assert!(fallback.draw(fallback.bounds(), &mut pixels));
    assert_eq!(&pixels[..4], &first[12 * 57 * 4..][..4]);
    assert!(copy.draw(copy.bounds(), &mut pixels));
    assert_eq!(&pixels[..4], &second[12 * 57 * 4..][..4]);
}

fn background(width: usize, height: usize) -> Vec<u8> {
    (0..width * height)
        .flat_map(|i| [i as u8, (i / width) as u8, 118, 255])
        .collect()
}

// Draw the original, in one go, on a larger surface. The copy below lives across
// the destruction of the original and has to draw two different clipped parts.
fn reference(cursor: &OwnedCursor, n: i32, step: u32) -> Vec<u8> {
    let side = n + 24;
    let mut pixels = background(side as usize, side as usize);
    let dib = Canvas::new(Rect {
        left: 0,
        top: 0,
        right: side,
        bottom: side,
    })
    .unwrap();
    // Keep the independent full-size drawing. It can meet the same temporary
    // failure as a clipped draw, even while the test owns the original.
    // SAFETY: both buffers have side * side packed pixels. Each attempt is
    // flushed before the memory DC's bytes are read or written again.
    draw_flushed(|| unsafe {
        std::ptr::copy_nonoverlapping(pixels.as_ptr(), dib.bits, pixels.len());
        DrawIconEx(
            dib.dc,
            12,
            12,
            HICON(cursor.0.0),
            n,
            n,
            step,
            None,
            DI_NORMAL,
        )
    })
    .unwrap();
    // SAFETY: the draw succeeded and was flushed into the live bitmap above.
    unsafe { std::ptr::copy_nonoverlapping(dib.bits, pixels.as_mut_ptr(), pixels.len()) };
    for p in pixels.as_chunks_mut::<4>().0 {
        p[3] = 255;
    }
    pixels
}

#[test]
fn copied_pointer_matches_windows_after_its_owner_destroys_it() {
    // 32 physical pixels at 100%, 48 at 150%, 64 at 200%, and an accessibility size.
    for n in [32, 48, 64, 256] {
        for kind in [Kind::Arrow, Kind::Invert, Kind::Alpha, Kind::Masked] {
            let (live, format, pitch, data) = pointer(kind, n);
            let want = reference(&live, n, 0);
            let (image, animated) = state(&live).copy_for_capture().unwrap();
            assert!(!animated, "{kind:?} at {n}px");
            assert_eq!(state(&live).image_bounds(), Some(image.bounds()));
            drop(live);
            let r = image.bounds();
            let frame = CursorImage::from_frame(r, format, pitch, &data).unwrap();
            assert!(
                reference(&frame.cursor, n, 0) == want,
                "frame {kind:?} at {n}px"
            );
            assert!(CursorImage::from_frame(r, format, pitch, &data[1..]).is_none());
            assert_eq!(
                r,
                Rect {
                    left: -12,
                    top: 24,
                    right: n - 12,
                    bottom: n + 24
                }
            );
            let side = (n + 24) as usize;
            let original = background(side, side);
            assert!(want != original);
            let mut got = original.clone();
            for part in [Rect { right: 0, ..r }, Rect { left: 0, ..r }] {
                let w = part.width() as usize * 4;
                let rows =
                    (12..12 + n as usize).map(|row| (row * side + (part.left + 24) as usize) * 4);
                let mut patch = Vec::new();
                for start in rows.clone() {
                    patch.extend_from_slice(&original[start..start + w]);
                }
                assert!(
                    image.draw(part, &mut patch),
                    "{kind:?} at {n}px in {part:?}"
                );
                for (start, data) in rows.zip(patch.chunks_exact(w)) {
                    got[start..start + w].copy_from_slice(data);
                }
            }
            assert!(
                got == want,
                "{kind:?} {n}px differs at byte {:?}",
                got.iter().zip(&want).position(|(a, b)| a != b)
            );
            if let Kind::Invert = kind {
                let middle = ((side / 2) * side + side / 2) * 4;
                assert_eq!(got[middle], !original[middle]);
            }
        }
    }
}

#[test]
fn retry_a_failed_draw_from_the_original_pixels_and_stop_on_a_bad_handle() {
    use windows::Win32::Foundation::ERROR_INVALID_HANDLE;

    let part = Rect {
        left: 0,
        top: 0,
        right: 1,
        bottom: 1,
    };
    let mut dib = Canvas::new(part).unwrap();
    let bits = dib.bits;
    for (failures, why, expected, drawn) in [
        (0, ERROR_INVALID_HANDLE, 1, true),
        (1, ERROR_INVALID_HANDLE, 2, true),
        (1, ERROR_INVALID_PARAMETER, 2, true), // A stale error on the first failure.
        (2, ERROR_INVALID_HANDLE, 3, true),
        (3, ERROR_INVALID_HANDLE, 3, false),
        (3, ERROR_INVALID_CURSOR_HANDLE, 2, false),
        (3, ERROR_INVALID_ICON_HANDLE, 2, false),
        (3, ERROR_INVALID_PARAMETER, 2, false),
    ] {
        let original = [38, 89, 134, 255];
        let mut pixels = original;
        let mut calls = 0;
        let ok = dib.draw_into(&mut pixels, |_| {
            calls += 1;
            // SAFETY: this live, single-pixel DIB has no pending GDI work.
            // Even a failed call could have inverted part of the background.
            unsafe {
                assert_eq!(*bits, original[0]);
                *bits = !*bits;
            }
            if calls <= failures {
                Err(windows::core::Error::from_hresult(why.to_hresult()))
            } else {
                Ok(())
            }
        });
        assert_eq!((ok, calls), (drawn, expected));
        assert_eq!(pixels, if drawn { [!38, 89, 134, 255] } else { original });
    }

    let mut pixels = [12; 4];
    assert!(!dib.draw_step(HCURSOR::default(), part, &mut pixels, 0));
    assert_eq!(pixels, [12; 4]);
}

#[test]
fn hidden_suppressed_or_invalid_pointers_do_not_paint() {
    let (live, ..) = pointer(Kind::Arrow, 32);
    let shown = state(&live);
    for flags in [0, 2, 3] {
        assert!(CursorState { flags, ..shown }.copy_image().is_none());
        assert!(CursorState { flags, ..shown }.image_bounds().is_none());
    }
    for (x, y) in [(i32::MIN, 0), (0, i32::MIN), (i32::MAX, 0), (0, i32::MAX)] {
        assert!(CursorState { x, y, ..shown }.image_bounds().is_none());
    }
    assert!(CursorState { handle: 0, ..shown }.copy_image().is_none());
    assert!(
        CursorState {
            x: i32::MIN,
            ..shown
        }
        .copy_image()
        .is_none()
    );
    let image = shown.copy_image().unwrap();
    let mut pixels = [12; 4];
    assert!(!image.draw(image.bounds(), &mut pixels));
    assert!(!image.draw(
        Rect {
            left: 40,
            top: 0,
            right: 41,
            bottom: 1
        },
        &mut pixels
    ));
    assert_eq!(pixels, [12; 4]);
}
