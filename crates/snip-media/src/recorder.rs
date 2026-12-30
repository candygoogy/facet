//! The recorder: the frame source, the video writer and sound joined into one recording, with
//! pause, stop and discard.
//!
//! [`Recorder::prepare`] does the slow part while the countdown shows: Media Foundation, the
//! encoder, the Graphics Capture session (and the HDR shader on an HDR monitor) on a frame
//! thread, the sound devices on a sound thread. [`Armed::start`] at 0 only starts the clocks.
//! Both threads stamp with the same pause events, each applying an event when its own
//! timeline reaches the event's time, so the frames (taken at once) and the sound (read
//! [`READ_BEHIND`] late) leave out the same span. The sound goes to the frame thread, which
//! owns the writer (Graphics Capture and the writer stay on the thread that made them).
//!
//! The recording stops by itself on a closed window, a lost display, a full disk (checked
//! once a second against [`MIN_FREE_BYTES`]), a write error or an encoder error: the file is
//! finished, remuxed and kept, and the callback given to [`Armed::start`] says why.

#![allow(unsafe_code)]

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU8, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use snip_geometry::{Rect, Size};
use snip_ipc::{RecordJob, StopReason};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_CPU_ACCESS_READ, D3D11_MAP_READ,
    D3D11_MAPPED_SUBRESOURCE, D3D11_QUERY_DESC, D3D11_QUERY_EVENT, D3D11_RESOURCE_MISC_SHARED,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING, ID3D11Device,
    ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::IDXGIResource;
use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
use windows::core::{HSTRING, Interface, w};

use crate::audio::{
    self, AudioCapture, AudioSourceState, Endpoints, MicLevel, READ_BEHIND, Silent,
};
use crate::device::{GraphicsDevice, MediaError, SourceFrame, dev_err};
use crate::encoder::{EncoderKind, MfRuntime, VideoWriter};
use crate::remux::{InPlaceOutcome, copy_unless};
use crate::source::{Interrupter, Source, SourceEvent};
use crate::timeline::{
    PauseClock, TICKS_PER_SECOND, TOO_SHORT, Ticks, frame_duration, last_time_of,
};

/// Under this much free space on the clip's disk the recording stops by itself (`DiskFull`).
pub const MIN_FREE_BYTES: u64 = 500 * 1024 * 1024;
/// The thumbnail is the first frame fitted inside this size (never enlarged).
pub const THUMBNAIL_MAX: Size = Size { w: 728, h: 364 };
/// How often free space is checked; the first check is this long after the start.
const FREE_CHECK_EVERY: Duration = Duration::from_secs(1);
/// How often the sound thread reads. It reads [`READ_BEHIND`] late, so a longer step loses
/// nothing; it also sets how often the record bar's microphone level changes.
const SOUND_STEP: Duration = Duration::from_millis(40);
/// At Stop, the longest the sound thread waits past the stop time for the last packets (the
/// capture threads are hurried: they hand over at once, then every 5 ms) before its final
/// read; it reads as soon as every source's sound reaches the stop time
/// ([`AudioCapture::caught_up`]).
const STOP_SETTLE: Ticks = TICKS_PER_SECOND / 10;
/// At Stop, a source that has given no packet for this long is taken as idle (system sound
/// gives none while nothing plays): its sound is all in.
const STOP_QUIET: Ticks = TICKS_PER_SECOND / 20;
/// At Stop, the longest the sound thread waits for the hurried capture threads' first drain
/// before it starts looking whether the last packets are in.
const HURRY_SPIN: Duration = Duration::from_millis(2);
/// How often the sound thread looks whether the last packets are in at Stop.
const STOP_POLL: Ticks = TICKS_PER_SECOND / 200;
/// How long the frame thread waits at Stop for the sound thread's last block. Re-opening a
/// device blocks the sound thread for up to 2 s per source.
const SOUND_DONE_WAIT: Duration = Duration::from_secs(5);
/// Longest wait on the source while the encoder is made; the encoder thread ends it sooner.
const PRIME_WAIT_MS: u32 = 50;
/// At Start, at most this many frames already waiting are taken before frame 0 is written
/// (the pool holds two; a minimised window's source repeats its last frame on every call).
const START_DRAIN: usize = 8;

/// What a finished recording gives.
#[derive(Debug, Clone, PartialEq)]
pub struct Summary {
    /// The clip.
    pub path: PathBuf,
    /// Time recorded, pauses left out.
    pub duration: Ticks,
    /// Frames the encoder took.
    pub frames_written: u64,
    /// Frames dropped because the encoder was still busy.
    pub frames_dropped: u64,
    /// The encoder used.
    pub encoder: EncoderKind,
    /// Sound was asked for but a source was lost ("Your video was saved without sound").
    pub without_sound: bool,
    /// The thumbnail PNG (`job.thumbnail_path`), when it could be written.
    pub thumbnail: Option<PathBuf>,
    /// How long the remux at Stop took.
    pub remux_ms: u32,
    /// Frame 0's capture time minus the start (negative: the newest frame from before the
    /// start, the screen as it still was then); `None` when no frame came.
    pub first_frame_at: Option<Ticks>,
    /// Why the recording stopped (`StopReason::User`, or an error such as `DiskFull` /
    /// `WriteFailed` when stopping or finalizing failed while keeping a partial clip).
    pub stopped: StopReason,
}

/// What the recorder asks of the system, stubbed in tests.
pub struct RecorderHooks {
    /// Free bytes for this process on the disk holding the given folder.
    pub free_bytes: Box<dyn Fn(&Path) -> u64 + Send>,
    /// The sound devices; `None` for Windows' default ones.
    pub endpoints: Option<Box<dyn Endpoints>>,
}

impl Default for RecorderHooks {
    /// Windows' free space and sound devices.
    fn default() -> Self {
        RecorderHooks {
            free_bytes: Box::new(disk_free_bytes),
            endpoints: None,
        }
    }
}

/// Free bytes available to this process on the disk holding `folder`; `u64::MAX` when
/// Windows cannot say (a failed check never stops a recording).
fn disk_free_bytes(folder: &Path) -> u64 {
    let mut free = 0u64;
    // A share's name (`\\server\share\`) must end in a backslash; any folder may.
    let mut name = folder.as_os_str().to_os_string();
    if !name.to_string_lossy().ends_with(['\\', '/']) {
        name.push("\\");
    }
    // SAFETY: the name is a valid wide string for the call; the out pointer is valid.
    match unsafe {
        GetDiskFreeSpaceExW(
            &HSTRING::from(name.as_os_str()),
            Some(&mut free),
            None,
            None,
        )
    } {
        Ok(()) => free,
        Err(e) => {
            tracing::warn!(code = e.code().0, "free space unknown");
            u64::MAX
        }
    }
}

/// Called once, on the frame thread, when the recording stops by itself.
type OnStop = Box<dyn Fn(StopReason) + Send>;

/// To the frame thread.
enum ToFrames {
    Start(Ticks, OnStop),
    Pause(Ticks),
    Resume(Ticks),
    Stop(Ticks),
    Discard,
    /// Mixed sound at a media time, from the sound thread.
    Sound(Vec<f32>, Ticks),
    /// The sound thread's last block is sent; whether a wanted source was lost.
    SoundDone(bool),
}

/// To the sound thread.
enum ToSound {
    Start(Ticks),
    Pause(Ticks),
    Resume(Ticks),
    SetSound(bool, bool, Ticks),
    Stop(Ticks),
    Discard,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Toggle {
    Pause,
    Resume,
}

/// A [`PauseClock`] fed pause and resume events ahead of time: each is applied when the
/// timeline being stamped reaches it, so a thread that runs behind real time (sound) leaves
/// out the same span as one that does not (frames).
#[derive(Debug, Clone)]
struct Stamper {
    start: Ticks,
    clock: PauseClock,
    /// Media time at the last pause.
    held: Ticks,
    /// Mirrors `PauseClock::paused_since` so `capture_time_for_media` can invert media time
    /// without widening `PauseClock`'s API.
    paused_since: Option<Ticks>,
    /// Mirrors `PauseClock::paused_total`.
    paused_total: Ticks,
    pending: VecDeque<(Ticks, Toggle)>,
    last_event: Ticks,
}

impl Stamper {
    fn new(start: Ticks) -> Stamper {
        Stamper {
            start,
            clock: PauseClock::start(start),
            held: 0,
            paused_since: None,
            paused_total: 0,
            pending: VecDeque::new(),
            last_event: start,
        }
    }

    /// Queues an event; events keep their order in time.
    fn push(&mut self, at: Ticks, toggle: Toggle) {
        let at = at.max(self.last_event);
        self.last_event = at;
        self.pending.push_back((at, toggle));
    }

    fn next_event_at(&self) -> Option<Ticks> {
        self.pending.front().map(|e| e.0)
    }

    /// Applies the events up to `t`.
    fn advance(&mut self, t: Ticks) {
        while let Some(&(at, toggle)) = self.pending.front()
            && at <= t
        {
            self.pending.pop_front();
            match toggle {
                Toggle::Pause => {
                    if let Some(m) = self.clock.media_time(at) {
                        self.held = m;
                    }
                    if self.paused_since.is_none() {
                        self.paused_since = Some(at.max(self.start));
                    }
                    self.clock.pause(at);
                }
                Toggle::Resume => {
                    if let Some(since) = self.paused_since.take() {
                        self.paused_total += (at - since).max(0);
                    }
                    self.clock.resume(at);
                }
            }
        }
    }

    /// Earliest capture time whose media time reaches `min_media`, or `None` while paused or
    /// when pause/resume events are still pending.
    fn capture_time_for_media(&self, min_media: Ticks) -> Option<Ticks> {
        if self.clock.is_paused() || !self.pending.is_empty() || min_media < 0 {
            return None;
        }
        let t = self
            .start
            .checked_add(self.paused_total)?
            .checked_add(min_media)?;
        debug_assert_eq!(self.clock.media_time(t), Some(min_media));
        Some(t)
    }

    /// Media time of capture time `t`; `None` before the start or while paused.
    fn media_time(&mut self, t: Ticks) -> Option<Ticks> {
        self.advance(t);
        if t < self.start {
            return None;
        }
        self.clock.media_time(t)
    }

    /// Time recorded up to `t`.
    fn elapsed_at(&mut self, t: Ticks) -> Ticks {
        self.advance(t);
        self.peek_elapsed(t)
    }

    /// [`Stamper::elapsed_at`] for a stamper with nothing pending (the owner's).
    fn peek_elapsed(&self, t: Ticks) -> Ticks {
        self.clock
            .media_time(t.max(self.start))
            .unwrap_or(self.held)
    }
}

/// Cap on recycled audio buffer capacity (in `f32` samples, ~256 KB) so an unusually long
/// stall block is freed rather than held for the rest of the recording.
const MAX_RECYCLED_AUDIO_CAP: usize = 65_536;

/// Reads sound from the last read position `pos` up to `until`, cut at each pause and resume
/// before `until`, and hands each kept block to `send` with its media time.
#[cfg(test)]
fn pump(
    capture: &mut AudioCapture,
    st: &mut Stamper,
    pos: &mut Ticks,
    until: Ticks,
    send: &mut dyn FnMut(Vec<f32>, Ticks),
) {
    pump_with(capture, st, pos, until, &mut Vec::new, send);
}

/// Like [`pump`], reusing buffers returned by `take_buf` (`AudioCapture::read_into`) so
/// steady-state recording performs zero heap allocations per audio tick.
fn pump_with(
    capture: &mut AudioCapture,
    st: &mut Stamper,
    pos: &mut Ticks,
    until: Ticks,
    take_buf: &mut dyn FnMut() -> Vec<f32>,
    send: &mut dyn FnMut(Vec<f32>, Ticks),
) {
    loop {
        let next = st.next_event_at().filter(|&e| e <= until);
        let end = next.unwrap_or(until);
        if end > *pos {
            let from = *pos;
            *pos = end;
            if let Some(m) = st.media_time(from) {
                let mut samples = take_buf();
                capture.read_into(end, &mut samples);
                if !samples.is_empty() {
                    send(samples, m);
                }
            } else {
                capture.discard_until(end);
            }
        }
        match next {
            Some(e) => st.advance(e),
            None => break,
        }
    }
}

fn publish(slot: &Mutex<AudioSourceState>, state: AudioSourceState) {
    *slot.lock().unwrap_or_else(PoisonError::into_inner) = state;
}

/// The sound thread: opens the sources (blocking up to 2 s each), reads [`READ_BEHIND`]
/// behind real time and sends the sound, pauses cut out, to the frame thread; at Stop one
/// final read up to the stop time.
fn sound_thread(
    mut capture: AudioCapture,
    rx: Receiver<ToSound>,
    out: Sender<ToFrames>,
    recycle: Receiver<Vec<f32>>,
    mic: Arc<Mutex<AudioSourceState>>,
) {
    let mut st: Option<Stamper> = None;
    let mut pos: Ticks = 0;
    let mut stop_at: Option<Ticks> = None;
    let mut take_buf = || recycle.try_recv().unwrap_or_default();
    let mut send = |v: Vec<f32>, m: Ticks| {
        let _ = out.send(ToFrames::Sound(v, m));
    };
    loop {
        let first = match rx.recv_timeout(SOUND_STEP) {
            Ok(m) => Some(m),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => return,
        };
        for m in first.into_iter().chain(rx.try_iter()) {
            match m {
                ToSound::Start(at) => {
                    // Sound from before the start is thrown away.
                    capture.discard_until(at);
                    pos = at;
                    st = Some(Stamper::new(at));
                }
                ToSound::Pause(at) => st.iter_mut().for_each(|s| s.push(at, Toggle::Pause)),
                ToSound::Resume(at) => st.iter_mut().for_each(|s| s.push(at, Toggle::Resume)),
                ToSound::SetSound(system, microphone, at) => {
                    capture.set_enabled_at(system, microphone, at)
                }
                ToSound::Stop(at) => stop_at = Some(stop_at.map_or(at, |s: Ticks| s.min(at))),
                ToSound::Discard => return,
            }
        }
        publish(&mic, capture.microphone_state());
        let Some(s) = st.as_mut() else {
            if stop_at.is_some() {
                let _ = out.send(ToFrames::SoundDone(false));
                return;
            }
            // Armed: keep the captured sound from piling up.
            capture.discard_until(audio::now() - READ_BEHIND);
            continue;
        };
        let Some(mut at) = stop_at else {
            pump_with(
                &mut capture,
                s,
                &mut pos,
                audio::now() - READ_BEHIND,
                &mut take_buf,
                &mut send,
            );
            continue;
        };
        // Wait for the last packets, until every source's sound reaches the stop time; an
        // earlier stop (the frame thread's) still counts.
        let waited_from = Instant::now();
        capture.hurry();
        // The capture threads wake at once and drain in microseconds: wait for that without
        // a timed wait (a timer tick could be longer than the whole drain).
        let spin_until = Instant::now() + HURRY_SPIN;
        while !capture.settled() && Instant::now() < spin_until {
            std::thread::yield_now();
        }
        loop {
            let wait = at + STOP_SETTLE - audio::now();
            if wait <= 0 || capture.caught_up(at, STOP_QUIET) {
                break;
            }
            match rx.recv_timeout(ticks_to_duration(wait.min(STOP_POLL))) {
                Ok(ToSound::Stop(t)) => at = at.min(t),
                Ok(ToSound::Discard) => return,
                Ok(_) | Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    std::thread::sleep(ticks_to_duration(wait.min(STOP_POLL)));
                }
            }
        }
        tracing::info!(
            ms = waited_from.elapsed().as_millis() as u64,
            "recording stop: the last sound is in"
        );
        pump_with(&mut capture, s, &mut pos, at, &mut take_buf, &mut send);
        let _ = out.send(ToFrames::SoundDone(capture.lost_sound()));
        return;
    }
}

fn ticks_to_duration(t: Ticks) -> Duration {
    Duration::from_nanos(u64::try_from(t.max(0)).unwrap_or(0) * 100)
}

/// What the frame thread sees.
enum Event<F> {
    Frame(F),
    Closed,
    DisplayLost,
    Other,
}

/// Frames for the frame thread: the Graphics Capture source, or a script in tests.
trait Feed {
    type Frame;
    fn next(&mut self, timeout_ms: u32) -> Option<Event<Self::Frame>>;
    /// Like [`Feed::next`], letting the source skip GPU work for frames earlier than
    /// `min_capture_time`; defaults to `next` for test scripts.
    fn next_after(
        &mut self,
        timeout_ms: u32,
        min_capture_time: Option<Ticks>,
    ) -> Option<Event<Self::Frame>> {
        let _ = min_capture_time;
        self.next(timeout_ms)
    }
    /// Like [`Feed::next`] while recording is paused; defaults to `next` for test scripts.
    fn next_paused(&mut self, timeout_ms: u32) -> Option<Event<Self::Frame>> {
        self.next(timeout_ms)
    }
    /// A frame inside a pause must never be repeated with a newer timestamp.
    fn forget_last(&mut self) {}
    fn capture_time(frame: &Self::Frame) -> Ticks;
}

impl Feed for Source {
    type Frame = SourceFrame;

    fn next(&mut self, timeout_ms: u32) -> Option<Event<SourceFrame>> {
        Source::next(self, timeout_ms).map(map_source_event)
    }

    fn next_after(
        &mut self,
        timeout_ms: u32,
        min_capture_time: Option<Ticks>,
    ) -> Option<Event<SourceFrame>> {
        Source::next_after(self, timeout_ms, min_capture_time).map(map_source_event)
    }

    fn next_paused(&mut self, timeout_ms: u32) -> Option<Event<SourceFrame>> {
        Source::next_paused(self, timeout_ms).map(map_source_event)
    }

    fn forget_last(&mut self) {
        Source::forget_last(self);
    }

    fn capture_time(frame: &SourceFrame) -> Ticks {
        frame.capture_time
    }
}

fn map_source_event(e: SourceEvent) -> Event<SourceFrame> {
    match e {
        SourceEvent::Frame(f) => Event::Frame(f),
        SourceEvent::TargetClosed => Event::Closed,
        SourceEvent::DisplayLost => Event::DisplayLost,
        SourceEvent::TargetMinimised | SourceEvent::TargetRestored => Event::Other,
    }
}

/// Where the frame thread writes: the video writer, or a recording stand-in in tests.
trait Out {
    type Frame;
    /// Writes a frame; `false` when the encoder had no room and dropped it.
    fn frame(&mut self, f: &Self::Frame, media: Ticks) -> Result<bool, MediaError>;
    fn sound(&mut self, samples: &[f32], media: Ticks) -> Result<(), MediaError>;
    /// Video samples successfully submitted to the underlying writer so far (including any
    /// flushed during [`Out::finish`]).
    fn video_samples(&self) -> u64;
    /// Closes the file with the final picture held through the elapsed time.
    fn finish(&mut self, through: Ticks) -> Result<(), MediaError>;
    /// Called just before [`Out::finish`] for a clip that is kept: work that can run while
    /// the file is finished starts here.
    fn finishing(&mut self) {}
}

/// How the frame thread ended.
#[derive(Debug)]
enum Ended {
    Kept(Done),
    TooShort,
    Discarded,
}

#[derive(Debug)]
struct Done {
    duration: Ticks,
    written: u64,
    dropped: u64,
    /// `None` when the sound thread's last block never came.
    lost_sound: Option<bool>,
    first_frame_at: Option<Ticks>,
    reason: StopReason,
}

/// How the owner wants the clip ended once it is finished (`Ctx::ending`).
const KEEP: u8 = 0;
/// The `Recorder` was dropped: finish the file, skip the remux (the fragmented clip plays).
const FINISH_ONLY: u8 = 1;
/// Discarded: stop any remux at once and remove the clip and the thumbnail.
const DISCARD: u8 = 2;

