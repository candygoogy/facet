//! The recording job's checks and the helper's messages.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};

use snip_ipc::{
    JobError, PixelRect, Protocol, RecordJob, Target, VideoProtocol, VideoRequest, validate,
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
    let mut j = job();
    for bad in [
        r"C:\Windows\x.mp4",
        r"Screen Recordings\x.mp4",
        r"D:\Videos\Screen Recordings\..\..\x.mp4",
        r"D:\Videos\Screen Recordings\x.exe",
        r"D:\Videos\Screen Recordings\x:s.mp4",
        r"D:\Videos\Screen Recordings",
        r"D:\Videos\Screen Recordings2\x.mp4",
    ] {
        j.out_path = PathBuf::from(bad);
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
    let out_path = temp.join("Screen Recording 1.mp4");
    assert!(snip_ipc::is_temporary_clip(&out_path, data));
    for not in [
        r"D:\Data\Facet\Screen Recording 1.mp4",
        r"D:\Data\Facet\Recordings (temporary)\..\x.mp4",
        r"D:\Data\Facet\Recordings (temporary)\x.png",
        r"D:\Videos\Screen Recordings\Screen Recording 1.mp4",
    ] {
        assert!(!snip_ipc::is_temporary_clip(Path::new(not), data), "{not}");
    }
    // A job into it passes when it is the folder named for the clip.
    let j = RecordJob { out_path, ..job() };
    assert_eq!(validate(&j, &temp, data), Ok(()));
}

#[test]
fn zone_outside_its_monitor_is_refused() {
    let mut j = job();
    for bounds in [rect(1800, 100, 2400, 500), rect(0, 0, 15, 400)] {
        j.target = Target::Zone {
            monitor: rect(0, 0, 1920, 1080),
            rect: bounds,
        };
        assert_eq!(check(&j), Err(JobError::ZoneTooSmall), "{bounds:?}");
    }
}

#[track_caller]
fn decode_start(start: &serde_json::Value) -> RecordJob {
    let body = serde_json::to_vec(start).unwrap();
    let VideoRequest::Start { job } = VideoProtocol::decode_request(&body).unwrap() else {
        panic!("expected Start for {start}");
    };
    job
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
    assert!(decode_start(&start).quiet_game);

    start["job"].as_object_mut().unwrap().remove("quiet_game");
    assert!(!decode_start(&start).quiet_game);
}

#[test]
fn clip_path_rejects_quotes_illegal_windows_chars_and_verbatim_traversal() {
    let folder = Path::new(FOLDER);
    for bad in [
        r#"D:\Videos\Screen Recordings\a" /e,calc.exe "b.mp4"#,
        r"D:\Videos\Screen Recordings\clip<1>.mp4",
        r"D:\Videos\Screen Recordings\clip|1.mp4",
        r"D:\Videos\Screen Recordings\clip*1.mp4",
        r"D:\Videos\Screen Recordings\clip?1.mp4",
        "D:\\Videos\\Screen Recordings\\clip\0.mp4",
        "D:\\Videos\\Screen Recordings\\clip\x07.mp4",
    ] {
        assert!(
            !snip_ipc::clip_path_allowed(Path::new(bad), folder),
            "must reject illegal path {bad:?}"
        );
    }

    let verbatim_folder = Path::new(r"\\?\D:\Videos\Screen Recordings");
    for bad in [
        r"\\?\D:\Videos\Screen Recordings\..\..\evil.mp4",
        r"\\?\D:\Videos\Screen Recordings\.\clip.mp4",
        r"\\?\D:\Videos\Screen Recordings\sub/../evil.mp4",
    ] {
        assert!(
            !snip_ipc::clip_path_allowed(Path::new(bad), verbatim_folder),
            "must reject verbatim traversal {bad:?}"
        );
    }
    assert!(snip_ipc::clip_path_allowed(
        Path::new(r"\\?\D:\Videos\Screen Recordings\clip.mp4"),
        verbatim_folder,
    ));
}
