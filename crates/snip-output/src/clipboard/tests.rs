use super::*;
use crate::encode::{premultiply, unpremultiply};

fn text_request(order: u64, reply: Reply) -> Request {
    Request {
        content: Payload::Direct(Content::Text(format!("item {order}"))),
        ticket: ClipTicket { sequence: 7, order },
        answer: reply,
        asked: Instant::now(),
        started_owner: false,
    }
}

#[test]
fn a_burst_needs_one_successful_wake_per_drain() {
    let limit = Duration::from_secs(5);
    let service = Mutex::new(Service::Idle);
    assert!(lock(&service).begin());
    let (resume, next) = mpsc::channel();
    let (done, drains) = mpsc::channel();
    let owner = Owner::start_with(limit, move |ready, inbox| {
        ready.send(Ok(7)).unwrap();
        for _ in 0..2 {
            next.recv_timeout(limit).unwrap();
            let mut orders = Vec::new();
            for r in inbox.try_iter() {
                r.serve(|_, ticket, _| {
                    orders.push(ticket.order);
                    Ok(())
                });
            }
            done.send(orders).unwrap();
        }
    });
    started(&service, owner, |_, _| panic!("nothing queued yet"));
    let posts = std::cell::Cell::new(0);
    let full = WinError::new("test: queue full", E_FAIL.0);
    let post = |hwnd, msg| {
        assert_eq!((hwnd, msg), (7, WM_SNIP_REQUEST));
        posts.set(posts.get() + 1);
        Ok(())
    };
    let (send, answers) = mpsc::channel();
    let submit = |i| {
        let tx = send.clone();
        text_request(
            i,
            Reply(Some(Box::new(move |result, _| {
                tx.send((i, result)).unwrap();
            }))),
        )
    };
    for i in 1..=12 {
        assert!(!enqueue_with(&service, submit(i), post));
    }
    resume.send(()).unwrap();
    assert_eq!(
        drains.recv_timeout(limit).unwrap(),
        (1..=12).collect::<Vec<_>>()
    );
    for i in 1..=12 {
        assert_eq!(answers.try_recv(), Ok((i, Ok(()))));
    }
    assert!(!enqueue_with(&service, submit(13), |_, _| Err(full)));
    let failed = answers.try_recv();
    assert!(!enqueue_with(&service, submit(14), post));
    resume.send(()).unwrap();
    assert_eq!(drains.recv_timeout(limit).unwrap(), [14]);
    assert_eq!(failed, Ok((13, Err(full.into()))));
    assert_eq!(answers.try_recv(), Ok((14, Ok(()))));
    assert_eq!(posts.get(), 2);
}

#[test]
fn exit_retries_a_refused_close_and_finishes_the_copy_even_during_startup() {
    for starting in [false, true] {
        let limit = Duration::from_secs(5);
        let service = Mutex::new(Service::Idle);
        let (answer, replies) = mpsc::channel();
        let reply = Reply(Some(Box::new(move |result, _| {
            let _ = answer.send(result);
        })));
        assert!(
            enqueue_with(&service, text_request(1, reply), post),
            "starting={starting}"
        );

        let (send, posted) = mpsc::channel();
        let mut owner = Some(Owner::start_with(limit, move |ready, inbox| {
            ready.send(Ok(7)).unwrap();
            assert_eq!(
                posted.recv_timeout(limit).unwrap(),
                WM_SNIP_REQUEST,
                "starting={starting}"
            );
            // Hold the queued copy until the close has been posted behind it.
            if posted.recv_timeout(limit) == Ok(WM_CLOSE) {
                for r in inbox.try_iter() {
                    r.serve(|_, _, _| Ok(()));
                }
            }
        }));
        let closes = Cell::new(0);
        let post = |hwnd, msg| {
            assert_eq!(hwnd, 7, "starting={starting}");
            if msg == WM_CLOSE {
                closes.set(closes.get() + 1);
                if closes.get() == 1 {
                    return Err(WinError::new("test: close not posted", E_FAIL.0));
                }
            }
            send.send(msg).unwrap();
            Ok(())
        };
        if !starting {
            started(&service, owner.take().unwrap(), post);
        }
        let flushed = flush_owner(|| {
            let closing = close_owner_with(&service, post);
            if let Some(owner) = owner.take() {
                started(&service, owner, post);
            }
            closing
        });
        assert_eq!(replies.try_recv(), Ok(Ok(())), "starting={starting}");
        assert_eq!(closes.get(), 2, "starting={starting}");
        assert!(flushed, "starting={starting}");
        assert!(
            matches!(*lock(&service), Service::Idle),
            "starting={starting}"
        );
    }
}

#[test]
fn bounded_flush_needs_a_finished_owner_and_honours_the_deadline() {
    let limit = Duration::from_secs(5);
    for starting in [false, true] {
        for release_now in [false, true] {
            let service = Mutex::new(Service::Idle);
            assert!(lock(&service).begin());
            let (release, gate) = mpsc::channel();
            let (send, posted) = mpsc::channel();
            let (exited, done) = mpsc::channel();
            let owner = Owner::start_with(limit, move |ready, _| {
                ready.send(Ok(7)).unwrap();
                assert_eq!(posted.recv_timeout(limit).unwrap(), WM_CLOSE);
                gate.recv_timeout(limit).unwrap();
                exited.send(()).unwrap();
            });
            let post = |hwnd, msg| {
                assert_eq!((hwnd, msg), (7, WM_CLOSE));
                send.send(msg).unwrap();
                Ok(())
            };
            if release_now {
                release.send(()).unwrap();
            }
            if starting {
                let close = close_owner_with(&service, post).unwrap();
                if release_now {
                    started(&service, owner, post);
                    assert!(close.within(limit));
                } else {
                    assert!(!close.within(Duration::ZERO));
                    release.send(()).unwrap();
                    started(&service, owner, post);
                }
            } else {
                started(&service, owner, post);
                let close = close_owner_with(&service, post).unwrap();
                if release_now {
                    assert!(close.within(limit));
                } else {
                    assert!(!close.within(Duration::ZERO));
                    release.send(()).unwrap();
                }
            }
            done.recv_timeout(limit).unwrap();
            assert!(matches!(*lock(&service), Service::Idle));
        }
    }
}

