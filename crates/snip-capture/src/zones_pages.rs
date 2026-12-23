//! Recorded pages through both readers, offline. A recording is a page's parts as Edge's
//! UI Automation would give them, numbers only: one line per part in pre-order, `parent
//! control flags aria left top right bottom`, rectangles in hundredths of a DIP relative to
//! the page's top left. Flags: 1 offscreen, 2 a Group outside the control view, 4 the ARIA
//! role `article`, 8 a dialog, 16 focusable (the rest are notes for a person). The page sits
//! in [`edge`]'s renderer, so a recording is 1600 × 920 DIP.

use std::path::Path;

use snip_geometry::ZoneLevel;

use super::*;

/// One recorded part.
#[allow(dead_code)]
pub(super) struct Part {
    pub parent: i32,
    pub control: u16,
    pub flags: u32,
    /// Its row in the recording.
    pub row: usize,
}

/// The recording `text` as a document node for [`edge`], and its parts, read as the page
/// reader's walk reads it ([`crate::uia`]): offscreen parts and tooltips left out with
/// their subtrees, at most [`crate::uia::MAX_ELEMENTS`] parts and
/// [`crate::uia::MAX_VISITS`] visits. With `peek`, an offscreen child of a Document or of
/// another such wrapper, one of whose first [`crate::uia::PEEK`] children is on screen with
/// bounds, stays as a wrapper without bounds or type (a body one viewport tall whose content
/// overflows it), each child looked at a visit.
pub(super) fn document_of(text: &str, peek: bool) -> (N, Vec<Part>) {
    use crate::uia::{MAX_ELEMENTS, MAX_VISITS, PEEK};
    let rows: Vec<Vec<i64>> = text
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| l.split_whitespace().map(|s| s.parse().unwrap()).collect())
        .collect();
    let mut kids: Vec<Vec<usize>> = vec![Vec::new(); rows.len()];
    for (i, v) in rows.iter().enumerate() {
        if v[0] >= 0 {
            kids[v[0] as usize].push(i);
        }
    }
    let offscreen = |i: usize| rows[i][2] & 1 != 0;
    let mut wrapper = vec![false; rows.len()];
    let mut nodes: Vec<(i32, N)> = Vec::new();
    let mut parts = Vec::new();
    // Recorded index to kept index: what the walk leaves out goes with its subtree.
    let mut kept: Vec<Option<usize>> = Vec::new();
    let mut visits = 0usize;
    for (i, v) in rows.iter().enumerate() {
        let (parent, mut control, flags) = (v[0] as i32, v[1] as u16, v[2] as u32);
        // The first row is the page's own element, where the walk starts.
        let parent_kept = if parent < 0 {
            None
        } else {
            match kept.get(parent as usize).copied().flatten() {
                Some(p) => Some(p),
                None => {
                    kept.push(None);
                    continue;
                }
            }
        };
        if i > 0 {
            if nodes.len() > MAX_ELEMENTS as usize || visits >= MAX_VISITS {
                break;
            }
            visits += 1;
        }
        let mut structure = false;
        if i > 0 && offscreen(i) {
            let limit = PEEK.min(MAX_VISITS - visits);
            let mut looked = 0;
            let up = parent as usize;
            let shows = peek
                && (up == 0 || wrapper[up] || rows[up][1] == 50_030)
                && kids[i].iter().take(limit).any(|&k| {
                    looked += 1;
                    on_screen(&rows[k])
                });
            visits += looked;
            wrapper[i] = shows;
            if !shows {
                kept.push(None);
                continue;
            }
            structure = true;
            control = 0;
        } else if control == 50_022 {
            kept.push(None);
            continue;
        }
        let dip = |h: i64, up: bool| {
            if up {
                (h as f64 / 100.0).ceil() as i32
            } else {
                (h as f64 / 100.0).floor() as i32
            }
        };
        let rect = if structure || v[4] >= v[6] || v[5] >= v[7] {
            [0, 0, 0, 0]
        } else {
            [
                dip(v[4], false),
                dip(v[5], false) + RENDERER[1],
                dip(v[6], true),
                dip(v[7], true) + RENDERER[1],
            ]
        };
        let group = if control == 50_026 && flags & 4 != 0 {
            Group::Article
        } else if control == 50_026 && flags & 2 != 0 {
            Group::Layout
        } else {
            Group::Control
        };
        kept.push(Some(nodes.len()));
        nodes.push((
            parent_kept.map_or(-1, |p| p as i32),
            N {
                control,
                rect,
                group,
                kids: Vec::new(),
            },
        ));
        parts.push(Part {
            parent: parent_kept.map_or(-1, |p| p as i32),
            control,
            flags,
            row: i,
        });
    }
    // Children back into their parents, last first so each parent is complete when moved.
    let mut slots: Vec<Option<N>> = Vec::with_capacity(nodes.len());
    let mut parents = Vec::with_capacity(nodes.len());
    for (p, node) in nodes {
        parents.push(p);
        slots.push(Some(node));
    }
    for i in (1..slots.len()).rev() {
        let node = slots[i].take().unwrap();
        let p = parents[i] as usize;
        slots[p].as_mut().unwrap().kids.insert(0, node);
    }
    let mut doc = slots[0].take().unwrap();
    doc.control = DOCUMENT;
    doc.rect = RENDERER;
    (doc, parts)
}

