//! New versions of Facet, as its windows know them: one [`Updates`] for the whole program,
//! which Home's bar and Settings' About show.
//!
//! The updater, `facet-update.exe`, is the only part of Facet that goes online. It starts in
//! one place, [`Helper::start`], which takes a [`Consent`]; the only way to one is the word
//! `on` in the settings file at that moment. So while "Allow Facet to go online" is off, was
//! never answered or can't be read, nothing starts it.
//!
//! Nothing here runs while the switch is off: no thread, no timer, no file is read. On, the
//! once-a-day look waits for one of Facet's windows to be in front for [`QUIET`], since its
//! news shows only there. Core must also report that it isn't recording.
//! While a job runs we ask for its state over the updater's pipe. What shows is
//! what the updater said, and a job that ends without a word, or stops answering, failed.

use std::io;
use std::path::{Path, PathBuf};
use std::process::Child;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use gpui::{App, AppContext as _, AsyncApp, Context, Entity, Global, SharedString, Task};
use snip_ipc::Reply;
use snip_settings::Online;
use snip_update::{FailedJob, Failure, Job, Snapshot, State};
use tracing::warn;

use crate::client::{CoreLink, SettingsStore};

/// Facet's website, for "Check for updates" while the switch is off.
pub const WEBSITE: &str = "https://github.com/candygoogy/facet/releases/latest";
/// The words on the buttons of a new version, in Home and in Settings.
pub const DOWNLOAD: &str = "Download";
/// See [`DOWNLOAD`]: the running download, or an installation that waits.
pub const CANCEL: &str = "Cancel";
/// See [`DOWNLOAD`].
pub const INSTALL: &str = "Install";
/// See [`DOWNLOAD`]: the link to the release page.
pub const NEWS: &str = "See what\u{2019}s new";
/// How long a window has been in front before the once-a-day look starts.
pub const QUIET: Duration = Duration::from_secs(2);
/// The shortest time between two looks nobody asked for, in seconds (the updater's own).
const DAY: u64 = 86_400;
/// How often a running job's state is asked for.
const POLL: Duration = Duration::from_millis(100);
/// The same while none of Facet's windows is open to show it, and while Setup runs.
const POLL_SLOW: Duration = Duration::from_secs(1);
/// A running updater that says nothing for this long has stopped working.
const SILENT: Duration = Duration::from_secs(10);
/// Longer than the updater gives a whole check (three requests of 30 s each).
const CHECK_LIMIT: Duration = Duration::from_secs(120);
/// Longer than the updater gives a download (5 minutes).
const DOWNLOAD_LIMIT: Duration = Duration::from_secs(360);

/// The user's yes, read from the settings file just before the updater starts. It can't be
/// made any other way.
pub struct Consent(());

impl Consent {
    /// The yes in the settings `file`: none unless it can be read and says `on`.
    pub fn read(file: Option<&Path>) -> Option<Consent> {
        let text = std::fs::read_to_string(file?).ok()?;
        let general = snip_settings::read(&text).ok()?.settings.general;
        (general.online == Online::On).then_some(Consent(()))
    }
}

/// An updater that was started.
pub trait Running: Send {
    /// Its exit code once it has ended (`None` inside: it was ended from outside).
    fn exit(&mut self) -> Option<Option<i32>>;
    /// Ends one that no longer answers.
    fn kill(&mut self);
}

/// The updater. Each call may block: off the UI thread.
pub trait Helper: Send + Sync {
    /// Starts one job. The one place that starts the updater.
    fn start(&self, job: Job, consent: Consent) -> io::Result<Box<dyn Running>>;
    /// The running job's state; `None` when none answers.
    fn status(&self) -> Option<State>;
    /// Cancels the running job: `Cancelled` when accepted, else its state.
    fn cancel(&self) -> Option<State>;
    /// Cancel a newly completed download after the helper has closed its pipe.
    fn discard(&self, _transfer: i64) {}
    /// How the last job ended.
    fn last(&self) -> Option<State>;
    /// The last job with any offer it left in place.
    fn snapshot(&self) -> Option<Snapshot> {
        self.last().map(Snapshot::from)
    }
    /// When GitHub was last asked, in seconds since 1970.
    fn last_checked(&self) -> Option<u64>;
    /// Now, in seconds since 1970.
    fn now(&self) -> u64;
    /// Opens a web address in the user's browser.
    fn open(&self, address: &str);
}

/// `facet-update.exe`, beside this program.
struct FacetUpdate;

impl Running for Child {
    fn exit(&mut self) -> Option<Option<i32>> {
        match self.try_wait() {
            Ok(None) => None,
            Ok(Some(status)) => Some(status.code()),
            Err(_) => Some(None),
        }
    }

    fn kill(&mut self) {
        let _ = Child::kill(self);
        let _ = self.wait();
    }
}

impl Helper for FacetUpdate {
    fn start(&self, job: Job, _: Consent) -> io::Result<Box<dyn Running>> {
        Ok(Box::new(snip_update::start(job)?))
    }

    fn status(&self) -> Option<State> {
        snip_update::status().ok()
    }

    fn cancel(&self) -> Option<State> {
        snip_update::cancel().ok()
    }

