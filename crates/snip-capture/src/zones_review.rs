//! The review findings of the zones-everywhere branch as layouts, checked through both
//! readers (the page through its renderer and the whole window) at 100, 150 and 200 %:
//! what lights first, and what stays in the chain the wheel walks. Rectangles are in DIP relative to the window.

use super::*;

const SCALES: [u32; 3] = [100, 150, 200];

/// What one point of a layout must give.
struct Want {
    at: [i32; 2],
    /// The default may be any of these.
    first: Vec<[i32; 4]>,
    /// Each of these must be a level of the chain at `at`.
    reachable: Vec<[i32; 4]>,
    /// The level one step out from the default, when it matters.
    outer: Option<[i32; 4]>,
}

fn want(at: [i32; 2], first: &[[i32; 4]], reachable: &[[i32; 4]]) -> Want {
    Want {
        at,
        first: first.to_vec(),
        reachable: reachable.to_vec(),
        outer: None,
    }
}

/// Every reader of `layout` at every scale against `wants`; the misses, one per line.
fn misses(name: &str, layout: &Layout, wants: &[Want]) -> String {
    let mut out = String::new();
    for scale in SCALES {
        let raw = raw_of(layout, scale);
        let mut readers = vec![("window", window_tree(layout, &raw, scale))];
        if layout.kind == Kind::Browser {
            match page_tree_of(layout, &raw, scale) {
                Some(page) => readers.push(("page", page)),
                None => {
                    let _ = writeln!(out, "{name} {scale}%: no page reader");
                }
            }
        }
        for (reader, tree) in &readers {
            for w in wants {
                let (got, levels) = pick_at(tree, to_point(w.at, scale), scale);
                let first: Vec<Rect> = w.first.iter().map(|&r| to_rect(r, scale)).collect();
                if !got.is_some_and(|g| first.contains(&g)) {
                    let _ = writeln!(
                        out,
                        "{name} {scale}% {reader} at {:?}: first {got:?}, want one of {first:?}",
                        w.at
                    );
                }
                for &r in &w.reachable {
                    if !levels.contains(&to_rect(r, scale)) {
                        let _ = writeln!(
                            out,
                            "{name} {scale}% {reader} at {:?}: {r:?} not in the chain {levels:?}",
                            w.at
                        );
                    }
                }
                if let Some(outer) = w.outer {
                    let at = got.and_then(|g| levels.iter().position(|&l| l == g));
                    let step = at.and_then(|i| i.checked_sub(1)).map(|i| levels[i]);
                    if step != Some(to_rect(outer, scale)) {
                        let _ = writeln!(
                            out,
                            "{name} {scale}% {reader} at {:?}: one step out {step:?}, want {outer:?}",
                            w.at
                        );
                    }
                }
            }
        }
    }
    out
}

/// A browser window whose page holds `kids`.
fn browser(kids: Vec<N>) -> Layout {
    Layout {
        roots: edge(n(DOCUMENT, RENDERER, kids)),
        ..table()
    }
}

const TAB_RECT: [i32; 4] = [400, 80, 700, 133];
const TOOLBAR_ROW: [i32; 4] = [400, 80, 1000, 133];
const CLOSE: [i32; 4] = [940, 90, 980, 122];

/// A title at one end of a navigation strip, with more links beside it.
fn in_menu(title: N) -> N {
    let [x, y, r, b] = title.rect;
    let items = [10, 70, 130].map(|offset| {
        let area = [r + offset, y, r + offset + 50, b];
        n(LIST_ITEM, area, vec![leaf(LINK, area)])
    });
    let menu = n(LIST, [r + 10, y, r + 180, b], items.into());
    g([x, y, r + 200, b], vec![title, menu])
}

