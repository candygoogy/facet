//! What a QR code carries, and the label and buttons its chip shows.
//!
//! [`qr_target`] is the one place that decides what a code's chip says and what its primary
//! button may hand to Windows. Both come from the parsed address, so the chip shows what
//! opens: a link's whole host (in punycode when it is not plain ASCII), never a user name
//! part, a hidden character or a header the user cannot see.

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

/// What a QR code's chip shows and does, from [`qr_target`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QrTarget {
    /// The kind, which decides the buttons.
    pub kind: QrKind,
    /// The chip's label: one clean line. For a link its scheme, whole host and as much of
    /// the rest as fits; for an email the address; for a phone number the number.
    pub label: String,
    /// What the copy button puts on the clipboard.
    pub copy: String,
    /// What the primary button hands to Windows, rebuilt from the parsed address; `None`
    /// for copy-only text.
    pub open: Option<String>,
}

/// The longest label, in characters, "…" included. A link's label is longer when its host
/// alone is: the host is never cut.
const LABEL_MAX: usize = 60;

/// The longest host, in characters after punycode, that a link or an email address may
/// have: the chip shows all of it. Longer ones are copy-only.
const HOST_MAX: usize = 80;

/// The longest DNS label, in characters after punycode.
const HOST_LABEL_MAX: usize = 63;

/// The longest `tel:` text after the scheme, in characters.
const PHONE_MAX: usize = 40;

/// The most digits a phone number may have (E.164 allows 15; extensions add a few).
const PHONE_DIGITS_MAX: usize = 24;

/// The longest email address, in characters (RFC 5321).
const EMAIL_MAX: usize = 254;

/// `text` after `scheme` (matched in any case) when it starts with it.
fn after_scheme<'a>(text: &'a str, scheme: &str) -> Option<&'a str> {
    let head = text.get(..scheme.len())?;
    if head.eq_ignore_ascii_case(scheme) {
        text.get(scheme.len()..)
    } else {
        None
    }
}

/// Whether `c` is invisible or changes how the text around it is shown: format characters
/// (bidirectional marks and overrides, zero-width characters, the soft hyphen, the byte
/// order mark), other default-ignorable characters (fillers, variation selectors, tags) and
/// private-use characters, whose glyph depends on the font.
pub fn is_hidden_char(c: char) -> bool {
    matches!(
        c as u32,
        0x00AD
            | 0x034F
            | 0x0600..=0x0605
            | 0x061C
            | 0x06DD
            | 0x070F
            | 0x0890..=0x0891
            | 0x08E2
            | 0x115F..=0x1160
            | 0x17B4..=0x17B5
            | 0x180B..=0x180F
            | 0x200B..=0x200F
            | 0x202A..=0x202E
            | 0x2060..=0x206F
            | 0x3164
            | 0xE000..=0xF8FF
            | 0xFE00..=0xFE0F
            | 0xFEFF
            | 0xFFA0
            | 0xFFF9..=0xFFFB
            | 0x110BD
            | 0x110CD
            | 0x13430..=0x1343F
            | 0x1BCA0..=0x1BCA3
            | 0x1D173..=0x1D17A
            | 0xE0000..=0xE0FFF
            | 0xF0000..
    )
}

/// Whether `c` may not appear anywhere in an address handed to Windows.
fn unsafe_in_address(c: char) -> bool {
    c.is_whitespace() || c.is_control() || is_hidden_char(c) || c == '\\'
}

/// The ASCII form of one host label: lowercased, and in punycode (`xn--`) when it is not
/// plain ASCII. `None` for an empty label, a character no host may hold, or one too long.
fn host_label(label: &str) -> Option<String> {
    if label.is_empty() {
        return None;
    }
    if label.is_ascii() {
        let ok = label
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
        return (ok && label.len() <= HOST_LABEL_MAX).then(|| label.to_ascii_lowercase());
    }
    // Non-ASCII: no ASCII punctuation inside it, and none of the full stops that some
    // programs take for a dot (they would split the label where the chip shows none).
    let mut chars = Vec::with_capacity(label.len());
    for c in label.chars().flat_map(char::to_lowercase) {
        let bad_ascii = c.is_ascii() && !(c.is_ascii_alphanumeric() || c == '-' || c == '_');
        if bad_ascii || matches!(c, '\u{3002}' | '\u{FF0E}' | '\u{FF61}') {
            return None;
        }
        chars.push(c);
    }
    let encoded = format!("xn--{}", punycode(&chars)?);
    (encoded.len() <= HOST_LABEL_MAX).then_some(encoded)
}

