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
    blocked: bool,
    fail_at: Option<&'static str>,
}

impl Shell for Desktop {
    fn icons(&mut self, _: &Path) -> Result<(), String> {
        self.calls.push("icons");
        if self.fail_at == Some("icons") {
            return Err("icons".into());
        }
        Ok(())
    }
    fn publish(&mut self, _: &Path, _: &Path) -> Result<(), String> {
        self.calls.push("publish");
        if self.fail_at == Some("publish") {
            return Err("publish".into());
        }
        Ok(())
    }
    fn clear(&mut self) -> Result<(), String> {
        self.calls.push("clear");
        if self.blocked {
            Err("busy".into())
        } else {
            Ok(())
        }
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
        register(&exe, Some(true), &mut store, &mut shell).unwrap();
    }
    assert_eq!(
        shell.calls,
        ["notify", "icons", "publish", "icons", "publish"]
    );
    shell.calls.clear();
    shell.blocked = true;
    assert!(remove(&exe, &mut store, &mut shell).is_err());
    assert!(existing.is_file());
    shell.blocked = false;
    remove(&exe, &mut store, &mut shell).unwrap();
    remove(&exe, &mut store, &mut shell).unwrap();
    assert_eq!(shell.calls, ["notify", "clear", "clear", "clear"]);
    assert!(store.values.is_empty() && !dir.exists());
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
fn windows_switches_fresh_setup_only_installs_the_tasks() {
    let exe = installation("fresh");
    let mut store = Memory::default();
    let mut shell = Desktop::default();
    register(&exe, Some(false), &mut store, &mut shell).unwrap();
    assert!(store.values.is_empty(), "Open with must be opt-in");
    assert_eq!(store.writes, 0);
    remove(&exe, &mut store, &mut shell).unwrap();
    assert_eq!(shell.calls, ["icons", "publish", "clear"]);
    assert!(!exe.with_file_name(FOLDER).exists());
    std::fs::remove_dir(exe.parent().unwrap()).unwrap();
}

#[test]
fn setup_and_reload_respect_manual_edits_before_and_after_migration() {
    let exe = installation("settings");
    let root = exe.parent().unwrap();
    let roaming = root.join("roaming");
    let old = snip_settings::legacy_settings_dir(&roaming);
    let new = snip_settings::settings_file(&roaming);
    assert_eq!(preference(&roaming), Some(false));
    assert!(!roaming.exists());
    std::fs::create_dir_all(&old).unwrap();
    std::fs::write(old.join("settings.toml"), "[general]\nopen_with = true").unwrap();
    assert_eq!(preference(&roaming), Some(true));
    assert!(!new.parent().unwrap().exists());
    std::fs::create_dir_all(new.parent().unwrap()).unwrap();
    assert_eq!(preference(&roaming), Some(true));
    let mut store = Memory::default();
    let mut shell = Desktop::default();
    for on in [true, false, true, false] {
        let text = format!("[general]\nopen_with = {on}\n");
        std::fs::write(&new, text).unwrap();
        let wanted = preference(&roaming);
        assert_eq!(wanted, Some(on));
        for _ in 0..2 {
            register(&exe, wanted, &mut store, &mut shell).unwrap();
            assert_eq!(!store.values.is_empty(), on);
            let count = store.writes;
            shell.calls.clear();
            associate(&exe, &mut store, &mut shell, on, false).unwrap();
            assert_eq!(store.writes, count);
            assert!(shell.calls.is_empty());
        }
        for bad in [&b"broken ="[..], &[0xff]] {
            std::fs::write(&new, bad).unwrap();
            assert_eq!(preference(&roaming), None);
            let before = store.values.clone();
            register(&exe, preference(&roaming), &mut store, &mut shell).unwrap();
            assert_eq!(before, store.values);
        }
        remove(&exe, &mut store, &mut shell).unwrap();
        assert!(store.values.is_empty() && !exe.with_file_name(FOLDER).exists());
    }
    for text in ["[general]\nopen_with = 2", "[general]\npaused = true"] {
        std::fs::write(&new, text).unwrap();
        assert_eq!(preference(&roaming), Some(false));
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn windows_review_every_partial_setup_and_uninstall_is_retryable() {
    let exe = installation("interrupted");
    let mut store = Memory::default();
    let mut shell = Desktop::default();
    register(&exe, Some(true), &mut store, &mut shell).unwrap();
    let complete = store.values.clone();
    remove(&exe, &mut store, &mut shell).unwrap();
    for at in 1..=complete.len() {
        shell.calls.clear();
        let mut store = Memory {
            refuse_at: Some(at),
            ..Default::default()
        };
        assert!(register(&exe, Some(true), &mut store, &mut shell).is_err());
        assert!(shell.calls.ends_with(&["icons", "publish"]));
        register(&exe, Some(true), &mut store, &mut shell).unwrap();
        assert_eq!(store.values, complete);
        store.refuse_at = Some(store.writes + at);
        assert!(remove(&exe, &mut store, &mut shell).is_err());
        remove(&exe, &mut store, &mut shell).unwrap();
        assert!(store.values.is_empty());
    }
    for failure in ["icons", "publish"] {
        shell.fail_at = Some(failure);
        assert!(register(&exe, Some(true), &mut store, &mut shell).is_err());
        assert_eq!(store.values, complete);
        shell.fail_at = None;
        register(&exe, Some(true), &mut store, &mut shell).unwrap();
        remove(&exe, &mut store, &mut shell).unwrap();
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
