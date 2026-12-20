//! The recording job's checks and the helper's messages.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};

use snip_ipc::{
    IpcError, JobError, MicState, PixelRect, Protocol, RecState, RecordJob, Request, StopReason,
    Target, VideoProtocol, VideoReply, VideoRequest, decode_request, encode_request, read_frame,
    validate,
};

const FOLDER: &str = r"D:\Videos\Screen Recordings";
const DATA: &str = r"D:\Data\Facet";

fn rect(left: i32, top: i32, right: i32, bottom: i32) -> PixelRect {
    PixelRect {
        left,
        top,
        right,
        bottom,
    }
}

fn job() -> RecordJob {
    RecordJob {
        target: Target::Zone {
            monitor: rect(0, 0, 1920, 1080),
            rect: rect(100, 100, 901, 701),
        },
        fps: 60,
        system_sound: true,
        microphone: false,
        pointer: true,
        countdown: true,
        out_path: PathBuf::from(FOLDER).join("Recording 1.mp4"),
        thumbnail_path: PathBuf::from(DATA).join("thumb.png"),
        review: true,
        from_start_bar: true,
        bar_reveal_delay_ms: 0,
        quiet_game: false,
    }
}

fn check(job: &RecordJob) -> Result<(), JobError> {
    validate(job, Path::new(FOLDER), Path::new(DATA))
}

fn body_of(bytes: Vec<u8>) -> Vec<u8> {
    read_frame(&mut bytes.as_slice()).unwrap()
}

#[test]
fn good_job_validates() {
    assert_eq!(check(&job()), Ok(()));
    let window = RecordJob {
        target: Target::Window {
            hwnd: 0x1234,
            bounds: rect(-50, 10, 650, 510),
        },
        ..job()
    };
    assert_eq!(check(&window), Ok(()));
}

#[test]
fn fps_24_is_refused() {
    let j = RecordJob { fps: 24, ..job() };
    assert_eq!(check(&j), Err(JobError::BadFps));
}

#[test]
fn path_outside_the_recordings_folder_is_refused() {
    for bad in [
        r"C:\Windows\x.mp4",
        r"Screen Recordings\x.mp4",
        r"D:\Videos\Screen Recordings\..\..\x.mp4",
        r"D:\Videos\Screen Recordings\x.exe",
        r"D:\Videos\Screen Recordings\x:s.mp4",
        r"D:\Videos\Screen Recordings",
        r"D:\Videos\Screen Recordings2\x.mp4",
    ] {
        let j = RecordJob {
            out_path: PathBuf::from(bad),
            ..job()
        };
        assert_eq!(check(&j), Err(JobError::BadPath), "{bad}");
    }
    let j = RecordJob {
        thumbnail_path: PathBuf::from(r"D:\Elsewhere\t.png"),
        ..job()
    };
    assert_eq!(check(&j), Err(JobError::BadPath));
    let j = RecordJob {
        out_path: PathBuf::from(r"d:\videos\screen recordings\sub\x.MP4"),
        ..job()
    };
    assert_eq!(check(&j), Ok(()));
}

/// A clip made with auto-save off lies in the data folder's temporary recordings folder; a
/// file anywhere else in the data folder, or in the recordings folder, is not one.
#[test]
fn a_temporary_clip_is_one_of_the_temporary_folder() {
    let data = Path::new(DATA);
    let temp = snip_ipc::temporary_recordings_folder(data);
    assert_eq!(temp, Path::new(r"D:\Data\Facet\Recordings (temporary)"));
    assert!(snip_ipc::is_temporary_clip(
        &temp.join("Screen Recording 1.mp4"),
        data
    ));
    for not in [
        r"D:\Data\Facet\Screen Recording 1.mp4",
        r"D:\Data\Facet\Recordings (temporary)\..\x.mp4",
        r"D:\Data\Facet\Recordings (temporary)\x.png",
        r"D:\Videos\Screen Recordings\Screen Recording 1.mp4",
    ] {
        assert!(!snip_ipc::is_temporary_clip(Path::new(not), data), "{not}");
    }
    // A job into it passes when it is the folder named for the clip.
    let j = RecordJob {
        out_path: temp.join("Screen Recording 1.mp4"),
        ..job()
    };
    assert_eq!(validate(&j, &temp, data), Ok(()));
}

#[test]
fn zone_outside_its_monitor_is_refused() {
    let out = RecordJob {
        target: Target::Zone {
            monitor: rect(0, 0, 1920, 1080),
            rect: rect(1800, 100, 2400, 500),
        },
        ..job()
    };
    assert_eq!(check(&out), Err(JobError::ZoneTooSmall));
    let tiny = RecordJob {
        target: Target::Zone {
            monitor: rect(0, 0, 1920, 1080),
            rect: rect(0, 0, 15, 400),
        },
        ..job()
    };
    assert_eq!(check(&tiny), Err(JobError::ZoneTooSmall));
}

