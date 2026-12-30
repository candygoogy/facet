//! Settings file schema and backward/forward compatibility contract tests.
//!
//! Pins a realistic v0.1.3 `settings.toml`, an older v0.1.0-style partial file, and a
//! future file with unknown keys/sections so upgrades never reject existing user files or
//! silently change defaults.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use snip_settings::{
    AfterStop, FirstRun, GameHudMode, General, ImageFormat, MagnifierMode, ModeName, Notification,
    Online, PickerCopyFormat, Recording, RectangleZones, Screenshots, Settings, Shortcut,
    Shortcuts, StartTool, TextRecognition, ToolName, ZonesLight, first_run, parse, to_toml,
};

#[test]
fn v013_settings_fixture_parses_with_exact_values_and_v014_defaults() {
    // Realistic settings.toml written by v0.1.3 (predates v0.1.4's [recording] game_* keys).
    let v013_toml = r#"
[general]
start_at_sign_in = false
tray_icon = true
first_run_done = true

[shortcuts]
screenshot = "Win+Shift+S"
record = "Win+Shift+R"
text_extractor = "Ctrl+Alt+T"
take_screenshot_key = true
take_record_key = false
take_print_screen = true
print_screen_full_screen = true
take_text_key = true
always_win_shift_s = true
extra_screenshot = "Ctrl+Alt+F9"
extra_record = "Ctrl+Alt+F10"

[screenshots]
quick_markup = false
mode = "window"
auto_save = true
folder = 'D:\Pictures\Snips'
format = "jpg"
preview_seconds = 8
preview = true
preview_errors = false
notification = "card"
sound = false
copied_toast = true
auto_copy_edits = false
picker_copy_on_click = true
picker_copy_format = "hex"
selection_magnifier = "auto"
magnifier_slow_pointer = false
magnifier_hint_shown = 3
start_tool = "highlighter"
last_tool = "blur"
unified_overlay = true
magnetic_edges = true
zones_hint_shown = 2
pin_hint_shown = 1

[recording]
enabled = true
fps = 30
system_sound = false
microphone = true
pointer = false
countdown = false
auto_save = false
folder = 'D:\Videos\Clips'
after_stop = "notify"

[text]
enabled = true
extractor_auto_copy = true
extractor_remove_line_breaks = false
"#;

    let parsed = parse(v013_toml).unwrap();
    let expected = Settings {
        general: General {
            start_at_sign_in: false,
            tray_icon: true,
            open_with: false,
            first_run_done: true,
            paused: false,
            // Newer than v0.1.3: not asked, so off.
            online: Online::Ask,
            update_not_now: String::new(),
        },
        shortcuts: Shortcuts {
            screenshot: "Win+Shift+S".parse::<Shortcut>().unwrap(),
            record: "Win+Shift+R".parse::<Shortcut>().unwrap(),
            text_extractor: "Ctrl+Alt+T".parse::<Shortcut>().unwrap(),
            // Newer than v0.1.3: the defaults.
            color_picker: "Win+Shift+C".parse::<Shortcut>().unwrap(),
            take_screenshot_key: true,
            take_record_key: false,
            take_print_screen: true,
            print_screen_full_screen: true,
            take_window_key: true,
            take_text_key: true,
            take_picker_key: true,
            take_pin_clipboard_key: false,
            always_win_shift_s: true,
            extra_screenshot: Some("Ctrl+Alt+F9".parse::<Shortcut>().unwrap()),
            extra_record: Some("Ctrl+Alt+F10".parse::<Shortcut>().unwrap()),
            pin_clipboard: None,
        },
        screenshots: Screenshots {
            quick_markup: false,
            mode: ModeName::Window,
            pointer: false,
            auto_save: true,
            folder: r"D:\Pictures\Snips".to_owned(),
            format: ImageFormat::Jpg,
            preview_seconds: 8,
            preview: true,
            preview_errors: false,
            notification: Notification::Card,
            sound: false,
            copied_toast: true,
            auto_copy_edits: false,
            picker_copy_on_click: true,
            picker_copy_format: PickerCopyFormat::Hex,
            selection_magnifier: MagnifierMode::Auto,
            magnifier_slow_pointer: false,
            magnifier_hint_shown: 3,
            start_tool: StartTool::Highlighter,
            last_tool: ToolName::Blur,
            unified_overlay: true,
            magnetic_edges: true,
            rectangle_zones: RectangleZones::Parts,
            zones_light: ZonesLight::Settled,
            zones_hint_shown: 2,
            pin_hint_shown: 1,
            pins: true,
            // Not in that file: the default.
        },
        recording: Recording {
            enabled: true,
            fps: 30,
            system_sound: false,
            microphone: true,
            pointer: false,
            countdown: false,
            auto_save: false,
            folder: r"D:\Videos\Clips".to_owned(),
            after_stop: AfterStop::Notify,
            // v0.1.4 keys omitted by v0.1.3 take their backward-compatible defaults.
            game_mode: true,
            game_hud: GameHudMode::Indicator,
            game_sound_cue: true,
            game_always_save: true,
        },
        text: TextRecognition {
            enabled: true,
            extractor_auto_copy: true,
            extractor_remove_line_breaks: false,
            pen_hides_words: true,
        },
    };

    assert_eq!(parsed, expected);
    assert_eq!(first_run(Some(v013_toml), true), FirstRun::Done);
}

