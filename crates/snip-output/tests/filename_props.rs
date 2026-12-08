//! Property tests for capture file-name generation, collision numbering, and format detection
//! (`snip_output::names` and `snip_output::save::format_of`).

#![allow(clippy::unwrap_used, clippy::expect_used)]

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
    prop_oneof![
        Just(Kind::Screenshot),
        Just(Kind::Recording),
        Just(Kind::Gif)
    ]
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

fn any_time() -> impl Strategy<Value = LocalTime> {
    (
        any::<u16>(),
        any::<u8>(),
        any::<u8>(),
        any::<u8>(),
        any::<u8>(),
        any::<u8>(),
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
    /// Generated capture filenames for supported extensions are always valid Windows filenames,
    /// bounded in length, never reserved names, and never escape the target directory.
    #[test]
    fn generated_file_names_are_valid_windows_names_and_stay_in_dir(
        kind in kind_strategy(),
        when in any_time(),
        ext in standard_ext(),
    ) {
        let name = file_name(kind, when, ext);
        prop_assert!(is_valid_windows_filename(&name), "invalid filename: {name:?}");
        prop_assert!(name.len() <= 64, "unexpectedly long filename: {} ({name:?})", name.len());
        let suffix = format!(".{ext}");
        prop_assert!(name.ends_with(&suffix));

        let dir = Path::new(r"D:\Workspace\Shots");
        let path = unique_path(dir, &name, |_| false);
        prop_assert!(stays_directly_in_dir(dir, &path), "escaped dir: {path:?}");

        let expected_fmt = match ext {
            "png" => Some(ImageFormat::Png),
            "jpg" | "jpeg" => Some(ImageFormat::Jpg),
            _ => None,
        };
        prop_assert_eq!(format_of(Path::new(&name)), expected_fmt);
    }

    /// Within 4-digit years, `file_name` is an order-preserving encoding of `LocalTime` and keeps
    /// screenshots distinct from recordings/GIFs.
    #[test]
    fn file_name_preserves_chronological_order_and_kind_separation(
        kind in kind_strategy(),
        t1 in calendar_time(),
        t2 in calendar_time(),
        ext in standard_ext(),
    ) {
        let n1 = file_name(kind, t1, ext);
        let n2 = file_name(kind, t2, ext);
        let key1 = (t1.year, t1.month, t1.day, t1.hour, t1.minute, t1.second);
        let key2 = (t2.year, t2.month, t2.day, t2.hour, t2.minute, t2.second);
        prop_assert_eq!(n1.cmp(&n2), key1.cmp(&key2));

        let shot = file_name(Kind::Screenshot, t1, ext);
        let rec = file_name(Kind::Recording, t1, ext);
        let gif = file_name(Kind::Gif, t1, ext);
        prop_assert_ne!(&shot, &rec);
        prop_assert_eq!(&rec, &gif);
    }

    /// `unique_path` selects the base path when free, or the smallest free `(n)` slot (`n >= 2`),
    /// always preserving directory containment, extension, bounded length, and Windows validity.
    #[test]
    fn unique_path_picks_first_free_slot_and_stays_valid(
        kind in kind_strategy(),
        when in calendar_time(),
        ext in standard_ext(),
        base_taken in any::<bool>(),
        taken_nums in prop::collection::btree_set(2u32..=24, 0..=16),
    ) {
        let dir = Path::new(r"D:\Workspace\Shots");
        let name = file_name(kind, when, ext);
        let stem = name.strip_suffix(&format!(".{ext}")).unwrap();

        let mut taken: BTreeSet<PathBuf> = BTreeSet::new();
        if base_taken {
            taken.insert(dir.join(&name));
        }
        for &n in &taken_nums {
            taken.insert(dir.join(format!("{stem} ({n}).{ext}")));
        }

        let chosen = unique_path(dir, &name, |p| taken.contains(p));
        prop_assert!(!taken.contains(&chosen), "returned taken path: {chosen:?}");
        prop_assert!(stays_directly_in_dir(dir, &chosen), "escaped dir: {chosen:?}");

        let chosen_name = chosen.file_name().unwrap().to_str().unwrap();
        prop_assert!(is_valid_windows_filename(chosen_name), "invalid: {chosen_name:?}");
        prop_assert!(chosen_name.len() <= 80);

        if !base_taken {
            prop_assert_eq!(chosen, dir.join(&name));
        } else {
            let expected_n = (2u32..).find(|n| !taken_nums.contains(n)).unwrap();
            prop_assert_eq!(chosen, dir.join(format!("{stem} ({expected_n}).{ext}")));
        }
    }

    /// `unique_path` never panics on adversarial Unicode, reserved Windows names, control chars,
    /// or path separators, always avoids taken slots, and keeps safe single-component names inside
    /// `dir`.
    #[test]
    fn unique_path_handles_adversarial_strings_without_panicking(
        raw in adversarial_name(),
        reject_first in 0usize..=8,
    ) {
        let dir = Path::new(r"D:\Workspace\Shots");
        let seen = RefCell::new(BTreeSet::new());
        let chosen = unique_path(dir, &raw, |p| {
            let mut set = seen.borrow_mut();
            if set.len() < reject_first {
                set.insert(p.to_path_buf());
                true
            } else {
                set.contains(p)
            }
        });
        prop_assert!(!seen.borrow().contains(&chosen));

        // When the caller supplies a valid single Windows filename, `unique_path` never escapes
        // `dir` and keeps the result a valid filename component.
        if is_valid_windows_filename(&raw) && raw != "." && raw != ".." {
            prop_assert!(stays_directly_in_dir(dir, &chosen), "escaped dir for {raw:?}: {chosen:?}");
        }
    }

    /// `format_of` is total (never panics on arbitrary Unicode/adversarial paths) and matches
    /// `.png`, `.jpg`, and `.jpeg` ASCII case-insensitively.
    #[test]
    fn format_of_matches_case_insensitively_without_panicking(
        raw in adversarial_name(),
        stem in "[A-Za-z0-9 _-]{1,24}",
        ext in prop_oneof![
            Just("png"), Just("PNG"), Just("PnG"),
            Just("jpg"), Just("JPG"), Just("JpG"),
            Just("jpeg"), Just("JPEG"), Just("jPeG"),
            Just("bmp"), Just("gif"), Just("webp"), Just("mp4"),
        ],
    ) {
        // Arbitrary adversarial paths never panic.
        let _ = format_of(Path::new(&raw));

        let p = PathBuf::from(format!("{stem}.{ext}"));
        let expected = if ext.eq_ignore_ascii_case("png") {
            Some(ImageFormat::Png)
        } else if ext.eq_ignore_ascii_case("jpg") || ext.eq_ignore_ascii_case("jpeg") {
            Some(ImageFormat::Jpg)
        } else {
            None
        };
        prop_assert_eq!(format_of(&p), expected);
    }
}
