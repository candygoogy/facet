use super::*;

fn top(kind: &[u8; 4], start: u64, end: u64) -> Top {
    Top {
        kind: *kind,
        start,
        body: start + 8,
        end,
    }
}

#[test]
fn only_the_recorder_s_layout_is_taken() {
    let recorder = [
        top(b"ftyp", 0, 24),
        top(b"uuid", 24, 63),
        top(b"pdin", 63, 83),
        top(b"moov", 83, 1239),
        top(b"moof", 1239, 1903),
        top(b"mdat", 1903, 5000),
        top(b"mfra", 5000, 5312),
    ];
    let l = Layout::of(&recorder).unwrap();
    assert_eq!((l.commit.start, l.moov.start), (63, 83));
    assert!(l.leftover.is_none());
    // A plain `moov` an interrupted pass appended is cut off and redone.
    let mut interrupted = recorder.to_vec();
    interrupted.push(top(b"moov", 5312, 6000));
    assert_eq!(
        Layout::of(&interrupted).unwrap().leftover.unwrap().start,
        5312
    );
    // No `pdin` to commit with, or a `moov` among the fragments: refused.
    let mut no_pdin = recorder.to_vec();
    no_pdin[2].kind = *b"free";
    assert!(matches!(Layout::of(&no_pdin), Err(InPlace::Refused(_))));
    let mut mixed = interrupted.clone();
    mixed.swap(6, 7);
    assert!(matches!(Layout::of(&mixed), Err(InPlace::Refused(_))));
    // Not fragmented at all.
    let plain = [
        top(b"ftyp", 0, 24),
        top(b"mdat", 24, 900),
        top(b"moov", 900, 1000),
    ];
    assert!(matches!(Layout::of(&plain), Err(InPlace::Refused(_))));
}

#[test]
fn incremental_sample_tables_match_per_sample_reference_across_trun_cases() {
    // Sweep constant/variable durations, positive/negative/zero CTOs, video/audio sync
    // flags and chunk boundaries against a flat per-sample reference table builder.
    for (track_offsets, ctos, syncs, durs, chunks) in [
        (
            true,
            vec![0, 0, 0, 0, 0],
            vec![true, false, false, true, false],
            vec![1000, 1000, 1000, 1000, 1000],
            vec![(100u64, 3u32), (400, 2)],
        ),
        (
            false,
            vec![0, 0, 0, 0],
            vec![true, true, true, true],
            vec![1024, 1024, 1024, 1024],
            vec![(200u64, 2u32), (300, 2)],
        ),
        (
            true,
            vec![0, 500, 500, 0, -250],
            vec![true, false, true, false, false],
            vec![1000, 1001, 1001, 999, 1000],
            vec![(500u64, 1u32), (600, 2), (800, 2)],
        ),
        (
            false,
            vec![10, 10, 0, 0],
            vec![true, false, true, false],
            vec![512, 512, 1024, 1024],
            // The file passes 4 GB between the two.
            vec![(100, 2), (5 << 30, 2)],
        ),
    ] {
        let mut s = Samples::new(track_offsets);
        for i in 0..durs.len() {
            s.push_duration(1, durs[i]);
            s.push_cto(i as u32, 1, ctos[i]);
            s.sizes.push((40 + i as u32 * 4).to_be_bytes());
            s.note_sync(i as u32, 1000 + i as u64 * 40, syncs[i]);
        }
        s.chunks = chunks.clone();
        let mut got = Vec::new();
        sample_tables(&mut got, &s).unwrap();
        assert_eq!(got.len(), sample_table_bytes(&s));

        // Reference builder using flat Vecs and naive run-length encoding.
        let mut expected = Vec::new();
        let naive_runs = |vals: &[i64]| -> Vec<(u32, i64)> {
            let mut r: Vec<(u32, i64)> = Vec::new();
            for &v in vals {
                match r.last_mut() {
                    Some((n, last)) if *last == v => *n += 1,
                    _ => r.push((1, v)),
                }
            }
            r
        };
        let d_runs = naive_runs(&durs.iter().map(|&d| i64::from(d)).collect::<Vec<_>>());
        let at = full_box(&mut expected, b"stts", 0, 0);
        put32(&mut expected, d_runs.len() as u32);
        for (n, d) in d_runs {
            put32(&mut expected, n);
            put32(&mut expected, d as u32);
        }
        close(&mut expected, at).unwrap();
        if ctos.iter().any(|&c| c != 0) {
            let neg = ctos.iter().any(|&c| c < 0);
            let c_runs = naive_runs(&ctos.iter().map(|&c| i64::from(c)).collect::<Vec<_>>());
            let at = full_box(&mut expected, b"ctts", u8::from(neg), 0);
            put32(&mut expected, c_runs.len() as u32);
            for (n, c) in c_runs {
                put32(&mut expected, n);
                put32(&mut expected, c as i32 as u32);
            }
            close(&mut expected, at).unwrap();
        }
        let ch_runs = naive_runs(
            &chunks
                .iter()
                .map(|&(_, n)| i64::from(n))
                .collect::<Vec<_>>(),
        );
        let at = full_box(&mut expected, b"stsc", 0, 0);
        put32(&mut expected, ch_runs.len() as u32);
        let mut chunk = 1u32;
        for (cnt, per) in ch_runs {
            put32(&mut expected, chunk);
            put32(&mut expected, per as u32);
            put32(&mut expected, 1);
            chunk += cnt;
        }
        close(&mut expected, at).unwrap();
        let at = full_box(&mut expected, b"stsz", 0, 0);
        put32(&mut expected, 0);
        put32(&mut expected, s.sizes.len() as u32);
        for i in 0..s.sizes.len() {
            put32(&mut expected, 40 + i as u32 * 4);
        }
        close(&mut expected, at).unwrap();
        let wide = chunks.iter().any(|&(o, _)| o > u64::from(u32::MAX));
        let at = full_box(&mut expected, if wide { b"co64" } else { b"stco" }, 0, 0);
        put32(&mut expected, chunks.len() as u32);
        for &(o, _) in &chunks {
            if wide {
                expected.extend_from_slice(&o.to_be_bytes());
            } else {
                put32(&mut expected, o as u32);
            }
        }
        close(&mut expected, at).unwrap();
        if syncs.contains(&false) {
            let keys: Vec<u32> = (0..syncs.len() as u32)
                .filter(|&i| syncs[i as usize])
                .collect();
            let at = full_box(&mut expected, b"stss", 0, 0);
            put32(&mut expected, keys.len() as u32);
            for k in keys {
                put32(&mut expected, k + 1);
            }
            close(&mut expected, at).unwrap();
        }
        assert_eq!(got, expected);
    }
}