/// A recorded part on screen with bounds.
fn on_screen(row: &[i64]) -> bool {
    row[2] & 1 == 0 && row[4] < row[6] && row[5] < row[7]
}

pub(super) fn layout_of(name: &'static str, text: &str) -> Layout {
    let peek = std::env::var_os("SNIP_ZONE_WALK").is_some_and(|v| v == "peek");
    layout_with(name, text, peek)
}

fn layout_with(name: &'static str, text: &str, peek: bool) -> Layout {
    let (doc, _) = document_of(text, peek);
    Layout {
        name,
        size: [1600, 1000],
        kind: Kind::Browser,
        roots: edge(doc),
        children: vec![RENDERER],
        checks: Vec::new(),
        stable: Vec::new(),
        picture: None,
    }
}

/// A rectangle back in page DIP.
fn page_dip(r: Rect, scale: u32) -> [i32; 4] {
    let back = |v: i32, o: i32| ((v - o) * 100).div_euclid(scale as i32);
    [
        back(r.left, ORIGIN[0]),
        back(r.top, ORIGIN[1]) - RENDERER[1],
        back(r.right, ORIGIN[0]),
        back(r.bottom, ORIGIN[1]) - RENDERER[1],
    ]
}

fn write_levels(out: &mut String, tree: &ZoneTree, p: Point, scale: u32) {
    let mut chain = tree.chain(p);
    let mut level = ZoneLevel::default();
    let pick = level.build(&mut chain, ZoneScale::new(scale));
    let at = pick.and_then(|z| chain.iter().position(|c| c.rect == z.rect));
    let _ = write!(out, "{}", at.map_or(-1, |a| a as i32));
    for z in &chain {
        let r = page_dip(z.rect, scale);
        let _ = write!(out, " {} {} {} {} {}", r[0], r[1], r[2], r[3], z.control);
    }
}

