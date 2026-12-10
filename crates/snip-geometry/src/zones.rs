//! Zones in Rectangle mode: the window under the pointer, its child windows and its UI
//! Automation parts, nested by containment. A hover lights one zone of the chain under the
//! pointer, the smallest by default; the wheel steps one level larger or smaller.

use crate::rect::{Point, Rect};

/// Where a zone comes from. The order is the precedence when two zones have the same
/// rectangle: a window wins over a child window, a child window over a part.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ZoneKind {
    /// A top-level window's visible frame.
    Window,
    /// A child window (`EnumChildWindows`).
    Child,
    /// A UI Automation element of the window.
    Part,
}

/// One rectangle a click in Rectangle mode can take, in physical pixels on the virtual
/// screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Zone {
    /// The zone's bounds.
    pub rect: Rect,
    /// Where it comes from.
    pub kind: ZoneKind,
    /// How deep it sits: 0 for the top-level window. A [`ZoneTree`] sets it to the zone's
    /// nesting level by containment; sources fill in their own nesting as a hint.
    pub depth: u16,
    /// A part's UI Automation ControlType id (`UIA_ButtonControlTypeId` is 50000); 0 for a
    /// window or a child window. Only the type is kept, never the element's name or value.
    pub control: u16,
}

impl Zone {
    /// What the zone is, in plain English, for the breadcrumb the wheel shows: "Window",
    /// "Pane" for a child window (UI Automation's word for a window inside a window), the
    /// ControlType's name for a part ("Part" for one it does not know).
    pub fn name(&self) -> &'static str {
        match self.kind {
            ZoneKind::Window => "Window",
            ZoneKind::Child => "Pane",
            ZoneKind::Part => control_type_name(self.control),
        }
    }
}

/// UI Automation's ControlType ids from 50000 (`UIA_ButtonControlTypeId`) to 50040
/// (`UIA_AppBarControlTypeId`), in plain English.
const CONTROL_TYPES: [&str; 41] = [
    "Button",
    "Calendar",
    "Check box",
    "Combo box",
    "Edit",
    "Link",
    "Image",
    "List item",
    "List",
    "Menu",
    "Menu bar",
    "Menu item",
    "Progress bar",
    "Radio button",
    "Scroll bar",
    "Slider",
    "Spinner",
    "Status bar",
    "Tab bar",
    "Tab item",
    "Text",
    "Tool bar",
    "Tooltip",
    "Tree",
    "Tree item",
    "Part",
    "Group",
    "Thumb",
    "Data grid",
    "Data item",
    "Document",
    "Split button",
    "Window",
    "Pane",
    "Header",
    "Header item",
    "Table",
    "Title bar",
    "Separator",
    "Semantic zoom",
    "App bar",
];

/// The plain English name of UI Automation ControlType `id`; "Part" for one outside
/// [`CONTROL_TYPES`] (and for Custom).
fn control_type_name(id: u16) -> &'static str {
    id.checked_sub(50_000)
        .and_then(|i| CONTROL_TYPES.get(usize::from(i)))
        .copied()
        .unwrap_or("Part")
}

/// A node of the tree: the zone and its children, topmost last.
#[derive(Debug, Clone)]
struct Node {
    zone: Zone,
    /// Indexes into `ZoneTree::nodes`, in input order (later is on top).
    children: Vec<u32>,
}

/// The zones of one top-level window, nested by containment, for hit tests on every hover
/// frame. Build it off the UI thread: building is `O(n · siblings)`, a hit test only walks
/// one branch.
#[derive(Debug, Clone)]
pub struct ZoneTree {
    /// `nodes[0]` is the window.
    nodes: Vec<Node>,
}