/// The ASCII form of `host` (a link's or an email's): each label by [`host_label`], or an
/// IPv6 address in brackets as written. `None` when it does not parse or is longer than
/// [`HOST_MAX`].
fn ascii_host(host: &str) -> Option<String> {
    if let Some(inner) = host.strip_prefix('[') {
        let inner = inner.strip_suffix(']')?;
        let ok = !inner.is_empty()
            && inner.contains(':')
            && inner
                .chars()
                .all(|c| c.is_ascii_hexdigit() || c == ':' || c == '.');
        return (ok && host.len() <= HOST_MAX).then(|| host.to_ascii_lowercase());
    }
    // One trailing dot is a valid, fully qualified name.
    let body = host.strip_suffix('.').unwrap_or(host);
    let mut out = String::with_capacity(host.len());
    for (i, label) in body.split('.').enumerate() {
        if i > 0 {
            out.push('.');
        }
        out.push_str(&host_label(label)?);
    }
    if body.len() != host.len() {
        out.push('.');
    }
    (out.len() <= HOST_MAX).then_some(out)
}

/// Percent-encodes in `rest` (a link's path, query and fragment) every character outside
/// printable ASCII and every one a program could take for the end of an argument or a
/// shell character: `"`, `'`, `<`, `>`, `^`, `|`, `` ` ``, `{` and `}`. Existing escapes
/// are kept, so a browser reads the same address.
fn encode_rest(rest: &str) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(rest.len());
    for c in rest.chars() {
        let plain = c.is_ascii_graphic()
            && !matches!(c, '"' | '\'' | '<' | '>' | '^' | '|' | '`' | '{' | '}');
        if plain {
            out.push(c);
        } else {
            let mut buf = [0u8; 4];
            for b in c.encode_utf8(&mut buf).bytes() {
                let _ = write!(out, "%{b:02X}");
            }
        }
    }
    out
}

/// `text` with its percent escapes (`%20`) taken back; `None` for a broken escape or one that
/// gives no text. What comes out is checked like text written plainly.
fn unescaped(text: &str) -> Option<String> {
    let mut out = Vec::with_capacity(text.len());
    let mut bytes = text.bytes();
    while let Some(b) = bytes.next() {
        if b != b'%' {
            out.push(b);
            continue;
        }
        let mut digit = || (bytes.next()? as char).to_digit(16);
        out.push((digit()? * 16 + digit()?) as u8);
    }
    String::from_utf8(out).ok()
}

/// A link: `http://` or `https://`, a host that parses, no user name part. Its label shows
/// the scheme, the whole host and as much of the rest as fits.
fn link(text: &str) -> Option<QrTarget> {
    let (scheme, rest) = match after_scheme(text, "https://") {
        Some(rest) => ("https://", rest),
        None => ("http://", after_scheme(text, "http://")?),
    };
    if text.chars().any(unsafe_in_address) {
        return None;
    }
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(end);
    // A user name part ("good.example@evil.example") is dropped by the browser and only
    // misleads: copy-only.
    if authority.contains('@') {
        return None;
    }
    let (host, port) = match authority.rfind(':') {
        Some(i) if !authority[i..].contains(']') => (&authority[..i], &authority[i + 1..]),
        _ => (authority, ""),
    };
    let port_ok = port.is_empty()
        || (port.len() <= 5
            && port.bytes().all(|b| b.is_ascii_digit())
            && port.parse::<u32>().is_ok_and(|p| p <= 65_535));
    if !port_ok {
        return None;
    }
    let host = ascii_host(host)?;
    let mut prefix = format!("{scheme}{host}");
    if !port.is_empty() {
        prefix.push(':');
        prefix.push_str(port);
    }
    let open = format!("{prefix}{}", encode_rest(tail));
    Some(QrTarget {
        kind: QrKind::Link,
        label: link_label(&prefix, tail),
        copy: text.to_string(),
        open: Some(open),
    })
}