#[test]
fn copies_and_flush_during_startup_reach_the_owner_in_order() {
    let service = Mutex::new(Service::Idle);
    let (answer, replies) = mpsc::channel();
    for i in 1..=3 {
        let tx = answer.clone();
        let reply = Reply(Some(Box::new(move |result, timing| {
            tx.send((i, result, timing.started_owner)).unwrap();
        })));
        assert_eq!(enqueue_with(&service, text_request(i, reply), post), i == 1);
    }
    let Some(Closing::Starting(end)) = close_owner_with(&service, post) else {
        panic!("must flush queued copies before closing");
    };
    assert!(replies.try_recv().is_err());
    assert_eq!(end.try_recv(), Err(mpsc::TryRecvError::Empty));

    // A private channel stands in for window messages. No actual window,
    // clipboard or sequence number is needed.
    let (send, posted) = mpsc::channel();
    let limit = Duration::from_secs(5);
    let owner = Owner::start_with(limit, move |ready, inbox| {
        ready.send(Ok(7)).unwrap();
        assert_eq!(posted.recv_timeout(limit).unwrap(), WM_SNIP_REQUEST);
        for r in inbox.try_iter() {
            r.serve(|content, ticket, _| {
                assert!(
                    matches!(content, Content::Text(t) if t == format!("item {}", ticket.order))
                );
                if ticket.order == 2 {
                    Err(ClipError::Busy)
                } else {
                    Ok(())
                }
            });
        }
        assert_eq!(posted.recv_timeout(limit).unwrap(), WM_CLOSE);
    });
    started(&service, owner, |hwnd, msg| {
        assert_eq!(hwnd, 7);
        send.send(msg).unwrap();
        Ok(())
    });
    assert_eq!(end.try_recv(), Ok(CloseResult::Finished));
    assert_eq!(end.try_recv(), Err(mpsc::TryRecvError::Disconnected));
    assert_eq!(
        replies.try_iter().collect::<Vec<_>>(),
        [
            (1, Ok(()), true),
            (2, Err(ClipError::Busy), false),
            (3, Ok(()), false)
        ]
    );
    assert!(matches!(*lock(&service), Service::Idle));
}

#[test]
fn failed_preload_answers_queued_copies_unlocked_and_allows_retry() {
    let service = Arc::new(Mutex::new(Service::Idle));
    assert!(lock(&service).begin());
    let other = service.clone();
    let (answer, reply) = mpsc::channel();
    let notify = Reply(Some(Box::new(move |result, _| {
        assert!(
            other.try_lock().is_ok(),
            "an answer may ask for another copy"
        );
        answer.send(result).unwrap();
    })));
    assert!(!enqueue_with(&service, text_request(1, notify), post));
    let err = WinError::new("test: startup failed", E_FAIL.0);
    started(&service, Err(err), |_, _| panic!("no window"));
    assert_eq!(reply.try_recv(), Ok(Err(err.into())));
    assert_eq!(reply.try_recv(), Err(mpsc::TryRecvError::Disconnected));
    assert!(lock(&service).begin());
}

#[test]
fn a_reader_waiting_for_the_previous_png_can_release_the_clipboard_during_retry() {
    use windows::Win32::Foundation::E_ACCESSDENIED;
    use windows::Win32::UI::WindowsAndMessaging::{PM_REMOVE, PeekMessageW, SendNotifyMessageW};

    thread_local! {
        static RENDERED: Cell<Option<Arc<Vec<u8>>>> = const { Cell::new(None) };
    }
    unsafe extern "system" fn reader(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        if msg == WM_RENDERFORMAT {
            RENDERED.set(PENDING.take().map(PendingPng::bytes));
            return LRESULT(0);
        }
        // SAFETY: default handling of the original window arguments.
        unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
    }

    let class = snip_win::wide("snip_test_waiting_png");
    // SAFETY: private message-only class with a static procedure.
    let hwnd = unsafe { snip_win::create_window(&class, Some(reader), true) }.unwrap();
    let raw = hwnd.0 as isize;
    let previous = Arc::new(vec![42]);
    let (_, source) = picture_channel();
    PENDING.set(Some(PendingPng::start(
        PngSource::Later(source),
        ClipPng::made(previous.clone()),
    )));
    post(raw, WM_SNIP_REQUEST).unwrap();
    post(raw, WM_CLOSE).unwrap();
    // Queue a sent message before the first attempt without blocking the sender.
    std::thread::spawn(move || {
        // SAFETY: the test window outlives this thread and the message has no pointers.
        unsafe { SendNotifyMessageW(hwnd_of(raw), WM_RENDERFORMAT, WPARAM(0), LPARAM(0)) }.unwrap();
    })
    .join()
    .unwrap();
    let mut received = None;
    let result = retry::open(true, || {
        received = RENDERED.take();
        received
            .as_ref()
            .map(|_| ())
            .ok_or_else(|| E_ACCESSDENIED.into())
    });
    assert_eq!(result, Ok(1), "the reader is still waiting for its PNG");
    assert_eq!(received, Some(previous));
    assert!(PENDING.take().is_none());
    for posted in [WM_SNIP_REQUEST, WM_CLOSE] {
        let mut msg = MSG::default();
        // SAFETY: only the test window's queue and a live output buffer.
        assert!(unsafe { PeekMessageW(&mut msg, Some(hwnd), 0, 0, PM_REMOVE) }.as_bool());
        assert_eq!(msg.message, posted);
    }
    // SAFETY: the test created this window on this thread.
    unsafe { DestroyWindow(hwnd) }.unwrap();
}

