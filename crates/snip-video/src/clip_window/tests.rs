use super::*;
use crate::test_dir::TestDir;

#[test]
fn windows_review_external_validation_has_a_limit() {
    let mut slots: Vec<_> = (0..MAX_VALIDATING)
        .map(|_| Validation::begin().unwrap())
        .collect();
    assert!(Validation::begin().is_err());
    slots.pop();
    assert!(Validation::begin().is_ok());
}

#[test]
fn windows_review_failed_decoder_releases_the_source_and_retries() {
    let dir = TestDir::new("decoder-failure");
    let path = std::path::absolute(dir.join("valid.mp4")).unwrap();
    std::fs::write(&path, b"\0\0\0\x08ftyp\0\0\0\x09moov1\0\0\0\x09mdat2").unwrap();
    let guard = ExternalSource::default();
    assert!(load_external(&guard, &path, &|| false, || Err::<(), _>(())).is_err());
    assert!(guard.get().is_none());
    let moved = path.with_extension("tmp");
    std::fs::rename(&path, &moved).unwrap();
    std::fs::rename(&moved, &path).unwrap();
    assert!(load_external(&guard, &path, &|| true, || Ok::<_, ()>(())).is_err());
    load_external(&guard, &path, &|| false, || Ok::<_, ()>(())).unwrap();
    assert!(guard.get().is_some());
}

#[test]
fn external_clips_hide_delete_and_share_waits_for_loading() {
    let scale = 100;
    let layout = clip_layout(Size { w: 640, h: 340 }, scale);
    let mut state = bar_state();
    state.duration_ms = 9 * 3600 * 1000;
    for external in [false, true] {
        for loaded in [false, true] {
            let mut bar = clip_bar(layout.bar, scale, &state);
            file_actions(&mut bar, external, loaded, loaded);
            let button = |id| bar.controls.iter().find(|c| c.id == id);
            assert_eq!(button(ControlId::ClipDelete).is_some(), !external);
            let share = button(ControlId::ClipShare).unwrap();
            assert_eq!(share.state == ControlState::Disabled, !loaded);
        }
    }
}

#[test]
#[ignore = "media: needs the GPU's video engine. Run `cargo test -p snip-video --lib clip_window::tests::external_clip_copy_and_trim_leave_the_source_intact -- --ignored --exact`"]
fn external_clip_copy_and_trim_leave_the_source_intact() {
    use snip_media::{GraphicsDevice, inspect, write_pattern_clip};
    use snip_win::transfer_file::{ExternalClip, Snapshot};
    let files = TestDir::new("external-video");
    let dir = std::path::absolute(files.as_ref()).unwrap();
    let path = dir.join("Fête 画像.MP4");
    let device = GraphicsDevice::new().unwrap();
    write_pattern_clip(&path, Size { w: 960, h: 540 }, 30, 60, &device).unwrap();
    let original = std::fs::read(&path).unwrap();
    let lock = ExternalClip::open_unless(&path, &|| false).unwrap();
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
    assert!(std::fs::File::options().write(true).open(&path).is_err());
    let source = inspect(&path).unwrap();
    assert!(source.has_audio);
    assert_eq!(source.frames, 60);
    let copied = copy_to_clipboard(path.clone(), |paths| {
        assert_eq!(paths, std::slice::from_ref(&path));
        Ok(())
    });
    assert!(matches!(copied, Done::Copied(Ok(()))));
    let copy = dir.join("saved elsewhere.mp4");
    assert!(copy_clip(&path, &copy, true, &|| false, &|| {}));
    assert_eq!(std::fs::read(&copy).unwrap(), original);
    let alias = dir.join("another name.mp4");
    std::fs::hard_link(&path, &alias).unwrap();
    assert!(!copy_clip(&path, &path, true, &|| false, &|| {}));
    assert!(!copy_clip(&path, &alias, true, &|| false, &|| {}));
    assert!(!separate_destination(&path, &alias));
    assert!(separate_destination(&path, &copy));
    assert_eq!(std::fs::read(&alias).unwrap(), original);
    let snapshot = Snapshot::clip(&dir, &path, &|| false).unwrap();
    assert_eq!(std::fs::read(snapshot.path()).unwrap(), original);
    drop(snapshot);
    let range = TrimRange { first: 5, last: 44 };
    let cancelled = AtomicBool::new(false);
    let out = dir.join("a trim.mp4");
    let stop = AtomicBool::new(true);
    assert!(matches!(
        trimming::write_trim(&path, range, &stop, &|_| {}, Some(&out)),
        Err(MediaError::Cancelled)
    ));
    assert!(!out.exists());
    trimming::write_trim(&path, range, &cancelled, &|_| {}, Some(&out))
        .unwrap()
        .keep();
    let trimmed = inspect(&out).unwrap();
    assert!(trimmed.has_audio);
    assert_eq!(trimmed.frames, 40);
    assert!(trimming::write_trim(&path, range, &cancelled, &|_| {}, Some(&path)).is_err());
    assert_eq!(std::fs::read(&path).unwrap(), original);
    drop(lock);
}

/// A clip window for `clip` that never shows.
fn hidden_window(clip: &Path) -> ClipWindow {
    let renderer = Renderer::new(snip_render::Backend::Software).unwrap();
    let window = ClipWindow::make(Rc::new(renderer), clip.to_owned(), Arc::new(|| {})).unwrap();
    window.state.borrow_mut().tip_show = |_| {};
    window
}

#[test]
fn dirty_areas_are_clipped_and_a_bridge_merges_both_sides() {
    let area = |left, right| Rect {
        left,
        top: 0,
        right,
        bottom: 10,
    };
    let client = area(0, 100);
    let mut parts = vec![
        area(-20, -1),
        area(-5, 15),
        area(30, 45),
        area(90, 110),
        area(14, 31),
    ];
    merge(&mut parts, &client);
    assert_eq!(parts, [area(90, 100), area(0, 45)]);
    merge(&mut parts, &area(50, 80));
    assert!(parts.is_empty());
}

#[test]
fn a_scrub_seeks_to_the_release_point_even_without_a_last_move() {
    let window = hidden_window(Path::new("no-such-clip.mp4"));
    let mut s = window.state.borrow_mut();
    s.frames = 600;
    s.relayout();
    for (x, expected) in [
        (s.layout.timeline.right + 4, 599),
        (s.layout.timeline.left - 4, 0),
    ] {
        s.scrubbing = Some(false);
        s.left_up(Point { x, y: 0 }, Instant::now());
        assert_eq!(s.position, expected);
        assert!(s.scrubbing.is_none());
    }
}