fn clip_path(name: &str) -> (std::path::PathBuf, impl Drop) {
    let dir = Path::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../target/tmp/snip-video"
    ));
    std::fs::create_dir_all(dir).unwrap();
    let path = dir.join(format!("finish-{name}-{}.mp4", std::process::id()));
    struct Gone(std::path::PathBuf);
    impl Drop for Gone {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
    (path.clone(), Gone(path))
}

#[test]
fn scan_refills_at_a_split_extended_header_and_rejects_a_short_one() {
    let (path, _cleanup) = clip_path("split-header");
    // A 64-bit mdat header with just the first eight bytes in the window.
    let mut bytes = Vec::new();
    let free = open(&mut bytes, b"free");
    bytes.resize(HEADER_WINDOW - 8, 0);
    close(&mut bytes, free).unwrap();
    put32(&mut bytes, 1);
    bytes.extend_from_slice(b"mdat");
    bytes.extend_from_slice(&16u64.to_be_bytes());
    std::fs::write(&path, &bytes).unwrap();
    let file = File::open(&path).unwrap();
    let len = bytes.len() as u64;
    let boxes = scan(&file, len).unwrap();
    assert_eq!(boxes.len(), 2);
    assert_eq!(boxes[1].body, len);
    assert_eq!(boxes[1].end, len);
    assert!(matches!(scan(&file, len - 1), Err(InPlace::Refused(_))));
}

