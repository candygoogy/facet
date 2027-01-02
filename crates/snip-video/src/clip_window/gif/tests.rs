use super::*;
use crate::test_dir::TestDir;

#[test]
fn gif_log_omits_export_and_copy_paths() {
    let events = snip_win::run_log::events(|| {
        log_gif_end(Instant::now(), false, &GifEnd::Done);
        log_gif_end(Instant::now(), true, &GifEnd::Copied);
    });
    assert!(!events.contains(".gif"));
    assert!(events.contains("exported") && events.contains("copied"));
}

#[test]
fn a_second_gif_copy_does_not_break_the_previous_paste() -> std::io::Result<()> {
    let dir = TestDir::new("gif-repeat");
    let src = dir.join("clip.mp4");
    let first = dir.join(gif_name(&src));
    std::fs::write(&first, b"first")?;
    let publish: Clipboard = Arc::new(|_| Err(ClipError::Busy));
    let result = copy_into(&dir, &src, &AtomicBool::new(true), &publish, |_| {
        GifEnd::Cancelled
    });
    assert_eq!(result, GifEnd::Cancelled);
    assert_eq!(std::fs::read(&first)?, b"first");
    for i in 0..COPIES_KEPT {
        std::fs::write(dir.join(format!("older{i}.gif")), b"keep")?;
    }
    let failed = copy_into(&dir, &src, &AtomicBool::new(false), &publish, |to| {
        assert_ne!(to, first);
        assert!(std::fs::write(to, b"second").is_ok());
        GifEnd::Done
    });
    assert_eq!(failed, GifEnd::Failed);
    assert_eq!(std::fs::read(&first)?, b"first");
    assert_eq!(std::fs::read_dir(&dir)?.count(), COPIES_KEPT + 1);
    let next = dir.join("clip (2).gif");
    let expected = next.clone();
    let copied: Clipboard = Arc::new(move |paths| {
        assert_eq!(paths, std::slice::from_ref(&expected));
        Ok(())
    });
    let end = copy_into(&dir, &src, &AtomicBool::new(false), &copied, |to| {
        assert!(std::fs::write(to, b"third").is_ok());
        GifEnd::Done
    });
    assert_eq!(end, GifEnd::Copied);
    assert_eq!(std::fs::read(next)?, b"third");
    assert_eq!(std::fs::read_dir(&dir)?.count(), COPIES_KEPT);
    Ok(())
}

/// A replacement may take the name while publication is in progress.
#[test]
fn a_successful_gif_copy_never_publishes_a_replacement() {
    let dir = TestDir::new("accept-replaced-gif");
    let path = dir.join("posted.gif");
    let moved = dir.join("kept.gif");
    std::fs::write(&path, b"GIF89a old").unwrap();
    let held = crate::clip_file::hold(&path).unwrap();
    match std::fs::rename(&path, &moved) {
        Ok(()) => std::fs::write(&path, b"GIF89a new").unwrap(),
        Err(e) => assert_eq!(e.raw_os_error(), Some(32)),
    }
    let (tx, rx) = std::sync::mpsc::channel();
    let publish: Clipboard = Arc::new(move |paths| {
        tx.send(std::fs::read(&paths[0]).unwrap()).unwrap();
        Ok(())
    });
    let _ = finish_copy(path.clone(), held, &dir, &AtomicBool::new(false), &publish);
    if moved.exists() {
        assert_eq!(std::fs::read(moved).unwrap(), b"GIF89a old");
        assert_eq!(std::fs::read(path).unwrap(), b"GIF89a new");
    }
    assert!(
        rx.try_recv()
            .ok()
            .is_none_or(|bytes| bytes == b"GIF89a old")
    );
}

#[test]
fn gif_publish_holds_the_name_and_only_removes_definitely_unpublished_files() {
    let dir = TestDir::new("gif-held");
    for (error, want, keep) in [
        (ClipError::Busy, GifEnd::Failed, false),
        (ClipError::Newer, GifEnd::Newer, false),
        // An unknown result might still reach the clipboard.
        (ClipError::Unknown, GifEnd::Failed, true),
    ] {
        let path = dir.join("pending.gif");
        let moved = dir.join("moved.gif");
        std::fs::write(&path, b"GIF89a").unwrap();
        let held = crate::clip_file::hold(&path).unwrap();
        let target = moved.clone();
        let publish: Clipboard = Arc::new(move |paths| {
            assert_eq!(
                std::fs::rename(&paths[0], &target)
                    .unwrap_err()
                    .raw_os_error(),
                Some(32),
                "{error:?}"
            );
            assert_eq!(std::fs::read(&paths[0]).unwrap(), b"GIF89a", "{error:?}");
            Err(error)
        });
        let end = finish_copy(path.clone(), held, &dir, &AtomicBool::new(false), &publish);
        assert_eq!(end, want, "{error:?}");
        assert_eq!(path.exists(), keep, "{error:?}");
        assert!(!moved.exists(), "{error:?}");
    }
}

