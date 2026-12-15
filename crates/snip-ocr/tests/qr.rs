//! QR reading on codes drawn by `qrcodegen` into the picture, so no picture files are kept.

// Test helpers outside `#[test]` functions unwrap too.
#![allow(clippy::unwrap_used)]

use std::sync::mpsc;
use std::time::{Duration, Instant};

use qrcodegen::{QrCode, QrCodeEcc};
use snip_geometry::{Bitmap, Rect, Size};
use snip_ocr::{Done, Job, QrHit, read_qr, submit};

const WHITE: [u8; 4] = [255; 4];
const BLACK: [u8; 4] = [0, 0, 0, 255];

/// A picture of `w`×`h` in one colour.
fn canvas(w: u32, h: u32, bgra: [u8; 4]) -> Bitmap {
    Bitmap {
        size: Size { w, h },
        bgra: bgra.repeat(w as usize * h as usize),
    }
}

/// Draws a code for `text` with its top-left module at `left`, `top`, `module` pixels a
/// module, dark modules in `dark`. The caller leaves the quiet zone around it. Returns the
/// code's rectangle, quiet zone excluded.
fn draw(b: &mut Bitmap, text: &str, left: i32, top: i32, module: i32, dark: [u8; 4]) -> Rect {
    let code = QrCode::encode_text(text, QrCodeEcc::Medium).unwrap();
    let n = code.size();
    for y in 0..n * module {
        for x in 0..n * module {
            if code.get_module(x / module, y / module) {
                let i = ((top + y) as usize * b.size.w as usize + (left + x) as usize) * 4;
                b.bgra[i..i + 4].copy_from_slice(&dark);
            }
        }
    }
    Rect {
        left,
        top,
        right: left + n * module,
        bottom: top + n * module,
    }
}

/// True when `hit` lies around `code`, within two modules of each edge.
fn around(hit: &QrHit, code: Rect, module: i32) -> bool {
    let near = |a: i32, b: i32| (a - b).abs() <= 2 * module;
    near(hit.rect.left, code.left)
        && near(hit.rect.top, code.top)
        && near(hit.rect.right, code.right)
        && near(hit.rect.bottom, code.bottom)
}

/// One code for `text` on a white picture, 4-pixel modules.
fn one_code(text: &str) -> (Bitmap, Rect) {
    let mut b = canvas(400, 300, WHITE);
    let rect = draw(&mut b, text, 60, 40, 4, BLACK);
    (b, rect)
}

#[test]
fn reads_a_web_link() {
    let (b, code) = one_code("https://example.com/path?q=1");
    let hits = read_qr(&b);
    assert_eq!(hits.len(), 1, "{hits:?}");
    assert_eq!(hits[0].text, "https://example.com/path?q=1");
    assert!(around(&hits[0], code, 4), "{:?} vs {code:?}", hits[0].rect);
}

#[test]
fn reads_two_codes() {
    let mut b = canvas(800, 300, WHITE);
    let first = draw(&mut b, "https://example.com/one", 60, 40, 4, BLACK);
    let second = draw(&mut b, "tel:+390905550142", 460, 60, 4, BLACK);
    let mut hits = read_qr(&b);
    hits.sort_by_key(|h| h.rect.left);
    assert_eq!(hits.len(), 2, "{hits:?}");
    assert_eq!(hits[0].text, "https://example.com/one");
    assert_eq!(hits[1].text, "tel:+390905550142");
    assert!(
        around(&hits[0], first, 4),
        "{:?} vs {first:?}",
        hits[0].rect
    );
    assert!(
        around(&hits[1], second, 4),
        "{:?} vs {second:?}",
        hits[1].rect
    );
}

#[test]
fn reads_an_inverted_code() {
    let mut b = canvas(400, 300, BLACK);
    let code = draw(&mut b, "https://example.com/dark", 60, 40, 4, WHITE);
    let hits = read_qr(&b);
    assert_eq!(hits.len(), 1, "{hits:?}");
    assert_eq!(hits[0].text, "https://example.com/dark");
    assert!(around(&hits[0], code, 4), "{:?} vs {code:?}", hits[0].rect);
}

/// The e2e test pattern: coloured gradients, no code. 640 x 480 is past `PARALLEL_PIXELS`
/// (256 Ki), so the luma strips and both passes run in parallel as on a 4K capture, and
/// neither finds a code.
#[test]
fn no_code_no_hits() {
    let (w, h) = (640u32, 480u32);
    let mut bgra = Vec::with_capacity(w as usize * h as usize * 4);
    for y in 0..h {
        for x in 0..w {
            bgra.extend_from_slice(&snip_e2e::pattern_pixel(x, y));
        }
    }
    let b = Bitmap {
        size: Size { w, h },
        bgra,
    };
    let start = Instant::now();
    let hits = read_qr(&b);
    println!(
        "read_qr {w}x{h}, no code: {:?} (provisional)",
        start.elapsed()
    );
    assert!(hits.is_empty(), "{hits:?}");
}

#[test]
fn odd_bitmaps_give_no_hits() {
    for b in [
        canvas(0, 0, WHITE),
        canvas(1, 1, BLACK),
        canvas(30, 1, BLACK),
        canvas(1, 30, WHITE),
        canvas(25, 25, [0, 0, 0, 0]),
        // Says it is huge but holds no pixels.
        Bitmap {
            size: Size {
                w: u32::MAX,
                h: u32::MAX,
            },
            bgra: Vec::new(),
        },
    ] {
        assert!(read_qr(&b).is_empty(), "{:?}", b.size);
    }
}

#[test]
fn job_with_qr_returns_hits() {
    let (picture, code) = one_code("https://example.com/job");
    let (tx, rx) = mpsc::channel::<Done>();
    let job = Job {
        token: 11,
        picture: std::sync::Arc::new(picture),
        crop: None,
        qr: true,
    };
    let queued = submit(
        job,
        Box::new(move |done| {
            let _ = tx.send(done);
        }),
    );
    assert!(queued);
    let done = rx.recv_timeout(Duration::from_secs(60)).unwrap();
    assert_eq!(done.token, 11);
    assert_eq!(done.qr.len(), 1, "{:?}", done.qr);
    assert_eq!(done.qr[0].text, "https://example.com/job");
    assert!(
        around(&done.qr[0], code, 4),
        "{:?} vs {code:?}",
        done.qr[0].rect
    );
}
