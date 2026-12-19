//! Waits with a deadline for what the next step needs: one of snip's windows showing or
//! gone, the clipboard changed, a new line in snip's log, a press and a release taken in.
//! Each looks every [`POLL`] and fails with what it waited for once its limit is up.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use snip_e2e::sys;

/// How long a wait may take unless the step says otherwise.
pub(super) const LIMIT: Duration = Duration::from_secs(5);

/// How often what is waited for is looked at.
const POLL: Duration = Duration::from_millis(15);

/// Waits until `done` holds; after `limit`, fails with "`what`: not within … s".
pub(super) fn until(
    limit: Duration,
    what: &str,
    mut done: impl FnMut() -> bool,
) -> Result<(), String> {
    let end = Instant::now() + limit;
    loop {
        if done() {
            return Ok(());
        }
        if Instant::now() >= end {
            return Err(format!("{what}: not within {:.1} s", limit.as_secs_f64()));
        }
        std::thread::sleep(POLL);
    }
}

/// Waits until a window of `pid` with `class` (one of snip's own classes) shows, or until
/// none shows when `shown` is false. Titles are not read.
pub(super) fn window(pid: u32, class: &str, shown: bool, limit: Duration) -> Result<(), String> {
    let what = if shown {
        format!("a {class} window showing")
    } else {
        format!("every {class} window gone")
    };
    until(limit, &what, || sys::any_visible(pid, class) == shown)
}

/// Waits until snip's overlay shows: a window of its class, visible.
pub(super) fn overlay(pid: u32, limit: Duration) -> Result<(), String> {
    window(pid, super::OVERLAY, true, limit)
}

/// Waits until the clipboard's sequence number is no longer `before`: something wrote to
/// it (or emptied it). The clipboard itself is not opened meanwhile, so snip never finds
/// it held by the harness while it writes.
pub(super) fn clipboard_change(before: u32, limit: Duration) -> Result<(), String> {
    until(limit, "the clipboard changed", || {
        sys::clipboard_sequence() != before
    })
}

/// All run files and legacy daily logs for one process, read again at each look.
pub(super) struct Log {
    dir: PathBuf,
    /// The recording helper's files instead of Core's.
    helper: bool,
}

/// Position just after each file's last complete line. A new helper can retire
/// an older file, and a trim can remove lines in the middle of an active run.
pub(super) struct Mark(std::collections::BTreeMap<PathBuf, (usize, String)>);

impl Mark {
    fn after<'a>(&self, file: &Path, text: &'a str) -> &'a str {
        let Some((end, last)) = self.0.get(file) else {
            return text;
        };
        if text.get(..*end).is_some_and(|s| s.ends_with(last)) {
            return &text[*end..];
        }
        // The last line has moved. If even that line was trimmed, the tail
        // is all new. Never replay the preserved startup records.
        let tail = text
            .split_once("[... earlier log entries omitted ...]\n")
            .map_or(text, |(_, tail)| tail);
        tail.split_once(last).map_or(tail, |(_, new)| new)
    }
}

impl Log {
    pub(super) fn new(data: &Path) -> Log {
        Log {
            dir: data.join("logs"),
            helper: false,
        }
    }

    /// The recording helper's log, in the same folder.
    pub(super) fn helper(data: &Path) -> Log {
        Log {
            dir: data.join("logs"),
            helper: true,
        }
    }

    /// Whether `name` is one of this log's files.
    fn holds(&self, name: &str) -> bool {
        let ours = if self.helper {
            snip_win::run_log::Role::Helper.matches(name)
        } else {
            sys::is_core_log(name)
        };
        ours && name.ends_with(".log")
    }

    /// Every log file's whole lines, oldest first: a line still being written is left for
    /// the next look.
    fn each(&self, mut visit: impl FnMut(PathBuf, &str)) {
        let mut files: Vec<PathBuf> = super::list_files(&self.dir)
            .into_iter()
            .filter(|p| {
                p.file_name()
                    .map(|n| n.to_string_lossy())
                    .is_some_and(|n| self.holds(&n))
            })
            .collect();
        files.sort_by(|a, b| snip_win::run_log::compare_files(a, b));
        for f in files {
            if let Ok(bytes) = std::fs::read(&f) {
                let whole = bytes
                    .iter()
                    .rposition(|&b| b == b'\n')
                    .map_or(&[][..], |end| &bytes[..=end]);
                visit(f, &String::from_utf8_lossy(whole));
            }
        }
    }

