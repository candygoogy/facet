//! Keeps files, functions and copied blocks from growing. Library functions and constants
//! need a use outside their library to be public. Ignored tests need a command in their
//! reason and may only get fewer, with no slack. Test code may not become a bigger share of
//! the code, and the app's own code has one number for all of it.
//!
//! A Rust file may have [`FILE_LINES`] lines, a function [`FN_LINES`], and no block of
//! [`REPEAT_LINES`] lines of code may exist twice. What was already over a limit is listed
//! in `xtask/sizes.txt` with its size at the time: it may shrink but not grow, except for the
//! few lines a small fix needs ([`Kind::slack`]). Once it has shrunk,
//! `cargo xtask sizes --update` lowers its number, so it can't grow back.
//!
//! The numbers are an allowance, not tied to certain lines: listed code can be edited, and
//! after a move or a split the update gives the room that came free to its new place. It
//! never raises the total of a kind, or lists a file or function longer than the longest one
//! that shrank or went, so once the big pieces are gone there is no room for new ones.

mod ignored;
mod public;
mod share;

use std::collections::btree_map::Entry;
use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::hash::{Hash, Hasher};
use std::ops::Range;
use std::path::Path;

use ignored::Hidden;

/// The most lines a file may have, comments and blank lines included.
pub const FILE_LINES: usize = 1500;
/// The most lines a function may have, from its `fn` to its closing brace.
pub const FN_LINES: usize = 100;
/// Two blocks with this many equal lines of code are copies. Comments and blank lines are
/// left out, and a string over several lines counts as one.
pub const REPEAT_LINES: usize = 12;

/// The list, from the workspace root.
pub const LIST: &str = "xtask/sizes.txt";
/// The folders with our own code, from the workspace root.
const FOLDERS: [&str; 2] = ["crates", "xtask"];

const HEADER: &str = "\
# Code that is over the limits in xtask/src/sizes.rs, in lines or ignored tests.
# It may shrink but not grow. Written by `cargo xtask sizes --update`, which never raises the
# total. Don't edit it by hand to let new code in.
";

/// What is measured, in the order of the list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    /// A whole file.
    File,
    /// One function.
    Function,
    /// The copied lines of a file, all blocks together. Blocks have no names to tell which
    /// one was split or moved.
    Repeat,
    /// Ignored tests in one file.
    Ignore,
    /// Lines of test code in every 1,000 lines of code.
    Tests,
    /// All lines of the app's own code.
    App,
}

/// What [`Kind::Tests`] counts, as the list says it after the number.
const SHARE: &str = "of 1,000 lines of code";
/// What [`Kind::App`] counts, as the list says it after the number.
const APP: &str = "lines of app code";

impl Kind {
    const ALL: [Self; 6] = [
        Self::File,
        Self::Function,
        Self::Repeat,
        Self::Ignore,
        Self::Tests,
        Self::App,
    ];

    fn word(self) -> &'static str {
        match self {
            Self::File => "file",
            Self::Function => "fn",
            Self::Repeat => "repeat",
            Self::Ignore => "ignore",
            Self::Tests => "tests",
            Self::App => "app",
        }
    }

    /// A listed item may be this much longer or shorter than its number, so a small fix in
    /// a big file needs no split. The number stays, so the room is there only once.
    fn slack(self) -> usize {
        match self {
            Self::File => 25,
            Self::Function | Self::Repeat => 5,
            Self::Tests => 2,
            Self::Ignore => 0,
            // For the features of one release.
            Self::App => 3_000,
        }
    }
}

/// A file, or a function as `<file> <name>` with the modules and impls around it.
type Name = (Kind, String);

/// Everything over the limits.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Sizes {
    items: BTreeMap<Name, Item>,
    violations: Vec<String>,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct Item {
    lines: usize,
    /// Where to look, for the message. Not in the list.
    places: Vec<String>,
}

impl Sizes {
    /// Adds to what has the same name: copied blocks of a file, or functions that exist once
    /// for each platform.
    fn add(&mut self, kind: Kind, name: String, lines: usize, place: String) {
        let item = self.items.entry((kind, name)).or_default();
        item.lines += lines;
        item.places.push(place);
    }

    fn lines(&self, name: &Name) -> Option<usize> {
        self.items.get(name).map(|item| item.lines)
    }

