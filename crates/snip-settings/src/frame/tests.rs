use super::*;
use crate::{read, write_values};
use proptest::prelude::*;

#[test]
fn old_files_and_unknown_or_bad_choices_start_with_defaults() {
    for s in [
        "",
        "[screenshots]\npointer = true",
        "[screenshots]\nframe = false",
        "[screenshots]\nframe = { look = 'future' }",
        "[screenshots]\nframe = { gradient = 6 }",
        "[screenshots]\nframe = { space = -1 }",
    ] {
        assert_eq!(
            read(s).unwrap().frame_style().unwrap_or_default(),
            Style::default()
        );
    }
}

proptest! {
    #[test]
    fn inline_edit_round_trips(look in 0..5usize, ratio in 0..4usize, matched in 0..=2u8,
        gradient in 0..=5u8, colour in 0..=5u8, custom in any::<[u8;3]>(),
        space in 0..=100u8, corners in 0..=32u8, shadow in 0..=100u8, blur in 0..=100u8) {
        let look = [Look::Match, Look::Gradient, Look::Colour, Look::Wallpaper, Look::None][look];
        let ratio = [Ratio::Auto, Ratio::Wide, Ratio::Standard, Ratio::Square][ratio];
        let style = Style { look, ratio, matched, gradient, colour, custom, space, corners, shadow, blur };
        let Edit::Set { section, key, value } = style.edit().unwrap() else { unreachable!() };
        let text = crate::set_value("", section, key, &value);
        prop_assert_eq!(read(&text).unwrap().frame_style(), Some(style));
    }
}
