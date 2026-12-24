//! What a QR chip shows and what its primary button hands to Windows, for codes made to
//! mislead: the chip must show what opens, and only a clean address may open.

use snip_text::{QrKind, qr_kind, qr_label, qr_target};

/// A `tel:` code is a phone number: no quotes, spaces between words or other text.
#[test]
fn a_phone_code_holds_only_a_number() {
    for text in [
        "tel:555\" --a=1 --b=\"x",
        "tel:123;ext=1 <any other text>",
        "tel:555 then words",
        "tel:555|calc",
    ] {
        assert_ne!(qr_kind(text), QrKind::Phone, "{text:?}");
        assert_eq!(qr_target(text).open, None, "{text:?}");
    }
}

/// The label never cuts a link's host: the site that opens is always in view.
#[test]
fn a_link_label_shows_the_whole_host() {
    let text = "https://accounts.example.com.signin.oauth.session-verify.id-1830.evil.example/x";
    assert_eq!(qr_kind(text), QrKind::Link);
    let label = qr_label(text);
    assert!(label.contains("evil.example"), "{label:?}");
}

/// A user name part before `@` is dropped by browsers: such a link is copy-only.
#[test]
fn a_link_with_a_user_name_part_is_copy_only() {
    for text in [
        "https://www.example.com%2Fsecurity%2Fsign-in@evil.example/",
        "https://good.example:443@evil.example/",
        "https://@evil.example/",
    ] {
        assert_eq!(qr_kind(text), QrKind::Text, "{text:?}");
        assert_eq!(qr_target(text).open, None);
    }
}

/// Bidirectional overrides and invisible characters neither open nor show.
#[test]
fn hidden_and_direction_characters_are_copy_only_and_never_shown() {
    for c in [
        '\u{202E}',
        '\u{202D}',
        '\u{2067}',
        '\u{200B}',
        '\u{200D}',
        '\u{FEFF}',
        '\u{00AD}',
        '\u{061C}',
        '\u{E0041}',
        '\u{3164}',
    ] {
        let text = format!("https://evil.example/{c}moc.elpmaxe//:sptth");
        assert_eq!(qr_kind(&text), QrKind::Text, "U+{:04X}", c as u32);
        assert!(!qr_label(&text).contains(c), "U+{:04X}", c as u32);
    }
}

/// An email code opens the address alone: hidden recipients, a body or attachments in its
/// headers never reach the mail program.
#[test]
fn an_email_code_opens_the_address_alone() {
    let text = "mailto:anna@example.com?bcc=spy@evil.example&body=see%20attached&attach=C:/x/y.txt";
    let t = qr_target(text);
    assert_eq!(t.kind, QrKind::Email);
    assert_eq!(t.open.as_deref(), Some("mailto:anna@example.com"));
    assert_eq!(t.label, "anna@example.com");
}

/// A host in another script is shown, and opened, in punycode: what reads as a known Latin
/// name shows as `xn--`.
#[test]
fn a_host_in_another_script_shows_in_punycode() {
    let text = "https://www.p\u{0430}ypal.com/signin";
    let t = qr_target(text);
    assert_eq!(t.kind, QrKind::Link);
    assert!(t.label.contains("xn--"), "{:?}", t.label);
    let open = t.open.unwrap_or_default();
    assert!(open.is_ascii() && open.contains("xn--"), "{open:?}");
    assert!(
        t.label
            .starts_with(&open[..open.find("/signin").unwrap_or(open.len())])
    );
}

/// What opens holds nothing a program could read as the end of its argument.
#[test]
fn what_opens_holds_no_quote_or_shell_character() {
    let t = qr_target("https://example.com/a\"b'c<d>e^f|g`h{i}");
    let open = t.open.unwrap_or_default();
    assert!(
        !open.contains(['"', '\'', '<', '>', '^', '|', '`', '{', '}']),
        "{open:?}"
    );
}