    /// Reads the list.
    pub fn parse(text: &str) -> Result<Self, String> {
        let mut sizes = Self::default();
        for (index, line) in text.lines().enumerate() {
            if line.trim().is_empty() || line.starts_with('#') {
                continue;
            }
            let mut words = line.splitn(3, ' ');
            let (kind, lines, name) = (words.next(), words.next(), words.next());
            let kind = Kind::ALL.into_iter().find(|k| Some(k.word()) == kind);
            match (kind, lines.and_then(|n| n.parse().ok()), name) {
                (Some(kind), Some(lines), Some(name)) => {
                    let places = Vec::new();
                    match sizes.items.entry((kind, name.trim_end().to_owned())) {
                        Entry::Vacant(entry) => entry.insert(Item { lines, places }),
                        Entry::Occupied(_) => {
                            return Err(format!("line {}: `{name}` is there twice", index + 1));
                        }
                    };
                }
                _ => return Err(format!("line {}: cannot read `{line}`", index + 1)),
            }
        }
        Ok(sizes)
    }

    /// What is over the limits in `files`, given as path and text.
    /// `hidden` gives the packages and exact filter of `cargo xtask hidden`.
    pub fn measure(files: &[(String, String)], hidden: Hidden<'_>) -> Self {
        // Git may check a file out with either line ending, and a string can span lines.
        let texts: Vec<_> = files.iter().map(|f| f.1.replace("\r\n", "\n")).collect();
        let tokens: Vec<_> = texts.iter().map(|text| tokens(text)).collect();
        let programs = public::program_modules(files, &tokens);
        let mut sizes = Self {
            violations: public::problems(files, &tokens, &programs),
            ..Self::default()
        };
        let moved = ignored::moved(files, &tokens);
        let (tests, app) = share::count(files, &tokens);
        for (kind, what, lines) in [(Kind::Tests, SHARE, tests), (Kind::App, APP, app)] {
            if lines > 0 {
                sizes.add(kind, what.to_owned(), lines, String::new());
            }
        }
        for (((path, _), text), tokens) in files.iter().zip(&texts).zip(&tokens) {
            let lines = text.lines().count();
            if lines > FILE_LINES {
                sizes.add(Kind::File, path.clone(), lines, path.clone());
            }
            let functions = functions(tokens);
            ignored::check(
                &mut sizes, path, tokens, &functions, &moved, &programs, hidden,
            );
            for (name, range) in functions {
                let code = &tokens[range];
                let (first, last) = (code[0].0, code[code.len() - 1].0);
                let lines = last - first + 1;
                if lines > FN_LINES {
                    let place = format!("{path}:{first}");
                    let name = format!("{path} {name}");
                    sizes.add(Kind::Function, name, lines, place);
                }
            }
        }
        let code: Vec<_> = tokens.iter().map(|tokens| code_lines(tokens)).collect();
        for Repeat { file, run, other } in repeats(&code) {
            let (path, lines) = (&files[file].0, run.len());
            let (at, copy) = (code[file][run.start].line, &files[other.0].0);
            let place = format!("{path}:{at} ({lines} lines, also at {copy}:{})", other.1);
            sizes.add(Kind::Repeat, path.clone(), lines, place);
        }
        sizes
    }

    /// What `now` has that this list doesn't allow. Empty when the check passes.
    pub fn problems(&self, now: &Self) -> Vec<String> {
        let mut problems = now.violations.clone();
        for (name, Item { lines, places }) in &now.items {
            let (kind, listed) = (name.0, self.lines(name));
            if listed.is_some_and(|listed| *lines <= listed + kind.slack()) {
                continue;
            }
            let was = listed.map_or_else(String::new, |n| format!(", up from {n}"));
            let place = places.join(", ");
            problems.push(match kind {
                Kind::File => format!(
                    "{place} has {lines} lines{was} (limit {FILE_LINES}): put new code in its own file"
                ),
                Kind::Function => format!(
                    "{place} has a function of {lines} lines{was} (limit {FN_LINES}): split it by step"
                ),
                Kind::Tests => format!(
                    "{lines} {SHARE} are test code{was}: trim the tests. Only a maintainer may raise the number"
                ),
                Kind::App => format!(
                    "Facet has {lines} {APP}{was} (room for {} more): first look for code that can go. \
                     If it is all needed, ask the maintainer to raise `app` in {LIST}",
                    kind.slack()
                ),
                Kind::Ignore => format!(
                    "{} has {lines} ignored test(s){was}: {place}", name.1
                ),
                Kind::Repeat => format!(
                    "{} has {lines} copied lines{was} (blocks of {REPEAT_LINES} or more): share the code. {place}",
                    name.1
                ),
            });
        }
        problems
    }

