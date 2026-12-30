//! Zones in Rectangle mode: the window under the pointer, its child windows and its UI
//! Automation parts, nested by containment. A hover lights one zone of the chain under the
//! pointer. The default favors a complete row over a row-wide action inside it.
//! The wheel steps one level larger or smaller.

use crate::rect::{Point, Rect};

/// Where a zone comes from. The order puts broader containers before finer parts so a
/// window keeps its kind when a full-window child or part collapses into it, while among
/// nested non-window zones that are one level ([`ZoneScale::near`]) the inner kind wins
/// unless it is just a text label.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ZoneKind {
    /// A top-level window's visible frame.
    Window,
    /// A child window (`EnumChildWindows`).
    Child,
    /// A UI Automation element of the window.
    Part,
    /// An empty box a page keeps over itself for what it may show there, such as pop-up
    /// messages ([`clip_parts_to_ancestors`] finds it). It nests as a [`ZoneKind::Part`]
    /// does; where it would light itself, what is under it lights
    /// ([`ZoneTree::chain_into`]).
    Layer,
    /// What [`clip_parts_to_ancestors`] put under something else: a page under a dialog. Never the default, it nests
    /// only under what holds it and walks last, so the wheel still reaches it from a point
    /// on it.
    Covered,
}

/// Minimum width and height of a zone a worker offers (and of an occluded zone), in pixels:
/// a cheap pre-filter, [`ZoneScale`] sets the floor of the levels in DIP.
pub const MIN_ZONE_SIDE_PX: u32 = 6;

/// Minimum area of a zone a worker offers (and of an occluded zone), in pixels squared
/// (12 × 12).
pub const MIN_ZONE_AREA_PX: u64 = 12 * 12;

/// Nested levels whose four edges each differ by at most this many pixels are always one
/// level, at any scale and size ([`ZoneScale::near`] allows more).
pub const NEAR_RECT_PX: u32 = 2;

/// Every level below the window is at least this many DIP on each side. A gap or padding
/// band of a parent within this distance of one of its children is no target of its own
/// either: it belongs to the nearest child ([`ZoneTree::chain_into`]).
pub const MIN_LEVEL_SIDE_DIP: u32 = 12;

/// A first hover this close to a list row still aims at the row. Beyond
/// that rim, the list itself can light between rows.
const ROW_EDGE_DIP: u32 = 2;

/// Nested levels whose four edges each differ by at most this many DIP, and by at most
/// [`NEAR_LEVEL_PERCENT`] of the outer one's shorter side, are one level.
pub const NEAR_LEVEL_DIP: u32 = 6;

/// See [`NEAR_LEVEL_DIP`].
pub const NEAR_LEVEL_PERCENT: u32 = 4;

/// The default level is at least this many DIP on its shorter side...
pub const DEFAULT_LEVEL_SIDE_DIP: u32 = 20;

/// ...except a bar ([`is_bar`]), a whole part of its window at whatever height Windows
/// gives it: a classic menu bar is one pixel under [`DEFAULT_LEVEL_SIDE_DIP`] at every
/// scale (`SM_CYMENU` less its bottom line).
pub const BAR_LEVEL_SIDE_DIP: u32 = 16;

/// The smallest side, in DIP, of a web Group a page reader keeps as a zone: smaller ones
/// are a page's text runs and spacers, not targets.
pub const WEB_GROUP_SIDE_DIP: u32 = 48;

/// The widest vertical scrollbar, in DIP, a Document's bounds take in beside its content
/// (Windows' classic one is 17).
const SCROLLBAR_DIP: u32 = 20;

/// A 32 × 32 DIP action, such as a browser toolbar button, can light.
pub const DEFAULT_LEVEL_AREA_DIP2: u64 = 1_024;
/// Keep small images and decorative containers on the wheel.
const CONTENT_AREA_DIP2: u64 = 1_800;

/// A web Group outside UI Automation's control view: a plain `div` that only lays out its
/// contents. Readers report it inside a page's Document only; [`Zone::name`] calls it a
/// Group like any other.
pub const LAYOUT_GROUP: u16 = 51_026;

/// A Group that is one item of a repeating list in a page (a post, a card, a row): one of
/// its equal siblings ([`clip_parts_to_ancestors`] marks it). [`Zone::name`] calls it a
/// Group like any other.
pub const ITEM_GROUP: u16 = 52_026;

/// A block of wrapped text in a web dialog. Its layout box is a target in
/// its own right, even when shorter than the cutoff for generic Groups.
/// Its Text child remains a separate wheel level.
const DIALOG_PARAGRAPH: u16 = 53_026;

/// The wheel can reach this picture separately from its padded tile
/// and its inline link. See [`is_inline_picture`].
const INLINE_PICTURE: u16 = 51_006;

/// A field whose control is too narrow to supply a level of its own.
const COMPACT_FIELD: u16 = 54_026;

/// True for UI Automation's Group (`UIA_GroupControlTypeId`) and the web Groups
/// [`LAYOUT_GROUP`], [`ITEM_GROUP`] and compact input rows.
pub fn is_group(control: u16) -> bool {
    matches!(control, 50_026 | LAYOUT_GROUP | ITEM_GROUP | COMPACT_FIELD)
}

/// True when `r` is large enough for a worker to offer: at least [`MIN_ZONE_SIDE_PX`] px on
/// each side and at least [`MIN_ZONE_AREA_PX`] px² in area.
pub fn zone_large_enough(r: &Rect) -> bool {
    r.width() >= MIN_ZONE_SIDE_PX && r.height() >= MIN_ZONE_SIDE_PX && area(r) >= MIN_ZONE_AREA_PX
}

/// The level rules at one display scale, in physical pixels, worked out once per scale with
/// integer math: the floor of every level, when nested levels are one, and which level is
/// the default.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ZoneScale {
    /// [`MIN_LEVEL_SIDE_DIP`], rounded up.
    min_side_px: u32,
    /// [`NEAR_LEVEL_DIP`], rounded down.
    near_px: u32,
    /// Two DIP around a list row still belong to that row on first light.
    row_edge_px: u32,
    /// [`DEFAULT_LEVEL_SIDE_DIP`], rounded up.
    default_side_px: u32,
    /// [`BAR_LEVEL_SIDE_DIP`], rounded up.
    bar_side_px: u32,
    /// [`DEFAULT_LEVEL_AREA_DIP2`], rounded up.
    default_area_px: u64,
    content_area_px: u64,
    /// [`WEB_GROUP_SIDE_DIP`], rounded up.
    group_side_px: u32,
    /// [`SCROLLBAR_DIP`], rounded up.
    scrollbar_px: u32,
}

impl ZoneScale {
    /// The rules at Windows' display scale `scale_percent` (100 is 96 DPI; 0 reads as 100).
    pub const fn new(scale_percent: u32) -> ZoneScale {
        let s = if scale_percent == 0 {
            100
        } else {
            scale_percent as u64
        };
        ZoneScale {
            min_side_px: (MIN_LEVEL_SIDE_DIP as u64 * s).div_ceil(100) as u32,
            near_px: (NEAR_LEVEL_DIP as u64 * s / 100) as u32,
            row_edge_px: (ROW_EDGE_DIP as u64 * s).div_ceil(100) as u32,
            default_side_px: (DEFAULT_LEVEL_SIDE_DIP as u64 * s).div_ceil(100) as u32,
            bar_side_px: (BAR_LEVEL_SIDE_DIP as u64 * s).div_ceil(100) as u32,
            default_area_px: (DEFAULT_LEVEL_AREA_DIP2 * s * s).div_ceil(100 * 100),
            content_area_px: (CONTENT_AREA_DIP2 * s * s).div_ceil(100 * 100),
            group_side_px: (WEB_GROUP_SIDE_DIP as u64 * s).div_ceil(100) as u32,
            scrollbar_px: (SCROLLBAR_DIP as u64 * s).div_ceil(100) as u32,
        }
    }

    /// True when a web Group of bounds `r` is kept as a zone: at least
    /// [`WEB_GROUP_SIDE_DIP`] on each side.
    pub fn group_kept(&self, r: &Rect) -> bool {
        r.width().min(r.height()) >= self.group_side_px
    }

    /// True when `r` may be a level below the window: at least [`MIN_LEVEL_SIDE_DIP`] on
    /// each side.
    pub fn large_enough(&self, r: &Rect) -> bool {
        r.width() >= self.min_side_px && r.height() >= self.min_side_px
    }

    /// True when nested levels `outer` and `inner` are one: each edge differs by at most
    /// [`NEAR_LEVEL_DIP`] and [`NEAR_LEVEL_PERCENT`] of `outer`'s shorter side, or by
    /// [`NEAR_RECT_PX`] whatever their size.
    pub fn near(&self, outer: &Rect, inner: &Rect) -> bool {
        near_within(self.near_px, outer, inner)
    }

    /// True when `z` may be the default level: its shorter side at least
    /// [`DEFAULT_LEVEL_SIDE_DIP`] ([`BAR_LEVEL_SIDE_DIP`] for a bar), its area at least
    /// [`DEFAULT_LEVEL_AREA_DIP2`].
    /// Leave progress bars, scroll bars, text labels, thumbs and separators to the
    /// wheel so a row or button stays lit across its contents.
    pub fn worth_default(&self, z: &Zone) -> bool {
        if z.wheel_only() {
            return false;
        }
        let r = &z.rect;
        let min_area = match z.control {
            // Buttons, selectable items, links and compact input controls.
            50_000
            | 50_002..=50_005
            | 50_007
            | 50_011
            | 50_013
            | 50_019
            | 50_024
            | 50_029
            | 50_031
            | 50_035 => self.default_area_px,
            _ => self.content_area_px,
        };
        // Only a zone under the usual side pays for the look at its type.
        let side = r.width().min(r.height());
        (side >= self.default_side_px || (side >= self.bar_side_px && is_bar(z.control)))
            && area(r) >= min_area
    }
}

/// One UI Automation element from a window snapshot, in pre-order (every parent before its
/// children), before clipping to its ancestors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RawPart {
    /// Bounding rectangle in physical virtual-screen pixels (empty when unread or zero).
    pub rect: Rect,
    /// Index of this element's parent in the snapshot slice, or `None` for direct children
    /// of the top-level window.
    pub parent: Option<usize>,
    /// UI Automation ControlType id (`UIA_ButtonControlTypeId` = 50000); 0 when unread.
    pub control: u16,
    /// True when this element and its subtree are ignored (offscreen or a tooltip).
    pub skip: bool,
}

/// UI Automation's bars: Menu, Menu bar, Status bar, Tab, Tool bar, Title bar and App bar.
/// One with no bounds is hidden.
fn is_bar(control: u16) -> bool {
    matches!(
        control,
        50_009 | 50_010 | 50_017 | 50_018 | 50_021 | 50_037 | 50_040
    )
}

/// Clips UI Automation parts in pre-order (`parent < index`) to every ancestor's rectangle
/// and to `root_clip` (the top-level window's visible frame / monitor clip), dropping
/// skipped subtrees, scrolled-out elements and parts that fail [`zone_large_enough`].
///
/// An unskipped element with an empty bounding rectangle is not emitted itself, but passes
/// its parent's clip and emitted depth down to its children so purely structural wrappers
/// do not wipe out visible descendants or inflate their depth; a bar ([`is_bar`]) with no
/// bounds hides its subtree.
///
/// Inside a Document, at `scale`:
/// - **What a dialog covering the page hides.** A dialog (a Window) over the whole visible
///   page, also short of its scrollbar, is a modal layer (a consent wall): what came
///   before it in the page and lies under it, its own ancestors aside, stays as a
///   [`ZoneKind::Covered`] zone, which the wheel reaches from a point on it.
/// - **Empty boxes over the page** ([`ZoneKind::Layer`]): see [`find_layers`].
/// - **Items of a repeating list** ([`ITEM_GROUP`]): see [`items_of`].
/// - A thumbnail's link can describe a single text line. [`is_inline_picture`]
///   recognises it without changing the clip.
pub fn clip_parts_to_ancestors(root_clip: Rect, raw: &[RawPart], scale: ZoneScale) -> Vec<Zone> {
    if root_clip.is_empty() || raw.is_empty() {
        return Vec::new();
    }
    let rects: Vec<Rect> = raw.iter().map(|p| clamped(p.rect)).collect();
    let mut clips: Vec<Clip> = Vec::with_capacity(raw.len());
    let mut out: Vec<Zone> = Vec::with_capacity(raw.len());
    let item = items_of(raw, &rects, scale);
    let none = Rect::default();
    // Per page (by its first index in `out`): the last dialog over all of it, how much of
    // `out` there was before that dialog, and its bounds. Only the last one decides what is
    // covered. In the order of the dialogs, so a later wall has the last word on what an
    // earlier one in a page inside it brought back.
    let mut walls: Vec<(usize, usize, usize, Rect)> = Vec::new();
    // Parents precede children. Until the first web dialog, no layout
    // group can be a dialog paragraph.
    let mut seen_dialog = false;
    let mut seen_page = false;
    for (i, part) in raw.iter().enumerate() {
        let parent_clip = match part.parent {
            None => Clip::root(root_clip),
            Some(p) if p < i => clips[p],
            Some(_) => Clip::root(none),
        };
        let pclip = parent_clip.rect;
        let mut clip = Clip {
            rect: none,
            depth: parent_clip.depth,
            raw_depth: parent_clip.raw_depth.saturating_add(1),
            page: parent_clip.page,
            emitted: NONE,
            wraps_layer: false,
            filled: false,
        };
        let raw_rect = rects[i];
        if part.skip || pclip.is_empty() {
            clips.push(clip);
            continue;
        }
        if raw_rect.is_empty() {
            // A bar with no bounds is hidden (Edge's favourites bar off the new-tab page),
            // and its contents keep stale bounds; a plain wrapper with none is structure.
            if !is_bar(part.control) {
                clip.rect = pclip;
                clip.wraps_layer = wraps_layer(part.control, parent_clip.wraps_layer);
            }
            clips.push(clip);
            continue;
        }
        let vis = raw_rect.intersect(&pclip);
        // A dialog over the whole visible page (or all of it but its scrollbar) covers what
        // the page emitted before it, its own ancestors aside (applied after the pass).
        if let Some(rect) = vis
            && part.control == 50_032
            && let Some(doc) = parent_clip.page
        {
            seen_dialog = true;
            let page = out[doc].rect;
            if scale.near(&page, &rect)
                || scale.near(
                    &Rect {
                        right: page.right - scale.scrollbar_px as i32,
                        ..page
                    },
                    &rect,
                )
            {
                if let Some(old) = walls.iter().position(|w| w.0 == doc + 1) {
                    walls.remove(old);
                }
                walls.push((doc + 1, i, out.len(), rect));
            }
        }
        let control = if item.get(i).copied().unwrap_or(false) && is_group(part.control) {
            ITEM_GROUP
        } else if part.control == ITEM_GROUP {
            50_026
        } else {
            part.control
        };
        if let Some(rect) = vis.filter(zone_large_enough) {
            clip.depth = parent_clip.depth.saturating_add(1);
            clip.rect = rect;
            let control = if seen_dialog
                && control == LAYOUT_GROUP
                && clip.page.is_some()
                && dialog_paragraph(raw, &rects, i, rect, scale)
            {
                DIALOG_PARAGRAPH
            } else {
                control
            };
            if control == 50_030 {
                clip.page = Some(out.len());
                seen_page = true;
            }
            clip.wraps_layer = wraps_layer(control, parent_clip.wraps_layer);
            clip.emitted = out.len() as u32;
            let control = if control == 50_006
                && clip.page.is_some()
                && is_inline_picture(raw, &clips, i, raw_rect, scale)
            {
                INLINE_PICTURE
            } else {
                control
            };
            out.push(Zone {
                rect,
                kind: ZoneKind::Part,
                depth: clip.depth,
                raw_depth: clip.raw_depth,
                control,
            });
        }
        clips.push(clip);
    }
    for (from, dialog, upto, wall) in walls {
        for z in &mut out[from.min(upto)..upto] {
            // What lies wholly beside the dialog is not under it.
            if z.rect.intersect(&wall).is_some() {
                z.kind = ZoneKind::Covered;
            }
        }
        let mut up = raw[dialog].parent.filter(|&q| q < dialog);
        while let Some(a) = up {
            let k = clips[a].emitted;
            if k != NONE {
                let k = k as usize;
                if k < from {
                    break;
                }
                out[k].kind = ZoneKind::Part;
            }
            up = raw[a].parent.filter(|&q| q < a);
        }
    }
    if seen_page {
        find_layers(raw, &mut clips, &mut out);
    }
    out
}

/// An inline link's reported rectangle can be one line of text through
/// the middle of its only picture. Trust the picture's own bounds only in
/// a list tile it fills vertically, with no other content in that tile.
/// The tile, row and all higher clips still apply.
fn is_inline_picture(
    raw: &[RawPart],
    clips: &[Clip],
    i: usize,
    image: Rect,
    scale: ZoneScale,
) -> bool {
    let Some(tile) = i.checked_sub(2) else {
        return false;
    };
    let link = i - 1;
    if raw[i].parent != Some(link)
        || raw[link].control != 50_005
        || raw[link].parent != Some(tile)
        || raw[tile].control != LAYOUT_GROUP
        || clips[tile].emitted == NONE
        || raw
            .get(i + 1)
            .and_then(|next| next.parent)
            .is_some_and(|p| p >= tile)
    {
        return false;
    }
    let Some(row) = raw[tile].parent.filter(|&j| j < tile) else {
        return false;
    };
    let Some(list) = raw[row].parent.filter(|&j| j < row) else {
        return false;
    };
    let line = clips[link].rect;
    let block = clips[tile].rect;
    let Some(visible) = image.intersect(&block) else {
        return false;
    };
    raw[row].control == 50_007
        && raw[list].control == 50_008
        && line == raw[link].rect
        && line.left == image.left
        && line.right == image.right
        && line.height() < scale.default_side_px
        && scale.large_enough(&line)
        && holds(&visible, &line)
        && line.top.abs_diff(visible.top) >= scale.min_side_px
        && line.bottom.abs_diff(visible.bottom) >= scale.min_side_px
        && visible.top == block.top
        && visible.bottom == block.bottom
        && scale.group_kept(&visible)
        && scale.near(&image, &visible)
        && !scale.near(&block, &visible)
}

/// A short layout block with room for two lines and a single tall label.
/// Only plain wrappers may separate it from the dialog, so a link or button
/// still owns its label. The block supplies padding, never a new hit area.
fn dialog_paragraph(
    raw: &[RawPart],
    rects: &[Rect],
    mut i: usize,
    rect: Rect,
    scale: ZoneScale,
) -> bool {
    if rect.height() < 2 * scale.default_side_px
        || rect.height() >= scale.group_side_px
        || rect.width() < scale.group_side_px
    {
        return false;
    }
    let Some(text) = raw.get(i + 1) else {
        return false;
    };
    if text.parent != Some(i)
        || text.control != 50_020
        || text.skip
        || raw
            .get(i + 2)
            .and_then(|next| next.parent)
            .is_some_and(|p| p >= i)
        || !rects[i + 1].intersect(&rect).is_some_and(|r| {
            r.height() > scale.default_side_px && scale.large_enough(&r) && !scale.near(&rect, &r)
        })
    {
        return false;
    }
    while let Some(up) = raw[i].parent.filter(|&p| p < i) {
        match raw[up].control {
            50_032 => return true,
            LAYOUT_GROUP => i = up,
            _ => break,
        }
    }
    false
}

/// Only Groups and Panes may separate a layer from its Document.
fn wraps_layer(control: u16, parent_wraps: bool) -> bool {
    control == 50_030
        || parent_wraps && (control == 50_033 || is_group(control) && control != ITEM_GROUP)
}

/// Mark empty boxes over a page, children first. A group must cover at
/// least nine tenths of the page width and half its visible area.
fn find_layers(raw: &[RawPart], clips: &mut [Clip], out: &mut [Zone]) {
    for (i, part) in raw.iter().enumerate().rev() {
        let Some(up) = part.parent.filter(|&p| p < i) else {
            continue;
        };
        let clip = &clips[i];
        let mut shows = clip.filled;
        if clip.emitted != NONE {
            let k = clip.emitted as usize;
            let zone = &out[k];
            let layer = !shows
                && clips[up].wraps_layer
                && zone.kind == ZoneKind::Part
                && is_group(zone.control)
                && clip.page.is_some_and(|doc| {
                    let p = &out[doc].rect;
                    u64::from(zone.rect.width()) * 10 >= u64::from(p.width()) * 9
                        && area(&zone.rect) >= area(p) / 2
                });
            if layer {
                out[k].kind = ZoneKind::Layer;
            }
            shows = !layer;
        }
        if shows {
            clips[up].filled = true;
        }
    }
}

/// [`ZoneScale::near`] with its tolerance `near_px` ([`NEAR_LEVEL_DIP`] at the scale).
fn near_within(near_px: u32, outer: &Rect, inner: &Rect) -> bool {
    let most = near_px.max(NEAR_RECT_PX);
    let d = outer.left.abs_diff(inner.left);
    if d > most {
        return false;
    }
    let d = d.max(outer.top.abs_diff(inner.top));
    if d > most {
        return false;
    }
    let d = d
        .max(outer.right.abs_diff(inner.right))
        .max(outer.bottom.abs_diff(inner.bottom));
    // Only levels already within the DIP tolerance pay for the share of the side.
    let side = u64::from(outer.width().min(outer.height()));
    d <= NEAR_RECT_PX || (d <= most && u64::from(d) <= side * u64::from(NEAR_LEVEL_PERCENT) / 100)
}

/// Raw bounds within ±2²⁸ pixels, so sums of a few edges and tolerances can't overflow:
/// providers give anything for an element scrolled far out.
fn clamped(r: Rect) -> Rect {
    const FAR: i32 = 1 << 28;
    Rect {
        left: r.left.clamp(-FAR, FAR),
        top: r.top.clamp(-FAR, FAR),
        right: r.right.clamp(-FAR, FAR),
        bottom: r.bottom.clamp(-FAR, FAR),
    }
}

/// One element's state in [`clip_parts_to_ancestors`]: what its children are clipped to.
#[derive(Clone, Copy)]
struct Clip {
    rect: Rect,
    /// Emitted depth: 0 at the top-level window, so emitted depths form a pre-order tree.
    depth: u16,
    /// Raw pre-collapse depth it passes to its children.
    raw_depth: u16,
    /// Index of the visible Document in the output, if any.
    page: Option<usize>,
    /// This part's output index, or NONE if not emitted.
    emitted: u32,
    /// Its children have only plain wrappers between them and the Document.
    wraps_layer: bool,
    /// A visible descendant, set in the reverse pass.
    filled: bool,
}

/// Per raw part: whether it is one item of a repeating list (a post of a feed, a card of a
/// grid, a row or cell of a table), decided once on the raw tree before clipping, so which
/// part of it is in view doesn't matter. Empty when there is no Document.
///
/// Wrappers are seen through: a part one level ([`ZoneScale::near`]) with the nearest
/// element above it that has bounds is the same thing, and what it hangs from is that
/// element's list. Items are two or more such things of one list, inside a Document, with
/// something inside each and none larger than half of that Document (the nearest one
/// holding them): of the same width (to [`ZoneScale::near`]'s tolerance), stacked ones (a
/// feed) at most as tall as the page and side by side ones (cards, cells) at most half as
/// tall, so two columns are no items; or side by side in one row, as tall as each other
/// whatever their widths (the cells of a grid with unequal columns), at most half as tall
/// as the page. Every wrapper of an item is the item too.
fn items_of(raw: &[RawPart], rects: &[Rect], scale: ZoneScale) -> Vec<bool> {
    if raw.iter().all(|p| p.control != 50_030) {
        return Vec::new();
    }
    const NO: u32 = u32::MAX;
    /// Per part: the outermost wrapper it is one with, and what that hangs from ([`NO`] for
    /// none); indices fit in `u32`, as a walk reads far fewer parts.
    #[derive(Clone, Copy)]
    struct Place {
        /// For one without bounds: the nearest ancestor with bounds.
        solid: u32,
        outer: u32,
        list: u32,
        /// The nearest Document holding it (itself for one), else [`NO`].
        doc: u32,
        hidden: bool,
    }
    let rect = |i: u32| rects[i as usize];
    let mut places: Vec<Place> = Vec::with_capacity(raw.len());
    let mut holds = vec![false; raw.len()];
    let mut cands: Vec<(u32, u32, u32)> = Vec::new();
    for (i, part) in raw.iter().enumerate() {
        let up = part.parent.filter(|&p| p < i).map(|p| places[p]);
        let r = rects[i];
        let doc = part.control == 50_030;
        let mut place = Place {
            solid: up.map_or(NO, |u| u.solid),
            outer: i as u32,
            list: NO,
            doc: if doc {
                i as u32
            } else {
                up.map_or(NO, |u| u.doc)
            },
            hidden: part.skip || up.is_some_and(|u| u.hidden),
        };
        if !r.is_empty() {
            if place.solid != NO {
                let sp = places[place.solid as usize];
                if scale.near(&rect(place.solid), &r) {
                    place.outer = sp.outer;
                    place.list = sp.list;
                } else {
                    place.list = sp.outer;
                    holds[sp.outer as usize] = true;
                }
            }
            place.solid = i as u32;
            if place.outer == i as u32
                && place.doc != NO
                && !place.hidden
                && !doc
                && place.list != NO
                && scale.group_kept(&r)
            {
                cands.push((place.list, r.width(), i as u32));
            }
        }
        places.push(place);
    }
    if cands.is_empty() {
        return Vec::new();
    }
    let page = |i: u32| rect(places[i as usize].doc);
    // Stacked items (a feed) may be as tall as the page, side by side ones (cards, cells)
    // half as tall, so two columns of a page are not items; none larger than half of it,
    // none smaller than a Group the page reader keeps (a post's author line, a spacer).
    let mut item = vec![false; raw.len()];
    cands.retain(|&(.., i)| {
        let (r, page) = (rect(i), page(i));
        holds[i as usize] && r.height() <= page.height() && area(&r) <= area(&page) / 2
    });
    cands.sort_unstable();
    let tol = scale.near_px.max(NEAR_RECT_PX);
    // Two edges a shared border pixel (or rounding) puts this close still only touch.
    let seam = tol as i32;
    let apart = |a: &Rect, b: &Rect| b.left + seam >= a.right || b.right <= a.left + seam;
    let mut run = 0;
    let mut members = Vec::new();
    for k in 1..=cands.len() {
        let ends =
            k == cands.len() || cands[k].0 != cands[k - 1].0 || cands[k].1 - cands[k - 1].1 > tol;
        if !ends {
            continue;
        }
        members.clear();
        members.extend(cands[run..k].iter().map(|&(.., i)| i));
        // Top to bottom, one that starts above the lowest bottom so far sits beside the one
        // that reaches it when left or right of it, else lies over it: a layer, no list.
        members.sort_unstable_by_key(|&i| rect(i).top);
        let mut low: Option<Rect> = None;
        let (mut beside, mut layered) = (false, false);
        for &i in &members {
            let r = rect(i);
            if let Some(l) = low.filter(|l| r.top + seam < l.bottom) {
                if apart(&l, &r) {
                    beside = true;
                } else {
                    layered = true;
                    break;
                }
            }
            if low.is_none_or(|l| r.bottom > l.bottom) {
                low = Some(r);
            }
        }
        if layered {
            members.clear();
        } else if beside {
            members.retain(|&i| rect(i).height() <= page(i).height() / 2);
        }
        if members.len() >= 2 {
            for &i in &members {
                item[i as usize] = true;
            }
        }
        run = k;
    }
    // One row of a list: as tall as each other, at the same top, side by side. Only a list
    // with something still undecided has more to give.
    let mut rows: Vec<(u32, i32, u32)> = Vec::new();
    for list in cands.chunk_by(|a, b| a.0 == b.0) {
        if list.len() < 2 || list.iter().all(|&(.., i)| item[i as usize]) {
            continue;
        }
        rows.extend(
            list.iter()
                .map(|&(list, _, i)| (list, rect(i).top, i))
                .filter(|&(.., i)| rect(i).height() <= page(i).height() / 2),
        );
    }
    rows.sort_unstable();
    let mut run = 0;
    for k in 1..=rows.len() {
        let (list, top, first) = rows[run];
        let ends = k == rows.len()
            || rows[k].0 != list
            || rows[k].1 - top > seam
            || rect(rows[k].2).height().abs_diff(rect(first).height()) > tol;
        if !ends {
            continue;
        }
        members.clear();
        members.extend(rows[run..k].iter().map(|&(.., i)| i));
        members.sort_unstable_by_key(|&i| rect(i).left);
        if members.len() >= 2 && members.windows(2).all(|w| apart(&rect(w[0]), &rect(w[1]))) {
            for &i in &members {
                item[i as usize] = true;
            }
        }
        run = k;
    }
    // Every wrapper of an item is the item.
    for i in 0..raw.len() {
        if !item[i] && item[places[i].outer as usize] && !raw[i].rect.is_empty() {
            item[i] = true;
        }
    }
    item
}

