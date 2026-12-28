//! Frame-exact trim, on a 10 s 60 fps clip of the test pattern's marks (counter, stripe and
//! tone) made with the video writer and remuxed. No screen: the frames are generated.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::time::{Duration, Instant};

use snip_geometry::Size;
use snip_media::*;

use crate::clips::{Clip, pattern_texture, sound_for};

const FPS: u8 = 60;
const SIZE: Size = Size { w: 960, h: 540 };
const FRAMES: u64 = 600;
/// Frames of the short clip the refusal tests use (1 s).
const SHORT: u64 = 60;

/// A counter clip of `frames` frames (the 10 s clip: `FRAMES`), each at its own time, with
/// sound, remuxed to a plain MP4.
fn counter_clip(name: &str, frames: u64) -> Clip {
    counter_clip_sized(name, SIZE, frames)
}

fn counter_clip_sized(name: &str, size: Size, frames: u64) -> Clip {
    let clip = Clip::new(name);
    let device = GraphicsDevice::new().unwrap();
    let mut writer = VideoWriter::create(&clip.0, size, FPS, &device).unwrap();
    let start = Instant::now();
    for n in 0..frames {
        let t = time_of(n, FPS);
        let due = start + Duration::from_nanos(t as u64 * 100);
        std::thread::sleep(due.saturating_duration_since(Instant::now()));
        let frame = SourceFrame {
            texture: pattern_texture(&device, size, n),
            capture_time: t,
            content_size: size,
        };
        writer.write_frame(&frame, t).unwrap();
        writer.write_audio(&sound_for(n), t).unwrap();
    }
    assert_eq!(writer.dropped_busy(), 0);
    writer.finish().unwrap();
    remux_to_plain(&clip.0, Duration::from_secs(30)).unwrap();
    clip
}

/// A counter clip as Facet's recorder writes one: each frame at a capture-like time (up to
/// 6 ms off its slot), none where `still` says the screen stands still (told the slot and a
/// random number), the sound unbroken; remuxed to a plain MP4.
fn recorded_clip(name: &str, still: fn(u64, u64) -> bool) -> Clip {
    let (size, frames) = (SIZE, FRAMES);
    let clip = Clip::new(name);
    let device = GraphicsDevice::new().unwrap();
    let mut writer = VideoWriter::create(&clip.0, size, FPS, &device).unwrap();
    let start = Instant::now();
    let mut seed = 0x2545_F491_4F6C_DD1Du64;
    for n in 0..frames {
        let t = time_of(n, FPS);
        let due = start + Duration::from_nanos(t as u64 * 100);
        std::thread::sleep(due.saturating_duration_since(Instant::now()));
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        let ends = n == 0 || n + 1 == frames;
        if ends || !still(n, seed) {
            let at = if n == 0 {
                0
            } else {
                t + (seed % 120_001) as i64 - 60_000
            };
            let frame = SourceFrame {
                texture: pattern_texture(&device, size, n),
                capture_time: at,
                content_size: size,
            };
            writer.write_frame(&frame, at).unwrap();
        }
        writer.write_audio(&sound_for(n), t).unwrap();
    }
    assert_eq!(writer.dropped_busy(), 0);
    writer.finish().unwrap();
    remux_to_plain(&clip.0, Duration::from_secs(30)).unwrap();
    clip
}

/// Both cuts decode the same sound from the same lead-in, even when the
/// smart trim shares its file position with the video. Only offsets can differ.
fn assert_same_sound(a: &Clip, b: &Clip) {
    let audio = |clip: &Clip| {
        let track = plain_tables(&clip.0)
            .unwrap()
            .into_iter()
            .find(|t| t.handler == *b"soun")
            .unwrap();
        (track, std::fs::read(&clip.0).unwrap())
    };
    let ((a, left), (b, right)) = (audio(a), audio(b));
    assert_eq!(a.timescale, b.timescale);
    assert_eq!(a.samples.len(), b.samples.len());
    let span = |s: &TableSample| {
        let at = s.offset as usize;
        at..at + s.size as usize
    };
    for (i, (x, y)) in a.samples.iter().zip(&b.samples).enumerate() {
        assert_eq!(
            (x.decode_time, x.duration, x.cto, x.sync),
            (y.decode_time, y.duration, y.cto, y.sync),
            "sound sample {i}"
        );
        assert_eq!(&left[span(x)], &right[span(y)], "sound sample {i}");
    }
}

