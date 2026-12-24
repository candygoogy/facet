//! A thread of its own that writes Core's remembered choices into the settings file, so the
//! read-edit-flush-rename of [`write_values`] never runs on the thread that hands a capture to
//! the clipboard. Edits are written in the order given, at once; the edits that arrive while
//! a write is under way are written together next, a later value of a key replacing an
//! earlier one. An edit the file does not take in the few tries of [`write_values`] (it is
//! broken, held open or being changed) is given up, and the writer's owner is told: what the
//! file says later is never replaced by an older choice. [`Writer::flush`] waits
//! until every edit given is on disk or was refused; dropping the writer does the same. A
//! [`Flusher`] waits for it from elsewhere, for at most a given time (the session's end).

use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::Settings;
use crate::write::{Edit, WriteError, write_values};

/// Told that an edit was given up.
type Refused = Arc<dyn Fn() + Send + Sync>;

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
    /// A batch is being written.
    busy: bool,
    /// The writer is dropped: the thread writes what is left and ends.
    closing: bool,
    /// The thread has ended (or never started): nothing more gets written.
    ended: bool,
    /// The edits written since [`Writer::take_written`].
    written: Vec<Edit>,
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
}

/// The settings file's background writer.
pub struct Writer {
    path: PathBuf,
    refused: Refused,
    shared: Arc<Shared>,
    /// `None` when the thread could not be started: each edit is then written at once.
    thread: Option<JoinHandle<()>>,
}

impl Writer {
    /// Starts the writer of the settings file at `path`. `refused` is called, on the writer's
    /// thread, once for each write that left an edit out, before [`Writer::flush`] returns.
    pub fn start(path: PathBuf, refused: impl Fn() + Send + Sync + 'static) -> Writer {
        let refused: Refused = Arc::new(refused);
        let shared = Arc::new(Shared {
            state: Mutex::new(State::default()),
            changed: Condvar::new(),
        });
        let thread = {
            let (shared, path) = (Arc::clone(&shared), path.clone());
            let refused = Arc::clone(&refused);
            std::thread::Builder::new()
                .name("snip-settings-write".into())
                .spawn(move || {
                    let _ended = Ended(&shared);
                    run(&shared, &path, &refused);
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
            refused,
            shared,
            thread,
        }
    }

    /// Writes `edit` into the settings file soon, only if the file then reads back with
    /// `ok`; returns at once. A failure is logged with the key.
    pub fn write(&self, edit: Edit, ok: impl Fn(&Settings) -> bool + Send + 'static) {
        if self.thread.is_none() {
            let ok = Box::new(ok);
            let written = write_batch(&self.path, vec![Queued { edit, ok }], &self.refused);
            self.shared.lock().written.extend(written);
            return;
        }
        self.shared.lock().queue.push(Queued {
            edit,
            ok: Box::new(ok),
        });
        self.shared.changed.notify_all();
    }

    /// The edits written since the last call, for [`Reading::wrote`](crate::Reading::wrote).
    pub fn take_written(&self) -> Vec<Edit> {
        std::mem::take(&mut self.shared.lock().written)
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
fn run(shared: &Shared, path: &Path, refused: &Refused) {
    loop {
        let batch = {
            let mut state = shared.lock();
            while state.queue.is_empty() {
                if state.closing {
                    return;
                }
                state = shared
                    .changed
                    .wait(state)
                    .unwrap_or_else(PoisonError::into_inner);
            }
            state.busy = true;
            std::mem::take(&mut state.queue)
        };
        let written = write_batch(path, batch, refused);
        let mut state = shared.lock();
        state.written.extend(written);
        state.busy = false;
        drop(state);
        shared.changed.notify_all();
    }
}

/// Writes `batch` in one go, a later edit of a key replacing an earlier one. When the
/// whole does not read back, each edit is tried alone, so one refused edit loses no other.
/// `refused` hears of any left out. Returns those written.
fn write_batch(path: &Path, mut batch: Vec<Queued>, refused: &Refused) -> Vec<Edit> {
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
    let mut edits: Vec<Edit> = batch.iter().map(|q| q.edit.clone()).collect();
    let all = write_values(path, &edits, |s| batch.iter().all(|q| (q.ok)(s)));
    let mut left_out = false;
    match all {
        Ok(_) => {}
        Err(WriteError::WouldNotRead) if batch.len() > 1 => {
            edits.clear();
            for q in batch {
                match write_values(path, std::slice::from_ref(&q.edit), &q.ok) {
                    Ok(_) => edits.push(q.edit),
                    Err(e) => {
                        report(&q.edit, &e);
                        left_out = true;
                    }
                }
            }
        }
        Err(e) => {
            edits.drain(..).for_each(|edit| report(&edit, &e));
            left_out = true;
        }
    }
    if left_out {
        refused();
    }
    edits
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
            tracing::warn!(key, "settings: not written: the file is not valid TOML");
        }
        WriteError::Changed => {
            tracing::warn!(key, "settings: not written: the file keeps changing");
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
    use std::sync::atomic::{AtomicU32, Ordering};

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
        let writer = Writer::start(file.clone(), || ());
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

    /// A refused edit is given up: what the file says later stays, also as the writer ends.
    #[test]
    fn a_refused_edit_never_overwrites_a_later_choice() {
        let dir = scratch("later");
        let file = dir.join("settings.toml");
        std::fs::write(&file, "[screenshots\n").expect("seed");
        let told = Arc::new(AtomicU32::new(0));
        let tell = Arc::clone(&told);
        let writer = Writer::start(file.clone(), move || {
            tell.fetch_add(1, Ordering::SeqCst);
        });
        writer.write(mode("window"), |_| true);
        writer.flush();
        std::fs::write(&file, "[screenshots]\nmode = \"freeform\"\n").expect("repaired");
        drop(writer);
        assert_eq!(read(&file).screenshots.mode, ModeName::Freeform);
        assert_eq!(told.load(Ordering::SeqCst), 1);
    }
}