    fn discard(&self, transfer: i64) {
        if let Err(reason) = snip_update::discard_download(transfer) {
            warn!("updates: cannot discard cancelled download: {reason:?}");
        }
    }

    fn last(&self) -> Option<State> {
        snip_update::last()
    }

    fn snapshot(&self) -> Option<Snapshot> {
        snip_update::snapshot()
    }

    fn last_checked(&self) -> Option<u64> {
        snip_update::last_checked()
    }

    fn now(&self) -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs())
    }

    fn open(&self, address: &str) {
        if let Err(e) = snip_win::open_address(address) {
            warn!("updates: cannot open the website: {e}");
        }
    }
}

/// What failed, as far as the words go.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failed {
    /// Looking for a new version. Shown in Settings only.
    Check,
    /// A download that broke off.
    Download,
    /// A download the disk had no room for.
    Disk,
    /// A download that isn't what Facet's makers signed; the updater deleted it.
    Damaged,
    /// The installation.
    Install,
}

/// What there is to say about updates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Now {
    /// The switch is off, or nobody answered yet.
    Off,
    /// Allowed, and nothing known.
    Unknown,
    /// This is the newest version.
    UpToDate,
    /// The user asked, and the updater looks.
    Checking,
    /// A new version can be downloaded; its size in bytes, if known.
    Available {
        /// The new version.
        version: SharedString,
        /// The download's size in bytes.
        size: Option<u64>,
    },
    /// It is on its way.
    Downloading {
        /// The new version.
        version: SharedString,
        /// Bytes so far.
        received: u64,
        /// Bytes in all.
        size: u64,
    },
    /// It is on the disk, verified.
    Ready {
        /// The new version.
        version: SharedString,
    },
    /// The installation waits for a recording to end.
    WaitingForRecording {
        /// The new version.
        version: SharedString,
    },
    /// The installation waits for a picture to be saved or closed.
    WaitingForPicture {
        /// The new version.
        version: SharedString,
    },
    /// Setup runs.
    Installing {
        /// The new version.
        version: SharedString,
    },
    /// Something the user should know failed.
    Failed(Failed),
}

/// Bytes as whole megabytes, as Windows counts them.
fn megabytes(bytes: u64) -> u64 {
    bytes.saturating_add(1 << 19) >> 20
}

/// "A 22 MB download.", "An 8 MB download."
fn size_line(size: u64) -> SharedString {
    let mb = megabytes(size).max(1);
    let an = matches!(mb, 8 | 11 | 18 | 80..=89 | 800..=899);
    format!("{} {mb} MB download.", if an { "An" } else { "A" }).into()
}

impl Now {
    /// Whether both say the same but for how far a download is: the one replaces the other in
    /// place, with no fade.
    pub fn same_kind(&self, other: &Now) -> bool {
        match (self, other) {
            (Now::Downloading { version: a, .. }, Now::Downloading { version: b, .. }) => a == b,
            _ => self == other,
        }
    }

    /// The bold words.
    pub fn title(&self) -> SharedString {
        match self {
            Now::Off | Now::Unknown => "Updates".into(),
            Now::UpToDate => "Facet is up to date".into(),
            Now::Checking => "Looking for a new version".into(),
            Now::Available { version, .. } => format!("Facet {version} is out").into(),
            Now::Downloading { version, .. } => format!("Downloading Facet {version}").into(),
            Now::Ready { version } => format!("Facet {version} is ready to install").into(),
            Now::WaitingForRecording { version } => {
                format!("Facet {version} installs when your recording ends").into()
            }
            Now::WaitingForPicture { .. } => "Save or close your open pictures first".into(),
            Now::Installing { version } => format!("Installing Facet {version}").into(),
            Now::Failed(Failed::Check) => "Couldn\u{2019}t look for a new version".into(),
            Now::Failed(Failed::Download | Failed::Disk) => "The download stopped".into(),
            Now::Failed(Failed::Damaged) => "The download was damaged".into(),
            Now::Failed(Failed::Install) => "The new version wasn\u{2019}t installed".into(),
        }
    }

    /// The sentence after them, as Home's bar shows it; empty where Settings says when Facet
    /// last looked.
    pub fn line(&self) -> SharedString {
        match self {
            Now::Off => {
                "Facet doesn\u{2019}t look for updates. This opens its website in your browser."
                    .into()
            }
            Now::Unknown | Now::UpToDate | Now::Checking => "".into(),
            Now::Available { size, .. } => size.map_or_else(|| "".into(), size_line),
            Now::Downloading { received, size, .. } => {
                let all = megabytes(*size).max(1);
                format!("{} of {all} MB", megabytes(*received).min(all)).into()
            }
            Now::Ready { .. } => "Facet closes for a few seconds, then opens again.".into(),
            Now::WaitingForRecording { .. } => {
                "It waits by itself. An open clip counts too.".into()
            }
            Now::WaitingForPicture { version } => {
                format!("Close any pins. Facet {version} installs after that.").into()
            }
            Now::Installing { .. } => "Facet opens again in a moment.".into(),
            Now::Failed(Failed::Check) => {
                "Check the connection. Facet tries again tomorrow.".into()
            }
            Now::Failed(Failed::Download) => {
                "Nothing was installed. Check the connection, then try again.".into()
            }
            Now::Failed(Failed::Disk) => {
                "Nothing was installed. Make room on the disk, then try again.".into()
            }
            Now::Failed(Failed::Damaged) => "Facet deleted it. Nothing was installed.".into(),
            Now::Failed(Failed::Install) => concat!(
                "This is still Facet ",
                env!("CARGO_PKG_VERSION"),
                ". Try again in a moment."
            )
            .into(),
        }
    }