fn every_request() -> Vec<VideoRequest> {
    vec![
        VideoRequest::Start { job: job() },
        VideoRequest::Start {
            job: RecordJob {
                target: Target::Window {
                    hwnd: u64::MAX,
                    bounds: rect(0, 0, 64, 64),
                },
                ..job()
            },
        },
        VideoRequest::Stop,
        VideoRequest::PauseRecording,
        VideoRequest::ResumeRecording,
        VideoRequest::Discard,
        VideoRequest::SetSound {
            system_sound: true,
            microphone: false,
        },
        VideoRequest::OpenClip {
            path: PathBuf::from(r"D:\v\a.mp4"),
        },
        VideoRequest::Finish,
    ]
}

#[test]
fn video_messages_round_trip() {
    let state = RecState::Finished {
        path: PathBuf::from(r"D:\v\a.mp4"),
        duration_ms: 1234,
        stopped: StopReason::DiskFull,
        without_sound: true,
        thumbnail: Some(PathBuf::from(r"D:\d\t.png")),
        opened: false,
    };
    for r in every_request() {
        let body = body_of(snip_ipc_encode(&r));
        assert_eq!(VideoProtocol::decode_request(&body).unwrap(), r);
    }
    let states = [
        RecState::Idle,
        RecState::Countdown { seconds_left: 3 },
        RecState::Recording {
            elapsed_ms: 5,
            mic: MicState::On,
        },
        RecState::Paused {
            elapsed_ms: 9,
            mic: MicState::Blocked,
        },
        RecState::Finishing,
        state,
        RecState::Finished {
            path: PathBuf::from(r"D:\v\b.mp4"),
            duration_ms: 1,
            stopped: StopReason::User,
            without_sound: false,
            thumbnail: None,
            opened: true,
        },
        RecState::TooShort,
        RecState::Discarded,
        RecState::Failed {
            reason: StopReason::HelperCrashed,
        },
    ];
    let mut replies = vec![
        VideoReply::Ok,
        VideoReply::Refused {
            reason: "busy".into(),
        },
    ];
    replies.extend(states.into_iter().map(|state| VideoReply::State { state }));
    for r in replies {
        let body = body_of(snip_ipc_encode(&r));
        assert_eq!(VideoProtocol::decode_reply(&body).unwrap(), r);
    }
}

/// A frame of any message, as the pipe sends it.
fn snip_ipc_encode<T: serde::Serialize>(m: &T) -> Vec<u8> {
    let body = serde_json::to_vec(m).unwrap();
    let mut out = (body.len() as u32).to_le_bytes().to_vec();
    out.extend(body);
    out
}

#[test]
fn recording_state_reaches_core_s_decoder() {
    let r = Request::RecordingState {
        state: RecState::Recording {
            elapsed_ms: 42,
            mic: MicState::Missing,
        },
    };
    assert_eq!(decode_request(&body_of(encode_request(&r))), Ok(r));
}

#[test]
fn core_decoder_refuses_a_video_request() {
    for r in every_request() {
        let body = body_of(snip_ipc_encode(&r));
        assert_eq!(
            decode_request(&body),
            Err(IpcError::UnknownMessage),
            "{r:?}"
        );
    }
}

/// The job carries whether a clip the user stops opens for review, and the helper's report
/// whether it did; a message without them (a peer of an earlier build) reads as "no".
#[test]
fn review_reads_as_no_when_absent() {
    let mut start = serde_json::to_value(VideoRequest::Start { job: job() }).unwrap();
    assert_eq!(start["job"]["review"], true);
    start["job"].as_object_mut().unwrap().remove("review");
    let body = serde_json::to_vec(&start).unwrap();
    let VideoRequest::Start { job: read } = VideoProtocol::decode_request(&body).unwrap() else {
        panic!("a Start");
    };
    assert!(!read.review);

    let finished = RecState::Finished {
        path: PathBuf::from(r"D:\v\a.mp4"),
        duration_ms: 1,
        stopped: StopReason::User,
        without_sound: false,
        thumbnail: None,
        opened: true,
    };
    let mut reply = serde_json::to_value(VideoReply::State { state: finished }).unwrap();
    reply["state"].as_object_mut().unwrap().remove("opened");
    let body = serde_json::to_vec(&reply).unwrap();
    assert!(matches!(
        VideoProtocol::decode_reply(&body).unwrap(),
        VideoReply::State {
            state: RecState::Finished { opened: false, .. }
        }
    ));
}

#[test]
fn quiet_game_reads_as_false_when_absent_and_roundtrips_true() {
    let mut start = serde_json::to_value(VideoRequest::Start {
        job: RecordJob {
            quiet_game: true,
            ..job()
        },
    })
    .unwrap();
    assert_eq!(start["job"]["target"]["type"], "Zone");
    assert_eq!(start["job"]["from_start_bar"], true);
    assert_eq!(start["job"]["bar_reveal_delay_ms"], 0);
    assert_eq!(start["job"]["quiet_game"], true);
    let body_true = serde_json::to_vec(&start).unwrap();
    let VideoRequest::Start { job: read_true } = VideoProtocol::decode_request(&body_true).unwrap()
    else {
        panic!("a Start");
    };
    assert!(read_true.quiet_game);

    start["job"].as_object_mut().unwrap().remove("quiet_game");
    let body_absent = serde_json::to_vec(&start).unwrap();
    let VideoRequest::Start { job: read_absent } =
        VideoProtocol::decode_request(&body_absent).unwrap()
    else {
        panic!("a Start");
    };
    assert!(!read_absent.quiet_game);
}
