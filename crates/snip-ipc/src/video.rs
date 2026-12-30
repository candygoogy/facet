//! The recording job and the messages between Core and `facet-video.exe`. Pure: no Windows
//! calls, no unsafe code.

use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use snip_geometry::Rect;
use snip_geometry::video::zone_is_recordable;

/// A rectangle in physical pixels; `right` and `bottom` are exclusive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PixelRect {
    /// First column inside.
    pub left: i32,
    /// First row inside.
    pub top: i32,
    /// First column past the right edge.
    pub right: i32,
    /// First row past the bottom edge.
    pub bottom: i32,
}

impl From<Rect> for PixelRect {
    fn from(r: Rect) -> Self {
        PixelRect {
            left: r.left,
            top: r.top,
            right: r.right,
            bottom: r.bottom,
        }
    }
}

impl From<PixelRect> for Rect {
    fn from(r: PixelRect) -> Self {
        Rect {
            left: r.left,
            top: r.top,
            right: r.right,
            bottom: r.bottom,
        }
    }
}

/// What a recording covers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, tag = "type")]
pub enum Target {
    /// A zone of one monitor; the whole screen is the monitor's own rectangle.
    Zone {
        /// The monitor's rectangle on the virtual desktop.
        monitor: PixelRect,
        /// The zone; inside `monitor`.
        rect: PixelRect,
    },
    /// One window.
    Window {
        /// The window handle.
        hwnd: u64,
        /// The window's bounds when the recording starts.
        bounds: PixelRect,
    },
}

/// Everything the helper needs to make one recording.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordJob {
    /// What to record.
    pub target: Target,
    /// Frames per second: 30 or 60.
    pub fps: u8,
    /// Record what the PC plays.
    pub system_sound: bool,
    /// Record the microphone.
    pub microphone: bool,
    /// Show the mouse pointer.
    pub pointer: bool,
    /// Count down 3-2-1 first.
    pub countdown: bool,
    /// The clip's file: absolute, `.mp4`, inside the recordings folder.
    pub out_path: PathBuf,
    /// The thumbnail's file: `.png`, inside Facet's data folder.
    pub thumbnail_path: PathBuf,
    /// A clip the user stops opens in its clip window in the helper that recorded it, in
    /// place of Core's notice (`[recording] after_stop = "review"`). Absent: false.
    #[serde(default)]
    pub review: bool,
    /// True when recording was started from the dedicated Record Start bar (so the helper
    /// takes over that bar in place and swaps it into the record bar). False when started
    /// directly from combined capture mode's standing mark-up toolbar or instant-record
    /// selection (so no Start bar flashes). Absent: true.
    #[serde(default = "default_true")]
    pub from_start_bar: bool,
    /// Milliseconds the helper waits before showing its record bar already settled in place
    /// while the overlay finishes morphing its standing mark-up toolbar into the record bar's
    /// exact rectangle. `0` (default) shows immediately.
    #[serde(default)]
    pub bar_reveal_delay_ms: u32,
    /// True when recording a full-screen game monitor: the helper omits topmost chrome
    /// (`Border`, `Countdown`, `ControlBar`) so Direct Flip / MPO stays intact and no stray
    /// cursor or accidental clicks hit a floating bar, and never steals foreground with the
    /// clip review window at Stop. Absent: false.
    #[serde(default)]
    pub quiet_game: bool,
}

/// Only new Cores opt into identified completions. Their unique thumbnail name
/// carries the session and job number even when the encoder makes no thumbnail.
/// Old jobs and their replies keep exactly the old wire shape.
pub fn recording_id(thumbnail: &Path) -> Option<&str> {
    let stem = thumbnail.file_stem()?.to_str()?;
    let (session, number) = stem.rsplit_once("-clip-id-")?;
    (!session.is_empty() && number.parse::<u64>().is_ok()).then_some(stem)
}

fn default_true() -> bool {
    true
}

/// Why a job is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobError {
    /// The zone or window is below [`zone_is_recordable`]'s minimum size (48 by 48 pixels
    /// after rounding down to even), or a zone is not inside its monitor.
    ZoneTooSmall,
    /// The frame rate is not 30 or 60.
    BadFps,
    /// A file path is not where it must be.
    BadPath,
}

