use super::*;

fn r(left: i32, top: i32, right: i32, bottom: i32) -> Rect {
    Rect {
        left,
        top,
        right,
        bottom,
    }
}

#[test]
fn blur_hits_replacements_and_trim_keep_the_pixel_budget() {
    let renderer = crate::Renderer::new(crate::Backend::Software).unwrap();
    let mut target = renderer.offscreen(Size { w: 8, h: 8 }).unwrap();
    let mut p = target.begin().unwrap();
    let out = r(0, 0, 1, 1);
    let small = Obscured {
        bitmap: p.new_scratch(out.size()).unwrap(),
        used: out.size(),
        dest: out,
        shown: out,
        blocks: false,
        feather: None,
        cut: None,
    };
    let wide = Obscured {
        bitmap: p.new_scratch(Size { w: STEP + 1, h: 1 }).unwrap(),
        ..small.clone()
    };
    // No drawing into these bitmaps, so they can stand for many allocations.
    p.keep_blur(0, None, small.clone());
    p.keep_blur(0, None, wide.clone());
    assert_eq!(p.target.res.scratch.result_pixels, wide.bitmap_pixels());
    let n = (KEEP_RESULT_PIXELS / small.bitmap_pixels()).min(KEEP_RESULTS as u64);
    for key in 0..n {
        p.keep_blur(key, None, small.clone());
    }
    assert!(p.kept_blur(0, None, out).is_some());
    p.keep_blur(n, None, small);
    assert!(p.kept_blur(1, None, out).is_none());
    assert!(p.kept_blur(0, None, out).is_some());
    p.keep_blur(0, None, wide);
    let scratch = &mut p.target.res.scratch;
    assert_eq!(scratch.results.iter().filter(|k| k.key == 0).count(), 1);
    let pixels: u64 = scratch
        .results
        .iter()
        .map(|k| k.result.bitmap_pixels())
        .sum();
    assert_eq!(scratch.result_pixels, pixels);
    assert!(pixels <= KEEP_RESULT_PIXELS && scratch.results.len() <= KEEP_RESULTS);
    scratch.trim();
    assert!(scratch.results.is_empty());
    assert_eq!(scratch.result_pixels, 0);
    p.finish().unwrap();
}
