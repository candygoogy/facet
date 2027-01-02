#[test]
fn bench_refusal_skips_the_letter_but_releases_the_modifiers() {
    for ready in [false, true] {
        let mut sent = false;
        let mut released = false;
        let at = super::finish_shortcut(
            || ready,
            || {
                sent = true;
                Some(10)
            },
            || {
                released = true;
                true
            },
        );
        assert_eq!((at, sent, released), (ready.then_some(10), ready, true));
    }
}

use super::*;

#[test]
fn sampling_this_process_gives_plausible_figures() {
    let (private_bytes, _) =
        process_figures(std::process::id()).expect("the test process can be read");
    assert!(private_bytes > 0, "{private_bytes}");
    let process = first_process(|e| e.th32ProcessID == std::process::id()).unwrap();
    assert!(process.cntThreads > 0);
}