/// `prefix` (scheme and host) whole, then as much of `tail` as fits in [`LABEL_MAX`]
/// characters, cut with "…".
fn link_label(prefix: &str, tail: &str) -> String {
    let used = prefix.chars().count();
    let tail_chars = tail.chars().count();
    if used + tail_chars <= LABEL_MAX {
        return format!("{prefix}{tail}");
    }
    let room = LABEL_MAX.saturating_sub(used + 1);
    let mut label = String::with_capacity(prefix.len() + 4 * room + 3);
    label.push_str(prefix);
    label.extend(tail.chars().take(room));
    label.push('…');
    label
}

/// An email: `mailto:`, then one address whose domain parses; the part before the `@` may
/// be percent-encoded (`%2B` for a `+`). Any `?` headers (subject,
/// body, other recipients, attachments) are left out of what opens: the chip shows the
/// address alone, and Send email hands over the address alone.
fn email(text: &str) -> Option<QrTarget> {
    let rest = after_scheme(text, "mailto:")?;
    if text.chars().any(unsafe_in_address) {
        return None;
    }
    let address = rest.split('?').next().unwrap_or_default();
    let (local, domain) = address.split_once('@')?;
    let local = unescaped(local)?;
    let local_ok = !local.is_empty()
        && local
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"!#$&*+-./=^_{}~".contains(&b) || b == b'\'');
    if !local_ok || domain.contains('[') {
        return None;
    }
    let domain = ascii_host(domain)?;
    let address = format!("{local}@{domain}");
    if address.len() > EMAIL_MAX {
        return None;
    }
    Some(QrTarget {
        kind: QrKind::Email,
        label: address.clone(),
        open: Some(format!("mailto:{}", encode_rest(&address))),
        copy: address,
    })
}

/// A phone number: `tel:`, then an optional `+`, digits, `*` and `#`, with spaces (no-break
/// ones too), dots, dashes, slashes and brackets between them, and an optional `;ext=` of
/// digits; any of it may be percent-encoded. What opens is rebuilt from the digits alone.
fn phone(text: &str) -> Option<QrTarget> {
    let rest = unescaped(after_scheme(text, "tel:")?)?.replace('\u{a0}', " ");
    if rest.chars().count() > PHONE_MAX {
        return None;
    }
    let (number, ext) = match rest.split_once(';') {
        Some((number, ext)) => {
            let ext = after_scheme(ext, "ext=")?;
            let ok = !ext.is_empty() && ext.bytes().all(|b| b.is_ascii_digit());
            (number, ok.then_some(ext)?)
        }
        None => (rest.as_str(), ""),
    };
    let number = number.trim_matches([' ', '/']);
    let digits_part = number.strip_prefix('+').unwrap_or(number);
    let mut open = String::from("tel:");
    if digits_part.len() != number.len() {
        open.push('+');
    }
    let mut digits = 0usize;
    for c in digits_part.chars() {
        match c {
            '0'..='9' => {
                digits += 1;
                open.push(c);
            }
            '*' => open.push('*'),
            '#' => open.push_str("%23"),
            ' ' | '.' | '-' | '/' | '(' | ')' => {}
            _ => return None,
        }
    }
    digits += ext.len();
    if !(3..=PHONE_DIGITS_MAX).contains(&digits) {
        return None;
    }
    if !ext.is_empty() {
        open.push_str(";ext=");
        open.push_str(ext);
    }
    let label = if ext.is_empty() {
        number.to_string()
    } else {
        format!("{number} ext. {ext}")
    };
    Some(QrTarget {
        kind: QrKind::Phone,
        label,
        copy: rest.trim_matches([' ', '/']).to_string(),
        open: Some(open),
    })
}

