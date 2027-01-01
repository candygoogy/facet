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
        "facet.2026-02-29.log",
        "facet.2026-11-30.notes.log",
        "facet-helper-2026-12-19_10-00-00.log",
        "video-helper.2026-12-18.log",
        "panic.log",
    ];
    for name in unrelated {
        fs::write(path.join(name), b"keep")?;
    }
    fs::write(path.join("facet.2026-12-18.log"), b"legacy")?;
    fs::write(path.join("facet-2026-12-17_10-00-00.log.trim"), b"temp")?;
    for _ in 0..12 {
        Run::create(path, Role::Core, STAMP)?;
    }
    let current = Run::create(path, Role::Core, "2026-12-18_10-00-00")?;
    assert!(current.path.exists());
    assert!(!path.join("facet.2026-12-18.log").exists());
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
