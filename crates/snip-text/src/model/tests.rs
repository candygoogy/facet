use super::*;
use crate::test_util::line;

/// A level word's letters are as tall as its box, a tilted one's are not: with its height
/// as read, or without.
#[test]
fn a_tilted_word_s_letters_are_not_as_tall_as_its_box() {
    let word = |text: &str, w: f32, h: f32, height| {
        let rect = RectF {
            left: 5.0,
            top: 7.0,
            right: 5.0 + w,
            bottom: 7.0 + h,
        };
        let text = text.to_owned();
        Word { text, rect, height }.letter_height()
    };
    // As Segoe UI 20 px is read.
    for (text, w, h) in [("fill", 20.0, 15.0), ("Page", 43.0, 19.0), ("I", 2.0, 14.0)] {
        assert_eq!(word(text, w, h, None), h, "{text}");
    }
    assert_eq!(word("1234567890123456", 120.0, 32.0, Some(15.0)), 15.0);
    // 26 digits 11 px tall, turned by 12 degrees on a page of level text.
    let letters = word("23456789023456789023456789", 200.0, 50.0, None);
    assert!((11.0..20.0).contains(&letters), "{letters}");
    // 16 wide capitals 16 px tall in Verdana, turned the same way.
    let letters = word("MWMWMWMWMWMWMWMW", 286.0, 76.0, None);
    assert!((16.0..32.0).contains(&letters), "{letters}");
}

/// A word under a box, or partly under it, is hidden; one a box only touches is not.
#[test]
fn a_word_partly_covered_is_hidden() {
    let w = &line(&["word"]).words[0];
    let (l, t, r, b) = (w.rect.left, w.rect.top, w.rect.right, w.rect.bottom);
    let rect = |left, top, right, bottom| RectF {
        left,
        top,
        right,
        bottom,
    };
    assert!(is_redacted(w, &[rect(l, t, r, b)]));
    let third = l + (r - l) / 3.0;
    assert!(
        is_redacted(w, &[rect(l - 5.0, t - 5.0, third, b + 5.0)]),
        "a third of it"
    );
    let sliver = r - 0.5;
    assert!(
        is_redacted(w, &[rect(sliver, t - 5.0, r + 5.0, b + 5.0)]),
        "half a pixel of its last letter"
    );
    // The recogniser gives a whole link as one word: however long it is, any part counts.
    let link = Word {
        text: "https://shop.example.com/reset-password?user=anna&code=482139".into(),
        height: None,
        rect: rect(0.0, 0.0, 600.0, 20.0),
    };
    for (left, right) in [(-8.0, 3.0), (597.0, 700.0)] {
        assert!(
            is_redacted(&link, &[rect(left, 0.0, right, 20.0)]),
            "half a letter at one end of a long link"
        );
    }
    assert!(!is_redacted(w, &[rect(l - 5.0, t, l, b)]), "touching");
    assert!(!is_redacted(w, &[rect(r, t, r + 10.0, b)]), "touching");
    assert!(!is_redacted(w, &[]));
}

/// A link the recogniser took apart is hidden whole when any piece of it is, in all the
/// text and in a selection that leaves the covered piece out. The word right after it goes
/// with it, as that could be a piece too; the words further on do not.
/// The boxes are those of a 20 px monospaced line.
#[test]
fn a_link_read_in_pieces_is_hidden_whole() {
    let mut left = 0.0;
    let words: Vec<Word> = [
        ("see", 33.0, 11.0),
        ("https", 53.0, 5.0),
        (":", 3.0, 5.0),
        ("//shop.example.com/reset", 262.0, 3.0),
        ("?", 8.0, 2.0),
        ("code=482139", 119.0, 13.0),
        ("today.", 60.0, 11.0),
        ("Bye", 32.0, 0.0),
    ]
    .map(|(text, wide, gap)| {
        let w = Word {
            text: text.to_owned(),
            height: None,
            rect: RectF {
                left,
                top: 0.0,
                right: left + wide,
                bottom: 18.0,
            },
        };
        left = w.rect.right + gap;
        w
    })
    .into();
    let last = words[5].rect;
    let over = RectF {
        left: last.right - 10.0,
        ..last
    };
    let r = Recognised {
        lines: vec![Line { words }],
    };
    assert_eq!(crate::all_text(&r, &[over]), "see [REDACTED] Bye");
    let at = |word| crate::WordIndex { line: 0, word };
    assert_eq!(
        crate::text_of(&r, (at(0), at(3)), &[over]),
        "see [REDACTED]"
    );
    assert_eq!(crate::text_of(&r, (at(7), at(7)), &[over]), "Bye");
}