impl Clip {
    fn root(rect: Rect) -> Clip {
        Clip {
            rect,
            depth: 0,
            raw_depth: 0,
            page: None,
            emitted: NONE,
            wraps_layer: false,
            filled: false,
        }
    }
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
    /// Pre-collapse UI Automation depth, counting skipped empty wrappers. Breaks
    /// placement ties and distinguishes dialog siblings. `0` when unset (falls
    /// back to [`Zone::depth`]) and on every level returned by a [`ZoneTree`].
    pub raw_depth: u16,
    /// A part's UI Automation ControlType id (`UIA_ButtonControlTypeId` is 50000); 0 for a
    /// window or a child window. Only the type is kept, never the element's name or value.
    pub control: u16,
}

impl Zone {
    /// Keep a labelled input's wrapper for a direct hit, outside ordinary
    /// placement. Its padding must not steal a bridge to another input.
    pub fn as_field_row(self) -> Self {
        Self {
            control: COMPACT_FIELD,
            ..self
        }
    }

    /// Progress bars, scroll bars, text labels, thumbs, separators, inline
    /// pictures and covered parts can be stepped to but never light first.
    pub fn wheel_only(&self) -> bool {
        self.kind == ZoneKind::Covered
            || matches!(
                self.control,
                50_012 | 50_014 | 50_020 | 50_027 | 50_038 | INLINE_PICTURE
            )
    }

    /// The public level of an entry in the dialog's private placement.
    fn in_frame(mut self, base: u16) -> Self {
        self.depth = self.depth.saturating_add(base);
        self.raw_depth = 0;
        self
    }

    /// Source depth used by [`ZoneTree::at_scale`] to tie-break equal-area zones.
    fn sort_depth(self) -> u16 {
        if self.raw_depth != 0 {
            self.raw_depth
        } else {
            self.depth
        }
    }

    /// A label filling a control is still part of that control. Losing its
    /// type would demote the whole rectangle to a wheel-only text level.
    /// A layout wrapper filling a post, link or button is part of it too, and nothing
    /// Group-like inside a post makes it an ordinary Group. An image filling a link or
    /// button (an avatar) keeps it a link or button, with its smaller size threshold.
    /// A covered part leaves it as it is, and an empty layer makes nothing else one. The
    /// window keeps its kind, and notes a picture, text box or page filling it: that is what
    /// it shows ([`Zone::shows_content`]).
    fn merge_inner(&mut self, inner: Zone) {
        if inner.kind == ZoneKind::Covered || matches!(inner.control, 50_020 | INLINE_PICTURE) {
            return;
        }
        if self.kind == ZoneKind::Window {
            if self.control == 0 && matches!(inner.control, 50_004 | 50_006 | 50_030) {
                self.control = inner.control;
            }
            return;
        }
        let control = matches!(self.control, 50_000 | 50_005);
        let wrapper = inner.control == LAYOUT_GROUP && (control || self.control == ITEM_GROUP);
        let picture = inner.control == 50_006 && control;
        if wrapper || picture || (self.control == ITEM_GROUP && is_group(inner.control)) {
            return;
        }
        self.kind = match inner.kind {
            ZoneKind::Layer if self.kind != ZoneKind::Layer => ZoneKind::Part,
            kind => kind,
        };
        self.control = inner.control;
    }

    /// What the zone is, in everyday words, for the breadcrumb the wheel shows: "Window",
    /// "Panel" for a child window, a plain name for a part's ControlType ("Page" for a
    /// Document, "Section" for a Group; "Area" for one it does not know).
    pub fn name(&self) -> &'static str {
        match self.kind {
            ZoneKind::Window => "Window",
            ZoneKind::Child => "Panel",
            ZoneKind::Part | ZoneKind::Layer | ZoneKind::Covered => control_type_name(self.control),
        }
    }

    /// True for a picture, text box or page (Image, Edit, Document), or a window one fills:
    /// content a picture pass must not cut up.
    pub fn shows_content(&self) -> bool {
        matches!(self.control, 50_004 | 50_006 | 50_030 | INLINE_PICTURE)
    }
}

/// UI Automation's ControlType ids from 50000 (`UIA_ButtonControlTypeId`) to 50040
/// (`UIA_AppBarControlTypeId`), in everyday words: what a person would call the thing,
/// not the accessibility API's term ("Text box" for Edit, "Page" for Document, "Section"
/// for Group).
const CONTROL_TYPES: [&str; 41] = [
    "Button",
    "Calendar",
    "Check box",
    "Drop-down",
    "Text box",
    "Link",
    "Image",
    "Item",
    "List",
    "Menu",
    "Menu bar",
    "Menu item",
    "Progress bar",
    "Option",
    "Scroll bar",
    "Slider",
    "Number box",
    "Status bar",
    "Tabs",
    "Tab",
    "Text",
    "Toolbar",
    "Tooltip",
    "Tree",
    "Item",
    "Area",
    "Section",
    "Handle",
    "Grid",
    "Row",
    "Page",
    "Button",
    "Window",
    "Panel",
    "Header",
    "Column header",
    "Table",
    "Title bar",
    "Separator",
    "Zoom view",
    "App bar",
];

/// The everyday name of UI Automation ControlType `id`; "Area" for one outside
/// [`CONTROL_TYPES`] (and for Custom).
fn control_type_name(id: u16) -> &'static str {
    let id = if is_group(id) || id == DIALOG_PARAGRAPH {
        50_026
    } else if id == INLINE_PICTURE {
        50_006
    } else {
        id
    };
    id.checked_sub(50_000)
        .and_then(|i| CONTROL_TYPES.get(usize::from(i)))
        .copied()
        .unwrap_or("Area")
}

/// No node: the end of a list.
const NONE: u32 = u32::MAX;

/// A zone of the tree and where its children are.
#[derive(Debug, Clone, Copy)]
struct Node {
    zone: Zone,
    /// The children are `ZoneTree::nodes[first..end]`, in input order (later is on top).
    first: u32,
    end: u32,
}

/// The zones of one top-level window, nested by containment, for hit tests on every hover
/// frame. Build it off the UI thread: building is `O(n · siblings)`, a hit test only walks
/// one branch.
///
/// The nodes are stored level by level, the children of each zone side by side, so a
/// hover scans one contiguous run per level.
#[derive(Debug, Clone)]
pub struct ZoneTree {
    revision: u64,
    children: usize,
    /// `nodes[0]` is the window.
    nodes: Vec<Node>,
    /// The node of each zone in the order zones were placed, for [`ZoneTree::zones`].
    placed: Vec<u32>,
    /// How far outside a child the pointer still picks it when no child holds the pointer,
    /// and the floor for a covered piece of a chain: [`MIN_LEVEL_SIDE_DIP`] at the scale.
    bridge_px: u32,
    /// [`NEAR_LEVEL_DIP`] at the scale: a covered piece one with the level before it is
    /// passed over. Two numbers rather than the [`ZoneScale`], to keep the tree small.
    near_px: u32,
    /// Only a mixed-DPI window has alternate placements. The primary
    /// tree retains every candidate at the lowest intersecting scale.
    alternate: Vec<(Vec<Rect>, ZoneTree)>,
    native: Option<Box<NativeHits>>,
    page: Option<Box<PageHits>>,
}

#[derive(Debug, Clone, Default)]
struct PageHits {
    /// With an empty layer in the tree ([`ZoneKind::Layer`]): the same zones without any, and
    /// the scale that says which level lights.
    under_layers: Option<(ZoneTree, ZoneScale)>,
    /// A web dialog's own contents, for controls placed under the page behind it.
    dialogs: Vec<ZoneTree>,
    /// A padded tile and its inline link. Their shared bounds determine
    /// the thumbnail, without adding a hit target over adjacent controls.
    thumbnails: Vec<(Rect, Rect)>,
    /// Compact rows of a label and an input narrower than the level floor.
    fields: Vec<Rect>,
}

impl PageHits {
    /// The extra level never takes part in hit testing, gap bridging,
    /// placement or snapping. Keep all existing levels in their order.
    fn add_thumbnail(&self, at: Point, chain: &mut Vec<Zone>) {
        let (tile, link) = match chain.as_slice() {
            [.., tile, link] if link.kind == ZoneKind::Part && link.control == 50_005 => {
                (*tile, Some(link.rect))
            }
            [.., tile] => (*tile, None),
            [] => return,
        };
        if tile.kind != ZoneKind::Part || tile.control != LAYOUT_GROUP {
            return;
        }
        let Some((_, line)) = self
            .thumbnails
            .iter()
            .find(|(t, l)| *t == tile.rect && link.is_none_or(|r| r == *l))
        else {
            return;
        };
        let rect = Rect {
            left: line.left,
            right: line.right,
            ..tile.rect
        };
        if !rect.contains(at) {
            return;
        }
        Self::insert_level(chain, tile, link.is_some(), rect, INLINE_PICTURE);
    }

    /// The pointer and the original walk must agree on the row. This
    /// leaves an edit reached just across a gap on its original branch.
    fn add_field(&self, p: Point, at: Point, chain: &mut Vec<Zone>, near: u32) {
        let (form, label) = match chain.as_slice() {
            [.., form, label] if label.kind == ZoneKind::Part && label.control == 50_020 => {
                (*form, Some(label.rect))
            }
            [.., form] => (*form, None),
            [] => return,
        };
        if form.kind != ZoneKind::Part || !matches!(form.control, 50_026 | LAYOUT_GROUP | 50_030) {
            return;
        }
        if let Some(&rect) = self.fields.iter().find(|r| {
            r.contains(p)
                && r.contains(at)
                && holds(&form.rect, r)
                && !near_within(near, &form.rect, r)
                && label.is_none_or(|l| holds(r, &l) && !near_within(near, r, &l))
        }) {
            Self::insert_level(chain, form, label.is_some(), rect, COMPACT_FIELD);
        }
    }

    fn insert_level(
        chain: &mut Vec<Zone>,
        parent: Zone,
        has_child: bool,
        rect: Rect,
        control: u16,
    ) {
        let index = chain.len() - usize::from(has_child);
        if let Some(child) = chain.get_mut(index) {
            child.depth = child.depth.saturating_add(1);
        }
        chain.insert(
            index,
            Zone {
                rect,
                depth: parent.depth.saturating_add(1),
                control,
                ..parent
            },
        );
    }
}

#[derive(Debug, Clone)]
struct NativeHits {
    tree: std::sync::Arc<ZoneTree>,
    client: Rect,
    picture_targets: Vec<Rect>,
}

/// For [`ZoneTree::at_scale`]: the deepest placed zone holding `r` whose input order is at
/// least `from` and that `fits` (the topmost among equals), else the window. Its candidates
/// are the zones covering every cell and the chain from `head` through `links`.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn deepest(
    zones: &[Zone],
    order: &[u32],
    everywhere: &[u32],
    links: &[(u32, u32)],
    head: u32,
    r: &Rect,
    from: u32,
    fits: impl Fn(usize) -> bool,
) -> usize {
    let mut parent = 0usize;
    let mut found = false;
    let mut best_depth = 0u16;
    let mut best_order = 0u32;
    let mut consider = |c: usize| {
        let z = &zones[c];
        if z.depth < best_depth {
            return;
        }
        if holds(&z.rect, r) && order[c] >= from && fits(c) {
            let ord = order[c];
            if !found || z.depth > best_depth || ord > best_order {
                found = true;
                best_depth = z.depth;
                best_order = ord;
                parent = c;
            }
        }
    };
    for &c in everywhere {
        consider(c as usize);
    }
    let mut l = head;
    while l != NONE {
        let (c, next) = links[l as usize];
        consider(c as usize);
        l = next;
    }
    parent
}

// Trees are immutable. Clones keep the same revision, independently built
// replacements get a distinct one even if the allocator reuses their storage.
fn next_revision() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

