use std::io::Cursor;

use super::*;

#[test]
fn cancellation_during_close_keeps_the_old_copy() -> Result<(), Box<dyn std::error::Error>> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/tmp");
    std::fs::create_dir_all(&root)?;
    let dir = root.join(format!("facet-trim-close-{}", std::process::id()));
    std::fs::create_dir(&dir)?;
    let temp = dir.join("temporary.mp4");
    let dst = dir.join("result.mp4");
    std::fs::write(&temp, b"finished")?;
    std::fs::write(&dst, b"original")?;

    let cancel = AtomicBool::new(true);
    let result = keep_trim(&temp, &dst, &cancel);
    assert!(matches!(result, Err(MediaError::Cancelled)));
    assert!(temp.exists());
    assert_eq!(std::fs::read(&dst)?, b"original");

    cancel.store(false, Ordering::Relaxed);
    let result = keep_trim_with(&temp, &dst, &cancel, || {
        cancel.store(true, Ordering::Relaxed)
    });
    assert!(cancel.load(Ordering::Relaxed));
    let old = std::fs::read(&dst)?;
    let available = temp.exists();
    if available {
        cancel.store(false, Ordering::Relaxed);
        keep_trim(&temp, &dst, &cancel)?;
    }
    let new = std::fs::read(&dst)?;
    std::fs::remove_file(dst)?;
    std::fs::remove_dir(dir)?;

    assert!(matches!(result, Err(MediaError::Cancelled)));
    assert!(available);
    assert_eq!(old, b"original");
    assert_eq!(new, b"finished");
    Ok(())
}

#[test]
fn a_cancelled_cut_does_not_open_the_source_or_reserve_a_file() {
    let missing = std::env::temp_dir()
        .join(format!("facet-trim-absent-{}", std::process::id()))
        .join("absent.mp4");
    let cancel = AtomicBool::new(true);
    let result = trim_cancellable(
        &missing,
        TrimRange {
            first: 0,
            last: 300,
        },
        &missing,
        &cancel,
        |_| unreachable!(),
    );
    assert!(matches!(result, Err(MediaError::Cancelled)));
    assert!(!missing.exists());
}

#[test]
fn a_busy_sound_reader_fails_the_trim() -> Result<(), Box<dyn std::error::Error>> {
    use std::os::windows::fs::OpenOptionsExt;

    let _mf = MfRuntime::start()?;
    let path = std::env::temp_dir().join(format!("facet-trim-sound-{}.mp4", std::process::id()));
    let exclusive = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .share_mode(0)
        .open(&path)?;
    let result = AudioIn::open(&HSTRING::from(path.as_os_str()), 0);
    drop(exclusive);
    std::fs::remove_file(path)?;
    assert!(result.is_err(), "a refused reader must fail the trim");
    Ok(())
}

#[test]
fn a_trim_needs_a_decoder_that_started_and_finished() {
    let cancelled = AtomicBool::new(false);
    crate::clip_worker::REFUSE_AFTER.set(Some(0));
    let refused = with_decoder(&cancelled, || {}, || Ok(()));
    assert!(matches!(refused, Err(MediaError::Encoder(_))));

    // One frame reaches the writer. Closing the queue after that
    // normally ends the loop, even if the decoder failed.
    for write in [
        Ok(()),
        Err(MediaError::Cancelled),
        Err(MediaError::DiskFull),
    ] {
        let (send, receive) = mpsc::channel();
        let saved = write.is_ok();
        let cancel = matches!(write, Err(MediaError::Cancelled));
        let result = with_decoder(
            &cancelled,
            move || {
                send.send(1).unwrap();
                panic!("simulated decoder failure");
            },
            || {
                assert_eq!(receive.into_iter().collect::<Vec<_>>(), [1]);
                write
            },
        );
        if saved {
            assert!(matches!(result, Err(MediaError::Encoder(_))));
        } else if cancel {
            assert!(matches!(result, Err(MediaError::Cancelled)));
        } else {
            assert!(matches!(result, Err(MediaError::DiskFull)));
        }
    }
}

#[test]
fn a_prepared_writer_must_match_size_bitrate_and_rate() {
    let size = Size { w: 2560, h: 1440 };
    let fps = 60;
    let bitrate = bitrate_bps(size, fps);
    let prepared = HeadFormat { size, fps, bitrate };
    let mut meta = VideoMeta {
        fps: 30,
        bitrate: 0,
        predicted_out: size,
    };
    // A clip with missing frames can have a lower average frame rate.
    // Match the rate set for the writer and the applied bitrate floor.
    assert!(prepared.matches(&meta, fps));
    assert!(!prepared.matches(&meta, meta.fps));
    meta.bitrate = bitrate + 1;
    assert!(!prepared.matches(&meta, fps));
    meta.bitrate = bitrate;
    assert!(prepared.matches(&meta, fps));
    meta.predicted_out.h -= 2;
    assert!(!prepared.matches(&meta, fps));
}

