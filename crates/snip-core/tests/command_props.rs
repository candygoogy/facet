//! Property tests for `facet.exe` command-line and `ms-screenclip:` URI parsing
//! (`snip_core::parse_command`).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::time::{Duration, Instant};

use proptest::prelude::*;
use snip_core::{
    Command, LINK_ECHO, Switch, UiWindow, link_is_echo, mode_from_name, name_from_mode,
    parse_command,
};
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
    let simple = prop_oneof![
        Just((Command::Start, vec![])),
        Just((Command::Start, vec!["-ToastActivated".to_owned()])),
        Just((
            Command::Start,
            vec!["-ToastActivated".to_owned(), "-Embedding".to_owned()],
        )),
        Just((
            Command::Start,
            vec!["-ToastActivated".to_owned(), "/Embedding".to_owned()],
        )),
        Just((Command::Pause, vec!["pause".to_owned()])),
        Just((Command::Resume, vec!["resume".to_owned()])),
        Just((Command::Quit, vec!["quit".to_owned()])),
        Just((Command::Window(UiWindow::Home), vec!["home".to_owned()])),
        Just((
            Command::Window(UiWindow::Settings),
            vec!["settings".to_owned()],
        )),
        Just((
            Command::UninstallCleanup,
            vec!["uninstall-cleanup".to_owned()],
        )),
        Just((
            Command::Screenclip(Switch::On),
            vec!["screenclip".to_owned(), "on".to_owned()],
        )),
        Just((
            Command::Screenclip(Switch::Off),
            vec!["screenclip".to_owned(), "off".to_owned()],
        )),
        Just((
            Command::Screenclip(Switch::Status),
            vec!["screenclip".to_owned(), "status".to_owned()],
        )),
    ];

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
                mode: mode.map(name_from_mode),
                delay_seconds: delay,
            });
            (cmd, args)
        });

    prop_oneof![simple, capture, record, link]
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
    /// `parse_command` never panics on arbitrary argument vectors, and every accepted command
    /// obeys the domain constraints on delays and recording modes.
    #[test]
    fn parse_command_never_panics_and_enforces_domain_constraints(
        args in prop::collection::vec(any_arg_token(), 0..=8),
    ) {
        if let Ok(cmd) = parse_command(&args) {
            match cmd {
                Command::Capture { delay: Some(d), .. } => {
                    prop_assert!([3, 5, 10].contains(&d), "invalid capture delay {d}");
                }
                Command::Record { mode: Some(m) } => {
                    prop_assert_ne!(m, ModeName::Freeform, "record must not allow freeform");
                }
                Command::Link(req) => {
                    prop_assert!(
                        [0, 3, 5, 10].contains(&req.delay_seconds),
                        "invalid link delay {}",
                        req.delay_seconds
                    );
                }
                _ => {}
            }
        }
    }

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
        prop_assert_eq!(parse_command(&a), parse_command(&b));
        prop_assert_eq!(
            parse_command(&a),
            Ok(Command::Capture {
                mode: Some(mode),
                delay: Some(delay),
            })
        );
    }

    /// Unknown words, invalid delays, duplicate flags, extra arguments, `record freeform`, and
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
        // `record freeform` is always rejected.
        prop_assert!(parse_command(&["record".to_owned(), "freeform".to_owned()]).is_err());
        // `--uri` with a non-ms-screenclip link is always rejected.
        if !bad_word
            .trim()
            .get(..14)
            .is_some_and(|h| h.eq_ignore_ascii_case("ms-screenclip:"))
        {
            prop_assert!(parse_command(&["--uri".to_owned(), bad_word]).is_err());
        }
    }

    /// `--uri ms-screenclip:...` and bare `ms-screenclip:...` with arbitrary query parameters and
    /// fragments never panic, parse only valid delays/modes, ignore `#fragment`, and agree across
    /// both invocation styles.
    #[test]
    fn screenclip_uri_with_arbitrary_query_params_is_safe_and_consistent(
        case_mask in any::<u32>(),
        host in prop_oneof![
            Just(String::new()),
            Just("capture/image".to_owned()),
            Just("capture/video".to_owned()),
            Just("discover".to_owned()),
            Just("DISCOVER".to_owned()),
            "[a-zA-Z0-9/_-]{0,16}",
        ],
        query_parts in prop::collection::vec(
            prop_oneof![
                prop::sample::select(vec![
                    "rectangle",
                    "window",
                    "fullscreen",
                    "freeform",
                    "clippingMode=Rectangle",
                    "clippingMode=Window",
                    "clippingMode=Freeform",
                    "clippingMode=FullScreen",
                    "clippingMode=Invalid",
                    "delayInSeconds=3",
                    "delayInSeconds=5",
                    "delayInSeconds=10",
                    "delayInSeconds=0",
                    "delayInSeconds=7",
                    "delayInSeconds=abc",
                    "source=HotKey",
                    "source=TextExtractorHotKey",
                    "source=ScreenRecorderHotKey",
                    "type=recording",
                    "type=textExtractor",
                    "unknown=1",
                ])
                .prop_map(str::to_owned),
                "[a-zA-Z0-9_%-]{0,10}=[a-zA-Z0-9_%-]{0,10}",
            ],
            0..=10,
        ),
        fragment in "[a-zA-Z0-9?&=_-]{0,16}",
    ) {
        let scheme = flip_ascii_case("ms-screenclip:", case_mask);
        let query = query_parts.join("&");
        let base_uri = if query.is_empty() {
            format!("{scheme}//{host}")
        } else {
            format!("{scheme}//{host}?{query}")
        };
        let with_frag = format!("{base_uri}#{fragment}");

        let via_flag = parse_command(&["--uri".to_owned(), base_uri.clone()]);
        let via_bare = parse_command(std::slice::from_ref(&base_uri));
        let via_frag = parse_command(&["--uri".to_owned(), with_frag]);

        prop_assert_eq!(via_flag.clone(), via_bare);
        prop_assert_eq!(via_flag.clone(), via_frag);

        let Ok(Command::Link(req)) = via_flag else {
            return Err(TestCaseError::fail(format!(
                "expected Ok(Command::Link) for {base_uri:?}, got {via_flag:?}"
            )));
        };
        prop_assert_eq!(parse_screenclip_uri(&base_uri), Some(req));
        prop_assert!([0, 3, 5, 10].contains(&req.delay_seconds));

        let first_seg = host.split('/').find(|s| !s.is_empty()).unwrap_or("");
        if first_seg.eq_ignore_ascii_case("discover") {
            prop_assert_eq!(req.kind, ClipKind::Other);
        }
    }

    /// `mode_from_name`/`name_from_mode` form a bijection, and `link_is_echo` matches the exact
    /// `LINK_ECHO` window.
    #[test]
    fn mode_bijection_and_link_echo_boundary(
        mode in mode_strategy(),
        dt_ms in 0u64..=1500,
    ) {
        prop_assert_eq!(mode_from_name(name_from_mode(mode)), mode);

        let t0 = Instant::now();
        prop_assert!(!link_is_echo(None, t0));
        let dt = Duration::from_millis(dt_ms);
        prop_assert_eq!(link_is_echo(Some(t0), t0 + dt), dt < LINK_ECHO);
    }
}
