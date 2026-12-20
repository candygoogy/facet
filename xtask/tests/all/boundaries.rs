//! Tests for `xtask::boundaries`.

use serde_json::{Value, json};
use xtask::boundaries::check;

fn pkg(name: &str) -> Value {
    json!({
        "id": format!("{name}#1.0.0"),
        "name": name,
        "version": "1.0.0",
    })
}

fn edge(target: &str, kind: Option<&str>) -> Value {
    json!({
        "pkg": format!("{target}#1.0.0"),
        "dep_kinds": [{ "kind": kind, "target": null }],
    })
}

#[test]
fn pure_crate_rejects_normal_windows_dep_but_allows_dev_windows_dep() {
    let metadata = json!({
        "packages": [
            pkg("snip-geometry"),
            pkg("snip-draw"),
            pkg("proptest"),
            pkg("helper"),
            pkg("windows-sys"),
            pkg("winapi"),
        ],
        "workspace_members": ["snip-geometry#1.0.0", "snip-draw#1.0.0"],
        "resolve": {
            "nodes": [
                {
                    "id": "snip-geometry#1.0.0",
                    "deps": [edge("proptest", Some("dev"))],
                },
                {
                    "id": "proptest#1.0.0",
                    "deps": [edge("windows-sys", None)],
                },
                {
                    "id": "snip-draw#1.0.0",
                    "deps": [edge("helper", None)],
                },
                {
                    "id": "helper#1.0.0",
                    "deps": [edge("winapi", None)],
                },
                { "id": "windows-sys#1.0.0", "deps": [] },
                { "id": "winapi#1.0.0", "deps": [] },
            ]
        }
    })
    .to_string();

    let violations = check(&metadata).unwrap();
    assert_eq!(violations.len(), 1);
    assert_eq!(violations[0].root, "snip-draw");
    assert_eq!(violations[0].target, "winapi");
    assert_eq!(violations[0].chain, ["snip-draw", "helper", "winapi"]);
}

#[test]
fn workspace_crate_rejects_transitive_network_crate_but_allows_http() {
    let metadata = json!({
        "packages": [
            pkg("snip-ui"),
            pkg("snip-core"),
            pkg("gpui-pre-http-client"),
            pkg("http"),
            pkg("reqwest"),
            pkg("tokio"),
        ],
        "workspace_members": ["snip-ui#1.0.0", "snip-core#1.0.0"],
        "resolve": {
            "nodes": [
                {
                    "id": "snip-ui#1.0.0",
                    "deps": [edge("gpui-pre-http-client", None)],
                },
                {
                    "id": "gpui-pre-http-client#1.0.0",
                    "deps": [edge("http", None)],
                },
                {
                    "id": "snip-core#1.0.0",
                    "deps": [edge("reqwest", None)],
                },
                {
                    "id": "reqwest#1.0.0",
                    "deps": [edge("tokio", None)],
                },
                { "id": "http#1.0.0", "deps": [] },
                { "id": "tokio#1.0.0", "deps": [] },
            ]
        }
    })
    .to_string();

    let violations = check(&metadata).unwrap();
    let targets: Vec<(&str, &str)> = violations
        .iter()
        .map(|v| (v.root.as_str(), v.target.as_str()))
        .collect();
    assert_eq!(targets, [("snip-core", "reqwest"), ("snip-core", "tokio")]);
}
