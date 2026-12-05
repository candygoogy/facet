//! The capture sound, started from a thread of its own: starting a sound can take a while
//! (the audio device waking up, the sound file read), and the UI thread must not wait for
//! it while the overlay fades out.

use std::cell::OnceCell;
use std::sync::mpsc::{self, Sender};
use std::time::Instant;

use tracing::info;

/// A start that took at least this long is logged.
const SLOW_MS: f64 = 20.0;

thread_local! {
    /// The sound thread, started on first use; `None` when it could not start.
    static PLAYER: OnceCell<Option<Sender<()>>> = const { OnceCell::new() };
}

/// Starts the capture sound (see [`snip_win::play_capture_sound`]) without waiting for it.
pub(crate) fn play_capture_sound() {
    let handed_over = PLAYER.with(|p| {
        p.get_or_init(start)
            .as_ref()
            .is_some_and(|tx| tx.send(()).is_ok())
    });
    if !handed_over {
        snip_win::play_capture_sound();
    }
}

/// Starts the thread that starts a sound for each message, for as long as the process
/// runs.
fn start() -> Option<Sender<()>> {
    let (tx, rx) = mpsc::channel::<()>();
    std::thread::Builder::new()
        .name("snip-sound".into())
        .spawn(move || {
            while rx.recv().is_ok() {
                let t = Instant::now();
                snip_win::play_capture_sound();
                let ms = t.elapsed().as_secs_f64() * 1000.0;
                if ms >= SLOW_MS {
                    info!(ms, "capture sound: slow to start");
                }
            }
        })
        .ok()?;
    Some(tx)
}
