//! The request and reply types.

use serde::{Deserialize, Serialize};
use snip_settings::ModeName;
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};

use crate::video::RecState;

/// What snip-ui (or `facet.exe`) asks Core to do.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, tag = "type")]
pub enum Request {
    /// Start a capture; `delay_seconds` is 0, 3, 5 or 10.
    Capture {
        /// The selection mode, or the remembered one.
        mode: Option<ModeName>,
        /// Seconds to wait first.
        delay_seconds: u8,
    },
    /// Open the text extractor overlay (Win+Shift+T).
    TextExtractor,
    /// Pin the picture on the clipboard to the screen ("Pin from clipboard"); refused while
    /// Pin to screen is off.
    PinClipboard,
    /// One Explorer selection or one taskbar task. No other commands.
    Shell {
        /// The verb and its single argument, checked again by Core.
        args: [String; 2],
    },
    /// Open a picture file (PNG, JPG, BMP or WebP) in the editor.
    OpenPicture {
        /// Path to the picture file on disk.
        path: String,
    },
    /// Open the picture that was on the clipboard when Home received Ctrl+V.
    OpenClipboard {
        /// Windows clipboard sequence at the key press.
        sequence: u32,
    },
    /// Start a recording.
    Record {
        /// The selection mode, or the remembered one.
        mode: Option<ModeName>,
    },
    /// Pause the shortcuts.
    Pause,
    /// Resume the shortcuts.
    Resume,
    /// Quit Core.
    Quit,
    /// Ask whether an update is safe. Setup asks again with `quit` set to close
    /// Core in the same main-thread turn as the check.
    PrepareUpdate {
        /// Close only when neither a recording nor an unsaved picture blocks it.
        quit: bool,
        /// Performance counter at the sender, before connecting to the pipe.
        sent: i64,
    },
    /// The settings file changed; read it again.
    SettingsChanged,
    /// Switch the "always" setting on or off; answered with `Status`.
    Screenclip {
        /// The wanted state.
        on: bool,
    },
    /// Ask for Core's state.
    Status,
    /// Apply any explicit Settings clicks and report the live defaults.
    SettingsStatus(AudioChanges),
    /// Read the result of applying the saved Explorer preference.
    OpenWithStatus {
        /// Recheck the saved choice, even after success. The caller cannot select a new preference.
        retry: bool,
    },
    /// Show one plain notification if Windows has never had one from Facet, so Windows
    /// lists Facet in its notification settings; answered `Ok` once it is handed to
    /// Windows, `Refused` when Core can't show notifications.
    FirstNotification,
    /// From `facet-video.exe`: the recording's state, sent on every change.
    RecordingState {
        /// Where the recording is.
        state: RecState,
    },
}

/// Only the switches actually clicked, the last click of each.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioChanges {
    /// Record the microphone.
    pub microphone: Option<AudioChoice>,
    /// Record system audio.
    pub system_sound: Option<AudioChoice>,
}

impl AudioChanges {
    /// Only the switches turned off.
    pub fn turned_off(self) -> Self {
        let off = |click: Option<AudioChoice>| click.filter(|c| !c.value);
        Self {
            microphone: off(self.microphone),
            system_sound: off(self.system_sound),
        }
    }

    /// Whether a switch was turned on so long ago that Settings, which waits two seconds for
    /// the answer, may give up before it comes.
    pub fn turned_on_too_long_ago(self) -> bool {
        let mut second = 0;
        // SAFETY: second is a live local; the call cannot fail since Windows XP.
        let _ = unsafe { QueryPerformanceFrequency(&mut second) };
        let now = AudioChoice::now(true).at;
        let limit = second.saturating_mul(3) / 2;
        [self.microphone, self.system_sound]
            .into_iter()
            .flatten()
            .any(|c| c.value && now.saturating_sub(c.at) > limit)
    }
}

/// A switch click. Settings can be waiting on a write or its very first reply,
/// and the overlay holds its choices until it closes. Date the click at source.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioChoice {
    /// The new position of the switch.
    pub value: bool,
    /// Performance counter ticks, on the same clock in both processes.
    pub at: i64,
}

