use super::*;

#[test]
fn late_parts_require_the_original_owner_and_raw_frame_even_after_narrowing() {
    let raw = rect(100, 10, 900, 610);
    let frozen = WindowFrame {
        raw,
        thread: 5,
        process: 7,
    };
    let w = rect(120, 30, 880, 590);
    let native = Zone {
        kind: ZoneKind::Child,
        ..part(0, rect(200, 200, 300, 235), 1)
    };
    let delayed = part(50_000, rect(280, 200, 380, 235), 1);
    for current in [
        Some(frozen),
        Some(WindowFrame {
            raw: rect(180, 10, 980, 610),
            ..frozen
        }),
        Some(WindowFrame {
            raw: rect(100, 10, 980, 610),
            ..frozen
        }),
        Some(WindowFrame {
            process: 8,
            ..frozen
        }),
        Some(WindowFrame {
            thread: 6,
            ..frozen
        }),
        None,
    ] {
        let (mut source, children, done, jobs) = source_with_parts();
        source.begin_session(Arc::new(|| {}));
        assert!(source.frames.set(WindowFrames::from([(1, frozen)])).is_ok());
        source.request_at(1, w, Point { x: 290, y: 210 });
        let child = children.try_recv().unwrap();
        assert!(child.frame == Some(frozen));
        finish(&done, &child, Outcome::Tree(ZoneTree::new(w, [native])));
        assert!(source.poll());
        let session = source.session.clone();
        let mut env = FakePartsEnv {
            frame: current,
            ..FakePartsEnv::new(|_: &mut Instant, _, _, _| {
                source.parts = channel().0;
                Some(vec![delayed])
            })
        };
        parts_worker_with(&mut env, &jobs, &done, &session);
        assert!(source.poll());
        let expected = if current == Some(frozen) {
            delayed
        } else {
            native
        };
        assert_eq!(source.get(1).unwrap().zones().nth(1), Some(expected));
        assert!(source.needs_panels(1));
        assert!(!source.pending(1));
    }
}

#[test]
fn mixed_dpi_placement_matches_each_monitor_for_wheel_gaps_and_nesting() {
    use snip_geometry::ZoneLevel;
    let placement = mixed_dpi_placement(150);
    let w = rect(-400, 0, 1000, 800);
    let mut parts = Vec::new();
    for x in [-350, 50] {
        parts.extend([
            part(50_000, rect(x, 100, x + 80, 116), 1),
            part(50_000, rect(x, 200, x + 80, 250), 1),
            part(50_033, rect(x, 350, x + 240, 590), 1),
            part(50_000, rect(x + 8, 358, x + 232, 582), 2),
        ]);
    }
    let tree = placement.tree(w, parts.iter().copied());
    assert!(adds_levels(w, &[], &placement, &[], &parts[..1]));
    assert!(!adds_levels(w, &[], &placement, &parts[..1], &parts[1..]));
    for (x, scale) in [(-350, 100), (50, 150)] {
        let rules = ZoneScale::new(scale);
        let reference = ZoneTree::at_scale(w, parts.iter().copied(), rules);
        for (dx, y) in [(12, 105), (94, 210), (20, 380)] {
            let p = Point { x: x + dx, y };
            assert_eq!(tree.chain(p), reference.chain(p));
        }
        let mut chain = tree.chain(Point { x: x + 12, y: 105 });
        let mut level = ZoneLevel::default();
        assert_eq!(level.build(&mut chain, rules).unwrap().rect, w);
        let picked = level.wheel(&chain, -1).unwrap();
        assert_eq!(
            picked.rect,
            if scale == 100 {
                rect(x, 100, x + 80, 116)
            } else {
                w
            }
        );
        assert_eq!(
            tree.chain(Point { x: x + 94, y: 210 }).len(),
            if scale == 100 { 1 } else { 2 }
        );
    }
}

#[test]
fn zone_parts_put_off_for_a_newer_request_wake_the_overlay_and_are_asked_again() {
    // A source with no workers: the test plays the parts worker.
    let (mut source, _children_jobs, done_tx, parts_jobs) = source_with_parts();
    let wakes = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&wakes);
    source.begin_session(Arc::new(move || {
        counter.fetch_add(1, Ordering::Relaxed);
    }));
    let (a, b) = (rect(0, 0, 400, 300), rect(500, 0, 900, 300));
    // The pointer crosses window 1 to window 2: the worker puts 1 off for 2, and 2 has
    // no parts.
    source.request(1, a);
    source.request(2, b);
    let job_a = parts_jobs.try_recv().unwrap();
    let job_b = parts_jobs.try_recv().unwrap();
    assert!(finish(&done_tx, &job_a, Outcome::Later));
    assert!(finish(&done_tx, &job_b, Outcome::Nothing));
    assert_eq!(
        wakes.load(Ordering::Relaxed),
        2,
        "every outcome wakes the overlay"
    );
    assert!(source.poll(), "the overlay hit tests again");
    // Back on window 1 (or still there): it is asked again.
    source.request(1, a);
    assert_eq!(parts_jobs.try_recv().map(|j| j.id).ok(), Some(1));
    source.request(2, b);
    assert!(parts_jobs.try_recv().is_err(), "window 2 is done");
}

