//! Painting the overlay: the frozen picture, the dim around the selection, the selection's
//! outline, handles and size label, and the bars.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use snip_draw::{Blur, BlurLook, Document, Object, ObjectId, Tool, default_style};
use snip_geometry::{
    Bitmap, Layout, Mode, Monitor, MonitorId, Point, PointF, Rect, RectF, Region, Selection, Size,
    dip_to_px,
};
use snip_text::{Recognised, WordIndex};
use snip_win::WinError;

use crate::backdrop::{DIM_RGB, dim_bgra, dim_edge, dim_for_theme};
use crate::controls::capture_bar;
use crate::controls::toast::{BarToast, paint_bar_toast_in};
use crate::controls::{
    Bar, Chip, Control, ControlId, ExtractorGlow, FLYOUT_SLIDE_DIP, Flyout, KeyTips,
    LABEL_SHADOW_PX, LensView, LightFade, MagnifierView, MarksGhost, Motion, RecordAction,
    SelectionMotion, TEXT_LAYER_REACH_PX, TOOLBAR_SLIDE_DIP, TextTools, ToolbarKind, Tooltip,
    WordLines, glow_reach_px, label_rect, markup_toolbar, paint_bar_moving, paint_chip_in,
    paint_extractor_glow, paint_flyout_in, paint_key_tips, paint_main_bar, paint_passing_label,
    paint_record_morph, paint_strip_morph, paint_text_highlights, paint_tooltip_with,
    place_toolbar,
};
use crate::draw::{
    Backing, PaintList, ViewTransform, paint_document, paint_document_list, paint_list,
    paint_selection_frame,
};
use crate::painter::{Backdrop, DASHED_MITER_LIMIT, Dashes, Painter, Under, clear_of_outline};
use crate::renderer::{Image, Renderer};

mod footprint;
mod highlight;
mod marks;
mod prepare;
mod selection;
use footprint::{
    BAR_REACH_DIP, chip_area, chip_opacity, grow_px, label_area, marks_inner_reach, marks_reach,
    outline_area,
};
pub use footprint::{
    Changed, Footprint, MAX_PARTS, UnderlayFootprint, changed_parts, chips_motion_hash, footprint,
    motion_hash, scan_motion_hash, underlay_changed_parts, underlay_footprint,
};
#[cfg(test)]
use footprint::{Mark, Stroke, TAIL, area, grew, mark_parts_bands, merge, rect_change, ring_bands};
pub(crate) use footprint::{drawing_content_bounds, underlay_surface_parts};
use highlight::{
    FallbackPaint, Shape, bounds, centre, glow_reach, marks_motion, marks_shape,
    paint_cutout_shadow, paint_cutout_shadow_polygon, paint_glow, path_marks_reach, vignette_edge,
};
pub(crate) use highlight::{Hole, marks_hole};
pub use highlight::{dim_bands, normal_above, paint_highlight, paint_picture};
pub(crate) use marks::paint_selection_marks;
pub use marks::selection_marks_reach;
use marks::{
    FrameLook, Marks, Outline, drawing_runs, faded, inset, paint_frame, paint_snap_edges,
    paint_snap_point, paint_snap_tails, snap_guides_area, snap_point_area,
};
use prepare::overlay_under;
pub use prepare::{
    prepare_chips, prepare_flyout, prepare_overlay_with, prepare_picker_overlay, prepare_toast,
    warm_marks, warm_up,
};
pub use selection::{
    HandlesTemplate, LinePiece, LineTemplate, SelectionDashSpec, SelectionHandlePieces,
    SelectionLineView, SelectionSnapPieces, SelectionSnapTemplate, SelectionSnapView,
    handles_template_for, line_pieces, line_template, paint_dash_strip, paint_selection_base,
    paint_selection_handles, paint_selection_snap, selection_base_template,
    selection_base_template_for, selection_dash_pieces, selection_dash_spec,
    selection_handle_pieces, selection_line_of, selection_snap_pieces, selection_snap_template,
};
use selection::{
    SnapInk, bracket_arm, corner_brackets, selection_marks_style, selection_outline_line,
};

/// What the overlay shows over the frozen picture. Coordinates are physical pixels on the
/// virtual desktop.
pub struct OverlayView<'a> {
    /// The selection, being made or made.
    pub selection: &'a Selection,
    /// The capture bar.
    pub bar: &'a Bar,
    /// The Quick markup toolbar beside a finished selection (Quick markup on).
    pub strip: Option<&'a Bar>,
    /// The control with keyboard focus, in the bar or the strip.
    pub focus: Option<ControlId>,
    /// The part of the desktop the frozen picture covers: one monitor.
    pub monitor: Rect,
    /// How dark the area outside the selection is, 0.0 to 1.0.
    pub dim: f32,
    /// The size label, such as `"301 x 201"`, or none.
    pub size_label: Option<String>,
    /// Dark mode.
    pub dark: bool,
    /// Windows' accent colour, `[b, g, r, a]`.
    pub accent: [u8; 4],
    /// The bars' animations now (`&Motion::SETTLED` when none runs): the menu revealed
    /// while it opens, buttons of both bars blending.
    pub motion: &'a Motion,
    /// Where the bars keep their blurred backdrops and shadows between frames: one per
    /// frozen picture, made with the dim `dim` rises to.
    pub backdrop: &'a Backdrop,
    /// Windows' "Transparency effects": the bars are acrylic over the frozen picture when
    /// on, their tint, opaque, when off.
    pub transparency: bool,
    /// The overlay is closing: only the frozen picture and the dim around the selection
    /// are painted, without marks, labels or bars, while the dim fades out; but for the
    /// Text extractor's glow and its bar fading out in place ([`Motion::bar_ghost`]).
    pub exiting: bool,
    /// Quick markup's drawing and open flyout, and a tooltip of either bar.
    pub markup: MarkupView<'a>,
}

/// What Quick markup adds to the overlay: the drawing, the toolbar's open flyout and the
/// tooltip shown (of the capture bar too); and the colour picker's magnifier. Nothing by
/// default.
#[derive(Debug, Clone, Copy, Default)]
pub struct MarkupView<'a> {
    /// The drawing, shown inside the selection.
    pub drawing: Option<DrawingView<'a>>,
    /// The toolbar's open flyout, painted over everything but the tooltip.
    pub flyout: Option<&'a Flyout>,
    /// Stationary caption controls beneath the active context menu.
    pub pinned_format: Option<&'a Flyout>,
    /// The tooltip shown, on top.
    pub tooltip: Option<&'a Tooltip>,
    /// The access keys' tips under the capture bar's buttons while Alt shows them
    /// ([`crate::bar_key_tips`]), under the tooltip; they fade by [`Motion::key_tips_fade`].
    pub key_tips: Option<&'a KeyTips>,
    /// The colour picker's magnifier beside the pointer, under the tooltip.
    pub magnifier: Option<MagnifierView<'a>>,
    /// The lens while selecting, centred on its
    /// pixel, over the bars and under the tooltip and the hint.
    pub lens: Option<LensView>,
    /// The size label's opacity while it steps aside for the lens (it fades out where the
    /// lens would cover it, and back in once it does not, [`crate::TIP`]); `None`: opaque.
    pub label_fade: Option<f32>,
    /// Scan text's recognised words, highlighted inside the selection under the drawing.
    pub text: Option<TextView<'a>>,
    /// Scan text's QR chips, over the picture and the dim, under the bars.
    pub chips: Option<ChipsView<'a>>,
    /// The Text extractor's look, in its overlay only: its thin outline, its glow and its
    /// lines.
    pub extractor: Option<ExtractorView<'a>>,
    /// Scan text's glow round a rectangle selection while a slow scan reads it: the Text
    /// extractor's glow, without its other looks.
    pub scan_glow: Option<ExtractorGlow>,
    /// A message beside the bar it belongs to ([`crate::bar_toast`]): the Quick markup
    /// toolbar's, the Text extractor's or the colour picker's bar; virtual-desktop pixels.
    /// It paints under the bars, which cover it while it comes out of its bar.
    pub toast: Option<BarToast<'a>>,
    /// A lasting message in the toast's look, under the capture bar: "There are no windows
    /// to select" in Window mode with none to pick ([`crate::NO_WINDOWS_TEXT`]), or that a
    /// window hides itself from screenshots ([`crate::hides_itself_line`])
    /// ([`crate::lasting_toast_clock`]). Painted as the toast is.
    pub notice: Option<BarToast<'a>>,
    /// Magnetic snap guides while dragging or resizing a rectangle with magnetic edges on.
    /// `None` when no edge is snapped (the default).
    pub snap_guides: Option<SnapGuides>,
    /// Fallback mode when the compositor's [`SelectionLine`](crate::SelectionLine) failed:
    /// paints both the dim around a rectangular selection and its outline/handles directly
    /// on the marks layer so the user never sees a dim hole without a frame.
    pub selection_on_marks: bool,
}