#[test]
fn a_compact_web_row_with_an_icon_and_a_link_lights_over_the_icon() {
    let row = [200, 190, 880, 220];
    let icon = [200, 193, 224, 217];
    let link = [240, 191, 320, 219];
    let strip = [200, 270, 980, 290];
    let logo = [200, 270, 220, 290];
    let label = [250, 272, 330, 288];
    let page = browser(vec![g(
        [100, 170, 1400, 340],
        vec![
            in_menu(g(
                row,
                vec![
                    leaf(IMAGE, icon),
                    g(link, vec![leaf(LINK, link)]),
                    leaf(TEXT, [340, 194, 400, 214]),
                ],
            )),
            // A linked logo beside a menu. The wrapper around the row is not a second row.
            g(
                [198, 268, 982, 292],
                vec![g(
                    strip,
                    vec![
                        g(
                            [200, 270, 224, 290],
                            vec![n(LINK, logo, vec![leaf(IMAGE, logo)])],
                        ),
                        // The two branches round outwards at their shared edge.
                        grp(
                            [223, 270, 980, 290],
                            vec![
                                leaf(LINK, label),
                                leaf(LINK, [350, 272, 420, 288]),
                                leaf(LINK, [440, 272, 510, 288]),
                                leaf(LINK, [530, 272, 600, 288]),
                            ],
                        ),
                    ],
                )],
            ),
        ],
    )]);
    let out = misses(
        "icon-row",
        &page,
        &[
            want([210, 204], &[row], &[icon]),
            want([266, 204], &[link], &[row]),
            want([210, 280], &[strip], &[logo]),
        ],
    );
    assert!(out.is_empty(), "\n{out}");
}

/// A column with a sticky toolbar holding a tab, and `layer` after it.
fn column(layer: N) -> Layout {
    browser(vec![g(
        [400, 80, 1000, 1000],
        vec![g(TOOLBAR_ROW, vec![leaf(TAB, TAB_RECT)]), layer],
    )])
}

/// Finding 1: the close button of a sheet or a dialog over the toolbar lights, also inside
/// a wrapper that runs past the page.
#[test]
fn a_close_button_over_a_sticky_toolbar_lights() {
    let mut out = String::new();
    for top in [60, 80] {
        let layer = g([600, top, 1000, 480], vec![leaf(BUTTON, CLOSE)]);
        let w = want([950, 105], &[CLOSE], &[CLOSE]);
        out += &misses(&format!("plain{top}"), &column(layer), &[w]);
    }
    for bottom in [600, 1020] {
        let dialog = n(WINDOW, [600, 80, 1000, 600], vec![leaf(BUTTON, CLOSE)]);
        let layer = g([600, 80, 1000, bottom], vec![dialog]);
        let w = want([950, 105], &[CLOSE], &[CLOSE]);
        out += &misses(&format!("sheet{bottom}"), &column(layer), &[w]);
    }
    assert!(out.is_empty(), "\n{out}");
}

/// Second look, blocker 2: a button in front of the toolbar, across its lower edge or
/// within it, lights whole, in a sheet, in a menu or on its own.
#[test]
fn a_button_in_front_of_the_toolbars_edge_lights_whole() {
    let mut out = String::new();
    for height in [20, 22, 32] {
        let button = [900, 133 - height / 2, 980, 133 + height / 2];
        let sheet = g([600, 80, 1000, 480], vec![leaf(BUTTON, button)]);
        let w = want([940, 133], &[button], &[]);
        out += &misses(&format!("split{height}"), &column(sheet), &[w]);
    }
    let button = [900, 90, 980, 122];
    let row = leaf(50_011, [700, 135, 1000, 168]);
    let menu = n(
        50_009,
        [700, 80, 1000, 390],
        vec![leaf(BUTTON, button), row],
    );
    let w = || want([940, 106], &[button], &[]);
    out += &misses("menu", &column(menu), &[w()]);
    out += &misses("sibling", &column(leaf(BUTTON, button)), &[w()]);
    let hero = g([0, 80, 1600, 150], vec![leaf(BUTTON, [80, 90, 155, 130])]);
    let page = browser(vec![hero, leaf(BUTTON, button)]);
    out += &misses("button-over-hero", &page, &[w()]);
    assert!(out.is_empty(), "\n{out}");
}