#[test]
fn finish_in_place_checks_idr_inside_and_outside_moof_peek() {
    let (path, _cleanup) = clip_path("idr-peek");

    // Build a minimal valid fragmented MP4 with ftyp, pdin, moov (1 video track, avc1,
    // 4-byte NAL lengths), and 2 fragments:
    // - frag 1: sample 0 = IDR inside mdat peek, sample 1 = non-sync, sample 2 = non-IDR
    //   marked sync lying past the 256-byte peek window (forces fallback seek_read).
    // - frag 2: sample 0 = non-IDR marked sync inside mdat peek (cleared using peek).
    let mut f = Vec::new();
    let at = open(&mut f, b"ftyp");
    f.extend_from_slice(b"isom\0\0\x02\0isom");
    close(&mut f, at).unwrap();
    let at = open(&mut f, b"pdin");
    f.extend_from_slice(&[0u8; 12]);
    close(&mut f, at).unwrap();

    let moov = open(&mut f, b"moov");
    let mvhd = full_box(&mut f, b"mvhd", 0, 0);
    put32(&mut f, 0);
    put32(&mut f, 0);
    put32(&mut f, 1000);
    put32(&mut f, 0);
    f.extend_from_slice(&[0u8; 80]);
    close(&mut f, mvhd).unwrap();

    let mvex = open(&mut f, b"mvex");
    let trex = full_box(&mut f, b"trex", 0, 0);
    put32(&mut f, 1);
    put32(&mut f, 1);
    put32(&mut f, 1000);
    put32(&mut f, 0);
    put32(&mut f, NON_SYNC);
    close(&mut f, trex).unwrap();
    close(&mut f, mvex).unwrap();

    let trak = open(&mut f, b"trak");
    let tkhd = full_box(&mut f, b"tkhd", 0, 3);
    put32(&mut f, 0);
    put32(&mut f, 0);
    put32(&mut f, 1);
    put32(&mut f, 0);
    put32(&mut f, 0);
    f.extend_from_slice(&[0u8; 60]);
    close(&mut f, tkhd).unwrap();
    let mdia = open(&mut f, b"mdia");
    let mdhd = full_box(&mut f, b"mdhd", 0, 0);
    put32(&mut f, 0);
    put32(&mut f, 0);
    put32(&mut f, 30_000);
    put32(&mut f, 0);
    put32(&mut f, 0);
    close(&mut f, mdhd).unwrap();
    let hdlr = full_box(&mut f, b"hdlr", 0, 0);
    put32(&mut f, 0);
    f.extend_from_slice(b"vide");
    f.extend_from_slice(&[0u8; 13]);
    close(&mut f, hdlr).unwrap();
    let minf = open(&mut f, b"minf");
    let vmhd = full_box(&mut f, b"vmhd", 0, 1);
    f.extend_from_slice(&[0u8; 8]);
    close(&mut f, vmhd).unwrap();
    let dinf = open(&mut f, b"dinf");
    let dref = full_box(&mut f, b"dref", 0, 0);
    put32(&mut f, 1);
    let url = full_box(&mut f, b"url ", 0, 1);
    close(&mut f, url).unwrap();
    close(&mut f, dref).unwrap();
    close(&mut f, dinf).unwrap();
    let stbl = open(&mut f, b"stbl");
    let stsd = full_box(&mut f, b"stsd", 0, 0);
    put32(&mut f, 1);
    let avc1 = open(&mut f, b"avc1");
    f.extend_from_slice(&[0u8; 78]);
    let avcc = open(&mut f, b"avcC");
    f.extend_from_slice(&[1, 0x64, 0, 0x28, 0xff]); // lengthSizeMinusOne = 3 -> 4 bytes
    close(&mut f, avcc).unwrap();
    close(&mut f, avc1).unwrap();
    close(&mut f, stsd).unwrap();
    close(&mut f, stbl).unwrap();
    close(&mut f, minf).unwrap();
    close(&mut f, mdia).unwrap();
    close(&mut f, trak).unwrap();
    close(&mut f, moov).unwrap();

    let append_frag = |f: &mut Vec<u8>, seq: u32, samples: &[(u32, u32, u8)]| {
        let mut moof = Vec::new();
        let m = open(&mut moof, b"moof");
        let mfhd = full_box(&mut moof, b"mfhd", 0, 0);
        put32(&mut moof, seq);
        close(&mut moof, mfhd).unwrap();
        let traf = open(&mut moof, b"traf");
        let tfhd = full_box(&mut moof, b"tfhd", 0, 0x2_0000);
        put32(&mut moof, 1);
        close(&mut moof, tfhd).unwrap();
        let trun = full_box(&mut moof, b"trun", 0, 0x1 | 0x200 | 0x400);
        put32(&mut moof, samples.len() as u32);
        let off_at = moof.len();
        put32(&mut moof, 0);
        for &(sz, fl, _) in samples {
            put32(&mut moof, sz);
            put32(&mut moof, fl);
        }
        close(&mut moof, trun).unwrap();
        close(&mut moof, traf).unwrap();
        close(&mut moof, m).unwrap();
        let mdat_off = (moof.len() + 8) as u32;
        moof[off_at..off_at + 4].copy_from_slice(&mdat_off.to_be_bytes());
        f.extend_from_slice(&moof);

        let mdat = open(f, b"mdat");
        for &(sz, _, nal_header) in samples {
            let mut payload = vec![0u8; sz as usize];
            payload[..4].copy_from_slice(&(sz - 4).to_be_bytes());
            payload[4] = nal_header;
            f.extend_from_slice(&payload);
        }
        close(f, mdat).unwrap();
    };

    // Frag 1: IDR (inside peek), non-sync (300 B pushes sample 2 past 256-byte peek),
    // non-IDR falsely marked sync (past peek).
    append_frag(
        &mut f,
        1,
        &[(32, 0, 0x65), (300, NON_SYNC, 0x41), (32, 0, 0x41)],
    );
    // Frag 2: non-IDR falsely marked sync (inside peek), IDR past peek.
    append_frag(&mut f, 2, &[(300, 0, 0x41), (32, 0, 0x65)]);

    std::fs::write(&path, &f).unwrap();
    assert!(!already_plain(&path));
    finish_in_place(&path, &|_| true, &|| false).unwrap();
    assert!(already_plain(&path));
    // A second pass on the already-plain file reports `AlreadyPlain` from its single scan
    // without altering the file.
    let plain_bytes = std::fs::read(&path).unwrap();
    assert!(matches!(
        finish_in_place(&path, &|_| true, &|| false),
        Err(InPlace::AlreadyPlain)
    ));
    assert_eq!(std::fs::read(&path).unwrap(), plain_bytes);
    let tables = plain_tables(&path).unwrap();
    assert_eq!(tables.len(), 1);
    let syncs: Vec<bool> = tables[0].samples.iter().map(|s| s.sync).collect();
    assert_eq!(syncs, vec![true, false, false, false, true]);
}

