use super::*;

#[test]
fn stamper_capture_time_for_media_matches_next_slot_boundary_across_pauses() {
    let start = 10 * S;
    let mut st = Stamper::new(start);
    let fps = 60u8;
    let fps_i = i128::from(fps);
    let tps = i128::from(TICKS_PER_SECOND);
    let slot_of = |m: Ticks| ((i128::from(m.max(0)) * fps_i + tps / 2) / tps) as i64;

    // Running with no pauses: exact boundary for slot 0 -> slot 1.
    let min_m = last_time_of(0, fps) + 1;
    let min_t = st.capture_time_for_media(min_m).unwrap();
    assert_eq!(slot_of(st.media_time(min_t - 1).unwrap()), 0);
    assert_eq!(slot_of(st.media_time(min_t).unwrap()), 1);

    // Pending pause disables pre-skip until applied.
    st.push(start + 2 * S, Toggle::Pause);
    assert_eq!(st.capture_time_for_media(min_m), None);

    // While paused, returns None.
    assert_eq!(st.media_time(start + 3 * S), None);
    assert_eq!(st.capture_time_for_media(min_m), None);

    // After a 2 s pause is resumed and applied, capture_time_for_media shifts by +2 s.
    st.push(start + 4 * S, Toggle::Resume);
    assert_eq!(st.media_time(start + 5 * S), Some(3 * S));
    let slot = slot_of(3 * S);
    let next_m = last_time_of(slot as u64, fps) + 1;
    let next_t = st.capture_time_for_media(next_m).unwrap();
    assert_eq!(next_t, start + 2 * S + next_m);
    assert_eq!(slot_of(st.media_time(next_t - 1).unwrap()), slot);
    assert_eq!(slot_of(st.media_time(next_t).unwrap()), slot + 1);
}

#[test]
fn sound_is_cut_at_the_pause_and_joined_at_the_resume() {
    let clock = Arc::new(AtomicI64::new(0));
    let mut capture = AudioCapture::open_with(Box::new(Silence(clock.clone())), false, false);
    let mut st = Stamper::new(0);
    let mut pos = 0;
    let mut blocks = Vec::new();
    let mut send = |v: Vec<f32>, m: Ticks| blocks.push((v.len() / 2, m));
    clock.store(S, Ordering::SeqCst);
    pump_with(&mut capture, &mut st, &mut pos, S, &mut Vec::new, &mut send);
    // Pause 1.5 s to 2.5 s, known before the sound is read (sound runs behind).
    st.push(1_500 * MS, Toggle::Pause);
    st.push(2_500 * MS, Toggle::Resume);
    clock.store(3 * S, Ordering::SeqCst);
    pump_with(
        &mut capture,
        &mut st,
        &mut pos,
        3 * S,
        &mut Vec::new,
        &mut send,
    );
    let rate = i64::from(audio::RATE) as usize;
    assert_eq!(
        blocks,
        vec![(rate, 0), (rate / 2, S), (rate / 2, 1_500 * MS)],
        "kept blocks (frames, media time)"
    );
}

/// Countdown off, the screen changes during the encoder's set-up (the overlay
/// fading out) and then stays still. The change must be frame 0: had the pool not been
/// drained while the encoder was made, it would have been full and lost the change.
#[test]
fn a_change_during_the_encoder_set_up_is_frame_0() {
    let r = rig(u64::MAX);
    let s0 = audio::now();
    let mut feed = Pool {
        // The first capture, two more frames of the overlay fading, the last change.
        changes: [s0, s0 + 5 * MS, s0 + 10 * MS, s0 + 50 * MS].into(),
        pool: VecDeque::new(),
    };
    // The encoder takes 100 ms.
    let primed = prime(&mut feed, || audio::now() >= s0 + 100 * MS);
    let s = audio::now();
    r.tx.send(ToFrames::SoundDone(false)).unwrap();
    r.tx.send(ToFrames::Start(s, Box::new(|_| {}))).unwrap();
    r.tx.send(ToFrames::Stop(s + S)).unwrap();
    let mut out = Written::default();
    let Ended::Kept(_) = run(&mut feed, &mut out, &r.ctx, primed).unwrap() else {
        panic!("not kept");
    };
    assert_eq!(
        out.frames.first(),
        Some(&(s0 + 50 * MS, 0)),
        "frame 0 is the screen after its last change"
    );
}