#[test]
fn clicking_the_first_picture_queues_play_while_the_clip_opens() {
    let window = hidden_window(Path::new("no-such-clip.mp4"));
    let mut s = window.state.borrow_mut();
    let now = Instant::now();
    let plate = s.layout.plate;
    let centre = Point {
        x: (plate.left + plate.right) / 2,
        y: (plate.top + plate.bottom) / 2,
    };
    s.loading = true;
    s.left_down(centre, now);
    assert!(!s.play_queued, "empty plate");
    s.video = Size { w: 48, h: 96 };
    s.stand_in = Some(s.renderer.image(&Bitmap::new(s.video)).unwrap());
    s.not_ready = true;
    s.left_down(
        Point {
            x: plate.left,
            ..centre
        },
        now,
    );
    assert!(!s.play_queued, "letterbox");
    s.left_down(centre, now);
    assert!(s.play_queued && s.bar_state.playing);
    assert!(opens_playing(None, s.play_queued));
    let paused = Resume {
        frame: 3,
        playing: false,
    };
    assert!(!opens_playing(Some(paused), true), "opened again");
    s.left_down(centre, now);
    assert!(!s.play_queued && !s.bar_state.playing);
    assert!(!opens_playing(None, s.play_queued));
}

#[test]
fn the_first_picture_fades_in_over_the_empty_plate() {
    let t0 = Instant::now();
    let mut first = Presence::new(TIP, true);
    first.set(true, t0);
    let (half, end) = (t0 + FAST_EASE / 2, t0 + FAST_EASE);
    assert_eq!(first.opacity(t0), 0.0);
    assert!((0.1..0.9).contains(&first.opacity(half)));
    assert!(first.running(half));
    assert_eq!(first.opacity(end), 1.0);
    assert!(!first.running(end));
    let mut off = Presence::new(TIP, false);
    off.set(true, t0);
    assert_eq!(off.opacity(t0), 1.0, "without animations");
    // Effects toggled off while awaited still allow the picture to arrive at full opacity.
    let mut awaited = Presence::new(TIP, true);
    awaited.set_enabled(false);
    assert!(!awaited.shown());
    awaited.set(true, half);
    assert_eq!(awaited.opacity(half), 1.0);
    assert!(!awaited.running(half));
}

/// Played, then paused: the player said frame 57 last, but the frame it made before the
/// pause, 58, is the one on screen.
#[test]
fn a_step_after_a_pause_goes_from_the_frame_shown() {
    let span = (0, 599);
    assert_eq!(paused_playhead(57, Some(58), false), 58);
    assert_eq!(step_target(57, Some(58), false, 1, span), Some(59));
    assert_eq!(step_target(57, Some(58), false, -1, span), Some(57));
    // A seek on its way: from the frame sought, not the old picture.
    assert_eq!(paused_playhead(120, Some(58), true), 120);
    assert_eq!(step_target(120, Some(58), true, 1, span), Some(121));
    // Nothing shown yet, or at the end of the span.
    assert_eq!(step_target(0, None, true, 1, span), Some(1));
    assert_eq!(step_target(598, Some(599), false, 1, span), None);
    assert_eq!(step_target(1, Some(0), false, -1, span), None);
}

#[test]
fn clip_and_trim_shortcuts_respect_modifiers_mode_and_repeat() {
    use ClipAction::*;
    for (key, ctrl, repeat, expected) in [
        (VK_SPACE.0, false, false, Some(PlayPause)),
        (VK_LEFT.0, false, false, Some(StepBack)),
        (VK_RIGHT.0, false, false, Some(StepForward)),
        (u16::from(b'M'), false, false, Some(Mute)),
        (u16::from(b'E'), true, false, Some(Trim)),
        (u16::from(b'G'), true, false, Some(Gif)),
        (u16::from(b'C'), true, false, Some(Copy)),
        (u16::from(b'S'), true, false, Some(SaveAs)),
        (VK_DELETE.0, false, false, Some(Delete)),
        (VK_DELETE.0, true, false, None),
        (VK_DELETE.0, false, true, None),
        (u16::from(b'C'), false, false, None),
        (u16::from(b'M'), true, false, None),
        (VK_SPACE.0, true, false, None),
        (VK_SPACE.0, false, true, None),
        (u16::from(b'M'), false, true, None),
        (u16::from(b'S'), true, true, None),
        (VK_RIGHT.0, false, true, Some(StepForward)),
        (VK_LEFT.0, false, true, Some(StepBack)),
    ] {
        assert_eq!(
            clip_key(key, ctrl, repeat),
            expected,
            "{key:#x}, ctrl={ctrl}, repeat={repeat}"
        );
    }
    for (key, action) in [(VK_RETURN.0, TrimApply), (VK_ESCAPE.0, TrimCancel)] {
        assert_eq!(trim_key(key, false, true, false), Some(action), "{key:#x}");
        for (ctrl, trim, repeat) in [
            (false, false, false),
            (false, true, true),
            (true, true, false),
        ] {
            assert_eq!(
                trim_key(key, ctrl, trim, repeat),
                None,
                "{key:#x}, ctrl={ctrl}, trim={trim}, repeat={repeat}"
            );
        }
    }
    assert_eq!(trim_key(VK_SPACE.0, false, true, false), None);
    assert_eq!(trim_key(u16::from(b'E'), true, true, false), None);
    for (id, action) in [
        (ControlId::ClipCopy, Copy),
        (ControlId::ClipFolder, OpenFolder),
        (ControlId::ClipShare, Share),
        (ControlId::ClipDelete, Delete),
        (ControlId::ClipMute, Mute),
        (ControlId::TrimApply, TrimApply),
        (ControlId::TrimCancel, TrimCancel),
    ] {
        assert_eq!(action_of(id), Some(action), "{id:?}");
    }
}