impl ZoneTree {
    /// Identity of this immutable tree for consumers caching derived geometry.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    fn alternate_at(&self, p: Point) -> Option<&Self> {
        self.alternate
            .iter()
            .find(|(regions, _)| regions.iter().any(|r| r.contains(p)))
            .map(|(_, tree)| tree)
    }

    /// [`ZoneTree::at_scale`] at 100 %.
    pub fn new(window: Rect, inner: impl IntoIterator<Item = Zone>) -> ZoneTree {
        ZoneTree::at_scale(window, inner, ZoneScale::new(100))
    }

    /// Build one placement per display scale intersecting the window.
    /// The pointer selects the placement before any gap is bridged. Filtering
    /// a single chain afterwards could conceal a sibling or lose a control
    /// that merged into its parent only at the larger scale.
    pub fn across_monitors(
        window: Rect,
        inner: impl IntoIterator<Item = Zone> + Clone,
        monitors: &[crate::Monitor],
        fallback: ZoneScale,
    ) -> ZoneTree {
        let visible = monitors
            .iter()
            .filter(|m| m.bounds.intersect(&window).is_some());
        let Some(low) = visible.clone().map(|m| m.scale_percent).min() else {
            return Self::at_scale(window, inner, fallback);
        };
        let mut tree = Self::at_scale(window, inner.clone(), ZoneScale::new(low));
        for monitor in visible.filter(|m| m.scale_percent != low) {
            let scale = monitor.scale_percent;
            let mut regions = monitors
                .iter()
                .filter(|m| m.scale_percent == scale && m.bounds.intersect(&window).is_some());
            if regions.next() != Some(monitor) {
                continue;
            }
            let bounds = std::iter::once(monitor.bounds)
                .chain(regions.map(|m| m.bounds))
                .collect();
            let placement = Self::at_scale(window, inner.clone(), ZoneScale::new(scale));
            tree.alternate.push((bounds, placement));
        }
        tree
    }

    /// The window alone.
    fn bare(window: Zone, scale: ZoneScale) -> ZoneTree {
        ZoneTree {
            revision: next_revision(),
            children: 0,
            nodes: vec![Node {
                zone: window,
                first: 1,
                end: 1,
            }],
            placed: vec![0],
            bridge_px: scale.min_side_px,
            near_px: scale.near_px,
            alternate: Vec::new(),
            native: None,
            page: None,
        }
    }

    /// The tree of the window `window` and the zones `inner` (child windows and parts), with
    /// the level rules of `scale` (the window's monitor), applied once here as the zones
    /// arrive so a hover only walks levels that may light.
    ///
    /// Each zone is clipped to the window; empty ones and ones under the floor
    /// ([`ZoneScale::large_enough`]) are dropped. A zone's parent is the deepest zone that
    /// holds it whole (the topmost of equally deep ones). A web menu's parts stay with it
    /// over a deeper background branch. A zone that is one level with its
    /// parent ([`ZoneScale::near`]) collapses into it: the parent keeps its rectangle, the
    /// inner control wins except for text, a menu's matching group or the top-level window.
    /// Among overlapping siblings, one later in `inner` is on top.
    pub fn at_scale(
        window: Rect,
        inner: impl IntoIterator<Item = Zone>,
        scale: ZoneScale,
    ) -> ZoneTree {
        let root = Zone {
            rect: window,
            kind: ZoneKind::Window,
            depth: 0,
            raw_depth: 0,
            control: 0,
        };
        if window.is_empty() {
            return ZoneTree::bare(root, scale);
        }
        let inner = inner.into_iter();
        // Keep the worker's collected length across filtering. Most zones
        // survive the floor. Bound the reserve for arbitrary iterators.
        let mut input: Vec<(usize, Zone)> = Vec::with_capacity(inner.size_hint().0.min(4096));
        let mut has_dialog = false;
        let mut thumbnails = Vec::new();
        let mut fields = Vec::new();
        for mut z in inner {
            let Some(rect) = z.rect.intersect(&window).filter(|r| scale.large_enough(r)) else {
                continue;
            };
            if z.control == COMPACT_FIELD {
                if z.kind == ZoneKind::Part {
                    fields.push(rect);
                }
                continue;
            }
            z.rect = rect;
            has_dialog |= z.control == 50_032;
            if z.control == INLINE_PICTURE {
                // Placement sees the same clipped image as before. Recover
                // its wheel level only beside the actual tile and link.
                z.control = 50_006;
                if z.kind == ZoneKind::Part
                    && let [.., (_, tile), (_, link)] = input.as_slice()
                    && tile.control == LAYOUT_GROUP
                    && link.control == 50_005
                    && link.rect == rect
                    && holds(&tile.rect, &rect)
                {
                    thumbnails.push((tile.rect, rect));
                }
            }
            input.push((input.len(), z));
        }
        // The first hover seeds the cache with just the window. Avoid
        // allocating and dropping the grid on the overlay thread.
        if input.is_empty() {
            return ZoneTree::bare(root, scale);
        }
        let dialogs = if has_dialog {
            Self::dialog_contents(&input, scale)
        } else {
            Vec::new()
        };
        let mut tree = ZoneTree::placed(root, input, scale);
        if !dialogs.is_empty() || !thumbnails.is_empty() || !fields.is_empty() {
            let page = tree.page.get_or_insert_default();
            page.dialogs = dialogs;
            page.thumbnails = thumbnails;
            page.fields = fields;
        }
        tree
    }

    /// A deeper column behind a web dialog may hold its body but miss the frame.
    /// Keep the dialog's own subtree before placement separates them. Consume the
    /// whole subtree once, including any nested dialogs.
    fn dialog_contents(input: &[(usize, Zone)], scale: ZoneScale) -> Vec<ZoneTree> {
        let mut dialogs = Vec::new();
        let mut i = 1;
        while i < input.len() {
            let (wrapper, dialog) = (&input[i - 1].1, &input[i].1);
            if dialog.control == 50_032
                && dialog.kind == ZoneKind::Part
                && wrapper.control == LAYOUT_GROUP
                && wrapper.rect == dialog.rect
                && wrapper.raw_depth < dialog.raw_depth
            {
                // A filtered sibling can leave a deeper child next in the input.
                // Every real descendant was clipped to the dialog.
                let body: Vec<_> = input[i + 1..]
                    .iter()
                    .map(|&(_, z)| z)
                    .take_while(|z| z.raw_depth > dialog.raw_depth && holds(&dialog.rect, &z.rect))
                    .enumerate()
                    .collect();
                i += body.len();
                if !body.is_empty() {
                    dialogs.push(Self::placed(
                        Zone {
                            depth: 0,
                            ..*dialog
                        },
                        body,
                        scale,
                    ));
                }
            }
            i += 1;
        }
        dialogs
    }

    /// [`ZoneTree::at_scale`] for the zones left to place, each with its input order.
    fn placed(root: Zone, mut input: Vec<(usize, Zone)>, scale: ZoneScale) -> ZoneTree {
        let window = root.rect;
        // Only a private dialog tree has a Part for its root. Keep the
        // source depth there until a control joins the page's chain.
        let dialog = root.kind == ZoneKind::Part;
        let count = input.len();
        let layer = |z: &Zone| z.kind == ZoneKind::Layer;
        let page = input.iter().any(|(_, z)| layer(z)).then(|| {
            let rest = input.iter().map(|(_, z)| *z).filter(|z| !layer(z));
            let under = ZoneTree::placed(root, rest.enumerate().collect(), scale);
            Box::new(PageHits {
                under_layers: Some((under, scale)),
                ..PageHits::default()
            })
        });
        // Larger first, so every parent is placed before its children; among equals, outer
        // kind and shallower source depth come first, then input order. Input orders are
        // distinct, so an unstable sort gives the same order.
        input.sort_unstable_by_key(|(i, z)| {
            let kind = match z.kind {
                ZoneKind::Layer => ZoneKind::Part,
                kind => kind,
            };
            (std::cmp::Reverse(area(&z.rect)), kind, z.sort_depth(), *i)
        });
        let mut zones = Vec::with_capacity(count + 1);
        zones.push(root);
        // Per placed zone: its input order (to keep children in it) and its parent.
        let mut order = Vec::with_capacity(count + 1);
        order.push(0u32);
        let mut parents = Vec::with_capacity(count + 1);
        parents.push(NONE);
        // Each grid cell lists the placed zones that cover part of it, as a chain through
        // `links` (zone, next link) from `heads`. A zone's parent holds its top-left pixel,
        // so only the zones of that pixel's cell are candidates: the deepest that holds it
        // whole, the topmost among equals, else the window. Input orders are distinct, so
        // the order of the chain does not matter.
        let any_covered = input.iter().any(|(_, z)| z.kind == ZoneKind::Covered);
        let grid = Grid::new(window, count);
        let mut heads = vec![NONE; grid.side * grid.side];
        // Zones that cover every cell are listed once here instead of in each cell.
        let mut everywhere: Vec<u32> = Vec::new();
        let mut links: Vec<(u32, u32)> = Vec::with_capacity(count * 2);
        let mut wrapped_menus: Vec<usize> = Vec::new();
        // Per placed zone: itself, or for a covered one the zone it nests under that is not.
        let mut anchor: Vec<u32> = if any_covered {
            let mut a = Vec::with_capacity(count + 1);
            a.push(0);
            a
        } else {
            Vec::new()
        };
        for (i, zone) in input {
            let r = &zone.rect;
            let (c0, r0) = grid.col_row(r.left, r.top);
            let cell = heads[r0 * grid.side + c0];
            let mut parent = if any_covered {
                deepest(&zones, &order, &everywhere, &links, cell, r, 0, |c| {
                    zones[c].kind != ZoneKind::Covered
                })
            } else {
                deepest(&zones, &order, &everywhere, &links, cell, r, 0, |_| true)
            };
            // A sidebar behind a popup menu can hold a part of the menu (a row, its text,
            // the header) but miss the menu by a few pixels. The part stays in the later
            // menu branch, which is on top: the deepest holder from the menu on.
            if let Some(menu) = wrapped_menus
                .iter()
                .copied()
                .filter(|&m| {
                    order[parent] < order[m] && order[m] < i as u32 && holds(&zones[m].rect, r)
                })
                .max_by_key(|&m| order[m])
            {
                parent = if any_covered {
                    deepest(
                        &zones,
                        &order,
                        &everywhere,
                        &links,
                        cell,
                        r,
                        order[menu],
                        |c| zones[c].kind != ZoneKind::Covered,
                    )
                } else {
                    deepest(
                        &zones,
                        &order,
                        &everywhere,
                        &links,
                        cell,
                        r,
                        order[menu],
                        |_| true,
                    )
                };
            }
            // Nothing real nests in a covered zone, and a covered one goes under the deepest
            // real zone holding it, or a covered one there.
            if any_covered && zone.kind == ZoneKind::Covered {
                let a = parent as u32;
                let c = deepest(&zones, &order, &everywhere, &links, cell, r, 0, |c| {
                    zones[c].kind == ZoneKind::Covered && anchor[c] == a
                });
                if c != 0 {
                    parent = c;
                }
            }
            if scale.near(&zones[parent].rect, r) {
                // Chromium wraps the rows in a Group identical to the Menu.
                if zones[parent].control == 50_009
                    && is_group(zone.control)
                    && zones[parent].rect == *r
                {
                    wrapped_menus.push(parent);
                    continue;
                }
                zones[parent].merge_inner(zone);
                continue;
            }
            let Ok(id) = u32::try_from(zones.len()) else {
                break;
            };
            let depth = zones[parent].depth.saturating_add(1);
            zones.push(Zone {
                depth,
                raw_depth: if dialog { zone.raw_depth } else { 0 },
                ..zone
            });
            order.push(i as u32);
            parents.push(parent as u32);
            if any_covered {
                anchor.push(if zone.kind == ZoneKind::Covered {
                    anchor[parent]
                } else {
                    id
                });
            }
            let (c1, r1) = grid.col_row(r.right - 1, r.bottom - 1);
            if (c0, r0, c1, r1) == (0, 0, grid.side - 1, grid.side - 1) {
                everywhere.push(id);
                continue;
            }
            for row in r0..=r1 {
                for head in &mut heads[row * grid.side + c0..=row * grid.side + c1] {
                    let link_idx = links.len() as u32;
                    debug_assert!(links.len() < NONE as usize);
                    links.push((id, *head));
                    *head = link_idx;
                }
            }
        }
        // Group the children by parent, each group in input order: count, then place the
        // zones by rising input order, each parent's cursor moving from its start to the
        // next parent's start.
        let n = zones.len();
        let mut first = vec![0u32; n + 1];
        for &p in &parents[1..] {
            first[p as usize + 1] += 1;
        }
        for i in 0..n {
            first[i + 1] += first[i];
        }
        let mut by_input = vec![NONE; count];
        for (id, &i) in order.iter().enumerate().skip(1) {
            by_input[i as usize] = id as u32;
        }
        let mut kids = vec![0u32; n - 1];
        for id in by_input.into_iter().filter(|&id| id != NONE) {
            let cursor = &mut first[parents[id as usize] as usize];
            kids[*cursor as usize] = id;
            *cursor += 1;
        }
        // Each cursor now holds the next parent's start: shift them back.
        first.copy_within(0..n, 1);
        first[0] = 0;
        // Lay the nodes out level by level: each node's children follow one another. Until
        // a node's children are laid out, its `first` holds its placed zone.
        let mut children = 0;
        let mut nodes = Vec::with_capacity(n);
        let mut placed = vec![0u32; n];
        nodes.push(Node {
            zone: zones[0],
            first: 0,
            end: 0,
        });
        let mut k = 0;
        // A node's covered children come after the others, each run in input order, so a
        // walk from the topmost meets them first and keeps the topmost real one it meets.
        let any_covered = any_covered && zones.iter().any(|z| z.kind == ZoneKind::Covered);
        while k < nodes.len() {
            let id = nodes[k].first as usize;
            let start = nodes.len() as u32;
            let group = &kids[first[id] as usize..first[id + 1] as usize];
            for pass in [false, true].iter().take(1 + usize::from(any_covered)) {
                for &c in group {
                    let covered = zones[c as usize].kind == ZoneKind::Covered;
                    if any_covered && covered != *pass {
                        continue;
                    }
                    children += usize::from(zones[c as usize].kind == ZoneKind::Child);
                    placed[c as usize] = nodes.len() as u32;
                    nodes.push(Node {
                        zone: zones[c as usize],
                        first: c,
                        end: 0,
                    });
                }
            }
            nodes[k].first = start;
            nodes[k].end = nodes.len() as u32;
            k += 1;
        }
        ZoneTree {
            revision: next_revision(),
            children,
            nodes,
            placed,
            bridge_px: scale.min_side_px,
            near_px: scale.near_px,
            alternate: Vec::new(),
            native: None,
            page,
        }
    }

    /// Native child windows remaining after placement and filtering.
    pub fn child_count(&self) -> usize {
        self.children
    }

    /// The window's zone.
    pub fn window(&self) -> Zone {
        self.nodes[0].zone
    }

    /// How many zones the tree holds, the window included.
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    /// Every zone of the tree, the window first, in descending order of area.
    /// Equal areas follow placement order.
    pub fn zones(&self) -> impl Iterator<Item = Zone> + Clone + '_ {
        self.placed.iter().map(|&k| self.nodes[k as usize].zone)
    }

    /// Prefer the original native chain over the picture fallback. Rebuilding
    /// from placed rectangles cannot recover merged wrappers or the placement
    /// chosen by a different monitor. The client itself and labels still let
    /// the picture supply targets in the otherwise empty workspace.
    pub fn with_native_hits(
        mut self,
        tree: std::sync::Arc<ZoneTree>,
        client: Rect,
        picture_targets: Vec<Rect>,
    ) -> Self {
        self.native = Some(Box::new(NativeHits {
            tree,
            client,
            picture_targets,
        }));
        self.revision = next_revision();
        self
    }

    /// The original control edges first, then the surviving picture cuts.
    /// Placement can merge a control into its surround, but a drag should
    /// start at the edge of the control the pointer actually lights.
    pub fn snap_targets(&self) -> impl Iterator<Item = Rect> + '_ {
        let (tree, extra) = match &self.native {
            Some(native) => (native.tree.as_ref(), native.picture_targets.as_slice()),
            None => (self, &[][..]),
        };
        tree.zones()
            .skip(1)
            .map(|z| z.rect)
            .chain(extra.iter().copied())
    }

    /// Always false: the window is always there.
    pub fn is_empty(&self) -> bool {
        false
    }

    /// The zones under `p`, from the window down to the smallest, into `out` (cleared
    /// first). Empty when `p` is outside the window. At each level the topmost child that
    /// holds `p` wins, one that is not [`ZoneKind::Covered`] before one that is. When none
    /// does, the nearest child at most [`MIN_LEVEL_SIDE_DIP`] away that is not covered
    /// does (the topmost among equally near ones), and the walk goes on from the pixel of
    /// it nearest to `p`: a gap between rows or a parent's padding beside them picks what
    /// its nearest pixel inside a child picks, so crossing one never lights the whole
    /// parent for a frame between neighbours.
    ///
    /// Where that would light an empty layer ([`ZoneKind::Layer`]), the zones are the ones
    /// without any layer instead, if something not around it lights among them and no level
    /// but the layer is lost to the wheel.
    ///
    /// What lies under a dialog is in the chain too: when the walk passed over a
    /// covered child holding `p` for one on top, the deepest such one and its covered levels
    /// at `p` each go before the outermost level they wholly hold, else last, cut to the
    /// level before them so the chain stays nested.
    /// A point on such a zone is not in a gap: where it gives a level, the walk stops there
    /// instead of bridging to a neighbour, so a control under an overlap is never cut down
    /// to the sliver beside the neighbour.
    ///
    /// Where a tile and its inline link frame a thumbnail, the wheel also
    /// reaches the visible picture. Inside a form a narrow input can supply
    /// its own labelled row. Neither level takes part in the walk.
    ///
    /// Returns the point the walk ended at: `p`, or the pixel of the last child it stepped
    /// into from outside. Every zone of `out` holds `p` or that point.
    pub fn chain_into(&self, p: Point, out: &mut Vec<Zone>) -> Point {
        if let Some(native) = &self.native {
            let at = native.tree.chain_into(p, out);
            if out
                .iter()
                .skip(1)
                .any(|z| !z.wheel_only() && !holds(&z.rect, &native.client))
            {
                return at;
            }
        }
        if let Some(tree) = self.alternate_at(p) {
            return tree.chain_into(p, out);
        }
        out.clear();
        let Some(page) = &self.page else {
            return self.walk_into(p, out);
        };
        let at = self.page_chain(p, out, page);
        // Never replace a level already on the wheel. The page can have kept
        // just the frame, or the body too but lost controls inside it.
        if !page.dialogs.is_empty()
            && let Some(start) = out
                .iter()
                .rposition(|z| z.control == 50_032 && z.kind == ZoneKind::Part)
            && let Some(dialog) = page
                .dialogs
                .iter()
                .rev()
                .find(|d| d.window().rect == out[start].rect)
        {
            if start + 1 == out.len() {
                let frame = out[start];
                out.pop();
                let at = dialog.walk_into(at, out);
                out[start] = frame;
                for z in &mut out[start + 1..] {
                    *z = z.in_frame(frame.depth);
                }
                return at;
            }
            if at == p {
                dialog.extend_body(p, start, out);
            }
        }
        if !page.thumbnails.is_empty() {
            page.add_thumbnail(at, out);
        }
        if !page.fields.is_empty() {
            page.add_field(p, at, out, self.near_px);
        }
        at
    }

    /// Continue a placed body or list only where the dialog agrees on every
    /// level so far and the pointer hits a control. Never bridge a gap here.
    fn extend_body(&self, p: Point, frame: usize, out: &mut Vec<Zone>) {
        let base = out[frame].depth;
        let mut at = 0;
        for level in &out[frame + 1..] {
            if level.kind != ZoneKind::Part || !matches!(level.control, LAYOUT_GROUP | 50_008) {
                return;
            }
            let Some(child) = self.top_child_at(at, p) else {
                return;
            };
            if self.nodes[child].zone.in_frame(base) != *level {
                return;
            }
            at = child;
        }
        let keep = out.len();
        while let Some(child) = self.top_child_at(at, p) {
            let z = self.nodes[child].zone;
            let action = matches!(z.control, 50_000 | 50_005 | 50_007);
            if z.kind != ZoneKind::Part
                || z.raw_depth <= self.nodes[at].zone.raw_depth
                || (!action && !is_group(z.control))
            {
                break;
            }
            out.push(z.in_frame(base));
            if action {
                return;
            }
            at = child;
        }
        out.truncate(keep);
    }

    fn page_chain(&self, p: Point, out: &mut Vec<Zone>, page: &PageHits) -> Point {
        let at = self.walk_into(p, out);
        let Some((under, scale)) = &page.under_layers else {
            return at;
        };
        let lit = out.iter().rposition(|z| scale.worth_default(z));
        let Some(top) = lit.filter(|&i| out[i].kind == ZoneKind::Layer) else {
            return at;
        };
        let layer = out[top].rect;
        // Only where the box itself lights (a row or a link round it may in its place), and
        // the wheel loses nothing but the box.
        let mut level = ZoneLevel::default();
        let picked = level.build(out, *scale);
        let mut bare = Vec::with_capacity(16);
        under.walk_into(p, &mut bare);
        let better = picked.is_some_and(|z| z.rect == layer)
            && level
                .build(&mut bare, *scale)
                .is_some_and(|z| !holds(&z.rect, &layer))
            && out
                .iter()
                .all(|z| z.rect == layer || bare.iter().any(|b| b.rect == z.rect));
        out.clear();
        if better { under } else { self }.walk_into(p, out)
    }

    /// Reach a paragraph through its label. Its extra padding must not steal
    /// a gap that previously led to the next row.
    fn hit_rect(&self, index: usize) -> &Rect {
        let node = &self.nodes[index];
        if node.zone.control == DIALOG_PARAGRAPH && node.end - node.first == 1 {
            let child = &self.nodes[node.first as usize].zone;
            if child.control == 50_020 {
                return &child.rect;
            }
        }
        &node.zone.rect
    }

    /// [`ZoneTree::chain_into`] in this tree alone, after what `out` holds.
    fn walk_into(&self, p: Point, out: &mut Vec<Zone>) -> Point {
        let mut at = 0usize;
        let mut p = p;
        if !self.nodes[at].zone.rect.contains(p) {
            return p;
        }
        // The deepest covered child holding `p` the walk passed over, and the level it was
        // passed over for.
        let mut under = None;
        loop {
            let node = &self.nodes[at];
            out.push(node.zone);
            let (start, end) = (node.first as usize, node.end as usize);
            let mut covered = None;
            let mut hit = None;
            for c in (start..end).rev() {
                let z = &self.nodes[c].zone;
                if self.hit_rect(c).contains(p) {
                    if z.kind != ZoneKind::Covered {
                        hit = Some(c);
                        break;
                    }
                    covered.get_or_insert(c);
                }
            }
            match (hit, covered) {
                (Some(c), skipped) => {
                    under = skipped.map(|k| (k, out.len())).or(under);
                    at = c;
                    continue;
                }
                (None, Some(c)) => {
                    at = c;
                    continue;
                }
                (None, None) => {}
            }
            // A point on something covered is not in a gap: no bridge when what the walk
            // passed over gives a level here.
            if under.is_some_and(|(c, _)| self.under_piece(c, p, &node.zone).is_some()) {
                break;
            }
            // Only rectangles intersecting this square can bridge the gap.
            let mut near: Option<(u32, usize, Point)> = None;
            let top = p.y.saturating_sub_unsigned(self.bridge_px);
            let bottom = p.y.saturating_add_unsigned(self.bridge_px);
            let left = p.x.saturating_sub_unsigned(self.bridge_px);
            let right = p.x.saturating_add_unsigned(self.bridge_px);
            // Topmost first. Only a strictly nearer child replaces it.
            for c in (start..end).rev() {
                let r = self.hit_rect(c);
                if r.top > bottom
                    || r.bottom <= top
                    || r.left > right
                    || r.right <= left
                    || self.nodes[c].zone.kind == ZoneKind::Covered
                {
                    continue;
                }
                let q = nearest_inside(r, p);
                let d = p.x.abs_diff(q.x).max(p.y.abs_diff(q.y));
                if near.is_none_or(|(best, _, _)| d < best) {
                    near = Some((d, c, q));
                    // The direct pass found no hit, so one pixel is the closest possible.
                    if d == 1 {
                        break;
                    }
                }
            }
            match near {
                Some((_, c, q)) => {
                    at = c;
                    p = q;
                    under = None;
                }
                None => break,
            }
        }
        // Each goes before the outermost level it wholly holds, else last, cut to the level
        // before it; one under the floor or one with a level beside it is passed over for
        // its children.
        let mut moved = false;
        while let Some((c, from)) = under {
            let r = self.nodes[c].zone.rect;
            let to = (from..out.len())
                .find(|&i| holds(&r, &out[i].rect))
                .unwrap_or(out.len());
            let last = out[to - 1];
            if r.intersect(&last.rect).is_none() {
                break;
            }
            let next = out.get(to).map(|z| z.rect);
            let piece = self
                .piece(c, &last)
                .filter(|z| next.is_none_or(|n| !near_within(self.near_px, &z.rect, &n)));
            let mut from = to;
            if let Some(piece) = piece {
                moved |= next.is_some();
                out.insert(to, piece);
                from += 1;
            }
            under = self.top_child_at(c, p).map(|k| (k, from));
        }
        if moved {
            for (depth, z) in out.iter_mut().enumerate() {
                z.depth = u16::try_from(depth).unwrap_or(u16::MAX);
            }
        }
        p
    }

    /// Covered zone `c` cut to `last` as the level after it: `None` when that piece is
    /// under the floor or one with `last`.
    fn piece(&self, c: usize, last: &Zone) -> Option<Zone> {
        let z = self.nodes[c].zone;
        let rect = z.rect.intersect(&last.rect)?;
        let large = rect.width() >= self.bridge_px && rect.height() >= self.bridge_px;
        (large && !near_within(self.near_px, &last.rect, &rect)).then_some(Zone {
            rect,
            depth: last.depth.saturating_add(1),
            ..z
        })
    }

    /// The topmost child of `c` holding `p`.
    fn top_child_at(&self, c: usize, p: Point) -> Option<usize> {
        let node = &self.nodes[c];
        (node.first as usize..node.end as usize)
            .rev()
            .find(|&k| self.nodes[k].zone.rect.contains(p))
    }

    /// The first level the covered tail from `c` would add after `last`, if any.
    fn under_piece(&self, mut c: usize, p: Point, last: &Zone) -> Option<Zone> {
        loop {
            if let Some(piece) = self.piece(c, last) {
                return Some(piece);
            }
            c = self.top_child_at(c, p)?;
        }
    }

    /// [`ZoneTree::chain_into`] into a new vector.
    pub fn chain(&self, p: Point) -> Vec<Zone> {
        let mut out = Vec::new();
        self.chain_into(p, &mut out);
        out
    }
}

/// Which zone of the chain under the pointer is picked: the default level (the smallest
/// worth a screenshot, [`ZoneScale::worth_default`]), unless the wheel stepped to another
/// one, which stays picked until the pointer leaves it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ZoneLevel {
    /// The zone the wheel stepped to; `None` picks the default level.
    held: Option<Rect>,
    /// Index of the default level in the chain [`ZoneLevel::build`] last built.
    default: usize,
    /// A first-light choice still under the pointer as it drifts.
    settled: Option<Rect>,
    /// The placement checked on a wheel step and its extra node indices.
    /// Zero means unchecked or absent (node zero is always the window).
    wheel_tree: u64,
    extra: [u32; 2],
}

impl ZoneLevel {
    /// Whether a wheel step is keeping this level above or below the default.
    pub fn holds(&self, rect: Rect) -> bool {
        self.held == Some(rect)
    }

    /// Remember the alternate branch only while a wheel choice is held.
    pub fn expanded_hold(&self, p: Point) -> Option<Self> {
        if self.wheel_tree != 0 && self.extra[0] != 0 && self.held.is_some_and(|r| r.contains(p)) {
            Some(*self)
        } else {
            None
        }
    }

    /// A move within a held tab may now hit a different control behind it.
    /// Reuse at most two nodes, only in the same immutable placement.
    pub fn restore_wheel(
        &mut self,
        previous: Self,
        tree: &ZoneTree,
        p: Point,
        scale: ZoneScale,
        chain: &mut Vec<Zone>,
    ) -> Option<Zone> {
        let held = previous.held?;
        let tree = tree.alternate_at(p).unwrap_or(tree);
        if tree.revision != previous.wheel_tree || !held.contains(p) {
            return None;
        }
        let bounds = Self::page_bounds(chain)?;
        let choices = previous.extra.map(|i| tree.nodes[i as usize].zone);
        if !holds(&bounds, &held)
            || !choices
                .iter()
                .any(|z| z.kind == ZoneKind::Part && z.rect == held)
        {
            return None;
        }
        for z in choices {
            if z.kind == ZoneKind::Part && z.rect.contains(p) && holds(&bounds, &z.rect) {
                // Only a wheel choice may displace a different hit of the same
                // area. Keep its slot so every other step stays in order.
                if z.rect == held
                    && let Some(tied) = chain.iter_mut().find(|other| {
                        other.kind == ZoneKind::Part && area(&other.rect) == area(&held)
                    })
                {
                    *tied = z;
                } else {
                    self.insert_choice(chain, scale, z);
                }
            }
        }
        self.wheel_tree = tree.revision;
        self.extra = previous.extra;
        self.held = Some(held);
        self.pick(chain)
    }

    // A renderer or wrapper can have absorbed the Document. Stay inside
    // the visible page, including its monitor clip. Leave dialogs alone.
    fn page_bounds(chain: &[Zone]) -> Option<Rect> {
        if chain
            .iter()
            .any(|z| z.kind == ZoneKind::Covered || matches!(z.control, 50_009 | 50_032))
        {
            return None;
        }
        chain
            .iter()
            .find(|z| z.kind == ZoneKind::Part && (z.control == 50_030 || is_group(z.control)))
            .map(|z| z.rect)
    }

    fn insert_choice(&mut self, chain: &mut Vec<Zone>, scale: ZoneScale, z: Zone) -> bool {
        let size = area(&z.rect);
        let at = chain.partition_point(|level| area(&level.rect) > size);
        if at == 0
            || scale.near(&chain[at - 1].rect, &z.rect)
            || chain
                .get(at)
                .is_some_and(|next| area(&next.rect) == size || scale.near(&z.rect, &next.rect))
        {
            return false;
        }
        chain.insert(at, z);
        if at <= self.default {
            self.default += 1;
        }
        true
    }

    /// A page can put two surfaces under the same point without telling us
    /// which was painted last. Only an explicit wheel step visits the other
    /// branch. Add at most two whole hits, smallest first (e.g. a button
    /// inside a tab). Sort by area without changing the order or the default
    /// of the already built levels. The hover path itself stays nested.
    pub fn expand_wheel(
        &mut self,
        tree: &ZoneTree,
        p: Point,
        scale: ZoneScale,
        chain: &mut Vec<Zone>,
    ) {
        if self.wheel_tree != 0 || tree.native.is_some() {
            return;
        }
        let Some(lit) = chain.get(self.default) else {
            return;
        };
        if lit.kind != ZoneKind::Part
            || !is_group(lit.control)
            || !chain.last().is_some_and(|z| z.rect.contains(p))
        {
            return;
        }
        let Some(bounds) = Self::page_bounds(chain) else {
            return;
        };
        let web = |z: &Zone| matches!(z.control, 50_030 | LAYOUT_GROUP | ITEM_GROUP);
        let in_page = chain.iter().any(web);
        let tree = tree.alternate_at(p).unwrap_or(tree);
        self.wheel_tree = tree.revision;
        self.extra = [0; 2];
        let mut smallest_area = None;
        for &index in tree.placed.iter().rev() {
            let z = tree.nodes[index as usize].zone;
            if z.kind != ZoneKind::Part
                || !z.rect.contains(p)
                || !holds(&bounds, &z.rect)
                || !(in_page || web(&z))
                || !(is_group(z.control) || matches!(z.control, 50_000 | 50_004 | 50_005 | 50_019))
                || !scale.worth_default(&z)
            {
                continue;
            }
            // Keep a close frame around a control, but do not make a
            // large container another stop on the way to a small action.
            if let Some(inner) = smallest_area
                && is_group(z.control)
                && inner < area(&z.rect).div_ceil(2)
            {
                break;
            }
            if !self.insert_choice(chain, scale, z) {
                continue;
            }
            self.extra[usize::from(smallest_area.is_some())] = index;
            if smallest_area.replace(area(&z.rect)).is_some() {
                break;
            }
        }
    }

    /// Follow the same wheel choice when a cover changes its visible bounds.
    /// The new chain can have different indices even before the next build.
    pub fn reclip_held(&mut self, old: Rect, visible: Option<Rect>) {
        if self.holds(old) {
            self.held = visible;
        }
        if self.settled == Some(old) {
            self.settled = visible;
        }
    }

    /// Makes `chain` (largest first, as [`ZoneTree::chain`] gives it, after occlusion
    /// trimming) into levels in place, in one pass with no allocation: levels below the
    /// window under the floor ([`ZoneScale::large_enough`]) go, and a level that is one with
    /// the level above it ([`ZoneScale::near`]) collapses into it (the outer rectangle stays,
    /// the inner control wins except for labels or the window). Notes the default
    /// level, preferring a complete item over a padded action, and returns the pick.
    pub fn build(&mut self, chain: &mut Vec<Zone>, scale: ZoneScale) -> Option<Zone> {
        self.build_tracking(chain, scale, None)
    }

    /// As [`Self::build`] for a settled hover. On first light, a hit on a
    /// small button's icon can light the button, and a gap above or below
    /// a row can light its list. Keep that choice through a slight drift.
    /// An ordinary sweep and all the levels on the wheel stay as before.
    pub fn build_for_hover(
        &mut self,
        chain: &mut Vec<Zone>,
        scale: ZoneScale,
        p: Point,
        first: bool,
    ) -> Option<Zone> {
        let previous = self.settled;
        let picked = self.build(chain, scale)?;
        if !first && previous.is_none() {
            return Some(picked);
        }
        // A direct hit on the picture makes even a compact button a clear
        // target inside a large panel. Keep its padding with it, but never
        // reach into that button from a gap or displace a tab or row.
        if let [.., button, icon] = chain.as_slice()
            && button.control == 50_000
            && button.kind == ZoneKind::Part
            && icon.control == 50_006
            && icon.kind == ZoneKind::Part
            && is_group(chain[self.default].control)
            && chain[self.default].kind == ZoneKind::Part
            && button.rect.contains(p)
            && (previous == Some(button.rect)
                || first && self.held.is_none() && icon.rect.contains(p))
            && button.rect.width().min(button.rect.height()) >= scale.default_side_px
            && holds(&button.rect, &icon.rect)
            && button.rect.width() - icon.rect.width() <= scale.min_side_px
            && button.rect.height() - icon.rect.height() <= scale.min_side_px
        {
            self.default = chain.len() - 2;
            self.settled = Some(button.rect);
            return self.pick(chain);
        }
        if self.held.is_none()
            && !picked.rect.contains(p)
            && let Some(i) = chain[..self.default]
                .iter()
                .rposition(|z| z.rect.contains(p))
        {
            let list = chain[i];
            let row = chain[i + 1];
            let in_gap = if first {
                p.y.abs_diff(nearest_inside(&row.rect, p).y) > scale.row_edge_px
            } else {
                previous == Some(list.rect)
            };
            if in_gap
                && list.kind == ZoneKind::Part
                && list.control == 50_008
                && scale.worth_default(&list)
                && row.kind == ZoneKind::Part
                && row.control == 50_007
                && (row.rect.left..row.rect.right).contains(&p.x)
                && chain[i + 2..=self.default]
                    .iter()
                    .all(|z| z.kind == ZoneKind::Part && is_group(z.control))
            {
                self.default = i;
                self.settled = Some(list.rect);
                return Some(list);
            }
        }
        Some(picked)
    }

