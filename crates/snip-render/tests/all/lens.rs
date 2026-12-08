//! The lens while selecting: painted off-screen on the
//! software backend, its cells read from the frozen picture.

// Test helpers outside `#[test]` functions unwrap too.
#![allow(clippy::unwrap_used)]

use crate::common::rect;
use snip_geometry::{Bitmap, Point, Rect, Size};
use snip_render::{Backdrop, Backend, DIM_RGB, LensView, Renderer, lens};

/// The monitor, and the frozen picture covering it exactly.
const MONITOR: Rect = Rect {
    left: 1000,
    top: 600,
    right: 1300,
    bottom: 900,
};
/// The corner pixel the lens magnifies: red, the rest a pattern.
const AT: Point = Point { x: 1150, y: 720 };
const RED: [u8; 4] = [0, 0, 0xff, 0xff];

/// The picture's colour at `x`, `y` (virtual-desktop pixels).
fn colour(x: i32, y: i32) -> [u8; 4] {
    if (x, y) == (AT.x, AT.y) {
        return RED;
    }
    [
        ((x * 7) % 200 + 20) as u8,
        ((y * 5) % 200 + 20) as u8,
        0x60,
        0xff,
    ]
}

fn picture() -> Bitmap {
    let (w, h) = (MONITOR.width(), MONITOR.height());
    let mut b = Bitmap::new(Size { w, h });
    for y in 0..h as i32 {
        for x in 0..w as i32 {
            let i = ((y * w as i32 + x) * 4) as usize;
            b.bgra[i..i + 4].copy_from_slice(&colour(MONITOR.left + x, MONITOR.top + y));
        }
    }
    b
}

/// The lens at ×6 on `AT` at 100 %, over `selection`, painted on a grey monitor.
fn painted(selection: Option<Rect>) -> Bitmap {
    let r = Renderer::new(Backend::Software).unwrap();
    let mut t = r
        .offscreen(Size {
            w: MONITOR.width(),
            h: MONITOR.height(),
        })
        .unwrap();
    let image = r.image(&picture()).unwrap();
    let origin = Point {
        x: MONITOR.left,
        y: MONITOR.top,
    };
    let view = LensView {
        lens: lens(AT, Point { x: 150, y: 120 }, MONITOR, 100, 6.0),
        selection,
        dim: 0.5,
        opacity: 1.0,
    };
    let backdrop = Backdrop::new(0.0);
    let mut p = t.begin().unwrap();
    p.clear([0x80, 0x80, 0x80, 0xff]);
    p.translate(-MONITOR.left as f32, -MONITOR.top as f32, |p| {
        view.paint(p, Some((&image, origin)), true, &backdrop);
    });
    p.finish().unwrap();
    t.read_back().unwrap()
}

/// The painted pixel at `x`, `y` (virtual-desktop pixels).
fn at(b: &Bitmap, x: i32, y: i32) -> [u8; 4] {
    b.pixel((x - MONITOR.left) as u32, (y - MONITOR.top) as u32)
        .unwrap()
}

fn near(a: [u8; 4], b: [u8; 4]) -> bool {
    a.iter().zip(b).all(|(x, y)| x.abs_diff(y) <= 2)
}

fn dimmed(c: [u8; 4]) -> [u8; 4] {
    let a = 128.0 / 255.0;
    let k = 1.0 - a;
    let d = |v: u8, s: u8| (f32::from(v) * k + f32::from(s) * a).round() as u8;
    [
        d(c[0], DIM_RGB[2]),
        d(c[1], DIM_RGB[1]),
        d(c[2], DIM_RGB[0]),
        0xff,
    ]
}

#[test]
fn lens_magnifies_the_corner_in_place_with_the_selection_as_on_screen() {
    let l = lens(AT, AT, MONITOR, 100, 6.0);
    assert_eq!(l.frame, rect(1070, 640, 1230, 800));
    let bare = painted(None);
    // The corner's cell (1147..1153) lies over the corner itself: red inside, white just
    // inside its edge, black just outside it.
    for (x, y) in [(1149, 719), (1150, 720), (1151, 721)] {
        assert!(
            near(at(&bare, x, y), RED),
            "{x}, {y}: {:?}",
            at(&bare, x, y)
        );
    }
    assert_eq!(at(&bare, 1147, 720), [0xff; 4]);
    assert_eq!(at(&bare, 1146, 720), [0, 0, 0, 0xff]);
    // Its neighbours, 6 pixels each, nearest neighbour.
    assert!(near(at(&bare, 1156, 720), colour(1151, 720)));
    assert!(near(at(&bare, 1144, 712), colour(1149, 719)));
    // With no selection, nothing is dimmed.
    assert!(near(at(&bare, 1160, 700), colour(1152, 717)));

    // A rectangle whose last pixel in is the corner: inside as it is, outside dimmed as
    // on the screen, a white line just outside its right and bottom edges.
    let sel = rect(1100, 680, AT.x + 1, AT.y + 1);
    let shown = painted(Some(sel));
    assert!(near(at(&shown, 1144, 700), colour(1149, 717)));
    let outside = at(&shown, 1160, 700);
    assert!(
        near(outside, dimmed(colour(1152, 717))),
        "right of it: {outside:?}"
    );
    let below = at(&shown, 1144, 730);
    assert!(
        near(below, dimmed(colour(1149, 722))),
        "under it: {below:?}"
    );
    assert_eq!(at(&shown, 1153, 700), [0xff; 4], "the right edge");
    assert_eq!(at(&shown, 1130, 723), [0xff; 4], "the bottom edge");
    // The corner pixel's outline over it all.
    assert!(near(at(&shown, 1150, 720), RED));
}