/// A command palette (no dialog role) over an Electron editor's title strip: its text box
/// lights, in the app's window and, as a web page, through both readers.
#[test]
fn a_palette_over_a_title_strip_lights_its_text_box() {
    let page = |y: i32| {
        vec![
            g(
                [0, y, 1600, y + 36],
                vec![leaf(BUTTON, [1462, y, 1600, y + 36])],
            ),
            g(
                [0, y + 36, 1600, 1000],
                vec![leaf(EDIT, [300, y + 71, 1600, 970])],
            ),
            grp(
                [400, y + 6, 1000, y + 350],
                vec![
                    leaf(EDIT, [410, y + 12, 990, y + 34]),
                    leaf(LIST_ITEM, [410, y + 40, 990, y + 62]),
                ],
            ),
        ]
    };
    let screen = [0, 0, 1600, 1000];
    let app = Layout {
        size: [1600, 1000],
        roots: vec![n(PANE, screen, vec![n(DOCUMENT, screen, page(0))])],
        children: vec![screen],
        ..electron()
    };
    let w = |y: i32| want([600, y + 22], &[[410, y + 12, 990, y + 34]], &[]);
    let mut out = misses("app", &app, &[w(0)]);
    out += &misses("page", &browser(page(80)), &[w(80)]);
    assert!(out.is_empty(), "\n{out}");
}

/// A dialog in a layer over the whole page, after the page's sticky header: its close
/// button, at the height of the header, lights.
#[test]
fn a_dialog_in_a_page_wide_layer_lights_over_the_sticky_header() {
    let mut out = String::new();
    let head = || {
        g(
            [0, 80, 1600, 160],
            vec![leaf(BUTTON, [1100, 90, 1300, 150])],
        )
    };
    let close = [1090, 100, 1130, 140];
    for dialog in [[450, 80, 1150, 1000], RENDERER] {
        let layer = g(RENDERER, vec![n(WINDOW, dialog, vec![leaf(BUTTON, close)])]);
        let w = want([1110, 120], &[close], &[]);
        out += &misses(&format!("{dialog:?}"), &browser(vec![head(), layer]), &[w]);
    }
    assert!(out.is_empty(), "\n{out}");
}

/// Finding 3: a consent wall short of the page's scrollbar covers the page as one that
/// spans it does; what it covers stays in the chain.
#[test]
fn a_consent_wall_short_of_the_scrollbar_still_covers_the_page() {
    let mut out = String::new();
    let link = [280, 230, 550, 270];
    for width in [1585, 1600] {
        let wall = n(
            WINDOW,
            [0, 80, width, 1000],
            vec![leaf(BUTTON, [880, 640, 1040, 680])],
        );
        let story = grp([250, 200, 810, 550], vec![leaf(LINK, link)]);
        let w = want([350, 250], &[[0, 80, width, 1000]], &[link]);
        out += &misses(&format!("wall{width}"), &browser(vec![story, wall]), &[w]);
    }
    assert!(out.is_empty(), "\n{out}");
}

/// Finding 4: a client-sized Image or Edit keeps the picture pass closed when the window's
/// own zone absorbed it, flush or inset by a DIP.
#[test]
fn a_borderless_viewer_or_editor_keeps_its_whole_content_lit() {
    let mut out = String::new();
    for top in [40, 0] {
        let mut v = viewer();
        v.roots[1].rect = [0, top, 1200, 800];
        if top == 0 {
            v.roots.remove(0);
        }
        let w = want([250, 260], &[[0, top, 1200, 800]], &[]);
        out += &misses(&format!("viewer{top}"), &v, &[w]);
    }
    for inset in [0, 1] {
        let mut v = viewer();
        v.roots.remove(0);
        v.roots[0].rect = [0, inset, 1200, 800];
        v.roots[0].control = EDIT;
        let w = want([250, 260], &[[0, 0, 1200, 800]], &[]);
        out += &misses(&format!("edit{inset}"), &v, &[w]);
    }
    assert!(out.is_empty(), "\n{out}");
}

/// Finding 5: a grid with unequal columns lights a cell, with its row one step out, as one
/// with equal columns does.
#[test]
fn a_grid_with_unequal_columns_lights_the_cell_with_its_row_one_step_out() {
    let mut out = String::new();
    for d in [0, 20] {
        let row = |y: i32| {
            g(
                [320, y, 1280, y + 80],
                [(330, 630 - d), (640, 940), (950, 1250 + d)]
                    .into_iter()
                    .map(|(l, r)| {
                        g(
                            [l, y + 8, r, y + 72],
                            vec![leaf(TEXT, [l + 10, y + 30, l + 200, y + 50])],
                        )
                    })
                    .collect(),
            )
        };
        let grid = g([320, 200, 1280, 440], vec![row(200), row(280), row(360)]);
        let mut w = want([790, 320], &[[640, 288, 940, 352]], &[]);
        w.outer = Some([320, 280, 1280, 360]);
        out += &misses(&format!("table{d}"), &browser(vec![grid]), &[w]);
    }
    assert!(out.is_empty(), "\n{out}");
}

