use super::*;

use snip_win::SaveFailure;

#[test]
fn a_quiet_desktop_does_not_hold_up_notification_shutdown() {
    let gate = Gate::default();
    let quiet = Some(ACCEPTS_NOTIFICATIONS + 1);
    assert!(gate.waiting_for_banner(quiet, Duration::ZERO));
    assert!(!gate.waiting_for_banner(None, Duration::ZERO));
    assert!(!gate.waiting_for_banner(Some(ACCEPTS_NOTIFICATIONS), Duration::ZERO));
    assert!(!gate.waiting_for_banner(quiet, QUIET_WAIT));
    gate.end();
    assert!(!gate.waiting_for_banner(quiet, QUIET_POLL));
}

/// Only a session known to be unlocked lets a notice through, and no lock since the
/// notice was given, not even one heard of while Windows is asked.
#[test]
fn a_notice_passes_only_while_the_session_is_known_to_be_unlocked() {
    let gate = Gate::default();
    assert_eq!(gate.pass(0, || Some(false)), Pass::Go);
    assert_eq!(gate.pass(0, || Some(true)), Pass::Back);
    assert_eq!(gate.pass(0, || None), Pass::Back);
    let locks = |unlocks: bool| {
        gate.heard(true);
        if unlocks {
            gate.heard(false);
        }
        Some(false)
    };
    assert_eq!(gate.pass(0, || locks(false)), Pass::Back);
    assert_eq!(gate.pass(1, || Some(false)), Pass::Back, "still locked");
    gate.heard(false);
    assert_eq!(gate.pass(1, || Some(false)), Pass::Go);
    assert_eq!(gate.pass(1, || locks(true)), Pass::Back);
    gate.end();
    assert_eq!(gate.pass(2, || Some(false)), Pass::Ended);
}