    /// The listed items that have shrunk or gone, so their numbers are out of date.
    pub fn outdated(&self, now: &Self) -> Vec<String> {
        let changed = self
            .items
            .iter()
            .filter_map(|(name, Item { lines: was, .. })| {
                let lines = now.lines(name).unwrap_or_default();
                let (kind, word, name) = (name.0, name.0.word(), &name.1);
                (lines + kind.slack() < *was || lines == 0).then(|| match lines {
                    0 => format!("{word} {name} is gone or within the limit"),
                    _ if kind == Kind::Tests => {
                        format!("test code went from {was} to {lines} {SHARE}")
                    }
                    _ if kind == Kind::App => format!("{APP} went from {was} to {lines}"),
                    _ if kind == Kind::Ignore => {
                        format!("{name} went from {was} to {lines} ignored tests")
                    }
                    _ => format!("{word} {name} went from {was} to {lines} lines"),
                })
            });
        changed.collect()
    }

    /// The list for the code as it is `now`. New places only get the room that listed code of
    /// their kind no longer needs, so no total rises.
    pub fn updated(&self, now: &Self) -> Result<Self, Vec<String>> {
        // By kind, the lines that came free, and how long a new place may be.
        let mut free: BTreeMap<Kind, (usize, usize)> = BTreeMap::new();
        for (name, Item { lines: was, .. }) in &self.items {
            let left = now.lines(name).unwrap_or_default();
            if left < *was {
                let (all, longest) = free.entry(name.0).or_default();
                *all += was - left;
                // Within a file, copied lines and ignored tests count towards a single sum.
                *longest = match name.0 {
                    Kind::Repeat | Kind::Ignore => usize::MAX,
                    _ => *was.max(longest),
                };
            }
        }
        let mut list = Self::default();
        let (mut new, mut refused) = (Vec::new(), now.violations.clone());
        for (name, item) in &now.items {
            let (kind, lines, listed) = (name.0, item.lines, self.lines(name));
            let was = listed.unwrap_or_default();
            let (all, longest) = free.entry(kind).or_default();
            // A small change uses up the slack, at the old place or at a new one.
            let need = lines.saturating_sub(was + kind.slack());
            if listed.is_some() && need == 0 {
                let places = item.places.clone();
                let lines = was.min(lines);
                list.items.insert(name.clone(), Item { lines, places });
            } else if listed.is_some() && kind == Kind::Tests {
                refused.push(format!("test code grew from {was} to {lines} {SHARE}"));
            } else if listed.is_some() && kind == Kind::App {
                refused.push(format!("{APP} grew from {was} to {lines}"));
            } else if listed.is_some() && matches!(kind, Kind::File | Kind::Function) {
                refused.push(format!("{} grew from {was} to {lines} lines", name.1));
            } else if need > *all || was + need > *longest {
                let unit = if kind == Kind::Ignore {
                    "ignored test(s)"
                } else {
                    "lines"
                };
                refused.push(format!(
                    "{} {} needs room for {need} more {unit}, and listed code left {}",
                    kind.word(),
                    name.1,
                    (*all).min(*longest)
                ));
            } else {
                *all -= need;
                new.push((name, item, was + need));
            }
        }
        // All have what they need. Now the rest is shared out, so their order doesn't matter.
        for (name, item, given) in new {
            let (all, longest) = free.entry(name.0).or_default();
            let more = (item.lines.min(*longest) - given).min(*all);
            *all -= more;
            let (lines, places) = (given + more, item.places.clone());
            list.items.insert(name.clone(), Item { lines, places });
        }
        if refused.is_empty() {
            Ok(list)
        } else {
            Err(refused)
        }
    }
}

impl fmt::Display for Sizes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(HEADER)?;
        for ((kind, name), item) in &self.items {
            writeln!(f, "{} {} {name}", kind.word(), item.lines)?;
        }
        Ok(())
    }
}

/// The Rust files in [`FOLDERS`], sorted, as path from `root` and text.
pub fn read(root: &Path) -> Result<Vec<(String, String)>, String> {
    let mut files = Vec::new();
    let mut folders: Vec<String> = FOLDERS.map(str::to_owned).to_vec();
    while let Some(folder) = folders.pop() {
        let failed = |e: std::io::Error| format!("cannot read {folder}: {e}");
        for entry in std::fs::read_dir(root.join(&folder)).map_err(failed)? {
            let entry = entry.map_err(failed)?;
            let name = entry.file_name().to_string_lossy().into_owned();
            let path = format!("{folder}/{name}");
            if entry.file_type().map_err(failed)?.is_dir() {
                if name != "target" {
                    folders.push(path);
                }
            } else if name.ends_with(".rs") {
                let text = std::fs::read_to_string(entry.path())
                    .map_err(|e| format!("cannot read {path}: {e}"))?;
                files.push((path, text));
            }
        }
    }
    files.sort();
    Ok(files)
}