/// Every recording `*.tree` in `SNIP_ZONE_PAGES` through both readers at 100, 150 and 200 %:
/// for each point of a 20 DIP grid, the default level's index and the chain (page DIP and
/// control), into `<name>.<scale>.out`; and the read times into `times.txt`.
#[test]
#[ignore = "offline measurement: reads recorded pages from SNIP_ZONE_PAGES"]
fn zone_pages() {
    let Some(dir) = std::env::var_os("SNIP_ZONE_PAGES") else {
        return;
    };
    let dir = Path::new(&dir);
    let mut times = String::new();
    let mut names: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|e| e == "tree"))
        .collect();
    names.sort();
    for path in names {
        let text = std::fs::read_to_string(&path).unwrap();
        let stem = path.file_stem().unwrap().to_string_lossy().into_owned();
        let name: &'static str = Box::leak(stem.clone().into_boxed_str());
        let layout = layout_of(name, &text);
        for scale in [100, 150, 200] {
            let raw = raw_of(&layout, scale);
            // Detection: both readers' trees from the raw parts, best of 5.
            let mut best = u128::MAX;
            let mut trees = None;
            for _ in 0..5 {
                let start = Instant::now();
                let page = page_tree_of(&layout, &raw, scale);
                let whole = window_tree(&layout, &raw, scale);
                best = best.min(start.elapsed().as_micros());
                trees = Some((page, whole));
            }
            let (page, whole) = trees.unwrap();
            // No page tree: the reader found no page parts (an empty chain is written).
            let page = page.unwrap_or_else(|| ZoneTree::new(Rect::default(), []));
            let mut out = String::new();
            let start = Instant::now();
            let mut points = 0u128;
            for gy in 0..46 {
                for gx in 0..80 {
                    let at = [10 + gx * 20, 10 + gy * 20 + RENDERER[1]];
                    let p = to_point(at, scale);
                    let _ = write!(out, "{} {} |", at[0], at[1] - RENDERER[1]);
                    write_levels(&mut out, &page, p, scale);
                    out.push_str(" |");
                    write_levels(&mut out, &whole, p, scale);
                    // A small move: the page reader's pick 5 DIP right and down.
                    let q = to_point([at[0] + 5, at[1] + 5], scale);
                    let mut chain = page.chain(q);
                    match ZoneLevel::default().build(&mut chain, ZoneScale::new(scale)) {
                        Some(z) => {
                            let r = page_dip(z.rect, scale);
                            let _ = write!(out, " | {} {} {} {}", r[0], r[1], r[2], r[3]);
                        }
                        None => out.push_str(" | -"),
                    }
                    out.push('\n');
                    points += 1;
                }
            }
            let pick_ns = start.elapsed().as_nanos() / points / 2;
            let _ = writeln!(
                times,
                "{stem} {scale} parts {} trees_us {best} per_point_ns {pick_ns}",
                raw.page.len()
            );
            std::fs::write(dir.join(format!("{stem}.{scale}.out")), out).unwrap();
        }
    }
    std::fs::write(dir.join("times.txt"), times).unwrap();
}

