//! Licence check over `cargo metadata` output.
//!
//! Each dependency's `license` field is read as an SPDX expression: `A AND B` needs both
//! sides allowed, `A OR B` needs either, parentheses group, `AND` binds tighter than
//! `OR`, `X WITH <exception>` is judged by `X`, and the legacy `/` separator means `OR`.
//! Operators are accepted in upper or lower case; licence identifiers match without
//! regard to case, as SPDX prescribes.

use serde_json::Value;

/// Licences a dependency may use.
///
/// `MPL-2.0` is allowed only for libraries used unmodified.
/// Anything else, including every `GPL-*` and `LGPL-*`, fails the check. Do not extend
/// this list without a decision to accept the new licence.
pub const ALLOWED: &[&str] = &[
    "MIT",
    "MIT-0",
    "Apache-2.0",
    "BSD-2-Clause",
    "BSD-3-Clause",
    "ISC",
    "Zlib",
    "Unicode-3.0",
    "BSL-1.0",
    "CC0-1.0",
    "Unlicense",
    "0BSD",
    "MPL-2.0",
];

/// Deepest parenthesis nesting accepted; deeper expressions are refused, not recursed.
const MAX_DEPTH: usize = 32;

/// A package whose licence does not pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    /// Package name.
    pub name: String,
    /// Package version.
    pub version: String,
    /// The `license` field, or `None` if the package has none.
    pub licence: Option<String>,
    /// Why it failed.
    pub reason: String,
}

/// Checks every package in `metadata_json` (the output of
/// `cargo metadata --format-version 1`) against `allow`.
///
/// Workspace members are skipped: they are this project's own crates, not dependencies.
/// Returns `name version` of each failing package, or a single message if the metadata
/// cannot be read.
pub fn check(metadata_json: &str, allow: &[&str]) -> Result<(), Vec<String>> {
    match failures(metadata_json, allow) {
        Ok(failed) if failed.is_empty() => Ok(()),
        Ok(failed) => Err(failed
            .into_iter()
            .map(|f| format!("{} {}", f.name, f.version))
            .collect()),
        Err(message) => Err(vec![message]),
    }
}

/// Like [`check`], but returns each failing package with its licence and the reason.
///
/// The outer `Err` means the metadata itself could not be read.
pub fn failures(metadata_json: &str, allow: &[&str]) -> Result<Vec<Failure>, String> {
    let metadata: Value = serde_json::from_str(metadata_json)
        .map_err(|e| format!("cargo metadata output is not valid JSON: {e}"))?;
    failures_in_value(&metadata, allow)
}

/// Like [`failures`], operating on an already-parsed `cargo metadata` JSON value so callers
/// that run multiple metadata checks avoid parsing the metadata DOM twice.
pub fn failures_in_value(metadata: &Value, allow: &[&str]) -> Result<Vec<Failure>, String> {
    let packages = metadata
        .get("packages")
        .and_then(Value::as_array)
        .ok_or("cargo metadata output has no `packages` list")?;
    let members: Vec<&str> = metadata
        .get("workspace_members")
        .and_then(Value::as_array)
        .map(|ids| ids.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();

    let mut failed = Vec::new();
    for package in packages {
        let field = |key: &str| {
            package
                .get(key)
                .and_then(Value::as_str)
                .ok_or_else(|| format!("a package in cargo metadata output has no `{key}`"))
        };
        let name = field("name")?;
        let version = field("version")?;
        if let Some(id) = package.get("id").and_then(Value::as_str)
            && members.contains(&id)
        {
            continue;
        }
        let licence = package.get("license").and_then(Value::as_str);
        let reason = match licence {
            None => Some("no `license` field; review by hand".to_string()),
            Some(expr) => match satisfied(expr, allow) {
                Ok(true) => None,
                Ok(false) => Some("licence not in the allow list".to_string()),
                Err(e) => Some(format!("unreadable licence expression: {e}")),
            },
        };
        if let Some(reason) = reason {
            failed.push(Failure {
                name: name.to_string(),
                version: version.to_string(),
                licence: licence.map(str::to_string),
                reason,
            });
        }
    }
    Ok(failed)
}

/// Whether the SPDX expression `expr` is satisfied by `allow`.
pub fn satisfied(expr: &str, allow: &[&str]) -> Result<bool, String> {
    let tokens = tokenize(expr)?;
    let mut parser = Parser {
        tokens: &tokens,
        pos: 0,
        allow,
    };
    let result = parser.or_expr(0)?;
    match parser.peek() {
        None => Ok(result),
        Some(token) => Err(format!("unexpected {token}")),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Token<'a> {
    Open,
    Close,
    And,
    Or,
    With,
    Id(&'a str),
}

impl std::fmt::Display for Token<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Token::Open => f.write_str("`(`"),
            Token::Close => f.write_str("`)`"),
            Token::And => f.write_str("`AND`"),
            Token::Or => f.write_str("`OR`"),
            Token::With => f.write_str("`WITH`"),
            Token::Id(id) => write!(f, "`{id}`"),
        }
    }
}