/// A copy that comes late gives way to anything copied after it was asked for, and to
/// nothing else: this program's older copies and a paste of their PNG do not hold it up.
#[test]
fn a_late_copy_never_replaces_a_newer_one() {
    let (older, newer) = (ClipTicket::at_sequence(5), ClipTicket::at_sequence(5));
    // A later request alone is no reason to abandon preparation.
    assert!(!older.superseded_by(0));
    assert!(older.superseded_by(newer.order));
    assert!(!newer.superseded_by(older.order));
    let at = |sequence, t: ClipTicket| ClipTicket { sequence, ..t };
    // Another program's, or nobody's: unchanged since, or changed.
    assert!(at(5, older).may_replace(false, || 5, 0));
    assert!(!at(5, older).may_replace(false, || 6, 0));
    // If either sequence number is unknown, it does not rule out the copy.
    assert!(at(0, older).may_replace(false, || 6, 0));
    assert!(at(5, older).may_replace(false, || 0, 0));
    for (asked, now) in [(0, 7), (5, 0), (0, 0)] {
        assert!(
            !at(asked, older).may_replace(false, || now, newer.order),
            "older {asked}/{now}"
        );
        assert!(
            at(asked, newer).may_replace(false, || now, older.order),
            "newer {asked}/{now}"
        );
    }
    // This program's own, whatever the count says.
    assert!(at(5, newer).may_replace(true, || 9, older.order));
    assert!(!at(9, older).may_replace(true, || 9, newer.order));
    // Another program copied after both.
    assert!(!at(5, newer).may_replace(false, || 9, older.order));

    // A system query cannot change any of these decisions.
    let unused = || panic!("a copy asked for an irrelevant clipboard count");
    assert!(at(5, newer).may_replace(true, unused, older.order));
    assert!(at(0, newer).may_replace(false, unused, 0));
    assert!(!at(5, older).may_replace(false, unused, newer.order));
}

/// A copy given up is never placed later, when the file made for it may be gone; one
/// being placed as the wait ends still says how it went. Nothing here is a clipboard.
#[test]
fn a_copy_given_up_is_never_placed_later() {
    let (answer, answered) = mpsc::channel();
    let waiting = Arc::new(Mutex::new(Some(Content::Files(Vec::new()))));
    let request = |waiting: &Arc<_>, answer: Sender<_>| Request {
        content: Payload::Waiting(Arc::clone(waiting)),
        ticket: ClipTicket::at_sequence(7),
        answer: Reply(Some(Box::new(move |result, _| {
            let _ = answer.send(result);
        }))),
        asked: Instant::now(),
        started_owner: false,
    };
    let late = request(&waiting, answer);
    assert!(wait_for_reply(&waiting, || answered.recv_timeout(Duration::ZERO).ok()).is_err());
    late.serve(|_, _, _| panic!("placed after it was given up"));

    let (answer, answered) = mpsc::channel();
    let waiting = Arc::new(Mutex::new(Some(Content::Files(Vec::new()))));
    let slow = request(&waiting, answer);
    let (placing, begun) = mpsc::channel();
    let (release, gate) = mpsc::channel();
    let owner = std::thread::spawn(move || {
        slow.serve(|_, _, _| {
            placing.send(()).unwrap();
            gate.recv().unwrap();
            Ok(())
        });
    });
    begun.recv().unwrap();
    // Keep placement in progress until the caller grants the second wait.
    let mut waits = 0;
    let waited = wait_for_reply(&waiting, || {
        waits += 1;
        if waits == 1 {
            return answered.recv_timeout(Duration::ZERO).ok();
        }
        release.send(()).unwrap();
        answered.recv_timeout(Duration::from_secs(5)).ok()
    });
    assert_eq!(waits, 2);
    assert_eq!(waited, Ok(()));
    assert!(owner.join().is_ok());

    let (answer, answered) = mpsc::channel();
    let waiting = Arc::new(Mutex::new(Some(Content::Files(Vec::new()))));
    let stuck = request(&waiting, answer);
    let (placing, begun) = mpsc::channel();
    let (release, gate) = mpsc::channel::<()>();
    let owner = std::thread::spawn(move || {
        stuck.serve(|_, _, _| {
            let _ = placing.send(());
            let _ = gate.recv();
            Ok(())
        });
    });
    assert!(begun.recv().is_ok());
    let waited = wait_for_reply(&waiting, || {
        answered.recv_timeout(Duration::from_millis(5)).ok()
    });
    assert_eq!(waited, Err(ClipError::Unknown), "it may still come");
    drop(release);
    assert!(owner.join().is_ok());
}

