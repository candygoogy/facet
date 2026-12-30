//! Wire-format contract tests for Core and helper IPC messages.
//!
//! Pins v0.1.3 JSON payloads so upgrades never break compatibility between peers, guards
//! against accidental serde tag or field renames, and verifies framed `[u32 LE][JSON]`
//! decoding and error reporting.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;

use serde_json::Value;
use snip_ipc::{
    Always, CoreProtocol, IpcError, MAX_FRAME, MicState, PixelRect, Protocol, RecState, RecordJob,
    Reply, Request, StopReason, Target, VideoProtocol, VideoReply, VideoRequest, decode_reply,
    decode_request, encode_reply, encode_request, read_frame,
};
use snip_settings::ModeName;

#[track_caller]
fn read_one(mut wire: &[u8]) -> Vec<u8> {
    let body = read_frame(&mut wire).unwrap();
    assert!(wire.is_empty(), "trailing bytes in a single frame");
    body
}

#[track_caller]
fn framed_body(raw: &str) -> Vec<u8> {
    let len = u32::try_from(raw.len()).unwrap();
    let mut wire = len.to_le_bytes().to_vec();
    wire.extend_from_slice(raw.as_bytes());
    let body = read_one(&wire);
    assert_eq!(body.as_slice(), raw.as_bytes());
    body
}

fn json(bytes: &[u8]) -> Value {
    serde_json::from_slice(bytes).unwrap()
}

// Reuse the wire fixtures in both directions. Compare the whole JSON value, independent
// of field order, and require the length prefix to cover exactly one message.
#[track_caller]
fn check_core_frame(frame: &[u8], raw: &str) -> Vec<u8> {
    let body = read_one(frame);
    assert_eq!(json(&body), json(raw.as_bytes()), "{raw}");
    body
}

