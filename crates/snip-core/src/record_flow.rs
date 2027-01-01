//! Core's side of a screen recording: the job made from the overlay's
//! zone, the helper started and told, the state it reports, and what shows when a recording
//! ends. The helper, `facet-video.exe`, does the recording itself.
//!
//! A crash of the helper never stops Core: its exit is heard on a thread of its own, and a
//! recording that was under way ends with a message.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime};

use snip_geometry::Rect;
use snip_geometry::video::{recording_zone, zone_is_recordable};
use snip_ipc::{
    HELPER_FORWARDED_EXIT, IpcError, MicState, RecState, RecordJob, StopReason, Target, VideoReply,
    VideoRequest,
};
use snip_output::{Kind, LocalTime, file_name, unique_path};
use snip_render::ClipWarning;
use snip_settings::{AfterStop, Settings};
use snip_win::transfer_file::identity;
use tracing::{error, info, warn};

use crate::app::App;
use crate::video_helper::{
    VideoChild, VideoLauncher, VideoRequests, ask_running_helper, send_to_helper,
};

/// The launcher, shared with the worker thread that starts the helper ahead of a job.
type SharedLauncher = Arc<dyn Fn(&[&str]) -> Result<VideoChild, snip_win::WinError> + Send + Sync>;

/// The title of every message a recording ends with.
pub(crate) const STOPPED_TITLE: &str = "Recording stopped";
/// The lines under it ("Snipping Tool" becomes "Facet").
pub(crate) const DISK_FULL: &str = "Free up some disk space, then try again.";
pub(crate) const WRITE_FAILED: &str = "Facet can\u{2019}t save your video in the current save \
                                       location. Change your default save location to a \
                                       folder you can use, then record again.";
/// The same with auto-save off: the file was going to Facet's temporary folder, which no
/// setting names.
pub(crate) const WRITE_FAILED_TEMPORARY: &str = "Facet can\u{2019}t write your video to its \
                                                 temporary folder. Free up some disk space, \
                                                 then record again.";
/// A recording of a window that was closed.
pub(crate) const TARGET_CLOSED: &str = "The window you were recording was closed.";
/// A window that shrank below the smallest recordable size between the pick and the start:
/// Facet's own words, as Snipping Tool's are not known.
pub(crate) const TOO_SMALL: &str =
    "The window is too small to record. Make it bigger, then try again.";
pub(crate) const DISPLAY_LOST: &str =
    "A display has been disconnected. Check the connection, then try again.";
pub(crate) const ENCODER_FAILED: &str =
    "Something happened, and we\u{2019}ve stopped recording. Your progress was saved.";
// Snipping Tool's texts end "If this continues, send us your feedback."; Facet has no
// feedback channel, so the sentence is left out.
pub(crate) const FAILED: &str =
    "Something happened, and we\u{2019}ve stopped recording. Wait a bit, then try again.";
/// Earlier helpers either refuse the empty reservation or close the
/// connection on a Start they cannot read. Neither says recording stopped.
const START_REFUSED_TITLE: &str = "Recording didn\u{2019}t start";
const START_REFUSED: &str = "Close any open clips and try again.";
const START_UNCERTAIN_TITLE: &str = "Recording status unknown";
const START_UNCERTAIN: &str = "Check the recording controls before trying again.";
/// Windows without its media features (an "N" edition without the Media Feature Pack):
/// Facet's own message, as Snipping Tool's is not known.
pub(crate) const NO_MEDIA_TITLE: &str = "Screen recording isn\u{2019}t available";
pub(crate) const NO_MEDIA: &str = "Recording needs Windows\u{2019} media features, which this \
                                   edition of Windows doesn\u{2019}t have.";
/// facet-video.exe's exit code when Windows cannot load a DLL it imports
/// (`STATUS_DLL_NOT_FOUND`): on an "N" edition, Media Foundation's `mfplat.dll`.
const DLL_NOT_FOUND_EXIT: u32 = 0xC000_0135;
/// A clip saved without the sound asked for.
pub(crate) const WITHOUT_SOUND_TITLE: &str = "Your video was saved without sound";
pub(crate) const WITHOUT_SOUND: &str = "Make sure your audio device is on, isn\u{2019}t being used \
                                        by another app, and Facet can use it.";
/// With auto-save off a clip is copied, never saved: the lines above that say it was saved
/// say it was copied instead.
pub(crate) const PROGRESS_COPIED: &str = "Something happened, and we\u{2019}ve stopped recording. \
                                          Your progress was copied to the clipboard.";
pub(crate) const WITHOUT_SOUND_COPIED_TITLE: &str = "Your video was copied without sound";
/// The same when the copy failed too (the top toast says so): nothing claims a copy.
pub(crate) const STOPPED_NOT_COPIED: &str =
    "Something happened, and we\u{2019}ve stopped recording.";
pub(crate) const AUDIO_FAILED_TITLE: &str = "Problem with recording audio";
/// A clip made with auto-save off that could not go on the clipboard: the clip window's
/// words, and what is left to do (the clip is in the temporary folder).
pub(crate) const COPY_FAILED_TITLE: &str = "Couldn\u{2019}t copy to clipboard";
pub(crate) const COPY_FAILED: &str =
    "Automatic save is turned off. Try Copy again, or open it and use Save as.";
/// A temporary clip whose recording ended before this Core heard of it, or after which
/// something newer was copied: told of, not copied.
const EARLIER_TITLE: &str = "Your last recording is still here";
const EARLIER: &str = "Automatic save is turned off. Open it or copy it within a day.";
/// Top toasts.
pub(crate) const COPIED: &str = "Copied to clipboard";
pub(crate) const TOO_SHORT: &str = "The recording was too short to save";
pub(crate) const MIC_BLOCKED: &str = "We don\u{2019}t have access to your microphone.";
pub(crate) use snip_ipc::ALREADY_RUNNING;
pub(crate) const RECORDING_OFF: &str = "Recording is off in the settings";
/// A clip that could not be opened (the helper ending as it was asked, or not starting).
pub(crate) const CANNOT_OPEN: &str = "Facet could not do that";
/// A notice's clip that was deleted or moved since.
pub(crate) const CLIP_GONE: &str = "That recording isn\u{2019}t there any more";
/// A notice's clip saved in the recordings folder used before it was changed: Facet acts
/// only on clips in the current one.
pub(crate) const CLIP_ELSEWHERE: &str = "That recording is outside the recordings folder now";
/// How long Core's exit waits for the helper to close the file of a recording under way.
pub(crate) const FINISH_WAIT: Duration = Duration::from_secs(3);
/// How long after the overlay shows its Record side the helper is started ahead of the job:
/// past the overlay's opening frames, so the new process takes nothing from them.
const AHEAD_DELAY: Duration = Duration::from_millis(100);
/// How long a Start that got no answer waits for its helper's exit, to tell a helper that
/// ended (the job is sent again) from one that did not answer (the recording ends).
const ENDED_WAIT: Duration = Duration::from_millis(100);

/// What the overlay chose to record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecordSelection {
    /// A zone in virtual-desktop pixels (Rectangle, or Full screen: a whole monitor), and
    /// the monitors' rectangles: a zone across monitors is clipped to the one holding most
    /// of it.
    Zone {
        /// The zone.
        zone: Rect,
        /// Every monitor's rectangle.
        monitors: Vec<Rect>,
    },
    /// A window (Window mode).
    Window {
        /// Its handle, as a number.
        hwnd: u64,
        /// Its bounds now.
        bounds: Rect,
    },
}

/// Per-start overrides for a recording job built from [`Settings`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RecordOptions {
    /// Started from the dedicated Record Start bar (`true`) or from combined capture mode /
    /// instant game recording (`false`).
    pub(crate) from_start_bar: bool,
    /// Milliseconds the helper waits before revealing its settled record bar during the
    /// overlay's pill morph.
    pub(crate) bar_reveal_delay_ms: u32,
    /// Overrides `[recording] countdown` when `Some` (e.g. `Some(false)` for instant game
    /// recording with zero overlay/countdown).
    pub(crate) countdown_override: Option<bool>,
    /// Suppresses topmost recording chrome (`Border`, `Countdown`, `ControlBar`) and
    /// foreground-stealing review windows over a full-screen game.
    pub(crate) quiet_game: bool,
}

