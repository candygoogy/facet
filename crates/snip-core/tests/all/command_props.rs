//! Property tests for `facet.exe` command-line and `ms-screenclip:` URI parsing
//! (`snip_core::parse_command`).

use proptest::prelude::*;
use snip_core::{Command, name_from_mode, parse_command};
use snip_geometry::Mode;
use snip_settings::ModeName;
use snip_win::screenclip::{ClipKind, ClipRequest, parse_screenclip_uri};

fn mode_strategy() -> impl Strategy<Value = Mode> {
    prop_oneof![
        Just(Mode::Rectangle),
        Just(Mode::Window),
        Just(Mode::FullScreen),
        Just(Mode::Freeform),
    ]
}

fn mode_text(m: Mode) -> &'static str {
    match m {
        Mode::Rectangle => "rectangle",
        Mode::Window => "window",
        Mode::FullScreen => "full-screen",
        Mode::Freeform => "freeform",
    }
}

fn valid_delay() -> impl Strategy<Value = u8> {
    prop_oneof![Just(3u8), Just(5), Just(10)]
}

fn any_arg_token() -> impl Strategy<Value = String> {
    prop_oneof![
        prop::sample::select(vec![
            "capture",
            "record",
            "pause",
            "resume",
            "quit",
            "home",
            "settings",
            "uninstall-cleanup",
            "screenclip",
            "on",
            "off",
            "status",
            "--uri",
            "--delay",
            "-ToastActivated",
            "-Embedding",
            "/Embedding",
            "rectangle",
            "window",
            "full-screen",
            "freeform",
            "3",
            "5",
            "10",
            "0",
            "99",
            "ms-screenclip:///?source=HotKey",
            "ms-screenclip://capture/video?delayInSeconds=5",
            "ms-screenclip://discover?clippingMode=Window",
        ])
        .prop_map(str::to_owned),
        "ms-screenclip:\\PC{0,24}",
        "\\PC{0,24}",
    ]
}

fn valid_command_and_args() -> impl Strategy<Value = (Command, Vec<String>)> {
    // The fixed commands are checked exhaustively in command.rs.
    let capture = (
        prop::option::of(mode_strategy()),
        prop::option::of(valid_delay()),
        any::<bool>(),
    )
        .prop_map(|(mode, delay, delay_first)| {
            let mut args = vec!["capture".to_owned()];
            let push_mode = |v: &mut Vec<String>| {
                if let Some(m) = mode {
                    v.push(mode_text(m).to_owned());
                }
            };
            let push_delay = |v: &mut Vec<String>| {
                if let Some(d) = delay {
                    v.push("--delay".to_owned());
                    v.push(d.to_string());
                }
            };
            if delay_first {
                push_delay(&mut args);
                push_mode(&mut args);
            } else {
                push_mode(&mut args);
                push_delay(&mut args);
            }
            (Command::Capture { mode, delay }, args)
        });

    let record_mode = prop_oneof![
        Just(None),
        Just(Some(Mode::Rectangle)),
        Just(Some(Mode::Window)),
        Just(Some(Mode::FullScreen)),
    ];
    let record = record_mode.prop_map(|m| {
        let mut args = vec!["record".to_owned()];
        if let Some(mode) = m {
            args.push(mode_text(mode).to_owned());
        }
        (
            Command::Record {
                mode: m.map(name_from_mode),
            },
            args,
        )
    });

    let link = (
        prop_oneof![
            Just((ClipKind::Screenshot, "ms-screenclip://capture/image")),
            Just((ClipKind::Recording, "ms-screenclip://capture/video")),
            Just((ClipKind::Other, "ms-screenclip://discover")),
        ],
        prop::option::of(mode_strategy()),
        prop_oneof![Just(0u8), Just(3), Just(5), Just(10)],
        any::<bool>(),
    )
        .prop_map(|((kind, base), mode, delay, use_flag)| {
            let mut params = Vec::new();
            if let Some(m) = mode {
                let name = match m {
                    Mode::Rectangle => "rectangle",
                    Mode::Window => "window",
                    Mode::FullScreen => "fullscreen",
                    Mode::Freeform => "freeform",
                };
                params.push(format!("clippingMode={name}"));
            }
            if delay > 0 {
                params.push(format!("delayInSeconds={delay}"));
            }
            let uri = if params.is_empty() {
                base.to_owned()
            } else {
                format!("{base}?{}", params.join("&"))
            };
            let args = if use_flag {
                vec!["--uri".to_owned(), uri]
            } else {
                vec![uri]
            };
            let cmd = Command::Link(ClipRequest {
                kind,
                shortcut: None,
                mode: mode.map(name_from_mode),
                delay_seconds: delay,
            });
            (cmd, args)
        });

    prop_oneof![capture, record, link]
}

