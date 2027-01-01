//! The recording session: where one recording is, and what each event does to it. Pure: no
//! Windows calls, no clocks. The helper's loop turns requests from Core, the record bar's
//! buttons, the countdown's seconds and the recorder's answers into [`Cmd`]s, and reports
//! every state [`Session::on`] gives to Core.
//!
//! ```text
//! Idle --Start--> Countdown{3} (Countdown{0} with the countdown off)
//! Countdown{n} --tick--> Countdown{n-1}; at 0 and prepared --> Recording
//! Countdown --Stop/Discard--> Discarded        (nothing was recorded)
//! Recording <--Pause/Resume--> Paused
//! Recording|Paused --Stop / StoppedByItself(r)--> Finishing --Finished--> Finished{stopped: r}
//!                                                           --TooShort--> TooShort
//! Recording|Paused --Discard--> Discarded
//! any running state --Failed(r)--> Failed{r}
//! Finished{stopped: User}, the job asking for review --opened--> Finished{opened}
//! ```

use std::path::Path;

use snip_ipc::{MicState, RecState, RecordJob, StopReason};
use snip_media::{Summary, TICKS_PER_SECOND};

/// Why a second recording is refused while one is under way (from its countdown until its
/// file is finished).
pub use snip_ipc::ALREADY_RUNNING;
/// A command that needs a recording when none runs.
pub(crate) const NOT_RECORDING: &str = "No recording is running";
/// A command that does not apply in the current state (a pause while counting down, a
/// late countdown second).
pub(crate) const NOT_NOW: &str = "Not possible now";

/// What happens to a session.
#[derive(Debug, Clone, PartialEq)]
pub enum Cmd {
    /// Core asks for a recording.
    Start(RecordJob),
    /// A second of the countdown has passed.
    CountdownTick,
    /// Stop and keep the clip (Stop on the bar, Win+Shift+R, Core's `Stop` or `Finish`);
    /// during the countdown nothing was recorded, so it discards.
    Stop,
    /// Pause.
    Pause,
    /// Resume.
    Resume,
    /// Stop and throw the clip away.
    Discard,
    /// The recorder is prepared: the clocks may start.
    Prepared,
    /// The recording stopped by itself (window closed, display lost, disk full...).
    StoppedByItself(StopReason),
    /// The clip is finished.
    Finished(Summary),
    /// No clip came out.
    Failed(StopReason),
    /// The recording was too short to keep: no file.
    TooShort,
    /// The time recorded and the microphone, while recording or paused.
    Progress {
        /// Time recorded, pauses left out.
        elapsed_ms: u64,
        /// The microphone's state.
        mic: MicState,
    },
}

/// One recording's life.
#[derive(Debug, Clone, PartialEq)]
pub struct Session {
    state: RecState,
    job_id: Option<String>,
    /// The recorder is prepared (the countdown may end).
    prepared: bool,
    /// Why the recording is finishing.
    stopped: StopReason,
    /// The microphone when the recording starts: as the job asks.
    first_mic: MicState,
    /// The job asks for a clip the user stops to open in its clip window.
    review: bool,
}

impl Default for Session {
    fn default() -> Self {
        Session::new()
    }
}

impl Session {
    /// A session with nothing recording.
    pub fn new() -> Session {
        Session {
            state: RecState::Idle,
            job_id: None,
            prepared: false,
            stopped: StopReason::User,
            first_mic: MicState::Off,
            review: false,
        }
    }