#[test]
fn frame_zero_survives_a_late_change_on_either_side_of_start() {
    for change in [Some(-4 * MS), Some(105 * MS), None] {
        let r = rig(u64::MAX);
        let s = if change.is_some() {
            audio::now()
        } else {
            audio::now() - S
        };
        let mut steps = vec![r.start(s), Step::Frame(s - 300 * MS)];
        if change == Some(-4 * MS) {
            steps.swap(0, 1);
        }
        if let Some(offset) = change {
            steps.extend([Step::Nothing, Step::Frame(s + offset)]);
        }
        steps.push(Step::Send(ToFrames::Stop(s + S)));
        let (out, done) = r.kept(steps);
        assert_eq!(out.frames[0], (s - 300 * MS, 0), "{change:?}");
        assert_eq!(done.first_frame_at, Some(-300 * MS), "{change:?}");
        if let Some(offset) = change {
            if offset < 0 {
                assert_eq!(
                    &out.frames[1..],
                    [(s + offset, S / 60), (s + offset, S - S / 60)],
                    "{offset}"
                );
            } else {
                assert_eq!(out.frames[1], (s + offset, offset), "{offset}");
            }
        }
    }
}

#[test]
fn pause_during_start_keeps_only_the_safe_picture_at_zero() {
    for (armed, have_safe) in [(false, true), (true, true), (false, false), (true, false)] {
        let r = rig(u64::MAX);
        let s = audio::now() - 5 * S;
        let safe = if have_safe {
            s - 10 * MS
        } else {
            s + 2 * S + MS
        };
        let pause = s + 20 * MS;
        let mut steps = Vec::new();
        if have_safe {
            steps.push(Step::Frame(safe));
        }
        if armed {
            let Step::Send(start) = r.start(s) else {
                unreachable!()
            };
            steps.push(Step::StartPaused(pause + 5 * MS, start, pause));
        } else {
            steps.push(r.start(s));
            steps.push(Step::FrameWith(pause + 5 * MS, ToFrames::Pause(pause)));
        }
        steps.push(Step::Send(ToFrames::Resume(s + S)));
        steps.push(Step::Minimised(s + 2 * S));
        if !have_safe {
            steps.push(Step::Frame(safe));
        }
        steps.extend([
            Step::Send(ToFrames::Pause(s + 3 * S)),
            Step::Send(ToFrames::Stop(s + 4 * S)),
        ]);
        let (out, done) = r.kept(steps);
        assert_eq!(out.frames, [(safe, 0)], "armed={armed}");
        assert_eq!(done.duration, 2 * S + 20 * MS);
    }
}

#[test]
fn a_pause_is_left_out_and_the_start_frame_goes_in_at_zero() {
    let r = rig(u64::MAX);
    let s = audio::now();
    let mut steps = vec![Step::Frame(s - 5 * MS), r.start(s)];
    steps.extend(frames(s + 3 * MS, s + 2 * S));
    steps.push(Step::Send(ToFrames::Pause(s + 2 * S)));
    steps.extend(frames(s + 2 * S + 3 * MS, s + 4 * S));
    steps.push(Step::Send(ToFrames::Resume(s + 4 * S)));
    steps.extend(frames(s + 4 * S + 3 * MS, s + 6 * S));
    steps.push(Step::Send(ToFrames::Stop(s + 6 * S)));
    let mut out = Written {
        busy_every: Some(10),
        ..Written::default()
    };
    let Ended::Kept(done) = r.run(steps, &mut out) else {
        panic!("not kept");
    };
    assert_eq!(done.duration, 4 * S);
    assert_eq!(done.reason, StopReason::User);
    // The frame held from before the start is dropped: a newer one came in time.
    assert_eq!(out.frames[0], (s + 3 * MS, 0));
    assert_eq!(done.first_frame_at, Some(3 * MS));
    assert!(
        out.frames
            .iter()
            .all(|&(c, _)| c < s + 2 * S || c >= s + 4 * S),
        "a frame from the pause was written"
    );
    let after = out.frames.iter().find(|&&(c, _)| c >= s + 4 * S).unwrap();
    assert_eq!(after.1, after.0 - s - 2 * S, "media time after the resume");
    assert!(out.frames.windows(2).all(|w| w[0].1 < w[1].1));
    assert_eq!(done.written, out.frames.len() as u64);
    assert!(done.dropped > 0 && done.dropped + done.written == out.offered as u64);
    assert!(out.finished);
    assert!(
        r.stops.lock().unwrap().is_empty(),
        "a user stop calls no callback"
    );
}