impl Default for RecordOptions {
    fn default() -> Self {
        Self {
            from_start_bar: true,
            bar_reveal_delay_ms: 0,
            countdown_override: None,
            quiet_game: false,
        }
    }
}

/// Why a recording does not start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordRefusal {
    /// `[recording] enabled = false`.
    Off,
    /// A recording is under way.
    AlreadyRunning,
    /// Below [`zone_is_recordable`]'s minimum size (48 by 48 pixels once even), or on no
    /// monitor.
    ZoneTooSmall,
    /// `facet-video.exe` cannot be started.
    NoHelper,
    /// The recordings folder cannot be made or used (Facet's own refusal: the message says
    /// so).
    NoFolder,
    /// The job fails its other checks (the thumbnail's place in the data folder, the frame
    /// rate): nothing the user can fix; the usual failure message shows.
    BadJob,
}

/// Starts recording `selection`: the job goes to the helper (started first when none runs)
/// on a worker thread; this returns at once. The overlay has closed by then.
pub fn start_recording(app: &mut App, selection: RecordSelection) -> Result<(), RecordRefusal> {
    app.start_recording_with(selection, RecordOptions::default())
}

/// What the helper's threads hand to Core's UI thread.
#[derive(Debug)]
pub(crate) enum VideoEvent {
    /// The helper started as child `child` exited with `code`.
    Exited { child: u64, code: u32 },
    /// The helper started ahead of a job as child `child` (or the error starting it).
    Launched {
        child: u64,
        result: Result<VideoChild, snip_win::WinError>,
    },
    /// The answer to a request sent while child `child` ran.
    Reply {
        child: u64,
        /// Recording number for `Start`. The helper may stay open for the next job.
        start: Option<u64>,
        /// The request was `OpenClip`.
        clip: bool,
        reply: Result<VideoReply, IpcError>,
        /// The process id of the helper that was reached.
        server: Option<u32>,
    },
    /// The answer to [`Recorder::ask`], from the helper of process `server`.
    Found {
        reply: Result<VideoReply, IpcError>,
        server: Option<u32>,
    },
}

/// What shows once a recording has ended (or could not start).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Ending {
    /// The clip is saved: "Screen recording saved", governed by `preview`; or, with a
    /// warning (it stopped early, or has no sound), that warning with the clip's actions,
    /// governed by `preview_errors`.
    Saved {
        path: PathBuf,
        thumbnail: Option<PathBuf>,
        warning: Option<ClipWarning>,
        /// Started in quiet full-screen game mode: suppress interactive stop notifications
        /// when `warning` is `None`.
        quiet_game: bool,
    },
    /// A message, governed by `preview_errors`.
    Message {
        title: &'static str,
        line: &'static str,
    },
    /// A top toast: a note, or a problem.
    Toast {
        problem: bool,
        text: &'static str,
        /// Originated from a quiet full-screen game recording (where `GameHud` already shows
        /// `TOO_SHORT` when enabled).
        quiet_game: bool,
    },
    /// The clip goes on the clipboard at once. When `temporary` is true, it was made with
    /// auto-save off in the temporary recordings folder; when false, it was saved to the
    /// recordings folder (`game_always_save`) and also copied for convenience. Comes before
    /// the clip's other endings.
    Copy { path: PathBuf, temporary: bool },
}

/// Where Core's recording is.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Phase {
    /// No recording.
    Idle,
    /// The job is on its way; no report yet.
    Starting,
    /// The helper's last report.
    Live(RecState),
}

/// A helper requested ahead of time. The first job or clip claims it, even if the
/// worker has already started the process and Core hasn't heard back yet.
struct PendingLaunch {
    since: Instant,
    wake: Option<mpsc::Sender<()>>,
    /// Either the worker starts the process or Core cancels it, never both.
    decided: Arc<AtomicBool>,
}

impl PendingLaunch {
    fn cancel_if_waiting(&self) -> bool {
        self.wake.is_some() && !self.decided.swap(true, Ordering::Relaxed)
    }

    fn claim(&mut self) {
        if let Some(wake) = self.wake.take() {
            // After the delay the worker no longer needs the signal.
            let _ = wake.send(());
        }
    }
}

/// Core's recording: the helper it started, the recording's state, and the zone (for where
/// a toast shows).
pub(crate) struct Recorder {
    launcher: SharedLauncher,
    core_pipe: String,
    /// The folder arguments every launch of the helper starts with.
    helper_folders: Vec<String>,
    sink: Arc<dyn Fn(VideoEvent) + Send + Sync>,
    child: Option<VideoChild>,
    requests: VideoRequests,
    /// The last launch. A helper it forwarded to answers that same launch's requests.
    serial: u64,
    phase: Phase,
    /// The zone of the recording under way or last made, in virtual-desktop pixels.
    area: Option<Rect>,
    /// "We don't have access to your microphone" already said for this recording.
    mic_told: bool,
    /// Identifies each recording for its thumbnail and its Start reply.
    recording_number: u64,
    /// The thumbnail file the recording under way was asked for: a report naming any other
    /// file is not read.
    thumbnail: Option<PathBuf>,
    /// The process id of the helper last reached on its pipe: the one Core watches when the
    /// `facet-video.exe` it started only handed its arguments to it.
    server: Option<u32>,
    /// Core has no helper of its own to watch and takes the one that answers: at start (a
    /// helper may outlive an earlier Core) and after a launch that only forwarded.
    adopt_wanted: bool,
    /// Asked where the recording of an earlier Core is ([`Recorder::ask`]), until the answer
    /// or anything newer: a report, a job of this Core's. What ends a recording is sent
    /// meanwhile too: it reaches the helper after the question.
    asked: bool,
    /// A helper from before [`VideoRequest::Report`] runs: it may be recording, and cannot
    /// say so. Until it reports or ends, a lock and a quit tell it to stop all the same.
    unsure: bool,
    /// While a launch is pending, new work waits for its pipe instead of starting another.
    launching: Option<PendingLaunch>,
    /// The helper running was started ahead and has had no job or clip yet (since then):
    /// it is told to end when the overlay closes without a recording.
    ahead: Option<Instant>,
    /// A clip claimed the speculative helper. It still accepts selection hints
    /// until Start, but the overlay must not end it with the clip open.
    ahead_with_clip: bool,
    /// The helper was started ahead for the overlay open now: once per opening, however
    /// often the sides are switched.
    ahead_tried: bool,
    /// The job eligible for one retry if its helper exits before reporting a state.
    /// Asking it to stop also ends that eligibility.
    unreported: Option<RecordJob>,
    /// The clip's name taken with an empty file ([`clip_path`]) for the job sent, until its
    /// clip is reported: given back when the recording ends without one.
    taken: Option<PathBuf>,
    clip_names: ClipNames,
    /// The job was given to a new helper already.
    resent: bool,
    /// Another recording ended since the job was sent.
    other_ended: bool,
    /// The clip told of last: a report of it once more, its answer having come too late for
    /// the helper, changes nothing.
    told: Option<(PathBuf, Option<String>)>,
    /// The temporary recordings folder of the data folder: a clip finished in it was made with auto-save off and goes on the clipboard.
    temporary: Option<PathBuf>,
    /// The note of the file [`clip_path`] made for the recording under way, for the next
    /// Core should this one end before the recording does ([`note_clip`]).
    note: Option<PathBuf>,
    /// The last start had auto-save off: its file was going to the temporary folder.
    copying: bool,
    /// The last start saved to the recordings folder (`game_always_save`) while `auto_save`
    /// was off, so Core also copies the finished file to the clipboard.
    copy_saved: bool,
    /// The last start ran in quiet full-screen game mode (no interactive chrome or
    /// interactive stop notification over the game).
    quiet_game: bool,
    /// What the helper started ahead was last told to expect ([`Recorder::expect`]), so a
    /// selection is told once.
    expected: Option<(Target, u8)>,
}

