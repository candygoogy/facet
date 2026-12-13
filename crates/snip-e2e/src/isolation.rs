//! Evidence from a test copy of Core, before the harness may drive it.

/// The log has no PID. Require both the spawned child answering Status on the pipe
/// for SNIP_DATA_DIR and Core's own confirmation in that folder's fresh log.
pub fn confirmed(child: u32, server: Option<u32>, log: &str) -> bool {
    server == Some(child)
        && log.split_inclusive('\n').any(|line| {
            line.ends_with('\n')
                && line
                    .trim_end()
                    .ends_with(" INFO system changes off: no Windows setting is changed")
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    const OFF: &str =
        "2026-12-13T10:00:00Z  INFO system changes off: no Windows setting is changed\n";

    #[test]
    fn only_the_child_on_the_test_pipe_can_confirm_isolation() {
        for child in [1, 42, u32::MAX] {
            assert!(confirmed(child, Some(child), OFF));
            assert!(!confirmed(child, None, OFF));
            assert!(!confirmed(child, Some(child - 1), OFF));
        }
    }

    #[test]
    fn ready_or_a_partial_log_is_not_confirmation() {
        for prefix in 0..OFF.len() {
            assert!(!confirmed(42, Some(42), &OFF[..prefix]));
        }
        let start = "2026-12-13T10:00:00Z  INFO Core started keys=true windows=true\n";
        assert!(!confirmed(42, Some(42), start));
        assert!(confirmed(42, Some(42), &format!("{OFF}{start}")));
    }
}
