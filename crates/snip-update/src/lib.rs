//! Facet's offline client. Only the separate binary contains HTTP, the
//! release verifier and the installer launch. Run client calls off the UI thread.

mod local;

use std::{
    io,
    path::PathBuf,
    process::{Child, Command},
};

use serde::{Deserialize, Serialize};
use snip_ipc::{IpcError, Protocol};

/// A single allowed job. The caller owns consent. Never start a job while
/// offline, and only start Download and Install on separate explicit clicks.
pub enum Job {
    /// Background check, subject to the 24-hour limit.
    Daily,
    /// Explicit check, even if a check was just attempted.
    Check,
    /// Download the exact version the user accepted.
    Download(String),
    /// Install the exact version the user accepted, from disk.
    Install(String),
}

/// Start the sibling program. Poll [`status`] while it runs, then read
/// [`last`]. Exit 0 means success, 2 means another job owns the cache.
pub fn start(job: Job) -> io::Result<Child> {
    let mut cmd = Command::new(std::env::current_exe()?.with_file_name("facet-update.exe"));
    // A test UI can sit beside a leftover shipping helper. Its argument parser
    // will reject this invocation before opening the user's cache or pipe.
    #[cfg(feature = "test-hooks")]
    if data_dir_override().is_some() {
        cmd.arg("--test-copy");
    }
    match job {
        Job::Daily => cmd.arg("daily"),
        Job::Check => cmd.arg("check"),
        Job::Download(version) => cmd.arg("download").arg(version),
        Job::Install(version) => cmd.arg("install").arg(version),
    }
    .spawn()
}

/// Stable UI reasons. No message, URL or path from a server crosses the pipe.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Failure {
    /// Another updater is active.
    Busy,
    /// Missing network, HTTP or certificate failure.
    Network,
    /// Request or transfer deadline exceeded.
    Timeout,
    /// Disallowed redirect.
    Redirect,
    /// Malformed or ambiguous release data.
    InvalidRelease,
    /// Unpublished or non-stable release.
    Prerelease,
    /// Not signed by a trusted key for this release.
    Signature,
    /// Not newer than the running version.
    NotNewer,
    /// The release the user saw is no longer the one on disk.
    Changed,
    /// Response exceeds a configured bound.
    TooLarge,
    /// Transfer size does not match.
    Truncated,
    /// The installer digest did not match.
    Hash,
    /// Cache unavailable or full.
    Disk,
    /// Core did not answer safely.
    Core,
    /// Unable to start or complete Setup.
    Install,
    /// Running elevated or privilege level unknown.
    Privilege,
    /// Cancelled before handoff.
    Cancelled,
}

/// Last known state. Sizes are bytes and timestamps are Unix seconds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[allow(missing_docs, reason = "field names and units given on the enum")]
#[serde(deny_unknown_fields, tag = "type")]
pub enum State {
    Checking,
    UpToDate {
        checked: u64,
    },
    Available {
        version: String,
        size: u64,
    },
    Downloading {
        version: String,
        received: u64,
        size: u64,
    },
    Ready {
        version: String,
    },
    WaitingForRecording {
        version: String,
    },
    WaitingForPicture {
        version: String,
    },
    Installing {
        version: String,
    },
    Failed {
        reason: Failure,
    },
    Cancelled,
}

/// Display information only. Both clicks still require a verified signed offer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Known {
    /// The version last offered.
    pub version: String,
    /// Download size in bytes.
    pub size: u64,
    /// The package was verified on disk.
    pub ready: bool,
}

/// A failed look belongs to the running version, the two clicks to their targets.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[allow(
    missing_docs,
    reason = "matches Job, with the version involved in each case"
)]
#[serde(deny_unknown_fields, tag = "job")]
pub enum FailedJob {
    Daily { version: String },
    Check { version: String },
    Download { version: String },
    Install { version: String },
}