/// What the frame thread runs with.
struct Ctx {
    rx: Receiver<ToFrames>,
    sound: Sender<ToSound>,
    /// Returns consumed audio buffers to the sound thread for zero-allocation reuse.
    audio_recycle: Option<Sender<Vec<f32>>>,
    free_bytes: Box<dyn Fn(&Path) -> u64 + Send>,
    path: PathBuf,
    fps: u8,
    /// [`KEEP`], [`FINISH_ONLY`] or [`DISCARD`], set by the owner.
    ending: Arc<EndState>,
    /// The first frame written, for the owner ([`Recorder::first_frame`]).
    first: Arc<Mutex<Option<SharedTexture>>>,
    /// Signalled once when `run` enters the post-stop `sound_done` wait loop.
    #[cfg(test)]
    on_sound_wait: Option<Sender<()>>,
    /// Signalled each time an armed recorder waits after losing the target.
    #[cfg(test)]
    on_countdown_wait: Option<Sender<()>>,
    /// Time already recorded before a script reaches the first disk check.
    #[cfg(test)]
    recorded: Duration,
}

/// A texture handed from the frame thread to the owner.
#[derive(Clone)]
struct SharedTexture(ID3D11Texture2D);

// SAFETY: a Direct3D 11 texture is free-threaded, and the recording's device is
// multithread-protected (`GraphicsDevice::on`); the frame thread never writes to this one
// after it is shared.
unsafe impl Send for SharedTexture {}

/// Why a write failed: the disk is full (Windows said so, or free space is under the
/// limit), a disk write error or missing file (`WriteFailed`), a lost source, or else the
/// encoder.
fn classify(e: &MediaError, free_low: bool, file_present: bool) -> StopReason {
    match e {
        MediaError::DiskFull => StopReason::DiskFull,
        _ if free_low => StopReason::DiskFull,
        MediaError::Disk(_) => StopReason::WriteFailed,
        MediaError::TargetGone => StopReason::TargetClosed,
        MediaError::DisplayLost => StopReason::DisplayLost,
        MediaError::TooSmall => StopReason::TooSmall,
        MediaError::NoMediaFeatures => StopReason::NoMediaFeatures,
        _ if !file_present => StopReason::WriteFailed,
        _ => StopReason::EncoderFailed,
    }
}

/// Specificity order for write/stop errors: `DiskFull` > `Disk` (`WriteFailed`) >
/// `TargetGone`/`DisplayLost` > generic `Encoder` or other errors.
fn error_rank(e: &MediaError) -> u8 {
    match e {
        MediaError::DiskFull => 4,
        MediaError::Disk(_) => 3,
        MediaError::TargetGone
        | MediaError::DisplayLost
        | MediaError::TooSmall
        | MediaError::NoMediaFeatures => 2,
        _ => 1,
    }
}

/// Keeps the more specific error, breaking ties in favor of the earlier one.
fn merge_error(current: &mut Option<MediaError>, next: MediaError) {
    if current
        .as_ref()
        .is_none_or(|existing| error_rank(&next) > error_rank(existing))
    {
        *current = Some(next);
    }
}

/// Specificity order for [`StopReason`], matching [`error_rank`].
fn reason_rank(r: StopReason) -> u8 {
    match r {
        StopReason::DiskFull => 4,
        StopReason::WriteFailed => 3,
        StopReason::TargetClosed
        | StopReason::DisplayLost
        | StopReason::TooSmall
        | StopReason::NoMediaFeatures => 2,
        StopReason::EncoderFailed | StopReason::HelperCrashed => 1,
        StopReason::User => 0,
    }
}

/// A submitted picture need not have reached disk. After a failed finish, count
/// an empty reservation only once the writer has let go. On any uncertainty,
/// keep the file so a late or inaccessible fragment is not deleted.
fn missing_or_empty(path: &Path) -> bool {
    use std::os::windows::fs::OpenOptionsExt;
    use windows::Win32::Storage::FileSystem::FILE_SHARE_READ;

    match std::fs::File::options()
        .read(true)
        .share_mode(FILE_SHARE_READ.0)
        .open(path)
        .and_then(|f| f.metadata())
    {
        Ok(meta) => meta.len() == 0,
        Err(e) => e.kind() == std::io::ErrorKind::NotFound,
    }
}

/// The error for a recording that left no kept clip (zero video samples submitted, or the
/// file is missing or empty after a failed finish), carrying the most specific stop reason through.
fn unkept_error(
    reason: StopReason,
    write_err: Option<MediaError>,
    free_low: bool,
    file_present: bool,
) -> MediaError {
    let classified = write_err
        .as_ref()
        .map(|e| classify(e, free_low, file_present));
    let effective = match (reason, classified) {
        (StopReason::User, Some(c)) => c,
        (StopReason::User, None) => StopReason::EncoderFailed,
        (r, Some(c)) if reason_rank(c) > reason_rank(r) => c,
        (r, _) => r,
    };
    match effective {
        StopReason::TargetClosed => MediaError::TargetGone,
        StopReason::TooSmall => MediaError::TooSmall,
        StopReason::DisplayLost => MediaError::DisplayLost,
        StopReason::DiskFull => MediaError::DiskFull,
        StopReason::WriteFailed => MediaError::Disk(
            write_err
                .map(|e| e.to_string())
                .unwrap_or_else(|| "the recording file could not be written".into()),
        ),
        StopReason::NoMediaFeatures => MediaError::NoMediaFeatures,
        StopReason::User | StopReason::EncoderFailed | StopReason::HelperCrashed => match write_err
        {
            Some(e @ MediaError::Encoder(_)) => e,
            Some(e) => MediaError::Encoder(e.to_string()),
            None => MediaError::Encoder("no video frames were captured".into()),
        },
    }
}

/// Takes every message waiting for the frame thread: pauses and resumes for the stamper,
/// sound for the writer, a stop. `true` when told to discard.
fn take_messages<O: Out>(
    ctx: &Ctx,
    st: &mut Stamper,
    out: &mut O,
    stop: &mut Option<(Ticks, StopReason)>,
    stop_write_err: &mut Option<MediaError>,
    sound_done: &mut Option<bool>,
    on_error: &dyn Fn(&MediaError) -> Option<(Ticks, StopReason)>,
) -> bool {
    loop {
        match ctx.rx.try_recv() {
            Ok(ToFrames::Pause(at)) => st.push(at, Toggle::Pause),
            Ok(ToFrames::Resume(at)) => st.push(at, Toggle::Resume),
            Ok(ToFrames::Stop(at)) => {
                stop.get_or_insert((at, StopReason::User));
            }
            Ok(ToFrames::Discard) => return true,
            Ok(ToFrames::Sound(v, m)) => {
                if let Err(e) = out.sound(&v, m) {
                    if stop.is_none() {
                        *stop = on_error(&e);
                    } else {
                        tracing::warn!("sound write after stop failed: {e}");
                        merge_error(stop_write_err, e);
                    }
                }
                if let Some(pool) = ctx.audio_recycle.as_ref()
                    && v.capacity() <= MAX_RECYCLED_AUDIO_CAP
                {
                    let _ = pool.send(v);
                }
            }
            Ok(ToFrames::SoundDone(lost)) => *sound_done = Some(lost),
            Ok(ToFrames::Start(..)) => {}
            Err(TryRecvError::Empty) => return false,
            // The owner is gone without a word: stop and keep the file.
            Err(TryRecvError::Disconnected) => {
                stop.get_or_insert((audio::now(), StopReason::User));
                return false;
            }
        }
    }
}

/// What the frame thread saw of the source while the encoder was made.
struct Primed<F> {
    /// The newest frame.
    held: Option<F>,
    /// The target closed or its display went.
    gone: Option<StopReason>,
}

impl<F> Default for Primed<F> {
    fn default() -> Self {
        Primed {
            held: None,
            gone: None,
        }
    }
}

/// Takes every frame the source sends until `ready` says the encoder is made, keeping the
/// newest. Graphics Capture's pool has two buffers and captures nothing while both are full,
/// so a pool left alone during the set-up would lose any change after its first frames, and
/// frame 0 would show the screen from before it. Each wait on the source is ended at once by
/// the encoder thread when it is done (an `Interrupter`), so the encoder's end is seen without
/// waiting for the timer's tick; `PRIME_WAIT_MS` only bounds a wait nobody ends.
fn prime<F: Feed>(feed: &mut F, ready: impl Fn() -> bool) -> Primed<F::Frame> {
    let mut p = Primed::default();
    // A lost source has no more frames. The caller joins the encoder thread next.
    while p.gone.is_none() && !ready() {
        match feed.next(PRIME_WAIT_MS) {
            Some(Event::Frame(f)) => p.held = Some(f),
            Some(Event::Closed) => p.gone = Some(StopReason::TargetClosed),
            Some(Event::DisplayLost) => p.gone = Some(StopReason::DisplayLost),
            Some(Event::Other) | None => {}
        }
    }
    p
}

/// The frame thread's work from the countdown to the closed file: holds the newest frame
/// while armed, writes frames at their media times once started, follows pauses, writes the
/// sound the sound thread sends, checks free space, stops on Stop or by itself, waits for the
/// last sound and finishes the file.
fn run<F: Feed, O: Out<Frame = F::Frame>>(
    feed: &mut F,
    out: &mut O,
    ctx: &Ctx,
    primed: Primed<F::Frame>,
) -> Result<Ended, MediaError> {
    let frame_ticks = frame_duration(ctx.fps);
    let timeout_ms = u32::try_from(frame_ticks / 10_000).unwrap_or(16).max(1);
    // Armed: keep the newest frame, the screen as it is at the start.
    let mut held: Option<F::Frame> = primed.held;
    // One read can straddle Start and Pause. Keep its predecessor until the
    // first post-start picture is checked, before the texture ring can wrap.
    let mut previous = None;
    let mut sound_done: Option<bool> = None;
    // The target closed or its display went during the countdown. The source says so again
    // on every call at once, so it is no longer polled; the recording stops at the start.
    let mut gone: Option<StopReason> = primed.gone;
    let (start, on_stop) = loop {
        let msg = if gone.is_some() {
            // Only a message (or disconnection) can advance this countdown now.
            #[cfg(test)]
            if let Some(waiting) = &ctx.on_countdown_wait {
                let _ = waiting.send(());
            }
            match ctx.rx.recv() {
                Ok(m) => Some(m),
                Err(_) => return Ok(Ended::Discarded),
            }
        } else {
            match ctx.rx.try_recv() {
                Ok(m) => Some(m),
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => return Ok(Ended::Discarded),
            }
        };
        match msg {
            Some(ToFrames::Start(at, cb)) => break (at, cb),
            Some(ToFrames::SoundDone(lost)) => sound_done = Some(lost),
            Some(ToFrames::Discard | ToFrames::Stop(_)) => return Ok(Ended::Discarded),
            Some(_) | None => {}
        }
        if gone.is_none() {
            match feed.next(timeout_ms) {
                Some(Event::Frame(f)) => previous = held.replace(f),
                Some(Event::Closed) => gone = Some(StopReason::TargetClosed),
                Some(Event::DisplayLost) => gone = Some(StopReason::DisplayLost),
                Some(Event::Other) | None => {}
            }
        }
    };

    // Stop at the first post-start picture, including one already returned
    // by the armed read. Its predecessor still shows the screen at Start.
    if gone.is_none() && held.as_ref().is_none_or(|f| F::capture_time(f) < start) {
        for _ in 0..START_DRAIN {
            match feed.next(0) {
                Some(Event::Frame(f)) => {
                    let newer = F::capture_time(&f) >= start;
                    previous = held.replace(f);
                    if newer {
                        break;
                    }
                }
                Some(Event::Closed) => gone = Some(StopReason::TargetClosed),
                Some(Event::DisplayLost) => gone = Some(StopReason::DisplayLost),
                Some(Event::Other) => continue,
                None => break,
            }
            if gone.is_some() {
                break;
            }
        }
    }

    let mut st = Stamper::new(start);
    let fps = i128::from(ctx.fps);
    let tps = i128::from(TICKS_PER_SECOND);
    let mut last_slot: Option<i64> = None;
    let (mut accepted, mut dropped) = (0u64, 0u64);
    let mut first_frame_at: Option<Ticks> = None;
    // The newest frame written (frame 0 included): written again at Stop, so a still screen
    // at the end does not cut the video track short.
    let mut latest: Option<F::Frame> = None;
    let mut next_free = Instant::now() + FREE_CHECK_EVERY;
    #[cfg(test)]
    {
        next_free -= ctx.recorded;
    }
    let folder = ctx.path.parent().unwrap_or(Path::new("")).to_path_buf();
    let free_low = || (ctx.free_bytes)(&folder) < MIN_FREE_BYTES;
    let failed = |e: &MediaError| {
        tracing::warn!("recording write failed: {e}");
        classify(e, free_low(), ctx.path.exists())
    };
    let stop_by_itself = |reason: StopReason| {
        let at = audio::now();
        tracing::info!(?reason, "the recording stops by itself");
        let _ = ctx.sound.send(ToSound::Stop(at));
        on_stop(reason);
        Some((at, reason))
    };
    let on_error = |e: &MediaError| stop_by_itself(failed(e));
    let mut stop: Option<(Ticks, StopReason)> = gone.and_then(&stop_by_itself);
    let mut stop_write_err: Option<MediaError> = None;
    // Writes one frame at most once per frame slot, as the writer would.
    let mut write = |out: &mut O,
                     last_slot: &mut Option<i64>,
                     f: &F::Frame,
                     media: Ticks|
     -> Result<(), MediaError> {
        let slot = ((i128::from(media.max(0)) * fps + tps / 2) / tps) as i64;
        if last_slot.is_some_and(|l| slot <= l) {
            return Ok(());
        }
        if out.frame(f, media)? {
            accepted += 1;
            *last_slot = Some(slot);
            first_frame_at.get_or_insert(F::capture_time(f) - start);
        } else {
            dropped += 1;
        }
        Ok(())
    };

    // As in the recording loop, apply commands that arrived during the read
    // before submitting pixels. A minimised repeat must not reuse a rejected frame.
    if let Some(t) = held.as_ref().map(F::capture_time)
        && t >= start
    {
        if take_messages(
            ctx,
            &mut st,
            out,
            &mut stop,
            &mut stop_write_err,
            &mut sound_done,
            &on_error,
        ) {
            return Ok(Ended::Discarded);
        }
        if stop.is_some_and(|(at, _)| t >= at) || st.media_time(t).is_none() {
            feed.forget_last();
            held = previous.take().filter(|f| F::capture_time(f) < start);
        }
    }
    drop(previous);

    // With no safe picture yet, the first eligible one to come is frame 0.
    let mut opened = false;
    // Where the last frame from before the start that came after frame 0 went in.
    let mut late_media: Ticks = 0;
    if let Some(h) = held.take() {
        opened = true;
        if let Err(e) = write(out, &mut last_slot, &h, 0) {
            if stop.is_none() {
                stop = stop_by_itself(failed(&e));
            } else {
                tracing::warn!("frame 0 write after stop failed: {e}");
                merge_error(&mut stop_write_err, e);
            }
        }
        latest = Some(h);
    }

    while stop.is_none() {
        if take_messages(
            ctx,
            &mut st,
            out,
            &mut stop,
            &mut stop_write_err,
            &mut sound_done,
            &on_error,
        ) {
            return Ok(Ended::Discarded);
        }
        if stop.is_some() {
            break;
        }
        if Instant::now() >= next_free {
            next_free += FREE_CHECK_EVERY;
            if free_low() {
                stop = stop_by_itself(StopReason::DiskFull);
                break;
            }
        }
        // The clock advances only when we stamp a frame. A queued Resume
        // needs an ordinary read now, or the throttle can drop the only update
        // that would advance that clock past the pause.
        let event = if st.clock.is_paused() && st.pending.is_empty() {
            feed.next_paused(timeout_ms)
        } else {
            // Once frame 0 is written and a post-start frame has been seen, frames earlier
            // than the next open slot's minimum capture time would only be dropped by
            // `slot <= last_slot` below; pass that floor so `Source` skips their GPU work.
            let min_capture_time = if opened
                && ctx.fps > 0
                && latest.as_ref().is_some_and(|l| F::capture_time(l) >= start)
            {
                last_slot
                    .and_then(|last| u64::try_from(last).ok())
                    .and_then(|last| last_time_of(last, ctx.fps).checked_add(1))
                    .and_then(|next_media| st.capture_time_for_media(next_media))
            } else {
                None
            };
            feed.next_after(timeout_ms, min_capture_time)
        };
        // A pause, resume or stop asked while the source waited counts before this frame is
        // stamped.
        if take_messages(
            ctx,
            &mut st,
            out,
            &mut stop,
            &mut stop_write_err,
            &mut sound_done,
            &on_error,
        ) {
            return Ok(Ended::Discarded);
        }
        let wrote = match event {
            Some(Event::Frame(f)) => {
                let t = F::capture_time(&f);
                if stop.is_some_and(|(at, _)| t >= at) {
                    Ok(())
                } else if opened && t < start {
                    // Captured before the start but handed over after frame 0 went in (the
                    // capture's delivery latency): newer than frame 0, it is the screen at the
                    // start, so it follows frame 0 at the next frame slot. Older ones go.
                    if latest.as_ref().is_some_and(|l| F::capture_time(l) < t) {
                        late_media += frame_ticks;
                        let wrote = write(out, &mut last_slot, &f, late_media);
                        latest = Some(f);
                        wrote
                    } else {
                        Ok(())
                    }
                } else if let Some(media) = if t < start { Some(0) } else { st.media_time(t) } {
                    // The first eligible frame opens the recording at zero.
                    let wrote = write(out, &mut last_slot, &f, if opened { media } else { 0 });
                    opened = true;
                    latest = Some(f);
                    wrote
                } else {
                    // A long pause can overwrite every slot of the texture ring.
                    // Neither Stop nor a minimised timeout may replay those pixels.
                    latest = None;
                    feed.forget_last();
                    Ok(())
                }
            }
            Some(Event::Closed | Event::DisplayLost) if stop.is_some() => Ok(()),
            Some(Event::Closed) => {
                stop = stop_by_itself(StopReason::TargetClosed);
                Ok(())
            }
            Some(Event::DisplayLost) => {
                stop = stop_by_itself(StopReason::DisplayLost);
                Ok(())
            }
            Some(Event::Other) | None => Ok(()),
        };
        if let Err(e) = wrote {
            if stop.is_none() {
                stop = stop_by_itself(failed(&e));
            } else {
                tracing::warn!("frame write after stop failed: {e}");
                merge_error(&mut stop_write_err, e);
            }
        }
    }

    let Some((at, reason)) = stop else {
        return Ok(Ended::Discarded);
    };
    let duration = st.elapsed_at(at);
    if !st.clock.is_paused()
        && let Some(f) = latest
        && let Err(e) = write(out, &mut last_slot, &f, (duration - frame_ticks).max(0))
    {
        tracing::warn!("the last frame was not written: {e}");
        merge_error(&mut stop_write_err, e);
    }
    let stopping = Instant::now();
    let deadline = stopping + SOUND_DONE_WAIT;
    #[cfg(test)]
    if sound_done.is_none()
        && let Some(tx) = &ctx.on_sound_wait
    {
        let _ = tx.send(());
    }
    while sound_done.is_none() {
        let left = deadline.saturating_duration_since(Instant::now());
        match ctx.rx.recv_timeout(left) {
            Ok(ToFrames::Sound(v, m)) => {
                if let Err(e) = out.sound(&v, m) {
                    tracing::warn!("the last sound was not written: {e}");
                    merge_error(&mut stop_write_err, e);
                }
            }
            Ok(ToFrames::SoundDone(lost)) => sound_done = Some(lost),
            Ok(ToFrames::Discard) => return Ok(Ended::Discarded),
            Ok(_) => {}
            Err(_) => {
                tracing::warn!("the sound thread did not finish in time");
                break;
            }
        }
    }
    let sound_ms = stopping.elapsed().as_millis() as u64;
    if duration >= TOO_SHORT && accepted > 0 && ctx.ending.mode.load(Ordering::SeqCst) == KEEP {
        out.finishing();
    }
    let finalizing = Instant::now();
    let finished = out.finish(duration);
    let video_samples = out.video_samples();
    tracing::info!(
        sound_ms,
        finalize_ms = finalizing.elapsed().as_millis() as u64,
        video_samples,
        "recording stop: the file is finished"
    );
    if duration < TOO_SHORT {
        return Ok(Ended::TooShort);
    }
    if video_samples == 0 {
        if let Err(e) = finished {
            merge_error(&mut stop_write_err, e);
        }
        return Err(unkept_error(
            reason,
            stop_write_err,
            free_low(),
            ctx.path.exists(),
        ));
    }
    let mut final_reason = reason;
    if let Err(e) = finished {
        // A fragmented file plays up to its last fragment: keep it if it is there.
        tracing::warn!("finishing the clip failed: {e}");
        merge_error(&mut stop_write_err, e);
        if missing_or_empty(&ctx.path) {
            return Err(unkept_error(reason, stop_write_err, free_low(), false));
        }
    }
    // A successful close cannot restore a picture or sound block rejected at Stop.
    if let Some(err) = &stop_write_err {
        let classified = classify(err, free_low(), true);
        if reason_rank(classified) > reason_rank(final_reason) {
            final_reason = classified;
        }
    }
    Ok(Ended::Kept(Done {
        duration,
        written: video_samples,
        dropped,
        lost_sound: sound_done,
        first_frame_at,
        reason: final_reason,
    }))
}

