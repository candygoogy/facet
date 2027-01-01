//! Only names matter here. A matching word anywhere outside the library is enough.

use std::collections::{HashMap, HashSet};

use super::{Token, body};

/// A module next to main.rs, and its submodules, belong to the program too.
fn program_modules<'a>(
    files: &'a [(String, String)],
    tokens: &[Vec<Token<'a>>],
) -> HashSet<(&'a str, &'a str)> {
    let mut modules = HashSet::new();
    for ((path, _), code) in files.iter().zip(tokens) {
        if let Some(package) = path.strip_suffix("/src/main.rs") {
            for part in code.windows(3) {
                if let [(_, "mod"), (_, name), (_, ";")] = part {
                    modules.insert((package, *name));
                }
            }
        }
    }
    modules
}

fn item<'a>(mut rest: &[Token<'a>]) -> Option<&'a str> {
    loop {
        match rest {
            [(_, "static"), (_, "mut"), (_, name), ..] => return Some(name),
            [(_, "const"), (_, name), (_, ":"), ..] => return Some(name),
            [(_, "fn" | "static"), (_, name), ..] => return Some(name),
            [(_, "extern"), (_, abi), tail @ ..] if abi.starts_with('"') => rest = tail,
            [(_, "const" | "unsafe" | "extern" | "async"), tail @ ..] => rest = tail,
            _ => return None,
        }
    }
}

/// A macro call in another crate expands there, so its $crate paths need public names.
fn exported_paths<'a>(code: &[Token<'a>], names: &mut HashSet<&'a str>) {
    for (i, &(_, token)) in code.iter().enumerate() {
        if token != "macro_export" {
            continue;
        }
        let Some(range) = body(code, i + 2) else {
            continue;
        };
        let mut rest = &code[range];
        while let [(_, token), tail @ ..] = rest {
            rest = tail;
            if *token == "$"
                && let [(_, "crate"), tail @ ..] = rest
            {
                rest = tail;
                while let [(_, ":"), (_, ":"), (_, name), tail @ ..] = rest {
                    names.insert(name.trim_start_matches("r#"));
                    rest = tail;
                }
            }
        }
    }
}

pub(super) fn problems(files: &[(String, String)], tokens: &[Vec<Token<'_>>]) -> Vec<String> {
    let programs = program_modules(files, tokens);
    let mut items = Vec::new();
    let mut aliases = HashMap::<_, Vec<_>>::new();
    let mut exported = HashSet::new();
    // Keep the sole library to mention each word. None means it appears in a program,
    // a test target, a build script or more than one library.
    let mut uses = HashMap::new();
    for ((path, _), code) in files.iter().zip(tokens) {
        let library = path.split_once("/src/").and_then(|(package, file)| {
            let module = file.split('/').next()?.trim_end_matches(".rs");
            (file != "main.rs"
                && !file.starts_with("bin/")
                && !programs.contains(&(package, module)))
            .then_some(package)
        });
        let mut record = |name| {
            let owner = uses.entry(name).or_insert(library);
            if *owner != library {
                *owner = None;
            }
        };
        for (i, &(line, token)) in code.iter().enumerate() {
            if token.len() > 1 && token.contains('"') {
                for word in token.split(|c: char| !c.is_alphanumeric() && c != '_') {
                    if !word.is_empty() {
                        record(word);
                    }
                }
            } else if token.starts_with(|c: char| c.is_alphabetic() || c == '_') {
                record(token.trim_start_matches("r#"));
            }
            if token == "pub"
                && let Some(package) = library
            {
                let rest = &code[i + 1..];
                if let Some(name) = item(rest) {
                    items.push((package, path, line, name.trim_start_matches("r#")));
                } else if let [(_, "use"), rest @ ..] = rest {
                    for part in rest.windows(3).take_while(|part| part[0].1 != ";") {
                        if let [(_, name), (_, "as"), (_, alias)] = part {
                            aliases
                                .entry((package, name.trim_start_matches("r#")))
                                .or_default()
                                .push(alias.trim_start_matches("r#"));
                        }
                    }
                }
            }
        }
        if library.is_some() {
            exported_paths(code, &mut exported);
        }
    }
    let mut problems = Vec::new();
    for (package, path, line, name) in items {
        let outside =
            |word: &str| uses.get(word) != Some(&Some(package)) || exported.contains(word);
        if outside(name)
            || aliases
                .get(&(package, name))
                .is_some_and(|v| v.iter().any(|a| outside(a)))
        {
            continue;
        }
        problems.push(format!(
            "{path}:{line}: only this library names {name}; use pub(crate)"
        ));
    }
    problems
}
