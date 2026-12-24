//! Starting a real Facet program from a test: only one that keeps off the user's settings.
//!
//! A test copy is kept apart by environment variables, and a program built without the code
//! that reads them ignores them without a word: it then works on the user's own registry,
//! settings and journal. What a build reads differs from the test program's own (each crate
//! has its own features, `--release` turns `SNIP_TEST_REGISTRY` off), so the built program is
//! asked, by the markers it holds in its bytes, before any process starts.

use std::io::BufRead;
use std::path::Path;
use std::process::Command;

use crate::{TEST_HOOKS_MARKER, TEST_REGISTRY_MARKER};

/// The programs Facet is made of, side by side in one folder; they start each other.
const PROGRAMS: [&str; 3] = ["facet.exe", "facet-ui.exe", "facet-video.exe"];

/// The variables a test relies on to keep its copy off the user's settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeptApartBy {
    /// `SNIP_DATA_DIR` and `SNIP_NO_SYSTEM_CHANGES`: read with the `test-hooks` feature.
    DataFolder,
    /// `SNIP_TEST_REGISTRY` as well: read only by a debug build of facet.exe with
    /// `test-hooks`.
    TestRegistry,
}

/// Why a program holding `bytes` must not be started as a test copy, or `None` when it reads
/// every variable of `by`.
pub fn refusal(bytes: &[u8], by: KeptApartBy) -> Option<&'static str> {
    if !holds(bytes, TEST_HOOKS_MARKER.as_bytes()) {
        return Some(
            "it was built without the test-hooks feature, so it would ignore SNIP_DATA_DIR and \
             SNIP_NO_SYSTEM_CHANGES and use the user's own settings",
        );
    }
    if by == KeptApartBy::TestRegistry && !holds(bytes, TEST_REGISTRY_MARKER.as_bytes()) {
        return Some(
            "it would ignore SNIP_TEST_REGISTRY and change the user's own registry; only debug \
             builds read it, so run this test without --release",
        );
    }
    None
}

/// A command for the Facet program at `program`, to start as a test copy kept apart by `by`;
/// an error naming the reason, with nothing started, when it would ignore one of them.
pub fn test_command(program: &Path, by: KeptApartBy) -> Result<Command, String> {
    check(program, by)?;
    Ok(Command::new(program))
}

/// [`test_command`] for a program that may start the others beside it: each one there must be
/// kept apart by its data folder too.
pub fn test_command_with_others(program: &Path, by: KeptApartBy) -> Result<Command, String> {
    for other in PROGRAMS {
        let other = program.with_file_name(other);
        if other != program && other.exists() {
            check(&other, KeptApartBy::DataFolder)?;
        }
    }
    test_command(program, by)
}

fn check(program: &Path, by: KeptApartBy) -> Result<(), String> {
    let bytes = std::fs::read(program)
        .map_err(|e| format!("not started, cannot read {}: {e}", program.display()))?;
    refusal(&bytes, by).map_or(Ok(()), |why| {
        Err(format!("{} was not started: {why}", program.display()))
    })
}

/// Whether `needle` occurs in `bytes`. A debug build's own byte-by-byte search takes seconds
/// over a program; `skip_until` is the standard library's, always optimised.
fn holds(bytes: &[u8], needle: &[u8]) -> bool {
    let Some(&first) = needle.first() else {
        return true;
    };
    let mut unread = bytes;
    while unread.len() >= needle.len() {
        if unread.skip_until(first).is_err() {
            return false;
        }
        // `skip_until` also ends at the end of the bytes, without a match.
        let at = bytes.len() - unread.len() - 1;
        if bytes[at..].starts_with(needle) {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use KeptApartBy::{DataFolder, TestRegistry};

    /// A program's bytes with `markers` among its code.
    fn program(markers: &[&str]) -> Vec<u8> {
        let mut bytes = b"MZ\x90\0ffacet/te".to_vec();
        for marker in markers {
            bytes.extend(marker.as_bytes());
            bytes.extend(b"facet/test-\0");
        }
        bytes
    }

    #[test]
    fn a_program_is_refused_unless_it_reads_every_variable_relied_on() {
        let shipped = program(&[]);
        assert!(refusal(&shipped, DataFolder).unwrap().contains("DATA_DIR"));
        assert!(refusal(&shipped, TestRegistry).is_some());
        // A release build of `cargo test`: hooks on, no test registry.
        let release = program(&[TEST_HOOKS_MARKER]);
        assert_eq!(refusal(&release, DataFolder), None);
        let why = refusal(&release, TestRegistry).unwrap();
        assert!(why.contains("SNIP_TEST_REGISTRY") && why.contains("--release"));
        let debug = program(&[TEST_HOOKS_MARKER, TEST_REGISTRY_MARKER]);
        assert_eq!(refusal(&debug, DataFolder), None);
        assert_eq!(refusal(&debug, TestRegistry), None);
        // Half a marker, or none of the bytes, proves nothing.
        let cut = &TEST_HOOKS_MARKER[..TEST_HOOKS_MARKER.len() - 1];
        assert!(refusal(cut.as_bytes(), DataFolder).is_some());
        assert!(refusal(b"", TestRegistry).is_some());
    }

    #[test]
    fn no_command_is_made_for_a_refused_program_or_one_beside_it() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/tmp")
            .join(format!("snip-win-test-copy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let facet = dir.join("facet.exe");
        // One that cannot be read is not trusted either.
        assert!(test_command(&facet, DataFolder).is_err());
        std::fs::write(&facet, program(&[TEST_HOOKS_MARKER])).unwrap();
        assert!(test_command(&facet, DataFolder).is_ok());
        let refused = test_command(&facet, TestRegistry).unwrap_err();
        assert!(refused.contains("facet.exe was not started"), "{refused}");
        assert!(test_command_with_others(&facet, DataFolder).is_ok());
        std::fs::write(dir.join("facet-ui.exe"), program(&[])).unwrap();
        assert!(test_command(&facet, DataFolder).is_ok());
        let refused = test_command_with_others(&facet, DataFolder).unwrap_err();
        assert!(
            refused.contains("facet-ui.exe was not started"),
            "{refused}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
