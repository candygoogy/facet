use super::*;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows::Win32::Media::MediaFoundation::IMFSinkWriter_Impl;
use windows::core::{Ref, implement};

const KEY: WarmKey = WarmKey {
    size: Size { w: 3840, h: 2160 },
    fps: 60,
    device: 1,
};
/// Long enough never to run out in a test: whether a recording waits does not depend on
/// how fast the test runs.
const NO_LIMIT: Duration = Duration::from_secs(3600);

/// Writers stand for numbers here: the warm-up's is 1, a recording's own is 2.
fn record(cell: &WarmCell<u32>, key: WarmKey, wait: Duration, made: &AtomicU32) -> u32 {
    cell.take(key, wait).unwrap_or_else(|| {
        made.fetch_add(1, Ordering::SeqCst);
        2
    })
}

/// Runs a recording on a thread of its own while a warm-up for `KEY` is being made, then
/// ends the warm-up with `outcome` once the recording waits for it (or went on without
/// it). The writer the recording uses, how many writers were made in all, and what the
/// slot handed back to be let go.
fn record_during_warm_up(key: WarmKey, outcome: Option<u32>) -> (u32, u32, Option<u32>) {
    let cell = Arc::new(WarmCell::<u32>::new());
    let made = Arc::new(AtomicU32::new(0));
    assert_eq!(cell.begin_again(KEY, Instant::now(), |_| KEY), Some(None));
    let recording = {
        let (cell, made) = (Arc::clone(&cell), Arc::clone(&made));
        std::thread::spawn(move || record(&cell, key, NO_LIMIT, &made))
    };
    while cell.waited.load(Ordering::SeqCst) == 0 && !recording.is_finished() {
        std::thread::yield_now();
    }
    if outcome.is_some() {
        made.fetch_add(1, Ordering::SeqCst);
    }
    let late = cell.finish(outcome);
    let used = recording.join().unwrap();
    (used, made.load(Ordering::SeqCst), late)
}

#[test]
fn a_writer_held_buffer_cannot_back_another_sound_block() {
    let _mf = MfRuntime::start().unwrap();
    let mut pool = Vec::new();
    // A sink may release its sample but retain the underlying buffer.
    let (_, retained, _) = reusable_audio_sample(&mut pool, 7680).unwrap();
    let (_, other, made) = reusable_audio_sample(&mut pool, 7680).unwrap();
    assert!(made);
    assert_ne!(retained.as_raw(), other.as_raw());
}

/// A file that only notes what it is given: each sound block's time and length.
#[implement(IMFSinkWriter)]
struct Notes(Arc<Mutex<Vec<(Ticks, Ticks)>>>);

impl IMFSinkWriter_Impl for Notes_Impl {
    fn WriteSample(&self, _: u32, sample: Ref<IMFSample>) -> windows::core::Result<()> {
        let sample = sample.ok()?;
        // SAFETY: plain getters on a live sample.
        let block = unsafe { (sample.GetSampleTime()?, sample.GetSampleDuration()?) };
        self.0.lock().unwrap().push(block);
        Ok(())
    }

    fn AddStream(&self, _: Ref<IMFMediaType>) -> windows::core::Result<u32> {
        unreachable!()
    }
    fn SetInputMediaType(
        &self,
        _: u32,
        _: Ref<IMFMediaType>,
        _: Ref<IMFAttributes>,
    ) -> windows::core::Result<()> {
        unreachable!()
    }
    fn BeginWriting(&self) -> windows::core::Result<()> {
        unreachable!()
    }
    fn SendStreamTick(&self, _: u32, _: i64) -> windows::core::Result<()> {
        unreachable!()
    }
    fn PlaceMarker(&self, _: u32, _: *const core::ffi::c_void) -> windows::core::Result<()> {
        unreachable!()
    }
    fn NotifyEndOfSegment(&self, _: u32) -> windows::core::Result<()> {
        unreachable!()
    }
    fn Flush(&self, _: u32) -> windows::core::Result<()> {
        unreachable!()
    }
    fn Finalize(&self) -> windows::core::Result<()> {
        unreachable!()
    }
    fn GetServiceForStream(
        &self,
        _: u32,
        _: *const GUID,
        _: *const GUID,
        _: *mut *mut core::ffi::c_void,
    ) -> windows::core::Result<()> {
        unreachable!()
    }
    fn GetStatistics(
        &self,
        _: u32,
        _: *mut MF_SINK_WRITER_STATISTICS,
    ) -> windows::core::Result<()> {
        unreachable!()
    }
}

#[test]
fn silence_at_the_end_starts_where_the_sound_stopped() {
    const S: Ticks = TICKS_PER_SECOND;
    let _mf = MfRuntime::start().unwrap();
    let blocks = Arc::new(Mutex::new(Vec::new()));
    let writer: IMFSinkWriter = Notes(Arc::clone(&blocks)).into();
    let mut sound = SoundTrack::new(1);
    let second = vec![0.5; (AUDIO_RATE * AUDIO_CHANNELS) as usize];
    sound.write(&writer, &second, 0).unwrap();
    sound.write(&writer, &second, S).unwrap();
    sound.fill(&writer, 7 * S / 2).unwrap();
    // Sound that is long enough already gets no more.
    sound.fill(&writer, 3 * S).unwrap();
    assert_eq!(
        *blocks.lock().unwrap(),
        [(0, S), (S, S), (2 * S, S), (3 * S, S / 2)]
    );
}