/// Cancel stops a private copy. Once published, the file must survive a late cancel.
#[test]
fn a_late_cancel_keeps_a_finished_gif() {
    let dir = TestDir::new("gif-report");
    // Each file a second newer than the one before: written within the clock's
    // resolution, they would tie, and the pruning could take the newest.
    let base = std::time::SystemTime::now() - std::time::Duration::from_secs(60);
    let gif = |n: u32| {
        let p = dir.join(format!("g{n}.gif"));
        let _ = std::fs::write(&p, b"GIF89a");
        if let Ok(f) = std::fs::File::options().write(true).open(&p) {
            let _ = f.set_modified(base + std::time::Duration::from_secs(u64::from(n)));
        }
        p
    };
    let older: Vec<PathBuf> = (1..=4).map(gif).collect();
    let copied = gif(5);
    let touched = Arc::new(AtomicBool::new(false));
    let t = Arc::clone(&touched);
    let clipboard: Clipboard = Arc::new(move |_: &[PathBuf]| {
        t.store(true, Ordering::Relaxed);
        Ok(())
    });
    let yes = AtomicBool::new(true);
    let copy_end = finish_copy(
        copied.clone(),
        crate::clip_file::hold(&copied).unwrap(),
        &dir,
        &yes,
        &clipboard,
    );
    let after_copy = (
        touched.load(Ordering::Relaxed),
        copied.exists(),
        older.iter().all(|p| p.exists()),
    );

    // The cancel lands just after the clipboard call succeeded.
    let on_clipboard = gif(9);
    let late_cancel = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&late_cancel);
    let clipboard: Clipboard = Arc::new(move |_: &[PathBuf]| {
        flag.store(true, Ordering::Relaxed);
        Ok(())
    });
    let copied_end = finish_copy(
        on_clipboard.clone(),
        crate::clip_file::hold(&on_clipboard).unwrap(),
        &dir,
        &late_cancel,
        &clipboard,
    );
    let kept = on_clipboard.exists();

    assert_eq!(copy_end, GifEnd::Cancelled);
    assert_eq!(after_copy, (false, false, true));
    assert_eq!(copied_end, GifEnd::Copied);
    assert!(kept, "the file on the clipboard was removed");
}

/// Ctrl+G or Create GIF pressed while the clip is still opening (stand-in after Stop,
/// slow open, remuxing) is remembered and opens as soon as loading finishes; a second
/// press or Esc takes it back; a failed open or blocked state drops it.
#[test]
fn early_ctrl_g_while_opening_opens_once_loaded() {
    let mut g = GifUi::new(true);
    // Ctrl+G while opening: waits now, opens from keyboard once loaded.
    assert_eq!(g.request_open(false, true, false, true), GifRequest::Wait);
    assert_eq!(g.finish_load(true, false), Some(true));
    // Consumed once.
    assert_eq!(g.finish_load(true, false), None);

    // A second press before load finishes toggles it off.
    assert_eq!(g.request_open(false, true, false, true), GifRequest::Wait);
    assert_eq!(g.request_open(false, true, false, true), GifRequest::Wait);
    assert_eq!(g.finish_load(true, false), None);

    // Mouse click remembers `from_keys = false`.
    assert_eq!(g.request_open(false, true, false, false), GifRequest::Wait);
    assert_eq!(g.finish_load(true, false), Some(false));

    // Esc / close cancels a pending request.
    assert_eq!(g.request_open(false, true, false, true), GifRequest::Wait);
    assert!(g.cancel_queued());
    assert!(!g.cancel_queued());
    assert_eq!(g.finish_load(true, false), None);

    // Failed open clears the queue instead of opening on a later load.
    assert_eq!(g.request_open(false, true, false, true), GifRequest::Wait);
    assert_eq!(g.finish_load(false, false), None);
    assert_eq!(g.finish_load(true, false), None);

    // Already failed (neither ready nor opening) or blocked: never queues.
    assert_eq!(g.request_open(false, false, false, true), GifRequest::Wait);
    assert_eq!(g.finish_load(true, false), None);
    assert_eq!(g.request_open(false, true, true, true), GifRequest::Wait);
    assert_eq!(g.finish_load(true, false), None);

    // Ready immediately opens now.
    assert_eq!(
        g.request_open(true, false, false, true),
        GifRequest::Open(true)
    );
}

#[test]
fn gif_estimated_caches_matching_success_and_ignores_stale_or_failed() {
    let r = Renderer::new(snip_render::Backend::Software).unwrap();
    let win = ClipWindow::make(
        Rc::new(r),
        PathBuf::from("no-such-clip.mp4"),
        Arc::new(|| {}),
    )
    .unwrap();
    let mut s = win.state.borrow_mut();
    let t0 = Instant::now();
    (s.frames, s.video) = (120, Size { w: 1920, h: 1080 });
    let mut p = GifPanel::open(
        s.video,
        30,
        s.frames,
        None,
        crate::gif_panel::GifChoice::default(),
    );
    let j1 = p.wanted_estimate(|| 1).unwrap();
    s.gif.panel = Some(p);
    s.gif_estimated(
        99,
        Some(GifSizes {
            high: 500,
            low: 250,
        }),
        t0,
    );
    assert!(s.gif.cache.is_empty());
    s.gif_estimated(
        j1.id,
        Some(GifSizes {
            high: 4000,
            low: 2000,
        }),
        t0,
    );
    assert_eq!(
        (s.gif.cache.len(), s.gif.panel.as_ref().unwrap().bytes()),
        (1, Some(4000))
    );
    let p = s.gif.panel.as_mut().unwrap();
    assert!(p.set_width(800));
    let j2 = p.wanted_estimate(|| 2).unwrap();
    s.gif_estimated(j2.id, None, t0);
    assert!(s.gif.cache.len() == 1 && s.gif.panel.as_ref().unwrap().size_unknown());
}
