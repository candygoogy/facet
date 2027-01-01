//! How much of the code is there only for tests: everything in a `tests` folder, what is
//! compiled only for tests, and the program that tests the whole app.

use super::{Token, code_lines};
use std::collections::BTreeSet;

/// The package that tests the whole app from outside.
const TEST_PACKAGE: &str = "crates/snip-e2e/";
/// What a condition names when it keeps code out of the shipped app.
const TEST_ONLY: [&str; 3] = ["test", "\"test-support\"", "\"test-hooks\""];

/// The lines of test code in every 1,000 lines of code, comments and blank lines left out.
pub(super) fn per_thousand(files: &[(String, String)], tokens: &[Vec<Token<'_>>]) -> usize {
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
            next.extend(modules(path, &tokens[i][part.clone()], files));
        }
        parts[i] = marked;
    }
    // A module of a test file is test code as well, wherever its own file is.
    while let Some(i) = next.pop() {
        if whole.insert(files[i].0.clone()) {
            next.extend(modules(&files[i].0, &tokens[i], files));
        }
    }
    let (mut tests, mut all) = (0, 0);
    for (((path, _), tokens), parts) in files.iter().zip(tokens).zip(parts) {
        let lines = code_lines(tokens).len();
        all += lines;
        tests += if whole.contains(path) {
            lines
        } else {
            parts
                .into_iter()
                .map(|p| code_lines(&tokens[p]).len())
                .sum()
        };
    }
    (tests * 1000).checked_div(all).unwrap_or_default()
}

/// The items and statements under a condition for tests, with their attributes.
fn marked(code: &[Token<'_>]) -> Vec<std::ops::Range<usize>> {
    let mut found = Vec::new();
    let mut at = 0;
    while at < code.len() {
        let end = attribute_end(code, at);
        let condition = &code[at..end];
        if matches!(condition, [_, _, (_, "cfg"), ..])
            && condition.iter().any(|t| TEST_ONLY.contains(&t.1))
            && !condition.iter().any(|t| t.1 == "not")
        {
            let end = item_end(code, end);
            found.push(at..end);
            at = end;
        } else {
            at = end.max(at + 1);
        }
    }
    found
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

/// Where the item, statement or field ends whose condition ends at `at`.
fn item_end(code: &[Token<'_>], mut at: usize) -> usize {
    while at < code.len() && attribute_end(code, at) > at {
        at = attribute_end(code, at);
    }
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

/// The files of the modules that `code`, a part of `path`, says are elsewhere.
fn modules(path: &str, code: &[Token<'_>], files: &[(String, String)]) -> Vec<usize> {
    let (folder, file) = path.rsplit_once('/').unwrap_or(("", path));
    let inside = match file.trim_end_matches(".rs") {
        "lib" | "main" | "mod" => folder.to_owned(),
        name => format!("{folder}/{name}"),
    };
    let (mut found, mut depth) = (Vec::new(), 0_usize);
    // The modules around it that are written out here are folders on the way to its file.
    let mut around: Vec<(usize, &str)> = Vec::new();
    for (i, part) in code.windows(3).enumerate() {
        match part[0].1 {
            "{" => depth += 1,
            "}" => {
                depth = depth.saturating_sub(1);
                around.retain(|(at, _)| *at < depth);
            }
            _ => {}
        }
        let name = match part {
            [(_, "mod"), (_, name), (_, "{")] => {
                around.push((depth, name));
                continue;
            }
            [(_, "mod"), (_, name), (_, ";")] => name,
            _ => continue,
        };
        let inside = around
            .iter()
            .fold(inside.clone(), |path, (_, folder)| path + "/" + folder);
        let places = match &code[..i] {
            [.., (_, "path"), (_, "="), (_, file), (_, "]")] => {
                vec![format!("{folder}/{}", file.trim_matches('"'))]
            }
            _ => vec![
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
