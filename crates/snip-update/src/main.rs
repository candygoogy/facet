//! One job per invocation. No arguments means no work and no network.
#![windows_subsystem = "windows"]

mod cache;
mod http;
mod install;
mod local;
mod release;

#[cfg(test)]
mod tests;

use std::{
    process::ExitCode,
    sync::{Arc, Mutex, MutexGuard},
    time::{SystemTime, UNIX_EPOCH},
};

use cache::{ATTEMPT, Cache, OFFER, SETUP, STATE};
use http::Http;
use install::Permission;
use release::{Offer, Version};
use snip_update::{FailedJob, Failure, Job, Known, Request, Snapshot, State, UpdateProtocol};

type Result<T> = std::result::Result<T, Failure>;

#[derive(Clone)]
struct Progress(Arc<Mutex<State>>);

impl Progress {
    fn state(&self) -> MutexGuard<'_, State> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn answer(&self, request: Request) -> State {
        let mut state = self.state();
        if matches!(request, Request::Cancel)
            && matches!(
                *state,
                State::Checking
                    | State::Downloading { .. }
                    | State::WaitingForRecording { .. }
                    | State::WaitingForPicture { .. }
            )
        {
            *state = State::Cancelled;
        }
        state.clone()
    }

    fn check(&self) -> Result<()> {
        if *self.state() == State::Cancelled {
            Err(Failure::Cancelled)
        } else {
            Ok(())
        }
    }

    fn set(&self, next: State) -> Result<()> {
        let mut state = self.state();
        if *state == State::Cancelled {
            return Err(Failure::Cancelled);
        }
        *state = next;
        Ok(())
    }

    fn received(&self, bytes: u64) {
        if let State::Downloading { received, .. } = &mut *self.state() {
            *received = bytes;
        }
    }
}

struct Updater<'a> {
    cache: Cache,
    http: Http,
    current: Version,
    keys: &'a [&'a str],
    progress: Progress,
}

