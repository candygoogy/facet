//! The clipboard round trip. These tests take over the clipboard of the desktop they run on.

use std::sync::Arc;
use std::time::{Duration, Instant};

use snip_geometry::{Bitmap, Size};
use snip_output::{
    ClipError, ClipTicket, copy_files_asked, copy_image, copy_image_timed, flush_clipboard,
    read_files, read_image,
};
use windows::Win32::System::DataExchange::{CloseClipboard, OpenClipboard};

/// A 400x300 picture in valid premultiplied BGRA: opaque bands, a transparent block and a
/// half-transparent block.
fn pattern() -> Bitmap {
    let size = Size { w: 400, h: 300 };
    let mut b = Bitmap::new(size);
    for y in 0..size.h {
        for x in 0..size.w {
            let px: [u8; 4] = if x < 50 && y < 50 {
                [0, 0, 0, 0]
            } else if x >= 350 && y >= 250 {
                let a = 128u8;
                [(x % a as u32) as u8, (y % a as u32) as u8, 64, a]
            } else {
                [(x % 256) as u8, (y % 256) as u8, ((x + y) % 256) as u8, 255]
            };
            let at = ((y * size.w + x) * 4) as usize;
            b.bgra[at..at + 4].copy_from_slice(&px);
        }
    }
    b
}

#[test]
#[ignore = "desktop: replaces the clipboard contents. When the user is away, run `cargo test -p snip-output --test all clipboard::copy_then_read_is_identical -- --ignored --exact`"]
fn copy_then_read_is_identical() {
    let picture = pattern();
    copy_image(Arc::new(picture.clone())).unwrap();
    // `read_image` reads both the bitmap and the delayed PNG and returns `None` if they differ.
    assert_eq!(read_image(), Some(picture.clone()));
    // After the owner thread ends, the delayed PNG has been rendered and both forms remain.
    flush_clipboard();
    assert_eq!(read_image(), Some(picture));
}

#[test]
#[ignore = "desktop: replaces the clipboard contents. When the user is away, run `cargo test -p snip-output --test all clipboard::busy_clipboard_reports_busy -- --ignored --exact`"]
fn busy_clipboard_reports_busy() {
    let (opened_tx, opened_rx) = std::sync::mpsc::channel();
    let holder = std::thread::spawn(move || {
        // SAFETY: opened and closed on this thread; no window is involved.
        let opened = unsafe { OpenClipboard(None) }.is_ok();
        opened_tx.send(opened).unwrap();
        std::thread::sleep(Duration::from_millis(300));
        if opened {
            // SAFETY: this thread opened the clipboard above.
            unsafe { CloseClipboard() }.unwrap();
        }
    });
    assert!(
        opened_rx.recv().unwrap(),
        "the test could not open the clipboard"
    );
    let start = Instant::now();
    let result = copy_image(Arc::new(pattern()));
    let took = start.elapsed();
    assert_eq!(result, Err(ClipError::Busy));
    assert!(
        took >= Duration::from_millis(80) && took < Duration::from_millis(250),
        "gave up after {took:?}"
    );
    holder.join().unwrap();
}

#[test]
#[ignore = "desktop: replaces the clipboard contents. When the user is away, run `cargo test -p snip-output --test all clipboard::copy_without_waiting_answers_once_placed -- --ignored --exact`"]
fn copy_without_waiting_answers_once_placed() {
    let picture = pattern();
    let (tx, rx) = std::sync::mpsc::channel();
    copy_image_timed(
        Arc::new(picture.clone()),
        ClipTicket::now(),
        move |result, _| {
            tx.send(result).unwrap();
        },
    );
    let answer = rx.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(answer, Ok(()));
    assert!(rx.try_recv().is_err(), "answered twice");
    assert_eq!(read_image(), Some(picture));
    flush_clipboard();
}

#[test]
#[ignore = "desktop: replaces the clipboard contents. When the user is away, run `cargo test -p snip-output --test all clipboard::copy_files_puts_one_path -- --ignored --exact`"]
fn copy_files_puts_one_path() {
    let path = std::path::PathBuf::from(r"C:\Users\u\Videos\clip test.mp4");
    copy_files_asked(std::slice::from_ref(&path), ClipTicket::now()).unwrap();
    let (paths, effect) = read_files().unwrap();
    assert_eq!(paths, [path]);
    // DROPEFFECT_COPY
    assert_eq!(effect, Some(1));
}
