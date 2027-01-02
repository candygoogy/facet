//! What a frame shows, in numbers.

use super::*;

mod parts;
pub use parts::{Changed, MAX_PARTS, changed_parts, underlay_changed_parts};
#[cfg(test)]
pub(super) use parts::{area, grew, mark_parts_bands, merge, rect_change, ring_bands};
pub(crate) use parts::{drawing_content_bounds, underlay_surface_parts};

// ---------------------------------------------------------------------------------------------
// What changed between two frames

/// How far the selection's marks (dark edge, dashes, corner brackets, side handles) and
/// the antialiased edge of a painted dim reach from the selection's edge, either way, in
/// DIPs.
/// They reach under 5; the rest is room.
const MARKS_REACH_DIP: f32 = 8.0;
/// How far the colour picker bar's value may paint past its control, in DIPs: its text's
/// raise and antialiasing, with room.
const BAR_VALUE_ROOM_DIP: f32 = 4.0;
/// How far a bar paints past its panel, in DIPs: its shadow (8 DIPs down, blurred by 8),
/// with room.
pub(super) const BAR_REACH_DIP: f32 = 48.0;

/// What one frame of an overlay window's marks layer shows ([`paint_marks`]), reduced to
/// what decides which pixels it paints: compare two with [`changed_parts`]. The dim the
/// compositor lays under it ([`dim_bands`]) is not in it: a selection that changes only
/// moves that dim, which costs no pixels, and the marks along its edges.
///
/// Made for every window at every frame, so it holds no copies of what it describes: the
/// bars and the label's text are compared by a hash of them, a freeform shape by its
/// length, its start and its last points.
#[derive(Debug, Clone, PartialEq)]
pub struct Footprint {
    /// What every pixel depends on.
    whole: Whole,
    /// How dark the area outside the selection is, 0.0 to 1.0. Kept outside [`Whole`] when
    /// `whole.painted_dim` is false so DComp dim-fade frames dirty only acrylic panels,
    /// cutout shadow rings, and Text extractor line interiors instead of the full monitor.
    dim: f32,
    mark: Mark,
    /// What the `selection_on_marks` fallback paints on the marks layer (`None` on the normal
    /// compositor path). Boxed so the normal path's footprint, copied every frame, grows
    /// by one pointer only.
    fallback: Option<Box<FallbackPaint>>,
    /// How the selection's marks look while they move ([`SelectionMotion`]), by its bits.
    marks_look: [u32; 6],
    /// A hash of marks that went and still fade out, and their outer edge.
    ghost: Option<(u64, Rect)>,
    /// The drawing, where it shows.
    drawing: Option<DrawingPrint>,
    /// Scan text's highlights.
    text: Option<TextPrint>,
    /// Highlights that went and still fade out.
    text_ghost: Option<TextPrint>,
    /// Each QR chip in paint order (ghosts first), and its area including shadow.
    chips: Vec<(u64, Rect)>,
    /// Where the outline round the hovered chip's code paints.
    outline: Option<Rect>,
    /// A hash of the size label's text, and its area, shadow included.
    label: Option<(u64, Rect)>,
    /// A hash of the colour picker's magnifier (where it is, the pixels it shows), and its
    /// area, shadow included: a move repaints only where it was and where it is.
    magnifier: Option<(u64, Rect)>,
    /// The same of the lens while selecting ([`Lens::area`](crate::Lens::area)).
    lens: Option<(u64, Rect)>,
    /// The selection's outline pulse, by its strength's bits.
    flash: Option<u32>,
    /// Recording hand-off selection-frame exit fade opacity (by its bits), tracked only while
    /// fallback paints the exiting selection frame on `marks`.
    exiting_marks_fade: Option<u32>,
    /// The Text extractor's part.
    extractor: Option<ExtractorPrint>,
    /// Scan text's glow: its turn, width and opacity, by their bits.
    scan_glow: Option<[u32; 3]>,
    /// A hash of the toast beside a bar, and where it paints, shadow included.
    toast: Option<(u64, Rect)>,
    /// The same of the lasting notice under the capture bar.
    notice: Option<(u64, Rect)>,
    /// Magnetic snap guides, whether handles are shown, and the area they paint (including any
    /// tinted corner bracket).
    snap_guides: Option<(SnapGuides, bool, Rect)>,
    /// A hash of the colour picker bar's value (its ink), and where it paints: kept out of
    /// the bar's slot, so a live colour that follows the pointer repaints only the value.
    bar_value: Option<(u64, Rect)>,
    bars: Bars,
}

/// The Text extractor's part of a frame ([`ExtractorView`]), as a [`Footprint`] tells it
/// apart.
#[derive(Debug, Clone, PartialEq)]
struct ExtractorPrint {
    /// The glow: its turn, width and opacity, by their bits.
    glow: Option<[u32; 3]>,
    /// Whether the extractor's thin marks are shown alongside its lines overlay.
    marks: bool,
    /// The lines shown, by their id, and the read picture's top-left.
    lines: Option<(u64, Point)>,
}

impl Footprint {
    /// Whether the frame is the exit's: no bars, labels or marks.
    pub fn shows_exit(&self) -> bool {
        self.whole.exiting
    }

    /// Whether the dim was painted directly into the marks layer (freeform shape or
    /// selection-line fallback) rather than by compositor dim bands.
    pub fn painted_dim(&self) -> bool {
        self.whole.painted_dim
    }

    /// Whether the rectangle selection frame was painted on `marks` as a fallback because
    /// the compositor `SelectionLine` failed.
    pub fn selection_on_marks(&self) -> bool {
        self.whole.selection_on_marks
    }

    /// Whether the frame shows a selection's marks (its outline, handles, or a shape's):
    /// never for a window or zone lit, whose line is the compositor's zone line alone.
    pub fn shows_marks(&self) -> bool {
        !matches!(self.mark, Mark::None | Mark::Light(_))
    }
}