impl Updater<'_> {
    fn check(&self, now: u64) -> Result<State> {
        // Count failed attempts as well. A crash or failed fetch must not
        // cause each subsequent app start to contact GitHub.
        self.cache.store(ATTEMPT, &now.to_le_bytes())?;
        let (version, size) = release::discover(&self.http.latest(&self.progress)?)?;
        let text = |name| {
            let bytes = self
                .http
                .asset(&version, name, 4096, None, &self.progress)?;
            String::from_utf8(bytes).map_err(|_| Failure::InvalidRelease)
        };
        let offer = Offer {
            sums: text(release::SUMS)?,
            signature: text(release::SIGNATURE)?,
            version,
            size,
        };
        let digest = match offer.verify(self.keys, self.current) {
            Err(Failure::NotNewer) if release::version(&offer.version)? == self.current => {
                return self.finish_check(State::UpToDate { checked: now }, || {
                    self.cache.remove(SETUP)?;
                    self.cache.remove(OFFER)
                });
            }
            result => result?,
        };
        let version = offer.version.clone();
        let state = if self.cache.verified(size, digest).is_ok() {
            State::Ready { version }
        } else {
            // A stale click or failed transfer must never destroy the old file.
            State::Available { version, size }
        };
        self.finish_check(state, || {
            self.cache.store(
                OFFER,
                &serde_json::to_vec(&offer).map_err(|_| Failure::Disk)?,
            )
        })
    }

    // Acknowledging Cancel and replacing the signed offer are mutually exclusive.
    fn finish_check(&self, result: State, save: impl FnOnce() -> Result<()>) -> Result<State> {
        let mut state = self.progress.state();
        if *state == State::Cancelled {
            return Err(Failure::Cancelled);
        }
        save()?;
        *state = result.clone();
        Ok(result)
    }

    fn accepted(&self, version: &str) -> Result<(Offer, [u8; 32])> {
        // Without the signed offer only a new check can recover.
        let bytes = self.cache.load(OFFER).map_err(|_| Failure::Changed)?;
        let offer: Offer = serde_json::from_slice(&bytes).map_err(|_| Failure::InvalidRelease)?;
        let digest = offer.verify(self.keys, self.current)?;
        if version != offer.version {
            return Err(Failure::Changed);
        }
        Ok((offer, digest))
    }

    fn download(&self, version: String) -> Result<State> {
        let (offer, digest) = self.accepted(&version)?;
        let size = offer.size;
        self.progress.set(State::Downloading {
            version: version.clone(),
            received: 0,
            size,
        })?;
        let bytes = self.http.asset(
            &version,
            &release::setup(&version),
            size,
            Some(size),
            &self.progress,
        )?;
        self.progress.check()?;
        if release::hash(&bytes)? != digest {
            return Err(Failure::Hash);
        }
        // Keep the previous package until the window has had a chance to
        // cancel this transfer, even if the helper exits before the next poll.
        self.cache.store("pending", &bytes)?;
        drop(bytes);
        self.cache.verify_file("pending", size, digest)?;
        Ok(State::Ready { version })
    }

    // The following job accepts the completed transfer. Until then only
    // "pending" belongs to it, and cancellation never needs to touch SETUP.
    fn accept_download(&self, job: &Job) -> Result<()> {
        let Some(saved) = self
            .cache
            .load(STATE)
            .ok()
            .and_then(|b| serde_json::from_slice::<Snapshot>(&b).ok())
            .filter(|s| s.transfer.is_some())
        else {
            return Ok(());
        };
        let State::Ready { version } = saved.state else {
            return Ok(());
        };
        let Ok((offer, digest)) = self.accepted(&version) else {
            // A new check can recover from bad or superseded metadata.
            return Ok(());
        };
        if let Err(reason) = self.cache.verify_file("pending", offer.size, digest) {
            // A damaged candidate must not cost us a different, earlier
            // package. A prior promotion can also have completed before a crash.
            if matches!(
                reason,
                Failure::Hash | Failure::Truncated | Failure::TooLarge
            ) {
                self.cache.remove("pending")?;
            }
            if matches!(job, Job::Install(v) if *v == version)
                && self.cache.verified(offer.size, digest).is_err()
            {
                return Err(reason);
            }
            return Ok(());
        }
        std::fs::rename(self.cache.dir.join("pending"), self.cache.dir.join(SETUP))
            .map_err(|_| Failure::Disk)
    }

    fn install(
        &self,
        version: String,
        mut permission: impl FnMut() -> Result<Permission>,
        launch: impl FnOnce(&Cache, &std::fs::File) -> Result<()>,
    ) -> Result<State> {
        let (offer, digest) = self.accepted(&version)?;
        let setup = self.cache.verified(offer.size, digest).inspect_err(|_| {
            let _ = self.cache.remove(SETUP);
        })?;
        loop {
            self.progress.check()?;
            let waiting = match permission()? {
                Permission::Recording => State::WaitingForRecording {
                    version: version.clone(),
                },
                Permission::Picture => State::WaitingForPicture {
                    version: version.clone(),
                },
                Permission::Ready => break,
            };
            self.progress.set(waiting)?;
            #[cfg(not(test))]
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
        // Cancel and handoff are serialised. No acknowledged cancellation
        // can race past this lock and still start an installer.
        let mut state = self.progress.state();
        if *state == State::Cancelled {
            return Err(Failure::Cancelled);
        }
        let installing = State::Installing { version };
        self.persist(&installing, None, None)?;
        launch(&self.cache, &setup)?;
        *state = installing.clone();
        Ok(installing)
    }

    fn persist(
        &self,
        state: &State,
        failed: Option<FailedJob>,
        transfer: Option<i64>,
    ) -> Result<()> {
        let offer = match state {
            State::Available { version, size } => Some(Known {
                version: version.clone(),
                size: *size,
                ready: false,
            }),
            State::Ready { version } | State::Installing { version } => {
                let offer: Offer = serde_json::from_slice(&self.cache.load(OFFER)?)
                    .map_err(|_| Failure::InvalidRelease)?;
                Some(Known {
                    version: version.clone(),
                    size: offer.size,
                    ready: true,
                })
            }
            State::Failed { .. } | State::Cancelled => {
                // A failed check tells us nothing about the previous offer. An
                // install can, however, have discarded a damaged package.
                let mut known = self
                    .cache
                    .load(STATE)
                    .ok()
                    .and_then(|bytes| serde_json::from_slice::<Snapshot>(&bytes).ok())
                    .and_then(|saved| saved.offer);
                if let Some(known) = &mut known {
                    known.ready = known.ready
                        && std::fs::symlink_metadata(self.cache.dir.join(SETUP))
                            .is_ok_and(|m| m.is_file() && m.len() == known.size);
                }
                known
            }
            _ => None,
        };
        let saved = Snapshot {
            state: state.clone(),
            offer,
            failed,
            transfer,
        };
        self.cache.store(
            STATE,
            &serde_json::to_vec(&saved).map_err(|_| Failure::Disk)?,
        )
    }

    fn due(&self, now: u64) -> bool {
        let Some(last) = self
            .cache
            .load(ATTEMPT)
            .ok()
            .and_then(|b| b.try_into().ok())
            .map(u64::from_le_bytes)
        else {
            return true;
        };
        snip_update::due(now, last)
    }

    #[cfg(test)]
    fn run(&self, job: Job, now: u64) -> Result<()> {
        self.run_until_close(job, now, || {})
    }

    fn run_until_close(&self, job: Job, now: u64, close: impl FnOnce()) -> Result<()> {
        if matches!(job, Job::Daily) && !self.due(now) {
            return Ok(());
        }
        let accepted = self.accept_download(&job);
        let download = accepted.is_ok() && matches!(job, Job::Download(_));
        let result = accepted.and_then(|()| match &job {
            Job::Check | Job::Daily => self.check(now),
            Job::Download(version) => self.download(version.clone()),
            Job::Install(version) => self.install(
                version.clone(),
                || install::permission(false),
                install::launch,
            ),
        });
        if let Ok(State::Installing { .. }) = &result {
            return Ok(());
        }
        // Keep Downloading cancellable while the pipe drains. No accepted
        // Cancel can race between the last check and publishing Ready.
        if download {
            close();
        }
        let result = result.and_then(|state| self.progress.set(state));
        let mut state = self.progress.state();
        if let Err(reason) = result
            && *state != State::Cancelled
        {
            *state = State::Failed { reason };
        }
        let failed = matches!(*state, State::Failed { .. }).then(|| FailedJob::from(&job));
        let transfer = (download && result.is_ok()).then(snip_ipc::update::counter);
        if download && transfer.is_none() {
            self.cache.remove("pending")?;
        }
        self.persist(&state, failed, transfer).inspect_err(|_| {
            if download {
                let _ = self.cache.remove("pending");
            }
        })?;
        result
    }
}

