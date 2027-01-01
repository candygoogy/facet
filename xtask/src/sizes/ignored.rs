//! Count ignore attributes even when their condition is false on the checking machine.

use super::{Kind, Sizes, Token};
use std::ops::Range;

/// The file's modules plus the inline modules and function found by the size check.
/// The target itself (lib.rs, tests/all/main.rs, etc.) is absent from test filters.
fn test_path(path: &str, function: &str) -> String {
    let source = if let Some((_, file)) = path.split_once("/src/") {
        file
    } else {
        path.split_once("/tests/")
            .and_then(|(_, file)| file.split_once('/'))
            .map_or("", |(_, modules)| modules)
    };
    source
        .trim_end_matches(".rs")
        .split('/')
        .filter(|m| !matches!(*m, "" | "lib" | "mod" | "main"))
        .chain([function])
        .collect::<Vec<_>>()
        .join("::")
}

fn command_error(
    command: &str,
    package: &str,
    test: &str,
    hidden: (&[&str], &str),
) -> Option<String> {
    if command == "cargo xtask hidden" {
        let (packages, filter) = hidden;
        let exact = format!("test(={test})");
        return (!packages.contains(&package) || !filter.split('|').any(|s| s.trim() == exact))
            .then(|| format!("{test} is outside HIDDEN_SAFE"));
    }
    let words: Vec<_> = command.split_whitespace().collect();
    let start = words
        .iter()
        .position(|w| !w.contains('='))
        .unwrap_or(words.len());
    let (args, nextest) = match &words[start..] {
        ["cargo", "test", args @ ..] => (args, false),
        ["cargo", "nextest", "run", args @ ..] => (args, true),
        _ => return Some("give a cargo test or cargo nextest run command".into()),
    };
    let mut filter = false;
    let mut ignored = false;
    let mut own = false;
    let mut harness = false;
    let mut iter = args.iter().copied();
    while let Some(word) = iter.next() {
        match word {
            "--" => harness = true,
            "-p" if !harness => own = iter.next() == Some(package),
            "--test" | "--bin" | "--features" | "-F" | "--profile" | "--skip" => {
                iter.next();
            }
            "--run-ignored" if nextest && !harness => ignored = iter.next() == Some("only"),
            "--ignored" if !nextest && harness => ignored = true,
            _ => {
                let name = word.trim_matches(['\'', '"']);
                let name = name
                    .strip_prefix("test(")
                    .and_then(|n| n.strip_suffix(')'))
                    .unwrap_or(name);
                let name = name.trim_start_matches('=');
                filter |= test.split("::").any(|part| part == name) || test == name;
            }
        }
    }
    if !own {
        Some(format!("missing -p {package}"))
    } else if !ignored {
        Some(
            if nextest {
                "missing --run-ignored only"
            } else {
                "missing -- --ignored"
            }
            .into(),
        )
    } else if !filter {
        Some(format!("name the test {test} or one of its modules"))
    } else {
        None
    }
}

fn reason_error(
    reason: &str,
    package: &str,
    test: &str,
    functions: &[(String, Range<usize>)],
    hidden: (&[&str], &str),
) -> Option<String> {
    if !matches!(
        reason.split_once(':'),
        Some(("desktop" | "media" | "measure", _))
    ) {
        return Some("start the reason with desktop:, media: or measure:".into());
    }
    let mut parts = reason.split('`');
    while let (Some(before), Some(command)) = (parts.next(), parts.next()) {
        if parts.clone().next().is_none() {
            break;
        }
        if before.ends_with("started by the test ") {
            let known = functions
                .iter()
                .any(|(name, _)| name.rsplit("::").next() == Some(command));
            return (!known).then(|| format!("this file has no test {command}"));
        }
        if command.contains("cargo ") {
            return command_error(command, package, test, hidden);
        }
    }
    Some("put the command that runs this test in backticks".into())
}

pub(super) fn check(
    sizes: &mut Sizes,
    path: &str,
    code: &[Token<'_>],
    functions: &[(String, Range<usize>)],
    hidden: (&[&str], &str),
) {
    for (i, &(line, word)) in code.iter().enumerate() {
        if word != "ignore" || !attribute(&code[..i]) {
            continue;
        }
        let place = format!("{path}:{line}");
        sizes.add(Kind::Ignore, path.to_owned(), 1, place.clone());
        let Some((name, _)) = functions.iter().find(|(_, range)| range.start > i) else {
            sizes
                .violations
                .push(format!("{place}: expected a test function after ignore"));
            continue;
        };
        let package = path
            .strip_prefix("crates/")
            .unwrap_or(path)
            .split('/')
            .next()
            .unwrap_or_default();
        let test = test_path(path, name);
        let reason = match &code[i + 1..] {
            [(_, "="), (_, literal), ..] => literal
                .split_once('"')
                .and_then(|(_, s)| s.rsplit_once('"'))
                .map(|(s, _)| s),
            _ => None,
        };
        if let Some(problem) = reason_error(
            reason.unwrap_or_default(),
            package,
            &test,
            functions,
            hidden,
        ) {
            sizes
                .violations
                .push(format!("{place}: ignored test {name}: {problem}"));
        }
    }
}

/// A bare attribute, or an attribute after the condition in cfg_attr. Skip balanced
/// groups so an identifier in a condition such as any(unix, ignore) does not count.
fn attribute(before: &[Token<'_>]) -> bool {
    if let [.., (_, "#"), (_, "[")] = before {
        return true;
    }
    if !matches!(before.last(), Some((_, ","))) {
        return false;
    }
    let mut depth = 0;
    for (i, &(_, token)) in before.iter().enumerate().rev() {
        match token {
            ")" | "]" | "}" => depth += 1,
            "(" if depth == 0 => return matches!(&before[..i], [.., (_, "cfg_attr")]),
            "[" | "{" if depth == 0 => return false,
            "(" | "[" | "{" => depth -= 1,
            _ => {}
        }
    }
    false
}