#[test]
fn no_recycle_bin_asks_then_deletes_for_good_or_reopens() {
    use std::cell::RefCell;
    let clip = Path::new("D:/clips/Screen Recording 1.mp4");
    let log = RefCell::new(Vec::new());
    let recycle = |_: &Path| {
        log.borrow_mut().push("recycle");
        Err(RecycleError::NoRecycleBin)
    };
    let remove_ok = |p: &Path| {
        assert_eq!(p, clip);
        log.borrow_mut().push("removed");
        Ok(())
    };
    let remove_fails = |_: &Path| {
        log.borrow_mut().push("remove failed");
        Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
    };
    let release = || log.borrow_mut().push("player released");

    for (in_use, expected) in [(false, DeleteEnd::Gone), (true, DeleteEnd::Failed)] {
        let move_file = |path: &Path| {
            assert_eq!(path, clip);
            log.borrow_mut().push("moved");
            if in_use {
                Err(RecycleError::Failed(WinError::new("recycle: delete", -1)))
            } else {
                Ok(())
            }
        };
        assert_eq!(
            delete_clip(clip, release, &move_file, None),
            expected,
            "in use: {in_use}"
        );
        assert_eq!(
            *log.borrow(),
            ["player released", "moved"],
            "in use: {in_use}"
        );
        log.borrow_mut().clear();
    }
    // First Delete: asks, nothing removed.
    let end = delete_clip(clip, release, &recycle, None);
    assert_eq!(end, DeleteEnd::NoRecycleBin);
    assert_eq!(*log.borrow(), ["player released", "recycle"]);

    // Delete: removed, then the window closes.
    assert_eq!(delete_for_good(clip, &remove_ok), DeleteEnd::Gone);
    assert_eq!(*log.borrow(), ["player released", "recycle", "removed"]);

    let dir = TestDir::new("delete-answer");
    let window = hidden_window(&dir.join("absent.mp4"));
    let mut state = window.state.borrow_mut();
    let resume = Resume {
        frame: 3,
        playing: true,
    };
    let now = Instant::now();
    state.deleting = true;
    state.deleted(end, resume, now);
    assert!(state.delete_ask.asking());
    assert_eq!(
        state.delete_ask_key(VK_ESCAPE.0, false, false, false, now),
        Some(true)
    );
    assert!(!state.delete_ask.said_delete());
    assert!(state.loading && !state.deleting && state.toast.is_none());

    let failed = delete_for_good(clip, &remove_fails);
    assert_eq!(failed, DeleteEnd::Failed);
    state.loading = false;
    state.deleting = true;
    state.deleted(failed, resume, now);
    assert!(state.loading && !state.deleting);
    assert_eq!(
        state.toast.as_ref().map(|t| t.text.as_str()),
        Some(DELETE_FAILED)
    );

    // Said Delete in this window already: the next Delete removes without asking.
    log.borrow_mut().clear();
    let end = delete_clip(clip, release, &recycle, Some(&remove_ok));
    assert_eq!(end, DeleteEnd::Gone);
    assert_eq!(*log.borrow(), ["player released", "recycle", "removed"]);
}

/// A temporary clip (auto-save off) offers no folder and no Delete, by button or by the
/// Delete key; the rest it offers as a saved clip does.
#[test]
fn a_temporary_clip_offers_no_folder_and_no_delete() {
    use ClipAction::*;
    let delete = clip_key(VK_DELETE.0, false, false).unwrap();
    assert!(!offered(delete, true));
    assert!(offered(delete, false));
    assert!(!offered(OpenFolder, true));
    assert!(offered(OpenFolder, false));
    for a in [PlayPause, Trim, Gif, Copy, SaveAs, Share] {
        assert!(offered(a, true), "{a:?}");
    }
}

#[test]
fn a_clip_fits_the_screen_and_centres_the_video() {
    let client = Size { w: 1400, h: 700 };
    let l = clip_layout(client, 100);
    // 16:9 in a wider plate: full height, centred across.
    let v = fit_video(l.plate, Size { w: 1920, h: 1080 });
    assert_eq!(v.height(), l.plate.height());
    let mid = (l.plate.left + l.plate.right) / 2;
    assert!(((v.left + v.right) / 2 - mid).abs() <= 1);
    // A window for a 4K video on a 1080p work area fits it; a small one grows to the
    // least size.
    let c = client_for(Size { w: 3840, h: 2160 }, Size { w: 1920, h: 1040 }, 100);
    assert!(c.w <= 1536 && c.h <= 832 + 1, "{c:?}");
    let small = client_for(Size { w: 200, h: 100 }, Size { w: 1920, h: 1040 }, 100);
    assert_eq!((small.w, small.h), (640, 340));
}

fn bar_state() -> ClipBarState {
    ClipBarState {
        playing: false,
        muted: false,
        position_ms: 0,
        duration_ms: 42_000,
        trimming: false,
        busy: None,
        kept_ms: 0,
        kept_frames: 0,
        temporary: false,
    }
}

#[test]
fn tab_wraps_through_the_timeline_or_trim_handles_and_skips_disabled_buttons() {
    use ControlId::*;
    assert_eq!(focus_lead_for(false, false, true), [ClipTimeline]);
    assert!(focus_lead_for(false, false, false).is_empty());
    assert_eq!(focus_lead_for(true, false, true), [TrimStart, TrimEnd]);
    assert!(focus_lead_for(true, true, true).is_empty());
    let l = clip_layout(Size { w: 1000, h: 640 }, 100);
    for (trimming, held, backwards, expected) in [
        (
            false,
            false,
            false,
            &[
                ClipTimeline,
                ClipPlay,
                ClipVolume,
                ClipTrim,
                ClipGif,
                ClipCopy,
                ClipSaveAs,
                ClipShare,
                ClipFolder,
                ClipDelete,
                ClipTimeline,
            ][..],
        ),
        (
            false,
            false,
            true,
            &[
                ClipDelete,
                ClipFolder,
                ClipShare,
                ClipSaveAs,
                ClipCopy,
                ClipGif,
                ClipTrim,
                ClipVolume,
                ClipPlay,
                ClipTimeline,
                ClipDelete,
            ],
        ),
        (
            false,
            true,
            false,
            &[
                ClipPlay, ClipVolume, ClipTrim, ClipGif, ClipFolder, ClipPlay,
            ],
        ),
        (
            true,
            false,
            false,
            &[
                TrimStart, TrimEnd, ClipPlay, TrimCancel, TrimApply, TrimStart,
            ],
        ),
    ] {
        let mut bar = clip_bar(
            l.bar,
            100,
            &ClipBarState {
                trimming,
                ..bar_state()
            },
        );
        if held {
            hold(&mut bar, HELD_WHILE_PREPARING, true);
            hold(&mut bar, &[ClipDelete], true);
        }
        let lead = focus_lead_for(trimming, false, !held);
        let mut at = None;
        for &id in expected {
            at = next_clip_focus(&bar, lead, at, backwards);
            assert_eq!(
                at,
                Some(id),
                "trim={trimming}, held={held}, backwards={backwards}"
            );
        }
        if held {
            hold(&mut bar, HELD_WHILE_PREPARING, false);
            hold(&mut bar, &[ControlId::ClipDelete], false);
            assert!(bar.controls.iter().all(|c| c.state == ControlState::Normal));
        }
    }
}