#[derive(Debug, Clone, PartialEq)]
struct Whole {
    monitor: Rect,
    /// The dim is painted into the layer (a selected freeform shape or selection-line fallback),
    /// not the compositor's.
    painted_dim: bool,
    /// Rectangle selection fallback: both dim and selection frame paint on `marks`.
    selection_on_marks: bool,
    dark: bool,
    accent: [u8; 4],
    transparency: bool,
    exiting: bool,
    scale: u32,
    /// The Text extractor's thin outline.
    thin: bool,
}

/// The selection's marks and its undimmed hole.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Mark {
    None,
    /// A rectangle selected or being dragged: its outline, shadow and handles live in the
    /// compositor's selection line, so the marks layer only depends on its hole (for acrylic,
    /// glows, flashes and Text extractor overlays).
    Rect(Rect),
    /// The light over the window or zone lit, where it is: no marks (its line is the
    /// compositor's zone line), but the hole the bars' acrylic shows round.
    Light(Rect),
    /// A freeform shape, selected or being drawn.
    Points(Stroke),
}

/// How many of a freeform shape's last points a [`Footprint`] keeps: far more than a frame
/// adds while it is drawn.
pub(super) const TAIL: usize = 16;

/// A freeform shape, told apart from another by its first point, its length, its bounds
/// and its last points: enough to find the new end of a shape being drawn.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Stroke {
    /// Selected (closed), or being drawn.
    closed: bool,
    first: Point,
    count: usize,
    bounds: Rect,
    /// The last `min(count, TAIL)` points, oldest first; the rest are left at default.
    tail: [Point; TAIL],
}

impl Stroke {
    pub(super) fn new(points: &[Point], bounds: Rect, closed: bool) -> Stroke {
        let mut tail = [Point::default(); TAIL];
        let kept = &points[points.len().saturating_sub(TAIL)..];
        tail[..kept.len()].copy_from_slice(kept);
        Stroke {
            closed,
            first: points.first().copied().unwrap_or_default(),
            count: points.len(),
            bounds,
            tail,
        }
    }

    /// The points from index `from` to the end, when the tail still holds them.
    fn since(&self, from: usize) -> Option<&[Point]> {
        let kept = self.count.min(TAIL);
        let start = self.count - kept;
        (from >= start && from <= self.count).then(|| &self.tail[from - start..kept])
    }

    /// The point at `index`, when the tail holds it.
    fn at(&self, index: usize) -> Option<Point> {
        self.since(index).and_then(|p| p.first().copied())
    }
}

/// Scan text's highlights as a [`Footprint`] tells them apart: by their revision, where
/// they show and what decides their pixels.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct TextPrint {
    revision: u64,
    /// Where they show.
    clip: Rect,
    /// Where the read picture's top-left lies.
    origin: Point,
    selected: Option<(WordIndex, WordIndex)>,
    hovered: Option<WordIndex>,
    lines: SameLines,
    /// Their opacity's bits while they fade in or out.
    opacity: u32,
}

/// The lines of a scan's words, equal only to themselves: a clone of the same [`Arc`]
/// (which the footprint holding it keeps alive, so its address is not reused).
#[derive(Debug, Clone)]
struct SameLines(Arc<WordLines>);

impl PartialEq for SameLines {
    fn eq(&self, other: &SameLines) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

/// Where highlights `t` can paint: round all their words, inside their clip.
fn words_area(t: &TextPrint) -> Option<Rect> {
    let r = t.lines.0.area()?;
    let o = PointF {
        x: t.origin.x as f32,
        y: t.origin.y as f32,
    };
    let placed = RectF {
        left: r.left + o.x,
        top: r.top + o.y,
        right: r.right + o.x,
        bottom: r.bottom + o.y,
    };
    grow_px(placed.whole_pixels(), TEXT_LAYER_REACH_PX + 1).intersect(&t.clip)
}

/// Adds the parts where Scan text's highlights changed from `a` to `b`: when only the
/// selection changed, the lines it changed ([`WordLines::changed`]); when only their
/// opacity did (a fade), round their words; otherwise wherever either shows.
fn text_parts(a: Option<&TextPrint>, b: Option<&TextPrint>, parts: &mut Vec<Rect>) {
    match (a, b) {
        (None, None) => {}
        (Some(a), Some(b)) if a == b => {}
        (Some(a), Some(b))
            if a.opacity != b.opacity
                && TextPrint {
                    opacity: b.opacity,
                    ..a.clone()
                } == *b =>
        {
            parts.extend(words_area(b));
        }
        (Some(a), Some(b))
            if a.clip == b.clip
                && a.origin == b.origin
                && a.lines == b.lines
                && a.opacity == b.opacity =>
        {
            let place = ViewTransform {
                scale: 1.0,
                offset: PointF {
                    x: b.origin.x as f32,
                    y: b.origin.y as f32,
                },
            };
            parts.extend(
                b.lines
                    .0
                    .changed(a.selected, b.selected, a.hovered, b.hovered)
                    .into_iter()
                    .filter_map(|band| {
                        grow_px(place.to_target(band), TEXT_LAYER_REACH_PX).intersect(&b.clip)
                    }),
            );
        }
        // Highlights that appear or go: round their words.
        (None, Some(t)) | (Some(t), None) => parts.extend(words_area(t)),
        _ => parts.extend(a.iter().chain(&b).map(|t| grow_px(t.clip, 1))),
    }
}

/// A drawing as shown: what it is (by its revision), where it is clipped, and what changed
/// since the target's frame.
#[derive(Debug, Clone, PartialEq)]
struct DrawingPrint {
    path: Option<snip_geometry::ClosedPath>,
    revision: u64,
    clip: Rect,
    dirty: Option<Vec<Rect>>,
}

#[test]
fn a_blank_surface_needs_the_first_stroke_even_before_its_dirty_tail() {
    let clip = Rect::from_points(Point::default(), Point { x: 799, y: 399 });
    let first = Point { x: 40, y: 200 };
    let tail = Rect::pixel(Point { x: 600, y: 200 }).grow(4);
    let stroke = Rect::pixel(first).grow(4).union(&tail);
    let now = UnderlayFootprint {
        monitor: clip,
        accent: [0; 4],
        exiting: false,
        clip: Some(clip),
        drawing: Some(DrawingPrint {
            path: None,
            revision: 300,
            clip,
            dirty: Some(vec![tail]),
        }),
        text: None,
        text_ghost: None,
    };
    let parts = underlay_surface_parts(Some(&now.empty_like()), &now, Some(stroke));
    assert!(parts.iter().any(|r| r.contains(first)), "{parts:?}");
    assert!(!parts.iter().any(|r| r.contains(Point::default())));
}

/// What one frame of an overlay window's compositor underlay layer (`Layers::underlay`)
/// shows: Quick markup drawings and Scan text highlights, clipped to the active selection.
#[derive(Debug, Clone, PartialEq)]
pub struct UnderlayFootprint {
    monitor: Rect,
    accent: [u8; 4],
    exiting: bool,
    clip: Option<Rect>,
    drawing: Option<DrawingPrint>,
    text: Option<TextPrint>,
    text_ghost: Option<TextPrint>,
}

impl UnderlayFootprint {
    /// Whether nothing shows on this monitor's underlay layer.
    pub fn is_empty(&self) -> bool {
        self.exiting
            || self.clip.is_none()
            || (self.drawing.is_none() && self.text.is_none() && self.text_ghost.is_none())
    }