/// A recording's name, its text, and points with the rectangle each should light.
type Recorded = (&'static str, &'static str, &'static [([i32; 2], [i32; 4])]);

/// Recorded public pages, pruned to the parts the walk reads (numbers only), with what a
/// person would capture at points the earlier rules got wrong, in page DIP.
const RECORDED: [Recorded; 6] = [
    // A consent wall over a news page: the wall, not the page behind it.
    (
        "news-consent-wall",
        include_str!("zones_pages/news-consent-wall.tree"),
        &[
            ([1150, 430], [0, 0, 1600, 920]),
            ([70, 530], [0, 0, 1600, 920]),
            ([730, 230], [0, 0, 1600, 920]),
            ([910, 570], [0, 0, 1600, 920]),
        ],
    ),
    // Documentation scrolled under its sticky header, which stops short of the scrollbar.
    (
        "docs-sticky-header",
        include_str!("zones_pages/docs-sticky-header.tree"),
        &[
            ([650, 870], [408, 862, 1176, 892]),
            ([150, 30], [98, 21, 181, 45]),
            ([930, 90], [0, 0, 1585, 98]),
            ([730, 690], [424, 659, 1176, 774]),
        ],
    ),
    // A forum's topic list scrolled under its sticky search field, with an empty dialog in
    // the list.
    (
        "forum-sticky-search",
        include_str!("zones_pages/forum-sticky-search.tree"),
        &[
            ([750, 30], [558, 8, 1031, 44]),
            ([610, 14], [558, 8, 1031, 44]),
            ([140, 30], [69, 7, 207, 45]),
        ],
    ),
    // An encyclopedia page scrolled: its body, one viewport tall, is offscreen.
    (
        "wiki-scrolled-body",
        include_str!("zones_pages/wiki-scrolled-body.tree"),
        &[
            ([730, 50], [291, 10, 1214, 63]),
            ([410, 910], [266, 784, 1214, 920]),
            ([10, 190], [0, 0, 1600, 920]),
        ],
    ),
    // A chat's table: rows, not cells.
    (
        "chat-table-rows",
        include_str!("zones_pages/chat-table-rows.tree"),
        &[
            ([230, 110], [25, 109, 332, 135]),
            ([1010, 810], [344, 803, 1262, 842]),
            ([1430, 150], [17, 40, 1583, 920]),
        ],
    ),
    // A consent dialog over a video page: its buttons and the dialog, not the page.
    (
        "video-consent-dialog",
        include_str!("zones_pages/video-consent-dialog.tree"),
        &[
            ([810, 870], [755, 834, 845, 874]),
            ([330, 750], [0, 0, 1600, 920]),
            ([450, 330], [450, 0, 1150, 920]),
        ],
    ),
];

#[test]
fn recorded_pages_light_what_a_person_would_capture_at_every_scale() {
    let mut misses = String::new();
    for (name, text, checks) in RECORDED {
        let layout = layout_with(name, text, true);
        for scale in [100, 150, 200] {
            let raw = raw_of(&layout, scale);
            // As the app does: the whole window when the page reader finds no page.
            let tree = page_tree_of(&layout, &raw, scale)
                .unwrap_or_else(|| window_tree(&layout, &raw, scale));
            for &(at, want) in checks {
                let p = to_point([at[0], at[1] + RENDERER[1]], scale);
                let mut chain = tree.chain(p);
                let got = ZoneLevel::default()
                    .build(&mut chain, ZoneScale::new(scale))
                    .map(|z| page_dip(z.rect, scale));
                // Rounding at 150 and 200 % moves an edge by up to 2 DIP.
                let near = got.is_some_and(|g| g.iter().zip(want).all(|(a, b)| a.abs_diff(b) <= 2));
                if !near {
                    let _ = writeln!(
                        misses,
                        "{name} {scale}% at {at:?}: want {want:?} got {got:?}"
                    );
                }
            }
        }
    }
    assert!(misses.is_empty(), "\n{misses}");
}

/// Whether a level of the chain the wheel walks at `p` is `v` whole (or one level with it).
fn reaches(tree: &ZoneTree, v: Rect, p: Point, scale: u32) -> bool {
    let z = ZoneScale::new(scale);
    let mut chain = tree.chain(p);
    let _ = ZoneLevel::default().build(&mut chain, z);
    chain
        .iter()
        .any(|l| l.rect == v || z.near(&l.rect, &v) && l.rect.contains(p))
}

fn is_target(control: u16) -> bool {
    matches!(
        control,
        50_000 | 50_002
            ..=50_005 | 50_007 | 50_011 | 50_013 | 50_019 | 50_024 | 50_029 | 50_031 | 50_035
    )
}

/// What its ancestors alone leave of each part of `raw` in `clip`; `None` for nothing.
fn shown_parts(raw: &[RawPart], clip: Rect) -> Vec<Option<Rect>> {
    let mut clips: Vec<Option<Rect>> = Vec::with_capacity(raw.len());
    for (i, part) in raw.iter().enumerate() {
        let up = match part.parent {
            None => Some(clip),
            Some(q) if q < i => clips[q],
            Some(_) => None,
        };
        clips.push(up.filter(|_| !part.skip).and_then(|u| {
            if part.rect.is_empty() {
                Some(u)
            } else {
                part.rect.intersect(&u)
            }
        }));
    }
    clips
}

/// The trees of `raw` in `clip` as the readers build them, with the sticky header rule and
/// without it, and the parts of the first.
fn ruled_and_bare(raw: &[RawPart], clip: Rect, scale: u32) -> (ZoneTree, ZoneTree, Vec<Zone>) {
    let z = ZoneScale::new(scale);
    let mut ruled = snip_geometry::clip_parts_to_ancestors(clip, raw, z);
    let mut bare = snip_geometry::clip_parts_without_bands(clip, raw, z);
    crate::uia::filter_web_groups(&mut ruled, scale);
    crate::uia::filter_web_groups(&mut bare, scale);
    (
        ZoneTree::at_scale(clip, ruled.iter().copied(), z),
        ZoneTree::at_scale(clip, bare, z),
        ruled,
    )
}

/// The controls of `raw` the sticky header rule takes off the chain: reached whole without
/// the rule at the centre of what shows of them, and not with it. One partly behind a
/// header shows from the header down; only those wholly behind it are left out.
fn lost_controls(raw: &[RawPart], clip: Rect, scale: u32) -> Vec<String> {
    let z = ZoneScale::new(scale);
    let (ruled, bare, parts) = ruled_and_bare(raw, clip, scale);
    let mut lost = Vec::new();
    for (i, (part, shown)) in raw.iter().zip(shown_parts(raw, clip)).enumerate() {
        let Some(v) =
            shown.filter(|v| is_target(part.control) && !part.rect.is_empty() && z.large_enough(v))
        else {
            continue;
        };
        let own = parts
            .iter()
            .find(|p| p.rect == v && p.control == part.control);
        if own.is_some_and(|p| p.kind == ZoneKind::Covered) {
            continue;
        }
        let top = own.map_or(v.top, |p| p.from.max(v.top));
        let p = Point {
            x: v.left + (v.right - v.left) / 2,
            y: top + (v.bottom - top) / 2,
        };
        if reaches(&bare, v, p, scale) && !reaches(&ruled, v, p, scale) {
            lost.push(format!(
                "part {i} control {} {v:?} at {p:?}\n    with: {:?}\n    without: {:?}",
                part.control,
                ruled.chain(p),
                bare.chain(p)
            ));
        }
    }
    lost
}

/// The controls Chromium paints on top somewhere on the 20 DIP grid of `hits` (recorded
/// parts by grid point, in the rows of the recording) that no such point reaches whole, with
/// the sticky header rule and without it. This asks nothing of the trees, so a tree that
/// lets the wrong thing win cannot excuse another.
fn painted_but_lost(
    raw: &[RawPart],
    rows: &[usize],
    hits: &[Vec<i64>],
    clip: Rect,
    scale: u32,
) -> [Vec<usize>; 2] {
    let z = ZoneScale::new(scale);
    let (ruled, bare, _) = ruled_and_bare(raw, clip, scale);
    let shown = shown_parts(raw, clip);
    // Per control: whether it was reached with and without the rule.
    let mut seen: std::collections::BTreeMap<usize, [bool; 2]> = Default::default();
    for (gy, row) in hits.iter().enumerate() {
        for (gx, &hit) in row.iter().enumerate() {
            let at = [10 + gx as i32 * 20, 10 + gy as i32 * 20 + RENDERER[1]];
            let p = to_point(at, scale);
            let mut k = usize::try_from(hit)
                .ok()
                .and_then(|h| rows.binary_search(&h).ok());
            while let Some(i) = k.filter(|&i| !is_target(raw[i].control)) {
                k = raw[i].parent;
            }
            let Some(i) = k else { continue };
            let Some(v) = shown[i].filter(|v| z.large_enough(v) && v.contains(p)) else {
                continue;
            };
            let got = seen.entry(i).or_default();
            got[0] |= reaches(&ruled, v, p, scale);
            got[1] |= reaches(&bare, v, p, scale);
        }
    }
    [0, 1].map(|w| {
        let missing = seen.iter().filter(|(_, got)| !got[w]);
        missing.map(|(&i, _)| i).collect()
    })
}

/// Both readers' raw parts of `layout` at `scale`, each with what it is clipped to.
fn reader_raws(layout: &Layout, scale: u32) -> [(&'static str, Vec<RawPart>, Rect); 2] {
    let raw = raw_of(layout, scale);
    [
        ("page", raw.page, to_rect(layout.children[0], scale)),
        ("window", raw.whole, window_of(layout, scale)),
    ]
}

#[test]
fn no_sticky_header_takes_a_control_off_its_chain_in_the_recorded_pages() {
    let mut out = String::new();
    for (name, text, _) in RECORDED {
        let layout = layout_with(name, text, true);
        for scale in [100, 150, 200] {
            for (reader, raw, clip) in reader_raws(&layout, scale) {
                for miss in lost_controls(&raw, clip, scale) {
                    let _ = writeln!(out, "{name} {scale}% {reader}: {miss}");
                }
            }
        }
    }
    assert!(out.is_empty(), "\n{out}");
}

/// [`no_sticky_header_takes_a_control_off_its_chain_in_the_recorded_pages`] over every
/// recording `*.tree` in `SNIP_ZONE_PAGES`, and where its `*.hit` is there, the controls
/// Chromium paints that no point reaches; the misses into `lost.txt` there.
#[test]
#[ignore = "offline measurement: reads recorded pages from SNIP_ZONE_PAGES"]
fn zone_pages_lose_no_control() {
    let Some(dir) = std::env::var_os("SNIP_ZONE_PAGES") else {
        return;
    };
    let dir = Path::new(&dir);
    let mut names: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|e| e == "tree"))
        .collect();
    names.sort();
    let (mut out, mut checked) = (String::new(), 0);
    let (mut lost, mut replay, mut visits) = (0, 0, 0);
    let (mut painted, mut painted_bare) = (0, 0);
    for path in names {
        let text = std::fs::read_to_string(&path).unwrap();
        let stem = path.file_stem().unwrap().to_string_lossy().into_owned();
        let name: &'static str = Box::leak(stem.clone().into_boxed_str());
        match replay_matches_walk(&text) {
            Ok(n) => visits += n,
            Err(e) => {
                replay += 1;
                let _ = writeln!(out, "{stem}: the replay differs from the walk: {e}");
            }
        }
        let layout = layout_of(name, &text);
        for scale in [100, 150, 200] {
            for (reader, raw, clip) in reader_raws(&layout, scale) {
                checked += 1;
                let gone = lost_controls(&raw, clip, scale);
                lost += gone.len();
                for miss in gone {
                    let _ = writeln!(out, "{stem} {scale}% {reader} lost: {miss}");
                }
                if reader != "page" {
                    continue;
                }
                let Ok(hits) = std::fs::read_to_string(path.with_extension("hit")) else {
                    continue;
                };
                let hits: Vec<Vec<i64>> = hits
                    .lines()
                    .map(|l| l.split_whitespace().map(|s| s.parse().unwrap()).collect())
                    .collect();
                let rows: Vec<usize> = document_of(&text, true).1.iter().map(|p| p.row).collect();
                assert_eq!(rows.len(), raw.len(), "{stem}");
                let [with, without] = painted_but_lost(&raw, &rows, &hits, clip, scale);
                painted += with.len();
                painted_bare += without.len();
                for i in with {
                    let by = if without.contains(&i) {
                        ""
                    } else {
                        " by the rule"
                    };
                    let (r, control) = (page_dip(raw[i].rect, scale), raw[i].control);
                    let _ = writeln!(
                        out,
                        "{stem} {scale}% painted but lost{by}: row {} control {control} {r:?}",
                        rows[i]
                    );
                }
            }
        }
    }
    let _ = writeln!(
        out,
        "states checked {checked}: lost {lost}, painted but lost {painted} (without the rule {painted_bare}), replays differing {replay}, visits {visits}"
    );
    std::fs::write(dir.join("lost.txt"), &out).unwrap();
    assert_eq!((lost, replay), (0, 0), "\n{out}");
}