#[test]
fn damaged_runs_and_boxes_stay_within_their_byte_limits() {
    let check = |at: u64, count: u32, size: u32| {
        let mut trun = [0; 12];
        trun[3] = 1;
        trun[4..8].copy_from_slice(&count.to_be_bytes());
        let mut s = Samples::new(true);
        let run = read_trun(&trun, at, at, (500, size, 0), &[(100, 1100)], &mut s);
        let end = u128::from(at) + u128::from(count) * u128::from(size);
        let fits = if size == 0 {
            count <= 1100
        } else {
            at >= 100 && end <= 1100
        };
        if fits {
            assert!(
                matches!(run,Ok((a,b)) if a==at && u128::from(b)==end),
                "{count} x {size} at {at}"
            );
            assert_eq!(s.sizes.len(), count as usize);
        } else {
            assert!(
                matches!(run, Err(InPlace::Refused(_))),
                "{count} x {size} at {at}"
            );
            assert_eq!(s.sizes.capacity(), 0, "{count} x {size} at {at}");
        }
    };
    for (at, count, size) in [
        (100, 10, 100),
        (100, 11, 100),
        (100, 1100, 0),
        (1100, 5, 0),
        (100, 1101, 0),
        (100, 1_000_000, 0),
    ] {
        check(at, count, size);
    }
    let mdats = [(100, 200), (300, 400)];
    assert!(inside_mdat(&mdats, 100, 200));
    assert!(inside_mdat(&mdats, 310, 400));
    assert!(!inside_mdat(&mdats, 150, 310));
    assert!(!inside_mdat(&mdats, 50, 60));
    assert!(!inside_mdat(&mdats, 390, 401));
    let trun = [0, 0, 2, 0, 0, 0, 0, 2, 0, 0, 0, 3, 0, 0, 0, 5];
    for video in [false, true] {
        let mut s = Samples::new(video);
        let run = read_trun(&trun, 0, u64::MAX - 6, (1000, 0, 0), &[(16, 512)], &mut s);
        assert!(matches!(run, Err(InPlace::Refused(_))));
    }
    let mut b = Vec::new();
    b.extend_from_slice(&16u32.to_be_bytes());
    b.extend_from_slice(b"free");
    b.extend_from_slice(&[0; 4]);
    assert!(matches!(children(&b), Err(Malformed(_))));
    b.extend_from_slice(&[0; 4]);
    assert_eq!(children(&b).unwrap().len(), 1);
    proptest::proptest!(|(
        at in 0u64..1200, count in 1u32..1200, size in 0u32..10,
        remaining in 0u64..16, length in 8u32..32
    )| {
        check(at, count, size);
        check(u64::MAX - remaining, count, size);
        let end = at + u64::from(size);
        assert_eq!(inside_mdat(&mdats, at, end), mdats.iter().any(|&(a, b)| a <= at && end <= b));
        let mut damaged = b.clone();
        damaged[..4].copy_from_slice(&length.to_be_bytes());
        if length > 16 {
            assert!(matches!(children(&damaged), Err(Malformed(_))));
        }
    });
}

#[test]
fn audio_sizes_keep_their_file_order_and_advance_the_byte_offset() {
    let trun = [0, 0, 2, 0, 0, 0, 0, 2, 0, 0, 1, 2, 0, 1, 2, 3];
    let mut s = Samples::new(false);
    let run = read_trun(&trun, 0, 20, (1024, 0, 0), &[(20, 70_000)], &mut s);
    assert!(matches!(run, Ok((20, 66_329))));
    assert_eq!(s.sizes.as_flattened(), &trun[8..]);
}