#[test]
fn older_v010_partial_settings_uses_backward_compatible_defaults() {
    // Minimal older file: omits [general], [recording], [text], and newer [screenshots] keys;
    // uses the legacy boolean `selection_magnifier`.
    let v010_toml = r#"
[shortcuts]
take_print_screen = false

[screenshots]
mode = "freeform"
auto_save = false
selection_magnifier = true
"#;

    let parsed = parse(v010_toml).unwrap();
    let mut expected = Settings::default();
    expected.shortcuts.take_print_screen = false;
    expected.screenshots.mode = ModeName::Freeform;
    expected.screenshots.auto_save = false;
    // Legacy `true` maps to MagnifierMode::Auto.
    expected.screenshots.selection_magnifier = MagnifierMode::Auto;

    assert_eq!(parsed, expected);
    // Omitted `first_run_done` in an existing file is treated as an existing install.
    assert_eq!(first_run(Some(v010_toml), false), FirstRun::ExistingInstall);

    // Legacy `false` maps to MagnifierMode::Ctrl (the new default).
    let legacy_false = "[screenshots]\nselection_magnifier = false\n";
    assert_eq!(
        parse(legacy_false).unwrap().screenshots.selection_magnifier,
        MagnifierMode::Ctrl
    );
}

#[test]
fn future_unknown_keys_and_sections_are_ignored_cleanly() {
    let future_toml = r#"
[general]
tray_icon = true
future_flag = "experimental"

[screenshots]
mode = "full-screen"
future_quality = 95

[recording]
fps = 60
game_mode = false
game_hud = "toast"
game_sound_cue = false
game_always_save = false
future_codec = "av1"

[future_section]
nested = true
count = 42
"#;

    let parsed = parse(future_toml).unwrap();
    let mut expected = Settings::default();
    expected.general.tray_icon = true;
    expected.screenshots.mode = ModeName::FullScreen;
    expected.recording.fps = 60;
    expected.recording.game_mode = false;
    expected.recording.game_hud = GameHudMode::Toast;
    expected.recording.game_sound_cue = false;
    expected.recording.game_always_save = false;

    assert_eq!(parsed, expected);
}