/// A BITMAPINFOHEADER of `w` by `height` (negative: top-down) at `bits` per pixel,
/// BI_RGB, then `pixels`.
fn dib(w: i32, height: i32, bits: u32, pixels: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    for field in [
        40u32,
        w as u32,
        height as u32,
        1 | (bits << 16),
        BI_RGB,
        0,
        0,
        0,
        0,
        0,
    ] {
        out.extend_from_slice(&field.to_le_bytes());
    }
    out.extend_from_slice(pixels);
    out
}

#[test]
fn a_pasted_picture_is_read_from_a_dib_of_24_or_32_bits() {
    // 2 x 2, bottom-up: the last row in the block is the top one. 24-bit rows are
    // padded to 8 bytes.
    let rows24 = [[10, 20, 30, 40, 50, 60, 0, 0], [1, 2, 3, 4, 5, 6, 0, 0]].concat();
    let b = decode_dib(&dib(2, 2, 24, &rows24)).unwrap();
    assert_eq!(b.size, Size { w: 2, h: 2 });
    assert_eq!(
        b.bgra,
        [1, 2, 3, 255, 4, 5, 6, 255, 10, 20, 30, 255, 40, 50, 60, 255]
    );
    // 32-bit, top-down, alpha bytes all 0: opaque.
    let rows32 = [1, 2, 3, 0, 4, 5, 6, 0];
    let b = decode_dib(&dib(2, -1, 32, &rows32)).unwrap();
    assert_eq!(b.bgra, [1, 2, 3, 255, 4, 5, 6, 255]);

    // A whole zero-alpha row is transparent when another row uses alpha.
    for w in [1, 513] {
        let mut rows = [200, 100, 50, 0].repeat(w * 2);
        *rows.last_mut().unwrap() = 128;
        for height in [-2, 2] {
            let b = decode_dib(&dib(w as i32, height, 32, &rows)).unwrap();
            let mut expected = vec![0; rows.len()];
            let end = if height < 0 { rows.len() } else { w * 4 };
            expected[end - 4..end].copy_from_slice(&[100, 50, 25, 128]);
            assert_eq!(b.bgra, expected, "width {w}, height {height}");
        }
    }
}

#[test]
fn a_pasted_picture_prefers_the_png_and_skips_what_is_no_picture() {
    let mut png_pic = Bitmap::new(Size { w: 3, h: 1 });
    png_pic.bgra.fill(255);
    let png = crate::encode::encode_png(&png_pic);
    let dib32 = dib(1, 1, 32, &[9, 9, 9, 255]);
    let (from_png, _) =
        read_picture(|| Ok(Some(png)), || Ok(None), || Ok(Some(dib32.clone()))).unwrap();
    assert_eq!(from_png.size, Size { w: 3, h: 1 });
    // Text or garbage in a picture's place: the next form, else nothing.
    let (from_dib, _) = read_picture(
        || Ok(Some(b"not a png".to_vec())),
        || Ok(None),
        || Ok(Some(dib32)),
    )
    .unwrap();
    assert_eq!(from_dib.size, Size { w: 1, h: 1 });
    assert!(read_picture(|| Ok(None), || Ok(Some(vec![0; 12])), || Ok(None)).is_err());
    assert!(read_picture::<&[u8]>(|| Ok(None), || Ok(None), || Ok(None)).is_err());
}

/// Reference pixels for [`DibBlock::of`], applying `unpremultiply` to every pixel
/// in bottom-up row order. The header is not under test.
fn dibv5_reference(b: &Bitmap) -> Vec<u8> {
    let mut out = dibv5(b);
    out[V5_HEADER..].fill(0xEE);
    let stride = b.size.w as usize * 4;
    for (dst, src) in out[V5_HEADER..]
        .chunks_exact_mut(stride)
        .zip(b.bgra.chunks_exact(stride).rev())
    {
        for (d, s) in dst
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(src.as_chunks::<4>().0)
        {
            *d = unpremultiply(*s);
        }
    }
    out
}

fn dibv5(b: &Bitmap) -> Vec<u8> {
    DibBlock::of(b).unwrap().bytes().to_vec()
}

/// A screenshot-like picture: flat panels, rows of glyph-like strokes and a noisy
/// photo area, opaque.
#[cfg(feature = "manual-benches")]
fn busy(w: u32, h: u32) -> Bitmap {
    let mut b = Bitmap::new(Size { w, h });
    let mut seed = 0x2545_f491_u32;
    for y in 0..h {
        for x in 0..w {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            let panel = ((x / 640) * 37 + (y / 360) * 91) as u8;
            let px = if (x % 1280) > 900 && (y % 1080) > 700 {
                // A photo: noise round a gradient.
                let n = (seed & 31) as u8;
                [
                    (x as u8).wrapping_add(n),
                    (y as u8).wrapping_add(n),
                    n.wrapping_mul(3),
                    255,
                ]
            } else if (y % 24) < 14 && (x % 9) < 2 && ((x / 9 + y / 24) % 7) != 0 {
                // Text: dark strokes on the panel.
                [20, 20, 24, 255]
            } else {
                [panel, panel.wrapping_add(40), panel.wrapping_add(80), 255]
            };
            let at = ((y * w + x) * 4) as usize;
            b.bgra[at..at + 4].copy_from_slice(&px);
        }
    }
    b
}

