//! Sound for recordings: system sound (WASAPI loopback of the default output) and the
//! default microphone, placed on one 48 kHz stereo timeline and mixed.
//!
//! [`AudioCapture::read`] always returns exactly the samples for the time asked, filling
//! with silence where a source gave nothing, so sound and picture cannot drift apart. Each
//! captured packet carries the time of its first frame; a packet that starts within
//! [`STITCH`] of where the previous one of the same source ended is joined on directly (no
//! clicks from timestamp jitter), a larger jump is placed by its timestamp. Windows is
//! reached only through [`Endpoints`], so tests run on a stub and never touch a microphone.

#![expect(unsafe_code, reason = "WASAPI supplies raw audio buffers")]

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, OnceLock, mpsc};
use std::thread::JoinHandle;
use std::time::Duration;

use windows::Win32::Foundation::{CloseHandle, E_ACCESSDENIED, HANDLE, PROPERTYKEY};
use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR, AUDCLNT_E_DEVICE_INVALIDATED,
    AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
    AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_LOOPBACK,
    AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, DEVICE_STATE, EDataFlow, ERole, IAudioCaptureClient,
    IAudioClient, IMMDeviceEnumerator, IMMNotificationClient, IMMNotificationClient_Impl,
    MMDeviceEnumerator, WAVEFORMATEX, eCapture, eConsole, eRender,
};
use windows::Win32::System::Com::{CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance};
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::Win32::System::Threading::{
    AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW, CreateEventW, GetCurrentThread,
    GetThreadPriority, SetEvent, SetThreadPriority, THREAD_PRIORITY, THREAD_PRIORITY_ABOVE_NORMAL,
    WaitForMultipleObjects,
};
use windows::core::{PCWSTR, implement, w};

use crate::timeline::{TICKS_PER_SECOND, Ticks};

/// Sample rate of everything [`AudioCapture::read`] returns.
pub const RATE: u32 = 48_000;
/// Channels of everything [`AudioCapture::read`] returns (interleaved).
pub(crate) const CHANNELS: u16 = 2;
/// Packets reach [`AudioCapture`] some milliseconds after their time; sound read before it
/// arrived is silence. Reading `now() - READ_BEHIND` leaves time for delivery.
/// At Stop, read up to the stop time once the last packets are in.
pub(crate) const READ_BEHIND: Ticks = 3 * TICKS_PER_SECOND / 10;
/// A packet that starts within this many frames (20 ms) of the previous one's end is joined on.
pub(crate) const STITCH: i64 = RATE as i64 / 50;
/// Packets placed further ahead than this (10 s) are a bad timestamp and are dropped.
const AHEAD_LIMIT: i64 = RATE as i64 * 10;
/// After a device change, how often a failed re-open is tried again.
pub const RETRY: Ticks = TICKS_PER_SECOND / 2;
/// A source still silent this long after a device change counts as lost sound.
pub(crate) const GRACE: Ticks = 3 * TICKS_PER_SECOND;
/// `read` never reaches further than this past the clock: a guard against a wild `until`.
pub(crate) const READ_AHEAD_LIMIT: Ticks = TICKS_PER_SECOND;

/// Why a source gives silence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Silent {
    /// Turned off (the setting or the record bar's switch).
    Off,
    /// There is no such device (no microphone, no output).
    NoDevice,
    /// Windows' privacy setting does not let Facet use the microphone.
    Blocked,
    /// The device went away; capture re-opens on the new default when Windows names one.
    DeviceChanged,
}

/// What a source is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioSourceState {
    /// Capturing.
    Active,
    /// Giving silence, and why.
    Silent(Silent),
}

/// How loud the microphone is now, shared with the record bar's level line: the largest
/// sample (absolute, 0.0 to 1.0) of the microphone packets [`AudioCapture`] placed in its
/// last pass, 0.0 while the microphone is off or silent. Clones share one value; reading
/// and writing it is one atomic operation, nothing else.
#[derive(Debug, Clone, Default)]
pub struct MicLevel(Arc<AtomicU32>);

impl MicLevel {
    /// The latest peak, 0.0 to 1.0.
    pub fn peak(&self) -> f32 {
        f32::from_bits(self.0.load(Ordering::Relaxed))
    }

    fn set(&self, peak: f32) {
        self.0.store(peak.to_bits(), Ordering::Relaxed);
    }
}

/// The largest absolute sample of `samples`, held to 0.0 to 1.0.
fn peak_of(samples: &[f32]) -> f32 {
    // Accumulate across 8 independent lanes so the compiler vectorises the loop; `a > m`
    // matches `m.max(a)` for non-negative `m` and `a = v.abs()`, ignoring NaNs identically.
    let mut acc = [0.0f32; 8];
    let (chunks, tail) = samples.as_chunks::<8>();
    for chunk in chunks {
        for (m, &v) in acc.iter_mut().zip(chunk) {
            let a = v.abs();
            if a > *m {
                *m = a;
            }
        }
    }
    let mut best = 0.0f32;
    for m in acc {
        if m > best {
            best = m;
        }
    }
    for &v in tail {
        let a = v.abs();
        if a > best {
            best = a;
        }
    }
    best.min(1.0)
}

/// A sound source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// What the PC plays (loopback of the default output).
    SystemSound,
    /// The default microphone.
    Microphone,
}

/// Captured sound: 48 kHz stereo, interleaved.
#[derive(Debug, Clone, PartialEq)]
pub struct Packet {
    /// When the first frame was captured, on the [`Endpoints::now`] clock; `None` when
    /// Windows flags the time as wrong (the packet is joined on where the previous ended).
    pub time: Option<Ticks>,
    /// Samples, left and right alternating.
    pub samples: Vec<f32>,
}

