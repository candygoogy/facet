//! `cargo xtask check`'s guard on the shipped programs: no developer or test environment
//! variable (`SNIP_DATA_DIR`, `SNIP_NO_SYSTEM_CHANGES`, `SNIP_FRAME_TRACE`...) may be read
//! by `facet.exe`, `facet-ui.exe` or `facet-video.exe` as the installer builds them. Those
//! variables are read only with each crate's `test-hooks` feature, which leaves their names
//! out of the program altogether; so the guard builds the programs the installer's way and
//! looks for any `SNIP_` name in their bytes, as UTF-8 and as UTF-16 (a wide string literal).
//!
//! A name's absence alone proves little (the optimiser may fold a short literal into
//! instructions), so every program built with the hooks also holds
//! [`snip_win::TEST_HOOKS_MARKER`] ([`has_hooks_marker`]): `cargo xtask check` builds the
//! programs both ways and wants the marker in the tools' build and not in the shipped one,
//! and the tools refuse to start a test copy whose programs lack it.
//!
//! The guard also wants no path with a drive letter in them ([`drive_paths`]): the
//! installer's flags remap every folder source code comes from, so one is a folder of the PC
//! the programs were built on.

mod imports;

/// Check both normal and delay-load PE imports of a program that must stay offline.
pub fn check_offline(program: &str, bytes: &[u8]) -> Result<(), String> {
    imports::check(program, bytes)
}

/// The offline programs, also used in the test harness with hooks enabled.
pub const PROGRAMS: [&str; 3] = ["facet.exe", "facet-ui.exe", "facet-video.exe"];

/// Strings that belong only to scrolling capture. Ordinary scrolling in
/// Settings and wheel input in the editor must remain available.
pub fn scrolling_leak(bytes: &[u8]) -> Option<&'static str> {
    [
        "Scrolling",
        "scroll_max_height",
        "scroll_hint_shown",
        "home-mode-scrolling",
        "scene-overlay-scrolling",
        "M2 5V2h3m6 0h3v3M2 11v3h3m6 0h3v-3M8 3v10",
        "scroll_session.rs",
        "scroll_areas.rs",
        "snip-stitch",
        "Looking for a scrolling area",
        "Kept the part before it",
    ]
    .into_iter()
    .find(|name| {
        let wide: Vec<_> = name.encode_utf16().flat_map(u16::to_le_bytes).collect();
        find(bytes, name.as_bytes()).is_some() || find(bytes, &wide).is_some()
    })
}

/// The prefix every developer or test variable's name starts with.
const PREFIX: &str = "SNIP_";
/// [`PREFIX`] encoded as UTF-16LE.
const WIDE_PREFIX: &[u8; 10] = b"S\0N\0I\0P\0_\0";

/// A character a variable's name may go on with after [`PREFIX`].
fn name_char(c: u8) -> bool {
    c.is_ascii_uppercase() || c.is_ascii_digit() || c == b'_'
}

/// Every `SNIP_` name in `bytes` (the prefix followed by at least one upper-case letter,
/// digit or underscore), as UTF-8 or as UTF-16LE, once each, sorted. String literals sit
/// next to each other without a separator, so a name may run on into the next literal's
/// first capitals; it is reported all the same.
pub fn snip_names(bytes: &[u8]) -> Vec<String> {
    use std::io::BufRead;
    let mut names = Vec::new();
    let prefix = PREFIX.as_bytes();
    // Both UTF-8 and UTF-16LE prefixes start with 'S', so one pass over the binary finds
    // both encodings without allocating a second wide-prefix buffer or rescanning.
    let mut unread = bytes;
    while unread.len() >= prefix.len() {
        if unread.skip_until(prefix[0]).is_err() {
            break;
        }
        let start = bytes.len() - unread.len() - 1;
        let rest = &bytes[start..];
        if rest.starts_with(prefix) {
            let mut end = start + prefix.len();
            while end < bytes.len() && name_char(bytes[end]) {
                end += 1;
            }
            if end > start + prefix.len() {
                names.push(String::from_utf8_lossy(&bytes[start..end]).into_owned());
            }
        } else if rest.starts_with(WIDE_PREFIX) {
            let mut end = start + WIDE_PREFIX.len();
            let mut name = PREFIX.to_owned();
            while end + 1 < bytes.len() && bytes[end + 1] == 0 && name_char(bytes[end]) {
                name.push(char::from(bytes[end]));
                end += 2;
            }
            if name.len() > PREFIX.len() {
                names.push(name);
            }
        }
    }
    names.sort_unstable();
    names.dedup();
    names
}