/// Timings and sizes of a copy's formats (CF_DIBV5, the delayed PNG) and a save's
/// encodes (PNG, JPEG) at 4K and 3840 x 30,000: run by hand, provisional.
#[cfg(feature = "manual-benches")]
#[test]
#[ignore = "measure: times encoding for Copy and Save. Run `cargo test -p snip-output --features manual-benches --lib clipboard::tests::measure_copy_and_save_encodes -- --ignored --exact --nocapture`"]
fn measure_copy_and_save_encodes() {
    let mut cut = busy(3840, 2160);
    cut.bgra[..4].fill(0);
    for (label, b) in [
        ("4k", busy(3840, 2160)),
        ("4k_rgba", cut),
        ("tall", busy(3840, 30_000)),
    ] {
        for round in 0..3 {
            let ms = |t: std::time::Instant| t.elapsed().as_secs_f64() * 1000.0;
            let t = std::time::Instant::now();
            let dib = DibBlock::of(&b).unwrap();
            let dib_ms = ms(t);
            drop(dib);
            let t = std::time::Instant::now();
            let png = encode_png_fast(&b, || false).unwrap();
            let copy_png_ms = ms(t);
            let t = std::time::Instant::now();
            let saved = crate::save::encode_for_file(&b, snip_settings::ImageFormat::Png);
            let save_png_ms = ms(t);
            let t = std::time::Instant::now();
            let jpg = crate::save::encode_for_file(&b, snip_settings::ImageFormat::Jpg);
            let save_jpg_ms = ms(t);
            eprintln!(
                "MEASURE encode {label} round={round} dib_ms={dib_ms:.1} copy_png_ms={copy_png_ms:.1} \
                 save_png_ms={save_png_ms:.1} save_jpg_ms={save_jpg_ms:.1} copy_png_mb={:.2} \
                 save_png_mb={:.2} save_jpg_mb={:.2}",
                png.len() as f64 / 1e6,
                saved.len() as f64 / 1e6,
                jpg.len() as f64 / 1e6
            );
        }
    }
}

fn edited_rows(w: u32, h: u32, opaque: bool) -> Arc<EditedPicture> {
    use snip_geometry::Rect;
    let mut base = crate::encode::tests::pattern(w + 9, h + 13);
    let crop = Rect {
        left: 3,
        top: 5,
        right: 3 + w as i32,
        bottom: 5 + h as i32,
    };
    let mut bands = Vec::new();
    for top in [crop.top, crop.top + 61, crop.bottom - 5] {
        let area = Rect {
            top,
            bottom: top + 5,
            ..crop
        };
        let mut rows = crate::encode::tests::pattern(w, 5);
        if opaque {
            for pixel in rows.bgra.as_chunks_mut::<4>().0 {
                pixel[3] = 255;
            }
        }
        bands.push((area, rows));
    }
    if opaque {
        for pixel in base.bgra.as_chunks_mut::<4>().0 {
            pixel[3] = 255;
        }
    }
    Arc::new(EditedPicture::new(Arc::new(base), crop, bands).unwrap())
}

#[test]
fn a_cropped_dib_and_its_delayed_png_match_the_finished_picture() {
    for (w, h) in [(31, 77), (643, 417), (67, 16_415)] {
        for opaque in [false, true] {
            let rows = edited_rows(w, h, opaque);
            let full = rows.bitmap().unwrap();
            let expected = dibv5_reference(&full);
            for worker in [None, png_worker()] {
                let (mut block, source) = Dib::Rows(Arc::clone(&rows)).prepare().unwrap();
                assert_eq!(block.bytes(), expected.as_slice());
                let shared = ClipPng::default();
                let pending = PendingPng::encode(source, shared.clone(), worker);
                let png = pending.bytes();
                assert_eq!(Arc::strong_count(&rows), 1);
                assert!(Arc::ptr_eq(&shared.get().unwrap(), &png));
                let expected = if worker.is_some() {
                    encode_png_fast_atomic(&full, &AtomicBool::new(false))
                } else {
                    encode_png_fast(&full, || false)
                };
                assert_eq!(png.as_slice(), expected.unwrap().as_slice());
            }
        }
    }
}

#[test]
fn the_dibv5_is_the_same_as_unpremultiplying_every_pixel() {
    let (w, h) = (37u32, 9u32);
    let mut opaque = Bitmap::new(Size { w, h });
    for (i, px) in opaque.bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        *px = [(i * 7) as u8, (i * 13) as u8, (i * 29) as u8, 255];
    }
    // Opaque rows, rows with one partly transparent or transparent pixel, a row with
    // colours above alpha (invalid input, capped).
    let mut partly = opaque.clone();
    let mut set = |x: u32, y: u32, px: [u8; 4]| {
        let at = ((y * w + x) * 4) as usize;
        partly.bgra[at..at + 4].copy_from_slice(&px);
    };
    set(0, 1, [10, 20, 30, 128]);
    set(36, 2, [0, 0, 0, 0]);
    set(18, 4, [200, 3, 90, 51]);
    for x in 0..w {
        set(x, 7, [250, 128, 3, 100 + x as u8]);
        // A transparent row that kept its colours (invalid input, zeroed), and a row
        // whose pairs of pixels mix opaque, transparent and partly transparent ones.
        set(x, 3, [9, 8, 7, 0]);
        set(
            x,
            5,
            [
                [1, 2, 3, 255],
                [4, 5, 6, 0],
                [0, 0, 0, 0],
                [7, 60, 9, 77],
                [5, 5, 5, 255],
            ][x as usize % 5],
        );
    }
    for b in [&opaque, &partly] {
        assert_eq!(dibv5(b), dibv5_reference(b));
    }
    // Over `SPLIT_MIN`: written in bands by several threads, the same bytes.
    let mut large = crate::encode::tests::pattern(700, 400);
    large.bgra[4 * 700 * 399..4 * 700 * 399 + 4].copy_from_slice(&[10, 20, 30, 128]);
    assert!(large.bgra.len() >= SPLIT_MIN);
    assert!(dibv5(&large) == dibv5_reference(&large));
}