    /// How far a download is, 0 to 1.
    pub fn progress(&self) -> Option<f32> {
        match self {
            Now::Downloading { received, size, .. } => {
                Some((*received as f64 / (*size).max(1) as f64).clamp(0.0, 1.0) as f32)
            }
            _ => None,
        }
    }
}

/// The three numbers of a version as Facet's releases carry it ("0.7.1"), and nothing else.
fn version_parts(version: &str) -> Option<[u32; 3]> {
    let mut parts = version.split('.').map(|part| {
        let plain =
            part.bytes().all(|b| b.is_ascii_digit()) && (part.len() == 1 || !part.starts_with('0'));
        plain.then(|| part.parse().ok()).flatten()
    });
    let version = [parts.next()??, parts.next()??, parts.next()??];
    parts.next().is_none().then_some(version)
}

/// A version newer than this one, checked, for the words and the address made of it.
fn newer(version: &str) -> Option<SharedString> {
    let this = version_parts(env!("CARGO_PKG_VERSION"))?;
    (version_parts(version)? > this).then(|| version.to_owned().into())
}

/// The release page of `version`; `None` for anything that is no plain version number.
pub fn release_page(version: &str) -> Option<String> {
    let [a, b, c] = version_parts(version)?;
    Some(format!(
        "https://github.com/candygoogy/facet/releases/tag/v{a}.{b}.{c}"
    ))
}

/// "Last checked today at 9:12", from the date and time of the look, today's date and
/// yesterday's.
fn checked_line(at: &(String, String), today: &str, yesterday: &str) -> SharedString {
    let (date, time) = at;
    if date == today {
        format!("Last checked today at {time}").into()
    } else if date == yesterday {
        format!("Last checked yesterday at {time}").into()
    } else {
        format!("Last checked on {date} at {time}").into()
    }
}

/// Before Facet has ever looked.
const NOT_CHECKED: &str = "Not checked yet";

/// What the updater was started for, which says what its end means.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Work {
    /// The once-a-day look: silent.
    Daily,
    Check,
    Download(SharedString),
    Install(SharedString),
    /// One found running as this program started, begun by an earlier copy of it, until its
    /// state tells which.
    Found,
}

impl Work {
    fn from_failure(failed: &FailedJob, offer: Option<&Offer>) -> Option<Self> {
        let current = env!("CARGO_PKG_VERSION");
        let target = |version: &str| {
            let offer = offer.filter(|o| o.version == version)?;
            Some(offer.version.clone())
        };
        Some(match failed {
            FailedJob::Daily { version } if version == current => Work::Daily,
            FailedJob::Check { version } if version == current => Work::Check,
            // A redundant download cannot turn Try again into an Install click.
            FailedJob::Download { version } if !offer?.ready => Work::Download(target(version)?),
            FailedJob::Install { version } => Work::Install(target(version)?),
            _ => return None,
        })
    }

    fn job(&self) -> Option<Job> {
        Some(match self {
            Work::Daily => Job::Daily,
            Work::Check => Job::Check,
            Work::Download(v) => Job::Download(v.to_string()),
            Work::Install(v) => Job::Install(v.to_string()),
            Work::Found => return None,
        })
    }

    /// What it means that this job failed for `reason` (`None`: it ended without a word).
    fn failed(&self, reason: Option<Failure>) -> Failed {
        match (self, reason) {
            (Work::Daily | Work::Check, _) => Failed::Check,
            (_, Some(Failure::Hash | Failure::Signature | Failure::TooLarge)) => Failed::Damaged,
            (Work::Install(_), _) | (_, Some(Failure::Install)) => Failed::Install,
            (Work::Download(_), Some(Failure::Disk)) => Failed::Disk,
            (Work::Download(_), _) => Failed::Download,
            // A helper that broke off before identifying its job.
            (Work::Found, _) => Failed::Check,
        }
    }
}

/// The new version last heard of.
struct Offer {
    version: SharedString,
    size: Option<u64>,
    /// It is downloaded.
    ready: bool,
}

impl Offer {
    fn now(&self) -> Now {
        let version = self.version.clone();
        if self.ready {
            Now::Ready { version }
        } else {
            Now::Available {
                version,
                size: self.size,
            }
        }
    }
}

/// The job under way.
struct Run {
    task: Work,
    /// Do not discard an earlier completed download left by a different job.
    began: i64,
    /// The user cancelled it, or turned the switch off.
    cancel: bool,
}

