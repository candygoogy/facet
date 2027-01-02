//! Tests for `xtask::sizes`.

use std::collections::BTreeMap;

use proptest::collection::vec;
use proptest::prelude::*;
use xtask::sizes::{FILE_LINES, FN_LINES, REPEAT_LINES, Sizes};

fn measure(files: &[(&str, String)]) -> Sizes {
    let files: Vec<_> = files
        .iter()
        .map(|(path, text)| ((*path).to_owned(), text.clone()))
        .collect();
    Sizes::measure(&files, (&[], ""))
}

#[expect(
    clippy::unwrap_used,
    reason = "the test supplies valid starting limits"
)]
fn list(text: &str) -> Sizes {
    Sizes::parse(text).unwrap()
}

/// Lets in any amount of test code and the little app code a test needs.
const NO_LIMIT: &str = "tests 999 of 1,000 lines of code\napp 9 lines of app code";

/// The list's lines without its header.
fn entries(sizes: &Sizes) -> Vec<String> {
    let text = sizes.to_string();
    let lines = text.lines().filter(|line| !line.starts_with('#'));
    lines.map(str::to_owned).collect()
}

/// A function of `lines` lines, each different from every other one.
fn function(name: &str, lines: usize) -> String {
    let body: String = (2..lines).map(|n| format!("    {name}({n});\n")).collect();
    format!("fn {name}() {{\n{body}}}\n")
}

#[test]
fn only_what_is_over_a_limit_is_listed() {
    let file = |lines| "// a line\n".repeat(lines);
    let copy = |lines| {
        (0..lines)
            .map(|n| format!("step({n});\n"))
            .collect::<String>()
    };
    let sizes = measure(&[
        ("a.rs", file(FILE_LINES)),
        ("b.rs", file(FILE_LINES + 1)),
        (
            "c.rs",
            function("fits", FN_LINES) + &function("long", FN_LINES + 1),
        ),
        ("d.rs", copy(REPEAT_LINES - 1)),
        (
            "e.rs",
            copy(REPEAT_LINES - 1) + "end();\n" + &copy(REPEAT_LINES - 1),
        ),
    ]);
    assert_eq!(entries(&sizes), ["file 1501 b.rs", "fn 101 c.rs long"]);

    let sizes = measure(&[
        ("d.rs", copy(REPEAT_LINES)),
        (
            "e.rs",
            format!("{{\n// other comment\n    {}}}\n", copy(REPEAT_LINES)),
        ),
    ]);
    assert_eq!(entries(&sizes), ["repeat 12 d.rs", "repeat 12 e.rs"]);

    let text = copy(REPEAT_LINES - 2) + "end(\"two\nlines\");\n";
    let sizes = measure(&[("d.rs", text.replace('\n', "\r\n")), ("e.rs", text)]);
    assert_eq!(entries(&sizes), ["repeat 12 d.rs", "repeat 12 e.rs"]);
}

/// Braces in strings, characters and comments don't end a function, and lifetimes and
/// function pointers don't start a character or a function.
#[test]
fn a_function_ends_at_its_own_brace() {
    let tricky = [
        r##"let a = "}\"}"; let b = r#"}"}"#; let c = '}'; let d = '\''; let e = b'}';"##,
        "/* } /* } */ } */ // }",
        "let f: fn(&'static str) -> [u8; 2] = g; 'outer: loop { break 'outer; }",
        "let g = br\"}\"; let h = c\"}\"; let i = '\\u{7d}'; let r#fn = \"\n}\n\";",
        "struct S { x: [u8; { 1 + 1 }] }",
    ]
    .join("\n");
    let padding = "\n".repeat(FN_LINES);
    let text = format!(
        "trait T {{ fn none(a: [u8; 2]); }}\nfn long<'a>(x: &'a [u8; 3]) -> &'a u8 {{\n{tricky}{padding}}}\nfn next() {{}}\n"
    );
    // The signature, the tricky lines (one string adds two), the padding and the brace.
    let lines = 1 + tricky.lines().count() + padding.len() - 1 + 1;
    assert_eq!(
        entries(&measure(&[("a.rs", text)])),
        [format!("fn {lines} a.rs long")]
    );
}

