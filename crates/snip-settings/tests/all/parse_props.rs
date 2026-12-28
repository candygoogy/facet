//! Property tests for reading the settings file (a broken file never panics).

use proptest::prelude::*;

use crate::common::{settings, shortcut};
use snip_settings::{Shortcut, parse, read, set_value, to_toml};

proptest! {
    #[test]
    fn parse_never_panics(text in any::<String>()) {
        let _ = parse(&text);
        let _ = read(&text);
    }

    /// Mostly well-formed TOML, so the checks after the syntax pass get exercised too.
    #[test]
    fn parse_never_panics_on_near_toml(
        text in r#"(\[(general|shortcuts|screenshots|recording|text)\]\n|[a-z_]{1,20} = ("[^"\n]{0,12}"|-?[0-9]{1,4}|true|fals|\[\]|\{\})\n){0,12}"#
    ) {
        let _ = parse(&text);
        let _ = read(&text);
    }

    #[test]
    fn written_settings_read_back_the_same(s in settings()) {
        let text = to_toml(&s);
        let reading = read(&text).unwrap();
        prop_assert!(reading.wrong.is_empty());
        prop_assert_eq!(&reading.settings, &s);
        prop_assert_eq!(parse(&text), Ok(s));
    }

    /// The toggle written into any settings file reads back as written, and changes nothing
    /// else in it.
    #[test]
    fn set_value_changes_only_its_key(s in settings(), on in any::<bool>()) {
        // A line editor: folders written over several lines are out of its reach.
        prop_assume!(![&s.screenshots.folder, &s.recording.folder]
            .iter()
            .any(|f| f.contains(['\n', '\r'])));
        let text = to_toml(&s);
        let out = set_value(&text, "screenshots", "picker_copy_on_click", if on { "true" } else { "false" });
        let mut want = s.clone();
        want.screenshots.picker_copy_on_click = on;
        prop_assert_eq!(parse(&out), Ok(want));
    }

    #[test]
    fn shortcut_parse_never_panics(text in any::<String>()) {
        let _ = text.parse::<Shortcut>();
    }

    #[test]
    fn shortcut_parse_never_panics_on_near_shortcuts(
        text in "((?i)ctrl|alt|shift|win|prtscn|f[0-9]{1,3}|[a-z0-9]| |\\+){0,6}"
    ) {
        let _ = text.parse::<Shortcut>();
    }

    #[test]
    fn valid_shortcuts_round_trip(s in shortcut()) {
        prop_assert_eq!(s.to_string().parse::<Shortcut>(), Ok(s));
    }
}