impl ZoneTree {
    /// The tree of the window `window` and the zones `inner` (child windows and parts).
    ///
    /// Each zone is clipped to the window; empty ones are dropped. A zone's parent is the
    /// deepest zone that holds it whole (the topmost of equally deep ones); a zone with its
    /// parent's very rectangle adds nothing and is dropped. Among overlapping siblings, one
    /// later in `inner` is on top.
    pub fn new(window: Rect, inner: impl IntoIterator<Item = Zone>) -> ZoneTree {
        let mut nodes = vec![Node {
            zone: Zone {
                rect: window,
                kind: ZoneKind::Window,
                depth: 0,
                control: 0,
            },
            children: Vec::new(),
        }];
        if window.is_empty() {
            return ZoneTree { nodes };
        }
        let mut zones: Vec<(usize, Zone)> = inner
            .into_iter()
            .filter_map(|z| {
                let rect = z.rect.intersect(&window)?;
                Some(Zone { rect, ..z })
            })
            .enumerate()
            .collect();
        // Larger first, so every parent is placed before its children; a stable sort keeps
        // input order among equals, and the kind breaks ties of equal rectangles.
        zones.sort_by_key(|(i, z)| (std::cmp::Reverse(area(&z.rect)), z.kind, *i));
        // Input order of each placed node, to keep children in it.
        let mut order = vec![0usize];
        // Each grid cell lists the placed zones that cover part of it. A zone's parent
        // holds its top-left pixel, so only the zones of that pixel's cell are candidates:
        // the deepest that holds it whole, the topmost among equals, else the window.
        let grid = Grid::new(window);
        let mut cells: Vec<Vec<u32>> = vec![Vec::new(); GRID * GRID];
        for (i, zone) in zones {
            let r = &zone.rect;
            let parent = cells[grid.cell(r.left, r.top)]
                .iter()
                .copied()
                .filter(|&c| holds(&nodes[c as usize].zone.rect, r))
                .max_by_key(|&c| (nodes[c as usize].zone.depth, order[c as usize]))
                .map_or(0, |c| c as usize);
            if nodes[parent].zone.rect == *r {
                continue;
            }
            let Ok(id) = u32::try_from(nodes.len()) else {
                break;
            };
            let depth = nodes[parent].zone.depth.saturating_add(1);
            nodes.push(Node {
                zone: Zone { depth, ..zone },
                children: Vec::new(),
            });
            order.push(i);
            nodes[parent].children.push(id);
            let (c0, r0) = grid.col_row(r.left, r.top);
            let (c1, r1) = grid.col_row(r.right - 1, r.bottom - 1);
            for row in r0..=r1 {
                for cell in &mut cells[row * GRID + c0..=row * GRID + c1] {
                    cell.push(id);
                }
            }
        }
        for node in &mut nodes {
            node.children.sort_unstable_by_key(|&c| order[c as usize]);
        }
        ZoneTree { nodes }
    }

    /// The window's zone.
    pub fn window(&self) -> Zone {
        self.nodes[0].zone
    }

    /// How many zones the tree holds, the window included.
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    /// Every zone of the tree, the window first, in no particular order after it.
    pub fn zones(&self) -> impl Iterator<Item = Zone> + '_ {
        self.nodes.iter().map(|n| n.zone)
    }

    /// Always false: the window is always there.
    pub fn is_empty(&self) -> bool {
        false
    }

    /// The zones that hold `p`, from the window down to the smallest, into `out` (cleared
    /// first). Empty when `p` is outside the window. At each level the topmost child that
    /// holds `p` wins.
    pub fn chain_into(&self, p: Point, out: &mut Vec<Zone>) {
        out.clear();
        let mut at = 0usize;
        if !self.nodes[at].zone.rect.contains(p) {
            return;
        }
        loop {
            out.push(self.nodes[at].zone);
            let next = self.nodes[at]
                .children
                .iter()
                .rev()
                .find(|&&c| self.nodes[c as usize].zone.rect.contains(p));
            match next {
                Some(&c) => at = c as usize,
                None => return,
            }
        }
    }

    /// [`ZoneTree::chain_into`] into a new vector.
    pub fn chain(&self, p: Point) -> Vec<Zone> {
        let mut out = Vec::new();
        self.chain_into(p, &mut out);
        out
    }
}

/// Which zone of the chain under the pointer is picked: the smallest, unless the wheel
/// stepped to another one, which stays picked until the pointer leaves it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ZoneLevel {
    /// The zone the wheel stepped to; `None` picks the smallest.
    held: Option<Rect>,
}

impl ZoneLevel {
    /// The picked zone of `chain` (largest first, as [`ZoneTree::chain`] gives it), for the
    /// pointer's current position. A zone held by the wheel that is no longer in the chain
    /// (the pointer left it) lets go, and the smallest is picked again.
    pub fn pick(&mut self, chain: &[Zone]) -> Option<Zone> {
        if let Some(held) = self.held {
            if let Some(z) = chain.iter().find(|z| z.rect == held) {
                return Some(*z);
            }
            self.held = None;
        }
        chain.last().copied()
    }