/// Magnetic snap feedback while dragging or resizing a rectangle: the snapped moving corner,
/// the opposite anchor corner, which axes snapped (`x` vertical, `y` horizontal), and the
/// brief lock-in pulse strength (`0..=255`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct SnapGuides {
    /// The moving corner in virtual-desktop pixels.
    pub corner: Point,
    /// The opposite corner of the selection in virtual-desktop pixels.
    pub anchor: Point,
    /// Snapped vertical edge coordinate, if any.
    pub x: Option<i32>,
    /// Snapped horizontal edge coordinate, if any.
    pub y: Option<i32>,
    /// Lock-in pulse strength (`0` at rest, `255` at peak when an edge first snaps).
    pub pulse: u8,
    /// Visual presence opacity (`0` hidden .. `255` full) for smooth enter/exit fades on
    /// both pre-drag corner targeting and active drag edges.
    pub fade: u8,
    /// Subpixel position (`[x * 4, y * 4]` in virtual-desktop quarter-pixels) for smooth
    /// 240 Hz gliding of the pre-drag corner viewfinder. `None` uses `corner`.
    pub pos_qpx: Option<[i32; 2]>,
    /// Detected interior direction of a start-corner snap (`[dir_x, dir_y]`, each `-1`, `0`,
    /// or `+1`), orienting the L-bracket to hug the element.
    pub dir: [i8; 2],
    /// Live pointer position while hovering near a snapped corner/edge so a subtle tether
    /// line visually links the native crosshair to the locked target.
    pub tether: Option<Point>,
}

impl SnapGuides {
    /// True when these guides preview a pre-drag start-corner snap (`corner == anchor`),
    /// rather than edges of an active selection rectangle.
    pub fn is_point(self) -> bool {
        self.corner == self.anchor
    }
}

/// The Text extractor's part of its overlay. With one, a rectangle's dashed
/// outline is 1 pixel wide, just outside its edge.
#[derive(Debug, Clone, Copy, Default)]
pub struct ExtractorView<'a> {
    /// The glow round the selection, while it shows; painted at the exit too, so it fades
    /// out with the dim.
    pub glow: Option<ExtractorGlow>,
    /// The selection's outline and handles show: not while it glows before its words show.
    pub marks: bool,
    /// The lines of the words found, once they show, and where the read picture's top-left
    /// lies (virtual-desktop pixels): the selection's inside dims but for a box round each
    /// line, and the words get no faint highlight of their own (a selection of them still
    /// does). Painted at the exit too.
    pub lines: Option<(&'a WordLines, Point)>,
}

/// How far a Text extractor line's undimmed box reaches past its words, in DIPs.
const LINE_BOX_PAD_DIP: f32 = 2.0;

/// The undimmed box round each line of `lines` (picture pixels, the picture's top-left at
/// `origin`) at `scale`, in whole pixels inside the selection `r`.
fn line_boxes(
    lines: &WordLines,
    origin: Point,
    r: Rect,
    scale: u32,
) -> impl Iterator<Item = Rect> + '_ {
    let pad = dip_to_px(LINE_BOX_PAD_DIP, scale) as f32;
    lines.bounds().filter_map(move |b| {
        let on_screen = RectF {
            left: b.left + origin.x as f32,
            top: b.top + origin.y as f32,
            right: b.right + origin.x as f32,
            bottom: b.bottom + origin.y as f32,
        };
        on_screen.grow(pad).whole_pixels().intersect(&r)
    })
}

/// The chips of the QR codes found ([`crate::qr_chip`]), in the acrylic look of the
/// flyouts.
#[derive(Debug, Clone, Copy, Hash)]
pub struct ChipsView<'a> {
    /// The chips, in virtual-desktop pixels, painted in order.
    pub chips: &'a [Chip],
    /// The chip button under the pointer, which looks hovered.
    pub hovered: Option<ControlId>,
    /// The code of the chip under the pointer, in virtual-desktop pixels: outlined in the
    /// accent colour, 2 DIPs just outside it.
    pub outline: Option<Rect>,
}

/// The width of a hovered chip's code outline, in DIPs.
const CODE_OUTLINE_DIP: f32 = 2.0;

/// Recognised words over the overlay's selection ([`crate::paint_text_layer_faded`]): a faint
/// highlight over each, a stronger one over those selected.
#[derive(Debug, Clone, Copy)]
pub struct TextView<'a> {
    /// The words, in the read picture's pixels.
    pub words: &'a Recognised,
    /// Their lines ([`WordLines::of`] them): a change of the selection alone repaints only
    /// the lines it changes.
    pub lines: &'a Arc<WordLines>,
    /// The selected words, first and last, inclusive.
    pub selected: Option<(WordIndex, WordIndex)>,
    /// The word under the pointer, if any.
    pub hovered: Option<WordIndex>,
    /// Where the read picture's top-left lies, in virtual-desktop pixels.
    pub origin: Point,
    /// Changes whenever the words or their selection may have: compare two to tell
    /// whether to repaint.
    pub revision: u64,
}

/// A drawing on the overlay. Its coordinates are virtual-desktop pixels (the document's
/// canvas is the whole desktop), and it shows only inside the selection's bounds: it stays
/// where it is on the screen when the selection changes.
#[derive(Debug, Clone, Copy)]
pub struct DrawingView<'a> {
    /// The objects.
    pub doc: &'a Document,
    /// Transient caption frame geometry and opacity. Contains no text.
    pub caption_frame: Option<(&'a snip_draw::TextBox, f32)>,
    /// What is being drawn or moved, on top ([`snip_draw::ToolState::in_progress`]).
    pub in_progress: Option<&'a Object>,
    /// The object being moved, left out ([`snip_draw::ToolState::hidden`]).
    pub hidden: Option<ObjectId>,
    /// The selected shape as it shows now, which gets its frame and handles.
    pub selected: Option<&'a Object>,
    /// Picture pixels to a DIP, which places the rotation handle as the tools place it
    /// ([`snip_draw::ToolState::handle_scale`]).
    pub handle_scale: f32,
    /// Changes whenever anything above may have: compare two to tell whether to repaint.
    pub revision: u64,
    /// The pixels the drawing changed since the frame the target shows was painted, in a
    /// few rectangles (the caller keeps them per target, [`snip_geometry::add_part`]);
    /// `None` when unknown: all of it is painted again.
    pub dirty: Option<&'a [Rect]>,
}

