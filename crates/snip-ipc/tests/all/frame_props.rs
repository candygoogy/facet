//! Properties of decoding and framing over arbitrary input.

use proptest::prelude::*;
use snip_ipc::{
    IpcError, MAX_FRAME, Protocol, Request, VideoProtocol, decode_reply, decode_request,
    encode_request, read_frame,
};
use snip_settings::ModeName;

fn mode() -> impl Strategy<Value = Option<ModeName>> {
    prop_oneof![
        Just(None),
        Just(Some(ModeName::Rectangle)),
        Just(Some(ModeName::Window)),
        Just(Some(ModeName::FullScreen)),
        Just(Some(ModeName::Freeform)),
    ]
}

fn request() -> impl Strategy<Value = Request> {
    prop_oneof![
        (mode(), prop_oneof![Just(0u8), Just(3), Just(5), Just(10)]).prop_map(
            |(mode, delay_seconds)| Request::Capture {
                mode,
                delay_seconds
            }
        ),
        Just(Request::TextExtractor),
        Just(Request::PinClipboard),
        mode().prop_map(|mode| Request::Record { mode }),
        Just(Request::Pause),
        Just(Request::Resume),
        Just(Request::Quit),
        Just(Request::SettingsChanged),
        any::<bool>().prop_map(|on| Request::Screenclip { on }),
        Just(Request::Status),
        Just(Request::FirstNotification),
    ]
}

/// Yields its bytes, and counts how many it handed out.
struct Counting<'a>(&'a [u8], usize);

impl std::io::Read for Counting<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.0.len().min(buf.len());
        buf[..n].copy_from_slice(&self.0[..n]);
        self.0 = &self.0[n..];
        self.1 += n;
        Ok(n)
    }
}

proptest! {
    #[test]
    fn decoders_never_panic(bytes in proptest::collection::vec(any::<u8>(), 0..512)) {
        let _ = decode_request(&bytes);
        let _ = decode_reply(&bytes);
        let _ = VideoProtocol::decode_request(&bytes);
        let _ = VideoProtocol::decode_reply(&bytes);
    }

    #[test]
    fn read_frame_reads_exactly_its_frame(
        bytes in proptest::collection::vec(any::<u8>(), 0..512),
        len in prop_oneof![any::<u32>(), 0u32..600],
    ) {
        let mut input = len.to_le_bytes().to_vec();
        input.extend_from_slice(&bytes);
        let mut r = Counting(&input, 0);
        let got = read_frame(&mut r);
        let len = len as usize;
        if len > MAX_FRAME {
            // Refused from the length alone: nothing of the body is read or allocated.
            prop_assert_eq!(got, Err(IpcError::TooLarge));
            prop_assert!(r.1 <= 4, "read past the length of an oversized frame");
        } else if bytes.len() < len {
            prop_assert_eq!(got, Err(IpcError::Truncated));
        } else {
            prop_assert_eq!(got, Ok(bytes[..len].to_vec()));
        }
    }

    #[test]
    fn requests_round_trip(r in request()) {
        let bytes = encode_request(&r);
        let body = read_frame(&mut bytes.as_slice()).unwrap_or_default();
        prop_assert_eq!(decode_request(&body), Ok(r));
    }
}

/// Small deterministic SplitMix64 generator for fast, reproducible invariant checks.
struct Rng(u64);

impl Rng {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn next_i64(&mut self) -> i64 {
        self.next_u64() as i64
    }

    fn next_u32(&mut self) -> u32 {
        self.next_u64() as u32
    }

    fn next_bool(&mut self) -> bool {
        self.next_u64() & 1 == 1
    }
}

