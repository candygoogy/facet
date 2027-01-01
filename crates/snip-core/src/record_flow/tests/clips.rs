use super::*;

/// Each message a recording can end with fits the corner card's room,
/// title on one line and line on the lines it is given, at 100, 125 and 150 %, both as
/// a message and as a saved clip's warning: none ends with "…". Measured with the
/// renderer's own text layout (software, nothing shown).
#[test]
fn every_message_fits_the_card() {
    use snip_render::{Backend, PreviewNote, Renderer, fit_clip_lines, preview_text_fits};
    let messages = [
        (STOPPED_TITLE, DISK_FULL),
        (STOPPED_TITLE, WRITE_FAILED),
        (STOPPED_TITLE, WRITE_FAILED_TEMPORARY),
        (STOPPED_TITLE, TARGET_CLOSED),
        (STOPPED_TITLE, DISPLAY_LOST),
        (STOPPED_TITLE, ENCODER_FAILED),
        (STOPPED_TITLE, FAILED),
        (START_REFUSED_TITLE, START_REFUSED),
        (START_UNCERTAIN_TITLE, START_UNCERTAIN),
        (NO_MEDIA_TITLE, NO_MEDIA),
        (WITHOUT_SOUND_TITLE, WITHOUT_SOUND),
        (COPY_FAILED_TITLE, COPY_FAILED),
        (STOPPED_TITLE, PROGRESS_COPIED),
        (STOPPED_TITLE, STOPPED_NOT_COPIED),
        (WITHOUT_SOUND_COPIED_TITLE, WITHOUT_SOUND),
        (AUDIO_FAILED_TITLE, WITHOUT_SOUND),
    ];
    let Ok(renderer) = Renderer::new(Backend::Software) else {
        panic!("no software renderer");
    };
    let Ok(mut target) = renderer.offscreen(snip_geometry::Size { w: 8, h: 8 }) else {
        panic!("no target");
    };
    let Ok(mut p) = target.begin() else {
        panic!("cannot paint");
    };
    for (title, line) in messages {
        let warning = ClipWarning::new(title, line);
        let notes = [
            PreviewNote::ClipMessage(warning),
            PreviewNote::ClipSaved {
                warning: Some(warning),
                temporary: false,
            },
        ];
        for scale in [100, 125, 150] {
            for mut note in notes.clone() {
                // As the card's window does before it places the card.
                assert!(fit_clip_lines(&renderer, &mut note, scale).is_ok());
                assert!(
                    preview_text_fits(&mut p, &note, scale),
                    "{title} / {line} at {scale} %"
                );
            }
        }
    }
    assert!(p.finish().is_ok());
}

/// A clip that stopped early or lost its sound says it was saved with auto-save on, and
/// copied with it off; should the copy fail too, it claims neither.
#[test]
fn a_copied_clip_s_warning_never_says_saved() {
    let line = |w: Option<ClipWarning>| w.map(|w| (w.title, w.line));
    let saved = finished_warning(StopReason::EncoderFailed, false, false);
    assert_eq!(line(saved), Some((STOPPED_TITLE, ENCODER_FAILED)));
    let copied = finished_warning(StopReason::EncoderFailed, false, true);
    assert_eq!(line(copied), Some((STOPPED_TITLE, PROGRESS_COPIED)));
    let failed = copied.map(not_copied);
    assert_eq!(line(failed), Some((STOPPED_TITLE, STOPPED_NOT_COPIED)));
    let saved = finished_warning(StopReason::User, true, false);
    assert_eq!(line(saved), Some((WITHOUT_SOUND_TITLE, WITHOUT_SOUND)));
    let copied = finished_warning(StopReason::User, true, true);
    assert_eq!(
        line(copied),
        Some((WITHOUT_SOUND_COPIED_TITLE, WITHOUT_SOUND))
    );
    assert_eq!(
        line(copied.map(not_copied)),
        Some((AUDIO_FAILED_TITLE, WITHOUT_SOUND))
    );
    // A stop says more than missing sound; the rest say nothing of saving either way.
    let both = finished_warning(StopReason::DisplayLost, true, true);
    assert_eq!(line(both), Some((STOPPED_TITLE, DISPLAY_LOST)));
    assert_eq!(both.map(not_copied), both);
    assert_eq!(finished_warning(StopReason::User, false, true), None);
    for w in [
        PROGRESS_COPIED,
        STOPPED_NOT_COPIED,
        WITHOUT_SOUND_COPIED_TITLE,
    ] {
        assert!(!w.contains("saved"), "{w}");
    }
}