#[test]
fn a_full_head_queue_cannot_hold_up_a_driver_that_needs_more_input() {
    // With no budget left a full queue disables the limit straight
    // away. A free slot or unavailable statistics (0) let us continue.
    for n in [0, 1, 7] {
        assert!(wait_for_head(|| n, Duration::ZERO));
    }
    for n in [8, 9, u64::MAX] {
        assert!(!wait_for_head(|| n, Duration::ZERO));
    }
}

#[test]
fn trim_opens_a_deep_source_and_temporary() -> Result<(), Box<dyn std::error::Error>> {
    let _mf = MfRuntime::start()?;
    let native = video_type(&MFVideoFormat_H264, Size { w: 640, h: 360 }, 30)?;
    let dir = std::env::temp_dir().join(format!("trim-{}-{}", std::process::id(), "x".repeat(235)));
    std::fs::create_dir(&dir)?;
    // A PCM file exercises the source reader without needing an encoder or a device.
    let source = dir.join("sound-for-a-trim.wav");
    let wav = b"RIFF\x28\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\x40\x1f\0\0\
                \x80\x3e\0\0\x02\0\x10\0data\x04\0\0\0\0\0\0\0";
    std::fs::write(&source, wav)?;
    let output = reserve_media_path(&dir.join("result.mp4"))?;
    let read = AudioIn::open(&HSTRING::from(source.as_os_str()), 0)
        .map(|audio| audio.map(|a| (a.rate, a.block)));
    let write = Writer::open_passthrough(&output, &native, None).map(drop);
    std::fs::remove_file(output)?;
    std::fs::remove_file(source)?;
    std::fs::remove_dir(dir)?;
    assert!(read.is_ok() && write.is_ok(), "{read:?} {write:?}");
    // The AAC encoder needs a higher rate, but the 8 kHz mono track stays mono.
    assert_eq!(read?, Some((48_000, 2)));
    Ok(())
}

#[test]
fn the_last_copied_frame_reaches_its_cut_or_sample_end() {
    let own_end = || 15;
    assert_eq!(copied_until(10, Some(21), true, 50, own_end), 21);
    assert_eq!(copied_until(10, Some(21), false, 50, own_end), 21);
    assert_eq!(copied_until(10, None, true, 50, own_end), 50);
    assert_eq!(copied_until(10, None, false, 50, own_end), 15);
    // The last sample may start before the cut, finish early, run past
    // the cut, or carry no usable duration.
    for (at, end, expected) in [
        (0, 7, 7),
        (10, 23, 23),
        (10, 51, 50),
        (10, 10, 50),
        (0, -3, 50),
    ] {
        assert_eq!(copied_until(at, None, false, 50, || end), expected);
    }
}

fn mp4_box(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let len = (8 + body.len()) as u32;
    let mut out = Vec::with_capacity(len as usize);
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(body);
    out
}

fn synthetic_mp4(stss_entries: Option<&[u32]>, fragmented: bool) -> Vec<u8> {
    // stts: 180 frames, delta = 1000 (60 fps at timescale 60000).
    synthetic_mp4_timed(&[(180, 1000)], stss_entries, fragmented)
}

/// A plain MP4's index with a picture track at 60000 units a second whose `stts` holds
/// `runs` (count, delta).
fn synthetic_mp4_timed(
    runs: &[(u32, u32)],
    stss_entries: Option<&[u32]>,
    fragmented: bool,
) -> Vec<u8> {
    let mut mdhd = vec![0u8; 24];
    mdhd[12..16].copy_from_slice(&60_000u32.to_be_bytes()); // timescale = 60000
    let mut hdlr = vec![0u8; 16];
    hdlr[8..12].copy_from_slice(b"vide");
    let mut stts = vec![0u8; 8];
    stts[4..8].copy_from_slice(&(runs.len() as u32).to_be_bytes());
    for &(count, delta) in runs {
        stts.extend_from_slice(&count.to_be_bytes());
        stts.extend_from_slice(&delta.to_be_bytes());
    }

    let mut stbl_body = mp4_box(b"stts", &stts);
    if let Some(entries) = stss_entries {
        let mut stss = vec![0u8; 8 + entries.len() * 4];
        stss[4..8].copy_from_slice(&(entries.len() as u32).to_be_bytes());
        for (i, &e) in entries.iter().enumerate() {
            stss[8 + i * 4..12 + i * 4].copy_from_slice(&e.to_be_bytes());
        }
        stbl_body.extend_from_slice(&mp4_box(b"stss", &stss));
    }
    let minf = mp4_box(b"minf", &mp4_box(b"stbl", &stbl_body));
    let mut mdia_body = mp4_box(b"mdhd", &mdhd);
    mdia_body.extend_from_slice(&mp4_box(b"hdlr", &hdlr));
    mdia_body.extend_from_slice(&minf);
    let trak = mp4_box(b"trak", &mp4_box(b"mdia", &mdia_body));
    let mut moov_body = trak;
    if fragmented {
        moov_body.extend_from_slice(&mp4_box(b"mvex", &[0u8; 8]));
    }
    let mut file = mp4_box(b"ftyp", b"isom\0\0\0\0");
    file.extend_from_slice(&mp4_box(b"moov", &moov_body));
    file
}