/// Checks a job before the helper acts on it.
pub fn validate(
    job: &RecordJob,
    recordings_folder: &Path,
    data_dir: &Path,
) -> Result<(), JobError> {
    if !matches!(job.fps, 30 | 60) {
        return Err(JobError::BadFps);
    }
    match &job.target {
        Target::Zone { monitor, rect } => {
            let (m, r): (Rect, Rect) = ((*monitor).into(), (*rect).into());
            let inside = !r.is_empty() && r.intersect(&m) == Some(r);
            if !inside || !zone_is_recordable(r.size()) {
                return Err(JobError::ZoneTooSmall);
            }
        }
        Target::Window { bounds, .. } => {
            let b: Rect = (*bounds).into();
            if !zone_is_recordable(b.size()) {
                return Err(JobError::ZoneTooSmall);
            }
        }
    }
    if !clip_path_allowed(&job.out_path, recordings_folder)
        || !path_is_inside(&job.thumbnail_path, data_dir, "png")
    {
        return Err(JobError::BadPath);
    }
    Ok(())
}

/// True when `path` is absolute, ends in `.mp4`, lies inside `recordings_folder` and has no
/// `..` part.
pub fn clip_path_allowed(path: &Path, recordings_folder: &Path) -> bool {
    path_is_inside(path, recordings_folder, "mp4")
}

/// True when the helper may write a job's clip at `path`: nothing is there, or only the
/// empty file Core makes to take the name as it sends the job. A file that holds anything is
/// not this recording's: it would be replaced, and a discard would then delete it.
pub fn clip_name_is_free(path: &Path) -> bool {
    std::fs::symlink_metadata(path).map_or(true, |m| m.is_file() && m.len() == 0)
}

/// Could an earlier worker opening or removing `old` reach `new`? The files
/// need not exist yet. Resolve the folders only for matching file names,
/// and keep the name taken if we cannot tell the folders apart.
pub fn clip_names_may_match(old: &Path, new: &Path) -> bool {
    if old == new {
        return true;
    }
    if !old
        .file_name()
        .zip(new.file_name())
        .is_some_and(|(a, b)| a.eq_ignore_ascii_case(b))
    {
        return false;
    }
    let folder = |p: &Path| p.parent().and_then(|d| d.canonicalize().ok());
    match (folder(old), folder(new)) {
        (Some(a), Some(b)) => a == b,
        _ => true,
    }
}

/// The folder, inside Facet's data folder, of the recordings made while `[recording]
/// auto_save` is off: they are copied to the clipboard instead of saved, and removed once
/// they are a day old.
pub const TEMPORARY_RECORDINGS: &str = "Recordings (temporary)";

/// The temporary recordings folder of the data folder `data_dir`.
pub fn temporary_recordings_folder(data_dir: &Path) -> PathBuf {
    data_dir.join(TEMPORARY_RECORDINGS)
}

/// True when `path` is a clip of the temporary recordings folder of `data_dir`, by the
/// rules of [`clip_path_allowed`].
pub fn is_temporary_clip(path: &Path, data_dir: &Path) -> bool {
    clip_path_allowed(path, &temporary_recordings_folder(data_dir))
}

fn path_is_inside(path: &Path, folder: &Path, extension: &str) -> bool {
    let named = path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case(extension));
    if !named || !path.is_absolute() || !folder.is_absolute() {
        return false;
    }
    if path
        .components()
        .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
    {
        return false;
    }
    // Reject alternate data streams (`:`), Windows-illegal filename characters (`"`, `<`, `>`,
    // `|`, `*`, `?`, `/`, `\`, control chars) and verbatim `.`/`..` segments (Rust's
    // `Path::components` yields `.`/`..` as `Component::Normal` under `\\?\` prefixes).
    if path.components().any(|c| match c {
        Component::Normal(s) => {
            let text = s.to_string_lossy();
            text == "."
                || text == ".."
                || text.chars().any(|ch| {
                    ch <= '\x1f'
                        || matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
                })
        }
        _ => false,
    }) {
        return false;
    }
    // Windows names ignore case; compare part by part.
    let key = |c: Component<'_>| c.as_os_str().to_string_lossy().to_lowercase();
    let mut inner = path.components().map(key);
    for part in folder.components().filter(|c| *c != Component::CurDir) {
        if inner.next() != Some(key(part)) {
            return false;
        }
    }
    // The file must be below the folder, not the folder itself.
    inner.next().is_some()
}

/// Why a recording ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum StopReason {
    /// The user stopped it.
    User,
    /// The recorded window closed.
    TargetClosed,
    /// The window to record became smaller than the minimum recordable size (48x48,
    /// Microsoft's H.264 decoder MFT floor) before recording began.
    TooSmall,
    /// The screen being recorded went away.
    DisplayLost,
    /// The disk is full.
    DiskFull,
    /// The file could not be written.
    WriteFailed,
    /// The encoder failed.
    EncoderFailed,
    /// The helper crashed.
    HelperCrashed,
    /// Windows has no media features (an "N" edition without the Media Feature Pack):
    /// Media Foundation is not there.
    NoMediaFeatures,
}

/// The microphone's state during a recording.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MicState {
    /// Recording the microphone.
    On,
    /// Not asked for.
    Off,
    /// Asked for, but there is no microphone.
    Missing,
    /// Asked for, but Windows blocks it.
    Blocked,
}