    /// Steps one level per notch: `notches > 0` (wheel up) to larger zones, `< 0` to
    /// smaller ones, stopping at the window and at the smallest. Returns the new pick.
    pub fn wheel(&mut self, chain: &[Zone], notches: i32) -> Option<Zone> {
        let current = self.pick(chain)?;
        let last = chain.len() - 1;
        let at = chain
            .iter()
            .position(|z| z.rect == current.rect)
            .unwrap_or(last);
        let to = (at as i64 - i64::from(notches)).clamp(0, last as i64) as usize;
        self.held = (to != last).then_some(chain[to].rect);
        Some(chain[to])
    }

    /// Back to the smallest zone, as at the start of a session.
    pub fn reset(&mut self) {
        self.held = None;
    }
}

/// Cells per side of the grid that [`ZoneTree::new`] finds parents with.
const GRID: usize = 32;

/// The window cut into `GRID` × `GRID` cells.
struct Grid {
    left: i32,
    top: i32,
    cell_w: i32,
    cell_h: i32,
}

impl Grid {
    fn new(window: Rect) -> Grid {
        let side = |len: u32| {
            i32::try_from(len.div_ceil(GRID as u32))
                .unwrap_or(i32::MAX)
                .max(1)
        };
        Grid {
            left: window.left,
            top: window.top,
            cell_w: side(window.width()),
            cell_h: side(window.height()),
        }
    }

    /// Column and row of the cell holding pixel `(x, y)` of the window.
    fn col_row(&self, x: i32, y: i32) -> (usize, usize) {
        let at = |v: i32, start: i32, size: i32| {
            usize::try_from((i64::from(v) - i64::from(start)) / i64::from(size))
                .unwrap_or(0)
                .min(GRID - 1)
        };
        (at(x, self.left, self.cell_w), at(y, self.top, self.cell_h))
    }

    fn cell(&self, x: i32, y: i32) -> usize {
        let (col, row) = self.col_row(x, y);
        row * GRID + col
    }
}

fn area(r: &Rect) -> u64 {
    u64::from(r.width()) * u64::from(r.height())
}

