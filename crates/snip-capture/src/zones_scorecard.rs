//! An offline scorecard for zones: window layouts as raw UI Automation part lists, read
//! by the same functions the overlay uses (the page through its renderer and the whole
//! window at once), scored at chosen points. The structures follow public knowledge of
//! ARIA roles and native controls (articles, groups, links and buttons on an X-like
//! timeline; Explorer, Settings, Terminal, a plain article and an Electron-style app),
//! never copied content. Rectangles are in DIP relative to the window and run at 100 %
//! and 150 %.
//!
//! Scores, per layout, scale and reader: the right zone on first light, the right zone
//! reachable by wheel, the same pick from both readers, and the same pick at neighbouring
//! points of one post.

use std::fmt::Write as _;

use snip_geometry::{RawPart, ZoneLevel};

use super::*;
use crate::uia::parts_from_raw;

/// What a web Group is, as the reader can tell it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Group {
    /// Not a Group, or one in the control view (a landmark, `role=group`, a video).
    Control,
    /// A plain `div`: a Group outside the control view.
    Layout,
    /// `role=article`.
    Article,
}

struct N {
    control: u16,
    rect: [i32; 4],
    group: Group,
    kids: Vec<N>,
}

fn n(control: u16, rect: [i32; 4], kids: Vec<N>) -> N {
    N {
        control,
        rect,
        group: Group::Control,
        kids,
    }
}

fn leaf(control: u16, rect: [i32; 4]) -> N {
    n(control, rect, Vec::new())
}

/// A plain `div`.
fn g(rect: [i32; 4], kids: Vec<N>) -> N {
    N {
        group: Group::Layout,
        ..n(50_026, rect, kids)
    }
}

/// A Group in the control view.
fn grp(rect: [i32; 4], kids: Vec<N>) -> N {
    n(50_026, rect, kids)
}

fn art(rect: [i32; 4], kids: Vec<N>) -> N {
    N {
        group: Group::Article,
        ..n(50_026, rect, kids)
    }
}

const BUTTON: u16 = 50_000;
const COMBO: u16 = 50_003;
const EDIT: u16 = 50_004;
const LINK: u16 = 50_005;
const IMAGE: u16 = 50_006;
const LIST_ITEM: u16 = 50_007;
const LIST: u16 = 50_008;
const STATUS: u16 = 50_017;
const TABS: u16 = 50_018;
const TAB: u16 = 50_019;
const TEXT: u16 = 50_020;
const TOOLBAR: u16 = 50_021;
const TREE: u16 = 50_023;
const TREE_ITEM: u16 = 50_024;
const DOCUMENT: u16 = 50_030;
const PANE: u16 = 50_033;
const HEADER: u16 = 50_034;
const HEADER_ITEM: u16 = 50_035;
const TITLE_BAR: u16 = 50_037;

/// The control type the reader reports for `node`: the group view tells a post and a
/// layout wrapper from other Groups.
fn read_control(node: &N) -> u16 {
    match node.group {
        Group::Control => node.control,
        Group::Layout => snip_geometry::LAYOUT_GROUP,
        Group::Article => 50_026,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// A browser with its own controls above a page renderer.
    Browser,
    /// A Chromium window whose renderer fills it.
    Electron,
    Native,
}

struct Layout {
    name: &'static str,
    size: [i32; 2],
    kind: Kind,
    roots: Vec<N>,
    /// Child windows, bottommost first; for a browser the first is the renderer.
    children: Vec<[i32; 4]>,
    /// The point and the rectangle it should light first.
    checks: Vec<([i32; 2], [i32; 4])>,
    /// Points of one post that should all light the same zone.
    stable: Vec<Vec<[i32; 2]>>,
    /// The frozen picture's luma at a DIP point, where drawn content matters.
    picture: Option<fn([i32; 2]) -> u8>,
}

/// Window origin on the virtual screen, in pixels, off zero to catch offset slips.
const ORIGIN: [i32; 2] = [37, 23];

fn px(v: i32, scale: u32) -> i32 {
    (v * scale as i32).div_euclid(100)
}

fn to_rect(r: [i32; 4], scale: u32) -> Rect {
    Rect {
        left: ORIGIN[0] + px(r[0], scale),
        top: ORIGIN[1] + px(r[1], scale),
        right: ORIGIN[0] + px(r[2], scale),
        bottom: ORIGIN[1] + px(r[3], scale),
    }
}

fn to_point(p: [i32; 2], scale: u32) -> Point {
    Point {
        x: ORIGIN[0] + px(p[0], scale),
        y: ORIGIN[1] + px(p[1], scale),
    }
}

/// Pre-order raw parts of `nodes`; a part wholly outside `visible` is offscreen, which the
/// walk leaves out with its subtree.
fn flatten(nodes: &[N], scale: u32, visible: Rect, parent: Option<usize>, out: &mut Vec<RawPart>) {
    for node in nodes {
        let rect = to_rect(node.rect, scale);
        let skip = !rect.is_empty() && rect.intersect(&visible).is_none();
        let idx = out.len();
        out.push(RawPart {
            rect,
            parent,
            control: read_control(node),
            skip,
        });
        if !skip {
            flatten(&node.kids, scale, visible, Some(idx), out);
        }
    }
}

fn find_document(nodes: &[N]) -> Option<&N> {
    nodes.iter().find_map(|node| {
        if node.control == DOCUMENT {
            Some(node)
        } else {
            find_document(&node.kids)
        }
    })
}

fn window_of(layout: &Layout, scale: u32) -> Rect {
    to_rect([0, 0, layout.size[0], layout.size[1]], scale)
}

fn child_zones_of(layout: &Layout, scale: u32) -> Vec<Zone> {
    layout
        .children
        .iter()
        .map(|&r| Zone {
            rect: to_rect(r, scale),
            kind: ZoneKind::Child,
            depth: 1,
            raw_depth: 0,
            from: i32::MIN,
            control: 0,
        })
        .collect()
}

/// The raw parts of the whole window and of the page's renderer, as UI Automation gives
/// them.
struct Raw {
    whole: Vec<RawPart>,
    page: Vec<RawPart>,
}

fn raw_of(layout: &Layout, scale: u32) -> Raw {
    let window = window_of(layout, scale);
    let mut whole = Vec::new();
    flatten(&layout.roots, scale, window, None, &mut whole);
    let mut page = Vec::new();
    if layout.kind == Kind::Browser
        && let Some(document) = find_document(&layout.roots)
    {
        let area = to_rect(layout.children[0], scale);
        flatten(std::slice::from_ref(document), scale, area, None, &mut page);
    }
    Raw { whole, page }
}

/// The whole window at once, as the parts worker reads a window without a page, with the
/// picture pass when the worker would offer one.
fn window_tree(layout: &Layout, raw: &Raw, scale: u32) -> ZoneTree {
    let tree = native_tree(layout, raw, scale);
    let Some(luma) = layout.picture else {
        return tree;
    };
    // The one pixel pass, when the worker would offer it.
    let Some(native) = PanelNative::from_tree(&tree) else {
        return tree;
    };
    let window = window_of(layout, scale);
    let size = window.size();
    let grid = Arc::new(LumaGrid {
        size,
        luma: (0..size.h as i32)
            .flat_map(|y| (0..size.w as i32).map(move |x| (x, y)))
            .map(|(x, y)| luma([x * 100 / scale as i32, y * 100 / scale as i32]))
            .collect(),
    });
    let job = PanelJob {
        grid,
        bounds: window,
        above: Vec::new(),
        native,
        cards: Vec::new(),
    };
    match job.detect(window, scale) {
        Outcome::Panels(tree, _, _) => tree,
        _ => tree,
    }
}

/// Whether the worker would offer the one pixel pass on the window's own tree: for a
/// sparse window, or for separate native targets beside drawn content.
fn picture_pass(layout: &Layout, raw: &Raw, scale: u32) -> &'static str {
    match PanelNative::from_tree(&native_tree(layout, raw, scale)) {
        None => "-",
        Some(native) if native.original.is_some() => "targets",
        Some(_) => "sparse",
    }
}

