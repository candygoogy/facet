//! The real recogniser on pictures drawn by the software renderer. Needs a recognition
//! language installed (any Latin-script one).

// Test helpers outside `#[test]` functions unwrap too.
#![allow(clippy::unwrap_used)]

use std::sync::mpsc;
use std::time::{Duration, Instant};

use snip_geometry::{Bitmap, RectF, Size};
use snip_ocr::{Done, Job, read_qr, recognise, submit};
use snip_render::{Backend, Renderer, TextAlign, TextStyle, UI_FONT};

/// Made-up lines.
const LINES: [&str; 3] = [
    "Quiet maple orchards hum softly",
    "Seven blue lanterns drift past",
    "Order 4821 ships on Tuesday",
];

fn white(size: Size) -> Bitmap {
    Bitmap {
        size,
        bgra: vec![255; size.w as usize * size.h as usize * 4],
    }
}

/// `LINES` in black, 24 points (32 px at 100 %), on a white 1200×300 picture.
fn three_lines() -> Bitmap {
    let r = Renderer::new(Backend::Software).unwrap();
    let mut t = r.offscreen(Size { w: 1200, h: 300 }).unwrap();
    let mut p = t.begin().unwrap();
    p.clear([255, 255, 255, 255]);
    let style = TextStyle {
        family: UI_FONT,
        size: 32.0,
        weight: 400,
        align: TextAlign::Start,
    };
    for (i, line) in LINES.iter().enumerate() {
        let top = 20.0 + i as f32 * 90.0;
        let rect = RectF {
            left: 40.0,
            top,
            right: 1160.0,
            bottom: top + 80.0,
        };
        p.text(line, rect, &style, [0, 0, 0, 255]);
    }
    p.finish().unwrap();
    t.read_back().unwrap()
}

/// "Hello" in black, 24 points, on white, cut just below its lowest ink so the letters
/// touch the bottom edge.
fn hello_on_the_bottom_edge() -> Bitmap {
    let r = Renderer::new(Backend::Software).unwrap();
    let size = Size { w: 200, h: 80 };
    let mut t = r.offscreen(size).unwrap();
    let mut p = t.begin().unwrap();
    p.clear([255, 255, 255, 255]);
    let style = TextStyle {
        family: UI_FONT,
        size: 32.0,
        weight: 400,
        align: TextAlign::Start,
    };
    let rect = RectF {
        left: 20.0,
        top: 10.0,
        right: 180.0,
        bottom: 70.0,
    };
    p.text("Hello", rect, &style, [0, 0, 0, 255]);
    p.finish().unwrap();
    let full = t.read_back().unwrap();
    let row = size.w as usize * 4;
    let inked = |y: &usize| full.bgra[y * row..(y + 1) * row].iter().any(|&c| c < 128);
    let last = (0..size.h as usize).rev().find(inked).unwrap();
    Bitmap {
        size: Size {
            w: size.w,
            h: last as u32 + 1,
        },
        bgra: full.bgra[..(last + 1) * row].to_vec(),
    }
}

/// Lower case, every space removed.
fn squash(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_whitespace())
        .flat_map(char::to_lowercase)
        .collect()
}

#[test]
fn reads_three_lines() {
    let picture = three_lines();
    let start = Instant::now();
    let found = recognise(&picture).unwrap();
    println!("recognise 1200x300: {:?} (provisional)", start.elapsed());
    let text = squash(&snip_text::all_text(&found, &[]));
    for line in LINES {
        assert!(text.contains(&squash(line)), "{line:?} not in {text:?}");
    }
    for w in found.lines.iter().flat_map(|l| &l.words) {
        assert!(w.rect.left >= 0.0 && w.rect.right <= 1200.0, "{w:?}");
        assert!(w.rect.top >= 0.0 && w.rect.bottom <= 300.0, "{w:?}");
    }
}

