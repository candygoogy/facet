//! The clip player: Media Foundation's media engine in frame-server mode. The player owns
//! no window. Its worker thread asks the engine for each new frame (`OnVideoStreamTick`) and
//! copies it (`TransferVideoFrame`) into one of the player's three BGRA textures; the clip
//! window takes the newest with [`Player::frame`] and paints it with
//! `Renderer::texture_image`, fitting it to its area itself.
//!
//! All Media Foundation work runs on that worker thread (multithreaded COM), so the clip
//! window's thread keeps whatever apartment it needs for its dialogs. While playing, the
//! worker sleeps on a high-resolution timer until about a frame after the last one, then asks
//! every millisecond; commands and the engine's events wake it at once.
//!
//! The engine drops some seeks: paused from playing (and before its first frame), it can
//! answer `SetCurrentTimeEx` with `SEEKING` and `SEEKED` at once while its time stays where it
//! was and no frame comes, for that seek and the ones after it for seconds. A frame step
//! (`FrameStep`) wakes it, often only the second one; after that, seeks land again. So the
//! worker checks each seek as it asks it (the engine takes a seek at once: its time is the time
//! asked, or it is seeking) and, while the engine drops it, steps a frame and asks again, at
//! most [`WAKE_STEPS`] times (see [`seek_dropped`]).

#![allow(unsafe_code)]

use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use snip_geometry::Size;
use windows::Win32::Foundation::{CloseHandle, HANDLE, RECT, S_OK};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_QUERY_DESC, D3D11_QUERY_EVENT,
    D3D11_RESOURCE_MISC_SHARED, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, ID3D11Device,
    ID3D11DeviceContext, ID3D11Query, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Media::MediaFoundation::{
    CLSID_MFMediaEngineClassFactory, IMFDXGIDeviceManager, IMFMediaEngine,
    IMFMediaEngineClassFactory, IMFMediaEngineEx, IMFMediaEngineNotify, IMFMediaEngineNotify_Impl,
    MF_MEDIA_ENGINE_CALLBACK, MF_MEDIA_ENGINE_DXGI_MANAGER, MF_MEDIA_ENGINE_EVENT,
    MF_MEDIA_ENGINE_EVENT_ENDED, MF_MEDIA_ENGINE_EVENT_ERROR,
    MF_MEDIA_ENGINE_EVENT_FRAMESTEPCOMPLETED, MF_MEDIA_ENGINE_EVENT_LOADEDMETADATA,
    MF_MEDIA_ENGINE_EVENT_SEEKED, MF_MEDIA_ENGINE_EVENT_SEEKING, MF_MEDIA_ENGINE_SEEK_MODE_NORMAL,
    MF_MEDIA_ENGINE_VIDEO_OUTPUT_FORMAT, MF_MT_FRAME_RATE, MF_PD_DURATION,
};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::System::Threading::{
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateEventW, CreateWaitableTimerExW, INFINITE,
    SetEvent, SetWaitableTimer, TIMER_ALL_ACCESS, WaitForMultipleObjects, WaitForSingleObject,
};
use windows::core::{BSTR, Interface, PCWSTR, implement};

use crate::device::dev_err;
use crate::encoder::{MfRuntime, attributes};
use crate::timeline::{
    FALLBACK_FPS, TICKS_PER_SECOND, Ticks, TrimRange, fps_from_ratio, frame_count, frame_duration,
    last_time_of, nearest_frame, time_of,
};
use crate::{GraphicsDevice, MediaError};

/// Textures a frame can be in: the one the caller shows, the newest ready one, the one being
/// written.
const SLOTS: usize = 3;
/// How often the worker asks for a new frame once one is due, and while seeking.
const POLL: Duration = Duration::from_millis(1);
/// The worker wakes this long before the next frame is due.
const EARLY: Duration = Duration::from_millis(2);
/// After a seek with nothing new ticked, how long until the engine's picture goes over as
/// provisional (or is taken, when it was the frame sought before the seek).
const SETTLE: Duration = Duration::from_millis(40);
/// After a seek with nothing new ticked, how long until it is asked of the engine once more
/// (paused), or until the engine's picture is taken as the frame sought (playing, so playing
/// goes on; or once asked again: the frame sought was not stored, on a still screen, so the
/// picture of the one before is its picture). Until then the picture stays provisional.
const SETTLE_LIMIT: Duration = Duration::from_millis(500);
/// Frame steps made to wake an engine that drops a seek. Measured 2026-12-24 (offscreen, paused
/// after playing): the seek after the first step was dropped again, whenever it was asked in the
/// next 1.5 s; the one after the second step was always taken, 3 ms after the pause.
const WAKE_STEPS: u8 = 4;
/// Longest wait for the graphics card to finish a frame's copy into a shared texture. Handed
/// over before that, the texture still holds an older picture, which stays while paused. A
/// busy card (a game, an export) takes more than 50 ms; a lost one ends the wait at once.
const COPY_LIMIT: Duration = Duration::from_millis(500);
/// A seek (with its recovery) still running after this is given up.
const SEEK_GIVE_UP: Duration = Duration::from_secs(5);
/// Longest wait for a clip's size and length.
const OPEN_TIMEOUT: Duration = Duration::from_secs(10);

/// Snapshot of player state read in a single lock by the clip window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlayerSnapshot {
    /// Whether the player is currently playing.
    pub playing: bool,
    /// Current playback/seek frame index.
    pub position_frame: u64,
    /// Fatal engine error, if playback stopped due to one.
    pub error: Option<String>,
}

/// Plays one clip offscreen, frame-exact, for the clip window.
///
/// After a graphics reset the frames are on a device that is gone: open the clip again on
/// `GraphicsDevice::on(&renderer.device())` and `seek_frame` to the old `position_frame`.
pub struct Player {
    queue: Queue,
    shared: Arc<Mutex<Shared>>,
    has_update: Arc<AtomicBool>,
    textures: [ID3D11Texture2D; SLOTS],
    shown: Shown,
    duration: Ticks,
    frames: u64,
    fps: u8,
    size: Size,
    generation: u64,
    worker: Option<JoinHandle<()>>,
}

impl Player {
    /// Opens the clip at `path` on `device` and waits until its size and length are known.
    /// The first frame follows shortly from [`Player::frame`]; the player starts paused.
    pub fn open(path: &Path, device: &GraphicsDevice) -> Result<Player, MediaError> {
        Player::open_with(path, device, false)
    }

    /// Opens the clip at `path` on the isolated `media` device (the process's kept one,
    /// [`crate::media_device`]) with shared ring textures (`D3D11_RESOURCE_MISC_SHARED`) opened
    /// once onto `display_device`, eliminating cross-thread D3D11/DXGI device-lock contention
    /// between `IMFMediaEngine` and UI Direct2D. Falls back to
    /// `GraphicsDevice::on(display_device)` if there is no media device or cross-device texture
    /// sharing is unavailable (e.g., WARP or mismatched adapter).
    pub fn open_isolated(
        path: &Path,
        media: Option<&GraphicsDevice>,
        display_device: &ID3D11Device,
    ) -> Result<Player, MediaError> {
        if let Some(isolated) = media
            && let Ok(mut player) = Player::open_with(path, isolated, true)
            && let Some(opened) = open_ring_on(&player.textures, display_device)
        {
            player.textures = opened;
            return Ok(player);
        }
        let shared = GraphicsDevice::on(display_device)?;
        Player::open_with(path, &shared, false)
    }

    fn open_with(
        path: &Path,
        device: &GraphicsDevice,
        shared_textures: bool,
    ) -> Result<Player, MediaError> {
        let (tx, rx) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::channel();
        let queue = Queue {
            tx,
            wake: Arc::new(Wake::new()?),
        };
        let shared = Arc::new(Mutex::new(Shared::default()));
        let has_update = Arc::new(AtomicBool::new(false));
        let job = Job {
            path: path.to_path_buf(),
            device: device.device().clone(),
            manager: Manager(device.manager().clone()),
            shared_textures,
            queue: queue.clone(),
            rx,
            shared: shared.clone(),
            has_update: Arc::clone(&has_update),
        };
        let worker = std::thread::Builder::new()
            .name("facet-player".into())
            .spawn(move || worker_main(job, &ready_tx))
            .map_err(|e| MediaError::Unsupported(thread_error(&e)))?;
        match ready_rx.recv() {
            Ok(Ok(info)) => Ok(Player {
                queue,
                shared,
                has_update,
                textures: info.textures,
                shown: Shown::default(),
                duration: info.duration,
                frames: info.frames,
                fps: info.fps,
                size: info.size,
                generation: 0,
                worker: Some(worker),
            }),
            Ok(Err(e)) => {
                let _ = worker.join();
                Err(e)
            }
            Err(_) => {
                let _ = worker.join();
                Err(MediaError::Unsupported("the player stopped while opening"))
            }
        }
    }

    /// Length of the clip.
    pub fn duration(&self) -> Ticks {
        self.duration
    }

    /// Number of frames.
    pub fn frames(&self) -> u64 {
        self.frames
    }

    /// Frames a second.
    pub fn fps(&self) -> u8 {
        self.fps
    }

    /// The picture size, which is also the size of the textures [`Player::frame`] gives.
    pub fn size(&self) -> Size {
        self.size
    }