/// What Facet knows about its updates. See the module's documentation.
pub struct Updates {
    helper: Arc<dyn Helper>,
    /// The settings file, which [`Consent`] is read from.
    file: Option<PathBuf>,
    allowed: bool,
    /// Neither Home nor Settings may restore an old yes while saving Off.
    pub(crate) off_pending: bool,
    /// The version "Not now" put away in Home.
    not_now: SharedString,
    now: Now,
    offer: Option<Offer>,
    /// What Try again does after a failure.
    again: Option<Work>,
    /// The failure shown followed the user's own click (or an installation, always one).
    clicked: bool,
    checked: Option<u64>,
    checked_text: SharedString,
    run: Option<Run>,
    /// The once-a-day look waits for its quiet moment.
    waiting: Option<Task<()>>,
    /// When this copy last started the once-a-day look: a disk that can't keep the updater's
    /// own time must not start it at every turn.
    looked: Option<u64>,
}

/// The program's one [`Updates`].
struct Shared(Entity<Updates>);

impl Global for Shared {}

/// The program's updates, made the first time they are asked for.
pub fn shared(cx: &mut App) -> Entity<Updates> {
    if !cx.has_global::<Shared>() {
        share(Arc::new(FacetUpdate), cx);
    }
    cx.global::<Shared>().0.clone()
}

/// Makes the program's updates with `helper` as the updater: tests give a stand-in, before
/// any window is made.
pub fn share(helper: Arc<dyn Helper>, cx: &mut App) {
    let updates = cx.new(|_| Updates::new(helper));
    cx.set_global(Shared(updates));
}

impl Updates {
    fn new(helper: Arc<dyn Helper>) -> Updates {
        Updates {
            helper,
            file: None,
            allowed: false,
            off_pending: false,
            not_now: SharedString::default(),
            now: Now::Off,
            offer: None,
            again: None,
            clicked: false,
            checked: None,
            checked_text: NOT_CHECKED.into(),
            run: None,
            waiting: None,
            looked: None,
        }
    }

    /// What Settings shows.
    pub fn now(&self) -> &Now {
        &self.now
    }

    /// What Home's bar shows, if anything: a new version not put away, its download and
    /// installation, and failures the user's own click led to. A look, and one that failed,
    /// leaves the news it follows.
    pub fn bar(&self) -> Option<Now> {
        let news = || {
            let offer = self.offer.as_ref()?;
            (offer.version != self.not_now).then(|| offer.now())
        };
        match &self.now {
            Now::Off | Now::Unknown | Now::UpToDate => None,
            Now::Checking | Now::Failed(Failed::Check) => news(),
            Now::Available { .. } | Now::Ready { .. } => news(),
            Now::Failed(_) if !self.clicked => news(),
            now => Some(now.clone()),
        }
    }

    /// When Facet last looked, in words.
    pub fn checked_text(&self) -> SharedString {
        self.checked_text.clone()
    }

    /// "Not now" for `version`: Home says no more of it.
    pub(crate) fn put_away(&mut self, version: SharedString, cx: &mut Context<Self>) {
        self.not_now = version;
        cx.notify();
    }

    /// Takes the switch and "Not now" as the settings file has them.
    pub(crate) fn follow(&mut self, store: &SettingsStore, cx: &mut Context<Self>) {
        let general = &store.saved().general;
        // Both: a switch just turned off is off before the file has it, and one just turned
        // on is on only once the file has it.
        let allowed = !self.off_pending
            && general.online == Online::On
            && store.get().general.online == Online::On;
        if !allowed && !self.allowed {
            return;
        }
        self.file = store.path();
        if self.not_now != general.update_not_now.as_str() {
            self.not_now = general.update_not_now.clone().into();
            cx.notify();
        }
        if allowed == self.allowed {
            return;
        }
        if allowed {
            self.allowed = true;
            self.set_now(Now::Unknown, cx);
            self.catch_up(cx);
        } else {
            self.stop(cx);
        }
    }

    /// The switch goes off: at once, before the settings file has it. A job under way is
    /// cancelled, including when the write itself fails.
    pub(crate) fn stop(&mut self, cx: &mut Context<Self>) {
        let allowed = std::mem::replace(&mut self.allowed, false);
        self.waiting = None;
        self.offer = None;
        self.again = None;
        if let Some(run) = &mut self.run {
            run.cancel = true;
        } else if allowed {
            // One an earlier copy of this program left running may not have been seen yet.
            let helper = Arc::clone(&self.helper);
            cx.background_executor()
                .spawn(async move { drop(helper.cancel()) })
                .detach();
        }
        self.set_now(Now::Off, cx);
    }

    fn set_now(&mut self, now: Now, cx: &mut Context<Self>) {
        if self.now != now {
            self.now = now;
            cx.notify();
        }
    }