impl Recorder {
    pub(crate) fn new(
        launcher: VideoLauncher,
        core_pipe: String,
        helper_folders: Vec<String>,
        sink: Arc<dyn Fn(VideoEvent) + Send + Sync>,
    ) -> Recorder {
        // Where a clip an earlier Core started with auto-save off is finished.
        let data = helper_folders
            .iter()
            .position(|a| a == snip_ipc::HELPER_DATA_ARG)
            .and_then(|i| helper_folders.get(i + 1))
            .map(Path::new);
        let temporary = data.map(snip_ipc::temporary_recordings_folder);
        let note = data.map(|d| d.join(CLIP_NOTE));
        Recorder {
            launcher: Arc::from(launcher),
            core_pipe,
            helper_folders,
            sink,
            child: None,
            requests: VideoRequests::default(),
            serial: 0,
            phase: Phase::Idle,
            area: None,
            mic_told: false,
            recording_number: 0,
            thumbnail: None,
            server: None,
            adopt_wanted: true,
            asked: false,
            unsure: false,
            launching: None,
            ahead: None,
            ahead_with_clip: false,
            ahead_tried: false,
            unreported: None,
            taken: None,
            clip_names: ClipNames::default(),
            resent: false,
            other_ended: false,
            told: None,
            temporary,
            note,
            copying: false,
            copy_saved: false,
            quiet_game: false,
            expected: None,
        }
    }

    /// At Core's start: asks a helper that is already running where its recording is, so
    /// one an earlier Core left recording (it crashed and starts again) is this Core's from
    /// now on. The answer comes as [`VideoEvent::Found`]; with no helper, nothing happens.
    pub(crate) fn ask(&mut self) {
        if self.core_pipe.is_empty() {
            return;
        }
        self.asked = true;
        let sink = Arc::clone(&self.sink);
        send_to_helper(
            &self.core_pipe,
            VideoRequest::Report,
            move |reply, server| {
                sink(VideoEvent::Found { reply, server });
            },
        );
    }

    /// The answer to [`Recorder::ask`]. A recording under way is taken as this Core's own:
    /// its state, and the helper to watch. When a newer state came first, only the helper.
    pub(crate) fn on_found(
        &mut self,
        reply: Result<VideoReply, IpcError>,
        server: Option<u32>,
    ) -> Vec<Ending> {
        if !std::mem::take(&mut self.asked) || self.active() {
            if matches!(self.phase, Phase::Live(_)) && server.is_some() {
                self.server = server;
                return self.adopt();
            }
            return Vec::new();
        }
        let mut shown = Vec::new();
        match reply {
            Err(IpcError::NoServer) => {
                self.unsure = false;
                self.settle_note();
                return shown;
            }
            Ok(VideoReply::State { state }) => {
                let live = matches!(
                    state,
                    RecState::Countdown { .. }
                        | RecState::Recording { .. }
                        | RecState::Paused { .. }
                        | RecState::Finishing
                );
                if !live {
                    self.unsure = false;
                    self.settle_note();
                    return shown;
                }
                info!("record: a recording of an earlier run is under way; taken over");
                shown = self.on_state(state);
            }
            // A helper that does not know the request closes the connection.
            other => {
                info!(
                    refused = other.is_ok(),
                    "record: a helper runs that cannot say whether it records"
                );
                self.unsure = true;
            }
        }
        if server.is_some() {
            self.server = server;
            shown.extend(self.adopt());
        }
        shown
    }

    /// A recording is under way, or may be ([`Recorder::unsure`], or not known yet): what
    /// must end it, does.
    pub(crate) fn may_record(&self) -> bool {
        self.active() || self.unsure || self.asked
    }

    /// A temporary review, Save as or export can outlive the recording and
    /// even the Core that started it. The helper keeps its instance until
    /// those have finished. Do not wake an idle helper to ask about them.
    pub(crate) fn blocks_update(&mut self, helper_gone: impl FnOnce() -> bool) -> bool {
        self.retry_watch();
        if self.unsure && !self.asked && !self.active() {
            self.ask();
        }
        self.may_record() || self.launching.is_some() || self.child.is_some() || !helper_gone()
    }

    fn retry_watch(&mut self) {
        if let Some(child) = &mut self.child {
            child.retry_watch();
        }
    }

    /// Starts `facet-video.exe <command>` on this thread and watches its exit as the
    /// current child.
    fn launch(&mut self, command: &[&str]) -> Result<(), snip_win::WinError> {
        let child = (self.launcher)(&self.helper_args(command))?;
        self.serial += 1;
        self.watch_child(child);
        Ok(())
    }

    /// A launch takes a number once, even if its process forwards and exits.
    /// The helper we then adopt may still owe us the answer to Start.
    fn watch_child(&mut self, mut child: VideoChild) {
        let (sink, serial) = (Arc::clone(&self.sink), self.serial);
        child.watch(move |code| {
            sink(VideoEvent::Exited {
                child: serial,
                code,
            })
        });
        self.child = Some(child);
        self.adopt_wanted = false;
    }

    /// The helper has really exited, as seen by its watcher or the Start sender.
    /// Cancel its pending requests before a replacement can open the same pipe.
    /// Only a still unreported Start gets another try, once.
    fn retry_after_exit(&mut self, code: u32) -> bool {
        self.requests.retire();
        self.clip_names = ClipNames::default();
        if self.resent || self.phase != Phase::Starting {
            return false;
        }
        let Some(job) = self.unreported.clone() else {
            return false;
        };
        self.resent = true;
        warn!(
            code = format_args!("{code:#010x}"),
            "record: the helper ended before taking the job; the job goes to a new one"
        );
        if let Err(e) = self.launch(&["record"]) {
            error!("record: cannot start facet-video.exe again: {e}");
            return false;
        }
        self.ahead = None;
        self.send(VideoRequest::Start { job });
        true
    }

    /// Follows the overlay: `open`, and on its Record side (`record_side`) with recording
    /// `offered`. The first time an opening shows the Record side, the helper is started
    /// ahead of the job, unless one runs, so Start finds it ready. Once the overlay has
    /// closed, a helper started ahead that got no job is told to end.
    pub(crate) fn sync_ahead(&mut self, open: bool, record_side: bool, offered: bool) {
        if !open {
            let tried = std::mem::take(&mut self.ahead_tried);
            self.expected = None;
            if !self.active()
                && self
                    .launching
                    .as_ref()
                    .is_some_and(PendingLaunch::cancel_if_waiting)
            {
                // Drop the sender so a waiting worker can finish immediately.
                self.launching = None;
            }
            if self.ahead.take().is_some() && !self.active() {
                info!("record: the helper started ahead got no job; told to end");
                self.send(VideoRequest::Finish);
            } else if tried && self.ahead_with_clip && !self.active() {
                // Ordered after OpenClip, including while its launch is pending.
                // A helper too old for this hint need not reply.
                self.requests
                    .send(&self.core_pipe, VideoRequest::CancelExpect, |_, _| {});
            }
            return;
        }
        if !record_side || !offered || self.ahead_tried {
            return;
        }
        self.ahead_tried = true;
        self.retry_watch();
        if self.active() || self.child.is_some() || self.launching.is_some() {
            return;
        }
        self.launch_ahead(AHEAD_DELAY);
    }

    /// Tells the helper started ahead what Start would record now (`selection`, settled, at
    /// `fps`), once per change, so it makes its encoder for that size while the user moves
    /// to Start: a writer made for another size is made again at Start (~0.2 s, the wait
    /// with the countdown off). Only to a helper started ahead that has no job yet.
    pub(crate) fn expect(&mut self, selection: Option<&RecordSelection>, fps: u8) {
        if (self.ahead.is_none() && !(self.ahead_with_clip && self.ahead_tried))
            || self.active()
            || self.child.is_none()
        {
            return;
        }
        let Some(target) = selection.and_then(|s| target_for(s).ok()) else {
            return;
        };
        let wanted = (target, fps);
        if self.expected.as_ref() == Some(&wanted) {
            return;
        }
        let (target, fps) = wanted.clone();
        self.expected = Some(wanted);
        self.send(VideoRequest::Expect { target, fps });
    }