#[test]
fn listed_code_may_shrink_but_not_grow() {
    let was = list("file 2000 a.rs\nfn 200 a.rs one\nfn 150 a.rs two\nrepeat 60 a.rs\n");
    let small = list("file 2025 a.rs\nfn 205 a.rs one\nfn 145 a.rs two\nrepeat 65 a.rs\n");
    assert!(was.problems(&small).is_empty());
    assert!(was.outdated(&small).is_empty());
    // The room for a small change doesn't add up from one update to the next.
    assert_eq!(
        entries(&was.updated(&small).unwrap()),
        [
            "file 2000 a.rs",
            "fn 200 a.rs one",
            "fn 145 a.rs two",
            "repeat 60 a.rs"
        ]
    );

    let grown = list("file 2026 a.rs\nfn 200 a.rs one\nfn 156 a.rs two\nrepeat 66 a.rs\n");
    assert_eq!(was.problems(&grown).len(), 3);
    assert_eq!(was.updated(&grown).unwrap_err().len(), 3);

    let shrunk = list("file 1974 a.rs\nfn 200 a.rs one\nrepeat 40 a.rs\n");
    assert!(was.problems(&shrunk).is_empty());
    assert_eq!(was.outdated(&shrunk).len(), 3);
    let now = was.updated(&shrunk).unwrap();
    assert_eq!(
        entries(&now),
        ["file 1974 a.rs", "fn 200 a.rs one", "repeat 40 a.rs"]
    );
    assert_eq!(now.problems(&was).len(), 3);
}

/// The list after an update from `was` to `now`, or how many entries were refused.
fn update(was: &str, now: &str) -> Result<Vec<String>, usize> {
    let updated = list(was).updated(&list(now));
    updated
        .map(|sizes| entries(&sizes))
        .map_err(|refused| refused.len())
}

#[test]
fn an_update_makes_no_room_for_new_code() {
    // Nothing came free.
    assert_eq!(update("", "file 1501 a.rs"), Err(1));
    assert_eq!(
        update("fn 150 a.rs old", "fn 150 a.rs old\nfn 150 a.rs copy"),
        Err(1)
    );
    // Listed code can't grow into the room that other code left.
    assert_eq!(
        update("fn 150 a.rs old\nfn 300 a.rs gone", "fn 190 a.rs old"),
        Err(1)
    );
    // Room of one kind is not for another.
    assert_eq!(update("file 9000 a.rs", "fn 120 a.rs new"), Err(1));
    assert_eq!(
        update("repeat 60 a.rs", "repeat 60 a.rs\nrepeat 20 b.rs"),
        Err(1)
    );
    assert_eq!(
        update(
            "repeat 60 a.rs\nrepeat 40 b.rs",
            "repeat 40 a.rs\nrepeat 66 b.rs"
        ),
        Err(1)
    );
    let refused =
        list("repeat 60 a.rs\nrepeat 40 b.rs").updated(&list("repeat 40 a.rs\nrepeat 66 b.rs"));
    assert!(
        refused.unwrap_err()[0].ends_with("needs room for 21 more lines, and listed code left 20")
    );
    // Two long functions don't become a longer one, and room is given only once.
    assert_eq!(
        update("fn 110 a.rs one\nfn 120 a.rs two", "fn 228 a.rs both"),
        Err(1)
    );
    assert_eq!(
        update("fn 150 a.rs old", "fn 150 a.rs one\nfn 150 a.rs two"),
        Err(1)
    );
}

proptest! {
    /// Whatever changes, no kind's total ever rises, and neither does the longest file or
    /// function.
    #[test]
    fn no_total_ever_rises(steps in vec(vec((0..4_usize, 0..6_u8, 101..400_usize), 0..9), 2..6)) {
        let text = |items: &[(usize, u8, usize)]| -> String {
            let kinds = ["file", "fn", "repeat", "ignore"];
            let items: BTreeMap<_, _> = items.iter().map(|(kind, name, n)| ((kind, name), n)).collect();
            items.iter().map(|((kind, name), n)| format!("{} {n} {name}\n", kinds[**kind])).collect()
        };
        let sums = |sizes: &Sizes| {
            let mut sums = [(0, 0); 4];
            for entry in entries(sizes) {
                let words: Vec<_> = entry.split(' ').collect();
                let kind = ["file", "fn", "repeat", "ignore"].iter().position(|kind| *kind == words[0]);
                let lines: usize = words[1].parse().unwrap();
                let sum = &mut sums[kind.unwrap()];
                *sum = (sum.0 + lines, sum.1.max(lines));
            }
            sums
        };
        let mut was = list(&text(&steps[0]));
        for step in &steps[1..] {
            let now = list(&text(step));
            let Ok(updated) = was.updated(&now) else { continue };
            let (new, old) = (sums(&updated), sums(&was));
            for (new, old) in new.iter().zip(&old) {
                prop_assert!(new.0 <= old.0, "{was} became {updated}");
            }
            for (new, old) in new.iter().zip(&old).take(2) {
                prop_assert!(new.1 <= old.1, "{was} became {updated}");
            }
            // The check passes right after an update.
            prop_assert!(updated.problems(&now).is_empty());
            was = updated;
        }
    }
}