    /// The selection clip intersected with this monitor (virtual-desktop pixels), if
    /// anything shows on this monitor.
    pub(crate) fn clip_on_monitor(&self) -> Option<Rect> {
        if self.is_empty() {
            return None;
        }
        self.clip?
            .intersect(&self.monitor)
            .filter(|r| !r.is_empty())
    }

    /// An empty footprint matching this monitor and accent, used when painting onto a freshly
    /// created or trimmed blank virtual surface.
    pub(crate) fn empty_like(&self) -> UnderlayFootprint {
        UnderlayFootprint {
            monitor: self.monitor,
            accent: self.accent,
            exiting: false,
            clip: None,
            drawing: None,
            text: None,
            text_ghost: None,
        }
    }

    /// Whether `self` and `other` show the exact same underlay content and clip (ignoring
    /// per-frame `dirty` hints when revisions are equal).
    pub(crate) fn same_content(&self, other: &UnderlayFootprint) -> bool {
        self.monitor == other.monitor
            && self.accent == other.accent
            && self.exiting == other.exiting
            && self.clip == other.clip
            && self.text == other.text
            && self.text_ghost == other.text_ghost
            && match (&self.drawing, &other.drawing) {
                (None, None) => true,
                (Some(a), Some(b)) => {
                    a.revision == b.revision && a.clip == b.clip && a.path == b.path
                }
                _ => false,
            }
    }