/// Words of one line, 12 px high, each with its width and the gap after it.
fn spaced(words: &[(&str, f32, f32)]) -> Recognised {
    let mut left = 0.0;
    let words = words.iter().map(|&(text, wide, gap)| {
        let rect = RectF {
            left,
            top: 0.0,
            right: left + wide,
            bottom: 12.0,
        };
        left = rect.right + gap;
        let text = text.to_owned();
        Word {
            text,
            rect,
            height: None,
        }
    });
    Recognised {
        lines: vec![Line {
            words: words.collect(),
        }],
    }
}

/// All the text of one line with a box over word `at` alone.
fn copied(r: &Recognised, at: usize) -> String {
    crate::all_text(r, &[r.lines[0].words[at].rect])
}

/// The pieces beside one that reads as an address belong to it at gaps where ordinary words
/// are two: whichever is covered, none of them is copied. The rest of the line is.
#[test]
fn a_piece_beside_an_address_is_hidden_with_it() {
    for line in [
        &[("https://example.com/", 150.0, 5.0), ("account", 60.0, 5.0)][..],
        &[
            ("https://example.com/", 150.0, 11.0),
            ("account", 60.0, 5.0),
        ],
        &[("www.example.com/my", 150.0, 5.0), ("account", 60.0, 5.0)],
        &[("example.com/my", 110.0, 5.0), ("account", 60.0, 5.0)],
        &[("anna", 40.0, 5.0), ("smith@example.com", 130.0, 20.0)],
        &[("anna@", 45.0, 5.0), ("example.com", 90.0, 5.0)],
        &[
            ("https://example.com/", 150.0, 5.0),
            ("my", 20.0, 5.0),
            ("page?code=48", 90.0, 6.0),
            ("2139", 40.0, 5.0),
        ],
    ] {
        let r = spaced(line);
        for at in 0..line.len() {
            assert_eq!(copied(&r, at), "[REDACTED]", "{line:?}, word {at} covered");
        }
    }
    let r = spaced(&[
        ("see", 20.0, 5.0),
        ("https://example.com/", 150.0, 5.0),
        ("then", 30.0, 5.0),
        ("call", 25.0, 5.0),
        ("me.", 20.0, 5.0),
        ("Bye", 20.0, 5.0),
    ]);
    assert_eq!(copied(&r, 1), "see [REDACTED] call me. Bye");
    assert_eq!(
        copied(&r, 3),
        "see https://example.com/ then [REDACTED] me. Bye"
    );
}

