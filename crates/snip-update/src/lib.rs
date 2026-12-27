//! Facet's offline client. Only the separate binary contains HTTP, the
//! release verifier and the installer launch. Run client calls off the UI thread.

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

/// Pipe name for this user in this Windows session.
pub fn pipe() -> Result<String, IpcError> {
    Ok(format!("{}-update", snip_ipc::session_pipe_name(None)?))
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

/// Per-user cache. Does not read the app's settings or any capture folder.
pub fn directory() -> io::Result<PathBuf> {
    let path = PathBuf::from(std::env::var_os("LOCALAPPDATA").ok_or(io::ErrorKind::NotFound)?);
    if !matches!(path.components().next(), Some(std::path::Component::Prefix(p))
        if matches!(p.kind(), std::path::Prefix::Disk(_)))
        || !path.is_absolute()
    {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(path.join("Facet").join("updates"))
}

/// Last check attempt, including failed attempts, as Unix seconds.
pub fn last_checked() -> Option<u64> {
    use std::io::Read;
    let mut stamp = [0; 8];
    std::fs::File::open(directory().ok()?.join("checked"))
        .ok()?
        .read_exact(&mut stamp)
        .ok()?;
    Some(u64::from_le_bytes(stamp))
}

/// Last completed job, for display only. Never used to authorise an operation.
/// The Setup loader holds the exclusive lock after the updater exits. When
/// Setup has gone, an unchanged version means the installation failed.
pub fn last() -> Option<State> {
    use std::io::Read;
    let dir = directory().ok()?;
    let file = std::fs::File::open(dir.join("state.json")).ok()?;
    let state: State = serde_json::from_reader(file.take(4096)).ok()?;
    if let State::Installing { version } = &state {
        if version == env!("CARGO_PKG_VERSION") {
            return Some(State::UpToDate {
                checked: last_checked()?,
            });
        }
        if !matches!(std::fs::File::open(dir.join("update.lock")), Err(e) if e.raw_os_error() == Some(32))
        {
            return Some(State::Failed {
                reason: Failure::Install,
            });
        }
    }
    Some(state)
}
