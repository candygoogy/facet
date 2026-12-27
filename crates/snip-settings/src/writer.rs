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

use toml::{Table, Value};

use crate::write::{Edit, Key, WriteError, write_values_with};
use crate::{Reading, Settings};

/// Told that an edit was given up.
type Refused = Arc<dyn Fn() + Send + Sync>;

/// The check an edit's written file must pass ([`write_values`]'s `ok`).
type Check = Box<dyn Fn(&Settings) -> bool + Send>;

/// One edit waiting to be written.
struct Queued {
    edit: Edit,
    ok: Check,
}

/// Missing keys are known absences. With no readable file at all the first good
/// read establishes a baseline without silently undoing the session choice.
enum Baseline {
    Unknown,
    Known(Option<Value>),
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
    /// The choices the file did not take, with what it said for each before.
    refused: Vec<(Key, Baseline)>,
    /// Last file Core applied and later individual keys this writer has seen.
    last: Option<Table>,
    recent: std::collections::HashMap<Key, Option<Value>>,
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
        self.enqueue([Queued {
            edit,
            ok: Box::new(ok),
        }]);
    }

    #[cfg(feature = "scrolling")]
    /// The fallback mode and Scrolling flag must reach disk in the same rename.
    pub fn write_area(&self, area: crate::ModeName) {
        let mut choice = crate::Screenshots::default();
        choice.set_area(area);
        let (mode, scrolling) = (choice.mode, choice.scrolling);
        self.enqueue(
            crate::write::area_edits(mode, scrolling).map(|edit| Queued {
                edit,
                ok: Box::new(move |s| {
                    s.screenshots.mode == mode && s.screenshots.scrolling == scrolling
                }),
            }),
        );
    }

    fn enqueue<const N: usize>(&self, entries: [Queued; N]) {
        if self.thread.is_none() {
            write_batch(&self.shared, &self.path, Vec::from(entries), &self.refused);
            return;
        }
        self.shared.lock().queue.extend(entries);
        self.shared.changed.notify_all();
    }

    /// Keep the raw values read at startup, including which keys were absent.
    pub fn observed(&self, reading: Reading) {
        self.shared.lock().last = Some(reading.says);
    }

    /// The settings to use once the file reads as `reading`: that, but a wrong value leaves
    /// what `current` has, and so does a choice the file did not take, as long as the file
    /// says for it what it said then.
    pub fn keeping(&self, mut reading: Reading, current: &Settings) -> Settings {
        let mut state = self.shared.lock();
        state.refused.retain_mut(|(key, baseline)| {
            if reading
                .wrong
                .iter()
                .any(|w| w == key.0 || w.split_once('.') == Some(*key))
            {
                return true;
            }
            let now = reading.says(*key);
            match baseline {
                Baseline::Known(said) => now == said.as_ref(),
                Baseline::Unknown => {
                    *baseline = Baseline::Known(now.cloned());
                    true
                }
            }
        });
        let held = state.refused.iter().map(|((s, k), _)| format!("{s}.{k}"));
        reading.wrong.extend(held);
        state.last = Some(std::mem::take(&mut reading.says));
        state.recent.clear();
        drop(state);
        reading.keeping(current)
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
        write_batch(shared, path, batch, refused);
        shared.lock().busy = false;
        shared.changed.notify_all();
    }
}