/// Where a line begins, and its words with their widths.
type Placed<'a> = (f32, &'a [(&'a str, f32)]);

/// Lines 12 px high, 20 px apart, each beginning at its first number: words with their
/// widths, 5 px apart.
fn paragraph(lines: &[Placed<'_>]) -> Recognised {
    let mut r = Recognised::default();
    for (i, (left, words)) in lines.iter().enumerate() {
        let words: Vec<_> = words.iter().map(|&(t, wide)| (t, wide, 5.0)).collect();
        let mut line = spaced(&words).lines.remove(0);
        for w in &mut line.words {
            w.rect.left += left;
            w.rect.right += left;
            w.rect.top += 20.0 * i as f32;
            w.rect.bottom += 20.0 * i as f32;
        }
        r.lines.push(line);
    }
    r
}

/// An address that goes on in the next line, and the one after, is hidden whole whichever
/// line is covered, in all the text and in a selection of one line.
#[test]
fn an_address_over_lines_is_hidden_whole() {
    let r = paragraph(&[
        (
            0.0,
            &[
                ("Please", 40.0),
                ("reset", 30.0),
                ("it", 10.0),
                ("today,", 40.0),
                ("here", 50.0),
            ],
        ),
        (
            0.0,
            &[("at", 15.0), ("https://example.com/account/", 180.0)],
        ),
        (0.0, &[("reset-password-for-the-user-", 195.0)]),
        (
            0.0,
            &[
                ("anna?code=482139", 120.0),
                ("or", 12.0),
                ("call", 25.0),
                ("me.", 18.0),
            ],
        ),
    ]);
    let want = [
        "Please reset it today, here",
        "at [REDACTED]",
        "[REDACTED]",
        "[REDACTED] call me.",
    ];
    for (line, word) in [(1, 1), (2, 0), (3, 0)] {
        let over = [r.lines[line].words[word].rect];
        assert_eq!(crate::all_text(&r, &over), want.join("\r\n"), "line {line}");
        for (line, want) in want.iter().enumerate() {
            let at = |word| crate::WordIndex { line, word };
            assert_eq!(&crate::text_of(&r, (at(0), at(9)), &over), want);
        }
    }
    // Beginning under the address, beside a name in front of it; and in the middle.
    let link = ("https://example.com/", 150.0);
    let cases: [&[Placed<'_>]; 2] = [
        &[
            (0.0, &[("Link:", 60.0), link]),
            (65.0, &[("account", 70.0)]),
        ],
        &[(0.0, &[link]), (45.0, &[("account", 60.0)])],
    ];
    for lines in cases {
        let r = paragraph(lines);
        let text = crate::all_text(&r, &[r.lines[1].words[0].rect]);
        assert!(!text.contains("example"), "{text:?}");
    }
}

/// An email address that breaks at its hyphen, and a link whose `://` was misread, are
/// hidden whole whichever line is covered. Where the next line is no address, a hyphen
/// joins nothing.
#[test]
fn an_address_that_does_not_read_as_one_in_its_first_line_is_hidden_whole() {
    let cases: [&[Placed<'_>]; 5] = [
        &[
            (0.0, &[("Write", 40.0), ("to", 12.0), ("anna.smith-", 80.0)]),
            (0.0, &[("jones@example.com", 130.0), ("or", 12.0)]),
        ],
        &[
            (
                0.0,
                &[
                    ("From", 40.0),
                    ("me@example.org,", 110.0),
                    ("copy", 40.0),
                    ("to", 12.0),
                    ("anna.smith-", 80.0),
                ],
            ),
            (0.0, &[("jones@example.com", 130.0), ("or", 12.0)]),
        ],
        &[
            (0.0, &[("See", 20.0), ("https:/[example.com/", 160.0)]),
            (0.0, &[("reset?code=482139", 130.0), ("or", 12.0)]),
        ],
        &[
            (0.0, &[("See", 20.0), ("https:\"example.com/", 160.0)]),
            (0.0, &[("reset?code=482139", 130.0), ("or", 12.0)]),
        ],
        &[
            (0.0, &[("See", 20.0), ("http;//example.com/", 160.0)]),
            (0.0, &[("reset?code=482139", 130.0), ("or", 12.0)]),
        ],
    ];
    for lines in cases {
        let r = paragraph(lines);
        for at in [r.lines[0].words.len() - 1, r.lines[0].words.len()] {
            let line = usize::from(at == r.lines[0].words.len());
            let word = if line == 0 { at } else { 0 };
            let text = crate::all_text(&r, &[r.lines[line].words[word].rect]);
            let shown = ["smith", "jones", "example.com", "482139"];
            assert!(!shown.iter().any(|s| text.contains(s)), "{text:?}");
        }
    }
    let r = paragraph(&[
        (0.0, &[("a", 10.0), ("well-", 150.0)]),
        (
            0.0,
            &[("known", 60.0), ("HTTP-Server", 80.0), ("https,", 40.0)],
        ),
    ]);
    let over = |line: usize, word: usize| {
        let text = crate::all_text(&r, &[r.lines[line].words[word].rect]);
        text.replace("\r\n", " ")
    };
    assert_eq!(over(0, 1), "a [REDACTED] known HTTP-Server https,");
    assert_eq!(over(1, 0), "a well- [REDACTED] HTTP-Server https,");
    assert_eq!(over(1, 1), "a well- known [REDACTED] https,");
    assert_eq!(over(1, 2), "a well- known HTTP-Server [REDACTED]");
}

/// An address goes on over a line's end into what only looks like a link's beginning, and
/// takes the piece before one with it.
#[test]
fn a_part_of_an_address_that_begins_with_http_is_hidden_with_it() {
    for next in [
        "http_redirect=1&token=SECRET",
        "https_only=true&code=SECRET",
        "http/callback?secret=SECRET",
        "https.verify?key=SECRET",
        "https:/[SECRET.example",
    ] {
        let r = paragraph(&[
            (
                0.0,
                &[("See", 20.0), ("https://example.com/auth?next=", 190.0)],
            ),
            (0.0, &[(next, 180.0), ("now", 20.0)]),
        ]);
        let text = crate::all_text(&r, &[r.lines[0].words[1].rect]);
        assert!(!text.contains("SECRET"), "{text:?}");
        let text = crate::all_text(&r, &[r.lines[1].words[0].rect]);
        assert!(!text.contains("example"), "{text:?}");
    }
    let r = spaced(&[("anna", 40.0, 5.0), ("http_user@example.com", 150.0, 20.0)]);
    assert_eq!(copied(&r, 0), "[REDACTED]");
    assert_eq!(copied(&r, 1), "[REDACTED]");
}

/// A misread address further on in the next line takes nothing away from what is hidden
/// without it, here by looking like a second email address.
#[test]
fn a_misread_address_only_adds_to_what_is_hidden() {
    let mut r = paragraph(&[
        (0.0, &[("Write", 40.0), ("anna@example.com", 260.0)]),
        (
            0.0,
            &[
                ("&token=SECRET", 100.0),
                ("https;//example.org", 120.0),
                ("bo@example.net", 90.0),
            ],
        ),
    ]);
    r.lines[1].words[2].rect.left += 3.0;
    let text = crate::all_text(&r, &[r.lines[0].words[1].rect]);
    assert!(!text.contains("SECRET"), "{text:?}");
    let text = crate::all_text(&r, &[r.lines[1].words[0].rect]);
    assert!(!text.contains("anna"), "{text:?}");
}

#[test]
fn covering_any_piece_hides_the_address_without_crossing_columns() {
    let check = |r: &Recognised, covered: &[(usize, usize)], expected: &str| {
        for &(line, word) in covered {
            let w = &r.lines[line].words[word];
            assert_eq!(
                crate::all_text(r, &[w.rect]),
                expected,
                "{} at {line},{word}",
                w.text
            );
        }
    };
    let mut r = paragraph(&[
        (0.0, &[]),
        (149.0, &[("part-two", 70.0)]),
        (0.0, &[("code=part-one-", 145.0)]),
        (0.0, &[("Done", 40.0)]),
    ]);
    r.lines[0] = spaced(&[
        ("https:Vhost.test", 110.0, 7.0),
        ("go/", 25.0, 7.0),
        ("example.test/r?", 100.0, 0.0),
    ])
    .lines
    .remove(0);
    let left = &mut r.lines[2].words[0].rect;
    left.top = 21.0;
    left.bottom = 33.0;

    check(
        &r,
        &[(0, 2), (1, 0), (2, 0)],
        "[REDACTED]\r\n[REDACTED]\r\n[REDACTED]\r\nDone",
    );
    let mut r = paragraph(&[
        (0.0, &[("Owner", 84.0)]),
        (96.0, &[("https://example.test/download?", 200.0)]),
        (0.0, &[("Alice", 50.0)]),
        (96.0, &[("code=1234", 90.0)]),
    ]);
    for (i, line) in r.lines.iter_mut().enumerate() {
        let rect = &mut line.words[0].rect;
        rect.top = (i / 2) as f32 * 20.0;
        rect.bottom = rect.top + 12.0;
    }

    check(
        &r,
        &[(1, 0), (3, 0)],
        "Owner\r\n[REDACTED]\r\nAlice\r\n[REDACTED]",
    );
    let mut r = paragraph(&[
        (0.0, &[("www.example.test/orders/", 210.0)]),
        (0.0, &[("2026/december/482139/d", 205.0)]),
        (0.0, &[("etails", 30.0)]),
        (224.0, &[("Alice", 50.0)]),
    ]);
    let beside = &mut r.lines[3].words[0].rect;
    beside.top = 8.0;
    beside.bottom = 20.0;

    check(
        &r,
        &[(0, 0), (1, 0), (2, 0)],
        "[REDACTED]\r\n[REDACTED]\r\n[REDACTED]\r\nAlice",
    );
    let mut r = paragraph(&[
        (0.0, &[("See", 30.0), ("example.", 40.0), ("co", 20.0)]),
        (0.0, &[("m/share/48213", 100.0)]),
        (14.0, &[("to", 16.0), ("continue", 58.0)]),
        (0.0, &[("9", 8.0)]),
    ]);
    let digit = &mut r.lines[3].words[0].rect;
    digit.top = 41.0;
    digit.bottom = 53.0;

    let pieces = [(0, 1), (0, 2), (1, 0), (3, 0)];
    check(
        &r,
        &pieces,
        "See [REDACTED]\r\n[REDACTED]\r\nto continue\r\n[REDACTED]",
    );
    let digit = crate::WordIndex { line: 3, word: 0 };
    for (line, word) in pieces {
        let over = [r.lines[line].words[word].rect];
        assert_eq!(
            crate::text_of(&r, (digit, digit), &over),
            "[REDACTED]",
            "digit from {line},{word}"
        );
    }
}

#[test]
fn damaged_prefix_or_split_host_keeps_the_path_hidden() {
    let check = |r: &Recognised, first: usize, expected: &str| {
        for (line, word) in [(0, first), (1, 0)] {
            let w = &r.lines[line].words[word];
            assert_eq!(crate::all_text(r, &[w.rect]), expected, "{}", w.text);
        }
    };
    for (start, end) in [
        ("exam", "ple.test/share/1234"),
        ("example.te", "st/share/1234"),
        ("htt", "ps://example.test/share"),
    ] {
        let r = paragraph(&[
            (0.0, &[("See", 30.0), (start, 65.0)]),
            (0.0, &[(end, 100.0)]),
        ]);

        check(&r, 1, "See [REDACTED]\r\n[REDACTED]");
    }
    let r = paragraph(&[
        (0.0, &[("Please", 38.0), ("open", 28.0)]),
        (0.0, &[("example.test/share", 144.0)]),
    ]);
    let over = r.lines[1].words[0].rect;
    assert_eq!(crate::all_text(&r, &[over]), "Please open\r\n[REDACTED]");
    for (start, end, left) in [
        ("https:/'example.test/account?", "code=482139", 78.0),
        ("https_/]example.test/reset-", "file-482139", 30.0),
    ] {
        let r = paragraph(&[
            (30.0, &[(start, 210.0)]),
            (left, &[(end, 81.0)]),
            (30.0, &[("Done", 40.0)]),
        ]);

        check(&r, 0, "[REDACTED]\r\n[REDACTED]\r\nDone");
    }
    let r = paragraph(&[(0.0, &[("Order?", 70.0)]), (0.0, &[("id=7234", 90.0)])]);
    let over = [r.lines[0].words[0].rect];
    assert_eq!(crate::all_text(&r, &over), "[REDACTED]\r\nid=7234");
}

#[test]
fn a_host_cut_in_its_last_label_can_end_on_a_short_line() {
    for (start, end, hidden) in [
        ("example.t", "est/path", true),
        ("report.pdf", "notes/date", false),
        ("End.", "notes/date", false),
        ("Open", "example.test/path", false),
    ] {
        let r = paragraph(&[(0.0, &[(start, 136.0)]), (0.0, &[(end, 95.0)])]);
        for i in 0..2 {
            let over = [r.lines[i].words[0].rect];
            let other = crate::WordIndex {
                line: 1 - i,
                word: 0,
            };
            assert_eq!(
                crate::text_of(&r, (other, other), &over) == "[REDACTED]",
                hidden,
                "{start}, {end}"
            );
        }
    }
}

#[test]
fn split_addresses_hide_all_lines_for_each_covered_word() {
    let check = |r: Recognised| {
        let expected = vec!["[REDACTED]"; r.lines.len()].join("\r\n");
        for w in r.lines.iter().flat_map(|l| &l.words) {
            assert_eq!(
                crate::all_text(&r, &[w.rect]),
                expected,
                "{} in {:?}",
                w.text,
                r.lines[0].words[0].text
            );
        }
    };
    for pieces in [
        &[("anna.", 40.0), ("smith-", 45.0)][..],
        &[("anna_smith", 90.0)],
    ] {
        let r = paragraph(&[(0.0, pieces), (0.0, &[("jones@example.test", 125.0)])]);

        check(r);
    }
    let mut r = paragraph(&[(0.0, &[]), (0.0, &[("abc12/join", 85.0)])]);
    r.lines[0] = spaced(&[
        ("https", 38.0, 3.0),
        (":", 3.0, 5.0),
        ("/", 4.0, 3.0),
        ("/", 4.0, 3.0),
        ("example.test/invite/9", 120.0, 0.0),
    ])
    .lines
    .remove(0);

    check(r);
    let note = spaced(&[("Note:", 40.0, 5.0), ("/tmp", 60.0, 0.0)]);
    assert_eq!(copied(&note, 1), "Note: [REDACTED]");
    for prefix in [
        "https_;/]cdn.example.org/services/",
        "HTTPS/_/_cdn.example.org/services/",
        "www_:_example.org/orders/",
    ] {
        let r = paragraph(&[(0.0, &[(prefix, 270.0)]), (0.0, &[("details", 48.0)])]);

        check(r);
    }
    for word in ["http/user.id/profile", "http/1.1/home", "www_:_notes/today"] {
        let r = paragraph(&[(0.0, &[(word, 210.0)]), (0.0, &[("details", 48.0)])]);
        assert_eq!(copied(&r, 0), "[REDACTED]\r\ndetails", "{word}");
    }
    let r = paragraph(&[
        (0.0, &[("https://example.test/confirm?", 232.0)]),
        (
            0.0,
            &[
                ("code=482139", 88.0),
                ("ABC", 24.0),
                ("DEF", 24.0),
                ("XYZ", 24.0),
                ("&id=333", 56.0),
            ],
        ),
    ]);

    check(r);
    let r = paragraph(&[
        (0.0, &[("https://example.test/confirm?code=", 272.0)]),
        (0.0, &[("1234567", 56.0)]),
        (0.0, &[("89ABC", 40.0)]),
    ]);

    check(r);
    let mut r = paragraph(&[
        (0.0, &[("https://example.test/reset-", 220.0)]),
        (0.0, &[("password?", 66.0)]),
        (0.0, &[("user\u{2014}anna.", 54.0), ("907&next=home", 72.0)]),
    ]);
    let right = &mut r.lines[2].words[1].rect;
    right.left += 72.0;
    right.right += 72.0;

    check(r);
}

#[test]
fn covering_one_word_leaves_prose_numbers_and_independent_addresses_copyable() {
    let check = |r: &Recognised, line: usize, word: usize| {
        let over = r.lines[line].words[word].rect;
        let mut lines: Vec<Vec<_>> = r
            .lines
            .iter()
            .map(|l| l.words.iter().map(|w| w.text.as_str()).collect())
            .collect();
        lines[line][word] = "[REDACTED]";
        let want: Vec<_> = lines.iter().map(|l| l.join(" ")).collect();
        assert_eq!(
            crate::all_text(r, &[over]),
            want.join("\r\n"),
            "{line},{word}: {}",
            r.lines[line].words[word].text
        );
    };
    for (first, last) in [
        ("End.", "alice@example.test"),
        ("Alice", "alice@example.test"),
        ("h", "example.test/orders"),
        ("...", "example.test/orders"),
        ("work-in-progress", "https://example.test"),
        ("well-known", "alice@example.test"),
        ("report.pdf", "alice@example.test"),
        ("10.80", "alice@example.test"),
        ("v1.2.3", "alice@example.test"),
        ("https://first.test?", "https://second.test?key=value"),
    ] {
        let r = paragraph(&[(0.0, &[(first, 110.0)]), (0.0, &[(last, 110.0)])]);

        check(&r, 0, 0);
    }
    let link = ("https://example.com/", 150.0);
    let long: &[_] = &[("Then", 30.0), ("call", 25.0), ("me", 200.0)];
    let account = &[("account", 60.)][..];
    let cases: [(usize, &[Placed<'_>]); 6] = [
        (0, &[(0., &[link]), (0., long)]),
        (1, &[(0., long), (0., &[link]), (0., &[("Bye", 20.)])]),
        (0, &[(0., &[link]), (0., &[("https://example.org/", 148.)])]),
        (
            0,
            &[
                (0., &[("anna@example.com", 130.)]),
                (0., &[("bo@example.org", 110.)]),
            ],
        ),
        (0, &[(0., &[link]), (300., account)]),
        (0, &[(0., &[link]), (0., &[]), (0., &[]), (0., account)]),
    ];
    for (line, lines) in cases {
        check(&paragraph(lines), line, 0);
    }
    for word in [
        "HTTP/1.1",
        "HTTP/2",
        "http(s)",
        "HTTP's",
        "http_proxy",
        "http.server",
        "http::StatusCode",
        "http:80",
        "http,https",
        "http+tls",
        "\"http\":80",
        "HTTP:",
    ] {
        let r = paragraph(&[
            (0.0, &[("Enable", 60.0), (word, 80.0)]),
            (0.0, &[("requests", 70.0), ("today", 50.0)]),
        ]);

        for (line, word) in [(0, 0), (0, 1), (1, 0)] {
            check(&r, line, word);
        }
    }
    let words = [
        "Pay",
        "1.50/2",
        "by",
        "12.05.",
        "and/or",
        "well-known",
        "end.",
    ];
    let r = spaced(&words.map(|w| (w, 40.0, 5.0)));
    for at in 0..words.len() {
        check(&r, 0, at);
    }
}

#[test]
fn a_gap_in_a_damaged_query_hides_its_tail_but_keeps_unrelated_numbers() {
    let separate = |r: &mut Recognised, line: usize| {
        let tail = &mut r.lines[line].words[1].rect;
        tail.left += 80.;
        tail.right += 80.;
    };
    let mut r = paragraph(&[
        (0.0, &[("https://example.test/reset-", 220.0)]),
        (0.0, &[("password?", 66.0)]),
        (0.0, &[("user=an", 44.0), ("&next=home", 66.0)]),
        (0.0, &[("Done", 40.0)]),
    ]);

    separate(&mut r, 2);
    for i in 0..3 {
        let mask = r.lines[i].words[0].rect;
        assert_eq!(
            crate::all_text(&r, &[mask]),
            "[REDACTED]\r\n[REDACTED]\r\n[REDACTED]\r\nDone",
            "query row {i}"
        );
    }
    for other in ["total=246", "2026", "tax 7%"] {
        let mut r = paragraph(&[
            (0.0, &[("https://example.test/download/", 280.0)]),
            (0.0, &[("build/file", 82.0), (other, 70.0)]),
        ]);

        separate(&mut r, 1);
        assert_eq!(
            copied(&r, 0),
            format!("[REDACTED]\r\n[REDACTED] {other}"),
            "{other}"
        );
    }
}

#[test]
fn a_cover_on_either_side_of_a_wrap_protects_the_query_in_both_copy_modes() {
    let mut r = paragraph(&[
        (0.0, &[("https://example.test/confirm?code=", 272.0)]),
        (
            0.0,
            &[
                ("abc-12345", 72.0),
                ("for", 24.0),
                ("the", 24.0),
                ("log", 24.0),
            ],
        ),
    ]);
    for (i, w) in r.lines[1].words.iter_mut().enumerate() {
        w.rect.left += i as f32 * 2.0;
        w.rect.right += i as f32 * 2.0;
    }
    for word in r.lines.iter().flat_map(|l| &l.words).take(3) {
        let cover = word.rect.grow(2.0);
        assert_eq!(
            crate::all_text(&r, &[cover]),
            "[REDACTED]\r\n[REDACTED] the log"
        );
        for (line, word) in [(0, 0), (1, 0), (1, 1)] {
            let at = crate::WordIndex { line, word };
            assert_eq!(crate::text_of(&r, (at, at), &[cover]), "[REDACTED]");
        }
    }
}

fn wrapped_lines(rows: &[Vec<String>], tail: &str, height: f32, gap: f32) -> Vec<Line> {
    let mut lines = Vec::new();
    for (i, row) in rows.iter().enumerate() {
        let mut words = row.clone();
        if i + 1 == rows.len() {
            words.extend(tail.split_whitespace().map(str::to_owned));
        }
        let mut left = 0.0;
        let top = i as f32 * (height + 8.0);
        let mut line = Line::default();
        for text in words {
            let right = left + text.len() as f32 * 8.0;
            let rect = RectF {
                left,
                top,
                right,
                bottom: top + height,
            };
            line.words.push(Word {
                text,
                rect,
                height: None,
            });
            left = right + gap;
        }
        lines.push(line);
    }
    lines
}

#[test]
fn wrapped_addresses_never_reveal_a_box_hidden_in_090() {
    // Each boundary can stay inside a box, split the box or start a new row.
    // Cover every box, including each word that looks like prose after a wrap.
    let mut totals = (0, 0, 0);
    for pieces in [
        [
            "https://example.test/",
            "confirm?",
            "code=",
            "abc-12345",
            "XYZ",
        ],
        ["https:/[example.org/", "report=", "new-", "user-", "482139"],
        ["https", ":", "//example.test/", "?code=", "abc-12345"],
        ["www.example.test/", "orders/", "123", "item-", "42"],
        ["anna.", "smith-", "x@", "example.", "test"],
    ] {
        for mut layout in 0..3_usize.pow(4) {
            let mut rows = vec![vec![pieces[0].to_owned()]];
            for piece in pieces.iter().skip(1) {
                match layout % 3 {
                    0 => rows.last_mut().unwrap().last_mut().unwrap().push_str(piece),
                    1 => rows.last_mut().unwrap().push((*piece).into()),
                    _ => rows.push(vec![(*piece).into()]),
                }
                layout /= 3;
            }
            if !(2..=3).contains(&rows.len()) {
                continue;
            }
            for (height, gap) in [
                (12.0, 7.0),
                (16.0, 3.0),
                (20.0, 10.0),
                (10.0, 11.0),
                (18.0, 8.0),
            ] {
                for tail in [
                    "",
                    "for the log",
                    "in the log",
                    "to a friend",
                    "ABC then continue",
                ] {
                    let lines = wrapped_lines(&rows, tail, height, gap);
                    for word in lines.iter().flat_map(|l| &l.words) {
                        let cover = [word.rect];
                        let old =
                            hidden_with(&lines, &cover, &[Reading::Literal, Reading::Misread]);
                        totals.0 += 1;
                        totals.1 += old.iter().flatten().count();
                        totals.2 += old.iter().flatten().filter(|h| **h).count();
                        let new = hidden_words(&lines, &cover);
                        assert!(
                            old.iter()
                                .flatten()
                                .zip(new.iter().flatten())
                                .all(|(&a, &b)| !a || b),
                            "{rows:?} {height}/{gap} {tail} cover {word:?}: {old:?} -> {new:?}"
                        );
                    }
                }
            }
        }
    }
    // Recorded directly with 597ab3e4: covers, word decisions and hidden words.
    // Guard against accidentally changing both sides of the comparison together.
    assert_eq!(totals, (42_800, 276_700, 108_802));
}

#[test]
fn a_split_code_before_prose_stays_with_its_link() {
    for (prefix, code, suffix, then, rest) in [
        (
            "https://example.test/confirm?",
            "code=482139",
            "ABC",
            "then",
            "continue",
        ),
        (
            "https://example.test/confirm?code=",
            "abc-12345",
            "SECRET",
            "for",
            "Alice",
        ),
        (
            "https://example.test/confirm?",
            "code=482139",
            "abc",
            "then",
            "continue",
        ),
    ] {
        let tail = [code, suffix, then, rest].map(|t| (t, t.len() as f32 * 8.0));
        let mut r = paragraph(&[(0.0, &[(prefix, prefix.len() as f32 * 8.0)]), (0.0, &tail)]);
        for (i, w) in r.lines[1].words.iter_mut().enumerate() {
            w.rect.left += i as f32 * 2.0;
            w.rect.right += i as f32 * 2.0;
        }
        for word in r.lines.iter().flat_map(|l| &l.words).take(3) {
            let cover = word.rect.grow(2.0);
            assert_eq!(
                crate::all_text(&r, &[cover]),
                format!("[REDACTED]\r\n[REDACTED] {then} {rest}"),
                "{prefix} {suffix}: {}",
                word.text
            );
        }
    }
}

#[test]
fn text_after_the_last_part_of_a_damaged_link_stays_copyable() {
    let mut r = paragraph(&[
        (0.0, &[("https:/[example.org/report=", 270.0)]),
        (
            0.0,
            &[
                ("new-user-482139", 112.0),
                ("for", 24.0),
                ("the", 24.0),
                ("log", 24.0),
            ],
        ),
    ]);
    for (i, w) in r.lines[1].words.iter_mut().enumerate() {
        w.rect.left += i as f32 * 4.0;
        w.rect.right += i as f32 * 4.0;
    }
    let cover = r.lines[0].words[0].rect;
    // At this gap 0.9.0 included "for" in the possible code. The other
    // words remain copyable, and a distinct gap keeps the whole phrase.
    let mut separate = r.clone();
    for word in &mut separate.lines[1].words[1..] {
        word.rect.left += 4.0;
        word.rect.right += 4.0;
    }
    assert_eq!(
        crate::all_text(&separate, &[cover]),
        "[REDACTED]\r\n[REDACTED] for the log"
    );
    assert_eq!(
        crate::all_text(&r, &[cover]),
        "[REDACTED]\r\n[REDACTED] the log"
    );
    r.lines[1].words[1].text = "part=2".into();
    assert!(!crate::all_text(&r, &[cover]).contains("part=2"));

    // The last word of the address may itself be in three pieces.
    for (i, t) in ["con", "ti", "nue"].into_iter().enumerate() {
        let w = &mut r.lines[1].words[1 + i];
        w.text = t.into();
        w.rect.left -= i as f32 * 8.0;
        w.rect.right -= i as f32 * 8.0;
    }
    assert_eq!(crate::all_text(&r, &[cover]), "[REDACTED]\r\n[REDACTED]");
}

/// A link standing behind larger text on the same visual line (which OCR splits into
/// two lines) is followed into the wrapped line below, both left-aligned and centred,
/// while a distant column on the left is not joined.
#[test]
fn a_link_behind_larger_text_is_followed_into_the_next_line() {
    let word = |text: &str, left: f32, top: f32, right: f32, bottom: f32| Word {
        text: text.to_owned(),
        rect: RectF {
            left,
            top,
            right,
            bottom,
        },
        height: None,
    };
    // Left-aligned: large word on the left, normal link beside it, continuation under the
    // large word's left edge.
    let left_aligned = Recognised {
        lines: vec![
            Line {
                words: vec![word("Notice", 20.0, 10.0, 180.0, 42.0)],
            },
            Line {
                words: vec![word(
                    "https://portal.example.com/reset?",
                    192.0,
                    24.0,
                    460.0,
                    38.0,
                )],
            },
            Line {
                words: vec![
                    word(
                        "user=anna_smith&code=48213907&next=home",
                        20.0,
                        46.0,
                        360.0,
                        60.0,
                    ),
                    word("or", 368.0, 46.0, 384.0, 60.0),
                    word("call", 392.0, 46.0, 420.0, 60.0),
                    word("me.", 428.0, 46.0, 452.0, 60.0),
                ],
            },
        ],
    };
    for over in [
        left_aligned.lines[1].words[0].rect,
        left_aligned.lines[2].words[0].rect,
    ] {
        let text = crate::all_text(&left_aligned, &[over]);
        assert!(!text.contains("portal.example.com"), "{text:?}");
        assert!(!text.contains("anna_smith"), "{text:?}");
        assert!(!text.contains("48213907"), "{text:?}");
        assert!(text.contains("Notice"), "{text:?}");
        assert!(text.contains("call me."), "{text:?}");
    }

    // Centred, with generous line height: large word + link span 100..520 (centre 310),
    // continuation spans 160..460 (centre 310).
    let centred = Recognised {
        lines: vec![
            Line {
                words: vec![word("Reset", 100.0, 10.0, 210.0, 50.0)],
            },
            Line {
                words: vec![word(
                    "https://portal.example.com/reset?",
                    222.0,
                    23.0,
                    520.0,
                    37.0,
                )],
            },
            Line {
                words: vec![word(
                    "user=anna_smith&code=48213907&next=home",
                    160.0,
                    58.0,
                    460.0,
                    72.0,
                )],
            },
        ],
    };
    for over in [
        centred.lines[1].words[0].rect,
        centred.lines[2].words[0].rect,
    ] {
        let text = crate::all_text(&centred, &[over]);
        assert!(!text.contains("portal.example.com"), "{text:?}");
        assert!(!text.contains("48213907"), "{text:?}");
        assert!(text.contains("Reset"), "{text:?}");
    }

    // Separate column far to the left: must not be joined into the right column's link.
    let two_columns = Recognised {
        lines: vec![
            Line {
                words: vec![word("Sidebar", 20.0, 10.0, 100.0, 40.0)],
            },
            Line {
                words: vec![word("https://example.com/", 300.0, 22.0, 560.0, 36.0)],
            },
            Line {
                words: vec![word("account", 20.0, 46.0, 220.0, 60.0)],
            },
        ],
    };
    let text = crate::all_text(&two_columns, &[two_columns.lines[1].words[0].rect]);
    assert!(text.contains("Sidebar"), "{text:?}");
    assert!(text.contains("account"), "{text:?}");
}