/// What QR code `text` is, what its chip shows and what its buttons do. Schemes match in
/// any case, and only at the very start.
///
/// - Link: `http://` or `https://`, then a host of letters, digits, `-` and `_` (other
///   scripts in punycode) or an IPv6 address, an optional port, and no user name part; the
///   whole text holds no whitespace, control, hidden character or backslash.
/// - Email: `mailto:`, then one address whose domain parses as a link's host; headers
///   after `?` are not opened.
/// - Phone: `tel:` with 3 to 24 digits, as described at [`phone`].
/// - Text: everything else, copy-only.
pub fn qr_target(text: &str) -> QrTarget {
    if let Some(t) = link(text).or_else(|| email(text)).or_else(|| phone(text)) {
        return t;
    }
    QrTarget {
        kind: QrKind::Text,
        label: line_label(text),
        copy: text.to_string(),
        open: None,
    }
}

/// The kind of a QR code's `text` ([`qr_target`]).
pub fn qr_kind(text: &str) -> QrKind {
    qr_target(text).kind
}

/// What the chip's copy button puts on the clipboard: for Email the address without its
/// scheme and headers, for Phone the number without its scheme, for Link and Text the text
/// as it is. `kind` is the code's kind; for any other the text is copied as it is.
pub fn qr_copy_text(text: &str, kind: QrKind) -> String {
    let t = qr_target(text);
    if t.kind == kind {
        t.copy
    } else {
        text.to_string()
    }
}

/// The chip's label ([`qr_target`]).
pub fn qr_label(text: &str) -> String {
    qr_target(text).label
}

/// `text` as one line of at most 60 characters, ending in "…" when cut. Each run of
/// whitespace (line breaks and tabs included) becomes one space, control and hidden
/// characters ([`is_hidden_char`]) are removed, and the ends are trimmed.
pub fn line_label(text: &str) -> String {
    one_line(text, LABEL_MAX)
}