/// A clipboard with no files on it.
const NO_FILES: Clipboard<'_> = Clipboard {
    number: &|| 1,
    files: &|| Some(Vec::new()),
};

/// Only what Facet made goes, whatever it is called: a file by a name of its own or one it
/// signed. Anybody else's stays, also under a name Facet's file had a moment before, and so
/// does everything behind a folder that only leads to another place.
#[test]
fn the_sweep_takes_only_files_facet_made() {
    use snip_win::transfer_file::Snapshot;
    use std::fs;
    let dir = record_path(&format!("sweep-owner-{}", std::process::id()));
    let folder = dir.join("temporary");
    fs::create_dir_all(&folder).unwrap();
    let png = b"\x89PNG\r\n\x1a\n\0\0\0\0IEND\xaeB\x60\x82";
    let theirs = [
        "Design.png",
        "holiday.mp4",
        "notes.txt",
        "~budget.xlsx",
        "~a.1-x.facet-tmp",
        "Screenshot 2026-12-30.png",
        "Screenshot 2026-12-30 131342 (old).png",
        "Screenshot 2026-12-30 131342.mp4",
        "Screen Recording 1.mp4",
    ];
    let by_name = [
        "Screen Recording 2026-12-30 131342.mp4",
        "Screen Recording 2026-12-30 131342 (2) (trimmed) (3).mp4",
        "Screenshot 2026-12-30 131342 (12).png",
        "~Screen Recording 2026-12-30 131342 (trimmed).mp4.812-3.facet-trim",
        "~facet.812-0.facet-tmp",
        "~812-0.facet-tmp",
    ];
    for name in theirs.iter().chain(&by_name) {
        fs::write(folder.join(name), b"file").unwrap();
    }
    let copied = snip_output::write_unique(&folder, "Design.png", png).unwrap();
    assert_eq!(copied, folder.join("Design (2).png"));
    let mut shared = Snapshot::picture(&folder, "Design.jpg", png).unwrap();
    shared.delivered();
    assert_eq!(shared.path(), folder.join("Design (3).png"));
    drop(shared);
    let later = SystemTime::now() + TEMPORARY_KEPT * 2;

    // The same files behind a junction are somebody's folder.
    let link = dir.join("link");
    let made = std::process::Command::new("cmd")
        .args(["/d", "/c", "mklink", "/J"])
        .args([&link, &folder])
        .output()
        .unwrap();
    assert!(made.status.success());
    assert_eq!(sweep_temporary(&link, later, &NO_FILES), 0);

    assert_eq!(
        sweep_temporary(&folder, later, &NO_FILES),
        by_name.len() + 2
    );
    // Windows gives a file made now the creation time of the one that just went.
    fs::write(&copied, b"theirs").unwrap();
    assert_eq!(sweep_temporary(&folder, later, &NO_FILES), 0);
    assert_eq!(fs::read(&copied).unwrap(), b"theirs");
    for name in theirs {
        assert!(folder.join(name).is_file(), "{name}");
    }
    fs::remove_dir(link).unwrap();
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn the_sweep_rechecks_a_trim_copy_after_reading_the_file_list() {
    use std::fs;
    let dir = record_path(&format!("sweep-reused-{}", std::process::id()));
    fs::create_dir_all(dir.parent().unwrap()).unwrap();
    fs::create_dir(&dir).unwrap();
    let name = "Screen Recording 2026-12-30 131342 (trimmed).mp4";
    let path = dir.join(name);
    let now = SystemTime::now();
    let old = fs::File::create_new(&path).unwrap();
    identity::sign(&old).unwrap();
    old.set_modified(now - TEMPORARY_KEPT * 2).unwrap();
    drop(old);
    let read = || {
        fs::remove_file(&path).unwrap();
        assert_eq!(
            snip_output::write_unique(&dir, name, b"new file").unwrap(),
            path
        );
        Some(Vec::new())
    };
    let clipboard = Clipboard {
        number: &|| 1,
        files: &read,
    };
    assert_eq!(sweep_temporary(&dir, now, &clipboard), 0);
    assert_eq!(fs::read(path).unwrap(), b"new file");
    assert_eq!(
        sweep_temporary(&dir, now + TEMPORARY_KEPT * 2, &NO_FILES),
        1
    );
    fs::remove_dir(dir).unwrap();
}

/// A file over a day old that a program still has open stays, even one opened so that
/// it could be deleted under it; once closed, the next sweep removes it. The sweep
/// comes round several times a day.
#[test]
fn the_sweep_leaves_a_file_in_use() {
    let dir = record_path("sweep-in-use");
    let _ = std::fs::remove_dir_all(&dir);
    assert!(std::fs::create_dir_all(&dir).is_ok());
    let now = SystemTime::now();
    let path = dir.join("Screenshot 2026-12-30 131342.png");
    assert!(std::fs::write(&path, b"png").is_ok());
    let file = std::fs::File::options().write(true).open(&path);
    assert!(
        file.as_ref()
            .is_ok_and(|f| f.set_modified(now - TEMPORARY_KEPT * 2).is_ok())
    );
    // std opens with read, write and delete sharing: removing it would succeed.
    let reader = std::fs::File::open(&path);
    assert!(reader.is_ok());
    assert_eq!(sweep_temporary(&dir, now, &NO_FILES), 0);
    assert!(path.exists());
    drop((file, reader));
    assert_eq!(sweep_temporary(&dir, now, &NO_FILES), 1);
    assert!(!path.exists());
    assert!(SWEEP_EVERY * 4 <= TEMPORARY_KEPT);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A clip on the clipboard stays past its day, however its path is written there: the
/// clipboard holds only the path. Nothing goes while the clipboard cannot be read, and one
/// copied while the sweep runs stays too. Nobody asks it with no clip old enough to go.
#[test]
fn the_sweep_leaves_the_clip_the_clipboard_holds() {
    use std::cell::{Cell, OnceCell};
    let dir = record_path("sweep-copied");
    let _ = std::fs::remove_dir_all(&dir);
    assert!(std::fs::create_dir_all(&dir).is_ok());
    let now = SystemTime::now();
    let write = |name: &str, age: Duration| {
        let file = std::fs::File::create(dir.join(name));
        assert!(
            file.is_ok_and(|f| { identity::sign(&f).is_ok() && f.set_modified(now - age).is_ok() })
        );
    };
    let left = || {
        let mut names: Vec<_> = std::fs::read_dir(&dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    };
    let (number, asked) = (Cell::new(9), Cell::new(0));
    let sweep = |number: &dyn Fn() -> u32, files: &dyn Fn() -> Option<Vec<PathBuf>>| {
        let files = || {
            asked.set(asked.get() + 1);
            files()
        };
        sweep_temporary(
            &dir,
            now,
            &Clipboard {
                number,
                files: &files,
            },
        )
    };
    let holds = |name: &str| Some(vec![PathBuf::from("C:/elsewhere/a.txt"), dir.join(name)]);

    write("new.mp4", Duration::ZERO);
    assert_eq!(sweep(&|| number.get(), &|| None), 0);
    assert_eq!(asked.get(), 0, "no clip old enough");

    let old = TEMPORARY_KEPT * 2;
    for name in ["a.mp4", "b.mp4", "c.mp4"] {
        write(name, old);
    }
    assert_eq!(sweep(&|| number.get(), &|| None), 0, "busy");
    assert_eq!(sweep(&|| 0, &|| holds("b.mp4")), 0, "no number");
    // The user copies b while the clipboard, which held a, is being read.
    assert_eq!(
        sweep(&|| number.get(), &|| {
            let before = number.replace(10);
            holds(if before == 9 { "a.mp4" } else { "B.MP4" })
        }),
        2
    );
    assert_eq!(left(), ["b.mp4", "new.mp4"]);
    // Another clip is copied as soon as the sweep has removed one.
    write("a.mp4", old);
    write("c.mp4", old);
    let gone = || left().len() < 4;
    let copied = OnceCell::new();
    assert_eq!(
        sweep(&|| if gone() { 11 } else { 10 }, &|| {
            let next = || copied.get_or_init(|| left()[0].clone());
            holds(if gone() { next() } else { "none" })
        }),
        2
    );
    assert_eq!(left(), [copied.get().map_or("", String::as_str), "new.mp4"]);
    asked.set(0);
    for name in ["a.mp4", "b.mp4", "c.mp4"] {
        write(name, old);
    }
    assert_eq!(sweep(&|| 11, &|| Some(Vec::new())), 3);
    assert_eq!(asked.get(), 1, "read once for all of them");
    assert_eq!(left(), ["new.mp4"]);
    let _ = std::fs::remove_dir_all(&dir);
}

/// On Windows without its media features, facet-video.exe cannot load
/// Media Foundation (its exit at start) or Media Foundation is not there (its report):
/// either way Core says so in Facet's own words, not the generic message.
#[test]
fn windows_without_media_features_gets_its_own_message() {
    let no_media = [Ending::Message {
        title: NO_MEDIA_TITLE,
        line: NO_MEDIA,
    }];
    let mut r = quiet_recorder();
    r.serial = 1;
    r.phase = Phase::Starting;
    assert_eq!(r.on_exit(1, DLL_NOT_FOUND_EXIT), no_media);
    assert!(!r.active());
    r.phase = Phase::Starting;
    let failed = RecState::Failed {
        reason: StopReason::NoMediaFeatures,
    };
    assert_eq!(r.on_state(failed), no_media);
    assert!(!r.active());
}

/// The same path may be free again after the user moves the previous recording.
#[test]
fn a_reused_clip_name_gets_its_own_completion() {
    let mut r = quiet_recorder();
    let report = |id: &str| RecState::Finished {
        job_id: Some(id.to_owned()),
        path: "clip.mp4".into(),
        duration_ms: 4000,
        stopped: StopReason::User,
        without_sound: false,
        thumbnail: None,
        opened: false,
    };
    for id in ["session-clip-id-1", "session-clip-id-2"] {
        r.phase = Phase::Starting;
        r.taken = Some("clip.mp4".into());
        r.thumbnail = Some(format!("{id}.png").into());
        if id == "session-clip-id-2" {
            assert!(r.on_state(report("session-clip-id-1")).is_empty());
            assert!(r.active());
        }
        assert!(!r.on_state(report(id)).is_empty());
        assert!(!r.active());
        assert!(r.on_state(report(id)).is_empty());
    }
}

/// Core started again during a recording made with auto-save off: the clip lies in the
/// temporary folder, so it goes on the clipboard, as its notice says.
#[test]
fn a_new_core_knows_a_temporary_clip() {
    let data = record_path("restart-temp").join("data");
    let clip = snip_ipc::temporary_recordings_folder(&data).join("clip.mp4");
    let mut r = Recorder::new(
        Box::new(|_| Err(snip_win::WinError::new("none", 1))),
        "pipe".into(),
        crate::video_helper::folder_args(&data, Path::new("settings.toml")),
        Arc::new(|_| {}),
    );
    let _ = r.on_state(RecState::Finishing);
    let shown = r.on_state(RecState::Finished {
        job_id: None,
        path: clip.clone(),
        duration_ms: 4000,
        stopped: StopReason::User,
        without_sound: false,
        thumbnail: None,
        opened: false,
    });
    assert!(shown.contains(&Ending::Copy {
        path: clip,
        temporary: true,
    }));
}

/// A clip the helper opened for review shows no notice, only missing sound as a
/// message; one it did not open (a recording that stopped by itself, a job that did not
/// ask, a window that could not open) shows its notice at once.
#[test]
fn a_clip_opened_for_review_shows_no_notice() {
    // Each is a recording of its own.
    assert_eq!(
        quiet_recorder().on_state(finished(StopReason::User, false, true)),
        []
    );
    assert_eq!(
        quiet_recorder().on_state(finished(StopReason::User, true, true)),
        [Ending::Message {
            title: WITHOUT_SOUND_TITLE,
            line: WITHOUT_SOUND,
        }]
    );
    let notice = |warning| {
        [Ending::Saved {
            path: PathBuf::from("clip.mp4"),
            thumbnail: None,
            warning,
            quiet_game: false,
        }]
    };
    assert_eq!(
        quiet_recorder().on_state(finished(StopReason::User, false, false)),
        notice(None)
    );
    assert_eq!(
        quiet_recorder().on_state(finished(StopReason::DiskFull, false, false)),
        notice(Some(ClipWarning::new(STOPPED_TITLE, DISK_FULL)))
    );
}

/// With auto-save off and `after_stop = "review"`, opening the clip window must not
/// automatically copy the temporary clip to the clipboard (the user can click Copy in
/// the clip viewer); missing sound still reports an audio warning without claiming a
/// copy or save.
#[test]
fn a_clip_opened_for_review_with_auto_save_off_is_not_auto_copied() {
    let mut a = Ahead::new("review-no-copy");
    let dir = record_path("review-no-copy");
    let _ = std::fs::remove_dir_all(&dir);
    let mut settings = Settings::default();
    settings.recording.auto_save = false;
    a.start_zone(&settings, &dir.join("data"));
    let VideoRequest::Start { job } = a.next_request() else {
        panic!("no job sent");
    };
    let clip_path = job.out_path.clone();
    assert_eq!(
        a.recorder.on_state(RecState::Finished {
            job_id: None,
            path: clip_path.clone(),
            duration_ms: 4000,
            stopped: StopReason::User,
            without_sound: false,
            thumbnail: None,
            opened: true,
        }),
        []
    );
    // Another recording, as far as this report goes.
    a.recorder.told = None;
    // Without sound, warn about audio without claiming the clip was copied or saved.
    assert_eq!(
        a.recorder.on_state(RecState::Finished {
            job_id: None,
            path: clip_path,
            duration_ms: 4000,
            stopped: StopReason::User,
            without_sound: true,
            thumbnail: None,
            opened: true,
        }),
        [Ending::Message {
            title: AUDIO_FAILED_TITLE,
            line: WITHOUT_SOUND,
        }]
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The name Core takes with an empty file is one the helper records to (its own check),
/// and it is given back however the recording ends without a clip; a file that holds
/// something stays, and is one the helper refuses.
#[test]
fn the_name_taken_for_a_recording_is_accepted_and_given_back_without_a_clip() {
    let dir = record_path("name-taken");
    let _ = std::fs::remove_dir_all(&dir);
    let mut settings = Settings::default();
    settings.recording.auto_save = false;
    let refused = || {
        Ok(VideoReply::Refused {
            reason: ALREADY_RUNNING.into(),
        })
    };
    type End = Box<dyn Fn(&mut Recorder)>;
    let ends: [(&str, End); 6] = [
        (
            "discarded",
            Box::new(|r| drop(r.on_state(RecState::Discarded))),
        ),
        (
            "too short",
            Box::new(|r| drop(r.on_state(RecState::TooShort))),
        ),
        (
            "failed",
            Box::new(|r| {
                drop(r.on_state(RecState::Failed {
                    reason: StopReason::EncoderFailed,
                }));
            }),
        ),
        (
            "refused",
            Box::new(move |r| {
                let child = r.serial;
                drop(r.on_reply(child, Some(r.recording_number), false, refused(), None));
            }),
        ),
        (
            "helper crashed",
            Box::new(|r| {
                r.unreported = None;
                let child = r.serial;
                drop(r.on_exit(child, 0xc000_0005));
            }),
        ),
        ("Facet quits", Box::new(Recorder::finish_for_quit)),
    ];
    for (what, end) in &ends {
        for written in [false, true] {
            let mut a = Ahead::new("name-taken");
            a.start_zone(&settings, &dir.join("data"));
            let VideoRequest::Start { job } = a.next_request() else {
                panic!("no job sent");
            };
            assert!(job.out_path.exists(), "{what}: the name is taken");
            assert!(
                snip_ipc::clip_name_is_free(&job.out_path),
                "{what}: the helper records to it"
            );
            if written {
                std::fs::write(&job.out_path, b"a clip").unwrap();
                assert!(!snip_ipc::clip_name_is_free(&job.out_path));
            }
            end(&mut a.recorder);
            assert!(!a.recorder.active(), "{what}");
            assert_eq!(job.out_path.exists(), written, "{what}");
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A Core that ended while its recording had no picture yet leaves an empty file: the next
/// one removes it once no helper records, and only that file. One with something in it, or
/// another empty one in its place, stays.
#[test]
fn the_next_core_removes_the_empty_file_of_an_unfinished_recording() {
    use std::os::windows::fs::FileTimesExt;
    let dir = record_path("left-empty");
    let _ = std::fs::remove_dir_all(&dir);
    let data = dir.join("data");
    let mut settings = Settings::default();
    settings.recording.auto_save = false;
    let left = || {
        let mut a = Ahead::new("left-empty");
        a.start_zone(&settings, &data);
        let VideoRequest::Start { job } = a.next_request() else {
            panic!("no job sent");
        };
        assert!(job.out_path.exists() && data.join(CLIP_NOTE).exists());
        job.out_path
    };
    let next = || {
        let folders = vec![
            snip_ipc::HELPER_DATA_ARG.to_owned(),
            data.to_str().unwrap().to_owned(),
        ];
        let launcher = Box::new(|_: &[&str]| Err(snip_win::WinError::new("none", 1)));
        let mut r = Recorder::new(launcher, "pipe".into(), folders, Arc::new(|_| {}));
        r.asked = true;
        r
    };
    let state = |state| Ok(VideoReply::State { state });

    let clip = left();
    let _ = next().on_found(Err(IpcError::NoServer), None);
    assert!(!clip.exists(), "no helper: the empty file goes");
    assert!(!data.join(CLIP_NOTE).exists());
    let clip = left();
    let _ = next().on_found(state(RecState::Idle), None);
    assert!(!clip.exists(), "a helper that records nothing");

    // A helper that still records, or can't say, keeps it.
    let clip = left();
    let _ = next().on_found(Err(IpcError::Truncated), None);
    let mut r = next();
    let _ = r.on_found(state(RecState::Finishing), None);
    assert!(clip.exists() && data.join(CLIP_NOTE).exists());
    let _ = r.on_state(RecState::Discarded);
    assert!(!clip.exists(), "until that recording ends without a clip");

    // A clip reported is never touched, whatever is in its file.
    let clip = left();
    let mut r = next();
    let _ = r.on_found(state(RecState::Finishing), None);
    let mut report = finished(StopReason::User, false, false);
    if let RecState::Finished { path, .. } = &mut report {
        path.clone_from(&clip);
    }
    let _ = r.on_state(report);
    assert!(clip.exists() && !data.join(CLIP_NOTE).exists());

    let clip = left();
    std::fs::write(&clip, b"a clip").unwrap();
    let _ = next().on_found(Err(IpcError::NoServer), None);
    assert!(clip.exists(), "something was recorded");
    assert!(!data.join(CLIP_NOTE).exists());

    let clip = left();
    let other = std::fs::File::options().write(true).open(&clip).unwrap();
    let times = std::fs::FileTimes::new().set_created(SystemTime::UNIX_EPOCH);
    other.set_times(times).unwrap();
    drop(other);
    let _ = next().on_found(Err(IpcError::NoServer), None);
    assert!(clip.exists(), "not the file Core made");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_external_clip_stays_in_place_while_its_shared_copy_expires() {
    use snip_win::transfer_file::{ExternalClip, Snapshot};
    use std::fs;

    let data = record_path(&format!("share-external-{}", std::process::id()));
    let folder = snip_ipc::temporary_recordings_folder(&data);
    fs::create_dir_all(&folder).unwrap();
    // Even a name that looks like a Facet recording belongs to the user.
    let path = data.join("Screen Recording 2026-12-30 131342.mp4");
    let movie: &[u8] = b"\0\0\0\x0cftypisom\0\0\0\x0cmoovhead\0\0\0\x0cmdatdata";
    fs::write(&path, movie).unwrap();
    let expected = path.clone();
    let (exit, running) = mpsc::channel();
    let running = std::sync::Mutex::new(Some(running));
    let mut r = Recorder::new(
        Box::new(move |args| {
            assert_eq!(args, ["external-clip", expected.to_str().unwrap()]);
            Ok(VideoChild::simulated(
                running.lock().unwrap().take().unwrap(),
            ))
        }),
        String::new(),
        Vec::new(),
        Arc::new(|_| {}),
    );
    r.temporary = Some(folder.clone());
    r.note = Some(data.join(CLIP_NOTE));
    assert!(r.open_external_clip(&path).is_empty());
    let player = ExternalClip::open_unless(&path, &|| false).unwrap();
    let moved = data.join("moved.mp4");
    assert!(fs::rename(&path, &moved).is_err());
    let mut share = Snapshot::clip(&folder, &path, &|| false).unwrap();
    assert_eq!(share.path().file_name(), path.file_name());
    share.delivered();
    assert!(!r.may_record() && r.blocks_update(|| true));
    r.finish_for_quit();
    assert!(!data.join(CLIP_NOTE).exists());
    let later = SystemTime::now() + TEMPORARY_KEPT * 2;
    assert_eq!(sweep_temporary(&folder, later, &NO_FILES), 0);
    drop(player);
    fs::rename(&path, &moved).unwrap();
    assert_eq!(fs::read(share.path()).unwrap(), movie);
    drop((share, exit));
    assert_eq!(sweep_temporary(&folder, later, &NO_FILES), 1);
    assert_eq!(fs::read(&moved).unwrap(), movie);
    fs::remove_dir_all(data).unwrap();
}

#[test]
fn closing_the_overlay_after_a_clip_claim_retires_only_the_warm_writer() {
    let mut a = Ahead::new("ahead-clip-close");
    a.recorder.launch_ahead(Duration::from_secs(60));
    let path = PathBuf::from("clip.mp4");
    assert!(a.recorder.open_clip(&path).is_empty());
    // Close before the launch result reaches Core. Report marks the end
    // of the ordered requests, without relying on a timeout for absence.
    a.recorder.sync_ahead(false, false, true);
    a.take_launch();
    a.recorder.sync_ahead(false, false, true);
    a.recorder.send(VideoRequest::Report);
    assert_eq!(a.next_request(), VideoRequest::OpenClip { path });
    assert_eq!(a.next_request(), VideoRequest::CancelExpect);
    assert_eq!(a.next_request(), VideoRequest::Report);
    assert_eq!(a.starts(), 1);
}

#[test]
fn a_clip_claim_preserves_selection_changes_and_a_later_start() {
    let mut a = Ahead::new("ahead-clip-reopen");
    let selection = zone(r(0, 0, 400, 300));
    a.recorder.sync_ahead(true, true, true);
    a.take_launch();
    let path = PathBuf::from("clip.mp4");
    assert!(a.recorder.open_clip(&path).is_empty());
    assert_eq!(a.next_request(), VideoRequest::OpenClip { path });
    a.recorder.expect(Some(&selection), 60);
    let expected = VideoRequest::Expect {
        target: target_for(&selection).unwrap(),
        fps: 60,
    };
    assert_eq!(a.next_request(), expected);
    a.recorder.sync_ahead(false, false, true);
    assert_eq!(a.next_request(), VideoRequest::CancelExpect);
    a.recorder.sync_ahead(true, true, true);
    a.recorder.expect(Some(&selection), 60);
    assert_eq!(a.next_request(), expected);

    let dir = record_path("ahead-clip-reopen");
    let mut settings = Settings::default();
    settings.recording.folder = dir.join("videos").to_string_lossy().into_owned();
    a.start_zone(&settings, &dir.join("data"));
    a.recorder.sync_ahead(false, false, true);
    a.recorder.send(VideoRequest::Report);
    assert!(matches!(a.next_request(), VideoRequest::Start { .. }));
    assert_eq!(a.next_request(), VideoRequest::Report);
    assert_eq!(a.starts(), 1);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A clip of an earlier run told of late, while this Core's own job starts: its notice
/// shows, nothing is copied, and the job keeps what it is and its own copy.
#[test]
fn a_late_clip_of_an_earlier_run_leaves_the_current_job_alone() {
    let dir = record_path("late-earlier");
    let _ = std::fs::remove_dir_all(&dir);
    let finished = |path: &Path, thumbnail: Option<PathBuf>| RecState::Finished {
        job_id: None,
        path: path.to_path_buf(),
        duration_ms: 3000,
        stopped: StopReason::User,
        without_sound: false,
        thumbnail,
        opened: false,
    };
    for game in [true, false] {
        let mut a = Ahead::new(&format!("late-earlier-{game}"));
        let mut settings = Settings::default();
        settings.recording.auto_save = false;
        settings.recording.folder = dir.join("saved").to_string_lossy().into_owned();
        let opts = RecordOptions {
            quiet_game: game,
            ..RecordOptions::default()
        };
        let selection = zone(r(0, 0, 1920, 1080));
        assert_eq!(
            a.recorder
                .start(&settings, &dir.join("data"), "s", selection, opts),
            Ok(())
        );
        let VideoRequest::Start { job } = a.next_request() else {
            panic!("no job sent");
        };
        let late = a
            .recorder
            .on_state(finished(&dir.join("earlier.mp4"), None));
        assert!(
            matches!(late.as_slice(), [Ending::Saved { .. }]),
            "{late:?}"
        );
        assert!(a.recorder.active() && a.recorder.unreported.is_some());
        let thumbnail = Some(job.thumbnail_path.clone());
        let own = a
            .recorder
            .on_state(finished(&job.out_path, thumbnail.clone()));
        assert_eq!(
            own,
            [
                Ending::Copy {
                    path: job.out_path.clone(),
                    temporary: !game,
                },
                Ending::Saved {
                    path: job.out_path,
                    thumbnail,
                    warning: None,
                    quiet_game: game,
                },
            ]
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn quiet_game_copy_is_temporary_unless_always_save_is_on() {
    let mut a = Ahead::new("quiet-copy");
    let dir = record_path("quiet-copy");
    let _ = std::fs::remove_dir_all(&dir);
    let mut settings = Settings::default();
    settings.recording.auto_save = false;
    let data = dir.join("data");
    let opts = RecordOptions {
        from_start_bar: false,
        bar_reveal_delay_ms: 0,
        countdown_override: Some(false),
        quiet_game: true,
    };
    let rec_dir = dir.join("saved");
    settings.recording.folder = rec_dir.to_string_lossy().into_owned();
    for save in [false, true] {
        settings.recording.game_always_save = save;
        assert_eq!(
            a.recorder
                .start(&settings, &data, "s", zone(r(0, 0, 1920, 1080)), opts),
            Ok(())
        );
        let VideoRequest::Start { job } = a.next_request() else {
            panic!("no job sent");
        };
        assert!(job.quiet_game);
        assert_eq!(
            job.out_path.starts_with(&rec_dir),
            save,
            "always_save={save}"
        );
        let clip_path = job.out_path.clone();
        let endings = a.recorder.on_state(RecState::Finished {
            job_id: None,
            path: clip_path.clone(),
            duration_ms: 3000,
            stopped: StopReason::User,
            without_sound: false,
            thumbnail: None,
            opened: false,
        });
        assert_eq!(
            endings,
            [
                Ending::Copy {
                    path: clip_path.clone(),
                    temporary: !save,
                },
                Ending::Saved {
                    path: clip_path,
                    thumbnail: None,
                    warning: None,
                    quiet_game: true,
                },
            ]
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}