    /// Starts playing (from the loop range's start when the position is outside it).
    pub fn play(&mut self) {
        lock(&self.shared).playing = true;
        self.queue.send(Msg::Play);
    }

    /// Pauses.
    pub fn pause(&mut self) {
        lock(&self.shared).playing = false;
        self.queue.send(Msg::Pause);
    }

    /// Whether it is playing (false once the clip has played to its end).
    pub fn is_playing(&self) -> bool {
        lock(&self.shared).playing
    }

    /// Goes to `frame` (the last one at most), playing or not: the next frame
    /// [`Player::frame`] gives is exactly that frame. Frames from before the seek are never
    /// given after it.
    pub fn seek_frame(&mut self, frame: u64) {
        let frame = frame.min(self.frames.saturating_sub(1));
        self.generation += 1;
        {
            let mut s = lock(&self.shared);
            s.generation = self.generation;
            s.position = time_of(frame, self.fps);
            s.ready = None;
        }
        self.queue.send(Msg::Seek {
            frame,
            generation: self.generation,
        });
    }

    /// Time of the frame shown (or of the frame sought).
    pub fn position(&self) -> Ticks {
        lock(&self.shared).position
    }

    /// The frame shown (or sought).
    pub fn position_frame(&self) -> u64 {
        nearest_frame(self.position(), self.fps).min(self.frames.saturating_sub(1))
    }

    /// Sound volume, 0 to 1.
    pub fn set_volume(&mut self, v: f32) {
        if v.is_finite() {
            self.queue.send(Msg::Volume(v.clamp(0.0, 1.0)));
        }
    }

    /// Mutes or unmutes the sound.
    pub fn set_muted(&mut self, muted: bool) {
        self.queue.send(Msg::Muted(muted));
    }

    /// Plays only these frames, over and over, or the whole clip once with `None`.
    pub fn set_loop_range(&mut self, r: Option<TrimRange>) {
        let last = self.frames.saturating_sub(1);
        let r = r
            .map(|r| TrimRange {
                first: r.first,
                last: r.last.min(last),
            })
            .filter(|r| r.first <= r.last);
        self.queue.send(Msg::Loop(r));
    }

    /// A new BGRA frame since the last call, else `None` (keep showing the last one).
    ///
    /// The texture is one of three that are reused (an image made of each can be kept); it
    /// stays untouched until the next call that returns a frame.
    pub fn frame(&mut self) -> Option<&ID3D11Texture2D> {
        let slot = self.shown.take(&self.shared)?;
        self.textures.get(slot)
    }

    /// The number of the frame [`Player::frame`] gave last: the one on screen. It may differ
    /// from [`Player::position_frame`] by a frame or more just after a pause, as a frame the
    /// player had made before the pause can still come.
    pub fn frame_shown(&self) -> Option<u64> {
        self.shown.frame
    }

    /// Whether the frame [`Player::frame`] gave last is provisional: a seek's frame had not
    /// ticked yet, so its picture may still be the frame before. The real frame follows from
    /// [`Player::frame`]; until then the frame is not to be taken as shown.
    pub fn frame_is_provisional(&self) -> bool {
        self.shown.provisional
    }

    /// Registers a callback invoked from the player worker thread whenever a new frame is
    /// ready or playback ends/fails, letting the UI thread sleep between 60 fps frames on
    /// high-refresh displays instead of polling at 240 Hz. If an update is already pending,
    /// invokes `wake` immediately.
    pub fn set_wake(&self, wake: Arc<dyn Fn() + Send + Sync>) {
        let already = {
            let mut s = lock(&self.shared);
            s.on_wake = Some(Arc::clone(&wake));
            s.ready.is_some() || s.error.is_some() || self.has_update.load(Ordering::Acquire)
        };
        if already {
            self.has_update.store(true, Ordering::Release);
            wake();
        }
    }

    /// Lock-free check whether the worker has published a new frame, ended playback, or
    /// recorded an error since the last [`Player::snapshot`].
    pub fn has_update(&self) -> bool {
        self.has_update.load(Ordering::Acquire)
    }

    /// Reads `playing`, `position_frame`, and `error` under a single mutex lock, and clears
    /// [`Player::has_update`] when no frame remains untaken in `ready`.
    pub fn snapshot(&self) -> PlayerSnapshot {
        let s = lock(&self.shared);
        if s.ready.is_none() {
            self.has_update.store(false, Ordering::Release);
        }
        PlayerSnapshot {
            playing: s.playing,
            position_frame: nearest_frame(s.position, self.fps).min(self.frames.saturating_sub(1)),
            error: s.error.clone(),
        }
    }

    /// Why playback stopped, when the engine failed (a damaged clip, a lost graphics device).
    pub fn error(&self) -> Option<String> {
        lock(&self.shared).error.clone()
    }

    /// How many times the worker has woken so far (for tests).
    #[doc(hidden)]
    pub fn wakeups(&self) -> u64 {
        lock(&self.shared).wakeups
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.queue.send(Msg::Quit);
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
    }
}

fn thread_error(e: &std::io::Error) -> &'static str {
    tracing::warn!("player thread: {e}");
    "no player thread"
}

fn lock(m: &Mutex<Shared>) -> MutexGuard<'_, Shared> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What the caller and the worker share.
#[derive(Default)]
struct Shared {
    /// The newest frame written and not yet taken.
    ready: Option<Ready>,
    /// The worker must leave the caller's current texture alone.
    front: Option<usize>,
    /// The caller's latest seek.
    generation: u64,
    position: Ticks,
    playing: bool,
    error: Option<String>,
    wakeups: u64,
    on_wake: Option<Arc<dyn Fn() + Send + Sync>>,
}

#[derive(Clone, Copy)]
struct Ready {
    slot: usize,
    generation: u64,
    frame: u64,
    /// The engine's picture handed over before the frame sought ticked: it may still be the
    /// frame before, and the real one follows.
    provisional: bool,
}

/// Only the caller reads the number and status of the picture it took.
/// A seek or a newly published picture leaves them alone until the next take.
#[derive(Default)]
struct Shown {
    frame: Option<u64>,
    provisional: bool,
}

impl Shown {
    fn take(&mut self, shared: &Mutex<Shared>) -> Option<usize> {
        let mut s = lock(shared);
        let ready = s.ready.take()?;
        if ready.generation != s.generation {
            return None;
        }
        s.front = Some(ready.slot);
        self.frame = Some(ready.frame);
        self.provisional = ready.provisional;
        Some(ready.slot)
    }
}

/// Commands from the caller and the engine's events, in one queue.
enum Msg {
    Play,
    Pause,
    Seek {
        frame: u64,
        generation: u64,
    },
    Volume(f32),
    Muted(bool),
    Loop(Option<TrimRange>),
    Quit,
    Event {
        event: u32,
        param1: usize,
        param2: u32,
    },
}

/// An auto-reset event set after each message is queued.
struct Wake(HANDLE);

// SAFETY: an event handle may be set and waited on from any thread; it is closed once, on
// drop, after every holder is gone.
unsafe impl Send for Wake {}
// SAFETY: as above; `SetEvent` and the waits are thread-safe.
unsafe impl Sync for Wake {}

impl Wake {
    fn new() -> Result<Wake, MediaError> {
        // SAFETY: no security attributes, no name.
        let h = unsafe { CreateEventW(None, false, false, PCWSTR::null()) }
            .map_err(|e| dev_err("CreateEventW(player)", &e))?;
        Ok(Wake(h))
    }
}