impl From<&Job> for FailedJob {
    fn from(job: &Job) -> Self {
        let current = || env!("CARGO_PKG_VERSION").to_owned();
        match job {
            Job::Daily => Self::Daily { version: current() },
            Job::Check => Self::Check { version: current() },
            Job::Download(v) => Self::Download { version: v.clone() },
            Job::Install(v) => Self::Install { version: v.clone() },
        }
    }
}

/// One atomic record of the last outcome and the offer it left in place.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Snapshot {
    /// What the last job reported.
    pub state: State,
    /// What the user can still download or install after a failure or cancellation.
    pub offer: Option<Known>,
    /// Which job failed, independent of any previous offer.
    pub failed: Option<FailedJob>,
    /// Only a new download can leave a cancellable package. A check that
    /// rediscovered an earlier package never gets a transfer identifier.
    pub transfer: Option<i64>,
}

impl From<State> for Snapshot {
    fn from(state: State) -> Self {
        Self {
            state,
            offer: None,
            failed: None,
            transfer: None,
        }
    }
}

/// Only queries and cancellation travel over the pipe. A pipe client cannot
/// cause the helper to fetch a URL or run a file.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields, tag = "type")]
pub enum Request {
    /// Read live progress.
    Status,
    /// Stop the current job unless Setup has started.
    Cancel,
}

/// Updater pipe protocol, using the same peer checks as the video helper.
pub struct UpdateProtocol;

impl Protocol for UpdateProtocol {
    type Request = Request;
    type Reply = State;
    const REQUEST_TYPES: &'static [&'static str] = &["Status", "Cancel"];
    const REPLY_TYPES: &'static [&'static str] = &[
        "Checking",
        "UpToDate",
        "Available",
        "Downloading",
        "Ready",
        "WaitingForRecording",
        "WaitingForPicture",
        "Installing",
        "Failed",
        "Cancelled",
    ];
}

/// The same override as Core and the UI, absent from installed builds.
pub fn data_dir_override() -> Option<PathBuf> {
    #[cfg(any(test, feature = "test-hooks"))]
    {
        std::env::var_os("SNIP_DATA_DIR")
            .filter(|dir| !dir.is_empty())
            .map(PathBuf::from)
    }
    #[cfg(not(any(test, feature = "test-hooks")))]
    None
}

/// The Core that belongs to this copy, including during Setup preparation.
pub fn core_pipe() -> Result<String, IpcError> {
    snip_ipc::session_pipe_name(data_dir_override().as_deref())
}

/// Pipe name for this user in this Windows session.
pub fn pipe() -> Result<String, IpcError> {
    Ok(format!("{}-update", core_pipe()?))
}

/// Live state. No server is normal between jobs and during process startup.
pub fn status() -> Result<State, IpcError> {
    snip_ipc::send_as::<UpdateProtocol>(&pipe()?, &Request::Status, 500)
}

/// Request cancellation and return whether the job is past the point of no return
/// (Installing) or accepted the request (Cancelled).
pub fn cancel() -> Result<State, IpcError> {
    snip_ipc::send_as::<UpdateProtocol>(&pipe()?, &Request::Cancel, 1000)
}

/// Finish a cancellation that lost the race with the helper's exit. A later
/// job, even another download of the same version, owns a different record.
pub fn discard_download(transfer: i64) -> Result<(), Failure> {
    let dir = directory().map_err(|_| Failure::Disk)?;
    let _pins = local::pin(&dir, false)?;
    let _lock = local::lock(&dir, false)?;
    discard_in(&dir, transfer)
}

fn discard_in(dir: &std::path::Path, transfer: i64) -> Result<(), Failure> {
    let (_, bytes) = local::read(&dir.join("state.json"), 4096)?;
    let mut saved: Snapshot = serde_json::from_slice(&bytes).map_err(|_| Failure::Disk)?;
    if saved.transfer != Some(transfer) {
        return Ok(());
    }
    local::remove(&dir.join("pending"))?;
    saved.state = State::Cancelled;
    saved.transfer = None;
    if let Some(known) = &mut saved.offer {
        known.ready = false;
    }
    local::store(
        dir,
        "state.json",
        &serde_json::to_vec(&saved).map_err(|_| Failure::Disk)?,
        false,
    )
}

