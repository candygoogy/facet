//! Property tests for capture file-name generation, collision numbering, and format detection
//! (`snip_output::names` and `snip_output::save::format_of`).

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};

use proptest::prelude::*;
use snip_output::{Kind, LocalTime, file_name, format_of, unique_path};
use snip_settings::ImageFormat;

const INVALID_WIN_CHARS: [char; 9] = ['<', '>', ':', '"', '/', '\\', '|', '?', '*'];
const RESERVED_WIN_NAMES: [&str; 22] = [
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

fn is_valid_windows_filename(name: &str) -> bool {
    if name.is_empty() || name.len() > 255 {
        return false;
    }
    if name.ends_with(' ') || name.ends_with('.') {
        return false;
    }
    if name
        .chars()
        .any(|c| (c as u32) < 0x20 || INVALID_WIN_CHARS.contains(&c))
    {
        return false;
    }
    let stem = name.split('.').next().unwrap_or(name).trim_end_matches(' ');
    !RESERVED_WIN_NAMES
        .iter()
        .any(|r| stem.eq_ignore_ascii_case(r))
}

fn stays_directly_in_dir(dir: &Path, candidate: &Path) -> bool {
    if candidate.parent() != Some(dir) {
        return false;
    }
    match candidate.strip_prefix(dir) {
        Ok(rel) => {
            let mut comps = rel.components();
            matches!(comps.next(), Some(Component::Normal(_))) && comps.next().is_none()
        }
        Err(_) => false,
    }
}

fn kind_strategy() -> impl Strategy<Value = Kind> {
    prop_oneof![Just(Kind::Screenshot), Just(Kind::Recording)]
}

fn calendar_time() -> impl Strategy<Value = LocalTime> {
    (
        0u16..=9999,
        1u8..=12,
        1u8..=31,
        0u8..=23,
        0u8..=59,
        0u8..=59,
    )
        .prop_map(|(year, month, day, hour, minute, second)| LocalTime {
            year,
            month,
            day,
            hour,
            minute,
            second,
        })
}

fn standard_ext() -> impl Strategy<Value = &'static str> {
    prop_oneof![
        Just("png"),
        Just("jpg"),
        Just("jpeg"),
        Just("mp4"),
        Just("gif")
    ]
}

fn adversarial_name() -> impl Strategy<Value = String> {
    prop_oneof![
        // Windows reserved device names, with or without extensions/trailing dots/spaces.
        (
            prop::sample::select(RESERVED_WIN_NAMES.to_vec()),
            prop_oneof![
                Just(""),
                Just(".png"),
                Just(" "),
                Just("."),
                Just(".txt.. ")
            ],
        )
            .prop_map(|(base, tail)| format!("{base}{tail}")),
        // Path traversal, separators, drive prefixes, and Windows-illegal characters.
        prop::collection::vec(
            prop::sample::select(vec![
                "/", "\\", "..", ".", ":", "*", "?", "\"", "<", ">", "|", "\0", "\x01", "\x1f",
                " ", "a", "C:", ".png", "shot",
            ]),
            0..=10,
        )
        .prop_map(|parts| parts.concat()),
        // Arbitrary Unicode strings.
        "\\PC{0,48}",
    ]
}

proptest! {
}