    /// Delays speculative work during the overlay's opening frames. A real request
    /// wakes the worker immediately. The child comes back as [`VideoEvent::Launched`].
    fn launch_ahead(&mut self, delay: Duration) {
        self.serial += 1;
        let (sink, serial) = (Arc::clone(&self.sink), self.serial);
        let launcher = Arc::clone(&self.launcher);
        let args: Vec<String> = self
            .helper_args(&["record"])
            .into_iter()
            .map(str::to_owned)
            .collect();
        let (wake, needed) = mpsc::channel();
        let decided = Arc::new(AtomicBool::new(false));
        let launch = Arc::clone(&decided);
        let spawned = std::thread::Builder::new()
            .name("facet-video-ahead".into())
            .spawn(move || {
                if needed.recv_timeout(delay) == Err(mpsc::RecvTimeoutError::Disconnected)
                    || launch.swap(true, Ordering::Relaxed)
                {
                    // Core ended or the overlay closed, possibly just as the delay expired.
                    return;
                }
                let args: Vec<&str> = args.iter().map(String::as_str).collect();
                let result = launcher(&args);
                sink(VideoEvent::Launched {
                    child: serial,
                    result,
                });
            });
        match spawned {
            Ok(_) => {
                self.launching = Some(PendingLaunch {
                    since: Instant::now(),
                    wake: Some(wake),
                    decided,
                });
                info!("record: starting the helper ahead of the job");
            }
            Err(e) => warn!("record: no thread to start the helper ahead: {e}"),
        }
    }

    /// The helper started ahead as `child` is running (or could not be started). A job
    /// sent meanwhile went to its pipe, which it waited for.
    pub(crate) fn on_launched(
        &mut self,
        child: u64,
        result: Result<VideoChild, snip_win::WinError>,
    ) -> Vec<Ending> {
        if child != self.serial {
            // Not reachable while one launch at a time is made; a helper left so ends by
            // itself once idle.
            warn!(child, "record: a helper started ahead is no longer wanted");
            return Vec::new();
        }
        let asked = self.launching.take();
        self.adopt_wanted = false;
        let launch_ms = asked.as_ref().map(|p| p.since.elapsed().as_millis() as u64);
        let taken = asked.is_some_and(|p| p.wake.is_none());
        match result {
            Ok(c) => {
                self.watch_child(c);
                if !taken {
                    self.ahead = Some(Instant::now());
                }
                info!(launch_ms, taken, "record: helper started ahead");
            }
            // A job sent meanwhile finds no pipe, and ends with a message when its send
            // gives up.
            Err(e) => {
                self.ahead_with_clip = false;
                error!("record: cannot start facet-video.exe ahead: {e}");
            }
        }
        Vec::new()
    }

    /// A recording is under way: starting, counting down, recording, paused or finishing.
    pub(crate) fn active(&self) -> bool {
        self.phase != Phase::Idle
    }

    /// The helper counts down: Esc discards. A zero-second countdown is encoder start-up
    /// with countdown off, so Esc passes through to the foreground app or game.
    pub(crate) fn counting_down(&self) -> bool {
        matches!(
            self.phase,
            Phase::Live(RecState::Countdown { seconds_left }) if seconds_left > 0
        )
    }

    /// The zone of the recording, for where its toasts show.
    pub(crate) fn area(&self) -> Option<Rect> {
        self.area
    }

    /// Makes the job for `selection` from `settings` and sends it, starting the helper
    /// first when none runs. Refused while a recording is under way.
    pub(crate) fn start(
        &mut self,
        settings: &Settings,
        data_dir: &Path,
        session: &str,
        selection: RecordSelection,
        options: RecordOptions,
    ) -> Result<(), RecordRefusal> {
        let started = Instant::now();
        if !settings.recording.enabled {
            return Err(RecordRefusal::Off);
        }
        let r = &settings.recording;
        if self.active() {
            return Err(RecordRefusal::AlreadyRunning);
        }
        let target = target_for(&selection)?;
        let temporary = snip_ipc::temporary_recordings_folder(data_dir);
        let save_to_folder = r.auto_save || (options.quiet_game && r.game_always_save);
        // Auto-save off (unless full-screen game mode saves to folder): the clip goes to the
        // temporary folder, and to the clipboard once it is done.
        let folder = if save_to_folder {
            snip_win::recordings_folder(&r.folder).map_err(|e| {
                warn!("record: no recordings folder: {e}");
                RecordRefusal::NoFolder
            })?
        } else {
            std::fs::create_dir_all(&temporary).map_err(|e| {
                warn!("record: no temporary recordings folder: {e}");
                RecordRefusal::NoFolder
            })?;
            temporary.clone()
        };
        let out_path = self.clip_names.take(&folder, crate::app::local_now());
        self.recording_number += 1;
        let thumbnail_path = data_dir
            .join("notifications")
            .join(format!("{session}-clip-id-{}.png", self.recording_number));
        let mut job = RecordJob {
            target,
            fps: r.fps,
            system_sound: r.system_sound,
            microphone: r.microphone,
            pointer: r.pointer,
            countdown: if options.quiet_game {
                false
            } else {
                options.countdown_override.unwrap_or(r.countdown)
            },
            out_path,
            thumbnail_path,
            // Snipping Tool's way: the helper opens a clip the user stops in its clip window
            // itself, at once, and says so in its report.
            review: r.after_stop == AfterStop::Review,
            from_start_bar: options.from_start_bar,
            bar_reveal_delay_ms: options.bar_reveal_delay_ms,
            quiet_game: options.quiet_game,
        };
        if let Err(e) = snip_ipc::validate(&job, &folder, data_dir) {
            warn!(?e, "record: the job does not pass its checks");
            let_go_of_clip(&job.out_path);
            return Err(match e {
                snip_ipc::JobError::ZoneTooSmall => RecordRefusal::ZoneTooSmall,
                // The clip's own path: the recordings folder is not one Facet can use.
                snip_ipc::JobError::BadPath
                    if !snip_ipc::clip_path_allowed(&job.out_path, &folder) =>
                {
                    RecordRefusal::NoFolder
                }
                snip_ipc::JobError::BadPath | snip_ipc::JobError::BadFps => RecordRefusal::BadJob,
            });
        }
        // A helper started ahead takes the job: running, or still starting (the job waits
        // for its pipe).
        let ahead_ms = self.ahead.take().map(|t| t.elapsed().as_millis() as u64);
        self.ahead_with_clip = false;
        let still_starting = self.launching.is_some();
        if let Some(pending) = &mut self.launching {
            pending.claim();
        }
        if self.child.is_none() && !still_starting {
            self.launch(&["record"]).map_err(|e| {
                error!("record: cannot start facet-video.exe: {e}");
                let_go_of_clip(&job.out_path);
                RecordRefusal::NoHelper
            })?;
            info!("record: facet-video.exe started");
        }
        let prep_ms = started.elapsed().as_millis() as u32;
        job.bar_reveal_delay_ms =
            crate::video_helper::adjust_reveal_delay(job.bar_reveal_delay_ms, prep_ms);
        self.area = Some(match &job.target {
            Target::Zone { rect, .. } => (*rect).into(),
            Target::Window { bounds, .. } => (*bounds).into(),
        });
        info!(
            fps = job.fps,
            system_sound = job.system_sound,
            microphone = job.microphone,
            countdown = job.countdown,
            review = job.review,
            quiet_game = job.quiet_game,
            ahead_ms,
            still_starting,
            "record: job sent"
        );
        self.phase = Phase::Starting;
        self.asked = false;
        self.temporary = Some(temporary);
        self.copying = !save_to_folder;
        self.copy_saved = options.quiet_game && !r.auto_save && r.game_always_save;
        self.quiet_game = options.quiet_game;
        self.mic_told = false;
        self.thumbnail = Some(job.thumbnail_path.clone());
        self.unreported = Some(job.clone());
        self.taken = Some(job.out_path.clone());
        self.resent = false;
        self.other_ended = false;
        let made = job.out_path.clone();
        self.send(VideoRequest::Start { job });
        let note = data_dir.join(CLIP_NOTE);
        note_clip(&note, &made);
        self.note = Some(note);
        // Let the helper start while we check the temporary folder and launch
        // its cleanup thread. Only files over a day old are eligible.
        sweep_temporary_soon(data_dir);
        Ok(())
    }