/// Whether [`document_of`] keeps what the page reader's walk keeps from the recording
/// `text`, read through a cache that answers as Edge did: the same parts in the same order
/// with the same parents and types. Gives the walk's visits.
fn replay_matches_walk(text: &str) -> Result<usize, String> {
    let rows: Vec<Vec<i64>> = text
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| l.split_whitespace().map(|s| s.parse().unwrap()).collect())
        .collect();
    let mut kids: Vec<Vec<usize>> = vec![Vec::new(); rows.len()];
    for (i, v) in rows.iter().enumerate() {
        if v[0] >= 0 {
            kids[v[0] as usize].push(i);
        }
    }
    let offscreen = |i: usize| rows[i][2] & 1 != 0;
    let visits = std::cell::Cell::new(0usize);
    let walked = crate::uia::walk(
        &0usize,
        None,
        |&i| Some(kids[i].iter().map(|&k| Some(k))),
        |&i| {
            visits.set(visits.get() + 1);
            (!offscreen(i) && rows[i][1] != 50_022).then_some((rows[i][1] as u16, Rect::default()))
        },
        |&i, limit, looked| {
            offscreen(i)
                && kids[i].iter().take(limit).any(|&k| {
                    *looked += 1;
                    visits.set(visits.get() + 1);
                    on_screen(&rows[k])
                })
        },
        || false,
    )
    .map_err(|_| "the walk failed".to_string())?;
    let walked: Vec<(i32, u16)> = walked
        .parts
        .iter()
        .map(|p| (p.parent.map_or(0, |q| q as i32 + 1), p.control))
        .collect();
    let (_, parts) = document_of(text, true);
    let replayed: Vec<(i32, u16)> = parts[1..].iter().map(|p| (p.parent, p.control)).collect();
    match walked.iter().zip(&replayed).position(|(a, b)| a != b) {
        None if walked.len() == replayed.len() => Ok(visits.get()),
        at => Err(format!(
            "walk {} parts, replay {}, first difference at {at:?}",
            walked.len(),
            replayed.len()
        )),
    }
}