#[test]
fn a_replaced_png_tells_its_encoder_to_stop() {
    let b = Arc::new(crate::encode::tests::pattern(16, 16));
    let older = PendingPng::start(PngSource::Ready(Arc::clone(&b)), ClipPng::default());
    let stop = Arc::clone(&older.stop);
    // As `place` does for a newer copy (and WM_DESTROYCLIPBOARD for an emptied clipboard).
    let slot = Cell::new(Some(older));
    let pin = Arc::new(crate::encode_png(&b));
    let held = Arc::downgrade(&pin);
    slot.set(Some(PendingPng::start(
        PngSource::Ready(Arc::clone(&b)),
        ClipPng::made(pin),
    )));
    assert!(stop.load(Ordering::Relaxed), "the older encode goes on");
    assert_eq!(held.strong_count(), 1);
    slot.set(Some(PendingPng::start(
        PngSource::Ready(Arc::clone(&b)),
        ClipPng::default(),
    )));
    assert_eq!(held.strong_count(), 0, "superseded pin still held");
    let newer = slot.take().unwrap();
    assert!(!newer.stop.load(Ordering::Relaxed));
    assert_eq!(decode_png(&newer.bytes()).as_ref(), Some(&*b));
}

#[test]
fn a_picture_that_never_comes_wakes_the_copy_waiting_for_it() {
    let (sender, receiver) = picture_channel();
    let (state, arrived) = &*receiver.0;
    // Held until this thread waits, so the sender can't go before anyone listens.
    let waiting = lock(state);
    std::thread::scope(|s| {
        s.spawn(move || drop(sender));
        let (state, wait) = arrived
            .wait_timeout(waiting, Duration::from_secs(20))
            .unwrap();
        assert!(!wait.timed_out(), "the copy waits for its whole time");
        drop(state);
    });
    assert!(receiver.is_closed(), "the copy goes back to waiting");
}

/// A block whose rows were written straight (bottom-up, as a read back writes them) is
/// the CF_DIBV5 a copy of the picture makes; its PNG waits for the picture to come.
#[test]
fn a_block_written_from_rows_matches_the_picture_and_its_png_waits_for_it() {
    let b = crate::encode::tests::pattern(23, 7);
    let mut opaque = b.clone();
    for px in opaque.bgra.as_chunks_mut::<4>().0 {
        px[3] = 255;
    }
    let mut block = DibBlock::new(opaque.size).unwrap();
    let stride = opaque.size.w as usize * 4;
    for (dst, src) in block
        .pixels_mut()
        .chunks_exact_mut(stride)
        .zip(opaque.bgra.chunks_exact(stride).rev())
    {
        dst.copy_from_slice(src);
    }
    assert_eq!(block.bytes(), dibv5(&opaque).as_slice());

    let (tx, rx) = picture_channel();
    let shared = ClipPng::default();
    let pending = PendingPng::start(PngSource::Later(rx), shared.clone());
    tx.send(Arc::new(opaque.clone()));
    assert_eq!(decode_png(&pending.bytes()).as_ref(), Some(&opaque));
    assert!(shared.get().is_some());
    // The picture never comes: no PNG, and nothing waits for ever.
    let (tx, rx) = picture_channel();
    let pending = PendingPng::start(PngSource::Later(rx), ClipPng::default());
    drop(tx);
    assert!(pending.bytes().is_empty());
    // Its sender is kept but never sends (the UI thread is stuck at the session's end):
    // the wait gives up instead of holding the clipboard open for ever.
    let (tx, rx) = picture_channel();
    let pending = PendingPng::start(PngSource::Later(rx), ClipPng::default());
    assert!(pending.bytes().is_empty());
    drop(tx);
}

#[test]
fn file_paste_needs_a_complete_list_beyond_the_header() {
    let paths = [PathBuf::from(r"C:\α\📷.png"), PathBuf::from(r"D:\two.jpg")];
    for count in [1, 2] {
        let names = &paths[..count];
        let mut list = drop_files_block(names);
        assert_eq!(parse_drop_files(&list).as_deref(), Some(names));
        // Ending after the first name of a pair must not turn it into a single file.
        for end in 0..list.len() {
            assert!(parse_drop_files(&list[..end]).is_none(), "cut at {end}");
        }
        // Offsets are in bytes and GlobalSize can include trailing padding.
        list.splice(20..20, [1; 8]);
        list[..4].copy_from_slice(&28u32.to_le_bytes());
        list.extend_from_slice(&[42, 0, 7]);
        assert_eq!(parse_drop_files(&list).as_deref(), Some(names));
        // The point and flags in the header cannot be part of a name.
        list[4..8].copy_from_slice(&42u32.to_le_bytes());
        list[..4].copy_from_slice(&4u32.to_le_bytes());
        assert!(parse_drop_files(&list).is_none());
    }
}

#[test]
fn paste_refuses_a_new_copy_before_reading_any_format() {
    let image = || Ok((Bitmap::new(Size { w: 1, h: 1 }), "png"));
    let file = || Ok(Some(vec![PathBuf::from("new.png")]));
    let empty = || Err(PasteFailure::Empty);
    assert_eq!(
        requested_paste(1, 2, image, file).err(),
        Some(PasteFailure::Changed)
    );
    assert_eq!(
        requested_paste(1, 2, empty, file).err(),
        Some(PasteFailure::Changed)
    );
    assert!(matches!(
        requested_paste(1, 1, empty, file),
        Ok(Pasted::File(_))
    ));
    assert_eq!(
        requested_paste(0, 0, image, file).err(),
        Some(PasteFailure::Read)
    );
}