/// What the installer's flags remap source folders to. A literal that ends in a letter and
/// a colon may stand right before one, which then reads like a drive's path.
const REMAPPED: [&str; 3] = ["/facet", "/cargo", "/rustc"];
/// Windows' own folder, which libraries name in their source; the same on every PC.
const WINDOWS: &str = r"C:\Windows\";

/// A character of a file or folder name, as far as [`drive_paths`] reads one.
fn path_char(c: u8) -> bool {
    c.is_ascii_alphanumeric() || b"._- +@()~".contains(&c)
}

/// Every path in `bytes` that starts at a drive letter and goes at least two names deep
/// (`X:\folder\name`, either separator, the second name at least 3 characters, which random
/// bytes do not make), as UTF-8 or as UTF-16LE, once each, sorted. String literals sit next
/// to each other without a separator, so what stands before the letter does not matter.
/// Left out: remapped folders ([`REMAPPED`]) and [`WINDOWS`].
pub fn drive_paths(bytes: &[u8]) -> Vec<String> {
    let mut found = Vec::new();
    for (colon, _) in bytes.iter().enumerate().filter(|(_, b)| **b == b':') {
        for step in [1, 2] {
            // The character `n` places after the colon; `None` when it is no character of
            // this width.
            let at = |n: usize| {
                let i = colon + n * step;
                let c = *bytes.get(i)?;
                (step == 1 || bytes.get(i + 1) == Some(&0)).then_some(c)
            };
            let Some(letter) = colon.checked_sub(step).map(|i| bytes[i]) else {
                continue;
            };
            let wide_letter = step == 1 || bytes[colon - 1] == 0;
            let separator = |n| at(n).is_some_and(|c| c == b'\\' || c == b'/');
            if !letter.is_ascii_alphabetic() || !wide_letter || !separator(1) {
                continue;
            }
            let name = |from: usize| {
                (from..)
                    .take_while(|&n| at(n).is_some_and(path_char))
                    .count()
            };
            let first = name(2);
            if first == 0 || !separator(2 + first) || name(3 + first) < 3 {
                continue;
            }
            let rest = (1..)
                .map_while(at)
                .take_while(|&c| path_char(c) || c == b'\\' || c == b'/');
            let path: String = [letter, b':']
                .into_iter()
                .chain(rest)
                .map(char::from)
                .collect();
            if !path.starts_with(WINDOWS) && !REMAPPED.iter().any(|r| path[2..].starts_with(r)) {
                found.push(path);
            }
        }
    }
    found.sort_unstable();
    found.dedup();
    found
}

/// Whether `bytes` (a program) holds [`snip_win::TEST_HOOKS_MARKER`]: it was built with
/// its crate's `test-hooks` feature.
pub fn has_hooks_marker(bytes: &[u8]) -> bool {
    find(bytes, snip_win::TEST_HOOKS_MARKER.as_bytes()).is_some()
}