#[test]
fn the_timeline_tooltip_shows_the_time_under_the_pointer() {
    assert_eq!(timeline_time(7_009), "0:07.00");
    assert_eq!(timeline_time(3_723_075), "1:02:03.07");
    // Frame 1104 of a 60 fps clip, as the window works it out.
    let ms = snip_media::time_of(1104, 60) / (TICKS_PER_SECOND / 1000);
    assert_eq!(timeline_time(u64::try_from(ms).unwrap_or(0)), "0:18.40");

    let screen = Rect {
        left: 0,
        top: 0,
        right: 1920,
        bottom: 1040,
    };
    for scale in [100u32, 150] {
        let l = clip_layout(Size { w: 1200, h: 760 }, scale);
        let row = l.timeline;
        let t = timeline_tooltip(row, 500, 18_400, scale, screen);
        assert_eq!(t.text, "0:18.40");
        // Near the screen's edge: kept inside it.
        let edge = Rect {
            left: 0,
            top: 0,
            right: row.right + 4,
            bottom: 1040,
        };
        let kept = timeline_tooltip(row, row.right, 42_000, scale, edge);
        assert!(
            kept.rect.right <= edge.right && kept.rect.left >= 0,
            "{kept:?}"
        );
    }
}

#[test]
fn a_click_while_trimming_seeks_inside_the_kept_part() {
    let row = Rect {
        left: 0,
        top: 0,
        right: 599,
        bottom: 60,
    };
    let t = timeline_bar(row, 600, 200, Some((100, 400)));
    let seeks = [50, 250, 590].map(|x| seek_frame_at(&t, x, 600, (100, 400)));
    assert_eq!(seeks, [100, 250, 400]);
}

/// The handles never cross, keep at least half a second (what a trim takes) and stay
/// inside the clip; each moves only its own end.
#[test]
fn trim_handles_are_clamped() {
    use ControlId::{TrimEnd, TrimStart};
    assert_eq!(min_kept_frames(60), 30);
    assert_eq!(min_kept_frames(30), 15);
    for fps in [24u8, 25, 29, 30, 50, 59, 60] {
        let k = min_kept_frames(fps);
        // From any first frame, k frames last half a second, k - 1 do not.
        for first in [0u64, 1, 7, 454] {
            let span =
                |n: u64| snip_media::time_of(first + n, fps) - snip_media::time_of(first, fps);
            assert!(span(k) >= snip_media::TOO_SHORT, "{fps} fps from {first}");
            assert!(
                span(k - 1) < snip_media::TOO_SHORT,
                "{fps} fps from {first}"
            );
        }
    }
    let r = |first, last| TrimRange { first, last };
    let whole = r(0, 599);
    assert_eq!(drag_trim(whole, TrimStart, 137, 600, 30), r(137, 599));
    assert_eq!(drag_trim(whole, TrimEnd, 300, 600, 30), r(0, 300));
    // Past the other handle: held half a second before it.
    assert_eq!(drag_trim(r(100, 200), TrimStart, 190, 600, 30), r(171, 200));
    assert_eq!(drag_trim(r(100, 200), TrimEnd, 20, 600, 30), r(100, 129));
    // Past the clip's ends.
    assert_eq!(drag_trim(r(100, 200), TrimEnd, 9_000, 600, 30), r(100, 599));
    // A clip shorter than half a second: whole, the handles at its ends.
    assert_eq!(drag_trim(r(0, 19), TrimStart, 5, 20, 30), r(0, 19));
    assert_eq!(drag_trim(r(0, 19), TrimEnd, 5, 20, 30), r(0, 19));
    // Not a handle: nothing moves.
    assert_eq!(drag_trim(whole, ControlId::ClipPlay, 5, 600, 30), whole);
}

/// The readouts and the bar read the timeline's frames to the millisecond (for example
/// frames 454 to 1613 at 60 fps).
#[test]
fn trim_readouts_read_the_frames() {
    let range = TrimRange {
        first: 454,
        last: 1613,
    };
    assert_eq!(
        trim_readouts(range, 60),
        [
            ("0:07.567".to_owned(), "frame 454".to_owned()),
            ("0:26.883".to_owned(), "frame 1613".to_owned())
        ]
    );
    assert_eq!(kept_of(range, 60), (19_333, 1160));
    assert_eq!(exact_ms(933, 60), 15_550);
    // The strip's twelve frames: the middle of each twelfth.
    let f = strip_frames(2520);
    assert_eq!((f[0], f[11]), (105, 2415));
    assert!(f.windows(2).all(|w| w[0] < w[1]));
    assert_eq!(strip_frames(5), [0, 0, 1, 1, 1, 2, 2, 3, 3, 3, 4, 4]);
}

/// The trimmed copy never takes the place of a file that appeared under its name
/// meanwhile: it takes the next number.
#[test]
fn the_trimmed_copy_never_replaces_a_file() {
    let dir = TestDir::new("place");
    let original = dir.join("clip.mp4");
    let taken = dir.join("clip (trimmed).mp4");
    let temp = dir.join("~clip (trimmed).mp4.trim");
    let ok = std::fs::write(&original, b"original").is_ok()
        && std::fs::write(&taken, b"another window's copy").is_ok()
        && std::fs::write(&temp, b"this copy").is_ok();
    assert!(ok);
    // The name was free when it was looked at: it is not by the time the copy moves.
    let placed = place_trimmed(&temp, &original, |_| false);
    let read = |p: &Path| std::fs::read(p).unwrap_or_default();
    let result = (
        placed.as_ref().ok().cloned(),
        read(&taken),
        read(&dir.join("clip (trimmed) (2).mp4")),
        temp.exists(),
    );
    assert_eq!(
        result,
        (
            Some(dir.join("clip (trimmed) (2).mp4")),
            b"another window's copy".to_vec(),
            b"this copy".to_vec(),
            false
        )
    );
}

#[test]
fn a_clip_is_held_until_its_player_or_the_remux_has_it() {
    let dir = TestDir::new("load-held");
    let (path, moved) = (dir.join("clip.mp4"), dir.join("moved.mp4"));
    std::fs::write(&path, b"clip").unwrap();
    let held = || {
        use std::os::windows::fs::OpenOptionsExt;
        let clip = std::fs::File::options()
            .read(true)
            .share_mode(3)
            .open(&path);
        Some(clip.unwrap())
    };
    load_held(held(), &|| unreachable!("a plain clip"), |_| {
        assert!(std::fs::rename(&path, &moved).is_err());
    });
    load_held(held(), &|| {}, |remuxing| {
        assert!(std::fs::rename(&path, &moved).is_err());
        remuxing();
        std::fs::rename(&path, &moved).unwrap();
    });
}

