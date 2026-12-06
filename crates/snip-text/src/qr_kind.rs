//! What a QR code carries, and the label and buttons its chip shows.

/// What a QR code's text is, which decides its buttons.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum QrKind {
    /// An `http://` or `https://` address with a host.
    Link,
    /// A `mailto:` address.
    Email,
    /// A `tel:` number.
    Phone,
    /// Anything else, copy-only.
    Text,
}

/// The longest label, in characters, "…" included.
const LABEL_MAX: usize = 60;

/// `text` after `scheme` (matched in any case) when it starts with it.
fn after_scheme<'a>(text: &'a str, scheme: &str) -> Option<&'a str> {
    let head = text.get(..scheme.len())?;
    if head.eq_ignore_ascii_case(scheme) {
        text.get(scheme.len()..)
    } else {
        None
    }
}

/// The address of a `mailto:` text: up to its first `?`.
fn mail_address(rest: &str) -> &str {
    rest.split('?').next().unwrap_or_default()
}

/// The kind of a QR code's `text`. Schemes match in any case, and only at the very start.
///
/// - Link: `http://` or `https://`, then a host; the whole text holds no whitespace or
///   control character (a Link is what Open hands to Windows).
/// - Email: `mailto:`, then an address with something on both sides of one `@` and no
///   whitespace or control character.
/// - Phone: `tel:` with at least 3 digits after it and no control character.
/// - Text: everything else.
pub fn qr_kind(text: &str) -> QrKind {
    let clean = |s: &str| !s.chars().any(|c| c.is_whitespace() || c.is_control());
    if let Some(rest) = after_scheme(text, "https://").or_else(|| after_scheme(text, "http://")) {
        let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
        if !host.is_empty() && clean(text) {
            return QrKind::Link;
        }
    } else if let Some(rest) = after_scheme(text, "mailto:") {
        let address = mail_address(rest);
        let mut parts = address.split('@');
        let ok = matches!(
            (parts.next(), parts.next(), parts.next()),
            (Some(local), Some(domain), None) if !local.is_empty() && !domain.is_empty()
        );
        if ok && clean(text) {
            return QrKind::Email;
        }
    } else if let Some(rest) = after_scheme(text, "tel:") {
        let digits = rest.chars().filter(char::is_ascii_digit).count();
        if digits >= 3 && !rest.chars().any(char::is_control) {
            return QrKind::Phone;
        }
    }
    QrKind::Text
}

/// What the chip's copy button puts on the clipboard: for Email the address without its
/// scheme and without `?` headers, for Phone the number without its scheme, for Link and
/// Text the text as it is.
pub fn qr_copy_text(text: &str, kind: QrKind) -> String {
    let stripped = match kind {
        QrKind::Email => after_scheme(text, "mailto:").map(mail_address),
        QrKind::Phone => after_scheme(text, "tel:"),
        QrKind::Link | QrKind::Text => None,
    };
    stripped.unwrap_or(text).to_string()
}

/// The chip's label: one line of at most 60 characters, ending in "…" when cut. Each run of
/// whitespace (line breaks and tabs included) becomes one space, other control characters
/// are removed, and the ends are trimmed.
pub fn qr_label(text: &str) -> String {
    let mut line = String::with_capacity(text.len().min(4 * LABEL_MAX));
    let mut chars = 0usize;
    let mut cut_len = 0usize;
    let mut space = false;
    let mut overflow = false;
    for c in text.chars() {
        if c.is_whitespace() {
            space = !line.is_empty();
        } else if !c.is_control() {
            if space {
                if chars == LABEL_MAX {
                    overflow = true;
                    break;
                }
                line.push(' ');
                chars += 1;
                if chars == LABEL_MAX - 1 {
                    cut_len = line.len();
                }
                space = false;
            }
            if chars == LABEL_MAX {
                overflow = true;
                break;
            }
            line.push(c);
            chars += 1;
            if chars == LABEL_MAX - 1 {
                cut_len = line.len();
            }
        }
    }
    if !overflow {
        return line;
    }
    line.truncate(cut_len);
    line.truncate(line.trim_end().len());
    line.push('…');
    line
}