/// Each of `ranges` of a clip with frames left out takes the smart trim: encoded again only
/// up to the next key frame, copied from there, with the very frames and sound the whole
/// range encoded again has, each frame as near the source's own time.
fn smart_trims_match_the_whole_encode(src: &Clip, tag: &str, ranges: &[(u64, u64)]) {
    let of = inspect(&src.0).unwrap();
    eprintln!("source: {} frames stored of {FRAMES}, {of:?}", of.frames);
    // The rate the clip is read at, which numbers its frames: its frames over its length.
    let rate = (of.frames as f64 * TICKS_PER_SECOND as f64 / of.duration as f64).round() as u8;
    // Both files round each time to their unit, a thousandth of a frame at that rate (up to
    // 91 us here).
    let unit = TICKS_PER_SECOND / (Ticks::from(rate) * 1000) + 1;
    let (mut failed, mut late) = (Vec::new(), Vec::new());
    for &(first, last) in ranges {
        let range = TrimRange { first, last };
        let whole = Clip::new(&format!("trim-dst-{tag}-whole"));
        let route = trim_by(&src.0, range, &whole.0, |_| true, false).unwrap();
        assert_eq!(route, TrimRoute::Encoded);
        let dst = Clip::new(&format!("trim-dst-{tag}-smart"));
        let started = Instant::now();
        let route = trim_by(&src.0, range, &dst.0, |_| true, true).unwrap();
        eprintln!("{first}..={last}: {route:?} took {:?}", started.elapsed());
        if route != TrimRoute::Smart {
            failed.push((first, last, route));
            continue;
        }
        let (r, again) = (inspect(&dst.0).unwrap(), inspect(&whole.0).unwrap());
        eprintln!("smart: {r:?}\nagain: {again:?}");
        assert_eq!(r.frames, again.frames, "{first}..={last}");
        assert_eq!(
            (r.first_counter, r.last_counter, r.counter_gaps, r.repeated),
            (
                again.first_counter,
                again.last_counter,
                again.counter_gaps,
                again.repeated
            ),
            "{first}..={last}"
        );
        assert_eq!(r.size, SIZE);
        assert!(!r.fragmented && r.has_audio, "{r:?}");
        assert_same_sound(&dst, &whole);
        assert_eq!(
            r.worst_av_offset_ms.is_some_and(|o| o.abs() <= 40.0),
            again.worst_av_offset_ms.is_some_and(|o| o.abs() <= 40.0),
            "{r:?} {again:?}"
        );
        // Frame by frame: the same picture, at the source's time from the cut (the first is
        // the one shown there, at 0).
        assert_eq!(r.marks.0.len(), again.marks.0.len());
        let t0 = time_of(first, rate);
        let (mut worst, mut worst_again) = (0, 0);
        for (i, (a, b)) in r.marks.0.iter().zip(&again.marks.0).enumerate() {
            assert_eq!(a.1, b.1, "{first}..={last}: {a:?} against {b:?}");
            let stored = of.marks.0.iter().find(|m| m.1 == a.1).unwrap();
            let due = if i == 0 { 0 } else { stored.0 - t0 };
            worst = worst.max((a.0 - due).abs());
            worst_again = worst_again.max((b.0 - due).abs());
        }
        eprintln!("furthest from the source: {worst} ticks, encoded again {worst_again}");
        if worst.max(worst_again) > unit {
            late.push((first, last, worst, worst_again));
        }
        assert!(
            (r.duration - again.duration).abs() <= unit,
            "{r:?} {again:?}"
        );
        assert!(dst.temporaries().is_empty(), "{:?}", dst.temporaries());
    }
    assert!(failed.is_empty(), "not taken by the smart trim: {failed:?}");
    assert!(
        late.is_empty(),
        "over {unit} ticks off the source: {late:?}"
    );
}