/// Time left to commit a two-second update request, reserving 500 ms for
/// the reply. Reject invalid timestamps, including those in the future.
pub fn update_remaining(sent: i64) -> Option<std::time::Duration> {
    let mut frequency = 0;
    // SAFETY: the output is a live local.
    unsafe { QueryPerformanceFrequency(&mut frequency) }.ok()?;
    let age = counter().checked_sub(sent)?;
    if sent <= 0 || age < 0 || frequency <= 0 {
        return None;
    }
    let ms = age.checked_mul(1000)?.checked_div(frequency)?;
    (ms < 1500).then(|| std::time::Duration::from_millis((1500 - ms) as u64))
}

/// Current performance counter on the shared Windows clock.
pub fn counter() -> i64 {
    let mut at = 0;
    // SAFETY: the output is a live local. Zero fails the freshness check.
    let _ = unsafe { QueryPerformanceCounter(&mut at) };
    at
}

impl AudioChoice {
    /// Capture the order before handing the click to a worker.
    pub fn now(value: bool) -> Self {
        Self {
            value,
            at: counter(),
        }
    }
}

/// The defaults Core would use for the next recording.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordingAudio {
    /// Record the microphone.
    pub microphone: bool,
    /// Record system audio.
    pub system_sound: bool,
}

/// Whether Windows has applied the Open with preference.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum OpenWithState {
    /// The listed file types are registered.
    On,
    /// This installation has no registration.
    Off,
    /// Checking or applying the latest change.
    Pending,
    /// Windows failed to apply the preference, possibly part way through.
    Failed,
    /// Settings are unreadable or this is not an installed copy.
    Unavailable,
}

/// Core's answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, tag = "type")]
pub enum Reply {
    /// Done.
    Ok,
    /// Answer to OpenWithStatus.
    OpenWith {
        /// The last verified result.
        state: OpenWithState,
    },
    /// Core's state.
    Status {
        /// Live defaults, only for SettingsStatus. Older clients reject extra fields.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        audio: Option<RecordingAudio>,
        /// Shortcuts are paused.
        paused: bool,
        /// A recording is running.
        recording: bool,
        /// The keyboard hook is alive.
        hook_alive: bool,
        /// Core's version.
        version: String,
        /// The "always" switch's state.
        always: Always,
        /// Shortcuts that could not be registered.
        failed_shortcuts: Vec<String>,
        /// The first-run page's "Done" has been pressed: until then Core takes no key and
        /// changes no Windows setting.
        first_run_done: bool,
    },
    /// Not done, and why.
    Refused {
        /// The reason, for the user.
        reason: String,
    },
    /// Opening a picture failed; Home shows the matching message.
    OpenFailed {
        /// Why the picture could not be opened.
        error: OpenFailure,
    },
}

/// Why Core could not open a picture in the editor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, tag = "kind")]
pub enum OpenFailure {
    /// Not a PNG, JPG, BMP or WebP file.
    UnsupportedKind,
    /// Valid WebP file, but Windows' WebP codec is not installed.
    MissingWebpCodec,
    /// The file does not exist.
    NotFound,
    /// The file or clipboard could not be read right now.
    Unavailable,
    /// Another copy replaced the one Home asked for.
    ClipboardChanged,
    /// Damaged, cut off, or not a picture.
    Broken,
    /// Stated dimensions exceed what the editor can show.
    TooLarge {
        /// Width reported in the header.
        width: u32,
        /// Height reported in the header.
        height: u32,
    },
    /// The clipboard holds no picture.
    NoClipboardPicture,
}

/// The state of the "always use snip for Win+Shift+S" switch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, tag = "state")]
pub enum Always {
    /// Not registered.
    Off,
    /// Registered and chosen.
    On,
    /// Only the user can finish it, in Windows Settings.
    NeedsUserStep {
        /// What to do.
        step: String,
    },
    /// A value could not be written or put back.
    Failed {
        /// What went wrong.
        why: String,
    },
}
