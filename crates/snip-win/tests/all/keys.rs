//! The keyboard hook and registered hotkeys against real Windows input.

// A test program: unwrapping is how it reports failure.

use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use snip_settings::Shortcut;
use snip_win::{HookEvent, HotKeys, KeyboardHook, Trigger};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_KEYUP, SendInput,
    VIRTUAL_KEY, VK_F9, VK_LCONTROL, VK_LMENU,
};

const ROLE: &str = "SNIP_WIN_KEYS_TEST_ROLE";
const HELPER: &str = "keys::keys_helper_process";
/// Held by the helper process in `taken_hotkey_is_listed`.
const TAKEN: &str = "Ctrl+Alt+Shift+F9";
/// Free, so only `TAKEN` may be listed.
const FREE: &str = "Ctrl+Alt+Shift+F11";

fn key(vk: VIRTUAL_KEY, up: bool) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: 0,
                dwFlags: if up {
                    KEYEVENTF_KEYUP
                } else {
                    KEYBD_EVENT_FLAGS(0)
                },
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

#[test]
#[ignore = "desktop: sends Ctrl+Alt+F9 fifty times. When the user is away, run `cargo test -p snip-win --test all keys::hook_sees_every_press -- --ignored --exact`"]
fn hook_sees_every_press() {
    let fired = Arc::new(AtomicU32::new(0));
    let counter = Arc::clone(&fired);
    let shortcut: Shortcut = "Ctrl+Alt+F9".parse().unwrap();
    let hook = KeyboardHook::install_with_delay(
        vec![(shortcut, Trigger::Screenshot)],
        Arc::default(),
        move |e| {
            if matches!(e, HookEvent::Trigger(Trigger::Screenshot, _)) {
                counter.fetch_add(1, Ordering::SeqCst);
            }
        },
    )
    .unwrap();
    let press = [
        key(VK_LCONTROL, false),
        key(VK_LMENU, false),
        key(VK_F9, false),
        key(VK_F9, true),
        key(VK_LMENU, true),
        key(VK_LCONTROL, true),
    ];
    for _ in 0..50 {
        // SAFETY: six filled-in keyboard INPUTs of the stated size.
        let sent = unsafe { SendInput(&press, size_of::<INPUT>() as i32) };
        assert_eq!(sent, 6);
        std::thread::sleep(Duration::from_millis(20));
    }
    let deadline = Instant::now() + Duration::from_secs(2);
    while fired.load(Ordering::SeqCst) < 50 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(fired.load(Ordering::SeqCst), 50);
    assert!(hook.is_alive());
}

/// Does nothing in a normal test run. Started as a child with `ROLE` set, it holds `TAKEN`
/// until its input closes.
#[test]
fn keys_helper_process() {
    if std::env::var(ROLE).as_deref() != Ok("hold") {
        return;
    }
    let taken: Shortcut = TAKEN.parse().unwrap();
    let held = HotKeys::register(vec![(taken, Trigger::Screenshot)], |_| {}).unwrap();
    println!("READY");
    std::io::stdout().flush().unwrap();
    let mut line = String::new();
    let _ = std::io::stdin().read_line(&mut line);
    drop(held);
}

#[test]
fn taken_hotkey_is_listed() {
    let mut holder = Command::new(std::env::current_exe().unwrap())
        .args([HELPER, "--exact", "--nocapture", "--test-threads=1"])
        .env(ROLE, "hold")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let out = BufReader::new(holder.stdout.take().unwrap());
    let (tx, lines) = mpsc::channel();
    std::thread::spawn(move || {
        for line in out.lines().map_while(Result::ok) {
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    // libtest writes `test <name> ... ` before the test's own output, on the same line.
    let deadline = Instant::now() + Duration::from_secs(20);
    let ready = std::iter::from_fn(|| {
        let left = deadline.checked_duration_since(Instant::now())?;
        lines.recv_timeout(left).ok()
    })
    .any(|line| line.contains("READY"));
    if !ready {
        drop(holder.stdin.take());
        let _ = holder.kill();
        panic!("the helper could not register {TAKEN}");
    }

    let taken: Shortcut = TAKEN.parse().unwrap();
    let free: Shortcut = FREE.parse().unwrap();
    let result = HotKeys::register(
        vec![(taken, Trigger::Screenshot), (free, Trigger::Record)],
        |_| {},
    );
    drop(holder.stdin.take());
    assert!(holder.wait().unwrap().success());
    assert_eq!(result.err(), Some(vec![taken]));
}