/// An open source.
pub trait AudioStream: Send {
    /// Moves the packets captured since the last call into `out`. `Err` when the device is
    /// gone; the packets before that are still moved.
    fn take(&mut self, out: &mut Vec<Packet>) -> Result<(), Silent>;
    /// Returns a consumed packet's sample buffer for reuse on the capture thread.
    fn recycle(&mut self, _buf: Vec<f32>) {}
    /// At Stop: hand over what the device holds now, and from then on at short intervals, so
    /// the last packets do not wait for a slow poll.
    fn hurry(&mut self) {}
    /// Whether everything the device held when [`AudioStream::hurry`] was called has been
    /// handed over (sent for [`AudioStream::take`]); true for a stream never hurried. Until
    /// then a source that gave nothing for a while is not taken as quiet.
    fn settled(&self) -> bool {
        true
    }
}

/// Result of opening a single audio capture stream.
pub type StreamResult = Result<Box<dyn AudioStream>, Silent>;

/// Opens the default output (loopback) and the default microphone; a stub in tests.
pub trait Endpoints: Send {
    /// The clock packets are stamped with (100 ns units).
    fn now(&self) -> Ticks;
    /// Opens the default device of `source`.
    fn open(&mut self, source: Source) -> StreamResult;
    /// Opens both default devices, overlapping COM/WASAPI startup where supported.
    fn open_pair(&mut self) -> (StreamResult, StreamResult) {
        (
            self.open(Source::SystemSound),
            self.open(Source::Microphone),
        )
    }
    /// Whether Windows' default device for `source` changed since the last call.
    fn default_changed(&mut self, source: Source) -> bool;
}

/// One source's capture and the sound it has placed but not yet read.
struct Lane {
    source: Source,
    wanted: bool,
    stream: Option<Box<dyn AudioStream>>,
    state: AudioSourceState,
    /// First frame this source may fill after the user turns it on. The mixer
    /// can still be reading the muted span, or even the sound before it.
    enabled_from: i64,
    /// Frame where the next packet is joined on.
    next: Option<i64>,
    /// Frames from the capture's read position on, interleaved (starting at `head`).
    buf: Vec<f32>,
    /// Start index of unread samples in `buf`, avoiding a memmove on every 20 ms read.
    head: usize,
    /// When a device change left this source silent; `None` while it is not.
    changed_at: Option<Ticks>,
    /// The current device change affected audio that went into the clip.
    changed_in_clip: bool,
    /// When to try re-opening again after a device change.
    retry_at: Ticks,
    /// When a packet last came (or the stream opened), on the clock.
    heard_at: Ticks,
}

impl Lane {
    fn new(source: Source) -> Lane {
        Lane {
            source,
            wanted: false,
            stream: None,
            state: AudioSourceState::Silent(Silent::Off),
            enabled_from: 0,
            next: None,
            buf: Vec::new(),
            head: 0,
            changed_at: None,
            changed_in_clip: false,
            retry_at: 0,
            heard_at: 0,
        }
    }

    /// Opens (or re-opens) the default device; silence and its reason when that fails.
    fn open(&mut self, endpoints: &mut dyn Endpoints) -> Result<(), Silent> {
        let opened = endpoints.open(self.source);
        self.install(opened, endpoints.now())
    }

    fn install(
        &mut self,
        opened: Result<Box<dyn AudioStream>, Silent>,
        now: Ticks,
    ) -> Result<(), Silent> {
        self.stream = None;
        self.next = None;
        match opened {
            Ok(s) => {
                self.stream = Some(s);
                self.heard_at = now;
                self.state = AudioSourceState::Active;
                self.changed_at = None;
                self.changed_in_clip = false;
                Ok(())
            }
            Err(why) => {
                tracing::warn!(source = ?self.source, ?why, "sound source unavailable");
                self.state = AudioSourceState::Silent(why);
                Err(why)
            }
        }
    }

    /// Re-opens after a device change. Windows may drop the old device before it names the
    /// new default, so a failure stays `DeviceChanged` and is retried every [`RETRY`]; only
    /// after [`GRACE`] does the source take the failure's reason (and count as lost).
    fn reopen(&mut self, endpoints: &mut dyn Endpoints, now: Ticks) {
        let since = self.changed_at.unwrap_or(now);
        match self.open(endpoints) {
            Ok(()) => {}
            Err(Silent::Blocked) => self.changed_at = None,
            Err(_) if now.saturating_sub(since) < GRACE => {
                self.state = AudioSourceState::Silent(Silent::DeviceChanged);
                self.changed_at = Some(since);
                self.retry_at = now.saturating_add(RETRY);
            }
            Err(_) => self.changed_at = None,
        }
    }

    fn close(&mut self, keep: usize) {
        self.stream = None;
        self.next = None;
        self.buf.truncate(self.head.saturating_add(keep));
        self.changed_at = None;
        self.changed_in_clip = false;
        self.state = AudioSourceState::Silent(Silent::Off);
    }

    fn unavailable(&self) -> bool {
        matches!(self.state, AudioSourceState::Silent(s) if s != Silent::Off && s != Silent::DeviceChanged)
    }

    /// Puts `p` on the timeline; `pos` is the frame of its timestamp (`None`: unknown),
    /// `base` the read position.
    fn place(&mut self, p: &Packet, pos: Option<i64>, base: i64) {
        let frames = (p.samples.len() / usize::from(CHANNELS)) as i64;
        let first = base.max(self.enabled_from);
        // A stale packet must not pull the next one back across the click.
        let next = self.next.filter(|&n| n >= self.enabled_from);
        let pos = match (pos, next) {
            (Some(pos), Some(nx)) if pos >= self.enabled_from && (pos - nx).abs() <= STITCH => nx,
            (Some(pos), _) => pos,
            (None, Some(nx)) => nx,
            (None, None) => first,
        };
        if pos - base > AHEAD_LIMIT {
            self.next = None;
            return;
        }
        self.next = Some(pos + frames);
        let skip = (first - pos).clamp(0, frames);
        if skip == frames {
            return;
        }
        let ch = i64::from(CHANNELS);
        let from = self.head + ((pos + skip - base) * ch) as usize;
        let usable = (frames * ch) as usize;
        let src = &p.samples[(skip * ch) as usize..usable];
        // Most packets join the previous one. Only gaps need silence.
        if from == self.buf.len() {
            self.buf.extend_from_slice(src);
            return;
        }
        let to = from + src.len();
        if self.buf.len() < to {
            self.buf.resize(to, 0.0);
        }
        self.buf[from..to].copy_from_slice(src);
    }

