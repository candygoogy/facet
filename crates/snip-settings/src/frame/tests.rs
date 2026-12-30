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

#[test]
fn the_writer_stores_only_choices_and_preserves_the_rest() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/tmp");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(format!("frame-style-{}.toml", std::process::id()));
    let old = "# keep\n[screenshots]\npointer = true\nfuture = 1\n";
    std::fs::write(&path, old).unwrap();
    let style = Style {
        look: Look::Wallpaper,
        blur: 0,
        ..Style::default()
    };
    write_values(&path, &[style.edit().unwrap()], |_| true).unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    std::fs::remove_file(path).unwrap();
    let got = read(&text).unwrap();
    assert!(text.contains(old));
    assert!(got.settings.screenshots.pointer);
    assert_eq!(got.frame_style(), Some(style));
    assert!(!text.contains("enabled") && !text.contains("path") && !text.contains("pixels"));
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
