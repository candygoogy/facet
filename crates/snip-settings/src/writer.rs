//! A thread of its own that writes Core's remembered choices into the settings file, so the
//! read-edit-flush-rename of [`write_values`] never runs on the thread that hands a capture to
//! the clipboard. Edits are written in the order given, at once; the edits that arrive while
//! a write is under way are written together next, a later value of a key replacing an
//! earlier one. [`Writer::flush`] waits until every edit given is on disk; dropping the
//! writer does the same. A [`Flusher`] waits for it from elsewhere, for at most a given time
//! (the session's end).

use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::Settings;
use crate::write::{Edit, WriteError, write_values};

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
            write_batch(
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
                state = shared
                    .changed
                    .wait(state)
                    .unwrap_or_else(PoisonError::into_inner);
            }
            if state.queue.is_empty() {
                return;
            }
            state.busy = true;
            std::mem::take(&mut state.queue)
        };
        write_batch(path, batch);
        shared.lock().busy = false;
        shared.changed.notify_all();
    }
}

/// Writes `batch` in one go, a later edit of a key replacing an earlier one. When the
/// whole does not read back, each edit is tried alone, so one refused edit loses no other.
fn write_batch(path: &std::path::Path, batch: Vec<Queued>) {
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
            Ok(_) => return,
            Err(WriteError::WouldNotRead) => {}
            Err(e) => {
                for q in &batch {
                    report(&q.edit, &e);
                }
                return;
            }
        }
    }
    for q in batch {
        if let Err(e) = write_values(path, std::slice::from_ref(&q.edit), &q.ok) {
            report(&q.edit, &e);
        }
    }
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

    /// Provisional timing of what a remembered choice costs the thread that gives it: the
    /// write itself before (read, edit, flush to disk, rename), the hand-over to the writer
    /// after. Release: `cargo nextest run -p snip-settings --cargo-profile release
    /// --run-ignored only --no-capture write_cost`
    #[test]
    #[ignore = "timing, run by hand"]
    fn write_cost_timing() {
        use std::time::Instant;
        let dir = scratch("timing");
        let file = dir.join("settings.toml");
        let seed = format!("{}\n", crate::to_toml(&Settings::default()));
        std::fs::write(&file, seed).expect("seed");
        let writer = Writer::start(file.clone());
        let median = |mut v: Vec<f64>| {
            v.sort_by(f64::total_cmp);
            v[v.len() / 2]
        };
        let (mut before, mut after) = (Vec::new(), Vec::new());
        for round in 0..41 {
            let name = if round % 2 == 0 { "window" } else { "freeform" };
            let t = Instant::now();
            write_values(&file, &[mode(name)], |_| true).expect("written");
            before.push(t.elapsed().as_secs_f64() * 1000.0);
            let name = if round % 2 == 0 {
                "rectangle"
            } else {
                "window"
            };
            let t = Instant::now();
            writer.write(mode(name), |_| true);
            after.push(t.elapsed().as_secs_f64() * 1000.0);
            writer.flush();
        }
        println!(
            "caller's cost of one remembered choice: before (write_values) {:.3} ms, after \
             (Writer::write) {:.4} ms, medians of 41",
            median(before),
            median(after)
        );
    }
}
