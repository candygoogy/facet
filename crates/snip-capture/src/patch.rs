//! Taking only the pointer out of a frozen picture. When Windows drew the pointer into Desktop
//! Duplication's picture, the pointer-free picture fetched afterwards ([`crate::clean`]) is
//! copied in only where that pointer can be, so the rest of the picture stays as it was at
//! the key: an open menu, a video's frame, a tooltip that closes a few milliseconds later.

use snip_geometry::{Point, Rect};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BOX, D3D11_TEXTURE2D_DESC, ID3D11DeviceContext, ID3D11Texture2D,
};

/// The pointer as it was drawn into a monitor's frozen picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PointerAt {
    /// Its shape (`HCURSOR`), from `GetCursorInfo` at the freeze.
    pub(crate) handle: isize,
    /// Its hotspot, in desktop pixels, from `GetCursorInfo` at the freeze.
    pub(crate) at: Point,
    /// Where Desktop Duplication's frames put its top-left, in desktop pixels, when they said.
    pub(crate) duplication: Option<Point>,
}

/// How a monitor's pointer-free picture was used ([`crate::FreezeNote::clean_fit`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CleanFit {
    /// Copied in only over the pointer: these parts (at most two, in the monitor's own
    /// pixels; the second is empty when one was enough).
    Pointer([Rect; 2]),
    /// It replaced the whole picture, for this reason.
    Whole(&'static str),
    /// Not used, for this reason: the first picture stays, pointer and all.
    Kept(&'static str),
}

/// Pixels added around a pointer's reach for its shadow, beyond a quarter of its size.
const SHADOW_PX: u32 = 4;

/// The part of `monitor` (desktop pixels) a pointer whose largest side is `extent` pixels can
/// cover when its hotspot is at `at`, shadow included, in the monitor's own pixels; `None`
/// when that misses the monitor. The hotspot can be anywhere in the shape (a cross's is in
/// the middle, an arrow's at its tip), so the reach goes `extent` every way from it.
pub(crate) fn pointer_reach(at: Point, monitor: Rect, extent: u32) -> Option<Rect> {
    let reach = i32::try_from(extent.saturating_add(extent / 4).saturating_add(SHADOW_PX)).ok()?;
    let around = Rect {
        left: at.x.saturating_sub(reach),
        top: at.y.saturating_sub(reach),
        right: at.x.saturating_add(reach).saturating_add(1),
        bottom: at.y.saturating_add(reach).saturating_add(1),
    };
    around
        .intersect(&monitor)
        .map(|r| r.translate(-monitor.left, -monitor.top))
}

/// The parts of `monitor` to take from the pointer-free picture for `pointer`, whose largest
/// side is `extent`: around its hotspot, and around where Desktop Duplication put it when
/// that is elsewhere (merged into one part when they overlap). `Err` with the reason when
/// none can be told, and the whole picture must be replaced.
pub(crate) fn pointer_parts(
    pointer: &PointerAt,
    monitor: Rect,
    extent: u32,
) -> Result<[Rect; 2], &'static str> {
    let first = pointer_reach(pointer.at, monitor, extent).ok_or("pointer off the monitor")?;
    let second = pointer
        .duplication
        .and_then(|p| pointer_reach(p, monitor, extent))
        .filter(|r| *r != first);
    Ok(match second {
        Some(r) if r.intersect(&first).is_some() => [first.union(&r), Rect::default()],
        Some(r) => [first, r],
        None => [first, Rect::default()],
    })
}

/// Copies `parts` (monitor pixels; empty ones skipped) of `clean` into `frozen`, queued on
/// `context`. `Err` with the reason, copying nothing, when the two textures differ in size
/// or format.
pub(crate) fn copy_parts(
    context: &ID3D11DeviceContext,
    frozen: &ID3D11Texture2D,
    clean: &ID3D11Texture2D,
    parts: &[Rect; 2],
) -> Result<(), &'static str> {
    let (mut a, mut b) = (
        D3D11_TEXTURE2D_DESC::default(),
        D3D11_TEXTURE2D_DESC::default(),
    );
    // SAFETY: plain getters with valid out pointers.
    unsafe {
        frozen.GetDesc(&mut a);
        clean.GetDesc(&mut b);
    }
    if (a.Width, a.Height, a.Format) != (b.Width, b.Height, b.Format) {
        return Err("the pictures differ in size or format");
    }
    let boxes: Vec<D3D11_BOX> = parts
        .iter()
        .filter(|r| !r.is_empty())
        .filter_map(|r| box_of(*r, a.Width, a.Height))
        .collect();
    if boxes.is_empty() {
        return Err("no part inside the picture");
    }
    for area in &boxes {
        // SAFETY: both textures are live, of the same size and format, and `area` lies
        // inside them; the copy is queued on the context, which serialises it with drawing.
        unsafe {
            context.CopySubresourceRegion(frozen, 0, area.left, area.top, 0, clean, 0, Some(area));
        }
    }
    Ok(())
}