/// Finding 6: two stacked posts sharing a border pixel are no side by side cards.
#[test]
fn stacked_posts_sharing_a_border_pixel_stay_whole() {
    let mut out = String::new();
    let tall = [400, 100, 1000, 800];
    for overlap in [0, 1] {
        let feed = g(
            [400, 100, 1000, 3000],
            vec![
                art(tall, vec![g([470, 140, 990, 220], vec![])]),
                art(
                    [400, 800 - overlap, 1000, 1100],
                    vec![g([470, 840, 990, 920], vec![])],
                ),
            ],
        );
        let w = want([700, 180], &[tall], &[]);
        out += &misses(&format!("overlap{overlap}"), &browser(vec![feed]), &[w]);
    }
    assert!(out.is_empty(), "\n{out}");
}

/// A small Document before the page in the window's tree: items of the page are told by
/// the page's own Document, so both readers light the post.
#[test]
fn a_second_document_in_the_window_leaves_the_pages_items_alone() {
    let post = [400, 100, 1000, 390];
    let posts = g(
        [400, 100, 1000, 3000],
        vec![
            art(post, vec![g([470, 140, 990, 220], vec![])]),
            art([400, 400, 1000, 700], vec![g([470, 440, 990, 520], vec![])]),
        ],
    );
    let mut l = browser(vec![posts]);
    l.roots.insert(0, leaf(DOCUMENT, [0, 0, 180, 60]));
    let mut out = String::new();
    for scale in SCALES {
        let mut raw = raw_of(&l, scale);
        // The page reader reads the renderer's own Document, not the first one.
        let page = raw
            .whole
            .iter()
            .position(|p| p.control == DOCUMENT && p.rect == to_rect(RENDERER, scale))
            .unwrap();
        raw.page = raw.whole[page..].to_vec();
        raw.page[0].parent = None;
        for r in &mut raw.page[1..] {
            r.parent = r.parent.map(|p| p - page);
        }
        let p = to_point([700, 180], scale);
        let want = Some(to_rect(post, scale));
        let trees = [
            ("window", Some(window_tree(&l, &raw, scale))),
            ("page", page_tree_of(&l, &raw, scale)),
        ];
        for (reader, tree) in trees {
            let got = tree.and_then(|t| pick_at(&t, p, scale).0);
            if got != want {
                let _ = writeln!(out, "twoDocs {scale}% {reader}: {got:?}, want {want:?}");
            }
        }
    }
    assert!(out.is_empty(), "\n{out}");
}

/// A native detail item inside another, with no table and no page: the small one keeps
/// its default.
#[test]
fn a_native_item_inside_an_item_keeps_its_own_default() {
    let mut native = form();
    native.roots = vec![n(
        DATA_ITEM,
        [100, 100, 1100, 600],
        vec![leaf(DATA_ITEM, [200, 220, 500, 280])],
    )];
    let w = want([300, 250], &[[200, 220, 500, 280]], &[]);
    let out = misses("native", &native, &[w]);
    assert!(out.is_empty(), "\n{out}");
}

/// A byline is still part of the comment with a date, a linked date or no date.
/// Links in a reply lower down do not make a menu beside the avatar.
#[test]
fn a_comment_byline_keeps_the_comment_lit() {
    let card = [200, 300, 900, 560];
    let line = [216, 312, 884, 336];
    let avatar = [216, 312, 240, 336];
    let name = [248, 314, 330, 334];
    let mut out = String::new();
    for date in [&[TEXT][..], &[LINK], &[], &[LINK, LINK]] {
        for wrapped in [false, true] {
            let mut labels = vec![leaf(LINK, name)];
            for (i, &control) in date.iter().enumerate() {
                let x = 338 + i as i32 * 90;
                labels.push(leaf(control, [x, 314, x + 82, 334]));
            }
            if wrapped {
                labels = vec![g([248, 312, 884, 336], labels)];
            }
            labels.insert(0, n(LINK, avatar, vec![leaf(IMAGE, avatar)]));
            let mut header = g(line, labels);
            if wrapped {
                header = g([210, 308, 890, 340], vec![header]);
            }
            let page = browser(vec![g(
                [180, 280, 920, 900],
                vec![g(
                    card,
                    vec![
                        header,
                        leaf(TEXT, [216, 350, 884, 480]),
                        g(
                            [216, 490, 884, 550],
                            vec![
                                leaf(LINK, [218, 500, 300, 520]),
                                leaf(LINK, [308, 500, 400, 520]),
                            ],
                        ),
                    ],
                )],
            )]);
            out += &misses(
                "byline",
                &page,
                &[
                    want([228, 324], &[card], &[avatar]),
                    want([700, 324], &[card], &[]),
                    want([500, 450], &[card], &[]),
                ],
            );
        }
    }
    assert!(out.is_empty(), "\n{out}");
}