#[test]
fn before_first_light_only_a_completed_control_can_beat_the_wake() {
    let w = rect(0, 0, 1000, 800);
    let child = child_zone(rect(250, 0, 1000, 800));
    let button = part(50_000, rect(280, 150, 660, 300), 2);
    let ready = ZoneTree::new(w, [child, button]);
    for (stage, reply, early) in [
        (
            Stage::Children,
            Outcome::Tree(ZoneTree::new(w, [child])),
            false,
        ),
        (
            Stage::Parts,
            Outcome::Tree(ZoneTree::new(w, [child])),
            false,
        ),
        (Stage::Parts, Outcome::Partial(ready.clone()), false),
        (Stage::Parts, Outcome::Retrying(ready.clone()), false),
        (Stage::Parts, Outcome::Tree(ready.clone()), true),
    ] {
        let (mut source, children, done, jobs) = source_with_parts();
        source.begin_session(Arc::new(|| {}));
        source.request(1, w);
        let native = children.try_recv().unwrap();
        let job = jobs.try_recv().unwrap();
        assert!(!source.poll_before_window(1, Point { x: 300, y: 210 }));
        let request = if stage == Stage::Children {
            &native
        } else {
            &job
        };
        finish(&done, request, reply);
        assert_eq!(
            source.poll_before_window(1, Point { x: 300, y: 210 }),
            early
        );
        assert_eq!(source.get(1).unwrap().len() > 1, early);
        assert_eq!(source.poll(), !early);
        assert!(source.get(1).unwrap().len() > 1);
        assert!(!source.poll());
    }
}

#[test]
fn only_a_running_parts_read_can_refine_a_lone_native_child() {
    let w = rect(0, 0, 1000, 800);
    let child = child_zone(rect(250, 0, 1000, 800));
    let (mut source, children, done, jobs) = source_with_parts();
    source.begin_session(Arc::new(|| {}));
    // Unhovered request: refining_child must not require last_hover.
    source.request(1, w);
    let native = children.try_recv().unwrap();
    let job = jobs.try_recv().unwrap();
    finish(&done, &native, Outcome::Tree(ZoneTree::new(w, [child])));
    assert!(source.poll());
    assert!(!source.refining_child(1), "queued");
    job.reads.started.fetch_add(1, Ordering::Relaxed);
    assert!(source.refining_child(1));
    assert!(!source.refining_child(2));
    let second = child_zone(rect(0, 0, 250, 800));
    source.cache.get_mut(&1).unwrap().tree = ZoneTree::new(w, [child, second]);
    assert!(!source.refining_child(1), "native peers");
    source.cache.get_mut(&1).unwrap().tree = ZoneTree::new(w, [child]);
    job.reads.finished.fetch_add(1, Ordering::Relaxed);
    assert!(!source.refining_child(1), "read ended");
    job.reads.started.fetch_add(1, Ordering::Relaxed);
    let next = part(50_000, rect(280, 150, 660, 300), 2);
    finish(&done, &job, Outcome::Tree(ZoneTree::new(w, [child, next])));
    assert!(source.poll());
    assert!(!source.refining_child(1), "the tree is complete");

    // Hovered request: report reflects queued -> pending transition on last_hover.
    source.request_at(2, w, Point { x: 100, y: 100 });
    let job2 = jobs.try_recv().unwrap();
    assert_eq!(
        source
            .report(Instant::now(), Instant::now())
            .hover
            .unwrap()
            .status,
        "queued"
    );
    job2.reads.started.fetch_add(1, Ordering::Relaxed);
    assert_eq!(
        source
            .report(Instant::now(), Instant::now())
            .hover
            .unwrap()
            .status,
        "pending"
    );
}

#[test]
fn a_superseded_hover_cannot_undo_a_completed_prefetch() {
    let (mut source, children, done, jobs) = source_with_parts();
    source.begin_session(Arc::new(|| {}));
    let w = rect(0, 0, 800, 600);
    source.prefetch(1, w);
    let prefetch = jobs.try_recv().unwrap();
    // The pointer crosses this window while its prefetch is in progress.
    source.request(1, w);
    source.request(2, w);
    let child = children.try_recv().unwrap();
    finish(&done, &child, Outcome::Tree(ZoneTree::new(w, [])));
    finish(&done, &prefetch, Outcome::Tree(ZoneTree::new(w, [])));
    let next = next_parts_job(&jobs, &done, &mut None, &mut VecDeque::new()).unwrap();
    assert_eq!(next.id, 2);
    source.poll();
    source.request(1, w);
    // The worker has marked 1 taken. It will never answer a duplicate request.
    assert!(jobs.try_recv().is_err());
    assert!(!source.pending(1));
    assert!(source.needs_panels(1));
}
