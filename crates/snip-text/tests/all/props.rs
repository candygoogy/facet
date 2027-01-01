//! Property tests: nothing panics on arbitrary Unicode, and every match lies on its line.

use proptest::prelude::*;
use snip_geometry::{PointF, RectF};
use snip_text::{
    Line, Recognised, Sensitive, Word, all_text, find_sensitive, is_hidden_char, one_line, qr_kind,
    qr_target, select_range, text_of,
};

/// Word texts: any Unicode, or pieces that look like addresses and numbers.
fn word_text() -> impl Strategy<Value = String> {
    prop_oneof![
        any::<String>(),
        "[a-z.]{1,6}@?[a-z]{0,6}\\.?[a-z]{0,3}",
        "\\+?[0-9() .\\-/:]{1,16}",
        Just("@".to_string()),
    ]
}

/// Up to 6 lines of up to 8 words, each line 20 px high with a 10 px gap below, words
/// placed left to right at random widths.
fn recognised() -> impl Strategy<Value = Recognised> {
    prop::collection::vec(
        prop::collection::vec((word_text(), 1.0f32..40.0, 0.0f32..8.0), 0..8),
        0..6,
    )
    .prop_map(|lines| Recognised {
        lines: lines
            .into_iter()
            .enumerate()
            .map(|(i, words)| {
                let top = i as f32 * 30.0;
                let mut x = 0.0;
                Line {
                    words: words
                        .into_iter()
                        .map(|(text, w, gap)| {
                            let rect = RectF {
                                left: x,
                                top,
                                right: x + w,
                                bottom: top + 20.0,
                            };
                            x += w + gap;
                            Word {
                                text,
                                rect,
                                height: None,
                            }
                        })
                        .collect(),
                }
            })
            .collect(),
    })
}

fn point() -> impl Strategy<Value = PointF> {
    (-100.0f32..400.0, -100.0f32..300.0).prop_map(|(x, y)| PointF { x, y })
}

fn rect() -> impl Strategy<Value = RectF> {
    (point(), 0.0f32..200.0, 0.0f32..100.0).prop_map(|(p, w, h)| RectF {
        left: p.x,
        top: p.y,
        right: p.x + w,
        bottom: p.y + h,
    })
}

fn inside(inner: &RectF, outer: &RectF) -> bool {
    inner.left >= outer.left
        && inner.top >= outer.top
        && inner.right <= outer.right
        && inner.bottom <= outer.bottom
}

fn line_union(l: &Line) -> Option<RectF> {
    l.words.iter().map(|w| w.rect).reduce(|a, b| RectF {
        left: a.left.min(b.left),
        top: a.top.min(b.top),
        right: a.right.max(b.right),
        bottom: a.bottom.max(b.bottom),
    })
}

proptest! {
    #[test]
    fn every_found_lies_on_one_line(r in recognised()) {
        let unions: Vec<RectF> = r.lines.iter().filter_map(line_union).collect();
        for f in find_sensitive(&r, &[Sensitive::Email, Sensitive::Phone]) {
            prop_assert!(unions.iter().any(|u| inside(&f.rect, u)), "{f:?} off every line");
        }
    }

    #[test]
    fn joining_and_selecting_never_panic(
        r in recognised(),
        from in point(),
        to in point(),
        redacted in prop::collection::vec(rect(), 0..3),
    ) {
        let _ = all_text(&r, &redacted);
        match select_range(&r, from, to) {
            None => prop_assert!(r.is_empty()),
            Some((a, b)) => {
                prop_assert!(a <= b);
                let _ = text_of(&r, (a, b), &redacted);
            }
        }
    }

    #[test]
    fn qr_functions_never_panic(text in any::<String>()) {
        let target = qr_target(&text);
        prop_assert_eq!(qr_kind(&text), target.kind);
        prop_assert!(!target.label.chars().any(|c| c.is_control() || is_hidden_char(c)));
        if let Some(open) = &target.open {
            prop_assert!(open.is_ascii());
            const REFUSED: &str = "\"<>^|`{}\\";
            let plain = !open.chars().any(|c| c.is_ascii_whitespace() || c.is_ascii_control() || REFUSED.contains(c));
            prop_assert!(plain, "{:?}", open);
        }
        let label = one_line(&text, 60);
        prop_assert!(label.chars().count() <= 60);
        prop_assert!(!label.chars().any(char::is_control));
        // Matches the simple two-pass reference on arbitrary Unicode.
        let mut ref_line = String::new();
        let mut space = false;
        for c in text.chars() {
            if c.is_whitespace() {
                space = !ref_line.is_empty();
            } else if !c.is_control() && !is_hidden_char(c) {
                if space {
                    ref_line.push(' ');
                    space = false;
                }
                ref_line.push(c);
            }
        }
        let expected = if ref_line.chars().count() <= 60 {
            ref_line
        } else {
            let mut cut: String = ref_line.chars().take(59).collect();
            cut.truncate(cut.trim_end().len());
            cut.push('…');
            cut
        };
        prop_assert_eq!(label, expected);
    }
}