    /// Advances the unread cursor by `n` samples, compacting only once at least half the
    /// buffer (and >= 0.5 s) has been consumed.
    fn consume(&mut self, n: usize) {
        self.head += n;
        if self.head >= self.buf.len() {
            self.buf.clear();
            self.head = 0;
        } else if self.head >= RATE as usize && self.head * 2 >= self.buf.len() {
            let remaining = self.buf.len() - self.head;
            self.buf.copy_within(self.head.., 0);
            self.buf.truncate(remaining);
            self.head = 0;
        }
    }

    /// Returns up to `max` unread buffered samples without consuming them.
    fn peek(&self, max: usize) -> &[f32] {
        let have = max.min(self.buf.len() - self.head);
        &self.buf[self.head..self.head + have]
    }
}

/// Captures system sound and the microphone as one mixed 48 kHz stereo stream.
pub struct AudioCapture {
    endpoints: Box<dyn Endpoints>,
    /// Clock time of frame 0.
    epoch: Ticks,
    /// Frame where the next read starts.
    base: i64,
    lanes: [Lane; 2],
    lost: bool,
    /// Missing sound before a mute that the mixer has not yet kept or discarded.
    pending_losses: Vec<std::ops::Range<i64>>,
    scratch: Vec<Packet>,
    mic_level: MicLevel,
    /// [`AudioCapture::hurry`] was called: a source re-opened later is hurried too.
    hurried: bool,
}

impl AudioCapture {
    /// Opens the wanted sources on Windows' default devices. Never fails: an unavailable
    /// source is silent, and [`AudioCapture::system_state`] / `microphone_state` say why.
    pub fn open(system_sound: bool, microphone: bool) -> AudioCapture {
        AudioCapture::open_with(Box::new(WasapiEndpoints::new()), system_sound, microphone)
    }

    /// As [`AudioCapture::open`], on the given endpoints. Time 0 of the first read is now.
    pub fn open_with(
        endpoints: Box<dyn Endpoints>,
        system_sound: bool,
        microphone: bool,
    ) -> AudioCapture {
        let epoch = endpoints.now();
        let mut a = AudioCapture {
            endpoints,
            epoch,
            base: 0,
            lanes: [
                Lane::new(Source::SystemSound),
                Lane::new(Source::Microphone),
            ],
            lost: false,
            pending_losses: Vec::new(),
            scratch: Vec::new(),
            mic_level: MicLevel::default(),
            hurried: false,
        };
        a.set_enabled_at(system_sound, microphone, epoch);
        a
    }

    /// Shares the microphone's level through `level` from now on ([`MicLevel`]).
    pub(crate) fn with_mic_level(mut self, level: MicLevel) -> AudioCapture {
        self.mic_level = level;
        self
    }

    /// The clock time the first read starts at; sample frame `k` of the stream is at
    /// `started_at() + k / RATE` seconds.
    pub fn started_at(&self) -> Ticks {
        self.epoch
    }

    /// System sound's state.
    pub fn system_state(&self) -> AudioSourceState {
        self.lanes[0].state
    }

    /// The microphone's state.
    pub(crate) fn microphone_state(&self) -> AudioSourceState {
        self.lanes[1].state
    }

    pub(crate) fn set_enabled_at(&mut self, system_sound: bool, microphone: bool, at: Ticks) {
        let first = self.frame_of(at);
        let open_both =
            system_sound && !self.lanes[0].wanted && microphone && !self.lanes[1].wanted;
        if open_both {
            for lane in &mut self.lanes {
                lane.wanted = true;
                lane.enabled_from = first;
            }
            let (sys, mic) = self.endpoints.open_pair();
            let now = self.endpoints.now();
            let _ = self.lanes[0].install(sys, now);
            let _ = self.lanes[1].install(mic, now);
        } else {
            for (i, want) in [system_sound, microphone].into_iter().enumerate() {
                let lane = &mut self.lanes[i];
                if lane.wanted == want {
                    continue;
                }
                lane.wanted = want;
                if want {
                    lane.enabled_from = first;
                    let _ = lane.open(self.endpoints.as_mut());
                } else {
                    self.mute(i, at);
                }
            }
        }
        if !microphone {
            self.mic_level.set(0.0);
        }
    }

    // The mixer runs READ_BEHIND late. Keep the samples before the click, including
    // timestamped packets already waiting on the stream. Never reopen on this path.
    fn mute(&mut self, i: usize, at: Ticks) {
        let end = self.frame_of(at);
        let keep = |from: i64| {
            usize::try_from(end.saturating_sub(from))
                .unwrap_or(0)
                .saturating_mul(usize::from(CHANNELS))
        };
        if let Some(stream) = self.lanes[i].stream.as_mut() {
            let _ = stream.take(&mut self.scratch);
            let mut packets = std::mem::take(&mut self.scratch);
            for mut p in packets.drain(..) {
                if let Some(time) = p.time {
                    let pos = self.frame_of(time);
                    p.samples.truncate(keep(pos));
                    self.lanes[i].place(&p, Some(pos), self.base);
                }
            }
            self.scratch = packets;
        }
        let lane = &mut self.lanes[i];
        let start = lane.enabled_from.max(self.base);
        if !self.lost && start < end && lane.unavailable() {
            self.pending_losses.push(start..end);
        }
        lane.close(keep(self.base));
    }

    /// Mixed 48 kHz stereo covering exactly the time from the last read (or the open) to
    /// `until`: `until` earlier than that gives nothing, and `until` is held to at most
    /// [`READ_AHEAD_LIMIT`] past the clock. See [`READ_BEHIND`].
    pub fn read(&mut self, until: Ticks) -> Vec<f32> {
        let mut out = Vec::new();
        self.read_into(until, &mut out);
        out
    }

