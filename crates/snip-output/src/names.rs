//! File names for saved screenshots and recordings, as Snipping Tool names them.

use std::path::{Path, PathBuf};

/// What a file holds, which picks its name prefix.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A screenshot: `Screenshot …`.
    Screenshot,
    /// A screen recording: `Screen Recording …`.
    Recording,
    /// A GIF made from a recording: named like the recording.
    Gif,
}

/// A local date and time, as the clock on the taskbar shows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalTime {
    /// The year, such as 2026.
    pub year: u16,
    /// The month, 1 to 12.
    pub month: u8,
    /// The day of the month, 1 to 31.
    pub day: u8,
    /// The hour, 0 to 23.
    pub hour: u8,
    /// The minute, 0 to 59.
    pub minute: u8,
    /// The second, 0 to 59.
    pub second: u8,
}

/// The file name for a capture taken at `when`, such as `Screenshot 2026-11-18 214500.png`.
///
/// `ext` is written without the dot (`png`, `mp4`, `gif`).
pub fn file_name(kind: Kind, when: LocalTime, ext: &str) -> String {
    // TODO: observe the file-name pattern. Only the prefixes are known; the
    // date and time part follows the format below until a file saved by Snipping Tool is read.
    let prefix = match kind {
        Kind::Screenshot => "Screenshot",
        Kind::Recording | Kind::Gif => "Screen Recording",
    };
    let LocalTime {
        year,
        month,
        day,
        hour,
        minute,
        second,
    } = when;
    format!("{prefix} {year:04}-{month:02}-{day:02} {hour:02}{minute:02}{second:02}.{ext}")
}

/// `dir` joined with `name`, or, if `exists` says that path is taken, with ` (2)`,
/// ` (3)` and so on put before the extension: `Screenshot 2026-11-18 214500 (2).png`.
///
/// If every number up to `u32::MAX` is taken, the last one tried is returned.
pub fn unique_path(dir: &Path, name: &str, exists: impl Fn(&Path) -> bool) -> PathBuf {
    let plain = dir.join(name);
    if !exists(&plain) {
        return plain;
    }
    let (stem, ext) = match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => (stem, Some(ext)),
        _ => (name, None),
    };
    let numbered = |n: u32| match ext {
        Some(ext) => dir.join(format!("{stem} ({n}).{ext}")),
        None => dir.join(format!("{stem} ({n})")),
    };
    (2..u32::MAX)
        .map(numbered)
        .find(|path| !exists(path))
        .unwrap_or_else(|| numbered(u32::MAX))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_the_prefix_then_the_padded_date_and_time() {
        let at = |year, month, day, hour, minute, second| LocalTime {
            year,
            month,
            day,
            hour,
            minute,
            second,
        };
        let when = at(2026, 11, 18, 21, 45, 0);
        for (kind, when, ext, name) in [
            (
                Kind::Screenshot,
                when,
                "png",
                "Screenshot 2026-11-18 214500.png",
            ),
            (
                Kind::Recording,
                when,
                "mp4",
                "Screen Recording 2026-11-18 214500.mp4",
            ),
            (
                Kind::Gif,
                when,
                "gif",
                "Screen Recording 2026-11-18 214500.gif",
            ),
            (
                Kind::Screenshot,
                at(2027, 1, 2, 3, 4, 5),
                "png",
                "Screenshot 2027-01-02 030405.png",
            ),
        ] {
            assert_eq!(file_name(kind, when, ext), name);
        }
    }

    #[test]
    fn clash_gets_a_number() {
        let dir = Path::new(r"D:\shots");
        let taken = [
            dir.join("Screenshot 2026-11-18 214500.png"),
            dir.join("Screenshot 2026-11-18 214500 (2).png"),
        ];
        assert_eq!(
            unique_path(dir, "Screenshot 2026-11-18 214500.png", |p| taken
                .iter()
                .any(|t| t == p)),
            dir.join("Screenshot 2026-11-18 214500 (3).png")
        );
    }

    #[test]
    fn free_name_is_kept() {
        let dir = Path::new(r"D:\shots");
        assert_eq!(
            unique_path(dir, "Screenshot 2026-11-18 214500.png", |_| false),
            dir.join("Screenshot 2026-11-18 214500.png")
        );
    }

    #[test]
    fn dotfiles_extensionless_and_multi_dot_clashes_number_cleanly() {
        let dir = Path::new(r"D:\shots");
        assert_eq!(
            unique_path(dir, ".png", |p| p == dir.join(".png")),
            dir.join(".png (2)")
        );
        assert_eq!(
            unique_path(dir, "Screenshot", |p| p == dir.join("Screenshot")),
            dir.join("Screenshot (2)")
        );
        assert_eq!(
            unique_path(dir, "shot.v1.png", |p| p == dir.join("shot.v1.png")),
            dir.join("shot.v1 (2).png")
        );
    }
}