/// `text` as one line of at most `max` characters (at least 2), as [`line_label`].
pub fn one_line(text: &str, max: usize) -> String {
    let max = max.max(2);
    let mut line = String::with_capacity(text.len().min(max.saturating_mul(4)));
    let mut chars = 0usize;
    let mut cut_len = 0usize;
    let mut space = false;
    let mut overflow = false;
    for c in text.chars() {
        if c.is_whitespace() {
            space = !line.is_empty();
        } else if !c.is_control() && !is_hidden_char(c) {
            if space {
                if chars == max {
                    overflow = true;
                    break;
                }
                line.push(' ');
                chars += 1;
                if chars == max - 1 {
                    cut_len = line.len();
                }
                space = false;
            }
            if chars == max {
                overflow = true;
                break;
            }
            line.push(c);
            chars += 1;
            if chars == max - 1 {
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

/// Punycode (RFC 3492) of one lowercased label; `None` on overflow (an absurd label).
fn punycode(label: &[char]) -> Option<String> {
    const BASE: u32 = 36;
    const TMIN: u32 = 1;
    const TMAX: u32 = 26;
    const INITIAL_BIAS: u32 = 72;
    const INITIAL_N: u32 = 128;
    fn digit(d: u32) -> char {
        // d < 36 by construction: a to z, then 0 to 9.
        let d = d as u8;
        char::from(if d < 26 { b'a' + d } else { b'0' + d - 26 })
    }
    fn adapt(delta: u32, points: u32, first: bool) -> u32 {
        const SKEW: u32 = 38;
        const DAMP: u32 = 700;
        let mut delta = if first { delta / DAMP } else { delta / 2 };
        delta += delta / points;
        let mut k = 0;
        while delta > ((BASE - TMIN) * TMAX) / 2 {
            delta /= BASE - TMIN;
            k += BASE;
        }
        k + (BASE - TMIN + 1) * delta / (delta + SKEW)
    }
    let mut out: String = label.iter().filter(|c| c.is_ascii()).collect();
    let basic = u32::try_from(out.len()).ok()?;
    let total = u32::try_from(label.len()).ok()?;
    if basic > 0 {
        out.push('-');
    }
    let (mut n, mut delta, mut bias, mut handled) = (INITIAL_N, 0u32, INITIAL_BIAS, basic);
    while handled < total {
        let m = label.iter().map(|&c| c as u32).filter(|&c| c >= n).min()?;
        delta = delta.checked_add((m - n).checked_mul(handled + 1)?)?;
        n = m;
        for &c in label {
            let c = c as u32;
            if c < n {
                delta = delta.checked_add(1)?;
            }
            if c == n {
                let mut q = delta;
                let mut k = BASE;
                loop {
                    let t = if k <= bias {
                        TMIN
                    } else if k >= bias + TMAX {
                        TMAX
                    } else {
                        k - bias
                    };
                    if q < t {
                        break;
                    }
                    out.push(digit(t + (q - t) % (BASE - t)));
                    q = (q - t) / (BASE - t);
                    k += BASE;
                }
                out.push(digit(q));
                bias = adapt(delta, handled + 1, handled == basic);
                delta = 0;
                handled += 1;
            }
        }
        delta = delta.checked_add(1)?;
        n = n.checked_add(1)?;
    }
    Some(out)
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
        assert_eq!(qr_kind("https://example.com:8443/a"), QrKind::Link);
        assert_eq!(qr_kind("https://[2001:db8::1]:8080/"), QrKind::Link);
        assert_eq!(qr_kind("https://example.com./"), QrKind::Link);
        assert_eq!(qr_kind("mailto:anna@example.com"), QrKind::Email);
        assert_eq!(qr_kind("MAILTO:anna@example.com?subject=Hi"), QrKind::Email);
        assert_eq!(qr_kind("tel:+390905550142"), QrKind::Phone);
        assert_eq!(qr_kind("tel:+39 (090) 555-01.42"), QrKind::Phone);
        assert_eq!(qr_kind("tel:*21*5550142%23"), QrKind::Phone);
        assert_eq!(qr_kind("tel:5550142;ext=12"), QrKind::Phone);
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
            "https://exa%6Dple.com/",
            "https://example.com:99999/",
            "https://example.com:8o/",
            "https://exa mple.com/",
            "https://evil.example\\@good.example/",
            "https://good.example\\.evil.example/",
            "https://a..b/",
            "mailto:a@b@c",
            "mailto:a,b@example.com",
            "mailto:\"a b\"@example.com",
            "mailto:a%40b@example.com",
            "tel:555\"x",
            "tel:555;phone-context=x",
            "tel:555;ext=",
            "tel:123;ext=1 <any other text>",
            "tel:5551234567890123456789012345",
            "",
        ] {
            assert_eq!(qr_kind(t), QrKind::Text, "{t:?}");
        }
        let long_host = format!("https://{}.example/", "a".repeat(63));
        assert_eq!(qr_kind(&long_host), QrKind::Link);
        let too_long = format!("https://{}.{}.example/", "a".repeat(40), "b".repeat(40));
        assert_eq!(
            qr_kind(&too_long),
            QrKind::Text,
            "a host the chip cannot show whole"
        );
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
        assert_eq!(qr_label("a\u{202E}b\u{200B}c"), "abc", "hidden characters");
    }

    #[test]
    fn punycode_matches_rfc_3492() {
        let p = |s: &str| punycode(&s.chars().collect::<Vec<_>>()).unwrap();
        assert_eq!(p("münchen"), "mnchen-3ya");
        assert_eq!(p("bücher"), "bcher-kva");
        assert_eq!(p("ü"), "tda");
        // RFC 3492 7.1 (B), Chinese (simplified).
        assert_eq!(p("他们为什么不说中文"), "ihqwcrb4cv8a8dqg056pqjye");
        // RFC 3492 7.1 (L), Japanese with ASCII.
        assert_eq!(p("3年b組金八先生"), "3b-ww4c5e180e575a65lsy2b");
    }

    #[test]
    fn a_link_opens_its_parsed_address_and_shows_its_whole_host() {
        let t = qr_target("HTTPS://Example.COM/A\"b c");
        assert_eq!(t.kind, QrKind::Text, "a space is no link");
        let t = qr_target("https://Example.COM/a\"b<c>^|`{}'/é");
        assert_eq!(t.kind, QrKind::Link);
        assert_eq!(
            t.open.as_deref(),
            Some("https://example.com/a%22b%3Cc%3E%5E%7C%60%7B%7D%27/%C3%A9")
        );
        assert_eq!(t.label, "https://example.com/a\"b<c>^|`{}'/é");
        let t = qr_target("https://münchen.example/stadt");
        assert_eq!(
            t.open.as_deref(),
            Some("https://xn--mnchen-3ya.example/stadt")
        );
        assert_eq!(t.label, "https://xn--mnchen-3ya.example/stadt");
        let t = qr_target("https://www.p\u{0430}ypal.com/signin");
        assert_eq!(t.kind, QrKind::Link);
        assert!(t.label.is_ascii() && t.label.starts_with("https://www.xn--"));
        assert!(t.label.ends_with(".com/signin"));
        assert_eq!(t.open.as_deref(), Some(t.label.as_str()));
        let long = format!("https://a-rather-long-host-name.example/{}", "p".repeat(80));
        let label = qr_label(&long);
        assert_eq!(label.chars().count(), 60);
        assert!(label.starts_with("https://a-rather-long-host-name.example/pp"));
        assert!(label.ends_with('…'));
    }

    #[test]
    fn a_phone_number_is_rebuilt_from_its_digits() {
        let t = qr_target("tel:+39 (090) 555-0142");
        assert_eq!(t.open.as_deref(), Some("tel:+390905550142"));
        assert_eq!(t.label, "+39 (090) 555-0142");
        let t = qr_target("TEL:*21*555%23;EXT=7");
        assert_eq!(t.open.as_deref(), Some("tel:*21*555%23;ext=7"));
        assert_eq!(t.label, "*21*555# ext. 7");
    }

    /// Codes as common makers write them, separators escaped or as slashes, are still
    /// numbers and addresses; what opens is rebuilt all the same.
    #[test]
    fn ordinary_escapes_and_separators_still_open() {
        for (text, open, label) in [
            (
                "tel:+1%20555%20010%209999",
                "tel:+15550109999",
                "+1 555 010 9999",
            ),
            (
                "tel:%2B39%200905550142",
                "tel:+390905550142",
                "+39 0905550142",
            ),
            ("tel:+39/0905550142", "tel:+390905550142", "+39/0905550142"),
            ("tel:0711/123456", "tel:0711123456", "0711/123456"),
            ("tel://+390905550142", "tel:+390905550142", "+390905550142"),
            (
                "tel:+1\u{a0}555\u{a0}0109999",
                "tel:+15550109999",
                "+1 555 0109999",
            ),
            (
                "mailto:anna%2Bx@example.com",
                "mailto:anna+x@example.com",
                "anna+x@example.com",
            ),
        ] {
            let t = qr_target(text);
            assert_eq!(t.open.as_deref(), Some(open), "{text}");
            assert_eq!(
                (t.label.as_str(), t.copy.as_str()),
                (label, label),
                "{text}"
            );
        }
        // An escape is no way round the checks, and is taken back once only.
        for text in [
            "tel:555%22%20--a=1",
            "tel:555%0A0142",
            "tel:555%2",
            "tel:555%250142",
            "tel:555%FF0142",
            "mailto:a%22b@example.com",
            "mailto:a%0D%0Ab@example.com",
            "mailto:a%2540b@example.com",
            "mailto:a%2Cb@example.com",
            "mailto:%E2%80%AEa@example.com",
        ] {
            assert_eq!(qr_target(text).open, None, "{text}");
        }
    }

    #[test]
    fn an_email_opens_the_address_alone() {
        let t = qr_target("mailto:anna@Example.com?subject=Hi&bcc=x@evil.example");
        assert_eq!(t.kind, QrKind::Email);
        assert_eq!(t.open.as_deref(), Some("mailto:anna@example.com"));
        assert_eq!(t.label, "anna@example.com");
        assert_eq!(t.copy, "anna@example.com");
        let t = qr_target("mailto:o'brien+x@bücher.example");
        assert_eq!(
            t.open.as_deref(),
            Some("mailto:o%27brien+x@xn--bcher-kva.example")
        );
        assert_eq!(t.label, "o'brien+x@xn--bcher-kva.example");
    }
}