/// Start was waiting before the frame thread looked at the source: the capture pool
/// still holds frames from while the encoder was made, a quarter of a second old.
#[test]
fn frames_from_before_the_start_are_not_written_once_a_newer_one_comes() {
    let r = rig(u64::MAX);
    let s = audio::now();
    let mut steps = vec![
        r.start(s),
        Step::Frame(s - 263 * MS),
        Step::Frame(s - 247 * MS),
    ];
    steps.extend(frames(s + 4 * MS, s + S));
    steps.push(Step::Send(ToFrames::Stop(s + S)));
    let (out, done) = r.kept(steps);
    assert_eq!(
        out.frames[0],
        (s + 4 * MS, 0),
        "the first frame after the start goes in at 0"
    );
    assert!(
        out.frames.iter().all(|&(c, _)| c >= s),
        "a frame from before the start was written: {:?}",
        &out.frames[..3]
    );
    assert_eq!(done.first_frame_at, Some(4 * MS));
}

#[test]
fn a_pause_asked_while_the_source_waits_leaves_out_its_frame() {
    let r = rig(u64::MAX);
    let s = audio::now() - 3 * S;
    let mut steps = vec![r.start(s)];
    steps.extend(frames(s, s + 2 * S));
    // Captured 5 ms after the pause, handed over before the frame thread read the pause.
    steps.push(Step::FrameWith(
        s + 2 * S + 5 * MS,
        ToFrames::Pause(s + 2 * S),
    ));
    steps.push(Step::Send(ToFrames::Stop(s + 3 * S)));
    let (out, done) = r.kept(steps);
    assert!(out.frames.iter().all(|&(c, _)| c < s + 2 * S));
    assert_eq!(done.duration, 2 * S);
}

#[test]
fn thumbnail_preserves_aspect_and_excludes_row_padding() {
    let sz = |w, h| Size { w, h };
    assert_eq!(fit_inside(sz(3840, 2160), THUMBNAIL_MAX), sz(647, 364));
    // Written and read back, with row padding.
    let exact = Picture {
        bgra: vec![
            10, 20, 30, 255, 40, 50, 60, 255, 0, 0, 0, 0, // row 0 + 4-byte pad
            70, 80, 90, 255, 100, 110, 120, 255, 0, 0, 0, 0, // row 1 + 4-byte pad
        ],
        stride: 12,
        size: sz(2, 2),
    };
    let dir = clip_dir();
    let out = dir.join(format!("thumb-roundtrip-{}.png", std::process::id()));
    write_thumbnail(&exact, &out).unwrap();
    let bytes = std::fs::read(&out).unwrap();
    let _ = std::fs::remove_file(&out);
    let decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    let mut reader = decoder.read_info().unwrap();
    let mut buf = vec![0u8; reader.output_buffer_size().unwrap()];
    let info = reader.next_frame(&mut buf).unwrap();
    assert_eq!((info.width, info.height), (2, 2));
    assert_eq!(
        &buf[..info.buffer_size()],
        &[30, 20, 10, 60, 50, 40, 90, 80, 70, 120, 110, 100]
    );
}

#[test]
fn open_texture_on_shares_first_frame_across_devices() {
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};

    let a = GraphicsDevice::new().expect("device A");
    let b = GraphicsDevice::new().expect("device B");
    let desc = D3D11_TEXTURE2D_DESC {
        Width: 32,
        Height: 24,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
        CPUAccessFlags: 0,
        MiscFlags: D3D11_RESOURCE_MISC_SHARED.0 as u32,
    };
    let tex = texture_like(a.device(), &desc).expect("shared texture on A");

    // Same device returns the texture on A directly.
    let same = open_texture_on(&tex, a.device()).expect("same device");
    // SAFETY: plain getter on a live texture.
    let same_dev = unsafe { same.GetDevice() }.expect("GetDevice");
    assert_eq!(same_dev.as_raw(), a.device().as_raw());

    // Separate device opens the shared handle on B with identical geometry and format.
    let opened = open_texture_on(&tex, b.device()).expect("opened on separate device B");
    // SAFETY: plain getter on a live texture.
    let opened_dev = unsafe { opened.GetDevice() }.expect("GetDevice");
    assert_eq!(opened_dev.as_raw(), b.device().as_raw());
    let mut got = D3D11_TEXTURE2D_DESC::default();
    // SAFETY: `got` is a valid out pointer for `GetDesc`.
    unsafe { opened.GetDesc(&mut got) };
    assert_eq!((got.Width, got.Height, got.Format), (32, 24, desc.Format));
}