/// The first frame read back from the graphics card: BGRA rows, `stride` bytes apart.
struct Picture {
    bgra: Vec<u8>,
    stride: usize,
    size: Size,
}

/// The video writer, keeping a copy of the first frame for the thumbnail.
struct WriterOut {
    writer: Option<VideoWriter>,
    /// Video samples actually submitted, preserved once `writer` is consumed by [`Out::finish`].
    video_samples: u64,
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    /// A copy of the first frame written, shared with the owner as well.
    first: Option<(ID3D11Texture2D, Size)>,
    shared: Arc<Mutex<Option<SharedTexture>>>,
    thumbnail_path: PathBuf,
    /// The thumbnail being written ([`Out::finishing`]).
    thumbnail: Option<JoinHandle<Result<(), String>>>,
}

impl WriterOut {
    fn new(
        writer: VideoWriter,
        g: &GraphicsDevice,
        shared: Arc<Mutex<Option<SharedTexture>>>,
        thumbnail_path: PathBuf,
    ) -> Result<WriterOut, MediaError> {
        let device = g.device().clone();
        // SAFETY: a plain getter on a live device.
        let context = unsafe { device.GetImmediateContext() }
            .map_err(|e| dev_err("GetImmediateContext", &e))?;
        Ok(WriterOut {
            writer: Some(writer),
            video_samples: 0,
            device,
            context,
            first: None,
            shared,
            thumbnail_path,
            thumbnail: None,
        })
    }

    fn keep_first(&mut self, t: &ID3D11Texture2D) -> Result<(), MediaError> {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: a plain getter on a live texture.
        unsafe { t.GetDesc(&mut desc) };
        desc.Usage = D3D11_USAGE_DEFAULT;
        desc.BindFlags = D3D11_BIND_SHADER_RESOURCE.0 as u32;
        desc.CPUAccessFlags = 0;
        // Shareable across D3D11 devices so the UI renderer can open the stand-in frame
        // without sharing a D3D11 device with the recorder; falls back to unshared if a
        // software adapter rejects legacy shared textures.
        desc.MiscFlags = D3D11_RESOURCE_MISC_SHARED.0 as u32;
        let copy = match texture_like(&self.device, &desc) {
            Ok(c) => c,
            Err(_) => {
                desc.MiscFlags = 0;
                texture_like(&self.device, &desc)?
            }
        };
        // SAFETY: both textures are live on this device with the same size and format.
        unsafe { self.context.CopyResource(&copy, t) };
        if desc.MiscFlags != 0 {
            wait_gpu_fence(&self.device, &self.context);
        } else {
            // SAFETY: plain call on a live immediate context.
            unsafe { self.context.Flush() };
        }
        let size = Size {
            w: desc.Width,
            h: desc.Height,
        };
        *self.shared.lock().unwrap_or_else(PoisonError::into_inner) =
            Some(SharedTexture(copy.clone()));
        self.first = Some((copy, size));
        Ok(())
    }

    /// The first frame's pixels, read back now (GPU-downscaled to `THUMBNAIL_MAX` when
    /// larger, avoiding a 33 MB 4K staging copy and CPU box-filter at Stop).
    fn first_frame(&self) -> Option<Picture> {
        let (first, size) = self.first.as_ref()?;
        let target_size = fit_inside(*size, THUMBNAIL_MAX);
        let (source_tex, read_size) = if target_size != *size {
            match gpu_downscale_bgra(&self.device, first, *size, target_size) {
                Ok(small) => (small, target_size),
                Err(e) => {
                    tracing::debug!(
                        "GPU thumbnail downscale unavailable ({e}); reading full frame"
                    );
                    (first.clone(), *size)
                }
            }
        } else {
            (first.clone(), *size)
        };
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: a plain getter on a live texture.
        unsafe { source_tex.GetDesc(&mut desc) };
        desc.Usage = D3D11_USAGE_STAGING;
        desc.BindFlags = 0;
        desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
        desc.MiscFlags = 0;
        let staging = match texture_like(&self.device, &desc) {
            Ok(t) => t,
            Err(e) => {
                tracing::warn!("the first frame could not be read back: {e}");
                return None;
            }
        };
        // SAFETY: both textures are live on this device with the same size and format.
        unsafe { self.context.CopyResource(&staging, &source_tex) };
        let staging = &staging;
        let mut m = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: the staging texture is BGRA at `read_size`; `RowPitch * Height` bytes are
        // readable while it is mapped, and it is unmapped right after the copy.
        unsafe {
            if let Err(e) = self
                .context
                .Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut m))
            {
                tracing::warn!("the first frame could not be read back: {e}");
                return None;
            }
            let pitch = m.RowPitch as usize;
            let row_bytes = read_size.w as usize * 4;
            let bgra = if !m.pData.is_null() && pitch >= row_bytes {
                let len = pitch * read_size.h as usize;
                Some(std::slice::from_raw_parts(m.pData.cast::<u8>(), len).to_vec())
            } else {
                None
            };
            self.context.Unmap(staging, 0);
            bgra.map(|bgra| Picture {
                bgra,
                stride: pitch,
                size: read_size,
            })
        }
    }
}

/// Issues a one-shot `D3D11_QUERY_EVENT` and waits (bounded at 50 ms) so prior GPU writes on
/// `context` are globally coherent across D3D11 devices on the same adapter.
fn wait_gpu_fence(device: &ID3D11Device, context: &ID3D11DeviceContext) {
    let desc = D3D11_QUERY_DESC {
        Query: D3D11_QUERY_EVENT,
        MiscFlags: 0,
    };
    let mut query = None;
    // SAFETY: `device` and `context` are live; `desc`/`query` and `done` are valid locals.
    unsafe {
        if device.CreateQuery(&desc, Some(&mut query)).is_ok()
            && let Some(q) = query
        {
            context.End(&q);
            context.Flush();
            let mut done = 0i32;
            let deadline = Instant::now() + Duration::from_millis(50);
            let mut spins = 0u32;
            while context
                .GetData(&q, Some((&raw mut done).cast()), size_of::<i32>() as u32, 0)
                .is_ok()
                && done == 0
            {
                spins += 1;
                if spins <= 16 {
                    std::hint::spin_loop();
                } else {
                    if Instant::now() >= deadline {
                        break;
                    }
                    std::thread::yield_now();
                }
            }
        } else {
            context.Flush();
        }
    }
}

/// Scales BGRA texture `src` (`from`) down to `to` on `device` using the embedded shader
/// converter so thumbnail readback transfers ~1 MB instead of 33 MB at 4K.
fn gpu_downscale_bgra(
    device: &ID3D11Device,
    src: &ID3D11Texture2D,
    from: Size,
    to: Size,
) -> Result<ID3D11Texture2D, MediaError> {
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    // SAFETY: plain getter on a live texture.
    unsafe { src.GetDesc(&mut desc) };
    desc.Width = to.w;
    desc.Height = to.h;
    desc.Usage = D3D11_USAGE_DEFAULT;
    desc.BindFlags = D3D11_BIND_RENDER_TARGET.0 as u32;
    desc.CPUAccessFlags = 0;
    desc.MiscFlags = 0;
    let dst = texture_like(device, &desc)?;
    let srv = crate::convert::shader_view(device, src)?;
    let rtv = crate::convert::target_view(device, &dst)?;
    let conv = crate::convert::Converter::new(device)?;
    let src_rect = Rect {
        left: 0,
        top: 0,
        right: from.w as i32,
        bottom: from.h as i32,
    };
    let dst_rect = Rect {
        left: 0,
        top: 0,
        right: to.w as i32,
        bottom: to.h as i32,
    };
    conv.draw(&srv, (from.w, from.h), src_rect, &rtv, dst_rect, None);
    Ok(dst)
}

impl Out for WriterOut {
    type Frame = SourceFrame;

    fn frame(&mut self, f: &SourceFrame, media: Ticks) -> Result<bool, MediaError> {
        let w = self.writer.as_mut().ok_or(MediaError::Cancelled)?;
        let before = w.dropped_busy();
        w.write_frame(f, media)?;
        let taken = w.dropped_busy() == before;
        if taken
            && self.first.is_none()
            && let Err(e) = self.keep_first(&f.texture)
        {
            tracing::warn!("no thumbnail: {e}");
        }
        Ok(taken)
    }

    fn sound(&mut self, samples: &[f32], media: Ticks) -> Result<(), MediaError> {
        match self.writer.as_mut() {
            Some(w) => w.write_audio(samples, media),
            None => Ok(()),
        }
    }

    fn video_samples(&self) -> u64 {
        self.writer
            .as_ref()
            .map_or(self.video_samples, VideoWriter::video_samples)
    }

    fn finish(&mut self, through: Ticks) -> Result<(), MediaError> {
        match self.writer.take() {
            Some(w) => {
                let (result, samples) = w.finish_counting_at(through);
                self.video_samples = samples;
                result
            }
            None => Ok(()),
        }
    }

    /// The thumbnail is written on a thread of its own while the file is finished.
    fn finishing(&mut self) {
        let Some(p) = self.first_frame() else {
            return;
        };
        let path = self.thumbnail_path.clone();
        self.thumbnail = std::thread::Builder::new()
            .name("facet-rec-thumbnail".into())
            .spawn(move || write_thumbnail(&p, &path))
            .ok();
    }
}

/// Opens `texture` on `target`: returns a clone directly when `texture` already lives on
/// `target`, or opens its legacy DXGI shared handle (`D3D11_RESOURCE_MISC_SHARED`) on
/// `target` when the two devices are separate. Returns `None` if the texture is not shared
/// or the target adapter refuses it.
pub(crate) fn open_texture_on(
    texture: &ID3D11Texture2D,
    target: &ID3D11Device,
) -> Option<ID3D11Texture2D> {
    // SAFETY: plain getter on a live texture.
    let src_device = unsafe { texture.GetDevice() }.ok()?;
    if src_device.as_raw() == target.as_raw() {
        return Some(texture.clone());
    }
    let resource: IDXGIResource = texture.cast().ok()?;
    // SAFETY: `resource` is a live DXGI resource; legacy shared handles are not closed with
    // `CloseHandle` and stay valid while `texture` lives (which it does through this call).
    let handle = unsafe { resource.GetSharedHandle() }.ok()?;
    if handle.is_invalid() {
        return None;
    }
    let mut opened: Option<ID3D11Texture2D> = None;
    // SAFETY: `target` is a live D3D11 device, `handle` is a valid shared handle from
    // `texture` above, and `opened` is a live out pointer.
    unsafe { target.OpenSharedResource(handle, &mut opened) }.ok()?;
    opened
}

/// A new texture made from `desc`.
fn texture_like(
    device: &ID3D11Device,
    desc: &D3D11_TEXTURE2D_DESC,
) -> Result<ID3D11Texture2D, MediaError> {
    let mut t = None;
    // SAFETY: the description is valid and the out pointer lives through the call.
    unsafe { device.CreateTexture2D(desc, None, Some(&mut t)) }
        .map_err(|e| dev_err("CreateTexture2D", &e))?;
    t.ok_or(MediaError::Unsupported("no texture"))
}

/// The largest size with `src`'s aspect ratio inside `max`; `src` itself when it fits.
fn fit_inside(src: Size, max: Size) -> Size {
    if src.w <= max.w && src.h <= max.h {
        return src;
    }
    let (sw, sh) = (u64::from(src.w), u64::from(src.h));
    let (mw, mh) = (u64::from(max.w), u64::from(max.h));
    let (w, h) = if mw * sh <= mh * sw {
        (mw, (sh * mw + sw / 2) / sw)
    } else {
        ((sw * mh + sh / 2) / sh, mh)
    };
    Size {
        w: u32::try_from(w.max(1)).unwrap_or(1),
        h: u32::try_from(h.max(1)).unwrap_or(1),
    }
}

#[inline]
fn div_round_u8(sum: u32, half: u32, c: u32, recip: u64) -> u8 {
    // For c < 4096 and sum <= 255 * c, (sum + c/2) * ceil(2^32 / c) >> 32 equals (sum + c/2) / c.
    if c < 4096 {
        ((u64::from(sum + half) * recip) >> 32) as u8
    } else {
        ((sum + half) / c) as u8
    }
}

/// `p` scaled to `to` (not larger than `p`) as RGB rows: each pixel the average of the
/// pixels it covers.
fn downscale_rgb(p: &Picture, to: Size) -> Vec<u8> {
    let (sw, sh) = (p.size.w as usize, p.size.h as usize);
    let (dw, dh) = (to.w as usize, to.h as usize);
    let mut out = Vec::with_capacity(dw * dh * 3);
    if sw == 0
        || sh == 0
        || dw == 0
        || dh == 0
        || p.stride < sw * 4
        || p.bgra.len() < (sh - 1) * p.stride + sw * 4
    {
        return out;
    }
    if sw == dw && sh == dh {
        // Fast 1:1 BGRA -> RGB swizzle (GPU-downscaled or already small enough).
        out.resize(dw * dh * 3, 0);
        for (src, dst) in p.bgra.chunks(p.stride).zip(out.chunks_exact_mut(dw * 3)) {
            let pixels = src.as_chunks::<4>().0;
            for (px, rgb) in pixels.iter().zip(dst.as_chunks_mut::<3>().0) {
                *rgb = [px[2], px[1], px[0]];
            }
        }
        return out;
    }
    out.resize(dw * dh * 3, 0);
    let span = |i: usize, n: usize, len: usize| {
        let a = i * len / n;
        (a, ((i + 1) * len / n).max(a + 1).min(len))
    };
    let x_spans: Vec<(usize, usize)> = (0..dw).map(|x| span(x, dw, sw)).collect();
    let min_xw = x_spans.iter().map(|&(a, b)| b - a).min().unwrap_or(1) as u32;
    let max_xw = x_spans.iter().map(|&(a, b)| b - a).max().unwrap_or(1) as u32;
    let mut sums = vec![[0u32; 3]; dw];
    for (y, dst_row) in out.chunks_exact_mut(dw * 3).enumerate() {
        let (y0, y1) = span(y, dh, sh);
        sums.fill([0; 3]);
        for row in y0..y1 {
            let pixels = p.bgra[row * p.stride..row * p.stride + sw * 4]
                .as_chunks::<4>()
                .0;
            for (s, &(x0, x1)) in sums.iter_mut().zip(&x_spans) {
                let (mut r, mut g, mut b) = (s[0], s[1], s[2]);
                for px in &pixels[x0..x1] {
                    r += u32::from(px[2]);
                    g += u32::from(px[1]);
                    b += u32::from(px[0]);
                }
                *s = [r, g, b];
            }
        }
        let rows = (y1 - y0) as u32;
        let c_lo = (min_xw * rows).max(1);
        let c_hi = (max_xw * rows).max(1);
        let r_lo = (1u64 << 32).div_ceil(u64::from(c_lo));
        let r_hi = (1u64 << 32).div_ceil(u64::from(c_hi));
        for ((s, &(x0, x1)), rgb) in sums
            .iter()
            .zip(&x_spans)
            .zip(dst_row.as_chunks_mut::<3>().0)
        {
            let xw = (x1 - x0) as u32;
            let (c, recip) = if xw == min_xw {
                (c_lo, r_lo)
            } else if xw == max_xw {
                (c_hi, r_hi)
            } else {
                let c = (xw * rows).max(1);
                (c, (1u64 << 32).div_ceil(u64::from(c)))
            };
            let half = c / 2;
            *rgb = [
                div_round_u8(s[0], half, c, recip),
                div_round_u8(s[1], half, c, recip),
                div_round_u8(s[2], half, c, recip),
            ];
        }
    }
    out
}

/// Writes `p` fitted inside [`THUMBNAIL_MAX`] as a PNG at `path`.
fn write_thumbnail(p: &Picture, path: &Path) -> Result<(), String> {
    let size = fit_inside(p.size, THUMBNAIL_MAX);
    let rgb = downscale_rgb(p, size);
    let mut png_bytes = Vec::with_capacity(rgb.len() / 2);
    let mut encoder = png::Encoder::new(&mut png_bytes, size.w, size.h);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    // Internal notification/card thumbnail: fast fdeflate + Paeth matches `notify.rs::hero_png`.
    encoder.set_deflate_compression(png::DeflateCompression::FdeflateUltraFast);
    encoder.set_filter(png::Filter::Paeth);
    let mut writer = encoder.write_header().map_err(|e| e.to_string())?;
    writer.write_image_data(&rgb).map_err(|e| e.to_string())?;
    writer.finish().map_err(|e| e.to_string())?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    std::fs::write(path, png_bytes).map_err(|e| e.to_string())
}

/// The remux's time limit: 15 s, plus 1 s per 20 MB.
fn remux_timeout(bytes: u64) -> Duration {
    Duration::from_secs(15 + bytes / (20 * 1024 * 1024))
}

/// How the remux at Stop went.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Remux {
    Done,
    /// Not tried: the disk has no room for the copy; the fragmented clip is kept.
    Skipped,
    /// Not done or given up because the owner asked (dropped or discarded).
    Cancelled,
    /// Tried and failed; the fragmented clip is kept.
    Failed,
}

/// Room the in-place finish leaves free beyond its index.
const INDEX_MARGIN: u64 = 16 * 1024 * 1024;

