use super::*;

#[test]
fn bench_pattern_must_cover_the_current_desktop_before_the_shortcut() {
    let desktop = |left, right| Rect {
        left,
        top: 0,
        right,
        bottom: 1080,
    };
    let initial = desktop(0, 1920);
    let window = Some([0, 0, 1920, 1080]);
    assert!(pattern_matches(initial, window, Some(initial)));
    for live in [Some(desktop(0, 3840)), Some(desktop(-1920, 1920)), None] {
        assert!(!pattern_matches(initial, window, live), "{live:?}");
    }
    let partial = Some([0, 0, 960, 1080]);
    assert!(!pattern_matches(initial, partial, Some(initial)));
}

/// A bench run cleans up after Snipping Tool, and somebody may take a screenshot meanwhile.
#[test]
fn only_new_pictures_of_the_pattern_are_deleted() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/tmp")
        .join(format!("harness-new-shots-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let size = snip_geometry::Size { w: 300, h: 8 };
    let mut pattern = Bitmap::new(size);
    for (i, px) in (0u32..).zip(pattern.bgra.as_chunks_mut::<4>().0) {
        *px = pattern_pixel(200 + i % size.w, 100 + i / size.w);
    }
    let mut marked = pattern.clone();
    *marked.bgra.last_chunk_mut::<4>().unwrap() = [0, 0, 255, 255];
    let save = |name: &str, b: &Bitmap| {
        let png = snip_output::encode::encode_png_fast(b, || false).unwrap();
        std::fs::write(dir.join(name), png).unwrap();
    };
    save("Screenshot 2027-01-02 120000.png", &pattern);
    let before = list_files(&dir);
    save("Screenshot 2027-01-02 120001.png", &pattern);
    save("Screenshot 2027-01-02 120002.png", &marked);
    save("holiday.png", &pattern);
    std::fs::write(dir.join("Screenshot 2027-01-02 120003.png"), "cut off").unwrap();
    assert_eq!(delete_new_screenshots(&dir, &before), (1, 3));
    assert!(!dir.join("Screenshot 2027-01-02 120001.png").exists());
    assert_eq!(list_files(&dir).len(), 4);
    std::fs::remove_dir_all(&dir).unwrap();
}