/// How far a selected shape's frame and handles reach past its bounds, in DIPs, with
/// room ([`paint_selection_frame`]: a 3 px gap, handles 5 DIPs round with a 2 DIP ring).
pub const FRAME_REACH_PX: f32 = 12.0;

// The selection's look follows Snipping Tool's "Selection look" row
// (a photo of Snipping Tool): white in dark and light mode alike.
/// Width of the selection's dashed white outline, in DIPs.
const OUTLINE_DIP: f32 = 2.0;
/// The outline's dashes and gaps, in units of its width: 6 and 4 DIPs.
const OUTLINE_DASHES: Dashes = Dashes {
    dash: 3.0,
    gap: 2.0,
    offset: 0.0,
};
/// Width of the faint dark edge around the white marks, so they show on white too, in DIPs.
const HALO_DIP: f32 = 1.0;
const HALO: [u8; 4] = [0, 0, 0, 0x59];
/// The Text extractor's outline: 1 pixel wide, its dashes and gaps as long as the outline's
/// (6 and 4 DIPs).
const THIN_DASH_DIP: f32 = OUTLINE_DIP * 3.0;
const THIN_GAP_DIP: f32 = OUTLINE_DIP * 2.0;
/// Thickness of a corner bracket, in DIPs.
const BRACKET_DIP: f32 = 4.0;
/// Length of each arm of a corner bracket, from the corner to its rounded end, in DIPs.
const BRACKET_ARM_DIP: f32 = 20.0;
/// Thickness of a feathered magnetic snap hairline tail, in DIPs.
const SNAP_TAIL_WIDTH_DIP: f32 = 1.0;
/// Length of the feathered magnetic snap hairline extending past the active snapped corner, in DIPs.
const SNAP_TAIL_ACTIVE_DIP: f32 = 58.0;
/// Length of the subtle feathered hairline extending past the anchor end of a snapped edge, in DIPs.
const SNAP_TAIL_ANCHOR_DIP: f32 = 30.0;
/// Maximum outer radius of the soft accent bloom along a snapped edge, in DIPs.
const SNAP_BLOOM_REACH_DIP: f32 = 6.0;
/// Radius of the pinpoint corner-lock dot when both X and Y snap during a fresh drag, in DIPs.
const SNAP_DOT_DIP: f32 = 2.5;
/// The outline pulse: a soft white
/// glow just outside the selection's outline, at its peak a 1-DIP ring at 50 % white over
/// 10- and 26-DIP blurs (CSS, standard deviations 5 and 13) spread by 2 and 6 DIPs at 42 %
/// and 16 %. White in both themes: the dim under it is the same black in both. Each layer:
/// spread, standard deviation and alpha, in DIPs.
const GLOW_LAYERS: [(f32, f32, f32); 2] = [(2.0, 5.0, 0.42), (6.0, 13.0, 0.16)];
const GLOW_RING_DIP: f32 = 1.0;
const GLOW_RING_ALPHA: f32 = 0.5;
/// How far the glow reaches past the selection's edge, in DIPs: the wider blur's spread and
/// three standard deviations, where it has faded to nothing.
const GLOW_REACH_DIP: f32 = 6.0 + 3.0 * 13.0;
/// The distances from the edge, in DIPs, where the glow's gradient takes its value: close
/// together where it changes fast. The ring ends at 1.
const GLOW_SAMPLES_DIP: [f32; 17] = [
    0.0, 0.99, 1.0, 2.0, 3.0, 4.5, 6.0, 8.0, 10.0, 12.5, 15.0, 18.0, 22.0, 26.0, 31.0, 37.0, 45.0,
];
/// How many strokes make the glow round a freeform shape (each costs a stroke of its whole
/// outline per frame of the pulse).
const GLOW_BANDS: usize = 6;
/// Length of a side handle along its side, in DIPs.
const PILL_LENGTH_DIP: f32 = 24.0;
/// Thickness of a side handle, in DIPs.
const PILL_DIP: f32 = 5.0;
/// Least room between a side handle and the corner brackets; on shorter sides it is left
/// out. In DIPs.
const PILL_ROOM_DIP: f32 = 4.0;
/// How far the outer cutout lift shadow reaches outside the selection's edge, in DIPs.
const CUTOUT_SHADOW_REACH_DIP: f32 = 14.0;
/// Smooth outer cutout lift shadow falloff stops `(distance_share, alpha)` in [`DIM_RGB`].
const CUTOUT_SHADOW_STOPS: [(f32, f32); 6] = [
    (0.0, 0.36),
    (0.12, 0.27),
    (0.28, 0.17),
    (0.50, 0.08),
    (0.75, 0.025),
    (1.0, 0.0),
];
/// How many stroked bands make the outer cutout lift shadow round a freeform shape.
const CUTOUT_SHADOW_BANDS: usize = 4;
/// Space between the selection and its size label, in DIPs.
const LABEL_GAP_DIP: f32 = 8.0;
const WHITE: [u8; 4] = [0xff, 0xff, 0xff, 0xff];

/// Whether Quick markup drawings and Scan text highlights belong on the compositor underlay
/// layer (`Layers::underlay`, strictly below the dim bands and `SelectionLine`) rather than
/// on `marks`. Only Text extractor's settled `lines` view stays on `marks`, where its
/// interior dim, line boxes, word highlights, and static thin frame paint together in order.
pub(crate) fn underlay_owns_markup(extractor: Option<&ExtractorView<'_>>) -> bool {
    extractor.is_none_or(|e| e.lines.is_none())
}

/// Per-frame precomputed underlay state, built once across all dirty parts of a frame.
pub(crate) struct UnderlayPrep<'a> {
    clip: Option<Rect>,
    drawing: Option<PaintList<'a>>,
}

impl<'a> UnderlayPrep<'a> {
    pub(crate) fn new(view: &OverlayView<'a>, parts: Option<&[Rect]>) -> UnderlayPrep<'a> {
        if view.exiting || !underlay_owns_markup(view.markup.extractor.as_ref()) {
            return UnderlayPrep {
                clip: None,
                drawing: None,
            };
        }
        let shape = Shape::of(view.selection);
        let clip = drawing_clip(&shape);
        let drawing = clip.and_then(|clip| {
            let d = view.markup.drawing?;
            if let Some(parts) = parts
                && !parts.iter().any(|a| a.intersect(&clip).is_some())
            {
                return None;
            }
            Some(
                paint_list(d.doc, d.in_progress, d.hidden)
                    .within(clip)
                    .selection(view.selection.region()),
            )
        });
        UnderlayPrep { clip, drawing }
    }
}

/// Per-frame precomputed selection geometry and drawing order, hoisted outside the
/// dirty-rectangle loop in [`paint_marks_parts`] so freeform polygons and drawing lists
/// are built once per frame rather than once per dirty part.
struct FramePrep<'a> {
    moving: SelectionMotion,
    shape: Shape<'a>,
    hole: Hole,
    fallback: Option<FallbackPaint>,
    drawing: Option<PaintList<'a>>,
}