/// A valid 8-bit grey PNG of `w` by `h` black pixels, a few hundred kilobytes long
/// however large it claims to be: its pixel data, all zeros, as one fixed-Huffman
/// deflate block of a literal 0 and back-references of 258 bytes.
fn zero_png(w: u32, h: u32) -> Vec<u8> {
    fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], body: &[u8]) {
        out.extend_from_slice(&u32::try_from(body.len()).unwrap().to_be_bytes());
        let mut crc = flate2::Crc::new();
        crc.update(kind);
        crc.update(body);
        out.extend_from_slice(kind);
        out.extend_from_slice(body);
        out.extend_from_slice(&crc.sum().to_be_bytes());
    }
    struct Bits(Vec<u8>, u8);
    impl Bits {
        /// `n` bits of `v`, least significant first.
        fn put(&mut self, v: u32, n: u8) {
            for i in 0..n {
                if self.1 == 0 {
                    self.0.push(0);
                }
                let last = self.0.len() - 1;
                self.0[last] |= u8::from((v >> i) & 1 == 1) << self.1;
                self.1 = (self.1 + 1) % 8;
            }
        }
        /// A Huffman code of `n` bits, most significant first.
        fn code(&mut self, v: u32, n: u8) {
            for i in (0..n).rev() {
                self.put((v >> i) & 1, 1);
            }
        }
    }
    let total = u64::from(h) * (u64::from(w) + 1);
    let mut z = Bits(vec![0x78, 0x01], 0);
    z.put(1, 1); // the final block
    z.put(1, 2); // fixed Huffman codes
    z.code(0b0011_0000, 8); // literal 0
    let mut left = total - 1;
    while left >= 258 {
        z.code(0b1100_0101, 8); // length 258
        z.code(0, 5); // distance 1
        left -= 258;
    }
    for _ in 0..left {
        z.code(0b0011_0000, 8);
    }
    z.code(0, 7); // end of block
    let mut data = z.0;
    // Adler-32 of `total` zeros: a stays 1, b grows by 1 a byte.
    let b = u32::try_from(total % 65_521).unwrap();
    data.extend_from_slice(&((b << 16) | 1).to_be_bytes());
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&w.to_be_bytes());
    ihdr.extend_from_slice(&h.to_be_bytes());
    ihdr.extend_from_slice(&[8, 0, 0, 0, 0]);
    chunk(&mut out, b"IHDR", &ihdr);
    chunk(&mut out, b"IDAT", &data);
    chunk(&mut out, b"IEND", &[]);
    out
}

/// A small PNG that decodes to a picture far larger than any of Facet's own is refused
/// from its header, before anything is allocated for it; pictures as large as Facet's
/// own tallest still paste.
#[test]
fn a_small_png_claiming_a_huge_picture_is_not_pasted() {
    let small = zero_png(64, 48);
    let (b, format) = read_picture(|| Ok(Some(small)), || Ok(None), || Ok(None)).unwrap();
    assert_eq!((b.size.w, b.size.h, format), (64, 48, "png"));
    let huge = zero_png(16_384, 16_384);
    assert!(huge.len() < 2 << 20, "{} bytes", huge.len());
    assert_eq!(
        read_picture(|| Ok(Some(huge)), || Ok(None), || Ok(None)).err(),
        Some(PasteFailure::Invalid)
    );
    assert!(pastable(3_840, 30_000) && pastable(5_120, 30_000));
    assert!(!pastable(16_384, 16_384) && !pastable(7_680, 30_000));
}

/// Windows makes a CF_DIBV5 from a CF_DIB with BI_BITFIELDS by widening the header and
/// copying the rest as it is: the DIB's three colour masks stay between the 124-byte
/// header (which holds them too) and the pixels.
#[test]
fn a_dibv5_with_its_masks_after_the_header_too_is_read_past_them() {
    let mut header = [0u32; V5_HEADER / 4];
    header[..4].copy_from_slice(&[V5_HEADER as u32, 2, (-1i32) as u32, 1 | (32 << 16)]);
    header[4] = BI_BITFIELDS;
    header[5] = 8;
    header[10..13].copy_from_slice(&[RED_MASK, GREEN_MASK, BLUE_MASK]);
    let mut b: Vec<u8> = header.iter().flat_map(|f| f.to_le_bytes()).collect();
    for mask in [RED_MASK, GREEN_MASK, BLUE_MASK] {
        b.extend_from_slice(&mask.to_le_bytes());
    }
    b.extend_from_slice(&[1, 2, 3, 0, 4, 5, 6, 0]);
    let read = decode_dib(&b).unwrap();
    assert_eq!(read.size, Size { w: 2, h: 1 });
    assert_eq!(read.bgra, [1, 2, 3, 255, 4, 5, 6, 255]);
}

