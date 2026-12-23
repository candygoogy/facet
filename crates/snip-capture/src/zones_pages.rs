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
}

/// The recording `text` as a document node for [`edge`], and its parts, read as the page
/// reader's walk reads it ([`crate::uia`]): offscreen parts and tooltips left out with
/// their subtrees, at most [`crate::uia::MAX_ELEMENTS`] parts and
/// [`crate::uia::MAX_VISITS`] visits. With `peek`, an offscreen part one of whose first
/// [`crate::uia::PEEK`] children is on screen stays as a wrapper without bounds or type
/// (a body one viewport tall whose content overflows it), each child looked at a visit.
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
            let shows = peek
                && kids[i].iter().take(limit).any(|&k| {
                    looked += 1;
                    !offscreen(k)
                });
            visits += looked;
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
            ([930, 90], [0, 0, 1585, 98]),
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

/// The controls of `raw` (in the page or window `clip`, at `scale`) the page's overlap rules
/// take off their own chain: on screen by their ancestors alone, and at the centre of what
/// shows of them a level of the chain the wheel walks is them (or what they are one level
/// with) in the tree without the rules (no Document). Each is `lost` when no point of what
/// shows of it (a grid of 4 × 4 px cells) reaches it in the tree with the rules, and
/// `aside` when one does but not the centre; each line with both chains at the centre.
fn lost_controls(raw: &[RawPart], clip: Rect, scale: u32) -> (Vec<String>, Vec<String>) {
    let z = ZoneScale::new(scale);
    let plain: Vec<RawPart> = raw
        .iter()
        .map(|p| RawPart {
            control: if p.control == DOCUMENT {
                50_033
            } else {
                p.control
            },
            ..*p
        })
        .collect();
    let tree = |raw: &[RawPart]| {
        ZoneTree::at_scale(
            clip,
            snip_geometry::clip_parts_to_ancestors(clip, raw, z),
            z,
        )
    };
    let (ruled, bare) = (tree(raw), tree(&plain));
    let levels = |tree: &ZoneTree, p: Point| {
        let mut chain = tree.chain(p);
        let _ = ZoneLevel::default().build(&mut chain, z);
        chain
    };
    // The control itself, or what a rule left of it: its type, and its own edges but for
    // those the level before it cuts, or a band above it. Something else lying inside it
    // (a header's button over a hidden row) does not count.
    let reaches = |tree: &ZoneTree, v: Rect, control: u16, p: Point| {
        levels(tree, p).windows(2).any(|w| {
            let (o, r) = (w[0].rect, w[1].rect);
            // A wrapper with exactly its edges, or cut only at the top, merged into it.
            let same = (r.left, r.right, r.bottom) == (v.left, v.right, v.bottom);
            let piece = (same || w[1].control == control)
                && (r.left == v.left || r.left == o.left && r.left > v.left)
                && (r.right == v.right || r.right == o.right && r.right < v.right)
                && (r.bottom == v.bottom || r.bottom == o.bottom && r.bottom < v.bottom)
                && r.top >= v.top;
            r.contains(p) && (piece || z.near(&r, &v))
        })
    };
    let show = |tree: &ZoneTree, p: Point| {
        levels(tree, p)
            .iter()
            .map(|l| {
                let r = l.rect;
                format!(
                    "{:?}{} [{} {} {} {}]",
                    l.kind, l.control, r.left, r.top, r.right, r.bottom
                )
            })
            .collect::<Vec<_>>()
            .join(" > ")
    };
    // What each part's children are clipped to, by its ancestors alone.
    let mut clips: Vec<Option<Rect>> = Vec::with_capacity(raw.len());
    let (mut lost, mut aside) = (Vec::new(), Vec::new());
    for (i, part) in raw.iter().enumerate() {
        let up = match part.parent {
            None => Some(clip),
            Some(q) if q < i => clips[q],
            Some(_) => None,
        };
        let shown = up.filter(|_| !part.skip).and_then(|u| {
            if part.rect.is_empty() {
                Some(u)
            } else {
                part.rect.intersect(&u)
            }
        });
        clips.push(shown);
        let control = matches!(
            part.control,
            50_000 | 50_002
                ..=50_005 | 50_007 | 50_011 | 50_013 | 50_019 | 50_024 | 50_029 | 50_031 | 50_035
        );
        let Some(v) = shown.filter(|v| control && !part.rect.is_empty() && z.large_enough(v))
        else {
            continue;
        };
        let p = Point {
            x: v.left + (v.right - v.left) / 2,
            y: v.top + (v.bottom - v.top) / 2,
        };
        if !reaches(&bare, v, part.control, p) || reaches(&ruled, v, part.control, p) {
            continue;
        }
        let elsewhere = (v.top..v.bottom)
            .step_by(4)
            .flat_map(|y| (v.left..v.right).step_by(4).map(move |x| Point { x, y }))
            .any(|q| reaches(&ruled, v, part.control, q));
        let line = format!(
            "part {i} control {} {v:?}\n    with the rules: {}\n    without: {}",
            part.control,
            show(&ruled, p),
            show(&bare, p)
        );
        if elsewhere {
            aside.push(line);
        } else {
            lost.push(line);
        }
    }
    (lost, aside)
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
fn no_overlap_rule_takes_a_control_on_screen_off_its_chain_in_the_recorded_pages() {
    let mut out = String::new();
    for (name, text, _) in RECORDED {
        let layout = layout_with(name, text, true);
        for scale in [100, 150, 200] {
            for (reader, raw, clip) in reader_raws(&layout, scale) {
                for miss in lost_controls(&raw, clip, scale).0 {
                    let _ = writeln!(out, "{name} {scale}% {reader}: {miss}");
                }
            }
        }
    }
    assert!(out.is_empty(), "\n{out}");
}

/// [`no_overlap_rule_takes_a_control_on_screen_off_its_chain_in_the_recorded_pages`] over
/// every recording `*.tree` in `SNIP_ZONE_PAGES`; the misses into `lost.txt` there.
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
    let (mut lost, mut aside, mut replay) = (0, 0, 0);
    for path in names {
        let text = std::fs::read_to_string(&path).unwrap();
        let stem = path.file_stem().unwrap().to_string_lossy().into_owned();
        let name: &'static str = Box::leak(stem.clone().into_boxed_str());
        if let Err(e) = replay_matches_walk(&text) {
            replay += 1;
            let _ = writeln!(out, "{stem}: the replay differs from the walk: {e}");
        }
        let layout = layout_of(name, &text);
        for scale in [100, 150, 200] {
            for (reader, raw, clip) in reader_raws(&layout, scale) {
                checked += 1;
                let (gone, off) = lost_controls(&raw, clip, scale);
                lost += gone.len();
                aside += off.len();
                for miss in gone {
                    let _ = writeln!(out, "{stem} {scale}% {reader} lost: {miss}");
                }
                for miss in off {
                    let _ = writeln!(out, "{stem} {scale}% {reader} away from its centre: {miss}");
                }
            }
        }
    }
    let _ = writeln!(
        out,
        "states checked {checked}: lost {lost}, reachable only away from the centre {aside}, replays differing {replay}"
    );
    std::fs::write(dir.join("lost.txt"), &out).unwrap();
    assert_eq!((lost, replay), (0, 0), "\n{out}");
}

/// Whether [`document_of`] keeps what the page reader's walk keeps from the recording
/// `text`, read through a cache that answers as Edge did: the same parts in the same order
/// with the same parents and types.
fn replay_matches_walk(text: &str) -> Result<(), String> {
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
    let walked = crate::uia::walk(
        &0usize,
        None,
        |&i| Some(kids[i].iter().map(|&k| Some(k))),
        |&i| {
            (!offscreen(i) && rows[i][1] != 50_022).then_some((rows[i][1] as u16, Rect::default()))
        },
        |&i, limit, looked| {
            offscreen(i)
                && kids[i].iter().take(limit).any(|&k| {
                    *looked += 1;
                    !offscreen(k)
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
        None if walked.len() == replayed.len() => Ok(()),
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
        assert_eq!(replay_matches_walk(text), Ok(()), "{name}");
    }
}