impl<'a> FramePrep<'a> {
    /// With `marks`, for the marks layer ([`marks_shape`]); otherwise for the whole
    /// overlay, whose dim follows the light ([`paint_overlay`]).
    fn new(view: &OverlayView<'a>, parts: Option<&[Rect]>, marks: bool) -> FramePrep<'a> {
        let moving = marks_motion(view.motion.marks, view.markup.extractor.is_some());
        let shape = if marks {
            marks_shape(view, &moving)
        } else {
            Shape::of(view.selection).lit(&moving)
        };
        let hole = shape.hole();
        let fallback = (marks && view.markup.selection_on_marks)
            .then(|| FallbackPaint::of(view, &shape, &moving));
        let paint_drawing_here = !marks || !underlay_owns_markup(view.markup.extractor.as_ref());
        let drawing = (paint_drawing_here && !view.exiting)
            .then(|| {
                let d = view.markup.drawing?;
                let clip = drawing_clip(&shape)?;
                if let Some(parts) = parts
                    && !parts.iter().any(|a| a.intersect(&clip).is_some())
                {
                    return None;
                }
                Some(
                    paint_list(d.doc, d.in_progress, d.hidden)
                        .within(clip)
                        .selection(view.selection.region()),
                )
            })
            .flatten();
        FramePrep {
            moving,
            shape,
            hole,
            fallback,
            drawing,
        }
    }
}

/// Paints one monitor's part of the overlay, in virtual-desktop coordinates (move the
/// painter with [`Painter::translate`] for a window at the monitor's position).
///
/// `frozen_part` is that monitor's frozen picture, drawn unchanged over `view.monitor`.
/// Outside the selection (or the shape being drawn, or the window under the pointer) it is
/// darkened by `view.dim`. A selection gets a dashed white outline; a selected rectangle
/// also gets white corner brackets and side handles. The size label sits above the selection's top-left corner, or
/// inside it when there is no room. In Window mode with no window to pick, a message sits
/// under the capture bar. The bar and the strip are painted last, on top: acrylic over the
/// frozen picture with `view.transparency`, opaque without. With `view.exiting`, only the
/// frozen picture and the dim are painted.
///
/// This is the whole overlay as one picture. On screen it is composed of three layers
/// ([`paint_picture`], the compositor's dim in [`dim_bands`], [`paint_marks`]), which come
/// out as this.
pub fn paint_overlay(p: &mut Painter<'_>, frozen_part: &Image, view: &OverlayView<'_>) {
    let prep = FramePrep::new(view, None, false);
    paint_overlay_in(p, frozen_part, view, None, false, &prep);
}

/// Paints the compositor's hint over an offscreen [`paint_overlay`] picture.
#[cfg(feature = "test-support")]
pub fn paint_overlay_hint(
    p: &mut Painter<'_>,
    frozen_part: &Image,
    view: &OverlayView<'_>,
    hint: &Tooltip,
) {
    let (hole, _) = marks_hole(
        view.selection,
        &view.motion.marks,
        view.markup.extractor.is_some(),
    );
    let under = overlay_under(frozen_part, view, view.dim, hole.points());
    crate::controls::paint_hint_in(
        p,
        hint,
        hint.rect,
        view.dark,
        view.accent,
        view.bar.scale_percent,
        1.0,
        view.backdrop,
        view.transparency.then_some(&under),
        false,
    );
}

/// Paints one monitor's compositor underlay layer (`Layers::underlay`, directly above the
/// frozen picture and below the dim bands and `SelectionLine`): Scan text highlights and
/// Quick markup drawings, clipped to the active selection. Transparent elsewhere (and empty
/// for Text extractor's settled `lines` view, which paints over its interior dim on `marks`).
pub fn paint_underlay(p: &mut Painter<'_>, frozen_part: &Image, view: &OverlayView<'_>) {
    let prep = UnderlayPrep::new(view, None);
    paint_underlay_in(p, frozen_part, view, None, &prep);
}

/// Paints only `parts` of one monitor's underlay layer (virtual-desktop pixels), each clipped
/// on its own, leaving every other pixel of the target as it was.
pub fn paint_underlay_parts(
    p: &mut Painter<'_>,
    frozen_part: &Image,
    view: &OverlayView<'_>,
    parts: &[Rect],
) {
    if parts.is_empty() {
        return;
    }
    let prep = UnderlayPrep::new(view, Some(parts));
    for part in parts {
        p.clip(RectF::from(*part), |p| {
            paint_underlay_in(p, frozen_part, view, Some(*part), &prep);
        });
    }
}

fn paint_words(p: &mut Painter<'_>, view: &OverlayView<'_>, faint: bool) {
    let place = |origin: Point| ViewTransform {
        scale: 1.0,
        offset: PointF {
            x: origin.x as f32,
            y: origin.y as f32,
        },
    };
    if let Some((g, opacity)) = &view.motion.words_ghost {
        let at = place(g.origin);
        let (words, accent) = (&*g.words, view.accent);
        paint_text_highlights(
            p, words, &g.lines, g.selected, g.hovered, at, accent, faint, *opacity,
        );
    }
    if let Some(t) = &view.markup.text {
        let opacity = view.motion.words_fade.unwrap_or(1.0);
        let at = place(t.origin);
        let accent = view.accent;
        paint_text_highlights(
            p, t.words, t.lines, t.selected, t.hovered, at, accent, faint, opacity,
        );
    }
}

/// Paints the underlay with a precomputed [`UnderlayPrep`]. When given, `only` is an
/// already-clipped dirty part in virtual-desktop pixels.
pub(crate) fn paint_underlay_in(
    p: &mut Painter<'_>,
    frozen_part: &Image,
    view: &OverlayView<'_>,
    only: Option<Rect>,
    prep: &UnderlayPrep<'_>,
) {
    p.clear([0, 0, 0, 0]);
    let Some(clip) = prep.clip else {
        return;
    };
    let Some(area) = only.map_or(Some(clip), |a| a.intersect(&clip)) else {
        return;
    };
    let at = Point {
        x: view.monitor.left,
        y: view.monitor.top,
    };
    p.clip(RectF::from(area), |p| {
        paint_words(p, view, true);
        if let (Some(d), Some(list)) = (&view.markup.drawing, prep.drawing.as_ref()) {
            let backing = Backing {
                image: frozen_part,
                origin: at,
            };
            paint_drawing(p, d, list, &backing, area, view.accent, view.dark);
        }
    });
}

/// The top layer of one monitor's overlay window, transparent but for what lies over the
/// dim: the selection's marks, the size label, the Window-mode message and the bars (whose
/// acrylic still shows the frozen picture dimmed by `view.dim` around the hole). The dim of
/// a selected freeform shape is painted here too, at `view.dim` ([`dim_bands`]). Composed
/// over [`paint_picture`], [`paint_underlay`], the dim of [`dim_bands`], and the selection
/// line, it shows what [`paint_overlay`] paints. With `view.exiting`, only that freeform dim.
pub fn paint_marks(p: &mut Painter<'_>, frozen_part: &Image, view: &OverlayView<'_>) {
    let prep = FramePrep::new(view, None, true);
    paint_overlay_in(p, frozen_part, view, None, true, &prep);
}

/// [`paint_overlay`], for the pixels of `only` (all of them when `None`): what lies wholly
/// outside it is not drawn at all, so a part costs what it shows, not the whole frame.
/// Paints the same pixels inside `only` as [`paint_overlay`]; outside it, some of them.
/// With `marks_only`, [`paint_marks`] instead: the part is cleared, and the picture and the
/// compositor's dim left out.
fn paint_overlay_in(
    p: &mut Painter<'_>,
    frozen_part: &Image,
    view: &OverlayView<'_>,
    only: Option<Rect>,
    marks_only: bool,
    prep: &FramePrep<'_>,
) {
    let touches = |r: Rect| only.is_none_or(|a| a.intersect(&r).is_some());
    let monitor = RectF::from(view.monitor);
    let size = frozen_part.size();
    let whole = Rect {
        left: 0,
        top: 0,
        right: i32::try_from(size.w).unwrap_or(i32::MAX),
        bottom: i32::try_from(size.h).unwrap_or(i32::MAX),
    };
    // The picture is drawn pixel for pixel, so a part of it can be copied on its own.
    let under = overlay_under(frozen_part, view, view.dim, prep.hole.points());
    let at = under.origin;
    let src = match only {
        Some(a) => a.translate(-at.x, -at.y).intersect(&whole),
        None => Some(whole),
    };
    if marks_only {
        // Within the part's clip, when painting by parts.
        p.clear([0, 0, 0, 0]);
    } else if let Some(src) = src {
        p.bitmap(frozen_part, src, RectF::from(src.translate(at.x, at.y)));
    }

    let scale = view.bar.scale_percent;
    let extractor = view.markup.extractor.as_ref();
    let (moving, shape, hole) = (prep.moving, &prep.shape, &prep.hole);
    let edge = vignette_edge(view.dim, view.dark);
    // A selected freeform shape, painted by parts: a part its outline does not come near
    // shows none of the outline's marks, and the dim round the shape all over it or not at
    // all, so the shape's polygon (every point of it, for each part of each frame) is not
    // made or filled for it. Most parts are such: a bar's button, a stroke drawn inside.
    let away = match (shape, only) {
        (Shape::Path(..), Some(a)) => {
            clear_of_outline(hole.points(), RectF::from(a), path_marks_reach(scale))
        }
        _ => None,
    };
    // The Text extractor's words shown: the inside dims but for a box round each line, the
    // picture as it is there (cleared on the marks layer, over the compositor's hole).
    let lines = extractor.and_then(|e| e.lines);
    if let (Some((lines, origin)), Shape::Rect(r, _)) = (lines, shape)
        && touches(*r)
    {
        let alpha = dim_alpha(view.dim);
        if alpha > 0 {
            p.fill_vignette_rect(monitor, RectF::from(*r), view.dim, edge);
            for b in line_boxes(lines, origin, *r, scale).filter(|b| touches(*b)) {
                p.clip(RectF::from(b), |p| {
                    if marks_only {
                        p.clear([0, 0, 0, 0]);
                    } else if let Some(src) = b.translate(-at.x, -at.y).intersect(&whole) {
                        p.bitmap(frozen_part, src, RectF::from(src.translate(at.x, at.y)));
                    }
                });
            }
        }
    }
    // Scan text's highlights lie on the picture: under the drawing, the dim and the bars.
    // They fade in and out ([`crate::TIP`]); those that went fade out under the ones shown.
    // On `marks` they paint only for Text extractor's settled `lines` view; otherwise
    // `Layers::underlay` owns them below `SelectionLine`.
    let paint_markup_here = !marks_only || !underlay_owns_markup(extractor);
    if paint_markup_here
        && !view.exiting
        && let Some(clip) = drawing_clip(shape)
        && let Some(area) = only.map_or(Some(clip), |a| a.intersect(&clip))
    {
        let faint = lines.is_none();
        p.clip(RectF::from(area), |p| {
            paint_words(p, view, faint);
        });
    }
    // The drawing goes under the dim: a selected freeform shape's painted dim covers what
    // lies outside the shape, as on the picture; a rectangle's hole is the clip itself.
    if paint_markup_here
        && !view.exiting
        && let (Some(d), Some(list), Some(clip)) = (
            &view.markup.drawing,
            prep.drawing.as_ref(),
            drawing_clip(shape),
        )
        && let Some(area) = only.map_or(Some(clip), |a| a.intersect(&clip))
    {
        let backing = Backing {
            image: frozen_part,
            origin: at,
        };
        p.clip(RectF::from(area), |p| {
            paint_drawing(p, d, list, &backing, area, view.accent, view.dark);
        });
    }
    let alpha = dim_alpha(view.dim);
    if alpha > 0 && (!marks_only || dim_painted(shape, view.markup.selection_on_marks)) {
        let (dim_hole, light_cover) = match prep.fallback {
            Some(fb) => (fb.dim_hole, fb.light_cover),
            None if !marks_only => {
                let fb = FallbackPaint::of(view, shape, &moving);
                (fb.dim_hole, fb.light_cover)
            }
            None => (shape.dim_hole(&moving), None),
        };
        match dim_hole {
            Some(r) => {
                p.fill_vignette_around(monitor, RectF::from(r), view.dim, edge);
                // The light coming in or going: the cover of dim over it.
                if let Some((rect, opacity_bits)) = light_cover {
                    let k = f32::from_bits(opacity_bits);
                    p.fill_vignette_rect(monitor, RectF::from(rect), view.dim * k, edge * k);
                }
            }
            None => {
                // A freeform shape just closed: its inside lights up.
                let still = match (shape, moving.closing) {
                    (Shape::Path(..), Some((_, lit))) => {
                        (f32::from(alpha) * (1.0 - lit)).round() as u8
                    }
                    _ => 0,
                };
                match (away, only) {
                    // All of the part outside the shape: the dim as a rectangle.
                    (Some(false), Some(a)) => {
                        if let Some(a) = a.intersect(&view.monitor) {
                            p.fill_vignette_rect(monitor, RectF::from(a), view.dim, edge);
                        }
                    }
                    // All of it inside: no dim, but what is left of it after closing.
                    (Some(true), Some(a)) => {
                        if still > 0 {
                            p.fill_rect(RectF::from(a), dim_bgra(still));
                        }
                    }
                    _ => {
                        p.fill_vignette_with_hole(monitor, hole.points(), view.dim, edge);
                        if still > 0 {
                            p.fill_polygon(hole.points(), dim_bgra(still));
                        }
                    }
                }
            }
        }
    }
    // The Text extractor's glow, over the dim just outside the selection.
    let glow = |p: &mut Painter<'_>| {
        let g = extractor.and_then(|e| e.glow.as_ref());
        if let (Some(g), Shape::Rect(r, _)) = (g.or(view.markup.scan_glow.as_ref()), shape)
            && touches(grow_px(*r, glow_reach_px(scale)))
        {
            paint_extractor_glow(p, *r, g, scale);
        }
    };
    let under = view.transparency.then_some(&under);
    let paint_leaving_toolbar = |p: &mut Painter<'_>| {
        if let Some((ghost, e)) = &view.motion.toolbar_ghost
            && e.opacity > 0.0
        {
            let reach = grow_px(ghost.rect, dip_to_px(BAR_REACH_DIP, ghost.scale_percent));
            if touches(reach) {
                let dy = toolbar_offset(ghost, drawing_clip(shape), e.slide);
                p.translate(0.0, dy, |p| {
                    p.opacity_within(RectF::from(reach), e.opacity, |p| {
                        paint_bar_moving(
                            p,
                            ghost,
                            view.dark,
                            view.accent,
                            None,
                            &Motion::SETTLED,
                            view.backdrop,
                            under,
                        );
                    });
                });
            }
        }
    };
    if view.exiting {
        glow(p);
        // During a recording hand-off, smoothly retract and fade the selection's brackets,
        // side pills and dashed border right as the 2-DIP accent recording border fades in.
        // On the marks layer, the compositor's selection line owns this fade unless fallback
        // painted the selection frame on marks (`view.markup.selection_on_marks`).
        let exiting_frame = if let Some(fb) = prep.fallback {
            fb.frame
        } else if !marks_only {
            match *shape {
                Shape::Rect(r, handles) => Some((r, handles)),
                _ => None,
            }
        } else {
            None
        };
        if let Some(fade) = view.motion.exiting_marks_fade
            && fade > 0.0
            && let Some((r, handles)) = exiting_frame
            && touches(grow_px(r, marks_reach(scale)))
        {
            if handles {
                paint_selection_marks(p, r, scale, 0.35 + 0.65 * fade, fade);
            } else {
                let marks = selection_marks_style(scale, false);
                let line = selection_outline_line(r, marks.width, false);
                let look = Outline {
                    opacity: fade,
                    ..Outline::DASHED
                };
                marks.outline(p, line, look);
            }
        }
        // A bar fading out during a held exit (the Text extractor's bar while its toast
        // enters, or the capture bar during the recording hand-off: [`crate::QUICK_LEAVE`]).
        if let Some((ghost, e)) = &view.motion.bar_ghost
            && e.opacity > 0.0
        {
            let reach = grow_px(ghost.rect, dip_to_px(BAR_REACH_DIP, ghost.scale_percent));
            if touches(reach) {
                crate::controls::paint::bar_appearing_within(
                    p,
                    Some(RectF::from(reach)),
                    ghost.scale_percent,
                    Some(*e),
                    |p| {
                        let settled = Motion::SETTLED;
                        let (dark, accent) = (view.dark, view.accent);
                        paint_bar_moving(
                            p,
                            ghost,
                            dark,
                            accent,
                            None,
                            &settled,
                            view.backdrop,
                            under,
                        );
                    },
                );
            }
        }
        // Combined capture mode's standing mark-up toolbar morphing smoothly into the
        // counting record bar's exact rectangle.
        if let Some(morph) = &view.motion.record_morph {
            let reach = dip_to_px(BAR_REACH_DIP, morph.to.scale_percent);
            if touches(grow_px(morph.panel().whole_pixels(), reach)) {
                paint_record_morph(p, morph, view.dark, view.accent, view.backdrop, under);
            }
        }
        paint_leaving_toolbar(p);
        return;
    }

    let px = |dip: f32| dip_to_px(dip, scale) as f32;
    let accent = view.accent;
    let thin = extractor.is_some();
    let marks = selection_marks_style(scale, thin);
    let marks_hidden = extractor.is_some_and(|e| !e.marks);
    // Where the marks are: none over a window, whose line is the compositor's zone line
    // ([`crate::ZoneLine`]).
    let marks_at = match shape {
        Shape::Window(_) => None,
        _ => shape.bounds(),
    };
    let marks_touch = match (marks_at, only) {
        (None, _) => false,
        (Some(_), None) => true,
        (Some(r), Some(a)) => {
            let snap_extra = if view.markup.snap_guides.is_some_and(|g| !g.is_point()) {
                dip_to_px(SNAP_BLOOM_REACH_DIP, scale) + 2
            } else {
                0
            };
            let out_reach = marks_reach(scale) + snap_extra;
            let in_reach = marks_inner_reach(scale) + snap_extra;
            let deep_inside = matches!(shape, Shape::Rect(..) | Shape::Window(_))
                && grow_px(r, -in_reach).union(&a) == grow_px(r, -in_reach);
            touches(grow_px(r, out_reach)) && !deep_inside
        }
    };
    match shape {
        _ if !marks_touch || marks_hidden => {}
        Shape::Rect(r, handles) => {
            let frame = if let Some(fb) = prep.fallback {
                fb.frame
            } else if !marks_only || extractor.is_some_and(|e| e.lines.is_some()) {
                Some((*r, *handles))
            } else {
                None
            };
            if let Some((r, handles)) = frame {
                // The Text extractor's thin outline lies just outside the edge.
                let line = selection_outline_line(r, marks.width, thin);
                paint_cutout_shadow(p, r, scale, view.dim, view.dark);
                if handles {
                    let snap = view
                        .markup
                        .snap_guides
                        .filter(|g| !g.is_point() && g.fade > 0)
                        .map(|g| (r, g, accent));
                    paint_frame(p, line, &marks, &px, FrameLook::of(&moving), snap);
                } else {
                    marks.outline(p, line, Outline::DASHED);
                }
            }
        }
        // Over a window, the line is the compositor's zone line, and nothing of it is drawn
        // here: it has one drawer ([`crate::ZoneLine`]).
        Shape::Window(_) => {}
        // The outline passes nowhere near this part: its shadow and its line paint nothing
        // in it.
        Shape::Path(..) if away.is_some() => {}
        // The hole's polygon is the shape's outline; just closed, its closing stretch runs
        // from the last point towards the first.
        Shape::Path(..) => {
            let shadow_opacity = if view.dim > 0.0 {
                (view.dim / dim_for_theme(view.dark)).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let shadow_reach = dip_to_px(CUTOUT_SHADOW_REACH_DIP, scale);
            let lit = moving.closing.map_or(1.0, |(_, lit)| lit);
            if shadow_opacity > 0.0 && lit > 0.0 {
                paint_cutout_shadow_polygon(
                    p,
                    hole.points(),
                    shadow_reach as f32,
                    shadow_opacity * lit,
                );
            }
            match moving.closing {
                Some((close, _)) if close < 1.0 => {
                    let points = hole.points();
                    if let (Some(first), Some(last)) = (points.first(), points.last()) {
                        let end = PointF {
                            x: last.x + (first.x - last.x) * close,
                            y: last.y + (first.y - last.y) * close,
                        };
                        let mut line = Vec::with_capacity(points.len() + 1);
                        line.extend_from_slice(points);
                        line.push(end);
                        marks.path(p, &line, false);
                    }
                }
                _ => marks.path(p, hole.points(), true),
            }
        }
        Shape::Drawing(points, _) => {
            // While the shape is drawn, a frame repaints its new end: when one stretch of
            // the line reaches the part, only that stretch is stroked, so a frame costs
            // what it changes, not the whole line. Where the line comes back across the
            // part, the whole line is stroked (clipped): stretches stroked one by one
            // would blend their edges twice where they overlap, which the whole line,
            // one shape, does not.
            let stretch = only.map(|a| drawing_runs(points, a, marks.path_reach()));
            match stretch.as_deref() {
                Some([]) => {}
                Some([(r, before)]) => {
                    let slice = &points[r.clone()];
                    if slice.len() <= 64 {
                        let mut buf = [PointF::default(); 64];
                        for (dst, q) in buf.iter_mut().zip(slice) {
                            *dst = centre(*q);
                        }
                        marks.path_stretch(p, &buf[..slice.len()], *before);
                    } else {
                        let line: Vec<PointF> = slice.iter().map(|q| centre(*q)).collect();
                        marks.path_stretch(p, &line, *before);
                    }
                }
                _ => {
                    if points.len() <= 64 {
                        let mut buf = [PointF::default(); 64];
                        for (dst, q) in buf.iter_mut().zip(points.iter()) {
                            *dst = centre(*q);
                        }
                        marks.path(p, &buf[..points.len()], false);
                    } else {
                        let points: Vec<PointF> = points.iter().map(|q| centre(*q)).collect();
                        marks.path(p, &points, false);
                    }
                }
            }
        }
        Shape::None => {}
    }
    if !marks_hidden && let Some(guides) = view.markup.snap_guides {
        if guides.is_point() {
            if snap_point_area(guides, scale).is_some_and(touches) {
                paint_snap_point(p, guides, accent, &px);
            }
        } else if let Shape::Rect(r, handles) = shape
            && snap_guides_area(*r, guides, scale).is_some_and(touches)
        {
            paint_snap_tails(p, *r, guides, accent, &px);
            if !*handles {
                paint_snap_edges(p, *r, false, guides, accent, &px);
            }
        }
    }
    // Marks that went fade out where they were.
    if let Some((ghost, opacity)) = moving.ghost
        && !marks_hidden
    {
        let at = ghost.rect();
        let reach = marks_reach(scale);
        if touches(grow_px(at.whole_pixels(), reach)) {
            let line = inset(at, marks.width / 2.0);
            match ghost {
                MarksGhost::Handles(_) => {
                    let look = FrameLook {
                        outline: None,
                        grow: 1.0,
                        handles: opacity,
                    };
                    paint_frame(p, line, &marks, &px, look, None);
                }
                MarksGhost::Selection(_) => {
                    p.opacity_within(at.grow(reach as f32), opacity, |p| {
                        paint_frame(p, line, &marks, &px, FrameLook::SETTLED, None);
                    });
                }
            }
        }
    }
    if let Some(strength) = view.motion.border_flash
        && strength > 0.0
        && shape
            .bounds()
            .is_some_and(|r| touches(grow_px(r, glow_reach(scale))))
        // Along a freeform shape's outline, it reaches no part the outline stays clear of.
        && !(matches!(shape, Shape::Path(..))
            && only.is_some_and(|a| {
                let reach = glow_reach(scale) as f32 + 1.0;
                clear_of_outline(hole.points(), RectF::from(a), reach).is_some()
            }))
    {
        paint_glow(p, shape, hole, scale, strength);
    }
    glow(p);

    if let Some((text, r)) = size_label_rect(view, shape)
        && touches(label_area(r))
    {
        match view.markup.label_fade {
            Some(o) if o <= 0.0 => {}
            Some(o) if o < 1.0 => {
                let area = RectF::from(label_area(r));
                p.opacity_within(area, o, |p| {
                    paint_passing_label(p, text, r, view.dark, scale)
                });
            }
            _ => paint_passing_label(p, text, r, view.dark, scale),
        }
    }

    let magnifier = view
        .markup
        .magnifier
        .filter(|m| touches(m.magnifier.area()));
    let lens = view.markup.lens.filter(|l| touches(l.lens.area()));
    // QR chips that went fade out ([`crate::TIP`]), under those shown.
    for (chip, opacity) in &view.motion.chips_ghost {
        if touches(chip_area(chip)) {
            let bounds = RectF::from(chip_area(chip));
            p.opacity_within(bounds, *opacity, |p| {
                let fades = &view.motion.copy_fades;
                let (dark, backdrop) = (view.dark, view.backdrop);
                paint_chip_in(p, chip, None, dark, accent, backdrop, under, fades);
            });
        }
    }
    if let Some(c) = &view.markup.chips {
        if let Some(code) = c.outline.filter(|_| !c.chips.is_empty())
            && touches(outline_area(code, scale))
        {
            let w = px(CODE_OUTLINE_DIP).max(1.0);
            p.stroke_rect(RectF::from(code).grow(w / 2.0), w, accent);
        }
        // A returning chip fades in on its own. Its neighbours stay opaque.
        for chip in c.chips.iter().filter(|chip| touches(chip_area(chip))) {
            let fade = chip_opacity(view.motion, chip);
            let paint = |p: &mut Painter<'_>| {
                let fades = &view.motion.copy_fades;
                let (dark, backdrop) = (view.dark, view.backdrop);
                paint_chip_in(p, chip, c.hovered, dark, accent, backdrop, under, fades);
            };
            match fade {
                Some(o) if o <= 0.0 => {}
                Some(o) if o < 1.0 => p.opacity_within(RectF::from(chip_area(chip)), o, paint),
                _ => paint(p),
            }
        }
    }
    // A message's toast and the lasting notice, under the bars: each comes out from
    // under its bar.
    for t in [view.markup.notice, view.markup.toast]
        .into_iter()
        .flatten()
        .filter(|t| touches(t.area()))
    {
        paint_bar_toast_in(p, &t, view.dark, view.backdrop, under);
    }
    let m = view.motion;
    let bar_reach = dip_to_px(BAR_REACH_DIP, view.bar.scale_percent);
    let main_bar_touches = (!m.bar_away
        && (touches(grow_px(
            m.bar_morph
                .as_ref()
                .filter(|mo| mo.of(view.bar))
                .map_or(view.bar.rect, |mo| mo.panel(view.bar).whole_pixels()),
            bar_reach,
        )) || (view.bar.menu_open() && touches(grow_px(view.bar.menu.rect, bar_reach)))))
        || m.menu_ghost
            .as_ref()
            .is_some_and(|(g, _)| touches(grow_px(g.rect, bar_reach)))
        || m.bar_ghost
            .as_ref()
            .is_some_and(|(g, _)| touches(grow_px(g.rect, bar_reach)));
    if main_bar_touches {
        paint_main_bar(
            p,
            view.bar,
            view.dark,
            accent,
            view.focus,
            m,
            view.backdrop,
            under,
        );
    }
    paint_leaving_toolbar(p);
    if let Some(strip) = view.strip {
        let strip_reach = dip_to_px(BAR_REACH_DIP, strip.scale_percent);
        if let Some(morph) = &m.toolbar_morph {
            if touches(grow_px(morph.panel(strip).whole_pixels(), strip_reach)) {
                paint_strip_morph(p, morph, strip, view.dark, accent, view.backdrop, under);
            }
        } else if touches(grow_px(strip.rect, strip_reach)) {
            // The toolbar only blends its buttons; it has no menu to reveal, so the same motion
            // serves. While it enters it fades in and slides from the selection's side; its
            // acrylic is made where it ends and moves with it.
            let paint = |p: &mut Painter<'_>| {
                paint_bar_moving(
                    p,
                    strip,
                    view.dark,
                    accent,
                    view.focus,
                    m,
                    view.backdrop,
                    under,
                );
            };
            match m.toolbar_entrance {
                Some(e) if e.opacity <= 0.0 => {}
                Some(e) => {
                    let dy = toolbar_offset(strip, drawing_clip(shape), e.slide);
                    let reach = RectF::from(grow_px(strip.rect, strip_reach));
                    p.translate(0.0, dy, |p| p.opacity_within(reach, e.opacity, paint));
                }
                None => paint(p),
            }
        }
    }
    if let Some(strip) = view.markup.pinned_format
        && touches(grow_px(
            strip.rect,
            dip_to_px(BAR_REACH_DIP, strip.scale_percent),
        ))
    {
        paint_flyout_in(
            p,
            strip,
            view.dark,
            accent,
            None,
            &Motion::SETTLED,
            view.backdrop,
            under,
        );
    }
    // A flyout that closed fades out and slides back, under the one open.
    if let Some((f, a)) = &m.flyout_ghost
        && touches(grow_px(f.rect, dip_to_px(BAR_REACH_DIP, f.scale_percent)))
    {
        let ghost = Motion::flyout_appearing(*a);
        paint_flyout_in(p, f, view.dark, accent, None, &ghost, view.backdrop, under);
    }
    if let Some(f) = view.markup.flyout
        && touches(grow_px(f.rect, dip_to_px(BAR_REACH_DIP, f.scale_percent)))
    {
        paint_flyout_in(p, f, view.dark, accent, view.focus, m, view.backdrop, under);
    }
    if let Some(m) = magnifier {
        m.paint(p, view.dark, view.backdrop);
    }
    if let Some(l) = lens {
        l.paint(p, Some((frozen_part, at)), view.dark, view.backdrop);
    }
    // The access keys' tips fade in and out as a tooltip does.
    if let Some((tips, opacity)) = &m.key_tips_ghost
        && tips
            .area()
            .is_some_and(|a| touches(grow_px(a, dip_to_px(BAR_REACH_DIP, scale))))
    {
        paint_key_tips(p, tips, view.dark, *opacity, view.backdrop);
    }
    if let Some(tips) = view.markup.key_tips
        && tips
            .area()
            .is_some_and(|a| touches(grow_px(a, dip_to_px(BAR_REACH_DIP, scale))))
    {
        let opacity = m.key_tips_fade.unwrap_or(1.0);
        paint_key_tips(p, tips, view.dark, opacity, view.backdrop);
    }
    // A tooltip fades in and out ([`crate::TIP`]).
    if let Some((t, opacity)) = &m.tooltip_ghost
        && touches(grow_px(t.rect, dip_to_px(BAR_REACH_DIP, scale)))
    {
        paint_tooltip_with(p, t, view.dark, scale, *opacity, view.backdrop);
    }
    if let Some(t) = view.markup.tooltip
        && touches(grow_px(t.rect, dip_to_px(BAR_REACH_DIP, scale)))
    {
        let opacity = m.tooltip_fade.unwrap_or(1.0);
        paint_tooltip_with(p, t, view.dark, scale, opacity, view.backdrop);
    }
}