#[test]
fn large_dibs_decode_each_pixel_in_both_orientations_with_or_without_alpha() {
    let (w, h) = (700usize, 400usize);
    let corpus = crate::encode::tests::alpha_corpus();
    let raw: Vec<u8> = corpus.iter().copied().cycle().take(w * h * 4).collect();
    let mut opaque = raw.clone();
    for px in opaque.as_chunks_mut::<4>().0 {
        px[3] = 0;
    }
    let row24 = w * 3;
    let stride24 = (row24 + 3) & !3;
    let mut raw24 = vec![0u8; stride24 * h];
    for (i, b) in raw24.iter_mut().enumerate() {
        *b = (i.wrapping_mul(31) ^ (i >> 4)) as u8;
    }
    for height in [-(h as i32), h as i32] {
        for (bits, pixels, alpha) in [(24, &raw24, false), (32, &raw, true), (32, &opaque, false)] {
            let case = format!("{bits} bpp height={height} alpha={alpha}");
            let got = decode_dib(&dib(w as i32, height, bits, pixels))
                .unwrap_or_else(|| panic!("{case}"));
            assert_eq!(
                got.size,
                Size {
                    w: w as u32,
                    h: h as u32
                },
                "{case}"
            );
            let channels = (bits / 8) as usize;
            let stride = if bits == 24 { stride24 } else { w * 4 };
            for y in 0..h {
                let from = if height < 0 { y } else { h - 1 - y };
                for x in 0..w {
                    let i = from * stride + x * channels;
                    let [b, g, r] = pixels[i..i + 3].try_into().unwrap();
                    let want = if alpha {
                        premultiply([b, g, r, pixels[i + 3]])
                    } else {
                        [b, g, r, 255]
                    };
                    let d = (y * w + x) * 4;
                    assert_eq!(got.bgra[d..d + 4], want, "{case} ({x},{y})");
                }
            }
        }
    }
}

/// Each SIMD level of each DIB row converter, called directly (so a PC without AVX2 or
/// SSSE3 runs code these tests have run too), gives what the per-pixel definition gives.
#[test]
fn every_simd_level_of_every_dib_row_converter_matches_the_per_pixel_definition() {
    use crate::encode::tests::{alpha_corpus, check_rows};
    let corpus = alpha_corpus();
    let opaque = |[b, g, r, _]: [u8; 4]| [b, g, r, 255];
    check_rows(
        "straight scalar",
        &corpus,
        &copy_row_straight_scalar,
        &unpremultiply,
    );
    check_rows("straight", &corpus, &copy_row_straight, &unpremultiply);
    check_rows("opaque scalar", &corpus, &copy_row_opaque_scalar, &opaque);
    check_rows("opaque", &corpus, &copy_row_opaque, &opaque);
    check_rows(
        "premul scalar",
        &corpus,
        &copy_row_premultiplied_scalar,
        &premultiply,
    );
    check_rows("premul", &corpus, &copy_row_premultiplied, &premultiply);
    #[cfg(target_arch = "x86_64")]
    {
        use crate::encode;
        // SAFETY: SSE2 is part of x86_64.
        let f = |s: &[u8], d: &mut [u8]| unsafe { copy_row_opaque_sse2(s, d) };
        check_rows("opaque sse2", &corpus, &f, &opaque);
        if std::arch::is_x86_feature_detected!("ssse3") {
            // SAFETY: SSSE3 is there (checked above).
            let f = |s: &[u8], d: &mut [u8]| unsafe { encode::straight_ssse3::<false>(s, d) };
            check_rows("straight ssse3", &corpus, &f, &unpremultiply);
            // SAFETY: as above.
            let f = |s: &[u8], d: &mut [u8]| unsafe {
                encode::premultiply_ssse3::<false>(s.as_ptr(), d.as_mut_ptr(), s.len().min(d.len()))
            };
            check_rows("premul ssse3", &corpus, &f, &premultiply);
        }
        if std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: AVX2 is there (checked above).
            let f = |s: &[u8], d: &mut [u8]| unsafe { encode::straight_avx2::<false>(s, d) };
            check_rows("straight avx2", &corpus, &f, &unpremultiply);
            // SAFETY: as above.
            let f = |s: &[u8], d: &mut [u8]| unsafe { copy_row_opaque_avx2(s, d) };
            check_rows("opaque avx2", &corpus, &f, &opaque);
            // SAFETY: as above.
            let f = |s: &[u8], d: &mut [u8]| unsafe {
                encode::premultiply_avx2::<false>(s.as_ptr(), d.as_mut_ptr(), s.len().min(d.len()))
            };
            check_rows("premul avx2", &corpus, &f, &premultiply);
        }
    }

    // 24-bit rows: 3 bytes in, 4 out.
    type Row = fn(&[u8], &mut [u8]);
    let mut levels: Vec<(&str, Row)> = vec![
        ("scalar", bgr_to_bgra_opaque_scalar),
        ("dispatch", bgr_to_bgra_opaque),
    ];
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("ssse3") {
        fn bgr_ssse3(s: &[u8], d: &mut [u8]) {
            // SAFETY: the caller checked for SSSE3.
            unsafe { bgr_to_bgra_opaque_ssse3(s, d) }
        }
        levels.push(("ssse3", bgr_ssse3));
    }
    for (name, f) in levels {
        for (start, len) in (0..=70).map(|l| (l * 13, l)).chain([(0, corpus.len() / 3)]) {
            // A row as the DIB has it: exactly `3 len` bytes, nothing after them.
            let src = &corpus[start * 3..(start + len) * 3];
            let mut got = vec![0xA5; len * 4];
            f(src, &mut got);
            let want: Vec<u8> = src
                .as_chunks::<3>()
                .0
                .iter()
                .flat_map(|&[b, g, r]| [b, g, r, 255])
                .collect();
            assert_eq!(got, want, "bgr to bgra {name}: len {len}");
        }
    }
}
