//! Generators shared by the property tests.
#![allow(dead_code)]

use proptest::prelude::*;
use snip_settings::{
    AfterStop, GameHudMode, General, ImageFormat, Key, MagnifierMode, ModeName, Notification,
    Online, PickerCopyFormat, Recording, RectangleZones, Screenshots, Settings, Shortcut,
    Shortcuts, StartTool, TextRecognition, ToolName, ZonesLight,
};

pub fn key() -> impl Strategy<Value = Key> {
    prop_oneof![
        (b'A'..=b'Z').prop_map(|b| Key::Letter(char::from(b))),
        (0u8..=9).prop_map(Key::Digit),
        (1u8..=24).prop_map(Key::F),
        Just(Key::PrintScreen),
    ]
}

/// Valid shortcuts only: a letter or digit always gets at least one modifier.
pub fn shortcut() -> impl Strategy<Value = Shortcut> {
    (any::<[bool; 4]>(), key()).prop_map(|([ctrl, alt, shift, win], key)| {
        let alone = !(ctrl || alt || shift || win);
        let needs_modifier = matches!(key, Key::Letter(_) | Key::Digit(_));
        Shortcut {
            ctrl: ctrl || (alone && needs_modifier),
            alt,
            shift,
            win,
            key,
        }
    })
}

pub fn general() -> impl Strategy<Value = General> {
    (
        any::<[bool; 4]>(),
        prop_oneof![Just(Online::Ask), Just(Online::Off), Just(Online::On)],
        "[0-9.]{0,8}",
    )
        .prop_map(
            |([start_at_sign_in, tray_icon, first_run_done, paused], online, update_not_now)| {
                General {
                    start_at_sign_in,
                    tray_icon,
                    first_run_done,
                    paused,
                    online,
                    update_not_now,
                }
            },
        )
}

pub fn shortcuts() -> impl Strategy<Value = Shortcuts> {
    (
        (shortcut(), shortcut(), shortcut(), shortcut()),
        any::<[bool; 8]>(),
        proptest::option::of(shortcut()),
        proptest::option::of(shortcut()),
        proptest::option::of(shortcut()),
    )
        .prop_map(
            |(
                (screenshot, record, text_extractor, color_picker),
                [a, b, c, d, e, f, g, h],
                extra_screenshot,
                extra_record,
                pin_clipboard,
            )| {
                Shortcuts {
                    screenshot,
                    record,
                    text_extractor,
                    color_picker,
                    take_screenshot_key: a,
                    take_record_key: b,
                    take_print_screen: c,
                    print_screen_full_screen: f,
                    take_text_key: e,
                    take_picker_key: g,
                    take_pin_clipboard_key: h,
                    always_win_shift_s: d,
                    extra_screenshot,
                    extra_record,
                    pin_clipboard,
                }
            },
        )
}

pub fn magnifier_mode() -> impl Strategy<Value = MagnifierMode> {
    prop_oneof![
        Just(MagnifierMode::Off),
        Just(MagnifierMode::Ctrl),
        Just(MagnifierMode::Auto),
    ]
}

pub fn picker_format() -> impl Strategy<Value = PickerCopyFormat> {
    prop_oneof![
        Just(PickerCopyFormat::Last),
        Just(PickerCopyFormat::Hex),
        Just(PickerCopyFormat::Rgb),
    ]
}