    /// Sends `r` to the helper; its answer comes back as [`VideoEvent::Reply`].
    /// Also without a child of this Core's: a Core restarted after its own crash reaches
    /// the helper that kept recording through its pipe.
    pub(crate) fn send(&mut self, r: VideoRequest) {
        self.retry_watch();
        if matches!(
            r,
            VideoRequest::Stop | VideoRequest::Discard | VideoRequest::Finish
        ) {
            // The helper may already be gone, with its exit still in Core's queue.
            // Keep watching for the clip or the exit, but never start this job again.
            self.unreported = None;
        }
        let start = matches!(r, VideoRequest::Start { .. }).then_some(self.recording_number);
        let clip = matches!(
            r,
            VideoRequest::OpenClip { .. } | VideoRequest::OpenExternalClip { .. }
        );
        let (sink, child) = (Arc::clone(&self.sink), self.serial);
        self.requests
            .send(&self.core_pipe, r, move |reply, server| {
                sink(VideoEvent::Reply {
                    child,
                    start,
                    clip,
                    reply,
                    server,
                });
            });
    }

    /// The folder arguments, then `command`.
    fn helper_args<'a>(&'a self, command: &[&'a str]) -> Vec<&'a str> {
        self.helper_folders
            .iter()
            .map(String::as_str)
            .chain(command.iter().copied())
            .collect()
    }

    /// Asks the helper to open the clip at `path` in its player: through its pipe when it
    /// runs, else by starting `facet-video.exe clip <path>`.
    /// A helper that cannot be started says so with a problem toast.
    pub(crate) fn open_clip(&mut self, path: &Path) -> Vec<Ending> {
        self.open_video(path, false)
    }

    pub(crate) fn open_external_clip(&mut self, path: &Path) -> Vec<Ending> {
        self.open_video(path, true)
    }

    fn open_video(&mut self, path: &Path, external: bool) -> Vec<Ending> {
        if self.child.is_some() || self.launching.is_some() {
            // The helper holds a clip window now: no longer one to end at the overlay's close.
            if self.ahead.take().is_some()
                || self.launching.as_ref().is_some_and(|p| p.wake.is_some())
            {
                self.ahead_with_clip = true;
                self.ahead_tried = true;
            }
            if let Some(pending) = &mut self.launching {
                pending.claim();
            }
            let path = path.to_path_buf();
            self.send(if external {
                VideoRequest::OpenExternalClip { path }
            } else {
                VideoRequest::OpenClip { path }
            });
            return Vec::new();
        }
        let path = path.to_string_lossy().into_owned();
        let command = if external { "external-clip" } else { "clip" };
        match self.launch(&[command, &path]) {
            Ok(()) => Vec::new(),
            Err(e) => {
                error!("clip: cannot start facet-video.exe: {e}");
                vec![Ending::Toast {
                    problem: true,
                    text: CANNOT_OPEN,
                    quiet_game: false,
                }]
            }
        }
    }

    /// The helper's report: the new state, and what shows for it when the recording ended.
    /// A report with no job of this Core's (a Core restarted after its own crash) is taken
    /// as it comes.
    pub(crate) fn on_state(&mut self, state: RecState) -> Vec<Ending> {
        let mut shown = Vec::new();
        let mut earlier = false;
        if let RecState::Finished { path, job_id, .. } = &state {
            if let Some(id) = job_id
                && self.taken.as_ref() == Some(path)
                && self
                    .thumbnail
                    .as_deref()
                    .and_then(snip_ipc::video::recording_id)
                    != Some(id)
            {
                // A late result for the previous owner of a now reused name.
                return shown;
            }
            if self.told.as_ref().is_some_and(|(last, id)| match job_id {
                Some(_) => id == job_id,
                None => last == path,
            }) {
                info!("record: that clip was told of already");
                return shown;
            }
            self.told = Some((path.clone(), job_id.clone()));
            // Neither the clip this Core asked for nor the end of a recording it took over:
            // nothing of a job under way changes.
            earlier = self.taken.as_ref().map_or(!self.active(), |t| t != path);
        }
        let other = earlier && self.active();
        self.other_ended |= other;
        self.asked = false;
        if !other && state != RecState::Idle {
            self.unreported = None;
            self.unsure = false;
        }
        match state {
            RecState::Idle => {
                // The helper's start-up report, before the job reached it.
                if self.phase != Phase::Starting {
                    self.return_to_idle();
                }
            }
            RecState::Countdown { .. } | RecState::Finishing => self.phase = Phase::Live(state),
            RecState::Recording { mic, .. } | RecState::Paused { mic, .. } => {
                if mic == MicState::Blocked && !self.mic_told {
                    self.mic_told = true;
                    shown.push(Ending::Toast {
                        problem: true,
                        text: MIC_BLOCKED,
                        quiet_game: self.quiet_game,
                    });
                }
                self.phase = Phase::Live(state);
            }
            RecState::Finished {
                job_id: _,
                path,
                duration_ms,
                stopped,
                without_sound,
                thumbnail,
                opened,
            } => {
                info!(duration_ms, ?stopped, without_sound, "record: clip saved");
                let quiet_game = self.quiet_game;
                let (mut asked, mut copy_saved) = (None, false);
                if !earlier {
                    self.taken = None;
                    // The file is the clip's from here on.
                    if let Some(note) = &self.note {
                        let _ = std::fs::remove_file(note);
                    }
                    asked = self.thumbnail.take();
                    copy_saved = std::mem::take(&mut self.copy_saved);
                    self.quiet_game = false;
                    self.phase = Phase::Idle;
                }
                // Only the file Core named is read for the notification's picture.
                let thumbnail = thumbnail.filter(|t| {
                    let ours = asked.as_ref() == Some(t);
                    if !ours {
                        warn!("record: the report names a thumbnail Core did not ask for");
                    }
                    ours
                });
                // Auto-save off (without game_always_save): the clip sits in the temporary
                // folder. Copy it to the clipboard at once only when the helper did not open
                // the clip window for review; when the clip window opened, leave the
                // clipboard alone until the user explicitly chooses Copy. Nor one that ended
                // before this Core started: the clipboard may hold something newer.
                let temporary = self
                    .temporary
                    .as_ref()
                    .is_some_and(|folder| snip_ipc::clip_path_allowed(&path, folder));
                let copied = !opened && temporary && !earlier;
                // One notice says it all: the clip's actions stay with its warning.
                let warning = finished_warning(stopped, without_sound, temporary).map(|w| {
                    if temporary && !copied {
                        not_copied(w)
                    } else {
                        w
                    }
                });
                let warning = warning.or_else(|| {
                    let untold = temporary && !opened && earlier;
                    untold.then(still_here)
                });
                if copied || (!opened && !temporary && copy_saved) {
                    shown.push(Ending::Copy {
                        path: path.clone(),
                        temporary,
                    });
                }
                if opened {
                    // The helper opened it in its clip window, in place of the notice, and
                    // stays for that window. Missing sound is still said, as a message.
                    info!("record: the clip opened for review");
                    shown.extend(warning.map(|w| Ending::Message {
                        title: w.title,
                        line: w.line,
                    }));
                } else {
                    shown.push(Ending::Saved {
                        path,
                        thumbnail,
                        warning,
                        quiet_game,
                    });
                }
            }
            RecState::TooShort => {
                info!("record: too short to keep");
                self.give_back_name();
                let quiet_game = self.quiet_game;
                self.return_to_idle();
                shown.push(Ending::Toast {
                    problem: false,
                    text: TOO_SHORT,
                    quiet_game,
                });
            }
            RecState::Discarded => {
                info!("record: discarded");
                self.give_back_name();
                self.return_to_idle();
            }
            RecState::Failed { reason } => {
                warn!(?reason, "record: no clip came out");
                self.give_back_name();
                self.return_to_idle();
                shown.push(Ending::Message {
                    title: failed_title(reason),
                    line: failed_line(reason, self.copying),
                });
            }
        }
        shown
    }

    /// The helper started as `child` exited with `code`. With a recording under way it
    /// crashed: the fragmented file stays and plays, the recording ends with a message.
    /// [`HELPER_FORWARDED_EXIT`] is no crash: it found a helper running (one that outlived
    /// an earlier Core) and handed it its arguments; that helper records, and is watched.
    pub(crate) fn on_exit(&mut self, child: u64, code: u32) -> Vec<Ending> {
        if child != self.serial {
            return Vec::new();
        }
        self.child = None;
        self.ahead = None;
        self.ahead_with_clip = false;
        self.expected = None;
        self.unsure = false;
        if code == u32::from(HELPER_FORWARDED_EXIT) {
            info!("record: facet-video.exe handed its arguments to the helper already running");
            self.adopt_wanted = true;
            return self.adopt();
        }
        self.server = None;
        self.adopt_wanted = false;
        if self.retry_after_exit(code) {
            return Vec::new();
        }
        if !self.active() {
            info!(code, "record: facet-video.exe ended");
            return Vec::new();
        }
        // No prepare worker of this helper can reach the file any more.
        if let Some(path) = self.taken.take() {
            let_go_of_clip(&path);
        }
        self.settle_note();
        if code == DLL_NOT_FOUND_EXIT && self.phase == Phase::Starting {
            error!("record: facet-video.exe cannot start: a DLL it needs is missing");
            return self.idle_with_message(NO_MEDIA_TITLE, NO_MEDIA);
        }
        error!(
            code = format_args!("{code:#010x}"),
            phase = ?self.phase,
            "record: facet-video.exe ended during a recording"
        );
        self.ended_unreported()
    }

    /// The recording is over and no report told how.
    fn ended_unreported(&mut self) -> Vec<Ending> {
        self.end_with_message(STOPPED_TITLE, FAILED)
    }

    fn return_to_idle(&mut self) {
        self.phase = Phase::Idle;
        self.quiet_game = false;
        self.copy_saved = false;
    }

    fn end_with_message(&mut self, title: &'static str, line: &'static str) -> Vec<Ending> {
        self.give_back_name();
        self.idle_with_message(title, line)
    }

    fn idle_with_message(&mut self, title: &'static str, line: &'static str) -> Vec<Ending> {
        self.return_to_idle();
        // No clip is known: nothing claims the progress was kept.
        vec![Ending::Message { title, line }]
    }

    /// The answer to a request sent to the helper started as `child`. A Start refused, or
    /// one that never reached the helper, ends the recording with a message.
    pub(crate) fn on_reply(
        &mut self,
        child: u64,
        start: Option<u64>,
        clip: bool,
        reply: Result<VideoReply, IpcError>,
        server: Option<u32>,
    ) -> Vec<Ending> {
        self.retry_watch();
        // A report can end a recording before its Start reply arrives. Even the same
        // helper may already have the next recording by then.
        if start.is_some_and(|job| job != self.recording_number) {
            return Vec::new();
        }
        // Judging a failed Start may have launched a replacement.
        let mut endings = self.judge_reply(child, start.is_some(), clip, reply);
        if let Some(pid) = server
            && child == self.serial
        {
            self.server = Some(pid);
            // A helper Core did not start answered (the one a forwarding launch handed its
            // arguments to, or one that outlived an earlier Core): watch it when wanted.
            endings.extend(self.adopt());
        }
        endings
    }

    fn judge_reply(
        &mut self,
        child: u64,
        start: bool,
        clip: bool,
        reply: Result<VideoReply, IpcError>,
    ) -> Vec<Ending> {
        // An OpenClip that did not reach a helper (one ending as it was asked).
        if clip && !matches!(reply, Ok(VideoReply::Ok | VideoReply::State { .. })) {
            warn!(
                transport_error = reply.is_err(),
                "clip: the helper did not open it"
            );
            return vec![Ending::Toast {
                problem: true,
                text: CANNOT_OPEN,
                quiet_game: false,
            }];
        }
        match reply {
            Ok(VideoReply::Ok) => Vec::new(),
            // The reports are what count: answers and reports come on two channels, in no
            // order between them. An answer only tells where a Start got to before any
            // report came (an answer to Stop handled after the report `Finished` would set
            // the phase back to "finishing").
            Ok(VideoReply::State { state }) => {
                if start && child == self.serial && self.phase == Phase::Starting {
                    self.on_state(state)
                } else {
                    Vec::new()
                }
            }
            Ok(VideoReply::Refused { reason }) => {
                warn!(start, "record: the helper refused a request");
                if !start || child != self.serial || self.phase == Phase::Idle {
                    return Vec::new();
                }
                // Up to 0.5 the helper rejects the empty file that Core
                // reserves. Closing its last clip lets that helper leave.
                if self.phase == Phase::Starting && reason == "The recording's file exists already"
                {
                    return self.end_with_message(START_REFUSED_TITLE, START_REFUSED);
                }
                // Of a recording Core did not know of, the helper may have told already:
                // that one is what is live, until its own end, and the job is over.
                let live = self.phase.clone();
                let endings = self.ended_unreported();
                if live != Phase::Starting && !self.other_ended {
                    self.phase = live;
                }
                endings
            }
            // Told to stop, and there is no helper: nothing records. One that is watched
            // says so with its exit.
            Err(IpcError::NoServer) if !start && child == self.serial && self.child.is_none() => {
                self.unsure = false;
                if !matches!(self.phase, Phase::Live(_)) {
                    return Vec::new();
                }
                error!("record: the helper is gone");
                self.ended_unreported()
            }
            Err(e) => {
                warn!(?e, start, "record: the helper did not answer");
                // A helper that ended as the job reached it: the job goes to a new one, here
                // or when its exit is heard.
                let ended = (start && child == self.serial && self.unreported.is_some())
                    .then(|| self.child.as_ref()?.ended_within(ENDED_WAIT))
                    .flatten()
                    .filter(|&code| code != u32::from(HELPER_FORWARDED_EXIT));
                if let Some(code) = ended
                    && self.retry_after_exit(code)
                {
                    return Vec::new();
                }
                if !start || child != self.serial || self.phase != Phase::Starting {
                    return Vec::new();
                }
                // A helper that did not understand Start and one that
                // started but lost its reply both close the connection.
                if matches!(e, IpcError::Truncated) {
                    self.end_with_message(START_UNCERTAIN_TITLE, START_UNCERTAIN)
                } else {
                    self.ended_unreported()
                }
            }
        }
    }

    /// The recording ended without a clip: the empty file that held its name goes.
    fn give_back_name(&mut self) {
        if let Some(path) = self.taken.take() {
            self.clip_names.release(path);
        }
        self.settle_note();
    }

    /// No recording is under way: the file noted for one ([`note_clip`]) goes if it is still
    /// the empty one Core made, and so does the note.
    fn settle_note(&self) {
        let Some(note) = &self.note else { return };
        let Ok(text) = std::fs::read_to_string(note) else {
            return;
        };
        if let Some((made, path)) = text.split_once('\n') {
            let path = Path::new(path);
            // Another file of the same name was not made by Core.
            if path.extension().is_some_and(|e| e == "mp4")
                && created(path).is_some_and(|c| c.to_string() == made)
            {
                let_go_of_clip(path);
            }
        }
        let _ = std::fs::remove_file(note);
    }

    /// Watches the helper last reached on the pipe as Core's own, while Core has none. One
    /// that has ended since records no more.
    fn adopt(&mut self) -> Vec<Ending> {
        if self.child.is_some() || self.launching.is_some() || !self.adopt_wanted {
            return Vec::new();
        }
        let Some(pid) = self.server else {
            return Vec::new();
        };
        let Some(child) = VideoChild::adopt(pid) else {
            warn!(pid, "record: the helper that answered is gone");
            self.server = None;
            self.unsure = false;
            return match self.phase {
                Phase::Live(_) => self.ended_unreported(),
                _ => Vec::new(),
            };
        };
        self.watch_child(child);
        info!(pid, "record: watching the helper that was already running");
        Vec::new()
    }

    /// Core is quitting: a recording under way is told to finish (the file is kept), and
    /// its answer is waited for, at most [`FINISH_WAIT`]. While Core has none of its own,
    /// only a helper that is there already is told: none is waited for.
    pub(crate) fn finish_for_quit(&mut self) {
        if !self.may_record() {
            // A helper started ahead ends at once rather than when its idle time runs out.
            self.sync_ahead(false, false, false);
            return;
        }
        let answer = if self.active() {
            let (tx, rx) = mpsc::channel();
            self.requests
                .send(&self.core_pipe, VideoRequest::Finish, move |r, _| {
                    let _ = tx.send(r);
                });
            rx.recv_timeout(FINISH_WAIT)
        } else {
            Ok(ask_running_helper(&self.core_pipe, &VideoRequest::Finish))
        };
        match answer {
            Ok(Err(IpcError::NoServer)) if !self.active() => {}
            Ok(Ok(_)) => info!("record: finished as Core ends"),
            Ok(Err(e)) => warn!(?e, "record: the helper did not finish as Core ends"),
            Err(_) => warn!("record: the helper took too long to finish as Core ends"),
        }
        self.give_back_name();
        self.return_to_idle();
        (self.asked, self.unsure) = (false, false);
    }
}

/// The file of a recording begun at `when`, in `folder`: its time's name, numbered when a
/// file of that name exists (a second recording in the same second, the clock set back, or
/// a file another program put there). The name is taken at once with an empty file, so the
/// helper only ever writes a file Facet made; when it cannot be made the helper reports the
/// folder's problem as before.
pub(crate) fn clip_path(folder: &Path, when: LocalTime) -> PathBuf {
    let name = file_name(Kind::Recording, when, "mp4");
    snip_output::write_unique(folder, &name, &[])
        .unwrap_or_else(|_| unique_path(folder, &name, Path::exists))
}

/// A discarded countdown can still have a prepare worker on its way to the file.
/// Keep its name taken until the helper exits, even if the clock goes back
/// after Core removed the empty reservation.
#[derive(Default)]
struct ClipNames {
    released: Vec<PathBuf>,
}

impl ClipNames {
    fn take(&mut self, folder: &Path, when: LocalTime) -> PathBuf {
        if self.released.is_empty() {
            return clip_path(folder, when);
        }
        let name = file_name(Kind::Recording, when, "mp4");
        // Reserve in the same pass that skips released names. If another
        // program takes a candidate first, its successor must also skip them.
        // On a folder error the helper reports the problem as in clip_path.
        let _ = std::fs::create_dir_all(folder);
        unique_path(folder, &name, |p| {
            if self
                .released
                .iter()
                .any(|t| snip_ipc::clip_names_may_match(t, p))
            {
                return true;
            }
            match std::fs::File::create_new(p) {
                Ok(_) => false,
                Err(e) => e.kind() == std::io::ErrorKind::AlreadyExists || p.exists(),
            }
        })
    }