/// A screen that stands still now and then (about one frame in eight, and a whole second):
/// Media Foundation rates the clip at 49 fps, so some stored frames share a number. Each
/// cut has a key frame inside (numbers 107, 161, 264, 317, 372), the second across the still
/// second.
#[test]
#[ignore = "media: encodes; run with --ignored"]
fn smart_trim_takes_a_clip_with_frames_left_out() {
    let src = recorded_clip("trim-src-still", |n, random| {
        random % 8 == 3 || (4 * u64::from(FPS)..5 * u64::from(FPS)).contains(&n)
    });
    // At the same start, a short tail keeps two readers and a long
    // tail can copy both tracks from a single position.
    let ranges = [(137, 420), (179, 280), (290, 360), (61, 200), (61, 420)];
    smart_trims_match_the_whole_encode(&src, "still", &ranges);
}

/// A screen that moves for a second and a half and then twice a second: rated at about
/// 11 fps, with up to six stored frames to a number where it moved.
#[test]
#[ignore = "media: encodes; run with --ignored"]
fn smart_trim_takes_a_clip_that_hardly_moves() {
    let src = recorded_clip("trim-src-sparse", |n, _| n > 90 && !n.is_multiple_of(30));
    smart_trims_match_the_whole_encode(&src, "sparse", &[(5, 60), (3, 100)]);
}

/// A cut on a key frame captured a little after its frame's start (uneven capture times)
/// copies the frames as stored, as a cut on any other key frame does: the frame shown there
/// is that key frame.
#[test]
#[ignore = "media: encodes; run with --ignored"]
fn a_cut_on_a_key_frame_captured_late_is_copied() {
    let src = recorded_clip("trim-src-late-key", |_, _| false);
    let stored = coded_frames(&src.0).unwrap();
    let late: Vec<(usize, u64)> = stored
        .iter()
        .enumerate()
        .skip(1)
        .filter(|(_, f)| f.idr() && f.time > time_of(nearest_frame(f.time, FPS), FPS))
        .map(|(i, f)| (i, nearest_frame(f.time, FPS)))
        .collect();
    eprintln!("key frames captured late: {late:?}");
    let &(at, first) = late.first().expect("no key frame captured late");
    let last = first + 150;
    let dst = Clip::new("trim-dst-late-key");
    let started = Instant::now();
    let route = trim_by(&src.0, TrimRange { first, last }, &dst.0, |_| true, true).unwrap();
    eprintln!("{first}..={last}: {route:?} took {:?}", started.elapsed());
    assert_eq!(route, TrimRoute::Copy);
    let r = inspect(&dst.0).unwrap();
    assert_eq!(
        (
            r.frames,
            r.first_counter,
            r.last_counter,
            r.counter_gaps,
            r.repeated
        ),
        (151, Some(first), Some(last), 0, 0),
        "{r:?}"
    );
    assert!(r.has_audio && !r.fragmented, "{r:?}");
    assert!(
        r.worst_av_offset_ms.is_some_and(|o| o.abs() <= 40.0),
        "{r:?}"
    );
    // The stored frames themselves, the key frame first at 0, the others where they were.
    let copied = coded_frames(&dst.0).unwrap();
    let t0 = time_of(first, FPS);
    assert_eq!(copied.len(), 151);
    assert_eq!(copied[0].time, 0);
    assert!(copied[0].idr());
    for (c, s) in copied.iter().zip(&stored[at..]).skip(1) {
        assert!((c.time - (s.time - t0)).abs() <= 200, "{c:?} against {s:?}");
        assert_eq!(c.nal_types, s.nal_types);
    }
}

#[test]
#[ignore = "media: encodes; run with --ignored"]
fn trim_is_exact_to_the_frame() {
    let src = counter_clip("trim-src-exact", FRAMES);
    let dst = Clip::new("trim-dst-exact");
    let started = Instant::now();
    trim(
        &src.0,
        TrimRange {
            first: 137,
            last: 502,
        },
        &dst.0,
        |_| true,
    )
    .unwrap();
    eprintln!("trim took {:?}", started.elapsed());
    let r = inspect(&dst.0).unwrap();
    eprintln!("trimmed: {r:?}");
    assert_eq!(r.frames, 366, "{r:?}");
    assert_eq!(r.first_counter, Some(137), "{r:?}");
    assert_eq!(r.last_counter, Some(502), "{r:?}");
    assert_eq!(r.counter_gaps, 0, "{r:?}");
    assert_eq!(r.repeated, 0, "{r:?}");
    assert_eq!(r.size, SIZE, "{r:?}");
    assert!(!r.fragmented, "{r:?}");
    assert!(r.has_audio, "{r:?}");
    assert!(
        r.worst_av_offset_ms.is_some_and(|o| o.abs() <= 40.0),
        "{r:?}"
    );
    assert!(dst.temporaries().is_empty(), "{:?}", dst.temporaries());
}

