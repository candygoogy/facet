//! Dependency-boundary checks over `cargo metadata` output.
//!
//! Enforces two architectural invariants for `x86_64-pc-windows-msvc`:
//! 1. Pure crates (`snip-geometry`, `snip-draw`, `snip-text`) have no normal or build
//!    transitive dependency on Windows bindings (`windows*`, `winapi*`).
//! 2. No workspace crate depends (directly or transitively, including dev-dependencies) on
//!    network or HTTP client crates.

use std::collections::{HashMap, HashSet, VecDeque};

use serde_json::Value;

/// Pure logic crates that must stay free of Windows bindings.
pub const PURE_CRATES: &[&str] = &["snip-geometry", "snip-draw", "snip-text"];

/// Network, TLS and async-runtime client crates forbidden anywhere in the workspace graph.
///
/// Mirrors `[bans]` in `deny.toml`. `http` is intentionally excluded because
/// `gpui-pre-http-client` pulls it transitively for its trait types.
pub const FORBIDDEN_NETWORK: &[&str] = &[
    "reqwest",
    "ureq",
    "hyper",
    "hyper-util",
    "curl",
    "curl-sys",
    "native-tls",
    "rustls",
    "quinn",
    "tokio",
];

/// A single boundary violation with the shortest dependency chain from a workspace crate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Violation {
    /// Workspace crate where the dependency chain starts.
    pub root: String,
    /// Disallowed package reached from `root`.
    pub target: String,
    /// Shortest package-name path from `root` to `target`.
    pub chain: Vec<String>,
    /// Why this dependency is forbidden.
    pub reason: String,
}

/// Whether `name` is a Windows API binding crate (`windows*` or `winapi*`).
pub fn is_windows_crate(name: &str) -> bool {
    name == "windows"
        || name.starts_with("windows-")
        || name.starts_with("windows_")
        || name == "winapi"
        || name.starts_with("winapi-")
        || name.starts_with("winapi_")
}

/// Edge in `resolve.nodes` from one package id to another.
struct Edge<'a> {
    pkg: &'a str,
    dev_only: bool,
}

/// Checks `metadata_json` (from `cargo metadata --format-version 1 --filter-platform ...`)
/// against [`PURE_CRATES`] and [`FORBIDDEN_NETWORK`].
///
/// Returns every violation sorted deterministically, or `Err` if the JSON cannot be read.
pub fn check(metadata_json: &str) -> Result<Vec<Violation>, String> {
    let metadata: Value = serde_json::from_str(metadata_json)
        .map_err(|e| format!("cargo metadata output is not valid JSON: {e}"))?;
    check_value(&metadata)
}

/// Like [`check`], operating on an already-parsed `cargo metadata` JSON value so callers
/// that run multiple metadata checks avoid parsing the metadata DOM twice.
pub fn check_value(metadata: &Value) -> Result<Vec<Violation>, String> {
    let packages = metadata
        .get("packages")
        .and_then(Value::as_array)
        .ok_or("cargo metadata output has no `packages` list")?;
    let mut names: HashMap<&str, &str> = HashMap::with_capacity(packages.len());
    for pkg in packages {
        let id = pkg
            .get("id")
            .and_then(Value::as_str)
            .ok_or("a package in cargo metadata has no `id`")?;
        let name = pkg
            .get("name")
            .and_then(Value::as_str)
            .ok_or("a package in cargo metadata has no `name`")?;
        names.insert(id, name);
    }

    let members: Vec<&str> = metadata
        .get("workspace_members")
        .and_then(Value::as_array)
        .ok_or("cargo metadata output has no `workspace_members` list")?
        .iter()
        .filter_map(Value::as_str)
        .collect();

    let nodes = metadata
        .get("resolve")
        .and_then(|r| r.get("nodes"))
        .and_then(Value::as_array)
        .ok_or("cargo metadata output has no `resolve.nodes` list")?;

    let mut graph: HashMap<&str, Vec<Edge<'_>>> = HashMap::with_capacity(nodes.len());
    for node in nodes {
        let id = node
            .get("id")
            .and_then(Value::as_str)
            .ok_or("a resolve node in cargo metadata has no `id`")?;
        let edges = parse_edges(node)?;
        graph.insert(id, edges);
    }

    let mut violations = Vec::new();
    for &member_id in &members {
        let Some(&root_name) = names.get(member_id) else {
            return Err(format!(
                "workspace member `{member_id}` missing from `packages`"
            ));
        };

        if PURE_CRATES.contains(&root_name) {
            let found = find_matching(member_id, false, &graph, &names, is_windows_crate);
            for (target, chain) in found {
                violations.push(Violation {
                    root: root_name.to_owned(),
                    target,
                    chain,
                    reason: "pure crate must not depend on Windows crates".to_owned(),
                });
            }
        }

        let found_net = find_matching(member_id, true, &graph, &names, |name| {
            FORBIDDEN_NETWORK.contains(&name)
        });
        for (target, chain) in found_net {
            violations.push(Violation {
                root: root_name.to_owned(),
                target,
                chain,
                reason: "workspace crate must not depend on network client crates".to_owned(),
            });
        }
    }

    violations.sort_by(|a, b| {
        (&a.root, &a.target, &a.reason, &a.chain).cmp(&(&b.root, &b.target, &b.reason, &b.chain))
    });
    Ok(violations)
}