#[test]
fn reads_a_word_touching_the_bottom_edge() {
    let picture = hello_on_the_bottom_edge();
    let start = Instant::now();
    let found = recognise(&picture).unwrap();
    println!(
        "recognise {}x{}: {:?} (provisional)",
        picture.size.w,
        picture.size.h,
        start.elapsed()
    );
    let text = squash(&snip_text::all_text(&found, &[]));
    assert!(text.contains("hello"), "{text:?}");
    for w in found.lines.iter().flat_map(|l| &l.words) {
        assert!(w.rect.left >= 0.0 && w.rect.right <= 200.0, "{w:?}");
        assert!(
            w.rect.top >= 0.0 && w.rect.bottom <= picture.size.h as f32,
            "{w:?}"
        );
    }
}

/// `text` on a wide white picture, each column moved down by `slope` times its distance from
/// the left edge.
fn sloping(text: &str, family: &'static str, px: f32, slope: f32) -> Bitmap {
    let size = Size { w: 1900, h: 240 };
    let r = Renderer::new(Backend::Software).unwrap();
    let mut t = r.offscreen(size).unwrap();
    let mut p = t.begin().unwrap();
    p.clear([255; 4]);
    let style = TextStyle {
        family,
        size: px,
        weight: 400,
        align: TextAlign::Start,
    };
    let rect = RectF {
        left: 40.0,
        top: 90.0,
        right: 1880.0,
        bottom: 90.0 + 2.0 * px,
    };
    p.text(text, rect, &style, [0, 0, 0, 255]);
    p.finish().unwrap();
    let level = t.read_back().unwrap();
    let mut b = white(size);
    for y in 0..size.h {
        for x in 0..size.w {
            let from = y as i32 - (x as f32 * slope).round() as i32;
            if (0..size.h as i32).contains(&from) {
                let (to, at) = (4 * (y * size.w + x), 4 * (from as u32 * size.w + x));
                let (to, at) = (to as usize, at as usize);
                b.bgra[to..to + 4].copy_from_slice(&level.bgra[at..at + 4]);
            }
        }
    }
    b
}

/// Each word's box is where the word's ink is: a blur over the word must reach its box. The
/// recogniser takes some of the short level words for tilted ones, and the long lines are.
#[test]
fn a_words_box_is_where_its_ink_is() {
    let line = "Quiet maple orchards hum softly beside the harbour";
    let mut cases = vec![(line, UI_FONT, 24.0, 0.06), (line, UI_FONT, 24.0, -0.04)];
    for px in [14.0, 16.0, 20.0, 24.0, 32.0] {
        for family in [UI_FONT, "Consolas"] {
            cases.push(("Lantern", family, px, 0.0));
            cases.push(("hillfill", family, px, 0.0));
        }
    }
    for (text, family, px, slope) in cases {
        let b = sloping(text, family, px, slope);
        let found = snip_ocr::recognise(&b).unwrap();
        assert!(!found.is_empty(), "{text} {family} {px}: nothing read");
        let words: Vec<_> = found.lines.iter().flat_map(|l| &l.words).collect();
        for y in 0..b.size.h {
            for x in 0..b.size.w {
                if b.pixel(x, y).unwrap()[1] > 128 {
                    continue;
                }
                let (x, y) = (x as f32, y as f32);
                assert!(
                    words.iter().any(|w| {
                        let r = &w.rect;
                        x > r.left - 3.0
                            && x < r.right + 3.0
                            && y > r.top - 3.0
                            && y < r.bottom + 3.0
                    }),
                    "{text} {family} {px} {slope}: ink at {x},{y}, boxes {:?}",
                    words.iter().map(|w| w.rect).collect::<Vec<_>>()
                );
            }
        }
    }
}

#[test]
fn blank_picture_has_no_text() {
    let found = recognise(&white(Size { w: 1200, h: 300 })).unwrap();
    assert!(found.is_empty());
}

#[test]
fn submit_delivers_the_jobs_token() {
    let (tx, rx) = mpsc::channel::<Done>();
    let job = Job {
        token: 7,
        picture: std::sync::Arc::new(white(Size { w: 200, h: 100 })),
        crop: None,
        qr: false,
    };
    let queued = submit(
        job,
        Box::new(move |done| {
            let _ = tx.send(done);
        }),
    );
    assert!(queued);
    let done = rx.recv_timeout(Duration::from_secs(60)).unwrap();
    assert_eq!(done.token, 7);
    assert!(done.text.unwrap().is_empty());
    assert!(done.qr.is_empty());
}

