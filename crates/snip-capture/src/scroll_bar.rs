//! The scroll bar of a part, found in its pixels. No report says whether a part has one, on
//! which side or how wide: a page may hide it, make it narrow, or have it at the left (a page
//! written from right to left). So it is taken off only where it shows: a strip along a side
//! edge with a thumb as long and as far down as the part's own position says.
//!
//! This is settled once, where the areas are listed, from the window's own picture
//! (`PrintWindow`): Facet's overlay lies over the screen's. The run then cuts exactly the
//! frame that was shown and takes nothing off it.

use std::cell::OnceCell;
use std::sync::Mutex;

use snip_geometry::{Rect, dip_to_px};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS,
    DeleteDC, DeleteObject, GdiFlush, GetDC, ReleaseDC, SelectObject,
};
use windows::Win32::Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow};
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowRect, IsHungAppWindow, PW_RENDERFULLCONTENT,
};

use crate::scroll_aim::inside;
use crate::scroll_areas::visible;
use crate::scroll_report::Found;

/// The widest scroll bar at 100% (`SM_CXVSCROLL`).
const WIDEST_DIP: f32 = 17.0;
/// The most a thumb may differ from where it should be, and from how long: it can be drawn
/// a few pixels short of its place at both ends (Edge 159: 151 px of 160).
const OFF_DIP: f32 = 4.0;
const LONG_OFF_DIP: f32 = 10.0;
/// The most room there is at an end of the track before the thumb's place begins.
const END_DIP: f32 = 22.0;
/// A thumb has a least length on a long page. Below this one its length says nothing.
const SHORTEST_DIP: f32 = 40.0;
/// How far the channels of one plain colour may lie apart.
const ALIKE: i32 = 6;

/// The most bars remembered.
const REMEMBERED: usize = 64;
/// The most pixels a window's picture may have (two 4K screens side by side).
const MOST_PIXELS: u64 = 2 * 3840 * 2160;

/// A picture of a rectangle of the screen: packed four-byte pixels.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Shot<'a> {
    /// What it shows, physical pixels on the virtual screen.
    pub(crate) at: Rect,
    /// The pixels, row after row.
    pub(crate) px: &'a [u8],
}

impl Shot<'_> {
    /// The colour at column `x`, row `y` of the screen.
    fn colour(&self, x: i32, y: i32) -> Option<[i32; 3]> {
        if x < self.at.left || x >= self.at.right || y < self.at.top || y >= self.at.bottom {
            return None;
        }
        let row = (y - self.at.top) as usize * self.at.width() as usize;
        let at = (row + (x - self.at.left) as usize) * 4;
        let p = self.px.get(at..at + 3)?;
        Some([i32::from(p[0]), i32::from(p[1]), i32::from(p[2])])
    }
}

fn alike(a: [i32; 3], b: [i32; 3]) -> bool {
    a.iter().zip(b).all(|(a, b)| (a - b).abs() <= ALIKE)
}

/// How a part stands: what its report says.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Stands {
    /// Its bounds as the program gives them.
    rect: Rect,
    /// `VerticalScrollPercent`, 0 to 100.
    percent: f64,
    /// `VerticalViewSize`, above 0 and below 100.
    view: f64,
}

/// How much of a part's left and right edge its scroll bar takes, physical pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct Bar {
    left: i32,
    right: i32,
}

/// The window, the part's identity, its bounds and what shows of them.
type Key = (isize, u64, Rect, Option<Rect>);

/// The bars that were found: a page that moves between its report and its picture, or whose
/// thumb fades, keeps the one it had as long as the part has the same bounds. Else the frame
/// round it would jump by the bar's width.
static KNOWN: Mutex<Vec<(Key, Bar)>> = Mutex::new(Vec::new());

/// The scroll bars of one listing of `window`. The window's picture is taken only when a part
/// has none that is known.
pub(crate) struct Bars<'a> {
    window: isize,
    found: &'a [Found],
    scale_percent: u32,
    picture: OnceCell<Option<(Rect, Vec<u8>)>>,
}

