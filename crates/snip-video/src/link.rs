//! The helper's link to Core: where Core's files and pipe are (as Core finds them, so a test
//! copy run with `SNIP_DATA_DIR` talks to its own Core), and the reports of the recording's
//! state, sent over Core's pipe as `Request::RecordingState`.
//!
//! [`report`] never blocks: one thread sends the latest state. A send that fails (no Core
//! now, Core restarting after a crash) is tried again every [`RETRY`] while the state is
//! the latest, so a Core that comes back hears a change it missed. A state an earlier Core
//! took is not sent again: Core asks for it as it starts (`VideoRequest::Report`).

use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use snip_ipc::{RecState, Request};
use snip_win::transfer_file::recording::ClipFolder;
use tracing::{info, warn};

/// Core's `SNIP_DATA_DIR`: when set, Core's settings, data and pipe are that folder's own.
/// Read only with the `test-hooks` feature.
pub const DATA_DIR_VAR: &str = "SNIP_DATA_DIR";
/// How often a failed report is tried again.
pub const RETRY: Duration = Duration::from_secs(2);
/// How long one report may take.
const SEND_TIMEOUT_MS: u32 = 1000;

/// The folder `SNIP_DATA_DIR` names, if set and not empty.
pub fn data_dir_override() -> Option<PathBuf> {
    snip_win::test_var_os!(DATA_DIR_VAR)
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
}

/// The folders Core uses, as it names them on the helper's command line
/// (`--data <folder> --settings <file>`). The helper never looks for them itself: while
/// the old snip folders cannot be moved, Core runs on them, and a folder made beside one of
/// them would stop its move at the next start.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Folders {
    /// Core's data folder (logs, notification pictures).
    pub data: Option<PathBuf>,
    /// Core's settings file.
    pub settings: Option<PathBuf>,
}

impl Folders {
    /// The data folder: the one Core named, else `SNIP_DATA_DIR` (`override_dir`); else
    /// none, and nothing is written.
    pub fn data_dir(&self, override_dir: Option<PathBuf>) -> Option<PathBuf> {
        self.data.clone().or(override_dir)
    }

    /// The settings file: the one Core named, else `<SNIP_DATA_DIR>\settings.toml`; else
    /// none, and the defaults are used.
    pub fn settings_path(&self, override_dir: Option<PathBuf>) -> Option<PathBuf> {
        self.settings
            .clone()
            .or_else(|| override_dir.map(|d| d.join("settings.toml")))
    }
}

static FOLDERS: OnceLock<Folders> = OnceLock::new();

/// Keeps the folders Core named for the process's life; once, at the start.
pub fn set_folders(folders: Folders) {
    if FOLDERS.set(folders).is_err() {
        warn!("the folders were set already");
    }
}

fn folders() -> Folders {
    FOLDERS.get().cloned().unwrap_or_default()
}

/// Core's data folder ([`Folders::data_dir`]).
pub fn data_dir() -> Option<PathBuf> {
    folders().data_dir(data_dir_override())
}

/// Core's settings file ([`Folders::settings_path`]).
pub fn settings_path() -> Option<PathBuf> {
    folders().settings_path(data_dir_override())
}

/// The settings as Core has them; the defaults when the file is missing or unreadable, and
/// for a value that is wrong.
pub fn settings() -> snip_settings::Settings {
    let text = settings_path().and_then(|p| std::fs::read_to_string(p).ok());
    settings_or_default(text.as_deref())
}

fn settings_or_default(text: Option<&str>) -> snip_settings::Settings {
    match text.map(snip_settings::read) {
        Some(Ok(r)) => {
            if !r.wrong.is_empty() {
                warn!(keys = ?r.wrong, kind = "invalid", "settings: wrong values, using their defaults");
            }
            r.settings
        }
        Some(Err(e)) => {
            let kind = match e {
                snip_settings::SettingsError::Syntax { .. } => "syntax",
                snip_settings::SettingsError::Invalid { .. } => "invalid",
            };
            warn!(kind, "settings unreadable, using defaults");
            snip_settings::Settings::default()
        }
        None => snip_settings::Settings::default(),
    }
}

#[test]
fn rejected_settings_do_not_echo_the_value() {
    let events = snip_win::run_log::events(|| {
        settings_or_default(Some(
            "[screenshots]\nselection_magnifier = 'private-sentinel'",
        ));
        settings_or_default(Some("[private-sentinel"));
    });
    assert!(
        events.contains("syntax") && events.contains("invalid"),
        "{events}"
    );
    assert!(!events.contains("private-sentinel"));
}

/// The helper's single instance: `snip-video`, a test copy's its own.
pub fn instance_name() -> String {
    match data_dir_override() {
        Some(dir) => format!("snip-video-{}", snip_ipc::data_dir_instance(&dir)),
        None => "snip-video".to_owned(),
    }
}

/// Core's pipe, for this session and data folder.
pub fn core_pipe() -> Option<String> {
    match snip_ipc::session_pipe_name(data_dir_override().as_deref()) {
        Ok(p) => Some(p),
        Err(e) => {
            warn!("no pipe name: {e:?}");
            None
        }
    }
}

