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

#![expect(unsafe_code, reason = "recording shares textures across D3D11 devices")]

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
    D3D11_MAPPED_SUBRESOURCE, D3D11_RESOURCE_MISC_SHARED, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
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
pub(crate) const MIN_FREE_BYTES: u64 = 500 * 1024 * 1024;
/// The thumbnail is the first frame fitted inside this size (never enlarged).
pub(crate) const THUMBNAIL_MAX: Size = Size { w: 728, h: 364 };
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
    pending: VecDeque<(Ticks, Toggle)>,
    last_event: Ticks,
}

impl Stamper {
    fn new(start: Ticks) -> Stamper {
        Stamper {
            start,
            clock: PauseClock::start(start),
            held: 0,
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
                    self.clock.pause(at);
                }
                Toggle::Resume => {
                    self.clock.resume(at);
                }
            }
        }
    }

    /// Earliest capture time whose media time reaches `min_media`, or `None` while paused or
    /// when pause/resume events are still pending.
    fn capture_time_for_media(&self, min_media: Ticks) -> Option<Ticks> {
        if !self.pending.is_empty() {
            return None;
        }
        self.clock.capture_time_for_media(min_media)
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
/// Reuses buffers returned by `take_buf` (`AudioCapture::read_into`) so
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
    /// The first frame written, for the owner ([`Recorder::first_frame_on`]).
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
        StopReason::EncoderFailed => 1,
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
        StopReason::User | StopReason::EncoderFailed => match write_err {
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
        let mut desc = crate::convert::texture_desc(t);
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
        let mut desc = crate::convert::texture_desc(&source_tex);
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
    // SAFETY: the query belongs to the context's device and `done` is a live local.
    unsafe {
        if let Some(q) = snip_win::event_query(device).ok().flatten() {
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
    let mut desc = crate::convert::texture_desc(src);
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
pub(crate) fn texture_like(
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
    clip_removed: AtomicBool,
    thumbnail_removed: AtomicBool,
}

impl EndState {
    fn new() -> Self {
        Self {
            mode: AtomicU8::new(KEEP),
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

/// Where the frame thread's part of [`Recorder::prepare`] went, in ms, for the line
/// `recording prepared`: the capture opened, the encoder made (on its own thread meanwhile),
/// the capture primed until the encoder was there.
#[derive(Debug, Clone, Copy, Default)]
struct FramePhases {
    source_ms: f64,
    encoder_ms: f64,
    prime_ms: f64,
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

/// The frame thread prepares the source and writer, reports ready and runs the recording.
/// At Stop it remuxes the clip while a worker writes the thumbnail.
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
        phases.source_ms = crate::player::ms_since(t);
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
                    (made, crate::player::ms_since(t))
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
            phases.prime_ms = crate::player::ms_since(t);
            let made = maker.join().map_or_else(
                |_| Err(MediaError::Encoder("the encoder thread failed".into())),
                |(made, ms)| {
                    phases.encoder_ms = ms;
                    made
                },
            );
            (made, Some(primed))
        });
        let (out, kind) = made
            .and_then(|w| {
                let writer = w.0;
                let kind = writer.kind();
                let first = Arc::clone(&ctx.first);
                WriterOut::new(writer, &g, first, job.thumbnail_path.clone()).map(|out| (out, kind))
            })
            .inspect_err(|_| {
                // The name Core took for this recording, empty or partly written: it goes.
                remove_clip(&job.out_path, &ctx.ending.clip_removed);
            })?;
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
    drop(source);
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
        if thumbnail.is_some() {
            return unkept(MediaError::Cancelled, thumbnail);
        }
        remove_clip(&job.out_path, &ctx.ending.clip_removed);
        return Err(MediaError::Cancelled);
    }
    let t0 = Instant::now();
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
        return unkept(MediaError::Cancelled, None);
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
                    let _ = sound_ready_tx.send(crate::player::ms_since(t0));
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
        let frames_ready_ms = crate::player::ms_since(t0);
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

    /// The first frame written, opened on `target`: returns the texture directly when
    /// `target` is the recorder's own device, or opens its DXGI shared handle on `target`
    /// when the recorder runs on a separate D3D11 device.
    pub fn first_frame_on(&self, target: &ID3D11Device) -> Option<ID3D11Texture2D> {
        let l = self.link.as_ref()?;
        let texture = {
            let first = l.first.lock().unwrap_or_else(PoisonError::into_inner);
            first.as_ref()?.0.clone()
        };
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
mod tests;
