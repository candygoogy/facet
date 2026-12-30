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
pub(super) struct Part {
    pub parent: i32,
    pub control: u16,
    /// Its row in the recording.
    pub row: usize,
}

fn recorded_rect(v: &[i64]) -> [i32; 4] {
    if v[4] >= v[6] || v[5] >= v[7] {
        return [0; 4];
    }
    let down = |h: i64| (h as f64 / 100.0).floor() as i32;
    let up = |h: i64| (h as f64 / 100.0).ceil() as i32;
    [
        down(v[4]),
        down(v[5]) + RENDERER[1],
        up(v[6]),
        up(v[7]) + RENDERER[1],
    ]
}

/// The recording `text` as a document node for [`edge`], and its parts, read as the page
/// reader's walk reads it ([`crate::uia`]): offscreen parts, tiny boxes and tooltips left out with
/// their subtrees, at most [`crate::uia::MAX_ELEMENTS`] parts and
/// [`crate::uia::MAX_VISITS`] visits. With `peek`, an offscreen Group under a Document or
/// under another such wrapper, one of whose first [`crate::uia::PEEK`] children is on screen
/// with bounds, stays as a wrapper without bounds or type (a body one viewport tall whose
/// content overflows it), each child looked at a visit, [`crate::uia::PEEKS`] in all.
pub(super) fn document_of(text: &str, peek: bool, scale: u32) -> (N, Vec<Part>) {
    use crate::uia::{MAX_ELEMENTS, MAX_VISITS, PEEK, PEEKS};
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
    let (mut visits, mut peeks) = (0usize, PEEKS);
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
            let limit = PEEK.min(peeks).min(MAX_VISITS - visits);
            let mut looked = 0;
            let up = parent as usize;
            let shows = peek
                && control == 50_026
                && (up == 0 || wrapper[up] || rows[up][1] == 50_030)
                && kids[i].iter().take(limit).any(|&k| {
                    looked += 1;
                    on_screen(&rows[k])
                });
            visits += looked;
            peeks -= looked;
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
        let rect = if structure { [0; 4] } else { recorded_rect(v) };
        let bounds = to_rect(rect, scale);
        if i > 0
            && control != PANE
            && !bounds.is_empty()
            && !snip_geometry::zone_large_enough(&bounds)
        {
            kept.push(None);
            continue;
        }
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

pub(super) fn layout_of(name: &'static str, text: &str, scale: u32) -> Layout {
    let peek = std::env::var_os("SNIP_ZONE_WALK").is_some_and(|v| v == "peek");
    layout_with(name, text, peek, scale)
}

fn layout_with(name: &'static str, text: &str, peek: bool, scale: u32) -> Layout {
    let (doc, _) = document_of(text, peek, scale);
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
    let back = |v: i32, o: i32| rescale(v - o, scale, 100);
    [
        back(r.left, ORIGIN[0]),
        back(r.top, ORIGIN[1]) - RENDERER[1],
        back(r.right, ORIGIN[0]),
        back(r.bottom, ORIGIN[1]) - RENDERER[1],
    ]
}

#[test]
fn distant_recorded_edges_scale_without_wrapping() {
    // Tall scroll areas in recorded pages exceed 16 million DIP.
    assert_eq!(px(16_777_318, 150), 25_165_977);
    assert_eq!(px(-16_777_319, 150), -25_165_979);

    let page = [-16_777_319, -16_777_318, 16_777_318, 16_777_319];
    let [l, t, r, b] = page;
    let rect = to_rect([l, t + RENDERER[1], r, b + RENDERER[1]], 200);
    assert_eq!(page_dip(rect, 200), page);
}

fn write_levels(out: &mut String, tree: &ZoneTree, p: Point, scale: u32, first: bool) -> ZoneLevel {
    let mut chain = tree.chain(p);
    let mut level = ZoneLevel::default();
    let pick = level.build_for_hover(&mut chain, ZoneScale::new(scale), p, first);
    level.expand_wheel(tree, p, ZoneScale::new(scale), &mut chain);
    let at = pick.and_then(|z| chain.iter().position(|c| c.rect == z.rect));
    let _ = write!(out, "{}", at.map_or(-1, |a| a as i32));
    for z in &chain {
        let r = page_dip(z.rect, scale);
        let _ = write!(out, " {} {} {} {} {}", r[0], r[1], r[2], r[3], z.control);
    }
    level
}

/// Every recording `*.tree` in `SNIP_ZONE_PAGES` through both readers at 100, 150 and 200 %:
/// for each point of a 20 DIP grid, the default level's index and the chain (page DIP and
/// control), into `<name>.<scale>.out`, and the read times into `times.txt`.
/// Set `SNIP_ZONE_FIRST_LIGHT=1` for settled first picks. The 5 DIP move
/// follows each pick, including a list chosen between rows.
#[test]
#[ignore = "offline measurement: reads recorded pages from SNIP_ZONE_PAGES"]
fn zone_pages() {
    let Some(dir) = std::env::var_os("SNIP_ZONE_PAGES") else {
        return;
    };
    let dir = Path::new(&dir);
    let first = std::env::var_os("SNIP_ZONE_FIRST_LIGHT").is_some_and(|v| v == "1");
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
        for scale in [100, 150, 200] {
            let layout = layout_of(name, &text, scale);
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
                    let mut level = write_levels(&mut out, &page, p, scale, first);
                    out.push_str(" |");
                    write_levels(&mut out, &whole, p, scale, first);
                    // A small move: the page reader's pick 5 DIP right and down.
                    let q = to_point([at[0] + 5, at[1] + 5], scale);
                    let mut chain = page.chain(q);
                    match level.build_for_hover(&mut chain, ZoneScale::new(scale), q, false) {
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
const RECORDED: [Recorded; 5] = [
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
            ([730, 690], [424, 659, 1176, 774]),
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
            ([1430, 150], [17, 0, 1583, 920]),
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
        for scale in [100, 150, 200] {
            let layout = layout_with(name, text, true, scale);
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

#[test]
fn the_wheel_reaches_links_and_the_first_row_inside_a_placed_dialog_body() {
    let text = include_str!("zones_pages/video-consent-dialog.tree");
    for scale in [100, 150, 200] {
        let layout = layout_with("video-consent-dialog", text, true, scale);
        let raw = raw_of(&layout, scale);
        for tree in [
            page_tree_of(&layout, &raw, scale).unwrap(),
            window_tree(&layout, &raw, scale),
        ] {
            for ([x, y], [l, t, r, b]) in [
                ([610, 210], [588, 202, 710, 222]),
                ([570, 270], [546, 258, 596, 278]),
                ([550, 310], [498, 294, 1102, 318]),
            ] {
                let p = to_point([x, y + RENDERER[1]], scale);
                let want = to_rect([l, t + RENDERER[1], r, b + RENDERER[1]], scale);
                assert!(reaches(&tree, want, p, scale), "{scale}% {x},{y}");
            }
        }
    }
}

fn check_overlap(text: &str, at: [i32; 2], wanted: &[[i32; 4]]) {
    for scale in [100, 150, 200] {
        let layout = layout_with("overlap", text, true, scale);
        let raw = raw_of(&layout, scale);
        for tree in [
            page_tree_of(&layout, &raw, scale).unwrap(),
            window_tree(&layout, &raw, scale),
        ] {
            let p = to_point([at[0], at[1] + RENDERER[1]], scale);
            for &[l, t, r, b] in wanted {
                let want = to_rect([l, t + RENDERER[1], r, b + RENDERER[1]], scale);
                assert!(reaches(&tree, want, p, scale), "{scale}% {want:?}");
            }
        }
    }
}

#[test]
fn wheel_keeps_both_the_header_tab_and_the_crossing_posts_button() {
    // Swapping the two paint orders leaves exactly the same numeric tree.
    check_overlap(
        "-1 50030 16 0 0 0 160000 92000
          0 50026  0 0 0 0 160000 8800
          1 50019 16 0 16000 1200 34000 7200
          0 50026  2 0 20000 2000 36400 38000
          3 50000 16 0 21000 3000 28000 7000",
        [230, 50],
        &[[160, 12, 340, 72], [210, 30, 280, 70]],
    );
}

#[test]
fn wheel_reaches_a_link_extending_above_the_map() {
    check_overlap(
        "-1 50030 16 0 0 0 160000 92000
          0 50026  2 0 0 5500 35000 48500
          1 50005 16 0 30400 6300 34200 9700
          0 50026  2 0 0 6500 160000 92000
          3 50000 16 0 150000 12000 154000 16000",
        [310, 70],
        &[[304, 63, 342, 97]],
    );
}

#[test]
fn wheel_reaches_a_post_below_a_layer_even_with_an_offscreen_body() {
    check_overlap(
        "-1 50030 16 0 0 0 160000 92000
          0 50026  3 0 0 -138000 160000 -46000
          1 50026  0 0 91000 0 149000 220000
          2 50026  0 0 95000 69000 147000 89000
          3 50020  0 0 97000 80000 144000 83500
          1 50026  0 0 1000 1000 159000 87600",
        [1250, 760],
        &[[950, 690, 1470, 890]],
    );
}

/// Whether a level of the chain the wheel walks at `p` is `v` whole (or one level with it).
fn reaches(tree: &ZoneTree, v: Rect, p: Point, scale: u32) -> bool {
    let z = ZoneScale::new(scale);
    let mut chain = tree.chain(p);
    let mut level = ZoneLevel::default();
    level.build(&mut chain, z);
    level.expand_wheel(tree, p, z, &mut chain);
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

/// The controls Chromium paints on top somewhere on the 20 DIP grid of `hits` (recorded
/// parts by grid point, in the rows of the recording) that no such point reaches whole.
fn painted_but_lost(
    raw: &[RawPart],
    rows: &[usize],
    hits: &[Vec<i64>],
    clip: Rect,
    scale: u32,
) -> Vec<usize> {
    let z = ZoneScale::new(scale);
    let mut parts = snip_geometry::clip_parts_to_ancestors(clip, raw, z);
    crate::uia::filter_web_groups(&mut parts, &[], scale);
    let tree = ZoneTree::at_scale(clip, parts, z);
    let shown = shown_parts(raw, clip);
    // Per control: whether it was reached.
    let mut seen: std::collections::BTreeMap<usize, bool> = Default::default();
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
            *seen.entry(i).or_default() |= reaches(&tree, v, p, scale);
        }
    }
    seen.into_iter()
        .filter_map(|(i, got)| (!got).then_some(i))
        .collect()
}

/// Every recording `*.tree` in `SNIP_ZONE_PAGES`: the walk's visits, whether the replay
/// follows it, and where its `*.hit` is there, the controls Chromium paints that no point
/// reaches; into `lost.txt` there.
#[test]
#[ignore = "offline measurement: reads recorded pages from SNIP_ZONE_PAGES"]
fn zone_pages_reach_what_is_painted() {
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
    let mut out = String::new();
    let (mut painted, mut replay, mut visits) = (0, 0, 0);
    for path in names {
        let text = std::fs::read_to_string(&path).unwrap();
        let stem = path.file_stem().unwrap().to_string_lossy().into_owned();
        let name: &'static str = Box::leak(stem.clone().into_boxed_str());
        for scale in [100, 150, 200] {
            match replay_matches_walk(&text, scale) {
                // Keep the visit total comparable with the original 100% walk.
                Ok(n) if scale == 100 => visits += n,
                Ok(_) => {}
                Err(e) => {
                    replay += 1;
                    let _ = writeln!(
                        out,
                        "{stem} {scale}%: the replay differs from the walk: {e}"
                    );
                }
            }
        }
        let Ok(hits) = std::fs::read_to_string(path.with_extension("hit")) else {
            continue;
        };
        let hits: Vec<Vec<i64>> = hits
            .lines()
            .map(|l| l.split_whitespace().map(|s| s.parse().unwrap()).collect())
            .collect();
        for scale in [100, 150, 200] {
            let rows: Vec<usize> = document_of(&text, true, scale)
                .1
                .iter()
                .map(|p| p.row)
                .collect();
            let layout = layout_with(name, &text, true, scale);
            let raw = raw_of(&layout, scale).page;
            assert_eq!(rows.len(), raw.len(), "{stem}");
            let clip = to_rect(layout.children[0], scale);
            for i in painted_but_lost(&raw, &rows, &hits, clip, scale) {
                painted += 1;
                let (r, control) = (page_dip(raw[i].rect, scale), raw[i].control);
                let _ = writeln!(
                    out,
                    "{stem} {scale}% painted but lost: row {} control {control} {r:?}",
                    rows[i]
                );
            }
        }
    }
    let _ = writeln!(
        out,
        "painted but lost {painted}, replays differing {replay}, visits {visits}"
    );
    std::fs::write(dir.join("lost.txt"), &out).unwrap();
    assert_eq!(replay, 0, "\n{out}");
}

/// Whether [`document_of`] keeps what the page reader's walk keeps from the recording
/// `text`, read through a cache that answers as Edge did: the same parts in the same order
/// with the same parents and types. Gives the walk's visits.
fn replay_matches_walk(text: &str, scale: u32) -> Result<usize, String> {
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
        |&i, check_offscreen| {
            visits.set(visits.get() + 1);
            if offscreen(i) {
                if check_offscreen && rows[i][1] == 50_026 {
                    crate::uia::ReadPart::OffscreenGroup
                } else {
                    crate::uia::ReadPart::Skip
                }
            } else if rows[i][1] == 50_022 {
                crate::uia::ReadPart::Skip
            } else {
                crate::uia::web_part(rows[i][1] as u16, to_rect(recorded_rect(&rows[i]), scale))
            }
        },
        |&k| {
            visits.set(visits.get() + 1);
            on_screen(&rows[k])
        },
        || false,
    )
    .map_err(|_| "the walk failed".to_string())?;
    let walked: Vec<(i32, u16)> = walked
        .parts
        .iter()
        .map(|p| (p.parent.map_or(0, |q| q as i32 + 1), p.control))
        .collect();
    let (_, parts) = document_of(text, true, scale);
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
        for scale in [100, 150, 200] {
            if let Err(e) = replay_matches_walk(text, scale) {
                panic!("{name} {scale}%: {e}");
            }
        }
    }
}

/// One part of a made-up page for [`walked`]: its parent, type, bounds in DIP and whether
/// its provider calls it offscreen.
type Made = (Option<usize>, u16, [i32; 4], bool);

/// `parts` (the first is the Document) as the page reader's walk reads them at `scale`: the
/// tree of what it keeps, and the visits.
fn walked(parts: &[Made], scale: u32) -> (ZoneTree, usize) {
    let area = to_rect(RENDERER, scale);
    let bounds = |r: [i32; 4]| {
        if r == [0; 4] {
            Rect::default()
        } else {
            to_rect(r, scale)
        }
    };
    let mut kids: Vec<Vec<usize>> = vec![Vec::new(); parts.len()];
    for (i, p) in parts.iter().enumerate() {
        if let Some(q) = p.0 {
            kids[q].push(i);
        }
    }
    // The walk starts above the Document, as at the renderer's window.
    let top = parts.len();
    let visits = std::cell::Cell::new(0);
    let mut read = crate::uia::walk(
        &top,
        None,
        |&i| {
            let own = if i == top { &[0][..] } else { &kids[i][..] };
            Some(own.iter().map(|&k| Some(k)))
        },
        |&i, check_offscreen| {
            visits.set(visits.get() + 1);
            let (_, control, rect, off) = parts[i];
            if off {
                if check_offscreen && control == 50_026 {
                    crate::uia::ReadPart::OffscreenGroup
                } else {
                    crate::uia::ReadPart::Skip
                }
            } else {
                crate::uia::web_part(control, bounds(rect))
            }
        },
        |&i| {
            visits.set(visits.get() + 1);
            !parts[i].3 && parts[i].2 != [0; 4]
        },
        || false,
    )
    .map_err(|_| "the walk failed")
    .unwrap();
    let zones = parts_from_raw(&mut read.parts, area, &[], scale, true);
    let tree = ZoneTree::at_scale(area, zones, ZoneScale::new(scale));
    (tree, visits.get())
}

#[test]
fn a_tiny_label_in_an_empty_section_cannot_turn_its_neighbour_into_a_post() {
    let panel = [330, 220, 800, 310];
    let section = [300, 160, 900, 440];
    let mut parts = vec![
        (None, DOCUMENT, RENDERER, false),
        (Some(0), snip_geometry::LAYOUT_GROUP, section, false),
        (Some(1), snip_geometry::LAYOUT_GROUP, panel, false),
        (Some(2), TEXT, [350, 230, 680, 250], false),
        (
            Some(0),
            snip_geometry::LAYOUT_GROUP,
            [300, 460, 900, 740],
            false,
        ),
    ];
    for scale in [100, 150, 200] {
        let lit =
            |parts: &[Made]| pick_at(&walked(parts, scale).0, to_point([510, 270], scale), scale).0;
        assert_eq!(lit(&parts), Some(to_rect(panel, scale)));
        parts.push((Some(4), TEXT, [310, 470, 312, 472], false));
        assert_eq!(lit(&parts), Some(to_rect(panel, scale)));
        // A second section with real content still makes a pair.
        parts[5].2 = [310, 470, 610, 490];
        assert_eq!(lit(&parts), Some(to_rect(section, scale)));
        parts.pop();
    }
}

#[test]
fn tiny_web_parts_leave_room_for_a_link_and_its_clipped_label() {
    let link = [330, 220, 612, 262];
    let mut parts = vec![(None, DOCUMENT, RENDERER, false)];
    for _ in 0..crate::uia::MAX_ELEMENTS {
        parts.push((Some(0), BUTTON, [310, 470, 312, 472], false));
    }
    let wrapper = parts.len();
    parts.push((Some(0), 50_026, [0; 4], false));
    parts.push((Some(wrapper), LINK, link, false));
    parts.push((Some(wrapper + 1), TEXT, [350, 230, 680, 250], false));
    for scale in [100, 150, 200] {
        let (tree, visits) = walked(&parts, scale);
        assert_eq!(visits, parts.len());
        let (lit, levels) = pick_at(&tree, to_point([510, 240], scale), scale);
        assert_eq!(lit, Some(to_rect(link, scale)));
        assert!(levels.contains(&to_rect([350, 230, 612, 250], scale)));
    }
}

/// `rows` rows of 8 links, 30 DIP a row, scrolled until row `first` is at the page's top,
/// under `list` in the Document or right under the Document.
fn long_list(rows: i32, first: i32, row: u16, list: Option<u16>) -> Vec<Made> {
    let mut parts: Vec<Made> = vec![(None, DOCUMENT, RENDERER, false)];
    if let Some(list) = list {
        let bounds = [100, 80 - 30 * first, 1500, 80 + 30 * (rows - first)];
        parts.push((Some(0), list, bounds, false));
    }
    let holder = parts.len() - 1;
    for i in 0..rows {
        let top = 80 + 30 * (i - first);
        let off = !(80..1000).contains(&top);
        parts.push((Some(holder), row, [100, top, 1500, top + 30], off));
        let row = parts.len() - 1;
        for c in 0..8 {
            let left = 100 + 175 * c;
            parts.push((Some(row), LINK, [left, top, left + 175, top + 30], off));
        }
    }
    parts
}

/// A long list scrolled far down keeps its zones, in a Table and right under the Document,
/// and the walk spends its allowance of looks above the plain visits at most.
#[test]
fn a_long_list_scrolled_far_down_keeps_its_zones() {
    for (rows, first) in [(300, 250), (1000, 950), (3000, 2900)] {
        for list in [None, Some(TABLE)] {
            for row in [DATA_ITEM, 50_026] {
                let parts = long_list(rows, first, row, list);
                // The Document, the Table, each row, and the links of those in view.
                let shown = parts[1..].iter().filter(|p| p.1 == LINK && !p.3).count();
                let plain = 1 + usize::from(list.is_some()) + rows as usize + shown;
                for scale in [100, 150, 200] {
                    let name = format!("{rows} rows of {row} at {first} in {list:?}, {scale} %");
                    let (tree, visits) = walked(&parts, scale);
                    assert!(
                        visits <= plain + crate::uia::PEEKS,
                        "{name}: {visits} visits, {plain} without looks"
                    );
                    let lit = pick_at(&tree, to_point([700, 515], scale), scale).0;
                    let link = to_rect([625, 500, 800, 530], scale);
                    assert_eq!(lit, Some(link), "{name}");
                }
            }
        }
    }
}

/// An offscreen body whose content is in view is read through, also after offscreen Groups
/// with nothing in view; a hidden toolbar is not, so the bounds its link had in the past
/// stay off the button in view.
#[test]
fn only_an_offscreen_group_is_read_through() {
    let (button, stale) = ([640, 320, 780, 366], [610, 305, 730, 390]);
    let at = [700, 340];
    for scale in [100, 150, 200] {
        for before in [0, 7] {
            let mut parts: Vec<Made> = vec![(None, DOCUMENT, RENDERER, false)];
            for _ in 0..before {
                parts.push((Some(0), 50_026, [0, -900, 1600, -840], true));
                let group = parts.len() - 1;
                for _ in 0..16 {
                    parts.push((Some(group), LINK, [0, -900, 90, -840], true));
                }
            }
            parts.push((Some(0), 50_026, [0, -920, 1600, 0], true));
            let body = parts.len() - 1;
            parts.push((Some(body), LINK, button, false));
            let tree = walked(&parts, scale).0;
            let lit = pick_at(&tree, to_point(at, scale), scale).0;
            assert_eq!(lit, Some(to_rect(button, scale)), "body, {before} before");
        }
        // UI Automation's bars, and a list.
        for bar in [
            50_021, 50_010, 50_017, 50_018, 50_037, 50_040, 50_009, 50_008,
        ] {
            let parts = [
                (None, DOCUMENT, RENDERER, false),
                (Some(0), BUTTON, button, false),
                (Some(0), bar, [0; 4], true),
                (Some(2), LINK, stale, false),
            ];
            let tree = walked(&parts, scale).0;
            let lit = pick_at(&tree, to_point(at, scale), scale).0;
            assert_eq!(lit, Some(to_rect(button, scale)), "bar {bar}");
        }
    }
}