    /// Reads how the last job ended and when Facet last looked, and follows a job that an
    /// earlier copy of this program left running.
    fn catch_up(&mut self, cx: &mut Context<Self>) {
        // The job the switch cancelled as it went off is still ending; its end comes here.
        if self.run.is_some() {
            return;
        }
        let helper = Arc::clone(&self.helper);
        let reader = Arc::clone(&self.helper);
        cx.spawn(async move |me, cx| {
            let (live, last, checked) = cx
                .background_executor()
                .spawn(async move { (helper.status(), helper.snapshot(), helper.last_checked()) })
                .await;
            let _ = me.update(cx, |m, cx| {
                if !m.allowed || m.run.is_some() {
                    return;
                }
                m.set_checked(checked, cx);
                if let Some(live) = live {
                    if let Some(last) = &last {
                        m.restore_offer(last);
                    }
                    m.watch(Work::Found, cx);
                    if !matches!(live, State::Failed { .. }) {
                        m.report(&Work::Found, live, cx);
                    }
                } else if let Some(last) = last {
                    m.clicked = false;
                    m.ended(&Work::Found, Some(last), cx);
                }
            });
            setup_runs(&me, &reader, cx).await;
        })
        .detach();
    }

    /// Says when Facet last looked, in today's words.
    fn set_checked(&mut self, checked: Option<u64>, cx: &mut Context<Self>) {
        self.checked = checked;
        let now = self.helper.now();
        let date = |at: u64| snip_win::local_date_time(at).map(|(date, _)| date);
        let text = checked
            .and_then(snip_win::local_date_time)
            .zip(date(now))
            .map_or_else(
                || NOT_CHECKED.into(),
                |(at, today)| {
                    let yesterday = date(now.saturating_sub(DAY)).unwrap_or_default();
                    checked_line(&at, &today, &yesterday)
                },
            );
        if self.checked_text != text {
            self.checked_text = text;
            cx.notify();
        }
    }

    /// One of Facet's windows came to the front: looks for a new version if a day has passed,
    /// once the window has stayed there for [`QUIET`] and while nothing is recorded.
    pub(crate) fn window_in_front(&mut self, core: &Arc<dyn CoreLink>, cx: &mut Context<Self>) {
        if !self.allowed {
            return;
        }
        self.set_checked(self.checked, cx);
        if self.run.is_some() || self.waiting.is_some() {
            return;
        }
        let core = Arc::clone(core);
        let helper = Arc::clone(&self.helper);
        let looked = self.looked;
        self.waiting = Some(cx.spawn(async move |me, cx| {
            cx.background_executor().timer(QUIET).await;
            let in_front = cx.update(|cx| cx.active_window().is_some());
            let due = in_front
                && cx
                    .background_executor()
                    .spawn(async move {
                        let now = helper.now();
                        let past = |at: u64| snip_update::due(now, at);
                        looked.is_none_or(past)
                            && helper.last_checked().is_none_or(past)
                            && matches!(
                                core.status(),
                                Some(Reply::Status {
                                    recording: false,
                                    ..
                                })
                            )
                    })
                    .await;
            let _ = me.update(cx, |m, cx| {
                m.waiting = None;
                if due && cx.active_window().is_some() && m.allowed && m.run.is_none() {
                    m.looked = Some(m.helper.now());
                    m.start(Work::Daily, cx);
                }
            });
        }));
    }

    /// "Check for updates": asks GitHub, or opens the website while the switch is off.
    pub fn check(&mut self, cx: &mut Context<Self>) {
        if !self.allowed {
            self.open(WEBSITE.to_owned(), cx);
        } else if self.start(Work::Check, cx) {
            self.set_now(Now::Checking, cx);
        }
    }

    /// "Download".
    pub fn download(&mut self, cx: &mut Context<Self>) {
        if let Some(offer) = &self.offer {
            self.begin(Work::Download(offer.version.clone()), cx);
        }
    }

    /// "Install".
    pub fn install(&mut self, cx: &mut Context<Self>) {
        if let Some(offer) = self.offer.as_ref().filter(|o| o.ready) {
            self.begin(Work::Install(offer.version.clone()), cx);
        }
    }

    /// "Try again", after a failure.
    pub fn try_again(&mut self, cx: &mut Context<Self>) {
        match self.again.clone() {
            Some(task @ (Work::Download(_) | Work::Install(_))) => self.begin(task, cx),
            _ => self.check(cx),
        }
    }

    /// "Cancel": the running download or a waiting installation.
    pub fn cancel(&mut self, _: &mut Context<Self>) {
        if let Some(run) = &mut self.run {
            run.cancel = true;
        }
    }

    /// "See what's new": the release page.
    pub fn show_news(&mut self, cx: &mut Context<Self>) {
        if let Some(page) = self.offer.as_ref().and_then(|o| release_page(&o.version)) {
            self.open(page, cx);
        }
    }

    fn open(&self, address: String, cx: &mut Context<Self>) {
        let helper = Arc::clone(&self.helper);
        cx.background_executor()
            .spawn(async move { helper.open(&address) })
            .detach();
    }

    fn begin(&mut self, task: Work, cx: &mut Context<Self>) {
        if !self.start(task.clone(), cx) {
            return;
        }
        // A download says so from the click on. An installation may have to wait first, which
        // the updater tells within a moment: until then what shows stays.
        if let (Work::Download(version), Some(size)) =
            (task, self.offer.as_ref().and_then(|o| o.size))
        {
            self.set_now(
                Now::Downloading {
                    version,
                    received: 0,
                    size,
                },
                cx,
            );
        }
    }

    /// Starts the updater on `task`; false while the switch is off or a job runs.
    fn start(&mut self, task: Work, cx: &mut Context<Self>) -> bool {
        if !self.allowed || self.run.is_some() {
            return false;
        }
        self.clicked = task != Work::Daily;
        self.waiting = None;
        self.watch(task, cx);
        true
    }