    pub(super) fn text(&self) -> String {
        let mut all = String::new();
        self.each(|_, text| all.push_str(text));
        all
    }

    pub(super) fn mark(&self) -> Mark {
        let mut files = std::collections::BTreeMap::new();
        self.each(|file, text| {
            if let Some(last) = text.split_inclusive('\n').next_back() {
                files.insert(file, (text.len(), last.to_owned()));
            }
        });
        Mark(files)
    }

    pub(super) fn newer_than(&self, parts: &[&str], before: &Mark) -> Option<String> {
        self.lines_after(parts, before).pop()
    }

    pub(super) fn lines_after(&self, parts: &[&str], before: &Mark) -> Vec<String> {
        let mut lines = Vec::new();
        self.each(|file, text| {
            lines.extend(
                before
                    .after(&file, text)
                    .lines()
                    .filter(|l| parts.iter().all(|p| l.contains(p)))
                    .map(str::to_owned),
            );
        });
        lines
    }

    /// Waits for a matching line written after the mark.
    pub(super) fn wait_for_more(
        &self,
        parts: &[&str],
        before: &Mark,
        limit: Duration,
    ) -> Result<String, String> {
        let mut last = None;
        let whose = if self.helper {
            "the helper's"
        } else {
            "Facet's"
        };
        until(limit, &format!("{whose} log line {parts:?}"), || {
            last = self.newer_than(parts, before);
            last.is_some()
        })?;
        Ok(last.unwrap_or_default())
    }
}

/// Waits until the window `target` is under the left button's press: its thread holds the
/// mouse capture (snip's overlay and editor take it as they handle the press), or the
/// window went (a press that closed it let the capture go at once).
pub(super) fn press_taken(target: isize) -> Result<(), String> {
    until(
        LIMIT,
        "the press taken in by the window under the pointer",
        || sys::capture_on_thread_of(target).is_some() || !sys::is_visible(target),
    )
}

/// Waits until `target`'s thread has let go of the mouse capture: it has handled the
/// release, and whatever the release does in it (a tool chosen, a menu open, the overlay
/// closing) is done before the next input reaches it.
pub(super) fn release_taken(target: isize) -> Result<(), String> {
    until(
        LIMIT,
        "the release taken in by the window under the pointer",
        || sys::capture_on_thread_of(target).is_none(),
    )
}

/// Waits until Windows' input thread has the left button `down` (or up): for a window that
/// takes no capture (the corner card).
pub(super) fn button_seen(down: bool) -> Result<(), String> {
    let what = if down {
        "the press seen by Windows"
    } else {
        "the release seen by Windows"
    };
    until(LIMIT, what, || sys::left_button_held() == down)
}

#[test]
fn log_wait_survives_retirement_and_trim() -> std::io::Result<()> {
    use std::fs;
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/tmp")
        .join(format!("log-wait-{}", std::process::id()));
    let log = Log::helper(&dir);
    fs::create_dir_all(&log.dir)?;
    let older = log.dir.join("facet-helper-2026-12-19_10-00-00.log");
    let active = log.dir.join("facet-helper-2026-12-19_10-01-00.log");
    let parts = &["saved"];
    fs::write(&older, "saved old\n")?;
    fs::write(&active, "setup\nsaved middle\nsaved last\npartial")?;
    let before = log.mark();
    fs::remove_file(older)?;
    fs::write(
        &active,
        "setup\n[... earlier log entries omitted ...]\nsaved last\nsaved new\nsaved unfinished",
    )?;
    let found = log.lines_after(parts, &before);
    fs::remove_dir_all(dir)?;
    assert_eq!(found, ["saved new"]);
    Ok(())
}