#[test]
fn closing_with_an_unread_trim_result_removes_only_that_copy() {
    let dir = TestDir::new("closed-after-trim");
    for replace in [false, true] {
        let path = dir.join(format!("pending-{replace}.mp4"));
        std::fs::write(&path, b"copy").unwrap();
        let mut copy = PendingTrim::new(path.clone()).unwrap();
        let (done, removed) = mpsc::channel();
        copy.cleaned = Some(done);
        let (tx, rx) = mpsc::channel();
        let cancel = AtomicBool::new(false);
        let moved = dir.join("moved.mp4");
        if replace {
            std::fs::rename(&path, &moved).unwrap();
            std::fs::write(&path, b"mine").unwrap();
        }
        report_trim(Ok(copy), &cancel, 1, &tx);
        assert!(path.exists());
        if replace {
            assert!(matches!(
                rx.try_recv(),
                Ok(Done::Trimmed(1, TrimEnd::Failed))
            ));
        } else {
            // A queued result keeps the name until the window accepts or drops it.
            assert_eq!(
                std::fs::rename(&path, &moved).unwrap_err().raw_os_error(),
                Some(32)
            );
        }
        cancel.store(true, Ordering::Relaxed);
        drop(rx);
        // The sender is dropped with the worker, after its file handle.
        assert_eq!(
            removed.recv_timeout(Duration::from_secs(5)),
            Err(mpsc::RecvTimeoutError::Disconnected)
        );
        if replace {
            assert_eq!(std::fs::read(path).unwrap(), b"mine");
            assert_eq!(std::fs::read(moved).unwrap(), b"copy");
        } else {
            assert!(!path.exists());
        }
    }
    for (id, cancelled) in [(1, false), (2, false), (3, true)] {
        let path = dir.join(format!("reported-{id}.mp4"));
        std::fs::write(&path, b"copy").unwrap();
        let (tx, rx) = mpsc::channel();
        let receiver = (id != 2).then_some(rx);
        let copy = PendingTrim::new(path.clone()).unwrap();
        report_trim(Ok(copy), &AtomicBool::new(cancelled), id, &tx);
        if let Some(rx) = receiver {
            match rx.try_recv().unwrap() {
                Done::Trimmed(1, TrimEnd::Saved(copy)) if id == 1 => {
                    assert_eq!(copy.keep(), path)
                }
                Done::Trimmed(3, TrimEnd::Cancelled) if id == 3 => (),
                _ => panic!("wrong trim result for job {id}"),
            }
        }
        assert_eq!(path.exists(), id == 1, "job {id}");
    }
}

/// Apply starts a trim; while a cancelled one winds down it waits for it with its place
/// on the clipboard, and while one runs it does nothing. A clip shorter than a trim can keep has Apply disabled.
#[test]
fn apply_waits_for_a_cancelled_trim_and_holds_for_a_short_clip() {
    let (asked, mut queued) = (ClipTicket::at_sequence(7), None);
    assert!(apply_now(None, asked, &mut queued));
    assert!(!apply_now(Some(false), asked, &mut queued) && queued.is_none());
    assert!(!apply_now(Some(true), asked, &mut queued));
    assert_eq!(queued, Some(asked));
    let l = clip_layout(Size { w: 1000, h: 640 }, 100);
    let mut bar = clip_bar(
        l.bar,
        100,
        &ClipBarState {
            trimming: true,
            ..bar_state()
        },
    );
    let apply = |bar: &Bar| {
        bar.controls
            .iter()
            .find(|c| c.id == ControlId::TrimApply)
            .map(|c| c.state)
    };
    hold(&mut bar, &[ControlId::TrimApply], true);
    assert_eq!(apply(&bar), Some(ControlState::Disabled));
    hold(&mut bar, &[ControlId::TrimApply], false);
    assert_eq!(apply(&bar), Some(ControlState::Normal));
    assert!(too_short_to_trim(29, 60));
    assert!(!too_short_to_trim(30, 60));
}

/// A player's drop waits for its thread: it happens elsewhere, never on the window's.
#[test]
fn a_dropped_player_never_waits_on_the_window_thread() {
    /// Its drop waits (up to 2 s) for the test's word, then says it has run.
    struct Slow(Receiver<()>, Sender<()>);
    impl Drop for Slow {
        fn drop(&mut self) {
            let _ = self.0.recv_timeout(Duration::from_secs(2));
            let _ = self.1.send(());
        }
    }
    let (go, wait) = mpsc::channel();
    let (ran, done) = mpsc::channel();
    drop_elsewhere("test-drop", Slow(wait, ran));
    // Here at once: had the drop run on this thread, it would have given up waiting
    // and gone, and this word would find no one.
    assert!(go.send(()).is_ok());
    assert!(done.recv_timeout(Duration::from_secs(5)).is_ok());
}

#[test]
fn a_moved_clip_never_replaces_the_clipboard_with_a_dead_path() -> std::io::Result<()> {
    let dir = TestDir::new("copy-path");
    let clip = dir.join("clip.mp4");
    let moved = dir.join("moved.mp4");
    std::fs::write(&clip, b"recording")?;
    let mut published = Vec::new();
    let mut copy = || {
        copy_to_clipboard(clip.clone(), |paths| {
            published.extend_from_slice(paths);
            Ok(())
        })
    };
    let present = copy();
    std::fs::rename(&clip, &moved)?;
    let absent = copy();
    std::fs::create_dir(&clip)?;
    let folder = copy();
    assert_eq!(published, [clip]);
    assert!(matches!(present, Done::Copied(Ok(()))));
    for result in [absent, folder] {
        assert!(matches!(result, Done::Missing));
    }
    Ok(())
}

/// Something copied since the clip's copy was asked for stays on the clipboard: the clip
/// is not on it, and nothing failed, so the window says neither. The window stays hidden.
#[test]
fn a_newer_copy_is_no_failed_copy() {
    let window = hidden_window(Path::new("no-such-clip.mp4"));
    let said = |copy| {
        let mut s = window.state.borrow_mut();
        s.toast = None;
        assert!(s.tx.send(Done::Copied(copy)).is_ok());
        s.turn(Instant::now());
        s.toast.take().map(|t| t.text)
    };
    assert_eq!(said(Err(ClipError::Newer)), None);
    assert_eq!(said(Err(ClipError::Busy)).as_deref(), Some(COPY_FAILED));
    assert_eq!(said(Ok(())).as_deref(), Some(COPIED));
}