#[test]
fn only_a_side_by_side_icon_and_link_start_a_navigation_row() {
    let row = [200, 190, 880, 230];
    let icon = [200, 194, 232, 226];
    let link = [240, 194, 320, 226];
    let cases: Vec<(&str, Vec<N>)> = vec![
        (
            "small glyph",
            vec![leaf(IMAGE, [200, 203, 214, 217]), leaf(LINK, link)],
        ),
        (
            "text between",
            vec![
                leaf(IMAGE, icon),
                leaf(TEXT, [234, 194, 252, 226]),
                leaf(LINK, [256, 194, 336, 226]),
            ],
        ),
        (
            "text first in branch",
            vec![
                leaf(IMAGE, icon),
                g(
                    [240, 192, 420, 228],
                    vec![
                        leaf(TEXT, [240, 194, 300, 226]),
                        leaf(LINK, [310, 194, 420, 226]),
                    ],
                ),
            ],
        ),
        (
            "overlapping",
            vec![leaf(IMAGE, icon), leaf(LINK, [216, 194, 320, 226])],
        ),
        (
            "link third",
            vec![
                leaf(IMAGE, icon),
                g([240, 194, 262, 226], vec![]),
                leaf(LINK, [280, 194, 360, 226]),
            ],
        ),
        (
            "two icons",
            vec![
                leaf(IMAGE, icon),
                leaf(IMAGE, [240, 194, 272, 226]),
                leaf(LINK, [280, 194, 360, 226]),
            ],
        ),
        (
            "stacked",
            vec![
                leaf(IMAGE, [200, 190, 232, 210]),
                leaf(LINK, [200, 210, 320, 230]),
            ],
        ),
    ];
    let mut out = String::new();
    let wrapped = (0..7).fold(leaf(LINK, link), |node, _| g(link, vec![node]));
    let more = [
        ("link ninth", row, vec![leaf(IMAGE, icon), wrapped]),
        (
            "square",
            [200, 190, 244, 234],
            vec![
                leaf(IMAGE, [200, 190, 222, 216]),
                leaf(LINK, [224, 190, 244, 216]),
            ],
        ),
        (
            "too short to light",
            [200, 190, 880, 208],
            vec![
                leaf(IMAGE, [200, 190, 220, 208]),
                leaf(LINK, [240, 190, 320, 208]),
            ],
        ),
    ];
    for (name, bounds, kids) in cases
        .into_iter()
        .map(|(name, kids)| (name, row, kids))
        .chain(more)
    {
        let page = browser(vec![g(
            [100, 170, 1400, 340],
            vec![in_menu(g(bounds, kids))],
        )]);
        for scale in SCALES {
            let raw = raw_of(&page, scale);
            let page_tree = page_tree_of(&page, &raw, scale).unwrap();
            for tree in [window_tree(&page, &raw, scale), page_tree] {
                let (_, levels) = pick_at(
                    &tree,
                    to_point([bounds[2] - 4, bounds[3] - 4], scale),
                    scale,
                );
                if levels.contains(&to_rect(bounds, scale)) {
                    let _ = writeln!(out, "{name} {scale}%: kept");
                }
            }
        }
    }
    assert!(out.is_empty(), "\n{out}");
}

