//! The capture sound, started from a thread of its own: starting a sound can take a while
//! (the audio device waking up, the sound file read), and the UI thread must not wait for
//! it while the overlay fades out.

use std::sync::OnceLock;
use std::sync::mpsc::{self, Sender};
use std::time::Instant;

use tracing::info;

/// A start that took at least this long is logged.
const SLOW_MS: f64 = 20.0;

/// The sound thread, started at launch by [`warm_capture_sound`] or else on first use;
/// `None` when it could not start.
static PLAYER: OnceLock<Option<Sender<Job>>> = OnceLock::new();

/// What the sound thread is asked to do.
enum Job {
    /// Load what the first sound needs ([`snip_win::warm_capture_sound`]); asked at the
    /// instant held, before the thread was started.
    Warm(Instant),
    /// Start the capture sound.
    Play,
}

/// Starts the capture sound (see [`snip_win::play_capture_sound`]) without waiting for it.
pub(crate) fn play_capture_sound() {
    let handed_over = PLAYER
        .get_or_init(start)
        .as_ref()
        .is_some_and(|tx| tx.send(Job::Play).is_ok());
    if !handed_over {
        snip_win::play_capture_sound();
    }
}

/// Starts the sound thread and has it load what the first sound needs, so the first capture
/// sound starts as fast as the later ones (it took about 25 ms, plus the thread's start, on
/// the UI thread). Never waits for the loading. Does nothing once a sound has been asked
/// for: the thread is then started and loaded already. On the sound thread, the warm-up
/// comes before any sound, and so cannot stop one.
pub fn warm_capture_sound() {
    let asked = Instant::now();
    let mut started_here = false;
    let player = PLAYER.get_or_init(|| {
        started_here = true;
        start()
    });
    if started_here && let Some(tx) = player {
        let _ = tx.send(Job::Warm(asked));
    }
}

/// Starts the thread that does each job sent to it, for as long as the process runs.
fn start() -> Option<Sender<Job>> {
    let (tx, rx) = mpsc::channel::<Job>();
    std::thread::Builder::new()
        .name("snip-sound".into())
        .spawn(move || {
            while let Ok(job) = rx.recv() {
                match job {
                    Job::Warm(asked) => {
                        let t = Instant::now();
                        snip_win::warm_capture_sound();
                        info!(
                            thread_ms = t.duration_since(asked).as_secs_f64() * 1000.0,
                            ms = t.elapsed().as_secs_f64() * 1000.0,
                            "capture sound warmed"
                        );
                    }
                    Job::Play => {
                        let t = Instant::now();
                        snip_win::play_capture_sound();
                        let ms = t.elapsed().as_secs_f64() * 1000.0;
                        if ms >= SLOW_MS {
                            info!(ms, "capture sound: slow to start");
                        }
                    }
                }
            }
        })
        .ok()?;
    Some(tx)
}
