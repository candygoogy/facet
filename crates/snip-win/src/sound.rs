//! The capture sound: a Windows system sound, so it follows the sound scheme and volume.

use windows::Win32::Media::Audio::{PlaySoundW, SND_ALIAS, SND_ASYNC, SND_NODEFAULT};
use windows::core::w;

/// Starts the "Notification.Default" system sound and returns at once. Plays nothing when
/// the user's sound scheme gives that event no sound, or when no sound can play.
pub fn play_capture_sound() {
    // SAFETY: the alias is a static NUL-terminated string, so it outlives the asynchronous
    // play; no module handle is needed for an alias. The result only says whether a sound
    // started, which changes nothing here.
    let _ = unsafe {
        PlaySoundW(
            w!("Notification.Default"),
            None,
            SND_ALIAS | SND_ASYNC | SND_NODEFAULT,
        )
    };
}