#[test]
fn enum_wire_names_and_toml_round_trip_stay_stable() {
    // Check every enum's serialized wire string against parse().
    for (wire, want) in [
        ("rectangle", ModeName::Rectangle),
        ("window", ModeName::Window),
        ("full-screen", ModeName::FullScreen),
        ("freeform", ModeName::Freeform),
    ] {
        let s = parse(&format!("[screenshots]\nmode = \"{wire}\"\n")).unwrap();
        assert_eq!(s.screenshots.mode, want);
        assert_eq!(want.as_str(), wire);
    }

    for (wire, want) in [("png", ImageFormat::Png), ("jpg", ImageFormat::Jpg)] {
        let s = parse(&format!("[screenshots]\nformat = \"{wire}\"\n")).unwrap();
        assert_eq!(s.screenshots.format, want);
    }

    for (wire, want) in [
        ("windows", Notification::Windows),
        ("card", Notification::Card),
    ] {
        let s = parse(&format!("[screenshots]\nnotification = \"{wire}\"\n")).unwrap();
        assert_eq!(s.screenshots.notification, want);
    }

    for (wire, want) in [
        ("last", PickerCopyFormat::Last),
        ("hex", PickerCopyFormat::Hex),
        ("rgb", PickerCopyFormat::Rgb),
    ] {
        let s = parse(&format!("[screenshots]\npicker_copy_format = \"{wire}\"\n")).unwrap();
        assert_eq!(s.screenshots.picker_copy_format, want);
    }

    for (wire, want) in [
        ("off", MagnifierMode::Off),
        ("ctrl", MagnifierMode::Ctrl),
        ("auto", MagnifierMode::Auto),
    ] {
        let s = parse(&format!(
            "[screenshots]\nselection_magnifier = \"{wire}\"\n"
        ))
        .unwrap();
        assert_eq!(s.screenshots.selection_magnifier, want);
    }

    for (wire, want) in [
        ("last", StartTool::Last),
        ("select", StartTool::Select),
        ("pen", StartTool::Pen),
        ("highlighter", StartTool::Highlighter),
        ("shapes", StartTool::Shapes),
        ("blur", StartTool::Blur),
    ] {
        let s = parse(&format!("[screenshots]\nstart_tool = \"{wire}\"\n")).unwrap();
        assert_eq!(s.screenshots.start_tool, want);
    }

    for (wire, want) in [
        ("select", ToolName::Select),
        ("pen", ToolName::Pen),
        ("highlighter", ToolName::Highlighter),
        ("shapes", ToolName::Shapes),
        ("blur", ToolName::Blur),
    ] {
        let s = parse(&format!("[screenshots]\nlast_tool = \"{wire}\"\n")).unwrap();
        assert_eq!(s.screenshots.last_tool, want);
        assert_eq!(want.as_str(), wire);
    }

    for (wire, want) in [("review", AfterStop::Review), ("notify", AfterStop::Notify)] {
        let s = parse(&format!("[recording]\nafter_stop = \"{wire}\"\n")).unwrap();
        assert_eq!(s.recording.after_stop, want);
    }

    for (wire, want) in [
        ("indicator", GameHudMode::Indicator),
        ("toast", GameHudMode::Toast),
        ("off", GameHudMode::Off),
    ] {
        let s = parse(&format!("[recording]\ngame_hud = \"{wire}\"\n")).unwrap();
        assert_eq!(s.recording.game_hud, want);
    }

    // Round-trip a non-default Settings through to_toml -> parse.
    let mut custom = Settings::default();
    custom.general.first_run_done = true;
    custom.shortcuts.take_window_key = false;
    custom.shortcuts.extra_screenshot = Some("Ctrl+Alt+F8".parse::<Shortcut>().unwrap());
    custom.recording.game_hud = GameHudMode::Off;
    custom.recording.game_always_save = false;
    let rendered = to_toml(&custom);
    assert_eq!(parse(&rendered), Ok(custom));
}

#[test]
fn v080_settings_fixture_defaults_take_window_key_on_and_round_trips() {
    let v080_toml = r#"
[general]
start_at_sign_in = true
tray_icon = false
first_run_done = true
paused = false
online = "off"

[shortcuts]
screenshot = "Win+Shift+S"
record = "Win+Shift+R"
text_extractor = "Win+Shift+T"
color_picker = "Win+Shift+C"
take_screenshot_key = true
take_record_key = true
take_print_screen = true
print_screen_full_screen = false
take_text_key = true
take_picker_key = true
take_pin_clipboard_key = false
always_win_shift_s = false

[screenshots]
quick_markup = true
mode = "rectangle"
pointer = true
auto_save = false
"#;

    let parsed = parse(v080_toml).unwrap();
    assert!(parsed.shortcuts.take_window_key);
    assert!(parsed.screenshots.pointer);
    assert!(!parsed.screenshots.auto_save);

    // Serializing back writes take_window_key = true and parses identically.
    let rendered = to_toml(&parsed);
    assert!(rendered.contains("take_window_key = true"));
    assert_eq!(parse(&rendered), Ok(parsed.clone()));

    // Turning it off round-trips cleanly.
    let mut off = parsed;
    off.shortcuts.take_window_key = false;
    let off_toml = to_toml(&off);
    assert!(off_toml.contains("take_window_key = false"));
    assert_eq!(parse(&off_toml), Ok(off));
}