#[test]
fn the_replay_keeps_what_the_walk_keeps_in_the_recorded_pages() {
    for (name, text, _) in RECORDED {
        if let Err(e) = replay_matches_walk(text) {
            panic!("{name}: {e}");
        }
    }
}

/// A table of `rows` rows of 8 cells, 30 DIP a row, scrolled until row `first` is at the
/// page's top: as the page reader's walk reads it, a row in view lights.
#[test]
fn a_long_table_scrolled_far_down_keeps_its_zones() {
    let area = to_rect(RENDERER, 100);
    let window = to_rect([0, 0, 1600, 1000], 100);
    for (rows, first) in [(300, 250), (1000, 950), (3000, 2900)] {
        let mut parts = vec![
            (None, DOCUMENT, RENDERER),
            (
                Some(0),
                50_036,
                [100, 80 - 30 * first, 1500, 80 + 30 * (rows - first)],
            ),
        ];
        for i in 0..rows {
            let top = 80 + 30 * (i - first);
            parts.push((Some(1), DATA_ITEM, [100, top, 1500, top + 30]));
            let row = parts.len() - 1;
            for c in 0..8 {
                let left = 100 + 175 * c;
                parts.push((Some(row), DATA_ITEM, [left, top, left + 175, top + 30]));
            }
        }
        let mut kids: Vec<Vec<usize>> = vec![Vec::new(); parts.len()];
        for (i, p) in parts.iter().enumerate() {
            if let Some(q) = p.0 {
                kids[q].push(i);
            }
        }
        let shows = |i: usize| to_rect(parts[i].2, 100).intersect(&area).is_some();
        // The walk starts above the Document, as at the renderer's window.
        let top = parts.len();
        let mut read = crate::uia::walk(
            &top,
            None,
            |&i| {
                let own = if i == top { &[0][..] } else { &kids[i][..] };
                Some(own.iter().map(|&k| Some(k)))
            },
            |&i| shows(i).then(|| (parts[i].1, to_rect(parts[i].2, 100))),
            |&i, limit, looked| {
                !shows(i)
                    && kids[i].iter().take(limit).any(|&k| {
                        *looked += 1;
                        shows(k)
                    })
            },
            || false,
        )
        .map_err(|_| "the walk failed")
        .unwrap();
        assert!(!read.truncated, "{rows} rows at {first}: cut short");
        let zones = parts_from_raw(&mut read.parts, area, &[], 100, true);
        let (tree, _) = page_tree(window, area, window, Vec::new(), zones, 100.into())
            .map_err(|_| "no page tree")
            .unwrap();
        let want = to_rect([100, 80 + 30 * 14, 1500, 80 + 30 * 15], 100);
        // The row or its cell, whichever the wheel starts at.
        let got = pick_at(&tree, to_point([700, 515], 100), 100).0;
        assert!(
            got.is_some_and(|r| (r.top, r.bottom) == (want.top, want.bottom)),
            "{rows} rows at {first}: {got:?}"
        );
    }
}
