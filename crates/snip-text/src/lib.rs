//! Recognised text and what is done with it: joining, selection, sensitive text (email
//! addresses and phone numbers), redaction wording, and QR code kinds and labels. Pure: no
//! Windows calls.

#![forbid(unsafe_code)]

mod join;
mod model;
mod qr_kind;
mod redact;
mod select;
mod sensitive;

pub use join::{all_text, without_line_breaks};
pub use model::{Line, Recognised, Word};
pub use qr_kind::{
    QR_TEXT_COPIED, QrButtons, QrKind, QrTarget, is_hidden_char, one_line, qr_buttons, qr_kind,
    qr_label, qr_target,
};
pub use redact::{
    ALL_REDACTIONS_REMOVED, NO_TEXT, NO_TEXT_OR_QR, NOTHING_TO_REDACT, NOTHING_TO_REMOVE,
    REDACT_WARNING, SELECTION_REDACTED, SELECTION_UNREDACTED, is_quick_redact_summary,
    quick_redact_summary,
};
pub use select::{WordIndex, in_range, line_rects, select_all, select_range, text_of, word_at};
pub use sensitive::{Found, Sensitive, find_sensitive};

#[cfg(test)]
pub(crate) mod test_util {
    use crate::{Line, Word};
    use snip_geometry::RectF;

    /// A line of `words` left to right, each 10 px wide with 2 px gaps, at y 0..10 moved
    /// down by `y`.
    pub fn line_at(words: &[&str], y: f32) -> Line {
        Line {
            words: words
                .iter()
                .enumerate()
                .map(|(i, t)| {
                    let left = i as f32 * 12.0;
                    Word {
                        text: (*t).to_string(),
                        height: None,
                        rect: RectF {
                            left,
                            top: y,
                            right: left + 10.0,
                            bottom: y + 10.0,
                        },
                    }
                })
                .collect(),
        }
    }

    /// `line_at(words, 0.0)`.
    pub fn line(words: &[&str]) -> Line {
        line_at(words, 0.0)
    }
}