/// `outer` holds all of `inner`.
fn holds(outer: &Rect, inner: &Rect) -> bool {
    outer.left <= inner.left
        && outer.top <= inner.top
        && outer.right >= inner.right
        && outer.bottom >= inner.bottom
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(left: i32, top: i32, right: i32, bottom: i32) -> Rect {
        Rect {
            left,
            top,
            right,
            bottom,
        }
    }

    fn zone(kind: ZoneKind, r: Rect) -> Zone {
        Zone {
            rect: r,
            kind,
            depth: 0,
            control: 0,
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

    /// A window with a child pane, a button inside it and a part inside the button, given
    /// smallest first to show input order does not decide nesting.
    fn sample() -> ZoneTree {
        ZoneTree::new(
            WINDOW,
            [
                zone(ZoneKind::Part, rect(110, 110, 150, 130)),
                zone(ZoneKind::Child, rect(100, 100, 300, 200)),
                zone(ZoneKind::Child, rect(50, 50, 600, 500)),
            ],
        )
    }

    #[test]
    fn zone_chain_runs_from_the_window_to_the_smallest_zone_under_the_point() {
        let tree = sample();
        assert_eq!(
            rects(&tree.chain(Point { x: 120, y: 120 })),
            vec![
                WINDOW,
                rect(50, 50, 600, 500),
                rect(100, 100, 300, 200),
                rect(110, 110, 150, 130)
            ]
        );
        let depths: Vec<u16> = tree
            .chain(Point { x: 120, y: 120 })
            .iter()
            .map(|z| z.depth)
            .collect();
        assert_eq!(depths, vec![0, 1, 2, 3]);
        assert_eq!(
            rects(&tree.chain(Point { x: 700, y: 700 })),
            vec![WINDOW],
            "outside every inner zone only the window"
        );
        assert!(tree.chain(Point { x: 1000, y: 10 }).is_empty(), "outside");
    }

    #[test]
    fn zone_tree_drops_empty_clips_to_the_window_and_collapses_equal_rects() {
        let tree = ZoneTree::new(
            WINDOW,
            [
                zone(ZoneKind::Child, rect(10, 10, 10, 50)),
                zone(ZoneKind::Part, rect(2000, 0, 2100, 50)),
                zone(ZoneKind::Child, WINDOW),
                zone(ZoneKind::Child, rect(900, 700, 1200, 900)),
                zone(ZoneKind::Child, rect(100, 100, 200, 200)),
                zone(ZoneKind::Part, rect(100, 100, 200, 200)),
            ],
        );
        assert_eq!(tree.len(), 3, "window, clipped child, one of the twins");
        assert_eq!(
            tree.chain(Point { x: 950, y: 750 })[1].rect,
            rect(900, 700, 1000, 800)
        );
        let twin = tree.chain(Point { x: 150, y: 150 });
        assert_eq!(twin.len(), 2);
        assert_eq!(twin[1].kind, ZoneKind::Child, "child window wins a tie");
        assert_eq!(tree.window().kind, ZoneKind::Window);
    }

    #[test]
    fn zone_overlapping_siblings_the_later_one_is_on_top() {
        let tree = ZoneTree::new(
            WINDOW,
            [
                zone(ZoneKind::Part, rect(0, 0, 300, 300)),
                zone(ZoneKind::Part, rect(200, 200, 400, 400)),
                // Held whole by both: goes under the topmost (the later) one.
                zone(ZoneKind::Part, rect(220, 220, 260, 260)),
            ],
        );
        let chain = tree.chain(Point { x: 250, y: 250 });
        assert_eq!(
            rects(&chain),
            vec![WINDOW, rect(200, 200, 400, 400), rect(220, 220, 260, 260)]
        );
        assert_eq!(
            rects(&tree.chain(Point { x: 100, y: 100 })),
            vec![WINDOW, rect(0, 0, 300, 300)]
        );
    }

    #[test]
    fn zone_level_picks_the_smallest_steps_with_the_wheel_and_stops_at_the_ends() {
        let tree = sample();
        let chain = tree.chain(Point { x: 120, y: 120 });
        let mut level = ZoneLevel::default();
        assert_eq!(level.pick(&chain), Some(chain[3]));
        assert_eq!(level.wheel(&chain, 1), Some(chain[2]));
        assert_eq!(level.wheel(&chain, 2), Some(chain[0]));
        assert_eq!(
            level.wheel(&chain, 1),
            Some(chain[0]),
            "stops at the window"
        );
        assert_eq!(level.pick(&chain), Some(chain[0]));
        assert_eq!(level.wheel(&chain, -1), Some(chain[1]));
        assert_eq!(
            level.wheel(&chain, -5),
            Some(chain[3]),
            "stops at the smallest"
        );
        assert_eq!(level.wheel(&[], 1), None);
        level.wheel(&chain, 1);
        level.reset();
        assert_eq!(level.pick(&chain), Some(chain[3]));
    }

    #[test]
    fn zone_level_holds_while_the_pointer_stays_inside_and_resets_when_it_leaves() {
        let tree = sample();
        let mut level = ZoneLevel::default();
        let at_part = tree.chain(Point { x: 120, y: 120 });
        // Up to the pane at (50, 50, 600, 500).
        level.wheel(&at_part, 2);
        let elsewhere_in_pane = tree.chain(Point { x: 400, y: 400 });
        assert_eq!(
            level.pick(&elsewhere_in_pane).map(|z| z.rect),
            Some(rect(50, 50, 600, 500))
        );
        // Back over the part: still the pane, it was never left.
        assert_eq!(
            level.pick(&at_part).map(|z| z.rect),
            Some(rect(50, 50, 600, 500))
        );
        // Out of the pane: the smallest again, and it stays so on the way back.
        let outside = tree.chain(Point { x: 700, y: 700 });
        assert_eq!(level.pick(&outside).map(|z| z.rect), Some(WINDOW));
        assert_eq!(level.pick(&at_part), Some(at_part[3]));
    }

    #[test]
    fn zone_tree_of_an_empty_window_holds_only_it() {
        let tree = ZoneTree::new(
            rect(5, 5, 5, 5),
            [zone(ZoneKind::Child, rect(0, 0, 10, 10))],
        );
        assert_eq!(tree.len(), 1);
        assert!(tree.chain(Point { x: 5, y: 5 }).is_empty());
    }
}