    /// Runs `task` (or follows the one found running) to its end.
    fn watch(&mut self, task: Work, cx: &mut Context<Self>) {
        self.run = Some(Run {
            task: task.clone(),
            began: snip_ipc::update::counter(),
            cancel: false,
        });
        let helper = Arc::clone(&self.helper);
        let file = self.file.clone();
        cx.spawn(async move |me, cx| {
            let running = match task.job() {
                None => None,
                Some(job) => {
                    let helper = Arc::clone(&helper);
                    let started = cx
                        .background_executor()
                        .spawn(async move {
                            let consent = Consent::read(file.as_deref())?;
                            Some(helper.start(job, consent))
                        })
                        .await;
                    match started {
                        Some(Ok(running)) => Some(running),
                        Some(Err(e)) => {
                            warn!("updates: cannot start the updater: {e}");
                            let _ = me.update(cx, |m, cx| m.finish(None, cx));
                            return;
                        }
                        // No yes in the file any more: the switch is off.
                        None => {
                            let _ = me.update(cx, |m, cx| {
                                m.run = None;
                                m.stop(cx);
                            });
                            return;
                        }
                    }
                }
            };
            let end = follow(&me, &helper, &task, running, cx).await;
            let reader = Arc::clone(&helper);
            let (last, checked) = cx
                .background_executor()
                .spawn(async move { (reader.snapshot(), reader.last_checked()) })
                .await;
            let end = match end {
                End::Said => last,
                End::Failed => last.filter(|s| matches!(s.state, State::Failed { .. })),
                End::Broken => None,
            };
            let _ = me.update(cx, |m, cx| {
                m.set_checked(checked, cx);
                m.finish(end, cx);
            });
            setup_runs(&me, &helper, cx).await;
        })
        .detach();
    }

    /// The updater has ended; `end` is what it left, `None` when it left nothing.
    fn finish(&mut self, end: Option<Snapshot>, cx: &mut Context<Self>) {
        // The helper may have exited between polls. Keep the run occupied
        // until its own staged bytes have gone, including across off/on.
        if let Some(Run {
            task,
            began,
            cancel: true,
        }) = &self.run
            && let Some(Snapshot {
                state: State::Ready { version },
                transfer: Some(id),
                ..
            }) = &end
            && id >= began
            && (matches!(task, Work::Found)
                || matches!(task, Work::Download(target) if *target == version.as_str()))
        {
            let id = *id;
            let helper = Arc::clone(&self.helper);
            cx.spawn(async move |me, cx| {
                cx.background_executor()
                    .spawn(async move { helper.discard(id) })
                    .await;
                let _ = me.update(cx, |m, cx| {
                    m.finish(Some(Snapshot::from(State::Cancelled)), cx)
                });
            })
            .detach();
            return;
        }
        let Some(Run { task, cancel, .. }) = self.run.take() else {
            return;
        };
        if !self.allowed {
            return;
        }
        if cancel && self.now == Now::Unknown {
            // The switch went off and on again while the job was ending.
            self.catch_up(cx);
            return;
        }
        // Cancelled, unless it was done first.
        let done = matches!(
            end.as_ref().map(|saved| &saved.state),
            Some(State::Ready { .. } | State::Installing { .. } | State::UpToDate { .. })
        );
        let end = if cancel && !done {
            Some(Snapshot::from(State::Cancelled))
        } else {
            end
        };
        self.ended(&task, end, cx);
    }

    fn ended(&mut self, task: &Work, end: Option<Snapshot>, cx: &mut Context<Self>) {
        let Some(saved) = end else {
            return self.failed(task, None, cx);
        };
        self.restore_offer(&saved);
        if let (State::Failed { reason }, Some(failed)) = (&saved.state, &saved.failed) {
            let Some(origin) = Work::from_failure(failed, self.offer.as_ref()) else {
                self.set_now(self.offer.as_ref().map_or(Now::Unknown, Offer::now), cx);
                return;
            };
            if *task != Work::Found && *task != origin {
                // This job exited before it could replace an older failure.
                return self.failed(task, None, cx);
            }
            return self.failed(&origin, Some(*reason), cx);
        }
        self.report(task, saved.state, cx);
    }