/// Pixels just outside each part, compared too: a window missing from the pointer-free
/// picture shows there even when it covers the whole part.
pub(crate) const RING_PX: i32 = 3;

/// How far a colour channel may move between the two pictures for a pixel to still agree: a
/// playing video or a blinking caret moves a little; a window missing from the pointer-free
/// picture (one in a band Windows Graphics Capture leaves out, such as a launcher with UI
/// Access) or one that closed in between moves a lot.
const TOLERANCE: u8 = 32;

/// The side of the square blocks the compared pixels are judged in, at every offset.
const BLOCK: usize = 8;

/// How many pixels of a block must move for it to count: more than a 2-pixel-wide caret
/// can make there (16), fewer than a small window's.
const MIN_MOVED: u32 = 20;

/// Where `pointer` itself can be drawn on `monitor` (its own pixels), shadow included, from
/// its largest side `extent`. Around its hotspot: when the shape's `hotspot` share is known
/// (`snip_win::pointer_hotspot`), that share of `extent` left of and above it and the rest
/// right of and below it, as the shape is drawn at any size; else `extent` every way. Around
/// where Desktop Duplication put its top-left: `extent` every way. A margin of an eighth of
/// `extent` and the shadow goes all round. The pixels of a part outside these show the same
/// in both pictures.
pub(crate) fn pointer_footprints(
    pointer: &PointerAt,
    monitor: Rect,
    extent: u32,
    hotspot: Option<(f32, f32)>,
) -> [Rect; 2] {
    let e = i32::try_from(extent).unwrap_or(i32::MAX / 4);
    let margin = e / 8 + SHADOW_PX as i32;
    // `before` pixels left of and above `at`, `after` right of and below it.
    let span = |at: Point, before: (i32, i32), after: (i32, i32)| {
        Rect {
            left: at.x.saturating_sub(before.0 + margin),
            top: at.y.saturating_sub(before.1 + margin),
            right: at.x.saturating_add(after.0 + margin + 1),
            bottom: at.y.saturating_add(after.1 + margin + 1),
        }
        .intersect(&monitor)
        .map(|r| r.translate(-monitor.left, -monitor.top))
        .unwrap_or_default()
    };
    let share = |f: f32| (f * e as f32).ceil() as i32;
    let first = match hotspot {
        Some((fx, fy)) => span(
            pointer.at,
            (share(fx), share(fy)),
            (share(1.0 - fx), share(1.0 - fy)),
        ),
        None => span(pointer.at, (e, e), (e, e)),
    };
    let second = pointer
        .duplication
        .map(|p| span(p, (e, e), (e, e)))
        .unwrap_or_default();
    [first, second]
}

/// `part` with [`RING_PX`] added on every side, clipped to a `w` x `h` picture: the box
/// compared around it ([`outside_agrees`]).
pub(crate) fn ring_around(part: Rect, w: u32, h: u32) -> Rect {
    let picture = Rect {
        left: 0,
        top: 0,
        right: i32::try_from(w).unwrap_or(i32::MAX),
        bottom: i32::try_from(h).unwrap_or(i32::MAX),
    };
    Rect {
        left: part.left.saturating_sub(RING_PX),
        top: part.top.saturating_sub(RING_PX),
        right: part.right.saturating_add(RING_PX),
        bottom: part.bottom.saturating_add(RING_PX),
    }
    .intersect(&picture)
    .unwrap_or_default()
}