/// The labels of a QR chip's buttons.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QrButtons {
    /// The button that hands the address to Windows; `None` for copy-only text.
    pub primary: Option<&'static str>,
    /// The copy button.
    pub copy: &'static str,
}

/// The buttons for a QR code of `kind`.
pub fn qr_buttons(kind: QrKind) -> QrButtons {
    let (primary, copy) = match kind {
        QrKind::Link => (Some("Open link"), "Copy link"),
        QrKind::Email => (Some("Send email"), "Copy email"),
        QrKind::Phone => (Some("Call phone number"), "Copy phone number"),
        QrKind::Text => (None, "Copy text"),
    };
    QrButtons { primary, copy }
}

/// What the chip says after Copy text.
pub const QR_TEXT_COPIED: &str = "Text copied";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qr_kinds() {
        assert_eq!(qr_kind("https://example.com/path?q=1"), QrKind::Link);
        assert_eq!(qr_kind("http://example.com"), QrKind::Link);
        assert_eq!(qr_kind("HTTPS://EXAMPLE.COM"), QrKind::Link);
        assert_eq!(qr_kind("mailto:anna@example.com"), QrKind::Email);
        assert_eq!(qr_kind("MAILTO:anna@example.com?subject=Hi"), QrKind::Email);
        assert_eq!(qr_kind("tel:+390905550142"), QrKind::Phone);
        for t in [
            "javascript:alert(1)",
            "file:///C:/x",
            "WIFI:T:WPA;S:Example;;",
            "example.com",
            "http://",
            "ms-settings:display",
            " https://example.com",
            "mailto:",
            "tel:",
            "tel:12",
            "mailto:anna",
            "https:///path",
            "https://example.com\nhttps://other.example",
            "",
        ] {
            assert_eq!(qr_kind(t), QrKind::Text, "{t:?}");
        }
    }

    #[test]
    fn copy_text_drops_the_scheme_of_addresses() {
        let link = "https://example.com/a";
        assert_eq!(qr_copy_text(link, QrKind::Link), link);
        assert_eq!(qr_copy_text("WIFI:S:x;;", QrKind::Text), "WIFI:S:x;;");
        assert_eq!(
            qr_copy_text("mailto:anna@example.com?subject=Hi", QrKind::Email),
            "anna@example.com"
        );
        assert_eq!(
            qr_copy_text("TEL:+390905550142", QrKind::Phone),
            "+390905550142"
        );
    }

    #[test]
    fn label_is_one_short_clean_line() {
        let long = "Line one\nline\ttwo \u{7}".repeat(20);
        assert!(long.chars().count() >= 200);
        let label = qr_label(&long);
        assert!(label.chars().count() <= 60, "{label}");
        assert!(!label.chars().any(char::is_control), "{label:?}");
        assert!(label.ends_with('…'), "{label}");
        assert!(label.starts_with("Line one line two"), "{label}");
        assert_eq!(qr_label("Short\r\ntext"), "Short text");
        let exactly_60 = "x".repeat(60);
        assert_eq!(qr_label(&exactly_60), exactly_60, "not cut at 60");
        // Boundary cases around 59/60/61 characters and trailing spaces.
        assert_eq!(qr_label(&format!("{}   ", "x".repeat(59))), "x".repeat(59));
        assert_eq!(
            qr_label(&format!("{} y", "x".repeat(59))),
            format!("{}…", "x".repeat(59))
        );
        assert_eq!(
            qr_label(&format!("{} y", "x".repeat(58))),
            format!("{} y", "x".repeat(58))
        );
        assert_eq!(
            qr_label(&format!("{} yz", "x".repeat(58))),
            format!("{}…", "x".repeat(58))
        );
        assert_eq!(qr_label(&"あ".repeat(61)), format!("{}…", "あ".repeat(59)));
        assert_eq!(qr_label(&format!("{}\u{7}", "x".repeat(60))), exactly_60);
    }
}