    /// Shows what the updater said of `task`.
    fn report(&mut self, task: &Work, state: State, cx: &mut Context<Self>) {
        if !self.allowed {
            return;
        }
        // Nothing but a version newer than this one is news, whatever the cache holds.
        let known = match &state {
            State::Available { version, .. }
            | State::Downloading { version, .. }
            | State::Ready { version }
            | State::WaitingForRecording { version }
            | State::WaitingForPicture { version }
            | State::Installing { version } => match newer(version) {
                Some(version) => version,
                None => {
                    self.offer = None;
                    self.set_now(Now::Unknown, cx);
                    return;
                }
            },
            _ => SharedString::default(),
        };
        let version = known.clone();
        let now = match state {
            // The once-a-day look says nothing until it has news.
            State::Checking if *task == Work::Daily => return,
            State::Checking => Now::Checking,
            State::UpToDate { .. } => {
                self.offer = None;
                Now::UpToDate
            }
            State::Available { size, .. } => {
                self.heard_of(known, Some(size), false);
                Now::Available {
                    version,
                    size: Some(size),
                }
            }
            State::Downloading { received, size, .. } => {
                self.found(Work::Download(version.clone()));
                self.heard_of(known, Some(size), false);
                Now::Downloading {
                    version,
                    received,
                    size,
                }
            }
            State::Ready { .. } => {
                self.heard_of(known, None, true);
                Now::Ready { version }
            }
            State::WaitingForRecording { .. } => {
                self.found(Work::Install(version.clone()));
                self.heard_of(known, None, true);
                Now::WaitingForRecording { version }
            }
            State::WaitingForPicture { .. } => {
                self.found(Work::Install(version.clone()));
                self.heard_of(known, None, true);
                Now::WaitingForPicture { version }
            }
            State::Installing { .. } => {
                self.found(Work::Install(version.clone()));
                self.heard_of(known, None, true);
                Now::Installing { version }
            }
            State::Failed {
                reason: Failure::Cancelled,
            }
            | State::Cancelled => self.offer.as_ref().map_or(Now::Unknown, Offer::now),
            State::Failed { reason } => return self.failed(task, Some(reason), cx),
        };
        self.set_now(now, cx);
    }

    /// A job found running turns out to be `task`, which only a click starts.
    fn found(&mut self, task: Work) {
        if let Some(run) = &mut self.run
            && run.task == Work::Found
        {
            run.task = task;
            self.clicked = true;
        }
    }

    fn restore_offer(&mut self, saved: &Snapshot) {
        if let Some(known) = &saved.offer
            && let Some(version) = newer(&known.version)
        {
            self.heard_of(version, Some(known.size), known.ready);
        }
    }

    /// Notes the new version; its size stays known where the updater doesn't repeat it.
    fn heard_of(&mut self, version: SharedString, size: Option<u64>, ready: bool) {
        let size = size.or_else(|| {
            self.offer
                .as_ref()
                .filter(|o| o.version == version)
                .and_then(|o| o.size)
        });
        self.offer = Some(Offer {
            version,
            size,
            ready,
        });
    }

    fn failed(&mut self, task: &Work, reason: Option<Failure>, cx: &mut Context<Self>) {
        warn!("updates: {task:?} failed: {reason:?}");
        let what = task.failed(reason);
        // The once-a-day look that failed leaves the news there is.
        if *task == Work::Daily
            && let Some(offer) = &self.offer
        {
            let now = offer.now();
            self.set_now(now, cx);
            return;
        }
        if what == Failed::Damaged
            && let Some(offer) = &mut self.offer
        {
            offer.ready = false;
        }
        self.clicked |= what == Failed::Install;
        let version = self.offer.as_ref().map(|o| (o.version.clone(), o.ready));
        self.again = match (reason, version) {
            // The release changed under the offer: only a new look helps.
            (Some(Failure::Changed | Failure::InvalidRelease | Failure::NotNewer), _) => None,
            (_, Some((version, true))) if what == Failed::Install => Some(Work::Install(version)),
            (_, Some((version, _))) => Some(Work::Download(version)),
            (_, None) => None,
        }
        .filter(|_| what != Failed::Check);
        self.set_now(Now::Failed(what), cx);
    }
}

/// How a job ended.
enum End {
    /// The updater ended well: what it left counts.
    Said,
    /// It ended with an error; only a failure it left counts.
    Failed,
    /// It ended without a word, stopped answering, or never got to work.
    Broken,
}

/// Asks the running updater for its state until it ends, cancelling it when asked to.
async fn follow(
    me: &gpui::WeakEntity<Updates>,
    helper: &Arc<dyn Helper>,
    task: &Work,
    mut running: Option<Box<dyn Running>>,
    cx: &mut AsyncApp,
) -> End {
    let began = cx.background_executor().now();
    let mut heard = began;
    let mut installing = false;
    loop {
        let Ok((cancel, windows)) = me.update(cx, |m, cx| {
            let cancel = m.run.as_ref().is_some_and(|r| r.cancel);
            (cancel, !cx.windows().is_empty())
        }) else {
            return End::Broken;
        };
        let asker = Arc::clone(helper);
        let (state, exit, back) = cx
            .background_executor()
            .spawn(async move {
                let state = if cancel {
                    asker.cancel()
                } else {
                    asker.status()
                };
                let exit = running.as_mut().map(|r| r.exit());
                (state, exit, running)
            })
            .await;
        running = back;
        let now = cx.background_executor().now();
        let said = state.is_some();
        if let Some(state) = state {
            heard = now;
            installing = matches!(state, State::Installing { .. });
            // A cancelled job shows as such once it has ended, so the next can start then.
            // Only the saved result identifies which job and version failed.
            if (!cancel || installing) && !matches!(state, State::Failed { .. }) {
                let _ = me.update(cx, |m, cx| m.report(task, state, cx));
            }
        }
        match exit {
            Some(Some(Some(0 | 3))) => return End::Said,
            // Another updater holds the cache: a job of an earlier copy, followed to its end,
            // or one of another Windows session, which can't be.
            Some(Some(Some(2))) if said => running = None,
            Some(Some(Some(2))) => return End::Broken,
            Some(Some(Some(1))) => return End::Failed,
            Some(Some(_)) => return End::Broken,
            Some(None) => {}
            // One this copy did not start: gone once it no longer answers.
            None if now.saturating_duration_since(heard) >= POLL_SLOW => return End::Said,
            None => {}
        }
        if stuck(task, began, heard, now) && !installing {
            warn!("updates: the updater stopped answering");
            if let Some(mut running) = running {
                cx.background_executor()
                    .spawn(async move { running.kill() })
                    .await;
            }
            return End::Broken;
        }
        let pause = if windows || cancel { POLL } else { POLL_SLOW };
        cx.background_executor().timer(pause).await;
    }
}