fn tokenize(expr: &str) -> Result<Vec<Token<'_>>, String> {
    let mut tokens = Vec::new();
    let mut rest = expr;
    while let Some(c) = rest.chars().next() {
        let step = c.len_utf8();
        match c {
            c if c.is_whitespace() => rest = &rest[step..],
            '(' | ')' | '/' => {
                tokens.push(match c {
                    '(' => Token::Open,
                    ')' => Token::Close,
                    _ => Token::Or,
                });
                rest = &rest[step..];
            }
            _ => {
                let end = rest
                    .find(|c: char| c.is_whitespace() || matches!(c, '(' | ')' | '/'))
                    .unwrap_or(rest.len());
                let (word, tail) = rest.split_at(end);
                tokens.push(match word {
                    "AND" | "and" => Token::And,
                    "OR" | "or" => Token::Or,
                    "WITH" | "with" => Token::With,
                    _ if is_id(word) => Token::Id(word),
                    _ => return Err(format!("`{word}` is not a licence identifier")),
                });
                rest = tail;
            }
        }
    }
    if tokens.is_empty() {
        return Err("empty expression".to_string());
    }
    Ok(tokens)
}

/// SPDX `idstring` (letters, digits, `.`, `-`), with an optional trailing `+` and the
/// `:` of `DocumentRef-…:LicenseRef-…`.
fn is_id(word: &str) -> bool {
    let core = word.strip_suffix('+').unwrap_or(word);
    !core.is_empty()
        && core
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':'))
}

struct Parser<'t, 'a> {
    tokens: &'t [Token<'a>],
    pos: usize,
    allow: &'t [&'t str],
}

impl<'a> Parser<'_, 'a> {
    fn peek(&self) -> Option<Token<'a>> {
        self.tokens.get(self.pos).copied()
    }

    fn next(&mut self) -> Option<Token<'a>> {
        let token = self.peek();
        if token.is_some() {
            self.pos += 1;
        }
        token
    }

    // Every operand is parsed (no short circuit) so a malformed tail is always reported.
    fn or_expr(&mut self, depth: usize) -> Result<bool, String> {
        let mut result = self.and_expr(depth)?;
        while self.peek() == Some(Token::Or) {
            self.pos += 1;
            let right = self.and_expr(depth)?;
            result = result || right;
        }
        Ok(result)
    }

    fn and_expr(&mut self, depth: usize) -> Result<bool, String> {
        let mut result = self.with_expr(depth)?;
        while self.peek() == Some(Token::And) {
            self.pos += 1;
            let right = self.with_expr(depth)?;
            result = result && right;
        }
        Ok(result)
    }

    fn with_expr(&mut self, depth: usize) -> Result<bool, String> {
        let allowed = self.primary(depth)?;
        if self.peek() == Some(Token::With) {
            self.pos += 1;
            match self.next() {
                Some(Token::Id(_)) => {}
                Some(token) => {
                    return Err(format!("expected an exception after `WITH`, found {token}"));
                }
                None => return Err("expected an exception after `WITH`".to_string()),
            }
        }
        Ok(allowed)
    }

    fn primary(&mut self, depth: usize) -> Result<bool, String> {
        match self.next() {
            Some(Token::Id(id)) => Ok(self.allow.iter().any(|a| a.eq_ignore_ascii_case(id))),
            Some(Token::Open) => {
                if depth >= MAX_DEPTH {
                    return Err(format!("nested deeper than {MAX_DEPTH} parentheses"));
                }
                let inner = self.or_expr(depth + 1)?;
                match self.next() {
                    Some(Token::Close) => Ok(inner),
                    Some(token) => Err(format!("expected `)`, found {token}")),
                    None => Err("missing `)`".to_string()),
                }
            }
            Some(token) => Err(format!("expected a licence, found {token}")),
            None => Err("expression ends early".to_string()),
        }
    }
}