    pub(crate) fn has_drawing(&self) -> bool {
        self.drawing.is_some()
    }
}

/// Which slots of [`Bars::slots`] paint acrylic over the frozen picture (`Under`), so a
/// `dim` change dirties them when transparency is enabled.
const BAR_SLOT_ACRYLIC: [bool; BAR_AREAS] = [
    true,  // 0: capture bar
    true,  // 1: open menu
    true,  // 2: markup strip / toolbar
    true,  // 3: flyout
    false, // 4: tooltip
    false, // 5: key tips
    true,  // 6: menu ghost
    true,  // 7: bar ghost
    true,  // 8: toolbar ghost
    true,  // 9: flyout ghost
    false, // 10: tooltip ghost
    false, // 11: key tips ghost
    true,  // 12: bar morph (when bar_away)
    true,  // 13: record morph
    true,  // 14: toolbar morph (when strip absent)
    true,  // 15: pinned caption controls
];

/// The bars as painted, tracked per panel slot so a hover, tooltip, or flyout knob tick
/// dirties only the changed slot(s).
#[derive(Debug, Clone, PartialEq)]
struct Bars {
    /// Per-slot `(look_hash, area_with_shadow)` for each of the [`BAR_AREAS`] panel slots.
    slots: [Option<(u64, Rect)>; BAR_AREAS],
    /// Acrylic panel interiors (no 48-DIP shadow pad; `None` for non-acrylic slots) whose
    /// pixels depend on the selection's undimmed hole when transparency is enabled.
    acrylic: [Option<Rect>; BAR_AREAS],
}

/// Returns `r` expanded vertically by `dy` pixels when `moving` is true.
fn pad_y(r: Rect, dy: i32, moving: bool) -> Rect {
    if !moving || dy <= 0 {
        return r;
    }
    Rect {
        top: r.top.saturating_sub(dy),
        bottom: r.bottom.saturating_add(dy),
        ..r
    }
}

/// Exact painted acrylic interiors for the [`BAR_AREAS`] panel slots (excluding drop shadows
/// and non-acrylic slots such as tooltips and key tips).
fn bar_acrylic_areas(view: &OverlayView<'_>, shape: &Shape<'_>) -> [Option<Rect>; BAR_AREAS] {
    let m = view.motion;
    let slide = |scale: u32| dip_to_px(TOOLBAR_SLIDE_DIP.max(FLYOUT_SLIDE_DIP), scale);
    let clip = drawing_clip(shape);
    let slot_bar_ghost = m
        .bar_ghost
        .as_ref()
        .map(|(g, _)| pad_y(g.rect, slide(g.scale_percent), true));
    let slot_toolbar_ghost = m.toolbar_ghost.as_ref().map(|(g, e)| {
        let dy = toolbar_offset(g, clip, e.slide).abs().ceil() as i32;
        pad_y(g.rect, dy, true)
    });
    let slot_record_morph = m.record_morph.as_ref().map(|mo| mo.panel().whole_pixels());
    if view.exiting {
        return [
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            slot_bar_ghost,
            slot_toolbar_ghost,
            None,
            None,
            None,
            None,
            slot_record_morph,
            None,
            None,
        ];
    }
    let bar = (!m.bar_away).then_some(view.bar);
    let bar_sliding = m.bar_entrance.is_some();
    let bar_slide = slide(view.bar.scale_percent);
    let slot_bar = bar.map(|b| {
        let rect = m
            .bar_morph
            .as_ref()
            .filter(|mo| mo.of(b))
            .map_or(b.rect, |mo| mo.panel(b).whole_pixels());
        pad_y(rect, bar_slide, bar_sliding)
    });
    let slot_menu = bar
        .filter(|b| b.menu_open())
        .map(|b| pad_y(b.menu.rect, bar_slide, bar_sliding));
    let slot_strip = view.strip.map(|strip| {
        let rect = m
            .toolbar_morph
            .as_ref()
            .map_or(strip.rect, |mo| mo.panel(strip).whole_pixels());
        let dy = m.toolbar_entrance.as_ref().map_or(0, |e| {
            toolbar_offset(strip, clip, e.slide).abs().ceil() as i32
        });
        pad_y(rect, dy, dy > 0)
    });
    let slot_flyout = view.markup.flyout.map(|f| {
        let dy = dip_to_px(FLYOUT_SLIDE_DIP, f.scale_percent);
        pad_y(f.rect, dy, m.flyout_slide.is_some())
    });
    let slot_menu_ghost = m
        .menu_ghost
        .as_ref()
        .map(|(g, _)| pad_y(g.rect, bar_slide, true));
    let slot_flyout_ghost = m
        .flyout_ghost
        .as_ref()
        .map(|(f, _)| pad_y(f.rect, dip_to_px(FLYOUT_SLIDE_DIP, f.scale_percent), true));
    let slot_bar_morph = m
        .bar_morph
        .as_ref()
        .filter(|mo| bar.is_none() || !mo.of(view.bar))
        .map(|mo| mo.panel(view.bar).whole_pixels());
    let slot_toolbar_morph = m
        .toolbar_morph
        .as_ref()
        .filter(|_| view.strip.is_none())
        .map(|mo| mo.from.rect);
    [
        slot_bar,
        slot_menu,
        slot_strip,
        slot_flyout,
        None,
        None,
        slot_menu_ghost,
        slot_bar_ghost,
        slot_toolbar_ghost,
        slot_flyout_ghost,
        None,
        None,
        slot_bar_morph,
        slot_record_morph,
        slot_toolbar_morph,
        view.markup.pinned_format.map(|f| f.rect),
    ]
}

pub(super) fn grow_px(r: Rect, by: i32) -> Rect {
    Rect {
        left: r.left.saturating_sub(by),
        top: r.top.saturating_sub(by),
        right: r.right.saturating_add(by),
        bottom: r.bottom.saturating_add(by),
    }
}

/// Where a label (the size label, the Window-mode message) at `r` paints, shadow included.
pub(super) fn label_area(r: RectF) -> Rect {
    grow_px(r.whole_pixels(), LABEL_SHADOW_PX + 1)
}

const BAR_AREAS: usize = 16;

/// Where a QR chip paints, shadow included.
pub(super) fn chip_area(c: &Chip) -> Rect {
    grow_px(c.rect, dip_to_px(BAR_REACH_DIP, c.scale_percent))
}

pub(super) fn chip_opacity(m: &Motion, chip: &Chip) -> Option<f32> {
    m.chips_fade
        .iter()
        .find(|(id, _)| *id == chip.copy.id)
        .map(|(_, o)| *o)
}

/// Where the outline round a hovered chip's `code` paints at `scale`, a pixel to spare.
pub(super) fn outline_area(code: Rect, scale: u32) -> Rect {
    grow_px(code, dip_to_px(CODE_OUTLINE_DIP, scale).max(1) + 1)
}

/// Per-slot `(look_hash, area_with_shadow)` for every panel in [`BAR_AREAS`], isolating
/// each bar, menu, strip, flyout, tooltip, key tips, ghost and morph so changing one slot
/// never dirties the others.
fn bar_slots(
    view: &OverlayView<'_>,
    shape: &Shape<'_>,
    value_apart: bool,
) -> [Option<(u64, Rect)>; BAR_AREAS] {
    let reach = dip_to_px(BAR_REACH_DIP, view.bar.scale_percent);
    let m = view.motion;
    let entrance = |e: &crate::controls::Appear| (e.opacity.to_bits(), e.slide.to_bits());
    let has_id = |controls: &[Control], id: ControlId| controls.iter().any(|c| c.id == id);
    // With `value_apart`, the colour picker's value is left to [`Footprint::bar_value`]: a
    // live colour that changes repaints the value alone, not the whole bar and its shadow.
    let hash_body = |b: &Bar, value_apart: bool, h: &mut DefaultHasher| {
        b.rect.hash(h);
        b.controls.hash(h);
        b.scale_percent.hash(h);
        b.mode.hash(h);
        if value_apart {
            for ink in b.ink.iter().filter(|(id, _)| !is_picker_value(*id)) {
                ink.hash(h);
            }
        } else {
            b.ink.hash(h);
        }
        b.menu.open.hash(h);
        b.menu.button.hash(h);
        b.menu.items.is_empty().hash(h);
        b.menu_aside.as_ref().map(|aside| aside.button).hash(h);
    };
    let hash_bar_body = |b: &Bar, h: &mut DefaultHasher| hash_body(b, false, h);
    let hash_bar_motion =
        |controls: &[Control], focus: Option<ControlId>, h: &mut DefaultHasher| {
            focus.filter(|&id| has_id(controls, id)).hash(h);
            for b in &m.blends {
                if has_id(controls, b.id) {
                    (b.id, b.from, b.t.to_bits()).hash(h);
                }
            }
            for (id, dip) in &m.dips {
                if has_id(controls, *id) {
                    (*id, dip.to_bits()).hash(h);
                }
            }
            for f in &m.copy_fades {
                if has_id(controls, f.id) {
                    (f.id, f.copy.to_bits(), f.check.to_bits()).hash(h);
                }
            }
            for (id, ch, t) in &m.glyph_fades {
                if has_id(controls, *id) {
                    (*id, *ch, t.to_bits()).hash(h);
                }
            }
            for (id, col, t) in &m.ink_fades {
                if has_id(controls, *id) {
                    (*id, *col, t.to_bits()).hash(h);
                }
            }
        };
    let flyout_area = |f: &Flyout| grow_px(f.rect, dip_to_px(BAR_REACH_DIP, f.scale_percent));
    let clip = drawing_clip(shape);

    // Slots painted even while exiting: bar_ghost (7), toolbar_ghost (8), record_morph (13).
    let slot_bar_ghost = m.bar_ghost.as_ref().map(|(g, e)| {
        let mut h = DefaultHasher::new();
        hash_bar_body(g, &mut h);
        entrance(e).hash(&mut h);
        let r = grow_px(g.rect, dip_to_px(BAR_REACH_DIP, g.scale_percent));
        (h.finish(), r)
    });
    let slot_toolbar_ghost = m.toolbar_ghost.as_ref().map(|(g, e)| {
        let mut h = DefaultHasher::new();
        hash_bar_body(g, &mut h);
        entrance(e).hash(&mut h);
        toolbar_offset(g, clip, e.slide).to_bits().hash(&mut h);
        let r = grow_px(g.rect, dip_to_px(BAR_REACH_DIP, g.scale_percent));
        (h.finish(), r)
    });
    let slot_record_morph = m.record_morph.as_ref().map(|morph| {
        let mut h = DefaultHasher::new();
        morph.from.hash(&mut h);
        morph.to.hash(&mut h);
        morph.state.hash(&mut h);
        morph.t.to_bits().hash(&mut h);
        let reach = dip_to_px(BAR_REACH_DIP, morph.to.scale_percent);
        (h.finish(), grow_px(morph.panel().whole_pixels(), reach))
    });

    if view.exiting {
        return [
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            slot_bar_ghost,
            slot_toolbar_ghost,
            None,
            None,
            None,
            None,
            slot_record_morph,
            None,
            None,
        ];
    }

    let bar = (!m.bar_away).then_some(view.bar);

    // 0: Capture bar (plus active Photo<->Video morph when it belongs to this bar).
    let slot_bar = bar.map(|b| {
        let morph = m.bar_morph.as_ref().filter(|mo| mo.of(b));
        let mut h = DefaultHasher::new();
        hash_body(b, value_apart, &mut h);
        hash_bar_motion(&b.controls, view.focus, &mut h);
        m.bar_entrance.as_ref().map(entrance).hash(&mut h);
        if let Some(mo) = morph {
            hash_bar_body(&mo.from, &mut h);
            hash_bar_motion(&mo.from.controls, view.focus, &mut h);
            (mo.t.to_bits(), mo.fade.to_bits()).hash(&mut h);
        }
        let rect = morph.map_or(b.rect, |mo| mo.panel(b).whole_pixels());
        (h.finish(), grow_px(rect, reach))
    });

    // 1: Capture bar's open menu.
    let slot_menu = bar.filter(|b| b.menu_open()).map(|b| {
        let mut h = DefaultHasher::new();
        b.menu.hash(&mut h);
        b.mode.hash(&mut h);
        b.scale_percent.hash(&mut h);
        m.bar_entrance.as_ref().map(entrance).hash(&mut h);
        m.menu_reveal.map(f32::to_bits).hash(&mut h);
        m.menu_fade.map(f32::to_bits).hash(&mut h);
        hash_bar_motion(&b.menu.items, view.focus, &mut h);
        (h.finish(), grow_px(b.menu.rect, reach))
    });

    // 2: Quick markup / Start strip (plus active standing strip morph).
    let slot_strip = view.strip.map(|strip| {
        let mut h = DefaultHasher::new();
        hash_bar_body(strip, &mut h);
        hash_bar_motion(&strip.controls, view.focus, &mut h);
        if let Some(e) = &m.toolbar_entrance {
            entrance(e).hash(&mut h);
            toolbar_offset(strip, clip, e.slide).to_bits().hash(&mut h);
        }
        if let Some(mo) = &m.toolbar_morph {
            hash_bar_body(&mo.from, &mut h);
            mo.t.to_bits().hash(&mut h);
        }
        let strip_reach = dip_to_px(BAR_REACH_DIP, strip.scale_percent);
        let rect = m
            .toolbar_morph
            .as_ref()
            .map_or(strip.rect, |mo| mo.panel(strip).whole_pixels());
        (h.finish(), grow_px(rect, strip_reach))
    });

    // 3: Open tool flyout (with its own blends, switch knobs and slider thumb).
    let slot_flyout = view.markup.flyout.map(|f| {
        let mut h = DefaultHasher::new();
        f.hash(&mut h);
        view.focus
            .filter(|&id| has_id(&f.controls, id))
            .hash(&mut h);
        m.flyout_reveal.map(f32::to_bits).hash(&mut h);
        m.flyout_slide.map(f32::to_bits).hash(&mut h);
        m.flyout_thumb.map(f32::to_bits).hash(&mut h);
        m.flyout_segment.map(f32::to_bits).hash(&mut h);
        for b in &m.flyout_blends {
            (b.id, b.from, b.t.to_bits()).hash(&mut h);
        }
        for (id, k) in &m.knobs {
            (id, [k.on, k.fill, k.hover, k.press].map(f32::to_bits)).hash(&mut h);
        }
        // Its colour fields' chevrons dipping.
        for (id, dip) in &m.dips {
            if has_id(&f.controls, *id) {
                (*id, dip.to_bits()).hash(&mut h);
            }
        }
        (h.finish(), flyout_area(f))
    });

    // 4: Active tooltip.
    let slot_tooltip = view.markup.tooltip.map(|t| {
        let mut h = DefaultHasher::new();
        t.hash(&mut h);
        m.tooltip_fade.map(f32::to_bits).hash(&mut h);
        (h.finish(), grow_px(t.rect, reach))
    });

    // 5: Active key tips.
    let slot_key_tips = view.markup.key_tips.and_then(|tips| {
        let area = tips.area()?;
        let mut h = DefaultHasher::new();
        tips.hash(&mut h);
        m.key_tips_fade.map(f32::to_bits).hash(&mut h);
        Some((h.finish(), grow_px(area, reach)))
    });

    // 6: Closing menu ghost.
    let slot_menu_ghost = m.menu_ghost.as_ref().map(|(g, a)| {
        let mut h = DefaultHasher::new();
        (
            g,
            view.bar.mode,
            !m.bar_away && !view.bar.menu.open,
            m.bar_entrance.as_ref().map(entrance),
            [a.opacity, a.slide, a.reveal].map(f32::to_bits),
        )
            .hash(&mut h);
        (h.finish(), grow_px(g.rect, reach))
    });

    // 9: Closing flyout ghost.
    let slot_flyout_ghost = m.flyout_ghost.as_ref().map(|(f, a)| {
        let mut h = DefaultHasher::new();
        (f.kind, f.rect, [a.opacity, a.slide].map(f32::to_bits)).hash(&mut h);
        (h.finish(), flyout_area(f))
    });

    // 10: Fading tooltip ghost.
    let slot_tooltip_ghost = m.tooltip_ghost.as_ref().map(|(t, o)| {
        let mut h = DefaultHasher::new();
        (t, o.to_bits()).hash(&mut h);
        (h.finish(), grow_px(t.rect, reach))
    });

    // 11: Fading key tips ghost.
    let slot_key_tips_ghost = m.key_tips_ghost.as_ref().and_then(|(t, o)| {
        let area = t.area()?;
        let mut h = DefaultHasher::new();
        (t, o.to_bits()).hash(&mut h);
        Some((h.finish(), grow_px(area, reach)))
    });

    // 12: Capture bar morph when `bar_away` is true or for another bar.
    let slot_bar_morph = m
        .bar_morph
        .as_ref()
        .filter(|mo| bar.is_none() || !mo.of(view.bar))
        .map(|mo| {
            let mut h = DefaultHasher::new();
            (mo.from.rect, mo.t.to_bits(), mo.fade.to_bits()).hash(&mut h);
            (
                h.finish(),
                grow_px(mo.panel(view.bar).whole_pixels(), reach),
            )
        });

    // 14: Standing toolbar morph when `view.strip` is absent.
    let slot_toolbar_morph = m
        .toolbar_morph
        .as_ref()
        .filter(|_| view.strip.is_none())
        .map(|morph| {
            let mut h = DefaultHasher::new();
            (morph.from.rect, morph.t.to_bits()).hash(&mut h);
            (h.finish(), grow_px(morph.from.rect, reach))
        });

    [
        slot_bar,
        slot_menu,
        slot_strip,
        slot_flyout,
        slot_tooltip,
        slot_key_tips,
        slot_menu_ghost,
        slot_bar_ghost,
        slot_toolbar_ghost,
        slot_flyout_ghost,
        slot_tooltip_ghost,
        slot_key_tips_ghost,
        slot_bar_morph,
        slot_record_morph,
        slot_toolbar_morph,
        view.markup.pinned_format.map(|f| {
            let mut h = DefaultHasher::new();
            f.hash(&mut h);
            (h.finish(), flyout_area(f))
        }),
    ]
}

/// How far the bars' menus, flyouts and bars are in their appearing or going, into `h`
/// (what a ghost shows does not change while it fades: its look stands for it).
pub fn motion_hash(m: &Motion, h: &mut DefaultHasher) {
    let entrance = |e: &crate::controls::Appear| (e.opacity.to_bits(), e.slide.to_bits());
    m.menu_reveal.map(f32::to_bits).hash(h);
    m.menu_fade.map(f32::to_bits).hash(h);
    m.menu_ghost
        .as_ref()
        .map(|(g, a)| (g.button, [a.opacity, a.slide, a.reveal].map(f32::to_bits)))
        .hash(h);
    m.flyout_reveal.map(f32::to_bits).hash(h);
    m.flyout_slide.map(f32::to_bits).hash(h);
    m.flyout_ghost
        .as_ref()
        .map(|(f, a)| (f.kind, f.rect, [a.opacity, a.slide].map(f32::to_bits)))
        .hash(h);
    m.toolbar_entrance.as_ref().map(entrance).hash(h);
    m.toolbar_ghost
        .as_ref()
        .map(|(b, e)| (b.rect, entrance(e)))
        .hash(h);
    m.bar_entrance.as_ref().map(entrance).hash(h);
    m.bar_ghost
        .as_ref()
        .map(|(b, e)| (b.rect, entrance(e)))
        .hash(h);
    m.bar_away.hash(h);
    for (id, dip) in &m.dips {
        (*id, dip.to_bits()).hash(h);
    }
    m.tooltip_fade.map(f32::to_bits).hash(h);
    m.tooltip_ghost
        .as_ref()
        .map(|(t, o)| (t.rect, o.to_bits()))
        .hash(h);
    m.key_tips_fade.map(f32::to_bits).hash(h);
    m.key_tips_ghost
        .as_ref()
        .map(|(t, o)| (t.area(), o.to_bits()))
        .hash(h);
    m.bar_morph
        .as_ref()
        .map(|morph| (morph.from.rect, morph.t.to_bits(), morph.fade.to_bits()))
        .hash(h);
    m.record_morph
        .as_ref()
        .map(|morph| {
            (
                morph.from.rect,
                morph.to.rect,
                morph.state,
                morph.t.to_bits(),
            )
        })
        .hash(h);
    m.toolbar_morph
        .as_ref()
        .map(|morph| (morph.from.rect, morph.t.to_bits()))
        .hash(h);
    m.exiting_marks_fade.map(f32::to_bits).hash(h);
}

/// How far Scan text's highlights and QR chips are in their fading in or out, into `h`.
/// Kept out of [`motion_hash`]: their fades repaint them, not the bars.
pub fn scan_motion_hash(m: &Motion, h: &mut DefaultHasher) {
    m.words_fade.map(f32::to_bits).hash(h);
    m.words_ghost
        .as_ref()
        .map(|(w, o)| (w.lines.id(), w.selected, w.origin, o.to_bits()))
        .hash(h);
    chips_motion_hash(m, h);
}

/// How far Scan text's QR chips are in their fading in or out, into `h` (the part owned by
/// `marks` when `Layers::underlay` owns word highlights).
pub fn chips_motion_hash(m: &Motion, h: &mut DefaultHasher) {
    for (id, o) in &m.chips_fade {
        (id, o.to_bits()).hash(h);
    }
    for (chip, o) in &m.chips_ghost {
        (chip, o.to_bits()).hash(h);
    }
}

/// How far the selection's marks and outer cutout lift shadow reach outward from its edge,
/// in pixels at `scale`.
pub(super) fn marks_reach(scale: u32) -> i32 {
    dip_to_px(MARKS_REACH_DIP.max(CUTOUT_SHADOW_REACH_DIP), scale).max(1) + 2
}

/// How far the selection's marks reach inward from its edge, in pixels at `scale`
/// (the cutout lift shadow paints only outside the selection).
pub(super) fn marks_inner_reach(scale: u32) -> i32 {
    dip_to_px(MARKS_REACH_DIP, scale).max(1) + 2
}

fn markup_prints(
    view: &OverlayView<'_>,
    clip: Option<Rect>,
) -> (Option<DrawingPrint>, Option<TextPrint>, Option<TextPrint>) {
    let drawing = clip.and_then(|clip| {
        let d = view.markup.drawing.filter(|d| {
            d.doc.objects().next().is_some() || d.in_progress.is_some() || d.caption_frame.is_some()
        })?;
        let path = match view.selection.region() {
            Some(Region::Path(path)) => Some(path.clone()),
            _ => None,
        };
        Some(DrawingPrint {
            path,
            revision: d.revision,
            clip,
            dirty: d.dirty.map(<[Rect]>::to_vec),
        })
    });
    let m = &view.motion;
    let text = clip.and_then(|clip| {
        let t = view.markup.text?;
        Some(TextPrint {
            revision: t.revision,
            clip,
            origin: t.origin,
            selected: t.selected,
            hovered: t.hovered,
            lines: SameLines(Arc::clone(t.lines)),
            opacity: m.words_fade.unwrap_or(1.0).to_bits(),
        })
    });
    let text_ghost = clip.and_then(|clip| {
        let (g, opacity) = m.words_ghost.as_ref()?;
        Some(TextPrint {
            revision: 0,
            clip,
            origin: g.origin,
            selected: g.selected,
            hovered: g.hovered,
            lines: SameLines(Arc::clone(&g.lines)),
            opacity: opacity.to_bits(),
        })
    });
    (drawing, text, text_ghost)
}

/// What `view` shows, for [`changed_parts`].
pub fn footprint(view: &OverlayView<'_>) -> Footprint {
    let scale = view.bar.scale_percent;
    let moving = marks_motion(view.motion.marks, view.markup.extractor.is_some());
    let shape = marks_shape(view, &moving);
    let fallback = view
        .markup
        .selection_on_marks
        .then(|| Box::new(FallbackPaint::of(view, &shape, &moving)));
    let mark = match &shape {
        Shape::None => Mark::None,
        Shape::Rect(rect, _) => Mark::Rect(*rect),
        // The compositor's zone line, not the marks': only the light, which the bars'
        // acrylic shows round.
        Shape::Window(rect) => Mark::Light(*rect),
        Shape::Path(points, b) => Mark::Points(Stroke::new(points, *b, true)),
        Shape::Drawing(points, b) => Mark::Points(Stroke::new(points, *b, false)),
    };
    let label = size_label_rect(view, &shape).map(|(text, r)| {
        let mut h = DefaultHasher::new();
        text.hash(&mut h);
        view.markup.label_fade.map(f32::to_bits).hash(&mut h);
        (h.finish(), label_area(r))
    });
    let marks_owns_markup = !underlay_owns_markup(view.markup.extractor.as_ref());
    let clip = if marks_owns_markup && !view.exiting {
        drawing_clip(&shape)
    } else {
        None
    };
    let (drawing, text, text_ghost) = markup_prints(view, clip);
    let m = &view.motion;
    let mut chips = Vec::new();
    let mut remember = |chip: &Chip, hovered: Option<ControlId>, opacity: Option<f32>| {
        let mut h = DefaultHasher::new();
        (chip, hovered, opacity.map(f32::to_bits)).hash(&mut h);
        for f in &m.copy_fades {
            (f.id, f.copy.to_bits(), f.check.to_bits()).hash(&mut h);
        }
        chips.push((h.finish(), chip_area(chip)));
    };
    for (chip, o) in &m.chips_ghost {
        remember(chip, None, Some(*o));
    }
    if let Some(c) = view.markup.chips.filter(|_| !view.exiting) {
        for chip in c.chips {
            remember(chip, c.hovered, chip_opacity(m, chip));
        }
    }
    let outline = view
        .markup
        .chips
        .filter(|c| !view.exiting && !c.chips.is_empty())
        .and_then(|c| c.outline)
        .map(|code| outline_area(code, scale));
    let snap_guides = if !view.exiting
        && let Some(g) = view.markup.snap_guides
    {
        if g.is_point() {
            snap_point_area(g, scale).map(|area| (g, false, area))
        } else if let Shape::Rect(r, handles) = &shape {
            snap_guides_area(*r, g, scale).map(|area| (g, *handles, area))
        } else {
            None
        }
    } else {
        None
    };
    let bar_value = bar_value_print(view);
    let bars = Bars {
        slots: bar_slots(view, &shape, bar_value.is_some()),
        acrylic: bar_acrylic_areas(view, &shape),
    };
    Footprint {
        whole: Whole {
            monitor: view.monitor,
            dark: view.dark,
            accent: view.accent,
            transparency: view.transparency,
            exiting: view.exiting,
            painted_dim: dim_painted(&shape, view.markup.selection_on_marks),
            selection_on_marks: view.markup.selection_on_marks,
            scale,
            thin: view.markup.extractor.is_some(),
        },
        dim: view.dim,
        mark,
        fallback,
        marks_look: moving.look(),
        ghost: moving.ghost.map(|(g, opacity)| {
            let mut h = DefaultHasher::new();
            let kind = match g {
                MarksGhost::Handles(_) => 1u8,
                MarksGhost::Selection(_) => 2,
            };
            (kind, opacity.to_bits()).hash(&mut h);
            (h.finish(), g.rect().whole_pixels())
        }),
        drawing,
        text,
        text_ghost,
        chips,
        outline,
        label,
        magnifier: view.markup.magnifier.map(|m| {
            let mut h = DefaultHasher::new();
            m.hash_into(&mut h);
            (h.finish(), m.magnifier.area())
        }),
        lens: view.markup.lens.map(|l| {
            let mut h = DefaultHasher::new();
            l.hash_into(&mut h);
            (h.finish(), l.lens.area())
        }),
        flash: view
            .motion
            .border_flash
            .filter(|f| *f > 0.0)
            .map(f32::to_bits),
        exiting_marks_fade: view
            .motion
            .exiting_marks_fade
            .filter(|&f| view.exiting && view.markup.selection_on_marks && f > 0.0)
            .map(f32::to_bits),
        extractor: view.markup.extractor.map(|e| ExtractorPrint {
            glow: e
                .glow
                .map(|g| [g.turn_deg, g.width_dip, g.opacity].map(f32::to_bits)),
            marks: e.marks,
            lines: e.lines.map(|(l, origin)| (l.id(), origin)),
        }),
        scan_glow: view
            .markup
            .scan_glow
            .map(|g| [g.turn_deg, g.width_dip, g.opacity].map(f32::to_bits)),
        toast: view.markup.toast.map(toast_print),
        notice: view.markup.notice.map(toast_print),
        snap_guides,
        bar_value,
        bars,
    }
}

/// A colour picker bar's value control (HEX or RGB).
fn is_picker_value(id: ControlId) -> bool {
    matches!(id, ControlId::HexValue | ControlId::RgbValue)
}

/// The capture bar's colour picker value as [`Footprint::bar_value`]: a hash of its ink
/// and where its swatch and text paint. `None`, and the value stays in the bar's own hash,
/// while the bar is away, exits, enters or morphs (then it does not paint where its
/// controls are), or shows no value control.
fn bar_value_print(view: &OverlayView<'_>) -> Option<(u64, Rect)> {
    let m = view.motion;
    let b = view.bar;
    if view.exiting || m.bar_away || m.bar_entrance.is_some() || m.bar_morph.is_some() {
        return None;
    }
    let mut h = DefaultHasher::new();
    let mut area: Option<Rect> = None;
    for (id, ink) in b.ink.iter().filter(|(id, _)| is_picker_value(*id)) {
        let c = b.controls.iter().find(|c| c.id == *id)?;
        (id, ink).hash(&mut h);
        area = Some(area.map_or(c.rect, |a| a.union(&c.rect)));
    }
    // Room for the text's raise and antialiasing past the control's edge.
    let room = dip_to_px(BAR_VALUE_ROOM_DIP, b.scale_percent).max(1);
    area.map(|a| (h.finish(), grow_px(a, room)))
}

/// A toast as a [`Footprint`] tells it apart: a hash of it, and where it paints.
fn toast_print(t: BarToast<'_>) -> (u64, Rect) {
    let mut h = DefaultHasher::new();
    t.hash(&mut h);
    (h.finish(), t.area())
}

/// What `view` shows on the compositor underlay layer (`Layers::underlay`), for
/// [`underlay_changed_parts`].
pub fn underlay_footprint(view: &OverlayView<'_>) -> UnderlayFootprint {
    let owns = !view.exiting && underlay_owns_markup(view.markup.extractor.as_ref());
    let clip = owns
        .then(|| drawing_clip(&Shape::of(view.selection)))
        .flatten();
    let (drawing, text, text_ghost) = markup_prints(view, clip);
    UnderlayFootprint {
        monitor: view.monitor,
        accent: view.accent,
        exiting: view.exiting,
        clip,
        drawing,
        text,
        text_ghost,
    }
}
