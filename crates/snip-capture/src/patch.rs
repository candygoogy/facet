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

/// Pixels just outside each part where the two pictures must agree before the part is
/// copied in.
pub(crate) const RING_PX: i32 = 3;

/// How far a colour channel may move between the two pictures for a ring pixel to still
/// agree: a playing video or a blinking caret moves a little, a window missing from the
/// pointer-free picture (one in a band Windows Graphics Capture leaves out, such as a
/// launcher with UI Access) or one that closed in between moves a lot.
const RING_TOLERANCE: u8 = 32;

/// `part` with [`RING_PX`] added on every side, clipped to a `w` x `h` picture.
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

/// Whether the pointer-free picture still shows what the frozen one did around `part`:
/// at most a quarter of the pixels of `outer` outside `part` moved further than
/// [`RING_TOLERANCE`]. `frozen` and `clean` are BGRA8 rows of `outer`, `pitch` bytes apart
/// in each; `outer` and `part` are in the same pixels. Alpha is left out: the methods fill
/// it differently. With no ring left (the part covers the whole of `outer`), nothing tells
/// them apart, and they agree.
pub(crate) fn ring_agrees(
    frozen: (&[u8], usize),
    clean: (&[u8], usize),
    outer: Rect,
    part: Rect,
) -> bool {
    let (mut ring, mut moved) = (0usize, 0usize);
    for (row, y) in (outer.top..outer.bottom).enumerate() {
        for (col, x) in (outer.left..outer.right).enumerate() {
            if part.contains(Point { x, y }) {
                continue;
            }
            let (Some(a), Some(b)) = (ring_pixel(frozen, row, col), ring_pixel(clean, row, col))
            else {
                return false;
            };
            ring += 1;
            if a.iter()
                .zip(b)
                .any(|(a, b)| a.abs_diff(*b) > RING_TOLERANCE)
            {
                moved += 1;
            }
        }
    }
    moved * 4 <= ring
}

/// The colour channels of the pixel at `row`, `col` of BGRA8 rows `pitch` bytes apart.
fn ring_pixel((data, pitch): (&[u8], usize), row: usize, col: usize) -> Option<&[u8]> {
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

    /// A ring that moved a little (a video playing under the pointer) still agrees; one
    /// that moved a lot over more than a quarter of it (a window missing) does not.
    #[test]
    fn a_ring_agrees_through_small_moves_but_not_a_missing_window() {
        let outer = Rect {
            left: 0,
            top: 0,
            right: 8,
            bottom: 8,
        };
        let part = Rect {
            left: 2,
            top: 2,
            right: 6,
            bottom: 6,
        };
        let frozen = vec![100u8; 8 * 8 * 4];
        let with = |moved: &dyn Fn(usize) -> u8| {
            let mut clean = frozen.clone();
            for (i, px) in clean.chunks_mut(4).enumerate() {
                px[1] = moved(i);
            }
            ring_agrees((&frozen, 32), (&clean, 32), outer, part)
        };
        assert!(with(&|_| 100 + RING_TOLERANCE));
        // Inside the part anything goes: that is the pointer.
        assert!(with(&|i| if part.contains(Point {
            x: (i % 8) as i32,
            y: (i / 8) as i32
        }) {
            0
        } else {
            100
        }));
        // The ring has 48 pixels: the first 12 moving far is a quarter, 13 too many.
        let far = |n: usize| move |i: usize| if i < n { 0 } else { 100 };
        assert!(with(&far(12)));
        assert!(!with(&far(13)));
    }
}