    fn release(&mut self, path: PathBuf) {
        let_go_of_clip(&path);
        self.released.push(path);
    }
}

/// The note [`note_clip`] writes, in the data folder.
const CLIP_NOTE: &str = "unfinished-recording.txt";

/// When the file `path` was made, as Windows counts it.
fn created(path: &Path) -> Option<u64> {
    use std::os::windows::fs::MetadataExt;
    std::fs::symlink_metadata(path)
        .ok()
        .map(|m| m.creation_time())
}

/// Notes the file `made` for a recording in `note`: when it was made, and where. A Core that
/// ends before the recording does leaves the note, and the next one removes the file if
/// nothing was recorded to it ([`Recorder::settle_note`]).
fn note_clip(note: &Path, made: &Path) {
    let (Some(when), Some(path)) = (created(made), made.to_str()) else {
        return;
    };
    if let Err(e) = std::fs::write(note, format!("{when}\n{path}")) {
        warn!("record: the recording's file is not noted: {e}");
    }
}

/// Gives back the name [`clip_path`] took for a recording that made no clip: the file goes
/// if it is still the empty one made for it.
fn let_go_of_clip(path: &Path) {
    if std::fs::symlink_metadata(path).is_ok_and(|m| m.is_file() && m.len() == 0) {
        let _ = std::fs::remove_file(path);
    }
}

/// How long a file of the temporary folder (clips with auto-save off, pictures dragged out
/// of pins) is kept: Core removes older ones when it starts, at each recording's start and
/// every [`SWEEP_EVERY`] while it runs.
pub(crate) const TEMPORARY_KEPT: Duration = Duration::from_secs(24 * 60 * 60);

/// How often Core sweeps the temporary folder while it runs: a file goes at most this long
/// after its day is up.
pub(crate) const SWEEP_EVERY: Duration = Duration::from_secs(6 * 60 * 60);

fn old_enough(now: SystemTime, written: SystemTime) -> bool {
    now.duration_since(written)
        .is_ok_and(|age| age > TEMPORARY_KEPT)
}

/// Whether `name` is one only Facet gives: a recording or screenshot by its time, a trimmed
/// or numbered one of those, or a save's own temporary. Every file 0.9.0 and earlier left
/// in the temporary folder has one. Newer files can keep a familiar name and are signed
/// ([`identity::sign`]).
fn own_name(name: &OsStr) -> bool {
    let Some(name) = name.to_str() else {
        return false;
    };
    let number = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if let Some(rest) = name.strip_prefix('~') {
        let stem = rest
            .strip_suffix(".facet-tmp")
            .or_else(|| rest.strip_suffix(".facet-trim"));
        let owner = stem.and_then(|s| s.rsplit('.').next()?.split_once('-'));
        return owner.is_some_and(|(pid, n)| number(pid) && number(n));
    }
    let timed = name
        .strip_prefix("Screen Recording ")
        .and_then(|n| n.strip_suffix(".mp4"))
        .or_else(|| name.strip_prefix("Screenshot ")?.strip_suffix(".png"));
    let Some((when, mut rest)) = timed.and_then(|n| n.split_at_checked(17)) else {
        return false;
    };
    let is_time = when.bytes().zip(*b"0000-00-00 000000").all(|(c, p)| {
        if p == b'0' {
            c.is_ascii_digit()
        } else {
            c == p
        }
    });
    while let Some((part, after)) = rest.strip_prefix(" (").and_then(|r| r.split_once(')')) {
        if part != "trimmed" && !number(part) {
            return false;
        }
        rest = after;
    }
    is_time && rest.is_empty()
}

/// Whether Facet made the file `name` of the temporary folder, open as `file`. One nobody
/// can vouch for stays: a person or another program may have put it there.
fn made_by_facet(name: &OsStr, file: Option<&std::fs::File>) -> bool {
    own_name(name) || file.is_some_and(|f| identity::signed(f).unwrap_or(false))
}

/// Opens `path` to read what it is, whoever else has it open; a link is not followed.
fn look_at(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows::Win32::Storage::FileSystem::{FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES};
    std::fs::File::options()
        .access_mode(FILE_READ_ATTRIBUTES.0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)
}

/// A new recording, trim or picture can take an old file's name while we
/// check the clipboard. Recheck the age and delete through the same handle.
fn remove_old_clip(path: &Path, now: SystemTime) -> std::io::Result<bool> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows::Win32::Storage::FileSystem::{
        DELETE, FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_READ,
    };
    let clip = std::fs::File::options()
        .access_mode(FILE_GENERIC_READ.0 | DELETE.0)
        .share_mode(0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)?;
    let meta = clip.metadata()?;
    if !meta.is_file()
        || !old_enough(now, meta.modified()?)
        || !made_by_facet(path.file_name().unwrap_or_default(), Some(&clip))
    {
        return Ok(false);
    }
    identity::remove(&clip).map(|_| true)
}