fn execute() -> Result<()> {
    install::unelevated()?;
    let args: Vec<_> = std::env::args_os()
        .skip(1)
        .map(|s| s.to_string_lossy().into_owned())
        .collect();
    let args: Vec<_> = args.iter().map(String::as_str).collect();
    let args = args.as_slice();
    #[cfg(feature = "test-hooks")]
    let args = match args {
        ["--test-copy", rest @ ..] if snip_update::data_dir_override().is_some() => rest,
        _ => args,
    };
    let job = match args {
        ["check"] => Job::Check,
        ["daily"] => Job::Daily,
        ["download", version] => Job::Download((*version).into()),
        ["install", version] => Job::Install((*version).into()),
        ["cancel"] => {
            return match snip_update::cancel() {
                Ok(State::Installing { .. }) => Err(Failure::Busy),
                Ok(_) | Err(snip_ipc::IpcError::NoServer) => Ok(()),
                Err(_) => Err(Failure::Core),
            };
        }
        // Only Setup, after it has started, requests an atomic safe quit.
        ["prepare"] => {
            return match install::permission(true)? {
                Permission::Ready => Ok(()),
                _ => Err(Failure::Core),
            };
        }
        _ => return Err(Failure::InvalidRelease),
    };
    let cache = Cache::open(snip_update::directory().map_err(|_| Failure::Disk)?)?;
    let progress = Progress(Arc::new(Mutex::new(State::Checking)));
    let listener = progress.clone();
    let server = snip_ipc::Server::listen_as::<UpdateProtocol>(
        &snip_update::pipe().map_err(|_| Failure::Core)?,
        move |request| listener.answer(request),
    )
    .map_err(|_| Failure::Busy)?;
    let _active = install::active()?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| Failure::Disk)?
        .as_secs();
    let updater = Updater {
        cache,
        http: Http::default(),
        current: release::version(env!("CARGO_PKG_VERSION"))?,
        keys: &release::KEYS,
        progress,
    };
    updater.run_until_close(job, now, || server.stop())
}

fn main() -> ExitCode {
    match execute() {
        Ok(()) => ExitCode::SUCCESS,
        Err(Failure::Busy) => ExitCode::from(2),
        Err(Failure::Cancelled) => ExitCode::from(3),
        Err(_) => ExitCode::FAILURE,
    }
}
