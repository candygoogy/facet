//! Properties of the settings writer's text edits (settings text is outside input).

mod common;

use common::settings;
use proptest::prelude::*;
use snip_settings::{Edit, edits_between, parse, remove_value, set_value, to_toml};

fn apply(mut text: String, edits: &[Edit]) -> String {
    for edit in edits {
        text = match edit {
            Edit::Set {
                section,
                key,
                value,
            } => set_value(&text, section, key, value),
            Edit::Remove { section, key } => remove_value(&text, section, key),
        };
    }
    text
}

proptest! {
    /// The edits between two settings, applied to the file of the first, read as the second.
    #[test]
    fn edits_between_turn_old_into_new(old in settings(), new in settings()) {
        // A line editor: folders written over several lines are out of its reach.
        prop_assume!(![&old, &new].iter().any(|s| {
            [&s.screenshots.folder, &s.recording.folder]
                .iter()
                .any(|f| f.contains(['\n', '\r']))
        }));
        let out = apply(to_toml(&old), &edits_between(&old, &new));
        prop_assert_eq!(parse(&out), Ok(new));
    }

    #[test]
    fn remove_value_never_panics(text in any::<String>()) {
        let _ = parse(&remove_value(&text, "shortcuts", "extra_record"));
    }

    #[test]
    fn remove_value_never_panics_on_near_toml(
        text in r#"(\[(general|shortcuts|screenshots)\]\n|[a-z_]{1,20} = ("[^"\n]{0,12}"|-?[0-9]{1,4}|true)\n){0,12}"#
    ) {
        let _ = parse(&remove_value(&text, "shortcuts", "extra_record"));
    }
}