/// The clipboard as the sweep asks it: Windows' own, or a stand-in in tests.
pub(crate) struct Clipboard<'a> {
    /// The number of its content: another one after every copy, 0 when not known.
    pub(crate) number: &'a dyn Fn() -> u32,
    /// The files it holds, `None` when that cannot be read.
    pub(crate) files: &'a dyn Fn() -> Option<Vec<PathBuf>>,
}

impl Clipboard<'_> {
    /// Whether a file named `name` is on the clipboard at this moment; `None` when that is not
    /// known. `read` holds what was read of it before, and is read again when something was
    /// copied since. By name alone: clips' names are their own, and a path has many spellings.
    fn holds(&self, name: &OsStr, read: &mut Option<(u32, Vec<PathBuf>)>) -> Option<bool> {
        // Read again as often as another copy comes while reading, within reason.
        for _ in 0..4 {
            let number = (self.number)();
            if number == 0 {
                return None;
            }
            if let Some((of, files)) = read
                && *of == number
            {
                let named =
                    |f: &PathBuf| f.file_name().is_some_and(|n| n.eq_ignore_ascii_case(name));
                return Some(files.iter().any(named));
            }
            *read = Some((number, (self.files)()?));
        }
        None
    }
}

/// Removes the files of the temporary recordings folder `folder` last written more than
/// [`TEMPORARY_KEPT`] before `now`, and returns how many went. Only plain files right in
/// the folder that Facet made ([`made_by_facet`]): no subfolder, no link, nothing outside it,
/// and nothing at all when the folder itself is a link to another place. A file in use (open in a clip
/// window, or being read by the program it was dropped on) stays until a later sweep, and so
/// does a clip the `clipboard` holds: a paste would find nothing. The clipboard is asked only
/// when a file is old enough to go, and nothing goes while it cannot say.
pub(crate) fn sweep_temporary(folder: &Path, now: SystemTime, clipboard: &Clipboard<'_>) -> usize {
    // The folder's own type: a link or a junction does not count as a folder.
    if !std::fs::symlink_metadata(folder).is_ok_and(|m| m.is_dir()) {
        return 0;
    }
    let Ok(entries) = std::fs::read_dir(folder) else {
        return 0;
    };
    let mut read = None;
    let mut removed = 0;
    for entry in entries.flatten() {
        // The entry's own type: a link is not followed.
        if !entry.file_type().is_ok_and(|t| t.is_file()) {
            continue;
        }
        let old = entry
            .metadata()
            .and_then(|m| m.modified())
            .is_ok_and(|written| old_enough(now, written));
        let path = entry.path();
        if !old || !made_by_facet(&entry.file_name(), look_at(&path).ok().as_ref()) {
            continue;
        }
        match clipboard.holds(&entry.file_name(), &mut read) {
            Some(false) => {}
            Some(true) => continue,
            None => {
                info!("record: the clipboard can't be read, old temporary clips stay for now");
                break;
            }
        }
        match remove_old_clip(&entry.path(), now) {
            Ok(gone) => removed += usize::from(gone),
            Err(e) => info!("record: a temporary clip stays: {e}"),
        }
    }
    removed
}

