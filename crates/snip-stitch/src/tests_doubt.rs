//! What a finished picture has wrong must have been said: pages that change while they are
//! scrolled, and [`Stitcher::doubtful`] at the end of each.

use super::*;

const W: usize = 320;
const H: usize = 600;

/// A piece of a page: its name, its height, and whether it is a picture.
#[derive(Clone, Copy)]
struct Block(u64, usize, bool);

/// Text in lines or a picture, always the same for one name.
fn ink(name: u64, x: usize, y: usize) -> [u8; 4] {
    let n = (y * 31 + x * 17 + name as usize * 97).wrapping_mul(0x9E37_79B1) >> 7;
    [n as u8, (n >> 8) as u8, (n >> 16) as u8, 255]
}

/// The page that some pieces make, 8 rows of paper between them, and where each lies.
fn page(blocks: &[Block], of: impl Fn(u64) -> u64) -> (Vec<u8>, Vec<Part>) {
    let (mut data, mut parts) = (Vec::new(), Vec::new());
    for Block(id, tall, media) in blocks.iter().copied() {
        let top = data.len() / W / 4;
        data.resize((top + tall + 8) * W * 4, 250);
        for y in 0..tall {
            for x in (30..W - 30).filter(|_| media || y % 18 < 10) {
                let at = ((top + y) * W + x) * 4;
                data[at..at + 4].copy_from_slice(&ink(of(id), x, y));
            }
        }
        parts.push(Part {
            id,
            x: 30..W as i32 - 30,
            y: top as i32..(top + tall) as i32,
            media,
        });
    }
    (data, parts)
}

fn view((page, parts): &(Vec<u8>, Vec<Part>), at: usize) -> (Vec<u8>, Guide) {
    let parts = parts.iter().cloned().map(|p| Part {
        y: p.y.start - at as i32..p.y.end - at as i32,
        ..p
    });
    let guide = Guide {
        position: at as f64,
        extent: (page.len() / W / 4 - H) as f64,
        parts: parts
            .filter(|p| p.y.end > 0 && p.y.start < H as i32)
            .collect(),
    };
    (page[at * W * 4..(at + H) * W * 4].to_vec(), guide)
}

fn push(s: &mut Stitcher, (frame, guide): (Vec<u8>, Guide)) -> Step {
    s.stood(Stood::Moment);
    let step = s.push(&frame, Some(guide.clone()));
    if step != Step::Wait && !s.in_doubt() {
        return step;
    }
    s.stood(Stood::Long);
    s.push(&frame, Some(guide))
}

fn text(ids: Range<u64>) -> Vec<Block> {
    ids.map(|id| Block(id, 80 + id as usize * 7 % 40, false))
        .collect()
}

fn same(rows: &[Box<[u8]>], from: usize, page: &[u8]) -> bool {
    let page = page.as_chunks::<{ W * 4 }>().0.iter().skip(from);
    rows.iter().zip(page).all(|(a, b)| **a == b[..])
}

/// Nothing is said of a page that stands still, nor of a feed that only grows below the view.
#[test]
fn pages_that_change_nowhere_in_view_are_in_no_doubt() {
    for grows in [0, 3] {
        let mut s = Stitcher::new(W, H, 9000).unwrap();
        for step in 0..12 {
            let sheet = page(&text(0..24 + step as u64 * grows), |id| id);
            let shot = view(&sheet, step * 130);
            assert_eq!(push(&mut s, shot.clone()), Step::Accepted(step * 130));
            assert!(!s.renew(&shot.0, &shot.1));
            assert!(!s.doubtful(), "grows {grows}, step {step}");
        }
        let (rows, cut) = s.finish_with_cut();
        assert!(same(&rows, 0, &page(&text(0..60), |id| id).0) && cut == 0);
    }
}