/// Ten lines of app code against what each row adds.
#[test]
fn test_code_may_not_become_a_bigger_share() {
    let share = |lib: &str, more: &[(&str, &str)]| {
        let app = (0..10).map(|n| format!("step({n});\n")).collect::<String>();
        let mut files = vec![("crates/a/src/lib.rs", app + lib)];
        files.extend(more.iter().map(|(path, text)| (*path, (*text).to_owned())));
        files.sort();
        let mut lines = entries(&measure(&files));
        lines.retain(|line| line.starts_with("tests "));
        lines
    };
    let ten = "line();\n".repeat(10);
    let (half, none) = (["tests 500 of 1,000 lines of code"], [""; 0]);
    assert_eq!(share(&format!("// more\n\n{ten}"), &[]), none);
    for (lib, tests) in [
        (
            "#[cfg(test)]\nmod tests {\na();\nb();\nc();\nd();\ne();\nf();\n}\n",
            473,
        ),
        (
            "#[cfg(any(test, feature = \"test-support\"))]\n#[must_use]\nfn a<A, B>(\na: A,\nb: B,\n) {\nc();\nd();\n}\n",
            473,
        ),
        (
            "struct A {\n#[cfg(test)]\na: u8,\n}\n#[cfg(test)]\nconst A: [u8; 2] = [\n1,\n2,\n];\n",
            368,
        ),
        ("#[must_use]\n#[test]\nfn a() {\nb();\n}\n", 333),
        ("#[cfg(feature = \"crash-test\")]\na();\n", 166),
        (
            "#[cfg(all(test, not(target_arch = \"arm\")))]\nfn a() {}\n",
            166,
        ),
    ] {
        let tests = format!("tests {tests} of 1,000 lines of code");
        assert_eq!(share(lib, &[]), [tests], "{lib}");
    }
    for lib in ["#[cfg(any(test, windows))]\n", "#[cfg(not(test))]\n"] {
        assert_eq!(share(&format!("{lib}fn a() {{}}\n"), &[]), none, "{lib}");
    }
    for path in ["crates/a/tests/all/main.rs", "crates/snip-e2e/src/lib.rs"] {
        assert_eq!(share("", &[(path, &ten)]), half, "{path}");
    }
    // A file of a test module, and a file that one names.
    let nine = "line();\n".repeat(8) + "mod deep;\n";
    let files = [
        ("crates/a/src/checks.rs", nine.as_str()),
        ("crates/a/src/checks/deep.rs", "one();\n"),
    ];
    assert_eq!(share("mod checks;\n", &files), none);
    assert_eq!(
        share("#[cfg(test)]\nmod checks;\n", &files),
        ["tests 545 of 1,000 lines of code"]
    );
    let inline = "#[cfg(test)]\nmod checks { mod a { b(); } mod deep; }\n";
    assert_eq!(
        share(inline, &[("crates/a/src/checks/deep.rs", &ten)]),
        ["tests 545 of 1,000 lines of code"]
    );
    // Where the module is, whatever is around it or named before its condition.
    for (lib, path, tests) in [
        (
            "mod a {\n#[cfg(test)]\nmod b;\n}\n",
            "crates/a/src/a/b.rs",
            500,
        ),
        (
            "#[path = \"c.rs\"]\n#[cfg(test)]\nmod b;\n",
            "crates/a/src/c.rs",
            565,
        ),
    ] {
        let tests = format!("tests {tests} of 1,000 lines of code");
        assert_eq!(share(lib, &[(path, &ten)]), [tests], "{lib}");
    }
    assert_eq!(
        share("#[cfg(not(test))]\nmod checks;\n", &files),
        none,
        "the app's own"
    );

    let limit = list("tests 381 of 1,000 lines of code\n");
    for (now, fits) in [(300, true), (383, true), (384, false)] {
        let now = list(&format!("tests {now} of 1,000 lines of code\n"));
        assert_eq!(limit.problems(&now).is_empty(), fits);
        assert_eq!(limit.updated(&now).is_ok(), fits);
    }
    assert_eq!(
        update(
            "tests 381 of 1,000 lines of code",
            "tests 383 of 1,000 lines of code"
        ),
        Ok(vec!["tests 381 of 1,000 lines of code".to_owned()]),
        "an update never raises it"
    );
}