/// The whole window's UI Automation tree, without any picture pass.
fn native_tree(layout: &Layout, raw: &Raw, scale: u32) -> ZoneTree {
    let window = window_of(layout, scale);
    let raw = &raw.whole;
    let kind = match layout.kind {
        Kind::Browser | Kind::Electron => WindowKind::Chromium,
        Kind::Native => WindowKind::Other,
    };
    let mut zones = child_zones_of(layout, scale);
    let start = Instant::now();
    let snap = snapshot_window_parts(
        kind,
        window,
        window,
        scale,
        &mut zones,
        &[],
        start,
        start + crate::uia::DEADLINE,
        || false,
        |_, area, children, view, _| {
            let mut raw = raw.clone();
            let groups = !matches!(view, View::Controls);
            let parts = parts_from_raw(&mut raw, area, children, scale, groups);
            (
                Ok(Snapshot {
                    parts,
                    truncated: false,
                }),
                start,
            )
        },
    );
    match snap {
        WindowSnapshot::Done { tree, .. } => tree,
        _ => panic!("{}: no window tree", layout.name),
    }
}

/// The page through its renderer, then the browser's controls joined around it, as a
/// prefetch and the browser stage read it.
fn page_tree_of(layout: &Layout, raw: &Raw, scale: u32) -> Option<ZoneTree> {
    if raw.page.is_empty() {
        return None;
    }
    let window = window_of(layout, scale);
    let area = to_rect(layout.children[0], scale);
    let zones = child_zones_of(layout, scale);
    let parts = parts_from_raw(&mut raw.page.clone(), area, &zones, scale, true);
    let (tree, inputs) = page_tree(window, area, window, zones, parts, scale.into()).ok()?;
    let controls = parts_from_raw(&mut raw.whole.clone(), window, inputs.native(), scale, true);
    Some(inputs.with_controls(window, controls).unwrap_or(tree))
}

/// The default pick at `p` and every level the wheel can reach.
fn pick_at(tree: &ZoneTree, p: Point, scale: u32) -> (Option<Rect>, Vec<Rect>) {
    let mut chain = tree.chain(p);
    let pick = ZoneLevel::default().build(&mut chain, ZoneScale::new(scale));
    (pick.map(|z| z.rect), chain.iter().map(|z| z.rect).collect())
}

#[derive(Default, Clone, Copy)]
struct Score {
    first: (usize, usize),
    wheel: (usize, usize),
    readers: (usize, usize),
    stable: (usize, usize),
}

fn add(a: &mut (usize, usize), ok: bool) {
    a.0 += usize::from(ok);
    a.1 += 1;
}

