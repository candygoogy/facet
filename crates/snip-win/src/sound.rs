//! The capture sound: a Windows system sound, so it follows the sound scheme and volume.

use windows::Win32::Media::Audio::{
    PlaySoundW, SND_ALIAS, SND_ASYNC, SND_NODEFAULT, waveOutGetNumDevs,
};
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

/// Does once, ahead of the first [`play_capture_sound`], what would otherwise make that call
/// take 20 to 30 ms: loads winmm.dll (delay-loaded) with `PlaySoundW`'s own thread, and the
/// wave-out drivers. Plays nothing and opens no audio device, so the audio endpoint stays
/// idle and nothing keeps the PC awake; what it leaves is one waiting thread. Stops a sound
/// this process is playing, so it must run before any.
pub fn warm_capture_sound() {
    // SAFETY: a null sound with SND_ASYNC only stops this process's sound, which reads no
    // memory of ours. The device count reads nothing of ours either; it only matters that
    // the drivers are loaded, so it is not used.
    unsafe {
        let _ = PlaySoundW(None, None, SND_ASYNC);
        let _ = waveOutGetNumDevs();
    }
}
