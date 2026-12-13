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

/// The app's log (`<data>\logs\facet.<date>.log`, `snip.` before the rename), or the
/// recording helper's (`<data>\logs\video-helper.<date>.log`), read again at each look.
pub(super) struct Log {
    dir: PathBuf,
    /// The recording helper's files instead of Core's.
    helper: bool,
}

/// The start of the recording helper's log file names.
const HELPER_LOG: &str = "video-helper";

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
            name.starts_with(HELPER_LOG)
        } else {
            sys::is_core_log(name)
        };
        ours && name.ends_with(".log")
    }

    /// Every log file's whole lines, oldest first: a line still being written is left for
    /// the next look.
    pub(super) fn text(&self) -> String {
        let mut files: Vec<PathBuf> = super::list_files(&self.dir)
            .into_iter()
            .filter(|p| {
                p.file_name()
                    .map(|n| n.to_string_lossy())
                    .is_some_and(|n| self.holds(&n))
            })
            .collect();
        files.sort();
        let mut text = String::new();
        for f in files {
            if let Ok(bytes) = std::fs::read(&f) {
                let whole = bytes
                    .iter()
                    .rposition(|&b| b == b'\n')
                    .map_or(&[][..], |end| &bytes[..=end]);
                text.push_str(&String::from_utf8_lossy(whole));
            }
        }
        text
    }

    /// How many lines hold every one of `parts` so far: take it before the step whose
    /// line [`Log::wait_for_more`] then waits for.
    pub(super) fn count(&self, parts: &[&str]) -> usize {
        snip_e2e::count_lines(&self.text(), parts)
    }

    /// The newest line holding every one of `parts` once more than `before` do, at one look.
    pub(super) fn newer_than(&self, parts: &[&str], before: usize) -> Option<String> {
        let text = self.text();
        (snip_e2e::count_lines(&text, parts) > before).then(|| {
            snip_e2e::last_line(&text, parts)
                .unwrap_or_default()
                .to_owned()
        })
    }

    /// The lines holding every one of `parts` after the first `before` of them, oldest first.
    pub(super) fn lines_after(&self, parts: &[&str], before: usize) -> Vec<String> {
        self.text()
            .lines()
            .filter(|l| parts.iter().all(|p| l.contains(p)))
            .skip(before)
            .map(str::to_owned)
            .collect()
    }

    /// Waits until more than `before` lines hold every one of `parts`; the newest of them.
    pub(super) fn wait_for_more(
        &self,
        parts: &[&str],
        before: usize,
        limit: Duration,
    ) -> Result<String, String> {
        let mut last = None;
        let whose = if self.helper {
            "the helper's"
        } else {
            "Facet's"
        };
        until(limit, &format!("{whose} log line {parts:?}"), || {
            let text = self.text();
            if snip_e2e::count_lines(&text, parts) > before {
                last = snip_e2e::last_line(&text, parts).map(str::to_owned);
                true
            } else {
                false
            }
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
