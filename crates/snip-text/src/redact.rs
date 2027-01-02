//! Redaction wording.

/// Quick redact found nothing to cover.
pub const NOTHING_TO_REDACT: &str = "Nothing found to redact. Check the picture before you share.";
/// Remove all redactions found no boxes.
pub const NOTHING_TO_REMOVE: &str = "There was no text to quick redact";
/// Redact text covered the selected words.
pub const SELECTION_REDACTED: &str = "Selected text redacted.";
/// Redact text removed the redactions over the selected words.
pub const SELECTION_UNREDACTED: &str = "Redactions removed from selected text.";
/// Remove all redactions ran.
pub const ALL_REDACTIONS_REMOVED: &str = "All redactions removed from image.";
/// The reminder shown with redactions.
pub const REDACT_WARNING: &str = "Make sure all sensitive info has been redacted.";
/// Recognition found no text.
pub const NO_TEXT: &str = "There was no text detected.";
/// Recognition found no text and no QR code.
pub const NO_TEXT_OR_QR: &str = "There was no text or QR codes detected.";

const CHECK_REST: &str = "Check the rest before you share.";

pub fn is_quick_redact_summary(text: &str) -> bool {
    text == NOTHING_TO_REDACT || text.ends_with(CHECK_REST)
}

/// What Quick redact says after covering `emails` email addresses and `phones` phone
/// numbers; [`NOTHING_TO_REDACT`] when both are 0.
pub fn quick_redact_summary(emails: usize, phones: usize) -> String {
    let phone_part = match phones {
        0 => None,
        1 => Some("1 phone number".to_string()),
        n => Some(format!("{n} phone numbers")),
    };
    let email_part = match emails {
        0 => None,
        1 => Some("1 email".to_string()),
        n => Some(format!("{n} emails")),
    };
    match (phone_part, email_part) {
        (None, None) => NOTHING_TO_REDACT.to_string(),
        (Some(part), None) | (None, Some(part)) => format!("{part} redacted. {CHECK_REST}"),
        (Some(p), Some(e)) => format!("{p} and {e} redacted. {CHECK_REST}"),
    }
}