impl<'a> Bars<'a> {
    pub(crate) fn new(window: isize, found: &'a [Found], scale_percent: u32) -> Bars<'a> {
        Bars {
            window,
            found,
            scale_percent,
            picture: OnceCell::new(),
        }
    }

    /// `shows`, what shows of box `at`, without its scroll bar and without that of a box round
    /// it that ends at the same edge.
    pub(crate) fn off(&self, at: usize, shows: Rect) -> Rect {
        off(self.found, at, shows, |i| self.of(i))
    }

    fn of(&self, at: usize) -> Bar {
        let one = self.found[at];
        let key: Key = (self.window, one.id, one.rect, one.shows);
        let known = || KNOWN.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, bar)) = known().iter().find(|(k, _)| *k == key) {
            return *bar;
        }
        let picture = self.picture.get_or_init(|| picture_of(self.window));
        let Some((shows, (seen, px))) = one.shows.zip(picture.as_ref()) else {
            return Bar::default();
        };
        let stands = Stands {
            rect: one.rect,
            percent: one.percent,
            view: one.view,
        };
        let shot = Shot { at: *seen, px };
        // How much of the edge is out of sight: one pixel where a page at 200% rounds up to a
        // window of an odd width, more in a part that is cut.
        let side =
            |left: bool, cut: i32| width(stands, shot, left, cut, self.scale_percent).unwrap_or(0);
        let right = side(false, one.rect.right - shows.right);
        let left = if right == 0 {
            side(true, shows.left - one.rect.left)
        } else {
            0
        };
        let bar = Bar { left, right };
        if bar != Bar::default() {
            let mut known = known();
            if known.len() >= REMEMBERED {
                known.remove(0);
            }
            known.push((key, bar));
        }
        bar
    }
}

/// `shows` of box `at` without the bars `bar` gives for it and for the boxes it lies in.
fn off(found: &[Found], at: usize, shows: Rect, bar: impl Fn(usize) -> Bar) -> Rect {
    let mut rect = shows;
    for i in (0..found.len()).filter(|&i| i == at || inside(found, at, i)) {
        let (part, Some(edge)) = (found[i].rect, visible(found, i)) else {
            continue;
        };
        // One whose edge lies elsewhere has no bar in here.
        if edge.left != shows.left && edge.right != shows.right {
            continue;
        }
        let bar = bar(i);
        rect.left = rect.left.max(part.left + bar.left);
        rect.right = rect.right.min(part.right - bar.right);
    }
    if rect.left < rect.right { rect } else { shows }
}

/// The window's own picture, whatever lies over it, and where it is on screen. `None` for a
/// window that does not answer, is very large or gives none.
fn picture_of(window: isize) -> Option<(Rect, Vec<u8>)> {
    let hwnd = HWND(window as *mut _);
    let mut r = RECT::default();
    // SAFETY: plain queries with a live out pointer; a window that is gone makes them fail.
    unsafe {
        if IsHungAppWindow(hwnd).as_bool() {
            return None;
        }
        GetWindowRect(hwnd, &raw mut r).ok()?;
    }
    let at = Rect {
        left: r.left,
        top: r.top,
        right: r.right,
        bottom: r.bottom,
    };
    let pixels = u64::from(at.width()) * u64::from(at.height());
    if at.is_empty() || pixels > MOST_PIXELS {
        return None;
    }
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: r.right - r.left,
            biHeight: r.top - r.bottom,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    // SAFETY: GDI objects made and freed here; the bitmap holds `pixels` four-byte pixels,
    // which are copied before it is deleted.
    unsafe {
        let screen = GetDC(None);
        let memory = CreateCompatibleDC(Some(screen));
        let mut bits = std::ptr::null_mut();
        let made = CreateDIBSection(Some(memory), &info, DIB_RGB_COLORS, &raw mut bits, None, 0);
        let px = made.ok().and_then(|bitmap| {
            let before = SelectObject(memory, bitmap.into());
            let drawn = PrintWindow(hwnd, memory, PRINT_WINDOW_FLAGS(PW_RENDERFULLCONTENT));
            let _ = GdiFlush();
            let px = (drawn.as_bool() && !bits.is_null()).then(|| {
                std::slice::from_raw_parts(bits.cast::<u8>(), pixels as usize * 4).to_vec()
            });
            SelectObject(memory, before);
            let _ = DeleteObject(bitmap.into());
            px
        });
        let _ = DeleteDC(memory);
        ReleaseDC(None, screen);
        px.map(|px| (at, px))
    }
}

