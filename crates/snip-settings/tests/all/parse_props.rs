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
}