/// Whether the pointer-free picture still shows what the frozen one did in `outer`, outside
/// the pointer's `footprints`: no [`BLOCK`]-sided square of those pixels, at any offset, has
/// [`MIN_MOVED`] or more of them moved further than [`TOLERANCE`] and more than half. So a
/// small window missing anywhere there counts, while a caret or a video's slight motion does
/// not. `frozen` and `clean` are BGRA8 rows of `outer`, `pitch` bytes apart in each; all
/// rectangles are in the same pixels. Alpha is left out: the methods fill it differently.
pub(crate) fn outside_agrees(
    frozen: (&[u8], usize),
    clean: (&[u8], usize),
    outer: Rect,
    footprints: &[Rect],
) -> bool {
    let (w, h) = (outer.width() as usize, outer.height() as usize);
    // Keep both counts together: one summed-area table with a zero row and column.
    #[derive(Clone, Copy, Default)]
    struct Counts {
        seen: u32,
        moved: u32,
    }
    let stride = w + 1;
    let mut table = vec![Counts::default(); stride * (h + 1)];
    for row in 0..h {
        let (before, after) = table.split_at_mut((row + 1) * stride);
        let above = &before[row * stride + 1..];
        let here = &mut after[1..stride];
        let (mut seen_row, mut moved_row) = (0u32, 0u32);
        for col in 0..w {
            let at = Point {
                x: outer.left + col as i32,
                y: outer.top + row as i32,
            };
            if !footprints.iter().any(|f| f.contains(at)) {
                let (Some(a), Some(b)) = (pixel(frozen, row, col), pixel(clean, row, col)) else {
                    return false;
                };
                seen_row += 1;
                if a.iter().zip(b).any(|(a, b)| a.abs_diff(*b) > TOLERANCE) {
                    moved_row += 1;
                }
            }
            here[col] = Counts {
                seen: above[col].seen + seen_row,
                moved: above[col].moved + moved_row,
            };
        }
    }
    // Only after validating all the rows: no block can have more moved
    // pixels than the entire area.
    if table[h * stride + w].moved < MIN_MOVED {
        return true;
    }
    for y0 in 0..=h.saturating_sub(BLOCK) {
        let y1 = (y0 + BLOCK).min(h);
        let top = &table[y0 * stride..][..stride];
        let bottom = &table[y1 * stride..][..stride];
        for x0 in 0..=w.saturating_sub(BLOCK) {
            let x1 = (x0 + BLOCK).min(w);
            let m = bottom[x1].moved + top[x0].moved - top[x1].moved - bottom[x0].moved;
            if m >= MIN_MOVED
                && m * 2 > bottom[x1].seen + top[x0].seen - top[x1].seen - bottom[x0].seen
            {
                return false;
            }
        }
    }
    true
}

/// The colour channels of the pixel at `row`, `col` of BGRA8 rows `pitch` bytes apart.
fn pixel((data, pitch): (&[u8], usize), row: usize, col: usize) -> Option<&[u8]> {
    data.get(row * pitch + col * 4..)?.get(..3)
}