/// A token and the line it starts on. Comments are left out, a string is one token.
type Token<'a> = (usize, &'a str);

fn tokens(text: &str) -> Vec<Token<'_>> {
    let bytes = text.as_bytes();
    let (mut at, mut line) = (0, 1);
    let mut tokens = Vec::new();
    while at < bytes.len() {
        let rest = &text[at..];
        let (len, keep) = token_len(rest);
        let token = &rest[..len];
        if keep {
            tokens.push((line, token));
        }
        line += token.bytes().filter(|b| *b == b'\n').count();
        at += len;
    }
    tokens
}

/// The length of what `rest` starts with, and whether it is code.
fn token_len(rest: &str) -> (usize, bool) {
    let bytes = rest.as_bytes();
    let word = |c: char| c.is_alphanumeric() || c == '_';
    let run = |from: usize, f: &dyn Fn(char) -> bool| {
        rest[from..]
            .find(|c| !f(c))
            .map_or(rest.len(), |n| from + n)
    };
    // Most tokens are plain ASCII. Punctuation other than quotes and slashes stands alone.
    if bytes[0].is_ascii_punctuation() && !matches!(bytes[0], b'_' | b'"' | b'\'' | b'/') {
        return (1, true);
    }
    if rest.starts_with("//") {
        return (rest.find('\n').unwrap_or(rest.len()), false);
    }
    if rest.starts_with("/*") {
        return (block_comment_len(bytes), false);
    }
    // `r#type`
    if rest.starts_with("r#") && rest[2..].starts_with(word) {
        return (run(2, &word), true);
    }
    // `b"`, `c"`, `r#"`, `br"` and the like: the letters belong to the literal.
    let prefix = match bytes {
        [b'b' | b'c', b'r', b'"' | b'#', ..] => &rest[..2],
        [b'b' | b'c' | b'r', b'"' | b'#' | b'\'', ..] => &rest[..1],
        _ => "",
    };
    let body = &rest[prefix.len()..];
    if prefix.ends_with('r') {
        let hashes = body.len() - body.trim_start_matches('#').len();
        if body[hashes..].starts_with('"') {
            let end = format!("\"{}", &body[..hashes]);
            let start = prefix.len() + hashes + 1;
            let len = rest[start..].find(&end).map(|n| start + n + end.len());
            return (len.unwrap_or(rest.len()), true);
        }
    } else if body.starts_with('"') {
        return (prefix.len() + quoted_len(body, b'"'), true);
    }
    if body.starts_with('\'') && !prefix.ends_with(['r', 'c']) {
        let mut chars = body[1..].chars();
        let escaped = chars.next() == Some('\\');
        if escaped || chars.next() == Some('\'') {
            return (prefix.len() + quoted_len(body, b'\''), true);
        }
        // A lifetime or a label.
        return (run(prefix.len() + 1, &word), true);
    }
    match rest.chars().next() {
        Some(c) if c.is_whitespace() => (run(0, &char::is_whitespace), false),
        Some(c) if word(c) => (run(0, &word), true),
        Some(c) => (c.len_utf8(), true),
        None => (0, false),
    }
}

/// The length of a string or character with its quotes.
fn quoted_len(text: &str, quote: u8) -> usize {
    let bytes = text.as_bytes();
    let mut at = 1;
    while at < bytes.len() {
        match bytes[at] {
            b'\\' => at += 2,
            b if b == quote => return at + 1,
            _ => at += 1,
        }
    }
    text.len()
}

/// The length of a block comment. They nest.
fn block_comment_len(bytes: &[u8]) -> usize {
    let (mut at, mut depth) = (0, 0);
    while at < bytes.len() {
        match (bytes[at], bytes.get(at + 1)) {
            (b'/', Some(b'*')) => (at, depth) = (at + 2, depth + 1),
            (b'*', Some(b'/')) => (at, depth) = (at + 2, depth - 1),
            _ => at += 1,
        }
        if depth == 0 {
            return at;
        }
    }
    bytes.len()
}

