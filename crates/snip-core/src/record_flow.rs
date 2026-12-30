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
use snip_win::transfer_file::identity::{recording_id as quit_clip_id, remove as remove_checked};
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
pub(crate) const HELPER_CRASHED: &str =
    "Something happened, and we\u{2019}ve stopped recording. Your progress was saved.";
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
    app.start_recording(selection)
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
    /// Posts the one clip kept for this start. Independent of discovery
    /// of the helper, which may be busy or too old to answer Report.
    pub(crate) on_quit_clip: Option<OfferClip>,
    quit_scan: Option<QuitScan>,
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
    /// The Discard reply can arrive after Core has stopped pumping events.
    discard: Arc<AtomicBool>,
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
    /// A previous helper finished a Quit while the startup Report
    /// was in flight. A live answer then needs one fresh look.
    quit_before_report: bool,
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
            on_quit_clip: None,
            quit_scan: None,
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
            discard: Arc::default(),
            thumbnail: None,
            server: None,
            adopt_wanted: true,
            asked: false,
            quit_before_report: false,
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
        if let (Some(folder), Some(show)) = (self.temporary.clone(), self.on_quit_clip.take()) {
            self.quit_scan = Some(QuitScan::new(folder, show));
        }
        if self.core_pipe.is_empty() {
            self.check_quit_clips();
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
        // The helper could have left a receipt while we were asking.
        // Look even for a live or unknown helper and even when a report
        // has already overtaken this answer.
        self.check_quit_clips();
        let overtaken = std::mem::take(&mut self.quit_before_report);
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
                self.settle_note(false);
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
                    self.settle_note(false);
                    return shown;
                }
                if overtaken {
                    // The live answer may describe the clip just kept,
                    // or a newer recording. Do not lose either.
                    self.unsure = true;
                    self.ask();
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

    fn check_quit_clips(&self) {
        if let Some(scan) = &self.quit_scan {
            scan.look();
        }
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
        if !settings.recording_offered() {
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
        self.discard = Arc::default();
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
        self.send_held(r, None);
    }

    fn send_held(&mut self, r: VideoRequest, held: Option<std::fs::File>) {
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
        let discard = matches!(r, VideoRequest::Discard).then(|| {
            self.discard.store(true, Ordering::Release);
            Arc::clone(&self.discard)
        });
        let (sink, child) = (Arc::clone(&self.sink), self.serial);
        self.requests
            .send(&self.core_pipe, r, move |reply, server| {
                if let Some(discard) = discard
                    && matches!(reply, Ok(VideoReply::Refused { .. }))
                {
                    // Stop won. The serialized Finish can keep its result.
                    discard.store(false, Ordering::Release);
                }
                drop(held);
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

    /// Ask the player over the pipe for an existing helper or a held file.
    /// Other cold opens start `facet-video.exe clip <path>` directly.
    /// A helper that cannot be started says so with a problem toast.
    pub(crate) fn open_clip(&mut self, path: &Path, held: Option<std::fs::File>) -> Vec<Ending> {
        self.open_video(path, false, held)
    }

    pub(crate) fn open_external_clip(&mut self, path: &Path) -> Vec<Ending> {
        self.open_video(path, true, None)
    }

    fn open_video(
        &mut self,
        path: &Path,
        external: bool,
        held: Option<std::fs::File>,
    ) -> Vec<Ending> {
        // A command-line launch returns before the helper receives the
        // path. For a recovered clip keep it stable through the pipe reply.
        if self.child.is_none() && self.launching.is_none() {
            let name = path.to_string_lossy();
            let command: &[&str] = if external {
                &["external-clip", &name]
            } else if held.is_some() {
                &["record"]
            } else {
                &["clip", &name]
            };
            if let Err(e) = self.launch(command) {
                error!("clip: cannot start facet-video.exe: {e}");
                return vec![Ending::Toast {
                    problem: true,
                    text: CANNOT_OPEN,
                    quiet_game: false,
                }];
            }
            if held.is_none() {
                return Vec::new();
            }
        }

        // The helper holds a clip window now: no longer one to end at the overlay's close.
        if self.ahead.take().is_some() || self.launching.as_ref().is_some_and(|p| p.wake.is_some())
        {
            self.ahead_with_clip = true;
            self.ahead_tried = true;
        }
        if let Some(pending) = &mut self.launching {
            pending.claim();
        }
        let path = path.to_path_buf();
        let request = if external {
            VideoRequest::OpenExternalClip { path }
        } else {
            VideoRequest::OpenClip { path }
        };
        self.send_held(request, held);
        Vec::new()
    }

    /// The helper's report: the new state, and what shows for it when the recording ended.
    /// A report with no job of this Core's (a Core restarted after its own crash) is taken
    /// as it comes.
    pub(crate) fn on_state(&mut self, state: RecState) -> Vec<Ending> {
        let mut shown = Vec::new();
        let mut from_quit = false;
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
            // The helper may reach the new Core before the scan, or
            // retry this report after another recording has finished.
            from_quit = self.taken.as_ref() != Some(path)
                && self
                    .temporary
                    .as_ref()
                    .is_some_and(|d| snip_ipc::clip_path_allowed(path, d))
                && left_at_quit(path);
            if from_quit {
                // Only the first answer can need confirmation. While
                // unsure we are already asking a second time.
                self.quit_before_report |= self.asked && !self.unsure;
                self.check_quit_clips();
                // The helper sends only its latest report. Finished
                // can replace Finishing while we watch a recording we
                // took over. Only such a recording can end here.
                if self.taken.is_some() || !matches!(self.phase, Phase::Live(_)) {
                    return shown;
                }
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
                    self.phase = Phase::Idle;
                    self.quiet_game = false;
                    self.copy_saved = false;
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
                if from_quit {
                    return shown;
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
                let quiet_game = std::mem::take(&mut self.quiet_game);
                self.copy_saved = false;
                self.phase = Phase::Idle;
                shown.push(Ending::Toast {
                    problem: false,
                    text: TOO_SHORT,
                    quiet_game,
                });
            }
            RecState::Discarded => {
                info!("record: discarded");
                self.give_back_name();
                self.phase = Phase::Idle;
                self.quiet_game = false;
                self.copy_saved = false;
            }
            RecState::Failed { reason } => {
                warn!(?reason, "record: no clip came out");
                self.give_back_name();
                self.phase = Phase::Idle;
                self.quiet_game = false;
                self.copy_saved = false;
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
        if self.taken.is_none() && self.active() {
            // The previous helper may have died after writing its
            // receipt and before it could report Finished.
            self.check_quit_clips();
        }
        if !self.active() {
            info!(code, "record: facet-video.exe ended");
            return Vec::new();
        }
        // No prepare worker of this helper can reach the file any more.
        if let Some(path) = self.taken.take() {
            let_go_of_clip(&path);
        }
        self.settle_note(false);
        if code == DLL_NOT_FOUND_EXIT && self.phase == Phase::Starting {
            error!("record: facet-video.exe cannot start: a DLL it needs is missing");
            self.phase = Phase::Idle;
            self.quiet_game = false;
            self.copy_saved = false;
            return vec![Ending::Message {
                title: NO_MEDIA_TITLE,
                line: NO_MEDIA,
            }];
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

    fn end_with_message(&mut self, title: &'static str, line: &'static str) -> Vec<Ending> {
        self.give_back_name();
        self.phase = Phase::Idle;
        self.quiet_game = false;
        self.copy_saved = false;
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
        self.settle_note(false);
    }

    /// Release an empty reservation. Only Quit can turn its note into a
    /// fallback for an unseen clip. Superseded jobs have no claim on it.
    fn settle_note(&self, quitting: bool) {
        let Some(note) = &self.note else { return };
        let Ok(text) = std::fs::read_to_string(note) else {
            return;
        };
        if let Some((made, path)) = text.split_once('\n') {
            let path = Path::new(path);
            let original = path.extension().is_some_and(|e| e == "mp4")
                && created(path).is_some_and(|c| c.to_string() == made);
            if quitting
                && self.taken.as_deref().map_or(original, |p| p == path)
                && let Some(folder) = &self.temporary
                && path.parent() == Some(folder)
                && recording_name(path)
                && snip_ipc::clip_path_allowed(path, folder)
            {
                match keep_unseen(note, path) {
                    Ok(true) => return,
                    Ok(false) => {}
                    Err(e) => {
                        warn!(kind = ?e.kind(), "record: cannot keep the unfinished note at Quit")
                    }
                }
            }
            if original {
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
                Phase::Live(_) => {
                    self.check_quit_clips();
                    self.ended_unreported()
                }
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
        // An older helper answers Ok even though it writes no receipt.
        // On timeout the writer can still be closing. Do not wait again.
        let keep = matches!(answer, Ok(Ok(VideoReply::Ok)) | Err(_) | Ok(Err(_)));
        match answer {
            Ok(Err(IpcError::NoServer)) if !self.active() => {}
            Ok(Ok(_)) => info!("record: finished as Core ends"),
            Ok(Err(e)) => warn!(?e, "record: the helper did not finish as Core ends"),
            Err(_) => warn!("record: the helper took too long to finish as Core ends"),
        }
        self.settle_note(keep && !self.discard.load(Ordering::Acquire));
        if let Some(path) = self.taken.take() {
            self.clip_names.release(path);
        }
        self.phase = Phase::Idle;
        (self.asked, self.unsure) = (false, false);
        self.quiet_game = false;
        self.copy_saved = false;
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

/// Reuse Core's existing note if the helper couldn't leave a receipt.
/// This is a rename in the data folder, with no new write or flush at
/// shutdown. A new recording can then take its own unfinished note.
fn keep_unseen(note: &Path, path: &Path) -> std::io::Result<bool> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows::Win32::Storage::FileSystem::{
        FILE_FLAG_OPEN_REPARSE_POINT, MOVE_FILE_FLAGS, MoveFileExW,
    };
    use windows::core::HSTRING;

    let file = std::fs::File::options()
        .access_mode(0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)?;
    if file.metadata()?.len() == 0
        || matches!(quit_receipt(path, &file, ReceiptUse::Read), Ok(Some(_)))
    {
        return Ok(false);
    }
    let (Some(id), Some(dir)) = (quit_clip_id(&file)?, note.parent()) else {
        return Ok(false);
    };
    let root = dir.canonicalize()?;
    let from = HSTRING::from(root.join(CLIP_NOTE).as_os_str());
    let to = HSTRING::from(root.join(format!("quit-{id}.clip")).as_os_str());
    // SAFETY: both strings live through the call. A destination that
    // already exists is never overwritten.
    unsafe { MoveFileExW(&from, &to, MOVE_FILE_FLAGS(0)) }.map_err(std::io::Error::other)?;
    Ok(true)
}

/// A recording left by Quit is offered by exactly one Core. Its worker
/// owns the receipt until the card acknowledges delivery or this Core exits.
pub(crate) type QuitClip = (PathBuf, String, mpsc::Sender<()>);
type OfferClip = Box<dyn FnOnce(QuitClip) + Send>;

struct QuitReceipt {
    file: std::fs::File,
    offered: Option<SystemTime>,
}

impl QuitReceipt {
    /// Write the offer time and its complement in the reserved space.
    /// A torn timestamp must not look like a date many years ago.
    fn offered(mut self, now: SystemTime) -> std::io::Result<()> {
        use std::io::Write;
        let secs = now
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_err(std::io::Error::other)?
            .as_secs()
            .saturating_add(1);
        let mut stamp = [0; 16];
        stamp[..8].copy_from_slice(&secs.to_le_bytes());
        stamp[8..].copy_from_slice(&(!secs).to_le_bytes());
        self.file.write_all(&stamp)?;
        self.file.sync_all()
    }
}

/// Accept only names Core generates, including a numbered collision.
fn recording_name(path: &Path) -> bool {
    let parse = || {
        let stem = path
            .file_name()?
            .to_str()?
            .strip_prefix("Screen Recording ")?
            .strip_suffix(".mp4")?;
        let date = if let Some((date, n)) = stem.rsplit_once(" (") {
            let digits = n.strip_suffix(')')?;
            let n = digits.parse::<u32>().ok()?;
            if n < 2 || n.to_string() != digits {
                return None;
            }
            date
        } else {
            stem
        };
        if date.len() != 17
            || !date.is_ascii()
            || !date.as_bytes().iter().enumerate().all(|(i, b)| match i {
                4 | 7 => *b == b'-',
                10 => *b == b' ',
                _ => b.is_ascii_digit(),
            })
        {
            return None;
        }
        let year = date[..4].parse::<u16>().ok()?;
        let leap =
            year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400));
        let days = match &date[5..7] {
            "02" => {
                if leap {
                    29
                } else {
                    28
                }
            }
            "04" | "06" | "09" | "11" => 30,
            "01" | "03" | "05" | "07" | "08" | "10" | "12" => 31,
            _ => return None,
        };
        (year > 0
            && (1..=days).contains(&date[8..10].parse::<u8>().ok()?)
            && &date[11..13] < "24"
            && &date[13..15] < "60"
            && &date[15..17] < "60")
            .then_some(())
    };
    parse().is_some()
}

/// The helper can die during finish. Require a movie and a complete,
/// non-empty media box in the first fragment. No decoding on Core's side.
fn has_movie(mut file: &std::fs::File) -> std::io::Result<bool> {
    use std::io::{Read, Seek, SeekFrom};
    let size = file.metadata()?.len();
    let mut at = 0;
    let (mut movie, mut data) = (false, false);
    // Both the plain MP4 and the unindexed fragments reach both boxes
    // within six headers. Never walk the length of a recording.
    for _ in 0..12 {
        if size - at < 8 {
            break;
        }
        file.seek(SeekFrom::Start(at))?;
        let mut len = [0; 4];
        let mut kind = [0; 4];
        file.read_exact(&mut len)?;
        file.read_exact(&mut kind)?;
        if at == 0 && &kind != b"ftyp" {
            return Ok(false);
        }
        let (bytes, head) = match u32::from_be_bytes(len) {
            1 if size - at >= 16 => {
                let mut wide = [0; 8];
                file.read_exact(&mut wide)?;
                (u64::from_be_bytes(wide), 16)
            }
            n => (u64::from(n), 8),
        };
        if bytes < head || bytes > size - at {
            break;
        }
        movie |= &kind == b"moov" && bytes > head;
        data |= &kind == b"mdat" && bytes > head;
        if movie && data {
            return Ok(true);
        }
        at += bytes;
    }
    Ok(false)
}

/// Which handle to take for the validated receipt. The scan has a single
/// writer. The sweep can remove only the very record it inspected.
#[derive(Clone, Copy)]
enum ReceiptUse {
    Read,
    Offer,
    Sweep,
}

/// Keep the verified name stable until Copy, Share or the player takes it.
pub(crate) fn hold_offer(path: &Path, expected: &str, player: bool) -> Option<std::fs::File> {
    let file = snip_win::transfer_file::identity::open_recording(path, player).ok()?;
    (quit_clip_id(&file).ok()?? == expected).then_some(file)
}

/// Check the record against the clip held open here. Only a direct child
/// with Facet's original name can be offered. Never follow a link at the
/// receipt path, or accept a receipt copied from another recording.
fn quit_receipt(
    path: &Path,
    clip: &std::fs::File,
    action: ReceiptUse,
) -> std::io::Result<Option<QuitReceipt>> {
    use std::os::windows::fs::MetadataExt;
    use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;

    let (Some(dir), Some(name)) = (path.parent(), path.file_name().and_then(OsStr::to_str)) else {
        return Ok(None);
    };
    let Some(id) = quit_clip_id(clip)? else {
        return Ok(None);
    };
    // A copy remux can change the file's creation time. The fallback's
    // name binds the final file ID, its contents bind the original path.
    // Consult it even when the helper's Offers directory is inaccessible.
    if let (Some(root), Some(path)) = (dir.parent(), path.to_str())
        && dir == snip_ipc::temporary_recordings_folder(root)
        && let Some(receipt) =
            read_receipt(&root.join(format!("quit-{id}.clip")), action, path, true)?
    {
        return Ok(Some(receipt));
    }
    let folder = dir.join("Offers");
    let meta = match std::fs::symlink_metadata(&folder) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        r => r?,
    };
    if !meta.is_dir() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
        return Ok(None);
    }
    let header = format!("Facet quit 1\n{name}\n{id}\n");
    read_receipt(&folder.join(format!("{id}.clip")), action, &header, false)
}

fn read_receipt(
    record: &Path,
    action: ReceiptUse,
    expected: &str,
    fallback: bool,
) -> std::io::Result<Option<QuitReceipt>> {
    use std::io::{Read, Seek, SeekFrom};
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use windows::Win32::Storage::FileSystem::{
        DELETE, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_READ,
        FILE_SHARE_READ,
    };
    let mut options = std::fs::File::options();
    options
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0);
    match action {
        ReceiptUse::Read => {}
        ReceiptUse::Offer => {
            options.write(true).share_mode(FILE_SHARE_READ.0);
        }
        ReceiptUse::Sweep => {
            options
                .access_mode(FILE_GENERIC_READ.0 | DELETE.0)
                .share_mode(FILE_SHARE_READ.0);
        }
    }
    match std::fs::symlink_metadata(record) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Ok(m) if !m.is_file() || m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 => {
            return Ok(None);
        }
        r => {
            r?;
        }
    }
    let mut file = match options.open(record) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        r => r?,
    };
    let len = file.metadata()?.len();
    // The fallback begins with a decimal u64 creation time and newline.
    let max = expected.len() + 16 + if fallback { 21 } else { 0 };
    if len > max as u64 || quit_clip_id(&file)?.is_none() {
        return Ok(None);
    }
    let mut bytes = vec![0; len as usize];
    file.read_exact(&mut bytes)?;
    let mut rest = bytes.as_slice();
    if fallback {
        let Some(n) = rest.iter().position(|b| *b == b'\n') else {
            return Ok(None);
        };
        if !(1..=20).contains(&n) || !rest[..n].iter().all(u8::is_ascii_digit) {
            return Ok(None);
        }
        rest = &rest[n + 1..];
    }
    let Some(stamp) = rest.strip_prefix(expected.as_bytes()) else {
        return Ok(None);
    };
    if fallback && stamp.len() < 16 {
        file.seek(SeekFrom::Start(len - stamp.len() as u64))?;
        return Ok(Some(QuitReceipt {
            file,
            offered: None,
        }));
    }
    let ([clock, check], []) = stamp.as_chunks::<8>() else {
        return Ok(None);
    };
    let secs = u64::from_le_bytes(*clock);
    let offered = if secs == 0 || u64::from_le_bytes(*check) != !secs {
        None
    } else {
        SystemTime::UNIX_EPOCH.checked_add(Duration::from_secs(secs))
    };
    file.seek(SeekFrom::Start(len - 16))?;
    Ok(Some(QuitReceipt { file, offered }))
}

/// A late Finished report from this helper belongs to the scan even when
/// the card has already shown. Never copy it over the new clipboard.
fn left_at_quit(path: &Path) -> bool {
    use std::os::windows::fs::OpenOptionsExt;
    use windows::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
    let check = || {
        let clip = std::fs::File::options()
            .access_mode(0)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
            .open(path)?;
        quit_receipt(path, &clip, ReceiptUse::Read)
    };
    recording_name(path)
        && match check() {
            Ok(v) => v.is_some(),
            Err(e) => matches!(e.raw_os_error(), Some(32 | 33)),
        }
}

/// Recheck the file's age under an exclusive handle. The name can have
/// changed owners, or a card may have shown since the directory read.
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
    let old = |t| now.duration_since(t).is_ok_and(|age| age > TEMPORARY_KEPT);
    if !old(clip.metadata()?.modified()?) {
        return Ok(false);
    }
    // A trimmed copy or a dragged picture can also take an old
    // file's name while we check the clipboard.
    if !recording_name(path) {
        return remove_checked(&clip).map(|_| true);
    }
    let Some(record) = quit_receipt(path, &clip, ReceiptUse::Sweep)? else {
        return remove_checked(&clip).map(|_| true);
    };
    let protected = match record.offered {
        Some(when) => !old(when),
        None => has_movie(&clip)?,
    };
    if protected {
        return Ok(false);
    }
    remove_checked(&clip)?;
    if let Err(e) = remove_checked(&record.file) {
        warn!(kind = ?e.kind(), "record: a quit receipt stays");
    }
    Ok(true)
}

struct PendingClip {
    path: PathBuf,
    clip: std::fs::File,
    record: QuitReceipt,
}

/// Find the newest available clip even when a different receipt is busy.
/// The held file can still be read but cannot be replaced under the card.
fn next_quit_clip(folder: &Path, busy: &mut bool) -> Option<PendingClip> {
    std::fs::read_dir(folder)
        .ok()?
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if !entry.file_type().ok()?.is_file()
                || !snip_ipc::clip_path_allowed(&path, folder)
                || !recording_name(&path)
            {
                return None;
            }
            let claim = || -> std::io::Result<Option<PendingClip>> {
                let clip = snip_win::transfer_file::identity::open_recording(&path, false)?;
                let Some(record) = quit_receipt(&path, &clip, ReceiptUse::Offer)? else {
                    return Ok(None);
                };
                if record.offered.is_some() || !has_movie(&clip)? {
                    return Ok(None);
                }
                Ok(Some(PendingClip {
                    path: path.clone(),
                    clip,
                    record,
                }))
            };
            match claim() {
                Ok(Some(clip)) => Some((entry.metadata().ok()?.modified().ok()?, clip)),
                // Sharing or lock violation. A live recording by itself
                // has no receipt and must not keep this scan awake.
                Err(e) if matches!(e.raw_os_error(), Some(32 | 33)) => {
                    *busy |= left_at_quit(&path);
                    None
                }
                _ => None,
            }
        })
        .max_by_key(|(when, _)| *when)
        .map(|(_, clip)| clip)
}

/// A late Finished report can land just after a scan found nothing.
/// Keep the callback until a worker has an actual offer. Overlapping
/// requests ask that worker for one more pass, never a second card.
#[derive(Clone)]
struct QuitScan {
    folder: PathBuf,
    state: Arc<std::sync::Mutex<QuitSearch>>,
}

struct QuitSearch {
    show: Option<OfferClip>,
    running: bool,
    again: bool,
}

impl QuitScan {
    fn new(folder: PathBuf, show: OfferClip) -> Self {
        Self {
            folder,
            state: Arc::new(std::sync::Mutex::new(QuitSearch {
                show: Some(show),
                running: false,
                again: false,
            })),
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, QuitSearch> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn look(&self) {
        {
            let mut s = self.state();
            if s.show.is_none() {
                return;
            }
            if std::mem::replace(&mut s.running, true) {
                s.again = true;
                return;
            }
        }
        let scan = self.clone();
        if let Err(e) = std::thread::Builder::new()
            .name("facet-quit-clip".into())
            .spawn(move || scan.run())
        {
            self.state().running = false;
            warn!("record: cannot look for a clip left at Quit: {e}");
        }
    }

    fn run(&self) {
        let mut wait = Duration::from_millis(100);
        let pending = loop {
            let mut busy = false;
            if let Some(p) = next_quit_clip(&self.folder, &mut busy) {
                break p;
            }
            {
                let mut s = self.state();
                if std::mem::take(&mut s.again) {
                    continue;
                }
                if !busy {
                    s.running = false;
                    return;
                }
            }
            // The previous helper may still own this record. Stay off
            // the message thread and let the writer close in its own time.
            std::thread::sleep(wait);
            wait = (wait * 2).min(Duration::from_secs(10));
        };
        let Some(show) = self.state().show.take() else {
            return;
        };
        let Ok(Some(identity)) = quit_clip_id(&pending.clip) else {
            return;
        };
        let (seen, delivered) = mpsc::channel();
        show((pending.path, identity, seen));
        if delivered.recv().is_ok()
            && let Err(e) = pending.record.offered(SystemTime::now())
        {
            warn!(kind = ?e.kind(), "record: cannot note when the clip was offered");
        }
    }
}

/// How long a file of the temporary folder (clips with auto-save off, pictures dragged out
/// of pins) is kept: Core removes older ones when it starts, at each recording's start and
/// every [`SWEEP_EVERY`] while it runs.
pub(crate) const TEMPORARY_KEPT: Duration = Duration::from_secs(24 * 60 * 60);

/// How often Core sweeps the temporary folder while it runs: a file goes at most this long
/// after its day is up.
pub(crate) const SWEEP_EVERY: Duration = Duration::from_secs(6 * 60 * 60);

/// Whether another program, or Facet itself, has `path` open: opening it with no sharing
/// at all is refused while any handle reads, writes or deletes it.
fn in_use(path: &Path) -> bool {
    use std::os::windows::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(path)
        .is_err()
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
/// the folder: no subfolder, no link, nothing outside it. A file in use (open in a clip
/// window, or being read by the program it was dropped on) stays until a later sweep, and so
/// does a clip the `clipboard` holds: a paste would find nothing. The clipboard is asked only
/// when a file is old enough to go, and nothing goes while it cannot say.
pub(crate) fn sweep_temporary(folder: &Path, now: SystemTime, clipboard: &Clipboard<'_>) -> usize {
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
            .is_ok_and(|written| {
                now.duration_since(written)
                    .is_ok_and(|age| age > TEMPORARY_KEPT)
            });
        if !old || in_use(&entry.path()) {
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
        StopReason::EncoderFailed | StopReason::HelperCrashed if copied => Some(PROGRESS_COPIED),
        StopReason::EncoderFailed => Some(ENCODER_FAILED),
        StopReason::HelperCrashed => Some(HELPER_CRASHED),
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
        StopReason::User | StopReason::EncoderFailed | StopReason::HelperCrashed => FAILED,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Each message a recording can end with fits the corner card's room,
    /// title on one line and line on the lines it is given, at 100, 125 and 150 %, both as
    /// a message and as a saved clip's warning: none ends with "…". Measured with the
    /// renderer's own text layout (software, nothing shown).
    #[test]
    fn every_message_fits_the_card() {
        use snip_render::{Backend, PreviewNote, Renderer, fit_clip_lines, preview_text_fits};
        let messages = [
            (STOPPED_TITLE, DISK_FULL),
            (STOPPED_TITLE, WRITE_FAILED),
            (STOPPED_TITLE, WRITE_FAILED_TEMPORARY),
            (STOPPED_TITLE, TARGET_CLOSED),
            (STOPPED_TITLE, DISPLAY_LOST),
            (STOPPED_TITLE, ENCODER_FAILED),
            (STOPPED_TITLE, HELPER_CRASHED),
            (STOPPED_TITLE, FAILED),
            (START_REFUSED_TITLE, START_REFUSED),
            (START_UNCERTAIN_TITLE, START_UNCERTAIN),
            (NO_MEDIA_TITLE, NO_MEDIA),
            (WITHOUT_SOUND_TITLE, WITHOUT_SOUND),
            (COPY_FAILED_TITLE, COPY_FAILED),
            (STOPPED_TITLE, PROGRESS_COPIED),
            (STOPPED_TITLE, STOPPED_NOT_COPIED),
            (WITHOUT_SOUND_COPIED_TITLE, WITHOUT_SOUND),
            (AUDIO_FAILED_TITLE, WITHOUT_SOUND),
        ];
        let Ok(renderer) = Renderer::new(Backend::Software) else {
            panic!("no software renderer");
        };
        let Ok(mut target) = renderer.offscreen(snip_geometry::Size { w: 8, h: 8 }) else {
            panic!("no target");
        };
        let Ok(mut p) = target.begin() else {
            panic!("cannot paint");
        };
        for (title, line) in messages {
            let warning = ClipWarning::new(title, line);
            let notes = [
                PreviewNote::ClipMessage(warning),
                PreviewNote::ClipSaved {
                    warning: Some(warning),
                    temporary: false,
                },
            ];
            for scale in [100, 125, 150] {
                for mut note in notes.clone() {
                    // As the card's window does before it places the card.
                    assert!(fit_clip_lines(&renderer, &mut note, scale).is_ok());
                    assert!(
                        preview_text_fits(&mut p, &note, scale),
                        "{title} / {line} at {scale} %"
                    );
                }
            }
        }
        assert!(p.finish().is_ok());
    }

    /// A clip that stopped early or lost its sound says it was saved with auto-save on, and
    /// copied with it off; should the copy fail too, it claims neither.
    #[test]
    fn a_copied_clip_s_warning_never_says_saved() {
        let line = |w: Option<ClipWarning>| w.map(|w| (w.title, w.line));
        for stop in [StopReason::EncoderFailed, StopReason::HelperCrashed] {
            let saved = finished_warning(stop, false, false);
            assert_eq!(line(saved), Some((STOPPED_TITLE, ENCODER_FAILED)));
            let copied = finished_warning(stop, false, true);
            assert_eq!(line(copied), Some((STOPPED_TITLE, PROGRESS_COPIED)));
            let failed = copied.map(not_copied);
            assert_eq!(line(failed), Some((STOPPED_TITLE, STOPPED_NOT_COPIED)));
        }
        let saved = finished_warning(StopReason::User, true, false);
        assert_eq!(line(saved), Some((WITHOUT_SOUND_TITLE, WITHOUT_SOUND)));
        let copied = finished_warning(StopReason::User, true, true);
        assert_eq!(
            line(copied),
            Some((WITHOUT_SOUND_COPIED_TITLE, WITHOUT_SOUND))
        );
        assert_eq!(
            line(copied.map(not_copied)),
            Some((AUDIO_FAILED_TITLE, WITHOUT_SOUND))
        );
        // A stop says more than missing sound; the rest say nothing of saving either way.
        let both = finished_warning(StopReason::DisplayLost, true, true);
        assert_eq!(line(both), Some((STOPPED_TITLE, DISPLAY_LOST)));
        assert_eq!(both.map(not_copied), both);
        assert_eq!(finished_warning(StopReason::User, false, true), None);
        for w in [
            PROGRESS_COPIED,
            STOPPED_NOT_COPIED,
            WITHOUT_SOUND_COPIED_TITLE,
        ] {
            assert!(!w.contains("saved"), "{w}");
        }
    }

    /// A clipboard with no files on it.
    const NO_FILES: Clipboard<'_> = Clipboard {
        number: &|| 1,
        files: &|| Some(Vec::new()),
    };

    // Real files and sharing rules. Only the three complete boxes the
    // startup scan needs, not a decoder or a real recording device.
    fn quit_fixture(tag: &str) -> (PathBuf, PathBuf, PathBuf) {
        use std::fs;
        let dir = record_path(&format!("quit-{tag}-{}", std::process::id()));
        fs::create_dir_all(dir.parent().unwrap()).unwrap();
        fs::create_dir(&dir).unwrap();
        let name = "Screen Recording 2026-12-30 131342 (1000).mp4";
        let path = dir.join(name);
        fs::write(
            &path,
            b"\0\0\0\x0cftypisom\0\0\0\x0cmoovhead\0\0\0\x0cmdatdata",
        )
        .unwrap();
        let id = quit_clip_id(&fs::File::open(&path).unwrap())
            .unwrap()
            .unwrap();
        fs::create_dir(dir.join("Offers")).unwrap();
        let record = dir.join("Offers").join(format!("{id}.clip"));
        let mut bytes = format!("Facet quit 1\n{name}\n{id}\n").into_bytes();
        bytes.extend_from_slice(&[0; 16]);
        fs::write(&record, bytes).unwrap();
        (dir, path, record)
    }

    const MOVIE: &[u8] = b"\0\0\0\x0cftypisom\0\0\0\x0cmoovhead\0\0\0\x0cmdatdata";

    // A private helper endpoint. Finish closes the file, with no Finished
    // event delivered to Core's stopped event loop. 0.9.0 sends just Ok.
    fn finish_without_receipt(tag: &str, phase: RecState, reply: VideoReply, adopted: bool) {
        use std::fs;
        let data = record_path(&format!("quit-order-{tag}-{}", std::process::id()));
        let folder = snip_ipc::temporary_recordings_folder(&data);
        fs::create_dir_all(&folder).unwrap();
        let path = folder.join("Screen Recording 2026-12-30 131342.mp4");
        fs::write(&path, b"").unwrap();
        note_clip(&data.join(CLIP_NOTE), &path);
        let id = quit_clip_id(&fs::File::open(&path).unwrap())
            .unwrap()
            .unwrap();
        let offers = folder.join("Offers");
        let record = offers.join(format!("{id}.clip"));
        if tag == "direct" {
            fs::create_dir(&offers).unwrap();
            let name = path.file_name().unwrap().to_str().unwrap();
            let mut receipt = format!("Facet quit 1\n{name}\n{id}\n").into_bytes();
            receipt.extend_from_slice(&[0; 16]);
            fs::write(&record, receipt).unwrap();
        }
        if tag == "blocked" {
            fs::write(&offers, b"unrelated").unwrap();
        }
        if tag == "occupied" {
            fs::create_dir(&offers).unwrap();
            fs::write(&record, b"unrelated").unwrap();
        }
        let pipe = format!(r"\\.\pipe\snip-quit-{}-{tag}", std::process::id());
        let target = path.clone();
        let remux = tag == "closing";
        let refuse_discard = tag == "old-refused";
        let (tx, rx) = mpsc::channel();
        let _server = snip_ipc::Server::listen_as::<snip_ipc::VideoProtocol>(
            &snip_ipc::video_pipe_name(&pipe),
            move |request| {
                if request == VideoRequest::Discard {
                    return if refuse_discard {
                        VideoReply::Refused {
                            reason: "Stop already won".into(),
                        }
                    } else {
                        VideoReply::State {
                            state: RecState::Discarded,
                        }
                    };
                }
                assert_eq!(request, VideoRequest::Finish);
                if remux {
                    // The copy remux replaces the original reservation.
                    let copy = target.with_extension("tmp");
                    fs::write(&copy, MOVIE).unwrap();
                    fs::rename(copy, &target).unwrap();
                } else {
                    fs::write(&target, MOVIE).unwrap();
                }
                tx.send(()).unwrap();
                reply.clone()
            },
        )
        .unwrap();
        let mut r = quiet_recorder();
        r.core_pipe = pipe;
        r.note = Some(data.join(CLIP_NOTE));
        r.temporary = Some(folder.clone());
        if adopted {
            r.asked = true;
            r.on_found(Ok(VideoReply::State { state: phase }), None);
        } else {
            r.taken = Some(path.clone());
            r.on_state(phase);
        }
        if matches!(tag, "old-discard" | "old-refused") {
            r.send(VideoRequest::Discard);
        }
        r.finish_for_quit();
        rx.try_recv().unwrap();
        assert!(!data.join(CLIP_NOTE).exists());
        if tag == "direct" {
            assert!(!data.join(format!("quit-{id}.clip")).exists());
        }
        if tag == "blocked" {
            assert_eq!(fs::read(&offers).unwrap(), b"unrelated");
            fs::remove_file(offers).unwrap();
        }
        let claim = || next_quit_clip(&folder, &mut false);
        if matches!(tag, "old-discard" | "discarded" | "reviewed" | "rejected") {
            assert!(claim().is_none());
        } else {
            let later = SystemTime::now() + Duration::from_secs(25 * 3600);
            let found = claim().is_some();
            let removed = sweep_temporary(&folder, later, &NO_FILES);
            assert_eq!((found, removed), (true, 0), "{tag}");
            let pending = claim().unwrap();
            assert_eq!(pending.path, path);
            assert!(claim().is_none());
            pending.record.offered(later).unwrap();
            drop(pending.clip);
            assert!(claim().is_none());
            assert_eq!(
                sweep_temporary(&folder, later + TEMPORARY_KEPT, &NO_FILES),
                0
            );
            assert_eq!(
                sweep_temporary(&folder, later + TEMPORARY_KEPT * 2, &NO_FILES),
                1
            );
            if tag == "occupied" {
                assert_eq!(fs::read(record).unwrap(), b"unrelated");
            }
        }
        fs::remove_dir_all(data).unwrap();
    }

    #[test]
    fn quit_order_direct_with_receipt() {
        finish_without_receipt(
            "direct",
            RecState::Recording {
                elapsed_ms: 4000,
                mic: MicState::Off,
            },
            VideoReply::Ok,
            false,
        );
    }

    #[test]
    fn quit_order_no_guesses_about_previously_reviewed_or_discarded_clips() {
        let data = record_path(&format!("quit-history-{}", std::process::id()));
        let dir = snip_ipc::temporary_recordings_folder(&data);
        std::fs::create_dir_all(&dir).unwrap();
        for i in 0..8 {
            let path = dir.join(format!("Screen Recording 2026-12-30 13134{i}.mp4"));
            std::fs::write(&path, MOVIE).unwrap();
            let mut r = quiet_recorder();
            r.temporary = Some(dir.clone());
            r.note = Some(data.join(CLIP_NOTE));
            note_clip(r.note.as_ref().unwrap(), &path);
            r.taken = Some(path.clone());
            if i % 2 == 0 {
                let mut end = finished(StopReason::User, false, true);
                let RecState::Finished { path: p, .. } = &mut end else {
                    unreachable!()
                };
                *p = path;
                assert!(r.on_state(end).is_empty());
            } else {
                assert!(r.on_state(RecState::Discarded).is_empty());
            }
        }
        assert!(next_quit_clip(&dir, &mut false).is_none());
        let later = SystemTime::now() + TEMPORARY_KEPT * 2;
        assert_eq!(sweep_temporary(&dir, later, &NO_FILES), 8);
        std::fs::remove_dir_all(data).unwrap();
    }

    #[test]
    fn quit_order_stop_already_closing() {
        finish_without_receipt("closing", RecState::Finishing, VideoReply::Ok, false);
    }

    #[test]
    fn quit_order_old_helper() {
        finish_without_receipt(
            "old",
            RecState::Recording {
                elapsed_ms: 4000,
                mic: MicState::Off,
            },
            VideoReply::Ok,
            false,
        );
    }

    #[test]
    fn quit_order_discard_before_old_helper_reply_is_pumped() {
        for tag in ["old-discard", "old-refused"] {
            finish_without_receipt(
                tag,
                RecState::Countdown { seconds_left: 1 },
                VideoReply::Ok,
                false,
            );
        }
    }

    #[test]
    fn quit_order_old_helper_already_recording() {
        finish_without_receipt(
            "adopted",
            RecState::Recording {
                elapsed_ms: 4000,
                mic: MicState::Off,
            },
            VideoReply::Ok,
            true,
        );
    }

    #[test]
    fn quit_order_blocked_receipt_folder() {
        finish_without_receipt(
            "blocked",
            RecState::Paused {
                elapsed_ms: 4000,
                mic: MicState::Off,
            },
            VideoReply::Ok,
            false,
        );
    }

    #[test]
    fn quit_order_occupied_receipt_file() {
        finish_without_receipt(
            "occupied",
            RecState::Recording {
                elapsed_ms: 4000,
                mic: MicState::Off,
            },
            VideoReply::Ok,
            false,
        );
    }

    #[test]
    fn quit_order_a_discard_or_review_is_final_even_when_the_file_remains() {
        for (tag, state) in [
            ("discarded", RecState::Discarded),
            ("reviewed", finished(StopReason::User, false, true)),
            ("rejected", RecState::TooShort),
        ] {
            finish_without_receipt(tag, RecState::Finishing, VideoReply::State { state }, false);
        }
    }

    #[test]
    fn a_quit_clip_cannot_change_at_open_or_copy() {
        use std::fs;
        let (dir, path, _) = quit_fixture("handoff");
        let a = dir.join("original.mp4");
        let pending = next_quit_clip(&dir, &mut false).unwrap();
        let id = quit_clip_id(&pending.clip).unwrap().unwrap();
        pending.record.offered(SystemTime::now()).unwrap();
        drop(pending.clip);
        for player in [false, true] {
            let held = hold_offer(&path, &id, player).unwrap();
            assert!(fs::rename(&path, &a).is_err(), "held through delivery");
            assert_eq!(fs::File::options().write(true).open(&path).is_ok(), player);
            drop(held);
            fs::rename(&path, &a).unwrap();
            assert!(hold_offer(&path, &id, player).is_none());
            fs::copy(&a, &path).unwrap();
            assert!(
                hold_offer(&path, &id, player).is_none(),
                "same name and bytes"
            );
            fs::remove_file(&path).unwrap();
            fs::rename(&a, &path).unwrap();
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn quit_order_external_player_and_share_do_not_adopt_the_source() {
        use snip_win::transfer_file::{ExternalClip, Snapshot};
        use std::fs;

        let data = record_path(&format!("quit-external-{}", std::process::id()));
        let folder = snip_ipc::temporary_recordings_folder(&data);
        fs::create_dir_all(&folder).unwrap();
        // Even a name that looks like a Facet recording belongs to the user.
        let path = data.join("Screen Recording 2026-12-30 131342.mp4");
        fs::write(&path, MOVIE).unwrap();
        let expected = path.clone();
        let (exit, running) = mpsc::channel();
        let running = std::sync::Mutex::new(Some(running));
        let mut r = Recorder::new(
            Box::new(move |args| {
                assert_eq!(args, ["external-clip", expected.to_str().unwrap()]);
                Ok(VideoChild::simulated(
                    running.lock().unwrap().take().unwrap(),
                ))
            }),
            String::new(),
            Vec::new(),
            Arc::new(|_| {}),
        );
        r.temporary = Some(folder.clone());
        r.note = Some(data.join(CLIP_NOTE));
        assert!(r.open_external_clip(&path).is_empty());
        let player = ExternalClip::open(&path).unwrap();
        let mut share = Snapshot::clip(&folder, &path, &|| false).unwrap();
        share.delivered();
        assert!(!r.may_record() && r.blocks_update(|| true));
        r.finish_for_quit();
        assert!(!data.join(CLIP_NOTE).exists());
        let later = SystemTime::now() + TEMPORARY_KEPT * 2;
        assert!(next_quit_clip(&folder, &mut false).is_none());
        assert_eq!(sweep_temporary(&folder, later, &NO_FILES), 0);
        assert_eq!(fs::read(share.path()).unwrap(), MOVIE);
        drop((player, share, exit));
        assert_eq!(sweep_temporary(&folder, later, &NO_FILES), 1);
        assert_eq!(fs::read(&path).unwrap(), MOVIE);
        fs::remove_dir_all(data).unwrap();
    }

    #[test]
    fn a_quit_card_can_share_and_open_while_the_sweep_runs() {
        use snip_win::transfer_file::{Snapshot, identity};
        use std::fs;
        let (dir, path, _) = quit_fixture("share-and-open");
        let pending = next_quit_clip(&dir, &mut false).unwrap();
        let id = quit_clip_id(&pending.clip).unwrap().unwrap();
        pending.record.offered(SystemTime::now()).unwrap();
        drop(pending.clip);
        let sharing = hold_offer(&path, &id, false).unwrap();
        let copy = Snapshot::clip(&dir, &path, &|| false).unwrap();
        let opening = hold_offer(&path, &id, true).unwrap();
        drop(sharing);
        let player = identity::open_recording(&path, true).unwrap();
        assert!(identity::same_file(&player, &opening).unwrap());
        drop(opening);
        let later = SystemTime::now() + TEMPORARY_KEPT * 2;
        assert_eq!(sweep_temporary(&dir, later, &NO_FILES), 0);
        assert!(next_quit_clip(&dir, &mut false).is_none());
        assert_eq!(fs::read(copy.path()).unwrap(), MOVIE);
        drop(copy);
        assert!(fs::rename(&path, dir.join("other.mp4")).is_err());
        drop(player);
        assert_eq!(sweep_temporary(&dir, later, &NO_FILES), 1);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_quit_clip_gets_one_owner_and_a_full_day_from_the_offer() {
        let (dir, path, record) = quit_fixture("day");
        let later = SystemTime::now() + TEMPORARY_KEPT * 4;
        let claim = || next_quit_clip(&dir, &mut false);
        assert_eq!(sweep_temporary(&dir, later, &NO_FILES), 0);
        let first = claim().unwrap();
        assert_eq!(first.path, path);
        assert!(claim().is_none(), "another Core");
        drop(first); // a locked Core shut down without showing the card
        assert!(claim().is_some());
        // The sweep already read the picture's age when the card appears.
        let shown = std::cell::Cell::new(false);
        let read = || {
            assert!(!shown.replace(true));
            claim().unwrap().record.offered(later).unwrap();
            Some(Vec::new())
        };
        let empty = Clipboard {
            number: &|| 1,
            files: &read,
        };
        assert_eq!(sweep_temporary(&dir, later, &empty), 0);
        assert!(shown.get());
        assert!(claim().is_none());
        assert_eq!(sweep_temporary(&dir, later + TEMPORARY_KEPT, &NO_FILES), 0);
        assert_eq!(
            sweep_temporary(&dir, later + TEMPORARY_KEPT * 2, &NO_FILES),
            1
        );
        assert!(!record.exists() && !path.exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn neither_a_torn_offer_time_nor_a_reused_name_expires_a_new_clip() {
        use std::fs;
        let (dir, path, record) = quit_fixture("stamp");
        let later = SystemTime::now() + TEMPORARY_KEPT * 4;
        let pending = fs::read(&record).unwrap();
        next_quit_clip(&dir, &mut false)
            .unwrap()
            .record
            .offered(later)
            .unwrap();
        let done = fs::read(&record).unwrap();
        for end in done.len() - 16..done.len() {
            let mut torn = pending.clone();
            torn[..end].copy_from_slice(&done[..end]);
            fs::write(&record, torn).unwrap();
            assert_eq!(sweep_temporary(&dir, later, &NO_FILES), 0);
            assert!(next_quit_clip(&dir, &mut false).is_some());
        }

        // A different, unmarked clip takes this old name during a sweep.
        let now = SystemTime::now();
        fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(now - TEMPORARY_KEPT * 2)
            .unwrap();
        let read = || {
            fs::remove_file(&path).unwrap();
            fs::write(&path, b"new clip").unwrap();
            Some(Vec::new())
        };
        let empty = Clipboard {
            number: &|| 1,
            files: &read,
        };
        assert_eq!(sweep_temporary(&dir, now, &empty), 0);
        assert_eq!(fs::read(path).unwrap(), b"new clip");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_receipt_belongs_to_one_file_and_an_unrelated_note_stays() {
        use std::fs;
        let (dir, path, record) = quit_fixture("identity");
        let claim = || next_quit_clip(&dir, &mut false);
        let old = dir.join("Offers").join("earlier.mp4");
        fs::rename(&path, &old).unwrap();
        fs::copy(&old, &path).unwrap();
        assert!(claim().is_none(), "new file of the same name");
        fs::remove_file(&path).unwrap();
        fs::rename(old, &path).unwrap();
        let expected = fs::read(&record).unwrap();
        for len in 0..expected.len() {
            fs::write(&record, &expected[..len]).unwrap();
            assert!(claim().is_none(), "accepted {len} bytes");
        }
        fs::write(&record, &expected).unwrap();
        assert!(claim().is_some());
        fs::write(&path, b"\0\0\0\x08ftyp").unwrap();
        assert!(claim().is_none(), "a file without a picture");
        fs::write(&record, b"an unrelated note").unwrap();
        let later = SystemTime::now() + TEMPORARY_KEPT * 2;
        assert_eq!(sweep_temporary(&dir, later, &NO_FILES), 1);
        assert_eq!(fs::read(&record).unwrap(), b"an unrelated note");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_late_quit_report_neither_copies_the_clip_nor_repeats_its_card() {
        let (dir, path, _) = quit_fixture("reported");
        let mut r = quiet_recorder();
        r.temporary = Some(dir.clone());
        r.asked = true;
        let mut state = finished(StopReason::User, false, false);
        let RecState::Finished { path: out, .. } = &mut state else {
            unreachable!()
        };
        *out = path;
        // The retry beats both the startup scan and the helper's answer.
        assert!(r.on_state(state.clone()).is_empty());
        assert!(r.asked);
        let _ = r.on_state(RecState::Finishing);
        assert!(r.on_state(state.clone()).is_empty());
        assert!(!r.active());
        next_quit_clip(&dir, &mut false)
            .unwrap()
            .record
            .offered(SystemTime::now())
            .unwrap();
        assert!(
            !r.on_state(finished(StopReason::User, false, false))
                .is_empty()
        );
        assert!(r.on_state(state).is_empty(), "A, B, A");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_quit_report_can_replace_finishing_or_beat_the_live_answer() {
        let (dir, path, _) = quit_fixture("reorder");
        let mut end = finished(StopReason::User, false, false);
        let RecState::Finished { path: out, .. } = &mut end else {
            unreachable!()
        };
        *out = path;
        for state in [
            RecState::Recording {
                elapsed_ms: 2200,
                mic: MicState::Off,
            },
            RecState::Paused {
                elapsed_ms: 9500,
                mic: MicState::Off,
            },
            RecState::Finishing,
        ] {
            let answer = || {
                Ok(VideoReply::State {
                    state: state.clone(),
                })
            };
            for report_first in [false, true] {
                let mut r = quiet_recorder();
                r.core_pipe.clear(); // supply the fresh answer below
                r.temporary = Some(dir.clone());
                r.asked = true;
                if report_first {
                    assert!(r.on_state(end.clone()).is_empty());
                }
                assert!(r.on_found(answer(), None).is_empty());
                if !report_first {
                    assert!(r.active());
                    assert!(r.on_state(end.clone()).is_empty());
                }
                assert!(!r.active(), "a stale live state would hold the card");
                if report_first {
                    // A fresh answer may confirm another recording.
                    assert!(r.may_record());
                    r.asked = true;
                    assert!(r.on_state(end.clone()).is_empty());
                    assert!(r.on_found(answer(), None).is_empty());
                    assert!(r.active());
                }
            }
        }
        let mut r = quiet_recorder();
        r.temporary = Some(dir.clone());
        r.taken = Some(dir.join("newer.mp4"));
        r.phase = Phase::Live(RecState::Finishing);
        assert!(r.on_state(end).is_empty());
        assert!(r.active());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_quit_receipt_is_checked_even_if_the_previous_helper_cannot_answer() {
        for answer in [
            Err(IpcError::NoServer),
            Err(IpcError::Truncated),
            Ok(VideoReply::State {
                state: RecState::Idle,
            }),
            Ok(VideoReply::State {
                state: RecState::Finishing,
            }),
        ] {
            let scan = QuitScan::new(PathBuf::new(), Box::new(|_| unreachable!()));
            // The scan's worker has just read its last entry.
            scan.state().running = true;
            let mut r = quiet_recorder();
            r.core_pipe.clear();
            r.quit_scan = Some(scan.clone());
            r.asked = true;
            assert!(r.on_found(answer, None).is_empty());
            assert!(std::mem::take(&mut scan.state().again));
            if r.active() {
                let _ = r.on_exit(r.serial, 1);
                assert!(scan.state().again, "the previous helper died during Quit");
            }
        }
    }

    #[test]
    fn a_quit_report_during_the_startup_scan_is_offered_once() {
        let (dir, path, _) = quit_fixture("late");
        let (tx, rx) = mpsc::channel();
        // The worker has just looked at the directory, before the helper
        // put the file there. It has not yet retired from the scan.
        let scan = QuitScan::new(
            dir.clone(),
            Box::new(move |(path, identity, shown)| {
                assert_eq!(
                    quit_clip_id(&std::fs::File::open(&path).unwrap()).unwrap(),
                    Some(identity)
                );
                tx.send(path).unwrap();
                shown.send(()).unwrap();
            }),
        );
        scan.state().running = true;
        let mut r = quiet_recorder();
        r.temporary = Some(dir.clone());
        r.quit_scan = Some(scan.clone());
        let mut state = finished(StopReason::User, false, false);
        let RecState::Finished { path: out, .. } = &mut state else {
            unreachable!()
        };
        *out = path.clone();
        assert!(r.on_state(state.clone()).is_empty());
        assert!(scan.state().again);
        scan.run();
        assert_eq!(rx.try_recv(), Ok(path));
        assert!(r.on_state(state).is_empty());
        assert!(scan.state().show.is_none());
        assert!(next_quit_clip(&dir, &mut false).is_none());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn only_a_recording_name_can_have_a_quit_receipt() {
        for (date, valid) in [
            ("2024-02-29", true),
            ("2026-02-29", false),
            ("2000-02-29", true),
            ("2100-02-29", false),
            ("2026-04-31", false),
            ("2026-13-01", false),
            ("2026-12-00", false),
        ] {
            for (time, good) in [
                ("235959", true),
                ("240000", false),
                ("106000", false),
                ("011160", false),
            ] {
                for (tail, numbered) in [
                    ("", true),
                    (" (2)", true),
                    (" (1000)", true),
                    (" (01)", false),
                    (" (0)", false),
                    (" (+2)", false),
                ] {
                    let name = format!("Screen Recording {date} {time}{tail}.mp4");
                    assert_eq!(
                        recording_name(Path::new(&name)),
                        valid && good && numbered,
                        "{name}"
                    );
                }
            }
        }
    }

    /// The start's clean-up of the temporary recordings folder removes a file over a day
    /// old and keeps a newer one, and a folder inside it with what is in that.
    #[test]
    fn the_temporary_folder_loses_only_files_over_a_day_old() {
        let dir = record_path("sweep");
        let _ = std::fs::remove_dir_all(&dir);
        let inner = dir.join("inner");
        assert!(std::fs::create_dir_all(&inner).is_ok());
        let now = SystemTime::now();
        let write = |path: &Path, age: Duration| {
            assert!(std::fs::write(path, b"clip").is_ok());
            let file = std::fs::File::options().write(true).open(path);
            assert!(file.and_then(|f| f.set_modified(now - age)).is_ok());
        };
        let (old, new, nested) = (
            dir.join("Screen Recording 1.mp4"),
            dir.join("Screen Recording 2.mp4"),
            inner.join("Screen Recording 3.mp4"),
        );
        write(&old, TEMPORARY_KEPT + Duration::from_secs(60));
        write(&new, TEMPORARY_KEPT - Duration::from_secs(60));
        write(&nested, TEMPORARY_KEPT * 2);
        assert_eq!(sweep_temporary(&dir, now, &NO_FILES), 1);
        assert!(!old.exists() && new.exists() && nested.exists());
        // No folder: nothing to do.
        assert_eq!(sweep_temporary(&dir.join("missing"), now, &NO_FILES), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_sweep_rechecks_a_trim_copy_after_reading_the_file_list() {
        use std::fs;
        let dir = record_path(&format!("sweep-reused-{}", std::process::id()));
        fs::create_dir_all(dir.parent().unwrap()).unwrap();
        fs::create_dir(&dir).unwrap();
        for name in [
            "Screen Recording 2026-12-30 131342 (trimmed).mp4",
            "pin.png",
        ] {
            let path = dir.join(name);
            let now = SystemTime::now();
            let old = fs::File::create_new(&path).unwrap();
            old.set_modified(now - TEMPORARY_KEPT * 2).unwrap();
            drop(old);
            let read = || {
                fs::remove_file(&path).unwrap();
                fs::write(&path, b"new file").unwrap();
                Some(Vec::new())
            };
            let clipboard = Clipboard {
                number: &|| 1,
                files: &read,
            };
            assert_eq!(sweep_temporary(&dir, now, &clipboard), 0);
            assert_eq!(fs::read(path).unwrap(), b"new file");
            assert_eq!(
                sweep_temporary(&dir, now + TEMPORARY_KEPT * 2, &NO_FILES),
                1
            );
        }
        fs::remove_dir(dir).unwrap();
    }

    /// A file over a day old that a program still has open stays, even one opened so that
    /// it could be deleted under it; once closed, the next sweep removes it. The sweep
    /// comes round several times a day.
    #[test]
    fn the_sweep_leaves_a_file_in_use() {
        let dir = record_path("sweep-in-use");
        let _ = std::fs::remove_dir_all(&dir);
        assert!(std::fs::create_dir_all(&dir).is_ok());
        let now = SystemTime::now();
        let path = dir.join("Screenshot 1.png");
        assert!(std::fs::write(&path, b"png").is_ok());
        let file = std::fs::File::options().write(true).open(&path);
        assert!(
            file.as_ref()
                .is_ok_and(|f| f.set_modified(now - TEMPORARY_KEPT * 2).is_ok())
        );
        // std opens with read, write and delete sharing: removing it would succeed.
        let reader = std::fs::File::open(&path);
        assert!(reader.is_ok());
        assert_eq!(sweep_temporary(&dir, now, &NO_FILES), 0);
        assert!(path.exists());
        drop((file, reader));
        assert_eq!(sweep_temporary(&dir, now, &NO_FILES), 1);
        assert!(!path.exists());
        assert!(SWEEP_EVERY * 4 <= TEMPORARY_KEPT);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A clip on the clipboard stays past its day, however its path is written there: the
    /// clipboard holds only the path. Nothing goes while the clipboard cannot be read, and one
    /// copied while the sweep runs stays too. Nobody asks it with no clip old enough to go.
    #[test]
    fn the_sweep_leaves_the_clip_the_clipboard_holds() {
        use std::cell::{Cell, OnceCell};
        let dir = record_path("sweep-copied");
        let _ = std::fs::remove_dir_all(&dir);
        assert!(std::fs::create_dir_all(&dir).is_ok());
        let now = SystemTime::now();
        let write = |name: &str, age: Duration| {
            let file = std::fs::File::create(dir.join(name));
            assert!(file.is_ok_and(|f| f.set_modified(now - age).is_ok()));
        };
        let left = || {
            let mut names: Vec<_> = std::fs::read_dir(&dir)
                .into_iter()
                .flatten()
                .flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect();
            names.sort();
            names
        };
        let (number, asked) = (Cell::new(9), Cell::new(0));
        let sweep = |number: &dyn Fn() -> u32, files: &dyn Fn() -> Option<Vec<PathBuf>>| {
            let files = || {
                asked.set(asked.get() + 1);
                files()
            };
            sweep_temporary(
                &dir,
                now,
                &Clipboard {
                    number,
                    files: &files,
                },
            )
        };
        let holds = |name: &str| Some(vec![PathBuf::from("C:/elsewhere/a.txt"), dir.join(name)]);

        write("new.mp4", Duration::ZERO);
        assert_eq!(sweep(&|| number.get(), &|| None), 0);
        assert_eq!(asked.get(), 0, "no clip old enough");

        let old = TEMPORARY_KEPT * 2;
        for name in ["a.mp4", "b.mp4", "c.mp4"] {
            write(name, old);
        }
        assert_eq!(sweep(&|| number.get(), &|| None), 0, "busy");
        assert_eq!(sweep(&|| 0, &|| holds("b.mp4")), 0, "no number");
        // The user copies b while the clipboard, which held a, is being read.
        assert_eq!(
            sweep(&|| number.get(), &|| {
                let before = number.replace(10);
                holds(if before == 9 { "a.mp4" } else { "B.MP4" })
            }),
            2
        );
        assert_eq!(left(), ["b.mp4", "new.mp4"]);
        // Another clip is copied as soon as the sweep has removed one.
        write("a.mp4", old);
        write("c.mp4", old);
        let gone = || left().len() < 4;
        let copied = OnceCell::new();
        assert_eq!(
            sweep(&|| if gone() { 11 } else { 10 }, &|| {
                let next = || copied.get_or_init(|| left()[0].clone());
                holds(if gone() { next() } else { "none" })
            }),
            2
        );
        assert_eq!(left(), [copied.get().map_or("", String::as_str), "new.mp4"]);
        asked.set(0);
        for name in ["a.mp4", "b.mp4", "c.mp4"] {
            write(name, old);
        }
        assert_eq!(sweep(&|| 11, &|| Some(Vec::new())), 3);
        assert_eq!(asked.get(), 1, "read once for all of them");
        assert_eq!(left(), ["new.mp4"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    // Recording jobs require a path without parent components.
    fn record_path(tag: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(2)
            .unwrap()
            .join("target")
            .join("tmp")
            .join(format!("record-{tag}"))
    }

    fn r(left: i32, top: i32, right: i32, bottom: i32) -> Rect {
        Rect {
            left,
            top,
            right,
            bottom,
        }
    }

    fn zone(zone: Rect) -> RecordSelection {
        RecordSelection::Zone {
            zone,
            monitors: vec![r(0, 0, 1920, 1080)],
        }
    }

    #[test]
    fn a_zone_on_no_monitor_or_too_small_is_refused() {
        let off = zone(r(2000, 0, 2400, 400));
        assert_eq!(target_for(&off), Err(RecordRefusal::ZoneTooSmall));
        // 49 wide is 48 once even; 47 high rounds down to 46, below the minimum height.
        let thin = zone(r(0, 0, 49, 47));
        assert_eq!(target_for(&thin), Err(RecordRefusal::ZoneTooSmall));
        let narrow = zone(r(0, 0, 47, 49));
        assert_eq!(target_for(&narrow), Err(RecordRefusal::ZoneTooSmall));
        let min_ok = zone(r(0, 0, 49, 49));
        assert!(target_for(&min_ok).is_ok());
    }

    /// The answer to Stop (`Finishing`) handled after the report
    /// `Finished` does not set the recording going again.
    #[test]
    fn an_answer_handled_after_a_newer_report_is_not_applied() {
        let mut r = quiet_recorder();
        r.phase = Phase::Live(RecState::Recording {
            elapsed_ms: 2000,
            mic: MicState::Off,
        });
        let _ = r.on_state(RecState::Discarded);
        let late = Ok(VideoReply::State {
            state: RecState::Finishing,
        });
        assert!(r.on_reply(0, None, false, late, None).is_empty());
        assert!(!r.active());
        // A Start's answer before any report: taken.
        r.phase = Phase::Starting;
        let first = Ok(VideoReply::State {
            state: RecState::Countdown { seconds_left: 3 },
        });
        let _ = r.on_reply(0, Some(r.recording_number), false, first, None);
        assert!(r.counting_down());
    }

    /// The facet-video.exe Core started only forwarded (its exit came
    /// first), and the helper that outlived an earlier Core refuses the Start. Core says so
    /// and is idle, not stuck "starting" behind the adoption that the answer brings.
    #[test]
    fn a_start_refused_by_a_helper_being_adopted_ends_the_recording() {
        let mut r = quiet_recorder();
        r.serial = 1;
        r.phase = Phase::Starting;
        assert!(r.on_exit(1, u32::from(HELPER_FORWARDED_EXIT)).is_empty());
        assert!(r.active());
        let refused = Ok(VideoReply::Refused {
            reason: ALREADY_RUNNING.into(),
        });
        // The answering helper: this test's own process stands in for it.
        let shown = r.on_reply(
            1,
            Some(r.recording_number),
            false,
            refused,
            Some(std::process::id()),
        );
        assert_eq!(
            shown,
            [Ending::Message {
                title: STOPPED_TITLE,
                line: FAILED,
            }]
        );
        assert!(!r.active());
    }

    #[test]
    fn an_old_helper_rejecting_start_does_not_say_a_recording_stopped() {
        // The helper sent no Report. Old readers then either reject
        // the reserved name explicitly or cannot read the new fields.
        for (reply, title, line) in [
            (
                Ok(VideoReply::Refused {
                    reason: "The recording's file exists already".into(),
                }),
                START_REFUSED_TITLE,
                START_REFUSED,
            ),
            (
                Err(IpcError::Truncated),
                START_UNCERTAIN_TITLE,
                START_UNCERTAIN,
            ),
        ] {
            let mut r = quiet_recorder();
            r.asked = true;
            assert!(r.on_found(Err(IpcError::Truncated), None).is_empty());
            r.phase = Phase::Starting;
            r.recording_number = 72;
            assert!(
                r.on_reply(r.serial, Some(71), false, Err(IpcError::Truncated), None)
                    .is_empty()
            );
            assert!(r.active());
            let shown = r.on_reply(r.serial, Some(72), false, reply, None);
            assert_eq!(shown, [Ending::Message { title, line }]);
            assert_ne!(title, STOPPED_TITLE);
            assert!(!r.active());
            // If that helper was already recording, a lock or Quit must
            // still reach it.
            assert!(r.may_record());
        }
        let mut r = quiet_recorder();
        r.phase = Phase::Starting;
        let _ = r.on_state(RecState::Recording {
            elapsed_ms: 1000,
            mic: MicState::Off,
        });
        assert!(
            r.on_reply(
                r.serial,
                Some(r.recording_number),
                false,
                Err(IpcError::Truncated),
                None
            )
            .is_empty()
        );
        assert!(r.active());
    }

    #[test]
    fn a_selection_reply_does_not_orphan_start_when_the_launch_forwards() {
        for hint_first in [true, false] {
            for answer in [
                Ok(VideoReply::Refused {
                    reason: ALREADY_RUNNING.into(),
                }),
                Err(IpcError::Timeout),
                Ok(VideoReply::State {
                    state: RecState::Countdown { seconds_left: 3 },
                }),
            ] {
                let mut r = quiet_recorder();
                let (_live, exit) = mpsc::channel();
                r.child = Some(VideoChild::simulated(exit));
                r.adopt_wanted = false;
                r.serial = 1;
                r.phase = Phase::Starting;
                // Expect and Start went out together. Expect identifies the helper
                // already running, here the test process, before Start answers.
                let pid = Some(std::process::id());
                let hint = |r: &mut Recorder| {
                    assert!(
                        r.on_reply(1, None, false, Ok(VideoReply::Ok), pid)
                            .is_empty()
                    );
                };
                if hint_first {
                    hint(&mut r);
                }
                assert!(r.on_exit(1, u32::from(HELPER_FORWARDED_EXIT)).is_empty());
                if !hint_first {
                    hint(&mut r);
                }
                assert!(r.child.is_some());
                let accepted = matches!(answer, Ok(VideoReply::State { .. }));
                let shown = r.on_reply(1, Some(r.recording_number), false, answer, pid);
                if accepted {
                    assert!(shown.is_empty() && r.counting_down());
                } else {
                    assert_eq!(
                        shown,
                        [Ending::Message {
                            title: STOPPED_TITLE,
                            line: FAILED,
                        }]
                    );
                    assert!(!r.active());
                }
            }
        }
    }

    /// On Windows without its media features, facet-video.exe cannot load
    /// Media Foundation (its exit at start) or Media Foundation is not there (its report):
    /// either way Core says so in Facet's own words, not the generic message.
    #[test]
    fn windows_without_media_features_gets_its_own_message() {
        let no_media = [Ending::Message {
            title: NO_MEDIA_TITLE,
            line: NO_MEDIA,
        }];
        let mut r = quiet_recorder();
        r.serial = 1;
        r.phase = Phase::Starting;
        assert_eq!(r.on_exit(1, DLL_NOT_FOUND_EXIT), no_media);
        assert!(!r.active());
        r.phase = Phase::Starting;
        let failed = RecState::Failed {
            reason: StopReason::NoMediaFeatures,
        };
        assert_eq!(r.on_state(failed), no_media);
        assert!(!r.active());
    }

    /// A quit right after the start, before the answer whether a helper records: none
    /// runs, so Core doesn't wait for one to appear.
    #[test]
    fn a_quit_while_core_still_asks_waits_for_no_helper() {
        let mut r = quiet_recorder();
        r.asked = true;
        let started = Instant::now();
        r.finish_for_quit();
        assert!(started.elapsed() < Duration::from_secs(1), "waited");
        assert!(!r.may_record());
    }

    /// A Core that starts takes over the recording a helper is making for an earlier Core,
    /// unless something newer came before the answer; a helper too old to answer is told to
    /// stop at a lock all the same, until it is known to be done.
    #[test]
    fn a_new_core_takes_over_the_recording_under_way() {
        let recording = || {
            Ok(VideoReply::State {
                state: RecState::Recording {
                    elapsed_ms: 60_000,
                    mic: MicState::On,
                },
            })
        };
        // This test's own process stands in for the helper.
        let pid = Some(std::process::id());
        let asked = || {
            let mut r = quiet_recorder();
            r.asked = true;
            r
        };
        let mut r = asked();
        assert!(r.on_found(recording(), pid).is_empty());
        assert!(r.active() && r.child.is_some(), "taken over and watched");

        // Its end was reported before the answer was handled.
        let mut r = asked();
        let _ = r.on_state(RecState::Discarded);
        let _ = r.on_found(recording(), pid);
        assert!(!r.may_record());

        // No helper, or one with only a clip window open.
        let mut r = asked();
        let _ = r.on_found(Err(IpcError::NoServer), None);
        assert!(!r.may_record());
        let mut r = asked();
        let idle = Ok(VideoReply::State {
            state: RecState::Idle,
        });
        let _ = r.on_found(idle, pid);
        assert!(!r.may_record());

        // A helper from before the request closes the connection without an answer.
        let mut r = asked();
        let _ = r.on_found(Err(IpcError::Truncated), pid);
        assert!(r.may_record() && !r.active());
        let _ = r.on_state(finished(StopReason::User, false, false));
        assert!(!r.may_record());

        // The helper's own report came first: it is watched all the same.
        let mut r = asked();
        let _ = r.on_state(RecState::Paused {
            elapsed_ms: 60_000,
            mic: MicState::On,
        });
        assert!(r.on_found(recording(), pid).is_empty());
        assert!(r.child.is_some(), "its end is heard");
        assert!(
            matches!(r.phase, Phase::Live(RecState::Paused { .. })),
            "the newer state stays"
        );

        // It ended right after its answer: nobody records.
        let mut r = asked();
        let _ = r.on_found(recording(), Some(u32::MAX));
        assert!(!r.may_record());

        // It could not say, and by the time it is told to stop it is gone.
        let mut r = asked();
        let _ = r.on_found(Err(IpcError::Truncated), None);
        assert!(r.may_record());
        let _ = r.on_reply(r.serial, None, false, Err(IpcError::NoServer), None);
        assert!(!r.may_record());
    }

    #[test]
    fn a_discarded_prepare_cannot_take_the_next_recordings_name() {
        let dir = record_path(&format!("discard-{}", std::process::id()));
        let mut r = quiet_recorder();
        let mut at = LocalTime {
            year: 2026,
            month: 12,
            day: 29,
            hour: 10,
            minute: 5,
            second: 6,
        };
        // A prepare thread can still be about to open the file after the
        // countdown goes away and Core releases its empty reservation.
        for suffix in ["", " (2)", " (3)"] {
            let path = r.clip_names.take(&dir, at);
            assert_eq!(
                path,
                dir.join(format!("Screen Recording 2026-12-29 100506{suffix}.mp4"))
            );
            assert!(path.exists());
            r.taken = Some(path.clone());
            r.phase = Phase::Starting;
            let _ = r.on_state(RecState::Discarded);
            assert!(!path.exists());
        }
        at.second += 1;
        let fresh = r.clip_names.take(&dir, at);
        assert_eq!(fresh, dir.join(file_name(Kind::Recording, at, "mp4")));
        std::fs::remove_file(fresh).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn a_discarded_prepare_keeps_its_name_when_the_clock_goes_back() {
        let dir = record_path(&format!("clock-{}", std::process::id()));
        let mut r = quiet_recorder();
        let at = LocalTime {
            year: 2026,
            month: 12,
            day: 30,
            hour: 10,
            minute: 5,
            second: 6,
        };
        let first = r.clip_names.take(&dir, at);
        r.clip_names.release(first.clone());
        let later = r.clip_names.take(&dir, LocalTime { second: 7, ..at });
        r.clip_names.release(later);
        // A forwarding launch left the same prepare worker running.
        assert!(r.on_exit(0, u32::from(HELPER_FORWARDED_EXIT)).is_empty());
        let again = r.clip_names.take(&dir, at);
        r.clip_names.release(again.clone());
        // Once the worker's process really ended, the plain name is free again.
        assert!(r.on_exit(0, 0).is_empty());
        let free = r.clip_names.take(&dir, at);
        std::fs::remove_file(&free).unwrap();
        std::fs::remove_dir(dir).unwrap();
        assert_ne!(again, first);
        assert_eq!(free, first);
    }

    #[test]
    fn a_second_spelling_of_the_recordings_folder_keeps_pending_names() {
        let dir = record_path(&format!("alias-{}", std::process::id()));
        let mut names = ClipNames::default();
        let at = LocalTime {
            year: 2026,
            month: 12,
            day: 30,
            hour: 11,
            minute: 49,
            second: 0,
        };
        let first = names.take(&dir, at);
        names.release(first.clone());
        let alias = std::fs::canonicalize(&dir).unwrap();
        let same_folder = names.take(&alias, at);
        let other_folder = names.take(&dir.join("other"), at);
        std::fs::remove_file(&same_folder).unwrap();
        std::fs::remove_file(&other_folder).unwrap();
        std::fs::remove_dir(dir.join("other")).unwrap();
        std::fs::remove_dir(dir).unwrap();
        assert_ne!(same_folder.file_name(), first.file_name());
        assert_eq!(other_folder.file_name(), first.file_name());
    }

    /// The same path may be free again after the user moves the previous recording.
    #[test]
    fn a_reused_clip_name_gets_its_own_completion() {
        let mut r = quiet_recorder();
        let report = |id: &str| RecState::Finished {
            job_id: Some(id.to_owned()),
            path: "clip.mp4".into(),
            duration_ms: 4000,
            stopped: StopReason::User,
            without_sound: false,
            thumbnail: None,
            opened: false,
        };
        for id in ["session-clip-id-1", "session-clip-id-2"] {
            r.phase = Phase::Starting;
            r.taken = Some("clip.mp4".into());
            r.thumbnail = Some(format!("{id}.png").into());
            if id == "session-clip-id-2" {
                assert!(r.on_state(report("session-clip-id-1")).is_empty());
                assert!(r.active());
            }
            assert!(!r.on_state(report(id)).is_empty());
            assert!(!r.active());
            assert!(r.on_state(report(id)).is_empty());
        }
    }

    /// The helper tells of a clip once more (its first report was not answered in time):
    /// nothing shows again, and a recording begun since goes on.
    #[test]
    fn a_clip_told_of_twice_counts_once() {
        let mut r = quiet_recorder();
        assert!(
            !r.on_state(finished(StopReason::User, false, false))
                .is_empty()
        );
        let _ = r.on_state(RecState::Countdown { seconds_left: 3 });
        assert!(
            r.on_state(finished(StopReason::User, false, false))
                .is_empty()
        );
        assert!(r.active());
    }

    /// Core started again during a recording made with auto-save off: the clip lies in the
    /// temporary folder, so it goes on the clipboard, as its notice says.
    #[test]
    fn a_new_core_knows_a_temporary_clip() {
        let data = record_path("restart-temp").join("data");
        let clip = snip_ipc::temporary_recordings_folder(&data).join("clip.mp4");
        let mut r = Recorder::new(
            Box::new(|_| Err(snip_win::WinError::new("none", 1))),
            "pipe".into(),
            crate::video_helper::folder_args(&data, Path::new("settings.toml")),
            Arc::new(|_| {}),
        );
        let _ = r.on_state(RecState::Finishing);
        let shown = r.on_state(RecState::Finished {
            job_id: None,
            path: clip.clone(),
            duration_ms: 4000,
            stopped: StopReason::User,
            without_sound: false,
            thumbnail: None,
            opened: false,
        });
        assert!(shown.contains(&Ending::Copy {
            path: clip,
            temporary: true,
        }));
    }

    fn quiet_recorder() -> Recorder {
        Recorder::new(
            Box::new(|_| Err(snip_win::WinError::new("none", 1))),
            "pipe".into(),
            Vec::new(),
            Arc::new(|_| {}),
        )
    }

    #[test]
    fn update_waits_for_discovery_and_the_review_or_export_to_end() {
        let mut r = quiet_recorder();
        r.core_pipe.clear(); // no real pipe; supply the retry's answer below
        r.asked = true;
        assert!(r.blocks_update(|| true));
        r.on_found(Err(IpcError::Truncated), None);
        assert!(r.blocks_update(|| true));
        r.asked = true;
        r.on_found(
            Ok(VideoReply::State {
                state: RecState::Idle,
            }),
            None,
        );
        assert!(!r.may_record());
        assert!(r.blocks_update(|| false));
        assert!(!r.blocks_update(|| true));
    }

    fn finished(stopped: StopReason, without_sound: bool, opened: bool) -> RecState {
        RecState::Finished {
            job_id: None,
            path: PathBuf::from("clip.mp4"),
            duration_ms: 4000,
            stopped,
            without_sound,
            thumbnail: None,
            opened,
        }
    }

    /// A clip the helper opened for review shows no notice, only missing sound as a
    /// message; one it did not open (a recording that stopped by itself, a job that did not
    /// ask, a window that could not open) shows its notice at once.
    #[test]
    fn a_clip_opened_for_review_shows_no_notice() {
        // Each is a recording of its own.
        assert_eq!(
            quiet_recorder().on_state(finished(StopReason::User, false, true)),
            []
        );
        assert_eq!(
            quiet_recorder().on_state(finished(StopReason::User, true, true)),
            [Ending::Message {
                title: WITHOUT_SOUND_TITLE,
                line: WITHOUT_SOUND,
            }]
        );
        let notice = |warning| {
            [Ending::Saved {
                path: PathBuf::from("clip.mp4"),
                thumbnail: None,
                warning,
                quiet_game: false,
            }]
        };
        assert_eq!(
            quiet_recorder().on_state(finished(StopReason::User, false, false)),
            notice(None)
        );
        assert_eq!(
            quiet_recorder().on_state(finished(StopReason::DiskFull, false, false)),
            notice(Some(ClipWarning::new(STOPPED_TITLE, DISK_FULL)))
        );
    }

    /// With auto-save off and `after_stop = "review"`, opening the clip window must not
    /// automatically copy the temporary clip to the clipboard (the user can click Copy in
    /// the clip viewer); missing sound still reports an audio warning without claiming a
    /// copy or save.
    #[test]
    fn a_clip_opened_for_review_with_auto_save_off_is_not_auto_copied() {
        let mut a = Ahead::new("review-no-copy");
        let dir = record_path("review-no-copy");
        let _ = std::fs::remove_dir_all(&dir);
        let mut settings = Settings::default();
        settings.recording.auto_save = false;
        a.start_zone(&settings, &dir.join("data"));
        let VideoRequest::Start { job } = a.next_request() else {
            panic!("no job sent");
        };
        let clip_path = job.out_path.clone();
        assert_eq!(
            a.recorder.on_state(RecState::Finished {
                job_id: None,
                path: clip_path.clone(),
                duration_ms: 4000,
                stopped: StopReason::User,
                without_sound: false,
                thumbnail: None,
                opened: true,
            }),
            []
        );
        // Another recording, as far as this report goes.
        a.recorder.told = None;
        // Without sound, warn about audio without claiming the clip was copied or saved.
        assert_eq!(
            a.recorder.on_state(RecState::Finished {
                job_id: None,
                path: clip_path,
                duration_ms: 4000,
                stopped: StopReason::User,
                without_sound: true,
                thumbnail: None,
                opened: true,
            }),
            [Ending::Message {
                title: AUDIO_FAILED_TITLE,
                line: WITHOUT_SOUND,
            }]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The name Core takes with an empty file is one the helper records to (its own check),
    /// and it is given back however the recording ends without a clip; a file that holds
    /// something stays, and is one the helper refuses.
    #[test]
    fn the_name_taken_for_a_recording_is_accepted_and_given_back_without_a_clip() {
        let dir = record_path("name-taken");
        let _ = std::fs::remove_dir_all(&dir);
        let mut settings = Settings::default();
        settings.recording.auto_save = false;
        let refused = || {
            Ok(VideoReply::Refused {
                reason: ALREADY_RUNNING.into(),
            })
        };
        type End = Box<dyn Fn(&mut Recorder)>;
        let ends: [(&str, End); 6] = [
            (
                "discarded",
                Box::new(|r| drop(r.on_state(RecState::Discarded))),
            ),
            (
                "too short",
                Box::new(|r| drop(r.on_state(RecState::TooShort))),
            ),
            (
                "failed",
                Box::new(|r| {
                    drop(r.on_state(RecState::Failed {
                        reason: StopReason::EncoderFailed,
                    }));
                }),
            ),
            (
                "refused",
                Box::new(move |r| {
                    let child = r.serial;
                    drop(r.on_reply(child, Some(r.recording_number), false, refused(), None));
                }),
            ),
            (
                "helper crashed",
                Box::new(|r| {
                    r.unreported = None;
                    let child = r.serial;
                    drop(r.on_exit(child, 0xc000_0005));
                }),
            ),
            ("Facet quits", Box::new(Recorder::finish_for_quit)),
        ];
        for (what, end) in &ends {
            for written in [false, true] {
                let mut a = Ahead::new("name-taken");
                a.start_zone(&settings, &dir.join("data"));
                let VideoRequest::Start { job } = a.next_request() else {
                    panic!("no job sent");
                };
                assert!(job.out_path.exists(), "{what}: the name is taken");
                assert!(
                    snip_ipc::clip_name_is_free(&job.out_path),
                    "{what}: the helper records to it"
                );
                if written {
                    std::fs::write(&job.out_path, b"a clip").unwrap();
                    assert!(!snip_ipc::clip_name_is_free(&job.out_path));
                }
                end(&mut a.recorder);
                assert!(!a.recorder.active(), "{what}");
                assert_eq!(job.out_path.exists(), written, "{what}");
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A Core that ended while its recording had no picture yet leaves an empty file: the next
    /// one removes it once no helper records, and only that file. One with something in it, or
    /// another empty one in its place, stays.
    #[test]
    fn the_next_core_removes_the_empty_file_of_an_unfinished_recording() {
        use std::os::windows::fs::FileTimesExt;
        let dir = record_path("left-empty");
        let _ = std::fs::remove_dir_all(&dir);
        let data = dir.join("data");
        let mut settings = Settings::default();
        settings.recording.auto_save = false;
        let left = || {
            let mut a = Ahead::new("left-empty");
            a.start_zone(&settings, &data);
            let VideoRequest::Start { job } = a.next_request() else {
                panic!("no job sent");
            };
            assert!(job.out_path.exists() && data.join(CLIP_NOTE).exists());
            job.out_path
        };
        let next = || {
            let folders = vec![
                snip_ipc::HELPER_DATA_ARG.to_owned(),
                data.to_str().unwrap().to_owned(),
            ];
            let launcher = Box::new(|_: &[&str]| Err(snip_win::WinError::new("none", 1)));
            let mut r = Recorder::new(launcher, "pipe".into(), folders, Arc::new(|_| {}));
            r.asked = true;
            r
        };
        let state = |state| Ok(VideoReply::State { state });

        let clip = left();
        let _ = next().on_found(Err(IpcError::NoServer), None);
        assert!(!clip.exists(), "no helper: the empty file goes");
        assert!(!data.join(CLIP_NOTE).exists());
        let clip = left();
        let _ = next().on_found(state(RecState::Idle), None);
        assert!(!clip.exists(), "a helper that records nothing");

        // A helper that still records, or can't say, keeps it.
        let clip = left();
        let _ = next().on_found(Err(IpcError::Truncated), None);
        let mut r = next();
        let _ = r.on_found(state(RecState::Finishing), None);
        assert!(clip.exists() && data.join(CLIP_NOTE).exists());
        let _ = r.on_state(RecState::Discarded);
        assert!(!clip.exists(), "until that recording ends without a clip");

        // A clip reported is never touched, whatever is in its file.
        let clip = left();
        let mut r = next();
        let _ = r.on_found(state(RecState::Finishing), None);
        let mut report = finished(StopReason::User, false, false);
        if let RecState::Finished { path, .. } = &mut report {
            path.clone_from(&clip);
        }
        let _ = r.on_state(report);
        assert!(clip.exists() && !data.join(CLIP_NOTE).exists());

        let clip = left();
        std::fs::write(&clip, b"a clip").unwrap();
        let _ = next().on_found(Err(IpcError::NoServer), None);
        assert!(clip.exists(), "something was recorded");
        assert!(!data.join(CLIP_NOTE).exists());

        let clip = left();
        let other = std::fs::File::options().write(true).open(&clip).unwrap();
        let times = std::fs::FileTimes::new().set_created(SystemTime::UNIX_EPOCH);
        other.set_times(times).unwrap();
        drop(other);
        let _ = next().on_found(Err(IpcError::NoServer), None);
        assert!(clip.exists(), "not the file Core made");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A recorder whose launcher counts its starts and hands out stand-in helpers, its events
    /// on a channel, and a stand-in helper's pipe that passes on each request it gets.
    struct Ahead {
        recorder: Recorder,
        starts: Arc<std::sync::Mutex<u32>>,
        events: mpsc::Receiver<VideoEvent>,
        requests: mpsc::Receiver<VideoRequest>,
        _exits: Arc<std::sync::Mutex<Vec<mpsc::Sender<u32>>>>,
        _server: snip_ipc::Server,
    }

    /// Only the simulated helper sees the job. No desktop or audio capture.
    pub(crate) fn next_job_audio(settings: &Settings, data: &Path) -> (bool, bool) {
        let mut a = Ahead::new("settings-audio");
        let mut settings = settings.clone();
        settings.recording.auto_save = false;
        a.start_zone(&settings, data);
        let VideoRequest::Start { job } = a.next_request() else {
            panic!("no job sent");
        };
        let _ = a.recorder.on_state(RecState::Discarded);
        (job.microphone, job.system_sound)
    }

    impl Ahead {
        fn new(test: &str) -> Ahead {
            let core_pipe = format!(r"\\.\pipe\snip-core-unit-{}-{test}", std::process::id());
            let (req_tx, requests) = mpsc::channel();
            let req_tx = std::sync::Mutex::new(req_tx);
            let server = snip_ipc::Server::listen_as::<snip_ipc::VideoProtocol>(
                &snip_ipc::video_pipe_name(&core_pipe),
                move |r| {
                    let _ = req_tx.lock().unwrap().send(r);
                    VideoReply::Ok
                },
            )
            .unwrap();
            let starts = Arc::new(std::sync::Mutex::new(0));
            let exits = Arc::new(std::sync::Mutex::new(Vec::new()));
            let (counted, kept) = (Arc::clone(&starts), Arc::clone(&exits));
            let (ev_tx, events) = mpsc::channel();
            let ev_tx = std::sync::Mutex::new(ev_tx);
            let recorder = Recorder::new(
                Box::new(move |_| {
                    *counted.lock().unwrap() += 1;
                    let (tx, rx) = mpsc::channel();
                    kept.lock().unwrap().push(tx);
                    Ok(VideoChild::simulated(rx))
                }),
                core_pipe,
                Vec::new(),
                Arc::new(move |e| {
                    let _ = ev_tx.lock().unwrap().send(e);
                }),
            );
            Ahead {
                recorder,
                starts,
                events,
                requests,
                _exits: exits,
                _server: server,
            }
        }

        #[track_caller]
        fn start_zone(&mut self, settings: &Settings, data: &Path) {
            let selection = zone(r(0, 0, 400, 300));
            assert_eq!(
                self.recorder
                    .start(settings, data, "s", selection, RecordOptions::default()),
                Ok(())
            );
        }

        fn starts(&self) -> u32 {
            *self.starts.lock().unwrap()
        }

        /// Hands the next launch's result to the recorder, as Core's UI thread does.
        fn take_launch(&mut self) {
            let wait = Duration::from_secs(5);
            loop {
                match self.events.recv_timeout(wait) {
                    Ok(VideoEvent::Launched { child, result }) => {
                        assert!(self.recorder.on_launched(child, result).is_empty());
                        return;
                    }
                    Ok(_) => {}
                    Err(e) => panic!("no launch: {e}"),
                }
            }
        }

        /// Both launch paths take a serial before starting any work.
        #[track_caller]
        fn no_launch_since(&self, serial: u64) {
            assert_eq!(self.recorder.serial, serial);
            assert!(self.recorder.launching.is_none());
            assert!(
                !self
                    .events
                    .try_iter()
                    .any(|e| matches!(e, VideoEvent::Launched { .. }))
            );
        }

        /// The sender handles one request at a time. Once this Report has a
        /// reply, any earlier requests have reached the stand-in first.
        #[track_caller]
        fn no_request(&self) {
            let (sent, reply) = mpsc::channel();
            send_to_helper(
                &self.recorder.core_pipe,
                VideoRequest::Report,
                move |r, _| {
                    let _ = sent.send(r);
                },
            );
            let answer = reply
                .recv_timeout(Duration::from_secs(5))
                .expect("no reply to Report");
            assert_eq!(answer.expect("sending Report"), VideoReply::Ok);
            assert_eq!(
                self.requests.try_iter().collect::<Vec<_>>(),
                [VideoRequest::Report]
            );
        }

        /// The next request the stand-in helper got.
        fn next_request(&self) -> VideoRequest {
            self.requests
                .recv_timeout(Duration::from_secs(5))
                .expect("no request reached the helper")
        }

        /// Hold the one sender in an earlier reply until the test has delivered the exit.
        fn hold_sender(&self) -> mpsc::Sender<()> {
            let (release, wait) = mpsc::channel();
            let (sent, reply) = mpsc::channel();
            send_to_helper(
                &self.recorder.core_pipe,
                VideoRequest::Report,
                move |r, _| {
                    sent.send(r).unwrap();
                    wait.recv_timeout(Duration::from_secs(5)).unwrap();
                },
            );
            assert_eq!(
                reply.recv_timeout(Duration::from_secs(5)).unwrap(),
                Ok(VideoReply::Ok)
            );
            assert_eq!(self.next_request(), VideoRequest::Report);
            release
        }
    }

    #[test]
    fn a_start_still_in_the_queue_reaches_the_surviving_helper_once() {
        for (case, exit, launches) in [
            ("retry", 0, 2),
            ("forward", u32::from(HELPER_FORWARDED_EXIT), 1),
        ] {
            let mut a = Ahead::new(case);
            let release = a.hold_sender();
            let job = RecordJob {
                target: target_for(&zone(r(0, 0, 400, 300))).unwrap(),
                fps: 60,
                system_sound: true,
                microphone: false,
                pointer: true,
                countdown: true,
                out_path: "clip.mp4".into(),
                thumbnail_path: "clip.png".into(),
                review: true,
                from_start_bar: false,
                bar_reveal_delay_ms: 0,
                quiet_game: false,
            };
            let rec = &mut a.recorder;
            rec.launch(&["record"]).unwrap();
            rec.phase = Phase::Starting;
            rec.unreported = Some(job.clone());
            rec.send(VideoRequest::Start { job: job.clone() });
            assert!(rec.on_exit(rec.serial, exit).is_empty());
            release.send(()).unwrap();
            assert_eq!(a.starts(), launches);
            assert_eq!(a.next_request(), VideoRequest::Start { job });
            a.no_request();
        }
    }

    #[test]
    fn queued_commands_do_not_reach_a_replacement_after_the_helper_exits() {
        let mut a = Ahead::new("retire");
        let release = a.hold_sender();
        let rec = &mut a.recorder;
        rec.launch(&["record"]).unwrap();
        rec.ahead_tried = true;
        rec.ahead_with_clip = true;
        rec.sync_ahead(false, false, false);
        rec.send(VideoRequest::Discard);
        rec.send(VideoRequest::Finish);
        assert!(rec.on_exit(rec.serial, 0).is_empty());
        rec.launch(&["record"]).unwrap();
        release.send(()).unwrap();
        a.no_request();
    }

    /// The overlay's Record side starts one helper ahead, however often the sides are
    /// switched, and Start sends the job to it without starting another.
    #[test]
    fn the_record_side_starts_one_helper_ahead_and_start_uses_it() {
        let mut a = Ahead::new("ahead-start");
        a.recorder.sync_ahead(true, false, true);
        a.recorder.sync_ahead(true, true, true);
        a.take_launch();
        let serial = a.recorder.serial;
        a.recorder.sync_ahead(true, false, true);
        a.recorder.sync_ahead(true, true, true);
        a.no_launch_since(serial);
        assert_eq!(a.starts(), 1);

        let dir = record_path("ahead");
        let _ = std::fs::remove_dir_all(&dir);
        let mut settings = Settings::default();
        settings.recording.folder = dir.join("videos").to_string_lossy().into_owned();
        a.start_zone(&settings, &dir.join("data"));
        assert!(matches!(a.next_request(), VideoRequest::Start { .. }));
        assert_eq!(a.starts(), 1);
        // Closing the overlay after Start leaves the recording's helper alone.
        a.recorder.sync_ahead(false, false, true);
        a.no_request();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The helper started ahead is told each settled selection once (so it makes its
    /// encoder for that size before Start), nothing before it runs, and nothing after Start.
    #[test]
    fn the_helper_started_ahead_is_told_each_selection_once_until_start() {
        let mut a = Ahead::new("ahead-expect");
        let first = zone(r(0, 0, 2565, 1557));
        // No helper yet: nothing to tell.
        a.recorder.expect(Some(&first), 60);
        a.recorder.sync_ahead(true, true, true);
        a.take_launch();
        a.recorder.expect(None, 60);
        a.recorder.expect(Some(&first), 60);
        a.recorder.expect(Some(&first), 60);
        let told = |r: VideoRequest| match r {
            VideoRequest::Expect { target, fps } => (target, fps),
            other => panic!("not an Expect: {other:?}"),
        };
        let (target, fps) = told(a.next_request());
        assert_eq!(fps, 60);
        assert_eq!(target, target_for(&first).unwrap());
        // A zone too small to record is not told.
        a.recorder.expect(Some(&zone(r(0, 0, 10, 10))), 60);
        let second = zone(r(0, 0, 1214, 1064));
        a.recorder.expect(Some(&second), 60);
        assert_eq!(told(a.next_request()).0, target_for(&second).unwrap());

        let dir = record_path("ahead-expect");
        let _ = std::fs::remove_dir_all(&dir);
        let mut settings = Settings::default();
        settings.recording.folder = dir.join("videos").to_string_lossy().into_owned();
        a.start_zone(&settings, &dir.join("data"));
        assert!(matches!(a.next_request(), VideoRequest::Start { .. }));
        a.recorder.expect(Some(&first), 60);
        a.no_request();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_delayed_start_reply_does_not_change_the_next_job_on_the_same_helper() {
        let dir = record_path("delayed-start-reply");
        let _ = std::fs::remove_dir_all(&dir);
        let mut settings = Settings::default();
        settings.recording.auto_save = false;
        let mut a = Ahead::new("delayed-start-reply");
        for old in [
            Ok(VideoReply::State {
                state: RecState::Countdown { seconds_left: 2 },
            }),
            Err(IpcError::Timeout),
            Ok(VideoReply::Refused {
                reason: ALREADY_RUNNING.into(),
            }),
        ] {
            a.start_zone(&settings, &dir);
            assert!(matches!(a.next_request(), VideoRequest::Start { .. }));
            let VideoEvent::Reply {
                child, start, clip, ..
            } = a.events.recv_timeout(Duration::from_secs(5)).unwrap()
            else {
                panic!("expected the first job's reply");
            };
            // Reports arrive on another channel. Core has heard the end
            // and started another job before processing that reply.
            assert!(a.recorder.on_state(RecState::Discarded).is_empty());
            a.start_zone(&settings, &dir);
            let VideoRequest::Start { job } = a.next_request() else {
                panic!("expected a second job");
            };
            assert_eq!(a.recorder.serial, child);
            let shown = a.recorder.on_reply(child, start, clip, old, None);
            assert!(shown.is_empty());
            assert_eq!(a.recorder.phase, Phase::Starting);
            assert_eq!(a.recorder.unreported.as_ref(), Some(&job));
            assert!(job.out_path.exists());
            // A reply to this job still takes effect.
            let VideoEvent::Reply {
                child, start, clip, ..
            } = a.events.recv_timeout(Duration::from_secs(5)).unwrap()
            else {
                panic!("expected the second job's reply");
            };
            let state = RecState::Countdown { seconds_left: 2 };
            let fresh = Ok(VideoReply::State {
                state: state.clone(),
            });
            assert!(
                a.recorder
                    .on_reply(child, start, clip, fresh, None)
                    .is_empty()
            );
            assert_eq!(a.recorder.phase, Phase::Live(state));
            assert!(a.recorder.unreported.is_none());
            assert!(a.recorder.on_state(RecState::Discarded).is_empty());
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn closing_before_the_speculative_launch_cancels_the_wait() {
        for adopt_wanted in [true, false] {
            let mut r = quiet_recorder();
            r.adopt_wanted = adopt_wanted;
            r.launch_ahead(Duration::from_secs(60));
            assert!(r.blocks_update(|| true));
            r.sync_ahead(false, false, true);
            assert!(!r.blocks_update(|| true));
            assert!(r.launching.is_none());
            assert_eq!(r.adopt_wanted, adopt_wanted);
        }
    }

    #[test]
    fn closing_during_launch_keeps_the_helper_until_its_reply() {
        let mut a = Ahead::new("ahead-started");
        a.recorder.launch_ahead(Duration::ZERO);
        let event = a.events.recv_timeout(Duration::from_secs(5)).unwrap();
        let VideoEvent::Launched { child, result } = event else {
            panic!("expected the launch result");
        };
        a.recorder.sync_ahead(false, false, true);
        assert!(a.recorder.blocks_update(|| true));
        assert!(a.recorder.on_launched(child, result).is_empty());
        a.recorder.sync_ahead(false, false, true);
        assert_eq!(a.next_request(), VideoRequest::Finish);
        assert_eq!(a.starts(), 1);
    }

    #[test]
    fn start_wakes_the_pending_launch_and_claims_its_helper() {
        let mut a = Ahead::new("ahead-wake");
        // Longer than the harness timeout, so only a wake can start this helper.
        a.recorder.launch_ahead(Duration::from_secs(60));
        let data = Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(2)
            .unwrap()
            .join("target/tmp/record-ahead-wake");
        let mut settings = Settings::default();
        settings.recording.folder = data.join("videos").to_string_lossy().into_owned();
        a.start_zone(&settings, &data);
        a.take_launch();
        assert_eq!(a.starts(), 1);
        assert!(a.recorder.ahead.is_none());
        assert!(matches!(a.next_request(), VideoRequest::Start { .. }));
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn opening_a_clip_wakes_the_same_pending_helper() {
        let mut a = Ahead::new("ahead-clip");
        a.recorder.launch_ahead(Duration::from_secs(60));
        let path = PathBuf::from("clip.mp4");
        assert!(a.recorder.open_clip(&path, None).is_empty());
        a.take_launch();
        assert_eq!(a.starts(), 1);
        assert!(a.recorder.ahead.is_none());
        assert_eq!(a.next_request(), VideoRequest::OpenClip { path });
    }

    #[test]
    fn an_external_clip_preserves_read_only_intent_on_a_warm_launch() {
        let mut a = Ahead::new("ahead-external-clip");
        a.recorder.launch_ahead(Duration::from_secs(60));
        let path = PathBuf::from(r"D:\Film clips\Una città.mp4");
        assert!(a.recorder.open_external_clip(&path).is_empty());
        a.take_launch();
        assert_eq!(a.starts(), 1);
        assert!(a.recorder.ahead.is_none());
        assert_eq!(a.next_request(), VideoRequest::OpenExternalClip { path });
    }

    #[test]
    fn closing_the_overlay_after_a_clip_claim_retires_only_the_warm_writer() {
        let mut a = Ahead::new("ahead-clip-close");
        a.recorder.launch_ahead(Duration::from_secs(60));
        let path = PathBuf::from("clip.mp4");
        assert!(a.recorder.open_clip(&path, None).is_empty());
        // Close before the launch result reaches Core. Report marks the end
        // of the ordered requests, without relying on a timeout for absence.
        a.recorder.sync_ahead(false, false, true);
        a.take_launch();
        a.recorder.sync_ahead(false, false, true);
        a.recorder.send(VideoRequest::Report);
        assert_eq!(a.next_request(), VideoRequest::OpenClip { path });
        assert_eq!(a.next_request(), VideoRequest::CancelExpect);
        assert_eq!(a.next_request(), VideoRequest::Report);
        assert_eq!(a.starts(), 1);
    }

    #[test]
    fn a_clip_claim_preserves_selection_changes_and_a_later_start() {
        let mut a = Ahead::new("ahead-clip-reopen");
        let selection = zone(r(0, 0, 400, 300));
        a.recorder.sync_ahead(true, true, true);
        a.take_launch();
        let path = PathBuf::from("clip.mp4");
        assert!(a.recorder.open_clip(&path, None).is_empty());
        assert_eq!(a.next_request(), VideoRequest::OpenClip { path });
        a.recorder.expect(Some(&selection), 60);
        let expected = VideoRequest::Expect {
            target: target_for(&selection).unwrap(),
            fps: 60,
        };
        assert_eq!(a.next_request(), expected);
        a.recorder.sync_ahead(false, false, true);
        assert_eq!(a.next_request(), VideoRequest::CancelExpect);
        a.recorder.sync_ahead(true, true, true);
        a.recorder.expect(Some(&selection), 60);
        assert_eq!(a.next_request(), expected);

        let dir = record_path("ahead-clip-reopen");
        let mut settings = Settings::default();
        settings.recording.folder = dir.join("videos").to_string_lossy().into_owned();
        a.start_zone(&settings, &dir.join("data"));
        a.recorder.sync_ahead(false, false, true);
        a.recorder.send(VideoRequest::Report);
        assert!(matches!(a.next_request(), VideoRequest::Start { .. }));
        assert_eq!(a.next_request(), VideoRequest::Report);
        assert_eq!(a.starts(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The overlay closing without a recording tells the helper started ahead to end; the
    /// next opening on the Record side starts one again once it has ended.
    #[test]
    fn closing_without_a_recording_ends_the_helper_started_ahead() {
        let mut a = Ahead::new("ahead-close");
        a.recorder.sync_ahead(true, true, true);
        a.take_launch();
        a.recorder.sync_ahead(false, false, true);
        assert_eq!(a.next_request(), VideoRequest::Finish);
        // Told once only.
        a.recorder.sync_ahead(false, false, true);
        a.no_request();
        assert!(a.recorder.on_exit(a.recorder.serial, 0).is_empty());
        a.recorder.sync_ahead(true, true, true);
        a.take_launch();
        assert_eq!(a.starts(), 2);
        // Recording off: no start ahead.
        a.recorder.sync_ahead(false, false, false);
        assert_eq!(a.next_request(), VideoRequest::Finish);
        assert!(a.recorder.on_exit(a.recorder.serial, 0).is_empty());
        let serial = a.recorder.serial;
        a.recorder.sync_ahead(true, true, false);
        a.no_launch_since(serial);
        assert_eq!(a.starts(), 2);
    }

    #[test]
    fn a_stop_before_the_first_report_prevents_retrying_start() {
        let mut a = Ahead::new("stop-before-report");
        let dir = record_path("stop-before-report");
        let mut settings = Settings::default();
        settings.recording.folder = dir.join("videos").to_string_lossy().into_owned();
        a.start_zone(&settings, &dir.join("data"));
        let VideoRequest::Start { job } = a.next_request() else {
            panic!("no job sent");
        };
        let child = a.recorder.serial;
        // The helper closed its pipe before we could stop it. Its exit
        // is still in the event queue when the Stop key or a lock arrives.
        drop(a._server);
        a.recorder.send(VideoRequest::Stop);
        assert!(a.recorder.active() && job.out_path.exists());
        let shown = a.recorder.on_exit(child, 0);
        assert_eq!(*a.starts.lock().unwrap(), 1);
        assert!(!a.recorder.active() && !job.out_path.exists());
        assert_eq!(
            shown,
            [Ending::Message {
                title: STOPPED_TITLE,
                line: FAILED,
            }]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The helper given the job ends before reporting any state for it (one that was
    /// ending as the job reached it): a new helper is started and given the same job, once;
    /// a second such end stops the recording with a message, as before.
    #[test]
    fn a_helper_ending_before_the_job_is_reported_gets_the_job_resent_once() {
        let mut a = Ahead::new("resend");
        let dir = record_path("resend");
        let _ = std::fs::remove_dir_all(&dir);
        let mut settings = Settings::default();
        settings.recording.folder = dir.join("videos").to_string_lossy().into_owned();
        a.start_zone(&settings, &dir.join("data"));
        let VideoRequest::Start { job: first } = a.next_request() else {
            panic!("no job sent");
        };
        assert_eq!(a.starts(), 1);

        assert!(a.recorder.on_exit(a.recorder.serial, 0).is_empty());
        assert_eq!(a.starts(), 2);
        assert_eq!(a.next_request(), VideoRequest::Start { job: first });
        assert!(a.recorder.active());

        let shown = a.recorder.on_exit(a.recorder.serial, 0);
        assert_eq!(
            shown,
            [Ending::Message {
                title: STOPPED_TITLE,
                line: FAILED,
            }]
        );
        assert_eq!(a.starts(), 2);
        assert!(!a.recorder.active());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_partial_temporary_clip_names_the_folder_that_failed() {
        for temporary in [true, false] {
            let warning = finished_warning(StopReason::WriteFailed, false, temporary);
            assert_eq!(
                warning.map(|w| w.line),
                Some(failed_line(StopReason::WriteFailed, temporary))
            );
        }
    }

    #[test]
    fn the_saved_clip_s_message_follows_why_it_stopped() {
        assert_eq!(finished_line(StopReason::User, false), None);
        assert_eq!(finished_line(StopReason::DiskFull, false), Some(DISK_FULL));
        assert_eq!(failed_line(StopReason::DiskFull, false), DISK_FULL);
        assert_eq!(failed_line(StopReason::DiskFull, true), DISK_FULL);
        assert_eq!(failed_line(StopReason::DisplayLost, false), DISPLAY_LOST);
        assert_eq!(failed_line(StopReason::TargetClosed, false), TARGET_CLOSED);
        assert_eq!(failed_line(StopReason::EncoderFailed, false), FAILED);
        assert_eq!(
            finished_line(StopReason::TargetClosed, false),
            Some(TARGET_CLOSED)
        );
        assert_eq!(failed_line(StopReason::WriteFailed, false), WRITE_FAILED);
        assert_eq!(
            failed_line(StopReason::WriteFailed, true),
            WRITE_FAILED_TEMPORARY
        );
    }

    #[test]
    fn counting_down_ignores_zero_seconds_left() {
        let mut r = quiet_recorder();
        assert!(!r.counting_down());
        let _ = r.on_state(RecState::Countdown { seconds_left: 0 });
        assert!(
            !r.counting_down(),
            "seconds_left == 0 is encoder startup with countdown off; Esc must not be swallowed"
        );
        let _ = r.on_state(RecState::Countdown { seconds_left: 3 });
        assert!(r.counting_down());
        let _ = r.on_state(RecState::Countdown { seconds_left: 1 });
        assert!(r.counting_down());
        let _ = r.on_state(RecState::Recording {
            elapsed_ms: 0,
            mic: MicState::Off,
        });
        assert!(!r.counting_down());
    }

    /// A clip of an earlier run told of late, while this Core's own job starts: its notice
    /// shows, nothing is copied, and the job keeps what it is and its own copy.
    #[test]
    fn a_late_clip_of_an_earlier_run_leaves_the_current_job_alone() {
        let dir = record_path("late-earlier");
        let _ = std::fs::remove_dir_all(&dir);
        let finished = |path: &Path, thumbnail: Option<PathBuf>| RecState::Finished {
            job_id: None,
            path: path.to_path_buf(),
            duration_ms: 3000,
            stopped: StopReason::User,
            without_sound: false,
            thumbnail,
            opened: false,
        };
        for game in [true, false] {
            let mut a = Ahead::new(&format!("late-earlier-{game}"));
            let mut settings = Settings::default();
            settings.recording.auto_save = false;
            settings.recording.folder = dir.join("saved").to_string_lossy().into_owned();
            let opts = RecordOptions {
                quiet_game: game,
                ..RecordOptions::default()
            };
            let selection = zone(r(0, 0, 1920, 1080));
            assert_eq!(
                a.recorder
                    .start(&settings, &dir.join("data"), "s", selection, opts),
                Ok(())
            );
            let VideoRequest::Start { job } = a.next_request() else {
                panic!("no job sent");
            };
            let late = a
                .recorder
                .on_state(finished(&dir.join("earlier.mp4"), None));
            assert!(
                matches!(late.as_slice(), [Ending::Saved { .. }]),
                "{late:?}"
            );
            assert!(a.recorder.active() && a.recorder.unreported.is_some());
            let thumbnail = Some(job.thumbnail_path.clone());
            let own = a
                .recorder
                .on_state(finished(&job.out_path, thumbnail.clone()));
            assert_eq!(
                own,
                [
                    Ending::Copy {
                        path: job.out_path.clone(),
                        temporary: !game,
                    },
                    Ending::Saved {
                        path: job.out_path,
                        thumbnail,
                        warning: None,
                        quiet_game: game,
                    },
                ]
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A helper that cannot say what it records (0.5.0's) refuses a job while an earlier
    /// Core's recording ends. Its reports and the refusal come on two channels: in any order
    /// the job is over, with its name given back, and Core is free once that recording is.
    #[test]
    fn a_job_refused_as_an_earlier_recording_ends_leaves_core_free() {
        let dir = record_path("refused-late");
        let _ = std::fs::remove_dir_all(&dir);
        let mut settings = Settings::default();
        settings.recording.folder = dir.join("saved").to_string_lossy().into_owned();
        for refused_at in 0..3 {
            let mut a = Ahead::new(&format!("refused-late-{refused_at}"));
            let selection = || zone(r(0, 0, 1920, 1080));
            let (data, opts) = (dir.join("data"), RecordOptions::default);
            let started = a.recorder.start(&settings, &data, "s", selection(), opts());
            assert_eq!(started, Ok(()));
            let VideoRequest::Start { job } = a.next_request() else {
                panic!("no job sent");
            };
            let rec = &mut a.recorder;
            let mut reports = vec![
                RecState::Finishing,
                RecState::Finished {
                    job_id: None,
                    path: dir.join("saved").join("earlier.mp4"),
                    duration_ms: 3000,
                    stopped: StopReason::User,
                    without_sound: false,
                    thumbnail: None,
                    opened: true,
                },
            ]
            .into_iter();
            for at in 0..3 {
                if at == refused_at {
                    let refused = Ok(VideoReply::Refused {
                        reason: ALREADY_RUNNING.into(),
                    });
                    let said =
                        rec.on_reply(rec.serial, Some(rec.recording_number), false, refused, None);
                    assert!(matches!(said.as_slice(), [Ending::Message { .. }]));
                    assert!(!job.out_path.exists(), "the name is given back");
                } else {
                    rec.on_state(reports.next().unwrap());
                }
                assert_eq!(rec.active(), at < 2 && (at, refused_at) != (0, 0), "{at}");
            }
            let again = rec.start(&settings, &data, "s", selection(), opts());
            assert_eq!(again, Ok(()), "refused at {refused_at}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn quiet_game_auto_save_off_emits_copy_and_quiet_saved_then_clears() {
        let mut a = Ahead::new("quiet-copy");
        let dir = record_path("quiet-copy");
        let _ = std::fs::remove_dir_all(&dir);
        let mut settings = Settings::default();
        settings.recording.auto_save = false;
        settings.recording.game_always_save = false;
        let selection = zone(r(0, 0, 1920, 1080));
        let data = dir.join("data");
        let opts = RecordOptions {
            from_start_bar: false,
            bar_reveal_delay_ms: 0,
            countdown_override: Some(false),
            quiet_game: true,
        };
        assert_eq!(
            a.recorder.start(&settings, &data, "s", selection, opts),
            Ok(())
        );
        let VideoRequest::Start { job } = a.next_request() else {
            panic!("no job sent");
        };
        assert!(job.quiet_game);
        let clip_path = job.out_path.clone();
        let endings = a.recorder.on_state(RecState::Finished {
            job_id: None,
            path: clip_path.clone(),
            duration_ms: 3000,
            stopped: StopReason::User,
            without_sound: false,
            thumbnail: None,
            opened: false,
        });
        assert_eq!(
            endings,
            [
                Ending::Copy {
                    path: clip_path.clone(),
                    temporary: true,
                },
                Ending::Saved {
                    path: clip_path,
                    thumbnail: None,
                    warning: None,
                    quiet_game: true,
                },
            ]
        );
        // With game_always_save = true (the default) and auto_save = false, quiet_game saves
        // into the recordings folder AND still emits a non-temporary Ending::Copy.
        let rec_dir = dir.join("saved");
        settings.recording.folder = rec_dir.to_string_lossy().into_owned();
        settings.recording.game_always_save = true;
        let selection2 = zone(r(0, 0, 1920, 1080));
        assert_eq!(
            a.recorder.start(&settings, &data, "s", selection2, opts),
            Ok(())
        );
        let VideoRequest::Start { job: saved_job } = a.next_request() else {
            panic!("no second job sent");
        };
        assert!(
            saved_job.out_path.starts_with(&rec_dir),
            "game_always_save must save into the recordings folder, got {:?}",
            saved_job.out_path
        );
        let saved_path = saved_job.out_path.clone();
        let saved_endings = a.recorder.on_state(RecState::Finished {
            job_id: None,
            path: saved_path.clone(),
            duration_ms: 3000,
            stopped: StopReason::User,
            without_sound: false,
            thumbnail: None,
            opened: false,
        });
        assert_eq!(
            saved_endings,
            [
                Ending::Copy {
                    path: saved_path.clone(),
                    temporary: false,
                },
                Ending::Saved {
                    path: saved_path,
                    thumbnail: None,
                    warning: None,
                    quiet_game: true,
                },
            ]
        );
        // Once returned to Idle, quiet_game is cleared for subsequent finishes.
        assert_eq!(
            a.recorder
                .on_state(finished(StopReason::User, false, false)),
            [Ending::Saved {
                path: PathBuf::from("clip.mp4"),
                thumbnail: None,
                warning: None,
                quiet_game: false,
            }]
        );
        // TooShort during a quiet game recording propagates quiet_game = true and clears it.
        a.recorder.quiet_game = true;
        a.recorder.phase = Phase::Live(RecState::Recording {
            elapsed_ms: 100,
            mic: MicState::Off,
        });
        assert_eq!(
            a.recorder.on_state(RecState::TooShort),
            [Ending::Toast {
                problem: false,
                text: TOO_SHORT,
                quiet_game: true,
            }]
        );
        assert!(!a.recorder.quiet_game);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