/// Rewrites the clip as a plain MP4: in place when it can (it needs room only for the index),
/// else by a copy, unless its disk lacks room for the copy the remux writes beside it (the
/// clip's size plus [`MIN_FREE_BYTES`]): after a `DiskFull` stop the copy would fill the disk
/// to the last byte.
/// Given up at once when `cancelled` returns true.
fn remux_if_room(
    path: &Path,
    free_bytes: &dyn Fn(&Path) -> u64,
    cancelled: &dyn Fn() -> bool,
) -> Remux {
    let folder = path.parent().unwrap_or(Path::new(""));
    // One remux of the file at a time (a clip window may open it meanwhile).
    let _lock = match crate::remux::RemuxLock::take(path, crate::remux::LOCK_WAIT, cancelled) {
        Ok(l) => l,
        Err(MediaError::Cancelled) => return Remux::Cancelled,
        Err(e) => {
            tracing::warn!("remux lock not taken, the fragmented clip is kept: {e}");
            return Remux::Failed;
        }
    };
    let room = |index: u64| free_bytes(folder) >= index.saturating_add(INDEX_MARGIN);
    match crate::remux::in_place(path, &room, cancelled) {
        InPlaceOutcome::Done(Ok(())) => return Remux::Done,
        InPlaceOutcome::Done(Err(MediaError::Cancelled)) => return Remux::Cancelled,
        InPlaceOutcome::Done(Err(_)) => return Remux::Failed,
        InPlaceOutcome::Copy => {
            if crate::finish::already_plain(path) {
                return Remux::Done;
            }
        }
    }
    let bytes = std::fs::metadata(path).map_or(0, |m| m.len());
    let free = free_bytes(folder);
    if free < bytes.saturating_add(MIN_FREE_BYTES) {
        tracing::warn!(
            free,
            clip = bytes,
            "no room for the remux's copy; the fragmented clip is kept"
        );
        return Remux::Skipped;
    }
    match copy_unless(path, remux_timeout(bytes), cancelled) {
        Ok(()) => Remux::Done,
        Err(MediaError::Cancelled) => Remux::Cancelled,
        Err(e) => {
            tracing::warn!(
                cause = e.category(),
                "remux failed, the fragmented clip is kept"
            );
            Remux::Failed
        }
    }
}

/// Removes a clip that is not kept. The writer may let go of the file a moment late.
/// The frame thread tries first. After joining it, the owner can retry a failure but
/// must leave a name alone once it is free for another recording to take.
fn remove_clip(path: &Path, removed: &AtomicBool) {
    if removed.load(Ordering::Relaxed) {
        return;
    }
    for _ in 0..10 {
        match std::fs::remove_file(path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => {
                std::thread::sleep(Duration::from_millis(20));
                continue;
            }
        }
        removed.store(true, Ordering::Relaxed);
        return;
    }
    tracing::warn!("recording file could not be removed");
}

struct EndState {
    mode: AtomicU8,
    delivery: Mutex<Delivery>,
    clip_removed: AtomicBool,
    thumbnail_removed: AtomicBool,
}

/// The frame thread can finish by itself before the owner processes
/// Stop. Publish only once both the owner has committed to keeping it
/// (Discard can no longer win) and the recorder has accepted the file.
#[derive(Default)]
struct Delivery {
    ready: bool,
    publish: Option<Box<dyn FnOnce() + Send>>,
}

impl EndState {
    fn delivery(&self, publish: Option<Box<dyn FnOnce() + Send>>) {
        let mut d = self.delivery.lock().unwrap_or_else(PoisonError::into_inner);
        if publish.is_some() {
            d.publish = publish;
        } else {
            d.ready = true;
        }
        if d.ready
            && let Some(publish) = d.publish.take()
        {
            drop(d);
            publish();
        }
    }

    fn new() -> Self {
        Self {
            mode: AtomicU8::new(KEEP),
            delivery: Mutex::default(),
            clip_removed: AtomicBool::new(false),
            thumbnail_removed: AtomicBool::new(false),
        }
    }

    /// Removes the clip and any thumbnail (waiting for its writer thread first) when a recording
    /// ends without a kept clip.
    fn cleanup_unkept(
        &self,
        out_path: &Path,
        thumbnail_path: &Path,
        thumbnail: Option<JoinHandle<Result<(), String>>>,
    ) {
        remove_clip(out_path, &self.clip_removed);
        if let Some(t) = thumbnail {
            let _ = t.join();
        }
        remove_clip(thumbnail_path, &self.thumbnail_removed);
    }
}

/// The graphics device lent to the encoder thread while the frame thread keeps capturing.
struct SharedDevice<'a>(&'a GraphicsDevice);

// SAFETY: a Direct3D 11 device is free-threaded, and this one is multithread-protected
// (`GraphicsDevice::on`), so its immediate context is safe to share; Media Foundation's
// DXGI device manager is made to be shared between threads (it locks the device itself).
// The frame thread only reads the capture with it while the encoder thread makes the writer.
unsafe impl Send for SharedDevice<'_> {}

/// Tells the frame thread the encoder thread is done, when dropped: sets `done`, then ends
/// the frame thread's wait on the source.
struct EncoderDone<'a> {
    done: &'a AtomicBool,
    wake: Interrupter,
}

impl Drop for EncoderDone<'_> {
    fn drop(&mut self) {
        self.done.store(true, Ordering::SeqCst);
        self.wake.interrupt();
    }
}

/// The writer the encoder thread made, handed to the frame thread.
struct MadeWriter(VideoWriter);

// SAFETY: the sink writer and the Direct3D objects in the writer are free-threaded and were
// made in the multithreaded COM apartment, which the frame thread is in too (`MfRuntime`);
// the writer is moved, never shared: one thread uses it at a time.
unsafe impl Send for MadeWriter {}

/// The frame thread: prepares the source and the writer, reports ready, runs the recording,
/// then remuxes and writes the thumbnail (at the same time).
/// Where the frame thread's part of [`Armed::prepare`] went, in ms, for the line
/// `recording prepared`: the capture opened, the encoder made (on its own thread meanwhile),
/// the capture primed until the encoder was there.
#[derive(Debug, Clone, Copy, Default)]
struct FramePhases {
    source_ms: f64,
    encoder_ms: f64,
    prime_ms: f64,
}

fn ms_of(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1000.0
}

type FrameReady = (Size, EncoderKind, FramePhases, Interrupter);

/// The helper checked this name before starting the prepare worker. While it
/// waited for the device and opened the capture, Core may have released the
/// reservation and another file may have taken its place. Refuse it before
/// the writer can truncate it or a failed start can remove it.
fn check_recording_name(path: &Path) -> Result<(), MediaError> {
    if snip_ipc::clip_name_is_free(path) {
        Ok(())
    } else {
        Err(MediaError::Disk(
            "the recording's file exists already".into(),
        ))
    }
}

fn frame_thread(
    device: ID3D11Device,
    job: RecordJob,
    ctx: Ctx,
    ready: Sender<Result<FrameReady, MediaError>>,
) -> Result<Summary, MediaError> {
    let mmcss = audio::MmcssGuard::enter(w!("Capture"));
    // This thread uses the writer the encoder thread makes: in the same (multithreaded) COM
    // apartment, with Media Foundation started for as long as it runs.
    let _mf = match MfRuntime::start() {
        Ok(m) => m,
        Err(e) => {
            let _ = ready.send(Err(e));
            return Err(MediaError::Cancelled);
        }
    };
    let prepared = GraphicsDevice::on(&device).and_then(|g| {
        // Capture starts first; the encoder is made on a thread of its own meanwhile, while
        // this one keeps the capture pool drained (see `prime`).
        let mut phases = FramePhases::default();
        let t = Instant::now();
        let mut source = Source::open_paced(&job.target, job.pointer, Some(job.fps), &g)?;
        phases.source_ms = ms_of(t);
        let size = source.video_size();
        check_recording_name(&job.out_path)?;
        let done = AtomicBool::new(false);
        let (made, primed) = std::thread::scope(|s| {
            let shared = SharedDevice(&g);
            let (path, fps) = (&job.out_path, job.fps);
            let signal = EncoderDone {
                done: &done,
                wake: source.interrupter(),
            };
            let maker = std::thread::Builder::new()
                .name("facet-rec-encoder".into())
                .spawn_scoped(s, move || {
                    // Says so when dropped: done, failed or unwinding.
                    let _signal = signal;
                    let g = shared;
                    let t = Instant::now();
                    let made = VideoWriter::create(path, size, fps, g.0).map(MadeWriter);
                    (made, ms_of(t))
                });
            let Ok(maker) = maker else {
                return (Err(MediaError::Encoder("no encoder thread".into())), None);
            };
            if let Err(e) = source.prepare_converter() {
                tracing::warn!("the HDR conversion is made on the first frame instead: {e}");
            }
            let t = Instant::now();
            let primed = prime(&mut source, || {
                done.load(Ordering::SeqCst) || maker.is_finished()
            });
            phases.prime_ms = ms_of(t);
            let made = maker.join().map_or_else(
                |_| Err(MediaError::Encoder("the encoder thread failed".into())),
                |(made, ms)| {
                    phases.encoder_ms = ms;
                    made
                },
            );
            (made, Some(primed))
        });
        let writer = match made {
            Ok(w) => w.0,
            Err(e) => {
                // The name Core took for this recording, empty or partly written: it goes.
                remove_clip(&job.out_path, &ctx.ending.clip_removed);
                return Err(e);
            }
        };
        let kind = writer.kind();
        let first = Arc::clone(&ctx.first);
        let out = match WriterOut::new(writer, &g, first, job.thumbnail_path.clone()) {
            Ok(o) => o,
            Err(e) => {
                remove_clip(&job.out_path, &ctx.ending.clip_removed);
                return Err(e);
            }
        };
        Ok((
            source,
            out,
            (size, kind, phases),
            primed.unwrap_or_default(),
        ))
    });
    let (mut source, mut out, (size, kind, phases), primed) = match prepared {
        Ok(p) => p,
        Err(e) => {
            let _ = ready.send(Err(e));
            return Err(MediaError::Cancelled);
        }
    };
    let _ = ready.send(Ok((size, kind, phases, source.interrupter())));
    let ended = run(&mut source, &mut out, &ctx, primed);
    source.close();
    let thumbnail = out.thumbnail.take();
    drop(out);
    let unkept = |error, thumbnail| {
        // No clip: remove any partial clip file and thumbnail.
        ctx.ending
            .cleanup_unkept(&job.out_path, &job.thumbnail_path, thumbnail);
        Err(error)
    };
    let done = match ended {
        Ok(Ended::Kept(d)) => d,
        Ok(Ended::TooShort) => return unkept(MediaError::TooShort, thumbnail),
        Ok(Ended::Discarded) => return unkept(MediaError::Cancelled, thumbnail),
        Err(e) => return unkept(e, thumbnail),
    };
    let ending = || ctx.ending.mode.load(Ordering::SeqCst);
    // Capture and encoding are finished; release MMCSS priority before disk-bound remuxing.
    drop(mmcss);
    // Discarded while the clip was being finished: no remux, no thumbnail.
    if ending() == DISCARD || ctx.rx.try_iter().any(|m| matches!(m, ToFrames::Discard)) {
        remove_clip(&job.out_path, &ctx.ending.clip_removed);
        if let Some(t) = thumbnail {
            let _ = t.join();
            remove_clip(&job.thumbnail_path, &ctx.ending.thumbnail_removed);
        }
        return Err(MediaError::Cancelled);
    }
    let t0 = Instant::now();
    // From here even a failed copy remux keeps the original fragments.
    ctx.ending.delivery(None);
    let remux = if ending() == KEEP {
        remux_if_room(&job.out_path, ctx.free_bytes.as_ref(), &|| ending() != KEEP)
    } else {
        Remux::Cancelled
    };
    let remux_ms = u32::try_from(t0.elapsed().as_millis()).unwrap_or(u32::MAX);
    let thumbnail_wait = Instant::now();
    let thumbnail = match thumbnail.map(JoinHandle::join) {
        Some(Ok(Ok(()))) => Some(job.thumbnail_path.clone()),
        Some(Ok(Err(e))) => {
            tracing::warn!("no thumbnail: {e}");
            None
        }
        _ => None,
    };
    if ending() == DISCARD {
        remove_clip(&job.out_path, &ctx.ending.clip_removed);
        remove_clip(&job.thumbnail_path, &ctx.ending.thumbnail_removed);
        return Err(MediaError::Cancelled);
    }
    tracing::info!(
        reason = ?done.reason,
        written = done.written,
        dropped = done.dropped,
        ?remux,
        remux_ms,
        thumbnail_wait_ms = thumbnail_wait.elapsed().as_millis() as u64,
        "recording finished"
    );
    Ok(Summary {
        path: job.out_path,
        duration: done.duration,
        frames_written: done.written,
        frames_dropped: done.dropped,
        encoder: kind,
        without_sound: done
            .lost_sound
            .unwrap_or(job.system_sound || job.microphone),
        thumbnail,
        remux_ms,
        first_frame_at: done.first_frame_at,
        stopped: done.reason,
    })
}

/// The owner's ends of both threads.
struct Link {
    frames: Sender<ToFrames>,
    /// Available once the capture source opens. Resume also has to break a
    /// paused read already in flight, before the next frame arrives.
    wake: Option<Interrupter>,
    sound: Sender<ToSound>,
    thread: Option<JoinHandle<Result<Summary, MediaError>>>,
    sound_thread: Option<JoinHandle<()>>,
    mic: Arc<Mutex<AudioSourceState>>,
    /// How loud the microphone is now (the sound thread writes it).
    mic_level: MicLevel,
    /// First stop time, whether requested or automatic. `i64::MAX` while recording.
    stopped_at: Arc<AtomicI64>,
    out_path: PathBuf,
    thumbnail_path: PathBuf,
    /// Shared with the frame thread (`Ctx::ending`).
    ending: Arc<EndState>,
    /// Shared with the frame thread (`Ctx::first`).
    first: Arc<Mutex<Option<SharedTexture>>>,
}

impl Link {
    /// Throws the recording away and waits until its files are gone; a remux under way is
    /// given up at once.
    fn discard(&mut self) {
        self.ending.mode.store(DISCARD, Ordering::SeqCst);
        let _ = self.sound.send(ToSound::Discard);
        let _ = self.frames.send(ToFrames::Discard);
        let _ = self.join();
        // A recording that stopped by itself may have written its thumbnail already.
        self.ending
            .cleanup_unkept(&self.out_path, &self.thumbnail_path, None);
    }

    /// Waits for both threads (each wait is bounded: the sound thread's device opens time
    /// out, the frame thread waits for the sound at most `SOUND_DONE_WAIT`) and gives the
    /// frame thread's result.
    fn join(&mut self) -> Result<Summary, MediaError> {
        let r = match self.thread.take().map(JoinHandle::join) {
            Some(Ok(r)) => r,
            _ => Err(MediaError::Encoder("the frame thread failed".into())),
        };
        if let Some(t) = self.sound_thread.take() {
            let _ = t.join();
        }
        r
    }

    /// Asks both threads to stop at `at`.
    fn stop_at(&self, at: Ticks) {
        // The helper can signal Stop before the worker that joins us even starts.
        if self
            .stopped_at
            .compare_exchange(i64::MAX, at, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return;
        }
        let _ = self.frames.send(ToFrames::Stop(at));
        let _ = self.sound.send(ToSound::Stop(at));
    }

    /// Stops and finishes the file without remuxing or writing a thumbnail, returning the
    /// frame thread's real result.
    fn stop_without_remux(&mut self) -> Result<Summary, MediaError> {
        self.ending.mode.store(FINISH_ONLY, Ordering::SeqCst);
        self.stop_at(audio::now());
        self.join()
    }
}

/// A recording prepared during the countdown; dropping it throws it away.
pub struct Armed {
    link: Option<Link>,
    video_size: Size,
}

impl Armed {
    /// The actual capture size the recorder was prepared at (even pixels: the zone's size, or
    /// the window's live capture size rather than its requested bounds).
    pub fn video_size(&self) -> Size {
        self.video_size
    }

    /// Starts the clocks: time 0 is now. `on_stopped_by_itself` is called (once) when the
    /// recording stops without being asked; call [`Recorder::stop`] then for the summary.
    ///
    /// The callback runs on the frame thread, which finishes the clip after it returns: it
    /// must only pass the reason on (post a message, send on a channel) and never block, above
    /// all never wait for the owner's thread, which may be in `stop()` or a drop waiting for
    /// the frame thread (a deadlock).
    pub fn start(mut self, on_stopped_by_itself: impl Fn(StopReason) + Send + 'static) -> Recorder {
        let at = audio::now();
        let link = self.link.take();
        if let Some(l) = &link {
            let stopped_at = Arc::clone(&l.stopped_at);
            let cb: OnStop = Box::new(move |reason| {
                stopped_at.fetch_min(audio::now(), Ordering::SeqCst);
                on_stopped_by_itself(reason);
            });
            let _ = l.frames.send(ToFrames::Start(at, cb));
            let _ = l.sound.send(ToSound::Start(at));
        }
        let mic_level = link
            .as_ref()
            .map_or_else(MicLevel::default, |l| l.mic_level.clone());
        Recorder {
            link,
            timing: Stamper::new(at),
            mic_level,
        }
    }
}

impl Drop for Armed {
    fn drop(&mut self) {
        if let Some(mut l) = self.link.take() {
            l.discard();
        }
    }
}

/// A running recording.
pub struct Recorder {
    link: Option<Link>,
    /// The owner's own clock, for [`Recorder::elapsed`].
    timing: Stamper,
    mic_level: MicLevel,
}

impl Recorder {
    /// Prepares a recording of `job` while the countdown shows: Media Foundation, the
    /// encoder and the file, the Graphics Capture session and the sound devices. Blocks
    /// until all are ready (the sound devices may take up to 2 s).
    pub fn prepare(
        job: &RecordJob,
        device: &GraphicsDevice,
        hooks: RecorderHooks,
    ) -> Result<Armed, MediaError> {
        let t0 = Instant::now();
        let (frames_tx, frames_rx) = mpsc::channel();
        let (sound_tx, sound_rx) = mpsc::channel();
        let (sound_ready_tx, sound_ready) = mpsc::channel::<f64>();
        let mic = Arc::new(Mutex::new(AudioSourceState::Silent(Silent::Off)));
        let mic_level = MicLevel::default();
        let (system, microphone) = (job.system_sound, job.microphone);
        let endpoints = hooks.endpoints;
        let (recycle_tx, recycle_rx) = mpsc::channel();
        let sound_thread = {
            let (out, mic) = (frames_tx.clone(), Arc::clone(&mic));
            let level = mic_level.clone();
            std::thread::Builder::new()
                .name("facet-rec-sound".into())
                .spawn(move || {
                    let capture = match endpoints {
                        Some(e) => AudioCapture::open_with(e, system, microphone),
                        None => AudioCapture::open(system, microphone),
                    }
                    .with_mic_level(level);
                    publish(&mic, capture.microphone_state());
                    let _ = sound_ready_tx.send(ms_of(t0));
                    sound_thread(capture, sound_rx, out, recycle_rx, mic);
                })
                .map_err(|e| MediaError::Audio(format!("sound thread: {e}")))?
        };
        let (ready_tx, ready) = mpsc::channel();
        let ending = Arc::new(EndState::new());
        let first = Arc::new(Mutex::new(None));
        let ctx = Ctx {
            rx: frames_rx,
            sound: sound_tx.clone(),
            audio_recycle: Some(recycle_tx),
            free_bytes: hooks.free_bytes,
            path: job.out_path.clone(),
            fps: job.fps,
            ending: Arc::clone(&ending),
            first: Arc::clone(&first),
            #[cfg(test)]
            on_sound_wait: None,
            #[cfg(test)]
            on_countdown_wait: None,
            #[cfg(test)]
            recorded: Duration::ZERO,
        };
        let (d, j) = (device.device().clone(), job.clone());
        let thread = std::thread::Builder::new()
            .name("facet-rec-frames".into())
            .spawn(move || frame_thread(d, j, ctx, ready_tx));
        let thread = match thread {
            Ok(t) => t,
            Err(e) => {
                let _ = sound_tx.send(ToSound::Discard);
                let _ = sound_thread.join();
                return Err(MediaError::Encoder(format!("frame thread: {e}")));
            }
        };
        let mut link = Link {
            frames: frames_tx,
            wake: None,
            sound: sound_tx,
            thread: Some(thread),
            sound_thread: Some(sound_thread),
            mic,
            mic_level,
            stopped_at: Arc::new(AtomicI64::new(i64::MAX)),
            out_path: job.out_path.clone(),
            thumbnail_path: job.thumbnail_path.clone(),
            ending,
            first,
        };
        let (video_size, kind, phases, wake) = match ready.recv() {
            Ok(Ok(made)) => made,
            Ok(Err(e)) => {
                let _ = link.sound.send(ToSound::Discard);
                let _ = link.join();
                return Err(e);
            }
            Err(_) => {
                link.discard();
                return Err(MediaError::Encoder("the frame thread ended".into()));
            }
        };
        link.wake = Some(wake);
        // Frames ready at this point; the sound's own time from `t0`.
        let frames_ready_ms = ms_of(t0);
        let sound_ready_ms = sound_ready.recv().ok();
        tracing::info!(
            prepare_ms = t0.elapsed().as_millis() as u64,
            encoder = ?kind,
            w = video_size.w,
            h = video_size.h,
            frames_ready_ms,
            source_ms = phases.source_ms,
            encoder_ms = phases.encoder_ms,
            prime_ms = phases.prime_ms,
            sound_ready_ms,
            "recording prepared"
        );
        Ok(Armed {
            link: Some(link),
            video_size,
        })
    }

