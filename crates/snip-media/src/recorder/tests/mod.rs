use super::*;
use crate::audio::{AudioStream, Source as SoundSource};

mod failures;
mod timing;

const S: Ticks = TICKS_PER_SECOND;
const MS: Ticks = TICKS_PER_SECOND / 1000;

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

#[derive(Default, Clone, Copy, Debug)]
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
    /// Like `VideoWriter`, hold each accepted frame until the next frame or
    /// `finish()` submits it.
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

/// Frames every 1/60 s over `[from, to)`.
fn frames(from: Ticks, to: Ticks) -> impl Iterator<Item = Step> {
    (0..)
        .map(move |k| from + k * S / 60)
        .take_while(move |&t| t < to)
        .map(Step::Frame)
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
