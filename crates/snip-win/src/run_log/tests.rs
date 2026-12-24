use super::*;
use proptest::prelude::*;

struct Folder(PathBuf);
impl Folder {
    fn new(test: &str) -> Self {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/tmp")
            .join(format!("log-{test}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        Self(path)
    }
}
impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const STAMP: &str = "2026-12-19_10-00-00";

proptest! {
    #[test]
    fn run_names_round_trip(second in 0..60u32, n in 1..=1000u32, helper in any::<bool>()) {
        let stamp = format!("2028-02-29_01-02-{second:02}");
        let (role,other) = if helper {(Role::Helper,Role::Core)} else {(Role::Core,Role::Helper)};
        let name=format!("{}{}{}.log",role.prefix(),stamp,if n==1 {String::new()} else {format!("-{n}")});
        prop_assert_eq!(role.key(&name),Some((stamp.as_str(),n)));
        prop_assert!(!other.matches(&name));
    }
}

#[test]
fn prune_only_complete_names_and_preserve_current_on_rollback() -> io::Result<()> {
    let dir = Folder::new("prune");
    let path = &dir.0;
    fs::create_dir_all(path)?;
    let unrelated = [
        "facet-2026-02-29_10-00-00.log",
        "facet-2026-12-19_10-00-00-01.log",
        "facet-2026-12-19_10-00-00-1.log",
        "facet-2026-12-19_24-00-00.log",
        "facet.notes.log",
        "snip.2026-02-29.log",
        "snip.2026-11-30.notes.log",
        "facet-helper-2026-12-19_10-00-00.log",
        "video-helper.2026-12-18.log",
        "panic.log",
    ];
    for name in unrelated {
        fs::write(path.join(name), b"keep")?;
    }
    fs::write(path.join("facet.2026-12-18.log"), b"legacy")?;
    fs::write(path.join("snip.2026-11-30.log"), b"migrated")?;
    fs::write(path.join("facet-2026-12-17_10-00-00.log.trim"), b"temp")?;
    for _ in 0..12 {
        Run::create(path, Role::Core, STAMP)?;
    }
    let current = Run::create(path, Role::Core, "2026-12-18_10-00-00")?;
    assert!(current.path.exists());
    assert!(!path.join("facet.2026-12-18.log").exists());
    assert!(!path.join("snip.2026-11-30.log").exists());
    assert!(!path.join("facet-2026-12-17_10-00-00.log.trim").exists());
    for name in unrelated {
        assert_eq!(fs::read(path.join(name))?, b"keep");
    }
    drop(current);
    assert_eq!(fs::read_dir(path)?.count(), unrelated.len() + KEEP);
    assert!(path.join("facet-2026-12-19_10-00-00-12.log").is_file());
    Ok(())
}

#[test]
fn trims_twice_retaining_whole_events_and_a_single_marker() -> io::Result<()> {
    let dir = Folder::new("twice");
    let mut log = Run::create(&dir.0, Role::Core, STAMP)?;
    let payload = "\u{f8}".repeat(1024);
    for i in 0..2300 {
        log.write_all(
            format!("2026-12-19 10:00:00.001 [0.001] INFO event {i}\n{payload}\n").as_bytes(),
        )?;
    }
    let text = fs::read_to_string(&log.path)?;
    assert!(text.len() <= CAP as usize);
    assert_eq!(text.matches("earlier log entries omitted").count(), 1);
    assert!(text.contains("event 0\n"));
    assert!(text.contains("event 2299\n"));
    assert!(!text.contains("event 500\n"));
    let mut lines = text.lines();
    while let Some(header) = lines.next() {
        if header.starts_with('[') {
            continue;
        }
        assert!(header.starts_with("2026-12-19"));
        assert_eq!(
            lines.next().and_then(|s| s.strip_prefix(' ')),
            Some(payload.as_str())
        );
    }
    Ok(())
}

#[test]
fn pruning_cannot_remove_an_active_helper_between_close_and_reopen() -> io::Result<()> {
    let dir = Folder::new("active");
    let mut active = Run::create(&dir.0, Role::Helper, STAMP)?;
    active.write_all(b"parent\n")?;
    active.file.take();
    for _ in 0..KEEP {
        Run::create(&dir.0, Role::Helper, "2026-12-19_10-01-00")?;
    }
    active.write_all(b"child\n")?;
    assert_eq!(fs::read(&active.path)?, b"parent\nchild\n");
    let path = active.path.clone();
    drop(active);
    Run::create(&dir.0, Role::Helper, "2026-12-19_10-02-00")?;
    assert!(!path.exists());
    Ok(())
}

#[test]
fn lock_defers_replace_without_losing_records() -> io::Result<()> {
    use std::os::windows::fs::OpenOptionsExt;
    let dir = Folder::new("locked");
    let mut log = Run::create(&dir.0, Role::Core, STAMP)?;
    let block = format!("{}\n", "a".repeat(65535));
    for _ in 0..32 {
        log.write_all(block.as_bytes())?;
    }
    let lock = OpenOptions::new()
        .read(true)
        .share_mode(3)
        .open(&log.path)?;
    log.write_all(b"kept\n")?;
    assert_eq!(fs::metadata(&log.path)?.len(), CAP + 5);
    drop(lock);
    log.write_all(block.as_bytes())?;
    log.write_all(b"new\n")?;
    assert!(log.size < CAP);
    let text = fs::read_to_string(&log.path)?;
    assert!(text.contains("kept\n") && text.ends_with("new\n"));
    Ok(())
}

#[test]
fn daily_status_on_activity_and_error_summary_after_recovery() -> io::Result<()> {
    let dir = Folder::new("day");
    let mut log = Run::create(&dir.0, Role::Core, STAMP)?;
    log.errors = 2;
    for _ in 0..2 {
        log.write_all(b"2026-12-20 09:00:00.000 [82800.000] INFO awake\n")?;
    }
    let text = fs::read_to_string(&log.path)?;
    assert_eq!(text.matches("still running").count(), 1);
    assert_eq!(text.matches("io_errors=2").count(), 1);
    Ok(())
}

#[test]
fn actual_tracing_writer_keeps_multiline_records_together() -> io::Result<()> {
    let dir = Folder::new("stream");
    let run = Run::create(&dir.0, Role::Helper, STAMP)?;
    let path = run.path.clone();
    let (writer, guard) = tracing_appender::non_blocking(run);
    let subscriber = tracing_subscriber::fmt()
        .with_timer(Clock(Instant::now()))
        .with_writer(writer)
        .with_ansi(false)
        .with_target(false)
        .finish();
    tracing::subscriber::with_default(subscriber, || {
        tracing::info!("first\nsecond");
        tracing::info!(frames = 0, "last");
    });
    drop(guard);
    let text = fs::read_to_string(path)?;
    assert!(text.contains("first\n second\n"), "{text}");
    assert!(
        text.contains(" utc_ms=") && text.contains("last frames=0"),
        "{text}"
    );
    Ok(())
}

/// A message is heard by the test that listens for it although another thread, listening to
/// nothing, reached it first: tests run beside each other.
#[test]
fn events_are_heard_whichever_thread_logs_them_first() {
    let says = || tracing::info!("one place in the code");
    let heard = events(|| {
        std::thread::scope(|s| s.spawn(says).join()).unwrap();
        says();
    });
    assert_eq!(heard.matches("one place in the code").count(), 1, "{heard}");
}