/// A picture of nearly a step's height loads above a paragraph, and another one below it: the
/// paragraph stands where it stood, and nothing around it tells why. It is the page's.
#[test]
fn a_paragraph_that_a_picture_pushed_back_is_not_lost() {
    for (above, first, tall, below) in [(3, 160, 250, 112), (2, 0, 120, 220)] {
        let mut before = text(0..above);
        before.push(Block(50, tall, true));
        before.push(Block(51, 62, false));
        before.extend(text(above..above + 9));
        let mut after = before.clone();
        after.insert(above as usize + 1, Block(60, 190, true));
        after.insert(above as usize + 3, Block(61, below, true));
        let (before, after) = (page(&before, |id| id), page(&after, |id| id));
        let mut s = Stitcher::new(W, H, 9000).unwrap();
        let steps = [(&before, 0), (&before, first)];
        for (sheet, at) in steps
            .into_iter()
            .chain([200, 360].map(|by| (&after, first + by)))
        {
            let step = push(&mut s, view(sheet, at));
            assert!(matches!(step, Step::Accepted(_)), "{at}");
        }
        assert!(!s.doubtful(), "the last view told that it moves");
        assert!(same(&s.finish(), 0, &after.0), "{above}");
    }
}

/// A picture loads near the top of the next view. Most of the parts lie below it and moved by
/// little, a few above it by the whole step: the picture is not passed over.
#[test]
fn a_picture_with_most_parts_below_it_is_in_the_picture() {
    let before: Vec<Block> = (0..40).map(|id| Block(id, 36, false)).collect();
    let mut after = before.clone();
    after.insert(9, Block(60, 152, true));
    let (before, after) = (page(&before, |id| id), page(&after, |id| id));
    let mut s = Stitcher::new(W, H, 9000).unwrap();
    for (sheet, at) in [(&before, 0), (&before, 160), (&after, 330), (&after, 500)] {
        assert_eq!(push(&mut s, view(sheet, at)), Step::Accepted(at));
    }
    assert!(!s.doubtful());
    assert!(same(&s.finish(), 0, &after.0));
}

/// Cards that look alike, and a picture as tall as one of them loads above the view: the rows
/// fit at two distances. The cards' own places tell which; without them nothing does.
#[test]
fn a_tie_between_two_places_is_decided_by_the_parts_or_said() {
    let cards: Vec<Block> = (0..20).map(|id| Block(id, 192, false)).collect();
    let mut after = cards.clone();
    after.insert(0, Block(90, 192, true));
    let alike = |id| if id < 20 { 7 } else { id };
    let (before, after) = (page(&cards, alike), page(&after, alike));
    for named in [true, false] {
        let mut s = Stitcher::new(W, H, 9000).unwrap();
        for (sheet, at) in [(&before, 300), (&after, 600), (&after, 800)] {
            let mut shot = view(sheet, at);
            if !named {
                shot.1.parts.clear();
            }
            assert!(matches!(push(&mut s, shot), Step::Accepted(_)), "{at}");
        }
        assert_eq!(s.doubtful(), !named);
        if named {
            assert_eq!(s.finish().len(), 300 + H);
        }
    }
}

/// An entry comes into a list of fixed length and the last one drops out, while the page
/// stands. The next view is not cut through what the picture never got: it is cut above that,
/// or has no place, which the user is told.
#[test]
fn an_entry_that_came_while_the_page_stood_doubles_no_other() {
    // The rest of the view, so that no other entry shows it was pushed down.
    let mut before = text(0..14);
    before[13].1 = 200;
    let mut after = before.clone();
    after.insert(4, Block(70, before[13].1, false));
    after.truncate(14);
    let (before, after) = (page(&before, |id| id), page(&after, |id| id));
    for step in [200, 330, 560] {
        let mut s = Stitcher::new(W, H, 9000).unwrap();
        assert_eq!(push(&mut s, view(&before, 0)), Step::Accepted(0));
        let (frame, mut guide) = view(&after, 0);
        guide.parts.clear();
        s.renew(&frame, &guide);
        let mut joins = |at| matches!(push(&mut s, view(&after, at)), Step::Accepted(_));
        let stops = [step, 700];
        let joined = stops.into_iter().take_while(|at| joins(*at)).count();
        if joined < 2 {
            assert!(step > 200, "step {step}, after {joined}");
            continue;
        }
        let doubtful = s.doubtful();
        assert!(same(&s.finish(), 0, &after.0) || doubtful, "step {step}");
        assert!(
            step > 330 || !doubtful,
            "step {step}: the cut went above it"
        );
    }
}