#[test]
fn prepare_update_requires_an_explicit_quit_choice() {
    let request = Request::PrepareUpdate {
        quit: false,
        sent: 42,
    };
    let body = check_core_frame(
        &encode_request(&request),
        r#"{"type":"PrepareUpdate","quit":false,"sent":42}"#,
    );
    assert_eq!(decode_request(&body), Ok(request));
    assert!(decode_request(br#"{"type":"PrepareUpdate"}"#).is_err());
    assert!(decode_request(br#"{"type":"PrepareUpdate","sent":42}"#).is_err());
    assert!(decode_request(br#"{"type":"PrepareUpdate","quit":true}"#).is_err());
    for bad in [i64::MIN, 0, 1, i64::MAX] {
        assert!(snip_ipc::update::remaining(bad).is_none());
    }
}

#[test]
fn v013_core_requests_decode_to_expected_values() {
    let cases: [(&str, Request); 17] = [
        (
            r#"{"type":"Capture","mode":null,"delay_seconds":0}"#,
            Request::Capture {
                mode: None,
                delay_seconds: 0,
            },
        ),
        (
            r#"{"type":"Capture","mode":"rectangle","delay_seconds":3}"#,
            Request::Capture {
                mode: Some(ModeName::Rectangle),
                delay_seconds: 3,
            },
        ),
        (
            r#"{"type":"Capture","mode":"window","delay_seconds":5}"#,
            Request::Capture {
                mode: Some(ModeName::Window),
                delay_seconds: 5,
            },
        ),
        (
            r#"{"type":"Capture","mode":"full-screen","delay_seconds":10}"#,
            Request::Capture {
                mode: Some(ModeName::FullScreen),
                delay_seconds: 10,
            },
        ),
        (
            r#"{"type":"Capture","mode":"freeform","delay_seconds":0}"#,
            Request::Capture {
                mode: Some(ModeName::Freeform),
                delay_seconds: 0,
            },
        ),
        (r#"{"type":"TextExtractor"}"#, Request::TextExtractor),
        (r#"{"type":"PinClipboard"}"#, Request::PinClipboard),
        (
            r#"{"type":"Record","mode":null}"#,
            Request::Record { mode: None },
        ),
        (
            r#"{"type":"Record","mode":"window"}"#,
            Request::Record {
                mode: Some(ModeName::Window),
            },
        ),
        (r#"{"type":"Pause"}"#, Request::Pause),
        (r#"{"type":"Resume"}"#, Request::Resume),
        (r#"{"type":"Quit"}"#, Request::Quit),
        (r#"{"type":"SettingsChanged"}"#, Request::SettingsChanged),
        (
            r#"{"type":"Screenclip","on":true}"#,
            Request::Screenclip { on: true },
        ),
        (r#"{"type":"Status"}"#, Request::Status),
        (
            r#"{"type":"FirstNotification"}"#,
            Request::FirstNotification,
        ),
        (
            r#"{"type":"RecordingState","state":{"type":"Recording","elapsed_ms":4200,"mic":"On"}}"#,
            Request::RecordingState {
                state: RecState::Recording {
                    elapsed_ms: 4200,
                    mic: MicState::On,
                },
            },
        ),
    ];

    for (raw, expected) in cases {
        assert_eq!(
            CoreProtocol::decode_request(raw.as_bytes()),
            Ok(expected.clone()),
            "CoreProtocol::decode_request failed for {raw}"
        );
        let body = check_core_frame(&encode_request(&expected), raw);
        assert_eq!(
            decode_request(&body),
            Ok(expected),
            "decode_request failed for {raw}"
        );
    }
}

#[test]
fn settings_status_negotiates_audio_and_keeps_old_status_unchanged() {
    let old = r#"{"type":"Status","paused":false,"recording":false,"hook_alive":true,"version":"0.5.0","always":{"state":"Off"},"failed_shortcuts":[],"first_run_done":true}"#;
    let mut reply = decode_reply(old.as_bytes()).unwrap();
    assert!(matches!(reply, Reply::Status { audio: None, .. }));
    check_core_frame(&encode_reply(&reply), old);
    let request = Request::SettingsStatus(snip_ipc::AudioChanges {
        microphone: Some(snip_ipc::AudioChoice {
            value: false,
            at: i64::MAX,
        }),
        system_sound: None,
    });
    assert_eq!(
        decode_request(&read_one(&encode_request(&request))),
        Ok(request)
    );
    if let Reply::Status { audio, .. } = &mut reply {
        *audio = Some(snip_ipc::RecordingAudio {
            microphone: true,
            system_sound: false,
        });
    }
    assert_eq!(decode_reply(&read_one(&encode_reply(&reply))), Ok(reply));
}

#[test]
fn v013_core_replies_decode_to_expected_values() {
    let ready = |always| Reply::Status {
        audio: None,
        paused: false,
        recording: false,
        hook_alive: true,
        version: "0.1.3".to_owned(),
        always,
        failed_shortcuts: Vec::new(),
        first_run_done: true,
    };
    let cases: [(&str, Reply); 6] = [
        (r#"{"type":"Ok"}"#, Reply::Ok),
        (
            r#"{"type":"Refused","reason":"A recording is already running"}"#,
            Reply::Refused {
                reason: "A recording is already running".to_owned(),
            },
        ),
        (
            r#"{"type":"Status","paused":false,"recording":false,"hook_alive":true,"version":"0.1.3","always":{"state":"Off"},"failed_shortcuts":[],"first_run_done":true}"#,
            ready(Always::Off),
        ),
        (
            r#"{"type":"Status","paused":true,"recording":true,"hook_alive":false,"version":"0.1.3","always":{"state":"On"},"failed_shortcuts":["Win+Shift+S"],"first_run_done":false}"#,
            Reply::Status {
                audio: None,
                paused: true,
                recording: true,
                hook_alive: false,
                version: "0.1.3".to_owned(),
                always: Always::On,
                failed_shortcuts: vec!["Win+Shift+S".to_owned()],
                first_run_done: false,
            },
        ),
        (
            r#"{"type":"Status","paused":false,"recording":false,"hook_alive":true,"version":"0.1.3","always":{"state":"NeedsUserStep","step":"Choose Facet"},"failed_shortcuts":[],"first_run_done":true}"#,
            ready(Always::NeedsUserStep {
                step: "Choose Facet".to_owned(),
            }),
        ),
        (
            r#"{"type":"Status","paused":false,"recording":false,"hook_alive":true,"version":"0.1.3","always":{"state":"Failed","why":"access denied"},"failed_shortcuts":[],"first_run_done":true}"#,
            ready(Always::Failed {
                why: "access denied".to_owned(),
            }),
        ),
    ];

    for (raw, expected) in cases {
        assert_eq!(
            CoreProtocol::decode_reply(raw.as_bytes()),
            Ok(expected.clone()),
            "CoreProtocol::decode_reply failed for {raw}"
        );
        let body = check_core_frame(&encode_reply(&expected), raw);
        assert_eq!(
            decode_reply(&body),
            Ok(expected),
            "decode_reply failed for {raw}"
        );
    }
}

#[test]
fn v013_video_requests_decode_to_expected_values() {
    // v0.1.3 Start payload with Zone target (predates `quiet_game`).
    let v013_start_zone = r#"{
        "type": "Start",
        "job": {
            "target": {
                "type": "Zone",
                "monitor": {"left": 0, "top": 0, "right": 3840, "bottom": 2160},
                "rect": {"left": 100, "top": 200, "right": 1700, "bottom": 1100}
            },
            "fps": 60,
            "system_sound": true,
            "microphone": false,
            "pointer": true,
            "countdown": true,
            "out_path": "D:\\Videos\\Screen Recordings\\Clip.mp4",
            "thumbnail_path": "D:\\Data\\Facet\\thumb.png",
            "review": true,
            "from_start_bar": false,
            "bar_reveal_delay_ms": 180
        }
    }"#;

    // Older Start payload with Window target omitting all optional defaulted fields.
    let older_start_window = r#"{
        "type": "Start",
        "job": {
            "target": {
                "type": "Window",
                "hwnd": 424242,
                "bounds": {"left": -10, "top": 20, "right": 1270, "bottom": 740}
            },
            "fps": 30,
            "system_sound": false,
            "microphone": true,
            "pointer": false,
            "countdown": false,
            "out_path": "D:\\Videos\\Screen Recordings\\Win.mp4",
            "thumbnail_path": "D:\\Data\\Facet\\win.png"
        }
    }"#;

    let cases: [(&str, VideoRequest); 11] = [
        (
            v013_start_zone,
            VideoRequest::Start {
                job: RecordJob {
                    target: Target::Zone {
                        monitor: PixelRect {
                            left: 0,
                            top: 0,
                            right: 3840,
                            bottom: 2160,
                        },
                        rect: PixelRect {
                            left: 100,
                            top: 200,
                            right: 1700,
                            bottom: 1100,
                        },
                    },
                    fps: 60,
                    system_sound: true,
                    microphone: false,
                    pointer: true,
                    countdown: true,
                    out_path: PathBuf::from(r"D:\Videos\Screen Recordings\Clip.mp4"),
                    thumbnail_path: PathBuf::from(r"D:\Data\Facet\thumb.png"),
                    review: true,
                    from_start_bar: false,
                    bar_reveal_delay_ms: 180,
                    quiet_game: false,
                },
            },
        ),
        (
            older_start_window,
            VideoRequest::Start {
                job: RecordJob {
                    target: Target::Window {
                        hwnd: 424_242,
                        bounds: PixelRect {
                            left: -10,
                            top: 20,
                            right: 1270,
                            bottom: 740,
                        },
                    },
                    fps: 30,
                    system_sound: false,
                    microphone: true,
                    pointer: false,
                    countdown: false,
                    out_path: PathBuf::from(r"D:\Videos\Screen Recordings\Win.mp4"),
                    thumbnail_path: PathBuf::from(r"D:\Data\Facet\win.png"),
                    review: false,
                    from_start_bar: true,
                    bar_reveal_delay_ms: 0,
                    quiet_game: false,
                },
            },
        ),
        (r#"{"type":"Stop"}"#, VideoRequest::Stop),
        (r#"{"type":"PauseRecording"}"#, VideoRequest::PauseRecording),
        (
            r#"{"type":"ResumeRecording"}"#,
            VideoRequest::ResumeRecording,
        ),
        (r#"{"type":"Discard"}"#, VideoRequest::Discard),
        (
            r#"{"type":"SetSound","system_sound":true,"microphone":false}"#,
            VideoRequest::SetSound {
                system_sound: true,
                microphone: false,
            },
        ),
        (
            r#"{"type":"OpenClip","path":"D:\\Videos\\Screen Recordings\\Clip.mp4"}"#,
            VideoRequest::OpenClip {
                path: PathBuf::from(r"D:\Videos\Screen Recordings\Clip.mp4"),
            },
        ),
        (r#"{"type":"Finish"}"#, VideoRequest::Finish),
        (
            r#"{"type":"Expect","target":{"type":"Zone","monitor":{"left":0,"top":0,"right":3840,"bottom":2160},"rect":{"left":100,"top":200,"right":2664,"bottom":1756}},"fps":60}"#,
            VideoRequest::Expect {
                target: Target::Zone {
                    monitor: PixelRect {
                        left: 0,
                        top: 0,
                        right: 3840,
                        bottom: 2160,
                    },
                    rect: PixelRect {
                        left: 100,
                        top: 200,
                        right: 2664,
                        bottom: 1756,
                    },
                },
                fps: 60,
            },
        ),
        (r#"{"type":"CancelExpect"}"#, VideoRequest::CancelExpect),
    ];

    for (raw, expected) in cases {
        // A current peer can send extra defaulted fields that older peers omitted.
        let encoded = serde_json::to_value(&expected).unwrap();
        assert_eq!(encoded["type"], json(raw.as_bytes())["type"], "{raw}");
        assert_eq!(
            VideoProtocol::decode_request(raw.as_bytes()),
            Ok(expected),
            "VideoProtocol::decode_request failed for {raw}"
        );
        assert_eq!(
            decode_request(raw.as_bytes()),
            Err(IpcError::UnknownMessage),
            "core decoder must reject video request {raw}"
        );
    }
}

#[test]
fn recording_reports_keep_the_old_shape_unless_the_job_requested_an_id() {
    let old = r#"{"type":"RecordingState","state":{"type":"Finished","path":"clip.mp4","duration_ms":1000,"stopped":"User","without_sound":false,"thumbnail":null,"opened":false}}"#;
    let mut request = decode_request(old.as_bytes()).unwrap();
    assert!(matches!(
        request,
        Request::RecordingState {
            state: RecState::Finished { job_id: None, .. }
        }
    ));
    check_core_frame(&encode_request(&request), old);
    if let Request::RecordingState {
        state: RecState::Finished { job_id, .. },
    } = &mut request
    {
        *job_id = Some("session-clip-id-2".into());
    }
    assert_eq!(
        decode_request(&read_one(&encode_request(&request))),
        Ok(request)
    );
    let kept = Request::RecordingState {
        state: RecState::Kept {
            path: PathBuf::from("job/clip.mp4"),
        },
    };
    assert_eq!(decode_request(&read_one(&encode_request(&kept))), Ok(kept));
}

#[test]
fn v013_video_replies_decode_to_expected_values() {
    let cases: [(&str, VideoReply); 13] = [
        (r#"{"type":"Ok"}"#, VideoReply::Ok),
        (
            r#"{"type":"Refused","reason":"busy"}"#,
            VideoReply::Refused {
                reason: "busy".to_owned(),
            },
        ),
        (
            r#"{"type":"State","state":{"type":"Idle"}}"#,
            VideoReply::State {
                state: RecState::Idle,
            },
        ),
        (
            r#"{"type":"State","state":{"type":"Countdown","seconds_left":3}}"#,
            VideoReply::State {
                state: RecState::Countdown { seconds_left: 3 },
            },
        ),
        (
            r#"{"type":"State","state":{"type":"Recording","elapsed_ms":1500,"mic":"Off"}}"#,
            VideoReply::State {
                state: RecState::Recording {
                    elapsed_ms: 1500,
                    mic: MicState::Off,
                },
            },
        ),
        (
            r#"{"type":"State","state":{"type":"Paused","elapsed_ms":2500,"mic":"Missing"}}"#,
            VideoReply::State {
                state: RecState::Paused {
                    elapsed_ms: 2500,
                    mic: MicState::Missing,
                },
            },
        ),
        (
            r#"{"type":"State","state":{"type":"Paused","elapsed_ms":3000,"mic":"Blocked"}}"#,
            VideoReply::State {
                state: RecState::Paused {
                    elapsed_ms: 3000,
                    mic: MicState::Blocked,
                },
            },
        ),
        (
            r#"{"type":"State","state":{"type":"Finishing"}}"#,
            VideoReply::State {
                state: RecState::Finishing,
            },
        ),
        // `Finished` with explicit `opened` (v0.1.3).
        (
            r#"{"type":"State","state":{"type":"Finished","path":"D:\\v\\a.mp4","duration_ms":5000,"stopped":"User","without_sound":false,"thumbnail":"D:\\d\\t.png","opened":true}}"#,
            VideoReply::State {
                state: RecState::Finished {
                    job_id: None,
                    path: PathBuf::from(r"D:\v\a.mp4"),
                    duration_ms: 5000,
                    stopped: StopReason::User,
                    without_sound: false,
                    thumbnail: Some(PathBuf::from(r"D:\d\t.png")),
                    opened: true,
                },
            },
        ),
        // `Finished` omitting `opened` (defaults to false).
        (
            r#"{"type":"State","state":{"type":"Finished","path":"D:\\v\\b.mp4","duration_ms":1000,"stopped":"DiskFull","without_sound":true,"thumbnail":null}}"#,
            VideoReply::State {
                state: RecState::Finished {
                    job_id: None,
                    path: PathBuf::from(r"D:\v\b.mp4"),
                    duration_ms: 1000,
                    stopped: StopReason::DiskFull,
                    without_sound: true,
                    thumbnail: None,
                    opened: false,
                },
            },
        ),
        (
            r#"{"type":"State","state":{"type":"TooShort"}}"#,
            VideoReply::State {
                state: RecState::TooShort,
            },
        ),
        (
            r#"{"type":"State","state":{"type":"Discarded"}}"#,
            VideoReply::State {
                state: RecState::Discarded,
            },
        ),
        (
            r#"{"type":"State","state":{"type":"Failed","reason":"NoMediaFeatures"}}"#,
            VideoReply::State {
                state: RecState::Failed {
                    reason: StopReason::NoMediaFeatures,
                },
            },
        ),
    ];

    for (raw, expected) in cases {
        // A current peer can send extra defaulted fields that older peers omitted.
        let encoded = serde_json::to_value(&expected).unwrap();
        assert_eq!(encoded["type"], json(raw.as_bytes())["type"], "{raw}");
        assert_eq!(
            VideoProtocol::decode_reply(raw.as_bytes()),
            Ok(expected),
            "VideoProtocol::decode_reply failed for {raw}"
        );
    }

    // Verify all remaining StopReason variants decode cleanly.
    for (wire, expected) in [
        ("TargetClosed", StopReason::TargetClosed),
        ("TooSmall", StopReason::TooSmall),
        ("DisplayLost", StopReason::DisplayLost),
        ("WriteFailed", StopReason::WriteFailed),
        ("EncoderFailed", StopReason::EncoderFailed),
        ("HelperCrashed", StopReason::HelperCrashed),
    ] {
        let raw = format!(r#"{{"type":"State","state":{{"type":"Failed","reason":"{wire}"}}}}"#);
        assert_eq!(
            VideoProtocol::decode_reply(raw.as_bytes()),
            Ok(VideoReply::State {
                state: RecState::Failed { reason: expected },
            }),
            "StopReason::{wire}"
        );
    }
}

#[test]
fn framed_wire_bytes_decode_and_reject_invalid_frames_with_exact_errors() {
    // Valid framed Core request and Video request.
    let body = framed_body(r#"{"type":"Capture","mode":"rectangle","delay_seconds":5}"#);
    assert_eq!(
        CoreProtocol::decode_request(&body),
        Ok(Request::Capture {
            mode: Some(ModeName::Rectangle),
            delay_seconds: 5,
        })
    );

    let body = framed_body(r#"{"type":"SetSound","system_sound":false,"microphone":true}"#);
    assert_eq!(
        VideoProtocol::decode_request(&body),
        Ok(VideoRequest::SetSound {
            system_sound: false,
            microphone: true,
        })
    );

    // Oversized declared length (> MAX_FRAME): rejected before reading body.
    let too_large = u32::try_from(MAX_FRAME + 1).unwrap().to_le_bytes();
    assert_eq!(
        read_frame(&mut too_large.as_slice()),
        Err(IpcError::TooLarge)
    );

    // Truncated length header (< 4 bytes).
    assert_eq!(
        read_frame(&mut [0x04u8, 0x00].as_slice()),
        Err(IpcError::Truncated)
    );

    // Truncated body (declared 20 bytes, only 4 supplied).
    let mut truncated_body = 20u32.to_le_bytes().to_vec();
    truncated_body.extend_from_slice(b"{\"ty");
    assert_eq!(
        read_frame(&mut truncated_body.as_slice()),
        Err(IpcError::Truncated)
    );

    // Non-JSON payload inside a valid frame.
    let body = framed_body("not valid json");
    assert_eq!(CoreProtocol::decode_request(&body), Err(IpcError::NotJson));
    assert_eq!(VideoProtocol::decode_request(&body), Err(IpcError::NotJson));

    // Unknown type tag inside a valid frame.
    let body = framed_body(r#"{"type":"RunProgram","path":"calc.exe"}"#);
    assert_eq!(
        CoreProtocol::decode_request(&body),
        Err(IpcError::UnknownMessage)
    );
    assert_eq!(
        CoreProtocol::decode_reply(&body),
        Err(IpcError::UnknownMessage)
    );
    assert_eq!(
        VideoProtocol::decode_request(&body),
        Err(IpcError::UnknownMessage)
    );
    assert_eq!(
        VideoProtocol::decode_reply(&body),
        Err(IpcError::UnknownMessage)
    );

    // A disallowed delay and one too large for a byte must name the same field.
    for raw in [
        r#"{"type":"Capture","mode":null,"delay_seconds":7}"#,
        r#"{"type":"Capture","mode":null,"delay_seconds":300}"#,
    ] {
        assert_eq!(
            CoreProtocol::decode_request(&framed_body(raw)),
            Err(IpcError::InvalidField("delay_seconds")),
            "{raw}"
        );
    }

    let body = framed_body(r#"{"type":"Screenclip","on":true,"extra":1}"#);
    assert_eq!(
        CoreProtocol::decode_request(&body),
        Err(IpcError::InvalidField("fields"))
    );

    let body = framed_body(
        r#"{"type":"SetSound","system_sound":true,"microphone":false,"unexpected":true}"#,
    );
    assert_eq!(
        VideoProtocol::decode_request(&body),
        Err(IpcError::InvalidField("fields"))
    );

    let body = framed_body(r#"{"type":"SetSound","system_sound":true}"#);
    assert_eq!(
        VideoProtocol::decode_request(&body),
        Err(IpcError::InvalidField("fields"))
    );
}

#[test]
fn turned_on_too_long_ago_handles_extreme_timestamps_without_overflow() {
    use snip_ipc::{AudioChanges, AudioChoice};

    for at in [i64::MIN, i64::MIN + 1, -1, 0] {
        let ancient = AudioChanges {
            microphone: Some(AudioChoice { value: true, at }),
            system_sound: None,
        };
        assert!(
            ancient.turned_on_too_long_ago(),
            "ancient timestamp {at} must count as too long ago"
        );
        let turned_off = AudioChanges {
            microphone: Some(AudioChoice { value: false, at }),
            system_sound: None,
        };
        assert!(
            !turned_off.turned_on_too_long_ago(),
            "turned-off switch at {at} must not count as turned on too long ago"
        );
    }
    let future = AudioChanges {
        microphone: None,
        system_sound: Some(AudioChoice {
            value: true,
            at: i64::MAX,
        }),
    };
    assert!(!future.turned_on_too_long_ago());
    let fresh = AudioChanges {
        microphone: Some(AudioChoice::now(true)),
        system_sound: None,
    };
    assert!(!fresh.turned_on_too_long_ago());
}

#[test]
fn encoding_oversized_messages_does_not_panic_and_read_frame_rejects_them() {
    let huge_req = Request::OpenPicture {
        path: "p".repeat(MAX_FRAME + 64),
    };
    let wire_req = encode_request(&huge_req);
    assert_eq!(
        read_frame(&mut wire_req.as_slice()),
        Err(IpcError::TooLarge)
    );

    let huge_reply = Reply::Refused {
        reason: "r".repeat(MAX_FRAME + 64),
    };
    let wire_reply = encode_reply(&huge_reply);
    assert_eq!(
        read_frame(&mut wire_reply.as_slice()),
        Err(IpcError::TooLarge)
    );
}