/// How far the toolbar `strip` is from where it ends, down, at `t` (0.0 to 1.0) into its
/// entrance: it comes from the side of the `selection` it stands beside, so it starts above
/// its place when it is below the selection, below it when above.
fn toolbar_offset(strip: &Bar, selection: Option<Rect>, t: f32) -> f32 {
    let slide = dip_to_px(TOOLBAR_SLIDE_DIP, strip.scale_percent) as f32;
    let away = (1.0 - t.clamp(0.0, 1.0)) * slide;
    let below = selection.is_none_or(|s| strip.rect.top + strip.rect.bottom >= s.top + s.bottom);
    if below { -away } else { away }
}

/// Where a drawing shows for the selection's `shape`: inside a rectangle (selected or being
/// dragged), or a freeform shape's bounds; nowhere otherwise.
fn drawing_clip(shape: &Shape<'_>) -> Option<Rect> {
    match shape {
        Shape::Rect(r, _) | Shape::Path(_, r) => Some(*r),
        Shape::None | Shape::Drawing(..) | Shape::Window(_) => None,
    }
}

/// Paints the objects of `d` that reach into `area` (the caller clips to it), back to
/// front, using the pre-built [`PaintList`] `list`, then the selected shape's frame. Blurs
/// hide `backing` (the frozen picture) and the objects before them.
fn paint_drawing(
    p: &mut Painter<'_>,
    d: &DrawingView<'_>,
    list: &PaintList<'_>,
    backing: &Backing<'_>,
    area: Rect,
    accent: [u8; 4],
    dark: bool,
) {
    paint_document_list(
        p,
        Some(backing),
        list,
        ViewTransform::IDENTITY,
        Some(RectF::from(area)),
        accent,
        dark,
        d.caption_frame.map_or(1., |(_, opacity)| opacity),
    );
    if let Some((frame, opacity)) = d.caption_frame
        && !matches!(d.in_progress, Some(snip_draw::Object::Text(_)))
    {
        crate::paint_caption_frame(p, frame, ViewTransform::IDENTITY, accent, dark, opacity);
    }
    if let Some(o) = d.selected {
        paint_selection_frame(p, o, ViewTransform::IDENTITY, accent, d.handle_scale);
    }
}

