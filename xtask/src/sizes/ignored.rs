//! Count ignore attributes even when their condition is false on the checking machine.

use super::public::{Programs, in_library, package_of};
use super::{Kind, Sizes, Token};
use std::collections::HashMap;
use std::ops::Range;

/// The packages and the exact filter of `cargo xtask hidden`.
pub type Hidden<'a> = (&'a [&'a str], &'a str);

/// Files a `#[path]` puts at another place, with the file and the name of their module.
pub(super) type Moved<'a> = HashMap<String, (&'a str, &'a str)>;

pub(super) fn moved<'a>(files: &'a [(String, String)], tokens: &[Vec<Token<'a>>]) -> Moved<'a> {
    let mut moved = HashMap::new();
    for ((path, _), code) in files.iter().zip(tokens) {
        for part in code.windows(6) {
            if let [
                (_, "path"),
                (_, "="),
                (_, file),
                (_, "]"),
                (_, "mod"),
                (_, name),
            ] = part
                && let Some((folder, _)) = path.rsplit_once('/')
            {
                let file = format!("{folder}/{}", file.trim_matches('"'));
                moved.insert(file, (path.as_str(), *name));
            }
        }
    }
    moved
}

/// The file's modules as test filters show them. The target itself (lib.rs,
/// tests/all/main.rs, etc.) is absent from them.
fn modules(path: &str, moved: &Moved<'_>) -> String {
    if let Some((parent, name)) = moved.get(path) {
        return modules(parent, moved) + name + "::";
    }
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
        .map(|m| format!("{m}::"))
        .collect()
}

/// The command must select this test and no other. Returns what it has to hold.
fn command_error(command: &str, path: &str, test: &str, hidden: Hidden<'_>) -> Option<String> {
    let package = package_of(path);
    if command == "cargo xtask hidden" {
        let (packages, filter) = hidden;
        let exact = format!("test(={test})");
        return (!packages.contains(&package) || !filter.split('|').any(|s| s.trim() == exact))
            .then(|| format!("{test} is outside HIDDEN_SAFE"));
    }
    let target = match path.split_once("/tests/") {
        Some((folder, file)) if !folder.contains("/src") => {
            let target = file.split('/').next().unwrap_or_default();
            format!("--test {}", target.trim_end_matches(".rs"))
        }
        _ => "--lib".to_owned(),
    };
    let wanted = format!("cargo test -p {package} {target} {test} -- --ignored --exact");
    // What may be added: variables in front, a release build, features and the output.
    let mut words = command
        .split_whitespace()
        .skip_while(|word| word.contains('='));
    let mut plain = Vec::new();
    while let Some(word) = words.next() {
        match word {
            "--release" | "--nocapture" => {}
            "--features" => _ = words.next(),
            _ => plain.push(word),
        }
    }
    (plain.join(" ") != wanted).then(|| {
        format!("the command needs `{wanted}`, and the features and variables of the test")
    })
}

fn reason_error(
    reason: &str,
    (path, name, test): (&str, &str, &str),
    functions: &[(String, Range<usize>)],
    hidden: Hidden<'_>,
) -> Option<String> {
    if !matches!(
        reason.split_once(':'),
        Some(("desktop" | "media" | "measure", _))
    ) {
        return Some("start the reason with desktop:, media: or measure:".into());
    }
    let mut parts = reason.split('`');
    while let (Some(before), Some(command)) = (parts.next(), parts.next()) {
        if before.ends_with("started by the test ") {
            let known = functions
                .iter()
                .any(|(other, _)| other != name && other.rsplit("::").next() == Some(command));
            return (!known).then(|| format!("this file has no other test {command}"));
        }
        if command.contains("cargo ") {
            return command_error(command, path, test, hidden);
        }
    }
    Some("put the command that runs this test in backticks".into())
}

pub(super) fn check(
    sizes: &mut Sizes,
    path: &str,
    code: &[Token<'_>],
    functions: &[(String, Range<usize>)],
    moved: &Moved<'_>,
    programs: &Programs<'_>,
    hidden: Hidden<'_>,
) {
    let in_program = path.contains("/src/") && !in_library(path, programs);
    for (i, &(line, word)) in code.iter().enumerate() {
        if word != "ignore" || !attribute(&code[..i]) {
            continue;
        }
        let place = format!("{path}:{line}");
        sizes.add(Kind::Ignore, path.to_owned(), 1, place.clone());
        if in_program {
            sizes.violations.push(format!(
                "{place}: put an ignored test in the library or in tests/, not in a program"
            ));
            continue;
        }
        let Some((name, _)) = functions.iter().find(|(_, range)| range.start > i) else {
            sizes
                .violations
                .push(format!("{place}: expected a test function after ignore"));
            continue;
        };
        let test = modules(path, moved) + name;
        let reason = match &code[i + 1..] {
            [(_, "="), (_, literal), ..] => literal
                .split_once('"')
                .and_then(|(_, s)| s.rsplit_once('"'))
                .map(|(s, _)| s),
            _ => None,
        };
        let problem = reason_error(
            reason.unwrap_or_default(),
            (path, name, &test),
            functions,
            hidden,
        );
        if let Some(problem) = problem {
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