    /// Pauses; the paused time is left out of the clip.
    pub fn pause(&mut self) {
        self.toggle(Toggle::Pause);
    }

    /// Resumes after [`Recorder::pause`].
    pub fn resume(&mut self) {
        self.toggle(Toggle::Resume);
    }

    fn toggle(&mut self, t: Toggle) {
        let at = audio::now();
        self.timing.push(at, t);
        self.timing.advance(at);
        if let Some(l) = &self.link {
            let (f, s) = match t {
                Toggle::Pause => (ToFrames::Pause(at), ToSound::Pause(at)),
                Toggle::Resume => (ToFrames::Resume(at), ToSound::Resume(at)),
            };
            let _ = l.frames.send(f);
            if t == Toggle::Resume
                && let Some(wake) = &l.wake
            {
                wake.interrupt();
            }
            let _ = l.sound.send(s);
        }
    }

    /// The record bar's sound switches, live. The sound thread opens and closes the devices,
    /// so this never blocks.
    pub fn set_sound(&mut self, system_sound: bool, microphone: bool) {
        if let Some(l) = &self.link {
            let _ = l
                .sound
                .send(ToSound::SetSound(system_sound, microphone, audio::now()));
        }
    }

    /// Time recorded so far, pauses left out and held at Stop.
    pub fn elapsed(&self) -> Ticks {
        let stopped = self
            .link
            .as_ref()
            .map_or(i64::MAX, |l| l.stopped_at.load(Ordering::SeqCst));
        self.timing.peek_elapsed(audio::now().min(stopped))
    }

    /// The first frame written, once it is: a BGRA texture on the recording's graphics
    /// device that shaders can read, the clip's size. The clip opens on this frame, so it
    /// stands in for the clip until the clip can play.
    pub fn first_frame(&self) -> Option<ID3D11Texture2D> {
        let l = self.link.as_ref()?;
        let first = l.first.lock().unwrap_or_else(PoisonError::into_inner);
        first.as_ref().map(|t| t.0.clone())
    }

    /// The first frame written, opened on `target`: returns the texture directly when
    /// `target` is the recorder's own device, or opens its DXGI shared handle on `target`
    /// when the recorder runs on a separate D3D11 device.
    pub fn first_frame_on(&self, target: &ID3D11Device) -> Option<ID3D11Texture2D> {
        let texture = self.first_frame()?;
        open_texture_on(&texture, target)
    }

    /// How loud the microphone is now, for the record bar's level line ([`MicLevel`]).
    pub fn mic_level(&self) -> &MicLevel {
        &self.mic_level
    }

    /// The microphone's state, for the record bar.
    pub fn mic_state(&self) -> AudioSourceState {
        self.link
            .as_ref()
            .map_or(AudioSourceState::Silent(Silent::Off), |l| {
                *l.mic.lock().unwrap_or_else(PoisonError::into_inner)
            })
    }

    /// Ends capture now, without waiting for the file. Call [`Self::stop`] on a worker
    /// for the result. The first frame remains available for the review window.
    pub fn request_stop(&self) {
        if let Some(l) = &self.link {
            l.stop_at(audio::now());
        }
    }

    /// Stops, finishes and remuxes the clip and writes the thumbnail. `Err(TooShort)` and no
    /// file when under [`TOO_SHORT`] was recorded.
    ///
    /// Blocks until all of it is done: the last sound (up to 5 s if the sound thread is stuck
    /// opening a device) and the remux, which rewrites the whole file (seconds for a long
    /// clip). Call it off any UI thread.
    pub fn stop(mut self) -> Result<Summary, MediaError> {
        let Some(mut l) = self.link.take() else {
            return Err(MediaError::Cancelled);
        };
        l.stop_at(audio::now());
        l.join()
    }

    /// Stops and finishes the clip without remuxing (and without writing a thumbnail),
    /// returning the frame thread's real result.
    ///
    /// Used on shutdown (Core's `Finish`) so the fragmented clip closes quickly while still
    /// reporting `TooShort` or failure when no clip was kept.
    pub fn stop_without_remux(mut self) -> Result<Summary, MediaError> {
        let Some(mut l) = self.link.take() else {
            return Err(MediaError::Cancelled);
        };
        l.stop_without_remux()
    }

    /// After committing to Stop, mark a kept temporary recording before
    /// remux. A job that stopped itself may already have reached that point.
    pub fn when_kept(&self, publish: impl FnOnce() + Send + 'static) {
        if let Some(l) = &self.link {
            l.ending.delivery(Some(Box::new(publish)));
        }
    }

    /// Stops and deletes the clip.
    pub fn discard(mut self) {
        if let Some(mut l) = self.link.take() {
            l.discard();
        }
    }
}

impl Drop for Recorder {
    /// Dropped while recording (the helper is quitting): stop, keep the clip and wait until
    /// the file is finished, so a process that ends right after still leaves it whole. The
    /// remux is skipped (a running one is given up): the fragmented clip plays, and a later
    /// open can remux it. Bounded by the sound wait (at most 5 s) and the file's finish.
    fn drop(&mut self) {
        if let Some(mut l) = self.link.take() {
            let _ = l.stop_without_remux();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::{AudioStream, Source as SoundSource};

    const S: Ticks = TICKS_PER_SECOND;
    const MS: Ticks = TICKS_PER_SECOND / 1000;

    #[test]
    fn stamper_leaves_out_the_pause_even_when_told_early() {
        let mut st = Stamper::new(10 * S);
        // Both events are known before the timeline reaches them (the sound thread's case).
        st.push(12 * S, Toggle::Pause);
        st.push(14 * S, Toggle::Resume);
        assert_eq!(st.media_time(9 * S), None);
        assert_eq!(st.media_time(11 * S), Some(S));
        assert_eq!(st.media_time(13 * S), None);
        assert_eq!(st.media_time(15 * S), Some(3 * S));
        assert_eq!(st.elapsed_at(16 * S), 4 * S);
        let mut paused = Stamper::new(0);
        paused.push(2 * S, Toggle::Pause);
        assert_eq!(paused.elapsed_at(5 * S), 2 * S);
    }

    #[test]
    fn stamper_capture_time_for_media_matches_next_slot_boundary_across_pauses() {
        let start = 10 * S;
        let mut st = Stamper::new(start);
        let fps = 60u8;
        let fps_i = i128::from(fps);
        let tps = i128::from(TICKS_PER_SECOND);
        let slot_of = |m: Ticks| ((i128::from(m.max(0)) * fps_i + tps / 2) / tps) as i64;

        // Running with no pauses: exact boundary for slot 0 -> slot 1.
        let min_m = last_time_of(0, fps) + 1;
        let min_t = st.capture_time_for_media(min_m).unwrap();
        assert_eq!(slot_of(st.media_time(min_t - 1).unwrap()), 0);
        assert_eq!(slot_of(st.media_time(min_t).unwrap()), 1);

        // Pending pause disables pre-skip until applied.
        st.push(start + 2 * S, Toggle::Pause);
        assert_eq!(st.capture_time_for_media(min_m), None);

        // While paused, returns None.
        assert_eq!(st.media_time(start + 3 * S), None);
        assert_eq!(st.capture_time_for_media(min_m), None);

        // After a 2 s pause is resumed and applied, capture_time_for_media shifts by +2 s.
        st.push(start + 4 * S, Toggle::Resume);
        assert_eq!(st.media_time(start + 5 * S), Some(3 * S));
        let slot = slot_of(3 * S);
        let next_m = last_time_of(slot as u64, fps) + 1;
        let next_t = st.capture_time_for_media(next_m).unwrap();
        assert_eq!(next_t, start + 2 * S + next_m);
        assert_eq!(slot_of(st.media_time(next_t - 1).unwrap()), slot);
        assert_eq!(slot_of(st.media_time(next_t).unwrap()), slot + 1);
    }

    /// Sound devices that are all off, on a clock the test sets.
    struct Silence(Arc<AtomicI64>);

    impl Endpoints for Silence {
        fn now(&self) -> Ticks {
            self.0.load(Ordering::SeqCst)
        }
        fn open(&mut self, _: SoundSource) -> Result<Box<dyn AudioStream>, Silent> {
            Err(Silent::NoDevice)
        }
        fn default_changed(&mut self, _: SoundSource) -> bool {
            false
        }
    }

    #[test]
    fn sound_is_cut_at_the_pause_and_joined_at_the_resume() {
        let clock = Arc::new(AtomicI64::new(0));
        let mut capture = AudioCapture::open_with(Box::new(Silence(clock.clone())), false, false);
        let mut st = Stamper::new(0);
        let mut pos = 0;
        let mut blocks = Vec::new();
        let mut send = |v: Vec<f32>, m: Ticks| blocks.push((v.len() / 2, m));
        clock.store(S, Ordering::SeqCst);
        pump(&mut capture, &mut st, &mut pos, S, &mut send);
        // Pause 1.5 s to 2.5 s, known before the sound is read (sound runs behind).
        st.push(1_500 * MS, Toggle::Pause);
        st.push(2_500 * MS, Toggle::Resume);
        clock.store(3 * S, Ordering::SeqCst);
        pump(&mut capture, &mut st, &mut pos, 3 * S, &mut send);
        let rate = i64::from(audio::RATE) as usize;
        assert_eq!(
            blocks,
            vec![(rate, 0), (rate / 2, S), (rate / 2, 1_500 * MS)],
            "kept blocks (frames, media time)"
        );
    }

    /// One step of a scripted frame source.
    enum Step {
        Frame(Ticks),
        Send(ToFrames),
        Closed,
        DisplayLost,
        /// A frame, with a message sent while the source waited for it.
        FrameWith(Ticks, ToFrames),
        /// Both messages arrive during the same armed read.
        StartPaused(Ticks, ToFrames, Ticks),
        /// The preceding paused snapshot was taken less than 500 ms ago.
        AfterPausedSnapshot(Ticks),
        /// A timeout while minimised repeats the source's last pixels, if any.
        Minimised(Ticks),
        /// Nothing came this time (no wait).
        Nothing,
    }

    struct Script {
        can_repeat: bool,
        steps: VecDeque<Step>,
        tx: Sender<ToFrames>,
    }

    impl Feed for Script {
        type Frame = Ticks;

        fn next(&mut self, timeout_ms: u32) -> Option<Event<Ticks>> {
            match self.steps.pop_front() {
                Some(Step::Frame(t) | Step::AfterPausedSnapshot(t)) => {
                    self.can_repeat = true;
                    Some(Event::Frame(t))
                }
                Some(Step::Minimised(t)) => self.can_repeat.then_some(Event::Frame(t)),
                Some(Step::Send(m)) => {
                    let _ = self.tx.send(m);
                    None
                }
                Some(Step::Closed) => Some(Event::Closed),
                Some(Step::DisplayLost) => Some(Event::DisplayLost),
                Some(Step::FrameWith(t, m)) => {
                    self.can_repeat = true;
                    let _ = self.tx.send(m);
                    Some(Event::Frame(t))
                }
                Some(Step::StartPaused(t, start, pause)) => {
                    self.can_repeat = true;
                    self.tx.send(start).unwrap();
                    self.tx.send(ToFrames::Pause(pause)).unwrap();
                    Some(Event::Frame(t))
                }
                Some(Step::Nothing) => None,
                None => {
                    std::thread::sleep(Duration::from_millis(u64::from(timeout_ms)));
                    None
                }
            }
        }

        fn next_paused(&mut self, timeout_ms: u32) -> Option<Event<Ticks>> {
            if matches!(self.steps.front(), Some(Step::AfterPausedSnapshot(_))) {
                self.steps.pop_front();
                return None;
            }
            self.next(timeout_ms)
        }

        fn forget_last(&mut self) {
            self.can_repeat = false;
        }

        fn capture_time(frame: &Ticks) -> Ticks {
            *frame
        }
    }

    #[derive(Default, Clone, Copy)]
    enum SimErr {
        #[default]
        Encoder,
        DiskFull,
        Disk,
    }

    impl SimErr {
        fn make(self, context: &str) -> MediaError {
            match self {
                SimErr::Encoder => MediaError::Encoder(context.into()),
                SimErr::DiskFull => MediaError::DiskFull,
                SimErr::Disk => MediaError::Disk(context.into()),
            }
        }
    }

    #[derive(Default)]
    struct Written {
        /// (capture time, media time) of each frame taken.
        frames: Vec<(Ticks, Ticks)>,
        /// End of the final video sample, independent of the audio track.
        video_end: Ticks,
        /// Audio blocks written.
        sound_blocks: usize,
        /// Every n-th frame offered is dropped as if the encoder were busy.
        busy_every: Option<usize>,
        /// From the n-th frame offered on, the encoder fails: that frame and the finish.
        fails_from: Option<usize>,
        /// Fail the n-th audio block with `sound_err`.
        sound_fails_from: Option<usize>,
        /// Error kind returned when `sound_fails_from` triggers.
        sound_err: SimErr,
        /// Mirror `VideoWriter` with `FrameTiming::Real`: hold each accepted frame until the
        /// next frame or `finish()` attempts the real submission.
        deferred: bool,
        /// When `deferred` is true, fail the n-th real sample submission (1-indexed).
        fail_deferred_write_at: Option<u64>,
        /// Error kind returned when `fail_deferred_write_at` triggers.
        deferred_err: SimErr,
        /// Fail `finish()` after flushing any pending deferred sample (simulating `Finalize`
        /// failing after at least one video sample was really written).
        fail_finalize: bool,
        /// Error kind returned when `fail_finalize` triggers.
        finalize_err: SimErr,
        pending: Option<(Ticks, Ticks)>,
        write_attempts: u64,
        submitted: u64,
        offered: usize,
        finishing_called: bool,
        finished: bool,
    }

    impl Written {
        fn flush_pending(&mut self) -> Result<(), MediaError> {
            let Some(frame) = self.pending.take() else {
                return Ok(());
            };
            self.write_attempts += 1;
            if self
                .fail_deferred_write_at
                .is_some_and(|n| self.write_attempts >= n)
            {
                return Err(self.deferred_err.make("WriteSample video: failed"));
            }
            self.submitted += 1;
            self.frames.push(frame);
            Ok(())
        }
    }

    impl Out for Written {
        type Frame = Ticks;

        fn frame(&mut self, f: &Ticks, media: Ticks) -> Result<bool, MediaError> {
            self.offered += 1;
            if self.fails_from.is_some_and(|n| self.offered >= n) {
                return Err(MediaError::Encoder("the encoder stopped".into()));
            }
            if self
                .busy_every
                .is_some_and(|n| self.offered.is_multiple_of(n))
            {
                return Ok(false);
            }
            if self.deferred {
                self.flush_pending()?;
                self.pending = Some((*f, media));
                return Ok(true);
            }
            self.submitted += 1;
            self.frames.push((*f, media));
            Ok(true)
        }
        fn sound(&mut self, _: &[f32], _: Ticks) -> Result<(), MediaError> {
            self.sound_blocks += 1;
            if self
                .sound_fails_from
                .is_some_and(|n| self.sound_blocks >= n)
            {
                return Err(self.sound_err.make("WriteSample audio: failed"));
            }
            Ok(())
        }
        fn video_samples(&self) -> u64 {
            self.submitted
        }
        fn finishing(&mut self) {
            self.finishing_called = true;
        }
        fn finish(&mut self, through: Ticks) -> Result<(), MediaError> {
            self.finished = true;
            if self.deferred {
                self.flush_pending()?;
            }
            if let Some(&(_, at)) = self.frames.last() {
                self.video_end = at + crate::encoder::final_sample_duration(60, at, through);
            }
            if self.fail_finalize {
                return Err(self.finalize_err.make("cannot finalize"));
            }
            if self.fails_from.is_some() {
                return Err(MediaError::Encoder("cannot finalize".into()));
            }
            Ok(())
        }
    }

    fn clip_dir() -> &'static Path {
        let dir = Path::new(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../target/tmp/snip-video"
        ));
        std::fs::create_dir_all(dir).unwrap();
        dir
    }

    struct Rig {
        ctx: Ctx,
        tx: Sender<ToFrames>,
        sound: Receiver<ToSound>,
        stops: Arc<Mutex<Vec<StopReason>>>,
    }

