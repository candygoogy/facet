use super::*;
use crate::fixtures::{point, rect};

mod layers;
mod levels;

fn zone(kind: ZoneKind, r: Rect) -> Zone {
    Zone {
        rect: r,
        kind,
        depth: 0,
        raw_depth: 0,
        control: 0,
    }
}

fn part(rect: Rect, control: u16) -> Zone {
    Zone {
        control,
        ..zone(ZoneKind::Part, rect)
    }
}

fn raw_part(rect: Rect, parent: Option<usize>, control: u16) -> RawPart {
    RawPart {
        rect,
        parent,
        control,
        skip: false,
    }
}

fn rects(chain: &[Zone]) -> Vec<Rect> {
    chain.iter().map(|z| z.rect).collect()
}

const WINDOW: Rect = Rect {
    left: 0,
    top: 0,
    right: 1000,
    bottom: 800,
};

const fn web_rect(left: i32, top: i32, right: i32, bottom: i32) -> Rect {
    Rect {
        left,
        top,
        right,
        bottom,
    }
}

const SCALES: [u32; 3] = [100, 150, 200];

/// A rectangle given in DIP, in physical pixels at `scale`.
fn sc(r: Rect, scale: u32) -> Rect {
    let f = |v: i32| v * scale as i32 / 100;
    web_rect(f(r.left), f(r.top), f(r.right), f(r.bottom))
}

/// The default lit at `p` in the parts of `doc`, laid out in DIPs and read at
/// `scale`, in physical pixels.
fn lit_at(doc: Rect, raw: &[RawPart], p: Point, scale: u32) -> Option<(Rect, u16)> {
    chain_at(doc, raw, p, scale).0
}

/// [`lit_at`] and the levels the wheel walks there.
fn chain_at(doc: Rect, raw: &[RawPart], p: Point, scale: u32) -> (Option<(Rect, u16)>, Vec<Rect>) {
    let raw: Vec<RawPart> = raw
        .iter()
        .map(|r| RawPart {
            rect: if r.rect.is_empty() {
                r.rect
            } else {
                sc(r.rect, scale)
            },
            ..*r
        })
        .collect();
    let doc = sc(doc, scale);
    let z = ZoneScale::new(scale);
    let tree = ZoneTree::at_scale(doc, clip_parts_to_ancestors(doc, &raw, z), z);
    let f = |v: i32| v * scale as i32 / 100;
    let mut chain = tree.chain(Point {
        x: f(p.x),
        y: f(p.y),
    });
    let lit = ZoneLevel::default()
        .build(&mut chain, z)
        .map(|z| (z.rect, z.control));
    (lit, rects(&chain))
}
