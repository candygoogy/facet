//! A thread of its own that writes Core's remembered choices into the settings file, so the
//! read-edit-flush-rename of [`write_values`] never runs on the thread that hands a capture to
//! the clipboard. Edits are written in the order given, at once; the edits that arrive while
//! a write is under way are written together next, a later value of a key replacing an
//! earlier one. An edit the file does not take now (it is broken, held open or being
//! changed) is kept and tried again: [`RETRY_AFTER`], with the next edit, when
//! [`Flusher::retry`] says the file is good, and as the writer ends. [`Writer::flush`] waits
//! until every edit given is on disk or was refused; dropping the writer does the same. A
//! [`Flusher`] waits for it from elsewhere, for at most a given time (the session's end).

use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::Settings;
use crate::write::{Edit, WriteError, write_values};

/// When refused edits are tried again by themselves, each wait after the last try; after
/// these the thread sleeps until something asks.
const RETRY_AFTER: [Duration; 3] = [
    Duration::from_secs(1),
    Duration::from_secs(5),
    Duration::from_secs(30),
];

/// The check an edit's written file must pass ([`write_values`]'s `ok`).
type Check = Box<dyn Fn(&Settings) -> bool + Send>;

/// One edit waiting to be written.
struct Queued {
    edit: Edit,
    ok: Check,
}

#[derive(Default)]
struct State {
    queue: Vec<Queued>,
    /// Edits the file did not take, oldest first.
    refused: Vec<Queued>,
    /// How many of [`RETRY_AFTER`]'s waits are over.
    waited: usize,
    /// A batch is being written.
    busy: bool,
    /// The writer is dropped: the thread writes what is left and ends.
    closing: bool,
    /// The thread has ended (or never started): nothing more gets written.
    ended: bool,
}

struct Shared {
    state: Mutex<State>,
    changed: Condvar,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Waits until every edit given so far is written (or has failed), the thread has
    /// ended, or `cap` has passed. Whether everything given was written.
    fn wait_written(&self, cap: Option<Duration>) -> bool {
        let deadline = cap.map(|c| Instant::now() + c);
        let mut state = self.lock();
        loop {
            let pending = state.busy || !state.queue.is_empty();
            if !pending || state.ended {
                return !pending;
            }
            let wait = match deadline {
                Some(d) => match d.checked_duration_since(Instant::now()) {
                    Some(left) if !left.is_zero() => left,
                    _ => return false,
                },
                None => Duration::from_secs(1),
            };
            state = self
                .changed
                .wait_timeout(state, wait)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }
}

/// Marks the writer thread ended when it returns or unwinds.
struct Ended<'a>(&'a Shared);

impl Drop for Ended<'_> {
    fn drop(&mut self) {
        self.0.lock().ended = true;
        self.0.changed.notify_all();
    }
}

/// Waits for a [`Writer`]'s edits from anywhere, without owning it.
#[derive(Clone)]
pub struct Flusher(Arc<Shared>);

impl Flusher {
    /// Waits until every edit given so far is written, for at most `cap`. Whether all were.
    pub fn flush_within(&self, cap: Duration) -> bool {
        self.0.wait_written(Some(cap))
    }

    /// Queues the edits the file did not take once more, as it was just read well or this is
    /// the last chance. Whether there were any.
    pub fn retry(&self) -> bool {
        let mut state = self.0.lock();
        if state.refused.is_empty() || state.ended {
            return false;
        }
        let newer = std::mem::take(&mut state.queue);
        state.queue = std::mem::take(&mut state.refused);
        state.queue.extend(newer);
        self.0.changed.notify_all();
        true
    }
}

/// The settings file's background writer.
pub struct Writer {
    path: PathBuf,
    shared: Arc<Shared>,
    /// `None` when the thread could not be started: each edit is then written at once.
    thread: Option<JoinHandle<()>>,
}