/// Writes `batch` in one go, a later edit of a key replacing an earlier one. When the
/// whole does not read back, each edit is tried alone, so one refused edit loses no other.
/// `refused` hears of any left out.
fn write_batch(shared: &Shared, path: &Path, mut batch: Vec<Queued>, refused: &Refused) {
    // Only the last value of each key stays.
    let mut i = 0;
    while i < batch.len() {
        let key = batch[i].edit.key();
        if batch[i + 1..].iter().any(|q| q.edit.key() == key) {
            batch.remove(i);
        } else {
            i += 1;
        }
    }
    let edits: Vec<Edit> = batch.iter().map(|q| q.edit.clone()).collect();
    let mut said = None;
    let ok = |s: &Settings| batch.iter().all(|q| (q.ok)(s));
    let all = write_values_with(path, &edits, ok, &mut said, || ());
    let split = batch.len() > 1 && matches!(all, Err(WriteError::WouldNotRead));
    // If an unrelated key fails, retry the two area keys as a pair.
    // Keep the original baselines, including keys absent on the first read.
    #[cfg(feature = "scrolling")]
    let (pair, pair_said, together) = {
        let pair: Vec<_> = batch
            .iter()
            .enumerate()
            .filter(|(_, q)| split && matches!(q.edit.key(), ("screenshots", "mode" | "scrolling")))
            .map(|(i, _)| i)
            .collect();
        let mut pair_said = said
            .as_ref()
            .map(|values| pair.iter().map(|&i| values[i].clone()).collect::<Vec<_>>());
        let together = (split && pair.len() == 2).then(|| {
            let both = pair.iter().map(|&i| edits[i].clone()).collect::<Vec<_>>();
            write_values_with(
                path,
                &both,
                |s| pair.iter().all(|&i| (batch[i].ok)(s)),
                &mut pair_said,
                || (),
            )
        });
        (pair, pair_said, together)
    };
    let mut left_out = false;
    for (i, q) in batch.iter().enumerate() {
        let mut said = said.as_ref().map(|s| vec![s[i].clone()]);
        let one = std::slice::from_ref(&q.edit);
        #[cfg(not(feature = "scrolling"))]
        let paired = None;
        #[cfg(feature = "scrolling")]
        let paired = {
            let paired = together.as_ref().filter(|_| pair.contains(&i));
            if paired.is_some()
                && let Some(n) = pair.iter().position(|&index| index == i)
            {
                said = pair_said.as_ref().map(|v| vec![v[n].clone()]);
            }
            paired
        };
        let alone = (split && paired.is_none())
            .then(|| write_values_with(path, one, &q.ok, &mut said, || ()));
        let key = q.edit.key();
        let mut state = shared.lock();
        state.refused.retain(|(k, _)| *k != key);
        if let Err(e) = paired.or(alone.as_ref()).unwrap_or(&all) {
            report(key.1, e);
            left_out = true;
            if let Some(value) = said.and_then(|mut values| values.pop()) {
                state.recent.insert(key, value);
            }
            let known = state.recent.get(&key).cloned().or_else(|| {
                state
                    .last
                    .as_ref()
                    .map(|file| file.get(key.0)?.get(key.1).cloned())
            });
            state
                .refused
                .push((key, known.map_or(Baseline::Unknown, Baseline::Known)));
        } else {
            // A second choice can fail before the watcher sees this successful write.
            let value = match &q.edit {
                Edit::Remove { .. } => None,
                Edit::Set { value, .. } => format!("v = {value}")
                    .parse::<Table>()
                    .ok()
                    .and_then(|mut t| t.remove("v")),
            };
            state.recent.insert(key, value);
        }
    }
    if left_out {
        refused();
    }
}

fn report(key: &str, e: &WriteError) {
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

    #[cfg(feature = "scrolling")]
    #[test]
    fn refusing_a_flag_cannot_restore_scrolling_by_writing_only_rectangle() {
        let file = scratch("pair").join("settings.toml");
        std::fs::write(&file, "[screenshots]\nmode = 'window'\nscrolling = true\n").expect("seed");
        let writer = Writer::start(file.clone(), || ());
        let flag = Queued {
            edit: Edit::Set {
                section: "screenshots",
                key: "scrolling",
                value: "false".into(),
            },
            ok: Box::new(|_| false),
        };
        let rectangle = Queued {
            edit: mode("rectangle"),
            ok: Box::new(|_| true),
        };
        writer.shared.lock().queue.extend([rectangle, flag]);
        writer.shared.changed.notify_all();
        writer.flush();
        assert_eq!(read(&file).screenshots.mode, ModeName::Window);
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

    /// Two choices written together, and a section broken from outside meanwhile: each is then
    /// tried alone, and the one whose key got another value is still refused.
    #[test]
    fn a_choice_tried_alone_keeps_what_its_key_said_at_first() {
        let dir = scratch("alone");
        let file = dir.join("settings.toml");
        let outside = "screenshots = 1\n[recording]\nmicrophone = false\n";
        std::fs::write(&file, "[recording]\n").expect("seed");
        let writer = Writer::start(file.clone(), || ());
        let (path, once) = (file.clone(), std::sync::Once::new());
        let microphone = Queued {
            edit: Edit::Set {
                section: "recording",
                key: "microphone",
                value: "true".into(),
            },
            ok: Box::new(move |_| {
                once.call_once(|| std::fs::write(&path, outside).expect("outside write"));
                true
            }),
        };
        let window = Queued {
            edit: mode("window"),
            ok: Box::new(|_| true),
        };
        writer.shared.lock().queue.extend([microphone, window]);
        writer.shared.changed.notify_all();
        writer.flush();
        drop(writer);
        assert_eq!(std::fs::read_to_string(&file).expect("read back"), outside);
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

    #[test]
    fn a_refusal_before_any_read_keeps_the_first_recovered_value_as_baseline() {
        let dir = scratch("never-read");
        let file = dir.join("settings.toml");
        std::fs::write(&file, "[").unwrap();
        let writer = Writer::start(file, || {});
        writer.write(mode("window"), |_| true);
        writer.flush();
        let mut current = Settings::default();
        current.screenshots.mode = ModeName::Window;
        for text in ["", "[screenshots]\nsound = false\n"] {
            current = writer.keeping(crate::read(text).unwrap(), &current);
            assert_eq!(current.screenshots.mode, ModeName::Window);
        }
        let next = writer.keeping(
            crate::read("[screenshots]\nmode = 'freeform'").unwrap(),
            &current,
        );
        assert_eq!(next.screenshots.mode, ModeName::Freeform);
        drop(writer);
        let _ = std::fs::remove_dir_all(dir);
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
