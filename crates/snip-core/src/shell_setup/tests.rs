#![allow(clippy::unwrap_used)]

use super::*;
use std::collections::BTreeMap;

#[derive(Default)]
struct Memory {
    values: BTreeMap<(String, String), String>,
    writes: usize,
    refuse_at: Option<usize>,
}

impl Store for Memory {
    fn read(&self, key: &str, name: &str) -> Option<String> {
        self.values.get(&(key.into(), name.into())).cloned()
    }
    fn write(&mut self, key: &str, name: &str, value: Option<&str>) {
        self.writes += 1;
        if self.refuse_at == Some(self.writes) {
            return;
        }
        let index = (key.into(), name.into());
        if let Some(value) = value {
            self.values.insert(index, value.to_owned());
        } else {
            self.values.remove(&index);
        }
    }
}

#[derive(Default)]
struct Desktop {
    calls: Vec<&'static str>,
    fail_at: Option<&'static str>,
}

impl Desktop {
    fn call(&mut self, name: &'static str) -> Result<(), String> {
        self.calls.push(name);
        if self.fail_at == Some(name) {
            return Err(name.into());
        }
        Ok(())
    }
}

impl Shell for Desktop {
    fn icons(&mut self, _: &Path) -> Result<(), String> {
        self.call("icons")
    }
    fn publish(&mut self, _: &Path, _: &Path) -> Result<(), String> {
        self.call("publish")
    }
    fn clear(&mut self) -> Result<(), String> {
        self.call("clear")
    }
    fn changed(&mut self) {
        self.calls.push("notify");
    }
}

fn installation(name: &str) -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/tmp")
        .join(format!("shell-{name}-{}", std::process::id()))
        .join("facet.exe")
}

#[test]
fn setup_replaces_the_list_and_failed_cleanup_remains_retryable() {
    let exe = installation("retry");
    let dir = exe.with_file_name(FOLDER);
    let mut store = Memory::default();
    let mut shell = Desktop::default();
    std::fs::create_dir_all(&dir).unwrap();
    let existing = dir.join(Task::Colour.icon());
    std::fs::write(&existing, b"old").unwrap();
    for _ in 0..2 {
        register(&exe, &mut shell).unwrap();
    }
    assert_eq!(shell.calls, ["icons", "publish", "icons", "publish"]);
    shell.calls.clear();
    shell.fail_at = Some("clear");
    assert!(remove(&exe, &mut store, &mut shell).is_err());
    assert!(existing.is_file());
    shell.fail_at = None;
    remove(&exe, &mut store, &mut shell).unwrap();
    remove(&exe, &mut store, &mut shell).unwrap();
    assert_eq!(shell.calls, ["clear", "clear", "clear"]);
    assert!(store.values.is_empty() && !dir.exists());
    std::fs::remove_dir(exe.parent().unwrap()).unwrap();
}

#[test]
fn an_icon_in_use_does_not_keep_facet_installed() {
    use std::os::windows::fs::OpenOptionsExt;
    let exe = installation("held");
    let dir = exe.with_file_name(FOLDER);
    std::fs::create_dir_all(&dir).unwrap();
    for task in Task::ALL {
        std::fs::write(dir.join(task.icon()), b"icon").unwrap();
    }
    let icon = dir.join(Task::Colour.icon());
    let held = std::fs::File::options()
        .read(true)
        .share_mode(1)
        .open(&icon)
        .unwrap();
    let left = || remove(&exe, &mut Memory::default(), &mut Desktop::default());
    assert_eq!(left(), Ok(false));
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
    drop(held);
    assert_eq!(left(), Ok(true));
    assert!(!dir.exists());
    std::fs::remove_dir(exe.parent().unwrap()).unwrap();
}

#[test]
fn unused_icon_names_are_created_exclusively() {
    let exe = installation("icons");
    let dir = exe.with_file_name(FOLDER);
    std::fs::create_dir_all(&dir).unwrap();
    let name = Task::Screenshot.icon();
    let other = dir.join("keep");
    std::fs::write(&other, b"mine").unwrap();
    let collision = dir.join(format!("{name}.tmp"));
    std::fs::hard_link(&other, &collision).unwrap();
    put_icon(&dir, &name, b"fresh").unwrap();
    assert_eq!(std::fs::read(&other).unwrap(), b"mine");
    assert_eq!(std::fs::read(dir.join(name)).unwrap(), b"fresh");
    remove(&exe, &mut Memory::default(), &mut Desktop::default()).unwrap();
    assert!(other.exists() && collision.exists());
    std::fs::remove_dir_all(exe.parent().unwrap()).unwrap();
}