/// At Core's start, at each recording's and every [`SWEEP_EVERY`]: removes the files of
/// the temporary recordings folder of `data_dir` over a day old ([`sweep_temporary`]), on a
/// thread of its own, so the promise holds while Facet runs for days. No folder (auto-save never
/// turned off): nothing starts.
pub(crate) fn sweep_temporary_soon(data_dir: &Path) {
    let folder = snip_ipc::temporary_recordings_folder(data_dir);
    if !folder.is_dir() {
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("facet-temporary-sweep".into())
        .spawn(move || {
            let clipboard = Clipboard {
                number: &snip_output::clipboard_number,
                files: &snip_output::clipboard_files,
            };
            let removed = sweep_temporary(&folder, SystemTime::now(), &clipboard);
            if removed > 0 {
                info!(removed, "record: temporary clips over a day old removed");
            }
        });
    if let Err(e) = spawned {
        warn!("record: no thread to remove old temporary clips: {e}");
    }
}

/// What a selection records: a zone clipped to the monitor holding most of it, or a
/// window. Refused when below [`zone_is_recordable`]'s minimum size.
pub(crate) fn target_for(selection: &RecordSelection) -> Result<Target, RecordRefusal> {
    match selection {
        RecordSelection::Zone { zone, monitors } => {
            let (i, rect) = recording_zone(*zone, monitors).ok_or(RecordRefusal::ZoneTooSmall)?;
            let monitor = monitors.get(i).ok_or(RecordRefusal::ZoneTooSmall)?;
            if !zone_is_recordable(rect.size()) {
                return Err(RecordRefusal::ZoneTooSmall);
            }
            Ok(Target::Zone {
                monitor: (*monitor).into(),
                rect: rect.into(),
            })
        }
        RecordSelection::Window { hwnd, bounds } => {
            if !zone_is_recordable(bounds.size()) {
                return Err(RecordRefusal::ZoneTooSmall);
            }
            Ok(Target::Window {
                hwnd: *hwnd,
                bounds: (*bounds).into(),
            })
        }
    }
}

/// The line of a clip that was saved (or, `copied`, copied with auto-save off) but stopped
/// by something else than the user.
fn finished_line(stopped: StopReason, copied: bool) -> Option<&'static str> {
    match stopped {
        StopReason::User => None,
        StopReason::TargetClosed => Some(TARGET_CLOSED),
        StopReason::TooSmall => Some(TOO_SMALL),
        StopReason::DiskFull => Some(DISK_FULL),
        StopReason::WriteFailed => Some(failed_line(stopped, copied)),
        StopReason::DisplayLost => Some(DISPLAY_LOST),
        StopReason::EncoderFailed if copied => Some(PROGRESS_COPIED),
        StopReason::EncoderFailed => Some(ENCODER_FAILED),
        StopReason::NoMediaFeatures => Some(NO_MEDIA),
    }
}

/// What a finished clip's notice warns of, if anything: a stop by something else than the
/// user, else missing sound (a stop says more). `copied`: auto-save was off, so the clip
/// was copied, and the words say so rather than "saved".
fn finished_warning(stopped: StopReason, without_sound: bool, copied: bool) -> Option<ClipWarning> {
    let stop = finished_line(stopped, copied).map(|line| ClipWarning::new(STOPPED_TITLE, line));
    let title = if copied {
        WITHOUT_SOUND_COPIED_TITLE
    } else {
        WITHOUT_SOUND_TITLE
    };
    let no_sound = without_sound.then(|| ClipWarning::new(title, WITHOUT_SOUND));
    if stop.is_some() && no_sound.is_some() {
        info!("record: also without sound; the stop is what the notice says");
    }
    stop.or(no_sound)
}

/// The notice of a temporary clip that is not on the clipboard though nothing failed.
pub(crate) fn still_here() -> ClipWarning {
    ClipWarning::new(EARLIER_TITLE, EARLIER)
}

/// `w` for a clip that is not on the clipboard after all (auto-save off): a warning that says
/// the clip was copied says only what went wrong while it recorded; others stay.
pub(crate) fn not_copied(w: ClipWarning) -> ClipWarning {
    if w.line == PROGRESS_COPIED {
        ClipWarning::new(w.title, STOPPED_NOT_COPIED)
    } else if w.title == WITHOUT_SOUND_COPIED_TITLE {
        ClipWarning::new(AUDIO_FAILED_TITLE, w.line)
    } else {
        w
    }
}

/// The title of a recording that left no clip.
fn failed_title(reason: StopReason) -> &'static str {
    match reason {
        StopReason::NoMediaFeatures => NO_MEDIA_TITLE,
        _ => STOPPED_TITLE,
    }
}

/// The line of a recording that left no clip.
/// `copying`: auto-save was off, so the file was going to the temporary folder, not the
/// save location.
pub(crate) fn failed_line(reason: StopReason, copying: bool) -> &'static str {
    match reason {
        StopReason::NoMediaFeatures => NO_MEDIA,
        StopReason::DiskFull => DISK_FULL,
        StopReason::WriteFailed if copying => WRITE_FAILED_TEMPORARY,
        StopReason::WriteFailed => WRITE_FAILED,
        StopReason::DisplayLost => DISPLAY_LOST,
        StopReason::TooSmall => TOO_SMALL,
        StopReason::TargetClosed => TARGET_CLOSED,
        StopReason::User | StopReason::EncoderFailed => FAILED,
    }
}

#[cfg(test)]
pub(crate) mod tests;