/// The page with some rows still grey, or faint, and no part that names them.
fn unloaded(page: &[u8], rows: Range<usize>, faint: bool) -> Vec<u8> {
    let mut page = page.to_vec();
    for b in &mut page[rows.start * W * 4..rows.end * W * 4] {
        *b = if faint {
            250 - (250 - (*b).min(250)) / 12
        } else {
            230
        };
    }
    page
}

/// What loads or fades in while the page stands comes into the picture, and what loads on the
/// way to the next view is taken from that. If only a piece of it shows there, it is said.
#[test]
fn what_loads_late_is_in_the_picture_or_said() {
    let whole = page(&text(0..24), |id| id);
    for (faint, rows, renews, right) in [
        (false, 200..420, true, true),
        (true, 200..420, true, true),
        (false, 180..260, false, true),
        (true, 180..260, false, true),
        (false, 60..260, false, false),
    ] {
        let early = (unloaded(&whole.0, rows.clone(), faint), whole.1.clone());
        let mut s = Stitcher::new(W, H, 9000).unwrap();
        let bare = |sheet, at| {
            let (frame, guide) = view(sheet, at);
            (
                frame,
                Guide {
                    parts: vec![],
                    ..guide
                },
            )
        };
        assert_eq!(push(&mut s, bare(&early, 0)), Step::Accepted(0));
        if renews {
            let (frame, guide) = bare(&whole, 0);
            assert!(s.renew(&frame, &guide), "{faint} {rows:?}");
        }
        for at in [130, 330, 560] {
            assert_eq!(push(&mut s, bare(&whole, at)), Step::Accepted(at));
        }
        let doubtful = s.doubtful();
        assert_eq!(same(&s.finish(), 0, &whole.0), right, "{faint} {rows:?}");
        assert_eq!(doubtful, !right, "{faint} {rows:?}");
    }
}

/// One of three pictures side by side loads on the way to the next view, while the others, there
/// already, still become stronger. The one that loaded is not left out for that.
#[test]
fn a_picture_that_loads_beside_others_is_in_the_picture() {
    let (mut whole, parts) = page(&text(0..24), |id| id);
    let mut early = whole.clone();
    for (y, x) in (200..400).flat_map(|y| (0..W).map(move |x| (y, x))) {
        let photo = (220..380).contains(&y) && (16..304).contains(&x) && (x - 16) % 96 < 80;
        let (now, before) = if photo {
            let now = ink(77, x, y);
            let faint = now.map(|c| 230 - (230 - c.min(230)) / 5 * 4);
            let loaded = (x - 16) / 96 != 1;
            (now, if loaded { faint } else { [230; 4] })
        } else {
            ([250; 4], [250; 4])
        };
        let at = (y * W + x) * 4;
        whole[at..at + 4].copy_from_slice(&now);
        early[at..at + 4].copy_from_slice(&before);
    }
    let (early, whole) = ((early, parts.clone()), (whole, parts));
    let mut s = Stitcher::new(W, H, 9000).unwrap();
    for (sheet, at) in [(&early, 0), (&whole, 130), (&whole, 330)] {
        assert_eq!(push(&mut s, view(sheet, at)), Step::Accepted(at));
    }
    let (doubtful, rows) = (s.doubtful(), s.finish());
    assert!(same(&rows, 0, &whole.0) && !doubtful);
}

/// A picture loads above what the last view showed, and the next view goes back for it: it shows
/// the picture and adds no row. The output lacks that picture, and it is said.
#[test]
fn a_picture_in_a_view_that_adds_nothing_is_said() {
    let before = text(0..24);
    let mut after = before.clone();
    after.insert(3, Block(60, 250, true));
    let (before, after) = (page(&before, |id| id), page(&after, |id| id));
    for (sheet, last, doubtful) in [(&before, 60, false), (&after, 300, true)] {
        let mut s = Stitcher::new(W, H, 9000).unwrap();
        for (sheet, at) in [(&before, 0), (&before, 160), (sheet, last)] {
            assert!(matches!(push(&mut s, view(sheet, at)), Step::Accepted(_)));
        }
        assert_eq!(s.doubtful(), doubtful);
    }
}