#[test]
fn windows_review_setup_never_replays_a_saved_choice() {
    let exe = installation("single-writer");
    let mut store = Memory::default();
    let mut shell = Desktop::default();
    register(&exe, &mut shell).unwrap();
    assert_eq!(shell.calls, ["icons", "publish"]);
    for on in [false, true, false, true] {
        let before = store.values.clone();
        register(&exe, &mut shell).unwrap();
        assert_eq!(store.values, before);
        open_with::apply(&mut store, &exe, on, || shell.changed()).unwrap();
        assert_eq!(!store.values.is_empty(), on);
        let count = store.writes;
        shell.calls.clear();
        open_with::apply(&mut store, &exe, on, || shell.changed()).unwrap();
        assert_eq!(store.writes, count);
        assert!(shell.calls.is_empty());
    }
    let complete = store.values.clone();
    for failure in ["icons", "publish"] {
        shell.fail_at = Some(failure);
        assert!(register(&exe, &mut shell).is_err());
        shell.fail_at = None;
        register(&exe, &mut shell).unwrap();
    }
    assert_eq!(store.values, complete);
    for at in 1..=complete.len() {
        let mut store = Memory {
            refuse_at: Some(at),
            ..Default::default()
        };
        assert!(open_with::apply(&mut store, &exe, true, || shell.changed()).is_err());
        open_with::apply(&mut store, &exe, true, || shell.changed()).unwrap();
        assert_eq!(store.values, complete);
        store.refuse_at = Some(store.writes + at);
        assert!(remove(&exe, &mut store, &mut shell).unwrap());
        assert!(store.values.is_empty(), "a transient refusal needs a retry");
        assert_eq!(shell.calls.last(), Some(&"clear"));
        assert!(remove(&exe, &mut store, &mut shell).unwrap());
        assert!(store.values.is_empty());
    }
    std::fs::remove_dir(exe.parent().unwrap()).unwrap();
}

#[test]
fn each_task_has_a_distinct_readable_icon_at_each_scale() {
    let renderer = Renderer::new(Backend::Software).unwrap();
    let icons = Task::ALL.map(|task| icon(&renderer, task).unwrap());
    for (i, &size) in SIZES.iter().enumerate() {
        let mut images = Vec::new();
        for bytes in &icons {
            let at = 6 + 16 * i;
            let number = |pos| u32::from_le_bytes(bytes[pos..pos + 4].try_into().unwrap()) as usize;
            let offset = number(at + 12);
            let png = &bytes[offset..offset + number(at + 8)];
            let picture = snip_output::open_picture_bytes(png).unwrap();
            assert_eq!(picture.size, Size { w: size, h: size });
            assert!(
                picture
                    .bgra
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .any(|p| p[2] > 170 && p[3] == 255)
            );
            assert!(!images.contains(&picture));
            if let Some(dir) = std::env::var_os("FACET_SHELL_PICTURES")
                && size == 32
            {
                std::fs::write(
                    Path::new(&dir).join(format!("task-{}.png", images.len())),
                    png,
                )
                .unwrap();
            }
            images.push(picture);
        }
    }
}

#[test]
fn only_successful_setup_registers_the_shell_at_normal_rights() {
    let iss = include_str!("../../../../installer/snip.iss");
    assert_eq!(iss.matches(INSTALL).count(), 1);
    let registration = iss
        .split_once("<event('CurStepChanged')>")
        .unwrap()
        .1
        .split_once("procedure RegisterFacetShell(CurStep: TSetupStep);")
        .unwrap()
        .1
        .split_once("\nend;")
        .unwrap()
        .0;
    let (guard, call) = registration.split_once(INSTALL).unwrap();
    assert!(guard.contains("(CurStep = ssDone) and not HandElevated()"));
    assert!(!guard.contains("ssPostInstall"));
    assert!(call.contains("SW_HIDE, ewWaitUntilTerminated"));
    assert!(!iss.contains("[Registry]"));
}