/// `r` (monitor pixels) as a copy box inside a `w` x `h` texture, clipped to it.
pub(crate) fn box_of(r: Rect, w: u32, h: u32) -> Option<D3D11_BOX> {
    let clip = |v: i32, max: u32| u32::try_from(v.max(0)).ok().map(|v| v.min(max));
    let (left, top) = (clip(r.left, w)?, clip(r.top, h)?);
    let (right, bottom) = (clip(r.right, w)?, clip(r.bottom, h)?);
    (left < right && top < bottom).then_some(D3D11_BOX {
        left,
        top,
        front: 0,
        right,
        bottom,
        back: 1,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const MONITOR: Rect = Rect {
        left: 0,
        top: 0,
        right: 3840,
        bottom: 2160,
    };

    fn pointer(x: i32, y: i32) -> PointerAt {
        PointerAt {
            handle: 1,
            at: Point { x, y },
            duplication: None,
        }
    }

    #[test]
    fn the_reach_goes_the_size_and_a_shadow_every_way_from_the_hotspot() {
        // 48 px pointer: 48 + 12 + 4 = 64 each way, the hotspot's own pixel included.
        let r = pointer_reach(Point { x: 1000, y: 500 }, MONITOR, 48).unwrap();
        assert_eq!(
            r,
            Rect {
                left: 936,
                top: 436,
                right: 1065,
                bottom: 565
            }
        );
        // An arrow's tip at the hotspot draws right and down from it, a cross's around it:
        // a 48 px shape either way lies inside.
        assert!(r.contains(Point { x: 1047, y: 547 }));
        assert!(r.contains(Point { x: 976, y: 476 }));
    }

    #[test]
    fn the_reach_is_clipped_to_the_monitor_and_given_in_its_own_pixels() {
        // A monitor left of the primary one, the pointer at its top-left corner.
        let left = Rect {
            left: -1920,
            top: 0,
            right: 0,
            bottom: 1080,
        };
        let r = pointer_reach(Point { x: -1920, y: 0 }, left, 32).unwrap();
        assert_eq!(
            r,
            Rect {
                left: 0,
                top: 0,
                right: 45,
                bottom: 45
            }
        );
        // Off the monitor altogether: nothing to take.
        assert_eq!(pointer_reach(Point { x: 100, y: 100 }, left, 32), None);
    }

    #[test]
    fn a_pointer_seen_in_two_places_gets_both_parts() {
        let mut p = pointer(500, 500);
        // Desktop Duplication put it a little further: one part covering both.
        p.duplication = Some(Point { x: 520, y: 510 });
        let [a, b] = pointer_parts(&p, MONITOR, 32).unwrap();
        assert!(b.is_empty());
        assert!(a.contains(Point {
            x: 500 - 44,
            y: 500 - 44
        }));
        assert!(a.contains(Point {
            x: 520 + 44,
            y: 510 + 44
        }));
        // Far apart: two parts, each around its place.
        p.duplication = Some(Point { x: 2000, y: 1500 });
        let [a, b] = pointer_parts(&p, MONITOR, 32).unwrap();
        assert!(a.contains(Point { x: 500, y: 500 }) && !a.contains(Point { x: 2000, y: 1500 }));
        assert!(b.contains(Point { x: 2000, y: 1500 }) && !b.contains(Point { x: 500, y: 500 }));
        // The same place twice: one part.
        p.duplication = Some(Point { x: 500, y: 500 });
        assert!(pointer_parts(&p, MONITOR, 32).unwrap()[1].is_empty());
    }

    #[test]
    fn a_pointer_off_the_monitor_means_the_whole_picture() {
        let p = pointer(5000, 100);
        assert!(pointer_parts(&p, MONITOR, 32).is_err());
    }

    #[test]
    fn copy_boxes_stay_inside_the_texture() {
        let b = box_of(
            Rect {
                left: -5,
                top: 10,
                right: 50,
                bottom: 3000,
            },
            3840,
            2160,
        )
        .unwrap();
        assert_eq!((b.left, b.top, b.right, b.bottom), (0, 10, 50, 2160));
        assert!(box_of(Rect::default(), 3840, 2160).is_none());
    }

    /// The default 32-pixel pointer's box (95 x 95, its footprint [11, 84) both ways):
    /// slight motion everywhere and anything inside the footprint still agree; a small window
    /// gone from the margin does not, wherever it falls across the blocks, and a blinking
    /// caret beside the footprint does (cases found in review).
    #[test]
    fn the_pictures_agree_through_slight_motion_and_a_caret_but_not_a_missing_window() {
        let outer = Rect {
            left: 0,
            top: 0,
            right: 95,
            bottom: 95,
        };
        let footprint = Rect {
            left: 11,
            top: 11,
            right: 84,
            bottom: 84,
        };
        let frozen = vec![100u8; 95 * 95 * 4];
        let with = |moved: &dyn Fn(i32, i32) -> bool| {
            let mut clean = frozen.clone();
            for (i, px) in clean.chunks_mut(4).enumerate() {
                let (x, y) = ((i % 95) as i32, (i / 95) as i32);
                px[1] = if moved(x, y) { 0 } else { 100 + TOLERANCE };
            }
            outside_agrees((&frozen, 95 * 4), (&clean, 95 * 4), outer, &[footprint])
        };
        let inside = |r: Rect| move |x: i32, y: i32| r.contains(Point { x, y });
        assert!(with(&|_, _| false));
        assert!(with(&inside(footprint)));
        // A 6 x 6 window gone across four 8-pixel blocks.
        assert!(!with(&inside(Rect {
            left: 5,
            top: 5,
            right: 11,
            bottom: 11
        })));
        // A 2-pixel caret right beside the footprint.
        assert!(with(&inside(Rect {
            left: 8,
            top: 16,
            right: 10,
            bottom: 32
        })));
    }

    /// With the shape's hotspot known, the footprint follows the shape: an arrow whose
    /// hotspot is its top-left corner leaves the area above and left of it compared.
    #[test]
    fn the_footprint_follows_the_hotspot_when_it_is_known() {
        let p = PointerAt {
            handle: 1,
            at: Point { x: 100, y: 100 },
            duplication: None,
        };
        let [arrow, _] = pointer_footprints(&p, MONITOR, 32, Some((0.0, 0.0)));
        // 32 / 8 + 4 = 8 of margin.
        assert_eq!(
            arrow,
            Rect {
                left: 92,
                top: 92,
                right: 141,
                bottom: 141
            }
        );
        let [unknown, _] = pointer_footprints(&p, MONITOR, 32, None);
        assert_eq!(
            unknown,
            Rect {
                left: 60,
                top: 60,
                right: 141,
                bottom: 141
            }
        );
    }

    /// Count directly in each block, independently of the prefix sums.
    #[test]
    fn random_patches_match_direct_block_counts() {
        let mut seed = 0x9e37_79b9_u32;
        let mut next = |limit: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed as usize % limit
        };
        let mut verdicts = [0; 2];
        for case in 0..512 {
            let (w, h) = (1 + next(17), 1 + next(17));
            let outer = Rect {
                left: -2,
                top: -3,
                right: w as i32 - 2,
                bottom: h as i32 - 3,
            };
            let footprints = [(); 2].map(|_| {
                let left = next(w + 4) as i32 - 4;
                let top = next(h + 4) as i32 - 5;
                Rect {
                    left,
                    top,
                    right: left + next(9) as i32,
                    bottom: top + next(9) as i32,
                }
            });
            let (a, b) = (w * 4 + next(9), w * 4 + next(9));
            let frozen = vec![0; h * a];
            let mut clean = vec![0; h * b];
            let chance = next(101);
            for row in clean.chunks_exact_mut(b) {
                for pixel in row[..4 * w].as_chunks_mut::<4>().0 {
                    pixel[next(4)] = TOLERANCE + u8::from(next(100) < chance);
                }
            }
            let mut agrees = true;
            for y in 0..=h.saturating_sub(BLOCK) {
                for x in 0..=w.saturating_sub(BLOCK) {
                    let (mut seen, mut moved) = (0, 0);
                    for row in y..h.min(y + BLOCK) {
                        for col in x..w.min(x + BLOCK) {
                            let at = Point {
                                x: outer.left + col as i32,
                                y: outer.top + row as i32,
                            };
                            if !footprints.iter().any(|r| r.contains(at)) {
                                seen += 1;
                                let i = row * b + col * 4;
                                moved += u32::from(clean[i..i + 3].iter().any(|&v| v > TOLERANCE));
                            }
                        }
                    }
                    agrees &= moved < MIN_MOVED || moved * 2 <= seen;
                }
            }
            verdicts[usize::from(agrees)] += 1;
            assert_eq!(
                outside_agrees((&frozen, a), (&clean, b), outer, &footprints),
                agrees,
                "case {case}"
            );
        }
        assert!(verdicts.iter().all(|n| *n > 0));
    }

    #[test]
    fn twenty_moved_pixels_must_also_be_a_majority() {
        let outer = Rect {
            left: 0,
            top: 0,
            right: 5,
            bottom: 8,
        };
        let last = Rect {
            left: 4,
            top: 7,
            ..outer
        };
        let frozen = [0; 160];
        let mut clean = frozen;
        for i in 0..19 {
            clean[i * 4] = TOLERANCE + 1;
        }
        let check = |data: &[u8], footprints: &[Rect], expected| {
            assert_eq!(
                outside_agrees((&frozen, 20), (data, 20), outer, footprints),
                expected
            );
        };
        // Even a strict majority (19 of 37) is below the rejection threshold.
        check(&clean, &[Rect { left: 2, ..last }], true);
        check(&clean[..154], &[last], false);
        clean[19 * 4] = TOLERANCE + 1;
        check(&clean, &[last], false);
        check(&clean, &[], true);
        clean[20 * 4] = TOLERANCE + 1;
        check(&clean, &[], false);
    }
}