    /// Like [`AudioCapture::read`], writing into caller-owned `out` (`out.clear()` first) so
    /// steady-state recording loops reuse a scratch buffer with zero heap allocations per tick.
    pub(crate) fn read_into(&mut self, until: Ticks, out: &mut Vec<f32>) {
        out.clear();
        let now = self.endpoints.now();
        let until = until.min(now.saturating_add(READ_AHEAD_LIMIT));
        self.refresh(now);
        let end = self.frame_of(until).max(self.base);
        let len = ((end - self.base) * i64::from(CHANNELS)) as usize;
        self.base = end;
        if len == 0 {
            return;
        }
        // Only a block kept in the clip can lose sound. Discarding the countdown
        // and pauses still follows device changes without tainting the recording.
        self.note_lost();
        out.reserve(len);
        let s0 = self.lanes[0].peek(len);
        let s1 = self.lanes[1].peek(len);
        let (have0, have1) = (s0.len(), s1.len());
        let both = have0.min(have1);
        out.extend(
            s0[..both]
                .iter()
                .zip(&s1[..both])
                .map(|(&a, &b)| (a + b).clamp(-1.0, 1.0)),
        );
        if have0 > both {
            out.extend(s0[both..have0].iter().map(|&v| v.clamp(-1.0, 1.0)));
        } else if have1 > both {
            out.extend(s1[both..have1].iter().map(|&v| v.clamp(-1.0, 1.0)));
        }
        out.resize(len, 0.0);
        self.lanes[0].consume(have0);
        self.lanes[1].consume(have1);
    }

    /// Advances the read position to `until` without allocating, copying, or mixing output
    /// samples. Still refreshes sources, handles device changes, and updates [`MicLevel`].
    pub(crate) fn discard_until(&mut self, until: Ticks) {
        let now = self.endpoints.now();
        let until = until.min(now.saturating_add(READ_AHEAD_LIMIT));
        self.refresh(now);
        let end = self.frame_of(until).max(self.base);
        let len = ((end - self.base) * i64::from(CHANNELS)) as usize;
        self.base = end;
        if len == 0 {
            return;
        }
        self.pending_losses.retain(|span| span.end > end);
        for lane in &mut self.lanes {
            let have = len.min(lane.buf.len() - lane.head);
            lane.consume(have);
        }
    }

    /// Whether the sound up to clock time `at` is in, taking what the sources captured: each
    /// wanted source's packets reach `at`, or it has none open, or it has given nothing for
    /// `quiet` (system sound gives no packets while nothing plays).
    /// A hurried source ([`AudioCapture::hurry`]) counts as quiet only once it has handed over
    /// what it held at the hurry.
    pub(crate) fn caught_up(&mut self, at: Ticks, quiet: Ticks) -> bool {
        // Asked before the packets are taken: a stream settled by then has sent them all.
        let settled = self
            .lanes
            .each_ref()
            .map(|l| l.stream.as_ref().is_none_or(|s| s.settled()));
        let now = self.endpoints.now();
        self.refresh(now);
        let target = self.frame_of(at);
        self.lanes.iter().zip(settled).all(|(l, settled)| {
            !l.wanted
                || l.stream.is_none()
                || l.next.is_some_and(|n| n >= target)
                || (settled && now.saturating_sub(l.heard_at) >= quiet)
        })
    }

    /// At Stop, before waiting for [`AudioCapture::caught_up`]: every open source hands over
    /// what it holds at once and then polls at short intervals ([`AudioStream::hurry`]).
    pub(crate) fn hurry(&mut self) {
        self.hurried = true;
        for lane in &mut self.lanes {
            if let Some(s) = lane.stream.as_mut() {
                s.hurry();
            }
        }
    }

    /// Whether every open source has handed over what it held at [`AudioCapture::hurry`].
    pub fn settled(&self) -> bool {
        self.lanes
            .iter()
            .all(|l| l.stream.as_ref().is_none_or(|s| s.settled()))
    }

    /// Whether a wanted source was silent for a reason other than Off (drives "Your video
    /// was saved without sound"). A device change counts only once the source has stayed
    /// silent for [`GRACE`], or while it is still silent (asked at Stop).
    pub(crate) fn lost_sound(&self) -> bool {
        self.lost || self.lanes.iter().any(|l| l.changed_in_clip)
    }

    /// Frame of clock time `t` (rounded down).
    fn frame_of(&self, t: Ticks) -> i64 {
        let f = ((i128::from(t) - i128::from(self.epoch)) * i128::from(RATE))
            .div_euclid(i128::from(TICKS_PER_SECOND));
        i64::try_from(f).unwrap_or(if f < 0 { i64::MIN / 4 } else { i64::MAX / 4 })
    }

    /// Re-opens sources whose default device changed or went away, and places what each
    /// source captured.
    fn refresh(&mut self, now: Ticks) {
        for i in 0..self.lanes.len() {
            let changed = self.endpoints.default_changed(self.lanes[i].source);
            if !self.lanes[i].wanted {
                continue;
            }
            let mut gone = false;
            if let Some(stream) = self.lanes[i].stream.as_mut() {
                gone = stream.take(&mut self.scratch).is_err();
            }
            let mut peak: Option<f32> = None;
            if !self.scratch.is_empty() {
                self.lanes[i].heard_at = now;
            }
            let mut packets = std::mem::take(&mut self.scratch);
            for p in packets.drain(..) {
                let pos = p.time.map(|t| self.frame_of(t));
                self.lanes[i].place(&p, pos, self.base);
                if self.lanes[i].source == Source::Microphone {
                    peak = Some(peak.unwrap_or(0.0).max(peak_of(&p.samples)));
                }
                if p.samples.capacity() <= MAX_RECYCLED_PACKET_CAP
                    && let Some(stream) = self.lanes[i].stream.as_mut()
                {
                    stream.recycle(p.samples);
                }
            }
            self.scratch = packets;
            // A pass that found no packet keeps the last peak (they come every 10 ms, the
            // passes about every 40); a microphone without a stream is silent.
            if self.lanes[i].source == Source::Microphone {
                match peak {
                    Some(v) => self.mic_level.set(v),
                    None if self.lanes[i].stream.is_none() => self.mic_level.set(0.0),
                    None => {}
                }
            }
            let lane = &mut self.lanes[i];
            let retry = lane.changed_at.is_some() && now >= lane.retry_at;
            if gone || changed || retry {
                tracing::info!(source = ?lane.source, gone, changed, "re-opening sound source");
                lane.reopen(self.endpoints.as_mut(), now);
                if self.hurried
                    && let Some(s) = lane.stream.as_mut()
                {
                    s.hurry();
                }
            }
        }
    }