#[test]
#[ignore = "media: encodes; run with --ignored"]
fn whole_range_reproduces_the_length() {
    let src = counter_clip("trim-src-whole", FRAMES);
    let dst = Clip::new("trim-dst-whole");
    trim(
        &src.0,
        TrimRange {
            first: 0,
            last: 599,
        },
        &dst.0,
        |_| true,
    )
    .unwrap();
    let r = inspect(&dst.0).unwrap();
    eprintln!("trimmed: {r:?}");
    assert_eq!(r.frames, 600, "{r:?}");
    assert_eq!(r.first_counter, Some(0), "{r:?}");
    assert_eq!(r.last_counter, Some(599), "{r:?}");
    assert_eq!(r.counter_gaps, 0, "{r:?}");
}

/// A single frame is too short; a range past the clip's end is refused. Neither leaves a
/// file.
#[test]
#[ignore = "media: encodes; run with --ignored"]
fn short_and_invalid_ranges_are_refused() {
    let src = counter_clip("trim-src-refused", SHORT);
    let dst = Clip::new("trim-dst-refused");
    let r = trim(
        &src.0,
        TrimRange {
            first: 10,
            last: 10,
        },
        &dst.0,
        |_| true,
    );
    assert!(matches!(r, Err(MediaError::TooShort)), "{r:?}");
    dst.assert_absent();
    let r = trim(
        &src.0,
        TrimRange {
            first: 50,
            last: 70,
        },
        &dst.0,
        |_| true,
    );
    assert!(r.is_err(), "{r:?}");
    dst.assert_absent();
}

#[test]
#[ignore = "media: encodes; run with --ignored"]
fn cancel_leaves_no_file() {
    let src = counter_clip("trim-src-cancel", FRAMES);
    let dst = Clip::new("trim-dst-cancel");
    let r = trim(
        &src.0,
        TrimRange {
            first: 0,
            last: 599,
        },
        &dst.0,
        |p| p < 0.5,
    );
    assert!(matches!(r, Err(MediaError::Cancelled)), "{r:?}");
    dst.assert_absent();
}

#[test]
fn trimmed_name_inserts_before_the_extension() {
    assert_eq!(trimmed_name("a b.mp4"), "a b (trimmed).mp4");
    assert_eq!(
        trimmed_name("Screen Recording 2026-11-18 214500.mp4"),
        "Screen Recording 2026-11-18 214500 (trimmed).mp4"
    );
}

/// 1080p (`1920x1080`) DXVA decoders pad surfaces to `1920x1088`; verify both the GPU NV12
/// crop path (mid-GOP cut) and the lossless IDR stream-copy fast-path (keyframe-aligned cut)
/// produce frame-exact, A/V-synced clips.
#[test]
#[ignore = "media: encodes; run with --ignored"]
fn trim_1080p_padded_surface_is_exact_to_the_frame() {
    const FULL_HD: Size = Size { w: 1920, h: 1080 };
    let src = counter_clip_sized("trim-src-1080p", FULL_HD, 180);

    // Mid-GOP cut (exercises GPU NV12 CopySubresourceRegion crop on 1920x1088 -> 1920x1080).
    let dst_crop = Clip::new("trim-dst-1080p-crop");
    trim(
        &src.0,
        TrimRange {
            first: 37,
            last: 145,
        },
        &dst_crop.0,
        |_| true,
    )
    .unwrap();
    let r = inspect(&dst_crop.0).unwrap();
    assert_eq!(r.frames, 109, "{r:?}");
    assert_eq!(r.first_counter, Some(37), "{r:?}");
    assert_eq!(r.last_counter, Some(145), "{r:?}");
    assert_eq!(r.counter_gaps, 0, "{r:?}");
    assert_eq!(r.size, FULL_HD, "{r:?}");
    assert!(r.has_audio, "{r:?}");
    assert!(
        r.worst_av_offset_ms.is_some_and(|o| o.abs() <= 40.0),
        "{r:?}"
    );

    // Keyframe-aligned tail cut (exercises lossless IDR stream-copy fast-path).
    let dst_copy = Clip::new("trim-dst-1080p-copy");
    trim(
        &src.0,
        TrimRange {
            first: 0,
            last: 119,
        },
        &dst_copy.0,
        |_| true,
    )
    .unwrap();
    let r = inspect(&dst_copy.0).unwrap();
    assert_eq!(r.frames, 120, "{r:?}");
    assert_eq!(r.first_counter, Some(0), "{r:?}");
    assert_eq!(r.last_counter, Some(119), "{r:?}");
    assert_eq!(r.counter_gaps, 0, "{r:?}");
    assert_eq!(r.size, FULL_HD, "{r:?}");
    assert!(r.has_audio, "{r:?}");
    assert!(
        r.worst_av_offset_ms.is_some_and(|o| o.abs() <= 40.0),
        "{r:?}"
    );
}

