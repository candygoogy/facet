//! Single instance: a second launch hands its arguments to the first and exits.
//!
//! The two launches are this test program started again as child processes, each running
//! only `instance_helper_process` with its role in an environment variable.

// A test program: unwrapping is how it reports failure.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use snip_win::{Launch, single_instance};

const ROLE: &str = "SNIP_WIN_INSTANCE_TEST_ROLE";
const NAME: &str = "SNIP_WIN_INSTANCE_TEST_NAME";
const HELPER: &str = "instance::instance_helper_process";

/// Does nothing in a normal test run. Started as a child with `ROLE` set, it plays the first
/// or the second launch.
#[test]
fn instance_helper_process() {
    let (Ok(role), Ok(name)) = (std::env::var(ROLE), std::env::var(NAME)) else {
        return;
    };
    match role.as_str() {
        "first" => {
            let Launch::First(guard) = single_instance(&name, &[]).unwrap() else {
                std::process::exit(3);
            };
            let (tx, rx) = mpsc::channel();
            guard.on_args(move |args| {
                let _ = tx.send(args);
            });
            println!("READY");
            std::io::stdout().flush().unwrap();
            let args = rx.recv_timeout(Duration::from_secs(10)).unwrap();
            let quoted: Vec<String> = args.iter().map(|a| format!("{a:?}")).collect();
            println!("ARGS [{}]", quoted.join(","));
            std::io::stdout().flush().unwrap();
        }
        "second" => {
            let args = vec!["capture".to_string(), "rectangle".to_string()];
            match single_instance(&name, &args).unwrap() {
                Launch::Forwarded => {}
                Launch::First(_) => std::process::exit(3),
            }
        }
        _ => std::process::exit(4),
    }
}

fn helper(role: &str, name: &str) -> Command {
    let mut c = Command::new(std::env::current_exe().unwrap());
    c.args([HELPER, "--exact", "--nocapture", "--test-threads=1"])
        .env(ROLE, role)
        .env(NAME, name);
    c
}

#[test]
fn second_launch_forwards_its_arguments() {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let name = format!("snip-test-{}-{nanos}", std::process::id());

    let mut first = helper("first", &name)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let out = first.stdout.take().unwrap();
    let (tx, lines) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(out).lines().map_while(Result::ok) {
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    let wait_for = |prefix: &str, deadline: Instant| -> Option<String> {
        loop {
            let left = deadline.checked_duration_since(Instant::now())?;
            let line = lines.recv_timeout(left).ok()?;
            // libtest writes `test <name> ... ` before the test's own output, on the same
            // line, so the marker can start mid-line.
            if let Some(at) = line.find(prefix) {
                return Some(line[at + prefix.len()..].to_string());
            }
        }
    };
    assert!(
        wait_for("READY", Instant::now() + Duration::from_secs(20)).is_some(),
        "the first launch did not start"
    );

    let started = Instant::now();
    let second = helper("second", &name)
        .stdout(Stdio::null())
        .status()
        .unwrap();
    assert!(
        second.success(),
        "the second launch did not forward: {second}"
    );
    let args = wait_for("ARGS ", started + Duration::from_secs(2));
    assert_eq!(args.as_deref(), Some(r#"["capture","rectangle"]"#));
    assert!(first.wait().unwrap().success());
}
