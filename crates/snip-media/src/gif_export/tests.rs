use super::*;

#[test]
fn an_indexed_estimate_needs_a_key_after_the_selected_group() {
    let at = |n| time_of(n, 60);
    let after = last_time_of(91, 60) + 1;
    assert_eq!(nearest_frame(after, 60), 92);
    let picks = [63, 70, 77, 84, 91];
    let first = at(60) + 1;
    for (duration, frames, keys) in [
        (
            at(210),
            &[0, 15, 30, 45, 60, 90, 120, 150, 180, 230][..],
            &[0, first, at(120), at(180) + 1][..],
        ),
        (at(150), &picks, &[first, after]),
    ] {
        let (prefix, tail) = indexed_prefix(60, duration, frames, 2, |t| {
            assert!(t < duration, "{frames:?}");
            keys.iter().copied().rev().find(|&k| k <= t)
        })
        .unwrap_or_else(|| panic!("{frames:?}"));
        assert_eq!(tail, *keys.last().unwrap(), "{frames:?}");
        assert!(prefix.iter().all(|p| p.key && p.end <= tail), "{frames:?}");
        assert_eq!(
            prefix.iter().map(|p| p.time).collect::<Vec<_>>(),
            keys[..keys.len() - 1],
            "{frames:?}"
        );
    }
    assert!(indexed_prefix(60, at(150), &picks, 2, |_| Some(first)).is_none());
}

#[test]
fn an_unusable_gif_index_leaves_the_original_scan_in_place() {
    fn unusable(key: impl Fn(Ticks) -> Option<Ticks>) -> bool {
        indexed_prefix(60, time_of(240, 60), &[60, 90, 120, 150], 1, key).is_none()
    }
    assert!(unusable(Some));
    assert!(unusable(|_| None));
    assert!(unusable(|_| Some(time_of(60, 60))));
    assert!(unusable(|t| match nearest_frame(t, 60) {
        60 => Some(time_of(60, 60)),
        90 => Some(0),
        _ => Some(time_of(120, 60)),
    }));
}

#[test]
fn windows_review_gif_preserves_a_late_arrival() -> std::io::Result<()> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/tmp")
        .join(format!("gif-late-{}", std::process::id()));
    std::fs::create_dir_all(&dir)?;
    let to = dir.join("late.gif");
    let saved = place_gif(crate::Destination::checked(&to)?, |mut out| {
        out.write_all(b"new").unwrap();
        std::fs::write(&to, b"later").unwrap();
        Ok(())
    });
    let result = std::fs::read(&to)?;
    std::fs::remove_file(to)?;
    std::fs::remove_dir(dir)?;
    assert!(saved.is_err());
    assert_eq!(result, b"later");
    Ok(())
}

#[test]
fn occupied_gif_temporaries_survive_an_export() -> std::io::Result<()> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/tmp")
        .join(format!("gif-collision-{}", std::process::id()));
    std::fs::create_dir_all(&dir)?;
    for name in ["clip.gif".to_owned(), format!("{}.gif", "v".repeat(70))] {
        let to = dir.join(name);
        let sample = temporary_path(&to, "facet-tmp");
        let text = sample.to_string_lossy();
        let (prefix, tail) = text
            .trim_end_matches(".facet-tmp")
            .rsplit_once('-')
            .unwrap();
        let n = tail.parse::<u32>().unwrap();
        let occupied = format!("{prefix}-{}.facet-tmp", n + 1);
        std::fs::write(&occupied, b"someone else")?;
        std::fs::write(&to, b"original")?;
        let result = place_gif(crate::Destination::checked(&to)?, |mut file| {
            file.write_all(b"partial").unwrap();
            Err(MediaError::Cancelled)
        });
        assert!(matches!(result, Err(MediaError::Cancelled)));
        assert_eq!(std::fs::read(&to)?, b"original");
        assert_eq!(std::fs::read(occupied)?, b"someone else");
    }
    std::fs::remove_dir_all(dir)
}

#[test]
fn direct_and_queued_gif_frames_keep_the_same_bytes_and_delays() {
    let encode = |order: [usize; 6]| {
        let (tx, rx) = sync_channel(order.len());
        for n in order {
            let frame = (n % 3 != 1).then(|| {
                let mut f = exact_palette_from_bgra(1, 1, &[7, n as u8, 41, 255]).unwrap();
                f.make_lzw_pre_encoded();
                f
            });
            tx.send((n, frame, 4 + n as u16)).unwrap();
        }
        drop(tx);
        let stop = AtomicBool::new(false);
        let (gif, _, count) = write_frames(Vec::new(), 1, 1, rx, &stop).unwrap();
        assert_eq!(count, 6);
        gif.inner
    };
    let ordered = encode([0, 1, 2, 3, 4, 5]);
    assert_eq!(encode([1, 2, 0, 3, 5, 4]), ordered);
    assert_eq!(encode([5, 4, 3, 2, 1, 0]), ordered);
}

#[test]
fn a_full_gif_output_stops_the_workers_and_returns_the_write_error() {
    let (tx, rx) = sync_channel(0);
    drop(tx);
    let stop = AtomicBool::new(false);
    let mut bytes = [0; 16];
    let mut short = bytes.as_mut_slice();
    let output: &mut (dyn Write + Send) = &mut short;
    assert!(matches!(
        write_frames(output, 2, 1, rx, &stop),
        Err(MediaError::Disk(_))
    ));
    assert!(stop.load(Ordering::Relaxed));
    assert_eq!(&bytes[..3], b"GIF");
}

#[test]
fn exact_palette_keeps_first_seen_order_across_solid_and_mixed_blocks() {
    for n in [4095, 4106, 4111, 4112] {
        let mut bgra = Vec::new();
        let mut expected = Vec::new();
        let mut palette = Vec::new();
        for i in 0..n {
            let c = match i {
                0..256 => i as u8,
                4096..4104 => 23,
                _ => (i * 43) as u8,
            };
            let alpha = if i < 4096 { 0 } else { 255 };
            bgra.extend_from_slice(&[c, 7, !c, alpha]);
            expected.push(c);
            if i < 256 {
                palette.extend_from_slice(&[!c, 7, c]);
            }
        }
        // An even count as a picture of two rows.
        let (w, h) = if n % 2 == 0 { (n / 2, 2) } else { (n, 1) };
        let frame = exact_palette_from_bgra(w as u16, h, &bgra).unwrap();
        assert_eq!((usize::from(frame.width), frame.height), (w, h));
        assert_eq!(frame.transparent, None);
        assert_eq!(frame.buffer.as_ref(), expected);
        assert_eq!(frame.palette.unwrap(), palette);
        bgra[(n - 1) * 4 + 1] = 8;
        assert!(exact_palette_from_bgra(w as u16, h, &bgra).is_none());
    }
}