#[test]
fn audio_cut_keeps_the_span() {
    let s = TICKS_PER_SECOND;
    // A 1024-frame block at 1 s, cut from 1.01 s: 480 frames skipped at 48 kHz.
    assert_eq!(
        audio_cut(s, 1024, 48_000, s + s / 100, 2 * s),
        Some((480, 544))
    );
    assert_eq!(audio_cut(s, 1024, 48_000, 0, s + s / 100), Some((0, 480)));
    assert_eq!(audio_cut(s, 1024, 48_000, 2 * s, 3 * s), None);
}

#[test]
fn an_extended_header_uses_the_position_already_returned_by_seek() {
    // A slice has no seek or position query. The header starts beyond 4 GiB.
    let start = 1u64 << 33;
    let mut header = b"\0\0\0\x01mdat".to_vec();
    header.extend_from_slice(&24u64.to_be_bytes());
    assert_eq!(
        read_box_header(&mut header.as_slice(), start, start + 24),
        Some((*b"mdat", start + 16, start + 24))
    );
    for limit in [start - 1, start + 7, start + 15, start + 23] {
        assert_eq!(read_box_header(&mut header.as_slice(), start, limit), None);
    }
}

#[test]
fn smart_cut_uses_the_stored_rate_and_the_key_frame_on_the_last_tick() {
    let keys = &[1, 61, 121];
    let sparse = synthetic_mp4_timed(&[(90, 6000)], Some(&[1, 61]), false);
    // 30 frames, a key frame lasting 10 frames' time, 149 more: 180 frames in 3.15 s,
    // which the clip's rate (rounded, 57 fps) numbers 29 and 38 for samples 31 and 32.
    let held = synthetic_mp4_timed(
        &[(30, 1000), (1, 10_000), (149, 1000)],
        Some(&[1, 31, 91]),
        false,
    );
    // The MP4 reader gives sample 61 at 59500/60000 s as 9_916_666 ticks,
    // the last tick of frame 59. Rounding up puts it in frame 60 instead.
    let last_tick = synthetic_mp4_timed(
        &[(59, 1000), (1, 500), (1, 1500), (419, 1000)],
        Some(keys),
        false,
    );
    for (case, bytes, rate, frames) in [
        (
            "regular",
            synthetic_mp4(Some(keys), false),
            Some(60),
            &[
                (0, true),
                (60, true),
                (120, true),
                (30, false),
                (59, false),
                (61, false),
            ][..],
        ),
        (
            "held",
            held,
            Some(60),
            &[(29, true), (33, true), (37, true), (38, false), (28, false)],
        ),
        (
            "last tick",
            last_tick,
            Some(60),
            &[(58, false), (59, true), (60, true), (61, false)],
        ),
        ("ten pictures per second", sparse, Some(60), &[(30, false)]),
        (
            "missing stss",
            synthetic_mp4(None, false),
            Some(60),
            &[(30, true)],
        ),
        (
            "fragmented",
            synthetic_mp4(Some(&[1]), true),
            None,
            &[(30, true)],
        ),
        (
            "impossible count",
            synthetic_mp4_timed(&[(u32::MAX, 1)], Some(&[1]), false),
            Some(60),
            &[(30, true)],
        ),
    ] {
        for &(frame, copy) in frames {
            assert_eq!(
                trim_info(&mut Cursor::new(&bytes), bytes.len() as u64, frame),
                Some((copy, rate)),
                "{case} at {frame}"
            );
        }
    }
}

/// Even a very long run takes one step. The result is the same as
/// walking individual samples, including empty runs and zero deltas.
#[test]
fn the_sample_shown_is_found_without_visiting_each() {
    let count = 1 << 24;
    let shown = last_sample_at([(count, 3), (count, 1)], 3 * u64::from(count) + 1000);
    assert_eq!(shown, Some(u64::from(count) + 1001));

    let runs = [(3, 5), (0, 9), (1, 40), (4, 0), (1, 7), (6, 2)];
    for until in 0..90 {
        let (mut walked, mut time) = (0, 0);
        for (count, delta) in runs {
            for _ in 0..count {
                walked += u64::from(time <= until);
                time += u64::from(delta);
            }
        }
        let found = last_sample_at(runs, until);
        assert_eq!(found, Some(walked), "until {until}");
    }
    assert_eq!(last_sample_at([], 0), None);
    assert_eq!(last_sample_at([(0, 8), (0, 0)], 7), None);
    assert_eq!(last_sample_at(runs, u64::MAX), Some(15));
}