/// The row reads the same from right to left, and next to a second row below it.
#[test]
fn mirrored_and_stacked_icon_rows_each_light() {
    let a = [200, 190, 880, 220];
    let b = [200, 220, 880, 250];
    let kids = |y: i32| {
        vec![
            leaf(IMAGE, [850, y + 3, 874, y + 27]),
            leaf(LINK, [740, y + 2, 840, y + 28]),
        ]
    };
    let page = browser(vec![g(
        [100, 170, 1400, 340],
        vec![in_menu(g(a, kids(190))), in_menu(g(b, kids(220)))],
    )]);
    let out = misses(
        "mirrored",
        &page,
        &[
            want([862, 205], &[a], &[]),
            want([862, 235], &[b], &[]),
            want([400, 235], &[b], &[]),
        ],
    );
    assert!(out.is_empty(), "\n{out}");
}

/// A badge straddling a menu row keeps every pixel, in either source order.
#[test]
fn a_control_partly_under_an_icon_row_stays_reachable() {
    let line = [216, 312, 884, 336];
    let badge = [800, 324, 860, 348];
    for before in [true, false] {
        let mut kids = vec![
            leaf(BUTTON, badge),
            in_menu(g(
                line,
                vec![
                    leaf(IMAGE, [216, 312, 240, 336]),
                    leaf(LINK, [248, 314, 330, 334]),
                ],
            )),
            leaf(TEXT, [216, 360, 884, 540]),
        ];
        if !before {
            kids.swap(0, 1);
        }
        let page = browser(vec![g([180, 280, 1120, 900], kids)]);
        let out = misses(
            "badge",
            &page,
            &[
                want([830, 342], &[badge], &[badge]),
                want([830, 330], &[badge], &[badge]),
            ],
        );
        assert!(out.is_empty(), "\n{out}");
    }
}

#[test]
fn dialog_rows_stay_inside_the_dialog_over_a_deeper_column() {
    // The column holds the dialog's body, but is too narrow for the dialog.
    let column = g(
        [10, 100, 1140, 1000],
        vec![g([20, 120, 1130, 1000], vec![])],
    );
    let dialog = [450, 80, 1150, 1000];
    let row = [498, 530, 1102, 554];
    let message = [498, 250, 1102, 314];
    let body = g(
        [474, 164, 1126, 992],
        vec![
            g(message, vec![leaf(TEXT, [522, 263, 1066, 300])]),
            n(LIST, [498, 530, 1102, 650], vec![leaf(LIST_ITEM, row)]),
        ],
    );
    let link = leaf(LINK, [997, 104, 1102, 144]);
    let sheet = g(dialog, vec![n(WINDOW, dialog, vec![link, body])]);
    let floating = [1070, 88, 1134, 128];
    let page = browser(vec![column, sheet, leaf(BUTTON, floating)]);
    let checks = [
        want([950, 540], &[row], &[dialog]),
        want([510, 270], &[message], &[dialog]),
        want([1090, 110], &[floating], &[dialog]),
    ];
    let out = misses("dialog", &page, &checks);
    assert!(out.is_empty(), "\n{out}");
}

#[test]
fn a_short_dialog_paragraph_keeps_its_label_on_the_wheel() {
    let paragraph = [498, 838, 1102, 878];
    let text = [498, 839, 1058, 876];
    let line = [498, 658, 1102, 678];
    let line_text = [498, 659, 1010, 676];
    let body = [474, 164, 1126, 992];
    let above = [498, 722, 1102, 822];
    let flush = [498, 590, 1102, 630];
    let inset = [499, 591, 1101, 629];
    let contents = || {
        g(
            body,
            vec![
                g(flush, vec![leaf(TEXT, inset)]),
                g(line, vec![leaf(TEXT, line_text)]),
                g(above, vec![]),
                g(paragraph, vec![leaf(TEXT, text)]),
            ],
        )
    };
    let dialog = n(WINDOW, [450, 80, 1150, 1000], vec![contents()]);
    let mut out = misses(
        "dialog",
        &browser(vec![dialog]),
        &[
            want([670, 870], &[paragraph], &[body, text]),
            want([670, 670], &[body], &[line_text]),
            want([670, 610], &[body], &[inset]),
            want([1090, 830], &[above], &[above]),
        ],
    );
    out += &misses(
        "plain",
        &browser(vec![contents()]),
        &[want([670, 870], &[body], &[text])],
    );
    assert!(out.is_empty(), "\n{out}");
}