    /// Like [`Self::build`], following one source depth through level merges.
    /// A discarded level has no successor and stays absent from the result.
    pub fn build_tracking(
        &mut self,
        chain: &mut Vec<Zone>,
        scale: ZoneScale,
        mut selected: Option<&mut u16>,
    ) -> Option<Zone> {
        self.wheel_tree = 0;
        self.settled = None;
        let mut w = 0usize;
        for i in 0..chain.len() {
            let mut z = chain[i];
            if w > 0 && z.kind != ZoneKind::Window && !scale.large_enough(&z.rect) {
                continue;
            }
            // A cover can leave crossing pieces or just the link or
            // label. Extra page levels must still fit the original walk.
            if w > 0 && matches!(z.control, INLINE_PICTURE | COMPACT_FIELD) {
                if !holds(&chain[w - 1].rect, &z.rect) {
                    continue;
                }
                if let Some(child) = chain.get(i + 1) {
                    if !holds(&z.rect, &child.rect) {
                        continue;
                    }
                    if scale.near(&z.rect, &child.rect) {
                        if let Some(depth) = selected.as_deref_mut()
                            && *depth == z.depth
                        {
                            *depth = child.depth;
                        }
                        continue;
                    }
                }
                if z.control == COMPACT_FIELD {
                    z.control = LAYOUT_GROUP;
                }
            }
            if w > 0 && scale.near(&chain[w - 1].rect, &z.rect) {
                if let Some(depth) = selected.as_deref_mut()
                    && *depth == z.depth
                {
                    *depth = chain[w - 1].depth;
                }
                chain[w - 1].merge_inner(z);
                continue;
            }
            chain[w] = z;
            w += 1;
        }
        chain.truncate(w);
        self.default = chain
            .iter()
            .rposition(|z| scale.worth_default(z))
            .unwrap_or(0);
        // What lies underneath may sit between a zone and the one holding it.
        let real = |z: &Zone| z.kind != ZoneKind::Covered;
        // Inside a post, a link or a button, a layout wrapper (its text, its columns) is no
        // target of its own: the smallest control under the pointer lights, else the
        // whole post, link or button.
        if chain
            .get(self.default)
            .is_some_and(|z| z.control == LAYOUT_GROUP)
            && let Some(holder) = chain[..self.default]
                .iter()
                .rposition(|z| real(z) && matches!(z.control, 50_000 | 50_005 | ITEM_GROUP))
        {
            self.default = (holder + 1..self.default)
                .rev()
                .find(|&i| chain[i].control != LAYOUT_GROUP && scale.worth_default(&chain[i]))
                .unwrap_or(holder);
        }
        // A padded image link and a thumbnail at the side of a list
        // link belong to the action. Its row can still win below.
        if self.default > 0 && chain[self.default].control == 50_006 {
            let image = chain[self.default].rect;
            let link = chain[self.default - 1];
            // A logo inset on all sides is a separate picture. Allow only
            // rounding at a shared edge when taking the surrounding link.
            let inset = image
                .left
                .abs_diff(link.rect.left)
                .min(image.right.abs_diff(link.rect.right));
            if link.control == 50_005
                && real(&link)
                && holds(&link.rect, &image)
                && image.height() >= link.rect.height().div_ceil(2)
                && ((inset <= NEAR_RECT_PX
                    && image.width() >= image.height()
                    && image.width() >= link.rect.width() - link.rect.width() / 4)
                    || (image.width() <= link.rect.width() / 4
                        && self.default >= 2
                        && real(&chain[self.default - 2])
                        && matches!(chain[self.default - 2].control, 50_007 | 50_008)
                        && inset <= scale.default_side_px))
            {
                self.default -= 1;
            }
        }
        // A row-wide link or button is often just the padded hit target of
        // the item. Keep its full row lit, but allow a distinct small action.
        if let Some(up) = chain[..self.default.min(chain.len())]
            .iter()
            .rposition(real)
        {
            let inner = chain[self.default];
            let outer = chain[up];
            let row_action = matches!(outer.control, 50_007 | 50_011 | 50_019 | 50_024 | 50_029)
                && (matches!(inner.control, 50_000 | 50_005 | 50_025) || is_group(inner.control))
                && holds(&outer.rect, &inner.rect)
                && inner.rect.width() >= outer.rect.width() - outer.rect.width() / 4
                && inner.rect.height() >= outer.rect.height().div_ceil(2);
            // A chart or thumbnail inside a web card comes one wheel step
            // below it. Don't promote an entire page around a standalone image.
            let card_image = inner.control == 50_006
                && is_group(outer.control)
                && area(&inner.rect) <= area(&outer.rect) / 2
                && chain[..up].iter().any(|z| {
                    z.control == 50_030 && area(&outer.rect) <= area(&z.rect) / 2
                        // A narrow article column can still run the length of the page.
                        && (outer.control != LAYOUT_GROUP
                            || outer.rect.height() < z.rect.height() - z.rect.height() / 4)
                });
            // A pane and its content can differ only by a narrow gutter on
            // one side, such as a code editor's line numbers.
            let gutter = inner.control == LAYOUT_GROUP
                && outer.control == LAYOUT_GROUP
                && inner.rect.top == outer.rect.top
                && inner.rect.bottom == outer.rect.bottom
                && (inner.rect.left == outer.rect.left || inner.rect.right == outer.rect.right)
                && holds(&outer.rect, &inner.rect)
                && inner.rect.width() >= outer.rect.width() - outer.rect.width() / 4
                && outer.rect.width() - inner.rect.width() < scale.group_side_px
                && chain[..up].iter().any(|z| {
                    let doc = z.rect;
                    z.control == 50_030
                        && doc.top < outer.rect.top
                        && doc.bottom > outer.rect.bottom
                        && outer.rect.width() >= doc.width() - doc.width() / 4
                        && outer.rect.height() >= doc.height() - doc.height() / 4
                });
            // Empty space in a full-width row picks the combined app bar.
            // A real control in that row keeps its own default.
            let bare_row = outer.control == 50_040
                && matches!(inner.control, 50_010 | 50_018 | 50_021 | 50_037)
                && outer.rect.left == inner.rect.left
                && outer.rect.right == inner.rect.right;
            // A table's cell (Chromium gives row and cell both as DataItem), as tall as its
            // row: the row lights, the cell one wheel step below. An item inside another
            // that is no cell of it keeps its own default.
            let tol = scale.near_px.max(NEAR_RECT_PX);
            let table_cell = |outer: Zone, inner: Zone| {
                inner.control == 50_029
                    && outer.control == 50_029
                    && holds(&outer.rect, &inner.rect)
                    && inner.rect.top.abs_diff(outer.rect.top) <= tol
                    && inner.rect.bottom.abs_diff(outer.rect.bottom) <= tol
            };
            // The cell can have a padded text block or a compact list of
            // avatars. Neither should stop the walk up to the whole row.
            let avatar_list = outer.control == 50_029
                && inner.control == 50_008
                && inner.rect.height() < scale.group_side_px
                && holds(&outer.rect, &inner.rect)
                && match &chain[self.default + 1..] {
                    [image] => image.control == 50_006,
                    [item, image] => item.control == 50_007 && image.control == 50_006,
                    _ => false,
                };
            if outer.control == 50_029
                && ((row_action && inner.control == LAYOUT_GROUP) || avatar_list)
                && up > 0
                && real(&chain[up - 1])
                && table_cell(chain[up - 1], outer)
            {
                self.default = up - 1;
            } else if gutter || row_action || card_image || bare_row || table_cell(outer, inner) {
                self.default = up;
            }
        }
        self.pick(chain)
    }

    /// The picked zone of `chain` as [`ZoneLevel::build`] left it, for the pointer's
    /// current position. A zone held by the wheel that is no longer in the chain (the
    /// pointer left it) lets go, and the default level is picked again.
    pub fn pick(&mut self, chain: &[Zone]) -> Option<Zone> {
        if let Some(held) = self.held {
            if let Some(z) = chain.iter().find(|z| z.rect == held) {
                return Some(*z);
            }
            self.held = None;
        }
        chain
            .get(self.default.min(chain.len().saturating_sub(1)))
            .copied()
    }

    /// Steps one level per notch: `notches > 0` (wheel up) to larger zones, `< 0` to
    /// smaller ones, stopping at the window and at the smallest. Returns the new pick.
    pub fn wheel(&mut self, chain: &[Zone], notches: i32) -> Option<Zone> {
        let current = self.pick(chain)?;
        self.wheel_from(chain, current.rect, notches)
    }

    /// Step from the lit rectangle even when a worker has since supplied
    /// deeper levels and the chain now has a different default.
    pub fn wheel_from(&mut self, chain: &[Zone], lit: Rect, notches: i32) -> Option<Zone> {
        let last = chain.len().checked_sub(1)?;
        let default = self.default.min(last);
        let at = chain.iter().position(|z| z.rect == lit).unwrap_or(default);
        let to = (at as i64 - i64::from(notches)).clamp(0, last as i64) as usize;
        self.held = (to != default).then_some(chain[to].rect);
        Some(chain[to])
    }

    /// Back to the default level, as at the start of a session.
    pub fn reset(&mut self) {
        self.wheel_tree = 0;
        self.held = None;
        self.settled = None;
    }
}

/// Reusable scratch buffers for [`occlude_rects`] and [`occlude_rect_at`], kept across
/// hover frames so occlusion trimming allocates nothing per frame.
#[derive(Debug, Default)]
pub struct OccludeScratch {
    a: Vec<Rect>,
    b: Vec<Rect>,
}

impl OccludeScratch {
    /// Makes room for the most rectangles a subtraction step can hold (four strips of each
    /// of [`MAX_OCCLUDE_CANDIDATES`] candidates), so no later hover frame grows them.
    pub fn reserve(&mut self) {
        let most = 4 * MAX_OCCLUDE_CANDIDATES;
        self.a.reserve(most.saturating_sub(self.a.len()));
        self.b.reserve(most.saturating_sub(self.b.len()));
    }
}

/// Cap on intermediate candidate rectangles when computing all uncovered pieces of a zone.
/// Realistic desktops have 1–4; exceeding this falls back to pointer-guided [`occlude_rect_at`].
const MAX_OCCLUDE_CANDIDATES: usize = 32;

/// Computes every maximal uncovered axis-aligned rectangle of `zone` after subtracting all
/// `occluders` (windows above it in Z order), keeping only pieces with at least a third of
/// `zone`'s area and (when trimmed) passing [`zone_large_enough`]; with `keep_any` (the
/// top-level window's level, never dropped) every uncovered piece is kept. Results are written into
/// `out` (cleared first), sorted largest area first so the first piece containing a pointer
/// is the best one.
///
/// Returns `true` when the exact set fit within the candidate cap; `false` when the
/// occluder layout was too fragmented and the caller should fall back to [`occlude_rect_at`].
pub fn occlude_rects(
    zone: Rect,
    occluders: &[Rect],
    keep_any: bool,
    scratch: &mut OccludeScratch,
    out: &mut Vec<Rect>,
) -> bool {
    out.clear();
    if zone.is_empty() {
        return true;
    }
    if !occluders.iter().any(|c| zone.intersect(c).is_some()) {
        out.push(zone);
        return true;
    }
    let orig_area = if keep_any { 0 } else { area(&zone) };
    scratch.a.clear();
    scratch.a.push(zone);
    for &occ in occluders {
        if zone.intersect(&occ).is_none() {
            continue;
        }
        scratch.b.clear();
        for &cand in &scratch.a {
            if let Some(o) = cand.intersect(&occ) {
                push_uncovered_strips(cand, o, orig_area, None, &mut scratch.b);
            } else {
                scratch.b.push(cand);
            }
        }
        prune_dominated(&mut scratch.b);
        if scratch.b.len() > MAX_OCCLUDE_CANDIDATES {
            return false;
        }
        std::mem::swap(&mut scratch.a, &mut scratch.b);
        if scratch.a.is_empty() {
            return true;
        }
    }
    for &r in &scratch.a {
        if keep_any || r == zone || zone_large_enough(&r) {
            out.push(r);
        }
    }
    out.sort_unstable_by_key(|r| (std::cmp::Reverse(area(r)), r.left, r.top, r.right, r.bottom));
    true
}

/// The largest uncovered axis-aligned rectangle of `zone \ occluders` that still contains
/// `p`, or `None` if `p` is covered, less than a third of `zone` stays visible, or the
/// trimmed result fails [`zone_large_enough`]. With `keep_any` only a covered `p` gives
/// `None`.
pub fn occlude_rect_at(
    zone: Rect,
    p: Point,
    occluders: &[Rect],
    keep_any: bool,
    scratch: &mut OccludeScratch,
) -> Option<Rect> {
    if !zone.contains(p) {
        return None;
    }
    if !occluders.iter().any(|c| zone.intersect(c).is_some()) {
        return Some(zone);
    }
    let orig_area = if keep_any { 0 } else { area(&zone) };
    scratch.a.clear();
    scratch.a.push(zone);
    for &occ in occluders {
        if zone.intersect(&occ).is_none() {
            continue;
        }
        scratch.b.clear();
        for &cand in &scratch.a {
            if let Some(o) = cand.intersect(&occ) {
                push_uncovered_strips(cand, o, orig_area, Some(p), &mut scratch.b);
            } else {
                scratch.b.push(cand);
            }
        }
        prune_dominated(&mut scratch.b);
        if scratch.b.len() > MAX_OCCLUDE_CANDIDATES {
            scratch
                .b
                .sort_unstable_by_key(|r| std::cmp::Reverse(area(r)));
            scratch.b.truncate(MAX_OCCLUDE_CANDIDATES);
        }
        std::mem::swap(&mut scratch.a, &mut scratch.b);
        if scratch.a.is_empty() {
            return None;
        }
    }
    scratch
        .a
        .iter()
        .copied()
        .filter(|r| keep_any || *r == zone || zone_large_enough(r))
        .max_by_key(area)
}

/// Pushes the up to four maximal uncovered strips of `cand \ overlap` that hold at least a
/// third of `orig_area` (and contain `point`, when given).
fn push_uncovered_strips(
    cand: Rect,
    overlap: Rect,
    orig_area: u64,
    point: Option<Point>,
    out: &mut Vec<Rect>,
) {
    let strips = [
        // Left of overlap
        Rect {
            left: cand.left,
            top: cand.top,
            right: overlap.left,
            bottom: cand.bottom,
        },
        // Right of overlap
        Rect {
            left: overlap.right,
            top: cand.top,
            right: cand.right,
            bottom: cand.bottom,
        },
        // Above overlap
        Rect {
            left: cand.left,
            top: cand.top,
            right: cand.right,
            bottom: overlap.top,
        },
        // Below overlap
        Rect {
            left: cand.left,
            top: overlap.bottom,
            right: cand.right,
            bottom: cand.bottom,
        },
    ];
    for r in strips {
        if r.is_empty() {
            continue;
        }
        if let Some(p) = point
            && !r.contains(p)
        {
            continue;
        }
        if area(&r).saturating_mul(3) >= orig_area {
            out.push(r);
        }
    }
}

/// Drops any rectangle in `rects` that is wholly contained in another (keeping the first of
/// exact duplicates), in place.
fn prune_dominated(rects: &mut Vec<Rect>) {
    let mut w = 0usize;
    for i in 0..rects.len() {
        let r = rects[i];
        let dominated = rects[..w].iter().any(|o| holds(o, &r))
            || rects[i + 1..].iter().any(|o| holds(o, &r) && *o != r);
        if !dominated {
            rects[w] = r;
            w += 1;
        }
    }
    rects.truncate(w);
}

/// Maximum cells per side of the grid that [`ZoneTree::new`] finds parents with.
const GRID: usize = 32;

/// The window cut into `side` × `side` cells.
struct Grid {
    side: usize,
    left: i32,
    top: i32,
    col_scale: u64,
    row_scale: u64,
}

impl Grid {
    fn new(window: Rect, count: usize) -> Grid {
        // Aim for one cell per zone. Even a single large pane can otherwise
        // allocate a list in nearly all 1024 cells. The exact containment test
        // still decides parenthood when more candidates share a cell.
        let side = count.isqrt().clamp(1, GRID);
        // A cell need not have an exact size. Every part is clipped to
        // the window. Map its offsets monotonically into [0, side) using
        // a fixed-point scale so every point in a parent visits its cells.
        let scale = |len: u32| ((side as u64) << 32) / u64::from(len.max(1));
        Grid {
            side,
            left: window.left,
            top: window.top,
            col_scale: scale(window.width()),
            row_scale: scale(window.height()),
        }
    }

    /// The cell of a pixel inside the window.
    fn col_row(&self, x: i32, y: i32) -> (usize, usize) {
        let at = |v: i32, start: i32, scale: u64| {
            ((u64::from(v.abs_diff(start)) * scale) >> 32) as usize
        };
        (
            at(x, self.left, self.col_scale),
            at(y, self.top, self.row_scale),
        )
    }
}