/// Whether a job heard of last at `heard` has stopped working, or takes longer than the
/// updater itself allows it.
fn stuck(task: &Work, began: Instant, heard: Instant, now: Instant) -> bool {
    let ran = now.saturating_duration_since(began);
    now.saturating_duration_since(heard) >= SILENT
        || match task {
            Work::Daily | Work::Check => ran >= CHECK_LIMIT,
            Work::Download(_) => ran >= DOWNLOAD_LIMIT,
            // An installation may wait for a recording for as long as it takes.
            Work::Install(_) | Work::Found => false,
        }
}

/// Setup has the job now, and closes this program before long. If it ends without doing so,
/// the version that still runs says that the installation failed.
async fn setup_runs(me: &gpui::WeakEntity<Updates>, helper: &Arc<dyn Helper>, cx: &mut AsyncApp) {
    while me
        .update(cx, |m, _| {
            m.run.is_none() && matches!(m.now, Now::Installing { .. })
        })
        .unwrap_or(false)
    {
        cx.background_executor().timer(POLL_SLOW).await;
        let reader = Arc::clone(helper);
        let last = cx
            .background_executor()
            .spawn(async move { reader.snapshot() })
            .await;
        let _ = me.update(cx, |m, cx| {
            if m.run.is_none() && matches!(m.now, Now::Installing { .. }) {
                m.ended(&Work::Found, last, cx);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::{Failed, Now, Work, checked_line, newer, release_page, size_line};
    use snip_update::Failure;

    /// The address opened is built from three checked numbers, whatever the cache says.
    #[test]
    fn a_release_page_needs_a_plain_version() {
        assert_eq!(
            release_page("0.7.1").as_deref(),
            Some("https://github.com/candygoogy/facet/releases/tag/v0.7.1")
        );
        for bad in [
            "",
            "0.7",
            "0.7.1.2",
            "v0.7.1",
            "0.7.1-rc",
            "0.7.01",
            "0..1",
            "0.7.1/../x",
            "+1.0.0",
            "0.7.1 ",
            "99999999999.0.0",
        ] {
            assert_eq!(release_page(bad), None, "{bad}");
        }
    }

    #[test]
    fn only_a_newer_version_is_news() {
        assert_eq!(newer("99.0.0").as_deref(), Some("99.0.0"));
        assert_eq!(newer(env!("CARGO_PKG_VERSION")), None);
        assert_eq!(newer("0.0.1"), None);
    }

    #[test]
    fn sizes_and_times_read_as_words() {
        assert_eq!(size_line(22 << 20), "A 22 MB download.");
        assert_eq!(size_line(11 << 20), "An 11 MB download.");
        assert_eq!(size_line(300_000), "A 1 MB download.");
        let at = ("27/12/2026".to_owned(), "9:12".to_owned());
        assert_eq!(
            checked_line(&at, "27/12/2026", "26/12/2026"),
            "Last checked today at 9:12"
        );
        assert_eq!(
            checked_line(&at, "28/12/2026", "27/12/2026"),
            "Last checked yesterday at 9:12"
        );
        assert_eq!(
            checked_line(&at, "30/12/2026", "29/12/2026"),
            "Last checked on 27/12/2026 at 9:12"
        );
        let half = Now::Downloading {
            version: "0.7.1".into(),
            received: 8 << 20,
            size: 22 << 20,
        };
        assert_eq!(half.line(), "8 of 22 MB");
    }

    /// Each failure takes the words of what the user asked for.
    #[test]
    fn a_failure_is_named_after_its_job() {
        let download = Work::Download("0.7.1".into());
        let install = Work::Install("0.7.1".into());
        assert_eq!(download.failed(Some(Failure::Network)), Failed::Download);
        assert_eq!(download.failed(None), Failed::Download);
        assert_eq!(download.failed(Some(Failure::Hash)), Failed::Damaged);
        assert_eq!(download.failed(Some(Failure::Disk)), Failed::Disk);
        assert_eq!(install.failed(Some(Failure::Hash)), Failed::Damaged);
        assert_eq!(install.failed(Some(Failure::Core)), Failed::Install);
        assert_eq!(install.failed(None), Failed::Install);
        assert_eq!(Work::Check.failed(Some(Failure::Signature)), Failed::Check);
        assert_eq!(Work::Found.failed(Some(Failure::Install)), Failed::Install);
    }
}