    fn rig(free: u64) -> Rig {
        let (tx, rx) = mpsc::channel();
        let (sound_tx, sound) = mpsc::channel();
        Rig {
            ctx: Ctx {
                rx,
                sound: sound_tx,
                audio_recycle: None,
                free_bytes: Box::new(move |_| free),
                // Never created: only asked whether it exists after a write error.
                path: PathBuf::from(concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/../../target/tmp/snip-video/unit-never.mp4"
                )),
                fps: 60,
                ending: Arc::new(EndState::new()),
                first: Arc::new(Mutex::new(None)),
                on_sound_wait: None,
                on_countdown_wait: None,
                recorded: Duration::ZERO,
            },
            tx,
            sound,
            stops: Arc::new(Mutex::new(Vec::new())),
        }
    }

    impl Rig {
        /// Start with 880 ms of the same still picture already recorded.
        /// The real frame wait and disk check run through the deadline.
        fn near_disk_check(&mut self) -> Ticks {
            assert_eq!(FREE_CHECK_EVERY, Duration::from_secs(1));
            self.ctx.recorded = Duration::from_millis(880);
            audio::now() - 880 * MS
        }

        fn start(&self, at: Ticks) -> Step {
            let stops = Arc::clone(&self.stops);
            Step::Send(ToFrames::Start(
                at,
                Box::new(move |r| stops.lock().unwrap().push(r)),
            ))
        }

        fn paused_clip(&self) -> Vec<Step> {
            let s = audio::now() - S;
            vec![
                self.start(s),
                Step::Frame(s),
                Step::Send(ToFrames::Pause(s + S)),
                Step::Send(ToFrames::Stop(s + S + 100 * MS)),
            ]
        }

        #[track_caller]
        fn kept(&self, steps: Vec<Step>) -> (Written, Done) {
            let mut out = Written::default();
            let ended = self.run(steps, &mut out);
            let Ended::Kept(done) = ended else {
                panic!("expected a kept clip, got {ended:?}");
            };
            (out, done)
        }

        fn try_run(&self, steps: Vec<Step>, out: &mut Written) -> Result<Ended, MediaError> {
            // The sound thread's answer to Stop, queued ahead.
            self.tx.send(ToFrames::SoundDone(false)).unwrap();
            let mut feed = Script {
                can_repeat: false,
                steps: steps.into(),
                tx: self.tx.clone(),
            };
            run(&mut feed, out, &self.ctx, Primed::default())
        }

        fn run(&self, steps: Vec<Step>, out: &mut Written) -> Ended {
            self.try_run(steps, out).unwrap()
        }
    }

    /// Graphics Capture's frame pool as the recorder meets it: the screen changes at the
    /// given times; a change is captured only while the pool has a free buffer (two), so
    /// changes while nobody takes frames are lost.
    struct Pool {
        changes: VecDeque<Ticks>,
        pool: VecDeque<Ticks>,
    }

    impl Pool {
        fn capture_due(&mut self) {
            let now = audio::now();
            while self.changes.front().is_some_and(|&t| t <= now) {
                let Some(t) = self.changes.pop_front() else {
                    break;
                };
                if self.pool.len() < 2 {
                    self.pool.push_back(t);
                }
            }
        }
    }

    impl Feed for Pool {
        type Frame = Ticks;

        fn next(&mut self, timeout_ms: u32) -> Option<Event<Ticks>> {
            self.capture_due();
            if self.pool.is_empty() {
                std::thread::sleep(Duration::from_millis(u64::from(timeout_ms.min(1))));
                self.capture_due();
            }
            self.pool.pop_front().map(Event::Frame)
        }

        fn capture_time(frame: &Ticks) -> Ticks {
            *frame
        }
    }

    /// Countdown off, the screen changes during the encoder's set-up (the overlay
    /// fading out) and then stays still. The change must be frame 0: had the pool not been
    /// drained while the encoder was made, it would have been full and lost the change.
    #[test]
    fn a_change_during_the_encoder_set_up_is_frame_0() {
        let r = rig(u64::MAX);
        let s0 = audio::now();
        let mut feed = Pool {
            // The first capture, two more frames of the overlay fading, the last change.
            changes: [s0, s0 + 5 * MS, s0 + 10 * MS, s0 + 50 * MS].into(),
            pool: VecDeque::new(),
        };
        // The encoder takes 100 ms.
        let primed = prime(&mut feed, || audio::now() >= s0 + 100 * MS);
        let s = audio::now();
        r.tx.send(ToFrames::SoundDone(false)).unwrap();
        r.tx.send(ToFrames::Start(s, Box::new(|_| {}))).unwrap();
        r.tx.send(ToFrames::Stop(s + S)).unwrap();
        let mut out = Written::default();
        let Ended::Kept(_) = run(&mut feed, &mut out, &r.ctx, primed).unwrap() else {
            panic!("not kept");
        };
        assert_eq!(
            out.frames.first(),
            Some(&(s0 + 50 * MS, 0)),
            "frame 0 is the screen after its last change"
        );
    }

    /// M2: a change captured just before the start but handed over only after the frames
    /// waiting at the start were taken: newer than frame 0, so it goes in next (slot 1),
    /// and it is the frame repeated at Stop.
    #[test]
    fn a_change_from_before_the_start_handed_over_late_follows_frame_0() {
        let r = rig(u64::MAX);
        let s = audio::now();
        let steps = vec![
            Step::Frame(s - 300 * MS),
            r.start(s),
            // Read at the start: nothing more waiting.
            Step::Nothing,
            Step::Frame(s - 4 * MS),
            Step::Send(ToFrames::Stop(s + S)),
        ];
        let (out, done) = r.kept(steps);
        assert_eq!(
            out.frames,
            [
                (s - 300 * MS, 0),
                (s - 4 * MS, S / 60),
                (s - 4 * MS, S - S / 60)
            ],
            "frame 0, the late change next, and the change again at the end"
        );
        assert_eq!(done.first_frame_at, Some(-300 * MS));
    }

    /// A still screen at the start whose first change comes 105 ms later: the screen at
    /// the start is still frame 0, and the change goes in at its own time.
    #[test]
    fn a_still_start_keeps_its_frame_at_0_when_the_first_change_comes_late() {
        let r = rig(u64::MAX);
        let s = audio::now();
        let steps = vec![
            r.start(s),
            Step::Frame(s - 300 * MS),
            Step::Nothing,
            Step::Frame(s + 105 * MS),
            Step::Send(ToFrames::Stop(s + S)),
        ];
        let (out, done) = r.kept(steps);
        assert_eq!(
            out.frames[..2],
            [(s - 300 * MS, 0), (s + 105 * MS, 105 * MS)],
            "frame 0, then the change at its time"
        );
        assert_eq!(done.first_frame_at, Some(-300 * MS));
    }

    /// Frames every 1/60 s over `[from, to)`.
    fn frames(from: Ticks, to: Ticks) -> impl Iterator<Item = Step> {
        (0..)
            .map(move |k| from + k * S / 60)
            .take_while(move |&t| t < to)
            .map(Step::Frame)
    }

    #[test]
    fn one_update_after_resume_is_not_discarded_by_the_pause_throttle() {
        for (offset, in_flight) in [
            (1, false),
            (50, false),
            (250, false),
            (450, false),
            (50, true),
        ] {
            let r = rig(u64::MAX);
            let s = audio::now() - 5 * S;
            let pause = s + 2 * S;
            let snapshot = pause + 100 * MS;
            let resume = snapshot + offset * MS;
            let only = resume + 30 * MS;
            let mut steps = vec![r.start(s)];
            steps.extend(frames(s, pause - 20 * MS));
            steps.extend([Step::Send(ToFrames::Pause(pause)), Step::Frame(snapshot)]);
            if in_flight {
                // A stale frame delivered alongside Resume still belongs to
                // the pause. The next one must not be throttled.
                steps.push(Step::FrameWith(resume - MS, ToFrames::Resume(resume)));
            } else {
                steps.push(Step::Send(ToFrames::Resume(resume)));
            }
            steps.push(Step::AfterPausedSnapshot(only));
            steps.push(Step::Send(ToFrames::Stop(resume + S)));
            let mut out = Written::default();
            let Ended::Kept(done) = r.run(steps, &mut out) else {
                panic!("not kept");
            };
            assert_eq!(done.duration, 3 * S);
            assert!(
                out.frames.contains(&(only, 2 * S + 30 * MS)),
                "resume at {offset} ms"
            );
            assert!(out.frames.iter().all(|&(at, _)| at < pause || at >= resume));
        }
    }

    #[test]
    fn pause_during_start_keeps_only_the_safe_picture_at_zero() {
        for (armed, have_safe) in [(false, true), (true, true), (false, false), (true, false)] {
            let r = rig(u64::MAX);
            let s = audio::now() - 5 * S;
            let safe = if have_safe {
                s - 10 * MS
            } else {
                s + 2 * S + MS
            };
            let pause = s + 20 * MS;
            let mut steps = Vec::new();
            if have_safe {
                steps.push(Step::Frame(safe));
            }
            if armed {
                let Step::Send(start) = r.start(s) else {
                    unreachable!()
                };
                steps.push(Step::StartPaused(pause + 5 * MS, start, pause));
            } else {
                steps.push(r.start(s));
                steps.push(Step::FrameWith(pause + 5 * MS, ToFrames::Pause(pause)));
            }
            steps.push(Step::Send(ToFrames::Resume(s + S)));
            steps.push(Step::Minimised(s + 2 * S));
            if !have_safe {
                steps.push(Step::Frame(safe));
            }
            steps.extend([
                Step::Send(ToFrames::Pause(s + 3 * S)),
                Step::Send(ToFrames::Stop(s + 4 * S)),
            ]);
            let (out, done) = r.kept(steps);
            assert_eq!(out.frames, [(safe, 0)], "armed={armed}");
            assert_eq!(done.duration, 2 * S + 20 * MS);
        }
    }

    #[test]
    fn paused_pixels_never_pad_stop_or_repeat_while_minimised() {
        for (minimised, restored) in [(false, false), (true, false), (true, true)] {
            let r = rig(u64::MAX);
            let start = audio::now() - 6 * S;
            let pause = start + 2 * S;
            let resume = pause + 2 * S;
            let mut steps = vec![r.start(start)];
            steps.extend(frames(start, pause - 20 * MS));
            steps.push(Step::Send(ToFrames::Pause(pause)));
            // More snapshots than the texture ring can retain.
            for i in 0..4 {
                steps.push(Step::Frame(pause + (1 + 500 * i) * MS));
            }
            steps.push(Step::AfterPausedSnapshot(resume - 50 * MS));
            steps.push(Step::FrameWith(resume - MS, ToFrames::Resume(resume)));
            if minimised {
                steps.push(Step::Minimised(resume + 40 * MS));
            }
            let fresh = resume + 300 * MS;
            if restored {
                steps.push(Step::Frame(fresh));
            }
            steps.push(Step::Send(ToFrames::Stop(resume + S)));
            let mut out = Written {
                deferred: true,
                ..Written::default()
            };
            let Ended::Kept(done) = r.run(steps, &mut out) else {
                panic!("not kept")
            };
            assert_eq!(done.duration, 3 * S);
            assert!(
                out.frames
                    .iter()
                    .all(|&(at, _)| at < pause || (restored && at == fresh))
            );
            assert_eq!(out.frames.iter().any(|&(at, _)| at == fresh), restored);
            assert_eq!(
                out.video_end, done.duration,
                "last picture must cover the ending hold"
            );
        }
    }

    #[test]
    fn a_pause_is_left_out_and_the_start_frame_goes_in_at_zero() {
        let r = rig(u64::MAX);
        let s = audio::now();
        let mut steps = vec![Step::Frame(s - 5 * MS), r.start(s)];
        steps.extend(frames(s + 3 * MS, s + 2 * S));
        steps.push(Step::Send(ToFrames::Pause(s + 2 * S)));
        steps.extend(frames(s + 2 * S + 3 * MS, s + 4 * S));
        steps.push(Step::Send(ToFrames::Resume(s + 4 * S)));
        steps.extend(frames(s + 4 * S + 3 * MS, s + 6 * S));
        steps.push(Step::Send(ToFrames::Stop(s + 6 * S)));
        let mut out = Written {
            busy_every: Some(10),
            ..Written::default()
        };
        let Ended::Kept(done) = r.run(steps, &mut out) else {
            panic!("not kept");
        };
        assert_eq!(done.duration, 4 * S);
        assert_eq!(done.reason, StopReason::User);
        // The frame held from before the start is dropped: a newer one came in time.
        assert_eq!(out.frames[0], (s + 3 * MS, 0));
        assert_eq!(done.first_frame_at, Some(3 * MS));
        assert!(
            out.frames
                .iter()
                .all(|&(c, _)| c < s + 2 * S || c >= s + 4 * S),
            "a frame from the pause was written"
        );
        let after = out.frames.iter().find(|&&(c, _)| c >= s + 4 * S).unwrap();
        assert_eq!(after.1, after.0 - s - 2 * S, "media time after the resume");
        assert!(out.frames.windows(2).all(|w| w[0].1 < w[1].1));
        assert_eq!(done.written, out.frames.len() as u64);
        assert!(done.dropped > 0 && done.dropped + done.written == out.offered as u64);
        assert!(out.finished);
        assert!(
            r.stops.lock().unwrap().is_empty(),
            "a user stop calls no callback"
        );
    }

    /// Start was waiting before the frame thread looked at the source: the capture pool
    /// still holds frames from while the encoder was made, a quarter of a second old.
    #[test]
    fn frames_from_before_the_start_are_not_written_once_a_newer_one_comes() {
        let r = rig(u64::MAX);
        let s = audio::now();
        let mut steps = vec![
            r.start(s),
            Step::Frame(s - 263 * MS),
            Step::Frame(s - 247 * MS),
        ];
        steps.extend(frames(s + 4 * MS, s + S));
        steps.push(Step::Send(ToFrames::Stop(s + S)));
        let (out, done) = r.kept(steps);
        assert_eq!(
            out.frames[0],
            (s + 4 * MS, 0),
            "the first frame after the start goes in at 0"
        );
        assert!(
            out.frames.iter().all(|&(c, _)| c >= s),
            "a frame from before the start was written: {:?}",
            &out.frames[..3]
        );
        assert_eq!(done.first_frame_at, Some(4 * MS));
    }

    /// A still screen sends nothing after the start: its last frame from before the start is
    /// the screen at 0.
    #[test]
    fn a_still_screen_s_frame_from_before_the_start_goes_in_at_zero() {
        let r = rig(u64::MAX);
        let s = audio::now() - S;
        let steps = vec![
            r.start(s),
            Step::Frame(s - 300 * MS),
            Step::Send(ToFrames::Stop(s + S)),
        ];
        let (out, done) = r.kept(steps);
        assert_eq!(out.frames[0], (s - 300 * MS, 0));
        assert_eq!(done.first_frame_at, Some(-300 * MS));
    }

    #[test]
    fn a_closed_window_or_lost_display_stops_by_itself_and_keeps_the_file() {
        for (event, reason) in [
            (Step::Closed, StopReason::TargetClosed),
            (Step::DisplayLost, StopReason::DisplayLost),
        ] {
            let r = rig(u64::MAX);
            let s = audio::now() - S;
            let mut steps = vec![r.start(s)];
            steps.extend(frames(s, s + S));
            steps.push(event);
            let (out, done) = r.kept(steps);
            assert_eq!(done.reason, reason);
            assert_eq!(*r.stops.lock().unwrap(), vec![reason]);
            assert!(out.finished);
            assert!(matches!(r.sound.try_recv(), Ok(ToSound::Stop(_))));
        }
    }

    /// Encoder fails: the recording stops by itself with the encoder's reason,
    /// and the file written so far (fragmented, playable up to its last fragment) is kept
    /// even though closing it fails too.
    #[test]
    fn an_encoder_failing_mid_recording_stops_and_keeps_the_file() {
        let mut r = rig(u64::MAX);
        let dir = clip_dir();
        r.ctx.path = dir.join(format!("unit-encoder-failed-{}.mp4", std::process::id()));
        std::fs::write(&r.ctx.path, b"fragments so far").unwrap();
        let s = audio::now() - S;
        let mut steps = vec![r.start(s)];
        steps.extend(frames(s, s + S));
        let mut out = Written {
            fails_from: Some(31),
            ..Written::default()
        };
        let ended = r.run(steps, &mut out);
        let _ = std::fs::remove_file(&r.ctx.path);
        let Ended::Kept(done) = ended else {
            panic!("not kept");
        };
        assert_eq!(done.reason, StopReason::EncoderFailed);
        assert_eq!(*r.stops.lock().unwrap(), vec![StopReason::EncoderFailed]);
        assert_eq!(out.frames.len(), 30, "the frames before the failure");
        assert!(out.finished, "the file was closed as far as it goes");
    }

    #[test]
    fn low_free_space_stops_with_disk_full_within_two_seconds() {
        let mut r = rig(100 * 1024 * 1024);
        let s = r.near_disk_check();
        let t0 = Instant::now();
        let (out, done) = r.kept(vec![r.start(s), Step::Frame(s)]);
        let elapsed = r.ctx.recorded + t0.elapsed();
        assert!(elapsed >= FREE_CHECK_EVERY);
        assert!(elapsed < Duration::from_secs(2));
        assert_eq!(done.reason, StopReason::DiskFull);
        assert_eq!(*r.stops.lock().unwrap(), vec![StopReason::DiskFull]);
        // The screen stayed still: its frame goes in again at the end, so the video track
        // lasts as long as the recording.
        assert_eq!(out.frames.len(), 2);
        assert_eq!(out.frames[1].1, done.duration - S / 60);
        assert!(out.finished);
    }

    #[test]
    fn a_stop_under_half_a_second_is_too_short() {
        let r = rig(u64::MAX);
        let s = audio::now();
        let mut steps = vec![r.start(s)];
        steps.extend(frames(s, s + 200 * MS));
        steps.push(Step::Send(ToFrames::Stop(s + 200 * MS)));
        let mut out = Written::default();
        assert!(matches!(r.run(steps, &mut out), Ended::TooShort));
        assert!(out.finished, "the file is closed so it can be removed");
    }

    /// A window minimised before its first frame delivers no video frames while sound arrives
    /// past `TOO_SHORT`: it must fail rather than report a saved zero-frame clip.
    #[test]
    fn a_recording_with_no_video_frames_fails_even_past_too_short() {
        // Sound alone past TOO_SHORT, stopped by the user.
        let r = rig(u64::MAX);
        let s = audio::now();
        let steps = vec![
            r.start(s),
            Step::Send(ToFrames::Sound(vec![0.1, -0.1], 0)),
            Step::Nothing,
            Step::Send(ToFrames::Sound(vec![0.1, -0.1], 500 * MS)),
            Step::Send(ToFrames::Stop(s + S)),
        ];
        let mut out = Written::default();
        let ended = r.try_run(steps, &mut out);
        assert!(
            matches!(ended, Err(MediaError::Encoder(_))),
            "expected encoder error for zero video frames, got {ended:?}"
        );
        assert_eq!(out.sound_blocks, 2);
        assert!(out.finished, "the writer must close before file cleanup");
        assert!(
            !out.finishing_called,
            "no thumbnail work should start for a zero-frame clip"
        );

        // Every offered frame dropped by a busy encoder past TOO_SHORT.
        let r = rig(u64::MAX);
        let s = audio::now();
        let mut steps = vec![r.start(s)];
        steps.extend(frames(s, s + S));
        steps.push(Step::Send(ToFrames::Stop(s + S)));
        let mut out = Written {
            busy_every: Some(1),
            ..Written::default()
        };
        let ended = r.try_run(steps, &mut out);
        assert!(
            matches!(ended, Err(MediaError::Encoder(_))),
            "expected encoder error when every frame was dropped, got {ended:?}"
        );
        assert!(out.finished);
        assert!(!out.finishing_called);

        // Target closed or display lost past TOO_SHORT with no video frames captured.
        for (event, check) in [
            (
                Step::Closed,
                (|e: &MediaError| matches!(e, MediaError::TargetGone)) as fn(&MediaError) -> bool,
            ),
            (Step::DisplayLost, |e: &MediaError| {
                matches!(e, MediaError::DisplayLost)
            }),
        ] {
            let r = rig(u64::MAX);
            let s = audio::now() - S;
            let steps = vec![r.start(s), event];
            let mut out = Written::default();
            let ended = r.try_run(steps, &mut out);
            assert!(
                matches!(&ended, Err(e) if check(e)),
                "unexpected result for zero-frame loss: {ended:?}"
            );
            assert!(out.finished);
            assert!(!out.finishing_called);
        }
    }

    /// With real frame timing or deferred software read-back, accepting frame 0 does not
    /// submit a video sample yet. If the first real write fails at Stop (even when a header
    /// or audio-only file already exists on disk), the recording must fail rather than keep a
    /// zero-sample clip.
    #[test]
    fn a_deferred_first_write_failure_rejects_the_clip_even_if_a_file_exists() {
        let dir = clip_dir();
        let pid = std::process::id();

        // Case 1: unpaused static recording; frame 0 accepted, Stop's repeat write fails the
        // very first deferred WriteSample, and finish() then has nothing pending and returns Ok.
        let mut r = rig(u64::MAX);
        r.ctx.path = dir.join(format!("unit-deferred-stop-fail-{pid}.mp4"));
        std::fs::write(&r.ctx.path, b"ftyp+audio-only").unwrap();
        let s = audio::now() - S;
        let steps = vec![
            r.start(s),
            Step::Frame(s),
            Step::Send(ToFrames::Stop(s + S)),
        ];
        let mut out = Written {
            deferred: true,
            fail_deferred_write_at: Some(1),
            ..Written::default()
        };
        let ended = r.try_run(steps, &mut out);
        let _ = std::fs::remove_file(&r.ctx.path);
        assert!(
            matches!(ended, Err(MediaError::Encoder(_))),
            "zero submitted video samples must fail even when the file exists, got {ended:?}"
        );
        assert_eq!(out.submitted, 0);
        assert!(out.finished);

        // Case 2: paused static recording; frame 0 accepted, first deferred WriteSample fails
        // inside finish() while the file exists on disk. Thumbnail work may have started in
        // parallel with finish(), so cleanup_unkept must remove both clip and thumbnail.
        let mut r = rig(u64::MAX);
        r.ctx.path = dir.join(format!("unit-deferred-finish-fail-{pid}.mp4"));
        let thumb = dir.join(format!("unit-deferred-finish-fail-{pid}.png"));
        std::fs::write(&r.ctx.path, b"ftyp+audio-only").unwrap();
        let steps = r.paused_clip();
        let mut out = Written {
            deferred: true,
            fail_deferred_write_at: Some(1),
            ..Written::default()
        };
        let ended = r.try_run(steps, &mut out);
        assert!(
            matches!(ended, Err(MediaError::Encoder(_))),
            "first deferred write failing during finish must fail, got {ended:?}"
        );
        assert_eq!(out.submitted, 0);
        assert!(out.finishing_called);
        assert!(out.finished);
        let thumb_path = thumb.clone();
        let handle = std::thread::spawn(move || {
            std::fs::write(&thumb_path, b"thumb").map_err(|e| e.to_string())
        });
        r.ctx
            .ending
            .cleanup_unkept(&r.ctx.path, &thumb, Some(handle));
        assert!(!r.ctx.path.exists(), "rejected clip file must be removed");
        assert!(!thumb.exists(), "rejected thumbnail file must be removed");
    }

    /// A zero-frame stop caused by a full disk or write failure must preserve its original
    /// stop reason instead of collapsing into a generic encoder error.
    #[test]
    fn zero_frame_stops_carry_disk_full_and_write_failed_reasons() {
        // Low free space triggers DiskFull with zero video frames captured.
        let mut r = rig(100 * 1024 * 1024);
        let s = r.near_disk_check();
        let mut out = Written::default();
        let t0 = Instant::now();
        let ended = r.try_run(vec![r.start(s)], &mut out);
        assert!(r.ctx.recorded + t0.elapsed() >= FREE_CHECK_EVERY);
        assert_eq!(*r.stops.lock().unwrap(), vec![StopReason::DiskFull]);
        assert!(
            matches!(ended, Err(MediaError::DiskFull)),
            "zero-frame DiskFull stop must return MediaError::DiskFull, got {ended:?}"
        );

        // A static recording that accepts frame 0 and fails its first deferred write at Stop
        // while disk space is low also surfaces MediaError::DiskFull.
        let r = rig(100 * 1024 * 1024);
        let s = audio::now() - S;
        let steps = vec![
            r.start(s),
            Step::Frame(s),
            Step::Send(ToFrames::Stop(s + S)),
        ];
        let mut out = Written {
            deferred: true,
            fail_deferred_write_at: Some(1),
            ..Written::default()
        };
        let ended = r.try_run(steps, &mut out);
        assert!(
            matches!(ended, Err(MediaError::DiskFull)),
            "deferred first-write failure on a low disk must return MediaError::DiskFull, got {ended:?}"
        );

        // A write error while the clip file is missing triggers WriteFailed with zero video frames.
        let r = rig(u64::MAX);
        let s = audio::now() - S;
        let steps = vec![r.start(s), Step::Send(ToFrames::Sound(vec![0.1, -0.1], 0))];
        let mut out = Written {
            sound_fails_from: Some(1),
            ..Written::default()
        };
        let ended = r.try_run(steps, &mut out);
        assert_eq!(*r.stops.lock().unwrap(), vec![StopReason::WriteFailed]);
        assert!(
            matches!(ended, Err(MediaError::Disk(_))),
            "zero-frame WriteFailed stop must map to MediaError::Disk, got {ended:?}"
        );
    }

    /// Bug 1: a final audio write failing with DiskFull or Disk after a user stop (both in
    /// the post-stop SoundDone wait loop and in take_messages right after Stop) must not be
    /// lost into a generic encoder error when zero video samples were written.
    #[test]
    fn audio_write_errors_after_stop_preserve_disk_full_and_write_failed() {
        let dir = clip_dir();
        let pid = std::process::id();

        // Case A: Sound arrives during the post-stop `while sound_done.is_none()` wait.
        for (err_kind, expect_disk_full) in [(SimErr::DiskFull, true), (SimErr::Disk, false)] {
            let mut r = rig(u64::MAX);
            let (wait_tx, wait_rx) = mpsc::channel();
            r.ctx.on_sound_wait = Some(wait_tx);
            r.ctx.path = dir.join(format!("unit-audio-post-stop-{pid}.mp4"));
            std::fs::write(&r.ctx.path, b"header").unwrap();
            let s = audio::now() - S;
            let tx = r.tx.clone();
            let sender = std::thread::spawn(move || {
                wait_rx
                    .recv()
                    .expect("run must enter the post-stop sound_done wait loop");
                tx.send(ToFrames::Sound(vec![0.1, -0.1], 0)).unwrap();
                tx.send(ToFrames::SoundDone(false)).unwrap();
            });
            let mut feed = Script {
                can_repeat: false,
                steps: vec![r.start(s), Step::Send(ToFrames::Stop(s + S))].into(),
                tx: r.tx.clone(),
            };
            let mut out = Written {
                sound_fails_from: Some(1),
                sound_err: err_kind,
                ..Written::default()
            };
            let ended = run(&mut feed, &mut out, &r.ctx, Primed::default());
            // Drop the hook sender so `sender` cannot block if `run` ever skips the wait loop.
            r.ctx.on_sound_wait = None;
            sender.join().unwrap();
            let _ = std::fs::remove_file(&r.ctx.path);
            assert_eq!(out.sound_blocks, 1);
            if expect_disk_full {
                assert!(
                    matches!(ended, Err(MediaError::DiskFull)),
                    "post-stop audio DiskFull must surface MediaError::DiskFull, got {ended:?}"
                );
            } else {
                assert!(
                    matches!(ended, Err(MediaError::Disk(_))),
                    "post-stop audio Disk error must surface MediaError::Disk, got {ended:?}"
                );
            }
        }

        // Case B: Stop and Sound are drained together in take_messages (Sound arrives right
        // after Stop sets `stop`).
        let mut r = rig(u64::MAX);
        r.ctx.path = dir.join(format!("unit-audio-after-stop-msg-{pid}.mp4"));
        std::fs::write(&r.ctx.path, b"header").unwrap();
        let s = audio::now() - S;
        let stops = Arc::clone(&r.stops);
        r.tx.send(ToFrames::Start(
            s,
            Box::new(move |why| stops.lock().unwrap().push(why)),
        ))
        .unwrap();
        r.tx.send(ToFrames::Stop(s + S)).unwrap();
        r.tx.send(ToFrames::Sound(vec![0.1, -0.1], 0)).unwrap();
        r.tx.send(ToFrames::SoundDone(false)).unwrap();
        let mut feed = Script {
            can_repeat: false,
            steps: VecDeque::new(),
            tx: r.tx.clone(),
        };
        let mut out = Written {
            sound_fails_from: Some(1),
            sound_err: SimErr::DiskFull,
            ..Written::default()
        };
        let ended = run(&mut feed, &mut out, &r.ctx, Primed::default());
        let _ = std::fs::remove_file(&r.ctx.path);
        assert_eq!(out.sound_blocks, 1);
        assert!(
            matches!(ended, Err(MediaError::DiskFull)),
            "audio DiskFull drained right after Stop must surface MediaError::DiskFull, got {ended:?}"
        );
    }

    #[test]
    fn a_rejected_last_picture_is_reported_even_if_the_file_closes() {
        let mut r = rig(u64::MAX);
        r.ctx.path = clip_dir().join(format!("unit-last-video-{}.mp4", std::process::id()));
        std::fs::write(&r.ctx.path, b"saved fragment").unwrap();
        let s = audio::now() - 2 * S;
        let steps = vec![
            r.start(s),
            Step::Frame(s),
            Step::Frame(s + S),
            Step::Send(ToFrames::Stop(s + 2 * S)),
        ];
        let mut out = Written {
            deferred: true,
            fail_deferred_write_at: Some(2),
            ..Written::default()
        };
        let ended = r.run(steps, &mut out);
        std::fs::remove_file(&r.ctx.path).unwrap();
        let Ended::Kept(done) = ended else {
            panic!("no clip")
        };
        assert_eq!(out.write_attempts, 2);
        assert!(out.finished);
        assert_eq!(done.written, 1);
        assert_eq!(done.reason, StopReason::EncoderFailed);
    }

    #[test]
    fn a_rejected_last_sound_block_is_reported_even_if_the_file_closes() {
        let mut r = rig(u64::MAX);
        r.ctx.path = clip_dir().join(format!("unit-last-audio-{}.mp4", std::process::id()));
        std::fs::write(&r.ctx.path, b"saved fragment").unwrap();
        let s = audio::now() - S;
        // Stop and sound arrive together, before the next drain of the queue.
        let Step::Send(start) = r.start(s) else {
            unreachable!()
        };
        r.tx.send(start).unwrap();
        r.tx.send(ToFrames::Stop(s + S)).unwrap();
        r.tx.send(ToFrames::Sound(vec![0.1, -0.1], 0)).unwrap();
        let mut out = Written {
            sound_fails_from: Some(1),
            ..Written::default()
        };
        let ended = r.run(vec![Step::Frame(s)], &mut out);
        std::fs::remove_file(&r.ctx.path).unwrap();
        let Ended::Kept(done) = ended else {
            panic!("no clip")
        };
        assert_eq!(out.sound_blocks, 1);
        assert!(out.finished && done.written > 0);
        assert_eq!(done.reason, StopReason::EncoderFailed);
    }

    #[test]
    fn a_delayed_writer_can_still_leave_a_fragment_after_a_failed_finish() {
        use std::io::Write;
        let mut r = rig(u64::MAX);
        r.ctx.path = clip_dir().join(format!("unit-busy-finish-{}.mp4", std::process::id()));
        let mut file = std::fs::File::create_new(&r.ctx.path).unwrap();
        let mut out = Written {
            deferred: true,
            fail_finalize: true,
            finalize_err: SimErr::DiskFull,
            ..Written::default()
        };
        let steps = r.paused_clip();
        let ended = r.try_run(steps, &mut out);
        file.write_all(b"late fragment").unwrap();
        drop(file);
        assert_eq!(std::fs::read(&r.ctx.path).unwrap(), b"late fragment");
        std::fs::remove_file(&r.ctx.path).unwrap();
        let Ok(Ended::Kept(done)) = ended else {
            panic!("must keep a file still being written: {ended:?}");
        };
        assert_eq!(done.reason, StopReason::DiskFull);
    }

    #[test]
    fn a_name_taken_while_capture_opens_is_no_longer_a_recording_target() {
        let path = clip_dir().join(format!("unit-late-file-{}.mp4", std::process::id()));
        check_recording_name(&path).unwrap();
        std::fs::File::create_new(&path).unwrap();
        check_recording_name(&path).unwrap();
        std::fs::write(&path, b"another file").unwrap();
        let checked = check_recording_name(&path);
        let kept = std::fs::read(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert!(matches!(checked, Err(MediaError::Disk(_))));
        assert_eq!(kept, b"another file");
    }

    #[test]
    fn a_failed_finish_that_leaves_only_the_empty_reservation_is_not_a_saved_clip() {
        let mut r = rig(u64::MAX);
        r.ctx.path = clip_dir().join(format!("unit-empty-finish-{}.mp4", std::process::id()));
        std::fs::File::create_new(&r.ctx.path).unwrap();
        let mut out = Written {
            deferred: true,
            fail_finalize: true,
            finalize_err: SimErr::DiskFull,
            ..Written::default()
        };
        let steps = r.paused_clip();
        let ended = r.try_run(steps, &mut out);
        std::fs::remove_file(&r.ctx.path).unwrap();
        assert_eq!(out.submitted, 1);
        assert!(matches!(ended, Err(MediaError::DiskFull)), "{ended:?}");
    }

    /// Bug 2: a user-stopped partial clip (>=1 submitted video sample) whose Finalize fails
    /// because the disk filled or writing failed is kept, and its reason must reflect
    /// DiskFull / WriteFailed rather than staying StopReason::User.
    #[test]
    fn user_stopped_partial_clip_surfaces_disk_full_and_write_failed_when_finalize_fails() {
        let dir = clip_dir();
        let pid = std::process::id();

        // The frame is submitted inside finish() before Finalize fails.
        for (label, free, finalize_err, expected) in [
            (
                "encoder",
                u64::MAX,
                SimErr::Encoder,
                StopReason::EncoderFailed,
            ),
            (
                "disk-full",
                u64::MAX,
                SimErr::DiskFull,
                StopReason::DiskFull,
            ),
            (
                "low-space",
                100 * 1024 * 1024,
                SimErr::Encoder,
                StopReason::DiskFull,
            ),
            (
                "write-failed",
                u64::MAX,
                SimErr::Disk,
                StopReason::WriteFailed,
            ),
        ] {
            let mut r = rig(free);
            r.ctx.path = dir.join(format!("unit-partial-finalize-{label}-{pid}.mp4"));
            std::fs::write(&r.ctx.path, b"fragmented-with-video").unwrap();
            let steps = r.paused_clip();
            let mut out = Written {
                deferred: true,
                fail_finalize: true,
                finalize_err,
                ..Written::default()
            };
            let ended = r.try_run(steps, &mut out);
            let _ = std::fs::remove_file(&r.ctx.path);
            let Ok(Ended::Kept(done)) = ended else {
                panic!("{label}: partial clip must be kept, got {ended:?}");
            };
            assert_eq!(done.written, 1, "{label}");
            assert_eq!(out.submitted, 1, "{label}");
            assert!(out.finished, "{label}");
            assert_eq!(
                done.reason, expected,
                "{label}: kept partial clip must report {expected:?}, not {:?}",
                done.reason
            );
        }
    }

    /// Bug 4: a generic last-frame failure must not mask a more specific DiskFull or Disk
    /// error from finalization, and an earlier DiskFull must not be masked by a later generic
    /// encoder error.
    #[test]
    fn more_specific_finalize_error_is_not_masked_by_earlier_generic_stop_error() {
        let dir = clip_dir();
        let pid = std::process::id();

        let fail = |label: &str, deferred_err, finalize_err| {
            let mut r = rig(u64::MAX);
            r.ctx.path = dir.join(format!("unit-{label}-{pid}.mp4"));
            std::fs::write(&r.ctx.path, b"header").unwrap();
            let s = audio::now() - S;
            let steps = vec![
                r.start(s),
                Step::Frame(s),
                Step::Send(ToFrames::Stop(s + S)),
            ];
            let mut out = Written {
                deferred: true,
                fail_deferred_write_at: Some(1),
                deferred_err,
                fail_finalize: true,
                finalize_err,
                ..Written::default()
            };
            let ended = r.try_run(steps, &mut out);
            let _ = std::fs::remove_file(&r.ctx.path);
            ended
        };

        // Generic last-frame failure followed by explicit DiskFull from Finalize -> DiskFull.
        let ended = fail("mask-diskfull", SimErr::Encoder, SimErr::DiskFull);
        assert!(
            matches!(ended, Err(MediaError::DiskFull)),
            "DiskFull from Finalize must beat earlier generic Encoder error, got {ended:?}"
        );

        // Generic last-frame failure followed by explicit Disk error from Finalize -> Disk.
        let ended = fail("mask-disk", SimErr::Encoder, SimErr::Disk);
        assert!(
            matches!(ended, Err(MediaError::Disk(_))),
            "Disk error from Finalize must beat earlier generic Encoder error, got {ended:?}"
        );

        // Explicit DiskFull at Stop followed by generic Finalize failure -> stays DiskFull.
        let ended = fail("keep-diskfull", SimErr::DiskFull, SimErr::Encoder);
        assert!(
            matches!(ended, Err(MediaError::DiskFull)),
            "earlier DiskFull must not be masked by generic Finalize error, got {ended:?}"
        );
    }

    #[test]
    fn discarding_cannot_delete_a_later_recording_at_the_same_path() {
        let r = rig(u64::MAX);
        let clip = clip_dir().join(format!("unit-discard-{}.mp4", std::process::id()));
        let thumb = clip.with_extension("png");
        std::fs::write(&clip, b"discard").unwrap();
        // The frame thread removed the clip. This recording had no thumbnail.
        r.ctx.ending.cleanup_unkept(&clip, &thumb, None);
        assert!(!clip.exists());
        std::fs::write(&clip, b"next clip").unwrap();
        std::fs::write(&thumb, b"next thumb").unwrap();
        // The owner finally joins it, after both names have been taken again.
        let mut link = Link {
            frames: r.tx,
            wake: None,
            sound: r.ctx.sound.clone(),
            thread: None,
            sound_thread: None,
            mic: Arc::new(Mutex::new(AudioSourceState::Silent(Silent::Off))),
            mic_level: MicLevel::default(),
            stopped_at: Arc::new(AtomicI64::new(i64::MAX)),
            out_path: clip.clone(),
            thumbnail_path: thumb.clone(),
            ending: r.ctx.ending,
            first: r.ctx.first,
        };
        link.discard();
        assert_eq!(std::fs::read(&clip).unwrap(), b"next clip");
        assert_eq!(std::fs::read(&thumb).unwrap(), b"next thumb");
        std::fs::remove_file(clip).unwrap();
        std::fs::remove_file(thumb).unwrap();
    }

    fn stopping_link(r: &Rig) -> Link {
        Link {
            frames: r.tx.clone(),
            wake: None,
            sound: r.ctx.sound.clone(),
            thread: None,
            sound_thread: None,
            mic: Arc::new(Mutex::new(AudioSourceState::Silent(Silent::Off))),
            mic_level: MicLevel::default(),
            stopped_at: Arc::new(AtomicI64::new(i64::MAX)),
            out_path: r.ctx.path.clone(),
            thumbnail_path: r.ctx.path.clone(),
            ending: Arc::clone(&r.ctx.ending),
            first: Arc::clone(&r.ctx.first),
        }
    }

    #[test]
    fn quit_stops_both_tracks_before_publishing_a_kept_clip() {
        for owner_first in [true, false] {
            let r = rig(u64::MAX);
            let recorder = Recorder {
                link: Some(stopping_link(&r)),
                timing: Stamper::new(audio::now() - S),
                mic_level: MicLevel::default(),
            };
            let (send, received) = mpsc::channel();
            if !owner_first {
                r.ctx.ending.delivery(None);
            }
            assert!(received.try_recv().is_err());
            recorder.when_kept(move || send.send(()).unwrap());
            if owner_first {
                assert!(received.try_recv().is_err());
            }
            let _ = recorder.stop_without_remux();
            let Ok(ToFrames::Stop(at)) = r.ctx.rx.try_recv() else {
                panic!("still capturing at Quit");
            };
            assert!(matches!(r.sound.try_recv(), Ok(ToSound::Stop(t)) if t == at));
            assert_eq!(r.ctx.ending.mode.load(Ordering::SeqCst), FINISH_ONLY);
            r.ctx.ending.delivery(None);
            received.try_recv().unwrap();
            assert!(received.try_recv().is_err());
            assert!(r.ctx.rx.try_recv().is_err());
            assert!(r.sound.try_recv().is_err());
        }
    }

    #[test]
    fn stop_freezes_both_tracks_before_the_review_worker_joins() {
        let r = rig(u64::MAX);
        let at = audio::now() - S;
        let link = stopping_link(&r);
        link.stop_at(at);
        assert!(matches!(r.ctx.rx.try_recv(), Ok(ToFrames::Stop(t)) if t == at));
        assert!(matches!(r.sound.try_recv(), Ok(ToSound::Stop(t)) if t == at));
        assert_eq!(link.stopped_at.load(Ordering::SeqCst), at);
        let recorder = Recorder {
            link: Some(link),
            timing: Stamper::new(at - S),
            mic_level: MicLevel::default(),
        };
        // Neither another request nor joining later moves the end past the click.
        recorder.request_stop();
        assert_eq!(recorder.elapsed(), S);
        let _ = recorder.stop();
        assert!(r.ctx.rx.try_recv().is_err());
        assert!(r.sound.try_recv().is_err());
    }

    /// Bug 3 (`Recorder::stop_without_remux`): sets `FINISH_ONLY` (skipping remux and
    /// thumbnail work) and returns the frame thread's real result instead of swallowing a
    /// zero-sample rejection.
    #[test]
    fn stop_without_remux_sets_finish_only_and_returns_real_outcome() {
        let r = rig(u64::MAX);
        let ending = Arc::clone(&r.ctx.ending);
        let s = audio::now() - S;
        r.tx.send(ToFrames::Start(s, Box::new(|_| {}))).unwrap();
        r.tx.send(ToFrames::SoundDone(false)).unwrap();
        let tx = r.tx.clone();
        let ctx = r.ctx;
        let path = ctx.path.clone();
        let thread = std::thread::spawn(move || {
            let mut feed = Script {
                can_repeat: false,
                steps: VecDeque::new(),
                tx: tx.clone(),
            };
            let mut out = Written::default();
            match run(&mut feed, &mut out, &ctx, Primed::default()) {
                Ok(Ended::Kept(done)) => Ok(Summary {
                    path: ctx.path.clone(),
                    duration: done.duration,
                    frames_written: done.written,
                    frames_dropped: done.dropped,
                    encoder: EncoderKind::Hardware,
                    without_sound: false,
                    thumbnail: None,
                    remux_ms: 0,
                    first_frame_at: done.first_frame_at,
                    stopped: done.reason,
                }),
                Ok(Ended::TooShort) => Err(MediaError::TooShort),
                Ok(Ended::Discarded) => Err(MediaError::Cancelled),
                Err(e) => Err(e),
            }
        });
        let sound_rx = r.sound;
        let (sound_tx, _) = mpsc::channel();
        let recorder = Recorder {
            link: Some(Link {
                frames: r.tx,
                wake: None,
                sound: sound_tx,
                thread: Some(thread),
                sound_thread: None,
                mic: Arc::new(Mutex::new(AudioSourceState::Silent(Silent::Off))),
                mic_level: MicLevel::default(),
                stopped_at: Arc::new(AtomicI64::new(i64::MAX)),
                out_path: path.clone(),
                thumbnail_path: path,
                ending: Arc::clone(&ending),
                first: Arc::new(Mutex::new(None)),
            }),
            timing: Stamper::new(s),
            mic_level: MicLevel::default(),
        };
        let result = recorder.stop_without_remux();
        drop(sound_rx);
        assert_eq!(ending.mode.load(Ordering::SeqCst), FINISH_ONLY);
        assert!(
            matches!(result, Err(MediaError::Encoder(_))),
            "zero-sample shutdown stop must surface its error, got {result:?}"
        );
    }

    #[test]
    fn discard_while_armed_or_recording_keeps_nothing() {
        let r = rig(u64::MAX);
        let mut out = Written::default();
        let armed = vec![Step::Send(ToFrames::Discard)];
        assert!(matches!(r.run(armed, &mut out), Ended::Discarded));
        let r = rig(u64::MAX);
        let s = audio::now();
        let mut steps = vec![r.start(s)];
        steps.extend(frames(s, s + S));
        steps.push(Step::Send(ToFrames::Discard));
        assert!(matches!(r.run(steps, &mut out), Ended::Discarded));
    }

    #[test]
    fn a_pause_asked_while_the_source_waits_leaves_out_its_frame() {
        let r = rig(u64::MAX);
        let s = audio::now() - 3 * S;
        let mut steps = vec![r.start(s)];
        steps.extend(frames(s, s + 2 * S));
        // Captured 5 ms after the pause, handed over before the frame thread read the pause.
        steps.push(Step::FrameWith(
            s + 2 * S + 5 * MS,
            ToFrames::Pause(s + 2 * S),
        ));
        steps.push(Step::Send(ToFrames::Stop(s + 3 * S)));
        let (out, done) = r.kept(steps);
        assert!(out.frames.iter().all(|&(c, _)| c < s + 2 * S));
        assert_eq!(done.duration, 2 * S);
    }

    /// A source whose window closed: it says so at once on every call.
    struct Closed(Arc<AtomicI64>);

    impl Feed for Closed {
        type Frame = Ticks;

        fn next(&mut self, _: u32) -> Option<Event<Ticks>> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Some(Event::Closed)
        }

        fn capture_time(frame: &Ticks) -> Ticks {
            *frame
        }
    }

    #[test]
    fn a_lost_source_ends_priming_and_handles_start_and_cancellation() {
        for (lost, reason) in [
            (Step::Closed, StopReason::TargetClosed),
            (Step::DisplayLost, StopReason::DisplayLost),
        ] {
            // Priming stops as soon as the source reports loss and keeps the last frame.
            let r = rig(u64::MAX);
            let mut feed = Script {
                can_repeat: false,
                steps: [Step::Frame(42), lost].into(),
                tx: r.tx.clone(),
            };
            let checks = std::cell::Cell::new(0);
            let primed = prime(&mut feed, || {
                checks.set(checks.get() + 1);
                checks.get() > 2
            });
            assert_eq!(checks.get(), 2);
            assert_eq!(primed.held, Some(42));
            assert_eq!(primed.gone, Some(reason));

            // Discard after SoundDone cancels cleanly without calling the stop callback or
            // polling the lost source again.
            let calls = Arc::new(AtomicI64::new(0));
            let mut closed_feed = Closed(Arc::clone(&calls));
            r.tx.send(ToFrames::SoundDone(false)).unwrap();
            r.tx.send(ToFrames::Discard).unwrap();
            let ended = run(&mut closed_feed, &mut Written::default(), &r.ctx, primed).unwrap();
            assert!(matches!(ended, Ended::Discarded));
            assert!(r.stops.lock().unwrap().is_empty());
            assert_eq!(calls.load(Ordering::SeqCst), 0);

            // Stop or owner disconnect during the armed wait also discards without polling.
            for send_stop in [true, false] {
                let r = rig(u64::MAX);
                let calls = Arc::new(AtomicI64::new(0));
                let mut closed_feed = Closed(Arc::clone(&calls));
                let primed = Primed {
                    held: Some(42),
                    gone: Some(reason),
                };
                if send_stop {
                    r.tx.send(ToFrames::Stop(audio::now())).unwrap();
                } else {
                    drop(r.tx);
                }
                let ended = run(&mut closed_feed, &mut Written::default(), &r.ctx, primed).unwrap();
                assert!(matches!(ended, Ended::Discarded));
                assert!(r.stops.lock().unwrap().is_empty());
                assert_eq!(calls.load(Ordering::SeqCst), 0);
            }

            // Start after a priming loss stops at the start with the original reason and
            // preserves message order (SoundDone before Start), without polling the source.
            let r = rig(u64::MAX);
            let calls = Arc::new(AtomicI64::new(0));
            let mut closed_feed = Closed(Arc::clone(&calls));
            let primed = Primed {
                held: Some(42),
                gone: Some(reason),
            };
            r.tx.send(ToFrames::SoundDone(false)).unwrap();
            let stops = Arc::clone(&r.stops);
            r.tx.send(ToFrames::Start(
                audio::now(),
                Box::new(move |why| stops.lock().unwrap().push(why)),
            ))
            .unwrap();
            let ended = run(&mut closed_feed, &mut Written::default(), &r.ctx, primed).unwrap();
            assert!(matches!(ended, Ended::TooShort));
            assert_eq!(*r.stops.lock().unwrap(), vec![reason]);
            assert_eq!(calls.load(Ordering::SeqCst), 0);
        }
    }

    #[test]
    fn a_window_closed_during_the_countdown_is_not_polled_and_stops_at_the_start() {
        let mut r = rig(u64::MAX);
        let (waiting, wait) = mpsc::channel();
        r.ctx.on_countdown_wait = Some(waiting);
        let calls = Arc::new(AtomicI64::new(0));
        let mut feed = Closed(Arc::clone(&calls));
        let (tx, stops) = (r.tx.clone(), Arc::clone(&r.stops));
        let starter = std::thread::spawn(move || {
            // Enter the wait with no message, then wake once before Start.
            // Send Start even on timeout so a broken countdown can finish.
            let entered = || wait.recv_timeout(Duration::from_secs(10)).is_ok();
            let closed = entered();
            tx.send(ToFrames::SoundDone(false)).unwrap();
            let waited_again = closed && entered();
            let cb: OnStop = Box::new(move |reason| stops.lock().unwrap().push(reason));
            tx.send(ToFrames::Start(audio::now(), cb)).unwrap();
            waited_again
        });
        let ended = run(
            &mut feed,
            &mut Written::default(),
            &r.ctx,
            Primed::default(),
        )
        .unwrap();
        assert!(starter.join().unwrap(), "the countdown did not wait twice");
        assert!(matches!(ended, Ended::TooShort));
        assert_eq!(*r.stops.lock().unwrap(), vec![StopReason::TargetClosed]);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    /// Too little room for a copy, enough for the index: the clip is finished in place.
    #[test]
    #[ignore = "media: needs the GPU encoder; run with --ignored"]
    fn finishing_in_place_needs_room_only_for_the_index() {
        let dir = clip_dir();
        let clip = dir.join(format!("in-place-room-{}.mp4", std::process::id()));
        struct Gone(PathBuf);
        impl Drop for Gone {
            fn drop(&mut self) {
                let _ = std::fs::remove_file(&self.0);
            }
        }
        let _gone = Gone(clip.clone());
        let device = crate::GraphicsDevice::new().unwrap();
        let size = Size { w: 640, h: 360 };
        crate::write_pattern_clip(&clip, size, 30, 45, &device).unwrap();
        let low = INDEX_MARGIN + 64 * 1024;
        assert_eq!(remux_if_room(&clip, &move |_| low, &|| false), Remux::Done);
        assert!(!crate::clip_is_fragmented(&clip).unwrap());
    }

    #[test]
    fn the_remux_is_skipped_without_room_for_its_copy() {
        let dir = clip_dir();
        let clip = dir.join(format!("remux-room-{}.mp4", std::process::id()));
        /// Deletes the clip even when an assertion fails.
        struct Gone(PathBuf);
        impl Drop for Gone {
            fn drop(&mut self) {
                let _ = std::fs::remove_file(&self.0);
            }
        }
        let _gone = Gone(clip.clone());
        let bytes = vec![7u8; 4096];
        std::fs::write(&clip, &bytes).unwrap();
        // Free space under the clip's size plus MIN_FREE_BYTES: not tried, file untouched.
        let low = MIN_FREE_BYTES + 4095;
        assert_eq!(
            remux_if_room(&clip, &move |_| low, &|| false),
            Remux::Skipped
        );
        assert_eq!(std::fs::read(&clip).unwrap(), bytes);
        // With room it is tried (and fails on a file that is not an MP4; the file stays).
        assert_eq!(
            remux_if_room(&clip, &|_| u64::MAX, &|| false),
            Remux::Failed
        );
        assert_eq!(std::fs::read(&clip).unwrap(), bytes);
        // Discarded meanwhile: given up at once, the file as it was, no temporary.
        let t0 = Instant::now();
        assert_eq!(
            remux_if_room(&clip, &|_| u64::MAX, &|| true),
            Remux::Cancelled
        );
        assert!(t0.elapsed() < Duration::from_secs(1));
        assert_eq!(std::fs::read(&clip).unwrap(), bytes);
        let name = clip.file_name().unwrap().to_string_lossy().into_owned();
        assert!(std::fs::read_dir(dir).unwrap().flatten().all(|e| {
            !e.file_name()
                .to_string_lossy()
                .starts_with(&format!("~{name}."))
        }));
    }

    #[test]
    fn write_errors_name_their_cause() {
        let enc = MediaError::Encoder("WriteSample video: failed".into());
        assert_eq!(
            classify(&MediaError::DiskFull, false, true),
            StopReason::DiskFull
        );
        assert_eq!(
            classify(&MediaError::Disk("write failed".into()), false, true),
            StopReason::WriteFailed
        );
        assert_eq!(
            classify(&MediaError::Disk("write failed".into()), true, true),
            StopReason::DiskFull
        );
        assert_eq!(
            classify(&MediaError::TargetGone, false, true),
            StopReason::TargetClosed
        );
        assert_eq!(
            classify(&MediaError::DisplayLost, false, true),
            StopReason::DisplayLost
        );
        assert_eq!(classify(&enc, true, true), StopReason::DiskFull);
        assert_eq!(classify(&enc, false, false), StopReason::WriteFailed);
        assert_eq!(classify(&enc, false, true), StopReason::EncoderFailed);
    }

    #[test]
    fn downscale_box_filter_and_reciprocal_match_reference() {
        for c in (1u32..=128).chain([255, 256, 511, 512, 1023, 1024, 2047, 2048, 4094, 4095, 4096])
        {
            let recip = (1u64 << 32).div_ceil(u64::from(c));
            let half = c / 2;
            for q in [0u32, 1, 127, 254, 255] {
                for delta in [0u32, half.saturating_sub(1), half, c - 1] {
                    let sum = (q * c + delta).min(255 * c);
                    assert_eq!(
                        div_round_u8(sum, half, c, recip),
                        ((sum + half) / c) as u8,
                        "c={c} sum={sum}"
                    );
                }
            }
        }
        for &(sw, sh, dw, dh, pad) in &[
            (137usize, 89usize, 53usize, 31usize, 7usize),
            (64, 36, 16, 9, 0),
            (17, 11, 31, 19, 4),
            (1, 5, 1, 2, 13),
        ] {
            let stride = sw * 4 + pad;
            let p = Picture {
                size: Size {
                    w: sw as u32,
                    h: sh as u32,
                },
                stride,
                bgra: (0..sh * stride - pad)
                    .map(|i| (i.wrapping_mul(37) ^ (i >> 3)) as u8)
                    .collect(),
            };
            let span = |i: usize, n: usize, len: usize| {
                let a = i * len / n;
                (a, ((i + 1) * len / n).max(a + 1).min(len))
            };
            let mut expected = Vec::with_capacity(dw * dh * 3);
            for y in 0..dh {
                let (y0, y1) = span(y, dh, sh);
                for x in 0..dw {
                    let (x0, x1) = span(x, dw, sw);
                    let mut sum = [0u32; 3];
                    for row in y0..y1 {
                        for col in x0..x1 {
                            let at = row * stride + col * 4;
                            sum[0] += u32::from(p.bgra[at + 2]);
                            sum[1] += u32::from(p.bgra[at + 1]);
                            sum[2] += u32::from(p.bgra[at]);
                        }
                    }
                    let c = ((x1 - x0) * (y1 - y0)) as u32;
                    expected.extend(sum.iter().map(|v| ((v + c / 2) / c) as u8));
                }
            }
            assert_eq!(
                downscale_rgb(
                    &p,
                    Size {
                        w: dw as u32,
                        h: dh as u32
                    }
                ),
                expected
            );
        }
    }

    #[test]
    fn thumbnail_rgb_matches_a_pixel_walk_with_and_without_row_padding() {
        for w in 1..=65 {
            for pad in [0, 1, 4, 17] {
                let stride = w * 4 + pad;
                let size = Size { w: w as u32, h: 3 };
                let p = Picture {
                    size,
                    stride,
                    // The last row need not include its padding.
                    bgra: (0..3 * stride - pad).map(|i| (i * 43) as u8).collect(),
                };
                let mut expected = Vec::new();
                for y in 0..3 {
                    for x in 0..w {
                        let at = y * stride + x * 4;
                        expected.extend(p.bgra[at..at + 3].iter().rev().copied());
                    }
                }
                assert_eq!(downscale_rgb(&p, size), expected);
            }
        }
    }

    #[test]
    fn the_thumbnail_fits_inside_728_by_364() {
        let sz = |w, h| Size { w, h };
        assert_eq!(fit_inside(sz(3840, 2160), THUMBNAIL_MAX), sz(647, 364));
        assert_eq!(fit_inside(sz(1000, 200), THUMBNAIL_MAX), sz(728, 146));
        assert_eq!(fit_inside(sz(300, 200), THUMBNAIL_MAX), sz(300, 200));
        // Written and read back, with row padding.
        let exact = Picture {
            bgra: vec![
                10, 20, 30, 255, 40, 50, 60, 255, 0, 0, 0, 0, // row 0 + 4-byte pad
                70, 80, 90, 255, 100, 110, 120, 255, 0, 0, 0, 0, // row 1 + 4-byte pad
            ],
            stride: 12,
            size: sz(2, 2),
        };
        let dir = clip_dir();
        let out = dir.join(format!("thumb-roundtrip-{}.png", std::process::id()));
        write_thumbnail(&exact, &out).unwrap();
        let bytes = std::fs::read(&out).unwrap();
        let _ = std::fs::remove_file(&out);
        let decoder = png::Decoder::new(std::io::Cursor::new(bytes));
        let mut reader = decoder.read_info().unwrap();
        let mut buf = vec![0u8; reader.output_buffer_size().unwrap()];
        let info = reader.next_frame(&mut buf).unwrap();
        assert_eq!((info.width, info.height), (2, 2));
        assert_eq!(
            &buf[..info.buffer_size()],
            &[30, 20, 10, 60, 50, 40, 90, 80, 70, 120, 110, 100]
        );
    }

    #[test]
    fn open_texture_on_shares_first_frame_across_devices() {
        use windows::Win32::Graphics::Dxgi::Common::{
            DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
        };

        let a = GraphicsDevice::new().expect("device A");
        let b = GraphicsDevice::new().expect("device B");
        let desc = D3D11_TEXTURE2D_DESC {
            Width: 32,
            Height: 24,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: D3D11_RESOURCE_MISC_SHARED.0 as u32,
        };
        let tex = texture_like(a.device(), &desc).expect("shared texture on A");

        // Same device returns the texture on A directly.
        let same = open_texture_on(&tex, a.device()).expect("same device");
        // SAFETY: plain getter on a live texture.
        let same_dev = unsafe { same.GetDevice() }.expect("GetDevice");
        assert_eq!(same_dev.as_raw(), a.device().as_raw());

        // Separate device opens the shared handle on B with identical geometry and format.
        let opened = open_texture_on(&tex, b.device()).expect("opened on separate device B");
        // SAFETY: plain getter on a live texture.
        let opened_dev = unsafe { opened.GetDevice() }.expect("GetDevice");
        assert_eq!(opened_dev.as_raw(), b.device().as_raw());
        let mut got = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: `got` is a valid out pointer for `GetDesc`.
        unsafe { opened.GetDesc(&mut got) };
        assert_eq!((got.Width, got.Height, got.Format), (32, 24, desc.Format));
    }
}