/// Only the app's own code counts, and once it is over the room, only a person can let it in.
#[test]
fn app_code_has_one_number_for_all_of_it() {
    let app = |lines: usize| {
        let steps: Vec<_> = (0..lines).map(|n| format!("step({n});\n")).collect();
        let mut files: Vec<_> = steps
            .chunks(FILE_LINES / 2)
            .enumerate()
            .map(|(n, steps)| (format!("crates/a/src/f{n}.rs"), steps.concat()))
            .collect();
        files[0].1 += "// why\n\n#[cfg(test)]\nmod tests {\na();\n}\n";
        for path in [
            "crates/a/tests/all.rs",
            "crates/snip-e2e/src/a.rs",
            "xtask/src/a.rs",
        ] {
            files.push((path.to_owned(), "line();\n".to_owned()));
        }
        let files: Vec<_> = files
            .iter()
            .map(|(p, text)| (p.as_str(), text.clone()))
            .collect();
        measure(&files)
    };
    let ten = "app 10 lines of app code";
    assert!(entries(&app(10)).contains(&ten.to_owned()));

    let limit = list(&format!("tests 999 of 1,000 lines of code\n{ten}"));
    assert!(limit.problems(&app(3010)).is_empty());
    let over = limit.problems(&app(3011));
    assert_eq!(over.len(), 1, "{over:?}");
    assert!(over[0].starts_with("Facet has 3011 lines of app code, up from 10"));
    assert!(over[0].contains("ask the maintainer to raise `app` in xtask/sizes.txt"));

    assert_eq!(
        update(ten, "app 3010 lines of app code"),
        Ok(vec![ten.to_owned()])
    );
    assert_eq!(update(ten, "app 3011 lines of app code"), Err(1));
    let nine = "app 9 lines of app code";
    assert_eq!(update(ten, nine), Ok(vec![nine.to_owned()]));
}

/// A new copied block shows up, with its own place.
#[test]
fn a_new_copied_block_is_found() {
    let block =
        |name: &str, lines| -> String { (0..lines).map(|n| format!("{name}({n});\n")).collect() };
    let twice = |name: &str, lines| {
        let block = block(name, lines);
        format!("{name}_1();\n{block}{name}_2();\n{block}{name}_3();\n")
    };
    let was = measure(&[("a.rs", twice("old", 40))]);
    assert_eq!(entries(&was), ["repeat 80 a.rs"]);
    let now = measure(&[("a.rs", twice("old", 40) + &twice("new", 20))]);
    let [problem] = &was.problems(&now)[..] else {
        panic!("{now}");
    };
    assert!(
        problem.starts_with("a.rs has 120 copied lines, up from 80"),
        "{problem}"
    );
    assert!(
        problem.contains("a.rs:85 (20 lines, also at a.rs:106)"),
        "{problem}"
    );
    assert!(was.updated(&now).is_err());
    // A block split by a different line in one copy is no more than it was.
    let split = twice("old", 45).replacen("old(22);", "other();", 1);
    let split = measure(&[("a.rs", split)]);
    let was = measure(&[("a.rs", twice("old", 45))]);
    assert_eq!(entries(&split), ["repeat 88 a.rs"]);
    assert!(was.problems(&split).is_empty() && was.updated(&split).is_ok());

    // Equal lines in a row are copies only when there are enough for two blocks.
    let ticks = |lines| measure(&[("a.rs", "tick();\n".repeat(lines))]);
    assert!(entries(&ticks(2 * REPEAT_LINES - 1)).is_empty());
    assert_eq!(entries(&ticks(2 * REPEAT_LINES)), ["repeat 24 a.rs"]);
    // Next to a copy elsewhere, all of them count.
    let ticks = "tick();\n".repeat(39);
    let sizes = measure(&[("a.rs", ticks.clone()), ("b.rs", ticks)]);
    assert_eq!(entries(&sizes), ["repeat 39 a.rs", "repeat 39 b.rs"]);
}