/// A cut off a key frame is encoded again only up to the next key frame and copied from
/// there: every frame decodes at the time the whole range encoded again gives it, with its
/// sound, the copied key frames stay key frames, and a seek into the copied part shows the
/// right picture.
#[test]
#[ignore = "media: encodes; run with --ignored"]
fn smart_trim_copies_from_the_next_key_frame() {
    let src = counter_clip("trim-src-smart", FRAMES);
    // A head of 43 frames, and one of a single frame (the key frame right after the cut).
    for (first, last, keys) in [
        (137, 502, &[0, 43, 103, 163, 223, 283, 343][..]),
        (179, 250, &[0, 1, 61][..]),
    ] {
        let range = TrimRange { first, last };
        let whole = Clip::new("trim-dst-whole-again");
        let route = trim_by(&src.0, range, &whole.0, |_| true, false).unwrap();
        assert_eq!(route, TrimRoute::Encoded);
        let dst = Clip::new("trim-dst-smart");
        let started = Instant::now();
        let route = trim_by(&src.0, range, &dst.0, |_| true, true);
        eprintln!("{route:?} took {:?}", started.elapsed());
        assert_eq!(route.unwrap(), TrimRoute::Smart);
        let frames = last - first + 1;
        let r = inspect(&dst.0).unwrap();
        eprintln!("trimmed: {r:?}");
        assert_eq!(r.frames, frames, "{r:?}");
        assert_eq!(r.first_counter, Some(first), "{r:?}");
        assert_eq!(r.last_counter, Some(last), "{r:?}");
        assert_eq!(r.counter_gaps, 0, "{r:?}");
        assert_eq!(r.repeated, 0, "{r:?}");
        assert_eq!(r.size, SIZE, "{r:?}");
        assert!(!r.fragmented, "{r:?}");
        assert!(r.has_audio, "{r:?}");
        assert!(
            r.worst_av_offset_ms.is_some_and(|o| o.abs() <= 40.0),
            "{r:?}"
        );
        let coded = coded_frames(&dst.0).unwrap();
        assert_eq!(coded.len() as u64, frames);
        for (i, f) in coded.iter().enumerate() {
            assert_eq!(nearest_frame(f.time, FPS), i as u64, "{f:?}");
        }
        let again = coded_frames(&whole.0).unwrap();
        let times = |c: &[CodedFrame]| c.iter().map(|f| f.time).collect::<Vec<_>>();
        assert_eq!(times(&coded), times(&again));
        assert_eq!(r.duration, inspect(&whole.0).unwrap().duration);
        // The head's own key frame, then the source's (180, 240, ...) from the cut.
        let found: Vec<usize> = (0..coded.len()).filter(|&i| coded[i].idr()).collect();
        assert_eq!(found, keys);
        // Into the head, onto the joint, and into the copied part.
        for n in [0, keys[1] as u64, frames - 10] {
            let at = time_of(n, FPS) + 10;
            assert_eq!(counter_at(&dst.0, at).unwrap(), Some(first + n), "{n}");
        }
    }
}