/// Every function with a body, as its name and tokens. The name starts with the modules,
/// traits, impls and functions around it.
fn functions(tokens: &[Token<'_>]) -> Vec<(String, Range<usize>)> {
    let mut found = Vec::new();
    let mut around: Vec<(String, usize)> = Vec::new();
    for (index, (_, token)) in tokens.iter().enumerate() {
        around.retain(|(_, end)| index < *end);
        let before = index.checked_sub(1).map(|i| tokens[i].1);
        let name = match *token {
            "mod" | "trait" | "fn" => tokens.get(index + 1).map(|next| next.1),
            // Not `impl Trait` in a type.
            "impl" if matches!(before, None | Some("}" | ";" | "{" | "]" | "unsafe")) => Some(""),
            _ => None,
        };
        // `fn(` is a function pointer's type.
        let Some(name) = name.filter(|name| *name != "(") else {
            continue;
        };
        let Some(body) = body(tokens, index + 1) else {
            continue;
        };
        let name = if *token == "impl" {
            let header = tokens[index..body.start].iter().map(|token| token.1);
            header
                .take_while(|t| *t != "where")
                .collect::<Vec<_>>()
                .join(" ")
        } else {
            name.to_owned()
        };
        if *token == "fn" {
            let path = around.iter().map(|(name, _)| name.as_str());
            let path: Vec<_> = path.chain([name.as_str()]).collect();
            found.push((path.join("::"), index..body.end));
        }
        around.push((name, body.end));
    }
    found
}

/// The tokens of an item's body with its braces, for an item whose keyword ends at `from`.
fn body(tokens: &[Token<'_>], from: usize) -> Option<Range<usize>> {
    let (mut depth, mut angles) = (0_usize, 0_usize);
    let mut start = None;
    for (index, (_, token)) in tokens.iter().enumerate().skip(from) {
        let before = |n: usize| tokens[index.saturating_sub(n)].1;
        match *token {
            "(" | "[" => depth += 1,
            "{" => {
                // Not `Tag<{ N }>` or `ty! {}` in the signature. `-> ! {` is a body.
                let of_macro = before(1) == "!" && before(2) != ">";
                if start.is_none() && depth == 0 && angles == 0 && !of_macro {
                    start = Some(index);
                }
                depth += 1;
            }
            ")" | "]" | "}" => {
                depth = depth.checked_sub(1)?;
                if let (0, Some(start)) = (depth, start) {
                    return Some(start..index + 1);
                }
            }
            "<" if depth == 0 => angles += 1,
            ">" if depth == 0 && before(1) != "-" => angles = angles.saturating_sub(1),
            ";" if depth == 0 => return None,
            _ => {}
        }
    }
    None
}

fn hash(value: impl Hash) -> u64 {
    let mut hasher = DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

/// A line that code starts on, and a hash of that code, however it is indented.
struct Line {
    line: usize,
    hash: u64,
}

fn code_lines(tokens: &[Token<'_>]) -> Vec<Line> {
    let lines = tokens.chunk_by(|a, b| a.0 == b.0).map(|code| Line {
        line: code[0].0,
        hash: hash(code.iter().map(|token| token.1).collect::<Vec<_>>()),
    });
    lines.collect()
}

/// A run of copied lines.
struct Repeat {
    file: usize,
    /// Its lines of code, by their index.
    run: Range<usize>,
    /// The file and line of another copy of its first block.
    other: (usize, usize),
}

/// The runs of lines that exist more than once.
fn repeats(files: &[Vec<Line>]) -> Vec<Repeat> {
    let hashes: Vec<Vec<u64>> = files
        .iter()
        .map(|lines| lines.iter().map(|line| line.hash).collect())
        .collect();
    let mut blocks: HashMap<&[u64], Vec<(usize, usize)>> = HashMap::new();
    for (file, hashes) in hashes.iter().enumerate() {
        for (at, block) in hashes.windows(REPEAT_LINES).enumerate() {
            blocks.entry(block).or_default().push((file, at));
        }
    }
    let mut starts: BTreeMap<(usize, usize), (usize, usize)> = BTreeMap::new();
    for places in blocks.values() {
        for &(file, at) in places {
            // Equal lines in a row overlap with themselves. That's no copy.
            let apart = |p: &&(usize, usize)| p.0 != file || p.1.abs_diff(at) >= REPEAT_LINES;
            // The places are in order, so if any is apart, the first or the last one is.
            let ends = places.first().into_iter().chain(places.last());
            if let Some(&(other, line)) = ends.into_iter().find(apart) {
                starts.insert((file, at), (other, files[other][line].line));
            }
        }
    }
    let mut found: Vec<Repeat> = Vec::new();
    for ((file, at), other) in starts {
        let end = at + REPEAT_LINES;
        match found.last_mut() {
            Some(last) if last.file == file && at <= last.run.end => last.run.end = end,
            _ => found.push(Repeat {
                file,
                run: at..end,
                other,
            }),
        }
    }
    found
}
