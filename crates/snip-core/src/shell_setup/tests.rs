#![allow(clippy::unwrap_used)]

use super::*;
use std::collections::BTreeMap;

#[derive(Default)]
struct Memory(BTreeMap<(String, String), String>);
impl Store for Memory {
    fn read(&self, key: &str, name: &str) -> Option<String> {
        self.0.get(&(key.into(), name.into())).cloned()
    }
    fn write(&mut self, key: &str, name: &str, value: Option<&str>) {
        let index = (key.into(), name.into());
        if let Some(value) = value {
            self.0.insert(index, value.to_owned());
        } else {
            self.0.remove(&index);
        }
    }
}

#[derive(Default)]
struct Desktop {
    calls: Vec<&'static str>,
    blocked: bool,
}

impl Shell for Desktop {
    fn icons(&mut self, _: &Path) -> Result<(), String> {
        self.calls.push("icons");
        Ok(())
    }
    fn publish(&mut self, _: &Path, _: &Path) -> Result<(), String> {
        self.calls.push("publish");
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

#[test]
fn setup_replaces_the_list_and_failed_cleanup_remains_retryable() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/tmp")
        .join(format!("shell-setup-{}", std::process::id()));
    let mut store = Memory::default();
    let mut shell = Desktop::default();
    let exe = Path::new(r"D:\Program Files\Facet\facet.exe");
    remove(&dir, &mut store, &mut shell).unwrap();
    let existing = dir.join(Task::Colour.icon());
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(&existing, b"existing").unwrap();
    assert!(register(exe, &dir, &mut store, &mut shell).is_err());
    remove(&dir, &mut store, &mut shell).unwrap();
    assert_eq!(std::fs::read(&existing).unwrap(), b"existing");
    std::fs::remove_file(existing).unwrap();
    std::fs::remove_dir(&dir).unwrap();
    assert!(shell.calls.is_empty());
    for _ in 0..2 {
        register(exe, &dir, &mut store, &mut shell).unwrap();
        assert_eq!(shell.calls, ["notify", "icons", "publish"]);
        shell.calls.clear();
    }
    shell.blocked = true;
    assert!(remove(&dir, &mut store, &mut shell).is_err());
    assert!(dir.join(JOURNAL).is_file() && !store.0.is_empty());
    shell.blocked = false;
    remove(&dir, &mut store, &mut shell).unwrap();
    remove(&dir, &mut store, &mut shell).unwrap();
    assert_eq!(shell.calls, ["clear", "clear", "notify"]);
    assert!(store.0.is_empty() && !dir.exists());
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