/// How wide the bar at one side edge is. The thumb lies in its middle, so it is twice as far
/// to the thumb's middle: where the track has the page's colour nothing else shows its width.
/// The first `cut` columns do not show; a thumb that begins right after them is taken to
/// reach the edge.
fn width(part: Stands, shot: Shot, left: bool, cut: i32, scale_percent: u32) -> Option<i32> {
    let widest = dip_to_px(WIDEST_DIP, scale_percent);
    let column = |k: i32| {
        if left {
            part.rect.left + k
        } else {
            part.rect.right - 1 - k
        }
    };
    let has = |k: &i32| thumb(part, shot, column(*k), scale_percent);
    let first = (cut..widest).find(has)?;
    let last = (first..=widest).take_while(has).last()?;
    let gap = if cut > 0 && first == cut { 0 } else { first };
    let wide = gap + last + 1;
    (last < widest && wide <= widest + 1 && last - first >= dip_to_px(2.0, scale_percent) - 1)
        .then_some(wide.min(widest))
}

/// Whether the column `x` shows a scroll bar's thumb where the part's position puts it: one
/// plain run of the right length at the right place, with the plain track before and after.
fn thumb(part: Stands, shot: Shot, x: i32, scale_percent: u32) -> bool {
    let px = |dip: f32| dip_to_px(dip, scale_percent);
    let (off, arrows) = (px(OFF_DIP), px(WIDEST_DIP));
    if !(part.view > 0.0 && part.view < 100.0) || !(0.0..=100.0).contains(&part.percent) {
        return false;
    }
    let share = part.percent / 100.0;
    let (top, bottom) = (
        part.rect.top.max(shot.at.top),
        part.rect.bottom.min(shot.at.bottom),
    );
    // Where the thumb's middle is for a bar without arrows and with them.
    let middle = |arrow: i32| {
        let track = f64::from(part.rect.height() as i32 - 2 * arrow);
        let long = (track * part.view / 100.0).max(f64::from(arrows));
        f64::from(part.rect.top + arrow) + share * (track - long) + long / 2.0
    };
    let mid = ((middle(0) + middle(arrows)) / 2.0).round() as i32;
    if mid < top || mid >= bottom {
        return false;
    }
    let Some(inner) = shot.colour(x, mid) else {
        return false;
    };
    let same = |y: i32, as_: [i32; 3]| shot.colour(x, y).is_some_and(|c| alike(c, as_));
    let from = (top..=mid).rev().take_while(|y| same(*y, inner)).last();
    let to = (mid..bottom).take_while(|y| same(*y, inner)).last();
    let (Some(from), Some(to)) = (from, to) else {
        return false;
    };
    let to = to + 1;
    let long = to - from;
    // A bar along the bottom takes its own height off the track.
    let fits = |arrow: i32, corner: i32| {
        let track = f64::from(part.rect.height() as i32 - corner - 2 * arrow);
        let should = track * part.view / 100.0;
        let length = if should < f64::from(px(SHORTEST_DIP)) {
            // Its least length, whatever that is here.
            long >= px(OFF_DIP) && long <= px(SHORTEST_DIP) + off
        } else {
            (f64::from(long) - should).abs() <= f64::from(px(LONG_OFF_DIP))
        };
        let at = f64::from(part.rect.top + arrow) + share * (track - f64::from(long));
        length && (f64::from(from) - at).abs() <= f64::from(off)
    };
    let mut ends = (0..=px(END_DIP)).flat_map(|arrow| [(arrow, 0), (arrow, arrows)]);
    if !ends.any(|(arrow, corner)| fits(arrow, corner)) {
        return false;
    }
    // The track: plain from a few rows of rounding beyond the thumb to where arrows may be.
    let above = (part.rect.top + arrows).max(top)..from - off;
    let below = to + off..(part.rect.bottom - 2 * arrows).min(bottom);
    let mut track = above.chain(below);
    let Some(plain) = track.next().and_then(|y| shot.colour(x, y)) else {
        return false;
    };
    !alike(plain, inner) && track.all(|y| same(y, plain))
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAPER: u8 = 250;

    /// A part of 400 x 1000 at (10, 20) with rows of text right up to its edges, and a bar of
    /// `wide` at the left or right whose thumb leaves `gap` free on either side of it and at
    /// both ends of its place.
    fn part(wide: i32, gap: i32, left: bool, arrow: i32) -> (Stands, Vec<u8>) {
        let (w, h) = (400, 1000);
        let mut px = vec![PAPER; (w * h * 4) as usize];
        let mut dot = |x: i32, y: i32, c: u8| {
            let at = ((y * w + x) * 4) as usize;
            px[at..at + 3].fill(c);
        };
        for y in 0..h {
            for x in 0..w {
                if (x * 7 + y * 13) % 11 < 4 {
                    dot(x, y, 40);
                }
            }
        }
        let (view, percent) = (25.0, 40.0);
        let track = h - 2 * arrow;
        let long = track / 4;
        let top = arrow + (track - long) * 2 / 5;
        for y in 0..h {
            for k in 0..wide {
                let x = if left { k } else { w - 1 - k };
                let on =
                    (top + gap..top + long - gap).contains(&y) && (gap..wide - gap).contains(&k);
                dot(x, y, if on { 130 } else { 240 });
            }
        }
        let rect = Rect {
            left: 10,
            top: 20,
            right: 10 + w,
            bottom: 20 + h,
        };
        (
            Stands {
                rect,
                percent,
                view,
            },
            px,
        )
    }

    /// A bar is taken off with its own width and on its own side, and a part without one is
    /// kept whole: the judge's 72 px rail lost 17 px of itself, and a page from right to left
    /// lost real content while its bar stayed in the picture.
    #[test]
    fn a_scroll_bar_goes_only_where_one_shows() {
        for (wide, gap, arrow) in [(15, 3, 14), (17, 1, 17), (8, 0, 0)] {
            for left in [false, true] {
                let (part, px) = part(wide, gap, left, arrow);
                let shot = Shot {
                    at: part.rect,
                    px: &px,
                };
                let found = |left| width(part, shot, left, 0, 100);
                assert_eq!(found(left), Some(wide), "{wide} px, left {left}");
                assert_eq!(found(!left), None, "{wide} px, left {left}");
                // Its outermost column lies past the window's edge.
                assert_eq!(
                    width(part, shot, left, 1, 100).map(|w| w - wide),
                    Some(-i32::from(gap == 1))
                );
                // The same bar where the report puts the part elsewhere is none of its own.
                let elsewhere = Stands {
                    percent: 80.0,
                    ..part
                };
                assert_eq!(width(elsewhere, shot, left, 0, 100), None);
            }
        }
        let (part, px) = part(0, 0, false, 0);
        let shot = Shot {
            at: part.rect,
            px: &px,
        };
        assert_eq!(width(part, shot, false, 0, 100), None);
        assert_eq!(width(part, shot, true, 0, 100), None);
    }

    /// The bar that lies at an edge of what shows can be that of a box round the part (the
    /// judge's `next`: 800 px of which 380 show, in a box with a bar of its own there). The
    /// part's own bar is out of sight then and takes nothing off.
    #[test]
    fn the_bar_of_a_box_round_the_part_goes_too() {
        let rect = |left, top, right, bottom| Rect {
            left,
            top,
            right,
            bottom,
        };
        let a_box = |rect, parent| Found {
            measured: false,
            id: 1,
            pid: 7,
            rect,
            shows: Some(rect),
            percent: 0.0,
            view: 20.0,
            page: false,
            parent,
        };
        let outer = rect(0, 0, 380, 560);
        let found = [
            a_box(outer, None),
            a_box(rect(0, 0, 800, 340), Some(0)),
            a_box(rect(40, 340, 300, 560), Some(0)),
        ];
        let bar = |_| Bar { left: 0, right: 15 };
        assert_eq!(off(&found, 0, outer, bar), rect(0, 0, 365, 560));
        let shows = rect(0, 0, 380, 340);
        assert_eq!(off(&found, 1, shows, bar), rect(0, 0, 365, 340));
        let inner = found[2].rect;
        assert_eq!(off(&found, 2, inner, bar), rect(40, 340, 285, 560));
    }
}