/// The pixel of `r` (not empty) nearest to `p`.
fn nearest_inside(r: &Rect, p: Point) -> Point {
    Point {
        x: p.x.clamp(r.left, r.right - 1),
        y: p.y.clamp(r.top, r.bottom - 1),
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
    use crate::fixtures::{point, rect};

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

    /// The rectangles of the zones not under a dialog.
    fn on_top(parts: &[Zone]) -> Vec<Rect> {
        rects(
            &parts
                .iter()
                .copied()
                .filter(|z| z.kind != ZoneKind::Covered)
                .collect::<Vec<_>>(),
        )
    }

    /// The rectangles of the zones under a dialog.
    fn covered(parts: &[Zone]) -> Vec<Rect> {
        rects(
            &parts
                .iter()
                .copied()
                .filter(|z| z.kind == ZoneKind::Covered)
                .collect::<Vec<_>>(),
        )
    }

    const WINDOW: Rect = Rect {
        left: 0,
        top: 0,
        right: 1000,
        bottom: 800,
    };

    #[test]
    fn crossing_choices_leave_the_default_and_every_previous_wheel_step_in_order() {
        let page = part(rect(0, 80, 980, 800), 50_030);
        let header = part(rect(0, 80, 965, 178), 50_026);
        let column = part(rect(210, 80, 950, 800), LAYOUT_GROUP);
        let post = part(rect(210, 80, 640, 210), ITEM_GROUP);
        let tab = part(rect(170, 90, 300, 150), 50_019);
        let p = point(240, 110);
        let tree = ZoneTree::new(WINDOW, [page, header, tab, column, post]);
        let mut chain = tree.chain(p);
        let mut level = ZoneLevel::default();
        let scale = ZoneScale::new(100);
        let lit = level.build(&mut chain, scale).unwrap();
        assert_eq!(lit.rect, post.rect);
        assert_eq!(rects(&chain), [WINDOW, page.rect, column.rect, post.rect]);
        for _ in 0..2 {
            level.expand_wheel(&tree, p, scale, &mut chain);
            assert_eq!(level.pick(&chain), Some(lit));
            assert_eq!(level.wheel(&chain, i32::MAX), Some(chain[0]));
            for z in &chain[1..] {
                assert_eq!(level.wheel(&chain, -1), Some(*z));
            }
            assert_eq!(level.wheel(&chain, 1), Some(lit));
        }
        assert_eq!(
            rects(&chain),
            [WINDOW, page.rect, column.rect, post.rect, tab.rect]
        );
        assert_eq!(tree.chain(p).len(), 4);
    }

    #[test]
    fn a_wheel_choice_survives_an_equal_area_hit_after_a_one_pixel_move() {
        let page = part(rect(0, 80, 980, 800), 50_030);
        let header = part(rect(0, 80, 965, 178), 50_026);
        let column = part(rect(210, 80, 950, 800), LAYOUT_GROUP);
        let post = part(rect(210, 80, 640, 280), ITEM_GROUP);
        let tab = part(rect(170, 90, 330, 150), 50_019);
        let link = part(rect(246, 95, 406, 155), 50_005);
        let scale = ZoneScale::new(125);
        let tree = ZoneTree::at_scale(WINDOW, [page, header, tab, column, post, link], scale);
        let p = point(230, 90);
        let q = point(231, 90);
        for hover in [false, true] {
            let mut level = ZoneLevel::default();
            let mut chain = tree.chain(p);
            let first = if hover {
                level.build_for_hover(&mut chain, scale, p, true)
            } else {
                level.build(&mut chain, scale)
            };
            assert_eq!(first.unwrap().rect, post.rect);
            level.expand_wheel(&tree, p, scale, &mut chain);
            assert_eq!(
                level.wheel_from(&chain, post.rect, -1).unwrap().rect,
                tab.rect
            );
            for next in [q, p, q] {
                let previous = level.expanded_hold(next).unwrap();
                let mut chain = tree.chain(next);
                if hover {
                    level.build_for_hover(&mut chain, scale, next, false);
                } else {
                    level.build(&mut chain, scale);
                }
                let pick = level.restore_wheel(previous, &tree, next, scale, &mut chain);
                assert_eq!(pick.unwrap().rect, tab.rect);
                assert!(level.holds(tab.rect));
                assert!(
                    chain
                        .windows(2)
                        .all(|pair| area(&pair[0].rect) > area(&pair[1].rect))
                );
            }
        }
    }

    #[test]
    fn a_wheel_choice_stays_inside_the_visible_page_and_its_original_tree() {
        let page = part(rect(0, 80, 980, 800), 50_030);
        let column = part(rect(220, 80, 950, 800), 50_026);
        let header = part(rect(0, 80, 965, 178), 50_026);
        let tree = ZoneTree::new(WINDOW, [page, header, column]);
        let scale = ZoneScale::new(100);
        let p = point(350, 125);
        let mut chain = tree.chain(p);
        let mut level = ZoneLevel::default();
        let lit = level.build(&mut chain, scale).unwrap();
        level.expand_wheel(&tree, p, scale, &mut chain);
        assert_eq!(level.wheel(&chain, -1).unwrap().rect, header.rect);
        let prior = level.expanded_hold(p).unwrap();
        assert!(level.expanded_hold(point(350, 178)).is_none());
        for next in [tree.clone(), ZoneTree::new(WINDOW, [page, column])] {
            let mut chain = next.chain(p);
            if next.revision() == tree.revision() {
                for z in &mut chain {
                    z.rect.left = z.rect.left.max(200);
                }
            }
            let mut level = ZoneLevel::default();
            assert_eq!(level.build(&mut chain, scale), Some(lit));
            assert!(
                level
                    .restore_wheel(prior, &next, p, scale, &mut chain)
                    .is_none()
            );
            level.expand_wheel(&next, p, scale, &mut chain);
            assert_eq!(level.wheel(&chain, -1), Some(lit));
        }
    }

    #[test]
    fn zones_run_from_largest_to_smallest_even_across_branches() {
        let tree = ZoneTree::new(
            WINDOW,
            [
                zone(ZoneKind::Child, rect(760, 0, 900, 200)),
                zone(ZoneKind::Part, rect(100, 100, 600, 500)),
                zone(ZoneKind::Part, rect(-10, -20, 700, 700)),
            ],
        );
        let areas: Vec<_> = tree.zones().map(|z| area(&z.rect)).collect();
        assert_eq!(areas, [800_000, 490_000, 200_000, 28_000]);
    }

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
        let chain = tree.chain(point(120, 120));
        assert_eq!(
            rects(&chain),
            vec![
                WINDOW,
                rect(50, 50, 600, 500),
                rect(100, 100, 300, 200),
                rect(110, 110, 150, 130)
            ]
        );
        let depths: Vec<u16> = chain.iter().map(|z| z.depth).collect();
        assert_eq!(depths, vec![0, 1, 2, 3]);
        assert_eq!(
            rects(&tree.chain(point(700, 700))),
            vec![WINDOW],
            "outside every inner zone only the window"
        );
        assert!(tree.chain(point(1000, 10)).is_empty(), "outside");
    }

    #[test]
    fn a_window_waiting_for_parts_has_a_single_level() {
        let tree = ZoneTree::new(WINDOW, []);
        let mut chain = Vec::with_capacity(1);
        tree.chain_into(point(120, 120), &mut chain);
        assert_eq!(chain, [tree.window()]);
        tree.chain_into(point(-1, 120), &mut chain);
        assert!(chain.is_empty());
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
            tree.chain(point(950, 750))[1].rect,
            rect(900, 700, 1000, 800)
        );
        let twin = tree.chain(point(150, 150));
        assert_eq!(twin.len(), 2);
        assert_eq!(twin[1].kind, ZoneKind::Part, "inner kind wins a tie");
        assert_eq!(tree.window().kind, ZoneKind::Window);
    }

    #[test]
    fn grid_cells_stay_ordered_across_the_full_coordinate_range() {
        for (start, end) in [(i32::MIN, i32::MAX), (-110, 97), (i32::MAX - 2, i32::MAX)] {
            for count in [1, 9, 97, 1024] {
                let grid = Grid::new(rect(start, start, end, end), count);
                let mut last = 0;
                for i in 0..=128 {
                    let span = i64::from(end) - i64::from(start) - 1;
                    let p = (i64::from(start) + span * i / 128) as i32;
                    let (x, y) = grid.col_row(p, p);
                    assert_eq!(x, y);
                    assert!((last..grid.side).contains(&x));
                    last = x;
                }
            }
        }
    }

    #[test]
    fn parent_choice_is_independent_of_grid_size() {
        let window = rect(-993, -501, 6, 300);
        let lower = rect(-950, -410, -20, 280);
        let upper = rect(-970, -460, -35, 285);
        let child = rect(-93, 220, -36, 279);
        for copies in [1, 2, 15, 97, 1024] {
            let parts = [lower, upper]
                .into_iter()
                .chain(std::iter::repeat_n(child, copies));
            let tree = ZoneTree::new(window, parts.map(|r| zone(ZoneKind::Part, r)));
            assert_eq!(rects(&tree.chain(point(-40, 272))), [window, upper, child],);
        }
    }

    #[test]
    fn web_menu_rows_stay_with_the_menu_over_a_deeper_sidebar() {
        let page = rect(279, 227, 2625, 1397);
        let menu = rect(291, 873, 699, 1334);
        let row = rect(300, 1282, 690, 1325);
        let check = rect(300, 1236, 690, 1279);
        // Edge at 150%. The sidebar list holds the row but ends 4 px above the menu.
        let parts = clip_parts_to_ancestors(
            page,
            &[
                raw_part(page, None, 50_030),
                raw_part(rect(279, 227, 711, 1397), Some(0), 50_026),
                raw_part(rect(279, 294, 710, 1330), Some(1), 50_026),
                raw_part(rect(291, 606, 695, 1330), Some(2), 50_026),
                raw_part(rect(291, 1122, 695, 1330), Some(3), 50_008),
                raw_part(menu, Some(0), 50_026),
                raw_part(menu, Some(5), 50_009),
                raw_part(menu, Some(6), 50_026),
                raw_part(row, Some(7), 50_011),
                // A checkbox item is not a MenuItem, yet it belongs to the menu too.
                raw_part(check, Some(7), 50_002),
            ],
            ZoneScale::new(100),
        );
        let scale = ZoneScale::new(150);
        let tree = ZoneTree::at_scale(page, parts, scale);
        let mut chain = tree.chain(point(495, 1303));
        let mut level = ZoneLevel::default();
        assert_eq!(level.build(&mut chain, scale).unwrap().rect, row);
        let up = level.wheel(&chain, 1).unwrap();
        assert_eq!((up.rect, up.control), (menu, 50_009));
        let chain = tree.chain(point(495, 1257));
        assert_eq!(chain.last().map(|z| z.rect), Some(check));
        assert!(chain.iter().any(|z| z.rect == menu && z.control == 50_009));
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
        let chain = tree.chain(point(250, 250));
        assert_eq!(
            rects(&chain),
            vec![WINDOW, rect(200, 200, 400, 400), rect(220, 220, 260, 260)]
        );
        assert_eq!(
            rects(&tree.chain(point(100, 100))),
            vec![WINDOW, rect(0, 0, 300, 300)]
        );
    }

    /// The chain of [`sample`] under the part, built into levels at 100 %: the window, the
    /// outer pane, the inner pane (the default: the smallest worth a screenshot) and the
    /// 40 × 20 part.
    fn sample_levels(level: &mut ZoneLevel, p: Point) -> Vec<Zone> {
        let mut chain = sample().chain(p);
        level.build(&mut chain, ZoneScale::new(100));
        chain
    }

    #[test]
    fn bare_app_bar_rows_light_the_whole_band_with_the_row_one_step_down() {
        let tree = ZoneTree::new(
            WINDOW,
            [
                part(rect(0, 0, 1000, 80), 50_040),
                part(rect(0, 0, 1000, 40), 50_018),
                part(rect(40, 0, 200, 40), 50_019),
                part(rect(0, 40, 1000, 80), 50_021),
            ],
        );
        let mut level = ZoneLevel::default();
        for y in [20, 60] {
            let mut chain = tree.chain(point(500, y));
            level.reset();
            assert_eq!(level.build(&mut chain, ZoneScale::new(100)), Some(chain[1]));
            assert_eq!(level.wheel(&chain, -1), Some(chain[2]));
        }
        let mut tab = tree.chain(point(100, 20));
        assert_eq!(level.build(&mut tab, ZoneScale::new(100)), Some(tab[3]));
    }

    #[test]
    fn zone_level_picks_the_default_steps_with_the_wheel_and_stops_at_the_ends() {
        let mut level = ZoneLevel::default();
        let chain = sample_levels(&mut level, point(120, 120));
        assert_eq!(chain.len(), 4);
        assert_eq!(level.pick(&chain), Some(chain[2]), "the smallest worth it");
        assert_eq!(level.wheel(&chain, -1), Some(chain[3]), "smaller by wheel");
        assert_eq!(level.wheel(&chain, 1), Some(chain[2]));
        assert_eq!(
            level.wheel(&chain, 3),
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
        level.reset();
        assert_eq!(level.pick(&chain), Some(chain[2]));
    }

    #[test]
    fn zone_level_holds_while_the_pointer_stays_inside_and_resets_when_it_leaves() {
        let mut level = ZoneLevel::default();
        let at_part = sample_levels(&mut level, point(120, 120));
        // Up to the pane at (50, 50, 600, 500).
        level.wheel(&at_part, 1);
        let mut elsewhere_in_pane = sample().chain(point(400, 400));
        assert_eq!(
            level
                .build(&mut elsewhere_in_pane, ZoneScale::new(100))
                .map(|z| z.rect),
            Some(rect(50, 50, 600, 500))
        );
        // Back over the part: still the pane, it was never left.
        let at_part = sample_levels(&mut level, point(120, 120));
        assert_eq!(
            level.pick(&at_part).map(|z| z.rect),
            Some(rect(50, 50, 600, 500))
        );
        // Out of the pane: the default again, and it stays so on the way back.
        let mut outside = sample().chain(point(700, 700));
        assert_eq!(
            level
                .build(&mut outside, ZoneScale::new(100))
                .map(|z| z.rect),
            Some(WINDOW)
        );
        let at_part = sample_levels(&mut level, point(120, 120));
        assert_eq!(level.pick(&at_part), Some(at_part[2]));
    }

    #[test]
    fn zone_scale_turns_the_dip_rules_into_pixels() {
        // (scale, floor, near tolerance on a large zone, default side, default area).
        for (scale, floor, near, side, area_px) in [
            (100, 12, 6, 20, 1_800u32),
            (125, 15, 7, 25, 2_813),
            (150, 18, 9, 30, 4_050),
            (175, 21, 10, 35, 5_513),
            (200, 24, 12, 40, 7_200),
        ] {
            let s = ZoneScale::new(scale);
            let sq = |n: u32| rect(0, 0, n as i32, n as i32);
            assert!(s.large_enough(&sq(floor)), "{scale}: {floor} px passes");
            assert!(!s.large_enough(&sq(floor - 1)), "{scale}: one less fails");
            let big = rect(0, 0, 1000, 1000);
            let inset = |d: i32| rect(d, d, 1000 - d, 1000 - d);
            assert!(s.near(&big, &inset(near)), "{scale}: {near} px is near");
            assert!(!s.near(&big, &inset(near + 1)), "{scale}: one more is not");
            let sized = |w: u32, h: u32, control| part(rect(0, 0, w as i32, h as i32), control);
            let long = area_px.div_ceil(side);
            assert!(s.worth_default(&sized(side, long, 50_008)));
            assert!(!s.worth_default(&sized(side - 1, 4000, 50_008)), "too thin");
            assert!(
                !s.worth_default(&sized(side, long - 1, 50_008)),
                "too small"
            );
            assert!(
                !s.worth_default(&sized(1000, 1000, 50_038)),
                "separators stay on the wheel"
            );
        }
        // The 4 % share caps the tolerance on smaller zones, never under 2 px.
        let s = ZoneScale::new(150);
        let r = rect(0, 0, 100, 400);
        assert!(s.near(&r, &rect(4, 4, 96, 396)));
        assert!(!s.near(&r, &rect(5, 0, 100, 400)));
        let tiny = rect(0, 0, 30, 30);
        assert!(s.near(&tiny, &rect(2, 2, 28, 28)));
        assert!(!s.near(&tiny, &rect(3, 0, 30, 30)));
        assert_eq!(ZoneScale::new(0), ZoneScale::new(100));
    }

    #[test]
    fn crossing_a_chart_keeps_the_web_card_lit_and_the_chart_on_the_wheel() {
        let document = part(rect(0, 80, 1000, 800), 50_030);
        let card = part(rect(100, 150, 527, 339), 50_026);
        let chart = part(rect(397, 250, 503, 315), 50_006);
        let scale = ZoneScale::new(150);
        let tree = ZoneTree::at_scale(WINDOW, [document, card, chart], scale);
        let mut level = ZoneLevel::default();
        let mut chain = Vec::new();
        for x in 100..527 {
            tree.chain_into(point(x, 280), &mut chain);
            assert_eq!(level.build(&mut chain, scale).unwrap().rect, card.rect);
        }
        tree.chain_into(point(420, 280), &mut chain);
        level.build(&mut chain, scale);
        assert_eq!(level.wheel(&chain, -1).unwrap().rect, chart.rect);

        // An image on the main page and a button in a card still light.
        let page = part(rect(10, 90, 990, 790), 50_026);
        let button = part(chart.rect, 50_000);
        for (parent, child) in [(page, chart), (card, button)] {
            level.reset();
            let mut chain = vec![document, parent, child];
            assert_eq!(level.build(&mut chain, scale), Some(child));
        }
    }

    #[test]
    fn a_small_avatar_list_in_a_table_cell_keeps_the_row_lit() {
        let row = rect(344, 541, 1262, 579);
        let cell = rect(1000, 541, 1136, 579);
        let list = rect(1004, 544, 1082, 577);
        let avatar = rect(1029, 548, 1057, 573);
        for scale in [100, 150, 200] {
            let mut chain = vec![
                zone(ZoneKind::Window, sc(rect(0, 0, 1600, 920), scale)),
                part(sc(rect(344, 0, 1262, 920), scale), 50_036),
                part(sc(row, scale), 50_029),
                part(sc(cell, scale), 50_029),
                part(sc(list, scale), 50_008),
                part(sc(avatar, scale), 50_006),
            ];
            let mut level = ZoneLevel::default();
            let rule = ZoneScale::new(scale);
            assert_eq!(level.build(&mut chain, rule).unwrap().rect, sc(row, scale));
            for target in [cell, list, avatar] {
                assert_eq!(level.wheel(&chain, -1).unwrap().rect, sc(target, scale));
            }
        }
    }

    #[test]
    fn a_padded_table_cell_lights_the_row_except_on_a_control() {
        let row = rect(385, 730, 1185, 795);
        let cell = rect(889, 730, 1185, 795);
        let content = rect(898, 735, 1177, 790);
        let link = rect(908, 740, 1008, 766);
        for scale in [100, 150, 200] {
            let rules = ZoneScale::new(scale);
            let mut chain = vec![
                part(sc(row, scale), 50_029),
                part(sc(cell, scale), 50_029),
                part(sc(content, scale), LAYOUT_GROUP),
            ];
            let mut level = ZoneLevel::default();
            assert_eq!(level.build(&mut chain, rules).unwrap().rect, sc(row, scale));
            for target in [cell, content] {
                assert_eq!(level.wheel(&chain, -1).unwrap().rect, sc(target, scale));
            }
            level.reset();
            chain.push(part(sc(link, scale), 50_005));
            assert_eq!(
                level.build(&mut chain, rules).unwrap().rect,
                sc(link, scale)
            );
        }
    }

    #[test]
    fn a_picture_in_a_long_article_lights_the_picture() {
        let doc = rect(0, 0, 1600, 920);
        let column = rect(385, 100, 1186, 920);
        let image = rect(516, 371, 1055, 691);
        for scale in [100, 150, 200] {
            let mut chain = vec![
                part(sc(doc, scale), 50_030),
                part(sc(column, scale), LAYOUT_GROUP),
                part(sc(image, scale), 50_006),
            ];
            let mut level = ZoneLevel::default();
            let pick = level.build(&mut chain, ZoneScale::new(scale)).unwrap();
            assert_eq!(pick.rect, sc(image, scale));
            assert_eq!(level.wheel(&chain, 1).unwrap().rect, sc(column, scale));
        }
    }

    #[test]
    fn an_editor_with_a_narrow_gutter_lights_the_whole_pane() {
        let pane = rect(22, 78, 1578, 898);
        for scale in [100, 150, 200] {
            // A full-height article margin stays outside the content.
            let mut article = vec![
                part(sc(rect(0, 0, 1600, 920), scale), 50_030),
                part(sc(rect(245, 0, 1205, 920), scale), LAYOUT_GROUP),
                part(sc(rect(269, 0, 1205, 920), scale), LAYOUT_GROUP),
            ];
            let pick = ZoneLevel::default().build(&mut article, ZoneScale::new(scale));
            assert_eq!(pick, article.last().copied());
            for (inside, expected) in [
                (rect(65, 78, 1578, 898), pane),
                (rect(22, 78, 1535, 898), pane),
                (rect(322, 78, 1578, 898), rect(322, 78, 1578, 898)),
                (rect(65, 99, 1578, 898), rect(65, 99, 1578, 898)),
            ] {
                let mut chain = vec![
                    part(sc(rect(0, 0, 1600, 920), scale), 50_030),
                    part(sc(pane, scale), LAYOUT_GROUP),
                    part(sc(inside, scale), LAYOUT_GROUP),
                ];
                let mut level = ZoneLevel::default();
                let pick = level.build(&mut chain, ZoneScale::new(scale)).unwrap();
                assert_eq!(pick.rect, sc(expected, scale));
                assert_eq!(level.wheel(&chain, -1).unwrap().rect, sc(inside, scale));
            }
        }
    }

    #[test]
    fn padded_image_links_keep_the_whole_link_lit_and_the_image_on_the_wheel() {
        let doc = rect(0, 0, 1600, 920);
        for scale in [100, 150, 200] {
            for (link, image) in [
                (rect(192, 16, 292, 63), rect(192, 24, 292, 53)),
                (rect(658, 96, 865, 212), rect(683, 117, 864, 211)),
            ] {
                let mut chain = vec![
                    part(sc(doc, scale), 50_030),
                    part(sc(link, scale), 50_005),
                    part(sc(image, scale), 50_006),
                ];
                let mut level = ZoneLevel::default();
                let pick = level.build(&mut chain, ZoneScale::new(scale)).unwrap();
                assert_eq!(pick.rect, sc(link, scale));
                assert_eq!(level.wheel(&chain, -1).unwrap().rect, sc(image, scale));
            }
        }
    }

    #[test]
    fn a_thumbnail_at_the_side_of_a_list_link_lights_its_row() {
        let list = rect(474, 71, 1370, 920);
        let row = rect(474, 679, 916, 819);
        let link = rect(474, 679, 916, 781);
        let image = rect(487, 692, 567, 772);
        for scale in [100, 150, 200] {
            let mut chain = vec![
                part(sc(list, scale), 50_008),
                part(sc(row, scale), 50_007),
                part(sc(link, scale), 50_005),
                part(sc(image, scale), 50_006),
            ];
            let mut level = ZoneLevel::default();
            let rules = ZoneScale::new(scale);
            assert_eq!(level.build(&mut chain, rules).unwrap().rect, sc(row, scale));
            for target in [link, image] {
                assert_eq!(level.wheel(&chain, -1).unwrap().rect, sc(target, scale));
            }
            level.reset();
            chain.remove(1);
            assert_eq!(
                level.build(&mut chain, rules).unwrap().rect,
                sc(link, scale)
            );
            // An unlinked picture still stands alone.
            chain.remove(1);
            assert_eq!(
                level.build(&mut chain, rules).unwrap().rect,
                sc(image, scale)
            );
        }
    }

    #[test]
    fn zone_default_level_picks_controls_but_leaves_labels_and_small_icons_on_the_wheel() {
        // At 150 %: a window, a tool bar 90 px tall, a button in it.
        let window = rect(0, 0, 2400, 1500);
        let tree = ZoneTree::at_scale(
            window,
            [
                part(rect(0, 0, 2400, 90), 50_021),
                part(rect(10, 10, 80, 80), 50_000),
                part(rect(0, 200, 1800, 1400), 50_008),
                part(rect(0, 200, 1800, 350), 50_007),
                part(rect(20, 220, 1020, 320), 50_020),
                part(rect(1200, 220, 1260, 280), 50_006),
            ],
            ZoneScale::new(150),
        );
        let mut level = ZoneLevel::default();
        let pick = |level: &mut ZoneLevel, p: Point| {
            let mut chain = tree.chain(p);
            level.build(&mut chain, ZoneScale::new(150)).map(|z| z.rect)
        };
        assert_eq!(
            pick(&mut level, point(40, 40)),
            Some(rect(10, 10, 80, 80)),
            "a 46 DIP button is a useful target"
        );
        assert_eq!(
            pick(&mut level, point(500, 270)),
            Some(rect(0, 200, 1800, 350)),
            "the list item, not its text"
        );
        assert_eq!(
            pick(&mut level, point(1230, 250)),
            Some(rect(0, 200, 1800, 350)),
            "a 60 px image is too small"
        );
        assert_eq!(
            pick(&mut level, point(500, 1000)),
            Some(rect(0, 200, 1800, 1400)),
            "the list"
        );
        let mut chain = tree.chain(point(40, 40));
        level.build(&mut chain, ZoneScale::new(150));
        assert_eq!(
            level.wheel(&chain, 1).map(|z| z.rect),
            Some(rect(0, 0, 2400, 90)),
            "the toolbar by wheel up"
        );
    }

    #[test]
    fn a_classic_menu_bar_lights_at_the_height_windows_gives_it() {
        // Windows' menu bar is `SM_CYMENU` less its bottom line: 19, 24, 29 and 38 px at
        // 100, 125, 150 and 200 %, one pixel under the default level's side each time.
        for (scale, bar_height) in [(100, 19), (125, 24), (150, 29), (200, 38)] {
            let rules = ZoneScale::new(scale);
            let px = |dip: i32| dip * scale as i32 / 100;
            let window = rect(0, 0, px(800), px(600));
            let bar = rect(0, px(31), px(800), px(31) + bar_height);
            let item = Rect {
                right: px(37),
                ..bar
            };
            let tree = ZoneTree::at_scale(window, [part(bar, 50_010), part(item, 50_011)], rules);
            let mut level = ZoneLevel::default();
            let mut chain = tree.chain(point(px(10), px(40)));
            assert_eq!(chain.len(), 3, "{scale}: the item stays on the wheel");
            assert_eq!(
                level.build(&mut chain, rules).map(|z| z.rect),
                Some(bar),
                "{scale}: the menu bar lights, not the window"
            );
            // A bar still has a floor, and other parts keep theirs.
            let thin = part(rect(0, 0, px(800), px(16) - 1), 50_010);
            assert!(!rules.worth_default(&thin), "{scale}");
            assert!(!rules.worth_default(&part(bar, 50_033)), "{scale}");
        }
    }

    #[test]
    fn zone_compact_rows_tabs_and_links_light_with_their_label_one_step_down() {
        let scale = ZoneScale::new(150);
        for control in [50_007, 50_019, 50_024, 50_005, 50_000] {
            let row = rect(30, 30, 210, 63);
            let label = rect(36, 36, 164, 56);
            let tree = ZoneTree::at_scale(WINDOW, [part(row, control), part(label, 50_020)], scale);
            let mut chain = tree.chain(point(90, 40));
            let mut level = ZoneLevel::default();
            assert_eq!(level.build(&mut chain, scale).unwrap().rect, row);
            assert_eq!(level.wheel(&chain, -1).unwrap().rect, label);
            assert_eq!(level.wheel(&chain, 2).unwrap().rect, WINDOW);
        }
    }

    #[test]
    fn compact_actions_light_but_their_icons_and_labels_do_not() {
        let scale = ZoneScale::new(150);
        for (control, w, h) in [
            (50_000, 48, 48),
            (50_019, 77, 45),
            (50_011, 64, 36),
            (50_031, 96, 36),
        ] {
            let r = rect(0, 0, w, h);
            assert!(scale.worth_default(&part(r, control)));
            for decoration in [50_006, 50_020, 50_038] {
                assert!(!scale.worth_default(&part(r, decoration)));
            }
        }
        assert!(!scale.worth_default(&part(rect(0, 0, 24, 24), 50_000)));
    }

    #[test]
    fn inset_row_action_lights_the_whole_item_but_keeps_its_own_wheel_level() {
        let scale = ZoneScale::new(150);
        let row = rect(0, 0, 440, 60);
        let link = rect(12, 3, 411, 57);
        let separate = rect(14, 10, 110, 50);
        let tree = ZoneTree::at_scale(
            WINDOW,
            [
                part(row, 50_007),
                part(link, 50_005),
                part(separate, 50_000),
            ],
            scale,
        );
        let mut level = ZoneLevel::default();
        let mut chain = tree.chain(point(200, 30));
        assert_eq!(level.build(&mut chain, scale).unwrap().rect, row);
        assert_eq!(level.wheel(&chain, -1).unwrap().rect, link);
        level.reset();
        let mut chain = tree.chain(point(30, 30));
        assert_eq!(level.build(&mut chain, scale).unwrap().rect, separate);
    }

    #[test]
    fn a_table_cell_lights_its_whole_row_with_the_cell_one_step_down() {
        // Chromium gives a web table's row and its cells both as DataItem. The row is the
        // thing to capture; the wheel reaches the cell, and a control in it keeps its own.
        for scale in [100u32, 150, 200] {
            let s = |v: i32| v * scale as i32 / 100;
            let r = |l, t, rr, b| rect(s(l), s(t), s(rr), s(b));
            let z = ZoneScale::new(scale);
            let (table, row, cell) = (r(0, 0, 480, 300), r(0, 100, 480, 141), r(0, 100, 200, 141));
            let link = r(20, 110, 120, 130);
            let tree = ZoneTree::at_scale(
                WINDOW,
                [
                    part(table, 50_036),
                    part(row, 50_029),
                    part(cell, 50_029),
                    part(link, 50_005),
                    part(r(220, 100, 440, 141), 50_029),
                ],
                z,
            );
            let mut level = ZoneLevel::default();
            let mut chain = tree.chain(point(s(160), s(120)));
            assert_eq!(level.build(&mut chain, z).unwrap().rect, row, "{scale}");
            assert_eq!(level.wheel(&chain, -1).unwrap().rect, cell, "{scale}");
            level.reset();
            let mut chain = tree.chain(point(s(60), s(120)));
            assert_eq!(level.build(&mut chain, z).unwrap().rect, link, "{scale}");
        }
    }

    #[test]
    fn coincident_text_cannot_downgrade_a_terminal_surface_or_a_button() {
        for control in [50_025, 50_000] {
            let r = rect(10, 20, 600, 300);
            let tree = ZoneTree::new(WINDOW, [part(r, control), part(r, 50_020)]);
            let mut chain = tree.chain(point(50, 50));
            assert_eq!(
                ZoneLevel::default()
                    .build(&mut chain, ZoneScale::new(150))
                    .unwrap()
                    .control,
                control
            );
        }
    }

    #[test]
    fn zone_tree_of_an_empty_window_holds_only_it() {
        let tree = ZoneTree::new(
            rect(5, 5, 5, 5),
            [zone(ZoneKind::Child, rect(0, 0, 10, 10))],
        );
        assert_eq!(tree.len(), 1);
        assert!(tree.chain(point(5, 5)).is_empty());
    }

    #[test]
    fn zone_near_identical_nested_rects_collapse_to_one_level_and_tiny_zones_drop() {
        let tree = ZoneTree::new(
            WINDOW,
            [
                // Within 6 px of Window: collapses into Window, keeping ZoneKind::Window.
                zone(ZoneKind::Part, rect(5, 6, 994, 798)),
                // Container + inner Button within 4 px (4 % of 100) on every side: one level,
                // the outer rectangle with the inner kind.
                Zone {
                    rect: rect(100, 100, 300, 200),
                    kind: ZoneKind::Child,
                    depth: 1,
                    raw_depth: 0,
                    control: 0,
                },
                Zone {
                    rect: rect(103, 104, 296, 197),
                    kind: ZoneKind::Part,
                    depth: 2,
                    raw_depth: 0,
                    control: 50_000,
                },
                // Differs by 5 px on one side: kept as a separate level.
                Zone {
                    rect: rect(100, 100, 295, 200),
                    kind: ZoneKind::Part,
                    depth: 3,
                    raw_depth: 0,
                    control: 50_020,
                },
                // Container equal to its only child: skipped, inner kind wins.
                Zone {
                    rect: rect(400, 100, 600, 200),
                    kind: ZoneKind::Part,
                    depth: 1,
                    raw_depth: 0,
                    control: 50_026,
                },
                Zone {
                    rect: rect(400, 100, 600, 200),
                    kind: ZoneKind::Part,
                    depth: 2,
                    raw_depth: 0,
                    control: 50_000,
                },
                // Under 12 px on a side: dropped.
                zone(ZoneKind::Part, rect(50, 600, 150, 611)),
                zone(ZoneKind::Part, rect(50, 620, 61, 631)),
            ],
        );
        assert_eq!(tree.window().kind, ZoneKind::Window);
        let chain = tree.chain(point(150, 150));
        assert_eq!(
            chain.len(),
            3,
            "window, collapsed button, 5-px-smaller text"
        );
        assert_eq!(chain[1].rect, rect(100, 100, 300, 200), "outer rect stays");
        assert_eq!(chain[1].kind, ZoneKind::Part);
        assert_eq!(chain[1].control, 50_000, "inner kind wins collapse");
        assert_eq!(chain[2].control, 50_020);

        let equal_chain = tree.chain(point(450, 150));
        assert_eq!(
            equal_chain.len(),
            2,
            "container equal to only child skipped"
        );
        assert_eq!(equal_chain[1].control, 50_000);

        assert_eq!(
            tree.chain(point(80, 607)).len(),
            1,
            "thin 11-px zone dropped"
        );
        assert_eq!(tree.chain(point(55, 625)).len(), 1, "11x11 zone dropped");
    }

    #[test]
    fn zone_levels_follow_the_monitor_scale() {
        // A 16 px part: a level at 100 %, under the 18 px floor at 150 %.
        let small = rect(100, 100, 116, 116);
        let tree = |scale| ZoneTree::at_scale(WINDOW, [zone(ZoneKind::Part, small)], scale);
        let p = point(110, 110);
        assert_eq!(tree(ZoneScale::new(100)).chain(p).len(), 2);
        assert_eq!(tree(ZoneScale::new(150)).chain(p).len(), 1);
        // A pane 8 px inside a 400 px panel: two levels at 100 % (6 px), one at 150 % (9 px).
        let panel = rect(100, 100, 500, 500);
        let pane = rect(108, 108, 492, 492);
        let tree = |scale| {
            ZoneTree::at_scale(
                WINDOW,
                [zone(ZoneKind::Child, panel), zone(ZoneKind::Child, pane)],
                scale,
            )
        };
        let p = point(300, 300);
        assert_eq!(tree(ZoneScale::new(100)).chain(p).len(), 3);
        assert_eq!(tree(ZoneScale::new(150)).chain(p).len(), 2);
        // The same rules on a chain built per hit test.
        let mut chain = vec![
            zone(ZoneKind::Window, WINDOW),
            zone(ZoneKind::Child, panel),
            zone(ZoneKind::Child, pane),
        ];
        let mut level = ZoneLevel::default();
        level.build(&mut chain, ZoneScale::new(150));
        assert_eq!(rects(&chain), vec![WINDOW, panel]);
    }

    #[test]
    fn a_list_thumbnail_has_its_own_wheel_level_beyond_the_inline_link() {
        for percent in [100, 125, 150, 175, 200, 300] {
            let at = |r| sc(r, percent);
            let scale = ZoneScale::new(percent);
            let frame = at(WINDOW);
            let tile = at(web_rect(50, 180, 154, 270));
            let link = at(web_rect(50, 216, 142, 233));
            let photo = at(web_rect(50, 180, 142, 272));
            let visible = photo.intersect(&tile).unwrap();
            let raw = [
                raw_part(frame, None, 50_030),
                raw_part(at(web_rect(50, 40, 800, 700)), Some(0), 50_008),
                raw_part(at(web_rect(50, 180, 800, 270)), Some(1), 50_007),
                raw_part(tile, Some(2), LAYOUT_GROUP),
                raw_part(link, Some(3), 50_005),
                raw_part(photo, Some(4), 50_006),
            ];
            let build = |input: &[RawPart]| {
                ZoneTree::at_scale(frame, clip_parts_to_ancestors(frame, input, scale), scale)
            };
            let tree = build(&raw);
            let old = build(&raw[..5]);
            assert!(tree.snap_targets().eq(old.snap_targets()));
            for y in [tile.top, link.top - 1, link.top, tile.bottom - 1] {
                let p = Point { x: link.left, y };
                let mut chain = tree.chain(p);
                let mut level = ZoneLevel::default();
                assert_eq!(level.build(&mut chain, scale).unwrap().rect, tile);
                let picture = level.wheel(&chain, -1).unwrap();
                assert_eq!(picture.rect, visible);
                assert!(picture.wheel_only() && picture.shows_content());
                assert_eq!(picture.name(), part(photo, 50_006).name());
                assert_eq!(level.wheel(&chain, 1).unwrap().rect, tile);
                chain.retain(|z| z.rect != visible);
                assert_eq!(rects(&chain), rects(&old.chain(p)));
            }
            // A monitor edge or a foreground window can leave only the
            // line itself and a pixel of the picture at either end.
            let slit = Rect {
                top: link.top - 1,
                bottom: link.bottom + 1,
                ..frame
            };
            let through = |tree: &ZoneTree| {
                let mut chain = tree.chain(Point {
                    x: link.left,
                    y: link.top,
                });
                for z in &mut chain {
                    z.rect = z.rect.intersect(&slit).unwrap();
                }
                let pick = ZoneLevel::default().build(&mut chain, scale).unwrap();
                (pick.rect, rects(&chain))
            };
            assert_eq!(through(&tree), through(&old));
            // A shallower, wide action placed across the tile used to
            // bridge this corner. The extra wheel level must not win it.
            let action = part(at(web_rect(50, 180, 151, 254)), 50_000);
            let mut input = clip_parts_to_ancestors(frame, &raw, scale);
            input.push(action);
            let tree = ZoneTree::at_scale(frame, input, scale);
            let p = Point {
                x: action.rect.left,
                y: action.rect.bottom + 2,
            };
            let mut chain = tree.chain(p);
            let pick = ZoneLevel::default().build(&mut chain, scale).unwrap();
            assert_eq!(pick.rect, action.rect);
            // A different control, a second child or a hidden link is
            // insufficient evidence for looking past a parent's clip.
            let has_level =
                |input: &[RawPart]| build(input).chain(p).iter().any(|z| z.rect == visible);
            assert!(has_level(&raw));
            for (id, control) in [(0, 50_033), (1, 50_026), (2, 50_029), (4, 50_000)] {
                let mut other = raw;
                other[id].control = control;
                assert!(!has_level(&other));
            }
            let mut other = raw.to_vec();
            other.push(raw_part(link, Some(4), 50_020));
            assert!(!has_level(&other));
            let mut hidden = raw;
            hidden[4].skip = true;
            assert!(!has_level(&hidden));
        }
    }

    #[test]
    fn zone_part_overflowing_its_parent_is_clipped() {
        let raw = [
            // 0: List pane inside the window.
            raw_part(rect(100, 100, 500, 600), None, 50_008),
            // 1: Message row overflowing right and bottom out of the list.
            raw_part(rect(100, 550, 900, 650), Some(0), 50_007),
            // 2: Scrolled-out row completely below the list (still inside the window).
            raw_part(rect(100, 650, 500, 700), Some(0), 50_007),
            // 3: Sliver that clips to 400x3 (< 6 px tall) and must be dropped.
            raw_part(rect(100, 597, 500, 640), Some(0), 50_007),
            // 4: Offscreen container whose child must also be skipped.
            RawPart {
                rect: rect(600, 100, 900, 400),
                parent: None,
                control: 50_026,
                skip: true,
            },
            raw_part(rect(620, 120, 800, 200), Some(4), 50_000),
        ];
        let clipped = clip_parts_to_ancestors(WINDOW, &raw, ZoneScale::new(100));
        assert_eq!(clipped.len(), 2, "list and clipped row only");
        assert_eq!(clipped[0].rect, rect(100, 100, 500, 600));
        assert_eq!(clipped[1].rect, rect(100, 550, 500, 600));
    }

    #[test]
    fn zone_occlusion_trims_sides_picks_largest_rect_at_pointer_and_drops_mostly_covered() {
        let mut scratch = OccludeScratch::default();
        let mut out = Vec::new();
        let row = rect(100, 200, 800, 260);
        // Full-height covering window on the right: trimmed to uncovered left side.
        let right_cover = [rect(500, 0, 1200, 800)];
        assert!(occlude_rects(
            row,
            &right_cover,
            false,
            &mut scratch,
            &mut out
        ));
        assert_eq!(out, vec![rect(100, 200, 500, 260)]);

        // Corner cover leaving an L-shape: left strip (600x800) vs top strip (1000x400).
        let corner = [rect(600, 400, 1200, 1000)];
        assert!(occlude_rects(
            WINDOW,
            &corner,
            false,
            &mut scratch,
            &mut out
        ));
        assert_eq!(out, vec![rect(0, 0, 600, 800), rect(0, 0, 1000, 400)]);
        assert_eq!(
            occlude_rect_at(WINDOW, point(200, 200), &corner, false, &mut scratch),
            Some(rect(0, 0, 600, 800)),
            "in both strips: larger wins"
        );
        assert_eq!(
            occlude_rect_at(WINDOW, point(800, 200), &corner, false, &mut scratch),
            Some(rect(0, 0, 1000, 400)),
            "in top leg only: top strip wins"
        );

        // Mostly covered (only 150/700 = 21% left uncovered < 1/3): dropped.
        let heavy_cover = [rect(250, 0, 1200, 800)];
        assert!(occlude_rects(
            row,
            &heavy_cover,
            false,
            &mut scratch,
            &mut out
        ));
        assert!(out.is_empty(), "less than a third visible is dropped");
        assert_eq!(
            occlude_rect_at(row, point(150, 230), &heavy_cover, false, &mut scratch),
            None
        );
    }

    #[test]
    fn zone_gap_between_rows_keeps_a_row_lit_instead_of_their_pane() {
        // The rectangles of the user's log of 2026-12-12 (150 %): a list pane with three
        // items 4 px apart and a 48 px button 6 px under the pane, in a larger container.
        // Moving the pointer straight down over them lit the pane (or the container) for
        // one frame in every gap: row, pane, next row, a twitch at each crossing.
        let window = rect(1025, 0, 3840, 2114);
        let container = rect(1767, 489, 2151, 1695);
        let pane = rect(1767, 621, 2150, 1629);
        let rows = [
            rect(1782, 1395, 2135, 1443),
            rect(1779, 1447, 2138, 1565),
            rect(1782, 1569, 2135, 1617),
        ];
        let button = rect(1887, 1635, 1935, 1683);
        let tree = ZoneTree::at_scale(
            window,
            [
                part(container, 50_033),
                part(pane, 50_008),
                part(rows[0], 50_007),
                part(rows[1], 50_007),
                part(rows[2], 50_007),
                part(button, 50_000),
            ],
            ZoneScale::new(150),
        );
        let mut level = ZoneLevel::default();
        let mut lit = Vec::new();
        for y in 1400..1680 {
            let mut chain = tree.chain(point(1910, y));
            let pick = level.build(&mut chain, ZoneScale::new(150)).map(|z| z.rect);
            if lit.last() != Some(&pick) {
                lit.push(pick);
            }
        }
        let want: Vec<Option<Rect>> = rows.iter().chain([&button]).map(|&r| Some(r)).collect();
        assert_eq!(
            lit, want,
            "each gap belongs to the nearest row, never the pane"
        );
        // Far from every row, the pane itself still lights.
        let mut chain = tree.chain(point(1910, 900));
        assert_eq!(
            level.build(&mut chain, ZoneScale::new(150)).map(|z| z.rect),
            Some(pane)
        );
    }

    #[test]
    fn a_hidden_toolbar_leaves_no_slivers_of_its_buttons_over_the_address_field() {
        // Edge at 150 % off the new-tab page (recorded 2026-12-12): the favourites bar is
        // a toolbar with no bounds whose contents keep stale bounds across the bottom of
        // the address field. Cut to the band, they lay over the field's lower rows.
        // A plain wrapper with no bounds still passes its clip down.
        let edit = rect(327, 192, 1814, 228);
        let parts = [
            raw_part(rect(131, 120, 2030, 240), None, 50_033),
            raw_part(rect(131, 180, 2030, 240), Some(0), 50_021),
            raw_part(rect(245, 186, 1862, 234), Some(1), 50_026),
            raw_part(edit, Some(2), 50_004),
            raw_part(Rect::default(), Some(0), 50_021),
            raw_part(rect(140, 219, 188, 261), Some(4), 50_021),
            raw_part(rect(437, 219, 1040, 261), Some(4), 50_020),
            raw_part(rect(1046, 219, 1240, 261), Some(4), 50_005),
            raw_part(Rect::default(), Some(1), 50_033),
            raw_part(rect(1868, 186, 1916, 234), Some(8), 50_000),
        ];
        let window = rect(129, 120, 2031, 1641);
        let zones = clip_parts_to_ancestors(window, &parts, ZoneScale::new(100));
        assert_eq!(
            rects(&zones),
            [
                rect(131, 120, 2030, 240),
                rect(131, 180, 2030, 240),
                rect(245, 186, 1862, 234),
                edit,
                rect(1868, 186, 1916, 234),
            ]
        );
        let scale = ZoneScale::new(150);
        let tree = ZoneTree::at_scale(window, zones, scale);
        for y in edit.top..edit.bottom {
            for x in [500, 1100] {
                let mut chain = tree.chain(point(x, y));
                let picked = ZoneLevel::default().build(&mut chain, scale);
                assert_eq!(picked.map(|z| z.rect), Some(edit), "at ({x}, {y})");
            }
        }
    }

    #[test]
    fn zone_gaps_in_a_toolbar_keep_an_icon_lit_instead_of_the_bar_or_sidebar() {
        // The user's video and log of 2026-12-12 (T3 Code at 150 %): a sidebar with a list
        // panel and, 6 px under it, a footer bar of 48 px icons 6 px apart, the bar as tall
        // as the icons. Sliding along the icons lit the bar between each two; leaving the
        // panel for the footer lit the whole sidebar: the outline grew and shrank back.
        let button = |r| part(r, 50_000);
        let window = rect(0, 0, 3021, 2088);
        let sidebar = rect(0, 0, 384, 2088);
        let panel = rect(0, 132, 383, 2022);
        let row = rect(15, 1962, 368, 2010);
        let bar = rect(12, 2028, 371, 2076);
        let icons = [
            rect(12, 2028, 60, 2076),
            rect(66, 2028, 114, 2076),
            rect(120, 2028, 168, 2076),
            rect(174, 2028, 222, 2076),
        ];
        let tree = ZoneTree::at_scale(
            window,
            [button(sidebar), button(panel), button(row), button(bar)]
                .into_iter()
                .chain(icons.iter().map(|&r| button(r))),
            ZoneScale::new(150),
        );
        let mut level = ZoneLevel::default();
        let mut sweep = |points: &mut dyn Iterator<Item = Point>| {
            let mut lit = Vec::new();
            for p in points {
                let mut chain = tree.chain(p);
                let pick = level.build(&mut chain, ZoneScale::new(150)).map(|z| z.rect);
                if lit.last() != Some(&pick) {
                    lit.push(pick);
                }
            }
            lit
        };
        let along = sweep(&mut (20..215).map(|x| point(x, 2052)));
        let want: Vec<Option<Rect>> = icons.iter().map(|&r| Some(r)).collect();
        assert_eq!(along, want, "icon to icon, never the bar between them");
        let down = sweep(&mut (1990..2086).map(|y| point(90, y)));
        assert_eq!(
            down,
            vec![Some(row), Some(icons[1])],
            "row to icon, never the panel, the bar or the sidebar"
        );
    }

    #[test]
    fn settling_on_a_compact_icon_button_keeps_its_picture_on_the_wheel() {
        for percent in [100, 125, 150, 175, 200, 300] {
            let scale = ZoneScale::new(percent);
            let card = sc(web_rect(100, 100, 800, 540), percent);
            let button = sc(web_rect(720, 140, 744, 164), percent);
            let icon = sc(web_rect(724, 144, 740, 160), percent);
            let centre = point(icon.left + 1, icon.top + 1);
            let edge = point(button.left, button.top);
            let outside = point(button.left - 1, button.top);
            for (holder, content, want) in [
                (50_026, 50_006, button),
                (ITEM_GROUP, 50_006, button),
                (50_019, 50_006, card),
                (50_026, 50_020, card),
            ] {
                let tree = ZoneTree::at_scale(
                    sc(WINDOW, percent),
                    [
                        part(card, holder),
                        part(button, 50_000),
                        part(icon, content),
                    ],
                    scale,
                );
                let mut level = ZoneLevel::default();
                let pick = |level: &mut ZoneLevel, p, first| {
                    level
                        .build_for_hover(&mut tree.chain(p), scale, p, first)
                        .unwrap()
                        .rect
                };
                assert_eq!(pick(&mut level, centre, false), card);
                assert_eq!(pick(&mut level, edge, true), card);
                assert_eq!(pick(&mut level, centre, true), want);
                assert_eq!(pick(&mut level, edge, false), want);
                assert_eq!(pick(&mut level, outside, false), card);
                assert_eq!(pick(&mut level, centre, false), card);
                if want == button {
                    let mut chain = tree.chain(centre);
                    level.build_for_hover(&mut chain, scale, centre, true);
                    assert_eq!(level.wheel(&chain, -1).unwrap().rect, icon);
                    assert_eq!(pick(&mut level, centre, true), icon);
                    assert_eq!(level.wheel(&chain, 1).unwrap().rect, button);
                    assert_eq!(level.wheel(&chain, 1).unwrap().rect, card);
                    assert_eq!(pick(&mut level, centre, true), card);
                }
            }
        }
    }

    #[test]
    fn the_first_light_in_a_list_gap_keeps_the_row_on_the_wheel() {
        for percent in [100, 125, 150, 175, 200, 300] {
            let scale = ZoneScale::new(percent);
            let list = sc(web_rect(100, 100, 800, 700), percent);
            let row = sc(web_rect(120, 200, 780, 300), percent);
            let tree = ZoneTree::at_scale(
                sc(WINDOW, percent),
                [part(list, 50_008), part(row, 50_007)],
                scale,
            );
            let edge = (2 * percent).div_ceil(100) as i32;
            for (inside, dir) in [(row.top, -1), (row.bottom - 1, 1)] {
                let p = Point {
                    x: row.left + 20,
                    y: inside + dir * (edge + 1),
                };
                let mut level = ZoneLevel::default();
                let pick = |level: &mut ZoneLevel, p, first| {
                    level
                        .build_for_hover(&mut tree.chain(p), scale, p, first)
                        .unwrap()
                        .rect
                };
                assert_eq!(pick(&mut level, p, false), row);
                assert_eq!(pick(&mut level, p, true), list);
                let mut chain = tree.chain(p);
                level.build_for_hover(&mut chain, scale, p, false);
                assert_eq!(level.wheel(&chain, -1).unwrap().rect, row);
                assert_eq!(level.wheel(&chain, 1).unwrap().rect, list);
                level.reset();

                // The first pick protects the edge. Slight drift inside a gap
                // keeps a chosen list until a real row hit resumes following.
                let rim = Point { y: p.y - dir, ..p };
                assert_eq!(pick(&mut level, rim, true), row);
                assert_eq!(pick(&mut level, p, true), list);
                assert_eq!(pick(&mut level, rim, false), list);
                assert_eq!(pick(&mut level, Point { y: inside, ..p }, false), row);
                assert_eq!(pick(&mut level, p, false), row);
                assert_eq!(
                    pick(
                        &mut level,
                        Point {
                            x: row.left - 1,
                            ..p
                        },
                        true
                    ),
                    row
                );
            }
        }
    }

    #[test]
    fn a_list_gap_cannot_replace_a_control_or_a_wheel_choice() {
        let scale = ZoneScale::new(100);
        let list = part(web_rect(100, 100, 800, 700), 50_008);
        let row = part(web_rect(120, 200, 780, 300), 50_007);
        let p = Point { x: 250, y: 194 };
        for control in [50_000, 50_004, 50_005] {
            let action = part(web_rect(220, 200, 340, 244), control);
            let tree = ZoneTree::new(WINDOW, [list, row, action]);
            let mut chain = tree.chain(p);
            let mut level = ZoneLevel::default();
            let pick = level.build_for_hover(&mut chain, scale, p, true).unwrap();
            assert_eq!(pick.rect, action.rect);
            assert_eq!(level.wheel(&chain, 1).unwrap().rect, row.rect);
            let held = level.build_for_hover(&mut chain, scale, p, true).unwrap();
            assert_eq!(held.rect, row.rect);
        }
    }

    #[test]
    fn equidistant_one_pixel_gap_keeps_the_topmost_child_at_either_screen_edge() {
        for x in [i32::MIN, i32::MAX - 300] {
            let window = rect(x, 0, x + 300, 200);
            let left = rect(x + 10, 10, x + 100, 100);
            let right = rect(x + 101, 10, x + 191, 100);
            for (below, above) in [(left, right), (right, left)] {
                let tree = ZoneTree::new(window, [part(below, 50_000), part(above, 50_000)]);
                assert_eq!(rects(&tree.chain(point(x + 100, 35))), [window, above]);
            }
        }
    }

    #[test]
    fn zone_gap_pixel_picks_what_its_nearest_pixel_inside_the_part_picks() {
        // Recorded Edge dashboard at 150 % (bridge 18 px): a button 12 px inside its
        // group's right edge. Right of the group, a pixel within the bridge lights what the
        // group's own edge pixel lights, the button, so leaving the button lights the page
        // next and never the 1315 x 1162 group for a 13 px band in between.
        let scale = ZoneScale::new(150);
        let doc = rect(131, 240, 2030, 1640);
        let group = rect(423, 240, 1738, 1402);
        let button = rect(1583, 252, 1726, 299);
        let tree = ZoneTree::at_scale(
            rect(129, 120, 2031, 1641),
            [
                part(doc, 50_030),
                part(group, 50_026),
                part(rect(423, 240, 1738, 312), 50_020),
                part(button, 50_000),
            ],
            scale,
        );
        let mut level = ZoneLevel::default();
        let mut pick = |x: i32| {
            let mut chain = tree.chain(point(x, 280));
            level.build(&mut chain, scale).map(|z| z.rect)
        };
        assert_eq!(pick(1737), Some(button), "the group's edge pixel");
        for x in 1738..=1755 {
            assert_eq!(
                pick(x),
                Some(button),
                "x = {x} picks as its nearest pixel does"
            );
        }
        assert_eq!(pick(1756), Some(doc), "past the bridge, the page");
    }

    #[test]
    fn equal_area_button_under_empty_wrapper_beats_identical_sibling_pane() {
        let btn = rect(100, 100, 140, 132);
        // 40x32 Button under an empty wrapper, followed by an identical sibling Pane.
        // Both emit at depth 1 after the empty wrapper is dropped; the equal-area merge
        // must keep the Button so it stays hover-eligible by default.
        let parts = clip_parts_to_ancestors(
            WINDOW,
            &[
                raw_part(Rect::default(), None, 50_033),
                raw_part(btn, Some(0), 50_000),
                raw_part(btn, None, 50_033),
            ],
            ZoneScale::new(100),
        );
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0].depth, 1);
        assert_eq!(parts[1].depth, 1);

        let scale = ZoneScale::new(100);
        let tree = ZoneTree::at_scale(WINDOW, parts, scale);
        let mut chain = tree.chain(point(120, 116));
        assert_eq!(chain.len(), 2);
        assert_eq!(
            chain[1].control, 50_000,
            "Button must win equal-area merge over identical sibling Pane"
        );
        assert!(scale.worth_default(&chain[1]));
        let picked = ZoneLevel::default().build(&mut chain, scale);
        assert_eq!(picked.map(|z| z.rect), Some(btn));
        assert_eq!(picked.map(|z| z.control), Some(50_000));
    }

    #[test]
    fn equal_area_pane_wrapping_progress_bar_keeps_progress_bar_wheel_only() {
        let bar = rect(100, 100, 300, 124);
        // 200x24 Pane wrapping an identical ProgressBar: the deeper ProgressBar must win
        // the equal-area merge and stay wheel-only instead of letting the Pane light by default.
        let parts = clip_parts_to_ancestors(
            WINDOW,
            &[raw_part(bar, None, 50_033), raw_part(bar, Some(0), 50_012)],
            ZoneScale::new(100),
        );
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0].depth, 1);
        assert_eq!(parts[1].depth, 2);

        let scale = ZoneScale::new(100);
        let tree = ZoneTree::at_scale(WINDOW, parts, scale);
        let mut chain = tree.chain(point(200, 112));
        assert_eq!(chain.len(), 2);
        assert_eq!(
            chain[1].control, 50_012,
            "deeper ProgressBar must win equal-area merge over wrapping Pane"
        );
        assert!(!scale.worth_default(&chain[1]));
        let picked = ZoneLevel::default().build(&mut chain, scale);
        assert_eq!(
            picked.map(|z| z.kind),
            Some(ZoneKind::Window),
            "wheel-only ProgressBar must not light by default"
        );
    }

    #[test]
    fn identical_text_sibling_does_not_promote_earlier_button_over_overlapping_button() {
        let sibling = |rect, control| Zone {
            depth: 1,
            ..part(rect, control)
        };
        let btn_a = rect(100, 100, 200, 140);
        let btn_b = rect(150, 100, 250, 140);
        // Button A, overlapping Button B (later -> on top in overlap), then a Text sibling
        // identical to A. Merging Text into A must not give A Text's later input order and
        // steal B's hover in the overlap.
        let scale = ZoneScale::new(100);
        let tree = ZoneTree::at_scale(
            WINDOW,
            [
                sibling(btn_a, 50_000),
                sibling(btn_b, 50_000),
                sibling(btn_a, 50_020),
            ],
            scale,
        );
        let mut overlap = tree.chain(point(175, 120));
        let picked = ZoneLevel::default().build(&mut overlap, scale);
        assert_eq!(
            picked.map(|z| z.rect),
            Some(btn_b),
            "Button B must keep hover in the overlap with Button A"
        );
        let mut a_only = tree.chain(point(125, 120));
        let picked_a = ZoneLevel::default().build(&mut a_only, scale);
        assert_eq!(picked_a.map(|z| z.rect), Some(btn_a));
        assert_eq!(picked_a.map(|z| z.control), Some(50_000));
    }

    #[test]
    fn near_outer_pane_keeps_button_under_empty_wrapper_over_identical_sibling_pane() {
        let outer = rect(99, 99, 141, 133); // 42x34
        let inner = rect(100, 100, 140, 132); // 40x32, near outer (1 px per edge)
        // A 42x34 Pane containing a 40x32 Button under an empty wrapper plus an identical
        // 40x32 sibling Pane: both inner controls emit at depth 2 and merge into the near
        // outer Pane, so the Button's greater raw UIA depth (3 vs 2) must make it win.
        let parts = clip_parts_to_ancestors(
            WINDOW,
            &[
                raw_part(outer, None, 50_033),
                raw_part(Rect::default(), Some(0), 50_033),
                raw_part(inner, Some(1), 50_000),
                raw_part(inner, Some(0), 50_033),
            ],
            ZoneScale::new(100),
        );
        assert_eq!(parts.len(), 3);
        assert_eq!(parts[0].depth, 1);
        assert_eq!(parts[1].depth, 2);
        assert_eq!(parts[2].depth, 2);

        let scale = ZoneScale::new(100);
        let tree = ZoneTree::at_scale(WINDOW, parts, scale);
        let mut chain = tree.chain(point(120, 116));
        assert_eq!(chain.len(), 2);
        assert_eq!(chain[1].rect, outer);
        assert_eq!(
            chain[1].control, 50_000,
            "Button under empty wrapper must win near-rect merge over identical sibling Pane"
        );
        assert!(scale.worth_default(&chain[1]));
        let picked = ZoneLevel::default().build(&mut chain, scale);
        assert_eq!(picked.map(|z| z.rect), Some(outer));
        assert_eq!(picked.map(|z| z.control), Some(50_000));
    }

    const fn web_rect(left: i32, top: i32, right: i32, bottom: i32) -> Rect {
        Rect {
            left,
            top,
            right,
            bottom,
        }
    }

    #[test]
    fn a_dialog_keeps_its_button_when_a_deeper_column_holds_only_the_button() {
        let frame = web_rect(100, 100, 900, 700);
        let body = web_rect(120, 160, 880, 640);
        let button = web_rect(240, 240, 350, 280);
        let page = [
            raw_part(WINDOW, None, 50_030),
            raw_part(web_rect(0, 0, 600, 800), Some(0), 50_026),
            raw_part(web_rect(0, 0, 560, 800), Some(1), 50_026),
            raw_part(web_rect(0, 0, 520, 800), Some(2), 50_026),
            raw_part(frame, Some(0), LAYOUT_GROUP),
            raw_part(frame, Some(4), 50_032),
            raw_part(body, Some(5), LAYOUT_GROUP),
            raw_part(button, Some(6), 50_000),
        ];
        let scale = ZoneScale::new(100);
        let placed = |raw: &[RawPart]| {
            ZoneTree::at_scale(WINDOW, clip_parts_to_ancestors(WINDOW, raw, scale), scale)
        };
        let tree = placed(&page);
        let p = Point { x: 255, y: 250 };
        let mut chain = tree.chain(p);
        let mut level = ZoneLevel::default();
        assert_eq!(level.build(&mut chain, scale).unwrap().rect, button);
        assert_eq!(rects(&chain), [WINDOW, frame, body, button]);
        assert!(chain.iter().all(|z| z.raw_depth == 0));
        assert_eq!(level.wheel(&chain, 1).unwrap().rect, body);
        assert_eq!(level.wheel(&chain, -1).unwrap().rect, button);
        // No reaching across a gap, into a sibling of the body, or for a label.
        let beside = tree.chain(Point { x: 239, y: 250 });
        assert_eq!(rects(&beside), [WINDOW, frame, body]);
        for other in [
            raw_part(button, Some(5), 50_000),
            raw_part(button, Some(6), 50_020),
        ] {
            let mut raw = page;
            raw[7] = other;
            assert_eq!(rects(&placed(&raw).chain(p)), rects(&beside));
        }
    }

    #[test]
    fn a_dialog_over_the_whole_page_covers_the_page_behind_it() {
        // A consent wall: the dialog (Chromium's Window for role=dialog) covers the visible
        // page, inside a portal wrapper at the end of the body. What is behind it goes
        // under it, at any scale; a dialog that leaves part of the page free covers
        // nothing.
        for scale in [100u32, 150, 200] {
            let s = |v: i32| v * scale as i32 / 100;
            let r = |l, t, rr, b| rect(s(l), s(t), s(rr), s(b));
            let doc = r(0, 0, 1600, 920);
            let story = r(176, 200, 900, 600);
            for (wall, hidden) in [(r(0, 0, 1600, 920), true), (r(0, 0, 1600, 700), false)] {
                let raw = vec![
                    raw_part(doc, None, 50_030),
                    raw_part(r(0, -400, 1600, 3000), Some(0), LAYOUT_GROUP),
                    raw_part(story, Some(1), 50_026),
                    raw_part(r(200, 220, 400, 260), Some(2), 50_005),
                    raw_part(r(0, 0, 1600, 920), Some(0), LAYOUT_GROUP),
                    raw_part(wall, Some(4), 50_032),
                    raw_part(r(500, 300, 1100, 700), Some(5), 50_026),
                    raw_part(r(900, 620, 1060, 660), Some(6), 50_000),
                ];
                let parts = clip_parts_to_ancestors(doc, &raw, ZoneScale::new(scale));
                let (lit, under) = (on_top(&parts), covered(&parts));
                let link = r(200, 220, 400, 260);
                assert_eq!(lit.contains(&story), !hidden, "{scale} {wall:?}");
                assert_eq!(lit.contains(&link), !hidden, "{scale} {wall:?}");
                assert_eq!(under.contains(&story), hidden, "{scale} {wall:?}");
                assert_eq!(under.contains(&link), hidden, "{scale} {wall:?}");
                assert!(lit.contains(&r(900, 620, 1060, 660)), "{scale} {wall:?}");
                assert_eq!(lit[..2], [doc, r(0, 0, 1600, 920)]);
            }
        }
    }

    #[test]
    fn a_control_wholly_beside_a_dialog_short_of_the_scrollbar_still_lights() {
        let doc = web_rect(0, 80, 1600, 1000);
        let (tab, story) = (web_rect(1576, 300, 1600, 380), web_rect(640, 320, 780, 366));
        let wall = web_rect(0, 80, 1576, 1000);
        let raw = [
            raw_part(doc, None, 50_030),
            raw_part(tab, Some(0), 50_000),
            raw_part(story, Some(0), 50_000),
            raw_part(wall, Some(0), 50_032),
            raw_part(web_rect(1010, 680, 1190, 728), Some(3), 50_000),
        ];
        for scale in SCALES {
            let lit = |x, y| lit_at(doc, &raw, Point { x, y }, scale).map(|(r, _)| r);
            assert_eq!(lit(1588, 340), Some(sc(tab, scale)), "{scale}");
            assert_ne!(lit(700, 340), Some(sc(story, scale)), "{scale}");
        }
    }

    #[test]
    fn a_dialog_in_an_inner_page_stays_under_a_later_one_over_everything() {
        let doc = web_rect(0, 80, 1600, 1000);
        let frame = web_rect(200, 280, 800, 550);
        let button = web_rect(1010, 680, 1190, 728);
        // With and without an older dialog over everything holding the inner page.
        let older = [
            raw_part(doc, None, 50_030),
            raw_part(doc, Some(0), 50_032),
            raw_part(frame, Some(1), 50_030),
            raw_part(frame, Some(2), 50_026),
            raw_part(frame, Some(3), 50_032),
            raw_part(doc, Some(0), 50_032),
            raw_part(button, Some(5), 50_000),
        ];
        let plain = [
            raw_part(doc, None, 50_030),
            raw_part(frame, Some(0), 50_030),
            raw_part(frame, Some(1), 50_026),
            raw_part(frame, Some(2), 50_032),
            raw_part(doc, Some(0), 50_032),
            raw_part(button, Some(4), 50_000),
        ];
        for scale in SCALES {
            for raw in [&older[..], &plain] {
                let lit = |x, y| lit_at(doc, raw, Point { x, y }, scale).map(|(r, _)| r);
                let of = raw.len();
                assert_eq!(lit(300, 320), Some(sc(doc, scale)), "{of} parts {scale}");
                assert_eq!(
                    lit(1100, 700),
                    Some(sc(button, scale)),
                    "{of} parts {scale}"
                );
            }
        }
    }

    #[test]
    fn thousands_of_full_page_dialogs_leave_the_last_on_top_with_its_ancestors() {
        // Dialogs over the whole page, by turns beside the one before and inside it: only
        // the last one, its button and the dialog holding it stay on top. Only that last one
        // covers anything, once after the pass, so the pass stays linear.
        const DIALOGS: usize = 4000;
        let doc = rect(0, 0, 1600, 920);
        let button = rect(20, 20, 60, 60);
        let mut raw = vec![raw_part(doc, None, 50_030)];
        for k in 0..DIALOGS {
            let parent = if k % 2 == 0 { 0 } else { 2 * k - 1 };
            raw.push(raw_part(doc, Some(parent), 50_032));
            raw.push(raw_part(button, Some(raw.len() - 1), 50_000));
        }
        for scale in SCALES {
            let parts = clip_parts_to_ancestors(doc, &raw, ZoneScale::new(scale));
            assert_eq!(on_top(&parts), [doc, doc, doc, button], "{scale}");
            assert_eq!(covered(&parts).len(), 2 * DIALOGS - 3, "{scale}");
        }
    }

    #[test]
    fn extreme_provider_bounds_clip_without_overflow() {
        // Unclipped provider bounds can be anything: two nested Groups six hundred million
        // pixels each way, one inset by three, in an ordinary page.
        let big = rect(-600_000_000, -600_000_000, 600_000_000, 600_000_000);
        let doc = rect(0, 0, 1600, 920);
        let inset = rect(big.left + 3, big.top + 3, big.right - 3, big.bottom - 3);
        for extreme in [big, inset, rect(i32::MIN, i32::MIN, i32::MAX, i32::MAX)] {
            let raw = [
                raw_part(doc, None, 50_030),
                raw_part(extreme, Some(0), 50_026),
                raw_part(inset, Some(1), 50_026),
                raw_part(rect(i32::MIN, 0, i32::MAX, 40), Some(2), 50_026),
                raw_part(rect(0, 40, 800, 920), Some(1), 50_032),
            ];
            for scale in SCALES {
                let parts = clip_parts_to_ancestors(doc, &raw, ZoneScale::new(scale));
                assert!(parts.iter().all(|z| doc.intersect(&z.rect) == Some(z.rect)));
            }
        }
    }

    #[test]
    fn a_layer_over_a_page_toolbar_lights_its_controls() {
        let doc = web_rect(0, 80, 1600, 1000);
        let column = web_rect(400, 80, 1000, 1000);
        let toolbar = web_rect(400, 80, 1000, 133);
        // Narrower than the page, flush with its left edge or, mirrored, its right edge: it
        // does not scroll under the toolbar, a dialog or not, wherever it starts.
        for (left, right) in [(400, 800), (600, 1000)] {
            for (top, control) in [(60, 50_032), (80, 50_032), (60, 50_026), (80, 50_026)] {
                let close = web_rect(right - 40, 90, right - 8, 122);
                let list = web_rect(left + 20, 220, right - 20, 300);
                let raw = vec![
                    raw_part(doc, None, 50_030),
                    raw_part(column, Some(0), LAYOUT_GROUP),
                    raw_part(toolbar, Some(1), LAYOUT_GROUP),
                    raw_part(web_rect(left, top, right, 480), Some(1), control),
                    raw_part(close, Some(3), 50_000),
                    raw_part(web_rect(left, 200, right, 400), Some(3), 50_026),
                    raw_part(list, Some(5), LAYOUT_GROUP),
                ];
                let at = Point {
                    x: right - 24,
                    y: 106,
                };
                for scale in SCALES {
                    let (lit, _) = chain_at(doc, &raw, at, scale);
                    assert_eq!(
                        lit.map(|(r, _)| r),
                        Some(sc(close, scale)),
                        "{left} {top} {control} at {scale}"
                    );
                }
            }
        }
    }

    #[test]
    fn unbounded_wrappers_pass_on_the_page_but_a_link_owns_its_box() {
        let page = rect(0, 0, 800, 600);
        for (control, expected) in [(50_033, ZoneKind::Layer), (50_005, ZoneKind::Part)] {
            let mut raw = vec![
                raw_part(page, None, 50_030),
                raw_part(Rect::default(), Some(0), control),
                raw_part(Rect::default(), Some(1), 50_026),
                raw_part(page, Some(2), 50_026),
            ];
            let clipped =
                |input: &[RawPart]| clip_parts_to_ancestors(page, input, ZoneScale::new(100));
            assert_eq!(clipped(&raw)[1].kind, expected);
            raw.push(raw_part(rect(10, 10, 50, 50), Some(3), 50_000));
            assert_eq!(clipped(&raw)[1].kind, ZoneKind::Part);
        }
    }

    #[test]
    fn an_empty_layer_over_a_page_hides_nothing() {
        // x.com: a feed in two columns that reach below the view, then the empty box for
        // pop-up messages over nearly all of the page, and a card beside that box.
        let doc = web_rect(0, 0, 1280, 720);
        let layer = web_rect(20, 20, 1260, 680);
        let post = web_rect(200, 300, 800, 460);
        let avatar = web_rect(215, 312, 255, 352);
        // It crosses the edge of the feed, over the layer.
        let card = web_rect(90, 500, 490, 620);
        let page = [
            raw_part(doc, None, 50_030),
            raw_part(web_rect(200, 0, 1000, 1900), Some(0), 50_026),
            raw_part(web_rect(200, 100, 800, 1900), Some(1), 50_026),
            raw_part(post, Some(2), 50_026),
            raw_part(avatar, Some(3), 50_005),
            raw_part(web_rect(200, 460, 800, 700), Some(2), 50_026),
            raw_part(layer, Some(0), 50_026),
            raw_part(card, Some(0), 50_026),
        ];
        let with = |more: &[RawPart]| [&page[..], more].concat();
        let hidden = RawPart {
            skip: true,
            ..raw_part(web_rect(400, 400, 800, 500), Some(6), 50_020)
        };
        let mut layout = page;
        layout[6].control = LAYOUT_GROUP;
        for scale in SCALES {
            let lit = |raw: &[RawPart], x: i32, y: i32| {
                chain_at(doc, raw, Point { x, y }, scale).0.map(|(r, _)| r)
            };
            for raw in [
                page.to_vec(),
                layout.to_vec(),
                with(&[hidden]),
                with(&[raw_part(web_rect(20, 20, 1260, 600), Some(6), 50_026)]),
            ] {
                assert_eq!(lit(&raw, 600, 440), Some(sc(post, scale)));
                assert_eq!(lit(&raw, 235, 332), Some(sc(avatar, scale)));
                assert_eq!(lit(&raw, 120, 600), Some(sc(card, scale)));
                assert_eq!(lit(&raw, 300, 600), Some(sc(card, scale)));
            }
            // Where nothing else is, the layer still lights.
            assert_eq!(lit(&page, 100, 200), Some(sc(layer, scale)));
            // A pop-up beside the layer stays on top of what it lies over: a message within a
            // post, and a card with a button over a pinned header.
            let text = web_rect(310, 390, 490, 430);
            let button = web_rect(560, 105, 685, 136);
            let message = with(&[
                raw_part(web_rect(300, 380, 500, 440), Some(0), LAYOUT_GROUP),
                raw_part(text, Some(8), 50_020),
            ]);
            let header = [
                raw_part(doc, None, 50_030),
                raw_part(web_rect(200, 60, 800, 700), Some(0), 50_026),
                raw_part(web_rect(0, 60, 1280, 140), Some(0), 50_026),
                raw_part(layer, Some(0), 50_026),
                raw_part(web_rect(300, 100, 700, 220), Some(0), 50_026),
                raw_part(button, Some(4), 50_000),
            ];
            assert_eq!(lit(&message, 400, 410), Some(sc(message[8].rect, scale)));
            assert_eq!(lit(&header, 600, 120), Some(sc(button, scale)));
            // Beside them the header lights, not the layer.
            assert_eq!(lit(&header, 900, 120), Some(sc(header[2].rect, scale)));
            // A message in it, a panel narrower than the page or an embedded page not read
            // yet covers the feed as before.
            let message = raw_part(web_rect(850, 150, 1250, 670), Some(6), 50_026);
            let (mut panel, mut embedded) = (page, page);
            panel[6].rect = web_rect(120, 50, 1130, 670);
            embedded[6].control = 50_033;
            for raw in [with(&[message]), panel.to_vec(), embedded.to_vec()] {
                assert_eq!(lit(&raw, 600, 440), Some(sc(raw[6].rect, scale)));
            }
        }
    }

    /// A feed whose posts would all fit in the empty layer over them, but not its column.
    fn feed_under_a_layer() -> (Rect, Vec<RawPart>) {
        let doc = web_rect(0, 80, 1600, 1000);
        let mut page = vec![
            raw_part(doc, None, 50_030),
            raw_part(web_rect(200, 80, 800, 1000), Some(0), 50_026),
            raw_part(web_rect(200, 220, 800, 440), Some(1), 50_026),
            raw_part(web_rect(200, 448, 800, 660), Some(1), 50_026),
            raw_part(web_rect(810, 80, 1100, 1000), Some(0), 50_026),
        ];
        page.push(raw_part(web_rect(20, 100, 1580, 960), Some(0), 50_026));
        (doc, page)
    }

    #[test]
    fn gaps_under_an_empty_layer_pick_the_nearest_as_without_it() {
        let (doc, page) = feed_under_a_layer();
        let bare = &page[..5];
        for scale in SCALES {
            for y in (90..995).step_by(5) {
                // Across the posts, the gap between the columns, and the layer's own edge.
                for x in [10, 14, 210, 470, 795, 803, 900, 1105, 1590] {
                    let p = Point { x, y };
                    let (with, without) =
                        (lit_at(doc, &page, p, scale), lit_at(doc, bare, p, scale));
                    let layer = Some(sc(page[5].rect, scale));
                    assert!(
                        with == without
                            || with.map(|z| z.0) == layer
                                && without.map(|z| z.0) == Some(sc(doc, scale)),
                        "{scale} {p:?}: {with:?}, without the layer {without:?}"
                    );
                }
            }
            let post = |y| lit_at(doc, &page, Point { x: 470, y }, scale).map(|z| z.0);
            assert_eq!(post(441), Some(sc(page[2].rect, scale)));
            assert_eq!(post(446), Some(sc(page[3].rect, scale)));
        }
    }

    #[test]
    fn a_pop_up_after_an_empty_layer_stays_on_top_of_the_page() {
        let (doc, mut page) = feed_under_a_layer();
        // A pinned header, then a card inside the first post and partly under the header,
        // and beside it two loose buttons over the second post.
        page.insert(5, raw_part(web_rect(0, 200, 1600, 260), Some(0), 50_026));
        let card = web_rect(300, 230, 700, 420);
        let (one, two) = (web_rect(300, 500, 420, 540), web_rect(430, 500, 550, 540));
        page.extend([
            raw_part(card, Some(0), 50_026),
            raw_part(one, Some(0), 50_000),
            raw_part(two, Some(0), 50_000),
        ]);
        for scale in SCALES {
            let lit = |x, y| lit_at(doc, &page, Point { x, y }, scale).map(|z| z.0);
            assert_eq!(lit(400, 240), Some(sc(card, scale)));
            assert_eq!(lit(400, 400), Some(sc(card, scale)));
            assert_eq!(lit(900, 240), Some(sc(page[5].rect, scale)));
            // The gap between the buttons picks a button, the post around them the post.
            assert_eq!(lit(423, 520), Some(sc(one, scale)));
            assert_eq!(lit(427, 520), Some(sc(two, scale)));
            assert_eq!(lit(600, 520), Some(sc(page[3].rect, scale)));
        }
    }

    #[test]
    fn a_pop_up_after_an_empty_layer_never_takes_the_page_s_buttons() {
        let doc = web_rect(0, 0, 1280, 720);
        let hidden = web_rect(230, 450, 330, 490);
        // The pop-up's button is beside the page's hidden one, or over it.
        let (beside, over) = (web_rect(387, 570, 510, 620), web_rect(194, 442, 360, 498));
        for (bottom, own) in [(640, beside), (700, over)] {
            let pop_up = web_rect(180, 420, 550, bottom);
            let page = [
                raw_part(doc, None, 50_030),
                raw_part(web_rect(200, 40, 800, 660), Some(0), 50_026),
                raw_part(web_rect(200, 300, 800, 550), Some(1), 50_026),
                raw_part(hidden, Some(2), 50_000),
                raw_part(web_rect(20, 20, 1260, 680), Some(0), 50_026),
                raw_part(pop_up, Some(0), 50_026),
                raw_part(own, Some(5), 50_000),
            ];
            for scale in SCALES {
                let lit = |x, y| lit_at(doc, &page, Point { x, y }, scale).map(|z| z.0);
                let p = Point { x: 260, y: 470 };
                let top = if own.contains(p) { own } else { pop_up };
                assert_eq!(lit(p.x, p.y), Some(sc(top, scale)));
                assert_eq!(lit(own.right - 9, own.bottom - 9), Some(sc(own, scale)));
            }
        }
    }

    #[test]
    fn a_header_s_buttons_stay_lit_over_the_content_that_scrolls_under_it() {
        // A chat: the header stays on top, though the content under it comes later in the
        // page. An empty layer before both, below the header, changes nothing.
        let doc = web_rect(0, 0, 1600, 920);
        let button = web_rect(1503, 0, 1543, 40);
        let page = [
            raw_part(doc, None, 50_030),
            raw_part(web_rect(0, 40, 1600, 920), Some(0), 50_026),
            raw_part(web_rect(0, 0, 1600, 40), Some(0), 50_026),
            raw_part(web_rect(1263, 0, 1583, 40), Some(2), 50_026),
            raw_part(button, Some(3), 50_000),
            raw_part(web_rect(17, 0, 1583, 920), Some(0), 50_026),
            raw_part(web_rect(1263, 0, 1583, 50), Some(5), 50_026),
        ];
        for scale in SCALES {
            let lit = lit_at(doc, &page, Point { x: 1520, y: 20 }, scale);
            assert_eq!(lit.map(|z| z.0), Some(sc(button, scale)));
        }
    }

    #[test]
    fn the_wheel_keeps_a_small_button_over_an_empty_layer_s_page() {
        // A side panel's button, too small to light by itself, half under the content beside
        // it: the wheel reaches it on both halves and keeps it across the edge. On the half
        // the content would take it from, the layer lights as any part does.
        let doc = web_rect(0, 0, 1600, 920);
        let button = web_rect(188, 78, 212, 102);
        let layer = web_rect(20, 20, 1580, 900);
        let page = [
            raw_part(doc, None, 50_030),
            raw_part(web_rect(0, 0, 212, 920), Some(0), 50_026),
            raw_part(button, Some(1), 50_000),
            raw_part(web_rect(200, 0, 800, 920), Some(0), 50_026),
            raw_part(layer, Some(0), 50_026),
        ];
        for scale in SCALES {
            let parts = clip_parts_to_ancestors(
                sc(doc, scale),
                &page.map(|r| RawPart {
                    rect: sc(r.rect, scale),
                    ..r
                }),
                ZoneScale::new(scale),
            );
            let tree = ZoneTree::at_scale(sc(doc, scale), parts, ZoneScale::new(scale));
            let chain = |level: &mut ZoneLevel, x| {
                let at = sc(web_rect(x, 90, x, 90), scale);
                let mut chain = tree.chain(Point {
                    x: at.left,
                    y: at.top,
                });
                let lit = level.build(&mut chain, ZoneScale::new(scale));
                (chain, lit.map(|z| z.rect))
            };
            for (from, side) in [(198, page[1].rect), (202, layer), (230, page[3].rect)] {
                let mut level = ZoneLevel::default();
                let (levels, lit) = chain(&mut level, from);
                assert_eq!(lit, Some(sc(side, scale)));
                if from == 230 {
                    continue;
                }
                let small = level.wheel(&levels, -1).map(|z| z.rect);
                assert_eq!(small, Some(sc(button, scale)));
                for x in [202, 198, 210, 190] {
                    assert_eq!(chain(&mut level, x).1, small);
                }
            }
        }
    }

    #[test]
    fn a_panel_beside_a_map_stays_lit_under_the_map_s_own_box() {
        // openstreetmap.org: a side panel, empty layers over the map and it, then the box
        // the map's buttons are in, as large as the layers.
        let doc = web_rect(0, 0, 1600, 920);
        let panel = web_rect(0, 105, 350, 485);
        let link = web_rect(16, 295, 294, 335);
        let button = web_rect(1560, 65, 1600, 105);
        let page = [
            raw_part(doc, None, 50_030),
            raw_part(web_rect(0, 55, 1600, 920), Some(0), 50_026),
            raw_part(panel, Some(1), 50_026),
            raw_part(link, Some(2), 50_005),
            raw_part(web_rect(0, 55, 1600, 920), Some(1), 50_026),
            raw_part(web_rect(0, 65, 1600, 930), Some(1), 50_026),
            raw_part(button, Some(5), 50_005),
        ];
        for scale in SCALES {
            let lit = |x, y| lit_at(doc, &page, Point { x, y }, scale).map(|z| z.0);
            assert_eq!(lit(200, 200), Some(sc(panel, scale)));
            assert_eq!(lit(150, 315), Some(sc(link, scale)));
            assert_eq!(lit(1580, 85), Some(sc(button, scale)));
        }
    }

    #[test]
    fn after_an_empty_layer_nothing_takes_what_comes_before_it() {
        let doc = web_rect(0, 0, 1280, 720);
        // A dialog nearly as large as the layer, over a post's button.
        let dialog = web_rect(40, 40, 1240, 660);
        let own = web_rect(1024, 580, 1176, 626);
        let large = [
            raw_part(doc, None, 50_030),
            raw_part(web_rect(32, 40, 800, 660), Some(0), 50_026),
            raw_part(web_rect(32, 300, 800, 550), Some(1), 50_026),
            raw_part(web_rect(230, 450, 330, 490), Some(2), 50_000),
            raw_part(web_rect(20, 20, 1260, 680), Some(0), 50_026),
            raw_part(dialog, Some(0), 50_032),
            raw_part(own, Some(5), 50_000),
        ];
        // A floating button after the layer, then a panel over it.
        let panel = web_rect(725, 398, 1220, 690);
        let send = web_rect(748, 644, 884, 674);
        let chat = [
            raw_part(doc, None, 50_030),
            raw_part(web_rect(756, 0, 1240, 1480), Some(0), 50_026),
            raw_part(web_rect(756, 480, 1240, 798), Some(1), 50_026),
            raw_part(web_rect(20, 30, 1260, 630), Some(0), 50_026),
            raw_part(web_rect(1130, 600, 1200, 644), Some(0), 50_000),
            raw_part(panel, Some(0), 50_026),
            raw_part(send, Some(5), 50_000),
        ];
        for scale in SCALES {
            let lit =
                |page: &[RawPart], x, y| lit_at(doc, page, Point { x, y }, scale).map(|z| z.0);
            assert_eq!(lit(&large, 260, 470), Some(sc(dialog, scale)));
            assert_eq!(lit(&large, 1100, 600), Some(sc(own, scale)));
            assert_eq!(lit(&chat, 1160, 620), Some(sc(panel, scale)));
            assert_eq!(lit(&chat, 820, 660), Some(sc(send, scale)));
        }
    }

    #[test]
    fn an_empty_box_in_a_link_is_part_of_the_link() {
        let doc = web_rect(0, 80, 1600, 1000);
        let link = web_rect(0, 100, 1600, 800);
        for control in [LAYOUT_GROUP, 50_026] {
            let page = [
                raw_part(doc, None, 50_030),
                raw_part(link, Some(0), 50_005),
                raw_part(web_rect(100, 200, 500, 500), Some(1), 50_006),
                raw_part(web_rect(600, 200, 900, 240), Some(1), 50_020),
                raw_part(web_rect(20, 110, 1580, 780), Some(1), control),
            ];
            let parts = clip_parts_to_ancestors(doc, &page, ZoneScale::new(100));
            assert!(parts.iter().all(|z| z.kind != ZoneKind::Layer));
            let lit = lit_in_page(doc, &page, Point { x: 700, y: 220 });
            let whole = if control == LAYOUT_GROUP {
                link
            } else {
                page[4].rect
            };
            assert_eq!(lit.map(|z| z.0), Some(whole));
        }
    }

    #[test]
    fn a_hero_at_the_top_of_an_ordinary_article_cuts_nothing() {
        let doc = web_rect(0, 80, 1600, 1000);
        let article = |shift: i32| {
            let at = |r: Rect| web_rect(r.left, r.top - shift, r.right, r.bottom - shift);
            vec![
                raw_part(doc, None, 50_030),
                raw_part(at(web_rect(400, 80, 1000, 3000)), Some(0), LAYOUT_GROUP),
                raw_part(at(web_rect(400, 80, 1000, 300)), Some(1), 50_006),
                raw_part(at(web_rect(400, 300, 1000, 360)), Some(1), LAYOUT_GROUP),
                raw_part(at(web_rect(440, 380, 960, 700)), Some(1), LAYOUT_GROUP),
                raw_part(at(web_rect(440, 380, 960, 400)), Some(4), 50_020),
            ]
        };
        // At the top, and scrolled until the hero is half gone: every part keeps its
        // visible rectangle.
        for shift in [0, 110] {
            let raw = article(shift);
            let want: Vec<Rect> = raw.iter().filter_map(|p| p.rect.intersect(&doc)).collect();
            assert_eq!(
                rects(&clip_parts_to_ancestors(doc, &raw, ZoneScale::new(100))),
                want,
                "shift {shift}"
            );
        }
    }

    /// The default at `p` in the parts of `raw` under the page `doc`.
    fn lit_in_page(doc: Rect, raw: &[RawPart], p: Point) -> Option<(Rect, u16)> {
        lit_at(doc, raw, p, 100)
    }

    /// The scales every finding of the reviews is checked at.
    const SCALES: [u32; 3] = [100, 150, 200];

    /// A rectangle given in DIP, in physical pixels at `scale`.
    fn sc(r: Rect, scale: u32) -> Rect {
        let f = |v: i32| v * scale as i32 / 100;
        web_rect(f(r.left), f(r.top), f(r.right), f(r.bottom))
    }

    /// [`lit_in_page`] for a page laid out in DIP, read at `scale`: the default as it
    /// lights, in physical pixels.
    fn lit_at(doc: Rect, raw: &[RawPart], p: Point, scale: u32) -> Option<(Rect, u16)> {
        chain_at(doc, raw, p, scale).0
    }

    /// [`lit_at`] and the levels the wheel walks there.
    fn chain_at(
        doc: Rect,
        raw: &[RawPart],
        p: Point,
        scale: u32,
    ) -> (Option<(Rect, u16)>, Vec<Rect>) {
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

    #[test]
    fn a_long_article_keeps_its_callout_lit_whatever_part_of_it_is_left_in_view() {
        let doc = web_rect(0, 80, 1600, 1000);
        // 691 px of the article remain in view, then 690: three quarters of the page.
        for bottom in [80 + 691, 80 + 690] {
            let callout = web_rect(400, bottom - 150, 1200, bottom - 50);
            let raw = [
                raw_part(doc, None, 50_030),
                raw_part(web_rect(400, bottom - 3000, 1200, bottom), Some(0), 50_026),
                raw_part(callout, Some(1), LAYOUT_GROUP),
                raw_part(
                    web_rect(420, bottom - 130, 1180, bottom - 70),
                    Some(2),
                    50_020,
                ),
                raw_part(web_rect(400, bottom, 1200, 1400), Some(0), LAYOUT_GROUP),
            ];
            let at = Point {
                x: 800,
                y: bottom - 100,
            };
            assert_eq!(
                lit_in_page(doc, &raw, at),
                Some((callout, LAYOUT_GROUP)),
                "bottom {bottom}"
            );
        }
    }

    #[test]
    fn a_story_under_a_long_article_leaves_its_callout_lit() {
        let doc = web_rect(0, 80, 1600, 1000);
        let callout = web_rect(400, 600, 1200, 700);
        let at = Point { x: 800, y: 650 };
        for wrapped in [false, true] {
            // The article hangs from the page, or from a <main> of its own size.
            let mut raw = vec![raw_part(doc, None, 50_030)];
            if wrapped {
                raw.push(raw_part(
                    web_rect(400, -2100, 1200, 800),
                    Some(0),
                    LAYOUT_GROUP,
                ));
            }
            let article = raw.len();
            raw.extend([
                raw_part(web_rect(400, -2100, 1200, 800), Some(article - 1), 50_026),
                raw_part(callout, Some(article), LAYOUT_GROUP),
                raw_part(web_rect(420, 620, 1180, 680), Some(article + 1), 50_020),
            ]);
            for scale in SCALES {
                let want = Some((sc(callout, scale), LAYOUT_GROUP));
                assert_eq!(lit_at(doc, &raw, at, scale), want, "{scale}");
            }
            // Related stories below: a heading and an article with the same edges.
            let related = raw.len();
            raw.extend([
                raw_part(web_rect(400, 800, 1200, 1300), Some(0), LAYOUT_GROUP),
                raw_part(web_rect(400, 860, 1200, 1300), Some(related), 50_026),
            ]);
            for scale in SCALES {
                let want = Some((sc(callout, scale), LAYOUT_GROUP));
                assert_eq!(
                    lit_at(doc, &raw, at, scale),
                    want,
                    "wrapped {wrapped} at {scale}"
                );
            }
        }
    }

    #[test]
    fn a_tall_post_in_its_own_wrappers_lights_whole_beside_another() {
        let doc = web_rect(0, 80, 1600, 1000);
        let tall = web_rect(400, 100, 1000, 800);
        let raw = [
            raw_part(doc, None, 50_030),
            raw_part(web_rect(400, 100, 1000, 3000), Some(0), LAYOUT_GROUP),
            // Each cell: a wrapper with a separator line, one without bounds, the article.
            raw_part(web_rect(400, 100, 1000, 802), Some(1), LAYOUT_GROUP),
            raw_part(Rect::default(), Some(2), LAYOUT_GROUP),
            raw_part(tall, Some(3), 50_026),
            raw_part(web_rect(470, 140, 990, 220), Some(4), LAYOUT_GROUP),
            raw_part(web_rect(400, 802, 1000, 1104), Some(1), LAYOUT_GROUP),
            raw_part(Rect::default(), Some(6), LAYOUT_GROUP),
            raw_part(web_rect(400, 802, 1000, 1102), Some(7), 50_026),
            raw_part(web_rect(470, 842, 990, 922), Some(8), LAYOUT_GROUP),
        ];
        let lit = lit_in_page(doc, &raw, Point { x: 700, y: 180 });
        assert_eq!(lit.map(|(_, control)| control), Some(ITEM_GROUP));
    }

    #[test]
    fn a_tall_post_among_other_posts_lights_whole() {
        let doc = web_rect(0, 80, 1600, 1000);
        let tall = web_rect(400, 100, 1000, 800);
        let raw = [
            raw_part(doc, None, 50_030),
            raw_part(web_rect(400, -500, 1000, 3000), Some(0), LAYOUT_GROUP),
            raw_part(web_rect(400, -500, 1000, 100), Some(1), 50_026),
            raw_part(web_rect(470, -480, 990, 80), Some(2), LAYOUT_GROUP),
            raw_part(tall, Some(1), 50_026),
            raw_part(web_rect(470, 112, 990, 788), Some(4), LAYOUT_GROUP),
            raw_part(web_rect(470, 140, 990, 220), Some(5), LAYOUT_GROUP),
            raw_part(web_rect(400, 800, 1000, 1100), Some(1), 50_026),
            raw_part(web_rect(470, 820, 990, 1080), Some(7), LAYOUT_GROUP),
        ];
        let at = Point { x: 700, y: 180 };
        for scale in SCALES {
            assert_eq!(
                lit_at(doc, &raw, at, scale),
                Some((sc(tall, scale), ITEM_GROUP)),
                "{scale}"
            );
        }
    }

    // The findings of the review of 31448aab ("Recheck of 31448aab", 1 to 5, and the
    // earlier C and E), each at 100, 150 and 200 %. A and B are in the tests above.

    #[test]
    fn review_1_a_detail_sheet_over_the_feed_keeps_its_close_button() {
        let doc = web_rect(0, 80, 1600, 1000);
        let tab = web_rect(400, 80, 700, 133);
        // The close button at the sheet's right, or at its left over the tab behind it;
        // the sheet a plain layer or a dialog. A dialog's close button lights. Nothing
        // tells a plain layer from a post scrolled under the toolbar, so either lights,
        // and the close button is on the wheel.
        for close in [web_rect(940, 90, 980, 122), web_rect(420, 90, 460, 122)] {
            for control in [LAYOUT_GROUP, 50_032] {
                let raw = [
                    raw_part(doc, None, 50_030),
                    raw_part(web_rect(400, 80, 1000, 1000), Some(0), LAYOUT_GROUP),
                    raw_part(web_rect(400, 80, 1000, 133), Some(1), LAYOUT_GROUP),
                    raw_part(tab, Some(2), 50_019),
                    raw_part(web_rect(400, 80, 1000, 600), Some(1), control),
                    raw_part(close, Some(4), 50_000),
                    raw_part(web_rect(414, 180, 986, 550), Some(4), 50_026),
                ];
                let at = Point {
                    x: close.left + 10,
                    y: 105,
                };
                for scale in SCALES {
                    let (lit, chain) = chain_at(doc, &raw, at, scale);
                    let close = sc(close, scale);
                    assert!(chain.contains(&close), "{close:?} {control} at {scale}");
                    if control == 50_032 {
                        assert_eq!(lit, Some((close, 50_000)), "{close:?} at {scale}");
                    }
                }
            }
        }
    }

    #[test]
    fn review_2_a_single_tall_post_lights_its_text() {
        // The only post in the walk, taller than the page, scrolled under the tabs.
        let doc = web_rect(0, 80, 1600, 1000);
        let tab = web_rect(400, 80, 700, 133);
        let text = web_rect(470, 150, 990, 1100);
        let raw = [
            raw_part(doc, None, 50_030),
            raw_part(web_rect(400, 80, 1000, 1000), Some(0), LAYOUT_GROUP),
            raw_part(web_rect(400, 80, 1000, 133), Some(1), LAYOUT_GROUP),
            raw_part(tab, Some(2), 50_019),
            raw_part(web_rect(400, 110, 1000, 9000), Some(1), LAYOUT_GROUP),
            raw_part(web_rect(400, 110, 1000, 1150), Some(4), 50_026),
            raw_part(web_rect(470, 122, 570, 142), Some(5), 50_005),
            raw_part(text, Some(5), LAYOUT_GROUP),
        ];
        for scale in SCALES {
            // With no other post in view there is no list to call it an item of: its text
            // lights, the post one wheel step up (as in 0.5.0).
            let body = web_rect(470, 150, 990, 1000);
            assert_eq!(
                lit_at(doc, &raw, Point { x: 700, y: 600 }, scale).map(|(r, _)| r),
                Some(sc(body, scale)),
                "{scale}"
            );
        }
    }

    #[test]
    fn review_3_a_tall_post_lights_whole_whatever_wraps_or_separates_the_cells() {
        let doc = web_rect(0, 80, 1600, 1000);
        let tall = web_rect(400, 100, 1000, 800);
        // The other cell with an extra empty or same-size wrapper; a separator of 3 DIP
        // under the tall post, with the post's bottom one DIP lower.
        for (extra, sep, nudge) in [(true, 2, 0), (false, 3, 0), (false, 3, 1)] {
            let tall = web_rect(tall.left, tall.top, tall.right, tall.bottom + nudge);
            let cell = web_rect(400, 100, 1000, tall.bottom + sep);
            let next = tall.bottom + sep;
            let mut raw = vec![
                raw_part(doc, None, 50_030),
                raw_part(web_rect(400, 100, 1000, 3000), Some(0), LAYOUT_GROUP),
                raw_part(cell, Some(1), LAYOUT_GROUP),
                raw_part(Rect::default(), Some(2), LAYOUT_GROUP),
                raw_part(tall, Some(3), 50_026),
                raw_part(web_rect(470, 140, 990, 220), Some(4), LAYOUT_GROUP),
                raw_part(web_rect(400, next, 1000, next + 302), Some(1), LAYOUT_GROUP),
            ];
            let mut up = raw.len() - 1;
            if extra {
                raw.push(raw_part(Rect::default(), Some(up), LAYOUT_GROUP));
                raw.push(raw_part(
                    web_rect(400, next, 1000, next + 302),
                    Some(up + 1),
                    LAYOUT_GROUP,
                ));
                up += 2;
            }
            raw.push(raw_part(
                web_rect(400, next, 1000, next + 300),
                Some(up),
                50_026,
            ));
            let post = raw.len() - 1;
            raw.push(raw_part(
                web_rect(470, next + 40, 990, next + 120),
                Some(post),
                LAYOUT_GROUP,
            ));
            for scale in SCALES {
                let lit = lit_at(doc, &raw, Point { x: 700, y: 180 }, scale);
                assert_eq!(
                    lit.map(|(_, control)| control),
                    Some(ITEM_GROUP),
                    "extra {extra} separator {sep} nudge {nudge} at {scale}"
                );
            }
        }
    }

    #[test]
    fn review_4_a_story_with_a_preview_of_the_next_keeps_its_callout_lit() {
        let doc = web_rect(0, 80, 1600, 1000);
        let callout = web_rect(400, 600, 1200, 700);
        // The story and the next story's preview straight under the page, or each in a
        // wrapper of its own size, with no heading between.
        for wrapped in [false, true] {
            let mut raw = vec![raw_part(doc, None, 50_030)];
            let mut story_up = 0;
            if wrapped {
                raw.push(raw_part(
                    web_rect(400, -2100, 1200, 800),
                    Some(0),
                    LAYOUT_GROUP,
                ));
                story_up = raw.len() - 1;
            }
            raw.push(raw_part(
                web_rect(400, -2100, 1200, 800),
                Some(story_up),
                50_026,
            ));
            let story = raw.len() - 1;
            raw.push(raw_part(callout, Some(story), LAYOUT_GROUP));
            raw.push(raw_part(
                web_rect(420, 620, 1180, 680),
                Some(story + 1),
                50_020,
            ));
            let mut next_up = 0;
            if wrapped {
                raw.push(raw_part(
                    web_rect(400, 800, 1200, 1300),
                    Some(0),
                    LAYOUT_GROUP,
                ));
                next_up = raw.len() - 1;
            }
            raw.push(raw_part(
                web_rect(400, 800, 1200, 1300),
                Some(next_up),
                50_026,
            ));
            for scale in SCALES {
                assert_eq!(
                    lit_at(doc, &raw, Point { x: 800, y: 650 }, scale),
                    Some((sc(callout, scale), LAYOUT_GROUP)),
                    "wrapped {wrapped} at {scale}"
                );
            }
        }
    }

    #[test]
    fn review_5_an_ad_of_another_width_and_a_pixel_of_jitter_keep_the_post_whole() {
        let doc = web_rect(0, 80, 1600, 1000);
        let tall = web_rect(400, 100, 1000, 800);
        let raw = [
            raw_part(doc, None, 50_030),
            raw_part(web_rect(400, -500, 1100, 3000), Some(0), LAYOUT_GROUP),
            raw_part(tall, Some(1), 50_026),
            raw_part(web_rect(470, 140, 990, 220), Some(2), LAYOUT_GROUP),
            raw_part(web_rect(400, 800, 1090, 1000), Some(1), 50_026),
            raw_part(web_rect(420, 820, 1070, 980), Some(4), LAYOUT_GROUP),
            raw_part(web_rect(401, 1000, 1000, 1300), Some(1), 50_026),
            raw_part(web_rect(470, 1020, 990, 1280), Some(6), LAYOUT_GROUP),
        ];
        for scale in SCALES {
            assert_eq!(
                lit_at(doc, &raw, Point { x: 700, y: 180 }, scale),
                Some((sc(tall, scale), ITEM_GROUP)),
                "{scale}"
            );
        }
    }

    #[test]
    fn review_c_thousands_of_nested_equal_posts_take_one_pass() {
        let doc = web_rect(0, 80, 1600, 1000);
        let mut raw = vec![raw_part(doc, None, 50_030)];
        for k in 0..3999 {
            raw.push(raw_part(web_rect(400, 100, 1000, 700), Some(k), 50_026));
        }
        for scale in SCALES {
            let start = std::time::Instant::now();
            let parts = clip_parts_to_ancestors(sc(doc, scale), &raw, ZoneScale::new(scale));
            assert_eq!(parts.len(), raw.len());
            // Quadratic work on 4000 parts takes seconds; one pass, a few milliseconds.
            assert!(
                start.elapsed() < std::time::Duration::from_secs(1),
                "{scale}"
            );
        }
    }

    #[test]
    fn review_e_skipped_posts_are_no_neighbours_of_a_story() {
        let doc = web_rect(0, 80, 1600, 1000);
        let callout = web_rect(400, 300, 1000, 400);
        // A skipped post, or a skipped wrapper holding an unskipped one, beside a story.
        for nested in [false, true] {
            let mut raw = vec![
                raw_part(doc, None, 50_030),
                raw_part(web_rect(400, 100, 1000, 700), Some(0), 50_026),
                raw_part(callout, Some(1), LAYOUT_GROUP),
                raw_part(web_rect(420, 320, 980, 380), Some(2), 50_020),
            ];
            let mut skipped = raw_part(web_rect(400, 700, 1000, 1300), Some(0), 50_026);
            skipped.skip = true;
            raw.push(skipped);
            if nested {
                let up = raw.len() - 1;
                raw[up].control = LAYOUT_GROUP;
                raw.push(raw_part(web_rect(400, 700, 1000, 1300), Some(up), 50_026));
            }
            for scale in SCALES {
                assert_eq!(
                    lit_at(doc, &raw, Point { x: 700, y: 350 }, scale),
                    Some((sc(callout, scale), LAYOUT_GROUP)),
                    "nested {nested} at {scale}"
                );
            }
        }
    }

    #[test]
    fn a_point_outside_the_tree_after_a_wheel_hold_lights_nothing_and_releases_the_hold() {
        let doc = web_rect(20, 0, 800, 600);
        let post = web_rect(100, 100, 700, 400);
        let tree = ZoneTree::new(
            doc,
            [
                part(post, ITEM_GROUP),
                part(web_rect(120, 120, 680, 380), LAYOUT_GROUP),
            ],
        );
        let scale = ZoneScale::new(100);
        let mut level = ZoneLevel::default();
        let mut chain = tree.chain(Point { x: 300, y: 200 });
        level.build(&mut chain, scale);
        let held = level.wheel(&chain, 1).map(|z| z.rect);
        assert!(held.is_some_and(|r| level.holds(r)));
        // The overlay's frame can be wider than the provider's tree: its chain is empty.
        let mut chain = tree.chain(Point { x: 10, y: 200 });
        assert!(chain.is_empty());
        assert_eq!(level.build(&mut chain, scale), None);
        assert!(!held.is_some_and(|r| level.holds(r)));
    }

    #[test]
    fn inside_a_post_or_a_link_card_a_layout_wrapper_lights_the_post_or_card() {
        let doc = web_rect(0, 0, 1600, 1000);
        let post = web_rect(400, 100, 1000, 500);
        let column = web_rect(470, 112, 990, 488);
        let text = web_rect(470, 140, 990, 220);
        let card = web_rect(470, 240, 990, 380);
        let card_text = web_rect(483, 280, 977, 340);
        let button = web_rect(470, 450, 530, 482);
        let zones = [
            Zone {
                control: 50_030,
                ..zone(ZoneKind::Part, doc)
            },
            part(web_rect(400, 100, 1000, 501), LAYOUT_GROUP),
            part(post, ITEM_GROUP),
            part(post, LAYOUT_GROUP),
            part(column, LAYOUT_GROUP),
            part(text, LAYOUT_GROUP),
            part(card, 50_005),
            part(web_rect(471, 241, 989, 379), LAYOUT_GROUP),
            part(card_text, LAYOUT_GROUP),
            part(button, 50_000),
        ];
        let tree = ZoneTree::new(doc, zones);
        let pick = |x, y| {
            let mut chain = tree.chain(Point { x, y });
            ZoneLevel::default()
                .build(&mut chain, ZoneScale::new(100))
                .map(|z| (z.rect, z.control))
        };
        let whole = web_rect(400, 100, 1000, 501);
        // The post keeps its kind through the wrappers that fill it.
        assert_eq!(pick(700, 180), Some((whole, ITEM_GROUP)));
        assert_eq!(pick(450, 300), Some((whole, ITEM_GROUP)));
        assert_eq!(pick(700, 300), Some((card, 50_005)));
        assert_eq!(pick(500, 466), Some((button, 50_000)));
        // The wheel still reaches the text block.
        let mut chain = tree.chain(Point { x: 700, y: 180 });
        let mut level = ZoneLevel::default();
        level.build(&mut chain, ZoneScale::new(100));
        assert_eq!(level.wheel(&chain, -2).map(|z| z.rect), Some(text));
        // An article as tall as its page is the page's text, not a post: no change there.
        let raw = [
            raw_part(doc, None, 50_030),
            raw_part(web_rect(400, 0, 1000, 1000), Some(0), 50_026),
            raw_part(text, Some(1), LAYOUT_GROUP),
        ];
        let page = ZoneTree::new(doc, clip_parts_to_ancestors(doc, &raw, ZoneScale::new(100)));
        let mut chain = page.chain(Point { x: 700, y: 180 });
        let lit = ZoneLevel::default().build(&mut chain, ZoneScale::new(100));
        assert_eq!(lit.map(|z| z.rect), Some(text));
    }

    #[test]
    fn equal_area_progress_bar_followed_by_identical_sibling_pane_lights_pane_on_hover() {
        let bar = rect(100, 100, 300, 124); // 200x24
        // An ordinary 200x24 ProgressBar followed by an identical sibling Pane at the same
        // raw depth: pre-f90343d8 lets the later sibling Pane win the merge and light on hover.
        let parts = clip_parts_to_ancestors(
            WINDOW,
            &[raw_part(bar, None, 50_012), raw_part(bar, None, 50_033)],
            ZoneScale::new(100),
        );
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0].depth, 1);
        assert_eq!(parts[1].depth, 1);

        let scale = ZoneScale::new(100);
        let tree = ZoneTree::at_scale(WINDOW, parts, scale);
        let mut chain = tree.chain(point(200, 112));
        assert_eq!(chain.len(), 2);
        assert_eq!(
            chain[1].control, 50_033,
            "later identical sibling Pane must win equal-depth merge over ProgressBar"
        );
        assert!(scale.worth_default(&chain[1]));
        let picked = ZoneLevel::default().build(&mut chain, scale);
        assert_eq!(picked.map(|z| z.rect), Some(bar));
        assert_eq!(picked.map(|z| z.control), Some(50_033));
    }
}