pub fn screenshots() -> impl Strategy<Value = Screenshots> {
    (
        (any::<[bool; 10]>(), picker_format()),
        (magnifier_mode(), any::<bool>(), any::<u8>(), any::<bool>()),
        prop_oneof![
            Just(ModeName::Rectangle),
            Just(ModeName::Window),
            Just(ModeName::FullScreen),
            Just(ModeName::Freeform),
        ],
        any::<String>(),
        prop_oneof![Just(ImageFormat::Png), Just(ImageFormat::Jpg)],
        1u8..=30,
        (start_tool(), tool_name()),
        (
            prop_oneof![Just(Notification::Windows), Just(Notification::Card)],
            prop_oneof![
                Just(RectangleZones::Parts),
                Just(RectangleZones::Windows),
                Just(RectangleZones::Off),
            ],
            prop_oneof![Just(ZonesLight::Settled), Just(ZonesLight::Always)],
            any::<u8>(),
            any::<u8>(),
        ),
        #[cfg(feature = "scrolling")]
        (any::<bool>(), any::<u8>(), 2_000u32..=100_000),
        #[cfg(not(feature = "scrolling"))]
        Just(()),
    )
        .prop_map(
            |(
                (
                    [
                        quick_markup,
                        auto_save,
                        preview,
                        preview_errors,
                        sound,
                        copied_toast,
                        auto_copy_edits,
                        picker_copy_on_click,
                        unified_overlay,
                        magnetic_edges,
                    ],
                    picker_copy_format,
                ),
                (selection_magnifier, magnifier_slow_pointer, magnifier_hint_shown, pins),
                mode,
                folder,
                format,
                preview_seconds,
                (start_tool, last_tool),
                (notification, rectangle_zones, zones_light, zones_hint_shown, pin_hint_shown),
                _scroll_options,
            )| Screenshots {
                quick_markup,
                mode,
                #[cfg(feature = "scrolling")]
                scrolling: _scroll_options.0,
                #[cfg(feature = "scrolling")]
                scroll_hint_shown: _scroll_options.1,
                auto_save,
                folder,
                format,
                preview_seconds,
                preview,
                preview_errors,
                notification,
                sound,
                copied_toast,
                auto_copy_edits,
                picker_copy_on_click,
                picker_copy_format,
                selection_magnifier,
                magnifier_slow_pointer,
                magnifier_hint_shown,
                start_tool,
                last_tool,
                unified_overlay,
                magnetic_edges,
                rectangle_zones,
                zones_light,
                zones_hint_shown,
                pin_hint_shown,
                pins,
                #[cfg(feature = "scrolling")]
                scroll_max_height: _scroll_options.2,
            },
        )
}

pub fn tool_name() -> impl Strategy<Value = ToolName> {
    prop_oneof![
        Just(ToolName::Select),
        Just(ToolName::Pen),
        Just(ToolName::Highlighter),
        Just(ToolName::Shapes),
        Just(ToolName::Blur),
    ]
}

pub fn start_tool() -> impl Strategy<Value = StartTool> {
    prop_oneof![
        Just(StartTool::Last),
        Just(StartTool::Select),
        Just(StartTool::Pen),
        Just(StartTool::Highlighter),
        Just(StartTool::Shapes),
        Just(StartTool::Blur),
    ]
}

pub fn recording() -> impl Strategy<Value = Recording> {
    (
        any::<[bool; 9]>(),
        prop_oneof![Just(30u8), Just(60u8)],
        any::<String>(),
        prop_oneof![Just(AfterStop::Review), Just(AfterStop::Notify)],
        prop_oneof![
            Just(GameHudMode::Indicator),
            Just(GameHudMode::Toast),
            Just(GameHudMode::Off),
        ],
    )
        .prop_map(
            |(
                [
                    enabled,
                    system_sound,
                    microphone,
                    pointer,
                    countdown,
                    auto_save,
                    game_mode,
                    game_sound_cue,
                    game_always_save,
                ],
                fps,
                folder,
                after_stop,
                game_hud,
            )| {
                Recording {
                    enabled,
                    fps,
                    system_sound,
                    microphone,
                    pointer,
                    countdown,
                    auto_save,
                    folder,
                    after_stop,
                    game_mode,
                    game_hud,
                    game_sound_cue,
                    game_always_save,
                }
            },
        )
}

pub fn settings() -> impl Strategy<Value = Settings> {
    (
        general(),
        shortcuts(),
        screenshots(),
        recording(),
        any::<[bool; 4]>(),
    )
        .prop_map(
            |(general, shortcuts, screenshots, recording, [enabled, auto_copy, one_line, pen])| {
                Settings {
                    general,
                    shortcuts,
                    screenshots,
                    recording,
                    text: TextRecognition {
                        enabled,
                        extractor_auto_copy: auto_copy,
                        extractor_remove_line_breaks: one_line,
                        pen_hides_words: pen,
                    },
                }
            },
        )
}