fn flip_ascii_case(s: &str, mask: u32) -> String {
    s.chars()
        .enumerate()
        .map(|(i, c)| {
            if (mask >> (i % 32)) & 1 == 1 {
                c.to_ascii_uppercase()
            } else {
                c.to_ascii_lowercase()
            }
        })
        .collect()
}

proptest! {
    /// Valid commands round-trip cleanly through `parse_command`, and `capture` flag order
    /// (`mode` vs `--delay`) is commutative.
    #[test]
    fn valid_commands_round_trip_and_capture_flags_commute(
        (cmd, args) in valid_command_and_args(),
        mode in mode_strategy(),
        delay in valid_delay(),
    ) {
        prop_assert_eq!(parse_command(&args), Ok(cmd));

        let a = vec![
            "capture".to_owned(),
            mode_text(mode).to_owned(),
            "--delay".to_owned(),
            delay.to_string(),
        ];
        let b = vec![
            "capture".to_owned(),
            "--delay".to_owned(),
            delay.to_string(),
            mode_text(mode).to_owned(),
        ];
        let expected = Command::Capture {
            mode: Some(mode),
            delay: Some(delay),
        };
        prop_assert_eq!(parse_command(&a), Ok(expected.clone()));
        prop_assert_eq!(parse_command(&b), Ok(expected));
    }

    /// Unknown words, invalid delays, duplicate flags, extra arguments, and
    /// non-`ms-screenclip:` URIs return `Err` cleanly.
    #[test]
    fn malformed_and_unknown_inputs_return_err(
        bad_word in "[a-zA-Z0-9_./:-]{1,20}",
        bad_delay in any::<u16>().prop_filter("not 3/5/10", |n| !matches!(n, 3 | 5 | 10)),
        mode1 in mode_strategy(),
        mode2 in mode_strategy(),
        delay1 in valid_delay(),
        delay2 in valid_delay(),
        single_cmd in prop::sample::select(vec![
            "pause", "resume", "quit", "home", "settings", "uninstall-cleanup",
        ]),
    ) {
        let is_known_single = matches!(
            bad_word.as_str(),
            "pause"
                | "resume"
                | "quit"
                | "home"
                | "settings"
                | "uninstall-cleanup"
                | "capture"
                | "record"
                | "-ToastActivated"
        ) || bad_word
            .get(..14)
            .is_some_and(|h| h.eq_ignore_ascii_case("ms-screenclip:"));
        if !is_known_single {
            prop_assert!(parse_command(std::slice::from_ref(&bad_word)).is_err());
        }

        // Invalid --delay value.
        prop_assert!(
            parse_command(&[
                "capture".to_owned(),
                "--delay".to_owned(),
                bad_delay.to_string(),
            ])
            .is_err()
        );
        // Duplicate --delay or duplicate mode.
        prop_assert!(
            parse_command(&[
                "capture".to_owned(),
                "--delay".to_owned(),
                delay1.to_string(),
                "--delay".to_owned(),
                delay2.to_string(),
            ])
            .is_err()
        );
        prop_assert!(
            parse_command(&[
                "capture".to_owned(),
                mode_text(mode1).to_owned(),
                mode_text(mode2).to_owned(),
            ])
            .is_err()
        );
        // Extra argument on single-word command.
        prop_assert!(parse_command(&[single_cmd.to_owned(), bad_word.clone()]).is_err());
        // `--uri` with a non-ms-screenclip link is always rejected.
        if !bad_word
            .trim()
            .get(..14)
            .is_some_and(|h| h.eq_ignore_ascii_case("ms-screenclip:"))
        {
            prop_assert!(parse_command(&["--uri".to_owned(), bad_word]).is_err());
        }
    }
}