#[test]
fn seeded_all_protocol_messages_round_trip_and_timestamps_never_overflow() {
    use snip_ipc::{
        Always, AudioChanges, AudioChoice, MicState, OpenFailure, PixelRect, RecState, RecordJob,
        RecordingAudio, Reply, StopReason, Target, VideoReply, VideoRequest, clip_path_allowed,
        encode_reply, validate,
    };
    use std::path::{Path, PathBuf};

    let seed = 0xF00D_CAFE_2026_1229u64;
    let mut rng = Rng(seed);
    let modes = [
        None,
        Some(ModeName::Rectangle),
        Some(ModeName::Window),
        Some(ModeName::FullScreen),
        Some(ModeName::Freeform),
    ];
    let delays = [0u8, 3, 5, 10];
    let stops = [
        StopReason::User,
        StopReason::TargetClosed,
        StopReason::TooSmall,
        StopReason::DisplayLost,
        StopReason::DiskFull,
        StopReason::WriteFailed,
        StopReason::EncoderFailed,
        StopReason::HelperCrashed,
        StopReason::NoMediaFeatures,
    ];
    let mics = [
        MicState::On,
        MicState::Off,
        MicState::Missing,
        MicState::Blocked,
    ];

    let mut always_states = std::collections::HashSet::new();
    let mut open_failures = std::collections::HashSet::new();
    for case in 0..256usize {
        // 1. Timestamps: `turned_on_too_long_ago` and `update::remaining` never panic on any i64.
        let at = match case {
            0 => i64::MIN,
            1 => i64::MAX,
            2 => 0,
            3 => -1,
            _ => rng.next_i64(),
        };
        let changes = AudioChanges {
            microphone: Some(AudioChoice {
                value: rng.next_bool(),
                at,
            }),
            system_sound: rng.next_bool().then(|| AudioChoice {
                value: rng.next_bool(),
                at: rng.next_i64(),
            }),
        };
        let _ = changes.turned_on_too_long_ago();
        assert!(
            !changes.turned_off().turned_on_too_long_ago(),
            "seed={seed:#x} case={case}: turned_off must never report turned_on_too_long_ago"
        );
        let rem = snip_ipc::update::remaining(at);
        if at <= 0 {
            assert_eq!(
                rem, None,
                "seed={seed:#x} case={case}: non-positive sent={at}"
            );
        }
        if let Some(d) = rem {
            assert!(
                d <= std::time::Duration::from_millis(1500),
                "seed={seed:#x} case={case}: remaining {d:?} > 1500ms"
            );
        }

        // 2. Every Core Request variant round-trips.
        let req = match case % 17 {
            0 => Request::Capture {
                mode: modes[rng.next_u32() as usize % modes.len()],
                delay_seconds: delays[rng.next_u32() as usize % delays.len()],
            },
            1 => Request::TextExtractor,
            2 => Request::PinClipboard,
            3 => Request::OpenPicture {
                path: format!(r"D:\Shots\pic_{case}_{}.png", rng.next_u32()),
            },
            4 => Request::OpenClipboard {
                sequence: rng.next_u32(),
            },
            5 => Request::Record {
                mode: modes[rng.next_u32() as usize % modes.len()],
            },
            6 => Request::Pause,
            7 => Request::Resume,
            8 => Request::Quit,
            9 => Request::PrepareUpdate {
                quit: rng.next_bool(),
                sent: at,
            },
            10 => Request::SettingsChanged,
            11 => Request::Screenclip {
                on: rng.next_bool(),
            },
            12 => Request::Status,
            13 => Request::SettingsStatus(changes),
            14 => Request::FirstNotification,
            15 => Request::OpenWithStatus {
                retry: rng.next_bool(),
            },
            _ => Request::RecordingState {
                state: RecState::Finished {
                    job_id: rng.next_bool().then(|| format!("s-clip-id-{case}")),
                    path: PathBuf::from(format!(r"D:\Videos\clip_{case}.mp4")),
                    duration_ms: rng.next_u64(),
                    stopped: stops[case % stops.len()],
                    without_sound: rng.next_bool(),
                    thumbnail: rng.next_bool().then(|| PathBuf::from(r"D:\Data\t.png")),
                    opened: rng.next_bool(),
                },
            },
        };
        let wire = encode_request(&req);
        let body = read_frame(&mut wire.as_slice())
            .unwrap_or_else(|e| panic!("seed={seed:#x} case={case} read_frame req: {e:?}"));
        assert_eq!(
            decode_request(&body),
            Ok(req),
            "seed={seed:#x} case={case} core request roundtrip"
        );

        // 3. Every Core Reply variant round-trips.
        // Each reply kind gets one turn per group of five. Cycle its nested values
        // independently of the remainder that selected the reply itself.
        let turn = case / 5;
        let reply = match case % 5 {
            0 => Reply::Ok,
            1 => Reply::Status {
                audio: rng.next_bool().then(|| RecordingAudio {
                    microphone: rng.next_bool(),
                    system_sound: rng.next_bool(),
                }),
                paused: rng.next_bool(),
                recording: rng.next_bool(),
                hook_alive: rng.next_bool(),
                version: format!("0.9.{case}"),
                always: match turn % 4 {
                    0 => Always::Off,
                    1 => Always::On,
                    2 => Always::NeedsUserStep {
                        step: "open".into(),
                    },
                    _ => Always::Failed {
                        why: "denied".into(),
                    },
                },
                failed_shortcuts: vec!["PrtScn".into()],
                first_run_done: rng.next_bool(),
            },
            2 => Reply::Refused {
                reason: format!("reason-{case}"),
            },
            3 => {
                use snip_ipc::OpenWithState::*;
                Reply::OpenWith {
                    state: [On, Off, Pending, Failed, Unavailable][turn % 5],
                }
            }
            _ => Reply::OpenFailed {
                error: match turn % 8 {
                    0 => OpenFailure::UnsupportedKind,
                    1 => OpenFailure::MissingWebpCodec,
                    2 => OpenFailure::NotFound,
                    3 => OpenFailure::Unavailable,
                    4 => OpenFailure::ClipboardChanged,
                    5 => OpenFailure::Broken,
                    6 => OpenFailure::TooLarge {
                        width: rng.next_u32(),
                        height: rng.next_u32(),
                    },
                    _ => OpenFailure::NoClipboardPicture,
                },
            },
        };
        match &reply {
            Reply::Status { always, .. } => {
                always_states.insert(std::mem::discriminant(always));
            }
            Reply::OpenFailed { error } => {
                open_failures.insert(std::mem::discriminant(error));
            }
            _ => {}
        }
        let wire = encode_reply(&reply);
        let body = read_frame(&mut wire.as_slice())
            .unwrap_or_else(|e| panic!("seed={seed:#x} case={case} read_frame reply: {e:?}"));
        assert_eq!(
            decode_reply(&body),
            Ok(reply),
            "seed={seed:#x} case={case} core reply roundtrip"
        );

        // 4. VideoRequest / VideoReply and path validation over seeded inputs.
        let vreq = match case % 6 {
            0 => VideoRequest::Start {
                job: RecordJob {
                    target: Target::Zone {
                        monitor: PixelRect {
                            left: -1920,
                            top: -1080,
                            right: 1920,
                            bottom: 1080,
                        },
                        rect: PixelRect {
                            left: -500,
                            top: -400,
                            right: 500,
                            bottom: 400,
                        },
                    },
                    fps: if rng.next_bool() { 60 } else { 30 },
                    system_sound: rng.next_bool(),
                    microphone: rng.next_bool(),
                    pointer: rng.next_bool(),
                    countdown: rng.next_bool(),
                    out_path: PathBuf::from(format!(r"D:\Videos\clip_{case}.mp4")),
                    thumbnail_path: PathBuf::from(format!(r"D:\Data\thumb_{case}.png")),
                    review: rng.next_bool(),
                    from_start_bar: rng.next_bool(),
                    bar_reveal_delay_ms: rng.next_u32() % 500,
                    quiet_game: rng.next_bool(),
                },
            },
            1 => VideoRequest::SetSound {
                system_sound: rng.next_bool(),
                microphone: rng.next_bool(),
            },
            2 => VideoRequest::OpenClip {
                path: PathBuf::from(format!(r"D:\Videos\clip_{case}.mp4")),
            },
            3 => VideoRequest::Expect {
                target: Target::Window {
                    hwnd: rng.next_u64(),
                    bounds: PixelRect {
                        left: 0,
                        top: 0,
                        right: 400,
                        bottom: 300,
                    },
                },
                fps: 30,
            },
            4 => VideoRequest::CancelExpect,
            _ => VideoRequest::Report,
        };
        let raw = serde_json::to_vec(&vreq).unwrap();
        assert_eq!(
            VideoProtocol::decode_request(&raw),
            Ok(vreq.clone()),
            "seed={seed:#x} case={case} video request roundtrip"
        );
        if let VideoRequest::Start { job } = &vreq {
            assert_eq!(
                validate(job, Path::new(r"D:\Videos"), Path::new(r"D:\Data")),
                Ok(()),
                "seed={seed:#x} case={case} valid job must validate"
            );
        }

        let vrep = VideoReply::State {
            state: RecState::Recording {
                elapsed_ms: rng.next_u64(),
                mic: mics[case % mics.len()],
            },
        };
        let raw = serde_json::to_vec(&vrep).unwrap();
        assert_eq!(
            VideoProtocol::decode_reply(&raw),
            Ok(vrep),
            "seed={seed:#x} case={case} video reply roundtrip"
        );

        // Adversarial characters in clip_path_allowed are always rejected.
        let bad_chars = ['"', '<', '>', '|', '*', '?', ':', '\0', '\x01', '\x1f'];
        let bad_ch = bad_chars[case % bad_chars.len()];
        let evil = format!(r"D:\Videos\clip_{case}{bad_ch}x.mp4");
        assert!(
            !clip_path_allowed(Path::new(&evil), Path::new(r"D:\Videos")),
            "seed={seed:#x} case={case} illegal char {bad_ch:?} must be rejected"
        );
    }
    assert_eq!((always_states.len(), open_failures.len()), (4, 8));
}