impl Drop for Wake {
    fn drop(&mut self) {
        // SAFETY: the handle this value owns, closed once.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// The worker's queue: each message wakes it.
#[derive(Clone)]
struct Queue {
    tx: Sender<Msg>,
    wake: Arc<Wake>,
}

impl Queue {
    fn send(&self, m: Msg) {
        // A worker that has stopped has recorded why in `error`.
        if self.tx.send(m).is_ok() {
            // SAFETY: a live event handle.
            let _ = unsafe { SetEvent(self.wake.0) };
        }
    }
}

/// A high-resolution waitable timer for the worker's waits.
struct Timer(HANDLE);

impl Timer {
    fn new() -> Result<Timer, MediaError> {
        // SAFETY: no security attributes, no name. High resolution needs Windows 10 1803;
        // the plain timer is the fallback.
        let h = unsafe {
            CreateWaitableTimerExW(
                None,
                PCWSTR::null(),
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_ALL_ACCESS.0,
            )
        }
        .or_else(|_| {
            // SAFETY: as above.
            unsafe { CreateWaitableTimerExW(None, PCWSTR::null(), 0, TIMER_ALL_ACCESS.0) }
        })
        .map_err(|e| dev_err("CreateWaitableTimerExW(player)", &e))?;
        Ok(Timer(h))
    }
}

impl Drop for Timer {
    fn drop(&mut self) {
        // SAFETY: the handle this value owns, closed once.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// The engine's device manager, handed to the worker thread.
struct Manager(IMFDXGIDeviceManager);

// SAFETY: the DXGI device manager is a free-threaded Media Foundation object made for sharing
// one device between threads (it serialises use of the device through `LockDevice`).
unsafe impl Send for Manager {}

struct Job {
    path: PathBuf,
    device: ID3D11Device,
    manager: Manager,
    shared_textures: bool,
    queue: Queue,
    rx: Receiver<Msg>,
    shared: Arc<Mutex<Shared>>,
    has_update: Arc<AtomicBool>,
}

struct Info {
    duration: Ticks,
    frames: u64,
    fps: u8,
    size: Size,
    textures: [ID3D11Texture2D; SLOTS],
}

/// Passes the engine's events into the worker's queue.
#[implement(IMFMediaEngineNotify)]
struct Notify(Queue);

impl IMFMediaEngineNotify_Impl for Notify_Impl {
    fn EventNotify(&self, event: u32, param1: usize, param2: u32) -> windows::core::Result<()> {
        self.0.send(Msg::Event {
            event,
            param1,
            param2,
        });
        Ok(())
    }
}

/// Where a seek to `goal` is. Seeks run with the engine paused (it plays on after landing),
/// so the frame it lands on stays put. The engine is asked for frame `at`, normally the goal
/// itself. Some encoders mark an I-frame that is not an IDR frame as a key frame; a seek just
/// after it lands on the next real key frame instead, past the goal. Then the player asks for
/// an earlier frame (one second back, then two) and steps forward one frame at a time, at
/// most two seconds of frames, within `SEEK_GIVE_UP` in all.
#[derive(Clone, Copy)]
enum Seek {
    Idle,
    /// Asked of the engine, no `SEEKED` yet. `retried`: asked a second time (see
    /// [`Settle::Retry`]).
    Running {
        goal: u64,
        at: u64,
        started: Instant,
        retried: bool,
        /// When it was asked of the engine.
        asked: Instant,
    },
    /// `SEEKED` (or the last step) came; the frame ticked is where the engine landed.
    /// `last`: take that frame whatever it is.
    Settling {
        goal: u64,
        at: u64,
        started: Instant,
        since: Instant,
        last: bool,
        /// A provisional picture was handed over (see [`Settle::Provisional`]).
        provisional: bool,
        /// Asked a second time already, or a frame step's end: not asked again.
        retried: bool,
    },
    /// The engine dropped the seek for `at`: a frame step wakes it, then the seek is asked
    /// again. `retried` as in `Running`; `steps` counts the frame steps so far.
    Waking {
        goal: u64,
        at: u64,
        started: Instant,
        retried: bool,
        steps: u8,
        /// When the frame step was asked.
        since: Instant,
    },
    /// Stepping forward to `goal`; `left` steps after the one running.
    Stepping {
        goal: u64,
        left: u64,
        started: Instant,
    },
}

impl Seek {
    /// On `SEEKED`, or when a retry times out, settle or return the next seek to issue.
    fn finish(&mut self, wanted: &mut Option<u64>, seeked: bool) -> Option<(u64, Instant)> {
        let Self::Running {
            goal,
            at,
            started,
            retried,
            asked,
        } = *self
        else {
            return None;
        };
        if seeked {
            tracing::debug!("player: seeked to {at} (goal {goal})");
        } else if retried && asked.elapsed() >= SETTLE_LIMIT {
            tracing::debug!("player: no SEEKED for the seek to {at} asked again");
        } else {
            return None;
        }
        if let Some(next) = wanted.take() {
            return Some((next, Instant::now()));
        }
        *self = Self::Settling {
            goal,
            at,
            started,
            since: if seeked { Instant::now() } else { asked },
            last: false,
            provisional: retried,
            retried,
        };
        None
    }
}

fn worker_main(job: Job, ready: &Sender<Result<Info, MediaError>>) {
    // First, so Media Foundation shuts down after the engine.
    let _mf = match MfRuntime::start() {
        Ok(m) => m,
        Err(e) => {
            let _ = ready.send(Err(e));
            return;
        }
    };
    match Worker::open(job) {
        Ok((mut w, info)) => {
            if ready.send(Ok(info)).is_ok() {
                w.run();
            }
        }
        Err(e) => {
            let _ = ready.send(Err(e));
        }
    }
}

/// Milliseconds since `t`, for the open's phases.
fn ms_since(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1000.0
}

/// The media engine, shut down when dropped.
struct Engine(IMFMediaEngine);

impl Drop for Engine {
    fn drop(&mut self) {
        // SAFETY: plain call on the engine this guard owns; nothing uses it afterwards.
        let _ = unsafe { self.0.Shutdown() };
    }
}

struct Worker {
    engine: Engine,
    ex: IMFMediaEngineEx,
    context: ID3D11DeviceContext,
    shared_textures: bool,
    fence: Option<ID3D11Query>,
    rx: Receiver<Msg>,
    wake: Arc<Wake>,
    timer: Timer,
    shared: Arc<Mutex<Shared>>,
    has_update: Arc<AtomicBool>,
    textures: [ID3D11Texture2D; SLOTS],
    rect: RECT,
    fps: u8,
    frames: u64,
    duration: Ticks,
    /// The latest seek generation received; frames written are tagged with it.
    generation: u64,
    seek: Seek,
    /// A seek asked for while another runs; the latest wins.
    wanted: Option<u64>,
    /// Whether the caller wants it playing.
    playing: bool,
    /// Whether the engine itself is playing (it is paused during seeks).
    engine_playing: bool,
    range: Option<TrimRange>,
    /// The frame last written or sought.
    shown: u64,
    /// The frame the paused engine holds, when known exactly.
    held: EngineHeld,
    /// What the engine ticked: its picture, and the frames ticked while a seek or step ran.
    ticks: SeekTicks,
    /// While playing: when the next frame is due (less `EARLY`).
    next_due: Option<Instant>,
    /// A loop's first frame is not shown before the last one has had its time.
    hold_until: Option<Instant>,
    failed: bool,
}

impl Worker {
    fn open(job: Job) -> Result<(Worker, Info), MediaError> {
        let t0 = Instant::now();
        let timer = Timer::new()?;
        let wake = job.queue.wake.clone();
        let notify: IMFMediaEngineNotify = Notify(job.queue).into();
        let attrs = attributes(3)?;
        // SAFETY: plain COM calls with live arguments; the engine keeps its own references.
        let engine = Engine(unsafe {
            let factory: IMFMediaEngineClassFactory =
                CoCreateInstance(&CLSID_MFMediaEngineClassFactory, None, CLSCTX_INPROC_SERVER)
                    .map_err(|e| dev_err("CoCreateInstance(MFMediaEngineClassFactory)", &e))?;
            attrs
                .SetUnknown(&MF_MEDIA_ENGINE_CALLBACK, &notify)
                .map_err(|e| dev_err("MF_MEDIA_ENGINE_CALLBACK", &e))?;
            attrs
                .SetUnknown(&MF_MEDIA_ENGINE_DXGI_MANAGER, &job.manager.0)
                .map_err(|e| dev_err("MF_MEDIA_ENGINE_DXGI_MANAGER", &e))?;
            attrs
                .SetUINT32(
                    &MF_MEDIA_ENGINE_VIDEO_OUTPUT_FORMAT,
                    DXGI_FORMAT_B8G8R8A8_UNORM.0 as u32,
                )
                .map_err(|e| dev_err("MF_MEDIA_ENGINE_VIDEO_OUTPUT_FORMAT", &e))?;
            factory
                .CreateInstance(0, &attrs)
                .map_err(|e| dev_err("IMFMediaEngineClassFactory::CreateInstance", &e))?
        });
        let ex: IMFMediaEngineEx = engine
            .0
            .cast()
            .map_err(|e| dev_err("IMFMediaEngineEx", &e))?;
        let engine_ms = ms_since(t0);
        let wide: Vec<u16> = job.path.as_os_str().encode_wide().collect();
        // SAFETY: plain call; the engine copies the string.
        unsafe { engine.0.SetSource(&BSTR::from_wide(&wide)) }
            .map_err(|e| dev_err("IMFMediaEngine::SetSource", &e))?;
        wait_for_metadata(&job.rx)?;
        let metadata_ms = ms_since(t0) - engine_ms;

        let (mut vw, mut vh) = (0u32, 0u32);
        // SAFETY: both out pointers are valid for the call.
        unsafe { engine.0.GetNativeVideoSize(Some(&mut vw), Some(&mut vh)) }
            .map_err(|e| dev_err("IMFMediaEngine::GetNativeVideoSize", &e))?;
        if vw == 0 || vh == 0 {
            return Err(MediaError::Unsupported("the clip has no picture"));
        }
        let size = Size { w: vw, h: vh };
        let textures = textures(&job.device, size, job.shared_textures)?;
        // SAFETY: plain getter on a live device.
        let context = unsafe { job.device.GetImmediateContext() }
            .map_err(|e| dev_err("GetImmediateContext(player)", &e))?;
        let fence = if job.shared_textures {
            let desc = D3D11_QUERY_DESC {
                Query: D3D11_QUERY_EVENT,
                MiscFlags: 0,
            };
            let mut q = None;
            // SAFETY: `job.device` is live and `desc`/`q` are valid for the call.
            unsafe { job.device.CreateQuery(&desc, Some(&mut q)) }
                .ok()
                .and(q)
        } else {
            None
        };
        let fps = clip_fps(&ex).unwrap_or_else(|| {
            tracing::warn!("player: the clip names no frame rate; assuming {FALLBACK_FPS}");
            FALLBACK_FPS
        });
        let duration = clip_duration(&engine.0, &ex);
        let frames = frame_count(duration, fps).max(1);
        tracing::info!(
            engine_ms,
            metadata_ms,
            textures_ms = ms_since(t0) - engine_ms - metadata_ms,
            "player: open phases"
        );
        let info = Info {
            duration,
            frames,
            fps,
            size,
            textures: textures.clone(),
        };
        let mut w = Worker {
            engine,
            ex,
            context,
            shared_textures: job.shared_textures,
            fence,
            rx: job.rx,
            wake,
            timer,
            shared: job.shared,
            has_update: job.has_update,
            textures,
            rect: RECT {
                left: 0,
                top: 0,
                right: i32::try_from(vw).unwrap_or(i32::MAX),
                bottom: i32::try_from(vh).unwrap_or(i32::MAX),
            },
            fps,
            frames,
            duration,
            generation: 0,
            seek: Seek::Idle,
            wanted: None,
            playing: false,
            engine_playing: false,
            range: None,
            shown: 0,
            held: EngineHeld::default(),
            ticks: SeekTicks::default(),
            next_due: None,
            hold_until: None,
            failed: false,
        };
        // The first frame, shown paused.
        w.request_seek(0);
        Ok((w, info))
    }

    fn run(&mut self) {
        loop {
            while let Ok(m) = self.rx.try_recv() {
                if matches!(m, Msg::Quit) {
                    return;
                }
                self.handle(m);
            }
            if !self.failed {
                self.step();
            }
            self.wait(self.next_wake());
        }
    }

    /// When the worker must look again without being woken: `None` to sleep until a
    /// command or event comes.
    fn next_wake(&self) -> Option<Instant> {
        if self.failed {
            return None;
        }
        let now = Instant::now();
        match self.seek {
            Seek::Settling { .. } => match self.hold_until {
                Some(h) if h > now => Some(h),
                _ => Some(now + POLL),
            },
            Seek::Running { .. } | Seek::Waking { .. } | Seek::Stepping { .. } => Some(now + POLL),
            Seek::Idle if self.engine_playing => match self.next_due {
                Some(due) if due > now => Some(due),
                _ => Some(now + POLL),
            },
            Seek::Idle => None,
        }
    }

    /// Sleeps until `until` (or for good with `None`), or until a message comes.
    fn wait(&mut self, until: Option<Instant>) {
        let handles = [self.wake.0, self.timer.0];
        match until {
            None => {
                // SAFETY: a live event handle.
                let _ = unsafe { WaitForMultipleObjects(&handles[..1], false, INFINITE) };
            }
            Some(t) => {
                let left = t.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return;
                }
                // Negative: relative, in 100 ns units.
                let due = -i64::try_from(left.as_nanos() / 100).unwrap_or(i64::MAX);
                // SAFETY: a live timer handle; no completion routine.
                if unsafe { SetWaitableTimer(self.timer.0, &due, 0, None, None, false) }.is_err() {
                    std::thread::sleep(left);
                } else {
                    // SAFETY: live handles.
                    let _ = unsafe { WaitForMultipleObjects(&handles, false, INFINITE) };
                }
            }
        }
        lock(&self.shared).wakeups += 1;
    }

    fn in_range(&self, frame: u64) -> bool {
        self.range
            .is_none_or(|r| (r.first..=r.last).contains(&frame))
    }

    fn handle(&mut self, m: Msg) {
        match m {
            Msg::Play => {
                self.playing = true;
                lock(&self.shared).playing = true;
                // A seek in progress (stepping included) goes on: landing starts the engine.
                match self.range {
                    Some(r) if !self.in_range(self.shown) => self.request_seek(r.first),
                    // A running seek starts the engine when it lands.
                    _ if matches!(self.seek, Seek::Idle) => self.resume(),
                    _ => {}
                }
            }
            Msg::Pause => {
                self.playing = false;
                self.hold_until = None;
                let was_playing = self.engine_playing;
                self.pause_engine();
                if was_playing && matches!(self.seek, Seek::Idle) {
                    // Paused from playing, the engine's picture may be a frame other than the
                    // last one it reported: it lands on the frame handed over last, by a real
                    // seek, so that its picture and every step from it are exact.
                    self.held.paused();
                    self.issue(self.shown, self.shown, Instant::now());
                }
            }
            Msg::Seek { frame, generation } => {
                self.generation = generation;
                self.request_seek(frame.min(self.frames - 1));
            }
            Msg::Volume(v) => {
                // SAFETY: plain call on the worker's engine.
                let _ = unsafe { self.engine.0.SetVolume(f64::from(v)) };
            }
            Msg::Muted(muted) => {
                // SAFETY: plain call on the worker's engine.
                let _ = unsafe { self.engine.0.SetMuted(muted) };
            }
            Msg::Loop(r) => {
                self.range = r;
                if let Some(r) = r
                    && self.playing
                    && !self.in_range(self.shown)
                {
                    self.request_seek(r.first);
                }
            }
            Msg::Quit => {}
            Msg::Event {
                event,
                param1,
                param2,
            } => self.on_event(MF_MEDIA_ENGINE_EVENT(event as i32), param1, param2),
        }
    }

    fn on_event(&mut self, event: MF_MEDIA_ENGINE_EVENT, param1: usize, param2: u32) {
        match event {
            MF_MEDIA_ENGINE_EVENT_SEEKING => {
                // Frames ticked before the seek began are not where it lands, nor is the
                // engine's picture from then ticked again.
                if matches!(self.seek, Seek::Running { .. }) {
                    self.ticks.begin();
                    tracing::debug!("player: seeking (picture {:?})", self.ticks.picture);
                }
            }
            MF_MEDIA_ENGINE_EVENT_SEEKED => self.finish_seek(true),
            MF_MEDIA_ENGINE_EVENT_FRAMESTEPCOMPLETED => {
                if let Seek::Waking {
                    goal,
                    at,
                    started,
                    retried,
                    steps,
                    ..
                } = self.seek
                {
                    self.woken(goal, at, started, retried, steps);
                } else if let Seek::Stepping {
                    goal,
                    left,
                    started,
                } = self.seek
                {
                    if let Some(next) = self.wanted.take() {
                        self.issue(next, next, Instant::now());
                    } else if left > 0 {
                        self.step_forward(goal, left - 1, started);
                    } else {
                        self.seek = Seek::Settling {
                            goal,
                            at: goal,
                            started,
                            since: Instant::now(),
                            last: true,
                            provisional: false,
                            retried: true,
                        };
                    }
                }
            }
            MF_MEDIA_ENGINE_EVENT_ENDED => {
                self.engine_playing = false;
                match self.range {
                    Some(r) if self.playing => self.request_seek(r.first),
                    _ => {
                        self.playing = false;
                        let wake = {
                            let mut s = lock(&self.shared);
                            s.playing = false;
                            self.has_update.store(true, Ordering::Release);
                            s.on_wake.clone()
                        };
                        if let Some(w) = wake {
                            w();
                        }
                    }
                }
            }
            MF_MEDIA_ENGINE_EVENT_ERROR => {
                self.fail(format!("media engine error {param1} ({param2:#x})"));
            }
            _ => {}
        }
    }

    fn finish_seek(&mut self, seeked: bool) {
        if let Some((next, started)) = self.seek.finish(&mut self.wanted, seeked) {
            self.issue(next, next, started);
        }
    }

    /// Goes to `frame`; the latest request wins over any earlier one still waiting.
    fn request_seek(&mut self, frame: u64) {
        match self.seek {
            Seek::Running { .. } | Seek::Waking { .. } | Seek::Stepping { .. } => {
                // Taken up when the engine is free (SEEKED, the step's end or the deadline).
                self.wanted = Some(frame);
                self.shown = frame;
            }
            Seek::Idle if !self.engine_playing && self.held.holds(frame) => {
                // The engine holds exactly it (a seek landed on it): offer it again, no seek.
                self.wanted = None;
                self.publish(frame, time_of(frame, self.fps), true);
                self.resume();
            }
            Seek::Idle | Seek::Settling { .. } => {
                self.wanted = None;
                self.issue(frame, frame, Instant::now());
            }
        }
    }

    /// Asks the paused engine for frame `at` on the way to `goal`. The engine shows the frame
    /// whose time span holds the time sought, so it is asked for the last time numbered `at`:
    /// it shows the last frame stored with a number at most `at`, which is the frame trim
    /// keeps as `at`, also when frames came late or were left out (real timing).
    fn issue(&mut self, goal: u64, at: u64, started: Instant) {
        self.ask(goal, at, started, false, 0);
    }

    /// [`Worker::issue`]; `retried` when the same seek is asked a second time, `steps` the frame
    /// steps made so far to wake an engine that drops it (see [`seek_dropped`]).
    fn ask(&mut self, goal: u64, at: u64, started: Instant, retried: bool, steps: u8) {
        self.pause_engine();
        // Asked again: a tick earlier, still within frame `at`, so the engine does not take it
        // for the seek it already did.
        let t = last_time_of(at, self.fps) - Ticks::from(retried);
        // A quarter tick on, so the trip through seconds cannot land a tick early.
        let secs = (t as f64 + 0.25) / TICKS_PER_SECOND as f64;
        // SAFETY: plain call on the worker's engine.
        if let Err(e) = unsafe {
            self.ex
                .SetCurrentTimeEx(secs, MF_MEDIA_ENGINE_SEEK_MODE_NORMAL)
        } {
            self.fail(format!("IMFMediaEngineEx::SetCurrentTimeEx: {e}"));
            return;
        }
        self.shown = goal;
        self.held.lost();
        self.ticks.begin();
        tracing::debug!(
            "player: seek to {at} (goal {goal}, picture {:?}, again {retried})",
            self.ticks.picture
        );
        // SAFETY: plain getters on the worker's engine.
        let (now, seeking) = unsafe {
            (
                self.engine.0.GetCurrentTime(),
                self.engine.0.IsSeeking().as_bool(),
            )
        };
        // Before its first frame the engine drops seeks too, but shows its first frame by
        // itself: only a seek after a frame ticked is woken for.
        // A retry one tick back can be dropped while the next picture
        // stays on screen. That gap is below seek_dropped's tolerance.
        let dropped = self.ticks.picture.is_some_and(|(frame, _)| {
            seek_dropped(secs, now, seeking) || (retried && frame > at && !seeking && now > secs)
        });
        if dropped && steps < WAKE_STEPS {
            tracing::info!(
                steps,
                "player: the engine dropped the seek to {at} (its time stays {now:.6} s); \
                 a frame step wakes it"
            );
            // SAFETY: plain call on the worker's engine.
            if let Err(e) = unsafe { self.ex.FrameStep(true) } {
                self.fail(format!("IMFMediaEngineEx::FrameStep: {e}"));
                return;
            }
            self.seek = Seek::Waking {
                goal,
                at,
                started,
                retried,
                steps: steps + 1,
                since: Instant::now(),
            };
            return;
        }
        self.seek = Seek::Running {
            goal,
            at,
            started,
            retried,
            asked: Instant::now(),
        };
    }

    /// Steps one frame forward, `left` more to come.
    fn step_forward(&mut self, goal: u64, left: u64, started: Instant) {
        self.ticks.begin();
        // SAFETY: plain call on the worker's engine.
        if let Err(e) = unsafe { self.ex.FrameStep(true) } {
            self.fail(format!("IMFMediaEngineEx::FrameStep: {e}"));
            return;
        }
        self.seek = Seek::Stepping {
            goal,
            left,
            started,
        };
    }

    /// The frame step that woke the engine ended (or took too long): the seek is asked again,
    /// or the latest one asked for meanwhile, after `steps` frame steps in all.
    fn woken(&mut self, goal: u64, at: u64, started: Instant, retried: bool, steps: u8) {
        // The step's frame is the engine's picture before the seek, not where it lands.
        if let Some(p) = self.tick() {
            self.ticks.ticked(nearest_frame(p, self.fps), p);
        }
        match self.wanted.take() {
            Some(next) => self.ask(next, next, Instant::now(), false, steps),
            None => self.ask(goal, at, started, retried, steps),
        }
    }

    /// The engine landed on `landed` (at `pts`), asked for `at` on the way to `goal`;
    /// `confirmed` when a frame ticked after the seek, so the engine's picture is that frame.
    #[allow(clippy::too_many_arguments)]
    fn landed(
        &mut self,
        goal: u64,
        at: u64,
        started: Instant,
        landed: u64,
        pts: Ticks,
        last: bool,
        confirmed: bool,
    ) {
        let fps = u64::from(self.fps);
        // A seek straight to the goal that lands below it shows the frame shown at the goal:
        // none was stored with a number in between.
        let shown_at_goal = landed < goal && at == goal;
        if landed == goal || shown_at_goal || last {
            if landed != goal && !shown_at_goal {
                tracing::warn!("player: stepping to frame {goal} ended on {landed}");
            }
            self.seek = Seek::Idle;
            if shown_at_goal {
                self.publish(goal, time_of(goal, self.fps), confirmed);
            } else {
                self.publish(landed, pts, confirmed);
            }
            self.resume();
        } else if landed < goal && goal - landed <= 2 * fps {
            tracing::debug!("player: stepping from frame {landed} to {goal}");
            self.step_forward(goal, goal - landed - 1, started);
        } else if landed > goal && at > 0 && goal - at < 2 * fps {
            self.issue(goal, goal.saturating_sub(goal - at + fps), started);
        } else {
            tracing::warn!("player: frame {goal} cannot be reached; showing {landed}");
            self.seek = Seek::Idle;
            self.publish(landed, pts, confirmed);
            self.resume();
        }
    }

    /// Starts the engine when the caller wants it playing.
    fn resume(&mut self) {
        if !self.playing || self.engine_playing {
            return;
        }
        // SAFETY: plain call on the worker's engine.
        if let Err(e) = unsafe { self.engine.0.Play() } {
            self.fail(format!("IMFMediaEngine::Play: {e}"));
            return;
        }
        self.engine_playing = true;
        self.held.lost();
        self.next_due = None;
    }

    fn pause_engine(&mut self) {
        if !self.engine_playing {
            return;
        }
        // SAFETY: plain call on the worker's engine.
        if let Err(e) = unsafe { self.engine.0.Pause() } {
            self.fail(format!("IMFMediaEngine::Pause: {e}"));
        }
        self.engine_playing = false;
        self.next_due = None;
    }

    /// One round: take a new frame when the engine has one.
    fn step(&mut self) {
        if let Seek::Running { goal, started, .. }
        | Seek::Waking { goal, started, .. }
        | Seek::Settling { goal, started, .. }
        | Seek::Stepping { goal, started, .. } = self.seek
            && started.elapsed() > SEEK_GIVE_UP
        {
            tracing::warn!("player: the seek to frame {goal} did not finish; going on");
            self.seek = Seek::Idle;
            match self.wanted.take() {
                Some(next) => self.issue(next, next, Instant::now()),
                None => self.resume(),
            }
        }
        let pts = self.tick();
        if let Some(p) = pts {
            let frame = nearest_frame(p, self.fps);
            if !matches!(self.seek, Seek::Idle) {
                tracing::debug!("player: ticked {frame} while seeking");
            }
            self.ticks.ticked(frame, p);
        }
        // A frame step that does not end is not waited for, nor another one tried: the seek is
        // asked again.
        if let Seek::Waking {
            goal,
            at,
            started,
            retried,
            since,
            ..
        } = self.seek
            && since.elapsed() >= SETTLE_LIMIT
        {
            tracing::debug!("player: the frame step before the seek to {at} did not end");
            self.woken(goal, at, started, retried, WAKE_STEPS);
        }
        // A seek so near the last one may not get a `SEEKED` event.
        self.finish_seek(false);
        match self.seek {
            Seek::Running { .. } | Seek::Waking { .. } | Seek::Stepping { .. } => {}
            Seek::Settling {
                goal,
                at,
                started,
                since,
                last,
                provisional,
                retried,
            } => {
                if self.hold_until.is_some_and(|h| h > Instant::now()) {
                    return;
                }
                self.hold_until = None;
                let fresh = self.ticks.fresh(at);
                if fresh.is_none() && pts.is_some() {
                    tracing::debug!(
                        "player: the picture from before the seek to {at} ticked again; waiting"
                    );
                }
                let rule = settle(
                    fresh.map(|t| t.0),
                    self.ticks.before == Some(at),
                    since.elapsed(),
                    provisional,
                    self.playing,
                    retried,
                );
                match rule {
                    Settle::Land(f) => {
                        let p = fresh.map_or(time_of(f, self.fps), |t| t.1);
                        // The engine can land a tick late, on the very first
                        // tick of the next frame. Before stepping back a whole
                        // second, retry this seek a tick earlier.
                        if !retried && f > at && p - 1 == last_time_of(at, self.fps) {
                            self.ask(goal, at, started, true, 0);
                        } else {
                            self.landed(goal, at, started, f, p, last, true);
                        }
                    }
                    Settle::Provisional => {
                        tracing::debug!("player: no frame ticked yet after the seek to {at}");
                        self.publish_provisional(at);
                        self.seek = Seek::Settling {
                            goal,
                            at,
                            started,
                            since,
                            last,
                            provisional: true,
                            retried,
                        };
                    }
                    Settle::Retry => {
                        tracing::info!(
                            "player: no new frame ticked after the seek to {at}; asking again \
                             (picture {:?})",
                            self.ticks.picture
                        );
                        self.ask(goal, at, started, true, 0);
                    }
                    Settle::Assume => {
                        let (frame, pts) = self.ticks.assumed(at, self.fps, retried);
                        tracing::info!(
                            "player: no new tick after seek to {at}, taking {frame} (picture {:?})",
                            self.ticks.picture
                        );
                        self.landed(goal, at, started, frame, pts, last, false);
                    }
                    Settle::Wait => {}
                }
            }
            Seek::Idle => {
                let Some(pts) = pts else { return };
                let frame = nearest_frame(pts, self.fps);
                match self.range {
                    Some(r) if self.engine_playing && !self.in_range(frame) => {
                        self.request_seek(r.first);
                    }
                    _ => {
                        self.publish(frame, pts, false);
                        if let Some(r) = self.range
                            && self.engine_playing
                            && frame >= r.last
                        {
                            // The loop's last frame: go back now, show the first frame when
                            // this one has had its time.
                            self.hold_until = Some(Instant::now() + self.frame_time());
                            self.request_seek(r.first);
                        }
                    }
                }
            }
        }
    }

    fn frame_time(&self) -> Duration {
        Duration::from_nanos(u64::try_from(frame_duration(self.fps)).unwrap_or(0) * 100)
    }

    /// `OnVideoStreamTick` through the vtable: the binding turns S_FALSE ("no new frame")
    /// into `Ok`.
    fn tick(&self) -> Option<Ticks> {
        let mut pts = 0i64;
        // SAFETY: the engine is live; `pts` is a valid out pointer for the call.
        let hr = unsafe {
            (Interface::vtable(&self.engine.0).OnVideoStreamTick)(
                Interface::as_raw(&self.engine.0),
                &mut pts,
            )
        };
        (hr == S_OK).then_some(pts)
    }

    /// Copies the engine's current frame into a free texture and offers it as `frame`, at
    /// `position`; `landed_by_seek` when a seek landed on it (see [`EngineHeld`]).
    fn publish(&mut self, frame: u64, position: Ticks, landed_by_seek: bool) {
        self.publish_inner(frame, position, landed_by_seek, false);
    }

    fn publish_inner(
        &mut self,
        frame: u64,
        position: Ticks,
        landed_by_seek: bool,
        provisional: bool,
    ) {
        let slot = {
            let s = lock(&self.shared);
            let ready = s.ready.map(|r| r.slot);
            (0..SLOTS)
                .find(|i| Some(*i) != s.front && Some(*i) != ready)
                .unwrap_or(0)
        };
        let Some(texture) = self.textures.get(slot) else {
            return;
        };
        // SAFETY: the texture is on the engine's device, BGRA, render-target bound, as large
        // as `rect`; the caller never reads this slot while it is neither front nor ready.
        if let Err(e) = unsafe {
            self.engine
                .0
                .TransferVideoFrame(texture, None, &self.rect, None)
        } {
            self.fail(format!("IMFMediaEngine::TransferVideoFrame: {e}"));
            return;
        }
        if self.shared_textures {
            // Wait on a GPU event query on the worker thread so `TransferVideoFrame`'s
            // writes to the shared surface have retired before the UI device samples it.
            // Spin briefly first for instant transfers, then back off onto the high-res
            // waitable timer (250 us) instead of busy-spinning a CPU core.
            if let Some(fence) = &self.fence {
                // SAFETY: `fence` is a live `D3D11_QUERY_EVENT` on `self.context`'s device,
                // `done` is a valid 4-byte `BOOL` out buffer for `GetData`, and `self.timer.0`
                // is a live waitable timer handle.
                unsafe {
                    self.context.End(fence);
                    self.context.Flush();
                    let mut done = 0i32;
                    let mut spins = 0u32;
                    let mut deadline: Option<Instant> = None;
                    while self
                        .context
                        .GetData(
                            fence,
                            Some((&raw mut done).cast()),
                            std::mem::size_of::<i32>() as u32,
                            0,
                        )
                        .is_ok()
                        && done == 0
                    {
                        spins += 1;
                        if spins <= 16 {
                            std::hint::spin_loop();
                            continue;
                        }
                        let limit = *deadline.get_or_insert_with(|| Instant::now() + COPY_LIMIT);
                        if Instant::now() >= limit {
                            break;
                        }
                        let due = -2_500i64; // 250 us in 100 ns units
                        if SetWaitableTimer(self.timer.0, &due, 0, None, None, false).is_ok() {
                            let _ = WaitForSingleObject(self.timer.0, 1);
                        } else {
                            std::thread::yield_now();
                        }
                    }
                }
            } else {
                // SAFETY: plain call on the worker's live immediate context.
                unsafe { self.context.Flush() };
            }
        }
        self.shown = frame;
        self.held
            .published(frame, self.engine_playing, landed_by_seek);
        if self.engine_playing {
            self.next_due = (Instant::now() + self.frame_time()).checked_sub(EARLY);
        }
        let wake = {
            let mut s = lock(&self.shared);
            s.ready = Some(Ready {
                slot,
                generation: self.generation,
                frame,
                provisional,
            });
            if self.generation == s.generation {
                s.position = position.clamp(0, self.duration.max(0));
            }
            self.has_update.store(true, Ordering::Release);
            s.on_wake.clone()
        };
        if let Some(w) = wake {
            w();
        }
    }

    /// Hands the engine's picture over as `frame`, provisionally (a seek's frame has not
    /// ticked yet).
    fn publish_provisional(&mut self, frame: u64) {
        self.publish_inner(frame, time_of(frame, self.fps), false, true);
    }

    fn fail(&mut self, why: String) {
        tracing::warn!("player: {why}");
        self.failed = true;
        self.playing = false;
        let wake = {
            let mut s = lock(&self.shared);
            s.playing = false;
            s.error = Some(why);
            self.has_update.store(true, Ordering::Release);
            s.on_wake.clone()
        };
        if let Some(w) = wake {
            w();
        }
    }
}

/// Waits until the engine knows the clip's size and length.
fn wait_for_metadata(rx: &Receiver<Msg>) -> Result<(), MediaError> {
    let start = Instant::now();
    loop {
        let left = OPEN_TIMEOUT.saturating_sub(start.elapsed());
        match rx.recv_timeout(left) {
            Ok(Msg::Event {
                event,
                param1,
                param2,
            }) => match MF_MEDIA_ENGINE_EVENT(event as i32) {
                MF_MEDIA_ENGINE_EVENT_LOADEDMETADATA => return Ok(()),
                MF_MEDIA_ENGINE_EVENT_ERROR => {
                    tracing::warn!("player: the clip did not open (error {param1}, {param2:#x})");
                    return Err(MediaError::Unsupported("the clip cannot be played"));
                }
                _ => {}
            },
            Ok(Msg::Quit) => return Err(MediaError::Cancelled),
            Ok(_) => {}
            Err(_) => return Err(MediaError::Unsupported("the clip did not open in time")),
        }
    }
}

/// Opens all [`SLOTS`] shared ring textures onto `display_device`.
fn open_ring_on(
    src: &[ID3D11Texture2D; SLOTS],
    display_device: &ID3D11Device,
) -> Option<[ID3D11Texture2D; SLOTS]> {
    let t0 = crate::recorder::open_texture_on(&src[0], display_device)?;
    let t1 = crate::recorder::open_texture_on(&src[1], display_device)?;
    let t2 = crate::recorder::open_texture_on(&src[2], display_device)?;
    Some([t0, t1, t2])
}

/// The player's textures: BGRA, written by the engine, read by Direct2D.
fn textures(
    device: &ID3D11Device,
    size: Size,
    shared: bool,
) -> Result<[ID3D11Texture2D; SLOTS], MediaError> {
    let mut desc = D3D11_TEXTURE2D_DESC {
        Width: size.w,
        Height: size.h,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
        CPUAccessFlags: 0,
        MiscFlags: if shared {
            D3D11_RESOURCE_MISC_SHARED.0 as u32
        } else {
            0
        },
    };
    let mut make = || {
        let mut t = None;
        // SAFETY: `desc` is a valid description; the out pointer is valid for the call.
        let r = unsafe { device.CreateTexture2D(&desc, None, Some(&mut t)) };
        if r.is_err() && desc.MiscFlags != 0 {
            desc.MiscFlags = 0;
            // SAFETY: same live device and valid description without shared flag.
            unsafe { device.CreateTexture2D(&desc, None, Some(&mut t)) }
                .map_err(|e| dev_err("CreateTexture2D(player)", &e))?;
        } else {
            r.map_err(|e| dev_err("CreateTexture2D(player)", &e))?;
        }
        t.ok_or(MediaError::Unsupported("no texture"))
    };
    Ok([make()?, make()?, make()?])
}

/// The container's length (`MF_PD_DURATION`), else the engine's.
fn clip_duration(engine: &IMFMediaEngine, ex: &IMFMediaEngineEx) -> Ticks {
    // SAFETY: plain getters on the worker's engine.
    unsafe {
        ex.GetPresentationAttribute(&MF_PD_DURATION)
            .ok()
            .and_then(|v| u64::try_from(&v).ok())
            .and_then(|d| Ticks::try_from(d).ok())
            .filter(|d| *d > 0)
            .unwrap_or_else(|| {
                let secs = engine.GetDuration();
                if secs.is_finite() && secs > 0.0 {
                    (secs * TICKS_PER_SECOND as f64) as Ticks
                } else {
                    0
                }
            })
    }
}

/// The video stream's frame rate (`MF_MT_FRAME_RATE` of the first stream that has one).
fn clip_fps(ex: &IMFMediaEngineEx) -> Option<u8> {
    // SAFETY: plain getters on the worker's engine.
    let streams = unsafe { ex.GetNumberOfStreams() }.ok()?;
    (0..streams).find_map(|i| {
        // SAFETY: as above, with a stream index below the count.
        let v = unsafe { ex.GetStreamAttribute(i, &MF_MT_FRAME_RATE) }.ok()?;
        let packed = u64::try_from(&v).ok()?;
        fps_from_ratio((packed >> 32) as u32, packed as u32)
    })
}

/// Whether the engine dropped the seek to `asked` seconds, from its time `now` and whether it
/// is `seeking`, read as the seek was asked. A seek the engine takes sets its time to the time
/// asked at once, and it is seeking until it lands. A dropped one leaves both as they were
/// (2026-12-04, offscreen: paused 200 ms after playing, every seek was dropped, its time
/// staying on the pause's, until a frame step).
fn seek_dropped(asked: f64, now: f64, seeking: bool) -> bool {
    // Well under a frame at any rate, well over the engine's rounding (it keeps microseconds).
    const SAME: f64 = 0.000_5;
    !seeking && (now - asked).abs() > SAME
}

/// What the engine's ticks say around a seek. A tick means the engine's picture changed to
/// the frame ticked, so `picture` is always the frame its picture is, as far as ticked.
///
/// The engine may tick its picture from before a seek once more after the seek began (frame
/// `n` when stepping to `n + 1`). Taken as the landing, that put frame `n`'s picture on screen
/// under the number `n + 1`, and the worker, idle, never took the real frame: so a tick of
/// the picture from before the seek is not where the seek landed, unless it is the frame sought.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct SeekTicks {
    /// The frame and time of the engine's picture, as its last tick said.
    picture: Option<(u64, Ticks)>,
    /// The engine's picture when the seek (or frame step) began.
    before: Option<u64>,
    /// Whether a picture ticked since the seek or frame step began.
    has_tick: bool,
}

impl SeekTicks {
    /// An earlier picture can cover a missing frame. If the retry still shows
    /// a later one, recover from that picture with its actual timestamp.
    fn assumed(&self, at: u64, fps: u8, retried: bool) -> (u64, Ticks) {
        self.picture
            .filter(|&(frame, _)| retried && frame > at)
            .unwrap_or_else(|| (at, time_of(at, fps)))
    }

    /// A seek or frame step begins (again when the engine says it is seeking).
    fn begin(&mut self) {
        self.before = self.picture.map(|(frame, _)| frame);
        self.has_tick = false;
    }

    /// The engine ticked `frame` at `pts`: its picture is now that frame.
    fn ticked(&mut self, frame: u64, pts: Ticks) {
        self.picture = Some((frame, pts));
        self.has_tick = true;
    }

    /// Only the latest tick describes the picture the engine will hand over.
    /// Ignore the picture from before the seek unless it is `at` itself.
    fn fresh(&self, at: u64) -> Option<(u64, Ticks)> {
        self.picture
            .filter(|(f, _)| self.has_tick && (Some(*f) != self.before || *f == at))
    }
}

/// What a settling seek does next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Settle {
    /// Nothing new ticked yet: wait.
    Wait,
    /// A new frame ticked: the seek landed on it.
    Land(u64),
    /// Nothing new ticked for `SETTLE`: hand the engine's picture over as provisional (it may
    /// still be the frame before), and keep waiting for the real one.
    Provisional,
    /// Paused, nothing new ticked for `SETTLE_LIMIT`: ask the engine for the frame once more
    /// (the provisional picture stays), as it may not have shown the frame asked for.
    Retry,
    /// Nothing new ticked for `SETTLE` when already at the target, or for `SETTLE_LIMIT`
    /// after a retry or while playing. Use [`SeekTicks::assumed`] to decide where to land.
    Assume,
}

/// The rule of a settling seek: `fresh` is the new frame ticked since it began (see
/// [`SeekTicks::fresh`]), `picture_is_at` whether the engine's picture before the seek was the
/// frame sought, `waited` the time since it landed, `provisional` whether a provisional
/// picture was handed over already, `playing` whether the caller wants it playing, `retried`
/// whether the seek was asked a second time already.
fn settle(
    fresh: Option<u64>,
    picture_is_at: bool,
    waited: Duration,
    provisional: bool,
    playing: bool,
    retried: bool,
) -> Settle {
    match fresh {
        Some(f) => Settle::Land(f),
        None if picture_is_at && waited >= SETTLE => Settle::Assume,
        None if waited >= SETTLE_LIMIT && (playing || retried) => Settle::Assume,
        None if waited >= SETTLE_LIMIT => Settle::Retry,
        None if waited >= SETTLE && !provisional => Settle::Provisional,
        None => Settle::Wait,
    }
}

/// Which frame the paused engine holds, when that is known exactly: then a seek to it can
/// hand its picture over again without seeking.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct EngineHeld(Option<u64>);

impl EngineHeld {
    /// A frame was handed over, the engine playing or not, by a seek that landed on it or
    /// not.
    /// Only a seek that landed on the frame (a frame ticked after it) says what the paused
    /// engine shows: a frame ticked as the engine paused may not be its picture.
    fn published(&mut self, frame: u64, engine_playing: bool, landed_by_seek: bool) {
        self.0 = (!engine_playing && landed_by_seek).then_some(frame);
    }