    /// Applies `c` and gives the new state; an error (and no change) when `c` does not
    /// apply now: [`ALREADY_RUNNING`] for a `Start` in any state but `Idle`.
    pub fn on(&mut self, c: Cmd) -> Result<RecState, &'static str> {
        let next = self.next(c)?;
        self.state = next.clone();
        Ok(next)
    }

    fn next(&mut self, c: Cmd) -> Result<RecState, &'static str> {
        use RecState as S;
        let next = match (c, &self.state) {
            (Cmd::Start(job), S::Idle) => {
                self.job_id = snip_ipc::video::recording_id(&job.thumbnail_path).map(str::to_owned);
                self.prepared = false;
                self.stopped = StopReason::User;
                self.review = job.review && !job.quiet_game;
                self.first_mic = if job.microphone {
                    MicState::On
                } else {
                    MicState::Off
                };
                let seconds_left = if job.countdown {
                    snip_render::COUNTDOWN_SECONDS
                } else {
                    0
                };
                S::Countdown { seconds_left }
            }
            (Cmd::Start(_), _) => return Err(ALREADY_RUNNING),
            (Cmd::CountdownTick, S::Countdown { seconds_left }) if *seconds_left > 0 => {
                self.after_count(seconds_left - 1)
            }
            (Cmd::Prepared, S::Countdown { seconds_left }) if !self.prepared => {
                self.prepared = true;
                self.after_count(*seconds_left)
            }
            (Cmd::Stop | Cmd::Discard, S::Countdown { .. }) => S::Discarded,
            (Cmd::Stop, S::Recording { .. } | S::Paused { .. }) => {
                self.stopped = StopReason::User;
                S::Finishing
            }
            // Stop can reach the helper while the recorder's own stop is
            // still queued. Keep its reason even for a clip too short to
            // have a summary. The first automatic stop wins.
            (Cmd::StoppedByItself(r), S::Recording { .. } | S::Paused { .. } | S::Finishing)
                if self.stopped == StopReason::User =>
            {
                self.stopped = r;
                S::Finishing
            }
            (Cmd::Discard, S::Recording { .. } | S::Paused { .. }) => S::Discarded,
            (Cmd::Pause, S::Recording { elapsed_ms, mic }) => S::Paused {
                elapsed_ms: *elapsed_ms,
                mic: *mic,
            },
            (Cmd::Resume, S::Paused { elapsed_ms, mic }) => S::Recording {
                elapsed_ms: *elapsed_ms,
                mic: *mic,
            },
            (Cmd::Progress { elapsed_ms, mic }, S::Recording { .. }) => {
                S::Recording { elapsed_ms, mic }
            }
            (Cmd::Progress { elapsed_ms, mic }, S::Paused { .. }) => S::Paused { elapsed_ms, mic },
            (Cmd::Finished(summary), S::Finishing) => S::Finished {
                job_id: self.job_id.take(),
                path: summary.path,
                duration_ms: u64::try_from(summary.duration / (TICKS_PER_SECOND / 1000))
                    .unwrap_or(0),
                stopped: if summary.stopped != StopReason::User {
                    summary.stopped
                } else {
                    self.stopped
                },
                without_sound: summary.without_sound,
                thumbnail: summary.thumbnail,
                opened: false,
            },
            // A window can close during the countdown, before even half a second
            // could be kept. Tell the user why the recording ended.
            (Cmd::TooShort, S::Finishing) if self.stopped != StopReason::User => S::Failed {
                reason: self.stopped,
            },
            (Cmd::TooShort, S::Finishing) => S::TooShort,
            (
                Cmd::Failed(reason),
                S::Countdown { .. } | S::Recording { .. } | S::Paused { .. } | S::Finishing,
            ) => S::Failed { reason },
            (_, S::Idle) => return Err(NOT_RECORDING),
            _ => return Err(NOT_NOW),
        };
        Ok(next)
    }

    /// The state once the countdown shows `seconds_left`: recording when it is over and
    /// the recorder is ready.
    fn after_count(&self, seconds_left: u8) -> RecState {
        if seconds_left == 0 && self.prepared {
            RecState::Recording {
                elapsed_ms: 0,
                mic: self.first_mic,
            }
        } else {
            RecState::Countdown { seconds_left }
        }
    }

    /// The clip to open for review now: finished, stopped by the user, its job asking for
    /// it, and not opened yet. A recording that stopped by itself, or with its window, ends
    /// with Core's notice instead.
    pub fn to_review(&self) -> Option<&Path> {
        match &self.state {
            RecState::Finished {
                path,
                stopped: StopReason::User,
                opened: false,
                ..
            } if self.review => Some(path),
            _ => None,
        }
    }

    /// Whether the clip being finished opens for review once its file is closed: the user
    /// stopped it, and its job asks for review. The clip window is made then, at the Stop,
    /// while the helper may still take the foreground ([`crate::clip_window::ClipWindow::open_ahead`]).
    pub fn will_review(&self) -> bool {
        matches!(self.state, RecState::Finishing) && self.stopped == StopReason::User && self.review
    }

    /// The clip is open in its clip window: the state Core is told says so, and Core shows
    /// no notice for it. Only after [`Session::to_review`] gave the clip.
    pub fn opened(&mut self) -> RecState {
        if self.to_review().is_some()
            && let RecState::Finished { opened, .. } = &mut self.state
        {
            *opened = true;
        }
        self.state.clone()
    }

    /// Where the recording is.
    pub fn state(&self) -> &RecState {
        &self.state
    }

    /// The recording is over: finished, too short, discarded or failed.
    pub fn is_over(&self) -> bool {
        is_over(&self.state)
    }

    /// The clocks run: recording or paused.
    #[expect(dead_code, reason = "unused, pending separate removal")]
    pub(crate) fn is_running(&self) -> bool {
        matches!(
            self.state,
            RecState::Recording { .. } | RecState::Paused { .. }
        )
    }
}

/// Whether `state` ends a recording.
pub fn is_over(state: &RecState) -> bool {
    matches!(
        state,
        RecState::Finished { .. }
            | RecState::TooShort
            | RecState::Discarded
            | RecState::Failed { .. }
    )
}
