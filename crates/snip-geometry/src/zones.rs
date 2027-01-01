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
pub(crate) const MIN_ZONE_SIDE_PX: u32 = 6;

/// Minimum area of a zone a worker offers (and of an occluded zone), in pixels squared
/// (12 × 12).
pub(crate) const MIN_ZONE_AREA_PX: u64 = 12 * 12;

/// Nested levels whose four edges each differ by at most this many pixels are always one
/// level, at any scale and size ([`ZoneScale::near`] allows more).
pub const NEAR_RECT_PX: u32 = 2;

/// Every level below the window is at least this many DIP on each side. A gap or padding
/// band of a parent within this distance of one of its children is no target of its own
/// either: it belongs to the nearest child ([`ZoneTree::chain_into`]).
pub(crate) const MIN_LEVEL_SIDE_DIP: u32 = 12;

/// A first hover this close to a list row still aims at the row. Beyond
/// that rim, the list itself can light between rows.
const ROW_EDGE_DIP: u32 = 2;

/// Nested levels whose four edges each differ by at most this many DIP, and by at most
/// [`NEAR_LEVEL_PERCENT`] of the outer one's shorter side, are one level.
pub(crate) const NEAR_LEVEL_DIP: u32 = 6;

/// See [`NEAR_LEVEL_DIP`].
pub(crate) const NEAR_LEVEL_PERCENT: u32 = 4;

/// The default level is at least this many DIP on its shorter side...
pub(crate) const DEFAULT_LEVEL_SIDE_DIP: u32 = 20;

/// ...except a bar ([`is_bar`]), a whole part of its window at whatever height Windows
/// gives it: a classic menu bar is one pixel under [`DEFAULT_LEVEL_SIDE_DIP`] at every
/// scale (`SM_CYMENU` less its bottom line).
pub(crate) const BAR_LEVEL_SIDE_DIP: u32 = 16;

/// The smallest side, in DIP, of a web Group a page reader keeps as a zone: smaller ones
/// are a page's text runs and spacers, not targets.
pub(crate) const WEB_GROUP_SIDE_DIP: u32 = 48;

/// The widest vertical scrollbar, in DIP, a Document's bounds take in beside its content
/// (Windows' classic one is 17).
const SCROLLBAR_DIP: u32 = 20;

/// A 32 × 32 DIP action, such as a browser toolbar button, can light.
pub(crate) const DEFAULT_LEVEL_AREA_DIP2: u64 = 1_024;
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
    /// The rules at Windows' display scale `scale_percent` (100 is 96 DPI).
    pub const fn new(scale_percent: u32) -> ZoneScale {
        let s = scale_percent as u64;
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
#[expect(
    clippy::too_many_arguments,
    reason = "scan shared and per-cell zones without merging lists"
)]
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
            let parent_from = |start| {
                if any_covered {
                    deepest(&zones, &order, &everywhere, &links, cell, r, start, |c| {
                        zones[c].kind != ZoneKind::Covered
                    })
                } else {
                    deepest(&zones, &order, &everywhere, &links, cell, r, start, |_| {
                        true
                    })
                }
            };
            let mut parent = parent_from(0);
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
                parent = parent_from(order[menu]);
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
            let id = zones.len() as u32;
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
        self.nodes
            .iter()
            .skip(1)
            .filter(|n| n.zone.kind == ZoneKind::Child)
            .count()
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
        if let Some(up) = chain[..self.default].iter().rposition(real) {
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

fn subtract_occluders(
    zone: Rect,
    occluders: &[Rect],
    keep_any: bool,
    point: Option<Point>,
    scratch: &mut OccludeScratch,
) -> bool {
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
                push_uncovered_strips(cand, o, orig_area, point, &mut scratch.b);
            } else {
                scratch.b.push(cand);
            }
        }
        prune_dominated(&mut scratch.b);
        if scratch.b.len() > MAX_OCCLUDE_CANDIDATES {
            if point.is_none() {
                return false;
            }
            scratch
                .b
                .sort_unstable_by_key(|r| std::cmp::Reverse(area(r)));
            scratch.b.truncate(MAX_OCCLUDE_CANDIDATES);
        }
        std::mem::swap(&mut scratch.a, &mut scratch.b);
        if scratch.a.is_empty() {
            break;
        }
    }
    true
}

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
    if !subtract_occluders(zone, occluders, keep_any, None, scratch) {
        return false;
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
    subtract_occluders(zone, occluders, keep_any, Some(p), scratch);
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
mod tests;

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
mod spotlight_tests;