/// Trim left and entered again before the first strip's worker has stopped: its answer
/// asks for the frames once more, and a decode that fails by itself is not repeated.
/// The window stays hidden; the workers find no clip.
#[test]
fn a_strip_stopped_and_wanted_again_is_asked_for_once_more() {
    let clip = PathBuf::from("no-such-clip.mp4");
    let window = hidden_window(&clip);
    let mut s = window.state.borrow_mut();
    let generation = s.renderer.generation();
    let trim = Some(TrimEdit {
        range: TrimRange { first: 0, last: 99 },
        drag: None,
    });
    s.frames = 100;
    s.trim = trim;
    s.request_strip();
    s.leave_trim(Instant::now());
    s.trim = trim;
    s.request_strip();
    s.strip_loaded(Err("cancelled"), generation, &clip);
    assert!(s.strip_job.is_some(), "asked for again");
    s.strip_loaded(Err("disk"), generation, &clip);
    assert!(s.strip_job.is_none(), "a failed decode is not repeated");
    // One worker each for the first request and the one after its answer.
    let answered = |s: &State| s.rx.recv_timeout(Duration::from_secs(30)).is_ok();
    assert!(answered(&s) && answered(&s));
    // Left for good: nothing more is asked for.
    s.request_strip();
    s.leave_trim(Instant::now());
    s.strip_loaded(Err("cancelled"), generation, &clip);
    assert!(s.strip_job.is_none());
    assert!(answered(&s));
    assert!(s.rx.try_recv().is_err());
}

/// A toast that comes in over a clip is painted whole before its frames stop: it stays
/// so for as long as it holds. The window stays hidden.
#[test]
fn a_toast_over_a_clip_comes_to_rest_whole() {
    let window = hidden_window(Path::new("no-such-clip.mp4"));
    snip_render::assert_last_frame_is_settled(
        "the clip window's toast",
        Duration::from_secs(1),
        &(255, 0),
        || {
            let mut s = window.state.borrow_mut();
            // As if on screen, at rest.
            (s.shown, s.animate, s.whole) = (true, true, false);
            s.toast = None;
            s.show_toast(ToastKind::Note, "Saved");
            s.parts.clear();
            let since = s.toast.as_ref().map(|t| t.since);
            ((255, i32::MAX), since.unwrap_or_else(Instant::now))
        },
        |drawn, now| {
            let mut s = window.state.borrow_mut();
            if !s.needs_frame(now) {
                return None;
            }
            s.toast_frame(now);
            if !s.parts.is_empty()
                && let Some(t) = s.toast_shown(now)
            {
                *drawn = (t.opacity, t.offset);
            }
            s.parts.clear();
            Some(*drawn)
        },
    );
}

#[test]
fn clip_window_glyphs_reverse_from_where_they_are() {
    let window = hidden_window(Path::new("no-such-clip.mp4"));
    let mut s = window.state.borrow_mut();
    let t0 = Instant::now();
    let ms = |n: u64| t0 + Duration::from_millis(n);
    s.animations_changed(false);
    s.animations_changed(true);
    (s.frames, s.shown, s.whole) = (600, true, false);

    // Mute glyph: 83 ms decelerate forward + inverse-decelerate reversal + snap.
    let check_glyph = |s: &State, since: Instant, old: char, from_ms: u64| {
        for m in 0..=90 {
            let t = ms(from_ms + m);
            let el = t.saturating_duration_since(since);
            let got = s.glyphs.at(ControlId::ClipVolume, t);
            let want = (el < STATE_BLEND).then(|| {
                (
                    old,
                    snip_render::decelerate(el.as_secs_f32() / STATE_BLEND.as_secs_f32()),
                )
            });
            assert_eq!(got.map(|(c, _)| c), want.map(|(c, _)| c), "glyph {m} ms");
            if let (Some((_, a)), Some((_, b))) = (got, want) {
                assert!((a - b).abs() < 1e-5, "glyph {m} ms: {a} vs {b}");
            }
        }
    };
    s.set_muted(true, t0);
    check_glyph(&s, t0, VOLUME_ICON, 0);
    assert!(s.bar_moving(ms(41)) && !s.bar_moving(ms(83)));
    s.set_muted(false, ms(41));
    let rev = ms(41)
        - STATE_BLEND.mul_f32(snip_render::decelerate_inverse(
            1.0 - snip_render::decelerate(41.0 / 83.0),
        ));
    check_glyph(&s, rev, MUTE_ICON, 41);
    assert!(s.bar_moving(ms(41)) && !s.bar_moving(ms(124)));
    s.snap_play_glyph(PAUSE_ICON, ms(190));
    s.snap_play_glyph(PLAY_ICON, ms(195));
    assert_eq!(s.glyphs.at(ControlId::ClipPlay, ms(195)), None);
    (s.play_queued, s.loading) = (false, true);
    s.play_pause(ms(200));
    assert!(s.bar_moving(ms(220)) && !s.flyout_moving(ms(220)));
}

#[test]
fn clip_window_handles_and_mark_match_reversals_and_effects_off() {
    let window = hidden_window(Path::new("no-such-clip.mp4"));
    let mut s = window.state.borrow_mut();
    let t0 = Instant::now();
    let ms = |n: u64| t0 + Duration::from_millis(n);
    s.animations_changed(false);
    s.animations_changed(true);
    (s.frames, s.shown, s.whole) = (600, true, false);

    // Trim handles: 83 ms hover/reversal, immediate press (no SetCapture), release blend.
    let range = TrimRange {
        first: 0,
        last: 599,
    };
    s.trim = Some(TrimEdit { range, drag: None });
    s.relayout();
    s.parts.clear();
    s.handle_hover = Some(ControlId::TrimStart);
    s.sync_timeline_motion(ms(400));
    assert!(!s.parts.is_empty() && s.timeline_moving(ms(441)) && !s.timeline_moving(ms(483)));
    s.parts.clear();
    s.sync_timeline_motion(ms(450));
    assert!(s.parts.is_empty());
    s.handle_hover = None;
    s.sync_timeline_motion(ms(441));
    assert!(s.timeline_moving(ms(441)) && !s.timeline_moving(ms(524)));
    s.trim.as_mut().unwrap().drag = Some(HandleDrag::new(ControlId::TrimStart, 0, 0, 0, false));
    s.sync_timeline_motion(ms(600));
    assert!(!s.timeline_moving(ms(600)));
    s.trim.as_mut().unwrap().drag = None;
    s.sync_timeline_motion(ms(600));
    assert!(s.timeline_moving(ms(641)) && !s.timeline_moving(ms(683)));

    // Pause mark: 167 ms linear, reversal scales by distance, interrupted play/pause ends at 170 ms.
    s.leave_trim(ms(610));
    s.layout_k = trim_progress(&s.trim_presence, ms(900));
    (s.whole, s.moving) = (false, Moving::default());
    s.set_mark(true, ms(900));
    for m in 0..=170 {
        assert!((s.mark.at(ms(900 + m)) - (m as f32 / 167.0).min(1.0)).abs() < 1e-4);
    }
    let half = s.mark.at(ms(983));
    s.set_mark(false, ms(983));
    for m in 0..=90 {
        assert!((s.mark.at(ms(983 + m)) - (half - m as f32 / 167.0).max(0.0)).abs() < 1e-4);
    }
    s.parts.clear();
    assert!(s.needs_frame(ms(1023)) && !s.needs_frame(ms(1067)));
    s.mark = HintOpacity::full(ms(2000));
    s.set_mark(false, ms(2000));
    let tick = |s: &mut State, n: u64| {
        let due = s.needs_frame(ms(n));
        s.frame(ms(n));
        (due, s.moving.mark)
    };
    assert_eq!(tick(&mut s, 2000), (true, true));
    s.set_mark(true, ms(2085));
    let got = [2085, 2165, 2170, 2175].map(|n| tick(&mut s, n));
    assert_eq!(
        got,
        [(true, true), (true, true), (true, false), (false, false)]
    );
    s.set_muted(true, ms(2500));
    s.animations_changed(false);
    assert!(!s.bar_moving(ms(2510)) && !s.timeline_moving(ms(2510)));
}