/// Where `needle` first occurs in `haystack`.
fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    use std::io::BufRead;
    let first = *needle.first()?;
    let mut unread = haystack;
    while unread.len() >= needle.len() {
        // Skip a whole run without the first byte. At EOF skip_until can also
        // finish without a match, so check the candidate including that byte.
        unread.skip_until(first).ok()?;
        let at = haystack.len() - unread.len() - 1;
        if haystack[at..].starts_with(needle) {
            return Some(at);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #[test]
        fn single_pass_snip_names_matches_separate_utf8_and_utf16_scans(
            parts in prop::collection::vec(
                prop_oneof![
                    prop::collection::vec(any::<u8>(), 0..24),
                    Just(b"SNIP_".to_vec()),
                    Just(b"S\0N\0I\0P\0_\0".to_vec()),
                    Just(b"A1_".to_vec()),
                    Just(b"B\0_\x002\0".to_vec()),
                    Just(b"SNIP_SNIP_X".to_vec()),
                ],
                0..16,
            )
        ) {
            let bytes: Vec<u8> = parts.into_iter().flatten().collect();
            let mut expected = Vec::new();
            let prefix = PREFIX.as_bytes();
            let mut i = 0;
            while let Some(at) = find(&bytes[i..], prefix) {
                let start = i + at;
                let mut end = start + prefix.len();
                while end < bytes.len() && name_char(bytes[end]) {
                    end += 1;
                }
                if end > start + prefix.len() {
                    expected.push(String::from_utf8_lossy(&bytes[start..end]).into_owned());
                }
                i = start + 1;
            }
            let mut i = 0;
            while let Some(at) = find(&bytes[i..], WIDE_PREFIX) {
                let start = i + at;
                let mut end = start + WIDE_PREFIX.len();
                let mut name = PREFIX.to_owned();
                while end + 1 < bytes.len() && bytes[end + 1] == 0 && name_char(bytes[end]) {
                    name.push(char::from(bytes[end]));
                    end += 2;
                }
                if name.len() > PREFIX.len() {
                    expected.push(name);
                }
                i = start + 1;
            }
            expected.sort_unstable();
            expected.dedup();
            prop_assert_eq!(snip_names(&bytes), expected);
        }

        #[test]
        fn search_agrees_with_a_byte_walk(
            before in prop::collection::vec(any::<u8>(), 0..128),
            needle in prop::collection::vec(any::<u8>(), 1..64),
            after in prop::collection::vec(any::<u8>(), 0..32),
        ) {
            let mut bytes = before;
            // Same ends, different middle, followed by a real match at any alignment.
            let mut near = needle.clone();
            let middle = near.len() / 2;
            near[middle] ^= 1;
            bytes.extend_from_slice(&near);
            let reference = |s: &[u8]| s.windows(needle.len()).position(|w| w == needle);
            prop_assert_eq!(find(&bytes, &needle), reference(&bytes));
            bytes.extend_from_slice(&needle);
            bytes.extend_from_slice(&after);
            prop_assert_eq!(find(&bytes, &needle), reference(&bytes));
        }
    }

    #[test]
    fn scrolling_capture_is_distinct_from_ordinary_wheel_input() {
        assert_eq!(
            scrolling_leak(b"Scroll to pick a larger or smaller part"),
            None
        );
        assert_eq!(scrolling_leak(b"fooScrollingbar"), Some("Scrolling"));
        let wide: Vec<_> = "scroll_max_height"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        assert_eq!(scrolling_leak(&wide), Some("scroll_max_height"));
    }

    #[test]
    fn names_are_found_as_utf8_and_as_utf16() {
        let mut bytes = b"\0\0abcSNIP_DATA_DIRsettings.toml\0SNIP_\0SNIP_X1_Y".to_vec();
        for c in "zzSNIP_UI_MEASURE.".encode_utf16() {
            bytes.extend(c.to_le_bytes());
        }
        assert_eq!(
            snip_names(&bytes),
            ["SNIP_DATA_DIR", "SNIP_UI_MEASURE", "SNIP_X1_Y"]
        );
    }

    #[test]
    fn local_paths_are_found_as_utf8_and_as_utf16_and_remapped_ones_are_not() {
        let mut bytes = b"panickedQ:\\tools\\rust\\lib/core/str.rs\0R:/b/cargo/x.rs\0".to_vec();
        for c in "zS:\\src\\facet\0".encode_utf16() {
            bytes.extend(c.to_le_bytes());
        }
        assert_eq!(
            drive_paths(&bytes),
            [
                r"Q:\tools\rust\lib/core/str.rs",
                "R:/b/cargo/x.rs",
                r"S:\src\facet"
            ]
        );
        for clean in [
            &b"/rustc/src/library/core/str.rs /cargo/registry/src/x"[..],
            b"https://github.com/candygoogy/facet",
            b"of:/cargo\\registry\\src C:\\Windows\\Fonts",
            b"A:\\$,uSI N:\\:k:y: E:\\$|tVA x:\\a\\b :\\ab\\cde",
            b":",
            b"",
        ] {
            assert!(drive_paths(clean).is_empty(), "{:?}", drive_paths(clean));
        }
    }

    #[test]
    fn the_marker_is_found_only_whole() {
        let marker = snip_win::TEST_HOOKS_MARKER.as_bytes();
        let mut bytes = b"\0\x90code".to_vec();
        bytes.extend(marker);
        bytes.extend(b"more");
        assert!(has_hooks_marker(&bytes));
        assert!(!has_hooks_marker(&marker[..marker.len() - 1]));
        assert!(!has_hooks_marker(b""));
    }

    #[test]
    fn a_program_without_them_has_none() {
        assert!(snip_names(b"facet.exe snip-core snip ready SNIP_ Snip_DATA").is_empty());
        assert!(snip_names(b"").is_empty());
    }
}