impl Writer {
    /// Starts the writer of the settings file at `path`.
    pub fn start(path: PathBuf) -> Writer {
        let shared = Arc::new(Shared {
            state: Mutex::new(State::default()),
            changed: Condvar::new(),
        });
        let thread = {
            let (shared, path) = (Arc::clone(&shared), path.clone());
            std::thread::Builder::new()
                .name("snip-settings-write".into())
                .spawn(move || {
                    let _ended = Ended(&shared);
                    run(&shared, &path);
                })
        };
        let thread = match thread {
            Ok(t) => Some(t),
            Err(e) => {
                tracing::warn!("settings: no writer thread ({e}); writing on the caller's");
                shared.lock().ended = true;
                None
            }
        };
        Writer {
            path,
            shared,
            thread,
        }
    }

    /// Writes `edit` into the settings file soon, only if the file then reads back with
    /// `ok`; returns at once. A failure is logged with the key.
    pub fn write(&self, edit: Edit, ok: impl Fn(&Settings) -> bool + Send + 'static) {
        if self.thread.is_none() {
            let _ = write_batch(
                &self.path,
                vec![Queued {
                    edit,
                    ok: Box::new(ok),
                }],
            );
            return;
        }
        self.shared.lock().queue.push(Queued {
            edit,
            ok: Box::new(ok),
        });
        self.shared.changed.notify_all();
    }

    /// Waits until every edit given so far is written (or has failed).
    pub fn flush(&self) {
        self.shared.wait_written(None);
    }

