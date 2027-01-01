//! Wire-format contract tests for Core and helper IPC messages.
//!
//! Pins v0.1.3 JSON payloads so upgrades never break compatibility between peers, guards
//! against accidental serde tag or field renames, and verifies framed `[u32 LE][JSON]`
//! decoding and error reporting.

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
        check_core_frame(&encode_request(&expected), raw);
        assert_eq!(
            CoreProtocol::decode_request(raw.as_bytes()),
            Ok(expected),
            "CoreProtocol::decode_request failed for {raw}"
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
        check_core_frame(&encode_reply(&expected), raw);
        assert_eq!(
            CoreProtocol::decode_reply(raw.as_bytes()),
            Ok(expected),
            "CoreProtocol::decode_reply failed for {raw}"
        );
    }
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