#[test]
fn only_successful_capture_and_recording_notices_get_a_picture() {
    let dir = crate::fixtures::test_dir("clip-picture");
    let thumbnail = dir.join("clip.png");
    let png = snip_output::encode_png(&Bitmap::new(Size { w: 64, h: 36 }));
    std::fs::write(&thumbnail, png).expect("the picture");
    let clip = |warning| {
        Some(ClipNotice::Saved {
            path: dir.join("clip.mp4"),
            thumbnail: Some(thumbnail.clone()),
            warning,
        })
    };
    let warning = ClipWarning::new(
        crate::record_flow::COPY_FAILED_TITLE,
        crate::record_flow::COPY_FAILED,
    );
    let failed = PreviewNote::SaveFailed {
        reason: "full".to_owned(),
        kind: SaveFailure::DiskFull,
    };
    for (case, note, clip, want) in [
        ("capture", PreviewNote::None, None, true),
        ("copy failed", PreviewNote::CopyFailed, None, false),
        ("save failed", failed, None, false),
        ("clip", PreviewNote::None, clip(None), true),
        (
            "clip warning",
            PreviewNote::None,
            clip(Some(warning)),
            false,
        ),
    ] {
        let mut n = notice(note, clip.is_none());
        n.clip = clip;
        assert_eq!(!notice_png(&n).is_empty(), want, "{case}");
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_capture_takes_off_only_banners_still_on_screen_and_each_once() {
    let t0 = Instant::now();
    let stays = Duration::from_secs(5) + BANNER_MARGIN;
    let mut banners = Banners::new();
    banners.shown(1, t0, "old");
    banners.shown(2, t0 + Duration::from_secs(4), "first");
    // Shown again for the same capture: one banner, the newer.
    banners.shown(2, t0 + Duration::from_secs(5), "again");
    banners.shown(3, t0 + Duration::from_secs(6), "new");
    // Capture 1's banner went to the notification centre a second ago: left alone.
    let taken: Vec<_> = banners
        .take_on_screen(t0 + Duration::from_secs(7), stays)
        .into_iter()
        .map(|(c, _, t)| (c, t))
        .collect();
    assert_eq!(taken, vec![(2, "again"), (3, "new")]);
    // A second capture hides nothing again.
    assert!(
        banners
            .take_on_screen(t0 + Duration::from_secs(8), stays)
            .is_empty()
    );
    banners.shown(4, t0 + Duration::from_secs(9), "removed");
    banners.forget(4);
    assert!(
        banners
            .take_on_screen(t0 + Duration::from_secs(10), stays)
            .is_empty()
    );
}

fn notice(note: PreviewNote, auto_save: bool) -> Notice {
    Notice {
        receipt: None,
        capture: 7,
        note,
        auto_save,
        picture: Arc::new(Bitmap::new(Size { w: 4, h: 4 })),
        copied_at: None,
        clip: None,
    }
}

/// Hold the worker at its inbox. No COM registration or desktop is needed.
pub(super) fn queued_notifier() -> (WindowsNotifier, Receiver<Job>) {
    let (jobs, inbox) = mpsc::channel();
    let (_, ended) = mpsc::channel();
    let notifier = WindowsNotifier {
        jobs: Some(jobs),
        waiting: Vec::new(),
        ended,
        on_refused: Arc::new(|_| {}),
        available: Arc::new(AtomicBool::new(true)),
        gate: Arc::new(Gate::default()),
    };
    (notifier, inbox)
}

#[test]
fn an_ordinary_notice_queued_before_notifier_start_fails_is_returned_for_the_card() {
    let dir = crate::fixtures::test_dir("notify-start-fail");
    let (fail, wait) = mpsc::channel();
    let (returned, cards) = mpsc::channel();
    let mut notifier = WindowsNotifier::start_with(
        &dir,
        "test",
        Arc::new(|_| {}),
        Box::new(move |n| returned.send((n.capture, n.clip.is_some())).unwrap()),
        move || {
            let _ = wait.recv();
            Err(snip_win::WinError::new(
                "test: toasts unavailable",
                windows::Win32::Foundation::E_FAIL.0,
            ))
        },
    )
    .unwrap();
    let ordinary = || notice(PreviewNote::None, true);
    notifier.show(ordinary());
    notifier.withdraw(7);
    notifier.show(ordinary());
    let mut clip = ordinary();
    clip.capture = 8;
    clip.clip = Some(ClipNotice::Saved {
        path: PathBuf::from("recording.mp4"),
        thumbnail: None,
        warning: None,
    });
    notifier.show(clip);
    let (ended, receipts) = mpsc::channel();
    let mut error = notice(
        PreviewNote::SaveFailed {
            reason: "full".into(),
            kind: SaveFailure::DiskFull,
        },
        true,
    );
    error.capture = 9;
    error.receipt = Some(Receipt::new(move |ok| ended.send(ok).unwrap()));
    notifier.show(error);

    fail.send(()).unwrap();
    notifier.ended.recv_timeout(Duration::from_secs(5)).unwrap();
    std::fs::remove_dir(&dir).unwrap();
    assert!(!notifier.available());
    assert_eq!(receipts.try_iter().collect::<Vec<_>>(), [false]);
    // A show that checked availability just before the worker failed
    // can also arrive after its inbox has closed.
    let mut late = ordinary();
    late.capture = 10;
    notifier.show(late);
    notifier.gate.end();
    notifier.show(ordinary());
    assert_eq!(
        cards.try_iter().collect::<Vec<_>>(),
        [(7, false), (8, true), (10, false)]
    );
}

#[test]
fn a_withdrawal_during_the_final_check_stops_this_notice_and_spares_newer_ones() {
    let (mut notifier, inbox) = queued_notifier();
    notifier.show(notice(PreviewNote::None, false));
    let Job::Show(first, locks) = inbox.try_recv().unwrap() else {
        unreachable!()
    };
    let being_shown = first.take().unwrap();
    notifier.show(notice(PreviewNote::CopyFailed, false));
    notifier.show(notice(PreviewNote::None, true));
    assert_eq!(first.pass(&notifier.gate, locks, || Some(false)), Pass::Go);
    let gate = Arc::clone(&notifier.gate);
    let pass = first.pass(&gate, locks, || {
        notifier.withdraw(7);
        Some(false)
    });
    assert_eq!(pass, Pass::Withdrawn);
    notifier.show(notice(PreviewNote::None, false));
    assert_eq!(being_shown.capture, 7);
    let mut jobs = inbox.try_iter();
    for _ in 0..2 {
        assert!(matches!(jobs.next(), Some(Job::Show(n, _)) if n.take().is_none()));
    }
    assert!(matches!(jobs.next(), Some(Job::Withdraw(7))));
    let Some(Job::Show(new, _)) = jobs.next() else {
        unreachable!()
    };
    assert_eq!(new.take().unwrap().capture, 7);
    assert!(new.take().is_none());
    assert!(jobs.next().is_none());
}

#[test]
fn recording_notifications_show_the_card_warning_and_only_available_actions() {
    use crate::record_flow::{ENCODER_FAILED, STOPPED_TITLE, WITHOUT_SOUND, WITHOUT_SOUND_TITLE};
    let picture = Path::new(r"D:\data\notifications\s-7.png");
    let quiet = ClipWarning::new(WITHOUT_SOUND_TITLE, WITHOUT_SOUND);
    let stopped = ClipWarning::new(STOPPED_TITLE, ENCODER_FAILED);
    for (auto_save, warning) in [
        (true, None),
        (false, None),
        (true, Some(quiet)),
        (true, Some(stopped)),
    ] {
        let mut n = notice(PreviewNote::None, auto_save);
        n.clip = Some(ClipNotice::Saved {
            path: PathBuf::from(r"D:\v\Screen Recording 1.mp4"),
            thumbnail: None,
            warning,
        });
        let xml = notice_xml(&n, "s", Some(picture));
        let case = format!("auto_save={auto_save} warning={warning:?} {xml}");
        assert!(xml.contains("launch=\"clip:s:7\""), "{case}");
        assert!(
            !xml.contains("content=\"Open\"")
                && !xml.contains("Mark up")
                && !xml.contains("Screen Recording 1"),
            "{case}"
        );
        let hero = "<image placement=\"hero\" src=\"file:///D:/data/notifications/s-7.png\" \
         alt=\"Screen recording\"/>";
        assert!(xml.contains(hero), "{case}");
        let folder = if auto_save {
            r#"<action activationType="foreground" content="Open folder" arguments="folder:s:7"/>"#
        } else {
            ""
        };
        let copy =
            r#"<action activationType="foreground" content="Copy" arguments="copyfile:s:7"/>"#;
        assert!(
            xml.contains(&format!("<actions>{copy}{folder}</actions>")),
            "{case}"
        );
        if let Some(warning) = warning {
            let card = PreviewNote::ClipSaved {
                warning: Some(warning),
                temporary: false,
            };
            let (title, line) = snip_render::preview_lines(&card, true);
            assert_eq!((title, line), (warning.title, warning.line), "{case}");
            let text = format!(
                "<text>{}</text><text>{}</text>",
                escaped(title),
                escaped(line)
            );
            assert!(xml.contains(&text), "{case}");
            assert!(!xml.contains("Screen recording saved"), "{case}");
        } else if auto_save {
            assert!(
                xml.contains("<text>Screen recording saved</text></binding>"),
                "{xml}"
            );
            assert_eq!(xml.matches("<text>").count(), 1, "{xml}");
        } else {
            assert!(
                xml.contains("<text>Screen recording copied to clipboard</text>"),
                "{xml}"
            );
            assert!(xml.contains(
                "<text>Automatic save is turned off. This copy is deleted after a day.</text>"
            ));
            assert!(!xml.contains("saved"), "{xml}");
            assert!(!xml.contains("folder:s:7"), "{xml}");
        }
    }
}

/// `s` as the notification's XML writes it.
fn escaped(s: &str) -> String {
    s.replace('&', "&amp;").replace('\'', "&apos;")
}

/// A recording that left no clip: its title and line, no picture, no action, and a
/// click on it hands nothing to act on.
#[test]
fn a_recording_s_error_has_its_title_and_line_and_no_actions() {
    use crate::record_flow::{DISK_FULL, STOPPED_TITLE};
    let mut n = notice(PreviewNote::None, true);
    n.clip = Some(ClipNotice::Message {
        title: STOPPED_TITLE,
        line: DISK_FULL,
    });
    let xml = notice_xml(&n, "s", None);
    assert!(
        xml.contains(
            "<text>Recording stopped</text><text>Free up some disk space, then try \
             again.</text>"
        ),
        "{xml}"
    );
    assert!(xml.contains("launch=\"\""));
    assert!(!xml.contains("<actions>"));
    assert!(!xml.contains("<image"));
}

#[test]
fn launch_arguments_round_trip_and_others_are_refused() {
    assert_eq!(launch_args("1a2b-3c", 42, Click::Open), "open:1a2b-3c:42");
    assert_eq!(launch_args("s", 9, Click::CopyFile), "copyfile:s:9");
    for click in [
        Click::Open,
        Click::SaveElsewhere,
        Click::Clip,
        Click::Folder,
        Click::CopyFile,
    ] {
        let a = launch_args("1a2b-3c", 42, click);
        assert_eq!(parse_launch(&a), Some(("1a2b-3c", 42, click)), "{a}");
    }
    for bad in [
        "",
        "open",
        "open::3",
        "open:x:",
        "open:x:-1",
        "edit:x:3",
        "open:x:3:4",
        "clips:s:9",
        "Folder:s:9",
        "copy:s:9",
        "play:s:9",
    ] {
        assert_eq!(parse_launch(bad), None, "{bad:?}");
    }
}

#[test]
fn screenshot_notifications_use_the_card_message_and_offer_save_elsewhere_on_failure() {
    let path = Path::new(r"D:\data\notifications\s-7.png");
    let failed = PreviewNote::SaveFailed {
        reason: "disk full".to_owned(),
        kind: SaveFailure::DiskFull,
    };
    for (note, auto_save, image, text) in [
        (
            PreviewNote::None,
            true,
            Some(path),
            "Screenshot copied to clipboard",
        ),
        (
            PreviewNote::None,
            false,
            None,
            "Automatic save is turned off.",
        ),
        (
            failed,
            true,
            None,
            "Couldn\u{2019}t automatically save screenshot",
        ),
        (
            PreviewNote::CopyFailed,
            false,
            None,
            "Couldn\u{2019}t copy that image",
        ),
        (
            PreviewNote::MaybeProtected,
            false,
            None,
            "This area may be protected and came out black.",
        ),
    ] {
        let xml = notice_xml(&notice(note.clone(), auto_save), "s", image);
        let case = format!("{note:?} auto_save={auto_save} {xml}");
        assert!(xml.contains(&format!("<text>{text}</text>")), "{case}");
        assert_eq!(xml.contains("<image"), image.is_some(), "{case}");
        if matches!(note, PreviewNote::SaveFailed { .. }) {
            assert!(xml.contains("<text>Free up some disk space, then try again.</text>"));
            let save = xml.find("content=\"Save elsewhere\" arguments=\"save:s:7\"");
            let open = xml.find("content=\"Mark up\"");
            assert!(save.is_some() && save < open, "{xml}");
            assert!(!xml.contains("disk full"));
        } else if image.is_some() {
            assert!(xml.contains("<text>Automatically saved to screenshots folder.</text>"));
            assert!(xml.contains(
                "<image placement=\"hero\" src=\"file:///D:/data/notifications/s-7.png\" \
         alt=\"Captured screen area\"/>"
            ));
            assert!(xml.contains("launch=\"open:s:7\""));
            assert!(xml.contains("content=\"Mark up\" arguments=\"open:s:7\""));
            assert!(!xml.contains("Save elsewhere"));
        }
    }
}

/// Once a newer capture is kept, an older one no longer holds its
/// whole picture (only a PNG of it, or the PNG file it was saved to), and a click on its
/// notification still gets that very picture.
#[test]
fn an_older_capture_lets_its_picture_go_and_still_opens_with_it() {
    let picture = |seed: u8| {
        let size = Size { w: 37, h: 23 };
        let mut b = Bitmap::new(size);
        for (i, px) in b.bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let v = (i as u8).wrapping_mul(seed);
            *px = [v, v.wrapping_add(seed), 255 - v, 0xff];
        }
        Arc::new(b)
    };
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/tmp")
        .join(format!("snip-core-kept-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("saved.png");
    let (unsaved, saved) = (picture(3), picture(7));
    std::fs::write(&file, snip_output::encode_png(&saved)).unwrap();

    let mut kept = KeptCaptures::default();
    kept.keep(Kept::new(1, Arc::clone(&unsaved), None, true));
    kept.keep(Kept::new(2, Arc::clone(&saved), Some(file.clone()), true));
    assert!(kept.get(2).unwrap().holds_whole(), "the newest");
    assert!(!kept.get(1).unwrap().holds_whole());
    kept.keep(Kept::new(3, picture(9), None, true));
    assert!(!kept.get(2).unwrap().holds_whole());

    let opened = kept.get(1).unwrap().picture().get().unwrap();
    assert!(*opened == *unsaved);
    // The PNG is made: nothing but this test holds the whole picture any more.
    assert_eq!(Arc::strong_count(&unsaved), 1);
    let opened = kept.get(2).unwrap().picture().get().unwrap();
    assert!(*opened == *saved);
    assert_eq!(Arc::strong_count(&saved), 1);
    // A second click opens it again.
    let again = kept.get(1).unwrap().picture().get().unwrap();
    assert!(*again == *unsaved);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn eviction_keeps_a_notification_picture_needed_by_a_click() {
    let limit = Duration::from_secs(5);
    let original = Arc::new(Bitmap::new(Size { w: 17, h: 13 }));
    let mut kept = Kept::new(1, Arc::clone(&original), None, true);
    let (send, stage) = mpsc::channel();
    let (resume, wait) = mpsc::channel();
    kept.let_go_with(move |source, stop| {
        send.send(stop()).unwrap();
        wait.recv_timeout(limit).unwrap();
        let png = snip_output::encode::encode_png_fast(source, stop);
        send.send(png.is_none()).unwrap();
        png
    });
    assert!(!stage.recv_timeout(limit).unwrap());
    let click = kept.picture();
    drop(kept);
    resume.send(()).unwrap();
    let cancelled = stage.recv_timeout(limit).unwrap();
    assert!(!cancelled);
    assert_eq!(click.get().unwrap(), original);
}

#[test]
fn only_the_last_captures_are_kept_and_the_one_that_goes_is_named() {
    let mut kept = KeptCaptures::default();
    let k = |id| Kept::new(id, Arc::new(Bitmap::new(Size { w: 1, h: 1 })), None, true);
    for id in 1..=KEPT as u64 {
        assert_eq!(kept.keep(k(id)), None);
    }
    // The same capture again (a failed save's second notification) takes no room.
    kept.get_mut(2).unwrap().saved = Some(PathBuf::from("a.png"));
    assert_eq!(kept.keep(k(2)), None);
    assert_eq!(kept.get(2).unwrap().saved, Some(PathBuf::from("a.png")));
    assert_eq!(kept.keep(k(10)), Some(1));
    assert!(kept.get(1).is_none() && kept.get(10).is_some());
}

#[test]
fn the_picture_is_2_to_1_with_the_capture_framed_inside() {
    let mut white = Bitmap::new(Size { w: 1600, h: 1000 });
    white.bgra.fill(255);
    let hero = hero_picture(&white);
    assert_eq!(hero.size, HERO);
    let px = |x: u32, y: u32| hero.pixel(x, y).unwrap();
    let white_at = |x: u32, y: u32| px(x, y)[0] == 255;
    // The capture's edges, found on the middle row and column.
    let left = (0..HERO.w).find(|&x| white_at(x, HERO.h / 2)).unwrap();
    let top = (0..HERO.h).find(|&y| white_at(HERO.w / 2, y)).unwrap();
    let bottom = (0..HERO.h)
        .rev()
        .find(|&y| white_at(HERO.w / 2, y))
        .unwrap();
    assert_eq!(
        (top, bottom + 1),
        (HERO_TOP, HERO.h - HERO_BOTTOM),
        "fills the height"
    );
    let centred = (HERO.w - 1600 * (bottom + 1 - top) / 1000) / 2;
    assert!(left.abs_diff(centred) <= 1, "centred: {left} vs {centred}");
    assert_eq!(px(0, 0), [0, 0, 0, 0], "transparent margin");
    assert_eq!(
        px(left, top)[0],
        0,
        "the corner is rounded off (only shadow there)"
    );
    let below = px(HERO.w / 2, bottom + 4);
    assert!(
        below[3] > 0 && below[0] == 0,
        "a dark, soft shadow under it: {below:?}"
    );
    for (w, h) in [(1, 1), (1, 300), (300, 1)] {
        assert_eq!(
            hero_picture(&Bitmap::new(Size { w, h })).size,
            HERO,
            "{w}x{h}"
        );
    }
}

/// The notification on the real screen: Windows takes it, it shows
/// within a second, and a click on it reaches the activator with its arguments. Needs
/// the installed snip's Start menu shortcut (app ID and activator CLSID) and no other
/// snip running (its activator would take the click). Not over the test pattern:
/// Windows holds notifications back while a full-screen window is in front.
#[test]
#[ignore = "desktop: clicks a notification with Facet installed and closed. When the user is away, run `cargo test -p snip-core --lib notify::tests::notification_on_screen_shows_and_a_click_reaches_core -- --ignored --exact`"]
fn notification_on_screen_shows_and_a_click_reaches_core() {
    use windows::Win32::UI::HiDpi::{
        DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
    };

    // SAFETY: plain call, before any window of this process exists.
    let _ = unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/tmp")
        .join(format!("snip-notify-screen-{}", std::process::id()));
    let (tx, clicks) = mpsc::channel::<String>();
    let tx = std::sync::Mutex::new(tx);
    let sink: ClickSink = Arc::new(move |args| {
        if let Ok(t) = tx.lock() {
            let _ = t.send(args);
        }
    });
    let mut notifier = WindowsNotifier::start(&dir, "screen", sink, Box::new(|_| {})).unwrap();
    std::thread::sleep(Duration::from_millis(1500));
    assert!(notifier.available(), "Windows refused the notifier");

    let wait_until = |shown: bool, what: &str| {
        let start = Instant::now();
        loop {
            let banner = snip_win::find_banner();
            if banner.is_some() == shown {
                return banner.map(|b| b.rect);
            }
            assert!(start.elapsed() < Duration::from_secs(10), "{what}");
            std::thread::sleep(Duration::from_millis(2));
        }
    };

    // A capture that went well, auto-save off.
    wait_until(false, "another program's notification stays on screen");
    let handed = Instant::now();
    notifier.show(Notice {
        receipt: None,
        capture: 1,
        note: PreviewNote::None,
        auto_save: false,
        picture: Arc::new(stripes(Size { w: 1600, h: 900 })),
        copied_at: Some(Instant::now()),
        clip: None,
    });
    wait_until(true, "the first notification did not show");
    let ms = ms_since(handed);
    eprintln!("notification: on screen {ms:.1} ms after the hand-over");
    std::thread::sleep(Duration::from_millis(800));
    let r = wait_until(true, "the first notification went early").unwrap();
    eprintln!(
        "notification: window {}x{} at {},{}",
        r.right - r.left,
        r.bottom - r.top,
        r.left,
        r.top
    );
    // A click on its body (above the button) opens that capture.
    click((r.left + r.right) / 2, r.top + (r.bottom - r.top) * 2 / 5);
    let args = clicks
        .recv_timeout(Duration::from_secs(5))
        .expect("the click never reached the activator");
    assert_eq!(args, "open:screen:1");

    // A failed save: its own text and "Save elsewhere"; no warning sign.
    wait_until(false, "the clicked notification stays on screen");
    let handed = Instant::now();
    notifier.show(Notice {
        receipt: None,
        capture: 2,
        note: PreviewNote::SaveFailed {
            reason: "test".to_owned(),
            kind: SaveFailure::Other,
        },
        auto_save: true,
        picture: Arc::new(stripes(Size { w: 600, h: 900 })),
        copied_at: None,
        clip: None,
    });
    wait_until(true, "the second notification did not show");
    let ms = ms_since(handed);
    eprintln!("notification: second on screen {ms:.1} ms after the hand-over");
    std::thread::sleep(Duration::from_millis(800));
    wait_until(true, "the second went early");
    notifier.withdraw(2);
    drop(notifier);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Diagonal stripes, opaque, as a stand-in capture.
fn stripes(size: Size) -> Bitmap {
    let mut b = Bitmap::new(size);
    for y in 0..size.h {
        for x in 0..size.w {
            let i = ((y * size.w + x) * 4) as usize;
            let on = ((x + y) / 40) % 2 == 0;
            let px = if on {
                [0xef, 0x8d, 0x5b, 0xff]
            } else {
                [0xf2, 0xa3, 0x7a, 0xff]
            };
            b.bgra[i..i + 4].copy_from_slice(&px);
        }
    }
    b
}

fn click(x: i32, y: i32) {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEINPUT,
        SendInput,
    };
    use windows::Win32::UI::WindowsAndMessaging::SetCursorPos;
    let button = |flags| INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dwFlags: flags,
                ..Default::default()
            },
        },
    };
    // SAFETY: plain calls; the inputs live through the call.
    unsafe {
        SetCursorPos(x, y).unwrap();
        std::thread::sleep(Duration::from_millis(150));
        SendInput(
            &[button(MOUSEEVENTF_LEFTDOWN), button(MOUSEEVENTF_LEFTUP)],
            std::mem::size_of::<INPUT>() as i32,
        );
    }
}