/// Space between a selection and its Quick markup toolbar, in DIPs.
pub const TOOLBAR_GAP_DIP: f32 = 8.0;

/// The size label and where it goes: above the selection's top-left corner, or inside it
/// when there is no room.
fn size_label_rect<'v>(view: &'v OverlayView<'_>, shape: &Shape<'_>) -> Option<(&'v str, RectF)> {
    let (text, r) = (view.size_label.as_deref()?, shape.bounds()?);
    let rect = size_label_at(text, r, view.monitor.top, view.bar.scale_percent);
    Some((text, rect))
}

/// Top edge of a label of height `height` anchored to a zone's or selection's `anchor_top`
/// on a monitor whose top is `monitor_top`, at `scale_percent`: [`LABEL_GAP_DIP`] above the
/// corner when it fits on the monitor, or [`LABEL_GAP_DIP`] inside it when there is no room
/// above. Shared by [`size_label_at`] and [`crate::pin_rect_at_zone`] so the selection's
/// size label and the zones breadcrumb follow one rule.
pub(crate) fn corner_label_top(
    anchor_top: i32,
    height: i32,
    monitor_top: i32,
    scale_percent: u32,
) -> i32 {
    let gap = dip_to_px(LABEL_GAP_DIP, scale_percent);
    let above = anchor_top - gap - height;
    if above >= monitor_top {
        above
    } else {
        anchor_top + gap
    }
}