    /// Records a wanted source silent for a lasting reason (a device change still within
    /// its grace is not one).
    fn note_lost(&mut self) {
        if self.lost {
            return;
        }
        // Discarding drops spans that have ended. Any remaining one whose
        // start we have passed overlaps this kept block.
        self.lost = self
            .pending_losses
            .iter()
            .any(|span| span.start < self.base);
        for lane in &mut self.lanes {
            if lane.wanted && lane.enabled_from < self.base {
                lane.changed_in_clip =
                    lane.state == AudioSourceState::Silent(Silent::DeviceChanged);
                self.lost |= lane.unavailable();
            }
        }
        if self.lost {
            self.pending_losses.clear();
        }
    }
}

/// Clock time now: `QueryPerformanceCounter` in 100 ns units, the clock WASAPI packets and
/// Windows Graphics Capture frames are stamped with.
pub fn now() -> Ticks {
    static FREQUENCY: OnceLock<i64> = OnceLock::new();
    let freq = *FREQUENCY.get_or_init(|| {
        let mut f = 0i64;
        // SAFETY: a valid out pointer for the call.
        let _ = unsafe { QueryPerformanceFrequency(&mut f) };
        f
    });
    let mut count = 0i64;
    // SAFETY: a valid out pointer for the call.
    let _ = unsafe { QueryPerformanceCounter(&mut count) };
    if freq <= 0 {
        return 0;
    }
    let t = i128::from(count) * i128::from(TICKS_PER_SECOND) / i128::from(freq);
    Ticks::try_from(t).unwrap_or(Ticks::MAX)
}

/// WASAPI buffer length (100 ns): room for the capture thread's polls.
const BUFFER: i64 = 2_000_000;
/// How often a polled capture thread (system sound) empties WASAPI's buffer. The sound is
/// read [`READ_BEHIND`] late and the buffer holds [`BUFFER`], so a long poll loses nothing;
/// at Stop the thread is woken at once and polls every [`HURRY_POLL_MS`] ms.
const POLL_MS: u32 = 40;
/// A hurried capture thread's poll ([`AudioStream::hurry`]).
const HURRY_POLL_MS: u32 = 5;
/// Safety wake timeout on an event-driven WASAPI stream so device loss is still caught promptly.
const EVENT_WAIT_MS: u32 = 100;
/// Cap on recycled WASAPI packet buffer capacity (`f32` samples, ~64 KB) to avoid retaining
/// oversized buffers after a glitch.
const MAX_RECYCLED_PACKET_CAP: usize = 16_384;
/// Maximum packets kept in the per-stream recycle pool.
const PACKET_POOL_CAP: usize = 16;
/// How long opening a device may take before the source counts as missing.
const OPEN_TIMEOUT: Duration = Duration::from_secs(2);
/// `WAVE_FORMAT_IEEE_FLOAT` (mmreg.h).
const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;

/// RAII Win32 event handle used for WASAPI buffer arrival and instant capture-thread stop.
pub(crate) struct WinEvent(pub(crate) HANDLE);

// SAFETY: Win32 event kernel handles are safe to signal and wait on across threads.
unsafe impl Send for WinEvent {}
// SAFETY: Win32 event kernel handles are safe to signal and wait on across threads.
unsafe impl Sync for WinEvent {}

impl WinEvent {
    pub(crate) fn new(manual_reset: bool) -> windows::core::Result<WinEvent> {
        // SAFETY: plain event creation with default security and unnamed kernel object.
        unsafe { CreateEventW(None, manual_reset, false, None) }.map(WinEvent)
    }

    pub(crate) fn set(&self) {
        // SAFETY: `self.0` is a live event handle owned by `WinEvent`.
        let _ = unsafe { SetEvent(self.0) };
    }
}