#[test]
fn clip_window_strip_fade_restarts_on_upload_and_ticks_only_in_trim() {
    let window = hidden_window(Path::new("no-such-clip.mp4"));
    let mut s = window.state.borrow_mut();
    let t0 = Instant::now();
    let ms = |n: u64| t0 + Duration::from_millis(n);
    s.animations_changed(false);
    s.animations_changed(true);
    s.frames = 600;
    s.trim = Some(TrimEdit {
        range: TrimRange {
            first: 0,
            last: 599,
        },
        drag: None,
    });
    let bitmaps: Vec<_> = (0..STRIP_CELLS)
        .map(|_| Bitmap::new(Size { w: 4, h: 4 }))
        .collect();
    let (generation, clip, before) = (s.renderer.generation(), s.path.clone(), Instant::now());
    s.strip_loaded(Ok(bitmaps), generation, &clip);
    assert!(s.strip_fade(before) == 0.0 && s.strip_fading(before));
    s.restart_strip_fade(ms(100));
    assert!((s.strip_fade(ms(183)) - 83.0 / 167.0).abs() < 1e-4 && s.strip_fading(ms(183)));
    assert!(s.strip_fade(ms(267)) == 1.0 && !s.strip_fading(ms(267)));
    s.leave_trim(ms(120));
    assert!(!s.strip_fading(ms(120)));
}

#[test]
fn capture_loss_cancels_pressed_buttons_in_delete_dialog_and_gif_ui() {
    use crate::gif_panel::{GifChoice, GifPanel};
    let dir = TestDir::new("capture-loss-modal");
    let window = hidden_window(&dir.join("absent.mp4"));
    let mut s = window.state.borrow_mut();
    let now = Instant::now();
    s.animations_changed(false);
    let btn = |bar: &Bar, id: ControlId| bar.controls.iter().find(|c| c.id == id).unwrap().clone();
    let empty_then_up = |s: &mut State, area: Rect, target: Rect| {
        s.left_down(
            Point {
                x: area.left + 2,
                y: area.top + 2,
            },
            now,
        );
        s.left_up(
            Point {
                x: (target.left + target.right) / 2,
                y: (target.top + target.bottom) / 2,
            },
            now,
        );
    };

    // Permanent-delete dialog: capture loss clears pressed Delete.
    s.deleting = true;
    s.deleted(
        DeleteEnd::NoRecycleBin,
        Resume {
            frame: 0,
            playing: false,
        },
        now,
    );
    let del_btn = btn(s.delete_ask.bar.as_ref().unwrap(), ControlId::DialogPrimary);
    let dlg_rect = s.delete_ask.bar.as_ref().unwrap().rect;
    s.delete_ask.pressed = Some(ControlId::DialogPrimary);
    mark_pressed(
        s.delete_ask.bar.as_mut().unwrap(),
        ControlId::DialogPrimary,
        false,
    );
    s.end_drags(now);
    assert_eq!(
        btn(s.delete_ask.bar.as_ref().unwrap(), ControlId::DialogPrimary).state,
        ControlState::Normal
    );
    empty_then_up(&mut s, dlg_rect, del_btn.rect);
    assert!(s.delete_ask.asking() && !s.delete_ask.said_delete());
    s.delete_ask_key(VK_ESCAPE.0, false, false, false, now);

    // GIF panel: capture loss clears pressed quality card.
    s.video = Size { w: 1280, h: 720 };
    s.gif.panel = Some(GifPanel::open(s.video, 60, 600, None, GifChoice::default()));
    s.gif.shown.set(true, now);
    s.relayout_gif();
    let low_btn = btn(s.gif.bar.as_ref().unwrap(), ControlId::GifLow);
    let panel_rect = s.gif.bar.as_ref().unwrap().rect;
    s.gif.pressed = Some(ControlId::GifLow);
    mark_pressed(s.gif.bar.as_mut().unwrap(), ControlId::GifLow, true);
    s.end_drags(now);
    assert_eq!(
        btn(s.gif.bar.as_ref().unwrap(), ControlId::GifLow).state,
        ControlState::Normal
    );
    empty_then_up(&mut s, panel_rect, low_btn.rect);
    assert_eq!(
        s.gif.panel.as_ref().unwrap().choice.quality,
        snip_media::GifQuality::High
    );

    // GIF too-long dialog: capture loss clears pressed Continue.
    s.gif.panel = Some(GifPanel::open(
        s.video,
        60,
        60 * 40,
        None,
        GifChoice::default(),
    ));
    s.gif.shown.set(false, now);
    s.gif.dialog_shown.set(true, now);
    s.relayout_gif();
    let cont_btn = btn(s.gif.dialog.as_ref().unwrap(), ControlId::GifContinue);
    let too_long_rect = s.gif.dialog.as_ref().unwrap().rect;
    s.gif.pressed = Some(ControlId::GifContinue);
    mark_pressed(
        s.gif.dialog.as_mut().unwrap(),
        ControlId::GifContinue,
        false,
    );
    s.end_drags(now);
    assert_eq!(
        btn(s.gif.dialog.as_ref().unwrap(), ControlId::GifContinue).state,
        ControlState::Normal
    );
    empty_then_up(&mut s, too_long_rect, cont_btn.rect);
    assert!(s.gif_asking());
}