/// Where the size label `text` of a selection whose bounds are `selection` goes, on a
/// monitor whose top is `monitor_top`, at the bar's `scale_percent`: above the selection's
/// top-left corner, or inside it when there is no room. For the overlay, which fades it
/// aside where the lens would cover it ([`MarkupView::label_fade`]).
pub fn size_label_at(text: &str, selection: Rect, monitor_top: i32, scale_percent: u32) -> RectF {
    let place = |height: f32| {
        corner_label_top(selection.top, height as i32, monitor_top, scale_percent) as f32
    };
    label_rect(text, selection.left as f32, place, scale_percent)
}

/// The alpha of the dim `dim` (0.0 to 1.0), as painted and as the compositor's dim
/// surface holds it.
pub(crate) fn dim_alpha(dim: f32) -> u8 {
    (dim.clamp(0.0, 1.0) * 255.0).round() as u8
}

/// Whether the dim around `shape` is painted into the marks layer: a selected freeform
/// shape's ([`dim_bands`]), or any shape once this window fell back onto `marks`
/// (`selection_on_marks`).
fn dim_painted(shape: &Shape<'_>, selection_on_marks: bool) -> bool {
    selection_on_marks || matches!(shape, Shape::Path(..))
}

/// Paints only `parts` of one monitor's marks layer (virtual-desktop pixels), each clipped
/// on its own, leaving every other pixel of the target as it was: for a frame of which
/// [`changed_parts`] found only these parts changed. Each part is cleared and painted
/// whole, so it comes out as [`paint_marks`] would paint it.
pub fn paint_marks_parts(
    p: &mut Painter<'_>,
    frozen_part: &Image,
    view: &OverlayView<'_>,
    parts: &[Rect],
) {
    if parts.is_empty() {
        return;
    }
    let prep = FramePrep::new(view, Some(parts), true);
    for part in parts {
        p.clip(RectF::from(*part), |p| {
            paint_overlay_in(p, frozen_part, view, Some(*part), true, &prep);
        });
    }
}

const E_INVALIDARG: i32 = windows::Win32::Foundation::E_INVALIDARG.0;

#[cfg(test)]
mod tests;