    /// A handle that waits for this writer's edits ([`Flusher::flush_within`]).
    pub fn flusher(&self) -> Flusher {
        Flusher(Arc::clone(&self.shared))
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        // The edits already given are written first.
        self.shared.lock().closing = true;
        self.shared.changed.notify_all();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// The writer thread: takes every edit waiting, writes them, and again, until closed.
fn run(shared: &Shared, path: &std::path::Path) {
    loop {
        let batch = {
            let mut state = shared.lock();
            while state.queue.is_empty() && !state.closing {
                let wait = RETRY_AFTER
                    .get(state.waited)
                    .filter(|_| !state.refused.is_empty());
                let Some(wait) = wait else {
                    state = shared
                        .changed
                        .wait(state)
                        .unwrap_or_else(PoisonError::into_inner);
                    continue;
                };
                let (woken, over) = shared
                    .changed
                    .wait_timeout(state, *wait)
                    .unwrap_or_else(PoisonError::into_inner);
                state = woken;
                if over.timed_out() {
                    state.waited += 1;
                    break;
                }
            }
            if !state.queue.is_empty() {
                state.waited = 0;
            }
            // The refused ones first: a later value of a key replaces them.
            let mut batch = std::mem::take(&mut state.refused);
            batch.append(&mut state.queue);
            if batch.is_empty() {
                return;
            }
            state.busy = true;
            batch
        };
        let refused = write_batch(path, batch);
        let mut state = shared.lock();
        state.busy = false;
        if !state.closing {
            state.refused = refused;
        }
        drop(state);
        shared.changed.notify_all();
    }
}

/// Writes `batch` in one go, a later edit of a key replacing an earlier one. When the
/// whole does not read back, each edit is tried alone, so one refused edit loses no other.
/// Returns those the file may take later; one that would not read back is dropped.
fn write_batch(path: &std::path::Path, batch: Vec<Queued>) -> Vec<Queued> {
    let mut batch = batch;
    // Only the last value of each key stays.
    let mut i = 0;
    while i < batch.len() {
        let key = key_of(&batch[i].edit);
        if batch[i + 1..].iter().any(|q| key_of(&q.edit) == key) {
            batch.remove(i);
        } else {
            i += 1;
        }
    }
    if batch.len() > 1 {
        let edits: Vec<Edit> = batch.iter().map(|q| q.edit.clone()).collect();
        match write_values(path, &edits, |s| batch.iter().all(|q| (q.ok)(s))) {
            Ok(_) => return Vec::new(),
            Err(WriteError::WouldNotRead) => {}
            Err(e) => {
                for q in &batch {
                    report(&q.edit, &e);
                }
                return batch;
            }
        }
    }
    batch.retain(
        |q| match write_values(path, std::slice::from_ref(&q.edit), &q.ok) {
            Ok(_) => false,
            Err(e) => {
                report(&q.edit, &e);
                !matches!(e, WriteError::WouldNotRead)
            }
        },
    );
    batch
}

fn key_of(edit: &Edit) -> (&'static str, &'static str) {
    match edit {
        Edit::Set { section, key, .. } | Edit::Remove { section, key } => (section, key),
    }
}

fn report(edit: &Edit, e: &WriteError) {
    let key = key_of(edit).1;
    match e {
        WriteError::Unreadable(_) => tracing::warn!(
            key,
            "settings: not written: the file exists but cannot be read"
        ),
        WriteError::Broken => {
            tracing::warn!(key, "settings: not written yet: the file is not valid TOML");
        }
        WriteError::Changed => {
            tracing::warn!(key, "settings: not written yet: the file keeps changing");
        }
        WriteError::WouldNotRead => {
            tracing::warn!(key, "settings: not written: the file would not read back");
        }
        WriteError::Io(e) => tracing::warn!(key, "settings: cannot write the setting: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ModeName;
    use std::path::Path;

    fn scratch(tag: &str) -> PathBuf {
        let exe = std::env::current_exe().expect("test program path");
        let dir = exe
            .parent()
            .expect("test program folder")
            .join(format!("snip-settings-writer-{tag}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("scratch folder");
        dir
    }

    fn mode(value: &str) -> Edit {
        Edit::Set {
            section: "screenshots",
            key: "mode",
            value: format!("\"{value}\""),
        }
    }

    fn read(path: &Path) -> Settings {
        crate::parse(&std::fs::read_to_string(path).expect("read")).expect("parses")
    }

    /// Edits given are on disk once `flush` returns, and once the writer is dropped (quit);
    /// the last value of a key wins and a refused edit loses no other.
    #[test]
    fn flush_and_drop_write_every_edit_given() {
        let dir = scratch("flush");
        let file = dir.join("settings.toml");
        std::fs::write(&file, "# mine\n[screenshots]\nmode = \"rectangle\"\n").expect("seed");
        let writer = Writer::start(file.clone());
        writer.write(mode("window"), |s| s.screenshots.mode == ModeName::Window);
        writer.write(mode("freeform"), |s| {
            s.screenshots.mode == ModeName::Freeform
        });
        // Refused by its check: not written, the others are.
        writer.write(
            Edit::Set {
                section: "screenshots",
                key: "sound",
                value: "true".into(),
            },
            |_| false,
        );
        writer.write(
            Edit::Set {
                section: "screenshots",
                key: "quick_markup",
                value: "true".into(),
            },
            |s| s.screenshots.quick_markup,
        );
        writer.flush();
        let s = read(&file);
        assert_eq!(s.screenshots.mode, ModeName::Freeform);
        assert!(s.screenshots.quick_markup);
        assert!(!std::fs::read_to_string(&file).unwrap().contains("sound"));
        assert!(
            std::fs::read_to_string(&file)
                .unwrap()
                .starts_with("# mine\n")
        );

        writer.write(mode("window"), |s| s.screenshots.mode == ModeName::Window);
        drop(writer);
        assert_eq!(read(&file).screenshots.mode, ModeName::Window);
        let names: Vec<_> = std::fs::read_dir(&dir).unwrap().collect();
        assert_eq!(names.len(), 1, "a temporary file was left");
    }

    /// What a broken file does not take is written once it is good again: when asked, and as
    /// the writer ends. The newest value of a key wins, and the file is never touched before.
    #[test]
    fn an_edit_a_broken_file_refuses_is_written_once_it_is_good() {
        let dir = scratch("refused");
        let file = dir.join("settings.toml");
        let broken = "[screenshots\nsound = false\n";
        let good = "[screenshots]\nsound = false\n";
        for at_the_end in [false, true] {
            std::fs::write(&file, broken).expect("seed");
            let writer = Writer::start(file.clone());
            for value in ["window", "freeform"] {
                writer.write(mode(value), |_| true);
                writer.flush();
            }
            assert_eq!(std::fs::read_to_string(&file).expect("read"), broken);
            std::fs::write(&file, good).expect("repaired");
            if !at_the_end {
                assert!(writer.flusher().retry());
                writer.flush();
                assert!(!writer.flusher().retry(), "nothing is left");
            }
            drop(writer);
            let s = read(&file).screenshots;
            assert_eq!((s.mode, s.sound), (ModeName::Freeform, false));
        }
    }
}