#[test]
fn delete_waits_while_share_prepares_and_recovers_after_share_ends() {
    use snip_win::share::FAILED;
    use std::os::windows::fs::OpenOptionsExt;

    let dir = TestDir::new("share-delete");
    let clip = std::path::absolute(dir.join("clip.mp4")).unwrap();
    let window = hidden_window(&clip);
    std::fs::write(&clip, b"clip").unwrap();
    let now = window.state.borrow().opened;
    let (started, copying) = mpsc::channel();
    let (release, stalled) = mpsc::channel();
    let (wake, wakes) = mpsc::channel();
    let delete_state = |s: &State| {
        s.bar
            .controls
            .iter()
            .find(|c| c.id == ControlId::ClipDelete)
            .unwrap()
            .state
    };
    {
        let mut s = window.state.borrow_mut();
        s.wake = Arc::new(move || {
            let _ = wake.send(());
        });
        let file = std::fs::File::options()
            .read(true)
            .share_mode(1)
            .open(&clip)
            .unwrap();
        s.start_share(move |_| {
            let _file = file;
            started.send(()).unwrap();
            let _ = stalled.recv();
            Err(WinError::new(FAILED, -1))
        });
        assert_eq!(delete_state(&s), ControlState::Disabled);
        s.delete(now);
        assert!(!s.deleting);
    }
    copying.recv_timeout(Duration::from_secs(5)).unwrap();
    // With no player Share can't go on, so this turn cancels it as Save as does.
    window.turn(now);
    {
        let mut s = window.state.borrow_mut();
        assert!(s.sharing.is_none());
        assert_eq!(
            std::fs::remove_file(&clip).unwrap_err().raw_os_error(),
            Some(32)
        );
        assert_eq!(delete_state(&s), ControlState::Disabled);
        s.delete(now);
        assert!(!s.deleting);
    }
    release.send(()).unwrap();
    wakes.recv_timeout(Duration::from_secs(5)).unwrap();
    window.turn(now);
    assert_eq!(delete_state(&window.state.borrow()), ControlState::Normal);
    std::fs::remove_file(clip).unwrap();
}

#[test]
fn clip_toast_expires_with_animations_off_or_after_stalled_fade() {
    let window = hidden_window(Path::new("no-such-clip.mp4"));
    let mut s = window.state.borrow_mut();
    (s.shown, s.whole) = (true, false);

    // Animations off: reaching hold needs a frame to clear the toast and stops overdue wakes.
    s.animations_changed(false);
    s.show_toast(ToastKind::Done, COPIED);
    let since = s.toast.as_ref().unwrap().since;
    s.whole = false;
    s.parts.clear();
    let hold_at = since + ToastKind::Done.hold();
    assert!(s.needs_frame(hold_at));
    s.toast_frame(hold_at);
    assert!(s.toast.is_none() && !s.parts.is_empty() && s.next_due(hold_at).is_none());

    // Animations on: jumping from rest past the entire exit fade still clears the toast.
    s.animations_changed(true);
    s.show_toast(ToastKind::Done, COPIED);
    let since = s.toast.as_ref().unwrap().since;
    let rest = since + Duration::from_millis(500);
    s.toast_frame(rest);
    s.whole = false;
    s.parts.clear();
    assert!(!s.moving.toast);
    let gone_at = since + toast_gone(ToastKind::Done.hold(), None, true);
    assert!(s.needs_frame(gone_at));
    s.toast_frame(gone_at);
    assert!(s.toast.is_none() && !s.parts.is_empty() && s.next_due(gone_at).is_none());
}

#[test]
fn clip_tooltip_repaints_once_after_showing_from_hidden() {
    let window = hidden_window(Path::new("no-such-clip.mp4"));
    let mut s = window.state.borrow_mut();
    s.animations_changed(false);
    (s.shown, s.whole) = (true, false);
    s.parts.clear();
    let t0 = Instant::now();
    s.rest_on(Some(ControlId::ClipCopy), t0);
    let hover_at = t0 + s.hover_time;
    assert!(s.tip_due(hover_at));
    s.tip_frame(hover_at);
    assert!(s.tip.as_ref().is_some_and(|(_, l)| l.shown()));
    let paints_after_show = s.tip.as_ref().unwrap().1.paints;
    assert!(s.needs_frame(hover_at), "one more paint once visible");
    s.tip_frame(hover_at);
    assert_eq!(s.tip.as_ref().unwrap().1.paints, paints_after_show + 1);
    assert!(!s.needs_frame(hover_at));

    // Cached re-show of the same button also repaints once after becoming visible again.
    let t1 = hover_at + Duration::from_millis(50);
    s.rest_on(None, t1);
    s.tip_frame(t1);
    assert!(s.tip.as_ref().is_some_and(|(_, l)| !l.shown()));
    s.rest_on(Some(ControlId::ClipCopy), t1);
    let rehover_at = t1 + s.hover_time;
    s.tip_frame(rehover_at);
    assert!(s.tip.as_ref().is_some_and(|(_, l)| l.shown()));
    let paints_before = s.tip.as_ref().unwrap().1.paints;
    assert!(s.needs_frame(rehover_at), "repaint on cached re-show");
    s.tip_frame(rehover_at);
    assert_eq!(s.tip.as_ref().unwrap().1.paints, paints_before + 1);
    assert!(!s.needs_frame(rehover_at));
}

#[test]
fn clip_tooltip_rebuilds_after_theme_or_dpi_invalidation() {
    let window = hidden_window(Path::new("no-such-clip.mp4"));
    let mut s = window.state.borrow_mut();
    s.animations_changed(false);
    (s.shown, s.whole) = (true, false);
    let t0 = Instant::now();
    s.rest_on(Some(ControlId::ClipCopy), t0);
    let hover_at = t0 + s.hover_time;
    s.tip_frame(hover_at);
    assert!(s.tip.as_ref().is_some_and(|(_, l)| l.shown()));

    s.theme_changed();
    s.whole = false;
    s.parts.clear();
    assert!(s.needs_frame(hover_at), "theme change rebuilds active tip");
    s.tip_frame(hover_at);
    assert!(s.tip.as_ref().is_some_and(|(_, l)| l.shown()));

    s.rescaled();
    s.whole = false;
    s.parts.clear();
    assert!(s.needs_frame(hover_at), "DPI change rebuilds active tip");
    s.tip_frame(hover_at);
    assert!(s.tip.as_ref().is_some_and(|(_, l)| l.shown()));
}

#[test]
fn clip_tooltip_shows_after_fade_stalls_past_zero_opacity_tick() {
    let window = hidden_window(Path::new("no-such-clip.mp4"));
    let mut s = window.state.borrow_mut();
    s.animations_changed(true);
    (s.shown, s.whole) = (true, false);
    s.parts.clear();
    let t0 = Instant::now();
    s.rest_on(Some(ControlId::ClipCopy), t0);
    let hover_at = t0 + s.hover_time;
    s.tip_frame(hover_at);
    assert!(s.tip.as_ref().is_some_and(|(_, l)| !l.shown()));

    let after = hover_at + Duration::from_millis(400);
    assert!(s.needs_frame(after), "stalled fade still needs show frame");
    s.tip_frame(after);
    assert!(s.tip.as_ref().is_some_and(|(_, l)| l.shown()));
}