fn parse_edges(node: &Value) -> Result<Vec<Edge<'_>>, String> {
    if let Some(deps) = node.get("deps").and_then(Value::as_array) {
        let mut edges = Vec::with_capacity(deps.len());
        for dep in deps {
            let pkg = dep
                .get("pkg")
                .and_then(Value::as_str)
                .ok_or("a resolve `deps` entry has no `pkg`")?;
            let dev_only = dep
                .get("dep_kinds")
                .and_then(Value::as_array)
                .is_some_and(|kinds| {
                    !kinds.is_empty()
                        && kinds
                            .iter()
                            .all(|k| k.get("kind").and_then(Value::as_str) == Some("dev"))
                });
            edges.push(Edge { pkg, dev_only });
        }
        return Ok(edges);
    }
    if let Some(deps) = node.get("dependencies").and_then(Value::as_array) {
        let edges = deps
            .iter()
            .filter_map(Value::as_str)
            .map(|pkg| Edge {
                pkg,
                dev_only: false,
            })
            .collect();
        return Ok(edges);
    }
    Ok(Vec::new())
}

/// BFS from `root_id`, returning `(target_name, shortest_chain)` for every distinct
/// matching dependency package reachable from `root_id`.
fn find_matching<F>(
    root_id: &str,
    include_dev: bool,
    graph: &HashMap<&str, Vec<Edge<'_>>>,
    names: &HashMap<&str, &str>,
    predicate: F,
) -> Vec<(String, Vec<String>)>
where
    F: Fn(&str) -> bool,
{
    let mut visited: HashSet<&str> = HashSet::new();
    let mut parent: HashMap<&str, &str> = HashMap::new();
    let mut queue: VecDeque<&str> = VecDeque::new();
    visited.insert(root_id);
    queue.push_back(root_id);

    let mut matched_ids: Vec<&str> = Vec::new();
    while let Some(cur) = queue.pop_front() {
        let Some(edges) = graph.get(cur) else {
            continue;
        };
        for edge in edges {
            if edge.dev_only && !include_dev {
                continue;
            }
            if !visited.insert(edge.pkg) {
                continue;
            }
            parent.insert(edge.pkg, cur);
            if let Some(&dep_name) = names.get(edge.pkg)
                && predicate(dep_name)
            {
                matched_ids.push(edge.pkg);
            }
            queue.push_back(edge.pkg);
        }
    }

    let mut out = Vec::with_capacity(matched_ids.len());
    for target_id in matched_ids {
        let mut chain = Vec::new();
        let mut cur = target_id;
        loop {
            if let Some(&name) = names.get(cur) {
                chain.push(name.to_owned());
            }
            match parent.get(cur) {
                Some(&prev) => cur = prev,
                None => break,
            }
        }
        chain.reverse();
        if let Some(&target_name) = names.get(target_id) {
            out.push((target_name.to_owned(), chain));
        }
    }
    out
}