#[test]
fn public_items_need_a_use_outside_the_library() {
    let collision = |caller: &str| {
        let files = [
            (
                "crates/snip-video/src/lib.rs",
                "pub const NOT_NOW: u8 = 0;".into(),
            ),
            (
                "crates/snip-ui/src/lib.rs",
                "pub const NOT_NOW: u8 = 1;".into(),
            ),
            ("crates/app/src/main.rs", caller.to_owned()),
        ];
        list(NO_LIMIT).problems(&measure(&files))
    };
    let both = collision(r#"println!("snip_video snip_ui {NOT_NOW}");"#);
    assert_eq!(both.len(), 2, "{both:?}");
    let one = collision("use snip_video::NOT_NOW;");
    assert!(matches!(&one[..], [s] if s.contains("snip-ui/src/lib.rs:1")));
    assert!(collision("fn run() { compare(snip_ui::NOT_NOW, snip_video::NOT_NOW); }").is_empty());

    let check = |outside: &str| {
        let files = [
            ("crates/a/src/lib.rs", r#"
                pub use inner::{old as renamed, unused as also_unused};
                pub trait Interface {}
                pub struct Example;
                impl Example {
                    pub const fn computed() {}
                    pub const LIMIT: usize = 0;
                    pub async fn fetch() {}
                }
                pub unsafe extern "C" fn callback() {}
                pub static mut SLOT: usize = 0;
                pub(crate) fn internal() {}
                #[macro_export]
                macro_rules! read { () => { $crate::inner::MARKER } }
            "#.to_owned()),
            ("crates/a/src/inner.rs", "pub fn old() {} pub fn unused() {} pub const MARKER: u8 = 0; fn local() { fetch(); }".into()),
            ("crates/a/src/main.rs", "mod app;".into()),
            ("crates/a/src/app/mod.rs", "pub fn program_only() { computed(); }".into()),
            ("crates/a/src/bin/tool.rs", "pub fn another_program() { callback(); }".into()),
            ("crates/a/build.rs", r#"println!("{:0LIMIT$}");"#.into()),
            ("crates/a/tests/all.rs", r#"use a::renamed; println!("{SLOT:?} fetch {{also_unused}}");"#.into()),
            ("crates/bridge/src/lib.rs", "use a::Example;".into()),
            ("crates/b/src/lib.rs", format!("use bridge::make; /* fetch */ // also_unused\nfn fetch_more() {{ {outside} }}")),
        ];
        list(NO_LIMIT).problems(&measure(&files))
    };
    let bad = check("");
    assert_eq!(bad.len(), 2, "{bad:?}");
    assert!(
        bad.iter()
            .any(|s| s.contains("lib.rs:8") && s.contains("fetch"))
    );
    assert!(
        bad.iter()
            .any(|s| s.contains("inner.rs:1") && s.contains("unused"))
    );
    assert!(check("make().fetch(); also_unused();").is_empty());
}

/// What the list says about one ignored test in a tests folder.
const COUNTED: [&str; 2] = [
    "ignore 1 crates/paint/tests/all/brush.rs",
    "tests 1000 of 1,000 lines of code",
];

#[test]
fn ignored_tests_need_their_own_command() {
    let path = "crates/paint/tests/all/brush.rs";
    let check = |attribute: &str| {
        let text =
            format!("// #[ignore]\n#[test]\n#[{attribute}]\nfn stroke() {{}}\nfn record() {{}}");
        Sizes::measure(
            &[(path.to_owned(), text)],
            (&["paint"], "test(=brush::stroke)"),
        )
    };
    let was = list(&COUNTED.join("\n"));
    let attr = r#"ignore = "media: `cargo test -p paint --test all stroke -- --ignored --exact`""#;
    let now = check(attr);
    assert_eq!(entries(&now), COUNTED);
    let problems = was.problems(&now);
    assert!(
        matches!(&problems[..], [one] if one.contains("brush.rs:3")),
        "{attr}: {problems:?}"
    );
    let attr = r#"ignore = "desktop: away only, `VAR=1 cargo test -p paint --test all brush::stroke -- --ignored --exact`""#;
    let now = check(attr);
    assert!(was.problems(&now).is_empty(), "{attr}");
    assert_eq!(list(COUNTED[1]).problems(&now).len(), 1);
    let wrong = measure(&[(
        "crates/paint/src/lib.rs",
        r#"#[ignore = "desktop: `cargo xtask hidden`"] fn stroke() {}"#.into(),
    )]);
    assert!(
        was.problems(&wrong)
            .iter()
            .any(|s| s.contains("HIDDEN_SAFE"))
    );
    assert_eq!(entries(&check("cfg_attr(ignore, test)")), COUNTED[1..]);
    let program = "bin/tool";
    let test = "stroke";
    let attribute = format!(
        "#[ignore = \"media: `cargo test -p paint --lib {test} -- --ignored --exact`\"] fn stroke() {{}}"
    );
    let files = [(format!("crates/paint/src/{program}.rs"), attribute)];
    let now = Sizes::measure(&files, (&[], ""));
    let was = list(&format!(
        "ignore 1 crates/paint/src/{program}.rs\n{NO_LIMIT}"
    ));
    let problems = was.problems(&now);
    assert!(
        matches!(&problems[..], [one] if one.contains("not in a program")),
        "{program}: {problems:?}"
    );
}
