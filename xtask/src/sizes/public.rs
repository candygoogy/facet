//! Look for public names in packages that can receive values from the library.

use std::collections::{HashMap, HashSet};

use super::{Token, body};

/// A module next to main.rs, and its submodules, belong to the program too.
fn program_modules<'a>(
    files: &'a [(String, String)],
    tokens: &[Vec<Token<'a>>],
) -> HashSet<(&'a str, &'a str)> {
    let mut modules = HashSet::new();
    for ((path, _), code) in files.iter().zip(tokens) {
        if let Some(package) = path
            .strip_prefix("crates/")
            .unwrap_or(path)
            .strip_suffix("/src/main.rs")
        {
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

#[derive(Default)]
struct Package<'a> {
    library: HashSet<&'a str>,
    other: HashSet<&'a str>,
    aliases: HashMap<&'a str, Vec<&'a str>>,
    items: Vec<(&'a str, usize, &'a str)>,
}

/// A library can pass another library's values on to its own callers. Its tests and
/// programs can consume those values, but cannot pass them on.
fn callers<'a>(
    packages: &'a HashMap<String, Package<'a>>,
    root: &'a str,
) -> Vec<&'a HashSet<&'a str>> {
    let mut reached = HashSet::from([root]);
    let mut pending = vec![root];
    while let Some(dependency) = pending.pop() {
        for (name, package) in packages {
            if package.library.contains(dependency) && reached.insert(name.as_str()) {
                pending.push(name);
            }
        }
    }
    let mut words = Vec::new();
    for (name, package) in packages {
        if reached.contains(name.as_str()) {
            if name != root {
                words.push(&package.library);
            }
            words.push(&package.other);
        } else if reached.iter().any(|dep| package.other.contains(dep)) {
            words.push(&package.other);
        }
    }
    words
}

/// A literal can refer to a name through format capture. Doubled braces are text.
fn captures<'a>(mut text: &'a str, names: &mut HashSet<&'a str>) {
    while let Some((_, rest)) = text.split_once('{') {
        if let Some(after) = rest.strip_prefix('{') {
            text = after;
            continue;
        }
        let Some((field, after)) = rest.split_once('}') else {
            break;
        };
        let name = field.split_once(':').map_or(field, |(name, _)| name);
        names.insert(name.trim_end());
        text = after;
    }
}

pub(super) fn problems(files: &[(String, String)], tokens: &[Vec<Token<'_>>]) -> Vec<String> {
    let programs = program_modules(files, tokens);
    let mut packages = HashMap::<_, Package>::new();
    for ((path, _), code) in files.iter().zip(tokens) {
        let Some((name, file)) = path.strip_prefix("crates/").unwrap_or(path).split_once('/')
        else {
            continue;
        };
        let package = packages.entry(name.replace('-', "_")).or_default();
        let library = file.strip_prefix("src/").is_some_and(|file| {
            let module = file
                .split('/')
                .next()
                .unwrap_or_default()
                .trim_end_matches(".rs");
            file != "main.rs" && !file.starts_with("bin/") && !programs.contains(&(name, module))
        });
        if library {
            exported_paths(code, &mut package.other);
        }
        let words = if library {
            &mut package.library
        } else {
            &mut package.other
        };
        for (i, &(line, token)) in code.iter().enumerate() {
            if token.len() > 1 && token.contains('"') {
                captures(token, words);
            } else if token.starts_with(|c: char| c.is_alphabetic() || c == '_') {
                words.insert(token.trim_start_matches("r#"));
            }
            if token != "pub" || !library {
                continue;
            }
            let rest = &code[i + 1..];
            if let Some(name) = item(rest) {
                package
                    .items
                    .push((path, line, name.trim_start_matches("r#")));
            } else if let [(_, "use"), rest @ ..] = rest {
                for part in rest.windows(3).take_while(|part| part[0].1 != ";") {
                    if let [(_, name), (_, "as"), (_, alias)] = part {
                        package
                            .aliases
                            .entry(name.trim_start_matches("r#"))
                            .or_default()
                            .push(alias.trim_start_matches("r#"));
                    }
                }
            }
        }
    }
    let mut problems = Vec::new();
    for (library, package) in &packages {
        let words = callers(&packages, library);
        let used = |word: &str| words.iter().any(|names| names.contains(word));
        for &(path, line, name) in &package.items {
            if !used(name)
                && !package
                    .aliases
                    .get(name)
                    .is_some_and(|v| v.iter().any(|a| used(a)))
            {
                problems.push(format!(
                    "{path}:{line}: no caller outside this library names {name}; use pub(crate)"
                ));
            }
        }
    }
    problems.sort();
    problems
}