/// The latest state and whether Core has it.
#[derive(Default)]
struct Pending {
    state: Option<RecState>,
    /// A normal Stop may have just missed the departing Core. Retain the
    /// job until Core processes the report, or let the next start offer it.
    delivery: Option<Arc<ClipFolder>>,
    /// Counts the reports; `sent` is the last one Core took.
    made: u64,
    sent: u64,
}

struct Link {
    shared: Arc<(Mutex<Pending>, Condvar)>,
}

static LINK: OnceLock<Option<Link>> = OnceLock::new();

/// Starts the reports to Core's pipe `core_pipe` (once; later calls do nothing).
pub fn init(core_pipe: String) {
    LINK.get_or_init(|| {
        let shared = Arc::new((Mutex::new(Pending::default()), Condvar::new()));
        let thread_shared = Arc::clone(&shared);
        let spawned = std::thread::Builder::new()
            .name("facet-video-report".into())
            .spawn(move || send_loop(&core_pipe, &thread_shared));
        match spawned {
            Ok(_) => Some(Link { shared }),
            Err(e) => {
                warn!("no report thread: {e}; Core will not hear the recording's state");
                None
            }
        }
    });
}

fn delivered(folder: &ClipFolder) {
    if let Err(e) = folder.shown(std::time::SystemTime::now()) {
        warn!(kind = ?e.kind(), "record: cannot retire the temporary recording");
    }
}

pub(crate) fn report_for_core(
    state: &RecState,
    folder: Option<Arc<ClipFolder>>,
    quitting: bool,
) -> (RecState, Option<Arc<ClipFolder>>) {
    if let (RecState::Finished { opened, path, .. }, Some(folder)) = (state, folder) {
        if *opened {
            delivered(&folder);
        } else if quitting {
            return (RecState::Kept { path: path.clone() }, None);
        } else {
            return (state.clone(), Some(folder));
        }
    }
    (state.clone(), None)
}

/// Tells Core the latest state. An offer has no ordinary Finished
/// report, so it can never trigger automatic copying on restart.
pub fn report(state: &RecState, folder: Option<Arc<ClipFolder>>, quitting: bool) {
    let (state, delivery) = report_for_core(state, folder, quitting);
    let Some(Some(link)) = LINK.get() else {
        return;
    };
    let (lock, wake) = &*link.shared;
    let mut p = lock.lock().unwrap_or_else(PoisonError::into_inner);
    p.state = Some(state);
    p.delivery = delivery;
    p.made += 1;
    wake.notify_all();
}

/// Waits up to `limit` until Core has the latest report; true when it has (or there is
/// none). Before the helper exits, so its last state is not lost.
pub fn flush(limit: Duration) -> bool {
    let Some(Some(link)) = LINK.get() else {
        return true;
    };
    let (lock, wake) = &*link.shared;
    let end = Instant::now() + limit;
    let mut p = lock.lock().unwrap_or_else(PoisonError::into_inner);
    while p.sent != p.made {
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return false;
        }
        p = wake
            .wait_timeout(p, left)
            .unwrap_or_else(PoisonError::into_inner)
            .0;
    }
    true
}

/// Whether Core took a report. One it refused (it was busy, or is closing) is sent again.
fn heard(answer: &Result<snip_ipc::Reply, snip_ipc::IpcError>) -> bool {
    matches!(answer, Ok(r) if !matches!(r, snip_ipc::Reply::Refused { .. }))
}

#[test]
fn a_refused_report_is_not_heard() {
    let refused = snip_ipc::Reply::Refused {
        reason: "busy".to_owned(),
    };
    assert!(!heard(&Ok(refused)) && !heard(&Err(snip_ipc::IpcError::NoServer)));
    assert!(heard(&Ok(snip_ipc::Reply::Ok)));
}

fn send_loop(pipe: &str, shared: &(Mutex<Pending>, Condvar)) {
    let (lock, wake) = shared;
    let mut failing = false;
    loop {
        let (state, number, delivery) = {
            let mut p = lock.lock().unwrap_or_else(PoisonError::into_inner);
            while p.sent == p.made {
                p = wake.wait(p).unwrap_or_else(PoisonError::into_inner);
            }
            (p.state.clone(), p.made, p.delivery.take())
        };
        let Some(state) = state else {
            continue;
        };
        let request = Request::RecordingState {
            state: state.clone(),
        };
        let answer = snip_ipc::send(pipe, &request, SEND_TIMEOUT_MS);
        let ok = heard(&answer);
        if ok && let Some(folder) = &delivery {
            delivered(folder);
        }
        let recover = delivery.is_some() && !ok;
        drop(delivery);
        if !ok && !failing {
            warn!("report to Core failed ({answer:?}); trying again every 2 s");
        }
        let mut p = lock.lock().unwrap_or_else(PoisonError::into_inner);
        if ok {
            if failing {
                info!("Core hears the reports again");
            }
            failing = false;
            if p.made == number {
                p.sent = number;
                wake.notify_all();
            }
        } else {
            if recover
                && p.made == number
                && let RecState::Finished { path, .. } = state
            {
                // A restart may already be asking about the finished
                // job. Retry only the request to look in the folder.
                p.state = Some(RecState::Kept { path });
            }
            failing = true;
            // Wait for the retry time, or for a newer state to send at once.
            let _ = wake
                .wait_timeout_while(p, RETRY, |p| p.made == number)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }
}