/// Made-up words for [`dense_4k`].
const WORDS: [&str; 40] = [
    "maple", "lantern", "orchard", "river", "copper", "window", "quiet", "seven", "harbour",
    "folder", "update", "between", "garden", "signal", "morning", "ticket", "silver", "number",
    "the", "and", "of", "to", "in", "with", "for", "from", "Tuesday", "Order", "Report",
    "Settings", "4821", "2026", "17:45", "page", "draft", "invoice", "review", "march", "planet",
    "summer",
];

/// A 3840×2160 white picture full of made-up text in black, as a dense screen of text at
/// 100 %: three columns of lines in the system UI font at 14, 15 and 16 px, a line every
/// size + 6 px. Also the number of words drawn. The same picture every run.
fn dense_4k() -> (Bitmap, usize) {
    const SIZE: Size = Size { w: 3840, h: 2160 };
    const MARGIN: f32 = 24.0;
    const GUTTER: f32 = 48.0;
    const PER_LINE: usize = 20;
    let r = Renderer::new(Backend::Software).unwrap();
    let mut t = r.offscreen(SIZE).unwrap();
    let mut p = t.begin().unwrap();
    p.clear([255, 255, 255, 255]);
    let column_w = (SIZE.w as f32 - 2.0 * MARGIN - 2.0 * GUTTER) / 3.0;
    // A fixed linear congruential sequence picks the words.
    let mut seed: u32 = 0x2545_F491;
    let mut next = move || {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (seed >> 16) as usize
    };
    let mut drawn = 0;
    for (col, size) in [14.0_f32, 15.0, 16.0].into_iter().enumerate() {
        let style = TextStyle {
            family: UI_FONT,
            size,
            weight: 400,
            align: TextAlign::Start,
        };
        let pitch = size + 6.0;
        let left = MARGIN + col as f32 * (column_w + GUTTER);
        let rows = ((SIZE.h as f32 - 2.0 * MARGIN) / pitch) as usize;
        for row in 0..rows {
            let line: Vec<&str> = (0..PER_LINE).map(|_| WORDS[next() % WORDS.len()]).collect();
            drawn += line.len();
            let top = MARGIN + row as f32 * pitch;
            let rect = RectF {
                left,
                top,
                right: left + column_w,
                bottom: top + pitch,
            };
            p.text(&line.join(" "), rect, &style, [0, 0, 0, 255]);
        }
    }
    p.finish().unwrap();
    (t.read_back().unwrap(), drawn)
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

/// The median and the 95th percentile (nearest rank) of `v`, which is not empty.
fn median_p95(mut v: Vec<f64>) -> (f64, f64) {
    v.sort_by(f64::total_cmp);
    let n = v.len();
    let median = if n.is_multiple_of(2) {
        (v[n / 2 - 1] + v[n / 2]) / 2.0
    } else {
        v[n / 2]
    };
    let rank = (n * 95).div_ceil(100).max(1);
    (median, v[rank - 1])
}

/// Recognition time on a 4K picture of dense text, 20 runs
/// after one warm-up; target median at most 400 ms (262 ms on 2026-11-07). Times
/// [`recognise`] alone, [`read_qr`] alone, and both as the app runs them: a [`Job`] with
/// `qr` through [`submit`], which reads the codes on a second thread beside the words
/// (`work` in `thread.rs`), from the submit to the result. The picture is drawn by the
/// software renderer, so the app's readback of a capture from the graphics card is not in
/// these times. Valid only in a release build at Normal priority on a quiet PC:
/// `cargo test -p snip-ocr --release --test all -- --ignored
/// recognise::recognition_time_4k_dense_text --nocapture`. Every result line starts `ocr-timing:`.
#[test]
#[ignore = "a timing: run in the away session, release build, Normal priority"]
fn recognition_time_4k_dense_text() {
    const RUNS: usize = 20;
    let (picture, drawn) = dense_4k();
    let build = if cfg!(debug_assertions) {
        "debug build: NOT a valid timing"
    } else {
        "release build"
    };
    println!(
        "ocr-timing: picture {}x{}, {drawn} words drawn, {RUNS} runs after one warm-up, {build}",
        picture.size.w, picture.size.h
    );

    // The warm-up makes this thread's engine.
    let words = recognise(&picture).unwrap().word_count();
    let mut text_ms = Vec::with_capacity(RUNS);
    for _ in 0..RUNS {
        let start = Instant::now();
        let found = recognise(&picture).unwrap();
        text_ms.push(ms(start.elapsed()));
        std::hint::black_box(found);
    }

    let codes = read_qr(&picture).len();
    let mut qr_ms = Vec::with_capacity(RUNS);
    for _ in 0..RUNS {
        let start = Instant::now();
        let hits = read_qr(&picture);
        qr_ms.push(ms(start.elapsed()));
        std::hint::black_box(hits);
    }

    // Run 0 starts the recognition thread and makes its engine: the warm-up.
    let (tx, rx) = mpsc::channel::<Done>();
    let mut both_ms = Vec::with_capacity(RUNS);
    let mut both_ok = true;
    for run in 0..=RUNS as u64 {
        let job = Job {
            token: run,
            picture: std::sync::Arc::new(picture.clone()),
            crop: None,
            qr: true,
        };
        let tx = tx.clone();
        let start = Instant::now();
        let queued = submit(
            job,
            Box::new(move |done| {
                let _ = tx.send(done);
            }),
        );
        assert!(queued, "the recognition thread did not start");
        let done = rx.recv_timeout(Duration::from_secs(60)).unwrap();
        let took = ms(start.elapsed());
        both_ok &= done.token == run && done.text.is_ok();
        if run > 0 {
            both_ms.push(took);
        }
    }

    let (median, p95) = median_p95(text_ms);
    println!(
        "ocr-timing: recognise           median {median:.1} ms, p95 {p95:.1} ms, {words} words \
         found (target: median <= 400 ms; 262 ms on 2026-11-07; readback not included)"
    );
    let (median, p95) = median_p95(qr_ms);
    println!(
        "ocr-timing: read_qr             median {median:.1} ms, p95 {p95:.1} ms, {codes} codes found"
    );
    let (median, p95) = median_p95(both_ms);
    println!(
        "ocr-timing: submit, text and QR median {median:.1} ms, p95 {p95:.1} ms (the recognition \
         thread, QR on a second thread)"
    );

    assert!(
        both_ok,
        "a submitted job came back with another token or no text"
    );
    // Most of the drawn words must be read, or the picture is not what was meant to be timed.
    assert!(
        words * 2 >= drawn,
        "only {words} of {drawn} drawn words were found"
    );
}

/// This process's working set and private bytes, in MB.
fn memory_mb() -> (f64, f64) {
    use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows::Win32::System::Threading::GetCurrentProcess;
    let mut counters = PROCESS_MEMORY_COUNTERS::default();
    // SAFETY: `counters` is a live local of the size given.
    unsafe {
        GetProcessMemoryInfo(
            GetCurrentProcess(),
            &mut counters,
            size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        )
    }
    .unwrap();
    let mb = |n: usize| n as f64 / 1_048_576.0;
    (mb(counters.WorkingSetSize), mb(counters.PagefileUsage))
}

/// The private bytes before the first scan, right after it and 35 s later, once the
/// recognition thread and its helpers have ended after 30 s without work and dropped their
/// engines. The scan is a 4K picture of dense text with QR, through [`submit`], as the app
/// runs it. Run alone, in a process of its own:
/// `cargo test -p snip-ocr --release --test all -- --ignored --exact
/// recognise::memory_returns_after_idle --nocapture`.
#[test]
#[ignore = "a measurement: takes 35 s, run by hand, alone"]
fn memory_returns_after_idle() {
    let start = memory_mb();
    let (picture, _) = dense_4k();
    let before = memory_mb();
    // Submits the picture and waits for it: the time from the submit to the result.
    let scan = |picture: Bitmap| {
        let (tx, rx) = mpsc::channel::<Done>();
        let job = Job {
            token: 1,
            picture: std::sync::Arc::new(picture),
            crop: None,
            qr: true,
        };
        let start = Instant::now();
        assert!(submit(
            job,
            Box::new(move |done| {
                let _ = tx.send(done);
            })
        ));
        let done = rx.recv_timeout(Duration::from_secs(60)).unwrap();
        let took = ms(start.elapsed());
        assert!(done.text.is_ok());
        took
    };
    let first = scan(picture);
    let after = memory_mb();
    std::thread::sleep(Duration::from_secs(35));
    let idle = memory_mb();
    // After the release, the threads and engines are made again.
    let again = scan(dense_4k().0);
    println!(
        "idle-memory: first scan {first:.1} ms, the scan after the release {again:.1} ms \
         (threads and engines made in both)"
    );
    println!(
        "idle-memory: private bytes {:.1} MB at start, {:.1} MB before the first scan (the 4K \
         picture and its renderer made), {:.1} MB right after it, {:.1} MB 35 s later",
        start.1, before.1, after.1, idle.1
    );
    println!(
        "idle-memory: working set   {:.1} MB, {:.1} MB, {:.1} MB, {:.1} MB",
        start.0, before.0, after.0, idle.0
    );
}

/// Measurements for the band rule (`band_count` in `bands.rs`), with `--features
/// test-support`.
#[cfg(feature = "test-support")]
mod bands {
    use super::*;
    use snip_ocr::recognise_in_bands;

    /// The top-left `w`×`h` of `b`.
    fn crop(b: &Bitmap, w: u32, h: u32) -> Bitmap {
        let row = b.size.w as usize * 4;
        let mut bgra = Vec::with_capacity(w as usize * h as usize * 4);
        for y in 0..h as usize {
            bgra.extend_from_slice(&b.bgra[y * row..y * row + w as usize * 4]);
        }
        Bitmap {
            size: Size { w, h },
            bgra,
        }
    }

    /// The median time of `runs` recognitions of `b` in `count` bands, after one warm-up.
    fn median_ms(b: &Bitmap, count: usize, runs: usize) -> f64 {
        recognise_in_bands(b, count).unwrap();
        let times = (0..runs)
            .map(|_| {
                let start = Instant::now();
                std::hint::black_box(recognise_in_bands(b, count).unwrap());
                ms(start.elapsed())
            })
            .collect();
        median_p95(times).0
    }

    /// The first word of each line, in the order given.
    fn heads(r: &snip_text::Recognised) -> Vec<String> {
        r.lines.iter().map(|l| l.words[0].text.clone()).collect()
    }

    /// Times 1, 2, 3 and 4 bands on dense text at several sizes, and compares the reading
    /// order of 1 and 4 bands on the whole 4K picture.
    #[test]
    #[ignore = "a timing: run by hand, release build"]
    fn band_threshold() {
        let (picture, _) = dense_4k();
        for (w, h) in [
            (800, 600),
            (1000, 620),
            (1280, 720),
            (1600, 900),
            (1920, 1080),
            (2560, 1440),
            (3840, 2160),
        ] {
            let part = crop(&picture, w, h);
            let times: Vec<String> = (1..=4)
                .map(|n| format!("{n}: {:.1} ms", median_ms(&part, n, 9)))
                .collect();
            println!(
                "band-timing: {w}x{h} ({:.2} MP) {}",
                f64::from(w * h) / 1e6,
                times.join(", ")
            );
        }
        let one = recognise_in_bands(&picture, 1).unwrap();
        let four = recognise_in_bands(&picture, 4).unwrap();
        println!(
            "band-order: 1 band {} lines {} words, 4 bands {} lines {} words, same line order: {}",
            one.lines.len(),
            one.word_count(),
            four.lines.len(),
            four.word_count(),
            heads(&one) == heads(&four)
        );
    }

    /// The memory after 4K scans on one engine, then after scans on four, all on this
    /// thread and the band helpers. Run alone, so no other test's engines count:
    /// `--exact recognise::bands::band_memory`.
    #[test]
    #[ignore = "a measurement: run by hand, alone"]
    fn band_memory() {
        let (picture, _) = dense_4k();
        let start = memory_mb();
        for _ in 0..3 {
            recognise_in_bands(&picture, 1).unwrap();
        }
        let one = memory_mb();
        for _ in 0..3 {
            recognise_in_bands(&picture, 4).unwrap();
        }
        let four = memory_mb();
        println!(
            "band-memory: working set {:.1} MB with the picture, {:.1} MB after 1-engine \
             scans, {:.1} MB after 4-engine scans: {:.1} MB more for 3 more engines",
            start.0,
            one.0,
            four.0,
            four.0 - one.0
        );
        println!(
            "band-memory: private bytes {:.1} MB, {:.1} MB, {:.1} MB: {:.1} MB more",
            start.1,
            one.1,
            four.1,
            four.1 - one.1
        );
    }
}

/// An address that Windows read as a word of its own is copied as that word. The
/// line is as a document or a page's footer has it.
#[test]
fn copy_keeps_an_address_apart_from_the_word_before() {
    // The fonts whose ordinary space is the narrowest.
    const FONTS: [&str; 3] = ["Cambria", "Times New Roman", "Calibri"];
    const TEXTS: [(&str, &str); 8] = [
        ("Acme Inc. info@acme.com", "info@acme.com"),
        ("Acme Ltd. sales@acme.co.uk", "sales@acme.co.uk"),
        ("Email - anna@example.com", "anna@example.com"),
        ("Anna Rossi - anna@example.com", "anna@example.com"),
        ("Write to us. help@example.com", "help@example.com"),
        ("Dr. rossi@example.com", "rossi@example.com"),
        ("Tel. 0123 - office@example.com", "office@example.com"),
        ("Support + help@example.com today", "help@example.com"),
    ];
    let r = Renderer::new(Backend::Software).unwrap();
    let mut wrong = Vec::new();
    let mut seen = 0;
    for family in FONTS {
        for px in [16.0, 24.0, 44.0] {
            for (text, address) in TEXTS {
                let mut t = r.offscreen(Size { w: 1200, h: 120 }).unwrap();
                let mut p = t.begin().unwrap();
                p.clear([255, 255, 255, 255]);
                let style = TextStyle {
                    family,
                    size: px,
                    weight: 400,
                    align: TextAlign::Start,
                };
                let rect = RectF {
                    left: 40.0,
                    top: 20.0,
                    right: 1160.0,
                    bottom: 110.0,
                };
                p.text(text, rect, &style, [0, 0, 0, 255]);
                p.finish().unwrap();
                let found = recognise(&t.read_back().unwrap()).unwrap();
                let apart = found
                    .lines
                    .iter()
                    .any(|l| l.words.iter().any(|w| w.text == address));
                if !apart {
                    continue;
                }
                seen += 1;
                let copied = snip_text::all_text(&found, &[]);
                if !copied.split_whitespace().any(|w| w == address) {
                    wrong.push(format!("{family} {px}: {text:?} copied as {copied:?}"));
                }
            }
        }
    }
    assert!(seen > 40, "only {seen} read right");
    assert!(wrong.is_empty(), "{} of {seen}: {wrong:#?}", wrong.len());
}

/// One code is one hit now that both passes always run, plain or in a dark frame.
#[test]
fn one_code_is_found_once() {
    use qrcodegen::{QrCode, QrCodeEcc};
    let code = QrCode::encode_text("https://example.com/once", QrCodeEcc::Medium).unwrap();
    for side in [260_i32, 900] {
        for light in [false, true] {
            for frame in [false, true] {
                let (ink, paper) = if light { (255u8, 0u8) } else { (0, 255) };
                let outer = if frame { ink } else { paper };
                let mut b = white(Size {
                    w: side as u32,
                    h: side as u32,
                });
                let (m, left) = (5, 40);
                let span = code.size() * m;
                for y in 0..side {
                    for x in 0..side {
                        let (cx, cy) = (x - left, y - left);
                        let quiet =
                            (-20..span + 20).contains(&cx) && (-20..span + 20).contains(&cy);
                        let inside = (0..span).contains(&cx) && (0..span).contains(&cy);
                        let v = if inside && code.get_module(cx / m, cy / m) {
                            ink
                        } else if quiet {
                            paper
                        } else {
                            outer
                        };
                        let at = ((y * side + x) * 4) as usize;
                        b.bgra[at..at + 3].fill(v);
                    }
                }
                let hits = read_qr(&b);
                assert_eq!(
                    hits.len(),
                    1,
                    "side {side} light {light} frame {frame}: {hits:?}"
                );
            }
        }
    }
}
