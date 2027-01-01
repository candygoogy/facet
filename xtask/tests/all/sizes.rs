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
fn moved_code_takes_its_room_along() {
    // Tests moved out of a file, with a few lines of imports.
    let split = update("file 9000 a.rs", "file 5000 a.rs\nfile 4010 a/tests.rs");
    assert_eq!(split.unwrap(), ["file 5000 a.rs", "file 4000 a/tests.rs"]);
    // A function split into two that are both still too long.
    let split = update("fn 300 a.rs long", "fn 151 a.rs long\nfn 151 a.rs second");
    assert_eq!(split.unwrap(), ["fn 151 a.rs long", "fn 149 a.rs second"]);
    // Moved with a small change. It has used up its slack, so the next one is refused.
    let moved = update("fn 200 a.rs long", "fn 204 b.rs long").unwrap();
    assert_eq!(moved, ["fn 200 b.rs long"]);
    assert_eq!(update(&moved[0], "fn 206 c.rs long"), Err(1));
    // Two that used some slack both fit, whatever they are called, and get 230 together.
    for (one, two, given) in [(114, 124, [111, 119]), (124, 114, [120, 110])] {
        let moved = format!("fn {one} b.rs one\nfn {two} b.rs two");
        let moved = update("fn 110 a.rs one\nfn 120 a.rs two", &moved).unwrap();
        let [one, two] = given;
        assert_eq!(
            moved,
            [format!("fn {one} b.rs one"), format!("fn {two} b.rs two")]
        );
    }
    let was = "ignore 1 a.rs\nignore 2 b.rs";
    let moved = "ignore 3 a.rs";
    assert_eq!(update(was, moved).unwrap(), [moved]);
    assert_eq!(update(was, "ignore 4 a.rs"), Err(1));

    // Copied blocks moved to a file that has some already, after both files used their slack.
    let was = "repeat 90 a.rs\nrepeat 40 b.rs";
    assert_eq!(
        update(was, "repeat 95 a.rs\nrepeat 45 b.rs").unwrap(),
        ["repeat 90 a.rs", "repeat 40 b.rs"]
    );
    let moved = update(was, "repeat 45 a.rs\nrepeat 90 b.rs").unwrap();
    assert_eq!(moved, ["repeat 45 a.rs", "repeat 85 b.rs"]);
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
    /// Listed code may be shrunk, split and moved between files in any mix, and what isn't
    /// shorter afterwards may have a small change too.
    #[test]
    fn normal_work_is_never_refused(
        items in vec((0..4_usize, 0..80_usize, 0..4_u8, 0..100_usize, 0..4_usize), 1..9),
        small in vec(0..=5_usize, 8),
    ) {
        // The copied lines of a file add up. Each function has its own number.
        for (kind, least) in [("repeat", REPEAT_LINES), ("fn", FN_LINES + 1)] {
            let (mut was, mut now) = (BTreeMap::new(), BTreeMap::new());
            for (index, (file, more, change, part, other)) in items.iter().enumerate() {
                let name = |file: usize, part: &str| match kind {
                    "fn" => format!("{file}.rs {part}{index}"),
                    _ => format!("{file}.rs"),
                };
                let lines = least + more * least / 20;
                *was.entry(name(*file, "f")).or_insert(0) += lines;
                let cut = lines * part / 100;
                let (stays, moves) = match change {
                    0 => (lines, 0),
                    1 => (cut, 0),
                    2 => (cut, lines - cut),
                    _ => (0, lines),
                };
                for (lines, name) in [(stays, name(*file, "f")), (moves, name(*other, "g"))] {
                    if lines >= least {
                        *now.entry(name).or_insert(0) += lines;
                    }
                }
            }
            for ((name, lines), small) in now.iter_mut().zip(small.iter().cycle()) {
                if was.get(name).is_none_or(|was| was <= lines) {
                    *lines += small;
                }
            }
            let text = |sizes: &BTreeMap<String, usize>| -> String {
                sizes.iter().map(|(name, lines)| format!("{kind} {lines} {name}\n")).collect()
            };
            let updated = list(&text(&was)).updated(&list(&text(&now)));
            prop_assert!(updated.is_ok(), "{was:?} became {now:?}: {updated:?}");
        }
    }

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

/// Each keeps its own number.
#[test]
fn functions_with_one_name_are_told_apart() {
    let runs = |a, b| {
        let a = function("run", a).replace("    run(", "    a(");
        let b = function("run", b);
        let text = format!("impl A {{\n{a}}}\nimpl T for B<u8> {{\n{b}}}\n");
        measure(&[("a.rs", text)])
    };
    let was = runs(210, 101);
    assert_eq!(
        entries(&was),
        [
            "fn 210 a.rs impl A::run",
            "fn 101 a.rs impl T for B < u8 >::run"
        ]
    );
    assert_eq!(was.problems(&runs(101, 210)).len(), 1);

    let raw = |name| measure(&[("a.rs", function(name, 150))]);
    assert_eq!(entries(&raw("r#type")), ["fn 150 a.rs r#type"]);
}

#[test]
fn braces_and_impls_in_a_signature_are_not_the_body() {
    for signature in [
        "fn long() -> Tag<{ 1 + 2 }> {",
        "fn long() -> ty! {} {",
        "fn long() -> ! {",
        "fn long(f: impl Fn(u8) -> u8) -> impl Fn(u8) -> Vec<Vec<u8>> {",
        "fn long<T>() where T: Into<Tag<3, { N }>>, {",
    ] {
        let text = function("long", 150).replace("fn long() {", signature);
        assert_eq!(
            entries(&measure(&[("a.rs", text)])),
            ["fn 150 a.rs long"],
            "{signature}"
        );
    }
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
fn a_line_the_list_cannot_have_is_reported() {
    assert_eq!(
        entries(&list("# note\n\nfn 120 a.rs new\n")),
        ["fn 120 a.rs new"]
    );
    for bad in [
        "fn a.rs new",
        "class 120 a.rs",
        "file 120",
        "file 1600 a.rs\nfile 1700 a.rs",
    ] {
        assert!(Sizes::parse(bad).is_err(), "{bad}");
    }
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
        Sizes::default().problems(&measure(&files))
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
        Sizes::default().problems(&measure(&files))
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
    let was = list("ignore 1 crates/paint/tests/all/brush.rs");
    for attr in [
        "ignore",
        r#"ignore = "desktop: run with --ignored""#,
        r#"ignore = "other: `cargo test -p paint --test all brush::stroke -- --ignored --exact`""#,
        r#"ignore = "media: `cargo test -p paints --test all brush::stroke -- --ignored --exact`""#,
        r#"ignore = "media: `cargo test -p paint --test all brush::stroke`""#,
        r#"ignore = "media: `cargo test -p paint --test all stroke -- --ignored --exact`""#,
        r#"ignore = "media: `cargo test -p paint --lib brush::stroke -- --ignored --exact`""#,
        r#"ignore = "media: `cargo test -p paint --test all brush -- --ignored`""#,
        r#"ignore = "media: `cargo test -p paint --test all brush -- --ignored --skip stroke`""#,
        r#"ignore = "media: started by the test `gone`""#,
        r#"ignore = "media: started by the test `stroke`""#,
        r#"cfg_attr(all(windows, test), ignore = "measure: `cargo test -p paint --test all -- --ignored`")"#,
    ] {
        let now = check(attr);
        assert_eq!(entries(&now), ["ignore 1 crates/paint/tests/all/brush.rs"]);
        let problems = was.problems(&now);
        assert!(
            matches!(&problems[..], [one] if one.contains("brush.rs:3")),
            "{attr}: {problems:?}"
        );
    }
    for attr in [
        r#"ignore = "desktop: `cargo xtask hidden`""#,
        r#"ignore = "desktop: away only, `VAR=1 cargo test -p paint --test all brush::stroke -- --ignored --exact`""#,
        r#"cfg_attr(windows, ignore = "measure: `cargo test -p paint --release --features slow --test all brush::stroke -- --ignored --exact --nocapture`")"#,
        r#"ignore = "media: started by the test `record`""#,
    ] {
        let now = check(attr);
        assert!(was.problems(&now).is_empty(), "{attr}");
        assert_eq!(Sizes::default().problems(&now).len(), 1);
    }
    let wrong = measure(&[(
        "crates/paint/src/lib.rs",
        r#"#[ignore = "desktop: `cargo xtask hidden`"] fn stroke() {}"#.into(),
    )]);
    assert!(
        was.problems(&wrong)
            .iter()
            .any(|s| s.contains("HIDDEN_SAFE"))
    );
    assert!(entries(&check("cfg_attr(ignore, test)")).is_empty());
    let check = |path: &str, test: &str| {
        let text = format!(
            "#[ignore = \"media: `cargo test -p paint --lib {test} -- --ignored --exact`\"] fn stroke() {{}}"
        );
        let files = [
            (
                "crates/paint/src/brush.rs",
                "#[path = \"brush_ink.rs\"] mod ink;".to_owned(),
            ),
            (path, text),
        ];
        list(&format!("ignore 1 {path}")).problems(&measure(&files))
    };
    let nested = "crates/paint/src/tests/ink.rs";
    assert!(check(nested, "tests::ink::stroke").is_empty());
    let moved = "crates/paint/src/brush_ink.rs";
    assert!(check(moved, "brush::ink::stroke").is_empty());
    assert!(!check(moved, "brush_ink::stroke").is_empty());
    // No command can be checked for a program: its name is not in the path.
    for (program, test) in [
        ("main", "stroke"),
        ("easel", "easel::stroke"),
        ("bin/tool", "stroke"),
    ] {
        let attribute = format!(
            "#[ignore = \"media: `cargo test -p paint --lib {test} -- --ignored --exact`\"] fn stroke() {{}}"
        );
        let main = "mod easel; ".to_owned();
        let files = match program {
            "main" => vec![("crates/paint/src/main.rs".to_owned(), main + &attribute)],
            _ => vec![
                ("crates/paint/src/main.rs".to_owned(), main),
                (format!("crates/paint/src/{program}.rs"), attribute),
            ],
        };
        let now = Sizes::measure(&files, (&[], ""));
        let was = list(&format!("ignore 1 crates/paint/src/{program}.rs"));
        let problems = was.problems(&now);
        assert!(
            matches!(&problems[..], [one] if one.contains("not in a program")),
            "{program}: {problems:?}"
        );
    }
}
