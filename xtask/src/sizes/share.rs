//! How much code is the app's own, and how much is there only for tests: everything in a
//! `tests` folder, what is compiled only for tests, and the program that tests the whole app.
//! It reads the forms this code uses. It doesn't follow `include!` or a path inside `cfg_attr`.

use super::{Token, code_lines};
use std::collections::BTreeSet;
use std::ops::Range;

/// The folder with the app's own code.
const APP: &str = "crates/";
/// The package that tests the whole app from outside.
const TEST_PACKAGE: &str = "crates/snip-e2e/";
/// The features the shipped app is never built with.
const TEST_ONLY: [&str; 3] = ["\"test-support\"", "\"test-hooks\"", "\"crash-test\""];

/// The lines of test code in every 1,000 lines of code, and the lines of the app's own code:
/// everything in `crates` that isn't test code. Comments and blank lines are left out.
pub(super) fn count(files: &[(String, String)], tokens: &[Vec<Token<'_>>]) -> (usize, usize) {
    let mut whole: BTreeSet<String> = BTreeSet::new();
    let mut next: Vec<usize> = (0..files.len())
        .filter(|&i| {
            let path = &files[i].0;
            path.starts_with(TEST_PACKAGE) || path.contains("/tests/") && !path.contains("/src/")
        })
        .collect();
    let mut parts = vec![Vec::new(); files.len()];
    for (i, (path, _)) in files.iter().enumerate() {
        let marked = marked(&tokens[i]);
        for part in &marked {
            next.extend(modules(path, &tokens[i], part.clone(), files));
        }
        parts[i] = marked;
    }
    // A module of a test file is test code as well, wherever its own file is.
    while let Some(i) = next.pop() {
        if whole.insert(files[i].0.clone()) {
            next.extend(modules(&files[i].0, &tokens[i], 0..tokens[i].len(), files));
        }
    }
    let (mut tests, mut all, mut app) = (0, 0, 0);
    for (((path, _), tokens), parts) in files.iter().zip(tokens).zip(parts) {
        let lines = code_lines(tokens).len();
        all += lines;
        let only_tests = if whole.contains(path) {
            lines
        } else {
            parts
                .into_iter()
                .map(|p| code_lines(&tokens[p]).len())
                .sum()
        };
        tests += only_tests;
        if path.starts_with(APP) {
            app += lines.saturating_sub(only_tests);
        }
    }
    ((tests * 1000).checked_div(all).unwrap_or_default(), app)
}

/// The tests, and the items and statements that only a build for tests has, with their
/// attributes.
fn marked(code: &[Token<'_>]) -> Vec<Range<usize>> {
    let mut found = Vec::new();
    let mut at = 0;
    while at < code.len() {
        let (mut end, mut tests) = (at, false);
        loop {
            let attribute = &code[end..attribute_end(code, end)];
            tests |= match attribute {
                [] => break,
                [_, _, (_, "test"), (_, "]")] => true,
                [_, _, (_, "cfg"), (_, "("), condition @ .., _, _] => needs_tests(condition),
                _ => false,
            };
            end += attribute.len();
        }
        if tests {
            end = item_end(code, end);
            found.push(at..end);
        }
        at = end.max(at + 1);
    }
    found
}

/// Whether `condition` never holds in the shipped app.
fn needs_tests(condition: &[Token<'_>]) -> bool {
    let (every, parts) = match condition {
        [(_, "all"), (_, "("), parts @ .., (_, ")")] => (false, parts),
        [(_, "any"), (_, "("), parts @ .., (_, ")")] => (true, parts),
        [(_, "test")] => return true,
        [(_, "feature"), (_, "="), (_, name)] => return TEST_ONLY.contains(name),
        _ => return false,
    };
    let mut depth = 0_usize;
    let mut parts = parts.split(|(_, token)| {
        match *token {
            "(" => depth += 1,
            ")" => depth -= 1,
            _ => {}
        }
        depth == 0 && *token == ","
    });
    if every {
        parts.all(|part| part.is_empty() || needs_tests(part))
    } else {
        parts.any(needs_tests)
    }
}

/// Where the attribute that starts at `at` ends. `at` itself when none does.
fn attribute_end(code: &[Token<'_>], at: usize) -> usize {
    if !matches!(&code[at..], [(_, "#"), (_, "["), ..]) {
        return at;
    }
    let mut depth = 0_usize;
    for (i, (_, token)) in code.iter().enumerate().skip(at + 1) {
        match *token {
            "[" => depth += 1,
            "]" => depth -= 1,
            _ => {}
        }
        if depth == 0 {
            return i + 1;
        }
    }
    code.len()
}

/// Where the item, statement or field ends whose attributes end at `at`.
fn item_end(code: &[Token<'_>], at: usize) -> usize {
    let (mut depth, mut item) = (0_usize, false);
    for (i, (_, token)) in code.iter().enumerate().skip(at) {
        match *token {
            "(" | "[" | "{" => depth += 1,
            // The end of what the field or the last expression is in.
            ")" | "]" | "}" if depth == 0 => return i,
            ")" | "]" | "}" => {
                depth -= 1;
                let more = matches!(code.get(i + 1), Some((_, ";" | "," | "." | "else" | "?")));
                if depth == 0 && *token == "}" && !more {
                    return i + 1;
                }
            }
            "fn" | "impl" | "struct" | "enum" | "trait" | "type" if depth == 0 => item = true,
            ";" if depth == 0 => return i + 1,
            "," if depth == 0 && !item => return i + 1,
            _ => {}
        }
    }
    code.len()
}

/// The files of the modules that `part` of `path`'s `code` says are elsewhere.
fn modules(
    path: &str,
    code: &[Token<'_>],
    part: Range<usize>,
    files: &[(String, String)],
) -> Vec<usize> {
    let (folder, file) = path.rsplit_once('/').unwrap_or(("", path));
    let inside = match file.trim_end_matches(".rs") {
        "lib" | "main" | "mod" => folder.to_owned(),
        name => format!("{folder}/{name}"),
    };
    let (mut found, mut depth) = (Vec::new(), 0_usize);
    // The modules around it that are written out here are folders on the way to its file.
    let mut around: Vec<(usize, &str)> = Vec::new();
    let mut named = None;
    for (i, next) in code.windows(3).enumerate() {
        match next[0].1 {
            "{" => depth += 1,
            "}" => {
                depth = depth.saturating_sub(1);
                around.retain(|(at, _)| *at < depth);
            }
            _ => {}
        }
        if matches!(next[0].1, "{" | "}" | ";") {
            named = None;
        }
        let name = match next {
            [(_, "path"), (_, "="), (_, file)] => {
                named = Some(file.trim_matches('"'));
                continue;
            }
            [(_, "mod"), (_, name), (_, "{")] => {
                around.push((depth, name));
                continue;
            }
            [(_, "mod"), (_, name), (_, ";")] if part.contains(&i) => name,
            _ => continue,
        };
        let inside = around
            .iter()
            .fold(inside.clone(), |path, (_, folder)| path + "/" + folder);
        let places = match named {
            Some(file) if around.is_empty() => vec![format!("{folder}/{file}")],
            Some(file) => vec![format!("{inside}/{file}")],
            None => vec![
                format!("{inside}/{name}.rs"),
                format!("{inside}/{name}/mod.rs"),
            ],
        };
        for place in places {
            found.extend(files.binary_search_by(|f| f.0.cmp(&place)));
        }
    }
    found
}