    /// Paused from playing: the engine's picture is not known exactly.
    fn paused(&mut self) {
        self.0 = None;
    }

    /// A seek started or the engine plays: it holds no known frame.
    fn lost(&mut self) {
        self.0 = None;
    }

    /// Whether a seek to `frame` can hand the engine's picture over again.
    fn holds(&self, frame: u64) -> bool {
        self.0 == Some(frame)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_newer_scrub_wins_even_when_the_retry_gets_no_seeked_event() {
        let asked = Instant::now() - SETTLE_LIMIT;
        let running = Seek::Running {
            goal: 0,
            at: 0,
            started: asked - SETTLE_LIMIT,
            retried: true,
            asked,
        };
        for seeked in [true, false] {
            let mut seek = running;
            let mut wanted = Some(3);
            let now = Instant::now();
            let next = seek.finish(&mut wanted, seeked);
            assert!(matches!(next, Some((3, start)) if start >= now));
            assert_eq!(wanted, None);
        }
    }

    #[test]
    fn a_retry_with_no_newer_scrub_keeps_its_original_deadline() {
        let asked = Instant::now() - SETTLE_LIMIT;
        let start = asked - SETTLE_LIMIT;
        let mut seek = Seek::Running {
            goal: 3,
            at: 2,
            started: start,
            retried: true,
            asked,
        };
        assert_eq!(seek.finish(&mut None, false), None);
        assert!(matches!(
            seek,
            Seek::Settling {
                goal: 3, at: 2, started, since, retried: true, provisional: true, last: false
            } if started == start && since == asked
        ));
    }

    // At 1 fps a seek for 0 gets the very first tick of 1. Repeat the seek
    // one tick earlier, as the worker does, and let the retry settle.
    fn boundary_retry(fed: &[Ticks]) -> (u64, Ticks) {
        let mut ticks = SeekTicks::default();
        ticks.ticked(2, time_of(2, 1));
        ticks.begin();
        let late = last_time_of(0, 1) + 1;
        ticks.ticked(nearest_frame(late, 1), late);
        assert_eq!(ticks.fresh(0), Some((1, 5_000_000)));
        ticks.begin();
        // The engine can also send SEEKING for the retry.
        ticks.begin();
        for &pts in fed {
            ticks.ticked(nearest_frame(pts, 1), pts);
        }
        let fresh = ticks.fresh(0);
        let rule = settle(
            fresh.map(|t| t.0),
            ticks.before == Some(0),
            SETTLE_LIMIT,
            true,
            false,
            true,
        );
        if let Some(frame) = fresh {
            assert_eq!(Some(frame), ticks.picture);
            assert_eq!(rule, Settle::Land(frame.0));
            frame
        } else {
            assert_eq!(rule, Settle::Assume);
            ticks.assumed(0, 1, true)
        }
    }

    #[test]
    fn boundary_retry_keeps_or_supersedes_the_late_picture() {
        let cases: [(&str, &[Ticks], (u64, Ticks)); 5] = [
            ("repeated late tick", &[5_000_000], (1, 5_000_000)),
            ("silent retry", &[], (1, 5_000_000)),
            ("tick on target", &[4_999_998], (0, 4_999_998)),
            (
                "target replaced by late tick",
                &[0, 5_000_000],
                (1, 5_000_000),
            ),
            (
                "target, late, then on target",
                &[0, 5_000_000, 4_999_998],
                (0, 4_999_998),
            ),
        ];
        for (row, fed, want) in cases {
            assert_eq!(boundary_retry(fed), want, "{row}");
        }
    }

    #[test]
    fn only_taking_a_current_frame_changes_the_shown_picture() {
        let shared = Mutex::new(Shared::default());
        let mut shown = Shown::default();
        assert_eq!(shown.take(&shared), None);
        assert_eq!(shown.frame, None);
        assert!(!shown.provisional);

        let first = Ready {
            slot: 1,
            generation: 0,
            frame: 17,
            provisional: true,
        };
        lock(&shared).ready = Some(first);
        assert_eq!(shown.take(&shared), Some(1));
        assert_eq!(shown.frame, Some(17));
        assert!(shown.provisional);

        let next = Ready {
            slot: 2,
            frame: 25,
            provisional: false,
            ..first
        };
        lock(&shared).generation = 1;
        lock(&shared).ready = Some(next);
        assert_eq!(shown.take(&shared), None);
        assert_eq!(shown.frame, Some(17));
        assert!(shown.provisional);
        assert_eq!(lock(&shared).front, Some(1));

        lock(&shared).ready = Some(Ready {
            generation: 1,
            ..next
        });
        assert_eq!(shown.take(&shared), Some(2));
        assert_eq!(shown.frame, Some(25));
        assert!(!shown.provisional);
        assert_eq!(lock(&shared).front, Some(2));
    }

    /// Session 3: a one-frame step while paused whose frame ticked later than 40 ms. The
    /// engine's old picture must never stand as the new frame for good: it goes over as
    /// provisional, and the frame that ticks later replaces it.
    #[test]
    fn a_seek_without_a_tick_in_40_ms_hands_over_a_provisional_picture_and_keeps_waiting() {
        let ms = Duration::from_millis;
        let paused = |fresh, waited, provisional, retried| {
            settle(fresh, false, waited, provisional, false, retried)
        };
        assert_eq!(paused(None, ms(10), false, false), Settle::Wait);
        assert_eq!(paused(None, ms(45), false, false), Settle::Provisional);
        // Provisional already handed over: wait on for the real frame.
        assert_eq!(paused(None, ms(60), true, false), Settle::Wait);
        assert_eq!(paused(Some(24), ms(70), true, false), Settle::Land(24));
        // Paused, nothing new by `SETTLE_LIMIT`: asked again, the picture still provisional.
        assert_eq!(paused(None, SETTLE_LIMIT, true, false), Settle::Retry);
        assert_eq!(paused(None, ms(45), true, true), Settle::Wait);
        // Asked again and still nothing: a frame not stored (a still screen); the one before
        // stands for it.
        assert_eq!(paused(None, SETTLE_LIMIT, true, true), Settle::Assume);
        // Playing goes on without asking again.
        assert_eq!(
            settle(None, false, SETTLE_LIMIT, true, true, false),
            Settle::Assume
        );
        // A seek to the frame the engine shows ticks nothing: its picture is it.
        assert_eq!(
            settle(None, true, ms(10), false, false, false),
            Settle::Wait
        );
        assert_eq!(
            settle(None, true, SETTLE, false, false, false),
            Settle::Assume
        );
        assert_eq!(paused(Some(7), ms(5), false, false), Settle::Land(7));
    }

    /// What one paused settling seek did: its end (`Land`/`Assume`), the ms it came at,
    /// whether a provisional picture went over before, whether it was asked again.
    #[derive(Debug, PartialEq, Eq)]
    struct Settled {
        rule: Settle,
        ms: u64,
        provisional: bool,
        retried: bool,
    }

    /// Feeds one paused settling seek for `at` the ticks `(ms, frame)`, ms counted from its
    /// first `SEEKED`, and runs it ms by ms up to `until`. Asked again, the seek begins anew
    /// (as `Worker::ask` and `SEEKING` do) and lands again at once (`SEEKED`).
    fn run_settle(ticks: &mut SeekTicks, at: u64, fed: &[(u64, u64)], until: u64) -> Settled {
        let (mut provisional, mut retried, mut since) = (false, false, 0);
        for ms in 0..=until {
            for &(_, f) in fed.iter().filter(|(t, _)| *t == ms) {
                ticks.ticked(f, time_of(f, 60));
            }
            let fresh = ticks.fresh(at).map(|t| t.0);
            let waited = Duration::from_millis(ms - since);
            let picture_is_at = ticks.before == Some(at);
            match settle(fresh, picture_is_at, waited, provisional, false, retried) {
                Settle::Wait => {}
                Settle::Provisional => provisional = true,
                Settle::Retry => {
                    ticks.begin();
                    (retried, since) = (true, ms);
                }
                rule => {
                    return Settled {
                        rule,
                        ms,
                        provisional,
                        retried,
                    };
                }
            }
        }
        Settled {
            rule: Settle::Wait,
            ms: until,
            provisional,
            retried,
        }
    }

    /// Seen in screen sessions: paused on 23, Right. The engine ticked its old picture
    /// (23) once more after the seek to 24 began; it was taken as the landing, so 23's picture
    /// went over as 24 and the real 24 was never taken. The old picture is not a landing: the
    /// player waits (provisional meanwhile) and lands on 24 when it ticks.
    #[test]
    fn a_step_never_lands_on_the_picture_from_before_it() {
        let mut ticks = SeekTicks::default();
        // Paused on 23, ticked.
        ticks.ticked(23, time_of(23, 60));
        // Right: the seek to 24 begins (issued, then SEEKING).
        ticks.begin();
        ticks.ticked(23, time_of(23, 60));
        ticks.begin();
        // After SEEKED: 23 ticks again at once, 24 only at 70 ms.
        let got = run_settle(&mut ticks, 24, &[(0, 23), (70, 24)], 2000);
        assert_eq!((got.rule, got.ms), (Settle::Land(24), 70), "{got:?}");
        assert!(got.provisional, "no provisional picture while waiting");
        assert_eq!(ticks.picture, Some((24, time_of(24, 60))));

        // The seek lands at 3 ms, before the old picture ticks again at 4 ms.
        let mut ticks = SeekTicks::default();
        ticks.ticked(23, time_of(23, 60));
        ticks.begin();
        let got = run_settle(&mut ticks, 24, &[(3, 24), (4, 23)], 2000);
        assert_eq!((got.rule, got.ms), (Settle::Land(24), 3));

        // Nothing new ever ticks: the old picture stays provisional, the seek is asked again
        // at 500 ms, and only after that is the old picture taken as 24 (a frame not stored).
        let mut ticks = SeekTicks::default();
        ticks.ticked(23, time_of(23, 60));
        ticks.begin();
        let got = run_settle(&mut ticks, 24, &[(1, 23)], 2000);
        assert_eq!(
            got,
            Settled {
                rule: Settle::Assume,
                ms: 2 * u64::try_from(SETTLE_LIMIT.as_millis()).unwrap_or(0),
                provisional: true,
                retried: true,
            }
        );
        assert_eq!(ticks.assumed(24, 60, true), (24, time_of(24, 60)));
    }

    /// Screen session of 2026-12-04: one run in five, paused on 24, Right, and frame 25 had
    /// not come by 2 s. Paused, a seek with nothing new by 500 ms is asked of the engine
    /// again, and the frame that ticks after that lands it; the old picture, ticked again
    /// when asked, does not.
    #[test]
    fn a_step_whose_frame_does_not_come_is_asked_again() {
        let mut ticks = SeekTicks::default();
        ticks.ticked(24, time_of(24, 60));
        ticks.begin();
        let got = run_settle(&mut ticks, 25, &[(510, 24), (530, 25)], 2000);
        assert_eq!(
            got,
            Settled {
                rule: Settle::Land(25),
                ms: 530,
                provisional: true,
                retried: true,
            }
        );
        assert_eq!(ticks.picture, Some((25, time_of(25, 60))));
    }

    /// Holding Right: five steps from 23 pressed while the first seek runs. The worker chains
    /// the latest (28) after each `SEEKED`; frames ticked on the way (24, 26) are the engine's
    /// picture when 28's seek begins, so only 28 lands it.
    #[test]
    fn five_rapid_steps_land_on_the_fifth_frame() {
        let mut ticks = SeekTicks::default();
        ticks.ticked(23, time_of(23, 60));
        // 24 issued; 25..28 pressed meanwhile (the latest wins, chained after SEEKED).
        ticks.begin();
        ticks.ticked(24, time_of(24, 60));
        // 28 issued after 24's SEEKED, then SEEKING.
        ticks.begin();
        ticks.ticked(26, time_of(26, 60));
        ticks.begin();
        assert_eq!(ticks.before, Some(26));
        let got = run_settle(&mut ticks, 28, &[(0, 26), (12, 28)], 2000);
        assert_eq!((got.rule, got.ms), (Settle::Land(28), 12));
    }

    /// Measured 2026-12-04 (offscreen, paused 200 ms after playing): a seek the engine took
    /// read back as the time asked and seeking; a dropped one as the pause's time, not seeking.
    #[test]
    fn a_seek_the_engine_dropped_is_told_from_one_it_took() {
        // Taken: the time asked, seeking.
        assert!(!seek_dropped(0.491_667, 0.491_667, true));
        // Dropped after a pause: the engine stays on 0.499999 s.
        assert!(seek_dropped(0.508_333, 0.499_999, false));
        assert!(seek_dropped(0.491_667, 0.499_999, false));
        // Before the first frame: it stays on 0.
        assert!(seek_dropped(0.008_333, 0.0, false));
        // A seek to the time it is at already, landed at once: nothing to wake.
        assert!(!seek_dropped(0.475, 0.475, false));
        // Seeking, its time not yet set: taken.
        assert!(!seek_dropped(0.508_333, 0.499_999, true));
    }

    /// Session 2: played, paused, then Right. A frame the engine reported just after the
    /// pause is not known to be its picture, so the step must seek and show the frame.
    #[test]
    fn a_step_after_a_pause_from_playing_always_seeks() {
        let mut held = EngineHeld::default();
        held.published(23, true, false);
        held.paused();
        // The engine ticked once more as it paused.
        held.published(24, false, false);
        assert!(
            !held.holds(24),
            "a frame ticked after the pause was taken as held"
        );
        held.paused();
        assert!(!held.holds(23));
        // A seek that landed: the engine holds exactly that frame.
        held.lost();
        held.published(30, false, true);
        assert!(held.holds(30));
        assert!(!held.holds(31));
        // Playing again: nothing held.
        held.lost();
        assert!(!held.holds(30));
    }
}