/// Per-user cache. Does not read the app's settings or any capture folder.
pub fn directory() -> io::Result<PathBuf> {
    let path = match data_dir_override() {
        Some(dir) => dir,
        None => PathBuf::from(std::env::var_os("LOCALAPPDATA").ok_or(io::ErrorKind::NotFound)?)
            .join("Facet"),
    };
    if !matches!(path.components().next(), Some(std::path::Component::Prefix(p))
        if matches!(p.kind(), std::path::Prefix::Disk(_)))
        || !path.is_absolute()
    {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(path.join("updates"))
}

/// Last check attempt, including failed attempts, as Unix seconds.
pub fn last_checked() -> Option<u64> {
    let dir = directory().ok()?;
    let _pins = local::pin(&dir, false).ok()?;
    checked(&dir)
}

/// A clock correction must not postpone checks until the old time catches up.
pub fn due(now: u64, last: u64) -> bool {
    now.checked_sub(last).is_none_or(|age| age >= 86_400)
}

fn checked(dir: &std::path::Path) -> Option<u64> {
    let (_, stamp) = local::read(&dir.join("checked"), 8).ok()?;
    Some(u64::from_le_bytes(stamp.try_into().ok()?))
}

/// Last completed job, for display only. Only a committed payload has a
/// receipt. Matching the running program's version alone proves nothing.
pub fn last() -> Option<State> {
    snapshot().map(|saved| saved.state)
}

/// Read the outcome and the last known offer together, without starting a job.
pub fn snapshot() -> Option<Snapshot> {
    snapshot_in(directory().ok()?, std::env::current_exe().ok()?.parent()?)
}

fn snapshot_in(dir: PathBuf, app: &std::path::Path) -> Option<Snapshot> {
    let _pins = local::pin(&dir, false).ok()?;
    let (_, data) = local::read(&dir.join("state.json"), 4096).ok()?;
    let mut saved: Snapshot = serde_json::from_slice(&data).ok()?;
    if let State::Installing { version } = &saved.state {
        if version == env!("CARGO_PKG_VERSION") {
            let _app = local::pin(app, false).ok()?;
            if matches!(std::fs::symlink_metadata(app.join(".facet-repair")), Err(e) if e.kind() == io::ErrorKind::NotFound)
                && local::read(&app.join(".facet-installed"), 128)
                    .is_ok_and(|(_, receipt)| receipt == version.as_bytes())
            {
                return Some(Snapshot::from(State::UpToDate {
                    checked: checked(&dir)?,
                }));
            }
        }
        if !matches!(local::read(&dir.join("update.lock"), 0), Err(Failure::Busy)) {
            saved.failed = Some(FailedJob::Install {
                version: version.clone(),
            });
            saved.state = State::Failed {
                reason: Failure::Install,
            };
        }
    }
    Some(saved)
}

#[cfg(test)]
fn last_in(dir: PathBuf, app: &std::path::Path) -> Option<State> {
    snapshot_in(dir, app).map(|saved| saved.state)
}

#[test]
#[allow(clippy::unwrap_used)]
fn cancellation_after_exit_cannot_take_an_earlier_or_later_package() {
    let dir = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target"))
        .join("tmp")
        .join(format!("late-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let saved = Snapshot {
        state: State::Ready {
            version: "1.2.3".into(),
        },
        offer: Some(Known {
            version: "1.2.3".into(),
            size: 3,
            ready: true,
        }),
        failed: None,
        transfer: Some(81),
    };
    let old = dir.join("facet-update-package.exe");
    let staged = dir.join("pending");
    std::fs::write(&old, b"old").unwrap();
    std::fs::write(&staged, b"new").unwrap();
    std::fs::write(dir.join("state.json"), serde_json::to_vec(&saved).unwrap()).unwrap();
    discard_in(&dir, 80).unwrap();
    assert_eq!(std::fs::read(&staged).unwrap(), b"new");
    discard_in(&dir, 81).unwrap();
    assert!(!staged.exists());
    assert_eq!(std::fs::read(old).unwrap(), b"old");
    let saved = snapshot_in(dir.clone(), &dir).unwrap();
    assert_eq!(saved.state, State::Cancelled);
    assert!(!saved.offer.unwrap().ready);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
#[allow(clippy::unwrap_used)]
fn test_copy_uses_its_own_files_and_pipe() {
    use std::os::windows::process::CommandExt;
    let dir = PathBuf::from(r"D:\Facet test copy");
    if std::env::var_os("FACET_TEST_CHILD").is_some() {
        assert_eq!(directory().unwrap(), dir.join("updates"));
        let core = snip_ipc::session_pipe_name(Some(&dir)).unwrap();
        assert_eq!(core_pipe().unwrap(), core);
        assert_eq!(pipe().unwrap(), format!("{core}-update"));
        return;
    }
    // Keep the environment of other tests intact.
    let output = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "test_copy_uses_its_own_files_and_pipe",
            "--nocapture",
        ])
        .env("FACET_TEST_CHILD", "1")
        .env("SNIP_DATA_DIR", dir)
        .env("LOCALAPPDATA", r"D:\Other")
        .creation_flags(0x08000000)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
#[allow(clippy::unwrap_used)]
fn display_ignores_junctions_hard_links_and_missing_folders() {
    use std::{fs, os::windows::process::CommandExt};
    let root = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target"))
        .join("tmp")
        .join(format!("status-{}", std::process::id()));
    let other = root.join("other");
    let dir = root.join("updates");
    fs::create_dir_all(&other).unwrap();
    assert!(last_in(dir.clone(), &root).is_none());
    assert!(!dir.exists());
    fs::write(other.join("checked"), 812u64.to_le_bytes()).unwrap();
    let state = State::Available {
        version: "1.2.3".into(),
        size: 14,
    };
    fs::write(
        other.join("state.json"),
        serde_json::to_vec(&Snapshot::from(state.clone())).unwrap(),
    )
    .unwrap();
    assert_eq!(last_in(other.clone(), &root), Some(state));
    assert!(
        Command::new("cmd.exe")
            .current_dir(&root)
            .args(["/d", "/c", "mklink", "/j", "updates", "other"])
            .creation_flags(0x08000000)
            .output()
            .unwrap()
            .status
            .success()
    );
    assert!(last_in(dir.clone(), &root).is_none());
    assert!(local::pin(&dir, false).is_err());
    fs::remove_dir(&dir).unwrap();
    fs::create_dir(&dir).unwrap();
    for file in ["checked", "state.json", "update.lock"] {
        fs::hard_link(other.join("checked"), dir.join(file)).unwrap();
        assert!(local::read(&dir.join(file), 4096).is_err());
    }
    assert!(checked(&dir).is_none());
    fs::remove_dir_all(root).unwrap();
}

#[test]
#[allow(clippy::unwrap_used)]
fn installing_is_not_a_receipt_even_on_the_target_version() {
    let dir = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target"))
        .join("tmp")
        .join(format!("unfinished-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let state = State::Installing {
        version: env!("CARGO_PKG_VERSION").into(),
    };
    std::fs::write(
        dir.join("state.json"),
        serde_json::to_vec(&Snapshot::from(state)).unwrap(),
    )
    .unwrap();
    std::fs::write(dir.join("checked"), 4321u64.to_le_bytes()).unwrap();
    assert_eq!(
        last_in(dir.clone(), &dir),
        Some(State::Failed {
            reason: Failure::Install
        })
    );
    std::fs::write(dir.join(".facet-installed"), env!("CARGO_PKG_VERSION")).unwrap();
    assert_eq!(
        last_in(dir.clone(), &dir),
        Some(State::UpToDate { checked: 4321 })
    );
    std::fs::create_dir(dir.join(".facet-repair")).unwrap();
    assert_eq!(
        last_in(dir.clone(), &dir),
        Some(State::Failed {
            reason: Failure::Install
        })
    );
    std::fs::remove_dir_all(dir).unwrap();
}