impl ZoneTree {
    /// Copy the ready placements, including their child order, into picture
    /// coordinates. The budget counts every retained level, even in auxiliary
    /// trees. No placement work or desktop reads on the capture thread.
    pub fn captured(&self, crop: Rect, left: &mut usize) -> Option<Self> {
        let local = |r: Rect| {
            r.intersect(&crop)
                .map(|p| p.translate(-crop.left, -crop.top))
        };
        let root = local(self.window().rect)?;
        *left = left.checked_sub(1)?;
        let n = self.nodes.len();
        let limit = n.min(*left + 1);
        let mut nodes = Vec::with_capacity(limit);
        let mut remap = vec![NONE; n];
        let mut child_count = 0;
        remap[0] = 0;
        nodes.push(Node {
            zone: Zone {
                rect: root,
                ..self.window()
            },
            first: 0,
            end: 0,
        });
        // Parents always precede their children. Clip once and translate
        // indices instead of rebuilding containment from the smaller boxes.
        for (old, node) in self.nodes.iter().enumerate() {
            let at = remap[old];
            if at == NONE {
                continue;
            }
            let first = nodes.len() as u32;
            for k in node.first..node.end {
                if *left == 0 {
                    break;
                }
                let zone = self.nodes[k as usize].zone;
                if let Some(rect) = local(zone.rect) {
                    remap[k as usize] = nodes.len() as u32;
                    nodes.push(Node {
                        zone: Zone { rect, ..zone },
                        first: 0,
                        end: 0,
                    });
                    *left -= 1;
                    child_count += usize::from(zone.kind == ZoneKind::Child);
                }
            }
            nodes[at as usize].first = first;
            nodes[at as usize].end = nodes.len() as u32;
        }
        let placed = self
            .placed
            .iter()
            .map(|&i| remap[i as usize])
            .filter(|&i| i != NONE)
            .collect();
        nodes.shrink_to_fit();
        let mut copy = Self {
            revision: self.revision,
            children: child_count,
            nodes,
            placed,
            bridge_px: self.bridge_px,
            near_px: self.near_px,
            alternate: Vec::new(),
            native: None,
            page: None,
        };
        if let Some(native) = &self.native
            && let Some(client) = local(native.client)
            && let Some(tree) = native.tree.captured(crop, left)
        {
            copy.native = Some(Box::new(NativeHits {
                tree: std::sync::Arc::new(tree),
                client,
                picture_targets: Vec::new(),
            }));
        }
        for (regions, tree) in &self.alternate {
            let visible: Vec<_> = regions.iter().copied().filter_map(local).collect();
            if !visible.is_empty()
                && let Some(tree) = tree.captured(crop, left)
            {
                copy.alternate.push((visible, tree));
            }
        }
        if let Some(page) = &self.page {
            let mut retained = PageHits::default();
            for tree in &page.dialogs {
                if let Some(tree) = tree.captured(crop, left) {
                    retained.dialogs.push(tree);
                }
            }
            if let Some((tree, scale)) = &page.under_layers
                && let Some(tree) = tree.captured(crop, left)
            {
                retained.under_layers = Some((tree, *scale));
            }
            for &(tile, link) in &page.thumbnails {
                if *left == 0 {
                    break;
                }
                if let (Some(t), Some(l)) = (local(tile), local(link)) {
                    retained.thumbnails.push((t, l));
                    *left -= 1;
                }
            }
            for field in page.fields.iter().copied().filter_map(local).take(*left) {
                retained.fields.push(field);
                *left -= 1;
            }
            copy.page = Some(Box::new(retained));
        }
        Some(copy)
    }
}