#[test]
fn only_a_matching_timely_warm_writer_is_reused() {
    let other = WarmKey { fps: 30, ..KEY };
    for (case, key, warm, expected) in [
        ("matching", KEY, Some(1), (1, 1, None)),
        ("different rate", other, Some(1), (2, 2, Some(1))),
        ("failed", KEY, None, (2, 1, None)),
    ] {
        assert_eq!(record_during_warm_up(key, warm), expected, "{case}");
    }
    // The wait ran out: counted from the warm-up's start, so a late recording waits no
    // more.
    let cell = WarmCell::<u32>::new();
    let made = AtomicU32::new(0);
    let long_ago = Instant::now().checked_sub(WARM_WAIT * 2).unwrap();
    assert_eq!(cell.begin_again(KEY, long_ago, |_| KEY), Some(None));
    assert_eq!(record(&cell, KEY, WARM_WAIT, &made), 2);
    assert_eq!(cell.waited.load(Ordering::SeqCst), 0);
    assert_eq!(cell.finish(Some(1)), Some(1));
    // Closed for good: no later warm-up begins.
    assert_eq!(cell.begin_again(KEY, Instant::now(), |_| KEY), None);
}

#[test]
fn cancelling_a_selection_releases_one_writer_and_keeps_the_slot_reusable() {
    let cell = WarmCell::<u32>::new();
    assert_eq!(cell.begin_again(KEY, Instant::now(), |_| KEY), Some(None));
    assert_eq!(cell.finish(Some(1)), None);
    assert_eq!(cell.release_ready(), Some(1));
    assert_eq!(cell.release_ready(), None);
    assert_eq!(cell.begin_again(KEY, Instant::now(), |_| KEY), Some(None));
    assert_eq!(cell.finish(Some(2)), None);
    assert_eq!(cell.take(KEY, NO_LIMIT), Some(2));
    assert_eq!(cell.release_ready(), None);
    assert_eq!(cell.begin_again(KEY, Instant::now(), |_| KEY), None);
}

#[test]
fn a_writer_kept_for_another_size_is_handed_back_when_the_selection_changes() {
    let other = WarmKey {
        size: Size { w: 2564, h: 1556 },
        ..KEY
    };
    // Writer 1 is for `KEY`, writer 3 for `other`.
    let key_of = |n: &u32| if *n == 1 { KEY } else { other };
    let cell = WarmCell::<u32>::new();
    assert_eq!(cell.begin_again(KEY, Instant::now(), key_of), Some(None));
    assert_eq!(cell.finish(Some(1)), None);
    // Kept for its key already: nothing to make.
    assert_eq!(cell.begin_again(KEY, Instant::now(), key_of), None);
    // Another size: the one kept is handed back to be let go, and the new one is made.
    assert_eq!(
        cell.begin_again(other, Instant::now(), key_of),
        Some(Some(1))
    );
    // While it is made, no second warm-up begins.
    assert_eq!(cell.begin_again(KEY, Instant::now(), key_of), None);
    assert_eq!(cell.finish(Some(3)), None);
    let made = AtomicU32::new(0);
    assert_eq!(record(&cell, other, NO_LIMIT, &made), 3);
    assert_eq!(made.load(Ordering::SeqCst), 0);
    // Closed once a recording took one.
    assert_eq!(cell.begin_again(KEY, Instant::now(), key_of), None);
}

#[test]
fn pcm_rounds_half_steps_to_even_and_clamps_special_values() {
    let mut samples = vec![
        f32::NAN,
        f32::from_bits(0xff80_0042),
        f32::INFINITY,
        f32::NEG_INFINITY,
        -0.0,
        0.0,
        -1.0,
        1.0,
    ];
    for i in [-32768, -16385, -2, -1, 0, 1, 16384, 32766, 32767] {
        let half = (i as f32 + 0.5) / 32767.0;
        samples.extend([half.next_down(), half, half.next_up()]);
    }
    let mut bytes = vec![0; samples.len() * 2];
    write_pcm(&samples, &mut bytes);
    for (&v, &pair) in samples.iter().zip(bytes.as_chunks::<2>().0) {
        let expected = (v.clamp(-1.0, 1.0) * 32767.0).round_ties_even() as i16;
        assert_eq!(i16::from_le_bytes(pair), expected, "sample {v}");
    }
}

#[test]
fn mf_maps_disk_full_file_io_and_encoder_hresults() {
    use windows::Win32::Foundation::{E_FAIL, ERROR_DISK_FULL, ERROR_WRITE_FAULT};
    let code = ERROR_DISK_FULL.to_hresult();
    for err in [
        mf("AllocateSample")(windows::core::Error::from(code)),
        mf_write("Finalize")(windows::core::Error::from(code)),
    ] {
        assert!(
            matches!(err, MediaError::DiskFull),
            "expected DiskFull for {code:?}, got {err:?}"
        );
    }
    for (code, disk) in [(ERROR_WRITE_FAULT.to_hresult(), true), (E_FAIL, false)] {
        let error = mf_write("WriteSample video")(windows::core::Error::from(code));
        let msg = match (&error, disk) {
            (MediaError::Disk(msg), true) | (MediaError::Encoder(msg), false) => msg,
            _ => panic!("{code:?}: {error:?}"),
        };
        assert!(msg.starts_with("WriteSample video:"), "{code:?}");
        let non_write_err = mf("AllocateSample")(windows::core::Error::from(code));
        assert!(
            matches!(non_write_err, MediaError::Encoder(ref msg) if msg.starts_with("AllocateSample:")),
            "expected non-write mf() to stay Encoder for {code:?}, got {non_write_err:?}"
        );
    }
}