fn score(layout: &Layout, scale: u32, misses: &mut String) -> Vec<(&'static str, Score)> {
    let raw = raw_of(layout, scale);
    let page = page_tree_of(layout, &raw, scale);
    let whole = window_tree(layout, &raw, scale);
    let mut readers: Vec<(&'static str, &ZoneTree)> = Vec::new();
    if let Some(page) = &page {
        readers.push(("page", page));
    }
    readers.push(("window", &whole));
    let mut out = Vec::new();
    for &(name, tree) in &readers {
        let mut s = Score::default();
        for &(at, want) in &layout.checks {
            let p = to_point(at, scale);
            let want = to_rect(want, scale);
            let (got, levels) = pick_at(tree, p, scale);
            add(&mut s.first, got == Some(want));
            add(&mut s.wheel, levels.contains(&want));
            if got != Some(want) {
                let _ = writeln!(
                    misses,
                    "  {} {}% {name} at {at:?}: want {want:?} got {got:?}",
                    layout.name, scale
                );
            }
            if let Some(page) = &page {
                add(
                    &mut s.readers,
                    pick_at(page, p, scale).0 == pick_at(&whole, p, scale).0,
                );
            }
        }
        for group in &layout.stable {
            let picks: Vec<_> = group
                .iter()
                .map(|&at| pick_at(tree, to_point(at, scale), scale).0)
                .collect();
            add(&mut s.stable, picks.windows(2).all(|w| w[0] == w[1]));
        }
        out.push((name, s));
    }
    out
}

// --- Layouts ----------------------------------------------------------------------------

/// Edge's own controls above a page `document` that starts at y = 80.
fn edge(document: N) -> Vec<N> {
    vec![n(
        PANE,
        [0, 0, 1600, 1000],
        vec![n(
            PANE,
            [0, 0, 1600, 1000],
            vec![
                n(
                    TABS,
                    [0, 0, 1460, 40],
                    vec![
                        n(TAB, [8, 4, 248, 40], vec![leaf(TEXT, [40, 12, 200, 30])]),
                        leaf(TAB, [248, 4, 488, 40]),
                        leaf(BUTTON, [492, 6, 524, 38]),
                    ],
                ),
                leaf(BUTTON, [1460, 0, 1506, 40]),
                leaf(BUTTON, [1506, 0, 1553, 40]),
                leaf(BUTTON, [1553, 0, 1600, 40]),
                n(
                    TOOLBAR,
                    [0, 40, 1600, 80],
                    vec![
                        leaf(BUTTON, [8, 44, 40, 76]),
                        leaf(BUTTON, [44, 44, 76, 76]),
                        leaf(BUTTON, [80, 44, 112, 76]),
                        grp([120, 44, 1350, 76], vec![leaf(EDIT, [150, 46, 1300, 74])]),
                        leaf(BUTTON, [1360, 44, 1392, 76]),
                        leaf(BUTTON, [1560, 44, 1592, 76]),
                    ],
                ),
                n(PANE, [0, 80, 1600, 1000], vec![document]),
            ],
        )],
    )]
}

const RENDERER: [i32; 4] = [0, 80, 1600, 1000];

/// What a post holds below its text.
#[derive(Clone, Copy)]
enum Media {
    None,
    Photo,
    Quote,
    Video,
    /// A promoted post's link card.
    Card,
}

impl Media {
    fn height(self) -> i32 {
        match self {
            Media::None => 0,
            Media::Photo | Media::Video => 290,
            Media::Quote => 130,
            Media::Card => 340,
        }
    }
}

/// The rectangles of one X-like post, in DIP.
struct Post {
    top: i32,
    bottom: i32,
    text: [i32; 4],
    media: [i32; 4],
    actions: i32,
}

const COL: [i32; 2] = [444, 1043];
const CONTENT: [i32; 2] = [512, 1027];

fn post_geometry(top: i32, lines: i32, media: Media) -> Post {
    let text_top = top + 32;
    let text_bottom = text_top + lines * 20;
    let media_top = text_bottom + 12;
    let media_bottom = media_top + media.height();
    let actions = if media.height() > 0 {
        media_bottom + 12
    } else {
        text_bottom + 12
    };
    Post {
        top,
        bottom: actions + 32 + 12,
        text: [CONTENT[0], text_top, CONTENT[1], text_bottom],
        media: [CONTENT[0], media_top, CONTENT[1], media_bottom],
        actions,
    }
}

/// A timeline cell: wrappers, the article, the avatar and content columns, a header row of
/// links, the text, the media and the action bar (`role=group`, buttons and a views link).
fn post(top: i32, lines: i32, media: Media) -> (N, Post) {
    let p = post_geometry(top, lines, media);
    let (l, r) = (COL[0], COL[1]);
    let (cl, cr) = (CONTENT[0], CONTENT[1]);
    let b = p.bottom;
    let mut header = vec![
        n(
            LINK,
            [cl, top + 12, cl + 100, top + 32],
            vec![leaf(TEXT, [cl, top + 12, cl + 96, top + 32])],
        ),
        n(
            LINK,
            [cl + 106, top + 12, cl + 188, top + 32],
            vec![leaf(TEXT, [cl + 106, top + 12, cl + 186, top + 32])],
        ),
        leaf(LINK, [cl + 200, top + 12, cl + 240, top + 32]),
        leaf(BUTTON, [cr - 67, top + 8, cr - 37, top + 36]),
        leaf(BUTTON, [cr - 34, top + 8, cr, top + 36]),
    ];
    if matches!(media, Media::Card) {
        header.push(leaf(TEXT, [cr - 100, top + 12, cr - 76, top + 32]));
    }
    let text = g(
        p.text,
        (0..lines)
            .map(|i| {
                leaf(
                    TEXT,
                    [cl, p.text[1] + 20 * i, cr - 20, p.text[1] + 20 * i + 20],
                )
            })
            .collect(),
    );
    let [_, mt, _, mb] = p.media;
    let media_node = match media {
        Media::None => None,
        Media::Photo => Some(g(
            p.media,
            vec![n(
                LINK,
                p.media,
                vec![g(p.media, vec![leaf(IMAGE, p.media)])],
            )],
        )),
        Media::Quote => Some(n(
            LINK,
            p.media,
            vec![g(
                [cl + 1, mt + 1, cr - 1, mb - 1],
                vec![
                    g(
                        [cl + 13, mt + 13, cr - 13, mt + 33],
                        vec![
                            leaf(IMAGE, [cl + 13, mt + 13, cl + 33, mt + 33]),
                            leaf(TEXT, [cl + 37, mt + 13, cl + 200, mt + 33]),
                        ],
                    ),
                    g(
                        [cl + 13, mt + 37, cr - 13, mt + 97],
                        (0..3)
                            .map(|i| {
                                leaf(TEXT, [cl + 13, mt + 37 + 20 * i, cr - 30, mt + 57 + 20 * i])
                            })
                            .collect(),
                    ),
                ],
            )],
        )),
        Media::Video => Some(g(
            p.media,
            vec![g(
                p.media,
                vec![
                    grp(p.media, Vec::new()),
                    leaf(BUTTON, [739, mt + 115, 799, mt + 175]),
                ],
            )],
        )),
        Media::Card => Some(g(
            p.media,
            vec![n(
                LINK,
                p.media,
                vec![
                    g(
                        [cl, mt, cr, mt + 270],
                        vec![leaf(IMAGE, [cl, mt, cr, mt + 270])],
                    ),
                    g(
                        [cl, mt + 270, cr, mb],
                        vec![leaf(TEXT, [cl + 12, mt + 280, cr - 12, mt + 300])],
                    ),
                ],
            )],
        )),
    };
    let a = p.actions;
    let actions = grp(
        [cl, a, cr, a + 32],
        vec![
            leaf(BUTTON, [cl, a, cl + 60, a + 32]),
            leaf(BUTTON, [cl + 128, a, cl + 188, a + 32]),
            leaf(BUTTON, [cl + 256, a, cl + 316, a + 32]),
            leaf(LINK, [cl + 384, a, cl + 444, a + 32]),
            leaf(BUTTON, [cr - 67, a, cr - 35, a + 32]),
            leaf(BUTTON, [cr - 32, a, cr, a + 32]),
        ],
    );
    let mut content = vec![g([cl, top + 12, cr, top + 32], header), text];
    content.extend(media_node);
    content.push(actions);
    let node = g(
        [l, top, r, b],
        vec![g(
            [l, top, r, b],
            vec![art(
                [l, top, r, b - 1],
                vec![g(
                    [l, top, r, b - 1],
                    vec![g(
                        [460, top, 1027, b - 1],
                        vec![
                            g([460, top, 1027, top + 12], Vec::new()),
                            g(
                                [460, top + 12, 1027, b - 12],
                                vec![
                                    g(
                                        [460, top + 12, 500, b - 12],
                                        vec![n(
                                            LINK,
                                            [460, top + 12, 500, top + 52],
                                            vec![leaf(IMAGE, [460, top + 12, 500, top + 52])],
                                        )],
                                    ),
                                    g([cl, top + 12, cr, b - 12], content),
                                ],
                            ),
                        ],
                    )],
                )],
            )],
        )],
    );
    (node, p)
}

/// The left navigation, the timeline column (`posts` inside a scrolled region under a
/// sticky header of tabs, after `above` in the column) and the side column.
fn x_document(above: Vec<N>, region_top: i32, posts: Vec<N>) -> N {
    let nav_links: Vec<N> = (0..8)
        .map(|i| {
            let y = 84 + 52 * i;
            n(
                LINK,
                [180, y, 431, y + 52],
                vec![g(
                    [180, y + 4, 330, y + 48],
                    vec![
                        leaf(IMAGE, [192, y + 13, 218, y + 39]),
                        leaf(TEXT, [230, y + 14, 320, y + 38]),
                    ],
                )],
            )
        })
        .collect();
    let banner = grp(
        [168, 80, 443, 1000],
        vec![
            grp([180, 80, 431, 500], nav_links),
            leaf(LINK, [180, 520, 413, 572]),
            leaf(BUTTON, [180, 930, 431, 994]),
        ],
    );
    let header = g(
        [444, 80, 1043, 133],
        vec![n(
            TABS,
            [444, 80, 1043, 133],
            vec![
                n(
                    TAB,
                    [444, 80, 743, 133],
                    vec![leaf(TEXT, [560, 96, 630, 118])],
                ),
                n(
                    TAB,
                    [743, 80, 1043, 133],
                    vec![leaf(TEXT, [855, 96, 930, 118])],
                ),
            ],
        )],
    );
    let mut column = vec![header];
    column.extend(above);
    column.push(grp(
        [444, region_top, 1043, region_top + 25_000],
        vec![g([444, region_top, 1043, region_top + 25_000], posts)],
    ));
    let trends: Vec<N> = (0..5)
        .map(|i| {
            let y = 350 + 80 * i;
            n(
                LINK,
                [1074, y, 1424, y + 80],
                vec![
                    g(
                        [1090, y + 12, 1370, y + 68],
                        vec![
                            leaf(TEXT, [1090, y + 12, 1300, y + 30]),
                            leaf(TEXT, [1090, y + 32, 1300, y + 50]),
                        ],
                    ),
                    leaf(BUTTON, [1380, y + 8, 1414, y + 42]),
                ],
            )
        })
        .collect();
    let side = g(
        [1074, 80, 1424, 1000],
        vec![
            grp(
                [1074, 80, 1424, 133],
                vec![leaf(COMBO, [1090, 86, 1408, 128])],
            ),
            grp(
                [1074, 150, 1424, 280],
                vec![
                    leaf(TEXT, [1090, 166, 1300, 190]),
                    leaf(LINK, [1090, 240, 1190, 276]),
                ],
            ),
            grp(
                [1074, 296, 1424, 800],
                vec![g([1074, 296, 1424, 800], {
                    let mut v = vec![leaf(TEXT, [1090, 310, 1300, 336])];
                    v.extend(trends);
                    v
                })],
            ),
            grp(
                [1074, 820, 1424, 880],
                (0..4)
                    .map(|i| leaf(LINK, [1074 + 80 * i, 830, 1124 + 80 * i, 848]))
                    .collect(),
            ),
        ],
    );
    let main = grp(
        [443, 80, 1433, 1000],
        vec![g(
            [443, 80, 1433, 1000],
            vec![
                grp(
                    [443, 80, 1044, 1000],
                    vec![g([444, 80, 1043, 1000], column)],
                ),
                side,
            ],
        )],
    );
    let drawer = g(
        [1074, 947, 1424, 1000],
        vec![
            leaf(TEXT, [1090, 960, 1200, 984]),
            leaf(BUTTON, [1340, 955, 1374, 989]),
            leaf(BUTTON, [1380, 955, 1414, 989]),
        ],
    );
    n(DOCUMENT, RENDERER, vec![banner, main, drawer])
}

fn rect_of(p: &Post) -> [i32; 4] {
    [COL[0], p.top, COL[1], p.bottom]
}

/// Clip a DIP rectangle to the visible page below the sticky header.
fn under_header(r: [i32; 4]) -> [i32; 4] {
    [r[0], r[1].max(133), r[2], r[3].min(1000)]
}

/// A scrolled X timeline: a post cut by the sticky header, one with a photo, one with a
/// quote, a promoted post cut by the bottom of the window.
fn x_scrolled() -> Layout {
    let (a, pa) = post(-20, 6, Media::None);
    let (b, pb) = post(pa.bottom, 1, Media::Photo);
    let (c, pc) = post(pb.bottom, 2, Media::Quote);
    let (d, pd) = post(pc.bottom, 1, Media::Card);
    let (e, _) = post(pd.bottom, 3, Media::Video);
    let (z, _) = post(-1200, 3, Media::None);
    // A wrapper with no bounds around one post, as Chromium can expose.
    let b = g([0; 4], vec![b]);
    let document = x_document(Vec::new(), -2300, vec![z, a, b, c, d, e]);
    let ra = under_header(rect_of(&pa));
    let rb = rect_of(&pb);
    let rc = rect_of(&pc);
    let rd = under_header(rect_of(&pd));
    let checks = vec![
        // The sticky header's tabs over a post scrolled under them.
        ([600, 110], [444, 80, 743, 133]),
        ([900, 110], [743, 80, 1043, 133]),
        // A post cut by the header: its visible part, or its button.
        ([612, pa.bottom - 6], ra),
        ([480, 150], ra),
        (
            [530, pa.actions + 16],
            [512, pa.actions, 572, pa.actions + 32],
        ),
        // Photo post.
        ([800, pb.text[1] + 10], rb),
        ([480, 400], rb),
        ([450, 400], rb),
        ([1041, 400], rb),
        ([612, pb.bottom - 4], rb),
        ([700, 400], pb.media),
        ([550, pb.top + 22], [512, pb.top + 12, 612, pb.top + 32]),
        (
            [530, pb.actions + 16],
            [512, pb.actions, 572, pb.actions + 32],
        ),
        // Quote post.
        ([800, pc.text[1] + 20], rc),
        ([480, pc.top + 100], rc),
        ([700, pc.media[1] + 70], pc.media),
        ([600, pc.media[1] + 20], pc.media),
        (
            [798, pc.actions + 16],
            [768, pc.actions, 828, pc.actions + 32],
        ),
        (
            [926, pc.actions + 16],
            [896, pc.actions, 956, pc.actions + 32],
        ),
        // Promoted post cut by the window.
        ([800, pd.text[1] + 10], rd),
        ([480, 950], rd),
        ([700, 980], under_header(pd.media)),
        // The rest of the page.
        ([300, 110], [180, 84, 431, 136]),
        ([300, 800], [168, 80, 443, 1000]),
        ([1200, 106], [1090, 86, 1408, 128]),
        ([1200, 390], [1074, 350, 1424, 430]),
        ([1397, 375], [1380, 358, 1414, 392]),
        ([1200, 975], [1074, 947, 1424, 1000]),
    ];
    let stable = vec![
        vec![[612, pa.bottom - 6], [480, 150], [1041, 160]],
        vec![
            [800, pb.text[1] + 10],
            [480, 400],
            [450, 400],
            [1041, 400],
            [612, pb.bottom - 4],
        ],
        vec![
            [800, pc.text[1] + 20],
            [480, pc.top + 100],
            [1041, pc.top + 100],
            [612, pc.bottom - 4],
        ],
        vec![[800, pd.text[1] + 10], [480, 950], [1041, 950]],
    ];
    Layout {
        name: "x-scrolled",
        size: [1600, 1000],
        kind: Kind::Browser,
        roots: edge(document),
        children: vec![RENDERER],
        checks,
        stable,
        picture: None,
    }
}

/// The top of an X timeline: the compose box, a one-line post, a video post, a longer text
/// post and a promoted post cut by the window.
fn x_top() -> Layout {
    let compose = g(
        [444, 133, 1043, 260],
        vec![
            leaf(EDIT, [512, 150, 1027, 200]),
            leaf(BUTTON, [950, 215, 1027, 251]),
        ],
    );
    let (e, pe) = post(260, 1, Media::None);
    let (f, pf) = post(pe.bottom, 1, Media::Video);
    let (gp, pg) = post(pf.bottom, 4, Media::None);
    let (h, ph) = post(pg.bottom, 1, Media::Card);
    let document = x_document(vec![compose], 260, vec![e, f, gp, h]);
    let re = rect_of(&pe);
    let rf = rect_of(&pf);
    let rg = rect_of(&pg);
    let rh = under_header(rect_of(&ph));
    let checks = vec![
        ([700, 170], [512, 150, 1027, 200]),
        ([980, 230], [950, 215, 1027, 251]),
        ([800, pe.text[1] + 10], re),
        // Below the avatar, beyond the 12 DIP gap bridge that still reaches the avatar.
        ([480, pe.top + 70], re),
        // The avatar: a 40 x 40 link holding an image of its size.
        ([480, pe.top + 32], [460, pe.top + 12, 500, pe.top + 52]),
        ([800, pf.text[1] + 10], rf),
        ([600, pf.media[1] + 60], pf.media),
        (
            [769, pf.media[1] + 145],
            [739, pf.media[1] + 115, 799, pf.media[1] + 175],
        ),
        ([480, pf.top + 200], rf),
        ([700, pg.text[1] + 30], rg),
        ([480, pg.top + 70], rg),
        ([800, (ph.top + 1000) / 2], rh),
    ];
    let stable = vec![
        vec![
            [800, pe.text[1] + 10],
            [480, pe.top + 70],
            [1041, pe.top + 60],
        ],
        vec![
            [800, pf.text[1] + 10],
            [480, pf.top + 200],
            [1041, pf.top + 200],
        ],
        vec![
            [700, pg.text[1] + 30],
            [480, pg.top + 70],
            [1041, pg.top + 60],
            [612, pg.bottom - 4],
        ],
    ];
    Layout {
        name: "x-top",
        size: [1600, 1000],
        kind: Kind::Browser,
        roots: edge(document),
        children: vec![RENDERER],
        checks,
        stable,
        picture: None,
    }
}

/// A plain article page: a site header, an article taller than the window with
/// paragraphs, a figure and a callout box.
fn article_page() -> Layout {
    let para = |t: i32, b: i32| {
        grp(
            [400, t, 1200, b],
            (0..(b - t) / 20)
                .map(|i| leaf(TEXT, [400, t + 20 * i, 1180, t + 20 * i + 20]))
                .collect(),
        )
    };
    let document = n(
        DOCUMENT,
        RENDERER,
        vec![
            grp(
                [0, 80, 1600, 150],
                vec![
                    leaf(LINK, [40, 95, 200, 135]),
                    leaf(LINK, [900, 100, 1000, 130]),
                    leaf(LINK, [1020, 100, 1120, 130]),
                ],
            ),
            grp(
                [300, 150, 1300, 2600],
                vec![art(
                    [400, 150, 1200, 2600],
                    vec![
                        leaf(TEXT, [400, 180, 1200, 240]),
                        para(260, 360),
                        grp(
                            [400, 380, 1200, 780],
                            vec![
                                leaf(IMAGE, [400, 380, 1200, 740]),
                                leaf(TEXT, [400, 750, 900, 770]),
                            ],
                        ),
                        g(
                            [400, 800, 1200, 900],
                            vec![leaf(TEXT, [420, 820, 1180, 880])],
                        ),
                        para(920, 1060),
                    ],
                )],
            ),
        ],
    );
    let checks = vec![
        ([700, 300], [400, 260, 1200, 360]),
        ([700, 500], [400, 380, 1200, 740]),
        ([700, 850], [400, 800, 1200, 900]),
        ([100, 115], [40, 95, 200, 135]),
        ([700, 970], [400, 920, 1200, 1000]),
    ];
    Layout {
        name: "article",
        size: [1600, 1000],
        kind: Kind::Browser,
        roots: edge(document),
        children: vec![RENDERER],
        checks,
        stable: Vec::new(),
        picture: None,
    }
}

/// An Electron-style app: a drawn title bar, a sidebar tree, a channel header, a message
/// list and a composer, all in one renderer that fills the window.
fn electron() -> Layout {
    let items: Vec<N> = (0..8)
        .map(|i| leaf(TREE_ITEM, [8, 60 + 30 * i, 232, 88 + 30 * i]))
        .collect();
    let messages: Vec<N> = (0..7)
        .map(|i| {
            let y = 100 + 80 * i;
            n(
                LIST_ITEM,
                [240, y, 1200, y + 76],
                vec![g(
                    [300, y + 8, 1180, y + 68],
                    vec![
                        leaf(LINK, [300, y + 8, 400, y + 28]),
                        leaf(TEXT, [300, y + 32, 1100, y + 52]),
                    ],
                )],
            )
        })
        .collect();
    let document = n(
        DOCUMENT,
        [0, 0, 1200, 800],
        vec![
            g(
                [0, 0, 1200, 36],
                vec![
                    leaf(BUTTON, [1062, 0, 1108, 36]),
                    leaf(BUTTON, [1108, 0, 1154, 36]),
                    leaf(BUTTON, [1154, 0, 1200, 36]),
                ],
            ),
            grp([0, 36, 240, 800], vec![n(TREE, [0, 50, 240, 800], items)]),
            g(
                [240, 36, 1200, 90],
                vec![
                    leaf(TEXT, [260, 50, 400, 76]),
                    leaf(BUTTON, [1100, 46, 1134, 80]),
                ],
            ),
            n(LIST, [240, 90, 1200, 700], messages),
            g(
                [240, 700, 1200, 800],
                vec![leaf(EDIT, [260, 712, 1180, 788])],
            ),
        ],
    );
    Layout {
        name: "electron",
        size: [1200, 800],
        kind: Kind::Electron,
        roots: vec![n(PANE, [0, 0, 1200, 800], vec![document])],
        children: vec![[0, 0, 1200, 800]],
        checks: vec![
            ([700, 150], [240, 100, 1200, 176]),
            ([100, 74], [8, 60, 232, 88]),
            ([700, 750], [260, 712, 1180, 788]),
            ([700, 60], [240, 36, 1200, 90]),
            ([1120, 63], [1100, 46, 1134, 80]),
        ],
        stable: Vec::new(),
        picture: None,
    }
}

/// File Explorer: tabs in the title bar, the command bar, the address row, the navigation
/// tree, the details list with its header, and the status bar.
fn explorer() -> Layout {
    let rows: Vec<N> = (0..20)
        .map(|i| {
            let y = 176 + 28 * i;
            n(
                LIST_ITEM,
                [264, y, 1200, y + 28],
                vec![
                    leaf(EDIT, [300, y + 2, 600, y + 26]),
                    leaf(TEXT, [620, y + 4, 800, y + 24]),
                ],
            )
        })
        .collect();
    let tree: Vec<N> = (0..18)
        .map(|i| leaf(TREE_ITEM, [0, 150 + 32 * i, 260, 182 + 32 * i]))
        .collect();
    Layout {
        name: "explorer",
        size: [1200, 800],
        kind: Kind::Native,
        roots: vec![
            n(
                TITLE_BAR,
                [0, 0, 1200, 48],
                vec![
                    n(TABS, [0, 4, 700, 48], vec![leaf(TAB, [8, 8, 248, 48])]),
                    leaf(BUTTON, [1062, 0, 1200, 48]),
                ],
            ),
            n(
                TOOLBAR,
                [0, 48, 1200, 96],
                vec![
                    leaf(BUTTON, [12, 52, 100, 92]),
                    leaf(BUTTON, [110, 52, 150, 92]),
                    leaf(BUTTON, [160, 52, 200, 92]),
                ],
            ),
            n(
                PANE,
                [0, 96, 1200, 144],
                vec![
                    leaf(EDIT, [200, 100, 900, 140]),
                    leaf(EDIT, [910, 100, 1190, 140]),
                ],
            ),
            n(TREE, [0, 144, 260, 770], tree),
            n(LIST, [264, 144, 1200, 770], {
                let mut v = vec![n(
                    HEADER,
                    [264, 144, 1200, 176],
                    vec![
                        leaf(HEADER_ITEM, [264, 144, 600, 176]),
                        leaf(HEADER_ITEM, [600, 144, 800, 176]),
                    ],
                )];
                v.extend(rows);
                v
            }),
            n(
                STATUS,
                [0, 770, 1200, 800],
                vec![leaf(TEXT, [10, 774, 200, 796])],
            ),
        ],
        children: vec![[0, 144, 260, 770], [264, 144, 1200, 770]],
        checks: vec![
            ([700, 190], [264, 176, 1200, 204]),
            ([100, 166], [0, 150, 260, 182]),
            ([56, 72], [12, 52, 100, 92]),
            ([500, 120], [200, 100, 900, 140]),
            ([700, 760], [264, 144, 1200, 770]),
        ],
        stable: Vec::new(),
        picture: None,
    }
}

/// Settings: the title bar, the navigation list with its search box, and setting cards
/// with a toggle each.
fn settings() -> Layout {
    let nav: Vec<N> = (0..10)
        .map(|i| leaf(LIST_ITEM, [8, 100 + 40 * i, 292, 136 + 40 * i]))
        .collect();
    let cards: Vec<N> = (0..8)
        .map(|i| {
            let y = 100 + 70 * i;
            grp(
                [320, y, 1080, y + 64],
                vec![
                    leaf(TEXT, [340, y + 12, 700, y + 32]),
                    leaf(BUTTON, [1000, y + 16, 1060, y + 48]),
                ],
            )
        })
        .collect();
    Layout {
        name: "settings",
        size: [1100, 750],
        kind: Kind::Native,
        roots: vec![
            n(
                TITLE_BAR,
                [0, 0, 1100, 40],
                vec![leaf(BUTTON, [962, 0, 1100, 40])],
            ),
            leaf(EDIT, [16, 48, 284, 84]),
            n(LIST, [0, 90, 300, 750], nav),
            n(PANE, [300, 40, 1100, 750], {
                let mut v = vec![leaf(TEXT, [320, 50, 600, 90])];
                v.extend(cards);
                v
            }),
        ],
        children: Vec::new(),
        checks: vec![
            ([600, 130], [320, 100, 1080, 164]),
            ([1030, 132], [1000, 116, 1060, 148]),
            ([150, 118], [8, 100, 292, 136]),
            ([150, 66], [16, 48, 284, 84]),
        ],
        stable: Vec::new(),
        picture: None,
    }
}

/// Windows Terminal: tabs in the title row and the terminal surface.
fn terminal() -> Layout {
    Layout {
        name: "terminal",
        size: [1000, 700],
        kind: Kind::Native,
        roots: vec![n(
            PANE,
            [0, 0, 1000, 700],
            vec![
                n(
                    TABS,
                    [0, 0, 860, 40],
                    vec![leaf(TAB, [0, 4, 200, 40]), leaf(BUTTON, [204, 6, 236, 38])],
                ),
                leaf(BUTTON, [860, 0, 1000, 40]),
                n(
                    PANE,
                    [0, 40, 1000, 700],
                    vec![leaf(TEXT, [0, 40, 1000, 700])],
                ),
            ],
        )],
        children: vec![[0, 40, 1000, 700]],
        checks: vec![
            ([500, 300], [0, 40, 1000, 700]),
            ([100, 22], [0, 4, 200, 40]),
        ],
        stable: Vec::new(),
        picture: None,
    }
}

/// A drawing app: drawn cards on a canvas each side of a native inspector panel in the
/// middle of the window.
fn canvas() -> Layout {
    fn luma([x, y]: [i32; 2]) -> u8 {
        let inside = |r: [i32; 4]| x >= r[0] && x < r[2] && y >= r[1] && y < r[3];
        if y < 40 {
            32
        } else if CANVAS_CARDS.iter().any(|&r| inside(r)) {
            80
        } else if (500..700).contains(&x) {
            24
        } else {
            40
        }
    }
    const CANVAS_CARDS: [[i32; 4]; 4] = [
        [60, 140, 440, 380],
        [60, 420, 440, 660],
        [760, 140, 1140, 380],
        [760, 420, 1140, 660],
    ];
    Layout {
        name: "canvas",
        size: [1200, 800],
        kind: Kind::Native,
        roots: vec![
            n(
                TITLE_BAR,
                [0, 0, 1200, 40],
                vec![leaf(BUTTON, [1062, 0, 1200, 40])],
            ),
            n(
                PANE,
                [500, 100, 700, 700],
                vec![
                    leaf(BUTTON, [520, 120, 680, 180]),
                    leaf(BUTTON, [520, 200, 680, 260]),
                    leaf(BUTTON, [520, 280, 680, 340]),
                ],
            ),
        ],
        children: Vec::new(),
        checks: vec![
            ([250, 260], CANVAS_CARDS[0]),
            ([250, 540], CANVAS_CARDS[1]),
            ([950, 260], CANVAS_CARDS[2]),
            ([950, 540], CANVAS_CARDS[3]),
            ([600, 150], [520, 120, 680, 180]),
            ([600, 230], [520, 200, 680, 260]),
        ],
        stable: Vec::new(),
        picture: Some(luma),
    }
}

/// [`x_scrolled`] with posts that report no `article` role: each post is a plain `div`, as
/// any feed cell without ARIA roles.
fn x_no_role() -> Layout {
    fn plain(node: &mut N) {
        if node.group == Group::Article {
            node.group = Group::Layout;
        }
        node.kids.iter_mut().for_each(plain);
    }
    let mut layout = x_scrolled();
    layout.name = "x-no-role";
    layout.roots.iter_mut().for_each(plain);
    layout
}

/// Three touching rows of plain cells with text in a page, as a data table or a
/// documentation grid draws them: the cell under the pointer lights, not its row.
fn table() -> Layout {
    let row = |y: i32| {
        g(
            [320, y, 1280, y + 80],
            (0..3)
                .map(|k| {
                    let l = 330 + 310 * k;
                    g(
                        [l, y + 8, l + 300, y + 72],
                        vec![leaf(TEXT, [l + 10, y + 30, l + 200, y + 50])],
                    )
                })
                .collect(),
        )
    };
    let document = n(
        DOCUMENT,
        RENDERER,
        vec![g([320, 200, 1280, 440], vec![row(200), row(280), row(360)])],
    );
    Layout {
        name: "table",
        size: [1600, 1000],
        kind: Kind::Browser,
        roots: edge(document),
        children: vec![RENDERER],
        checks: vec![
            ([790, 320], [640, 288, 940, 352]),
            ([480, 240], [330, 208, 630, 272]),
        ],
        stable: Vec::new(),
        picture: None,
    }
}

/// A picture viewer: its UI Automation Image fills the client, with two buttons floating
/// over it, and the picture shows drawn detail. The image keeps its hit.
fn viewer() -> Layout {
    Layout {
        name: "viewer",
        size: [1200, 800],
        kind: Kind::Native,
        roots: vec![
            n(
                TITLE_BAR,
                [0, 0, 1200, 40],
                vec![leaf(BUTTON, [1062, 0, 1200, 40])],
            ),
            leaf(IMAGE, [0, 40, 1200, 800]),
            leaf(BUTTON, [520, 120, 680, 180]),
            leaf(BUTTON, [520, 200, 680, 260]),
        ],
        children: Vec::new(),
        checks: vec![
            ([250, 260], [0, 40, 1200, 800]),
            ([600, 150], [520, 120, 680, 180]),
        ],
        stable: Vec::new(),
        picture: canvas().picture,
    }
}

/// A native form with just two centred fields and blank surroundings: it opens the pass
/// beside native targets, which finds nothing on a blank picture.
fn form() -> Layout {
    Layout {
        name: "form",
        size: [1200, 800],
        kind: Kind::Native,
        roots: vec![
            n(
                TITLE_BAR,
                [0, 0, 1200, 40],
                vec![leaf(BUTTON, [1062, 0, 1200, 40])],
            ),
            leaf(EDIT, [520, 300, 680, 360]),
            leaf(EDIT, [520, 400, 680, 460]),
        ],
        children: Vec::new(),
        checks: vec![
            ([600, 330], [520, 300, 680, 360]),
            ([600, 430], [520, 400, 680, 460]),
        ],
        stable: Vec::new(),
        picture: Some(|_| 40),
    }
}

// --- Modelled app layouts ---------------------------------------------------------------
//
// Modelled, not recorded: each follows the public control types of its kind of app (UI
// Automation control types, ARIA roles of an Electron app), never one app's own tree.
// A probe of the real apps is `zone_probe_front_app` in `zones_probe.rs`.

const DATA_ITEM: u16 = 50_029;
const SLIDER: u16 = 50_015;
const TABLE: u16 = 50_036;
const WINDOW: u16 = 50_032;
const NATIVE_GROUP: u16 = 50_026;

/// Modelled: a code editor in Electron, split in two editor groups, each with its tabs, an
/// activity bar, the file tree and a status bar with its items.
fn split_editor() -> Layout {
    let files: Vec<N> = (0..12)
        .map(|i| leaf(TREE_ITEM, [48, 70 + 24 * i, 300, 92 + 24 * i]))
        .collect();
    let editor = |l: i32, r: i32| {
        g(
            [l, 36, r, 870],
            vec![
                n(
                    TABS,
                    [l, 36, r, 71],
                    vec![
                        leaf(TAB, [l, 36, l + 160, 71]),
                        leaf(TAB, [l + 160, 36, l + 320, 71]),
                    ],
                ),
                leaf(EDIT, [l, 71, r, 870]),
            ],
        )
    };
    let document = n(
        DOCUMENT,
        [0, 0, 1400, 900],
        vec![
            g([0, 0, 1400, 36], vec![leaf(BUTTON, [1262, 0, 1400, 36])]),
            n(
                TOOLBAR,
                [0, 36, 48, 870],
                (0..5)
                    .map(|i| leaf(BUTTON, [0, 36 + 48 * i, 48, 84 + 48 * i]))
                    .collect(),
            ),
            grp([48, 36, 300, 870], vec![n(TREE, [48, 66, 300, 870], files)]),
            editor(300, 850),
            editor(850, 1400),
            n(
                STATUS,
                [0, 870, 1400, 900],
                vec![
                    leaf(BUTTON, [0, 870, 120, 900]),
                    leaf(BUTTON, [1200, 870, 1300, 900]),
                ],
            ),
        ],
    );
    Layout {
        name: "split-editor",
        size: [1400, 900],
        kind: Kind::Electron,
        roots: vec![n(PANE, [0, 0, 1400, 900], vec![document])],
        children: vec![[0, 0, 1400, 900]],
        checks: vec![
            ([500, 400], [300, 71, 850, 870]),
            ([1100, 400], [850, 71, 1400, 870]),
            ([1100, 50], [1010, 36, 1170, 71]),
            ([900, 50], [850, 36, 1010, 71]),
            ([150, 105], [48, 94, 300, 116]),
            ([24, 60], [0, 36, 48, 84]),
            ([60, 885], [0, 870, 120, 900]),
        ],
        stable: vec![vec![[400, 200], [700, 500], [800, 800]]],
        picture: None,
    }
}

/// Modelled: an office app's ribbon, its tabs above groups of large and small buttons,
/// over the document.
fn ribbon() -> Layout {
    let group = |l: i32, r: i32| {
        n(
            NATIVE_GROUP,
            [l, 80, r, 180],
            vec![
                leaf(BUTTON, [l + 4, 84, l + 64, 160]),
                leaf(BUTTON, [l + 70, 84, r - 4, 108]),
                leaf(BUTTON, [l + 70, 110, r - 4, 134]),
            ],
        )
    };
    Layout {
        name: "ribbon",
        size: [1400, 900],
        kind: Kind::Native,
        roots: vec![
            n(
                TITLE_BAR,
                [0, 0, 1400, 40],
                vec![leaf(BUTTON, [1262, 0, 1400, 40])],
            ),
            n(
                TABS,
                [0, 40, 1400, 80],
                (0..6)
                    .map(|i| leaf(TAB, [10 + 90 * i, 44, 96 + 90 * i, 78]))
                    .collect(),
            ),
            n(
                TOOLBAR,
                [0, 80, 1400, 180],
                vec![group(0, 200), group(204, 404), group(408, 608)],
            ),
            n(
                PANE,
                [0, 180, 1400, 870],
                vec![leaf(DOCUMENT, [250, 200, 1150, 870])],
            ),
            n(
                STATUS,
                [0, 870, 1400, 900],
                vec![leaf(TEXT, [10, 874, 200, 896])],
            ),
        ],
        children: Vec::new(),
        checks: vec![
            ([34, 120], [4, 84, 64, 160]),
            ([130, 96], [70, 84, 196, 108]),
            ([130, 170], [0, 80, 200, 180]),
            ([140, 60], [100, 44, 186, 78]),
            ([700, 500], [250, 200, 1150, 870]),
        ],
        stable: Vec::new(),
        picture: None,
    }
}

/// Modelled: a property grid, rows of a name and an editable value under category rows.
fn property_grid() -> Layout {
    let rows: Vec<N> = (0..16)
        .map(|i| {
            let y = 120 + 26 * i;
            n(
                DATA_ITEM,
                [900, y, 1200, y + 26],
                vec![
                    leaf(TEXT, [904, y + 5, 1040, y + 21]),
                    leaf(EDIT, [1050, y + 1, 1196, y + 25]),
                ],
            )
        })
        .collect();
    Layout {
        name: "property-grid",
        size: [1200, 800],
        kind: Kind::Native,
        roots: vec![
            n(
                TITLE_BAR,
                [0, 0, 1200, 40],
                vec![leaf(BUTTON, [1062, 0, 1200, 40])],
            ),
            leaf(PANE, [0, 40, 896, 800]),
            n(
                PANE,
                [900, 40, 1200, 800],
                vec![
                    leaf(COMBO, [904, 46, 1196, 76]),
                    n(
                        TOOLBAR,
                        [900, 80, 1200, 116],
                        vec![leaf(BUTTON, [904, 84, 936, 112])],
                    ),
                    n(TABLE, [900, 116, 1200, 700], rows),
                    leaf(TEXT, [904, 704, 1196, 796]),
                ],
            ),
        ],
        children: Vec::new(),
        checks: vec![
            ([960, 160], [900, 146, 1200, 172]),
            ([1100, 160], [1050, 147, 1196, 171]),
            ([1050, 60], [904, 46, 1196, 76]),
            ([400, 400], [0, 40, 896, 800]),
        ],
        stable: vec![vec![[906, 135], [1000, 135], [960, 122]]],
        picture: None,
    }
}

/// Modelled: a media player, the video over the window and its control bar: the seek
/// slider and the buttons.
fn media_player() -> Layout {
    Layout {
        name: "media-player",
        size: [1280, 800],
        kind: Kind::Native,
        roots: vec![
            n(
                TITLE_BAR,
                [0, 0, 1280, 40],
                vec![leaf(BUTTON, [1142, 0, 1280, 40])],
            ),
            leaf(PANE, [0, 40, 1280, 680]),
            n(
                PANE,
                [0, 680, 1280, 800],
                vec![
                    leaf(SLIDER, [20, 690, 1260, 720]),
                    leaf(BUTTON, [600, 730, 680, 790]),
                    leaf(BUTTON, [520, 740, 560, 780]),
                    leaf(BUTTON, [720, 740, 760, 780]),
                    leaf(TEXT, [20, 724, 120, 744]),
                ],
            ),
        ],
        children: Vec::new(),
        checks: vec![
            ([640, 300], [0, 40, 1280, 680]),
            ([400, 705], [20, 690, 1260, 720]),
            ([640, 760], [600, 730, 680, 790]),
            ([1000, 770], [0, 680, 1280, 800]),
        ],
        stable: Vec::new(),
        picture: None,
    }
}

/// Modelled: a launcher, its search box above a grid of pinned apps.
fn launcher() -> Layout {
    let tiles: Vec<N> = (0..18)
        .map(|i| {
            let (c, r) = (i % 6, i / 6);
            let (l, t) = (40 + 100 * c, 140 + 100 * r);
            n(
                LIST_ITEM,
                [l, t, l + 96, t + 96],
                vec![
                    leaf(IMAGE, [l + 32, t + 12, l + 64, t + 44]),
                    leaf(TEXT, [l + 4, t + 56, l + 92, t + 76]),
                ],
            )
        })
        .collect();
    Layout {
        name: "launcher",
        size: [680, 560],
        kind: Kind::Native,
        roots: vec![
            leaf(EDIT, [20, 20, 660, 60]),
            leaf(TEXT, [40, 100, 200, 124]),
            n(LIST, [36, 136, 644, 440], tiles),
            n(
                PANE,
                [0, 480, 680, 560],
                vec![leaf(BUTTON, [600, 496, 648, 544])],
            ),
        ],
        children: Vec::new(),
        checks: vec![
            ([132, 150], [40, 140, 136, 236]),
            ([350, 330], [340, 240, 436, 336]),
            ([300, 40], [20, 20, 660, 60]),
            ([624, 520], [600, 496, 648, 544]),
        ],
        stable: vec![vec![[44, 144], [130, 230], [132, 150]]],
        picture: None,
    }
}

/// Modelled: a dialog over the window's own content (a list of rows), the way WinUI and
/// UWP show one in the window's tree, emitted after the content it covers.
fn dialog_over() -> Layout {
    let rows: Vec<N> = (0..20)
        .map(|i| {
            let y = 100 + 32 * i;
            n(
                LIST_ITEM,
                [0, y, 1100, y + 32],
                vec![leaf(TEXT, [20, y + 6, 400, y + 26])],
            )
        })
        .collect();
    Layout {
        name: "dialog-over",
        size: [1100, 760],
        kind: Kind::Native,
        roots: vec![
            n(
                TITLE_BAR,
                [0, 0, 1100, 40],
                vec![leaf(BUTTON, [962, 0, 1100, 40])],
            ),
            n(
                TOOLBAR,
                [0, 40, 1100, 96],
                vec![leaf(BUTTON, [12, 48, 120, 88])],
            ),
            n(LIST, [0, 96, 1100, 760], rows),
            n(
                WINDOW,
                [350, 250, 750, 470],
                vec![
                    leaf(TEXT, [374, 270, 726, 300]),
                    leaf(TEXT, [374, 310, 726, 380]),
                    leaf(BUTTON, [470, 420, 600, 452]),
                    leaf(BUTTON, [610, 420, 730, 452]),
                ],
            ),
        ],
        children: Vec::new(),
        checks: vec![
            ([550, 400], [350, 250, 750, 470]),
            ([530, 436], [470, 420, 600, 452]),
            // The message text: the dialog first, the text one notch in.
            ([550, 340], [350, 250, 750, 470]),
            ([700, 210], [0, 196, 1100, 228]),
            ([900, 300], [0, 292, 1100, 324]),
        ],
        stable: vec![vec![[355, 400], [745, 330], [550, 465]]],
        picture: None,
    }
}

/// Review finding D: the centred form inside an Electron app's window-sized Document. The
/// Document merges into the window, so the picture guard sees the two fields alone and
/// offers the pass beside native targets, as for the native form. Pinned as it is: the
/// fields still light, the pass is extra work only.
fn electron_form() -> Layout {
    let document = n(
        DOCUMENT,
        [0, 0, 1200, 800],
        vec![
            leaf(EDIT, [520, 300, 680, 360]),
            leaf(EDIT, [520, 400, 680, 460]),
        ],
    );
    Layout {
        name: "electron-form",
        size: [1200, 800],
        kind: Kind::Electron,
        roots: vec![n(PANE, [0, 0, 1200, 800], vec![document])],
        children: vec![[0, 0, 1200, 800]],
        checks: vec![
            ([600, 330], [520, 300, 680, 360]),
            ([600, 430], [520, 400, 680, 460]),
        ],
        stable: Vec::new(),
        picture: Some(|_| 40),
    }
}

fn layouts() -> Vec<Layout> {
    vec![
        x_scrolled(),
        x_no_role(),
        x_top(),
        article_page(),
        table(),
        electron(),
        explorer(),
        settings(),
        terminal(),
        canvas(),
        viewer(),
        form(),
        split_editor(),
        ribbon(),
        property_grid(),
        media_player(),
        launcher(),
        dialog_over(),
        electron_form(),
    ]
}

fn cell(out: &mut String, (ok, of): (usize, usize)) {
    if of == 0 {
        let _ = write!(out, " {:>7} |", "-");
    } else {
        let _ = write!(out, " {:>3}/{:<3} |", ok, of);
    }
}

/// One row of the scorecard: layout, scale, reader and its score.
type Row = (&'static str, u32, &'static str, Score);

/// What the scorecard is missing: a reader's row of a layout, a row with no checks, or a
/// browser layout whose two readers were never compared.
fn gaps(rows: &[Row]) -> Vec<String> {
    let mut gaps = Vec::new();
    for layout in layouts() {
        let browser = layout.kind == Kind::Browser;
        let readers: &[&str] = if browser {
            &["page", "window"]
        } else {
            &["window"]
        };
        for scale in [100, 150] {
            for &reader in readers {
                let row = rows
                    .iter()
                    .find(|r| r.0 == layout.name && r.1 == scale && r.2 == reader);
                match row {
                    None => gaps.push(format!("{} {scale}% {reader}: no row", layout.name)),
                    Some((.., s)) if s.first.1 == 0 || (browser && s.readers.1 == 0) => {
                        gaps.push(format!(
                            "{} {scale}% {reader}: nothing compared",
                            layout.name
                        ));
                    }
                    Some(_) => {}
                }
            }
        }
    }
    gaps
}

/// Every rectangle the wheel lights at `at` (DIP, at 100%), from the default one notch at
/// a time in the direction of `notch`, in DIP.
fn wheel_path(tree: &ZoneTree, at: [i32; 2], notch: i32) -> Vec<[i32; 4]> {
    let dip = |r: Rect| {
        [
            r.left - ORIGIN[0],
            r.top - ORIGIN[1],
            r.right - ORIGIN[0],
            r.bottom - ORIGIN[1],
        ]
    };
    let mut chain = tree.chain(to_point(at, 100));
    let mut level = ZoneLevel::default();
    let mut path: Vec<[i32; 4]> = level
        .build(&mut chain, ZoneScale::new(100))
        .map(|z| dip(z.rect))
        .into_iter()
        .collect();
    for _ in 0..20 {
        match level.wheel(&chain, notch).map(|z| dip(z.rect)) {
            Some(r) if path.last() != Some(&r) => path.push(r),
            _ => break,
        }
    }
    path
}

/// The scorecard as a table, and the misses.
fn scorecard() -> (String, String, Vec<Row>) {
    let mut table = String::from(
        "| layout | scale | reader | first light | by wheel | both readers | stable in post | picture pass |\n|---|---|---|---|---|---|---|---|\n",
    );
    let mut misses = String::new();
    let mut rows = Vec::new();
    for layout in layouts() {
        for scale in [100, 150] {
            for (reader, s) in score(&layout, scale, &mut misses) {
                let _ = write!(table, "| {} | {scale} | {reader} |", layout.name);
                for v in [s.first, s.wheel, s.readers, s.stable] {
                    cell(&mut table, v);
                }
                let pass = if reader == "window" {
                    picture_pass(&layout, &raw_of(&layout, scale), scale)
                } else {
                    "-"
                };
                let _ = writeln!(table, " {pass} |");
                rows.push((layout.name, scale, reader, s));
            }
        }
    }
    (table, misses, rows)
}

#[test]
fn a_missing_reader_row_or_no_comparison_fails_the_scorecard() {
    let (_, _, rows) = scorecard();
    assert_eq!(gaps(&rows), Vec::<String>::new());
    let no_page: Vec<Row> = rows
        .iter()
        .copied()
        .filter(|r| !(r.0 == "x-scrolled" && r.1 == 100 && r.2 == "page"))
        .collect();
    assert_eq!(gaps(&no_page), ["x-scrolled 100% page: no row"]);
    let mut uncompared = rows.clone();
    for r in uncompared.iter_mut().filter(|r| r.0 == "x-top") {
        r.3.readers = (0, 0);
    }
    assert_eq!(gaps(&uncompared).len(), 4);
}

#[test]
fn the_wheel_steps_from_the_post_out_to_the_page_and_in_to_its_parts() {
    let cases = [
        (x_scrolled(), [800, 230], WHEEL_PHOTO),
        (x_top(), [800, 302], WHEEL_TEXT),
        (x_top(), [480, 292], WHEEL_AVATAR),
    ];
    let mut paths = Vec::new();
    for (layout, at, want) in cases {
        let raw = raw_of(&layout, 100);
        let page = page_tree_of(&layout, &raw, 100).unwrap();
        let whole = window_tree(&layout, &raw, 100);
        for (notch, want) in [(1, want.0), (-1, want.1)] {
            let path = wheel_path(&whole, at, notch);
            println!("{} {at:?} {notch}: {path:?}", layout.name);
            let name = format!("{} {at:?} {notch}", layout.name);
            paths.push((name, wheel_path(&page, at, notch), path, want));
        }
    }
    for (name, page, whole, want) in paths {
        assert_eq!(page, whole, "{name}: the readers differ");
        assert_eq!(whole, want, "{name}");
    }
}

type WheelPath = (&'static [[i32; 4]], &'static [[i32; 4]]);
// Up: the post, the timeline below the sticky header, the column with its header, the main
// area with the sidebar, the page, the window. Down: the post's wrappers to a line of text.
const WHEEL_PHOTO: WheelPath = (
    &[
        [444, 188, 1043, 598],
        [444, 133, 1043, 1000],
        [443, 80, 1044, 1000],
        [443, 80, 1433, 1000],
        [0, 80, 1600, 1000],
        [0, 0, 1600, 1000],
    ],
    &[
        [444, 188, 1043, 598],
        [460, 188, 1027, 597],
        [460, 200, 1027, 586],
        [512, 200, 1027, 586],
        [512, 220, 1007, 240],
    ],
);
const WHEEL_TEXT: WheelPath = (
    &[
        [444, 260, 1043, 368],
        [444, 260, 1043, 1000],
        [443, 80, 1044, 1000],
        [443, 80, 1433, 1000],
        [0, 80, 1600, 1000],
        [0, 0, 1600, 1000],
    ],
    &[
        [444, 260, 1043, 368],
        [460, 260, 1027, 367],
        [460, 272, 1027, 356],
        [512, 272, 1027, 356],
        [512, 292, 1007, 312],
    ],
);
// The avatar link first, then out through its post; nothing below it.
const WHEEL_AVATAR: WheelPath = (
    &[
        [460, 272, 500, 312],
        [460, 272, 1027, 356],
        [460, 260, 1027, 367],
        [444, 260, 1043, 368],
        [444, 260, 1043, 1000],
        [443, 80, 1044, 1000],
        [443, 80, 1433, 1000],
        [0, 80, 1600, 1000],
        [0, 0, 1600, 1000],
    ],
    &[[460, 272, 500, 312]],
);

#[test]
fn zone_scorecard() {
    let (table, misses, _) = scorecard();
    println!("{table}\nmisses:\n{misses}");
}

/// Placement time on the largest layout: both readers' trees from raw parts, and the default
/// pick at every check. Run by hand before and after a change; debug builds, provisional.
#[test]
#[ignore = "timing: run by hand before and after a change"]
fn zone_scorecard_placement_timing() {
    let layout = x_scrolled();
    let scale = 150;
    let raw = raw_of(&layout, scale);
    let tree = window_tree(&layout, &raw, scale);
    let mut place = Vec::new();
    let mut picks = Vec::new();
    for _ in 0..11 {
        let start = Instant::now();
        for _ in 0..40 {
            std::hint::black_box(window_tree(&layout, &raw, scale));
            std::hint::black_box(page_tree_of(&layout, &raw, scale));
        }
        place.push(start.elapsed().as_micros() / 40);
        let start = Instant::now();
        for _ in 0..400 {
            for &(at, _) in &layout.checks {
                std::hint::black_box(pick_at(&tree, to_point(at, scale), scale));
            }
        }
        picks.push(start.elapsed().as_nanos() / 400 / layout.checks.len() as u128);
    }
    // The picture pass on a blank form with two centred fields: the detection alone, as the
    // zones worker runs it on the shared luma grid.
    let form = form();
    for scale in [100, 150] {
        let raw = raw_of(&form, scale);
        let tree = native_tree(&form, &raw, scale);
        let window = window_of(&form, scale);
        let size = window.size();
        let grid = Arc::new(LumaGrid {
            size,
            luma: vec![40; size.w as usize * size.h as usize],
        });
        let mut v: Vec<u128> = (0..11)
            .map(|_| {
                let start = Instant::now();
                for _ in 0..20 {
                    let job = PanelJob {
                        grid: grid.clone(),
                        bounds: window,
                        above: Vec::new(),
                        native: PanelNative::from_tree(&tree).unwrap(),
                        cards: Vec::new(),
                    };
                    std::hint::black_box(job.detect(window, scale));
                }
                start.elapsed().as_micros() / 20
            })
            .collect();
        v.sort_unstable();
        println!("form {scale}%: picture pass {} us {v:?}", v[5]);
    }
    place.sort_unstable();
    picks.sort_unstable();
    println!(
        "placement median {} us per pair of trees {place:?}; pick median {} ns {picks:?}",
        place[5], picks[5]
    );
}

#[test]
fn every_layout_lights_the_right_zone_and_only_a_sparse_or_drawn_window_gets_a_picture_pass() {
    let (table, misses, rows) = scorecard();
    assert_eq!(gaps(&rows), Vec::<String>::new(), "\n{table}");
    let full = |(ok, of): (usize, usize)| ok == of;
    for layout in layouts() {
        let want = match layout.name {
            "terminal" => "sparse",
            "canvas" | "form" => "targets",
            _ => "-",
        };
        for scale in [100, 150] {
            let pass = picture_pass(&layout, &raw_of(&layout, scale), scale);
            assert_eq!(pass, want, "{} {scale}%", layout.name);
        }
    }
    for (name, scale, reader, s) in rows {
        // Posts without a role: a diagnostic, with the behaviour from before posts were
        // told apart. Only the readers must agree.
        if name == "x-no-role" {
            assert!(full(s.readers), "{name} {scale}% {reader}\n{table}");
            continue;
        }
        assert!(
            full(s.first) && full(s.wheel) && full(s.readers) && full(s.stable),
            "{name} {scale}% {reader}\n{table}\n{misses}"
        );
    }
}

#[path = "zones_pages.rs"]
mod pages;

#[path = "zones_review.rs"]
mod review;