#[cfg(test)]
mod spotlight_tests {
    use super::*;
    fn rect(x: i32, w: i32) -> Rect {
        Rect {
            left: x,
            top: 0,
            right: x + w,
            bottom: 120,
        }
    }
    fn part(r: Rect) -> Zone {
        Zone {
            rect: r,
            kind: ZoneKind::Part,
            depth: 1,
            raw_depth: 0,
            control: 50000,
        }
    }
    #[test]
    fn clipping_preserves_nested_levels_and_z_order_on_a_negative_monitor() {
        let tree = ZoneTree::at_scale(
            rect(-600, 900),
            [
                part(rect(-500, 500)),
                part(rect(-430, 130)),
                part(rect(-415, 130)),
                part(rect(50, 90)),
            ],
            ZoneScale::new(150),
        );
        let mut remaining = 4000;
        let copy = tree.captured(rect(-460, 440), &mut remaining).unwrap();
        assert_eq!(copy.window().rect, rect(0, 440));
        assert_eq!(copy.bridge_px, tree.bridge_px);
        assert_eq!(
            copy.chain(Point { x: 60, y: 4 }).last().unwrap().rect,
            rect(45, 130)
        );
        assert_eq!(remaining, 3996);
        assert!(
            copy.zones()
                .all(|z| z.rect.left >= 0 && z.rect.right <= 440)
        );
    }
    #[test]
    fn the_budget_is_shared_by_all_windows_and_native_alternates() {
        let window = rect(0, 600);
        let tree = ZoneTree::new(window, [part(rect(44, 100)), part(rect(180, 160))]);
        let tree = tree
            .clone()
            .with_native_hits(std::sync::Arc::new(tree), window, vec![]);
        let mut left = 5;
        let copy = tree.captured(window, &mut left).unwrap();
        assert_eq!(left, 0);
        assert!(tree.captured(window, &mut left).is_none());
        assert_eq!(copy.len() + copy.native.unwrap().tree.len(), 5);
    }
}
