//! How long Scan text's word highlights take to paint over a small part of a 4K target
//! and over all of it, with as many words as a screen full of small text holds. Off-screen,
//! on the software backend. A measurement, not a check: run it by hand in release
//! (`cargo test --release -p snip-render --features manual-benches --test all --
//! --exact text_layer::text_layer_paint_time --ignored --nocapture`).

// Test helpers outside `#[test]` functions unwrap too.
#![allow(clippy::unwrap_used)]

use std::time::{Duration, Instant};

use snip_geometry::{RectF, Size};
use snip_render::{Backend, Renderer, ViewTransform, WordLines, paint_text_layer};
use snip_text::{Line, Recognised, Word, WordIndex};

const ACCENT: [u8; 4] = [0xd4, 0x78, 0x00, 0xff];

/// 118 lines of 50 words (5,900), each 60 x 14 px with 16 px gaps, 18 px apart.
fn screen_of_words() -> Recognised {
    Recognised {
        lines: (0..118)
            .map(|line| Line {
                words: (0..50)
                    .map(|word| {
                        let left = 8.0 + word as f32 * 76.0;
                        let top = 4.0 + line as f32 * 18.0;
                        Word {
                            text: "word".into(),
                            height: None,
                            rect: RectF {
                                left,
                                top,
                                right: left + 60.0,
                                bottom: top + 14.0,
                            },
                        }
                    })
                    .collect(),
            })
            .collect(),
    }
}

/// The median of `runs` paintings of `rec` inside `clip`: the call alone, and the frame
/// (begin to finish).
fn time(rec: &Recognised, clip: RectF, runs: usize) -> (Duration, Duration) {
    let r = Renderer::new(Backend::Software).unwrap();
    let mut t = r.offscreen(Size { w: 3840, h: 2160 }).unwrap();
    let selected = Some((
        WordIndex { line: 10, word: 3 },
        WordIndex { line: 40, word: 7 },
    ));
    let lines = WordLines::of(rec);
    let (mut calls, mut frames) = (Vec::new(), Vec::new());
    for _ in 0..runs {
        let frame = Instant::now();
        let mut p = t.begin().unwrap();
        let mut call = Duration::ZERO;
        p.clip(clip, |p| {
            let at = Instant::now();
            paint_text_layer(p, rec, &lines, selected, ViewTransform::IDENTITY, ACCENT);
            call = at.elapsed();
        });
        p.finish().unwrap();
        frames.push(frame.elapsed());
        calls.push(call);
    }
    calls.sort();
    frames.sort();
    (calls[runs / 2], frames[runs / 2])
}

#[test]
#[ignore = "a measurement: run by hand in release"]
fn text_layer_paint_time() {
    let rec = screen_of_words();
    assert_eq!(rec.word_count(), 5_900);
    let small = RectF {
        left: 1200.0,
        top: 900.0,
        right: 1500.0,
        bottom: 960.0,
    };
    let whole = RectF {
        left: 0.0,
        top: 0.0,
        right: 3840.0,
        bottom: 2160.0,
    };
    for (name, clip) in [("300 x 60 part", small), ("whole 4K target", whole)] {
        let (call, frame) = time(&rec, clip, 41);
        println!("paint_text_layer, 5,900 words, {name}: call {call:?}, frame {frame:?}");
    }
}