impl Drop for WinEvent {
    fn drop(&mut self) {
        // SAFETY: `self.0` was created by `CreateEventW` and is closed once on drop.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// Windows' default devices. COM objects live on their own threads, so this is `Send`.
struct WasapiEndpoints {
    changed: Arc<[AtomicBool; 2]>,
    _watch: Option<Watch>,
}

impl WasapiEndpoints {
    fn new() -> WasapiEndpoints {
        let changed = Arc::new([AtomicBool::new(false), AtomicBool::new(false)]);
        let watch = Watch::start(Arc::clone(&changed));
        WasapiEndpoints {
            changed,
            _watch: watch,
        }
    }
}

fn lane_index(source: Source) -> usize {
    match source {
        Source::SystemSound => 0,
        Source::Microphone => 1,
    }
}

impl Endpoints for WasapiEndpoints {
    fn now(&self) -> Ticks {
        now()
    }

    fn open(&mut self, source: Source) -> StreamResult {
        WasapiStream::open(source).map(|s| Box::new(s) as Box<dyn AudioStream>)
    }

    fn open_pair(&mut self) -> (StreamResult, StreamResult) {
        let sys = WasapiStream::start_open(Source::SystemSound);
        let mic = WasapiStream::start_open(Source::Microphone);
        let deadline = std::time::Instant::now() + OPEN_TIMEOUT;
        (
            sys.and_then(|p| p.finish(deadline))
                .map(|s| Box::new(s) as Box<dyn AudioStream>),
            mic.and_then(|p| p.finish(deadline))
                .map(|s| Box::new(s) as Box<dyn AudioStream>),
        )
    }

    fn default_changed(&mut self, source: Source) -> bool {
        self.changed[lane_index(source)].swap(false, Ordering::AcqRel)
    }
}

/// `GetThreadPriority` return value on failure (`THREAD_PRIORITY_ERROR_RETURN`).
const THREAD_PRIORITY_ERROR_RETURN: i32 = 0x7FFF_FFFF;

/// Best-effort MMCSS thread registration (e.g. `"Capture"` or `"Pro Audio"`), falling back
/// to `THREAD_PRIORITY_ABOVE_NORMAL` when MMCSS refuses or is unavailable. Reverts on drop
/// on the same thread.
pub(crate) struct MmcssGuard {
    mmcss: Option<HANDLE>,
    prev_priority: Option<THREAD_PRIORITY>,
}

impl MmcssGuard {
    /// Registers the current thread with the MMCSS `task` name, or raises its priority to
    /// Above Normal as a fallback. Never fails.
    pub(crate) fn enter(task: PCWSTR) -> MmcssGuard {
        let mut index = 0u32;
        // SAFETY: `task` is a NUL-terminated static wide string; `index` is a valid out pointer.
        if let Ok(handle) = unsafe { AvSetMmThreadCharacteristicsW(task, &mut index) } {
            return MmcssGuard {
                mmcss: Some(handle),
                prev_priority: None,
            };
        }
        // SAFETY: pseudo-handle of the current thread; plain calls.
        let prev_priority = unsafe {
            let thread = GetCurrentThread();
            let was = GetThreadPriority(thread);
            (was != THREAD_PRIORITY_ERROR_RETURN && was < THREAD_PRIORITY_ABOVE_NORMAL.0)
                .then_some(THREAD_PRIORITY(was))
                .filter(|_| SetThreadPriority(thread, THREAD_PRIORITY_ABOVE_NORMAL).is_ok())
        };
        MmcssGuard {
            mmcss: None,
            prev_priority,
        }
    }
}

impl Drop for MmcssGuard {
    fn drop(&mut self) {
        // SAFETY: `self.mmcss` was returned by `AvSetMmThreadCharacteristicsW` on this
        // thread; `GetCurrentThread()` is this thread's pseudo-handle.
        unsafe {
            if let Some(h) = self.mmcss.take() {
                let _ = AvRevertMmThreadCharacteristics(h);
            }
            if let Some(p) = self.prev_priority.take() {
                let _ = SetThreadPriority(GetCurrentThread(), p);
            }
        }
    }
}

/// A thread that keeps an `IMMNotificationClient` registered until dropped.
struct Watch {
    stop: Option<mpsc::Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl Watch {
    fn start(changed: Arc<[AtomicBool; 2]>) -> Option<Watch> {
        let (stop, stopped) = mpsc::channel::<()>();
        let thread = std::thread::Builder::new()
            .name("facet-audio-watch".into())
            .spawn(move || watch_thread(changed, stopped));
        match thread {
            Ok(t) => Some(Watch {
                stop: Some(stop),
                thread: Some(t),
            }),
            Err(e) => {
                tracing::warn!(%e, "no default-device watch");
                None
            }
        }
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        // Dropping the sender ends the thread's wait.
        self.stop.take();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn watch_thread(changed: Arc<[AtomicBool; 2]>, stopped: mpsc::Receiver<()>) {
    let _com = snip_win::Com::init(COINIT_MULTITHREADED).ok();
    let registered = (|| -> windows::core::Result<(IMMDeviceEnumerator, IMMNotificationClient)> {
        // SAFETY: COM is initialised on this thread; the CLSID is the system enumerator's.
        let en: IMMDeviceEnumerator =
            unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }?;
        let client: IMMNotificationClient = DeviceWatch { changed }.into();
        // SAFETY: `client` stays alive and registered until unregistered below.
        unsafe { en.RegisterEndpointNotificationCallback(&client) }?;
        Ok((en, client))
    })();
    match registered {
        Ok((en, client)) => {
            let _ = stopped.recv();
            // SAFETY: the same enumerator and client registered above.
            let _ = unsafe { en.UnregisterEndpointNotificationCallback(&client) };
        }
        Err(e) => tracing::warn!(code = e.code().0, "no default-device notifications"),
    }
}

/// Hears Windows change the default output or microphone.
#[implement(IMMNotificationClient)]
struct DeviceWatch {
    changed: Arc<[AtomicBool; 2]>,
}

impl IMMNotificationClient_Impl for DeviceWatch_Impl {
    fn OnDeviceStateChanged(
        &self,
        _id: &PCWSTR,
        _state: DEVICE_STATE,
    ) -> windows::core::Result<()> {
        Ok(())
    }

    fn OnDeviceAdded(&self, _id: &PCWSTR) -> windows::core::Result<()> {
        Ok(())
    }

    fn OnDeviceRemoved(&self, _id: &PCWSTR) -> windows::core::Result<()> {
        Ok(())
    }

    fn OnDefaultDeviceChanged(
        &self,
        flow: EDataFlow,
        role: ERole,
        _id: &PCWSTR,
    ) -> windows::core::Result<()> {
        // Capture opens the eConsole default; Windows calls once per role.
        if role == eConsole {
            if flow == eRender {
                self.changed[0].store(true, Ordering::Release);
            } else if flow == eCapture {
                self.changed[1].store(true, Ordering::Release);
            }
        }
        Ok(())
    }

    fn OnPropertyValueChanged(
        &self,
        _id: &PCWSTR,
        _key: &PROPERTYKEY,
    ) -> windows::core::Result<()> {
        Ok(())
    }
}

enum Msg {
    Packet(Packet),
    Lost(Silent),
}

/// A capture thread on one default device.
struct WasapiStream {
    rx: mpsc::Receiver<Msg>,
    recycle_tx: mpsc::SyncSender<Vec<f32>>,
    stop: Arc<AtomicBool>,
    stop_event: Arc<WinEvent>,
    hurry: Arc<Hurry>,
    thread: Option<JoinHandle<()>>,
}

/// A capture thread's hurry ([`AudioStream::hurry`]): the flag that shortens its poll, the
/// event (auto-reset) that wakes it at once, and whether a drain begun after the hurry ended.
struct Hurry {
    on: AtomicBool,
    wake: WinEvent,
    settled: AtomicBool,
}

/// An in-flight [`WasapiStream`] open, allowing system sound and microphone devices to
/// initialize concurrently during recording preparation.
struct PendingStream {
    source: Source,
    ready_rx: mpsc::Receiver<Result<(), Silent>>,
    stream: WasapiStream,
}

impl PendingStream {
    fn finish(mut self, deadline: std::time::Instant) -> Result<WasapiStream, Silent> {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        match self.ready_rx.recv_timeout(left) {
            Ok(Ok(())) => Ok(self.stream),
            Ok(Err(why)) => Err(why),
            Err(_) => {
                // A device that hangs: let its thread finish on its own.
                drop(self.stream.thread.take());
                drop(self.stream);
                tracing::warn!(source = ?self.source, "opening the sound device timed out");
                Err(Silent::NoDevice)
            }
        }
    }
}

impl WasapiStream {
    fn start_open(source: Source) -> Result<PendingStream, Silent> {
        let (ready_tx, ready_rx) = mpsc::channel();
        let (tx, rx) = mpsc::channel();
        let (recycle_tx, recycle_rx) = mpsc::sync_channel(PACKET_POOL_CAP);
        let stop = Arc::new(AtomicBool::new(false));
        let stop_event = Arc::new(WinEvent::new(true).map_err(|_| Silent::NoDevice)?);
        let hurry = Arc::new(Hurry {
            on: AtomicBool::new(false),
            wake: WinEvent::new(false).map_err(|_| Silent::NoDevice)?,
            settled: AtomicBool::new(false),
        });
        let stop_t = Arc::clone(&stop);
        let stop_event_t = Arc::clone(&stop_event);
        let hurry_t = Arc::clone(&hurry);
        let thread = std::thread::Builder::new()
            .name("facet-audio".into())
            .spawn(move || {
                let ends = Ends {
                    ready: &ready_tx,
                    tx: &tx,
                    recycle: &recycle_rx,
                    stop: &stop_t,
                    stop_event: &stop_event_t,
                    hurry: &hurry_t,
                };
                capture_thread(source, &ends);
            })
            .map_err(|_| Silent::NoDevice)?;
        Ok(PendingStream {
            source,
            ready_rx,
            stream: WasapiStream {
                rx,
                recycle_tx,
                stop,
                stop_event,
                hurry,
                thread: Some(thread),
            },
        })
    }

    fn open(source: Source) -> Result<WasapiStream, Silent> {
        let deadline = std::time::Instant::now() + OPEN_TIMEOUT;
        WasapiStream::start_open(source)?.finish(deadline)
    }
}

impl AudioStream for WasapiStream {
    fn take(&mut self, out: &mut Vec<Packet>) -> Result<(), Silent> {
        loop {
            match self.rx.try_recv() {
                Ok(Msg::Packet(p)) => out.push(p),
                Ok(Msg::Lost(why)) => return Err(why),
                Err(mpsc::TryRecvError::Empty) => return Ok(()),
                Err(mpsc::TryRecvError::Disconnected) => return Err(Silent::DeviceChanged),
            }
        }
    }

    fn recycle(&mut self, buf: Vec<f32>) {
        let _ = self.recycle_tx.try_send(buf);
    }

    fn hurry(&mut self) {
        self.hurry.on.store(true, Ordering::Release);
        self.hurry.wake.set();
    }

    fn settled(&self) -> bool {
        !self.hurry.on.load(Ordering::Acquire) || self.hurry.settled.load(Ordering::Acquire)
    }
}

impl Drop for WasapiStream {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.stop_event.set();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Why opening failed, as the bar tells it.
fn open_failure(e: &windows::core::Error) -> Silent {
    tracing::warn!(
        code = format_args!("{:#010x}", e.code().0),
        "sound device open failed"
    );
    if e.code() == E_ACCESSDENIED {
        Silent::Blocked
    } else {
        Silent::NoDevice
    }
}

fn open_client(
    source: Source,
) -> Result<(IAudioClient, IAudioCaptureClient, Option<WinEvent>), Silent> {
    // SAFETY: COM is initialised on this thread; the CLSID is the system enumerator's.
    let en: IMMDeviceEnumerator =
        unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
            .map_err(|e| open_failure(&e))?;
    let flow = match source {
        Source::SystemSound => eRender,
        Source::Microphone => eCapture,
    };
    // SAFETY: plain COM call; no default device is an error, not a crash.
    let device =
        unsafe { en.GetDefaultAudioEndpoint(flow, eConsole) }.map_err(|_| Silent::NoDevice)?;
    let block = CHANNELS * 4;
    let format = WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_IEEE_FLOAT,
        nChannels: CHANNELS,
        nSamplesPerSec: RATE,
        nAvgBytesPerSec: RATE * u32::from(block),
        nBlockAlign: block,
        wBitsPerSample: 32,
        cbSize: 0,
    };
    let mut base_flags =
        AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
    if source == Source::SystemSound {
        base_flags |= AUDCLNT_STREAMFLAGS_LOOPBACK;
    }

    // Event-driven capture on microphone endpoints eliminates 100 Hz timer polling; loopback
    // render endpoints do not support `EVENTCALLBACK` in shared mode on Windows, so they wait
    // on the stop and hurry events for `POLL_MS` ms (still waking in 0 ms on Stop/Drop or a hurry).
    let try_init =
        |use_event: bool| -> Result<(IAudioClient, Option<WinEvent>), windows::core::Error> {
            // SAFETY: no activation parameters; a blocked microphone fails with E_ACCESSDENIED.
            let client: IAudioClient = unsafe { device.Activate(CLSCTX_ALL, None) }?;
            let flags = if use_event {
                base_flags | AUDCLNT_STREAMFLAGS_EVENTCALLBACK
            } else {
                base_flags
            };
            // SAFETY: `format` lives across the call; shared mode, so the periodicity is 0; WASAPI
            // converts the device's mix format to 48 kHz stereo float (AUTOCONVERTPCM).
            unsafe {
                client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, BUFFER, 0, &format, None)
            }?;
            if use_event && let Ok(ev) = WinEvent::new(false) {
                // SAFETY: `ev.0` is a live event handle kept alive until after `client.Stop()`.
                unsafe { client.SetEventHandle(ev.0) }?;
                return Ok((client, Some(ev)));
            }
            Ok((client, None))
        };

    let (client, data_event) = if source == Source::Microphone {
        match try_init(true) {
            Ok(pair) => pair,
            Err(e) if e.code() == E_ACCESSDENIED => return Err(open_failure(&e)),
            Err(_) => try_init(false).map_err(|e| open_failure(&e))?,
        }
    } else {
        try_init(false).map_err(|e| open_failure(&e))?
    };

    // SAFETY: the client is initialised, so its capture service exists.
    let capture: IAudioCaptureClient =
        unsafe { client.GetService() }.map_err(|e| open_failure(&e))?;
    // SAFETY: the client is initialised.
    unsafe { client.Start() }.map_err(|e| open_failure(&e))?;
    Ok((client, capture, data_event))
}

/// What a capture thread shares with its [`WasapiStream`].
struct Ends<'a> {
    ready: &'a mpsc::Sender<Result<(), Silent>>,
    tx: &'a mpsc::Sender<Msg>,
    recycle: &'a mpsc::Receiver<Vec<f32>>,
    stop: &'a AtomicBool,
    stop_event: &'a WinEvent,
    hurry: &'a Hurry,
}

fn capture_thread(source: Source, ends: &Ends<'_>) {
    let Ends {
        ready,
        tx,
        recycle,
        stop,
        stop_event,
        hurry,
    } = *ends;
    let _com = snip_win::Com::init(COINIT_MULTITHREADED).ok();
    let _mmcss = MmcssGuard::enter(w!("Pro Audio"));
    let (client, capture, data_event) = match open_client(source) {
        Ok(c) => c,
        Err(why) => {
            let _ = ready.send(Err(why));
            return;
        }
    };
    let _ = ready.send(Ok(()));
    while !stop.load(Ordering::Acquire) {
        if let Some(ev) = &data_event {
            let handles = [stop_event.0, ev.0, hurry.wake.0];
            // SAFETY: all three handles live until after `client.Stop()`.
            let _ = unsafe { WaitForMultipleObjects(&handles, false, EVENT_WAIT_MS) };
        } else {
            let wait = if hurry.on.load(Ordering::Acquire) {
                HURRY_POLL_MS
            } else {
                POLL_MS
            };
            let handles = [stop_event.0, hurry.wake.0];
            // SAFETY: both handles live across the call.
            let _ = unsafe { WaitForMultipleObjects(&handles, false, wait) };
        }
        if stop.load(Ordering::Acquire) {
            break;
        }
        let hurried = hurry.on.load(Ordering::Acquire);
        match drain(&capture, tx, recycle, stop) {
            Ok(true) => {
                if hurried {
                    hurry.settled.store(true, Ordering::Release);
                }
            }
            Ok(false) => break,
            Err(e) => {
                tracing::warn!(?source, code = e.code().0, "sound capture stopped");
                let why = if e.code() == E_ACCESSDENIED {
                    Silent::Blocked
                } else if e.code() == AUDCLNT_E_DEVICE_INVALIDATED {
                    Silent::DeviceChanged
                } else {
                    Silent::NoDevice
                };
                let _ = tx.send(Msg::Lost(why));
                break;
            }
        }
    }
    // SAFETY: the client was started above; stopped before `data_event` is dropped.
    let _ = unsafe { client.Stop() };
}

/// Sends each packet until the device runs dry. Return `Ok(false)` if the stream
/// is closing or nobody listens any more. Reuse sample buffers from `recycle`.
fn drain(
    capture: &IAudioCaptureClient,
    tx: &mpsc::Sender<Msg>,
    recycle: &mpsc::Receiver<Vec<f32>>,
    stop: &AtomicBool,
) -> windows::core::Result<bool> {
    // Drop waits for this thread with the receiver still alive. A device
    // that always has another packet ready must not keep it waiting.
    while !stop.load(Ordering::Acquire) {
        // SAFETY: plain COM call on a started client.
        if unsafe { capture.GetNextPacketSize() }? == 0 {
            return Ok(true);
        }
        let mut data = std::ptr::null_mut();
        let (mut frames, mut flags, mut qpc) = (0u32, 0u32, 0u64);
        // SAFETY: valid out pointers; the buffer is released below before the next call.
        unsafe { capture.GetBuffer(&mut data, &mut frames, &mut flags, None, Some(&mut qpc)) }?;
        let len = frames as usize * usize::from(CHANNELS);
        let mut samples = recycle.try_recv().unwrap_or_default();
        samples.clear();
        if len > 0 {
            if data.is_null() || flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) != 0 {
                samples.resize(len, 0.0);
            } else {
                // SAFETY: WASAPI gives `frames` frames of the float format asked for at `data`,
                // valid and 4-byte aligned until `ReleaseBuffer`.
                samples.extend_from_slice(unsafe {
                    std::slice::from_raw_parts(data.cast::<f32>(), len)
                });
            }
        }
        // SAFETY: releases exactly the frames `GetBuffer` gave.
        unsafe { capture.ReleaseBuffer(frames) }?;
        if len == 0 {
            continue;
        }
        let packet = Packet {
            // A flagged time is not used: the packet is joined on to the previous one.
            time: if flags & (AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR.0 as u32) != 0 {
                None
            } else {
                Some(Ticks::try_from(qpc).unwrap_or(Ticks::MAX))
            },
            samples,
        };
        if tx.send(Msg::Packet(packet)).is_err() {
            return Ok(false);
        }
    }
    Ok(false)
}

#[cfg(test)]
mod tests;