/// Where a recording is, sent by the helper on every change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, tag = "type")]
pub enum RecState {
    /// Nothing is recording.
    Idle,
    /// Counting down before the start.
    Countdown {
        /// Seconds still to wait.
        seconds_left: u8,
    },
    /// Recording.
    Recording {
        /// Time recorded.
        elapsed_ms: u64,
        /// The microphone.
        mic: MicState,
    },
    /// Paused.
    Paused {
        /// Time recorded.
        elapsed_ms: u64,
        /// The microphone.
        mic: MicState,
    },
    /// Closing the file.
    Finishing,
    /// The helper kept an unreviewed temporary recording. Only sent
    /// for jobs in the new per-recording folders. Core scans them.
    Kept {
        /// Identifies a Stop the same Core might still be waiting for.
        /// Core discovers recordings independently of this path.
        path: PathBuf,
    },
    /// The clip is saved.
    Finished {
        /// The unique token from a new Core's job, whether or not a thumbnail was made.
        /// Older Cores reject unknown fields, so their jobs never send this.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        job_id: Option<String>,
        /// The clip's file.
        path: PathBuf,
        /// Its length.
        duration_ms: u64,
        /// Why it ended.
        stopped: StopReason,
        /// The clip has no sound although some was asked for.
        without_sound: bool,
        /// The thumbnail's file, if one was made.
        thumbnail: Option<PathBuf>,
        /// The helper opened the clip in its clip window for review (the job asked for it
        /// and the user stopped the recording): Core shows no notice for it. Absent: false.
        #[serde(default)]
        opened: bool,
    },
    /// Stopped too early to keep.
    TooShort,
    /// Thrown away on request.
    Discarded,
    /// No clip came out.
    Failed {
        /// Why.
        reason: StopReason,
    },
}

/// What Core asks the helper.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, tag = "type")]
pub enum VideoRequest {
    /// Start a recording.
    Start {
        /// What and how.
        job: RecordJob,
    },
    /// Stop and keep the clip.
    Stop,
    /// Pause.
    PauseRecording,
    /// Resume.
    ResumeRecording,
    /// Stop and throw the clip away.
    Discard,
    /// Change the sound switches while recording.
    SetSound {
        /// System audio.
        system_sound: bool,
        /// Microphone.
        microphone: bool,
    },
    /// Open a clip in the player.
    OpenClip {
        /// The clip's file.
        path: PathBuf,
    },
    /// A video selected explicitly in Explorer. Always read only.
    OpenExternalClip {
        /// An MP4 selected in Explorer, validated again by the helper.
        path: PathBuf,
    },
    /// Core is quitting: stop and keep the file.
    Finish,
    /// What Start would record now (the overlay's settled selection), sent to a helper
    /// started ahead before the job: it makes its encoder for that size meanwhile. Only a
    /// hint; the job decides.
    Expect {
        /// What would be recorded.
        target: Target,
        /// Frames per second: 30 or 60.
        fps: u8,
    },
    /// The overlay closed without starting. Release only the speculative writer.
    /// An older helper closes this one connection, as for an unknown `Report`.
    CancelExpect,
    /// Where the recording is, answered with [`VideoReply::State`]; nothing changes. A Core
    /// that starts asks the helper an earlier Core left recording. A helper from before this
    /// request answers nothing and closes the connection.
    Report,
}

/// The helper's answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, tag = "type")]
pub enum VideoReply {
    /// Done.
    Ok,
    /// The helper's state.
    State {
        /// Where it is.
        state: RecState,
    },
    /// Not done, and why.
    Refused {
        /// The reason, for the user.
        reason: String,
    },
}

/// The helper's pipe for the Core pipe `core_pipe`: its name and `-video`, so a test copy
/// (`SNIP_DATA_DIR`) gets a helper pipe of its own.
pub fn video_pipe_name(core_pipe: &str) -> String {
    format!("{core_pipe}-video")
}

/// What Core and the helper say when a recording is asked for while one runs.
pub const ALREADY_RUNNING: &str = "A recording is already running";

/// The exit code of a `facet-video.exe` that found the helper already running and handed it
/// its arguments: not a crash. Core then watches the running helper instead. A code of its
/// own: not the C runtime's `abort()` (3), not a panic out of `main` (101), not the
/// helper's other codes (0, 1, 2).
pub const HELPER_FORWARDED_EXIT: u8 = 86;

/// The option before Core's data folder on `facet-video.exe`'s command line.
pub const HELPER_DATA_ARG: &str = "--data";
/// The option before Core's settings file on `facet-video.exe`'s command line.
pub const HELPER_SETTINGS_ARG: &str = "--settings";
