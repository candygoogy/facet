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

fn frame(body: &[u8]) -> Vec<u8> {
    let len = u32::try_from(body.len()).unwrap();
    let mut out = Vec::with_capacity(4 + body.len());
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(body);
    out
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
        assert_eq!(
            decode_request(raw.as_bytes()),
            Ok(expected),
            "decode_request failed for {raw}"
        );
    }
}

#[test]
fn v013_core_replies_decode_to_expected_values() {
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
            Reply::Status {
                paused: false,
                recording: false,
                hook_alive: true,
                version: "0.1.3".to_owned(),
                always: Always::Off,
                failed_shortcuts: Vec::new(),
                first_run_done: true,
            },
        ),
        (
            r#"{"type":"Status","paused":true,"recording":true,"hook_alive":false,"version":"0.1.3","always":{"state":"On"},"failed_shortcuts":["Win+Shift+S"],"first_run_done":false}"#,
            Reply::Status {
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
            Reply::Status {
                paused: false,
                recording: false,
                hook_alive: true,
                version: "0.1.3".to_owned(),
                always: Always::NeedsUserStep {
                    step: "Choose Facet".to_owned(),
                },
                failed_shortcuts: Vec::new(),
                first_run_done: true,
            },
        ),
        (
            r#"{"type":"Status","paused":false,"recording":false,"hook_alive":true,"version":"0.1.3","always":{"state":"Failed","why":"access denied"},"failed_shortcuts":[],"first_run_done":true}"#,
            Reply::Status {
                paused: false,
                recording: false,
                hook_alive: true,
                version: "0.1.3".to_owned(),
                always: Always::Failed {
                    why: "access denied".to_owned(),
                },
                failed_shortcuts: Vec::new(),
                first_run_done: true,
            },
        ),
    ];

    for (raw, expected) in cases {
        assert_eq!(
            CoreProtocol::decode_reply(raw.as_bytes()),
            Ok(expected.clone()),
            "CoreProtocol::decode_reply failed for {raw}"
        );
        assert_eq!(
            decode_reply(raw.as_bytes()),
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

    let cases: [(&str, VideoRequest); 9] = [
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
    ];

    for (raw, expected) in cases {
        assert_eq!(
            VideoProtocol::decode_request(raw.as_bytes()),
            Ok(expected),
            "VideoProtocol::decode_request failed for {raw}"
        );
    }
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
fn encoded_messages_preserve_type_tags_and_fields() {
    // Core Requests: check every variant's `"type"` tag and required fields.
    let requests: [(Request, &str, &[&str]); 12] = [
        (
            Request::Capture {
                mode: Some(ModeName::FullScreen),
                delay_seconds: 3,
            },
            "Capture",
            &["mode", "delay_seconds"],
        ),
        (Request::TextExtractor, "TextExtractor", &[]),
        (Request::PinClipboard, "PinClipboard", &[]),
        (Request::Record { mode: None }, "Record", &["mode"]),
        (Request::Pause, "Pause", &[]),
        (Request::Resume, "Resume", &[]),
        (Request::Quit, "Quit", &[]),
        (Request::SettingsChanged, "SettingsChanged", &[]),
        (Request::Screenclip { on: true }, "Screenclip", &["on"]),
        (Request::Status, "Status", &[]),
        (Request::FirstNotification, "FirstNotification", &[]),
        (
            Request::RecordingState {
                state: RecState::Idle,
            },
            "RecordingState",
            &["state"],
        ),
    ];

    for (req, tag, fields) in requests {
        let framed = encode_request(&req);
        let body = read_frame(&mut framed.as_slice()).unwrap();
        let val: Value = serde_json::from_slice(&body).unwrap();
        let obj = val.as_object().unwrap();
        assert_eq!(obj.get("type").and_then(Value::as_str), Some(tag));
        for field in fields {
            assert!(
                obj.contains_key(*field),
                "{tag} missing field {field}: {val}"
            );
        }
        assert_eq!(
            obj.len(),
            1 + fields.len(),
            "{tag} unexpected fields: {val}"
        );
    }

    // Core Replies: check `"type"` tags, fields, and nested `Always` `"state"` tag.
    let status = Reply::Status {
        paused: false,
        recording: true,
        hook_alive: true,
        version: "0.1.4".to_owned(),
        always: Always::NeedsUserStep {
            step: "open settings".to_owned(),
        },
        failed_shortcuts: vec![],
        first_run_done: true,
    };
    let body = read_frame(&mut encode_reply(&status).as_slice()).unwrap();
    let val: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(val["type"], "Status");
    assert_eq!(val["always"]["state"], "NeedsUserStep");
    assert_eq!(val["always"]["step"], "open settings");
    assert_eq!(val["first_run_done"], true);

    for (reply, tag) in [
        (Reply::Ok, "Ok"),
        (
            Reply::Refused {
                reason: "no".to_owned(),
            },
            "Refused",
        ),
    ] {
        let body = read_frame(&mut encode_reply(&reply).as_slice()).unwrap();
        let val: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(val["type"], tag);
    }

    // Video Requests & Replies: check `"type"` tags and key field names.
    let job = RecordJob {
        target: Target::Zone {
            monitor: PixelRect {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1080,
            },
            rect: PixelRect {
                left: 0,
                top: 0,
                right: 640,
                bottom: 480,
            },
        },
        fps: 60,
        system_sound: true,
        microphone: false,
        pointer: true,
        countdown: false,
        out_path: PathBuf::from(r"D:\v\clip.mp4"),
        thumbnail_path: PathBuf::from(r"D:\d\t.png"),
        review: true,
        from_start_bar: true,
        bar_reveal_delay_ms: 0,
        quiet_game: true,
    };
    let start_val = serde_json::to_value(VideoRequest::Start { job }).unwrap();
    assert_eq!(start_val["type"], "Start");
    assert_eq!(start_val["job"]["target"]["type"], "Zone");
    assert_eq!(start_val["job"]["quiet_game"], true);
    assert_eq!(start_val["job"]["from_start_bar"], true);
    assert_eq!(start_val["job"]["bar_reveal_delay_ms"], 0);

    for (vreq, tag) in [
        (VideoRequest::Stop, "Stop"),
        (VideoRequest::PauseRecording, "PauseRecording"),
        (VideoRequest::ResumeRecording, "ResumeRecording"),
        (VideoRequest::Discard, "Discard"),
        (
            VideoRequest::SetSound {
                system_sound: false,
                microphone: true,
            },
            "SetSound",
        ),
        (
            VideoRequest::OpenClip {
                path: PathBuf::from(r"D:\v\clip.mp4"),
            },
            "OpenClip",
        ),
        (VideoRequest::Finish, "Finish"),
    ] {
        let val = serde_json::to_value(&vreq).unwrap();
        assert_eq!(val["type"], tag);
    }

    for (vrep, tag) in [
        (VideoReply::Ok, "Ok"),
        (
            VideoReply::State {
                state: RecState::Finishing,
            },
            "State",
        ),
        (
            VideoReply::Refused {
                reason: "busy".to_owned(),
            },
            "Refused",
        ),
    ] {
        let val = serde_json::to_value(&vrep).unwrap();
        assert_eq!(val["type"], tag);
    }
}

#[test]
fn framed_wire_bytes_decode_and_reject_invalid_frames_with_exact_errors() {
    // Valid framed Core request and Video request.
    let core_wire = frame(br#"{"type":"Capture","mode":"rectangle","delay_seconds":5}"#);
    let body = read_frame(&mut core_wire.as_slice()).unwrap();
    assert_eq!(
        CoreProtocol::decode_request(&body),
        Ok(Request::Capture {
            mode: Some(ModeName::Rectangle),
            delay_seconds: 5,
        })
    );

    let video_wire = frame(br#"{"type":"SetSound","system_sound":false,"microphone":true}"#);
    let body = read_frame(&mut video_wire.as_slice()).unwrap();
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
    let not_json_wire = frame(b"not valid json");
    let body = read_frame(&mut not_json_wire.as_slice()).unwrap();
    assert_eq!(CoreProtocol::decode_request(&body), Err(IpcError::NotJson));
    assert_eq!(VideoProtocol::decode_request(&body), Err(IpcError::NotJson));

    // Unknown type tag inside a valid frame.
    let unknown_wire = frame(br#"{"type":"FutureCommand","x":1}"#);
    let body = read_frame(&mut unknown_wire.as_slice()).unwrap();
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

    // Known type with invalid delay or unknown extra field.
    let bad_delay_wire = frame(br#"{"type":"Capture","mode":null,"delay_seconds":7}"#);
    let body = read_frame(&mut bad_delay_wire.as_slice()).unwrap();
    assert_eq!(
        CoreProtocol::decode_request(&body),
        Err(IpcError::InvalidField("delay_seconds"))
    );

    let extra_core_field_wire = frame(br#"{"type":"Screenclip","on":true,"extra":1}"#);
    let body = read_frame(&mut extra_core_field_wire.as_slice()).unwrap();
    assert_eq!(
        CoreProtocol::decode_request(&body),
        Err(IpcError::InvalidField("fields"))
    );

    let extra_video_field_wire =
        frame(br#"{"type":"SetSound","system_sound":true,"microphone":false,"unexpected":true}"#);
    let body = read_frame(&mut extra_video_field_wire.as_slice()).unwrap();
    assert_eq!(
        VideoProtocol::decode_request(&body),
        Err(IpcError::InvalidField("fields"))
    );

    let missing_field_wire = frame(br#"{"type":"SetSound","system_sound":true}"#);
    let body = read_frame(&mut missing_field_wire.as_slice()).unwrap();
    assert_eq!(
        VideoProtocol::decode_request(&body),
        Err(IpcError::InvalidField("fields"))
    );
}
