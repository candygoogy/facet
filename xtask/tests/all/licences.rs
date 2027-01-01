//! Tests for `xtask::licences::failures_in_value`.

use proptest::prelude::*;
use serde_json::{Value, json};
use xtask::licences::{ALLOWED, failures_in_value};

fn check(json: &str, allow: &[&str]) -> Result<(), Vec<String>> {
    let metadata = serde_json::from_str(json).map_err(|e| vec![e.to_string()])?;
    let failed = failures_in_value(&metadata, allow).map_err(|e| vec![e])?;
    if failed.is_empty() {
        Ok(())
    } else {
        Err(failed
            .into_iter()
            .map(|f| format!("{} {}", f.name, f.version))
            .collect())
    }
}

/// `cargo metadata` output with one dependency per `(name, licence)` pair.
fn metadata(packages: &[(&str, Option<&str>)]) -> String {
    let packages: Vec<Value> = packages
        .iter()
        .map(|(name, licence)| {
            json!({
                "name": name,
                "version": "1.0.0",
                "id": format!("registry+https://example.invalid#{name}@1.0.0"),
                "license": licence,
                "license_file": null,
            })
        })
        .collect();
    json!({ "packages": packages, "workspace_members": [], "version": 1 }).to_string()
}

fn one(licence: &str) -> Result<(), Vec<String>> {
    check(&metadata(&[("dep", Some(licence))]), ALLOWED)
}

/// SPDX expressions: `OR` needs one allowed side, `AND` both, `AND` binds tighter than
/// `OR`, parentheses group, `WITH` is judged by its licence, the legacy `/` means `OR`, and
/// whitespace of any kind separates.
#[test]
fn expressions_are_judged_by_spdx_rules() {
    for (licence, passes) in [
        ("GPL-3.0", false),
        ("MIT OR Apache-2.0", true),
        ("MIT AND GPL-3.0", false),
        ("(MIT OR Apache-2.0) AND Unicode-3.0", true),
        ("(MIT OR Apache-2.0) AND GPL-3.0", false),
        ("(GPL-3.0 OR LGPL-2.1) AND MIT", false),
        // MIT OR (GPL-3.0 AND GPL-2.0): passes through MIT.
        ("MIT OR GPL-3.0 AND GPL-2.0", true),
        // (MIT AND GPL-3.0) OR GPL-2.0: no side passes.
        ("MIT AND GPL-3.0 OR GPL-2.0", false),
        ("Apache-2.0 WITH LLVM-exception", true),
        ("GPL-2.0 WITH Classpath-exception-2.0", false),
        ("MIT/Apache-2.0", true),
        ("MIT / Apache-2.0", true),
        ("GPL-3.0/LGPL-3.0", false),
        ("  ( MIT\tOR  Apache-2.0 )AND\nUnicode-3.0 ", true),
    ] {
        let want = if passes {
            Ok(())
        } else {
            Err(vec!["dep 1.0.0".to_string()])
        };
        assert_eq!(one(licence), want, "{licence:?}");
    }
}

#[test]
fn absent_licence_field_fails() {
    let json = json!({
        "packages": [{ "name": "bare", "version": "0.2.0", "id": "bare-id", "license_file": "LICENSE" }],
        "workspace_members": [],
    })
    .to_string();
    assert_eq!(check(&json, ALLOWED), Err(vec!["bare 0.2.0".to_string()]));
}

#[test]
fn unparseable_expressions_fail() {
    for bad in [
        "",
        "   ",
        "MIT OR",
        "OR MIT",
        "(MIT",
        "MIT)",
        "MIT Apache-2.0",
        "MIT AND AND ISC",
        "MIT WITH",
        "WITH MIT",
        "MIT, Apache-2.0",
        "()",
        "MIT WITH (ISC)",
        "/MIT",
        "MIT/",
    ] {
        assert!(one(bad).is_err(), "{bad:?} should fail");
    }
}

#[test]
fn deep_nesting_fails_without_crashing() {
    let deep = format!("{}MIT{}", "(".repeat(100_000), ")".repeat(100_000));
    assert!(one(&deep).is_err());
}

#[test]
fn only_failing_packages_are_listed() {
    let json = metadata(&[
        ("good", Some("MIT")),
        ("bad", Some("GPL-3.0")),
        ("also-good", Some("Apache-2.0 OR MIT")),
        ("ugly", None),
    ]);
    assert_eq!(
        check(&json, ALLOWED),
        Err(vec!["bad 1.0.0".to_string(), "ugly 1.0.0".to_string()])
    );
}

#[test]
fn workspace_members_are_not_dependencies() {
    let json = json!({
        "packages": [
            { "name": "xtask", "version": "0.1.0", "id": "path+file:///ws/xtask#0.1.0", "license": null },
            { "name": "dep", "version": "1.0.0", "id": "dep-id", "license": "MIT" },
        ],
        "workspace_members": ["path+file:///ws/xtask#0.1.0"],
    })
    .to_string();
    assert_eq!(check(&json, ALLOWED), Ok(()));
}

#[test]
fn unreadable_metadata_is_reported() {
    for bad in [
        "",
        "not json",
        "{}",
        r#"{"packages": 3}"#,
        r#"{"packages": [{"license": "MIT"}]}"#,
    ] {
        let result = check(bad, ALLOWED);
        assert!(
            matches!(&result, Err(errors) if !errors.is_empty()),
            "{bad:?}: {result:?}"
        );
    }
}

/// A tripwire, kept on purpose: the allow list is a deliberate policy, so changing it must
/// also change this test.
#[test]
fn allow_list_matches_the_spec() {
    let expected = [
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
    assert_eq!(ALLOWED, expected);
}

proptest! {
    #[test]
    fn never_panics_on_any_licence(licence in any::<String>()) {
        let _ = one(&licence);
    }

    #[test]
    fn never_panics_on_any_token_soup(
        tokens in prop::collection::vec(
            prop::sample::select(vec![
                "MIT", "GPL-3.0", "Apache-2.0", "AND", "OR", "WITH", "and", "or", "with",
                "(", ")", "/", " ", "\t", "LLVM-exception", "+", ",", "",
            ]),
            0..40,
        ),
    ) {
        let _ = one(&tokens.concat());
        let _ = one(&tokens.join(" "));
    }
}
